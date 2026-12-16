// SPDX-License-Identifier: GPL-3.0-or-later
//! Free tools, cars (0.19.0): spawn a car from the list or a saved one (with every part),
//! save the car we sit in, repair it, and tune it slot by slot.
//!
//! Spawning uses the same spawner as player-car copies (`submit_vehicle_create`, falling back to
//! `spawn_cheat_vehicle`) under the tag [`PERSONAL_TAG`], which never meets a copy's net id. The
//! finished car is ours: we are warped into the driver seat and it is sent to the others like any
//! car we drive. 0.21.0: each player keeps at most [`MAX_SPAWNED_CARS`]; spawning while sitting in
//! one of them replaces it, and Delete This Car removes one (for everyone: `VehicleRelease`, then
//! the release queue, which never deletes a car with someone inside).
//!
//! Tuning reads the parts and factory presets of this car's kit from memory
//! (`vicelink_game::vehicle::kit`) and fits one through the proven looks path, reading every fitted
//! part (0.20.0: reading only the first 64 hid the rest, so a part for a slot past them was never
//! fitted: half the Tune page did nothing). The game fits a part a moment after it is asked, so the
//! car is read again [`TUNE_CHECK_AFTER`] later: a part it did not keep leaves the page.

use std::time::{Duration, Instant};

use vicelink_game::entity::{GameThread, get_script_handle, read_position_in_slab};
use vicelink_game::natives::{self, Arg, rva};
use vicelink_game::ped::PedContext;
use vicelink_game::rva::RvaTable;
use vicelink_game::vehicle::math::quat_from_heading_deg;
use vicelink_game::vehicle::read::read_vehicle_seats;
use vicelink_game::vehicle::{
    SpawnPurpose, SpawnResult, VehicleLooks, VehicleLooksApplyOutcome, apply_vehicle_looks_detailed, call_damage_proof,
    read_vehicle_looks_all, spawn_vehicle_copy,
};

use super::{LocalVehicleInput, VehiclesModule};
use crate::free_tools::{self as ft, CarReq, SavedCar, TuneSlot};
use crate::logger::LogHandle;
use crate::net::OutboundSender;
use crate::toasts::{ToastKind, push};
use vicelink_mp_proto::EventPayload;

/// Most cars one player keeps spawned with the Tools: a new one past it deletes the oldest empty one.
pub const MAX_SPAWNED_CARS: usize = 3;
/// On foot, Delete This Car takes our last spawned car only this close (m).
const DELETE_NEAR_M: f32 = 50.0;
/// A car to delete that we still sit in: how long we wait for us to get out before giving up.
const DELETE_WAIT: Duration = Duration::from_secs(5);
const SOMEONE_INSIDE: &str = "Someone else is in that car: it can't be deleted";

/// One of our spawned cars as it is now (oldest first in the list).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct OwnCar {
    entity: u64,
    /// Anyone but us sits in it (a player's copy or any other ped).
    others_inside: bool,
}

/// What a spawn does to the cars we have.
#[derive(Debug, PartialEq, Eq)]
struct SpawnPlan {
    /// The car we sit in, deleted once we are in the new one.
    replace: Option<u64>,
    /// Oldest empty cars deleted now to stay within [`MAX_SPAWNED_CARS`].
    evict: Vec<u64>,
}

/// The plan for one more spawned car while we sit in `current` (0 on foot); `None`: refused, the
/// cap is reached and no car can go (someone sits in each).
fn plan_spawn(cars: &[OwnCar], current: u64) -> Option<SpawnPlan> {
    let replace = cars.iter().find(|c| current != 0 && c.entity == current && !c.others_inside).map(|c| c.entity);
    let need = (cars.len() - usize::from(replace.is_some()) + 1).saturating_sub(MAX_SPAWNED_CARS);
    let evict: Vec<u64> = cars.iter().filter(|c| !c.others_inside && c.entity != current).take(need).map(|c| c.entity).collect();
    (evict.len() == need).then_some(SpawnPlan { replace, evict })
}

/// What a spawn does with the car we are in (0.22.1: before, only a car spawned with the Tools
/// was replaced; in any other car the new one came on top of it and both jumped).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InCar {
    /// On foot: the new car comes where we stand.
    OnFoot,
    /// The car we drive goes once we sit in the new one (`own`: one we spawned with the Tools).
    Replace { own: bool },
}

/// The verdict for the car we sit in: replaced, or the reason the spawn is refused.
fn in_car_verdict(veh: u64, seat: Option<u8>, player_copy: bool, others_inside: bool, own: bool, coop: bool) -> Result<InCar, &'static str> {
    if veh == 0 {
        return Ok(InCar::OnFoot);
    }
    if seat != Some(0) {
        return Err("You are not driving this car: get out first, or take the wheel");
    }
    if player_copy {
        return Err("This car belongs to another player: get out first");
    }
    if others_inside {
        return Err("Someone else is in this car: get out first");
    }
    if coop && !own {
        // A story car may belong to a mission.
        return Err("In Co-op Story only a car you spawned is replaced: get out first");
    }
    Ok(InCar::Replace { own })
}

/// The car Delete This Car takes: the one we sit in, or on foot our last spawned one when it is
/// `last_dist_m` (unknown: too far) within [`DELETE_NEAR_M`]. Only our own spawned cars, and
/// never one with someone else inside.
fn delete_target(cars: &[OwnCar], current: u64, last_dist_m: Option<f32>) -> Result<u64, &'static str> {
    let car = if current != 0 {
        cars.iter().find(|c| c.entity == current).ok_or("Only a car you spawned with the Tools can be deleted")?
    } else {
        let car = cars.last().ok_or("You have no spawned car to delete")?;
        if !last_dist_m.is_some_and(|d| d <= DELETE_NEAR_M) {
            return Err("Your last spawned car is over 50 m away");
        }
        car
    };
    if car.others_inside { Err(SOMEONE_INSIDE) } else { Ok(car.entity) }
}

/// A car of ours to delete once we are out of it.
#[derive(Clone, Copy, Debug)]
struct Deleting {
    entity: u64,
    /// Given up (car kept) if we are still in it then.
    until: Instant,
    /// When we are taken out at once if the get-out animation has not done it.
    eject_at: Option<Instant>,
    /// Delete This Car (a toast says how it went); `false`: the car a spawn replaced.
    asked: bool,
    /// One we spawned with the Tools (a street car we drove is not in that list).
    own: bool,
}

