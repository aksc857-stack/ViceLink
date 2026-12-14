// SPDX-License-Identifier: GPL-3.0-or-later
//! Counts for the session summary written when a session (client) or a run (server) ends.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::time::Instant;

use crate::text::mask_ips;
use crate::track::Track;

/// What happened during one session. Not for the hot path: updated on joins, spawns, refusals.
#[derive(Debug)]
pub struct RunTally {
    started: Instant,
    players: BTreeSet<String>,
    peak: usize,
    counts: BTreeMap<String, u64>,
    slow_at_start: u64,
    stalls_at_start: u64,
}

impl Default for RunTally {
    fn default() -> Self {
        Self::new(Instant::now(), None)
    }
}

impl RunTally {
    /// Starts counting; `track`'s slow and stall counters are taken from here on.
    pub fn new(now: Instant, track: Option<&Track>) -> Self {
        Self {
            started: now,
            players: BTreeSet::new(),
            peak: 0,
            counts: BTreeMap::new(),
            slow_at_start: track.map_or(0, Track::slow_count),
            stalls_at_start: track.map_or(0, Track::stall_count),
        }
    }

    /// A player was in the session.
    pub fn player(&mut self, name: &str) {
        if !self.players.contains(name) {
            self.players.insert(name.to_owned());
        }
    }

    /// Players present right now (for the peak).
    pub fn players_now(&mut self, n: usize) {
        self.peak = self.peak.max(n);
    }

    /// Counts one event, e.g. `"spawn failed: vehicle (model not loaded)"`.
    pub fn bump(&mut self, key: &str) {
        match self.counts.get_mut(key) {
            Some(n) => *n += 1,
            None => {
                self.counts.insert(key.to_owned(), 1);
            }
        }
    }

    /// Everyone seen in the session (the session history counts them).
    pub fn players(&self) -> impl Iterator<Item = &str> {
        self.players.iter().map(String::as_str)
    }

    pub fn count(&self, key: &str) -> u64 {
        self.counts.get(key).copied().unwrap_or(0)
    }

    /// The summary block: `title`, duration, players, counts, the `extra` lines given by the
    /// caller, then the slow/stall counts and the worst step times of `track`. IP addresses
    /// are masked, so a reason text that carries one cannot leak it.
    pub fn summary(&self, title: &str, now: Instant, track: Option<&Track>, extra: &[(&str, String)]) -> String {
        let secs = now.saturating_duration_since(self.started).as_secs();
        let mut s = format!("==== {title} ====\n");
        let _ = writeln!(s, "  duration: {} min {:02} s", secs / 60, secs % 60);
        let names: Vec<&str> = self.players.iter().map(String::as_str).collect();
        let _ = writeln!(s, "  players seen: {}{}", names.len(), if names.is_empty() { String::new() } else { format!(" ({})", names.join(", ")) });
        if self.peak > 0 {
            let _ = writeln!(s, "  most players at once: {}", self.peak);
        }
        if self.counts.is_empty() {
            let _ = writeln!(s, "  events: none counted");
        } else {
            let _ = writeln!(s, "  events:");
            for (k, n) in &self.counts {
                let _ = writeln!(s, "    {k}: {n}");
            }
        }
        for (k, v) in extra {
            let _ = writeln!(s, "  {k}: {v}");
        }
        if let Some(t) = track {
            let _ = writeln!(
                s,
                "  slow passes (over {:.0} ms): {}",
                t.slow_threshold_us() as f64 / 1000.0,
                t.slow_count().saturating_sub(self.slow_at_start)
            );
            let _ = writeln!(s, "  stalls reported: {}", t.stall_count().saturating_sub(self.stalls_at_start));
            let worst = t.worst();
            if worst.is_empty() {
                let _ = writeln!(s, "  worst steps: none over 1 ms");
            } else {
                let list: Vec<String> = worst
                    .iter()
                    .take(8)
                    .map(|(n, max, times)| format!("{n} {:.1} ms ({times}x over 1 ms)", *max as f64 / 1000.0))
                    .collect();
                let _ = writeln!(s, "  worst steps: {}", list.join(", "));
            }
        }
        s.push_str("==== end of summary ====");
        mask_ips(&s).into_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn summary_lists_players_counts_extras_and_masks_addresses() {
        static T: Track = Track::new(1_000_000);
        let t0 = Instant::now();
        let mut r = RunTally::new(t0, Some(&T));
        r.player("Alex");
        r.player("Sam");
        r.player("Alex");
        r.players_now(2);
        r.bump("spawn ok: player");
        r.bump("spawn ok: player");
        r.bump("refused VL-NET-003");
        let s = r.summary(
            "Session summary (client)",
            t0 + Duration::from_secs(125),
            Some(&T),
            &[("disconnect", "Timed out talking to 203.0.113.9:27460".into())],
        );
        assert!(s.contains("duration: 2 min 05 s"), "{s}");
        assert!(s.contains("players seen: 2 (Alex, Sam)"), "{s}");
        assert!(s.contains("spawn ok: player: 2"), "{s}");
        assert!(s.contains("disconnect: Timed out talking to <ip>:27460"), "{s}");
        assert!(!s.contains("203.0.113.9"));
        assert!(s.contains("stalls reported: 0") && s.contains("worst steps"), "{s}");
        assert_eq!(r.count("refused VL-NET-003"), 1);
    }
}
