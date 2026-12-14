// SPDX-License-Identifier: GPL-3.0-or-later
//! Step markers and breadcrumbs for one thread (the game thread, or the server loop).
//!
//! The owner thread opens steps with guards (`let _s = TRACK.step("npc.spawn")`). Each guard
//! keeps the "current step" stack up to date, and a recorded step also leaves an enter and an
//! exit breadcrumb in a fixed ring. Any other thread (the hang watcher, a crash handler) can read
//! both at any time.
//!
//! Hot-path cost: no allocation, no lock, no syscall besides `Instant::now()`; a few relaxed
//! atomic stores and one `fetch_add` per breadcrumb (about 0.1 µs per guard).
//!
//! Names are `&'static str`; each is stored as one packed `u64` (pointer << 16 | length), so a
//! reader can never see half of one name and half of another.

use std::fmt;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering, fence};
use std::time::Instant;

/// Breadcrumbs kept (enter and exit each take one).
pub const RING: usize = 256;
/// Nested open steps tracked by name (deeper ones still count, but show as `…`).
const STACK: usize = 16;
/// Different step names the worst-times table can hold.
const WORST: usize = 48;
/// A step at least this long is noted in the worst-times table.
pub const NOTE_STEP_US: u64 = 1_000;
/// Marks an enter breadcrumb (an exit stores its duration).
const OPEN: u64 = u64::MAX;

/// Microseconds since the first call in this process (a shared clock for every [`Track`]).
pub fn now_us() -> u64 {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    EPOCH.get_or_init(Instant::now).elapsed().as_micros().min(u128::from(u64::MAX - 1)) as u64
}

fn pack(name: &'static str) -> u64 {
    let p = name.as_ptr() as usize as u64;
    if name.is_empty() || p >> 48 != 0 {
        return 0;
    }
    (p << 16) | name.len().min(0xFFFF) as u64
}

fn unpack(v: u64) -> &'static str {
    if v == 0 {
        return "?";
    }
    let (p, len) = ((v >> 16) as usize, (v & 0xFFFF) as usize);
    // SAFETY: every non-zero value was made by `pack` from a `&'static str` (one atomic store,
    // never torn), so `p..p+len` is inside that string, which lives for the whole program.
    let bytes = unsafe { std::slice::from_raw_parts(p as *const u8, len) };
    std::str::from_utf8(bytes).unwrap_or("?")
}

struct Crumb {
    /// Event number + 1 once complete; 0 while being written.
    seq: AtomicU64,
    name: AtomicU64,
    at_us: AtomicU64,
    /// [`OPEN`] for an enter, else the step's duration.
    dur_us: AtomicU64,
    arg: AtomicU64,
    frame: AtomicU64,
}

impl Crumb {
    const fn new() -> Self {
        Self {
            seq: AtomicU64::new(0),
            name: AtomicU64::new(0),
            at_us: AtomicU64::new(0),
            dur_us: AtomicU64::new(0),
            arg: AtomicU64::new(0),
            frame: AtomicU64::new(0),
        }
    }
}

struct Open {
    name: AtomicU64,
    since_us: AtomicU64,
    arg: AtomicU64,
}

impl Open {
    const fn new() -> Self {
        Self { name: AtomicU64::new(0), since_us: AtomicU64::new(0), arg: AtomicU64::new(0) }
    }
}

struct Worst {
    name: AtomicU64,
    max_us: AtomicU64,
    count: AtomicU64,
}

impl Worst {
    const fn new() -> Self {
        Self { name: AtomicU64::new(0), max_us: AtomicU64::new(0), count: AtomicU64::new(0) }
    }
}

/// One breadcrumb as read back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CrumbView {
    pub name: &'static str,
    pub at_us: u64,
    /// `None` for an enter.
    pub dur_us: Option<u64>,
    pub arg: u64,
    pub frame: u64,
}

/// One open step as read back (outermost first).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpenView {
    pub name: &'static str,
    pub since_us: u64,
    pub arg: u64,
}

/// Steps, breadcrumbs and counters of one thread. Lives in a `static` (see [`crate::GAME`]).
pub struct Track {
    head: AtomicU64,
    ring: [Crumb; RING],
    depth: AtomicUsize,
    stack: [Open; STACK],
    frames: AtomicU64,
    /// An outermost step this long counts as one slow frame / slow tick.
    slow_top_us: u64,
    slow: AtomicU64,
    stalls: AtomicU64,
    worst: [Worst; WORST],
}

