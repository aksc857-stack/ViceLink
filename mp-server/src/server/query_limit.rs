// SPDX-License-Identifier: GPL-3.0-or-later
//! How often the server answers browser queries (`InfoRequest`, 0.20.0): a small token bucket per
//! IP and a cap for the whole server, so nobody can use the answers to flood a spoofed address
//! or keep the server busy. Memory only, bounded.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};

/// Answers one IP may get at once (a browser sends two per server: plain + status).
const BURST: f32 = 8.0;
/// Answers per second one IP earns back.
const PER_SEC: f32 = 4.0;
/// Most answers per second for the whole server.
pub const MAX_PER_SEC: u32 = 400;
/// Most addresses remembered; past it, idle ones are dropped, then new ones wait.
const MAX_TRACKED: usize = 4096;
const IDLE: Duration = Duration::from_secs(30);

#[derive(Default)]
pub(crate) struct QueryLimit {
    buckets: HashMap<IpAddr, (f32, Instant)>,
    second: Option<(Instant, u32)>,
}

/// Per IP, except loopback: the WebSocket bridge gives each tunnel visitor a loopback address of
/// its own, and IPv4 on a dual-stack socket arrives as `::ffff:a.b.c.d`.
fn key(src: SocketAddr) -> Option<IpAddr> {
    let ip = src.ip().to_canonical();
    (!ip.is_loopback()).then_some(ip)
}

impl QueryLimit {
    /// `true` when `src` may get an answer now (and counts it).
    pub(crate) fn allow(&mut self, src: SocketAddr, now: Instant) -> bool {
        match self.second {
            Some((start, n)) if now.saturating_duration_since(start) < Duration::from_secs(1) => {
                if n >= MAX_PER_SEC {
                    return false;
                }
            }
            _ => self.second = Some((now, 0)),
        }
        if let Some(ip) = key(src) {
            if !self.buckets.contains_key(&ip) && self.buckets.len() >= MAX_TRACKED {
                self.buckets.retain(|_, (_, at)| now.saturating_duration_since(*at) < IDLE);
                if self.buckets.len() >= MAX_TRACKED {
                    return false;
                }
            }
            let (tokens, at) = self.buckets.entry(ip).or_insert((BURST, now));
            *tokens = (*tokens + now.saturating_duration_since(*at).as_secs_f32() * PER_SEC).min(BURST);
            *at = now;
            if *tokens < 1.0 {
                return false;
            }
            *tokens -= 1.0;
        }
        if let Some((_, n)) = self.second.as_mut() {
            *n += 1;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(s: &str) -> SocketAddr {
        s.parse().unwrap()
    }

    #[test]
    fn one_ip_gets_a_burst_then_its_rate_and_others_are_not_affected() {
        let t0 = Instant::now();
        let mut l = QueryLimit::default();
        let ok = (0..20).filter(|i| l.allow(a(&format!("198.51.100.7:{}", 40000 + i)), t0)).count();
        assert_eq!(ok, BURST as usize, "every port of one IP shares the bucket");
        assert!(l.allow(a("198.51.100.8:1"), t0), "another IP still gets answers");
        assert!(l.allow(a("[::ffff:198.51.100.9]:1"), t0));
        assert!(!l.allow(a("198.51.100.7:1"), t0 + Duration::from_millis(100)));
        assert!(l.allow(a("198.51.100.7:1"), t0 + Duration::from_millis(300)), "4 a second come back");
        // Loopback (tunnel visitors) only counts against the whole-server cap.
        assert!((0..50).all(|i| l.allow(a(&format!("127.0.2.1:{i}")), t0)));
    }

    #[test]
    fn the_whole_server_answers_at_most_max_per_sec() {
        let t0 = Instant::now();
        let mut l = QueryLimit::default();
        let ok = (0..MAX_PER_SEC + 50).filter(|i| l.allow(SocketAddr::from(([10, (i / 250) as u8, (i % 250) as u8, 1], 1)), t0)).count();
        assert_eq!(ok, MAX_PER_SEC as usize);
        assert!(l.allow(a("10.9.9.9:1"), t0 + Duration::from_secs(1)), "a new second");
    }

    #[test]
    fn tracked_addresses_stay_bounded() {
        let t0 = Instant::now();
        let mut l = QueryLimit::default();
        for i in 0..MAX_TRACKED as u32 {
            l.second = None;
            l.allow(SocketAddr::from((u32::to_be_bytes(0x0a00_0000 + i), 1)), t0);
        }
        l.second = None;
        assert!(!l.allow(a("192.0.2.1:1"), t0), "full and nobody idle: the newcomer waits");
        assert!(l.allow(a("192.0.2.1:1"), t0 + IDLE), "idle entries make room");
        assert!(l.buckets.len() <= MAX_TRACKED);
    }
}
