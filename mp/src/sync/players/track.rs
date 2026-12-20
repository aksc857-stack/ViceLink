// SPDX-License-Identifier: GPL-3.0-or-later
//! Send-rate cadence and per-remote-player packet ordering + interpolation tracks.
//!
//! Pure Rust logic with zero game-memory dependencies so send cadence, seq/timestamp
//! ordering, drop-old, Hermite interpolation (~100 ms behind), bounded extrapolation,
//! jump/teleport detection, and takeoff edge capture are exhaustively unit-tested headlessly.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use vicelink_game::ped::{
    INFERRED_JUMP_MIN_VZ_MPS, LocalPedState, PedDiscreteState, RemotePedTarget, TakeoffEvent,
    TakeoffKind, WirePlayerState, dist_3d, heading_delta_deg, hermite, lerp_heading_deg,
};
use vicelink_mp_proto::{
    DEFAULT_PLAYER_TICK_HZ, PlayerDiscreteState, PlayerState, pflag, seq_newer,
};

/// Least interpolation playback delay behind estimated sender time (ms); jitter adds to it.
/// 0.26.0: 100 -> 60. The delay is two update gaps (66 ms at 30 Hz, so one lost update is still
/// played between two real ones) plus the measured lateness; 0.25.1 logs showed ~110 ms with
/// 10 ms of lateness, now ~76 ms on the same connection.
pub const MIN_INTERP_DELAY_MS: f64 = 60.0;
/// Maximum interpolation playback delay under heavy jitter (ms).
pub const MAX_INTERP_DELAY_MS: f64 = 400.0;
/// Maximum extrapolation window past the newest received state (ms); velocity fades out over it.
pub const MAX_EXTRAPOLATE_MS: f64 = vicelink_game::vehicle::MAX_EXTRAPOLATE_S as f64 * 1000.0;
/// Recent `local - sender` time samples the clock offset is the median of.
const OFFSET_WINDOW: usize = 64;
/// Fastest the clock offset follows its median (ms per ms), so one burst never jerks playback.
const OFFSET_SLEW: f64 = 0.05;
/// A median this far from the offset is a clock jump: take it at once.
const OFFSET_RESYNC_MS: f64 = 1000.0;
/// Most jitter allowance added to the playback delay (ms).
const MAX_LATE_MS: f64 = 300.0;
/// Maximum buffered states retained per remote player (~1.06 s at 30 Hz).
/// Holds ~2 s at 30 Hz: tunnel stalls deliver 50+ states in one burst (1.0.2 test).
pub const TRACK_HISTORY: usize = 64;
/// Maximum segment gap (ms) for cubic Hermite curving; wider gaps use linear interpolation.
const CURVE_MAX_GAP_MS: f64 = 1000.0;
/// Idle heartbeat interval (5 Hz = 200 ms) when local player state has not changed.
pub const IDLE_SEND_INTERVAL: Duration = Duration::from_millis(200);
/// Default active send interval (30 Hz ≈ 33.33 ms).
pub const DEFAULT_ACTIVE_SEND_INTERVAL: Duration = Duration::from_nanos(1_000_000_000 / 30);

/// Converts `vicelink_game::ped::PedDiscreteState` 1:1 into wire [`PlayerDiscreteState`].
#[inline]
pub fn ped_to_proto_discrete(s: PedDiscreteState) -> PlayerDiscreteState {
    PlayerDiscreteState::from_u16(s.as_u16()).unwrap_or(PlayerDiscreteState::Idle)
}

/// Converts wire [`PlayerDiscreteState`] 1:1 into `vicelink_game::ped::PedDiscreteState`.
#[inline]
pub fn proto_to_ped_discrete(s: PlayerDiscreteState) -> PedDiscreteState {
    PedDiscreteState::from_u16(s as u16).unwrap_or(PedDiscreteState::Idle)
}

/// Converts `vicelink_game::ped::WirePlayerState` into `vicelink_mp_proto::PlayerState`.
#[inline]
pub fn wire_to_proto(w: &WirePlayerState) -> PlayerState {
    PlayerState {
        pos: w.pos,
        vel: w.vel,
        heading_deg: w.heading_deg,
        move_blend_ratio: w.move_blend_ratio,
        model_hash: w.model_hash,
        weapon_hash: w.weapon_hash,
        flags: w.flags,
        vehicle_net_id: w.vehicle_net_id,
        seat: w.seat,
        state_id: ped_to_proto_discrete(w.state_id),
        aim_target: w.aim_target,
        shots: w.shots,
    }
}

/// Converts `vicelink_mp_proto::PlayerState` into `vicelink_game::ped::WirePlayerState`.
#[inline]
pub fn proto_to_wire(p: &PlayerState) -> WirePlayerState {
    WirePlayerState {
        pos: p.pos,
        vel: p.vel,
        heading_deg: p.heading_deg,
        move_blend_ratio: p.move_blend_ratio,
        model_hash: p.model_hash,
        weapon_hash: p.weapon_hash,
        flags: p.flags,
        vehicle_net_id: p.vehicle_net_id,
        seat: p.seat,
        state_id: proto_to_ped_discrete(p.state_id),
        aim_target: p.aim_target,
        shots: p.shots,
    }
}

/// Builds the outbound wire [`PlayerState`] from a live [`LocalPedState`] and the shared
/// `world.local_vehicle` assignment `(vehicle_net_id, seat)` written by the vehicle module.
///
/// Vehicle handling rules:
/// - If `world_local_vehicle` is `Some((net_id, seat))` with `net_id != 0`, stamps
///   `IN_VEHICLE` (clearing `ON_FOOT`), `vehicle_net_id = net_id`, and `seat`.
/// - Else if `!local.on_foot` (local ped is in a vehicle, but the vehicle module has not
///   assigned a `vehicle_net_id` yet), sends on-foot-less "in vehicle, unknown" flags
///   (`IN_VEHICLE` set, `ON_FOOT` cleared, `vehicle_net_id = 0`, `seat = local.seat`).
/// - Else (on foot), stamps `ON_FOOT` (clearing `IN_VEHICLE`) with `vehicle_net_id = 0, seat = 0`.
pub fn build_outbound_player_state(
    local: &LocalPedState,
    world_local_vehicle: Option<(u32, u8)>,
) -> PlayerState {
    let mut state = match world_local_vehicle.filter(|&(net_id, _)| net_id != 0) {
        Some((net_id, seat)) => {
            let mut p = wire_to_proto(&local.to_wire_state(net_id));
            p.flags = (p.flags & !pflag::ON_FOOT) | pflag::IN_VEHICLE;
            p.vehicle_net_id = net_id;
            p.seat = seat;
            if !matches!(
                p.state_id,
                PlayerDiscreteState::Dead
                    | PlayerDiscreteState::Ragdoll
                    | PlayerDiscreteState::EnteringVehicle
                    | PlayerDiscreteState::ExitingVehicle
            ) {
                p.state_id = PlayerDiscreteState::InVehicle;
            }
            p
        }
        None if !local.on_foot => {
            let mut p = wire_to_proto(&local.to_wire_state(0));
            p.flags = (p.flags & !pflag::ON_FOOT) | pflag::IN_VEHICLE;
            p.vehicle_net_id = 0;
            p.seat = local.seat;
            if !matches!(
                p.state_id,
                PlayerDiscreteState::Dead
                    | PlayerDiscreteState::Ragdoll
                    | PlayerDiscreteState::EnteringVehicle
                    | PlayerDiscreteState::ExitingVehicle
            ) {
                p.state_id = PlayerDiscreteState::InVehicle;
            }
            p
        }
        None => {
            let mut p = wire_to_proto(&local.to_wire_state(0));
            p.flags = (p.flags & !pflag::IN_VEHICLE) | pflag::ON_FOOT;
            p.vehicle_net_id = 0;
            p.seat = 0;
            p
        }
    };

    // Guard non-finite readings before wire serialization.
    if !state.heading_deg.is_finite() {
        state.heading_deg = 0.0;
    } else {
        state.heading_deg = state.heading_deg.rem_euclid(360.0);
    }
    if !state.move_blend_ratio.is_finite() {
        state.move_blend_ratio = 0.0;
    } else {
        state.move_blend_ratio = state
            .move_blend_ratio
            .clamp(0.0, vicelink_mp_proto::MAX_MOVE_BLEND_RATIO);
    }
    state
}

