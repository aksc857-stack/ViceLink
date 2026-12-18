//! Tyres and door locks of shared cars (0.26.0).
//!
//! The owner reads its car's burst tyres and lock state twice a second and sends each change
//! (reliable, only to players of 0.26.0 or later, only when the server passes these events on).
//! Every copy of that car gets the same tyres and lock. A copy is only ever locked when its
//! owner locked the real car; open copies stay as before.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use vicelink_game::entity::{GameThread, get_script_handle};
use vicelink_game::natives::{self, Arg};
use vicelink_game::rva::RvaTable;
use vicelink_mp_proto::layer::LayerEvent;

use super::VehiclesModule;
use crate::logger::LogHandle;
use crate::net::OutboundSender;
use crate::sync::world;

/// The game's wheel numbers, one bit each in the tyre mask.
pub const WHEELS: [i32; 8] = [0, 1, 2, 3, 4, 5, 45, 47];
const IS_VEHICLE_TYRE_BURST: u64 = 0x04A8_AAF0;
const SET_VEHICLE_TYRE_BURST: u64 = 0x04A9_4C70;
const SET_VEHICLE_TYRE_FIXED: u64 = 0x04A9_4CE0;
const GET_VEHICLE_DOOR_LOCK_STATUS: u64 = 0x04A8_6480;
const SET_VEHICLE_DOORS_LOCKED: u64 = 0x04A9_2FE0;
/// How often our own cars are read.
const READ_EVERY: Duration = Duration::from_millis(500);
/// A copy that does not take the state is tried again this often, at most [`APPLY_TRIES`] times.
const APPLY_EVERY: Duration = Duration::from_secs(1);
const APPLY_TRIES: u8 = 5;
/// Lock states 0 (none) and 1 (unlocked) both mean open.
const fn locked(status: u8) -> bool {
    status >= 2
}

#[derive(Debug, Default)]
pub struct CarLayer {
    /// What we last sent per car of ours: (tyres, lock).
    sent: HashMap<u32, (u8, u8)>,
    next_read: Option<Instant>,
    /// What each copy should show (from its owner): (tyres, lock).
    want: HashMap<u32, (u8, u8)>,
    /// Copies already showing `want`: (entity, state, tries, last try).
    shown: HashMap<u32, (u64, (u8, u8), u8, Instant)>,
}

