// SPDX-License-Identifier: GPL-3.0-or-later
//! Memory figures every 30 s of a session (0.21.0): one `[mem]` line with the game process's
//! working set and private bytes, its GPU memory, the free RAM, and what we hold ourselves (copies,
//! shared people and cars, blips). A session that ran out of memory (free RAM 1.1 GB, frame rate
//! 53 -> 34) had no figures at all; with these lines a growing number of ours shows at once.
//!
//! Our own GPU use is fixed (the overlay makes its font and icon textures, one upload ring and two
//! descriptor heaps once per device; the news picture reuses its reserved slot), so the GPU figure
//! is the game's.

use std::time::{Duration, Instant};

use crate::logger::LogHandle;
use crate::sync::world::with_world;
use crate::sync::{SessionStartInfo, SyncModule, TickCtx};

pub const SUMMARY_INTERVAL: Duration = Duration::from_secs(30);
const MB: u64 = 1024 * 1024;

#[derive(Default)]
pub struct MemWatchModule {
    logger: Option<LogHandle>,
    last: Option<Instant>,
    /// Working set and private bytes at the first line of the session (growth since then).
    first: Option<(u64, u64)>,
}

impl MemWatchModule {
    pub fn new(logger: Option<LogHandle>) -> Self {
        Self { logger, ..Self::default() }
    }
}

/// `"+123"` / `"-4"`: change in MB since the session's first line.
fn delta_mb(now: u64, first: u64) -> String {
    format!("{:+}", (now as i64 - first as i64) / MB as i64)
}

impl SyncModule for MemWatchModule {
    fn name(&self) -> &'static str {
        "mem_watch"
    }

    fn attach_logger(&mut self, logger: LogHandle) {
        self.logger = Some(logger);
    }

    fn on_session_start(&mut self, _info: &SessionStartInfo) {
        self.last = None;
        self.first = None;
    }

    fn on_tick(&mut self, ctx: &mut TickCtx<'_>) {
        if self.last.is_some_and(|t| ctx.now.saturating_duration_since(t) < SUMMARY_INTERVAL) {
            return;
        }
        self.last = Some(ctx.now);
        let Some(log) = ctx.logger.or(self.logger.as_ref()) else { return };
        let process = match process_memory() {
            Some((ws, private)) => {
                let (ws0, p0) = *self.first.get_or_insert((ws, private));
                format!(
                    "working set {} MB ({} since the start), private {} MB ({})",
                    ws / MB,
                    delta_mb(ws, ws0),
                    private / MB,
                    delta_mb(private, p0)
                )
            }
            None => "process figures unknown".into(),
        };
        let pool = vicelink_game::heap::pool_heap(ctx.title_base)
            .map_or_else(|| "unknown".into(), |(used, total)| format!("{} of {} MB ({:.1} %)", used / MB, total / MB, used as f64 * 100.0 / total as f64));
        let gpu = gpu_memory().map_or_else(|| "unknown".into(), |(used, budget)| format!("{} MB of {} MB budget", used / MB, budget / MB));
        let ours = with_world(|w| {
            format!(
                "player copies {}, car copies {}, people copies {}, shared seats {}, blips {}, character bodies {}, known positions {}",
                w.player_copies.len(),
                w.vehicle_copies.len(),
                w.npc_copies.len(),
                w.shared_vehicle_seats.len(),
                w.marker_blips.len(),
                w.local_character_peds.len(),
                w.player_positions.len()
            )
        });
        log.info(format!(
            "[mem] game: {process}; game Pool memory {pool}; GPU (game, this process) {gpu}; RAM {} | ours: {ours}",
            vicelink_diag::sysinfo::ram_line()
        ));
    }
}

/// `(working set, private bytes)` of this (the game's) process.
#[cfg(windows)]
fn process_memory() -> Option<(u64, u64)> {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    // SAFETY: zeroed plain-data struct with its size set, as the API asks.
    let mut c: PROCESS_MEMORY_COUNTERS_EX = unsafe { core::mem::zeroed() };
    c.cb = core::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
    // SAFETY: the pseudo handle needs no closing; `c` is valid and `cb` bytes long.
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut c).cast::<PROCESS_MEMORY_COUNTERS>(), c.cb) } != 0;
    ok.then_some((c.WorkingSetSize as u64, c.PrivateUsage as u64))
}

#[cfg(not(windows))]
fn process_memory() -> Option<(u64, u64)> {
    None
}

/// This process's local video memory use and budget, on the adapter where it uses the most.
#[cfg(windows)]
fn gpu_memory() -> Option<(u64, u64)> {
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_QUERY_VIDEO_MEMORY_INFO, IDXGIAdapter3, IDXGIFactory1,
    };
    use windows::core::Interface;
    // SAFETY: plain DXGI factory creation; released when dropped.
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }.ok()?;
    let mut best: Option<(u64, u64)> = None;
    for i in 0..8 {
        // SAFETY: valid factory; an index past the last adapter returns an error.
        let Ok(adapter) = (unsafe { factory.EnumAdapters1(i) }) else { break };
        let Ok(a3) = adapter.cast::<IDXGIAdapter3>() else { continue };
        let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        // SAFETY: `info` is a valid out struct; node 0 exists on every adapter.
        if unsafe { a3.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut info) }.is_ok()
            && best.is_none_or(|(u, _)| info.CurrentUsage > u)
        {
            best = Some((info.CurrentUsage, info.Budget));
        }
    }
    best
}

#[cfg(not(windows))]
fn gpu_memory() -> Option<(u64, u64)> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn growth_is_signed_megabytes() {
        assert_eq!(delta_mb(300 * MB, 100 * MB), "+200");
        assert_eq!(delta_mb(100 * MB, 104 * MB), "-4");
        assert_eq!(delta_mb(5, 5), "+0");
    }

    #[cfg(windows)]
    #[test]
    fn this_process_has_a_working_set() {
        let (ws, private) = process_memory().expect("figures");
        assert!(ws > 0 && private > 0);
    }
}
