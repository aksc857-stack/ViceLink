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
use vicelink_game::mem::veh_read;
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
const GET_MOD_SLOTS_FOR_VEHICLE: u64 = 0x04A8_45C0;
const GET_MOD_ITEMS_IN_SLOT_ON_VEHICLE: u64 = 0x04A8_4490;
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

/// Reads a game script array (`count` at +0x08, stride at +0x10, `u32` items from +0x28).
fn read_u32_array(arr: u64, max: u32) -> Vec<u32> {
    if (arr as usize) < vicelink_game::mem::USER_MIN_ADDR {
        return Vec::new();
    }
    let (Some(count), Some(stride)) = (veh_read::<u32>((arr + 0x08) as usize), veh_read::<u32>((arr + 0x10) as usize)) else {
        return Vec::new();
    };
    if count == 0 || count > max || stride != 4 {
        return Vec::new();
    }
    (0..u64::from(count)).filter_map(|i| veh_read::<u32>((arr + 0x28 + i * 4) as usize)).filter(|&h| h != 0).collect()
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
                let slots = if at_wheel { self.read_tune(gt, base, rvas, veh) } else { Vec::new() };
                if !at_wheel {
                    push(ToastKind::Warn, "Sit at the wheel to tune", now);
                }
                self.log_info(logger, format!("[free_tools] tune: {} slots, {} parts", slots.len(), slots.iter().map(|s| s.items.len()).sum::<usize>()));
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
            self.log_info(logger, format!("[free_tools] in the spawned car {entity:#x}"));
            push(ToastKind::Info, format!("{name} is here"), now);
        } else if tries < 30 {
            self.garage.seat = Some((entity, model, looks, tries + 1));
        } else {
            self.log_info(logger, format!("[free_tools] could not seat us in {entity:#x}; it stays parked"));
        }
    }

    fn read_tune(&self, gt: &GameThread, base: u64, rvas: &RvaTable, veh: u64) -> Vec<TuneSlot> {
        let Some(h) = get_script_handle(gt, base, rvas, veh) else { return Vec::new() };
        let mut arr = 0u64;
        let _ = natives::call(gt, base, rvas.get("native._get_mod_slots_for_vehicle").unwrap_or(GET_MOD_SLOTS_FOR_VEHICLE), &[Arg::Handle(h), Arg::U64(&raw mut arr as u64)]);
        let slab = self.pools.vehicles.as_ref().map(|p| &p.slab);
        let fitted = read_vehicle_looks(gt, base, rvas, slab, veh).unwrap_or_default();
        read_u32_array(arr, MAX_SLOTS)
            .into_iter()
            .filter_map(|slot| {
                let mut items_arr = 0u64;
                let _ = natives::call(
                    gt,
                    base,
                    rvas.get("native._get_mod_items_in_slot_on_vehicle").unwrap_or(GET_MOD_ITEMS_IN_SLOT_ON_VEHICLE),
                    &[Arg::Handle(h), Arg::U32(slot), Arg::U64(&raw mut items_arr as u64)],
                );
                let items = read_u32_array(items_arr, MAX_SLOT_ITEMS);
                let current = fitted.parts.iter().find(|p| p.0 == slot).and_then(|p| items.iter().position(|&i| i == p.1));
                (items.len() > 1).then_some(TuneSlot { slot, items, current })
            })
            .collect()
    }
}
