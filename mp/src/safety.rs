//! Safety valve (0.25.0): a bug in one part of the mod never takes the game down.
//!
//! Each part (a sync module, the game tick, the overlay, the menu loop) runs inside [`guard`]. A
//! panic there is caught; the panic hook (`logger::install_panic_hook`) has already written where
//! and why. The player sees one toast asking to send the logs. A part that fails [`TRIP_AFTER`]
//! times rests for [`REST`] so a fault repeated every frame cannot load the game.
//!
//! Faults in the game's own code (a native called with a bad handle) are not Rust panics and
//! cannot be caught here: those are prevented by checking handles before each call.

use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Faults in a row before a part rests.
pub const TRIP_AFTER: u32 = 3;
/// How long a tripped part is skipped.
pub const REST: Duration = Duration::from_secs(30);
/// At most one toast this often, whatever fails.
const TOAST_EVERY: Duration = Duration::from_secs(60);

/// What the player reads (translated by the UI's table).
pub const NOTICE: &str = "Vice Link skipped an error; the game is safe. Type /sendlogs to send logs to fix it";

#[derive(Default)]
struct Part {
    faults: u32,
    resting_until: Option<Instant>,
}

struct State {
    parts: HashMap<&'static str, Part>,
    toasted: Option<Instant>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn with<T>(f: impl FnOnce(&mut State) -> T) -> T {
    let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(|| State { parts: HashMap::new(), toasted: None }))
}

/// `true` while `what` rests after repeated faults.
pub fn resting(what: &'static str, now: Instant) -> bool {
    with(|s| s.parts.get(what).and_then(|p| p.resting_until).is_some_and(|t| now < t))
}

/// Runs `f`; a panic inside is caught and reported, and `None` comes back. Skips `f` (and
/// returns `None`) while `what` rests.
pub fn guard<T>(what: &'static str, f: impl FnOnce() -> T) -> Option<T> {
    let now = Instant::now();
    if resting(what, now) {
        return None;
    }
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(v) => Some(v),
        Err(_) => {
            fault(what, now);
            None
        }
    }
}

/// Records a caught fault of `what`: counts it, rests the part after [`TRIP_AFTER`], logs, and
/// shows the toast (at most once per [`TOAST_EVERY`]).
pub fn fault(what: &'static str, now: Instant) {
    let (rests, toast) = with(|s| {
        let p = s.parts.entry(what).or_default();
        if p.resting_until.is_some_and(|t| now >= t) {
            p.resting_until = None;
        }
        p.faults += 1;
        let rests = p.faults >= TRIP_AFTER;
        if rests {
            p.faults = 0;
            p.resting_until = Some(now + REST);
        }
        let toast = s.toasted.is_none_or(|t| now.duration_since(t) >= TOAST_EVERY);
        if toast {
            s.toasted = Some(now);
        }
        (rests, toast)
    });
    if let Some(log) = crate::diag::log() {
        if rests {
            log.error(format!("[safety] {what}: failed {TRIP_AFTER} times, skipped for {} s (the game keeps running)", REST.as_secs()));
        } else {
            log.error(format!("[safety] {what}: an error was caught and skipped (the game keeps running)"));
        }
    }
    if toast {
        crate::toasts::push(crate::toasts::ToastKind::Warn, NOTICE, now);
        let _ = crate::sound::play(crate::sound::Cue::Error);
    }
}

#[cfg(test)]
pub(crate) fn reset_for_tests() {
    *STATE.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_panic_is_caught_and_a_failing_part_rests() {
        reset_for_tests();
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        assert_eq!(guard("test.ok", || 7), Some(7));
        for _ in 0..TRIP_AFTER {
            assert_eq!(guard("test.bad", || -> i32 { panic!("boom") }), None);
        }
        std::panic::set_hook(prev);
        let mut ran = false;
        assert_eq!(guard("test.bad", || ran = true), None);
        assert!(!ran, "a tripped part is skipped");
        assert!(resting("test.bad", Instant::now()));
        assert!(!resting("test.bad", Instant::now() + REST));
        assert_eq!(guard("test.ok", || 8), Some(8), "other parts go on");
    }
}
