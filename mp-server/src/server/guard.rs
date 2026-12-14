// SPDX-License-Identifier: GPL-3.0-or-later
//! Password guessing limits (0.20.0): after [`MAX_TRIES`] wrong passwords within [`WINDOW`]
//! from one IP or one player name, more tries are refused for [`LOCKOUT`]. Kept in memory only,
//! in a map of at most [`MAX_KEYS`] entries (the oldest go first, so a flood can't grow it).
//! Not a ban: it ends by itself and nothing is saved.

use std::collections::HashMap;
use std::net::IpAddr;
use std::time::{Duration, Instant};

pub const MAX_TRIES: u32 = 5;
pub const WINDOW: Duration = Duration::from_secs(10 * 60);
pub const LOCKOUT: Duration = Duration::from_secs(15 * 60);
pub const MAX_KEYS: usize = 4096;

#[derive(Clone, Copy, Debug)]
struct Tries {
    count: u32,
    first: Instant,
    locked_until: Option<Instant>,
}

#[derive(Debug, Default)]
pub struct TryGuard {
    map: HashMap<String, Tries>,
}

/// The key one attempt counts under: the IP; the name only behind a tunnel or LAN bridge, where
/// everyone shares 127.0.0.1. Not the name on a direct link: anyone could type the owner's name
/// with wrong passwords and lock the owner out (passwords are long, so the IP limit is enough).
pub fn try_keys(ip: IpAddr, name: &str) -> Vec<String> {
    if ip.is_loopback() {
        vec![format!("name:{}", name.trim().to_lowercase())]
    } else {
        vec![format!("ip:{ip}")]
    }
}

impl TryGuard {
    /// How long `keys` must still wait, if any is locked.
    pub fn locked(&self, keys: &[String], now: Instant) -> Option<Duration> {
        keys.iter().filter_map(|k| self.map.get(k)?.locked_until).map(|u| u.saturating_duration_since(now)).filter(|d| !d.is_zero()).max()
    }

    /// Counts a wrong password; `true` when this try starts a lockout.
    pub fn fail(&mut self, keys: &[String], now: Instant) -> bool {
        let mut locked_now = false;
        for k in keys {
            if !self.map.contains_key(k) && self.map.len() >= MAX_KEYS {
                self.evict(now);
            }
            let t = self.map.entry(k.clone()).or_insert(Tries { count: 0, first: now, locked_until: None });
            if t.locked_until.is_some_and(|u| u <= now) || now.saturating_duration_since(t.first) > WINDOW {
                *t = Tries { count: 0, first: now, locked_until: None };
            }
            t.count += 1;
            if t.count >= MAX_TRIES && t.locked_until.is_none() {
                t.locked_until = Some(now + LOCKOUT);
                locked_now = true;
            }
        }
        locked_now
    }

    /// A right password clears the count for these keys.
    pub fn success(&mut self, keys: &[String]) {
        for k in keys {
            if self.map.get(k).is_some_and(|t| t.locked_until.is_none()) {
                self.map.remove(k);
            }
        }
    }

    /// Drops what no longer matters; if still full, the entry seen first.
    fn evict(&mut self, now: Instant) {
        self.map.retain(|_, t| match t.locked_until {
            Some(u) => u > now,
            None => now.saturating_duration_since(t.first) <= WINDOW,
        });
        if self.map.len() >= MAX_KEYS
            && let Some(k) = self.map.iter().min_by_key(|(_, t)| t.first).map(|(k, _)| k.clone())
        {
            self.map.remove(&k);
        }
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.map.len()
    }
}

/// `15 min` / `40 s` for refusal messages.
pub fn wait_text(d: Duration) -> String {
    let s = d.as_secs().max(1);
    if s >= 60 { format!("{} min", s.div_ceil(60)) } else { format!("{s} s") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn five_wrong_tries_lock_for_fifteen_minutes() {
        let t0 = Instant::now();
        let ip: IpAddr = "203.0.113.9".parse().unwrap();
        let keys = try_keys(ip, "Bob");
        let mut g = TryGuard::default();
        for i in 0..4 {
            assert!(!g.fail(&keys, t0 + Duration::from_secs(i)));
            assert_eq!(g.locked(&keys, t0), None);
        }
        assert!(g.fail(&keys, t0 + Duration::from_secs(5)), "the fifth starts a lockout");
        assert!(!g.fail(&keys, t0 + Duration::from_secs(6)), "one lockout, one log line");
        let left = g.locked(&keys, t0 + Duration::from_secs(5)).unwrap();
        assert_eq!(wait_text(left), "15 min");
        // Another name from the same IP is locked too; the same name from another IP is not
        // (nobody can lock a player out by typing their name).
        assert!(g.locked(&try_keys(ip, "Other"), t0).is_some());
        assert!(g.locked(&try_keys("198.51.100.1".parse().unwrap(), "bob"), t0).is_none());
        assert_eq!(g.locked(&keys, t0 + Duration::from_secs(5) + LOCKOUT), None, "ends by itself");
    }

    #[test]
    fn tries_spread_over_more_than_ten_minutes_do_not_lock() {
        let t0 = Instant::now();
        let keys = try_keys("203.0.113.9".parse().unwrap(), "Bob");
        let mut g = TryGuard::default();
        for i in 0..10u64 {
            assert!(!g.fail(&keys, t0 + Duration::from_secs(i * 200)), "try {i}");
        }
        g.success(&keys);
        assert_eq!(g.len(), 0);
    }

    #[test]
    fn loopback_is_never_locked_and_the_map_stays_bounded() {
        assert_eq!(try_keys("127.0.0.1".parse().unwrap(), "Bob"), vec!["name:bob".to_owned()]);
        let t0 = Instant::now();
        let mut g = TryGuard::default();
        for i in 0..(MAX_KEYS + 500) {
            g.fail(&[format!("name:n{i}")], t0);
        }
        assert!(g.len() <= MAX_KEYS);
        assert_eq!(wait_text(Duration::from_secs(40)), "40 s");
    }
}
