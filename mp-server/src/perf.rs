// SPDX-License-Identifier: GPL-3.0-or-later
//! Load numbers for the `perf` console command and the load test (`examples/loadtest.rs`):
//! packets and bytes in and out, how long each 20 ms maintenance tick took, how busy the
//! server thread was, and the whole process's CPU use. Kept by the server thread itself, so
//! counting costs no lock.

use std::fmt;
use std::time::{Duration, Instant};

/// Tick samples kept per window (about 20 minutes at 50 ticks a second).
const MAX_TICK_SAMPLES: usize = 65_536;

/// One measuring window, from the last report (or the start) to now.
pub(crate) struct PerfWindow {
    started: Instant,
    cpu_at_start: Option<Duration>,
    pub(crate) pkts_in: u64,
    pub(crate) bytes_in: u64,
    pub(crate) pkts_out: u64,
    pub(crate) bytes_out: u64,
    pub(crate) busy: Duration,
    /// Part of `busy` spent in the send calls (UDP `send_to`, WebSocket queue).
    pub(crate) sending: Duration,
    tick_us: Vec<u32>,
}

impl PerfWindow {
    pub(crate) fn new(now: Instant) -> Self {
        Self {
            started: now,
            cpu_at_start: process_cpu_time(),
            pkts_in: 0,
            bytes_in: 0,
            pkts_out: 0,
            bytes_out: 0,
            busy: Duration::ZERO,
            sending: Duration::ZERO,
            tick_us: Vec::new(),
        }
    }

    pub(crate) fn record_tick(&mut self, took: Duration) {
        if self.tick_us.len() < MAX_TICK_SAMPLES {
            self.tick_us.push(took.as_micros().min(u128::from(u32::MAX)) as u32);
        }
    }

    /// The numbers since the last call, and a fresh window from `now`.
    pub(crate) fn take(&mut self, now: Instant) -> PerfReport {
        let old = std::mem::replace(self, Self::new(now));
        let secs = now.saturating_duration_since(old.started).as_secs_f64().max(0.001);
        let mut ticks = old.tick_us;
        ticks.sort_unstable();
        let pct = |p: f64| ticks.get(((ticks.len() as f64 - 1.0) * p).round().max(0.0) as usize).copied().unwrap_or(0);
        let cpu_pct = match (old.cpu_at_start, self.cpu_at_start) {
            (Some(a), Some(b)) => Some(b.saturating_sub(a).as_secs_f64() / secs * 100.0),
            _ => None,
        };
        PerfReport {
            secs,
            cpu_pct,
            cores: std::thread::available_parallelism().map_or(1, usize::from),
            busy_pct: old.busy.as_secs_f64() / secs * 100.0,
            send_pct: old.sending.as_secs_f64() / secs * 100.0,
            dropped_out: 0,
            pkts_in_s: old.pkts_in as f64 / secs,
            pkts_out_s: old.pkts_out as f64 / secs,
            bytes_in_s: old.bytes_in as f64 / secs,
            bytes_out_s: old.bytes_out as f64 / secs,
            ticks: ticks.len(),
            tick_p50_us: pct(0.50),
            tick_p99_us: pct(0.99),
            tick_max_us: ticks.last().copied().unwrap_or(0),
        }
    }
}

/// Server load over one window. `Display` gives one `perf key=value ...` line (the load test
/// reads it back with [`PerfReport::parse`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PerfReport {
    pub secs: f64,
    /// Whole-process CPU time over wall time, in % of one core (`None` where unsupported).
    pub cpu_pct: Option<f64>,
    pub cores: usize,
    /// Share of wall time the server thread spent handling packets and ticks (100 = saturated:
    /// incoming packets queue up and everyone's ping grows).
    pub busy_pct: f64,
    /// The part of `busy_pct` spent handing packets to the sender threads; the rest is game logic.
    pub send_pct: f64,
    /// Packets dropped in this window because the sender threads fell behind (should be 0).
    pub dropped_out: u64,
    pub pkts_in_s: f64,
    pub pkts_out_s: f64,
    pub bytes_in_s: f64,
    pub bytes_out_s: f64,
    /// Maintenance ticks measured (one every 20 ms) and their durations in microseconds.
    pub ticks: usize,
    pub tick_p50_us: u32,
    pub tick_p99_us: u32,
    pub tick_max_us: u32,
}

impl fmt::Display for PerfReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "perf secs={:.1} cpu_pct={} cores={} busy_pct={:.1} send_pct={:.1} pkts_in_s={:.0} pkts_out_s={:.0} bytes_in_s={:.0} bytes_out_s={:.0} dropped_out={} ticks={} tick_p50_us={} tick_p99_us={} tick_max_us={}",
            self.secs,
            self.cpu_pct.map_or("n/a".to_owned(), |c| format!("{c:.1}")),
            self.cores,
            self.busy_pct,
            self.send_pct,
            self.pkts_in_s,
            self.pkts_out_s,
            self.bytes_in_s,
            self.bytes_out_s,
            self.dropped_out,
            self.ticks,
            self.tick_p50_us,
            self.tick_p99_us,
            self.tick_max_us
        )
    }
}

