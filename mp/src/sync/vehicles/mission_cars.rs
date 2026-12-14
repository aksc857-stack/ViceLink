// SPDX-License-Identifier: GPL-3.0-or-later
//! One mission car for everyone (0.19.1, thanks to LimeColobus).
//!
//! In Co-op each game runs its own copy of a story mission, so a mission's car, boat, plane or
//! helicopter was there twice for a follower: its own, and the copy of the zone owner's. The owner
//! marks its mission cars ([`vflag::MISSION`], `world_cars`). A follower on its own mission finds
//! its own mission car of the same model near such a copy and keeps it as a hidden twin:
//! invisible, no collision, frozen, invincible, its crew invisible, and placed on the copy every
//! frame, so its mission script still has the car where everyone sees it. When the owner's car is
//! wrecked, the twin is blown up too, so the follower's mission goes on. The car we sit in is
//! never hidden.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use vicelink_game::entity::{GameThread, ScriptHandle, get_script_handle};
use vicelink_game::natives::{self, Arg, rva};
use vicelink_game::population::{AmbientCandidate, POPTYPE_MISSION};
use vicelink_game::rva::RvaTable;
use vicelink_game::vehicle::{ReadVehicleOptions, read_vehicle};
use vicelink_mp_proto::vflag;

use super::VehiclesModule;
use crate::logger::LogHandle;
use crate::sync::world;

/// Our mission car must be this close to the owner's copy to be its twin.
pub const PAIR_M: f32 = 250.0;
const SCAN_INTERVAL: Duration = Duration::from_secs(1);

pub(super) struct Twin {
    own: u64,
    handle: ScriptHandle,
    crew: Vec<ScriptHandle>,
    blown: bool,
}

#[derive(Default)]
pub(super) struct MissionCars {
    /// Owner's copy net id -> our hidden car.
    twins: HashMap<u32, Twin>,
    next_scan: Option<Instant>,
    cands: Vec<AmbientCandidate>,
}

impl MissionCars {
    /// `entity` is one of our hidden cars (never shared as a street car).
    pub(super) fn is_twin(&self, entity: u64) -> bool {
        self.twins.values().any(|t| t.own == entity)
    }
}

/// A copy the owner marked as a mission car: (net id, model, pos, wrecked).
type Marked = (u32, u64, [f32; 3], bool);

fn wrecked(flags: u16) -> bool {
    flags & (vflag::WRECKED | vflag::DESTROYED) == vflag::WRECKED | vflag::DESTROYED
}

