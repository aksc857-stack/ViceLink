// SPDX-License-Identifier: GPL-3.0-or-later
//! Free tools, cars (0.19.0): spawn a car from the list or a saved one (with every part),
//! save the car we sit in, repair it, and tune it slot by slot.
//!
//! Spawning uses the same spawner as player-car copies (`submit_vehicle_create`, falling back to
//! `spawn_cheat_vehicle`) under the tag [`PERSONAL_TAG`], which never meets a copy's net id. The
//! finished car is ours: we are warped into the driver seat and it is sent to the others like any
//! car we drive. One personal car at a time: the previous one is let go.
//!
//! Tuning reads the parts the game offers for each slot of this car
//! (`_GET_MOD_SLOTS_FOR_VEHICLE` / `_GET_MOD_ITEMS_IN_SLOT_ON_VEHICLE`, signatures read in the exe
//! and the same as VISE documents), and fits one through the proven looks path.

use std::time::{Duration, Instant};

use vicelink_game::entity::{GameThread, get_script_handle};
use vicelink_game::natives::{self, Arg, rva};
use vicelink_game::ped::PedContext;
use vicelink_game::rva::RvaTable;
use vicelink_game::vehicle::math::quat_from_heading_deg;
use vicelink_game::vehicle::{
    MAX_VEHICLE_LOOKS_PARTS, SpawnPurpose, SpawnResult, VehicleLooks, apply_vehicle_looks_detailed,
    read_vehicle_looks, spawn_vehicle_copy,
};

use super::{LocalVehicleInput, VehiclesModule};
use crate::free_tools::{self as ft, CarReq, SavedCar, TuneSlot};
use crate::logger::LogHandle;
use crate::toasts::{ToastKind, push};

/// Spawner tag of our own car (copies use net ids below 2^32).
pub const PERSONAL_TAG: u64 = 0x5645_4C49_0000_0001;
const SPAWN_TIMEOUT: Duration = Duration::from_secs(15);
const SET_VEHICLE_FIXED: u64 = 0x04A9_3300;
const SET_VEHICLE_ON_GROUND_PROPERLY: u64 = 0x04A9_4020;
/// Cars of the same model read per Tune read.
const TUNE_LEARN_CARS: usize = 24;

/// Parts seen per car model, per slot, in the order seen (this session).
static TUNE_SEEN: std::sync::Mutex<std::collections::BTreeMap<u64, std::collections::BTreeMap<u32, Vec<u32>>>> = std::sync::Mutex::new(std::collections::BTreeMap::new());

/// Remembers the fitted `parts` (0 is an empty slot, not a part).
fn learn_parts(book: &mut std::collections::BTreeMap<u32, Vec<u32>>, parts: &[(u32, u32)]) {
    for &(slot, item) in parts {
        let items = book.entry(slot).or_default();
        if item != 0 && !items.contains(&item) && items.len() < MAX_SLOT_ITEMS as usize {
            items.push(item);
        }
    }
}

/// The slots with a choice (two parts or more seen), with what the car has now.
fn tune_slots_from(book: &std::collections::BTreeMap<u32, Vec<u32>>, fitted: &[(u32, u32)]) -> Vec<TuneSlot> {
    book.iter()
        .take(MAX_SLOTS as usize)
        .filter(|(_, items)| items.len() > 1)
        .map(|(&slot, items)| TuneSlot { slot, items: items.clone(), current: fitted.iter().find(|p| p.0 == slot).and_then(|p| items.iter().position(|&i| i == p.1)) })
        .collect()
}
/// What the last kit read found `(slots, parts)`, for the log line after it.
static LAST_KIT: std::sync::Mutex<(usize, usize)> = std::sync::Mutex::new((0, 0));
fn note_kit(slots: usize, parts: usize) {
    *LAST_KIT.lock().unwrap_or_else(|e| e.into_inner()) = (slots, parts);
}

/// Most parts one slot lists (a broken array never floods the menu).
const MAX_SLOT_ITEMS: u32 = 400;
const MAX_SLOTS: u32 = 64;

