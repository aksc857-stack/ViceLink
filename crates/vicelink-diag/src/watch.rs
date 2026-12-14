// SPDX-License-Identifier: GPL-3.0-or-later
//! The hang watcher: a thread that notices when a [`Track`]'s frame counter stops moving and
//! logs where the thread is stuck, for how long, and the breadcrumbs before it.
//!
//! It only reads atomics of the track: it never waits for a lock the watched thread could hold.

use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::codes::Code;
use crate::track::{Track, now_us};

/// When a stall is reported (time without a new frame).
pub const THRESHOLDS: [Duration; 4] =
    [Duration::from_secs(2), Duration::from_secs(5), Duration::from_secs(15), Duration::from_secs(60)];
/// Breadcrumbs written with the first report of a stall inside a step.
pub const CRUMBS_IN_REPORT: usize = 100;
/// Breadcrumbs written with a stall outside every step.
const CRUMBS_IDLE: usize = 20;
const POLL: Duration = Duration::from_millis(250);
/// How often the thread looks at its stop flag (so joining it is quick).
const STOP_CHECK: Duration = Duration::from_millis(50);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Info,
    Warn,
}

/// What a watcher watches and how it names things.
#[derive(Clone, Copy, Debug)]
pub struct WatchCfg {
    /// "game thread", "server loop".
    pub label: &'static str,
    /// Code for a stall inside a step.
    pub stuck: Code,
    /// Code for a stall outside every step.
    pub idle: Code,
    /// A stall outside every step is reported only from this long (the game's own pauses and
    /// loading screens stop our tick too).
    pub idle_from: Duration,
}

/// The watcher's state between polls (separate from the thread so tests can drive it).
pub struct StallCheck {
    cfg: WatchCfg,
    last_frames: u64,
    last_change: Instant,
    next: usize,
    /// Where it was stuck at the first report, and the breadcrumb count then.
    reported: Option<(String, u64)>,
}

impl StallCheck {
    pub fn new(cfg: WatchCfg, now: Instant) -> Self {
        Self { cfg, last_frames: 0, last_change: now, next: 0, reported: None }
    }

    /// Looks at the track once; the lines to log.
    pub fn poll(&mut self, track: &Track, now: Instant) -> Vec<(Level, String)> {
        let mut out = Vec::new();
        let frames = track.frames();
        if frames != self.last_frames || frames == 0 {
            if let Some((was, _)) = self.reported.take() {
                out.push((
                    Level::Info,
                    format!(
                        "{} running again after {:.1} s (was {was})",
                        self.cfg.label,
                        now.saturating_duration_since(self.last_change).as_secs_f64()
                    ),
                ));
            }
            self.last_frames = frames;
            self.last_change = now;
            self.next = 0;
            return out;
        }
        let stalled = now.saturating_duration_since(self.last_change);
        let Some(&due) = THRESHOLDS.get(self.next) else { return out };
        if stalled < due {
            return out;
        }
        // Past several thresholds at once (a late poll): one report.
        while THRESHOLDS.get(self.next).is_some_and(|t| *t <= stalled) {
            self.next += 1;
        }
        let current = track.current_path();
        if current.is_none() && stalled < self.cfg.idle_from {
            return out;
        }
        let events = track.events();
        let mut msg = match &current {
            Some((path, since)) => format!(
                "[{}] {} stuck for {:.1} s inside Vice Link step: {path} (entered {:.1} s ago)",
                self.cfg.stuck,
                self.cfg.label,
                stalled.as_secs_f64(),
                now_us().saturating_sub(*since) as f64 / 1_000_000.0
            ),
            None => format!(
                "[{}] {} has not reached Vice Link for {:.1} s and is not inside any Vice Link step \
                 (paused, loading, or stuck in other code)",
                self.cfg.idle,
                self.cfg.label,
                stalled.as_secs_f64()
            ),
        };
        let crumbs = if current.is_some() { CRUMBS_IN_REPORT } else { CRUMBS_IDLE };
        match &self.reported {
            Some((_, at)) if *at == events => msg.push_str("; breadcrumbs unchanged since the last report"),
            _ => {
                msg.push_str(&format!("; last {crumbs} breadcrumbs (oldest first):\n"));
                let _ = track.write_crumbs(&mut msg, crumbs);
                while msg.ends_with('\n') {
                    msg.pop();
                }
            }
        }
        if self.reported.is_none() {
            track.note_stall();
        }
        let level = if current.is_some() || self.cfg.idle_from <= THRESHOLDS[0] { Level::Warn } else { Level::Info };
        self.reported = Some((current.map_or_else(|| "outside Vice Link".to_owned(), |(p, _)| format!("in {p}")), events));
        out.push((level, msg));
        out
    }
}

