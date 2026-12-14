// SPDX-License-Identifier: GPL-3.0-or-later
//! The last [`RING_LEN`] entity deletes we asked the game for (0.20.0 crash proof).
//!
//! Two host crashes in co-op read a ped or a handle in teardown. Every `destroy_entity` call of
//! ours is noted here (pointer, entity id, kind, reason, occupants, time); the crash logger in
//! `vicelink-mp` writes the ring into the log when the game crashes, so a crash right after one
//! of our deletes shows which. Fixed size, no allocation when recording.

use std::sync::Mutex;
use std::time::Instant;

pub const RING_LEN: usize = 64;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Kind {
    #[default]
    Ped,
    Vehicle,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Entry {
    pub ptr: u64,
    pub entity_id: u32,
    pub kind: Kind,
    pub reason: &'static str,
    /// Peds seated in a vehicle when it was deleted (0 for peds).
    pub occupants: u8,
    /// Milliseconds since the first delete of this process.
    pub at_ms: u64,
}

struct Ring {
    start: Option<Instant>,
    next: usize,
    len: usize,
    entries: [Entry; RING_LEN],
}

static RING: Mutex<Ring> = Mutex::new(Ring {
    start: None,
    next: 0,
    len: 0,
    entries: [Entry { ptr: 0, entity_id: 0, kind: Kind::Ped, reason: "", occupants: 0, at_ms: 0 }; RING_LEN],
});

/// Notes one delete (call right before `destroy_entity`).
pub fn record(kind: Kind, ptr: u64, entity_id: u32, reason: &'static str, occupants: u8) {
    let mut r = RING.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    let at_ms = now.saturating_duration_since(*r.start.get_or_insert(now)).as_millis() as u64;
    let i = r.next;
    r.entries[i] = Entry { ptr, entity_id, kind, reason, occupants, at_ms };
    r.next = (i + 1) % RING_LEN;
    r.len = (r.len + 1).min(RING_LEN);
}

/// Oldest-to-newest copy of the ring (`.1` entries valid), and the time now on the ring's clock.
/// `None` when the ring is busy: a crash handler must never wait on it.
pub fn try_snapshot() -> Option<([Entry; RING_LEN], usize, u64)> {
    let r = RING.try_lock().ok()?;
    let mut out = [Entry::default(); RING_LEN];
    let first = (r.next + RING_LEN - r.len) % RING_LEN;
    for (k, slot) in out.iter_mut().enumerate().take(r.len) {
        *slot = r.entries[(first + k) % RING_LEN];
    }
    let now_ms = r.start.map_or(0, |s| Instant::now().saturating_duration_since(s).as_millis() as u64);
    Some((out, r.len, now_ms))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_last_64_in_order() {
        for i in 0..100u64 {
            record(if i % 2 == 0 { Kind::Ped } else { Kind::Vehicle }, 0x1000 + i, i as u32, "test", 0);
        }
        let (e, n, _) = try_snapshot().unwrap();
        assert_eq!(n, RING_LEN);
        // Other tests may record too; the newest of ours are still in order.
        let ours: Vec<u64> = e[..n].iter().filter(|x| x.reason == "test").map(|x| x.ptr).collect();
        assert!(ours.windows(2).all(|w| w[0] < w[1]));
        assert_eq!(*ours.last().unwrap(), 0x1000 + 99);
    }
}
