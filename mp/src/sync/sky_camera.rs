// SPDX-License-Identifier: GPL-3.0-or-later
//! Sky camera at Host, Join and Leave (0.14.0, `sync_sky_camera`).
//!
//! With Empty World on, the session starts with the game's own "switch to multiplayer" camera:
//! it rises into the sky, stops there while Empty World clears everything around the player
//! without its keep-in-view rule (nobody can see the street from up there) and the player's
//! character is put on (`character.rs` may change bodies while [`SKY_AT_TOP`] is set), then comes
//! back down once both are done: a loading screen of our own.
//!
//! At Leave the same camera rises again (modules tick for a while after the session, see
//! [`crate::sync::WIND_DOWN`]): up there the story world comes back (traffic, mission markers,
//! weather) and the player is put back in the story character, then it comes down.
//!
//! Read from `game_scarlett_master.exe` 1.0.2.1 (plan `خطة-0.14.0`, section 5):
//! - `_START_PLAYER_MULTI_SWITCH` (handler `0x04462EE0`) takes one slot: a pointer to a 16-byte
//!   aligned block, read once and copied (the game keeps no pointer to it). See [`SwitchParams`].
//! - Flag `0x40000` holds the camera at the top until `_CLEAR_HALT_SWITCH_TO_MULTI_SECONDPART`;
//!   flag `0x80000` holds it after loading until `_CLEAR_HALT_AFTER_MULTI_SWITCH_LOAD`.
//! - `IS_SWITCH_TO_MULTI_FIRSTPART_FINISHED` is true while the camera waits at the top.
//! - `IS_PLAYER_SWITCH_IN_PROGRESS` is the game's own "a switch is running" test; the start
//!   native does nothing while it is true.
//!
//! Every step is logged as `[sky] ...`. If the camera does not rise within [`START_WAIT`], the
//! session goes on with the normal clear. It never stays in the sky: [`HARD_LIMIT`] stops it.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use vicelink_game::entity::{GameThread, get_script_handle};
use vicelink_game::mem::{USER_MIN_ADDR, veh_read};
use vicelink_game::natives::{self, Arg, rva};
use vicelink_game::population::NEW_ENTITY_GRACE;

use crate::logger::LogHandle;
use crate::sync::{SessionStartInfo, SyncModule, TickCtx};

/// Set while the camera waits at the top: Empty World then clears without keep-in-view.
pub static SKY_SWEEP: AtomicBool = AtomicBool::new(false);
/// Set while our camera waits at the top, clearing or not (0.21.0): the time `character.rs` may
/// change bodies. Before, that waited for [`SKY_SWEEP`], which a Co-op or full-world sky never
/// sets, so the sky waited for the character and the character for the sky until [`MAX_SWEEP`]
/// (every Co-op Join and Leave took 23-25 s: "time limit, character still loading").
pub static SKY_AT_TOP: AtomicBool = AtomicBool::new(false);
/// Entities Empty World removed during the sweep (the sky camera waits until it stops rising).
pub static SKY_SWEEP_REMOVED: AtomicU32 = AtomicU32::new(0);

/// A far jump goes through the sky (0.19.0): up here, moved at the top while the camera is high,
/// down once the new place has loaded. Nearer than this it is a plain teleport.
pub const SKY_TRAVEL_M: f32 = 300.0;
/// Longest wait at the top for the ground under a waypoint before landing at a safe height.
pub const GROUND_WAIT: Duration = Duration::from_secs(6);
/// The same for a place outside the map (Teleport Locations): those areas stream in slower.
pub const PLACE_GROUND_WAIT: Duration = Duration::from_secs(12);

#[derive(Clone, Debug, PartialEq)]
pub struct Travel {
    pub pos: [f32; 3],
    pub to: String,
    /// The target height is unknown (a map waypoint): find the ground first.
    pub need_ground: bool,
    /// Where the ground search starts (1000 m above a waypoint, or just above a known place).
    pub probe_z: f32,
    /// Ground lower than this is not the place (an area that has not loaded yet shows the floor
    /// far below it): keep waiting.
    pub min_z: f32,
}

static TRAVEL: std::sync::Mutex<Option<Travel>> = std::sync::Mutex::new(None);

/// A teleport (server-granted, or to our waypoint): through the sky when it is far.
/// Our map waypoint, if one is set (`IS_WAYPOINT_ACTIVE` / `_GET_WAYPOINT_COORDS`).
pub fn read_waypoint(ctx: &TickCtx<'_>, gt: &GameThread) -> Option<[f32; 3]> {
    let call = |key: &str, f: u64| natives::call(gt, ctx.title_base, ctx.rvas.get(key).unwrap_or(f), &[]);
    if !call("native.is_waypoint_active", switch_rva::IS_WAYPOINT_ACTIVE).is_some_and(natives::ret_bool) {
        return None;
    }
    let p = natives::ret_vec3(call("native.get_waypoint_coords", switch_rva::GET_WAYPOINT_COORDS)?);
    (p.iter().all(|v| v.is_finite()) && (p[0] != 0.0 || p[1] != 0.0)).then_some(p)
}

/// A sky-camera move or teleport is running or waiting (client scripts' `teleport.busy()`).
static BUSY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn busy() -> bool {
    BUSY.load(std::sync::atomic::Ordering::Relaxed)
        || TRAVEL.lock().unwrap_or_else(|e| e.into_inner()).is_some()
        || crate::sync::character::teleport_busy()
}

pub fn request_travel(pos: [f32; 3], to: String, need_ground: bool) {
    *TRAVEL.lock().unwrap_or_else(|e| e.into_inner()) = Some(Travel { pos, to, need_ground, probe_z: 1000.0, min_z: -150.0 });
}