/// Starts the watcher thread for `track`; it ends soon after `stop()` returns true.
pub fn spawn(
    track: &'static Track,
    cfg: WatchCfg,
    stop: impl Fn() -> bool + Send + 'static,
    emit: impl Fn(Level, String) + Send + 'static,
) -> std::io::Result<JoinHandle<()>> {
    std::thread::Builder::new().name("vl-hang-watch".into()).spawn(move || {
        let mut check = StallCheck::new(cfg, Instant::now());
        let mut next = Instant::now() + POLL;
        while !stop() {
            std::thread::sleep(STOP_CHECK);
            let now = Instant::now();
            if now < next {
                continue;
            }
            next = now + POLL;
            for (level, line) in check.poll(track, now) {
                emit(level, line);
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codes;

    const CFG: WatchCfg = WatchCfg {
        label: "game thread",
        stuck: codes::HANG_STEP,
        idle: codes::HANG_GAME,
        idle_from: Duration::from_secs(15),
    };

    #[test]
    fn reports_a_stall_inside_a_step_at_each_threshold_then_the_resume() {
        static T: Track = Track::new(1_000_000);
        let t0 = Instant::now();
        let s = |x: f64| t0 + Duration::from_secs_f64(x);
        let mut w = StallCheck::new(CFG, t0);
        assert!(w.poll(&T, s(10.0)).is_empty(), "nothing before the first frame");
        T.frame();
        assert!(w.poll(&T, s(10.0)).is_empty());
        {
            let _spawned = T.step_n("npc.spawn", 0x77);
        }
        let _tick = T.quiet("sync.npcs");
        let _destroy = T.step("ped.destroy");
        assert!(w.poll(&T, s(11.0)).is_empty());
        let first = w.poll(&T, s(12.1));
        assert_eq!(first.len(), 1);
        let (lvl, msg) = &first[0];
        assert_eq!(*lvl, Level::Warn);
        assert!(msg.starts_with("[VL-HANG-001] game thread stuck for 2.1 s inside Vice Link step: sync.npcs > ped.destroy"), "{msg}");
        assert!(msg.contains("> npc.spawn #0x77") && msg.contains("< npc.spawn"), "{msg}");
        assert!(msg.contains("> ped.destroy"), "{msg}");
        assert!(w.poll(&T, s(13.0)).is_empty(), "one report per threshold");
        let second = w.poll(&T, s(15.2));
        assert!(second[0].1.contains("stuck for 5.2 s") && second[0].1.ends_with("breadcrumbs unchanged since the last report"));
        assert_eq!(T.stall_count(), 1, "one stall, however many reports");
        T.frame();
        let resumed = w.poll(&T, s(16.0));
        assert_eq!(resumed, vec![(Level::Info, "game thread running again after 6.0 s (was in sync.npcs > ped.destroy)".to_owned())]);
    }

    #[test]
    fn a_stall_outside_every_step_waits_for_idle_from() {
        static T: Track = Track::new(1_000_000);
        let t0 = Instant::now();
        let s = |x: u64| t0 + Duration::from_secs(x);
        let mut w = StallCheck::new(CFG, t0);
        T.frame();
        w.poll(&T, t0);
        assert!(w.poll(&T, s(3)).is_empty());
        assert!(w.poll(&T, s(6)).is_empty());
        let r = w.poll(&T, s(16));
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].0, Level::Info);
        assert!(r[0].1.starts_with("[VL-HANG-002] game thread has not reached Vice Link for 16.0 s"), "{}", r[0].1);
    }
}
