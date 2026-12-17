//! Safety valve (0.25.0): a bug met by one message, command or tick is caught and logged, and the
//! server keeps running for everyone (before, one panic ended the server loop).

use std::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Mutex, Once};

static LAST: Mutex<String> = Mutex::new(String::new());
static HOOK: Once = Once::new();

thread_local! {
    static GUARDED: Cell<bool> = const { Cell::new(false) };
}

fn payload_text(p: &(dyn std::any::Any + Send)) -> String {
    p.downcast_ref::<&str>().map(|s| (*s).to_owned()).or_else(|| p.downcast_ref::<String>().cloned()).unwrap_or_else(|| "a panic".into())
}

/// Keeps the message and place of a panic inside [`run`] for its log line; panics elsewhere go to
/// the hook that was there before. Once per process.
pub fn install() {
    HOOK.call_once(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if GUARDED.with(Cell::get) {
                let at = info.location().map_or_else(|| "?".into(), |l| format!("{}:{}", l.file(), l.line()));
                *LAST.lock().unwrap_or_else(|e| e.into_inner()) = format!("{} at {at}", payload_text(info.payload()));
            } else {
                prev(info);
            }
        }));
    });
}

/// Runs `f`; a panic inside comes back as `Err(what and where)`.
pub fn run<T>(f: impl FnOnce() -> T) -> Result<T, String> {
    let was = GUARDED.with(|g| g.replace(true));
    let r = catch_unwind(AssertUnwindSafe(f));
    GUARDED.with(|g| g.set(was));
    r.map_err(|p| {
        let last = std::mem::take(&mut *LAST.lock().unwrap_or_else(|e| e.into_inner()));
        if last.is_empty() { payload_text(&*p) } else { last }
    })
}

/// Log the 1st, 2nd, 4th, 8th… fault of one kind, so a fault every tick cannot flood the log.
pub fn worth_logging(count: u64) -> bool {
    count.is_power_of_two()
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_panic_becomes_an_error_with_its_place() {
        super::install();
        assert_eq!(super::run(|| 5), Ok(5));
        let e = super::run(|| -> i32 { panic!("bad input") }).unwrap_err();
        assert!(e.starts_with("bad input at ") && e.contains("safety.rs"), "{e}");
        assert!([1, 2, 4, 8].iter().all(|&n| super::worth_logging(n)) && !super::worth_logging(3));
    }
}
