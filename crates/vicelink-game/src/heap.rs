// SPDX-License-Identifier: GPL-3.0-or-later
//! The game's "Pool" memory heap (0.21.0). A 0.20.1 follower crashed when this heap was 98.8 %
//! full: the game's allocator (`0x68F130`) found no room and hit its own breakpoint (`0x690555`).
//! That follower had made and dropped about 190 car copies in 3 minutes, most through the
//! model-loading fallback, so copies wait while the heap is nearly full.
//!
//! Studied in the 1.0.2.1 exe: the crash report prints each heap from a table of
//! `(used, total)` u64 pairs at `0x7450E50` (names at `0x6188CB0`: Game Virtual, Resource
//! Virtual, Game Physical, Resource Physical, Unused, Pool, ...). A game task (`0x88ADD0`)
//! refreshes the table from each allocator. "Pool" is entry 5.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::mem::veh_read;

/// The first `used` read (`u64::MAX` before any) and whether a later read differed.
static FIRST_USED: AtomicU64 = AtomicU64::new(u64::MAX);
static MOVED: AtomicBool = AtomicBool::new(false);

pub const POOL_USED_RVA: u64 = 0x0745_0EA0;
pub const POOL_TOTAL_RVA: u64 = 0x0745_0EA8;
/// shortcut: 96 % is a guess between normal play and the 98.8 % crash; set it from the `[mem]` Pool figures of real sessions.
pub const POOL_TIGHT: f64 = 0.96;

/// `(used, total)` bytes of the Pool heap, or `None` when unreadable or not filled in yet.
pub fn pool_heap(base: u64) -> Option<(u64, u64)> {
    if base == 0 {
        return None;
    }
    let used = veh_read::<u64>((base + POOL_USED_RVA) as usize)?;
    let total = veh_read::<u64>((base + POOL_TOTAL_RVA) as usize)?;
    (total > 0 && used <= total).then_some((used, total))
}

/// `"Pool 97.1 % of 512 MB"` for log lines, or `"Pool use unknown"`; `", never changed"` while
/// the figure has stayed the same since the first read.
pub fn pool_text(base: u64) -> String {
    match pool_heap(base) {
        Some((used, total)) if total > 0 => {
            let fixed = if MOVED.load(Ordering::Relaxed) { "" } else { ", never changed" };
            format!("Pool {:.1} % of {} MB{fixed}", used as f64 * 100.0 / total as f64, total >> 20)
        }
        _ => "Pool use unknown".to_owned(),
    }
}

/// True when the Pool heap is at least [`POOL_TIGHT`] full **and** its figure has changed at
/// least once while we played. 0.21.0 logs: the figure never moved in a whole session (94.7 %
/// on one PC, 98.8 % on another from the first second), so on the second PC every new copy
/// waited forever and other players' cars never appeared. A figure that never moves is not a
/// measure of use. Unknown counts as not full (old behaviour).
pub fn pool_tight(base: u64) -> bool {
    pool_heap(base).is_some_and(|(used, total)| {
        let first = FIRST_USED.load(Ordering::Relaxed);
        if first == u64::MAX {
            FIRST_USED.store(used, Ordering::Relaxed);
        } else if first != used {
            MOVED.store(true, Ordering::Relaxed);
        }
        MOVED.load(Ordering::Relaxed) && is_tight(used, total)
    })
}

fn is_tight(used: u64, total: u64) -> bool {
    used as f64 >= total as f64 * POOL_TIGHT
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tight_at_the_crash_level_not_below_the_line() {
        assert!(is_tight(267_235_776, 270_532_592)); // the crash report's figures
        assert!(!is_tight(250_000_000, 270_532_592));
        assert_eq!(pool_heap(0), None);
    }
}