#[derive(Default)]
pub(super) struct Garage {
    /// Waiting for the spawner: what we asked for and when.
    pending: Option<(u64, Option<VehicleLooks>, Instant)>,
    /// Spawned, not yet sat in: the car and its parts to fit.
    seat: Option<(u64, u64, Option<VehicleLooks>, u8)>,
    /// Our current spawned car.
    personal: u64,
}

impl VehiclesModule {
    /// One car request per frame, plus the spawn that is under way.
    pub(super) fn step_garage_game(&mut self, gt: &GameThread, base: u64, rvas: &RvaTable, input: &LocalVehicleInput, now: Instant, logger: Option<&LogHandle>) {
        self.garage_seat(gt, base, rvas, input, now, logger);
        if let Some((model, _, since)) = self.garage.pending
            && now.saturating_duration_since(since) > SPAWN_TIMEOUT
        {
            self.garage.pending = None;
            self.log_info(logger, format!("[free_tools] car {model:#x}: no car after {SPAWN_TIMEOUT:?}"));
            push(ToastKind::Warn, "The car did not come: try again", now);
        }
        if self.garage.pending.is_some() || self.garage.seat.is_some() {
            return;
        }
        let Some(req) = ft::take_car() else { return };
        let veh = input.vehicle_entity;
        let at_wheel = veh != 0 && input.seat == Some(0);
        match req {
            CarReq::Spawn(model) => self.garage_spawn(gt, base, rvas, input, model, None, now, logger),
            CarReq::SpawnSaved(i) => match ft::saved_cars().get(i) {
                Some(c) => {
                    let looks = VehicleLooks { kit: c.kit, preset: c.preset, parts: c.parts.clone(), parts_complete: true, extras_mask: None, dirt_level: None };
                    self.garage_spawn(gt, base, rvas, input, c.model, Some(looks), now, logger);
                }
                None => push(ToastKind::Warn, "That saved car is gone", now),
            },
            CarReq::SaveCurrent => {
                if veh == 0 || input.vehicle_model == 0 {
                    push(ToastKind::Warn, "Get in a car first", now);
                    return;
                }
                let slab = self.pools.vehicles.as_ref().map(|p| &p.slab);
                let looks = read_vehicle_looks(gt, base, rvas, slab, veh).unwrap_or_default();
                let name = crate::cars_table::name_of(input.vehicle_model).map_or_else(|| format!("Car {:08X}", input.vehicle_model as u32), str::to_owned);
                let n = looks.parts.len();
                ft::save_car(SavedCar { name: name.clone(), model: input.vehicle_model, kit: looks.kit, preset: looks.preset, parts: looks.parts });
                self.log_info(logger, format!("[free_tools] saved {name} ({:#x}) with {n} parts", input.vehicle_model));
                push(ToastKind::Info, format!("Saved {name} with {n} parts"), now);
            }
            CarReq::Repair => {
                let Some(h) = (veh != 0).then(|| get_script_handle(gt, base, rvas, veh)).flatten() else {
                    push(ToastKind::Warn, "Get in a car first", now);
                    return;
                };
                let ok = natives::call(gt, base, rvas.get("native.set_vehicle_fixed").unwrap_or(SET_VEHICLE_FIXED), &[Arg::Handle(h)]).is_some();
                self.log_info(logger, format!("[free_tools] repair {veh:#x}: called={ok}"));
                push(ToastKind::Info, if ok { "Car repaired" } else { "Repair failed" }, now);
            }
            CarReq::ReadTune => {
                let slots: Vec<TuneSlot> = if at_wheel { self.read_tune(gt, base, rvas, veh, input.vehicle_model) } else { Vec::new() };
                if !at_wheel {
                    push(ToastKind::Warn, "Sit at the wheel to tune", now);
                } else if slots.is_empty() {
                    push(ToastKind::Info, "This car has no parts to change", now);
                }
                let (ks, kp) = *LAST_KIT.lock().unwrap_or_else(|e| e.into_inner());
                self.log_info(logger, format!("[free_tools] tune: {} slots, {} parts (the car's kit: {ks} slots, {kp} parts)", slots.len(), slots.iter().map(|s| s.items.len()).sum::<usize>()));
                ft::set_tune_slots(slots);
            }
            CarReq::Tune { slot, item } => {
                if !at_wheel {
                    push(ToastKind::Warn, "Sit at the wheel to tune", now);
                    return;
                }
                let slab = self.pools.vehicles.as_ref().map(|p| &p.slab);
                let mut want = read_vehicle_looks(gt, base, rvas, slab, veh).unwrap_or_default();
                want.parts.retain(|&(s, _)| s != slot);
                if item != 0 && want.parts.len() < MAX_VEHICLE_LOOKS_PARTS {
                    want.parts.push((slot, item));
                }
                want.parts_complete = true;
                let outcome = apply_vehicle_looks_detailed(gt, base, rvas, slab, veh, input.vehicle_model, &want, false);
                // Others see it with the next looks poll of our car (the tracker sends changes).
                self.log_info(logger, format!("[free_tools] tune slot {slot:#x} -> {item:#x}: {outcome:?}"));
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn garage_spawn(&mut self, gt: &GameThread, base: u64, rvas: &RvaTable, input: &LocalVehicleInput, model: u64, looks: Option<VehicleLooks>, now: Instant, logger: Option<&LogHandle>) {
        if input.local_ped == 0 {
            return;
        }
        let heading = get_script_handle(gt, base, rvas, input.local_ped)
            .and_then(|h| natives::call(gt, base, rvas.get("native.get_entity_heading").unwrap_or(rva::GET_ENTITY_HEADING), &[Arg::Handle(h)]))
            .map_or(0.0, |r| f32::from_bits(r[0] as u32));
        let p = input.local_pos;
        let slab = self.pools.vehicles.as_ref().map(|p| &p.slab);
        let r = spawn_vehicle_copy(gt, base, rvas, slab, &mut self.spawner, PERSONAL_TAG, model, [p[0], p[1], p[2] + 0.5], quat_from_heading_deg(heading), SpawnPurpose::Player);
        let name = crate::cars_table::name_of(model).unwrap_or("car");
        self.log_info(logger, format!("[free_tools] spawn {name} ({model:#x}): {r:?}"));
        match r {
            SpawnResult::SpawnedImmediate { entity, .. } => self.garage.seat = Some((entity, model, looks, 0)),
            SpawnResult::Failed { .. } => push(ToastKind::Warn, format!("{name} can't be spawned now"), now),
            _ => self.garage.pending = Some((model, looks, now)),
        }
    }

    /// The spawner finished our car (`true`: it was ours, not a copy).
    pub(super) fn garage_spawned(&mut self, tag: u64, entity: u64) -> bool {
        if tag != PERSONAL_TAG {
            return false;
        }
        if let Some((model, looks, _)) = self.garage.pending.take() {
            self.garage.seat = Some((entity, model, looks, 0));
        }
        true
    }

    fn garage_seat(&mut self, gt: &GameThread, base: u64, rvas: &RvaTable, input: &LocalVehicleInput, now: Instant, logger: Option<&LogHandle>) {
        let Some((entity, model, looks, tries)) = self.garage.seat.take() else { return };
        let veh_slab = self.pools.vehicles.as_ref().map(|p| p.slab);
        let ped_slab = self.pools.peds.as_ref().map(|p| p.slab);
        let ctx = PedContext::new(base, rvas, ped_slab.as_ref(), veh_slab.as_ref());
        if let Some(l) = &looks {
            let _ = apply_vehicle_looks_detailed(gt, base, rvas, veh_slab.as_ref(), entity, model, l, false);
        }
        if input.vehicle_entity == entity || crate::sync::players::seat::warp_ped_into_vehicle_seat(gt, &ctx, input.local_ped, entity, 0) {
            let old = std::mem::replace(&mut self.garage.personal, entity);
            if old != 0 && old != entity && old != input.vehicle_entity {
                // 0.20.0: through the release queue, which takes our copies out and never
                // deletes a car someone still sits in (retried, then left to the game).
                self.pending_releases.push(super::PendingRelease { entity: old, spawned_here: true, ..Default::default() });
            }
            let name = crate::cars_table::name_of(model).unwrap_or("Your car");
            // 0.20.0 test: the car hung in the air until driven. Slots from the 1.0.2.1 handler:
            // (vehicle[2], bool, i32, bool) -> bool; zeros are the plain call.
            let grounded = get_script_handle(gt, base, rvas, entity).and_then(|h| {
                natives::call(gt, base, SET_VEHICLE_ON_GROUND_PROPERLY, &[Arg::Handle(h), Arg::Bool(false), Arg::I32(0), Arg::Bool(false)]).map(natives::ret_bool)
            });
            self.log_info(logger, format!("[free_tools] in the spawned car {entity:#x}, put on the ground: {grounded:?}"));
            push(ToastKind::Info, format!("{name} is here"), now);
        } else if tries < 30 {
            self.garage.seat = Some((entity, model, looks, tries + 1));
        } else {
            self.log_info(logger, format!("[free_tools] could not seat us in {entity:#x}; it stays parked"));
        }
    }

    /// The parts this car can take, without the game's list natives (they build script arrays
    /// through the running script's allocator and closed the game when called from here, 0.20.0).
    /// As the Z-ROX trainer does: the parts fitted on this car and on cars of the same model
    /// around, read from memory and remembered for the session.
    fn read_tune(&self, gt: &GameThread, base: u64, rvas: &RvaTable, veh: u64, model: u64) -> Vec<TuneSlot> {
        let slab = self.pools.vehicles.as_ref().map(|p| &p.slab);
        let fitted = read_vehicle_looks(gt, base, rvas, slab, veh).unwrap_or_default();
        let others: Vec<VehicleLooks> = self
            .pools
            .vehicles
            .as_ref()
            .map(|p| p.iter_live().filter(|e| e.model_hash64 == model && e.ptr as u64 != veh).take(TUNE_LEARN_CARS).filter_map(|e| read_vehicle_looks(gt, base, rvas, slab, e.ptr as u64)).collect())
            .unwrap_or_default();
        // 0.20.0 after the test: every part the car's kit lists, read like the game's own list
        // native reads it (memory only); same-model cars around still add what they wear.
        let kit = vicelink_game::vehicle::read::read_kit_parts(gt, base, rvas, slab, veh);
        note_kit(kit.len(), kit.values().map(Vec::len).sum());
        let mut seen = TUNE_SEEN.lock().unwrap_or_else(|e| e.into_inner());
        let book = seen.entry(model).or_default();
        for parts in std::iter::once(&fitted.parts).chain(others.iter().map(|l| &l.parts)) {
            learn_parts(book, parts);
        }
        for (&slot, items) in &kit {
            let parts: Vec<(u32, u32)> = items.iter().map(|&i| (slot, i)).collect();
            learn_parts(book, &parts);
        }
        tune_slots_from(book, &fitted.parts)
    }
}

#[cfg(test)]
mod tune_learn_tests {
    use super::*;

    #[test]
    fn parts_seen_on_same_model_cars_become_choices() {
        let mut book = std::collections::BTreeMap::new();
        learn_parts(&mut book, &[(1, 10), (2, 20), (3, 0)]);
        assert!(tune_slots_from(&book, &[(1, 10)]).is_empty(), "one part each: nothing to choose yet");
        learn_parts(&mut book, &[(1, 11), (2, 20)]);
        learn_parts(&mut book, &[(1, 11)]);
        let slots = tune_slots_from(&book, &[(1, 10), (2, 20)]);
        assert_eq!(slots, vec![TuneSlot { slot: 1, items: vec![10, 11], current: Some(0) }]);
        assert!(book.get(&3).is_some_and(Vec::is_empty), "an empty slot is not a part");
    }
}