/// Spawner tag of our own car (copies use net ids below 2^32).
pub const PERSONAL_TAG: u64 = 0x5645_4C49_0000_0001;
const SPAWN_TIMEOUT: Duration = Duration::from_secs(15);
const SET_VEHICLE_FIXED: u64 = 0x04A9_3300;
const SET_VEHICLE_ON_GROUND_PROPERLY: u64 = 0x04A9_4020;
/// `MISC::GET_MODEL_DIMENSIONS(u64 model hash, *min, *max)`: the handler (1.0.2.1) looks the model
/// up by the full 64-bit hash (`0xBF810`) and copies its box with `vmovaps` (16-byte aligned
/// buffers); an unknown model writes nothing.
const GET_MODEL_DIMENSIONS: u64 = 0x03E8_67B0;
/// How far below the player the ground is looked for.
const GROUND_PROBE_M: f32 = 5.0;
/// Old spawn height over the player's position, kept when the ground or the car's size is unknown.
const SPAWN_FALLBACK_UP_M: f32 = 0.5;
/// Gap left under the wheels so the car settles instead of starting inside the road.
const SPAWN_CLEARANCE_M: f32 = 0.05;

/// Height of the car's origin at spawn: on the `ground` with its lowest point (`min_z`, model box,
/// below the origin) just above it. The reason when either is unknown.
fn spawn_z_on_ground(ground: Option<f32>, min_z: Option<f32>) -> Result<f32, &'static str> {
    let ground = ground.filter(|g| g.is_finite()).ok_or("no ground under the player")?;
    let min_z = min_z.filter(|m| m.is_finite() && (-4.0..0.0).contains(m)).ok_or("car size unknown")?;
    Ok(ground - min_z + SPAWN_CLEARANCE_M)
}
/// Cars of the same model read per Tune read.
const TUNE_LEARN_CARS: usize = 24;
/// When a tuned car is read again. The 0.20.0 log: every part the game took (`items_added: 1`)
/// was still missing on the read right after it (`remaining_missing: 1`), yet showed on the car.
const TUNE_CHECK_AFTER: Duration = Duration::from_millis(1500);
/// A spawned saved car is fitted again while parts are missing, once a second, this many times.
const SETTLE_TRIES: u8 = 3;
const SETTLE_EVERY: Duration = Duration::from_secs(1);

/// Parts seen per car model, per slot, in the order seen (this session).
static TUNE_SEEN: std::sync::Mutex<std::collections::BTreeMap<u64, std::collections::BTreeMap<u32, Vec<u32>>>> = std::sync::Mutex::new(std::collections::BTreeMap::new());

/// Parts a car of this model did not keep (this session): left off the Tune page.
static TUNE_REFUSED: std::sync::Mutex<std::collections::BTreeSet<(u64, u32)>> = std::sync::Mutex::new(std::collections::BTreeSet::new());

/// Remembers the fitted `parts` (0 is an empty slot, not a part).
fn learn_parts(book: &mut std::collections::BTreeMap<u32, Vec<u32>>, parts: &[(u32, u32)]) {
    for &(slot, item) in parts {
        let items = book.entry(slot).or_default();
        if item != 0 && !items.contains(&item) && items.len() < MAX_SLOT_ITEMS as usize {
            items.push(item);
        }
    }
}

/// The slots with something to change, with what the car has now: named slots first (by name),
/// then the rest. A slot whose one part is fitted and was also there at first (`stock`) has none.
fn tune_slots_from(book: &std::collections::BTreeMap<u32, Vec<u32>>, fitted: &[(u32, u32)], stock: &[(u32, u32)]) -> Vec<TuneSlot> {
    let in_slot = |parts: &[(u32, u32)], slot: u32| parts.iter().filter(|p| p.0 == slot).map(|p| p.1).collect::<Vec<_>>();
    let mut out: Vec<TuneSlot> = book
        .iter()
        .filter(|&(&slot, items)| items.len() > 1 || (items.len() == 1 && (in_slot(fitted, slot) != *items || in_slot(stock, slot) != *items)))
        .take(MAX_SLOTS as usize)
        .map(|(&slot, items)| TuneSlot { slot, items: items.clone(), current: fitted.iter().find(|p| p.0 == slot).and_then(|p| items.iter().position(|&i| i == p.1)) })
        .collect();
    out.sort_by_key(|t| (ft::slot_known_name(t.slot).is_none(), ft::slot_known_name(t.slot), t.slot));
    out
}

/// The parts `want` gets for `slot`: `item`, or with 0 what the car had there at first (`stock`).
fn tuned_parts(have: &[(u32, u32)], slot: u32, item: u32, stock: &[(u32, u32)]) -> Vec<(u32, u32)> {
    let mut parts: Vec<(u32, u32)> = have.iter().copied().filter(|p| p.0 != slot).collect();
    if item != 0 {
        parts.push((slot, item));
    } else {
        parts.extend(stock.iter().copied().filter(|p| p.0 == slot));
    }
    parts
}
/// What the last kit read found `(slots listed, slots with parts, parts)`, for the log line after it.
static LAST_KIT: std::sync::Mutex<(usize, usize, usize)> = std::sync::Mutex::new((0, 0, 0));
fn note_kit(kit: &std::collections::BTreeMap<u32, Vec<u32>>) {
    *LAST_KIT.lock().unwrap_or_else(|e| e.into_inner()) = (kit.len(), kit.values().filter(|v| !v.is_empty()).count(), kit.values().map(Vec::len).sum());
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
    /// Our spawned cars, oldest first: entity and its engine id (a reused slot is not ours).
    spawned: Vec<(u64, u32)>,
    /// The car we sat in when the pending spawn was asked: deleted once we are in the new one
    /// (`own`: spawned with the Tools). Hidden, without collision and frozen until then, so the
    /// new car can come in its place (0.22.1).
    replace: Option<(u64, bool)>,
    /// A car of ours waiting for us to get out before it is deleted.
    deleting: Option<Deleting>,
    /// The car first read for tuning, and its parts then (what Stock puts back).
    tune_stock: Option<(u64, Vec<(u32, u32)>)>,
    /// A tune change to read again once the game has fitted it: car, model, part (0: none), when.
    tune_check: Option<(u64, u64, u32, Instant)>,
    /// A spawned saved car, fitted again while parts are missing: car, model, looks, tries, next.
    settle: Option<(u64, u64, VehicleLooks, u8, Instant)>,
}