/// A place whose height is known (Teleport Locations, 0.25.0): land on the floor right under
/// `pos`, never on a roof above it, and only once that floor has loaded.
pub fn request_place(pos: [f32; 3], to: String) {
    *TRAVEL.lock().unwrap_or_else(|e| e.into_inner()) = Some(place_travel(pos, to));
}

fn ground_wait(t: &Travel) -> Duration {
    if t.probe_z < 1000.0 { PLACE_GROUND_WAIT } else { GROUND_WAIT }
}

fn place_travel(pos: [f32; 3], to: String) -> Travel {
    Travel { pos, to, need_ground: true, probe_z: pos[2] + 3.0, min_z: pos[2] - 25.0 }
}

fn take_travel() -> Option<Travel> {
    TRAVEL.lock().unwrap_or_else(|e| e.into_inner()).take()
}

/// Handler RVAs (1.0.2.1, read in the exe; overridable as `native.<name>` in `rvas.json`).
pub mod switch_rva {
    pub const START_PLAYER_MULTI_SWITCH: u64 = 0x0446_2EE0;
    pub const IS_SWITCH_TO_MULTI_FIRSTPART_FINISHED: u64 = 0x0446_0490;
    pub const CLEAR_HALT_SWITCH_TO_MULTI_SECONDPART: u64 = 0x0445_CCB0;
    pub const IS_SWITCH_LOADING_COMPLETE: u64 = 0x0446_03A0;
    pub const CLEAR_HALT_AFTER_MULTI_SWITCH_LOAD: u64 = 0x0445_CB30;
    pub const STOP_PLAYER_SWITCH: u64 = 0x0446_4E70;
    pub const GET_PLAYER_SWITCH_STATE: u64 = 0x0445_E820;
    /// Travel (0.19.0). Signatures read in the exe: ground `(Vec3, f32*, Vec3a16*) -> bool`,
    /// waypoint `() -> bool` / `() -> Vec3`, collision `(Vec3)`, focus `(Vec3 pos, Vec3 vel)`.
    pub const GET_GROUND_Z_AND_NORMAL: u64 = 0x03E8_5910;
    pub const IS_WAYPOINT_ACTIVE: u64 = 0x044C_0DE0;
    pub const GET_WAYPOINT_COORDS: u64 = 0x044B_E440;
    pub const REQUEST_COLLISION_AT_COORD: u64 = 0x0446_9E80;
    pub const SET_FOCUS_POS_AND_VEL: u64 = 0x0446_A220;
    pub const CLEAR_FOCUS: u64 = 0x0445_C750;
}

/// Script flag: hold at the top (internal halt bit 1).
pub const FLAG_HOLD_AT_TOP: u32 = 0x4_0000;
/// Script flag: hold after loading (internal halt bit 4).
pub const FLAG_HOLD_AFTER_LOAD: u32 = 0x8_0000;

/// The block `_START_PLAYER_MULTI_SWITCH` points at (layout from `0x447E010` / `0x265B740`).
#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SwitchParams {
    /// `+0x00`: where the camera starts (stored with the start time, `0x265B0A0`).
    pub from: [f32; 4],
    /// `+0x10`: where it comes down.
    pub to: [f32; 4],
    /// `+0x20` / `+0x28`: 64-bit names of the up / down settings; `0` = the game's default.
    pub up_settings: u64,
    pub down_settings: u64,
    /// `+0x30`: heading in radians.
    pub heading: f32,
    pub _pad34: u32,
    /// `+0x38`: script flags.
    pub flags: u32,
    pub _pad3c: u32,
}

impl SwitchParams {
    /// Up from and down to `pos`, facing `heading_deg` (the game's degrees).
    pub fn here(pos: [f32; 3], heading_deg: f32) -> Self {
        let p = [pos[0], pos[1], pos[2], 0.0];
        Self { from: p, to: p, heading: wrap_radians(heading_deg.to_radians()), flags: FLAG_HOLD_AT_TOP | FLAG_HOLD_AFTER_LOAD, ..Self::default() }
    }
}

/// Into `(-pi, pi]`, the range the game itself wraps to.
pub fn wrap_radians(r: f32) -> f32 {
    use std::f32::consts::{PI, TAU};
    let w = r.rem_euclid(TAU);
    if w > PI { w - TAU } else { w }
}

/// The camera must be in the air within this after the start call, or we fall back.
pub const START_WAIT: Duration = Duration::from_secs(1);
/// Minimum time the camera waits at the top: Empty World only deletes what it has seen for
/// [`NEW_ENTITY_GRACE`], so a shorter hold removed nothing (0.14.0 tests: "clearing 0 entities").
pub const MIN_SWEEP: Duration = Duration::from_secs(NEW_ENTITY_GRACE.as_secs() + 1);
/// Sweep is done once nothing more was removed for this long.
pub const QUIET: Duration = Duration::from_secs(1);
/// Longest wait at the top before coming down anyway (room for a character model to stream in).
pub const MAX_SWEEP: Duration = Duration::from_secs(20);
/// At Leave nothing is cleared: a short hold lets the story world start coming back.
pub const LEAVE_HOLD: Duration = Duration::from_secs(2);
/// Longest wait for the game to finish loading before coming down anyway.
pub const MAX_LOAD: Duration = Duration::from_secs(8);
/// The whole switch never lasts longer than this: `STOP_PLAYER_SWITCH`.
pub const HARD_LIMIT: Duration = Duration::from_secs(40);

/// `(SKY_SWEEP, SKY_AT_TOP)` at the top: clear only when this session clears, and change bodies
/// whenever the camera is up for the session itself (a far jump carries its own teleport).
fn top_flags(sweep: bool, travelling: bool) -> (bool, bool) {
    (sweep && !travelling, !travelling)
}