// ---------------------------------------------------------------------------
// Outbound send-rate controller (30 Hz on change, >= 5 Hz when idle)
// ---------------------------------------------------------------------------

/// Controls local [`PlayerState`] transmit cadence: up to `player_tick_hz` (default 30 Hz)
/// whenever state changes meaningfully, and at least 5 Hz (`200 ms`) when idle.
#[derive(Clone, Debug)]
pub struct SendCadence {
    active_interval: Duration,
    idle_interval: Duration,
    last_sent_at: Option<Instant>,
    last_sent_state: Option<PlayerState>,
    /// When the next send is due: a fixed 30 Hz schedule. 0.25.0: "33 ms since the last send"
    /// at ~40 fps fell on every second frame (20 a second, the test's "interval 49 ms").
    next_due: Option<Instant>,
}

/// A frame this close to the due time sends (a frame is never exactly on time).
const SEND_SLACK: Duration = Duration::from_millis(4);

impl Default for SendCadence {
    fn default() -> Self {
        Self::new(DEFAULT_PLAYER_TICK_HZ)
    }
}

impl SendCadence {
    /// Creates a cadence controller for `player_tick_hz` (clamped to `1..=60`, default `30`).
    pub fn new(player_tick_hz: u8) -> Self {
        let hz = if player_tick_hz == 0 {
            u64::from(DEFAULT_PLAYER_TICK_HZ)
        } else {
            u64::from(player_tick_hz.clamp(1, 60))
        };
        let active_interval = Duration::from_nanos(1_000_000_000 / hz);
        Self {
            active_interval,
            idle_interval: IDLE_SEND_INTERVAL.max(active_interval),
            last_sent_at: None,
            last_sent_state: None,
            next_due: None,
        }
    }

    /// Resets cadence state on session start / end.
    pub fn reset(&mut self, player_tick_hz: u8) {
        *self = Self::new(player_tick_hz);
    }

    #[inline]
    pub const fn active_interval(&self) -> Duration {
        self.active_interval
    }

    #[inline]
    pub const fn idle_interval(&self) -> Duration {
        self.idle_interval
    }

    /// Returns `true` if `candidate` should be sent at `now` (does not advance internal state
    /// until [`Self::mark_sent`] is called).
    ///
    /// Jump / climb / vault rising edges bypass the 30 Hz interval once so the exact
    /// take-off pose and discrete state are transmitted immediately without dropping
    /// short pulses between 30 Hz ticks.
    pub fn should_send(&self, now: Instant, candidate: &PlayerState) -> bool {
        let (Some(due), Some(last_state)) = (self.next_due, self.last_sent_state.as_ref()) else {
            return true;
        };
        // Always the full rate, standing still too: the others' copy never waits for a change.
        now + SEND_SLACK >= due || is_takeoff_rising_edge(last_state, candidate)
    }

    /// Records that `state` was transmitted at `now`.
    pub fn mark_sent(&mut self, now: Instant, state: PlayerState) {
        let due = self.next_due.unwrap_or(now);
        // An early take-off send keeps the schedule; a long stall starts it again from now.
        if now + SEND_SLACK >= due {
            self.next_due = Some(if now.saturating_duration_since(due) < self.active_interval {
                due + self.active_interval
            } else {
                now + self.active_interval
            });
        }
        self.last_sent_at = Some(now);
        self.last_sent_state = Some(state);
    }
}

/// Returns `true` when `next` represents a rising-edge on-foot jump, climb, or vault takeoff
/// relative to `prev`.
#[inline]
pub fn is_takeoff_rising_edge(prev: &PlayerState, next: &PlayerState) -> bool {
    detect_raw_takeoff(prev, next, 0.0).is_some()
}

/// Returns `true` when `next` differs meaningfully from `prev` (position, velocity, heading,
/// gait/MBR, flags, discrete state, vehicle/seat, weapon, model, or aim target).
pub fn player_state_changed(prev: &PlayerState, next: &PlayerState) -> bool {
    if prev.flags != next.flags
        || prev.state_id != next.state_id
        || prev.vehicle_net_id != next.vehicle_net_id
        || prev.seat != next.seat
        || prev.weapon_hash != next.weapon_hash
        || prev.model_hash != next.model_hash
    {
        return true;
    }
    if dist_3d(prev.pos, next.pos) > 0.01 {
        return true;
    }
    if dist_3d(prev.vel, next.vel) > 0.05 {
        return true;
    }
    if heading_delta_deg(prev.heading_deg, next.heading_deg).abs() > 0.5 {
        return true;
    }
    if (prev.move_blend_ratio - next.move_blend_ratio).abs() > 0.05 {
        return true;
    }
    match (prev.aim_target, next.aim_target) {
        (None, None) => false,
        (Some(a), Some(b)) => dist_3d(a, b) > 0.1,
        _ => true,
    }
}

// ---------------------------------------------------------------------------
// Inbound packet ordering + ~100 ms Hermite interpolation track
// ---------------------------------------------------------------------------

/// Result of pushing one decoded inbound `PlayerState` into [`PlayerTrack`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PushOutcome {
    /// Accepted in order and appended to the interpolation history.
    Added,
    /// Accepted, but a large teleport/jump discontinuity reset the history (`snapped = true`).
    Jumped,
    /// Dropped because `seq` was duplicate/older or `timestamp_ms` went backward.
    DroppedOld,
}

/// What a remote sender was doing at an update (for the `[smooth]` log line).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SenderMode {
    /// Same state as its previous update (5 Hz heartbeats).
    Idle,
    Moving,
    InVehicle,
}

/// Playback timing of one remote player (see [`PlayerTrack::stats`]).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TrackStats {
    pub interval_ms: f64,
    pub late_ms: f64,
    pub delay_ms: f64,
    pub offset_ms: f64,
}

/// One interpolated (or bounded-extrapolated) sample ready to drive a remote player copy.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SampledPlayerState {
    pub state: PlayerState,
    /// `true` on the first sample or right after a large teleport discontinuity.
    pub snapped: bool,
    /// `true` when sampling past the newest buffered packet.
    pub extrapolating: bool,
    /// Estimated sender playback timestamp (ms).
    pub at_ms: f64,
    /// Age of the newest packet at sample time (seconds).
    pub state_age_s: f32,
    /// Optional one-shot jump/climb/vault takeoff event captured at push time.
    pub takeoff: Option<TakeoffEvent>,
    /// Wrapping count of shots seen from this player (drives mirrored `damage = 0` bullets).
    pub shot_count: u16,
}

impl SampledPlayerState {
    /// Builds a [`RemotePedTarget`] consumable by `vicelink_game::ped`.
    pub fn to_remote_target(&self) -> RemotePedTarget {
        let wire = proto_to_wire(&self.state);
        let mut target = RemotePedTarget::from_wire_state(&wire, self.at_ms);
        target.snapped = self.snapped;
        target.state_age_s = self.state_age_s;
        target.takeoff = self.takeoff;
        target.shot_count = self.shot_count;
        target
    }
}

