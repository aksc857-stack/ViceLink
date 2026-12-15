// SPDX-License-Identifier: GPL-3.0-or-later
//! Parked cars (0.21.0, `caps::VEHICLE_PARK`).
//!
//! A car we own but nobody drives (we left it, or we woke someone's parked car) is a
//! [`LooseCar`]: while it moves it is sent like a driven car; once it settles it is sent once as
//! `VehicleParked` and then only watched here (1 Hz, nothing sent). It wakes when it is moved,
//! turned, damaged, a door or light changes, or someone sits at its wheel. Copies of a parked car
//! never time out from silence; a copy pushed away on our screen (a car, a player, an explosion)
//! is taken by us through the takeover path and becomes our loose car. A newer state from another
//! player (the server lets only one publish a car) makes us stop at once.

use std::time::{Duration, Instant};

use vicelink_game::entity::{GameThread, get_script_handle};
use vicelink_game::rva::RvaTable;
use vicelink_game::vehicle::math::quat_angle_deg;
use vicelink_game::vehicle::{ReadVehicleOptions, read_vehicle, vdoor};
use vicelink_mp_proto::{EventPayload, MAX_PARKED_PER_PLAYER, VehicleControls, VehicleState, vflag};

use super::{CopyLifecycle, LocalVehicleInput, PendingRelease, VehiclesModule, snapshot_to_proto_state};
use crate::logger::LogHandle;
use crate::net::OutboundSender;

/// Slower than this (m/s) counts as standing still.
pub const PARK_STILL_MPS: f32 = 0.3;
/// Still this long: parked.
pub const PARK_SETTLE: Duration = Duration::from_secs(2);
/// Bound on one awake spell (a boat on waves, a car an NPC drives off in): parked anyway; it
/// wakes again on the next watch if it still moves.
pub const AWAKE_MAX: Duration = Duration::from_secs(30);
/// How often a parked car of ours is looked at (one car per frame).
pub const PARKED_WATCH: Duration = Duration::from_secs(1);
/// Moved this far from where it was parked: awake. Above the 0.6 m a copy rests in
/// (`GROUND_STANDSTILL_ERR_M`), so a copy settling on its wheels never counts.
pub const WAKE_MOVE_M: f32 = 0.75;
/// Turned this much: awake.
pub const WAKE_TURN_DEG: f32 = 10.0;
/// Engine health changed by this much (of 1000): awake (a shot reaches the owner's car as
/// `EntityHit`, the owner wakes it and every copy gets the new health).
pub const WAKE_HEALTH: i16 = 10;
/// A copy is taken by us only when we are this close to it (we are the one who pushed it).
pub const COPY_WAKE_NEAR_M: f32 = 25.0;
/// A freshly spawned copy may still be placed on the ground: no wake from it this soon.
pub const COPY_WAKE_AFTER_SPAWN: Duration = Duration::from_secs(3);
/// Status bits a parked car is compared on (indicators blink, so not those).
const PARK_STATUS_MASK: u16 = vflag::ENGINE_ON | vflag::LIGHTS | vflag::HIGH_BEAMS | vflag::SIREN;

/// Why a parked car woke.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum WakeReason {
    Moved(f32),
    Turned(f32),
    Damaged { from: i16, to: i16 },
    DoorsOrLights,
    SomeoneAtTheWheel,
}

impl std::fmt::Display for WakeReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match *self {
            Self::Moved(m) => write!(f, "moved {m:.2} m"),
            Self::Turned(d) => write!(f, "turned {d:.0} deg"),
            Self::Damaged { from, to } => write!(f, "damaged, health {from} -> {to}"),
            Self::DoorsOrLights => f.write_str("a door or light changed"),
            Self::SomeoneAtTheWheel => f.write_str("someone sits at the wheel"),
        }
    }
}

