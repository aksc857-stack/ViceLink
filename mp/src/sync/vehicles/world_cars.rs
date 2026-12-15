// SPDX-License-Identifier: GPL-3.0-or-later
//! Shared street cars (0.18.0, `caps::NPC_FULL`). A zone owner with followers shares the cars
//! around it (driven, parked and, on a co-op story mission, the mission's) through the same
//! `VehicleState` / `VehicleLooks` path as player cars, with net ids
//! `(owner << 16) | WORLD_CAR_BIT | counter`. Followers hide their own street cars
//! (`sync::npcs`) and show these as ordinary car copies; the people inside are shared by
//! `sync::npcs` and seated in the copies (`SyncWorld::shared_vehicle_seats`).
//!
//! A shared car is in `local_entity_ids`, so when a follower drives it the owner's real car
//! becomes that follower's copy (the existing takeover), and when the owner drives it, it keeps
//! its id. A car that stops being shared gets a `VehicleRelease` so the copies go at once.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use vicelink_game::entity::GameThread;
use vicelink_game::population::{AmbientCandidate, POPTYPE_MISSION, is_ambient_pop_type, local_player_ped_pos};
use vicelink_game::rva::RvaTable;
use vicelink_game::vehicle::{ReadVehicleOptions, read_vehicle, read_vehicle_looks};
use vicelink_mp_proto::{EventPayload, WORLD_CAR_BIT};

use super::{LocalVehicleRecord, VehiclesModule, game_vehicle_looks_to_proto, snapshot_to_proto_state};
use crate::logger::LogHandle;
use crate::net::OutboundSender;
use crate::sync::world;

/// An owner shares cars this close to it…
pub const WORLD_CAR_RADIUS_M: f32 = 150.0;
/// …and keeps sharing them until they are this far.
pub const WORLD_CAR_KEEP_M: f32 = 170.0;
/// Cars one owner shares at most (16 at 10 Hz: about 16 KB/s to each follower).
pub const MAX_WORLD_CARS: usize = 16;
const SCAN_INTERVAL: Duration = Duration::from_secs(1);
const SEND_INTERVAL: Duration = Duration::from_millis(100);
/// An owner whose followers went keeps sharing this long before it releases its cars: a 1 s
/// zone flip while flying released all 17 cars and the follower re-made 22 (0.20.0 log).
pub const UNSHARE_GRACE: Duration = Duration::from_secs(5);

/// Whether an owner keeps sharing its cars this tick (pure). `role` is `world.zone_sharing`.
/// Following another owner or losing the grant ends at once; "no followers right now" is
/// held for [`UNSHARE_GRACE`] while there are cars to keep (`idle_since` holds the gap start).
fn keep_sharing(granted: bool, role: Option<bool>, has_cars: bool, idle_since: &mut Option<Instant>, now: Instant) -> bool {
    if granted && role == Some(true) {
        *idle_since = None;
        return true;
    }
    if !granted || role == Some(false) || !has_cars {
        *idle_since = None;
        return false;
    }
    now.saturating_duration_since(*idle_since.get_or_insert(now)) < UNSHARE_GRACE
}

#[derive(Clone, Copy, Debug)]
pub(super) struct WorldCar {
    net_id: u32,
    model: u64,
    looks_sent: bool,
    /// A story mission's car (sent with `vflag::MISSION`, 0.19.1).
    mission: bool,
}

#[derive(Default)]
pub(super) struct WorldCars {
    /// The server granted `NPC_SYNC | NPC_FULL` this session.
    pub(super) granted: bool,
    cars: HashMap<u64, WorldCar>,
    counter: u16,
    next_scan: Option<Instant>,
    next_send: Option<Instant>,
    cands: Vec<AmbientCandidate>,
    /// Start of the current "nobody follows" gap (see [`keep_sharing`]).
    idle_since: Option<Instant>,
}

impl WorldCars {
    /// Next world-car id: `(local << 16) | 0x8000 | 1..=0x7FFF`.
    fn alloc(&mut self, local_id: u16) -> u32 {
        self.counter = if self.counter >= 0x7FFF { 1 } else { self.counter + 1 };
        (u32::from(local_id) << 16) | WORLD_CAR_BIT | u32::from(self.counter)
    }

    pub(super) fn reset(&mut self) {
        self.cars.clear();
        self.next_scan = None;
        self.next_send = None;
        self.granted = false;
        self.idle_since = None;
    }
}