/// What the game says this frame.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Obs {
    pub in_progress: bool,
    pub at_top: bool,
    pub loaded: bool,
    /// Total removed during the sweep so far ([`SKY_SWEEP_REMOVED`]).
    pub removed: u32,
    /// The player's character is still being put on ([`crate::sync::character::CHARACTER_PENDING`]).
    pub character_busy: bool,
    /// The switch is the one at Leave: hold [`LEAVE_HOLD`] instead of [`MIN_SWEEP`].
    pub leaving: bool,
    /// A travel is still being moved or held at its target: stay at the top.
    pub travel_busy: bool,
}

/// What to do this frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cmd {
    Start,
    SweepOn,
    /// Sweep off, then clear the top hold.
    GoDown,
    /// Clear the after-load hold.
    Release,
    Stop,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Phase {
    Idle,
    /// Session started; start on the next frame the player exists.
    Pending,
    Rising { started: Instant },
    AtTop { started: Instant, since: Instant, last_removed: u32, quiet_since: Instant },
    Loading { started: Instant, since: Instant },
    Descending { started: Instant },
}

/// One frame of the plan. Returns the new phase, the command to run, and a log line.
pub fn step(phase: Phase, now: Instant, o: Obs) -> (Phase, Option<Cmd>, Option<String>) {
    let over = |started: Instant| now.saturating_duration_since(started) >= HARD_LIMIT;
    match phase {
        Phase::Idle => (Phase::Idle, None, None),
        Phase::Pending if o.in_progress => (Phase::Idle, None, Some("[sky] skipped: the game is already in a player switch; normal clear only".into())),
        Phase::Pending => (Phase::Rising { started: now }, Some(Cmd::Start), Some("[sky] up: start multi switch (hold at top and after load)".into())),
        Phase::Rising { started } if o.at_top => (
            Phase::AtTop { started, since: now, last_removed: o.removed, quiet_since: now },
            Some(Cmd::SweepOn),
            Some(format!("[sky] at the top after {} ms: clearing everything, keep-in-view off", now.saturating_duration_since(started).as_millis())),
        ),
        Phase::Rising { started } if !o.in_progress && now.saturating_duration_since(started) >= START_WAIT => {
            (Phase::Idle, None, Some(format!("[sky] the camera did not rise in {START_WAIT:?}: normal clear only")))
        }
        Phase::Rising { started } if over(started) => (Phase::Idle, Some(Cmd::Stop), Some("[sky] timeout while rising: stop switch".into())),
        Phase::AtTop { started, since, last_removed, quiet_since } => {
            let quiet_since = if o.removed != last_removed { now } else { quiet_since };
            let held = now.saturating_duration_since(since);
            let min = if o.leaving { LEAVE_HOLD } else { MIN_SWEEP };
            let done = held >= min && now.saturating_duration_since(quiet_since) >= QUIET && !o.character_busy && !o.travel_busy;
            if done || held >= MAX_SWEEP || !o.in_progress {
                let why = if done {
                    if o.leaving { "story world back, character ready" } else { "clear finished, character ready" }
                } else if held >= MAX_SWEEP {
                    if o.character_busy { "time limit, character still loading" } else { "sweep time limit" }
                } else {
                    "switch ended by the game"
                };
                (
                    Phase::Loading { started, since: now },
                    Some(Cmd::GoDown),
                    Some(format!("[sky] clearing {} entities in {} ms ({why}): going down", o.removed, held.as_millis())),
                )
            } else {
                (Phase::AtTop { started, since, last_removed: o.removed, quiet_since }, None, None)
            }
        }
        Phase::Loading { started, since } => {
            let waited = now.saturating_duration_since(since);
            if o.loaded || waited >= MAX_LOAD || !o.in_progress {
                let why = if o.loaded { "loading complete" } else if waited >= MAX_LOAD { "load time limit" } else { "switch ended by the game" };
                (Phase::Descending { started }, Some(Cmd::Release), Some(format!("[sky] {why} after {} ms: release descent", waited.as_millis())))
            } else {
                (phase, None, None)
            }
        }
        Phase::Descending { started } if !o.in_progress => {
            (Phase::Idle, None, Some(format!("[sky] down: switch finished in {} ms", now.saturating_duration_since(started).as_millis())))
        }
        Phase::Rising { started } | Phase::Descending { started } if over(started) => {
            (Phase::Idle, Some(Cmd::Stop), Some(format!("[sky] timeout after {HARD_LIMIT:?}: stop switch")))
        }
        other => (other, None, None),
    }
}

pub struct SkyCameraModule {
    logger: Option<LogHandle>,
    phase: Phase,
    last_state: i32,
    /// The current switch is the one at Leave.
    leaving: bool,
    /// This session clears the world at the top (Empty World); Co-op keeps it.
    sweep: bool,
    /// The session is Co-op (the sky at Join and Leave without any clearing).
    coop: bool,
    /// The far jump this sky carries, until it is handed to the teleport at the top.
    travel: Option<Travel>,
    /// When the travel reached the top (ground search time limit).
    travel_top: Option<Instant>,
    /// A travel set the streaming focus: cleared when the sky is down.
    focus_set: bool,
    /// A place far outside the map: where we stood before being held at it (put back if it
    /// never loads).
    place_home: Option<[f32; 3]>,
    /// First frame Start found no player (0.20.0: Pending ends after [`PENDING_MAX`]).
    pending_since: Option<Instant>,
}

/// 0.20.0: the sky waits this long for the player to exist, then is cancelled (before: forever,
/// and the wind-down after Leave never ended).
const PENDING_MAX: std::time::Duration = std::time::Duration::from_secs(10);

