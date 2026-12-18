//! Seat rules shared by our player and the copies (0.26.0).
//!
//! The game moves a passenger into the driver's seat by itself when the driver gets out (the
//! 2026-12-18 two-player log: the driver left at 03:25:58, the passenger sat in seat 0 two seconds
//! later, and the driver getting back in was put in seat 1). Ped config flag 51
//! (`PCF_PreventAutoShuffleToDriversSeat` in this build, 184 in older games) stops that.

use std::time::{Duration, Instant};

use vicelink_game::entity::GameThread;
use vicelink_game::natives::{self, Arg, rva};
use vicelink_game::ped::PedContext;

/// `PCF_PreventAutoShuffleToDriversSeat` in build 1.0.2.1.
pub const PCF_PREVENT_AUTO_SHUFFLE: i32 = 51;
/// `TASK::TASK_SHUFFLE_TO_NEXT_VEHICLE_SEAT(ped, vehicle, alternate)`.
pub const TASK_SHUFFLE_TO_NEXT_VEHICLE_SEAT: u64 = 0x044C_8410;
/// How long a copy may take to slide to the next seat before it is warped there.
pub const SHUFFLE_MAX: Duration = Duration::from_millis(2500);
/// How often our own player's flag is checked while in a car.
pub const FLAG_CHECK_EVERY: Duration = Duration::from_secs(1);

/// Sets `on` for flag 51 on `ped` when it differs. `Some(true)` = changed, `Some(false)` = already
/// so, `None` = the natives could not be called (the step stays off after a crash in it).
pub fn keep_no_auto_shuffle(gt: &GameThread, ctx: &PedContext<'_>, ped: u64, on: bool) -> Option<bool> {
    crate::crash_guard::run("seat-flag", || {
        let h = vicelink_game::entity::get_script_handle(gt, ctx.base, ctx.rvas, ped)?;
        let get = ctx.rvas.get("native.get_ped_config_flag").unwrap_or(rva::GET_PED_CONFIG_FLAG);
        let set = ctx.rvas.get("native.set_ped_config_flag").unwrap_or(rva::SET_PED_CONFIG_FLAG);
        let now = natives::ret_bool(natives::call(gt, ctx.base, get, &[Arg::Handle(h), Arg::I32(PCF_PREVENT_AUTO_SHUFFLE), Arg::Bool(false)])?);
        if now == on {
            return Some(false);
        }
        natives::call(gt, ctx.base, set, &[Arg::Handle(h), Arg::I32(PCF_PREVENT_AUTO_SHUFFLE), Arg::Bool(on)])?;
        Some(true)
    })
    .flatten()
}

/// Starts the game's own slide to the next seat on a copy (front passenger <-> driver).
pub fn task_shuffle_seat(gt: &GameThread, ctx: &PedContext<'_>, ped: u64, veh: u64) -> bool {
    crate::crash_guard::run("seat-shuffle", || {
        let ph = vicelink_game::entity::get_script_handle(gt, ctx.base, ctx.rvas, ped)?;
        let vh = vicelink_game::entity::get_script_handle(gt, ctx.base, ctx.rvas, veh)?;
        let f = ctx.rvas.get("native.task_shuffle_to_next_vehicle_seat").unwrap_or(TASK_SHUFFLE_TO_NEXT_VEHICLE_SEAT);
        natives::call(gt, ctx.base, f, &[Arg::Handle(ph), Arg::Handle(vh), Arg::I32(0)])
    })
    .flatten()
    .is_some()
}

/// Only the front pair slides (the game's shuffle goes to the next seat on the same row).
pub fn can_slide(from: u8, to: u8) -> bool {
    matches!((from, to), (0, 1) | (1, 0))
}

/// Our own player's flag: on while in (or getting into) a car during a session, off on foot, so
/// nothing stays set once we leave.
#[derive(Debug, Default)]
pub struct LocalSeatFlag {
    set: bool,
    next: Option<Instant>,
    /// The entity the flag was set on (a new body starts unset).
    entity: u64,
}

impl LocalSeatFlag {
    /// `Some(line)` for the log when something changed.
    pub fn tick(&mut self, gt: &GameThread, ctx: &PedContext<'_>, ped: u64, in_car: bool, now: Instant) -> Option<String> {
        if ped != self.entity {
            self.entity = ped;
            self.set = false;
            self.next = None;
        }
        if self.next.is_some_and(|t| now < t) {
            return None;
        }
        self.next = Some(now + FLAG_CHECK_EVERY);
        if !in_car && !self.set {
            return None;
        }
        match keep_no_auto_shuffle(gt, ctx, ped, in_car) {
            Some(changed) => {
                self.set = in_car;
                changed.then(|| {
                    if in_car {
                        "[seat] in a car: the game will not move us into the driver's seat by itself".to_string()
                    } else {
                        "[seat] on foot: seat rule taken off".to_string()
                    }
                })
            }
            None => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_front_pair_slides() {
        assert!(can_slide(1, 0) && can_slide(0, 1));
        assert!(!can_slide(2, 0) && !can_slide(1, 3) && !can_slide(1, 1));
    }
}