impl CarLayer {
    /// A newcomer joined: everything is sent again.
    pub fn resend_all(&mut self) {
        self.sent.clear();
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

/// Pure: which wheels to burst and which to fix to go from `now` to `want`.
pub fn tyre_changes(now: u8, want: u8) -> (u8, u8) {
    (want & !now, now & !want)
}

fn read_state(gt: &GameThread, base: u64, rvas: &RvaTable, veh: u64) -> Option<(u8, u8)> {
    crate::crash_guard::run("car-layer-read", || {
        let h = get_script_handle(gt, base, rvas, veh)?;
        let f_burst = rvas.get("native.is_vehicle_tyre_burst").unwrap_or(IS_VEHICLE_TYRE_BURST);
        let mut tyres = 0u8;
        for (i, &w) in WHEELS.iter().enumerate() {
            let burst = natives::call(gt, base, f_burst, &[Arg::Handle(h), Arg::I32(w), Arg::Bool(false)]).is_some_and(natives::ret_bool);
            tyres |= u8::from(burst) << i;
        }
        let f_lock = rvas.get("native.get_vehicle_door_lock_status").unwrap_or(GET_VEHICLE_DOOR_LOCK_STATUS);
        let lock = natives::call(gt, base, f_lock, &[Arg::Handle(h)]).map(natives::ret_i32)?;
        Some((tyres, u8::try_from(lock.clamp(0, i32::from(vicelink_mp_proto::layer::MAX_LOCK_STATUS))).unwrap_or(0)))
    })
    .flatten()
}

fn apply_state(gt: &GameThread, base: u64, rvas: &RvaTable, veh: u64, want: (u8, u8), sitting_in: bool) -> Option<(u8, u8)> {
    crate::crash_guard::run("car-layer-apply", || {
        let h = get_script_handle(gt, base, rvas, veh)?;
        let now = read_state(gt, base, rvas, veh)?;
        let (burst, fix) = tyre_changes(now.0, want.0);
        let f_burst = rvas.get("native.set_vehicle_tyre_burst").unwrap_or(SET_VEHICLE_TYRE_BURST);
        let f_fix = rvas.get("native.set_vehicle_tyre_fixed").unwrap_or(SET_VEHICLE_TYRE_FIXED);
        for (i, &w) in WHEELS.iter().enumerate() {
            if burst & (1 << i) != 0 {
                natives::call(gt, base, f_burst, &[Arg::Handle(h), Arg::I32(w), Arg::Bool(false), Arg::F32(1000.0)])?;
            } else if fix & (1 << i) != 0 {
                natives::call(gt, base, f_fix, &[Arg::Handle(h), Arg::I32(w)])?;
            }
        }
        // Open copies keep the lock our spawn gave them; only a real lock is copied.
        // Never locked around us: we sit in it and must always be able to get out.
        let want_locked = locked(want.1) && !sitting_in;
        if want_locked != locked(now.1) {
            let f_lock = rvas.get("native.set_vehicle_doors_locked").unwrap_or(SET_VEHICLE_DOORS_LOCKED);
            natives::call(gt, base, f_lock, &[Arg::Handle(h), Arg::I32(if want_locked { i32::from(want.1) } else { 1 })])?;
        }
        read_state(gt, base, rvas, veh)
    })
    .flatten()
}

impl VehiclesModule {
    /// An owner's tyres or lock for its car `net_id` (checked: only the car's owner is heard).
    pub(super) fn on_car_layer_event(&mut self, sender: u16, ev: LayerEvent, logger: Option<&LogHandle>) {
        let (net_id, tyres, lock) = match ev {
            LayerEvent::Tyres { net_id, burst } => (net_id, Some(burst), None),
            LayerEvent::Lock { net_id, status } => (net_id, None, Some(status)),
            _ => return,
        };
        if !self.remotes.get(&net_id).is_some_and(|r| r.owner_id == sender) {
            return;
        }
        let w = self.car_layer.want.entry(net_id).or_insert((0, 1));
        let before = *w;
        if let Some(t) = tyres {
            w.0 = t;
        }
        if let Some(l) = lock {
            w.1 = l;
        }
        let w = *w;
        if w != before {
            self.log_info(logger, format!("[car_layer] car {net_id:#x} of #{sender}: tyres burst {:#010b}, lock {}", w.0, w.1));
        }
    }

    pub(super) fn step_car_layer_game(&mut self, gt: &GameThread, base: u64, rvas: &RvaTable, out: &OutboundSender, now: Instant, logger: Option<&LogHandle>) {
        if !world::with_world(|w| w.layer_ok) {
            return;
        }
        // Ours: the car we drive and the one we just left or walk into.
        if self.car_layer.next_read.is_none_or(|t| now >= t) {
            self.car_layer.next_read = Some(now + READ_EVERY);
            let mut ours: Vec<(u32, u64)> = Vec::new();
            if let Some(d) = self.active_driver {
                ours.push((d.net_id, d.entity));
            }
            if let Some(g) = self.post_exit_grace.as_ref() {
                ours.push((g.net_id, g.entity));
            }
            for (net_id, veh) in ours {
                let Some(state) = read_state(gt, base, rvas, veh) else { continue };
                let sent = self.car_layer.sent.get(&net_id).copied();
                // A car first seen with nothing burst and no lock needs no message.
                if sent.is_none_or(|s| s != state) && (sent.is_some() || state != (0, 1) && state != (0, 0)) {
                    let mut ok = true;
                    if sent.is_none_or(|s| s.0 != state.0) {
                        ok &= out.send_reliable_event(LayerEvent::Tyres { net_id, burst: state.0 }.to_payload());
                    }
                    if sent.is_none_or(|s| s.1 != state.1) {
                        ok &= out.send_reliable_event(LayerEvent::Lock { net_id, status: state.1 }.to_payload());
                    }
                    if ok {
                        self.log_info(logger, format!("[car_layer] our car {net_id:#x}: tyres burst {:#010b}, lock {} (sent)", state.0, state.1));
                    }
                }
                self.car_layer.sent.insert(net_id, state);
            }
        }
        // Copies: show what their owners sent.
        self.car_layer.want.retain(|id, _| self.remotes.contains_key(id));
        self.car_layer.shown.retain(|id, _| self.remotes.contains_key(id));
        let todo: Vec<(u32, u64, (u8, u8))> = self
            .car_layer
            .want
            .iter()
            .filter_map(|(&id, &want)| {
                let entity = self.remotes.get(&id)?.lifecycle.live_entity();
                let done = self.car_layer.shown.get(&id).is_some_and(|&(e, s, tries, at)| {
                    e == entity && (s == want || tries >= APPLY_TRIES || now.saturating_duration_since(at) < APPLY_EVERY)
                });
                (entity != 0 && !done).then_some((id, entity, want))
            })
            .collect();
        for (net_id, entity, want) in todo {
            let sitting_in = entity == self.last_local_vehicle_entity;
            // While we sit in it the lock waits (tried again once we are out), with no try counted.
            let tries = self.car_layer.shown.get(&net_id).filter(|s| s.0 == entity && s.1 != want).map_or(0, |s| s.2) + u8::from(!sitting_in);
            let got = apply_state(gt, base, rvas, entity, want, sitting_in);
            let state = got.unwrap_or((0xFF, 0xFF));
            self.car_layer.shown.insert(net_id, (entity, if got == Some(want) { want } else { state }, tries, now));
            if got == Some(want) {
                self.log_info(logger, format!("[car_layer] copy {net_id:#x}: tyres and lock shown"));
            } else if tries >= APPLY_TRIES {
                self.log_warn(logger, format!("[car_layer] copy {net_id:#x}: gave up after {tries} tries (wanted {want:?}, the game shows {got:?})"));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tyre_changes_burst_and_fix_only_what_differs() {
        assert_eq!(tyre_changes(0b0000_0011, 0b0000_0110), (0b0000_0100, 0b0000_0001));
        assert_eq!(tyre_changes(0, 0), (0, 0));
        assert!(locked(2) && !locked(1) && !locked(0));
    }
}