/// Whether a sky that found no player yet should give up now.
fn pending_expired(since: Instant, now: Instant) -> bool {
    now.saturating_duration_since(since) >= PENDING_MAX
}

impl SkyCameraModule {
    pub fn new(logger: Option<LogHandle>) -> Self {
        Self { logger, phase: Phase::Idle, last_state: i32::MIN, leaving: false, sweep: true, coop: false, travel: None, travel_top: None, focus_set: false, place_home: None, pending_since: None }
    }

    fn log(&self, ctx: &TickCtx<'_>, msg: String) {
        if let Some(l) = self.logger.as_ref().or(ctx.logger) {
            l.info(msg);
        }
    }

    fn n(ctx: &TickCtx<'_>, gt: &GameThread, key: &str, fallback: u64, args: &[Arg]) -> Option<[u64; 2]> {
        natives::call(gt, ctx.title_base, ctx.rvas.get(key).unwrap_or(fallback), args)
    }

    fn flag(ctx: &TickCtx<'_>, gt: &GameThread, key: &str, fallback: u64) -> bool {
        Self::n(ctx, gt, key, fallback, &[]).is_some_and(natives::ret_bool)
    }

    fn observe(ctx: &TickCtx<'_>, gt: &GameThread) -> Obs {
        Obs {
            in_progress: Self::flag(ctx, gt, "native.is_player_switch_in_progress", rva::IS_PLAYER_SWITCH_IN_PROGRESS),
            at_top: Self::flag(ctx, gt, "native.is_switch_to_multi_firstpart_finished", switch_rva::IS_SWITCH_TO_MULTI_FIRSTPART_FINISHED),
            loaded: Self::flag(ctx, gt, "native.is_switch_loading_complete", switch_rva::IS_SWITCH_LOADING_COMPLETE),
            removed: SKY_SWEEP_REMOVED.load(Ordering::Acquire),
            character_busy: crate::sync::character::CHARACTER_PENDING.load(Ordering::Acquire),
            leaving: false,
            travel_busy: false,
        }
    }

    /// Puts us (or the car we drive) at `p`, held still (`freeze`) or let go.
    fn hold_mover(ctx: &TickCtx<'_>, gt: &GameThread, p: [f32; 3], freeze: bool) {
        if ctx.rvas.local_player_ped == 0 {
            return;
        }
        let Some(ped) = veh_read::<u64>((ctx.title_base + ctx.rvas.local_player_ped) as usize).filter(|p| (*p as usize) >= USER_MIN_ADDR) else { return };
        let car = crate::sync::world::with_world(|w| w.local_vehicle.is_some_and(|(_, seat)| seat == 0).then_some(w.local_vehicle_entity)).filter(|c| *c != 0);
        let Some(h) = get_script_handle(gt, ctx.title_base, ctx.rvas, car.unwrap_or(ped)) else { return };
        let _ = Self::n(ctx, gt, "native.request_collision_at_coord", switch_rva::REQUEST_COLLISION_AT_COORD, &[Arg::Vec3(p)]);
        let _ = Self::n(ctx, gt, "native.set_entity_coords_no_offset", rva::SET_ENTITY_COORDS_NO_OFFSET, &[Arg::Handle(h), Arg::Vec3(p), Arg::Bool(true), Arg::Bool(true), Arg::Bool(false), Arg::F32(-1.0)]);
        let _ = Self::n(ctx, gt, "native.freeze_entity_position", rva::FREEZE_ENTITY_POSITION, &[Arg::Handle(h), Arg::Bool(freeze)]);
    }

    /// Where the player stands and faces, or `None` while there is no player ped yet.
    fn player_place(ctx: &TickCtx<'_>, gt: &GameThread) -> Option<([f32; 3], f32)> {
        if ctx.rvas.local_player_ped == 0 {
            return None;
        }
        let ped = veh_read::<u64>((ctx.title_base + ctx.rvas.local_player_ped) as usize)?;
        if (ped as usize) < USER_MIN_ADDR {
            return None;
        }
        let h = get_script_handle(gt, ctx.title_base, ctx.rvas, ped)?;
        let p = natives::ret_vec3(Self::n(ctx, gt, "native.get_entity_coords", rva::GET_ENTITY_COORDS, &[Arg::Handle(h), Arg::Bool(false)])?);
        let r = Self::n(ctx, gt, "native.get_entity_heading", rva::GET_ENTITY_HEADING, &[Arg::Handle(h)])?;
        let heading = f32::from_bits(r[0] as u32);
        (p.iter().all(|v| v.is_finite()) && heading.is_finite()).then_some((p, heading))
    }

    /// Free tools: our map waypoint, through the sky.
    fn waypoint(ctx: &TickCtx<'_>, gt: &GameThread) {
        use crate::toasts::{ToastKind, push};
        if !Self::flag(ctx, gt, "native.is_waypoint_active", switch_rva::IS_WAYPOINT_ACTIVE) {
            push(ToastKind::Warn, "Set a waypoint on the map first", ctx.now);
            return;
        }
        let Some(p) = Self::n(ctx, gt, "native.get_waypoint_coords", switch_rva::GET_WAYPOINT_COORDS, &[]).map(natives::ret_vec3) else { return };
        if !p.iter().all(|v| v.is_finite()) || (p[0] == 0.0 && p[1] == 0.0) {
            push(ToastKind::Warn, "Set a waypoint on the map first", ctx.now);
            return;
        }
        request_travel(p, "your waypoint".into(), true);
    }