fn dist(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

fn call(gt: &GameThread, base: u64, rvas: &RvaTable, key: &str, fallback: u64, args: &[Arg]) {
    let _ = natives::call(gt, base, rvas.get(key).unwrap_or(fallback), args);
}

fn set_visible(gt: &GameThread, base: u64, rvas: &RvaTable, h: ScriptHandle, on: bool) {
    call(gt, base, rvas, "native.set_entity_visible", rva::SET_ENTITY_VISIBLE, &[Arg::Handle(h), Arg::Bool(on), Arg::Bool(false)]);
}

/// Hidden twin (`hidden`) or back to a normal car.
fn hide_car(gt: &GameThread, base: u64, rvas: &RvaTable, h: ScriptHandle, hidden: bool) {
    set_visible(gt, base, rvas, h, !hidden);
    call(gt, base, rvas, "native.set_entity_collision", rva::SET_ENTITY_COLLISION, &[Arg::Handle(h), Arg::Bool(!hidden), Arg::Bool(!hidden), Arg::Bool(false)]);
    call(gt, base, rvas, "native.freeze_entity_position", rva::FREEZE_ENTITY_POSITION, &[Arg::Handle(h), Arg::Bool(hidden)]);
    call(gt, base, rvas, "native.set_entity_invincible", rva::SET_ENTITY_INVINCIBLE, &[Arg::Handle(h), Arg::Bool(hidden)]);
}

impl VehiclesModule {
    /// The people in `entity` now, as script handles.
    fn mission_car_crew(&self, gt: &GameThread, base: u64, rvas: &RvaTable, entity: u64) -> Vec<ScriptHandle> {
        let vslab = self.pools.vehicles.as_ref().map(|p| p.slab);
        let pslab = self.pools.peds.as_ref().map(|p| p.slab);
        let Some(snap) = read_vehicle(gt, base, rvas, vslab.as_ref(), pslab.as_ref(), entity, &ReadVehicleOptions::post_exit(None)) else {
            return Vec::new();
        };
        snap.seats.occupants.iter().flatten().filter_map(|&p| get_script_handle(gt, base, rvas, p)).collect()
    }

    fn release_twin(&mut self, gt: &GameThread, base: u64, rvas: &RvaTable, net_id: u32, why: &str, logger: Option<&LogHandle>) {
        let Some(t) = self.mission_cars.twins.remove(&net_id) else { return };
        // A blown twin stays hidden: the owner's wreck is the one everyone saw.
        if !t.blown {
            hide_car(gt, base, rvas, t.handle, false);
            for &p in &t.crew {
                set_visible(gt, base, rvas, p, true);
            }
        }
        self.log_info(logger, format!("[mission_cars] our mission car for copy {net_id:#x} shown again ({why})"));
    }

    /// Follower side, every game tick (after the copies were driven).
    pub(super) fn step_mission_cars_game(&mut self, gt: &GameThread, base: u64, rvas: &RvaTable, local_vehicle: u64, now: Instant, logger: Option<&LogHandle>) {
        let marked: Vec<Marked> = if crate::coop::sharing_mission() {
            self.remotes
                .values()
                .filter_map(|rv| {
                    let l = rv.buffer.latest()?;
                    (l.state.flags & vflag::MISSION != 0).then(|| (rv.net_id, rv.model, l.state.pos, wrecked(l.state.flags)))
                })
                .collect()
        } else {
            Vec::new()
        };
        let vslab = self.pools.vehicles.as_ref().map(|p| p.slab);

        let stale: Vec<(u32, &str)> = self
            .mission_cars
            .twins
            .iter()
            .filter_map(|(&id, t)| {
                if !marked.iter().any(|m| m.0 == id) {
                    Some((id, "the copy is gone or no longer a mission car"))
                } else if t.own == local_vehicle {
                    Some((id, "we sit in it"))
                } else if vslab.as_ref().is_some_and(|s| s.slot_if_live(t.own as usize, None).is_none()) {
                    Some((id, "removed by our mission"))
                } else {
                    None
                }
            })
            .collect();
        for (id, why) in stale {
            self.release_twin(gt, base, rvas, id, why, logger);
        }

        // Keep each twin on its copy; blow it up with the owner's car.
        for m in &marked {
            let Some(t) = self.mission_cars.twins.get_mut(&m.0) else { continue };
            if t.blown {
                continue;
            }
            if m.3 {
                t.blown = true;
                call(gt, base, rvas, "native.set_entity_invincible", rva::SET_ENTITY_INVINCIBLE, &[Arg::Handle(t.handle), Arg::Bool(false)]);
                let f = rvas.get("native.explode_vehicle").unwrap_or(rva::EXPLODE_VEHICLE);
                let ok = natives::call(gt, base, f, &[Arg::Handle(t.handle), Arg::Bool(true), Arg::Bool(false), Arg::NoEntity]).is_some();
                let id = m.0;
                self.log_info(logger, format!("[mission_cars] copy {id:#x} was wrecked by its owner: ours too (ok={ok})"));
            } else {
                call(
                    gt,
                    base,
                    rvas,
                    "native.set_entity_coords_no_offset",
                    rva::SET_ENTITY_COORDS_NO_OFFSET,
                    &[Arg::Handle(t.handle), Arg::Vec3(m.2), Arg::Bool(true), Arg::Bool(true), Arg::Bool(false), Arg::F32(-1.0)],
                );
            }
        }

        if marked.is_empty() || self.mission_cars.next_scan.is_some_and(|t| now < t) {
            return;
        }
        self.mission_cars.next_scan = Some(now + SCAN_INTERVAL);
        let Some(vslab) = vslab else { return };

        // Crew: people who got in are hidden, people who got out are shown.
        let ids: Vec<(u32, u64)> = self.mission_cars.twins.iter().filter(|(_, t)| !t.blown).map(|(&id, t)| (id, t.own)).collect();
        for (id, own) in ids {
            let crew = self.mission_car_crew(gt, base, rvas, own);
            let Some(t) = self.mission_cars.twins.get_mut(&id) else { continue };
            for &p in t.crew.iter().filter(|p| !crew.contains(p)) {
                set_visible(gt, base, rvas, p, true);
            }
            for &p in &crew {
                set_visible(gt, base, rvas, p, false);
            }
            t.crew = crew;
        }

        // Pair copies that have no twin yet with our nearest mission car of the same model.
        let copies: Vec<u64> = world::with_world(|w| w.vehicle_copies.values().map(|c| c.entity).filter(|&e| e != 0).collect());
        for &(net_id, model, pos, is_wrecked) in &marked {
            if is_wrecked || self.mission_cars.twins.contains_key(&net_id) {
                continue;
            }
            let taken: Vec<u64> = self.mission_cars.twins.values().map(|t| t.own).collect();
            let mut cands = std::mem::take(&mut self.mission_cars.cands);
            let mut cursor = 0usize;
            vicelink_game::population::scan_candidates_of(
                &vslab,
                &mut cursor,
                vslab.max_count,
                32,
                pos,
                PAIR_M,
                rvas,
                |_, e| e == local_vehicle || copies.contains(&e) || self.known_remote_copies.contains_key(&e) || taken.contains(&e),
                |pop| pop == POPTYPE_MISSION,
                &mut cands,
            );
            cands.sort_by(|a, b| dist(a.pos, pos).total_cmp(&dist(b.pos, pos)));
            let pslab = self.pools.peds.as_ref().map(|p| p.slab);
            let found = cands.iter().find(|c| {
                read_vehicle(gt, base, rvas, Some(&vslab), pslab.as_ref(), c.entity, &ReadVehicleOptions::post_exit(None))
                    .is_some_and(|s| s.model == model)
            });
            if let Some(c) = found
                && let Some(handle) = get_script_handle(gt, base, rvas, c.entity)
            {
                let own = c.entity;
                let d = dist(c.pos, pos);
                hide_car(gt, base, rvas, handle, true);
                let crew = self.mission_car_crew(gt, base, rvas, own);
                for &p in &crew {
                    set_visible(gt, base, rvas, p, false);
                }
                self.mission_cars.twins.insert(net_id, Twin { own, handle, crew, blown: false });
                self.log_info(
                    logger,
                    format!("[mission_cars] our mission car model={model:#x} ({d:.0} m away) hidden: copy {net_id:#x} is the one everyone sees"),
                );
            }
            self.mission_cars.cands = cands;
        }
    }

    /// Session end: every twin back to a normal car.
    pub(super) fn release_mission_cars(&mut self, gt: &GameThread, base: u64, rvas: &RvaTable, logger: Option<&LogHandle>) {
        let ids: Vec<u32> = self.mission_cars.twins.keys().copied().collect();
        for id in ids {
            self.release_twin(gt, base, rvas, id, "session ended", logger);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_real_wreck_blows_the_twin() {
        assert!(wrecked(vflag::WRECKED | vflag::DESTROYED | vflag::MISSION));
        assert!(!wrecked(vflag::WRECKED | vflag::MISSION), "a wrecked flag alone was a sound jet ski once");
        assert!(!wrecked(vflag::MISSION));
    }
}