impl Track {
    pub const fn new(slow_top_us: u64) -> Self {
        Self {
            head: AtomicU64::new(0),
            ring: [const { Crumb::new() }; RING],
            depth: AtomicUsize::new(0),
            stack: [const { Open::new() }; STACK],
            frames: AtomicU64::new(0),
            slow_top_us,
            slow: AtomicU64::new(0),
            stalls: AtomicU64::new(0),
            worst: [const { Worst::new() }; WORST],
        }
    }

    /// A step that leaves enter/exit breadcrumbs: for rare, risky calls (spawn, destroy, teleport).
    #[inline]
    pub fn step(&self, name: &'static str) -> StepGuard<'_> {
        self.enter(name, 0, true)
    }

    /// [`Self::step`] with a number shown next to the name (a model hash, an entity handle).
    #[inline]
    pub fn step_n(&self, name: &'static str, arg: u64) -> StepGuard<'_> {
        self.enter(name, arg, true)
    }

    /// A step that only marks where the thread is (no breadcrumbs): for every-frame work, so it
    /// does not push the rare steps out of the ring.
    #[inline]
    pub fn quiet(&self, name: &'static str) -> StepGuard<'_> {
        self.enter(name, 0, false)
    }

    /// [`Self::quiet`] with a number.
    #[inline]
    pub fn quiet_n(&self, name: &'static str, arg: u64) -> StepGuard<'_> {
        self.enter(name, arg, false)
    }

    /// Counts one frame (tick) of the owner thread: the watcher's sign of life.
    #[inline]
    pub fn frame(&self) {
        self.frames.fetch_add(1, Ordering::Relaxed);
    }

    pub fn frames(&self) -> u64 {
        self.frames.load(Ordering::Relaxed)
    }

    /// Breadcrumbs written so far (also a position for [`Self::slowest_since`]).
    pub fn events(&self) -> u64 {
        self.head.load(Ordering::Acquire)
    }

    /// Outermost steps that took at least the slow threshold.
    pub fn slow_count(&self) -> u64 {
        self.slow.load(Ordering::Relaxed)
    }

    pub const fn slow_threshold_us(&self) -> u64 {
        self.slow_top_us
    }

    /// Stalls the watcher reported.
    pub fn stall_count(&self) -> u64 {
        self.stalls.load(Ordering::Relaxed)
    }

    pub(crate) fn note_stall(&self) {
        self.stalls.fetch_add(1, Ordering::Relaxed);
    }

    fn enter(&self, name: &'static str, arg: u64, record: bool) -> StepGuard<'_> {
        let packed = pack(name);
        let now = now_us();
        let level = self.depth.load(Ordering::Relaxed);
        if let Some(o) = self.stack.get(level) {
            o.name.store(packed, Ordering::Relaxed);
            o.since_us.store(now, Ordering::Relaxed);
            o.arg.store(arg, Ordering::Relaxed);
        }
        self.depth.store(level + 1, Ordering::Release);
        if record {
            self.push(packed, now, OPEN, arg);
        }
        StepGuard { track: self, name: packed, level, start_us: now, arg, record }
    }

    fn push(&self, name: u64, at_us: u64, dur_us: u64, arg: u64) {
        let i = self.head.fetch_add(1, Ordering::Relaxed);
        let c = &self.ring[(i % RING as u64) as usize];
        c.seq.store(0, Ordering::Relaxed);
        fence(Ordering::Release);
        c.name.store(name, Ordering::Relaxed);
        c.at_us.store(at_us, Ordering::Relaxed);
        c.dur_us.store(dur_us, Ordering::Relaxed);
        c.arg.store(arg, Ordering::Relaxed);
        c.frame.store(self.frames.load(Ordering::Relaxed), Ordering::Relaxed);
        c.seq.store(i + 1, Ordering::Release);
    }

    fn note_worst(&self, name: u64, dur_us: u64) {
        let wanted = unpack(name);
        for w in &self.worst {
            let mut n = w.name.load(Ordering::Relaxed);
            if n == 0 {
                n = match w.name.compare_exchange(0, name, Ordering::Relaxed, Ordering::Relaxed) {
                    Ok(_) => name,
                    Err(other) => other,
                };
            }
            if n == name || unpack(n) == wanted {
                w.max_us.fetch_max(dur_us, Ordering::Relaxed);
                w.count.fetch_add(1, Ordering::Relaxed);
                return;
            }
        }
    }

    /// Clears the worst-times table (at a session start).
    pub fn reset_worst(&self) {
        for w in &self.worst {
            w.name.store(0, Ordering::Relaxed);
            w.max_us.store(0, Ordering::Relaxed);
            w.count.store(0, Ordering::Relaxed);
        }
    }

    /// Steps that took at least [`NOTE_STEP_US`]: `(name, longest µs, times)`, longest first.
    pub fn worst(&self) -> Vec<(&'static str, u64, u64)> {
        let mut v: Vec<_> = self
            .worst
            .iter()
            .filter_map(|w| {
                let n = w.name.load(Ordering::Relaxed);
                (n != 0).then(|| (unpack(n), w.max_us.load(Ordering::Relaxed), w.count.load(Ordering::Relaxed)))
            })
            .filter(|w| w.2 > 0)
            .collect();
        v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
        v
    }

    /// The last `max` breadcrumbs, oldest first. Ones being overwritten right now are skipped.
    pub fn crumbs(&self, max: usize, mut f: impl FnMut(u64, CrumbView)) {
        let head = self.head.load(Ordering::Acquire);
        let n = (max.min(RING) as u64).min(head);
        for i in head - n..head {
            let c = &self.ring[(i % RING as u64) as usize];
            let s1 = c.seq.load(Ordering::Acquire);
            let view = CrumbView {
                name: unpack(c.name.load(Ordering::Relaxed)),
                at_us: c.at_us.load(Ordering::Relaxed),
                dur_us: Some(c.dur_us.load(Ordering::Relaxed)).filter(|d| *d != OPEN),
                arg: c.arg.load(Ordering::Relaxed),
                frame: c.frame.load(Ordering::Relaxed),
            };
            fence(Ordering::Acquire);
            let s2 = c.seq.load(Ordering::Relaxed);
            if s1 == i + 1 && s2 == s1 {
                f(i, view);
            }
        }
    }

    /// Open steps, outermost first, and how deep the thread really is.
    pub fn open_steps(&self, mut f: impl FnMut(OpenView)) -> usize {
        let depth = self.depth.load(Ordering::Acquire);
        for o in &self.stack[..depth.min(STACK)] {
            f(OpenView {
                name: unpack(o.name.load(Ordering::Relaxed)),
                since_us: o.since_us.load(Ordering::Relaxed),
                arg: o.arg.load(Ordering::Relaxed),
            });
        }
        depth
    }

    /// `"a > b > c"` (with `#arg` where set), or `None` outside every step.
    pub fn current_path(&self) -> Option<(String, u64)> {
        let mut path = String::new();
        let mut since = 0;
        let depth = self.open_steps(|o| {
            if !path.is_empty() {
                path.push_str(" > ");
            }
            path.push_str(o.name);
            if o.arg != 0 {
                path.push_str(&format!(" #{:#x}", o.arg));
            }
            since = o.since_us;
        });
        if depth > STACK {
            path.push_str(" > …");
        }
        (depth > 0).then_some((path, since))
    }

    /// The longest steps that ended after breadcrumb `since` (from [`Self::events`]), as
    /// `"name 12.3 ms, …"`: what made a slow tick slow.
    pub fn slowest_since(&self, since: u64, top: usize) -> String {
        let mut v: Vec<(&'static str, u64)> = Vec::new();
        self.crumbs(RING, |i, c| {
            if i >= since
                && let Some(d) = c.dur_us
            {
                v.push((c.name, d));
            }
        });
        v.sort_by_key(|e| std::cmp::Reverse(e.1));
        v.truncate(top);
        v.iter().map(|(n, d)| format!("{n} {:.1} ms", *d as f64 / 1000.0)).collect::<Vec<_>>().join(", ")
    }

    /// Writes the last `max` breadcrumbs, one per line, times relative to now. Allocation-free
    /// apart from what `out` does, so a crash handler can pass a fixed buffer.
    pub fn write_crumbs(&self, out: &mut dyn fmt::Write, max: usize) -> fmt::Result {
        let now = now_us();
        let mut res = Ok(());
        self.crumbs(max, |_, c| {
            if res.is_err() {
                return;
            }
            let ago = now.saturating_sub(c.at_us) as f64 / 1_000_000.0;
            res = match c.dur_us {
                None => write!(out, "  -{ago:.3} s  frame {}  > {}", c.frame, c.name),
                Some(d) => write!(out, "  -{ago:.3} s  frame {}  < {} ({:.2} ms)", c.frame, c.name, d as f64 / 1000.0),
            };
            if res.is_ok() && c.arg != 0 {
                res = write!(out, " #{:#x}", c.arg);
            }
            if res.is_ok() {
                res = out.write_char('\n');
            }
        });
        res
    }
}

/// Closes its step when dropped (also during a panic unwind).
#[must_use = "a step lasts as long as its guard: bind it with `let _s = ...`"]
pub struct StepGuard<'a> {
    track: &'a Track,
    name: u64,
    level: usize,
    start_us: u64,
    arg: u64,
    record: bool,
}

impl Drop for StepGuard<'_> {
    fn drop(&mut self) {
        let t = self.track;
        let now = now_us();
        let dur = now.saturating_sub(self.start_us);
        t.depth.store(self.level, Ordering::Release);
        if self.record {
            t.push(self.name, now, dur, self.arg);
        }
        if self.level == 0 && dur >= t.slow_top_us {
            t.slow.fetch_add(1, Ordering::Relaxed);
        }
        if dur >= NOTE_STEP_US {
            t.note_worst(self.name, dur);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_nest_and_unwind_the_stack() {
        let t = Track::new(1_000_000);
        assert!(t.current_path().is_none());
        {
            let _a = t.quiet("sync.npcs");
            {
                let _b = t.step_n("npc.spawn", 0xabc);
                assert_eq!(t.current_path().unwrap().0, "sync.npcs > npc.spawn #0xabc");
            }
            assert_eq!(t.current_path().unwrap().0, "sync.npcs");
        }
        assert!(t.current_path().is_none());
        let mut seen = Vec::new();
        t.crumbs(100, |_, c| seen.push((c.name, c.dur_us.is_some(), c.arg)));
        // The quiet step leaves no breadcrumb; the recorded one leaves enter and exit.
        assert_eq!(seen, vec![("npc.spawn", false, 0xabc), ("npc.spawn", true, 0xabc)]);
    }

    #[test]
    fn ring_keeps_the_newest_and_dump_formats_them() {
        let t = Track::new(1_000_000);
        for _ in 0..(RING + 10) {
            let _s = t.step("model.request");
        }
        t.frame();
        {
            let _s = t.step("ped.destroy");
        }
        let mut n = 0;
        let mut last = "";
        t.crumbs(100, |_, c| {
            n += 1;
            last = c.name;
        });
        assert_eq!((n, last), (100, "ped.destroy"));
        let mut s = String::new();
        t.write_crumbs(&mut s, 2).unwrap();
        assert_eq!(s.lines().count(), 2);
        assert!(s.contains("frame 1  > ped.destroy"), "{s}");
        assert!(s.contains("< ped.destroy ("), "{s}");
    }

    #[test]
    fn slow_and_worst_steps_are_counted() {
        let t = Track::new(0); // every outermost step is "slow"
        {
            let _outer = t.quiet("tick");
            let _inner = t.quiet("inner");
        }
        assert_eq!(t.slow_count(), 1, "only the outermost step counts");
        t.note_worst(pack("npcs"), 5_000);
        t.note_worst(pack("npcs"), 2_000);
        t.note_worst(pack("players"), 9_000);
        assert_eq!(t.worst()[..2], [("players", 9_000, 1), ("npcs", 5_000, 2)]);
        let since = t.events();
        {
            let _s = t.step("srv.npc");
        }
        assert!(t.slowest_since(since, 3).starts_with("srv.npc "));
        t.reset_worst();
        assert!(t.worst().is_empty());
    }

    #[test]
    fn deep_nesting_is_shown_cut() {
        let t = Track::new(1_000_000);
        let guards: Vec<_> = (0..STACK + 2).map(|_| t.quiet("x")).collect();
        assert!(t.current_path().unwrap().0.ends_with("> …"));
        guards.into_iter().rev().for_each(drop);
        assert!(t.current_path().is_none());
    }
}