    /// A jump: through the sky when far (or when the ground must be found), else the plain way.
    fn begin_travel(&mut self, ctx: &TickCtx<'_>, gt: &GameThread, t: Travel) {
        let here = Self::player_place(ctx, gt).map(|p| p.0);
        let passenger = crate::sync::world::with_world(|w| w.local_vehicle.is_some_and(|(_, s)| s != 0));
        let far = here.is_none_or(|h| ((h[0] - t.pos[0]).powi(2) + (h[1] - t.pos[1]).powi(2)).sqrt() >= SKY_TRAVEL_M);
        let switching = Self::flag(ctx, gt, "native.is_player_switch_in_progress", rva::IS_PLAYER_SWITCH_IN_PROGRESS);
        // A duel gather lands right before the 3-2-1: no sky, it would still be up at FIGHT.
        let duel = crate::duel::opponent().is_some();
        if passenger || switching || duel || (!far && !t.need_ground) {
            if t.need_ground {
                let why = if passenger { "You're a passenger: the driver can teleport the vehicle" } else { "Can't teleport right now" };
                crate::toasts::push(crate::toasts::ToastKind::Warn, why, ctx.now);
            } else {
                crate::sync::character::request_teleport(t.pos, t.to);
            }
            return;
        }
        self.log(ctx, format!("[sky] travel to {} at ({:.0}, {:.0}, {:.0}): up first", t.to, t.pos[0], t.pos[1], t.pos[2]));
        self.travel = Some(t);
        self.travel_top = None;
        self.leaving = false;
        self.phase = Phase::Pending;
    }

    /// At the top: load the target area, find its ground if needed, then jump there.
    fn travel_at_top(&mut self, ctx: &TickCtx<'_>, gt: &GameThread) {
        let Some(t) = self.travel.clone() else { return };
        let top = *self.travel_top.get_or_insert(ctx.now);
        if !self.focus_set {
            let _ = Self::n(ctx, gt, "native.set_focus_pos_and_vel", switch_rva::SET_FOCUS_POS_AND_VEL, &[Arg::Vec3(t.pos), Arg::Vec3([0.0; 3])]);
            self.focus_set = true;
        }
        let mut land = t.pos;
        // A known place (its height is known): the game streams the ground only around where we
        // are, so we are held just above it while the camera waits up here (the sky far away
        // never loaded the arcade worlds: "no ground found in 12s").
        let place = t.need_ground && t.probe_z < 1000.0;
        if place {
            if self.place_home.is_none() {
                self.place_home = Self::player_place(ctx, gt).map(|p| p.0);
            }
            Self::hold_mover(ctx, gt, [t.pos[0], t.pos[1], t.pos[2] + 1.0], true);
        }
        if t.need_ground {
            #[repr(C, align(16))]
            struct V4([f32; 4]);
            let probe = [t.pos[0], t.pos[1], t.probe_z];
            let _ = Self::n(ctx, gt, "native.request_collision_at_coord", switch_rva::REQUEST_COLLISION_AT_COORD, &[Arg::Vec3(probe)]);
            let mut gz = 0.0f32;
            let mut normal = V4([0.0; 4]);
            let hit = Self::n(
                ctx,
                gt,
                "native.get_ground_z_and_normal_for_3d_coord",
                switch_rva::GET_GROUND_Z_AND_NORMAL,
                &[Arg::Vec3(probe), Arg::U64(&raw mut gz as u64), Arg::U64(&raw mut normal as u64)],
            )
            .is_some_and(natives::ret_bool);
            if hit && gz.is_finite() && gz > t.min_z && gz <= t.probe_z {
                land[2] = gz + 0.6;
            } else if ctx.now.saturating_duration_since(top) < ground_wait(&t) {
                return;
            } else {
                self.log(ctx, format!("[sky] travel to {}: no ground found in {:?}; staying here", t.to, ground_wait(&t)));
                if let Some(home) = self.place_home.take() {
                    Self::hold_mover(ctx, gt, home, false);
                }
                crate::toasts::push(crate::toasts::ToastKind::Warn, "That place did not load: try again", ctx.now);
                self.travel = None;
                return;
            }
        }
        if self.place_home.take().is_some() {
            Self::hold_mover(ctx, gt, land, false);
        }
        self.log(ctx, format!("[sky] travel: at the top, jumping to ({:.1}, {:.1}, {:.1})", land[0], land[1], land[2]));
        crate::sync::character::request_teleport(land, t.to);
        self.travel = None;
    }