impl PerfReport {
    /// Reads a line written by `Display` (anything before `perf ` is skipped, e.g. a log prefix).
    pub fn parse(line: &str) -> Option<Self> {
        let rest = &line[line.find("perf secs=")? + 5..];
        let mut r = Self::default();
        for (k, v) in rest.split_whitespace().filter_map(|kv| kv.split_once('=')) {
            let f = || v.parse::<f64>().ok();
            let u = || v.parse::<u32>().ok();
            match k {
                "secs" => r.secs = f()?,
                "cpu_pct" => r.cpu_pct = f(),
                "cores" => r.cores = v.parse().ok()?,
                "busy_pct" => r.busy_pct = f()?,
                "send_pct" => r.send_pct = f()?,
                "pkts_in_s" => r.pkts_in_s = f()?,
                "pkts_out_s" => r.pkts_out_s = f()?,
                "bytes_in_s" => r.bytes_in_s = f()?,
                "bytes_out_s" => r.bytes_out_s = f()?,
                "dropped_out" => r.dropped_out = v.parse().ok()?,
                "ticks" => r.ticks = v.parse().ok()?,
                "tick_p50_us" => r.tick_p50_us = u()?,
                "tick_p99_us" => r.tick_p99_us = u()?,
                "tick_max_us" => r.tick_max_us = u()?,
                _ => {}
            }
        }
        Some(r)
    }
}

/// CPU time used so far by this whole process (every thread), user + system.
#[cfg(target_os = "linux")]
pub fn process_cpu_time() -> Option<Duration> {
    unsafe extern "C" {
        fn sysconf(name: i32) -> i64;
    }
    const SC_CLK_TCK: i32 = 2;
    let hz = unsafe { sysconf(SC_CLK_TCK) };
    let stat = std::fs::read_to_string("/proc/self/stat").ok()?;
    // Fields after "(comm)": state is the 1st, utime the 12th, stime the 13th.
    let mut f = stat[stat.rfind(')')? + 1..].split_whitespace().skip(11);
    let ticks = f.next()?.parse::<u64>().ok()? + f.next()?.parse::<u64>().ok()?;
    (hz > 0).then(|| Duration::from_secs_f64(ticks as f64 / hz as f64))
}

/// CPU time used so far by this whole process (every thread), user + system.
#[cfg(windows)]
pub fn process_cpu_time() -> Option<Duration> {
    #[repr(C)]
    #[derive(Default)]
    struct FileTime {
        low: u32,
        high: u32,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> isize;
        fn GetProcessTimes(p: isize, created: *mut FileTime, exited: *mut FileTime, kernel: *mut FileTime, user: *mut FileTime) -> i32;
    }
    let (mut c, mut e, mut k, mut u) = Default::default();
    if unsafe { GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u) } == 0 {
        return None;
    }
    let t100ns = |t: &FileTime| (u64::from(t.high) << 32) | u64::from(t.low);
    Some(Duration::from_nanos((t100ns(&k) + t100ns(&u)) * 100))
}

/// CPU time used so far by this whole process (unsupported here).
#[cfg(not(any(target_os = "linux", windows)))]
pub fn process_cpu_time() -> Option<Duration> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_reports_rates_and_percentiles_then_resets() {
        let t0 = Instant::now();
        let mut w = PerfWindow::new(t0);
        w.pkts_in = 300;
        w.bytes_in = 30_000;
        w.pkts_out = 600;
        w.busy = Duration::from_millis(500);
        w.sending = Duration::from_millis(200);
        for us in 1..=100u64 {
            w.record_tick(Duration::from_micros(us));
        }
        let r = w.take(t0 + Duration::from_secs(2));
        assert_eq!((r.pkts_in_s, r.bytes_in_s, r.pkts_out_s), (150.0, 15_000.0, 300.0));
        assert!((r.busy_pct - 25.0).abs() < 1e-9 && (r.send_pct - 10.0).abs() < 1e-9);
        assert_eq!((r.ticks, r.tick_p50_us, r.tick_p99_us, r.tick_max_us), (100, 51, 99, 100));
        let again = w.take(t0 + Duration::from_secs(3));
        assert_eq!((again.ticks, again.pkts_in_s), (0, 0.0));
    }

    #[test]
    fn report_line_round_trips() {
        let r = PerfReport { secs: 30.0, cpu_pct: Some(41.5), cores: 8, busy_pct: 12.5, send_pct: 7.5, dropped_out: 3, pkts_in_s: 6000.0, pkts_out_s: 90000.0, bytes_in_s: 1e6, bytes_out_s: 2e7, ticks: 1500, tick_p50_us: 120, tick_p99_us: 900, tick_max_us: 2100 };
        let line = format!("[INFO] [console] {r}");
        assert_eq!(PerfReport::parse(&line), Some(r.clone()));
        let none = PerfReport { cpu_pct: None, ..r };
        assert_eq!(PerfReport::parse(&none.to_string()), Some(none));
        assert_eq!(PerfReport::parse("no numbers here"), None);
    }

    #[test]
    fn cpu_time_moves_forward_on_supported_systems() {
        let Some(a) = process_cpu_time() else { return };
        let mut x = 0u64;
        let until = Instant::now() + Duration::from_millis(60);
        while Instant::now() < until {
            x = std::hint::black_box(x.wrapping_mul(31).wrapping_add(7));
        }
        assert!(process_cpu_time().unwrap() > a);
    }
}
