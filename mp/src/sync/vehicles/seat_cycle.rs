//! Seat key (0.26.0): moves our player to the next free seat of the car, in seat order.
//!
//! Driver and front passenger slide over with the game's own animation (bounded; seated
//! directly after [`SLIDE_MAX`]); other seats are taken directly. The new seat goes out in our
//! state like any seat, so the others see it. A driver of a moving car is not moved.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use vicelink_game::entity::{GameThread, get_script_handle};
use vicelink_game::natives::{self, Arg};
use vicelink_game::rva::RvaTable;
use vicelink_game::vehicle::{SeatOccupancy, passenger_logical_to_raw_seat, read_vehicle_seats, warp_ped_into_vehicle_seat_raw};

use super::VehiclesModule;
use crate::logger::LogHandle;

/// The key was pressed (set by the input loop, taken on the game thread).
static ASKED: AtomicBool = AtomicBool::new(false);
const TASK_SHUFFLE_TO_NEXT_VEHICLE_SEAT: u64 = 0x044C_8410;
/// A slide not done by then is finished by seating directly.
const SLIDE_MAX: Duration = Duration::from_millis(2500);
/// A driver leaves the wheel only below this speed.
const DRIVER_MAX_MPS: f32 = 3.0;

/// Asks for the next seat (from the key).
pub fn ask() {
    ASKED.store(true, Ordering::Relaxed);
}

/// The next free seat after `cur` in seat order (wrapping), `None` when every other seat is taken.
pub fn next_free_seat(cur: u8, max_seats: u8, taken: impl Fn(u8) -> bool) -> Option<u8> {
    let n = max_seats.min(16);
    if n <= 1 {
        return None;
    }
    (1..n).map(|step| (cur + step) % n).find(|&s| !taken(s))
}

#[derive(Debug, Default)]
pub struct SeatCycle {
    /// A slide under way: (car, logical seat, raw seat, since).
    slide: Option<(u64, u8, i32, Instant)>,
}

fn raw_of(seats: &SeatOccupancy, logical: u8) -> Option<i32> {
    if logical == 0 {
        Some(i32::from(seats.driver_seat_raw))
    } else {
        passenger_logical_to_raw_seat(logical, seats.driver_seat_raw, seats.max_seats)
    }
}

fn toast(text: &str) {
    crate::toasts::push(crate::toasts::ToastKind::Info, text, Instant::now());
}

impl VehiclesModule {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn step_seat_cycle_game(&mut self, gt: &GameThread, base: u64, rvas: &RvaTable, local_ped: u64, local_veh: u64, speed_mps: f32, now: Instant, logger: Option<&LogHandle>) {
        let veh_slab = self.pools.vehicles.as_ref().map(|p| p.slab);
        let ped_slab = self.pools.peds.as_ref().map(|p| p.slab);
        // A slide under way: done, or finished by seating directly.
        if let Some((car, seat, raw, since)) = self.seat_cycle.slide {
            let seats = read_vehicle_seats(gt, base, rvas, veh_slab.as_ref(), ped_slab.as_ref(), car);
            if car != local_veh {
                self.seat_cycle.slide = None;
            } else if seats.seat_of_ped(local_ped) == Some(seat) {
                self.seat_cycle.slide = None;
                self.log_info(logger, format!("[seat_key] slid to seat {seat} after {:.1} s", now.saturating_duration_since(since).as_secs_f32()));
            } else if now.saturating_duration_since(since) >= SLIDE_MAX {
                self.seat_cycle.slide = None;
                let free = seats.occupants[usize::from(seat)].is_none_or(|p| p == local_ped);
                let ok = free && crate::crash_guard::run("seat-key-warp", || warp_ped_into_vehicle_seat_raw(gt, base, rvas, veh_slab.as_ref(), local_ped, car, raw)).unwrap_or(false);
                self.log_info(logger, format!("[seat_key] slide to seat {seat} not done after {} ms: {}", SLIDE_MAX.as_millis(), if ok { "seated directly" } else { "the seat is no longer free, staying" }));
            }
        }
        if !ASKED.swap(false, Ordering::Relaxed) {
            return;
        }
        if local_ped == 0 || local_veh == 0 {
            return;
        }
        if self.seat_cycle.slide.is_some() {
            self.log_info(logger, "[seat_key] pressed while still sliding: ignored".to_string());
            return;
        }
        let seats = read_vehicle_seats(gt, base, rvas, veh_slab.as_ref(), ped_slab.as_ref(), local_veh);
        let Some(cur) = seats.seat_of_ped(local_ped) else {
            self.log_info(logger, "[seat_key] our seat could not be read: not moved".to_string());
            return;
        };
        if cur == 0 && speed_mps > DRIVER_MAX_MPS {
            toast("Stop the car to change seats");
            self.log_info(logger, format!("[seat_key] driver at {speed_mps:.1} m/s: not moved"));
            return;
        }
        let Some(next) = next_free_seat(cur, seats.max_seats, |s| seats.occupants[usize::from(s)].is_some()) else {
            toast("No free seat");
            self.log_info(logger, format!("[seat_key] no free seat (seat {cur} of {})", seats.max_seats));
            return;
        };
        let Some(raw) = raw_of(&seats, next) else {
            self.log_info(logger, format!("[seat_key] seat {next} has no game seat number: not moved"));
            return;
        };
        // Driver and front passenger: the game's own slide.
        if matches!((cur, next), (0, 1) | (1, 0)) {
            let started = crate::crash_guard::run("seat-key-slide", || {
                let ph = get_script_handle(gt, base, rvas, local_ped)?;
                let vh = get_script_handle(gt, base, rvas, local_veh)?;
                let f = rvas.get("native.task_shuffle_to_next_vehicle_seat").unwrap_or(TASK_SHUFFLE_TO_NEXT_VEHICLE_SEAT);
                natives::call(gt, base, f, &[Arg::Handle(ph), Arg::Handle(vh), Arg::I32(0)])
            })
            .flatten()
            .is_some();
            if started {
                self.seat_cycle.slide = Some((local_veh, next, raw, now));
                self.log_info(logger, format!("[seat_key] sliding from seat {cur} to seat {next}"));
                return;
            }
        }
        let ok = crate::crash_guard::run("seat-key-warp", || warp_ped_into_vehicle_seat_raw(gt, base, rvas, veh_slab.as_ref(), local_ped, local_veh, raw)).unwrap_or(false);
        self.log_info(logger, format!("[seat_key] seat {cur} -> {next} (game seat {raw}): {}", if ok { "moved" } else { "failed" }));
        if !ok {
            toast("Could not change seats");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_seat_goes_in_order_skips_taken_and_wraps() {
        let taken = |set: &'static [u8]| move |s: u8| set.contains(&s);
        assert_eq!(next_free_seat(0, 4, taken(&[0])), Some(1));
        assert_eq!(next_free_seat(1, 4, taken(&[1, 2])), Some(3));
        assert_eq!(next_free_seat(3, 4, taken(&[3])), Some(0), "wraps to the driver seat");
        assert_eq!(next_free_seat(3, 4, taken(&[0, 3])), Some(1));
        assert_eq!(next_free_seat(1, 2, taken(&[0, 1])), None, "full");
        assert_eq!(next_free_seat(0, 1, taken(&[0])), None, "one seat");
    }
}