    /// Runs `cmd`; `false` only when Start found no player yet (tried again next frame).
    fn run(&mut self, ctx: &TickCtx<'_>, gt: &GameThread, cmd: Cmd) -> bool {
        match cmd {
            Cmd::Start => {
                let Some((pos, heading)) = Self::player_place(ctx, gt) else {
                    let since = *self.pending_since.get_or_insert(ctx.now);
                    if pending_expired(since, ctx.now) {
                        self.pending_since = None;
                        self.phase = Phase::Idle;
                        self.log(ctx, format!("[sky] gave up on the sky after {} s: the player could not be read", PENDING_MAX.as_secs()));
                        if self.travel.take().is_some() {
                            crate::toasts::push(crate::toasts::ToastKind::Warn, "The trip was cancelled: the player could not be read", ctx.now);
                        }
                        return false;
                    }
                    self.phase = Phase::Pending;
                    return false;
                };
                self.pending_since = None;
                SKY_SWEEP_REMOVED.store(0, Ordering::Release);
                let mut params = SwitchParams::here(pos, heading);
                if let Some(t) = &self.travel {
                    params.to = [t.pos[0], t.pos[1], t.pos[2], 0.0];
                }
                // The handler copies the block during the call; it is not kept.
                let ptr = &params as *const SwitchParams as u64;
                let ok = Self::n(ctx, gt, "native.start_player_multi_switch", switch_rva::START_PLAYER_MULTI_SWITCH, &[Arg::U64(ptr)]).is_some();
                let when = if self.leaving { "leave: " } else { "" };
                self.log(ctx, format!("[sky] {when}start at ({:.1}, {:.1}, {:.1}) heading {heading:.0} deg: called={ok}", pos[0], pos[1], pos[2]));
            }
            Cmd::SweepOn => {
                let (sweep, at_top) = top_flags(self.sweep, self.travel.is_some() || self.travel_top.is_some());
                SKY_SWEEP.store(sweep, Ordering::Release);
                SKY_AT_TOP.store(at_top, Ordering::Release);
            }
            Cmd::GoDown => {
                SKY_SWEEP.store(false, Ordering::Release);
                SKY_AT_TOP.store(false, Ordering::Release);
                let _ = Self::n(ctx, gt, "native.clear_halt_switch_to_multi_secondpart", switch_rva::CLEAR_HALT_SWITCH_TO_MULTI_SECONDPART, &[]);
            }
            Cmd::Release => {
                let _ = Self::n(ctx, gt, "native.clear_halt_after_multi_switch_load", switch_rva::CLEAR_HALT_AFTER_MULTI_SWITCH_LOAD, &[]);
            }
            Cmd::Stop => {
                SKY_SWEEP.store(false, Ordering::Release);
                SKY_AT_TOP.store(false, Ordering::Release);
                let _ = Self::n(ctx, gt, "native.stop_player_switch", switch_rva::STOP_PLAYER_SWITCH, &[]);
            }
        }
        true
    }
}