/// Ordered state buffer and ~100 ms Hermite interpolator for one remote player.
#[derive(Clone, Debug)]
pub struct PlayerTrack {
    last_seq: Option<u16>,
    last_raw_ts_ms: u32,
    last_unwrapped_ts_ms: f64,
    hist: VecDeque<(f64, PlayerState)>,
    /// Smoothed gap between updates while the sender moves (idle heartbeats are not learned).
    interval_ms: f64,
    /// How much later than the median the late updates arrive (90th percentile, ms).
    late_ms: f64,
    /// Estimated `local_ms - sender_unwrapped_ts_ms` anchoring sender timestamps onto our clock:
    /// the median of the recent samples, followed at [`OFFSET_SLEW`].
    peer_clock_offset_ms: Option<f64>,
    offset_samples: VecDeque<f64>,
    last_push_local_ms: f64,
    /// The previous update differed from the one before it (the sender was moving).
    last_changed: bool,
    sender_mode: SenderMode,
    snap: bool,
    last_target_ms: Option<f64>,
    last_rx_at: Option<Instant>,
    /// Recent jump/climb/vault rising-edge takeoffs captured from raw packets so short
    /// 1-packet jumps and back-to-back parkour moves (e.g. jump -> climb) are never skipped.
    takeoffs: VecDeque<TakeoffEvent>,
    /// Shots counted from raw packets (see [`count_shots`]).
    shot_count: u16,
    /// `shots` of the previous packet and its sender time (`None` before the first packet).
    last_shots: Option<(u8, f64)>,
    /// Shots counted from packets, waiting for playback to reach their sender time (0.9.0).
    pending_shots: VecDeque<f64>,
    /// Late shots dropped since [`Self::take_late_shots`] (0.21.0).
    late_shots: u16,
    /// `(playback delay used, local time)` of the last sample (see [`slew_delay`]).
    delay_used: Option<(f64, f64)>,
    /// The last sample was past the newest update (0.21.0, see [`catch_up_weight`]).
    was_extrapolating: bool,
    /// `(position, velocity, local time)` of the last sample handed out.
    last_out: Option<([f32; 3], [f32; 3], f64)>,
    /// `(error, local time)`: what the copy is still easing out after an update came in late.
    catchup: Option<([f32; 3], f64)>,
}

/// A late update moved the copy by this much at most to be eased in; more is a teleport.
const CATCHUP_MAX_M: f32 = 3.0;
/// The ease-in of a late update takes this long.
const CATCHUP_MS: f64 = 200.0;

/// Share `1..=0` of a late update's error still shown `elapsed_ms` after it came in.
/// 0.21.0: past the newest update the copy runs on along its velocity; when the next update came
/// in, the copy jumped from that guess to the real curve in one frame (on foot with the synced
/// pose, it is placed exactly there). The jump is now eased out over [`CATCHUP_MS`].
fn catch_up_weight(elapsed_ms: f64) -> f32 {
    let t = (elapsed_ms / CATCHUP_MS).clamp(0.0, 1.0);
    (1.0 - t * t * (3.0 - 2.0 * t)) as f32
}

/// Moves the playback delay toward `want` at most 0.5 ms per ms when it grows and 0.1 ms per ms
/// when it shrinks, so playback runs at 0.5-1.1x instead of freezing or skipping (0.9.0 logs:
/// the delay jumped 400 -> 129 -> 100 -> 373 ms between windows).
fn slew_delay(prev: Option<(f64, f64)>, want: f64, now_ms: f64) -> f64 {
    let Some((used, at)) = prev else { return want };
    let dt = (now_ms - at).clamp(0.0, 1000.0);
    want.clamp(used - 0.1 * dt, used + 0.5 * dt)
}

/// While a player holds the trigger, one more shot is counted every this many ms.
// shortcut: only used by the sender's fallback (weapons whose clip drop was not seen yet), where
// automatic fire is approximated at 10 rounds/s.
pub const AUTO_FIRE_INTERVAL_MS: f64 = 100.0;
/// Most shots added for one packet (a long packet gap must not spray a burst).
const MAX_SHOTS_PER_PACKET: u16 = 3;
/// An automatic weapon fires again only once the trigger has been held this long. 0.8.0 logs:
/// one pistol pull keeps the flag set 95-126 ms, which the old rule turned into two shots.
pub const AUTO_HOLD_MS: f64 = 150.0;
/// Shots kept waiting for playback.
const MAX_PENDING_SHOTS: usize = 12;

/// Weapons that keep firing while the trigger is held; every other gun fires once per press.
pub fn is_automatic(weapon_hash: u32) -> bool {
    use crate::weapons::WeaponClass::{Heavy, Rifle, Smg};
    matches!(crate::weapons::class_of(weapon_hash), Some(Smg | Rifle | Heavy))
}

/// Queues the shots one received packet adds, at their sender times: a rising `SHOOTING` edge is
/// one shot; with an automatic weapon held past [`AUTO_HOLD_MS`], one more every
/// [`AUTO_FIRE_INTERVAL_MS`]. Unarmed players never shoot.
pub fn count_shots(pending: &mut VecDeque<f64>, fire: &mut Option<(f64, f64)>, state: &PlayerState, ts_ms: f64, auto: bool) {
    if !state.has_flag(pflag::SHOOTING) || state.weapon_hash == 0 {
        *fire = None;
        return;
    }
    let mut push = |t: f64| {
        if pending.len() == MAX_PENDING_SHOTS {
            pending.pop_front();
        }
        pending.push_back(t);
    };
    match *fire {
        None => {
            push(ts_ms);
            *fire = Some((ts_ms, ts_ms));
        }
        Some((press, last)) => {
            if !auto || ts_ms - press < AUTO_HOLD_MS {
                return;
            }
            let due = ((ts_ms - last) / AUTO_FIRE_INTERVAL_MS).floor();
            if due >= 1.0 {
                let n = (due as u16).min(MAX_SHOTS_PER_PACKET);
                for k in 1..=n {
                    push(last + f64::from(k) * AUTO_FIRE_INTERVAL_MS);
                }
                *fire = Some((press, last + due * AUTO_FIRE_INTERVAL_MS));
            }
        }
    }
}

/// Receiver: queues one shot per step of the sender's real `shots` counter, spread evenly over
/// the time since the previous packet so bursts keep their rhythm.
fn queue_real_shots(pending: &mut VecDeque<f64>, last: &mut Option<(u8, f64)>, state: &PlayerState, ts_ms: f64, interval_ms: f64) {
    if let Some((prev, prev_ts)) = *last {
        let n = usize::from(state.shots.wrapping_sub(prev)).min(MAX_PENDING_SHOTS);
        if n > 0 && state.weapon_hash != 0 {
            let start = if ts_ms > prev_ts { prev_ts } else { ts_ms - interval_ms.max(1.0) };
            let step = (ts_ms - start) / n as f64;
            for k in 1..=n {
                if pending.len() == MAX_PENDING_SHOTS {
                    pending.pop_front();
                }
                pending.push_back(start + step * k as f64);
            }
        }
    }
    *last = Some((state.shots, ts_ms));
}

/// Sender: counts the local player's real shots for the wire `shots` field. Uses the drop of the
/// clip ammo once it has been seen to fall while shooting with that weapon; until then (and for
/// weapons without a clip) it estimates from the SHOOTING flag like 0.9.0 did.
#[derive(Default)]
pub struct LocalShotCounter {
    shots: u8,
    clip: Option<(u32, i32)>,
    trusted: Option<u32>,
    pending: VecDeque<f64>,
    fire: Option<(f64, f64)>,
    /// The thrown weapon last in hand: (weapon, count, when).
    thrown_held: Option<(u32, i32, f64)>,
}