fn dist(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

/// What changed between where a car was parked and how it is now (`None`: still parked).
pub fn disturbance(parked: &VehicleState, now: &VehicleState) -> Option<WakeReason> {
    let moved = dist(parked.pos, now.pos);
    let turned = quat_angle_deg(parked.rot, now.rot);
    if moved > WAKE_MOVE_M {
        Some(WakeReason::Moved(moved))
    } else if turned > WAKE_TURN_DEG {
        Some(WakeReason::Turned(turned))
    } else if (i32::from(parked.health) - i32::from(now.health)).abs() >= i32::from(WAKE_HEALTH) {
        Some(WakeReason::Damaged { from: parked.health, to: now.health })
    } else if (parked.doors_open ^ now.doors_open) & vdoor::STANDARD_MASK != 0 || (parked.flags ^ now.flags) & PARK_STATUS_MASK != 0 {
        Some(WakeReason::DoorsOrLights)
    } else {
        None
    }
}

/// The state sent as parked: no motion, no controls, no radio.
pub fn parked_pose(s: &VehicleState) -> VehicleState {
    VehicleState { lin_vel: [0.0; 3], ang_vel: [0.0; 3], controls: VehicleControls::None, radio: None, ..*s }
}

/// Whether a parked copy pushed `err_m` away from its parked place on our screen is ours to wake:
/// it has stood long enough since it spawned and we are near it.
pub fn copy_wake_due(err_m: f32, since_spawn: Duration, our_dist_m: f32) -> bool {
    err_m.is_finite() && err_m > WAKE_MOVE_M && since_spawn >= COPY_WAKE_AFTER_SPAWN && our_dist_m <= COPY_WAKE_NEAR_M
}

#[derive(Clone, Copy, Debug)]
enum Phase {
    Awake { since: Instant, still_since: Option<Instant> },
    Parked { pose: VehicleState },
}

/// What a [`LooseCar`] does after one look at it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LooseStep {
    /// Parked, unchanged: nothing to send.
    Wait,
    /// Awake: send its state.
    Send,
    /// Just settled: send [`parked_pose`] once (reliable `VehicleParked`).
    Park(&'static str),
    /// Parked and disturbed: send its state again.
    Wake(WakeReason),
}

/// A car we own and nobody drives.
#[derive(Clone, Copy, Debug)]
pub struct LooseCar {
    pub net_id: u32,
    pub entity: u64,
    pub entity_id: u32,
    /// We spawned it (a copy we woke): it is deleted when we give it up.
    pub spawned_here: bool,
    /// When it became ours (the oldest goes first past [`MAX_PARKED_PER_PLAYER`]).
    pub since: Instant,
    phase: Phase,
    last_look: Option<Instant>,
    pub sent: u32,
}

impl LooseCar {
    pub fn awake(net_id: u32, entity: u64, entity_id: u32, spawned_here: bool, now: Instant) -> Self {
        Self { net_id, entity, entity_id, spawned_here, since: now, phase: Phase::Awake { since: now, still_since: None }, last_look: None, sent: 0 }
    }

    pub const fn is_parked(&self) -> bool {
        matches!(self.phase, Phase::Parked { .. })
    }

    /// Time for another look: every send interval awake, every [`PARKED_WATCH`] parked.
    pub fn look_due(&self, send_every: Duration, now: Instant) -> bool {
        let every = if self.is_parked() { PARKED_WATCH } else { send_every };
        self.last_look.is_none_or(|t| now.saturating_duration_since(t) >= every)
    }

    /// One look at the car as it is now (`cur`), `someone_in` = another ped at its wheel.
    pub fn step(&mut self, cur: &VehicleState, someone_in: bool, now: Instant) -> LooseStep {
        self.last_look = Some(now);
        match self.phase {
            Phase::Awake { since, still_since } => {
                let speed = dist(cur.lin_vel, [0.0; 3]);
                let still_since = (speed < PARK_STILL_MPS && !someone_in).then(|| still_since.unwrap_or(now));
                let why = if still_since.is_some_and(|t| now.saturating_duration_since(t) >= PARK_SETTLE) {
                    Some("settled")
                } else if now.saturating_duration_since(since) >= AWAKE_MAX {
                    Some("awake 30 s, parked anyway")
                } else {
                    None
                };
                if let Some(why) = why {
                    self.phase = Phase::Parked { pose: parked_pose(cur) };
                    LooseStep::Park(why)
                } else {
                    self.phase = Phase::Awake { since, still_since };
                    LooseStep::Send
                }
            }
            Phase::Parked { pose } => {
                let why = if someone_in { Some(WakeReason::SomeoneAtTheWheel) } else { disturbance(&pose, cur) };
                match why {
                    Some(w) => {
                        self.phase = Phase::Awake { since: now, still_since: None };
                        LooseStep::Wake(w)
                    }
                    None => LooseStep::Wait,
                }
            }
        }
    }
}

impl VehiclesModule {
    /// Starts sending car `net_id` we own without driving it; past the cap the oldest goes.
    pub(super) fn push_loose(&mut self, car: LooseCar, outbound: Option<&OutboundSender>, logger: Option<&LogHandle>) {
        self.loose.retain(|c| c.net_id != car.net_id);
        while self.loose.len() >= MAX_PARKED_PER_PLAYER {
            let Some(i) = self.loose.iter().enumerate().min_by_key(|(_, c)| c.since).map(|(i, _)| i) else { break };
            self.drop_loose(i, outbound, &format!("more than {MAX_PARKED_PER_PLAYER} cars of ours left alone"), logger);
        }
        self.loose.push(car);
    }

    /// Gives up loose car `i`: the others remove their copy (`VehicleRelease`), and a copy we
    /// spawned is deleted here too.
    fn drop_loose(&mut self, i: usize, outbound: Option<&OutboundSender>, why: &str, logger: Option<&LogHandle>) {
        let c = self.loose.remove(i);
        if let Some(out) = outbound {
            let _ = out.send_reliable_event(EventPayload::VehicleRelease { net_id: c.net_id });
        }
        if c.spawned_here {
            self.local_entity_ids.remove(&c.entity);
            self.pending_releases.push(PendingRelease { entity: c.entity, spawned_here: true, ..PendingRelease::default() });
        }
        self.log_info(logger, format!("[park] removed net_id={:#x}: {why} ({} states sent)", c.net_id, c.sent));
    }

    /// Another player sends `net_id` now (the server let them): we stop. `true` when it was a
    /// loose car we spawned (its copy is deleted on release again).
    pub(super) fn yield_loose(&mut self, net_id: u32, sender: u16) -> Option<bool> {
        let i = self.loose.iter().position(|c| c.net_id == net_id)?;
        let c = self.loose.remove(i);
        self.log_info(None, format!("[park] net_id={net_id:#x}: #{sender} sends it now, we stop ({} states sent)", c.sent));
        Some(c.spawned_here)
    }

    /// We drive loose car `net_id` again: it is sent as a driven car from now.
    pub(super) fn loose_driven_again(&mut self, net_id: u32, logger: Option<&LogHandle>) {
        if let Some(i) = self.loose.iter().position(|c| c.net_id == net_id) {
            let c = self.loose.remove(i);
            self.log_info(logger, format!("[park] net_id={net_id:#x}: we drive it again ({} states sent while alone)", c.sent));
        }
    }

    /// The post-exit window says our car settled: it becomes a loose car (parked now when it
    /// stands still, else awake until it does).
    pub(super) fn park_after_exit(&mut self, snap_state: &VehicleState, entity: u64, entity_id: u32, outbound: &OutboundSender, now: Instant, logger: Option<&LogHandle>) {
        let mut car = LooseCar::awake(snap_state.net_id, entity, entity_id, false, now);
        let still = dist(snap_state.lin_vel, [0.0; 3]) < PARK_STILL_MPS;
        if still {
            car.phase = Phase::Parked { pose: parked_pose(snap_state) };
        } else {
            self.log_info(logger, format!("[park] net_id={:#x}: left but still moving, sent until it stops", car.net_id));
        }
        // Room first (the oldest goes), then the park, so the server never holds one too many.
        self.push_loose(car, Some(outbound), logger);
        if still && let Some(c) = self.loose.last_mut() {
            let mut c = *c;
            self.send_park(&mut c, "left and settled", outbound, logger);
            if let Some(last) = self.loose.last_mut() {
                *last = c;
            }
        }
    }

    fn send_park(&mut self, car: &mut LooseCar, why: &str, outbound: &OutboundSender, logger: Option<&LogHandle>) {
        let Phase::Parked { pose } = car.phase else { return };
        let ok = outbound.send_reliable_event(EventPayload::VehicleParked(pose));
        car.sent = car.sent.saturating_add(1);
        self.log_info(
            logger,
            format!(
                "[park] parked net_id={:#x} ({why}) at ({:.1}, {:.1}, {:.1}) doors={:#04x} health={}: sent once{}",
                pose.net_id,
                pose.pos[0],
                pose.pos[1],
                pose.pos[2],
                pose.doors_open & vdoor::STANDARD_MASK,
                pose.health,
                if ok { "" } else { " (queue full, not sent)" }
            ),
        );
    }

    /// A parked copy pushed away on our screen: we take it (takeover path) and send it until it
    /// settles; the server lets only one player publish it.
    pub(super) fn wake_parked_copy(&mut self, net_id: u32, err_m: f32, game_ctx: Option<(&GameThread, u64, &RvaTable, Option<&vicelink_game::mem::PoolSlab>)>, outbound: &OutboundSender, now: Instant, logger: Option<&LogHandle>) {
        let Some(rv) = self.remotes.get(&net_id) else { return };
        let CopyLifecycle::Live { entity, entity_id, spawned_here, .. } = rv.lifecycle else { return };
        let owner = rv.owner_id;
        // The takeover path makes it our driven car: we keep our own driving and post-exit.
        let (grace, driver, send_at) = (self.post_exit_grace.take(), self.active_driver.take(), self.last_send_at);
        self.take_over_remote_copy(net_id, entity, &LocalVehicleInput::default(), game_ctx, logger);
        (self.post_exit_grace, self.active_driver, self.last_send_at) = (grace, driver, send_at);
        self.log_info(logger, format!("[park] wake copy net_id={net_id:#x} of #{owner}: moved {err_m:.2} m on our screen, we take it and send it until it settles"));
        self.push_loose(LooseCar::awake(net_id, entity, entity_id, spawned_here, now), Some(outbound), logger);
    }

    /// Every frame: look at our loose cars (all awake ones when due, one parked one).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn step_loose_cars_game(&mut self, gt: &GameThread, base: u64, rvas: &RvaTable, outbound: &OutboundSender, local_ped: u64, local_veh: u64, now: Instant, logger: Option<&LogHandle>) {
        let every = self.send_interval();
        let mut parked_looked = false;
        let mut i = 0;
        while i < self.loose.len() {
            let car = self.loose[i];
            // We sit in it: the driver path (or our seat) has it.
            if car.entity == local_veh || !car.look_due(every, now) || (car.is_parked() && parked_looked) {
                i += 1;
                continue;
            }
            parked_looked |= car.is_parked();
            let veh_slab = self.pools.vehicles.as_ref().map(|p| &p.slab);
            let ped_slab = self.pools.peds.as_ref().map(|p| &p.slab);
            let live = veh_slab.is_none_or(|s| {
                s.slot_if_live(car.entity as usize, None).is_some()
                    && (car.entity_id == 0 || s.read_field_in_entity::<u32>(car.entity as usize, rvas.ped_entity_id as usize).is_none_or(|id| id == car.entity_id))
            });
            let snap = if live {
                let opts = ReadVehicleOptions::post_exit(get_script_handle(gt, base, rvas, car.entity));
                read_vehicle(gt, base, rvas, veh_slab, ped_slab, car.entity, &opts).filter(|s| s.model != 0)
            } else {
                None
            };
            let Some(snap) = snap else {
                self.drop_loose(i, Some(outbound), "our game lost the car", logger);
                continue;
            };
            let mut state = snapshot_to_proto_state(&snap, car.net_id, self.local_player_id, None);
            state.controls = VehicleControls::None;
            let someone_in = snap.seats.driver.is_some_and(|d| d != 0 && d != local_ped);
            let mut c = car;
            match c.step(&state, someone_in, now) {
                LooseStep::Wait => {}
                LooseStep::Send => {
                    if state.is_valid() && outbound.send_vehicle_state(state) {
                        c.sent = c.sent.saturating_add(1);
                        self.counters.states_out += 1;
                    }
                }
                LooseStep::Park(why) => self.send_park(&mut c, why, outbound, logger),
                LooseStep::Wake(why) => {
                    self.log_info(logger, format!("[park] wake net_id={:#x}: {why}, we send it again", c.net_id));
                    if state.is_valid() && outbound.send_vehicle_state(state) {
                        c.sent = c.sent.saturating_add(1);
                        self.counters.states_out += 1;
                    }
                }
            }
            self.loose[i] = c;
            i += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn st(pos: [f32; 3], vel: f32) -> VehicleState {
        VehicleState { net_id: 0x0001_0001, owner_id: 1, model: 9, pos, lin_vel: [vel, 0.0, 0.0], ..VehicleState::default() }
    }

    #[test]
    fn an_awake_car_parks_once_still_for_the_settle_time_or_after_the_bound() {
        let t0 = Instant::now();
        let mut c = LooseCar::awake(1, 0x10, 1, false, t0);
        let ms = |n| t0 + Duration::from_millis(n);
        assert_eq!(c.step(&st([0.0; 3], 5.0), false, ms(0)), LooseStep::Send, "rolling");
        assert_eq!(c.step(&st([1.0, 0.0, 0.0], 0.1), false, ms(100)), LooseStep::Send, "still from here");
        assert_eq!(c.step(&st([1.0, 0.0, 0.0], 0.1), false, ms(2_099)), LooseStep::Send);
        assert_eq!(c.step(&st([1.0, 0.0, 0.0], 0.1), false, ms(2_100)), LooseStep::Park("settled"));
        assert!(c.is_parked());
        // Parked: nothing is sent while it stays put, and looks are 1 s apart.
        assert!(!c.look_due(Duration::from_millis(33), ms(2_500)));
        assert!(c.look_due(Duration::from_millis(33), ms(3_100)));
        for n in 0..10 {
            assert_eq!(c.step(&st([1.2, 0.1, 0.0], 0.0), false, ms(3_100 + n * 1_000)), LooseStep::Wait);
        }
        // An NPC drives it off for ever: parked anyway after the bound.
        let mut c = LooseCar::awake(1, 0x10, 1, false, t0);
        let mut got = LooseStep::Wait;
        for n in 0..=30_000 / 33 + 1 {
            got = c.step(&st([n as f32, 0.0, 0.0], 8.0), true, ms(n * 33));
            if got != LooseStep::Send {
                break;
            }
        }
        assert_eq!(got, LooseStep::Park("awake 30 s, parked anyway"));
    }

    #[test]
    fn a_parked_car_wakes_on_move_turn_damage_doors_lights_or_a_driver_and_not_on_small_settling() {
        let p = parked_pose(&st([10.0, 10.0, 5.0], 0.0));
        assert_eq!(disturbance(&p, &VehicleState { pos: [10.5, 10.2, 5.1], ..p }), None, "settling on its wheels");
        assert!(matches!(disturbance(&p, &VehicleState { pos: [11.0, 10.0, 5.0], ..p }), Some(WakeReason::Moved(m)) if (m - 1.0).abs() < 1e-4));
        let yaw20 = [0.0, 0.0, (10f32).to_radians().sin(), (10f32).to_radians().cos()];
        assert!(matches!(disturbance(&p, &VehicleState { rot: yaw20, ..p }), Some(WakeReason::Turned(d)) if (d - 20.0).abs() < 0.1));
        assert_eq!(disturbance(&p, &VehicleState { health: p.health - 40, ..p }), Some(WakeReason::Damaged { from: 1000, to: 960 }));
        assert_eq!(disturbance(&p, &VehicleState { health: p.health - 5, ..p }), None, "noise");
        assert_eq!(disturbance(&p, &VehicleState { health: p.health - WAKE_HEALTH, ..p }), Some(WakeReason::Damaged { from: 1000, to: 990 }), "a change of 10 wakes");
        assert_eq!(disturbance(&p, &VehicleState { health: p.health - WAKE_HEALTH + 1, ..p }), None, "9 does not");
        assert_eq!(disturbance(&p, &VehicleState { doors_open: vdoor::TRUNK, ..p }), Some(WakeReason::DoorsOrLights));
        assert_eq!(disturbance(&p, &VehicleState { flags: vflag::LIGHTS, ..p }), Some(WakeReason::DoorsOrLights));
        assert_eq!(disturbance(&p, &VehicleState { flags: vflag::INDICATOR_LEFT, ..p }), None, "blinkers are not compared");

        let t0 = Instant::now();
        let mut c = LooseCar::awake(1, 0x10, 1, false, t0);
        let _ = c.step(&p, false, t0);
        assert_eq!(c.step(&p, false, t0 + PARK_SETTLE), LooseStep::Park("settled"));
        assert_eq!(c.step(&p, true, t0 + PARK_SETTLE * 2), LooseStep::Wake(WakeReason::SomeoneAtTheWheel));
        assert!(!c.is_parked(), "awake again: sent until it settles");
        // The parked pose carries no motion, controls or radio.
        let moving = VehicleState { ang_vel: [0.0, 0.0, 1.0], ..st([0.0; 3], 3.0) };
        let pose = parked_pose(&moving);
        assert_eq!((pose.lin_vel, pose.ang_vel, pose.radio), ([0.0; 3], [0.0; 3], None));
    }

    #[test]
    fn a_pushed_copy_is_ours_to_wake_only_when_near_and_not_just_spawned() {
        assert!(copy_wake_due(1.0, COPY_WAKE_AFTER_SPAWN, 5.0));
        assert!(!copy_wake_due(0.6, Duration::from_secs(60), 5.0), "resting band");
        assert!(!copy_wake_due(2.0, Duration::from_secs(1), 5.0), "just spawned, still being placed");
        assert!(!copy_wake_due(2.0, Duration::from_secs(60), COPY_WAKE_NEAR_M + 1.0), "someone else pushed it");
        assert!(!copy_wake_due(f32::NAN, Duration::from_secs(60), 1.0));
    }
}