fn dist(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

impl VehiclesModule {
    /// Stops sharing `entity`: a `VehicleRelease` when its copies must go, and its id freed.
    fn unshare_world_car(&mut self, entity: u64, release: bool, outbound: &OutboundSender, why: &str, logger: Option<&LogHandle>) {
        let Some(car) = self.world_cars.cars.remove(&entity) else { return };
        if release {
            let _ = outbound.send_reliable_event(EventPayload::VehicleRelease { net_id: car.net_id });
            if self.local_entity_ids.get(&entity).is_some_and(|r| r.net_id == car.net_id) {
                self.local_entity_ids.remove(&entity);
            }
        }
        self.log_info(logger, format!("[world_cars] unshare net_id={:#x} model={:#x} ({why})", car.net_id, car.model));
    }

    /// Owner side, every game tick (after the local car was read).
    pub(super) fn step_world_cars_game(
        &mut self,
        gt: &GameThread,
        base: u64,
        rvas: &RvaTable,
        outbound: &OutboundSender,
        local_vehicle: u64,
        now: Instant,
        logger: Option<&LogHandle>,
    ) {
        let role = world::with_world(|w| w.zone_sharing);
        let held = self.world_cars.idle_since.is_some();
        let has_cars = !self.world_cars.cars.is_empty();
        if !keep_sharing(self.world_cars.granted, role, has_cars, &mut self.world_cars.idle_since, now) {
            if has_cars {
                let why = if held { "nobody followed your zone for 5 s" } else { "nobody follows your zone" };
                let ents: Vec<u64> = self.world_cars.cars.keys().copied().collect();
                for e in ents {
                    self.unshare_world_car(e, true, outbound, why, logger);
                }
                world::with_world(|w| w.shared_vehicle_seats.clear());
            }
            return;
        }
        if !held && self.world_cars.idle_since.is_some() {
            self.log_info(logger, format!("[world_cars] nobody follows your zone: keeping {} cars for {} s", self.world_cars.cars.len(), UNSHARE_GRACE.as_secs()));
        }
        let veh_slab = self.pools.vehicles.as_ref().map(|p| p.slab);
        let ped_slab = self.pools.peds.as_ref().map(|p| p.slab);
        let Some(vslab) = veh_slab else { return };
        let Some((_, center)) = local_player_ped_pos(base, rvas, ped_slab.as_ref()) else { return };

        // Cars that are now a copy (a follower drives it) or ours (we got in): no longer street cars.
        let taken: Vec<(u64, bool)> = self
            .world_cars
            .cars
            .keys()
            .filter_map(|&e| {
                if self.known_remote_copies.contains_key(&e) {
                    Some((e, false))
                } else if e == local_vehicle && local_vehicle != 0 {
                    Some((e, false))
                } else {
                    None
                }
            })
            .collect();
        for (e, release) in taken {
            self.unshare_world_car(e, release, outbound, "a player drives it now", logger);
        }

        if self.world_cars.next_scan.is_none_or(|t| now >= t) {
            self.world_cars.next_scan = Some(now + SCAN_INTERVAL);
            let mission = crate::coop::sharing_mission();
            let copies: Vec<u64> = world::with_world(|w| w.vehicle_copies.values().map(|c| c.entity).filter(|&e| e != 0).collect());
            let mut cands = std::mem::take(&mut self.world_cars.cands);
            let mut cursor = 0usize;
            vicelink_game::population::scan_candidates_of(
                &vslab,
                &mut cursor,
                vslab.max_count,
                96,
                center,
                WORLD_CAR_KEEP_M,
                rvas,
                |_, e| e == local_vehicle || copies.contains(&e) || self.known_remote_copies.contains_key(&e) || self.mission_cars.is_twin(e),
                |pop| is_ambient_pop_type(pop) || (mission && pop == POPTYPE_MISSION),
                &mut cands,
            );
            let gone: Vec<u64> = self.world_cars.cars.keys().copied().filter(|e| !cands.iter().any(|c| c.entity == *e)).collect();
            for e in gone {
                self.unshare_world_car(e, true, outbound, "gone or out of range", logger);
            }
            cands.sort_by(|a, b| dist(a.pos, center).total_cmp(&dist(b.pos, center)));
            for c in &cands {
                if self.world_cars.cars.len() >= MAX_WORLD_CARS {
                    break;
                }
                if dist(c.pos, center) > WORLD_CAR_RADIUS_M || self.world_cars.cars.contains_key(&c.entity) {
                    continue;
                }
                let opts = ReadVehicleOptions::post_exit(None);
                let Some(snap) = read_vehicle(gt, base, rvas, Some(&vslab), ped_slab.as_ref(), c.entity, &opts) else { continue };
                // Trains, bicycles and unknown kinds stay local.
                if snap.model == 0 || matches!(snap.class, vicelink_game::vehicle::VehicleClass::Other) {
                    continue;
                }
                // A car we drove keeps its id; while our parked-car updates still run, they cover it.
                let known = self.local_entity_ids.get(&c.entity).filter(|r| r.model == snap.model).map(|r| r.net_id);
                if known.is_some() && known == self.post_exit_grace.map(|g| g.net_id) {
                    continue;
                }
                let net_id = known.unwrap_or_else(|| self.world_cars.alloc(self.local_player_id));
                self.world_cars.cars.insert(c.entity, WorldCar { net_id, model: snap.model, looks_sent: false, mission: c.pop == POPTYPE_MISSION });
                self.insert_local_entity_record(c.entity, LocalVehicleRecord { entity_id: snap.entity_id, model: snap.model, net_id });
                let p = snap.transform.pos;
                self.log_info(
                    logger,
                    format!("[world_cars] share net_id={net_id:#x} model={:#x} at ({:.1}, {:.1}, {:.1})", snap.model, p[0], p[1], p[2]),
                );
            }
            self.world_cars.cands = cands;
        }

        if self.world_cars.next_send.is_none_or(|t| now >= t) {
            self.world_cars.next_send = Some(now + SEND_INTERVAL);
            let mut seats = HashMap::new();
            let mut lost = Vec::new();
            let cars: Vec<(u64, WorldCar)> = self.world_cars.cars.iter().map(|(&e, &c)| (e, c)).collect();
            for (e, car) in cars {
                // AI drivers' inputs are read from the car itself, as for a player.
                let opts = ReadVehicleOptions { read_driver_inputs: true, ..ReadVehicleOptions::post_exit(None) };
                let Some(snap) = read_vehicle(gt, base, rvas, Some(&vslab), ped_slab.as_ref(), e, &opts) else {
                    lost.push(e);
                    continue;
                };
                if snap.model != car.model {
                    lost.push(e);
                    continue;
                }
                for (seat, ped) in snap.seats.occupants.iter().enumerate() {
                    if let Some(p) = *ped {
                        seats.insert(p, (e, car.net_id, seat as u8));
                    }
                }
                let mut state = snapshot_to_proto_state(&snap, car.net_id, self.local_player_id, None);
                if car.mission {
                    state.flags |= vicelink_mp_proto::vflag::MISSION;
                }
                if state.is_valid() && outbound.send_vehicle_state(state) {
                    self.counters.states_out += 1;
                }
                if self.looks_enabled
                    && !car.looks_sent
                    && let Some(l) = read_vehicle_looks(gt, base, rvas, Some(&vslab), e)
                {
                    let wire = game_vehicle_looks_to_proto(car.net_id, 1, car.model, &l);
                    if outbound.send_reliable_event(EventPayload::VehicleLooks(wire)) {
                        self.counters.looks_sent += 1;
                    }
                }
                if let Some(c) = self.world_cars.cars.get_mut(&e) {
                    c.looks_sent = true;
                }
            }
            for e in lost {
                self.unshare_world_car(e, true, outbound, "removed by the game", logger);
            }
            world::with_world(|w| w.shared_vehicle_seats = seats);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn world_car_ids_carry_the_bit_and_never_meet_player_ids() {
        let mut w = WorldCars::default();
        let a = w.alloc(3);
        assert_eq!(a, (3 << 16) | 0x8001);
        assert!(vicelink_mp_proto::is_world_car(a));
        w.counter = 0x7FFF;
        assert_eq!(w.alloc(3) & 0xFFFF, 0x8001, "wraps inside the world-car range");
        let mut c = 0x7FFFu16;
        let p = super::super::alloc_local_net_id(3, &mut c);
        assert!(!vicelink_mp_proto::is_world_car(p));
        assert_eq!(super::super::alloc_local_net_id(3, &mut c) & 0xFFFF, 1, "player ids wrap before the bit");
    }

    #[test]
    fn a_short_follower_gap_keeps_the_cars_and_a_long_one_releases_them() {
        let t0 = Instant::now();
        let s = Duration::from_millis;
        let mut idle = None;
        assert!(keep_sharing(true, Some(true), true, &mut idle, t0));
        // The 0.20.0 flip: about 1 s without followers, then back.
        assert!(keep_sharing(true, None, true, &mut idle, t0 + s(100)), "gap starts: held");
        assert!(keep_sharing(true, None, true, &mut idle, t0 + s(1100)), "1 s in: still held");
        assert!(keep_sharing(true, Some(true), true, &mut idle, t0 + s(1200)));
        assert_eq!(idle, None, "a follower back ends the gap");
        // A real departure: released once the grace is over, counted from the gap's start.
        assert!(keep_sharing(true, None, true, &mut idle, t0 + s(2000)));
        assert!(keep_sharing(true, None, true, &mut idle, t0 + s(2000) + UNSHARE_GRACE - s(1)));
        assert!(!keep_sharing(true, None, true, &mut idle, t0 + s(2000) + UNSHARE_GRACE));
        // Released (no cars now): nothing to hold, so a lone owner never starts sharing.
        assert!(!keep_sharing(true, None, false, &mut idle, t0 + s(9000)));
        assert_eq!(idle, None, "the next gap starts its own grace");
        // Following another owner or losing the grant ends it at once.
        let mut idle = Some(t0);
        assert!(!keep_sharing(true, Some(false), true, &mut idle, t0 + s(10)));
        let mut idle = Some(t0);
        assert!(!keep_sharing(false, Some(true), true, &mut idle, t0 + s(10)));
    }
}