/// A grenade back in hand within this after it left counts its missing one as a throw.
const THROWN_BACK_MS: f64 = 3000.0;

impl LocalShotCounter {
    pub fn step(&mut self, state: &PlayerState, clip: Option<i32>, now_ms: f64) -> u8 {
        let weapon = state.weapon_hash;
        // A throw sets no "shooting" flag: the grenade count going down is the throw (0.25.0).
        let thrown = crate::weapons::class_of(weapon) == Some(crate::weapons::WeaponClass::Thrown);
        let dropped = match (self.clip, clip) {
            (Some((w, prev)), Some(c)) if w == weapon && c < prev => (prev - c).min(MAX_PENDING_SHOTS as i32) as u8,
            // After a throw the hand is empty for a moment (weapon 0) and the grenade comes back
            // one fewer: compare with the count it had before it left the hand.
            (_, Some(c)) if thrown => match self.thrown_held {
                Some((w, prev, at)) if w == weapon && c < prev && now_ms - at <= THROWN_BACK_MS => (prev - c).min(MAX_PENDING_SHOTS as i32) as u8,
                _ => 0,
            },
            _ => 0,
        };
        if thrown && let Some(c) = clip {
            self.thrown_held = Some((weapon, c, now_ms));
        }
        if dropped > 0 && (state.has_flag(pflag::SHOOTING) || thrown) {
            self.trusted = Some(weapon);
        }
        self.clip = clip.map(|c| (weapon, c));
        if clip.is_some() && self.trusted == Some(weapon) {
            self.pending.clear();
            self.fire = None;
            self.shots = self.shots.wrapping_add(dropped);
        } else {
            count_shots(&mut self.pending, &mut self.fire, state, now_ms, is_automatic(weapon));
            self.shots = self.shots.wrapping_add(self.pending.len() as u8);
            self.pending.clear();
        }
        self.shots
    }
}

/// A queued shot this far behind playback is late (a network gap), see [`release_shots`].
const SHOT_LATE_MS: f64 = 250.0;

/// Moves at most one queued shot whose sender time playback has reached (`target_ms`) into
/// `count`, and drops late shots but the newest. Returns how many were dropped.
/// 0.21.0: all due shots fired in the same frame, and every bullet plays its own fire sound at
/// once: one loud doubled crack. The 0.20.0 log shows it right after a gap ("stutters 2",
/// "longest gap 494 ms", "most in one frame 4").
fn release_shots(pending: &mut VecDeque<f64>, count: &mut u16, target_ms: f64) -> u16 {
    let mut dropped = 0u16;
    while pending.get(1).is_some_and(|&t| t <= target_ms - SHOT_LATE_MS) {
        pending.pop_front();
        dropped += 1;
    }
    if pending.front().is_some_and(|&t| t <= target_ms) {
        pending.pop_front();
        *count = count.wrapping_add(1);
    }
    dropped
}

/// Maximum buffered takeoff events retained per remote track.
const TAKEOFF_HISTORY: usize = 8;
/// Window (ms) a captured takeoff remains visible after playback reaches it.
const TAKEOFF_EXPIRE_MS: f64 = 500.0;

impl Default for PlayerTrack {
    fn default() -> Self {
        Self::new()
    }
}