impl SyncModule for SkyCameraModule {
    fn name(&self) -> &'static str {
        "sky_camera"
    }

    fn attach_logger(&mut self, logger: LogHandle) {
        self.logger = Some(logger);
    }

    fn on_session_start(&mut self, _info: &SessionStartInfo) {
        self.last_state = i32::MIN;
        let was_leaving = std::mem::replace(&mut self.leaving, false);
        self.phase = match self.phase {
            // Joined again while the Leave sky is up: it carries on as this session's sky (a new
            // start would be refused while a switch runs, and nobody would bring the old one down).
            Phase::Rising { .. } | Phase::AtTop { .. } if was_leaving => {
                let now = Instant::now();
                SKY_SWEEP_REMOVED.store(0, Ordering::Release);
                if let Some(l) = &self.logger {
                    l.info("[sky] new session while the Leave sky is up: it becomes this session's sky");
                }
                match self.phase {
                    Phase::AtTop { started, .. } => Phase::AtTop { started, since: now, last_removed: 0, quiet_since: now },
                    p => p,
                }
            }
            // Already coming down: it lands by itself; this session clears the normal way.
            p @ (Phase::Loading { .. } | Phase::Descending { .. }) if was_leaving => p,
            // 0.19.0: every Join gets the sky (Co-op and full worlds too: it hides the jump in).
            _ => Phase::Pending,
        };
        // Co-op keeps the story world: the sky only hides the jump in and loads the area.
        self.coop = crate::coop::active();
        self.sweep = crate::config::live_empty_world();
    }

    fn on_session_end(&mut self, reason: &str) {
        let running = !matches!(self.phase, Phase::Idle | Phase::Pending);
        if running {
            // Never let go of a running switch: the game holds the camera at the top until we
            // clear the hold (0.14.0 test: Leave during the Join sky left it up for good). It
            // carries on as the Leave sky; the ticks after the session bring it down.
            self.leaving = true;
            if let Some(l) = &self.logger {
                l.info(format!("[sky] session ended during the sky ({reason}): it carries on as the Leave sky"));
            }
            return;
        }
        SKY_SWEEP.store(false, Ordering::Release);
        SKY_AT_TOP.store(false, Ordering::Release);
        self.phase = Phase::Idle;
        // The ticks after the session start the Leave sky (0.19.0: always; the clearing flag
        // stays what this session had, so a Co-op Leave clears nothing).
        self.coop = false;
        self.travel = None;
        {
            self.leaving = true;
            self.last_state = i32::MIN;
            self.phase = Phase::Pending;
        }
    }

    fn on_tick(&mut self, ctx: &mut TickCtx<'_>) {
        let Some(gt) = ctx.game else { return };
        if ctx.title_base < USER_MIN_ADDR as u64 {
            return;
        }
        // A place's travel ended any other way (the session ended, the sky was cut short): we
        // are never left frozen at it; back where we stood.
        if self.travel.is_none()
            && let Some(home) = self.place_home.take()
        {
            Self::hold_mover(ctx, gt, home, false);
            self.log(ctx, "[sky] a place's travel was cut short: back where we stood".to_owned());
        }
        if crate::free_tools::take_waypoint() {
            Self::waypoint(ctx, gt);
        }
        if self.phase == Phase::Idle
            && let Some(t) = take_travel()
        {
            self.begin_travel(ctx, gt, t);
        }
        BUSY.store(self.phase != Phase::Idle || self.travel.is_some(), std::sync::atomic::Ordering::Relaxed);
        if self.phase == Phase::Idle {
            if std::mem::take(&mut self.focus_set) {
                let _ = Self::n(ctx, gt, "native.clear_focus", switch_rva::CLEAR_FOCUS, &[]);
            }
            return;
        }
        if matches!(self.phase, Phase::AtTop { .. }) && self.travel.is_some() {
            self.travel_at_top(ctx, gt);
        }
        let travel_busy = self.travel.is_some() || crate::sync::character::teleport_busy();
        // Nothing to clear (Co-op, full world, a travel): a short hold at the top is enough.
        let short = self.leaving || !self.sweep || self.travel_top.is_some();
        let o = Obs { leaving: short, travel_busy, ..Self::observe(ctx, gt) };
        if let Some(s) = Self::n(ctx, gt, "native.get_player_switch_state", switch_rva::GET_PLAYER_SWITCH_STATE, &[]).map(natives::ret_i32)
            && s != self.last_state
            && self.phase != Phase::Pending
        {
            self.last_state = s;
            self.log(ctx, format!("[sky] switch state {s} (top={}, loaded={})", o.at_top, o.loaded));
        }
        let (next, cmd, line) = step(self.phase, ctx.now, o);
        self.phase = next;
        if let Some(c) = cmd
            && !self.run(ctx, gt, c)
        {
            return;
        }
        if let Some(l) = line {
            self.log(ctx, l);
        }
        if self.phase == Phase::Idle {
            SKY_SWEEP.store(false, Ordering::Release);
            SKY_AT_TOP.store(false, Ordering::Release);
            self.leaving = false;
            self.travel_top = None;
            if let Some(t) = self.travel.take() {
                // The sky ended before the top: jump the plain way.
                if !t.need_ground {
                    crate::sync::character::request_teleport(t.pos, t.to);
                }
            }
        }
    }

    fn ticks_after_session(&self) -> bool {
        true
    }

    fn holds_wind_down(&self) -> bool {
        self.phase != Phase::Idle
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_place_lands_on_the_floor_under_it_and_waits_longer_than_a_waypoint() {
        let t = place_travel([2069.77, -6574.55, 151.48], "x".into());
        assert!(t.need_ground);
        assert!((t.probe_z - 154.48).abs() < 0.01, "starts just above the place, not on a roof 1000 m up");
        assert!(t.min_z > 120.0, "the sea floor far below is not the place");
        assert_eq!(ground_wait(&t), PLACE_GROUND_WAIT);
        request_travel([0.0, 0.0, 0.0], "w".into(), true);
        let w = take_travel().unwrap();
        assert_eq!((w.probe_z, w.min_z), (1000.0, -150.0));
        assert_eq!(ground_wait(&w), GROUND_WAIT);
        for (name, _, p) in crate::free_tools::PLACES {
            assert!(!name.is_empty() && p.iter().all(|v| v.is_finite()));
        }
    }

    #[test]
    fn a_coop_or_full_world_sky_lets_the_character_change_at_the_top() {
        // (SKY_SWEEP, SKY_AT_TOP): the character waits for SKY_AT_TOP only.
        assert_eq!(top_flags(true, false), (true, true), "Empty World: clear and change");
        assert_eq!(top_flags(false, false), (false, true), "Co-op / full world: change without clearing");
        assert_eq!(top_flags(true, true), (false, false), "a far jump: neither");
    }

    #[test]
    fn a_sky_without_a_player_is_cancelled_after_the_bound() {
        let t0 = Instant::now();
        assert!(!pending_expired(t0, t0 + PENDING_MAX / 2));
        assert!(pending_expired(t0, t0 + PENDING_MAX));
    }

    #[test]
    fn block_layout_matches_the_exe() {
        assert_eq!(std::mem::size_of::<SwitchParams>(), 0x40);
        assert_eq!(std::mem::align_of::<SwitchParams>(), 16, "vmovaps reads the vectors");
        let p = SwitchParams::default();
        let base = &p as *const _ as usize;
        assert_eq!(&p.to as *const _ as usize - base, 0x10);
        assert_eq!(&p.up_settings as *const _ as usize - base, 0x20);
        assert_eq!(&p.down_settings as *const _ as usize - base, 0x28);
        assert_eq!(&p.heading as *const _ as usize - base, 0x30);
        assert_eq!(&p.flags as *const _ as usize - base, 0x38);
        let h = SwitchParams::here([1.0, 2.0, 3.0], 270.0);
        assert_eq!(h.from, h.to);
        assert_eq!(h.flags, 0xC_0000);
        assert!((h.heading + std::f32::consts::FRAC_PI_2).abs() < 1e-5, "270 deg wraps to -pi/2");
    }

    fn obs(in_progress: bool, at_top: bool, loaded: bool, removed: u32) -> Obs {
        Obs { in_progress, at_top, loaded, removed, character_busy: false, leaving: false, travel_busy: false }
    }

    #[test]
    fn a_travel_stays_at_the_top_until_the_jump_is_done() {
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        let p = Phase::AtTop { started: t0, since: t0, last_removed: 0, quiet_since: t0 };
        let busy = Obs { travel_busy: true, leaving: true, ..obs(true, true, false, 0) };
        let (p, c, _) = step(p, ms(5000), busy);
        assert_eq!(c, None, "still moving or held at the target");
        let (_, c, _) = step(p, ms(5100), Obs { leaving: true, ..obs(true, true, false, 0) });
        assert_eq!(c, Some(Cmd::GoDown), "jump done: come down at the new place");
    }

    #[test]
    fn waits_at_the_top_until_the_character_is_on() {
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        let busy = |removed| Obs { character_busy: true, ..obs(true, true, false, removed) };
        let p = Phase::AtTop { started: t0, since: t0, last_removed: 5, quiet_since: t0 };
        let (p, c, _) = step(p, ms(6000), busy(5));
        assert_eq!(c, None, "clear is quiet but the body is not on yet");
        let (_, c, l) = step(p, ms(7000), obs(true, true, false, 5));
        assert_eq!(c, Some(Cmd::GoDown));
        assert!(l.unwrap().contains("character ready"));
        // A model that never loads does not keep us up there.
        let p = Phase::AtTop { started: t0, since: t0, last_removed: 5, quiet_since: t0 };
        let (_, c, l) = step(p, t0 + MAX_SWEEP, busy(5));
        assert_eq!(c, Some(Cmd::GoDown));
        assert!(l.unwrap().contains("character still loading"));
    }

    #[test]
    fn full_switch_goes_up_clears_then_down() {
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        let (p, c, _) = step(Phase::Pending, t0, obs(false, false, false, 0));
        assert_eq!(c, Some(Cmd::Start));
        let (p, c, _) = step(p, ms(500), obs(true, false, false, 0));
        assert_eq!(c, None, "still rising");
        let (p, c, _) = step(p, ms(4000), obs(true, true, false, 0));
        assert_eq!(c, Some(Cmd::SweepOn));
        // Removals keep coming for a while: no going down before MIN_SWEEP and a quiet second.
        let (p, c, _) = step(p, ms(5000), obs(true, true, false, 20));
        assert_eq!(c, None);
        let (p, c, _) = step(p, ms(9000), obs(true, true, false, 30));
        assert_eq!(c, None, "before MIN_SWEEP (the clearer's grace) even if quiet");
        let (p, c, _) = step(p, ms(10_200), obs(true, true, false, 41));
        assert_eq!(c, None, "removed changed: not quiet yet");
        let (p, c, l) = step(p, ms(11_300), obs(true, true, false, 41));
        assert_eq!(c, Some(Cmd::GoDown));
        assert!(l.unwrap().contains("41 entities"));
        let (p, c, _) = step(p, ms(11_400), obs(true, false, false, 41));
        assert_eq!(c, None, "waiting for the load");
        let (p, c, _) = step(p, ms(12_000), obs(true, false, true, 41));
        assert_eq!(c, Some(Cmd::Release));
        let (p, c, l) = step(p, ms(15_000), obs(false, false, false, 41));
        assert_eq!((p, c), (Phase::Idle, None));
        assert!(l.unwrap().starts_with("[sky] down"));
    }

    #[test]
    fn leaving_during_the_join_sky_keeps_it_and_brings_it_down() {
        let mut m = SkyCameraModule::new(None);
        let t0 = Instant::now();
        m.phase = Phase::AtTop { started: t0, since: t0, last_removed: 3, quiet_since: t0 };
        m.on_session_end("Left session");
        assert!(matches!(m.phase, Phase::AtTop { .. }), "never let go of a running switch");
        assert!(m.leaving && m.holds_wind_down() && m.ticks_after_session());
        // The Leave rules then bring it down once the story character is back.
        let o = Obs { leaving: true, ..obs(true, true, false, 3) };
        let (_, c, _) = step(m.phase, t0 + LEAVE_HOLD + Duration::from_secs(1), o);
        assert_eq!(c, Some(Cmd::GoDown));
    }

    #[test]
    fn leave_holds_briefly_and_waits_for_the_story_character() {
        let t0 = Instant::now();
        let p = Phase::AtTop { started: t0, since: t0, last_removed: 0, quiet_since: t0 };
        let leave = |busy: bool| Obs { leaving: true, character_busy: busy, ..obs(true, true, false, 0) };
        let (p, c, _) = step(p, t0 + Duration::from_millis(1500), leave(false));
        assert_eq!(c, None, "shorter than LEAVE_HOLD");
        let (p, c, _) = step(p, t0 + LEAVE_HOLD, leave(true));
        assert_eq!(c, None, "the story character is not back yet");
        let (_, c, l) = step(p, t0 + LEAVE_HOLD + Duration::from_millis(100), leave(false));
        assert_eq!(c, Some(Cmd::GoDown));
        assert!(l.unwrap().contains("story world back"));
    }

    #[test]
    fn no_rise_falls_back_to_normal_clear() {
        let t0 = Instant::now();
        let (p, _, _) = step(Phase::Pending, t0, obs(false, false, false, 0));
        let (p, c, _) = step(p, t0 + Duration::from_millis(400), obs(false, false, false, 0));
        assert!(matches!(p, Phase::Rising { .. }) && c.is_none(), "waits up to START_WAIT");
        let (p, c, l) = step(p, t0 + START_WAIT, obs(false, false, false, 0));
        assert_eq!((p, c), (Phase::Idle, None));
        assert!(l.unwrap().contains("did not rise"));
    }

    #[test]
    fn already_switching_is_skipped() {
        let (p, c, _) = step(Phase::Pending, Instant::now(), obs(true, false, false, 0));
        assert_eq!((p, c), (Phase::Idle, None));
    }

    #[test]
    fn never_stuck_in_the_sky() {
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        // Top hold ends at MAX_SWEEP even while removals continue.
        let p = Phase::AtTop { started: t0, since: t0, last_removed: 0, quiet_since: t0 };
        let (p, c, _) = step(p, at(20), obs(true, true, false, 99));
        assert_eq!(c, Some(Cmd::GoDown));
        // The load hold ends at MAX_LOAD.
        let (p, c, _) = step(p, at(28), obs(true, false, false, 99));
        assert_eq!(c, Some(Cmd::Release));
        // A descent that never ends is stopped at HARD_LIMIT.
        let (p, c, _) = step(p, at(39), obs(true, false, false, 99));
        assert_eq!(c, None);
        let (p, c, _) = step(p, at(40), obs(true, false, false, 99));
        assert_eq!((p, c), (Phase::Idle, Some(Cmd::Stop)));
    }

    #[test]
    fn wrap_keeps_the_games_range() {
        assert!((wrap_radians(std::f32::consts::PI) - std::f32::consts::PI).abs() < 1e-6);
        assert!((wrap_radians(-0.5) + 0.5).abs() < 1e-6);
        assert!((wrap_radians(7.0) - (7.0 - std::f32::consts::TAU)).abs() < 1e-5);
    }
}