impl VehiclesModule {
    /// One car request per frame, plus the spawn that is under way.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn step_garage_game(&mut self, gt: &GameThread, base: u64, rvas: &RvaTable, input: &LocalVehicleInput, outbound: &OutboundSender, now: Instant, logger: Option<&LogHandle>) {
        self.garage_seat(gt, base, rvas, input, now, logger);
        self.garage_deleting(gt, base, rvas, input, outbound, now, logger);
        self.garage_settle(gt, base, rvas, input, now, logger);
        self.tune_recheck(gt, base, rvas, input, now, logger);
        if let Some((model, _, since)) = self.garage.pending
            && now.saturating_duration_since(since) > SPAWN_TIMEOUT
        {
            self.garage.pending = None;
            self.give_back_replaced(gt, base, rvas, "the new car did not come", logger);
            self.log_info(logger, format!("[free_tools] car {model:#x}: no car after {SPAWN_TIMEOUT:?}"));
            push(ToastKind::Warn, "The car did not come: try again", now);
        }
        if self.garage.pending.is_some() || self.garage.seat.is_some() || self.garage.deleting.is_some() {
            return;
        }
        let Some(req) = ft::take_car() else { return };
        let veh = input.vehicle_entity;
        let at_wheel = veh != 0 && input.seat == Some(0);
        match req {
            CarReq::Spawn(model) => self.garage_spawn(gt, base, rvas, input, outbound, model, None, now, logger),
            CarReq::SpawnSaved(i) => match ft::saved_cars().get(i) {
                Some(c) => {
                    let looks = VehicleLooks { kit: c.kit, preset: c.preset, parts: c.parts.clone(), parts_complete: true, extras_mask: None, dirt_level: None };
                    self.garage_spawn(gt, base, rvas, input, outbound, c.model, Some(looks), now, logger);
                }
                None => push(ToastKind::Warn, "That saved car is gone", now),
            },
            CarReq::SaveCurrent => {
                if veh == 0 || input.vehicle_model == 0 {
                    push(ToastKind::Warn, "Get in a car first", now);
                    return;
                }
                let slab = self.pools.vehicles.as_ref().map(|p| &p.slab);
                let Some(looks) = read_vehicle_looks_all(gt, base, rvas, slab, veh) else {
                    push(ToastKind::Warn, "This car's parts can't be read now: try again", now);
                    return;
                };
                let name = crate::cars_table::name_of(input.vehicle_model).map_or_else(|| format!("Car {:08X}", input.vehicle_model as u32), str::to_owned);
                let n = looks.parts.len();
                ft::save_car(SavedCar { name: name.clone(), model: input.vehicle_model, kit: looks.kit, preset: looks.preset, parts: looks.parts });
                self.log_info(logger, format!("[free_tools] saved {name} ({:#x}) with {n} parts", input.vehicle_model));
                push(ToastKind::Info, format!("Saved {name} with {n} parts"), now);
            }
            CarReq::Delete => {
                let cars = self.own_cars(gt, base, rvas, input.local_ped);
                let slab = self.pools.vehicles.as_ref().map(|p| &p.slab);
                let last_dist = self.garage.spawned.last().and_then(|&(e, _)| slab.and_then(|s| read_position_in_slab(s, e as usize, rvas))).map(|p| {
                    let q = input.local_pos;
                    ((p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2) + (p[2] - q[2]).powi(2)).sqrt()
                });
                match delete_target(&cars, veh, last_dist) {
                    Err(why) => {
                        self.log_info(logger, format!("[free_tools] delete refused: {why}"));
                        push(ToastKind::Warn, why, now);
                    }
                    Ok(e) if e == veh => {
                        let veh_slab = self.pools.vehicles.as_ref().map(|p| p.slab);
                        let ped_slab = self.pools.peds.as_ref().map(|p| p.slab);
                        let ctx = PedContext::new(base, rvas, ped_slab.as_ref(), veh_slab.as_ref());
                        let anim = crate::sync::players::seat::task_leave_vehicle(gt, &ctx, input.local_ped);
                        self.log_info(logger, format!("[free_tools] delete {e:#x}: we sit in it, getting out first (get-out asked: {anim})"));
                        let eject_at = now + crate::sync::players::seat::EXIT_TASK_MAX;
                        self.garage.deleting = Some(Deleting { entity: e, until: now + DELETE_WAIT, eject_at: Some(eject_at), asked: true, own: true });
                    }
                    Ok(e) => {
                        self.delete_own_car(e, outbound, "Delete This Car", logger);
                        push(ToastKind::Info, "Car deleted", now);
                    }
                }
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
                let tune = if at_wheel { self.read_tune(gt, base, rvas, veh, input.vehicle_model) } else { ft::Tune::default() };
                if !at_wheel {
                    push(ToastKind::Warn, "Sit at the wheel to tune", now);
                } else if tune.slots.is_empty() && tune.presets.len() < 2 {
                    push(ToastKind::Info, "This car has no parts to change", now);
                }
                let (kl, ks, kp) = *LAST_KIT.lock().unwrap_or_else(|e| e.into_inner());
                self.log_info(logger, format!("[free_tools] tune: {} slots ({} named), {} parts, {} presets (the car's kit: {kl} slots listed, {ks} with parts, {kp} parts)", tune.slots.len(), tune.slots.iter().filter(|s| ft::slot_known_name(s.slot).is_some()).count(), tune.slots.iter().map(|s| s.items.len()).sum::<usize>(), tune.presets.len()));
                ft::set_tune(tune);
            }
            CarReq::Tune { slot, item } => {
                if !at_wheel {
                    push(ToastKind::Warn, "Sit at the wheel to tune", now);
                    return;
                }
                let slab = self.pools.vehicles.as_ref().map(|p| &p.slab);
                let Some(mut want) = read_vehicle_looks_all(gt, base, rvas, slab, veh) else {
                    push(ToastKind::Warn, "This car's parts can't be read now: try again", now);
                    return;
                };
                let stock = match &self.garage.tune_stock {
                    Some((car, parts)) if *car == veh => parts.as_slice(),
                    _ if item == 0 => {
                        push(ToastKind::Warn, "Read This Car Again first", now);
                        return;
                    }
                    _ => &[],
                };
                want.parts = tuned_parts(&want.parts, slot, item, stock);
                want.parts_complete = true;
                let outcome = apply_vehicle_looks_detailed(gt, base, rvas, slab, veh, input.vehicle_model, &want, false);
                // Others see it with the next looks poll of our car (the tracker sends changes).
                self.log_info(logger, format!("[free_tools] tune slot {slot:#x} ({}) -> {item:#x}: {outcome:?}", ft::slot_name(slot)));
                self.garage.tune_check = Some((veh, input.vehicle_model, item, now + TUNE_CHECK_AFTER));
            }
            CarReq::Preset(preset) => {
                if !at_wheel {
                    push(ToastKind::Warn, "Sit at the wheel to tune", now);
                    return;
                }
                let slab = self.pools.vehicles.as_ref().map(|p| &p.slab);
                let Some(have) = read_vehicle_looks_all(gt, base, rvas, slab, veh) else {
                    push(ToastKind::Warn, "This car's parts can't be read now: try again", now);
                    return;
                };
                // No parts asked: the plan puts the preset on (the game's preset call sets its
                // parts) and removes nothing else.
                let want = VehicleLooks { kit: have.kit, preset, parts: Vec::new(), parts_complete: false, extras_mask: None, dirt_level: None };
                let outcome = apply_vehicle_looks_detailed(gt, base, rvas, slab, veh, input.vehicle_model, &want, false);
                self.log_info(logger, format!("[free_tools] tune preset {:#x} -> {preset:#x}: {outcome:?}", have.preset));
                self.garage.tune_check = Some((veh, input.vehicle_model, 0, now + TUNE_CHECK_AFTER));
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn garage_spawn(&mut self, gt: &GameThread, base: u64, rvas: &RvaTable, input: &LocalVehicleInput, outbound: &OutboundSender, model: u64, looks: Option<VehicleLooks>, now: Instant, logger: Option<&LogHandle>) {
        if input.local_ped == 0 {
            return;
        }
        let cars = self.own_cars(gt, base, rvas, input.local_ped);
        let veh = input.vehicle_entity;
        let own = cars.iter().any(|c| c.entity == veh);
        let others_inside = veh != 0 && {
            let veh_slab = self.pools.vehicles.as_ref().map(|p| p.slab);
            let ped_slab = self.pools.peds.as_ref().map(|p| p.slab);
            read_vehicle_seats(gt, base, rvas, veh_slab.as_ref(), ped_slab.as_ref(), veh).occupants.iter().flatten().any(|&p| p != input.local_ped)
        };
        let player_copy = veh != 0 && self.remote_copy_net_id_for_entity(veh).is_some();
        let in_car = match in_car_verdict(veh, input.seat, player_copy, others_inside, own, crate::coop::active()) {
            Ok(v) => v,
            Err(why) => {
                self.log_info(logger, format!("[free_tools] spawn refused in car {veh:#x} (seat {:?}, player car {player_copy}, others inside {others_inside}, ours {own}): {why}", input.seat));
                push(ToastKind::Warn, why, now);
                return;
            }
        };
        let Some(plan) = plan_spawn(&cars, veh) else {
            self.log_info(logger, format!("[free_tools] cap: {} spawned cars, someone in each: spawn refused", cars.len()));
            push(ToastKind::Warn, format!("You have {MAX_SPAWNED_CARS} spawned cars with someone in each: delete one first"), now);
            return;
        };
        // shortcut: the oldest goes before the new car comes, so a failed spawn still costs it; rare.
        for e in plan.evict {
            self.log_info(logger, format!("[free_tools] cap: {MAX_SPAWNED_CARS} spawned cars kept, the oldest empty one {e:#x} goes"));
            self.delete_own_car(e, outbound, "over the spawned-car cap", logger);
        }
        self.garage.replace = match in_car {
            InCar::OnFoot => None,
            InCar::Replace { own } => {
                // Out of the way at once: the new car is made where this one stands.
                let veh_slab = self.pools.vehicles.as_ref().map(|p| p.slab);
                let ped_slab = self.pools.peds.as_ref().map(|p| p.slab);
                let ctx = PedContext::new(base, rvas, ped_slab.as_ref(), veh_slab.as_ref());
                crate::sync::players::seat::hide_ped_copy(gt, &ctx, veh);
                self.log_info(logger, format!("[free_tools] replace: we drive {} car {veh:#x}; hidden, no collision, frozen; it goes once we are in the new one", if own { "our spawned" } else { "a street" }));
                Some((veh, own))
            }
        };
        let heading = get_script_handle(gt, base, rvas, input.local_ped)
            .and_then(|h| natives::call(gt, base, rvas.get("native.get_entity_heading").unwrap_or(rva::GET_ENTITY_HEADING), &[Arg::Handle(h)]))
            .map_or(0.0, |r| f32::from_bits(r[0] as u32));
        let p = input.local_pos;
        // 0.20.0 test: the car came 0.5 m over the player's position (his body, not his feet), so
        // about a metre in the air, and dropped. Stand it on the ground under him instead.
        let z = match spawn_z_on_ground(self.ground_under(gt, base, rvas, input), model_min_z(gt, base, model)) {
            Ok(z) => z,
            Err(why) => {
                self.log_info(logger, format!("[free_tools] spawn height: {why}, using the player's height + {SPAWN_FALLBACK_UP_M} m"));
                p[2] + SPAWN_FALLBACK_UP_M
            }
        };
        let slab = self.pools.vehicles.as_ref().map(|p| &p.slab);
        let r = spawn_vehicle_copy(gt, base, rvas, slab, &mut self.spawner, PERSONAL_TAG, model, [p[0], p[1], z], quat_from_heading_deg(heading), SpawnPurpose::Player);
        let name = crate::cars_table::name_of(model).unwrap_or("car");
        self.log_info(logger, format!("[free_tools] spawn {name} ({model:#x}) at {:.2} m from the player's height: {r:?}", z - p[2]));
        match r {
            SpawnResult::SpawnedImmediate { entity, .. } => self.garage.seat = Some((entity, model, looks, 0)),
            SpawnResult::Failed { .. } => {
                self.give_back_replaced(gt, base, rvas, "the spawn failed", logger);
                push(ToastKind::Warn, format!("{name} can't be spawned now"), now);
            }
            _ => self.garage.pending = Some((model, looks, now)),
        }
    }

    /// Ground height under the player: a line straight down from his position, skipping the car
    /// he sits in (or him on foot). The ground he stands on has its collision loaded.
    fn ground_under(&self, gt: &GameThread, base: u64, rvas: &RvaTable, input: &LocalVehicleInput) -> Option<f32> {
        let skip = if input.vehicle_entity != 0 { input.vehicle_entity } else { input.local_ped };
        let h = get_script_handle(gt, base, rvas, skip)?;
        let p = input.local_pos;
        crate::sync::markers::los_probe(gt, base, rvas, p, [p[0], p[1], p[2] - GROUND_PROBE_M], h).map(|(hit, _)| hit[2])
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
        if tries == 0 {
            let id = super::veh_entity_id(veh_slab.as_ref(), rvas, entity);
            self.garage.spawned.retain(|c| c.0 != entity);
            self.garage.spawned.push((entity, id));
        }
        let ped_slab = self.pools.peds.as_ref().map(|p| p.slab);
        let ctx = PedContext::new(base, rvas, ped_slab.as_ref(), veh_slab.as_ref());
        if tries == 0 {
            // 0.21.0: the spawner proofs every car it makes against everything (it was built for
            // copies, `finalize_spawned_vehicle`), and nothing took that off ours: shots,
            // explosions and crashes left it at full health (0.20.1 log: parked "health=1000"
            // after crashes that threw us out). Ours takes damage like any car.
            let cleared = call_damage_proof(gt, base, rvas, veh_slab.as_ref(), entity, false);
            self.log_info(logger, format!("[free_tools] spawned car {entity:#x}: damage proofs cleared {cleared}"));
        }
        if let Some(l) = &looks {
            let _ = apply_vehicle_looks_detailed(gt, base, rvas, veh_slab.as_ref(), entity, model, l, false);
        }
        if input.vehicle_entity == entity || crate::sync::players::seat::warp_ped_into_vehicle_seat(gt, &ctx, input.local_ped, entity, 0) {
            // 0.21.0: the old car was kept before (we still sat in it this frame, so the check
            // skipped it) and the new one came on top of it. It goes once we are out of it.
            if let Some((old, own)) = self.garage.replace.take().filter(|&(o, _)| o != entity) {
                self.garage.deleting = Some(Deleting { entity: old, until: now + DELETE_WAIT, eject_at: Some(now), asked: false, own });
            }
            if let Some(l) = looks {
                self.garage.settle = Some((entity, model, l, 0, now + SETTLE_EVERY));
            }
            let name = crate::cars_table::name_of(model).unwrap_or("Your car");
            // Slots from the 1.0.2.1 handler: (vehicle[2], bool, i32, bool) -> bool. Its body
            // (0xF26720 -> 0xF26870) only stores a place-on-ground request in the car's component
            // for a later update and returns true for that: `true` is "asked", not "on the ground".
            let asked = get_script_handle(gt, base, rvas, entity).and_then(|h| {
                natives::call(gt, base, SET_VEHICLE_ON_GROUND_PROPERLY, &[Arg::Handle(h), Arg::Bool(false), Arg::I32(0), Arg::Bool(false)]).map(natives::ret_bool)
            });
            self.log_info(logger, format!("[free_tools] in the spawned car {entity:#x}, ground request queued: {asked:?}"));
            push(ToastKind::Info, format!("{name} is here"), now);
        } else if tries < 30 {
            self.garage.seat = Some((entity, model, looks, tries + 1));
        } else {
            self.give_back_replaced(gt, base, rvas, "we could not be seated in the new car", logger);
            self.log_info(logger, format!("[free_tools] could not seat us in {entity:#x}; it stays parked"));
        }
    }

    /// A spawn that replaced the car we drove failed: that car is shown, solid and free again.
    fn give_back_replaced(&mut self, gt: &GameThread, base: u64, rvas: &RvaTable, why: &str, logger: Option<&LogHandle>) {
        let Some((old, _)) = self.garage.replace.take() else { return };
        let veh_slab = self.pools.vehicles.as_ref().map(|p| p.slab);
        let ped_slab = self.pools.peds.as_ref().map(|p| p.slab);
        if super::veh_entity_id(veh_slab.as_ref(), rvas, old) != 0 {
            let ctx = PedContext::new(base, rvas, ped_slab.as_ref(), veh_slab.as_ref());
            crate::sync::players::seat::unhide_ped_copy(gt, &ctx, old);
        }
        self.log_info(logger, format!("[free_tools] replace undone ({why}): car {old:#x} shown and free again"));
    }

    /// Our spawned cars as they are now; ones gone, in a reused slot, or now another player's car
    /// (a copy of theirs) leave the list.
    fn own_cars(&mut self, gt: &GameThread, base: u64, rvas: &RvaTable, local_ped: u64) -> Vec<OwnCar> {
        let veh_slab = self.pools.vehicles.as_ref().map(|p| p.slab);
        let ped_slab = self.pools.peds.as_ref().map(|p| p.slab);
        let mut spawned = std::mem::take(&mut self.garage.spawned);
        spawned.retain(|&(e, id)| id != 0 && super::veh_entity_id(veh_slab.as_ref(), rvas, e) == id && self.remote_copy_net_id_for_entity(e).is_none());
        self.garage.spawned = spawned;
        self.garage
            .spawned
            .iter()
            .map(|&(entity, _)| {
                let seats = read_vehicle_seats(gt, base, rvas, veh_slab.as_ref(), ped_slab.as_ref(), entity);
                OwnCar { entity, others_inside: seats.occupants.iter().flatten().any(|&p| p != local_ped) }
            })
            .collect()
    }

    /// Deletes our spawned car for everyone: the others drop their copy and the server its parked
    /// entry (`VehicleRelease`), then the release queue deletes it here (never with someone in it).
    fn delete_own_car(&mut self, entity: u64, outbound: &OutboundSender, why: &str, logger: Option<&LogHandle>) {
        let net_id = self.local_entity_ids.get(&entity).map(|r| r.net_id).or_else(|| self.loose.iter().find(|c| c.entity == entity).map(|c| c.net_id));
        // Nothing more is sent for it: a late state would bring the copies back.
        if self.post_exit_grace.is_some_and(|g| g.entity == entity) {
            self.stop_post_exit_grace(super::PostExitStopReason::VehicleLost, logger);
        }
        self.loose.retain(|c| c.entity != entity);
        let sent = net_id.map(|id| outbound.send_reliable_event(EventPayload::VehicleRelease { net_id: id }));
        self.local_entity_ids.remove(&entity);
        self.garage.spawned.retain(|c| c.0 != entity);
        self.pending_releases.push(super::PendingRelease { entity, spawned_here: true, ..Default::default() });
        self.log_info(logger, format!("[free_tools] delete {entity:#x} ({why}): net_id={net_id:#x?}, release sent: {sent:?}"));
    }

    /// A car to delete once we are out of it: we get out (taken out at once if the animation has
    /// not done it), then it goes; kept if someone else got in, or we are still in it after
    /// [`DELETE_WAIT`].
    #[allow(clippy::too_many_arguments)]
    fn garage_deleting(&mut self, gt: &GameThread, base: u64, rvas: &RvaTable, input: &LocalVehicleInput, outbound: &OutboundSender, now: Instant, logger: Option<&LogHandle>) {
        let Some(mut d) = self.garage.deleting.take() else { return };
        let car = if d.own {
            let cars = self.own_cars(gt, base, rvas, input.local_ped);
            let Some(car) = cars.iter().find(|c| c.entity == d.entity).copied() else {
                self.log_info(logger, format!("[free_tools] delete {:#x}: gone or no longer ours, nothing to delete", d.entity));
                return;
            };
            car
        } else {
            let veh_slab = self.pools.vehicles.as_ref().map(|p| p.slab);
            let ped_slab = self.pools.peds.as_ref().map(|p| p.slab);
            if super::veh_entity_id(veh_slab.as_ref(), rvas, d.entity) == 0 {
                self.log_info(logger, format!("[free_tools] replaced street car {:#x}: already gone", d.entity));
                return;
            }
            let seats = read_vehicle_seats(gt, base, rvas, veh_slab.as_ref(), ped_slab.as_ref(), d.entity);
            OwnCar { entity: d.entity, others_inside: seats.occupants.iter().flatten().any(|&p| p != input.local_ped) }
        };
        if input.vehicle_entity == d.entity {
            if now >= d.until {
                self.log_info(logger, format!("[free_tools] delete {:#x}: still in it after {DELETE_WAIT:?}, the car is kept", d.entity));
                if d.asked {
                    push(ToastKind::Warn, "Couldn't get you out: the car was not deleted", now);
                }
                return;
            }
            if d.eject_at.is_some_and(|t| now >= t) {
                let veh_slab = self.pools.vehicles.as_ref().map(|p| p.slab);
                let ped_slab = self.pools.peds.as_ref().map(|p| p.slab);
                let ctx = PedContext::new(base, rvas, ped_slab.as_ref(), veh_slab.as_ref());
                let ok = crate::sync::players::seat::eject_from_car_now(gt, &ctx, input.local_ped);
                self.log_info(logger, format!("[free_tools] delete {:#x}: still in it, taken out at once (called: {ok})", d.entity));
                d.eject_at = None;
            }
            self.garage.deleting = Some(d);
            return;
        }
        if car.others_inside {
            // Never deleted with someone else inside: it stays one of our cars.
            if !d.asked {
                let veh_slab = self.pools.vehicles.as_ref().map(|p| p.slab);
                let ped_slab = self.pools.peds.as_ref().map(|p| p.slab);
                let ctx = PedContext::new(base, rvas, ped_slab.as_ref(), veh_slab.as_ref());
                crate::sync::players::seat::unhide_ped_copy(gt, &ctx, d.entity);
            }
            self.log_info(logger, format!("[free_tools] delete {:#x}: someone else is inside, the car is kept", d.entity));
            if d.asked {
                push(ToastKind::Warn, SOMEONE_INSIDE, now);
            }
            return;
        }
        self.delete_own_car(d.entity, outbound, if d.asked { "Delete This Car" } else { "replaced by the new car" }, logger);
        if d.asked {
            push(ToastKind::Info, "Car deleted", now);
        }
    }

    /// A spawned saved car: fitted again while we sit in it and parts are missing (the game fits
    /// parts a moment after it is asked), at most [`SETTLE_TRIES`] times; the last result is logged.
    fn garage_settle(&mut self, gt: &GameThread, base: u64, rvas: &RvaTable, input: &LocalVehicleInput, now: Instant, logger: Option<&LogHandle>) {
        let Some((entity, model, looks, tries, at)) = self.garage.settle.take() else { return };
        if now < at {
            self.garage.settle = Some((entity, model, looks, tries, at));
            return;
        }
        if input.vehicle_entity != entity {
            self.log_info(logger, format!("[free_tools] saved car {entity:#x}: left before its parts were checked"));
            return;
        }
        let slab = self.pools.vehicles.as_ref().map(|p| &p.slab);
        let outcome = apply_vehicle_looks_detailed(gt, base, rvas, slab, entity, model, &looks, false);
        let converged = matches!(outcome, VehicleLooksApplyOutcome::Applied(r) if r.converged);
        if converged || tries + 1 >= SETTLE_TRIES {
            self.log_info(logger, format!("[free_tools] saved car {entity:#x} fitted ({} parts), check {}: {outcome:?}", looks.parts.len(), tries + 1));
        } else {
            self.garage.settle = Some((entity, model, looks, tries + 1, now + SETTLE_EVERY));
        }
    }

    /// After a tune change: whether the car kept the part (a part it did not keep leaves the page
    /// for this model), then the page is read again so it shows what the car has now.
    fn tune_recheck(&mut self, gt: &GameThread, base: u64, rvas: &RvaTable, input: &LocalVehicleInput, now: Instant, logger: Option<&LogHandle>) {
        let Some((veh, model, item, at)) = self.garage.tune_check else { return };
        if now < at {
            return;
        }
        self.garage.tune_check = None;
        if input.vehicle_entity != veh || input.seat != Some(0) {
            return;
        }
        let slab = self.pools.vehicles.as_ref().map(|p| &p.slab);
        let kept = read_vehicle_looks_all(gt, base, rvas, slab, veh).map(|l| item == 0 || l.parts.iter().any(|p| p.1 == item));
        if kept == Some(false) {
            TUNE_REFUSED.lock().unwrap_or_else(|e| e.into_inner()).insert((model, item));
            push(ToastKind::Warn, "This car didn't take that part: it is off the list now", now);
        }
        self.log_info(logger, format!("[free_tools] tune check {item:#x}: kept {kept:?}"));
        let tune = self.read_tune(gt, base, rvas, veh, model);
        ft::set_tune(tune);
    }

    /// The parts this car can take, without the game's list natives (they build script arrays
    /// through the running script's allocator and closed the game when called from here, 0.20.0):
    /// the car's kit read from memory, plus the parts fitted on this car and on cars of the same
    /// model around, remembered for the session; parts a car of this model did not keep left out.
    fn read_tune(&mut self, gt: &GameThread, base: u64, rvas: &RvaTable, veh: u64, model: u64) -> ft::Tune {
        let slab = self.pools.vehicles.as_ref().map(|p| &p.slab);
        let Some(fitted) = read_vehicle_looks_all(gt, base, rvas, slab, veh) else { return ft::Tune::default() };
        let others: Vec<VehicleLooks> = self
            .pools
            .vehicles
            .as_ref()
            .map(|p| p.iter_live().filter(|e| e.model_hash64 == model && e.ptr as u64 != veh).take(TUNE_LEARN_CARS).filter_map(|e| read_vehicle_looks_all(gt, base, rvas, slab, e.ptr as u64)).collect())
            .unwrap_or_default();
        let kit = vicelink_game::vehicle::read::read_kit_parts(gt, base, rvas, slab, veh);
        let presets = vicelink_game::vehicle::read::read_kit_presets(gt, base, rvas, slab, veh);
        note_kit(&kit);
        if self.garage.tune_stock.as_ref().is_none_or(|s| s.0 != veh) {
            self.garage.tune_stock = Some((veh, fitted.parts.clone()));
        }
        let stock = self.garage.tune_stock.as_ref().map_or(&[][..], |s| s.1.as_slice());
        let refused = TUNE_REFUSED.lock().unwrap_or_else(|e| e.into_inner());
        let mut seen = TUNE_SEEN.lock().unwrap_or_else(|e| e.into_inner());
        let book = seen.entry(model).or_default();
        for parts in std::iter::once(&fitted.parts).chain(others.iter().map(|l| &l.parts)) {
            learn_parts(book, parts);
        }
        for (&slot, items) in &kit {
            let parts: Vec<(u32, u32)> = items.iter().map(|&i| (slot, i)).collect();
            learn_parts(book, &parts);
        }
        for items in book.values_mut() {
            items.retain(|&i| !refused.contains(&(model, i)));
        }
        ft::Tune { slots: tune_slots_from(book, &fitted.parts, stock), preset: presets.iter().position(|&p| p == fitted.preset), presets }
    }
}

/// Lowest point of the model's box under its origin (`GET_MODEL_DIMENSIONS` min z).
fn model_min_z(gt: &GameThread, base: u64, model: u64) -> Option<f32> {
    #[repr(C, align(16))]
    struct Out([f32; 4]);
    let (mut min, mut max) = (Out([0.0; 4]), Out([0.0; 4]));
    natives::call(gt, base, GET_MODEL_DIMENSIONS, &[Arg::U64(model), Arg::U64(min.0.as_mut_ptr() as u64), Arg::U64(max.0.as_mut_ptr() as u64)])?;
    // Untouched buffers: the game does not know this model.
    (min.0 != max.0).then_some(min.0[2])
}

#[cfg(test)]
mod spawn_height_tests {
    use super::*;

    #[test]
    fn car_stands_on_the_ground() {
        let z = spawn_z_on_ground(Some(10.0), Some(-0.6)).unwrap();
        assert!((z - 10.65).abs() < 1e-5);
    }

    #[test]
    fn unknown_ground_or_size_gives_a_reason() {
        assert_eq!(spawn_z_on_ground(None, Some(-0.6)), Err("no ground under the player"));
        assert_eq!(spawn_z_on_ground(Some(f32::NAN), Some(-0.6)), Err("no ground under the player"));
        assert_eq!(spawn_z_on_ground(Some(10.0), None), Err("car size unknown"));
        assert_eq!(spawn_z_on_ground(Some(10.0), Some(0.0)), Err("car size unknown"), "a box with no bottom below the origin");
        assert_eq!(spawn_z_on_ground(Some(10.0), Some(-9.0)), Err("car size unknown"));
    }
}

#[cfg(test)]
mod tune_learn_tests {
    use super::*;

    #[test]
    fn spawning_in_a_car_replaces_the_one_we_drive_or_says_why_not() {
        assert_eq!(in_car_verdict(0, None, false, false, false, false), Ok(InCar::OnFoot));
        assert_eq!(in_car_verdict(7, Some(0), false, false, false, false), Ok(InCar::Replace { own: false }), "a street car is replaced");
        assert_eq!(in_car_verdict(7, Some(0), false, false, true, false), Ok(InCar::Replace { own: true }));
        assert!(in_car_verdict(7, Some(1), false, false, true, false).is_err(), "passenger");
        assert!(in_car_verdict(7, Some(0), true, false, false, false).is_err(), "another player's car");
        assert!(in_car_verdict(7, Some(0), false, true, true, false).is_err(), "someone inside");
        assert!(in_car_verdict(7, Some(0), false, false, false, true).is_err(), "story car in co-op");
        assert_eq!(in_car_verdict(7, Some(0), false, false, true, true), Ok(InCar::Replace { own: true }), "our car in co-op");
    }

    #[test]
    fn parts_seen_on_same_model_cars_become_choices() {
        let mut book = std::collections::BTreeMap::new();
        learn_parts(&mut book, &[(1, 10), (2, 20), (3, 0)]);
        assert!(tune_slots_from(&book, &[(1, 10), (2, 20)], &[(1, 10), (2, 20)]).is_empty(), "one part each, on the car from the start: nothing to change");
        learn_parts(&mut book, &[(1, 11), (2, 20)]);
        learn_parts(&mut book, &[(1, 11)]);
        let slots = tune_slots_from(&book, &[(1, 10), (2, 20)], &[(1, 10), (2, 20)]);
        assert_eq!(slots, vec![TuneSlot { slot: 1, items: vec![10, 11], current: Some(0) }]);
        assert!(book.get(&3).is_some_and(Vec::is_empty), "an empty slot is not a part");
        // One part, not on the car: it can be put on (Stock takes it off again).
        let one = std::collections::BTreeMap::from([(2u32, vec![20u32])]);
        assert_eq!(tune_slots_from(&one, &[], &[]).len(), 1);
        // One part, fitted but not there at first: Stock can still put the first state back.
        assert_eq!(tune_slots_from(&one, &[(2, 20)], &[]).len(), 1);
    }

    #[test]
    fn named_slots_come_first_by_name() {
        use vicelink_game::vehicle as v;
        let book = std::collections::BTreeMap::from([(0x1B58_79F1u32, vec![1, 2]), (v::SLOT_LIVERY, vec![3, 4]), (0x2A1B_3FE0, vec![5, 6])]);
        let order: Vec<u32> = tune_slots_from(&book, &[], &[]).iter().map(|s| s.slot).collect();
        assert_eq!(order, vec![0x2A1B_3FE0, v::SLOT_LIVERY, 0x1B58_79F1], "Exhaust Flame, Livery, then the unnamed");
    }

    #[test]
    fn a_part_goes_in_its_slot_and_stock_puts_the_first_parts_back() {
        // A slot can hold two parts (the 0.20.0 car had two in 0x1d62311d).
        let have = [(1, 10), (2, 20), (2, 21), (3, 30)];
        let stock = [(1, 10), (2, 22)];
        assert_eq!(tuned_parts(&have, 2, 25, &stock), vec![(1, 10), (3, 30), (2, 25)]);
        assert_eq!(tuned_parts(&have, 2, 0, &stock), vec![(1, 10), (3, 30), (2, 22)], "Stock: the slot's first part");
        assert_eq!(tuned_parts(&have, 3, 0, &stock), vec![(1, 10), (2, 20), (2, 21)], "Stock of a slot that was empty takes the part off");
        // The fit plan then adds the new part and removes the one Stock takes off.
        let want = VehicleLooks { parts: tuned_parts(&have, 3, 0, &stock), ..VehicleLooks::default() };
        let have = VehicleLooks { parts: have.to_vec(), ..VehicleLooks::default() };
        let plan = vicelink_game::vehicle::plan_vehicle_looks_fit(&want, &have, false);
        assert!(plan.add.is_empty());
        assert_eq!(plan.remove, vec![30]);
    }

    #[test]
    fn more_than_64_parts_still_fit_a_new_part() {
        // 0.20.0: the car had 64+ parts; read capped at 64, a part for a slot past them never
        // reached the plan. Every part is read now, so the plan asks for it.
        let have: Vec<(u32, u32)> = (1..=90).map(|i| (i, 0x1000 + i)).collect();
        let want = VehicleLooks { parts: tuned_parts(&have, 200, 0x9999, &[]), ..VehicleLooks::default() };
        let have = VehicleLooks { parts: have, ..VehicleLooks::default() };
        let plan = vicelink_game::vehicle::plan_vehicle_looks_fit(&want, &have, false);
        assert_eq!((plan.add, plan.remove), (vec![0x9999], vec![]));
    }
}

#[cfg(test)]
mod own_cars_tests {
    use super::*;

    const fn car(entity: u64, others_inside: bool) -> OwnCar {
        OwnCar { entity, others_inside }
    }

    #[test]
    fn spawning_below_the_cap_deletes_nothing() {
        assert_eq!(plan_spawn(&[], 0), Some(SpawnPlan { replace: None, evict: vec![] }));
        assert_eq!(plan_spawn(&[car(1, false), car(2, false)], 0), Some(SpawnPlan { replace: None, evict: vec![] }));
    }

    #[test]
    fn a_spawn_past_the_cap_deletes_the_oldest_empty_car_or_is_refused() {
        assert_eq!(MAX_SPAWNED_CARS, 3);
        let full = [car(1, false), car(2, false), car(3, false)];
        assert_eq!(plan_spawn(&full, 0).unwrap().evict, vec![1], "oldest first");
        let first_taken = [car(1, true), car(2, false), car(3, false)];
        assert_eq!(plan_spawn(&first_taken, 0).unwrap().evict, vec![2], "the oldest empty one");
        assert_eq!(plan_spawn(&[car(1, true), car(2, true), car(3, true)], 0), None, "someone in each: refused");
        // We sit in a car that is not ours (a street car): ours still count.
        assert_eq!(plan_spawn(&full, 99).unwrap(), SpawnPlan { replace: None, evict: vec![1] });
    }

    #[test]
    fn spawning_while_in_our_car_replaces_it_unless_someone_else_is_in_it() {
        let cars = [car(1, false), car(2, false), car(3, false)];
        assert_eq!(plan_spawn(&cars, 2), Some(SpawnPlan { replace: Some(2), evict: vec![] }), "its place is free: nothing else goes");
        // Someone else sits with us: we move on, the car stays; the cap needs another one gone.
        let shared = [car(1, false), car(2, true), car(3, false)];
        assert_eq!(plan_spawn(&shared, 2), Some(SpawnPlan { replace: None, evict: vec![1] }));
        assert_eq!(plan_spawn(&[car(1, true), car(2, true), car(3, true)], 2), None);
        assert_eq!(plan_spawn(&[car(1, true), car(2, false)], 2), Some(SpawnPlan { replace: Some(2), evict: vec![] }));
    }

    #[test]
    fn delete_takes_only_our_own_empty_cars() {
        let cars = [car(1, false), car(2, true), car(3, false)];
        assert_eq!(delete_target(&cars, 1, None), Ok(1), "the car we sit in");
        assert_eq!(delete_target(&cars, 2, None), Err(SOMEONE_INSIDE));
        assert_eq!(delete_target(&cars, 77, Some(1.0)), Err("Only a car you spawned with the Tools can be deleted"), "a story or another player's car");
        // On foot: our last spawned car, when near.
        assert_eq!(delete_target(&cars, 0, Some(DELETE_NEAR_M)), Ok(3));
        assert_eq!(delete_target(&cars, 0, Some(DELETE_NEAR_M + 0.1)), Err("Your last spawned car is over 50 m away"));
        assert_eq!(delete_target(&cars, 0, None), Err("Your last spawned car is over 50 m away"), "unknown distance counts as far");
        assert_eq!(delete_target(&[car(1, false), car(2, true)], 0, Some(3.0)), Err(SOMEONE_INSIDE));
        assert_eq!(delete_target(&[], 0, Some(1.0)), Err("You have no spawned car to delete"));
    }
}