impl PlayerTrack {
    pub fn new() -> Self {
        Self {
            last_seq: None,
            last_raw_ts_ms: 0,
            last_unwrapped_ts_ms: 0.0,
            hist: VecDeque::with_capacity(TRACK_HISTORY),
            interval_ms: 1000.0 / f64::from(DEFAULT_PLAYER_TICK_HZ),
            late_ms: 0.0,
            peer_clock_offset_ms: None,
            offset_samples: VecDeque::with_capacity(OFFSET_WINDOW),
            last_push_local_ms: 0.0,
            last_changed: false,
            sender_mode: SenderMode::Idle,
            snap: true,
            last_target_ms: None,
            last_rx_at: None,
            takeoffs: VecDeque::with_capacity(TAKEOFF_HISTORY),
            shot_count: 0,
            last_shots: None,
            pending_shots: VecDeque::with_capacity(MAX_PENDING_SHOTS),
            late_shots: 0,
            delay_used: None,
            was_extrapolating: false,
            last_out: None,
            catchup: None,
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.hist.is_empty()
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.hist.len()
    }

    #[inline]
    pub fn last_seq(&self) -> Option<u16> {
        self.last_seq
    }

    #[inline]
    pub fn last_rx_at(&self) -> Option<Instant> {
        self.last_rx_at
    }

    /// Returns `(last_raw_ts_ms, last_unwrapped_ts_ms)` once at least one packet has been pushed,
    /// allowing [`super::pose::PoseTrack`] to anchor its unwrapped timeline onto the exact same
    /// sender clock.
    #[inline]
    pub fn timestamp_anchor(&self) -> Option<(u32, f64)> {
        self.last_seq
            .map(|_| (self.last_raw_ts_ms, self.last_unwrapped_ts_ms))
    }

    /// Returns the newest accepted [`PlayerState`], if any.
    #[inline]
    pub fn latest(&self) -> Option<&PlayerState> {
        self.hist.back().map(|(_, s)| s)
    }

    /// Current adaptive playback delay behind estimated sender time (ms): two update gaps (at
    /// least 60 ms; more when updates come slower, e.g. a far player thinned by the server) plus
    /// the late allowance, clamped to `[MIN_INTERP_DELAY_MS, MAX_INTERP_DELAY_MS]` (`60..=400 ms`).
    #[inline]
    pub fn delay_ms(&self) -> f64 {
        ((2.0 * self.interval_ms).max(MIN_INTERP_DELAY_MS) + self.late_ms)
            .clamp(MIN_INTERP_DELAY_MS, MAX_INTERP_DELAY_MS)
    }

    /// What the sender was doing at its newest update.
    #[inline]
    pub fn sender_mode(&self) -> SenderMode {
        self.sender_mode
    }

    /// Timing numbers for the `[smooth]` log line.
    pub fn stats(&self) -> TrackStats {
        TrackStats {
            interval_ms: self.interval_ms,
            late_ms: self.late_ms,
            delay_ms: self.delay_ms(),
            offset_ms: self.peer_clock_offset_ms.unwrap_or(0.0),
        }
    }

    /// Adds one `local - sender` sample: the offset slews toward the window's median, and
    /// `late_ms` is how far the 90th percentile lies past that median. A stall's burst moves
    /// neither at once, unlike the old minimum anchor that every early packet pulled down.
    fn update_offset(&mut self, sample: f64, local_now_ms: f64) {
        if self.offset_samples.len() == OFFSET_WINDOW {
            self.offset_samples.pop_front();
        }
        self.offset_samples.push_back(sample);
        let mut sorted: Vec<f64> = self.offset_samples.iter().copied().collect();
        sorted.sort_by(f64::total_cmp);
        let median = sorted[(sorted.len() - 1) / 2];
        let p90 = sorted[(sorted.len() * 9 / 10).min(sorted.len() - 1)];
        self.late_ms = (p90 - median).clamp(0.0, MAX_LATE_MS);
        let dt = (local_now_ms - self.last_push_local_ms).clamp(0.0, 1000.0);
        self.last_push_local_ms = local_now_ms;
        // The first updates set it directly: a copy that just appeared has no playback to protect.
        let warm = sorted.len() >= OFFSET_WINDOW / 4;
        self.peer_clock_offset_ms = Some(match self.peer_clock_offset_ms {
            Some(o) if warm && (median - o).abs() <= OFFSET_RESYNC_MS => {
                o + (median - o).clamp(-OFFSET_SLEW * dt, OFFSET_SLEW * dt)
            }
            _ => median,
        });
    }

    /// Pushes one decoded `PlayerState` packet with its wire `seq` and `timestamp_ms`, stamped
    /// with our local monotonic receive time (`local_now_ms`, `rx_at`).
    ///
    /// Drops duplicate, out-of-order (`!seq_newer`), or backward-timestamp packets.
    pub fn push(
        &mut self,
        seq: u16,
        raw_ts_ms: u32,
        state: PlayerState,
        local_now_ms: f64,
        rx_at: Instant,
    ) -> PushOutcome {
        if !state.is_valid() {
            return PushOutcome::DroppedOld;
        }

        let ts_ms = match self.last_seq {
            None => f64::from(raw_ts_ms),
            Some(prev_seq) => {
                if !seq_newer(seq, prev_seq) {
                    return PushOutcome::DroppedOld;
                }
                let Some(unwrapped) =
                    unwrap_u32_ms(self.last_raw_ts_ms, self.last_unwrapped_ts_ms, raw_ts_ms)
                else {
                    return PushOutcome::DroppedOld;
                };
                unwrapped
            }
        };

        let mut outcome = PushOutcome::Added;
        let mut changed = false;
        if let Some((prev_ms, prev_state)) = self.hist.back().copied() {
            let gap = ts_ms - prev_ms;
            let dt_s = (gap / 1000.0) as f32;
            changed = player_state_changed(&prev_state, &state);
            if is_position_jump(&prev_state, &state, dt_s) {
                self.hist.clear();
                self.takeoffs.clear();
                self.snap = true;
                self.last_target_ms = None;
                outcome = PushOutcome::Jumped;
            } else {
                // Detect one-shot jump / climb / vault rising edges at raw packet granularity.
                if let Some(ev) = detect_raw_takeoff(&prev_state, &state, ts_ms) {
                    if self.takeoffs.len() == TAKEOFF_HISTORY {
                        self.takeoffs.pop_front();
                    }
                    self.takeoffs.push_back(ev);
                }
                // Learn the update rate only mid-motion: an idle sender's 5 Hz heartbeats (and the
                // first move after them) would push the delay to 400 ms (1.0.x logs).
                if changed && self.last_changed && gap > 0.0 && gap < 500.0 {
                    self.interval_ms += (gap - self.interval_ms) * 0.1;
                }
            }
        }
        self.last_changed = changed;
        self.sender_mode = if state.in_vehicle() {
            SenderMode::InVehicle
        } else if changed {
            SenderMode::Moving
        } else {
            SenderMode::Idle
        };

        // Per-peer clock offset (`local_now_ms - ts_ms`): median with slow slew.
        self.update_offset(local_now_ms - ts_ms, local_now_ms);

        self.last_seq = Some(seq);
        self.last_raw_ts_ms = raw_ts_ms;
        self.last_unwrapped_ts_ms = ts_ms;
        self.last_rx_at = Some(rx_at);

        if self.hist.len() == TRACK_HISTORY {
            self.hist.pop_front();
        }
        self.hist.push_back((ts_ms, state));
        queue_real_shots(&mut self.pending_shots, &mut self.last_shots, &state, ts_ms, self.interval_ms);
        outcome
    }

    /// Late shots dropped (not played) since the last call.
    pub fn take_late_shots(&mut self) -> u16 {
        std::mem::take(&mut self.late_shots)
    }

    /// Samples the track at local monotonic time `local_now_ms`, playing back `delay_ms()`
    /// (~100 ms) behind estimated sender time with cubic Hermite position/velocity curves
    /// and bounded extrapolation; a late update is eased in (see [`catch_up_weight`]).
    pub fn sample(&mut self, local_now_ms: f64) -> Option<SampledPlayerState> {
        let mut s = self.sample_raw(local_now_ms)?;
        if s.snapped {
            self.catchup = None;
        } else if self.was_extrapolating
            && !s.extrapolating
            && let Some((p, v, at)) = self.last_out
        {
            // Where the copy would be now had nothing come in, minus where the update puts it.
            let dt = ((local_now_ms - at) / 1000.0).clamp(0.0, 0.1) as f32;
            let err: [f32; 3] = core::array::from_fn(|k| p[k] + v[k] * dt - s.state.pos[k]);
            let len = vec3_len(err);
            self.catchup = (len.is_finite() && len > 0.01 && len <= CATCHUP_MAX_M).then_some((err, local_now_ms));
        }
        if let Some((err, at)) = self.catchup {
            let k = catch_up_weight(local_now_ms - at);
            if k <= 0.0 {
                self.catchup = None;
            } else {
                s.state.pos = core::array::from_fn(|i| s.state.pos[i] + err[i] * k);
            }
        }
        self.was_extrapolating = s.extrapolating;
        self.last_out = Some((s.state.pos, s.state.vel, local_now_ms));
        Some(s)
    }

    fn sample_raw(&mut self, local_now_ms: f64) -> Option<SampledPlayerState> {
        let offset = self.peer_clock_offset_ms?;
        let sender_now_ms = local_now_ms - offset;
        let delay = slew_delay(self.delay_used, self.delay_ms(), local_now_ms);
        self.delay_used = Some((delay, local_now_ms));
        let mut target_ms = sender_now_ms - delay;

        // Guard against tiny backward playback steps when jitter/offset adjusts.
        if let Some(prev) = self.last_target_ms
            && target_ms < prev
            && prev - target_ms < 500.0
        {
            target_ms = prev;
        }
        self.last_target_ms = Some(target_ms);
        // Shots fire when playback reaches them, in step with the copy's animation.
        let late = release_shots(&mut self.pending_shots, &mut self.shot_count, target_ms);
        self.late_shots = self.late_shots.saturating_add(late);

        let (first_ms, first) = *self.hist.front()?;
        let (last_ms, last) = *self.hist.back()?;
        let snapped = std::mem::take(&mut self.snap);
        let age_s = ((sender_now_ms - last_ms).max(0.0) / 1000.0) as f32;

        // Prune expired takeoffs once playback has moved well past them.
        while let Some(front) = self.takeoffs.front() {
            if target_ms - front.timestamp_ms > TAKEOFF_EXPIRE_MS {
                self.takeoffs.pop_front();
            } else {
                break;
            }
        }

        // Expose the newest captured takeoff synchronized with the discrete-state
        // boundary (`near_ms`) so `takeoff` and interpolated `state_id` flip on the
        // exact same frame and never double-fire.
        let takeoff_at = |near_ms: f64| -> Option<TakeoffEvent> {
            self.takeoffs
                .iter()
                .rev()
                .find(|ev| {
                    ev.timestamp_ms <= near_ms && target_ms - ev.timestamp_ms <= TAKEOFF_EXPIRE_MS
                })
                .copied()
        };

        if self.hist.len() == 1 || target_ms <= first_ms {
            let takeoff = takeoff_at(first_ms);
            return Some(SampledPlayerState {
                state: first,
                snapped,
                extrapolating: false,
                at_ms: target_ms,
                state_age_s: age_s,
                takeoff,
                shot_count: self.shot_count,
            });
        }

        for i in (1..self.hist.len()).rev() {
            let (ta, a) = self.hist[i - 1];
            let (tb, b) = self.hist[i];
            if target_ms < ta || target_ms > tb {
                continue;
            }
            let gap = tb - ta;
            let t = ((target_ms - ta) / gap.max(1e-3)).clamp(0.0, 1.0) as f32;
            let dt_s = (gap / 1000.0) as f32;
            let vehicle_switch =
                a.in_vehicle() != b.in_vehicle() || a.vehicle_net_id != b.vehicle_net_id;

            let (pos, vel) = if vehicle_switch || gap > CURVE_MAX_GAP_MS || dt_s < 1e-3 {
                let pos = core::array::from_fn(|k| a.pos[k] + (b.pos[k] - a.pos[k]) * t);
                let vel = if vehicle_switch {
                    if t < 0.5 { a.vel } else { b.vel }
                } else {
                    core::array::from_fn(|k| (b.pos[k] - a.pos[k]) / dt_s.max(1e-3))
                };
                (pos, vel)
            } else {
                // Guard against noisy velocity tangents that disagree with chord motion.
                let chord = core::array::from_fn(|k| (b.pos[k] - a.pos[k]) / dt_s);
                let chord_len = vec3_len(chord);
                let tol = 2.0 + 0.5 * chord_len;
                let tangent = |v: [f32; 3]| {
                    if dist_3d(v, chord) <= tol { v } else { chord }
                };
                hermite(a.pos, tangent(a.vel), b.pos, tangent(b.vel), dt_s, t)
            };

            let (near_ms, near) = if t < 0.5 { (ta, a) } else { (tb, b) };
            let takeoff = takeoff_at(near_ms);
            let heading_deg = lerp_heading_deg(a.heading_deg, b.heading_deg, t);
            let move_blend_ratio =
                a.move_blend_ratio + (b.move_blend_ratio - a.move_blend_ratio) * t;
            let state = PlayerState {
                pos,
                vel,
                heading_deg,
                move_blend_ratio,
                ..near
            };
            return Some(SampledPlayerState {
                state,
                snapped,
                extrapolating: false,
                at_ms: target_ms,
                state_age_s: age_s,
                takeoff,
                shot_count: self.shot_count,
            });
        }

        // Past the newest sample: extrapolate along velocity, fading it out by
        // `MAX_EXTRAPOLATE_MS`, then hold (same curve as vehicle copies).
        let takeoff = takeoff_at(last_ms);
        let ahead_s = ((target_ms - last_ms).max(0.0) / 1000.0) as f32;
        let (travel_s, k) =
            vicelink_game::vehicle::extrapolation_fade(ahead_s, vicelink_game::vehicle::MAX_EXTRAPOLATE_S);
        Some(SampledPlayerState {
            state: PlayerState {
                pos: core::array::from_fn(|i| last.pos[i] + last.vel[i] * travel_s),
                vel: last.vel.map(|v| v * k),
                move_blend_ratio: last.move_blend_ratio * k,
                ..last
            },
            snapped,
            extrapolating: true,
            at_ms: target_ms,
            state_age_s: age_s,
            takeoff,
            shot_count: self.shot_count,
        })
    }
}

#[inline]
fn vec3_len(v: [f32; 3]) -> f32 {
    (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt()
}

/// Unwraps a 32-bit monotonic millisecond timestamp. Returns `None` if `raw` went backwards.
fn unwrap_u32_ms(prev_raw: u32, prev_unwrapped: f64, raw: u32) -> Option<f64> {
    let diff = raw.wrapping_sub(prev_raw) as i32;
    if diff < 0 {
        None
    } else if diff == 0 {
        // Two packets within the same millisecond with strictly newer `seq`: advance slightly
        // so consecutive Hermite segments keep positive `dt`.
        Some(prev_unwrapped + 0.5)
    } else {
        Some(prev_unwrapped + f64::from(diff))
    }
}

#[inline]
fn is_air_or_parkour(s: &PlayerState) -> bool {
    s.has_flag(pflag::IN_AIR)
        || matches!(
            s.state_id,
            PlayerDiscreteState::Jumping
                | PlayerDiscreteState::Climbing
                | PlayerDiscreteState::Vaulting
                | PlayerDiscreteState::Falling
        )
}

/// Returns `true` if the transition from `a` to `b` over `dt_s` cannot be explained by velocity
/// (e.g. teleport / respawn / map jump) and should reset interpolation history.
///
/// Jump, climb, vault, and airborne segments receive a wider floor so take-offs, ledge
/// root motion, and normal air arcs are never misclassified as teleport discontinuities.
fn is_position_jump(a: &PlayerState, b: &PlayerState, dt_s: f32) -> bool {
    let dt = dt_s.max(0.0);
    let avg_speed = ((vec3_len(a.vel) + vec3_len(b.vel)) * 0.5).min(150.0);
    let limit = if is_air_or_parkour(a) || is_air_or_parkour(b) {
        (avg_speed * dt * 2.5 + 8.0).max(20.0)
    } else {
        (avg_speed * dt * 2.0 + 5.0).max(10.0)
    };
    dist_3d(a.pos, b.pos) > limit
}

/// Captures a rising-edge jump/climb/vault takeoff event from raw sequential wire states.
fn detect_raw_takeoff(prev: &PlayerState, next: &PlayerState, ts_ms: f64) -> Option<TakeoffEvent> {
    if next.in_vehicle() || next.has_flag(pflag::RAGDOLL) || next.has_flag(pflag::DEAD) {
        return None;
    }
    let prev_climb = matches!(
        prev.state_id,
        PlayerDiscreteState::Climbing | PlayerDiscreteState::Vaulting
    );
    match next.state_id {
        PlayerDiscreteState::Vaulting if !prev_climb => Some(TakeoffEvent {
            kind: TakeoffKind::Vault,
            pos: next.pos,
            heading_deg: next.heading_deg,
            timestamp_ms: ts_ms,
        }),
        PlayerDiscreteState::Climbing if !prev_climb => Some(TakeoffEvent {
            kind: TakeoffKind::Climb,
            pos: next.pos,
            heading_deg: next.heading_deg,
            timestamp_ms: ts_ms,
        }),
        // Ignore `Climb/Vault -> Jumping` because RAGE shares `CTaskJump` across both.
        PlayerDiscreteState::Jumping
            if !prev_climb && prev.state_id != PlayerDiscreteState::Jumping =>
        {
            Some(TakeoffEvent {
                kind: TakeoffKind::Jump,
                pos: next.pos,
                heading_deg: next.heading_deg,
                timestamp_ms: ts_ms,
            })
        }
        _ => {
            // Standing-jump fallback: if a sender reports `IN_AIR` + strong upward velocity
            // (`vel[2] > INFERRED_JUMP_MIN_VZ_MPS`) without setting `PlayerDiscreteState::Jumping`,
            // still capture a one-shot jump takeoff edge without double-firing.
            let prev_jump = prev.state_id == PlayerDiscreteState::Jumping;
            let prev_fall = prev.state_id == PlayerDiscreteState::Falling;
            let prev_upward_air = prev.has_flag(pflag::IN_AIR)
                && prev.vel[2].is_finite()
                && prev.vel[2] > INFERRED_JUMP_MIN_VZ_MPS;
            let next_upward_air = !next.has_flag(pflag::SWIMMING)
                && !next.has_flag(pflag::UNDER_WATER)
                && next.has_flag(pflag::IN_AIR)
                && next.vel[2].is_finite()
                && next.vel[2] > INFERRED_JUMP_MIN_VZ_MPS;
            if next_upward_air && !prev_upward_air && !prev_jump && !prev_climb && !prev_fall {
                Some(TakeoffEvent {
                    kind: TakeoffKind::Jump,
                    pos: next.pos,
                    heading_deg: next.heading_deg,
                    timestamp_ms: ts_ms,
                })
            } else {
                None
            }
        }
    }
}

#[cfg(test)]
mod timing_tests {
    use super::*;

    fn st(x: f32, vx: f32) -> PlayerState {
        PlayerState { pos: [x, 0.0, 0.0], vel: [vx, 0.0, 0.0], move_blend_ratio: 1.0, flags: pflag::ON_FOOT, ..PlayerState::default() }
    }

    /// Network jitter pattern (ms) added to a fixed 50 ms one-way trip.
    const JITTER: [f64; 8] = [0.0, 12.0, 4.0, 20.0, 8.0, 0.0, 16.0, 6.0];

    #[test]
    fn idle_heartbeats_then_motion_keep_the_delay_low() {
        let (mut track, t0) = (PlayerTrack::new(), Instant::now());
        let (mut seq, mut ts) = (0u16, 10_000.0f64);
        let mut push = |track: &mut PlayerTrack, ts: f64, state: PlayerState| {
            seq = seq.wrapping_add(1);
            let local = ts - 10_000.0 + 50.0 + JITTER[usize::from(seq) % JITTER.len()];
            track.push(seq, ts as u32, state, local, t0);
            track.sample(local);
        };
        // 3 s standing still: 5 Hz heartbeats (the old track learned 200 ms gaps -> 400 ms delay).
        for _ in 0..15 {
            push(&mut track, ts, st(0.0, 0.0));
            assert_eq!(track.sender_mode(), SenderMode::Idle);
            let d = track.delay_ms();
            assert!((60.0..=110.0).contains(&d), "idle delay {d}");
            ts += 200.0;
        }
        // 2 s running at 30 Hz.
        for i in 0..60 {
            push(&mut track, ts, st(i as f32 * 0.2, 6.0));
            let d = track.delay_ms();
            assert!((60.0..=110.0).contains(&d), "moving delay {d} at {i}");
            ts += 33.3;
        }
        assert_eq!(track.sender_mode(), SenderMode::Moving);
        let s = track.stats();
        assert!((s.interval_ms - 33.3).abs() < 1.0, "interval {}", s.interval_ms);
        assert!(s.late_ms <= 20.0, "late {}", s.late_ms);
    }

    #[test]
    fn median_offset_ignores_late_outliers_and_stall_bursts() {
        let (mut track, t0) = (PlayerTrack::new(), Instant::now());
        let base = 50.0 - 10_000.0; // local - sender with a 50 ms trip
        let mut seq = 0u16;
        let mut feed = |track: &mut PlayerTrack, ts: f64, local: f64| {
            seq = seq.wrapping_add(1);
            track.push(seq, ts as u32, st(((ts - 10_000.0) * 0.006) as f32, 6.0), local, t0);
        };
        // 2 s at 30 Hz; every 15th update is 300 ms late.
        let mut ts = 10_000.0;
        for i in 0..60 {
            let late = if i % 15 == 7 { 300.0 } else { 0.0 };
            feed(&mut track, ts, ts + base + late);
            ts += 33.3;
        }
        let off = track.stats().offset_ms;
        assert!((off - base).abs() < 2.0, "outliers moved the offset: {off} vs {base}");
        assert!(track.delay_ms() <= 2.0 * 33.3 + 1.0, "rare outliers do not grow the delay: {}", track.delay_ms());
        let x_before = track.sample(ts - 33.3 + base).unwrap().state.pos[0];

        // A 1.6 s TCP stall: 48 updates arrive in one burst, then normal flow resumes.
        let stall_end = ts + 1_600.0 + base;
        for _ in 0..48 {
            feed(&mut track, ts, stall_end);
            ts += 33.3;
        }
        let mut worst: f64 = 0.0;
        for _ in 0..120 {
            feed(&mut track, ts, ts + base);
            worst = worst.max((track.stats().offset_ms - base).abs());
            ts += 33.3;
        }
        assert!(worst < 100.0, "the burst dragged the offset {worst} ms");
        assert!((track.stats().offset_ms - base).abs() < 5.0, "offset back on the median");
        assert!(track.sample(ts + base).unwrap().state.pos[0] > x_before);
    }

    #[test]
    fn late_update_slows_the_copy_down_instead_of_stopping_it() {
        let (mut track, t0) = (PlayerTrack::new(), Instant::now());
        track.push(1, 1_000, st(0.0, 5.0), 0.0, t0);
        track.push(2, 1_033, st(0.165, 5.0), 33.0, t0);
        // Playback is `d` behind; sampling 100 ms past that = 100 ms extrapolated.
        let d = track.delay_ms();
        let s = track.sample(33.0 + d + 100.0).unwrap();
        assert!(s.extrapolating && (s.state.vel[0] - 5.0).abs() < 1e-3, "full speed early: {:?}", s.state.vel);
        let s = track.sample(33.0 + d + 275.0).unwrap();
        assert!((s.state.vel[0] - 2.5).abs() < 0.05 && (s.state.move_blend_ratio - 0.5).abs() < 0.01, "half way: {s:?}");
        let s = track.sample(33.0 + d + 2_000.0).unwrap();
        assert_eq!((s.state.vel, s.state.move_blend_ratio), ([0.0; 3], 0.0));
        assert!((s.state.pos[0] - (0.165 + 5.0 * 0.275)).abs() < 1e-3);
    }

    #[test]
    fn a_late_update_is_eased_in_not_jumped_to() {
        // Running +x at 6 m/s, 30 Hz; then 300 ms of silence during which the runner stopped dead.
        let feed = |track: &mut PlayerTrack, upto: usize| {
            let t0 = Instant::now();
            for i in 0..upto {
                let (ts, x, v) = if i < 30 { (1_000.0 + i as f64 * 33.3, i as f32 * 0.2, 6.0) } else { (1_000.0 + 29.0 * 33.3 + 300.0 + (i - 30) as f64 * 33.3, 5.8, 0.0) };
                track.push(i as u16 + 1, ts as u32, st(x, v), ts - 1_000.0 + 50.0, t0);
            }
        };
        let mut track = PlayerTrack::new();
        feed(&mut track, 30);
        let mut local = 29.0 * 33.3 + 50.0;
        let mut prev = track.sample(local).unwrap().state.pos[0];
        let (mut worst, mut worst_raw) = (0.0f32, 0.0f32);
        let mut was_extrapolating = false;
        // 16 ms frames; the late updates (stopped at 5.8) arrive 300 ms after the last one.
        for frame in 0..40 {
            local += 16.0;
            if frame == 19 {
                let t0 = Instant::now();
                for i in 30..36 {
                    let ts = 1_000.0 + 29.0 * 33.3 + 300.0 + (i - 30) as f64 * 33.3;
                    track.push(i as u16 + 1, ts as u32, st(5.8, 0.0), local, t0);
                }
            }
            let raw = track.clone().sample_raw(local).unwrap().state.pos[0];
            let s = track.sample(local).unwrap();
            was_extrapolating |= s.extrapolating;
            worst = worst.max((s.state.pos[0] - prev).abs());
            worst_raw = worst_raw.max((raw - prev).abs());
            prev = s.state.pos[0];
        }
        assert!(was_extrapolating, "the copy ran past the newest update");
        // Without the ease the copy jumped back by the whole overshoot in one frame.
        assert!(worst_raw > 0.5, "the test makes a real overshoot: {worst_raw} m");
        // 6 m/s is 0.1 m a frame; easing the overshoot out adds at most ~70 % more (0.26.0: the
        // lower delay runs ~35 ms further past the newest update before the late ones come).
        assert!(worst < 0.17, "largest step between frames {worst} m");

        // Once eased in, the copy is exactly on the received curve again.
        let mut twin = PlayerTrack::new();
        feed(&mut twin, 36);
        local += CATCHUP_MS;
        let eased = track.sample(local).unwrap().state.pos[0];
        assert!((eased - twin.sample(local).unwrap().state.pos[0]).abs() < 1e-4);
    }

    #[test]
    fn catch_up_weight_runs_from_one_to_zero() {
        assert_eq!(catch_up_weight(0.0), 1.0);
        assert!((catch_up_weight(CATCHUP_MS / 2.0) - 0.5).abs() < 1e-6);
        assert_eq!(catch_up_weight(CATCHUP_MS), 0.0);
        assert_eq!(catch_up_weight(1e9), 0.0);
    }
}

#[cfg(test)]
mod shot_count_tests {
    use super::*;

    fn st(shooting: bool, weapon: u32) -> PlayerState {
        PlayerState {
            flags: if shooting { pflag::SHOOTING } else { 0 },
            weapon_hash: weapon,
            ..PlayerState::default()
        }
    }

    #[test]
    fn single_shots_auto_fire_and_unarmed() {
        let (mut q, mut fire) = (VecDeque::new(), None);
        // Pistol: one pull holding the flag 126 ms is one shot (0.8.0 made it two).
        count_shots(&mut q, &mut fire, &st(true, 7), 0.0, false);
        count_shots(&mut q, &mut fire, &st(true, 7), 126.0, false);
        assert_eq!(q.len(), 1, "single-shot gun: one shot per press");
        count_shots(&mut q, &mut fire, &st(false, 7), 160.0, false);
        count_shots(&mut q, &mut fire, &st(true, 7), 200.0, false);
        assert_eq!(q.len(), 2, "release then press = new shot");

        // Automatic: nothing extra before AUTO_HOLD_MS, then one per interval, capped.
        let (mut q, mut fire) = (VecDeque::new(), None);
        count_shots(&mut q, &mut fire, &st(true, 7), 0.0, true);
        count_shots(&mut q, &mut fire, &st(true, 7), 120.0, true);
        assert_eq!(q.len(), 1, "held < 150 ms adds nothing");
        count_shots(&mut q, &mut fire, &st(true, 7), 200.0, true);
        assert_eq!(q.iter().copied().collect::<Vec<_>>(), vec![0.0, 100.0, 200.0]);
        count_shots(&mut q, &mut fire, &st(true, 7), 1_200.0, true);
        assert_eq!(q.len(), 3 + MAX_SHOTS_PER_PACKET as usize, "a long gap is capped");

        // Unarmed never shoots.
        let (mut q, mut fire) = (VecDeque::new(), None);
        count_shots(&mut q, &mut fire, &st(true, 0), 0.0, true);
        assert!(q.is_empty());
    }

    #[test]
    fn playback_delay_changes_gradually() {
        assert_eq!(slew_delay(None, 400.0, 0.0), 400.0);
        assert_eq!(slew_delay(Some((400.0, 0.0)), 100.0, 33.0), 400.0 - 3.3, "shrinks slowly");
        assert_eq!(slew_delay(Some((100.0, 0.0)), 400.0, 100.0), 150.0, "grows at half speed");
        assert_eq!(slew_delay(Some((100.0, 0.0)), 110.0, 100.0), 110.0, "small change lands");
    }

    #[test]
    fn real_shot_counter_on_both_ends() {
        // Sender: flag estimate until the clip is seen to drop while shooting, then the clip.
        let mut c = LocalShotCounter::default();
        assert_eq!(c.step(&st(true, 7), Some(12), 0.0), 1, "first press, clip not trusted yet");
        assert_eq!(c.step(&st(true, 7), Some(11), 33.0), 2, "drop seen -> trusted, counts 1");
        assert_eq!(c.step(&st(true, 7), Some(8), 66.0), 5, "3 rounds in one frame");
        assert_eq!(c.step(&st(false, 7), Some(30), 99.0), 5, "reload adds nothing");
        assert_eq!(c.step(&st(true, 9), None, 130.0), 6, "no clip: flag estimate");

        // Receiver: one queued shot per counter step, spread over the packet interval, wrapping.
        let (mut q, mut last) = (VecDeque::new(), None);
        queue_real_shots(&mut q, &mut last, &PlayerState { shots: 254, ..st(true, 7) }, 0.0, 33.0);
        assert!(q.is_empty(), "first packet only sets the baseline");
        queue_real_shots(&mut q, &mut last, &PlayerState { shots: 1, ..st(true, 7) }, 30.0, 33.0);
        assert_eq!(q.iter().copied().collect::<Vec<_>>(), vec![10.0, 20.0, 30.0]);
    }

    /// 0.25.0: a throw sets no "shooting" flag; the grenade count going down is the throw.
    #[test]
    fn a_grenade_throw_counts_as_one_shot() {
        let grenade = 0x82AC_E2D4;
        assert_eq!(crate::weapons::class_of(grenade), Some(crate::weapons::WeaponClass::Thrown));
        let mut c = LocalShotCounter::default();
        let base = c.step(&st(false, grenade), Some(5), 0.0);
        assert_eq!(c.step(&st(false, grenade), Some(4), 33.0), base.wrapping_add(1), "one thrown");
        assert_eq!(c.step(&st(false, grenade), Some(4), 66.0), base.wrapping_add(1), "nothing more");
    }

    #[test]
    fn a_throw_counts_when_the_hand_is_empty_in_between() {
        // The 2026-12-18 log: grenade -> weapon 0 for ~0.5 s -> grenade again, one fewer.
        let grenade = 0x82AC_E2D4;
        let mut c = LocalShotCounter::default();
        let base = c.step(&st(false, grenade), Some(5), 0.0);
        c.step(&st(false, 0), Some(0), 400.0);
        assert_eq!(c.step(&st(false, grenade), Some(4), 900.0), base.wrapping_add(1), "one thrown");
        assert_eq!(c.step(&st(false, grenade), Some(4), 933.0), base.wrapping_add(1), "nothing more");
        c.step(&st(false, 0), Some(0), 1_000.0);
        assert_eq!(c.step(&st(false, grenade), Some(3), 9_000.0), base.wrapping_add(1), "too late: not a throw");
    }

    #[test]
    fn shots_wait_for_playback() {
        let mut q: VecDeque<f64> = [100.0, 200.0, 300.0].into();
        let mut n = 0u16;
        assert_eq!(release_shots(&mut q, &mut n, 50.0), 0);
        assert_eq!(n, 0, "playback has not reached the first shot");
        release_shots(&mut q, &mut n, 210.0);
        assert_eq!(n, 1, "one shot per frame, never two sounds at once");
        release_shots(&mut q, &mut n, 226.0);
        assert_eq!((n, q.len()), (2, 1));
        assert_eq!(release_shots(&mut q, &mut n, 1_000.0), 0);
        assert_eq!((n, q.len()), (3, 0));
    }

    #[test]
    fn shots_late_after_a_gap_play_once_not_as_a_burst() {
        // A 500 ms gap: four shots arrive at once, all far behind playback.
        let mut q: VecDeque<f64> = [100.0, 150.0, 200.0, 250.0, 700.0].into();
        let mut n = 0u16;
        assert_eq!(release_shots(&mut q, &mut n, 600.0), 3, "the old ones are dropped");
        assert_eq!(n, 1, "the newest late shot still plays");
        assert_eq!(release_shots(&mut q, &mut n, 616.0), 0);
        assert_eq!(n, 1, "the next shot waits for its time");
        release_shots(&mut q, &mut n, 700.0);
        assert_eq!((n, q.len()), (2, 0));
    }
}
