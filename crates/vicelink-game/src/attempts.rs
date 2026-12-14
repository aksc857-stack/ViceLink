// SPDX-License-Identifier: GPL-3.0-or-later
//! Bounded retries (0.20.0). The rule: something that keeps failing is cancelled with its
//! reason; it is never tried forever, never blocks a frame and never stops the game.
//!
//! [`Attempts`] counts the failed tries of one thing since its first failure. A caller gives up
//! when [`Attempts::exhausted`] says so, logs [`Attempts::summary`] with its reason once, and
//! does not try again until an explicit later trigger (documented at each caller).

use std::time::{Duration, Instant};

/// Failed tries of one thing and when the first one was.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Attempts {
    tries: u32,
    first_at: Option<Instant>,
}

impl Attempts {
    pub const fn new() -> Self {
        Self { tries: 0, first_at: None }
    }

    /// One more failed try at `now`.
    pub fn fail(&mut self, now: Instant) {
        self.first_at.get_or_insert(now);
        self.tries = self.tries.saturating_add(1);
    }

    pub fn tries(&self) -> u32 {
        self.tries
    }

    /// Time since the first failed try (zero if none).
    pub fn elapsed(&self, now: Instant) -> Duration {
        self.first_at.map_or(Duration::ZERO, |t| now.saturating_duration_since(t))
    }

    /// Give up: at least one failure and either `max_tries` tries or `max_time` since the first.
    pub fn exhausted(&self, now: Instant, max_tries: u32, max_time: Duration) -> bool {
        self.tries > 0 && (self.tries >= max_tries || self.elapsed(now) >= max_time)
    }

    /// "N tries / T s", for the one give-up log line.
    pub fn summary(&self, now: Instant) -> String {
        format!("{} tries / {:.1} s", self.tries, self.elapsed(now).as_secs_f32())
    }

    pub fn reset(&mut self) {
        *self = Self::new();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gives_up_on_tries_or_time_whichever_first() {
        let t0 = Instant::now();
        let mut a = Attempts::new();
        assert!(!a.exhausted(t0 + Duration::from_secs(99), 3, Duration::from_secs(1)), "no failure yet");
        a.fail(t0);
        a.fail(t0);
        assert!(!a.exhausted(t0, 3, Duration::from_secs(10)));
        a.fail(t0);
        assert!(a.exhausted(t0, 3, Duration::from_secs(10)), "tries bound");
        let mut b = Attempts::new();
        b.fail(t0);
        assert!(b.exhausted(t0 + Duration::from_secs(10), u32::MAX, Duration::from_secs(10)), "time bound");
        assert_eq!(b.summary(t0 + Duration::from_secs(2)), "1 tries / 2.0 s");
        b.reset();
        assert_eq!(b.tries(), 0);
        assert_eq!(b.elapsed(t0 + Duration::from_secs(5)), Duration::ZERO);
    }
}
