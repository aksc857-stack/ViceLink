// SPDX-License-Identifier: GPL-3.0-or-later
//! Work that must run on the title's script thread (0.25.1).
//!
//! The UI's field notify (title+0x1517F10) reads the calling script's context: from any other
//! thread it reads through a null pointer and closes the game (0.25.0, the first connect). The
//! scripts tell the UI of a changed field through a native (title+0x44CC9A0) many times a second,
//! so its entry is hooked: the title's code runs first, then the jobs queued here, on the script's
//! own thread, right where the title's own code notifies.
//!
//! Installing the hook and every job run under [`crate::crash_guard`]: if the game ever closes
//! there, the next start turns that part off instead of closing again.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

use crate::phone::entry_hook::{self, Entry, Hooked};

/// The scripts' "a field changed" native: `(cell, ctx)`.
const FIELD: Entry = Entry {
    what: "field",
    rva: 0x44C_C9A0,
    bytes: &[0x56, 0x57, 0x48, 0x83, 0xEC, 0x28, 0x83, 0x79, 0x10, 0x00, 0x48, 0x89, 0xCE, 0x78, 0x28],
    moved: 6,
};
/// Calls through the hook before it counts as proven (its crash marker goes then).
const PROVEN_AFTER: u32 = 300;
/// At most this many jobs wait; more are dropped (each says so in the log).
const MOST_JOBS: usize = 16;
pub const GUARD_HOOK: &str = "script-thread-hook";

type Job = Box<dyn FnOnce(usize) + Send>;

static TRAMPOLINE: AtomicUsize = AtomicUsize::new(0);
static BASE: AtomicUsize = AtomicUsize::new(0);
static HOOKED: AtomicBool = AtomicBool::new(false);
static TRIED: AtomicBool = AtomicBool::new(false);
static PENDING: AtomicBool = AtomicBool::new(false);
static CALLS: AtomicU32 = AtomicU32::new(0);
static JOBS: Mutex<Vec<Job>> = Mutex::new(Vec::new());
static UNDO: Mutex<Option<Hooked>> = Mutex::new(None);

fn note(line: String) {
    if let Some(l) = crate::diag::log() {
        l.info(line);
    }
}

/// Hooks the entry once (game thread). `false`: jobs cannot run (the log says why).
pub fn ensure(base: u64) -> bool {
    if HOOKED.load(Ordering::Acquire) {
        return true;
    }
    if TRIED.swap(true, Ordering::AcqRel) || base == 0 {
        return false;
    }
    let base = base as usize;
    BASE.store(base, Ordering::Release);
    crate::phone::pool::set_title(base as u64);
    // The marker stays until the hook has carried PROVEN_AFTER calls: a wrong hook closes the game
    // at the first call, not here.
    let r = if crate::crash_guard::begin(GUARD_HOOK) { hook(base) } else { Err("turned off after a crash".into()) };
    match r {
        Ok(()) => {
            note("[script] the field notify is followed: UI work runs on the script's own thread".into());
            true
        }
        Err(e) => {
            crate::crash_guard::end(GUARD_HOOK);
            note(format!("[script] no script-thread hook ({e}): the money shows on the game's screen the next time it draws money"));
            false
        }
    }
}

fn hook(base: usize) -> Result<(), String> {
    let ready = entry_hook::prepare(base, &[(&FIELD, on_field as *const () as usize)])?;
    TRAMPOLINE.store(ready.trampolines[0], Ordering::Release);
    let h = entry_hook::commit(ready)?;
    *UNDO.lock().unwrap_or_else(|e| e.into_inner()) = Some(h);
    HOOKED.store(true, Ordering::Release);
    Ok(())
}

/// Whether jobs run.
pub fn ready() -> bool {
    HOOKED.load(Ordering::Acquire)
}

/// Queues `job` (it gets the game's base) for the script thread's next field notify.
pub fn later(job: impl FnOnce(usize) + Send + 'static) -> bool {
    if !ready() {
        return false;
    }
    let mut jobs = JOBS.lock().unwrap_or_else(|e| e.into_inner());
    if jobs.len() >= MOST_JOBS {
        note("[script] too many jobs waiting: one dropped".into());
        return false;
    }
    jobs.push(Box::new(job));
    PENDING.store(true, Ordering::Release);
    true
}

extern "system" fn on_field(cell: usize, ctx: usize) {
    // SAFETY: set before the entry was patched; the trampoline does what the title's entry did.
    let go: extern "system" fn(usize, usize) = unsafe { std::mem::transmute(TRAMPOLINE.load(Ordering::Acquire)) };
    go(cell, ctx);
    if CALLS.load(Ordering::Relaxed) < PROVEN_AFTER && CALLS.fetch_add(1, Ordering::AcqRel) + 1 == PROVEN_AFTER {
        crate::crash_guard::end(GUARD_HOOK);
        note(format!("[script] the hook carried {PROVEN_AFTER} calls: proven"));
    }
    if PENDING.load(Ordering::Acquire) {
        // A job may notify a field itself: it comes back here, finds the list taken, and goes on.
        let jobs = {
            let Ok(mut j) = JOBS.try_lock() else { return };
            PENDING.store(false, Ordering::Release);
            std::mem::take(&mut *j)
        };
        let base = BASE.load(Ordering::Acquire);
        for job in jobs {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job(base)));
        }
    }
}

/// Before the mod unloads: the entry back.
pub fn unhook() {
    if !HOOKED.swap(false, Ordering::AcqRel) {
        return;
    }
    if let Some(h) = UNDO.lock().unwrap_or_else(|e| e.into_inner()).take() {
        entry_hook::restore(&h);
    }
}
