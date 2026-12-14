// SPDX-License-Identifier: GPL-3.0-or-later
//! What every log writer does to a line before it reaches the file: hide IP addresses, fold
//! repeats, and keep the file under a size cap.

use std::borrow::Cow;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::time::{Duration, Instant};

use crate::codes;

/// Replaces IP addresses with `<ip>` (or `<lan-ip>` for home-network ones), keeping ports.
/// Loopback and unspecified addresses (`127.0.0.1`, `0.0.0.0`, `::1`) stay: they say nothing
/// about anyone. Version numbers written as `v1.0.2.1` are not addresses and stay.
pub fn mask_ips(s: &str) -> Cow<'_, str> {
    let b = s.as_bytes();
    if !b.iter().any(|&c| c == b'.' || c == b':') {
        return Cow::Borrowed(s);
    }
    let mut out: Option<String> = None;
    let mut copied = 0;
    let mut i = 0;
    while i < b.len() {
        let starts = i == 0 || !is_addr_neighbour(b[i - 1]);
        if starts && let Some((end, rep)) = ip6_at(s, i).or_else(|| ip4_at(s, i)) {
            let o = out.get_or_insert_with(|| String::with_capacity(s.len()));
            o.push_str(&s[copied..i]);
            o.push_str(rep);
            copied = end;
            i = end;
            continue;
        }
        i += 1;
    }
    match out {
        Some(mut o) => {
            o.push_str(&s[copied..]);
            Cow::Owned(o)
        }
        None => Cow::Borrowed(s),
    }
}

/// What every log line goes through before it is written: [`mask_ips`] and [`mask_home_dirs`].
pub fn scrub(s: &str) -> Cow<'_, str> {
    match mask_ips(s) {
        Cow::Borrowed(b) => mask_home_dirs(b),
        Cow::Owned(o) => Cow::Owned(mask_home_dirs(&o).into_owned()),
    }
}

/// The user name after `\Users\` or `/home/` (any case, any slashes) becomes `<user>`, so
/// paths like the log folder don't name the person.
pub fn mask_home_dirs(line: &str) -> Cow<'_, str> {
    let lower = line.to_ascii_lowercase();
    if !["users", "home"].iter().any(|w| lower.contains(w)) {
        return Cow::Borrowed(line);
    }
    let b = line.as_bytes();
    let sep = |c: u8| c == b'\\' || c == b'/';
    let mut out = String::with_capacity(line.len());
    let mut copied = 0;
    let mut i = 0;
    while i < b.len() {
        if sep(b[i]) {
            for word in ["users", "home"] {
                let mut j = i + 1 + word.len();
                if !lower[i + 1..].starts_with(word) || !b.get(j).is_some_and(|&c| sep(c)) {
                    continue;
                }
                while j < b.len() && sep(b[j]) {
                    j += 1;
                }
                let start = j;
                let stop = |c: u8| matches!(c, b'"' | b'\'' | b')' | b';' | b',' | b'>');
                // A Windows user name may hold spaces: take them when a folder follows.
                while j < b.len() && !sep(b[j]) && !stop(b[j]) {
                    j += 1;
                }
                if !b.get(j).is_some_and(|&c| sep(c)) {
                    j = start;
                    while j < b.len() && !sep(b[j]) && !stop(b[j]) && !b[j].is_ascii_whitespace() {
                        j += 1;
                    }
                }
                if j > start {
                    out.push_str(&line[copied..start]);
                    out.push_str("<user>");
                    copied = j;
                    i = j - 1;
                }
                break;
            }
        }
        i += 1;
    }
    if copied == 0 {
        return Cow::Borrowed(line);
    }
    out.push_str(&line[copied..]);
    Cow::Owned(out)
}

/// A byte that glues a would-be address to a longer word (so it is not an address).
fn is_addr_neighbour(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b':' | b'-')
}

fn ip4_label(ip: Ipv4Addr) -> Option<&'static str> {
    let [a, b, ..] = ip.octets();
    if ip.is_loopback() || ip.is_unspecified() || ip.is_broadcast() {
        None
    } else if ip.is_private() || ip.is_link_local() || (a == 100 && (64..128).contains(&b)) {
        Some("<lan-ip>")
    } else {
        Some("<ip>")
    }
}

fn ip4_at(s: &str, i: usize) -> Option<(usize, &'static str)> {
    let b = s.as_bytes();
    if !b[i].is_ascii_digit() {
        return None;
    }
    let mut end = i;
    while end < b.len() && (b[end].is_ascii_digit() || b[end] == b'.') {
        end += 1;
    }
    while end > i && b[end - 1] == b'.' {
        end -= 1; // a sentence's full stop
    }
    if end < b.len() && (b[end].is_ascii_alphanumeric() || b[end] == b'_') {
        return None;
    }
    let tok = &s[i..end];
    if tok.split('.').count() != 4 || tok.split('.').any(|p| p.is_empty() || p.len() > 3) {
        return None;
    }
    // shortcut: four single digits (the game build "1.0.2.1") are a version, not an address,
    // so 1.1.1.1-style addresses stay too; nothing personal is lost by that.
    if tok.len() == 7 {
        return None;
    }
    let ip: Ipv4Addr = tok.parse().ok()?;
    Some((end, ip4_label(ip)?))
}

fn ip6_at(s: &str, i: usize) -> Option<(usize, &'static str)> {
    let b = s.as_bytes();
    let tok_char = |c: u8| c.is_ascii_hexdigit() || c == b':' || c == b'.';
    if !tok_char(b[i]) {
        return None;
    }
    let mut end = i;
    while end < b.len() && tok_char(b[end]) {
        end += 1;
    }
    while end > i && b[end - 1] == b'.' {
        end -= 1;
    }
    if end < b.len() && (b[end].is_ascii_alphanumeric() || b[end] == b'_') {
        return None;
    }
    let tok = &s[i..end];
    if tok.matches(':').count() < 2 || !tok.bytes().any(|c| c.is_ascii_digit()) {
        return None;
    }
    // `addr` alone, or `addr:port` written without brackets.
    let (ip, len) = match tok.parse::<Ipv6Addr>() {
        Ok(ip) => (ip, tok.len()),
        Err(_) => {
            let (head, port) = tok.rsplit_once(':')?;
            if port.is_empty() || !port.bytes().all(|c| c.is_ascii_digit()) {
                return None;
            }
            (head.parse::<Ipv6Addr>().ok()?, head.len())
        }
    };
    let label = if let Some(v4) = ip.to_ipv4_mapped() {
        ip4_label(v4)?
    } else if ip.is_loopback() || ip.is_unspecified() {
        return None;
    } else if (ip.segments()[0] & 0xffc0) == 0xfe80 || (ip.segments()[0] & 0xfe00) == 0xfc00 {
        "<lan-ip>"
    } else {
        "<ip>"
    };
    Some((i + len, label))
}

/// Folds the same message written again and again into one `… (repeated N times in T s)`
/// line. The first one is always written, and any different message is written at once
/// (after the count of the repeats before it).
pub struct RepeatCollapse {
    last: String,
    last_at: Option<Instant>,
    first_at: Instant,
    repeats: u64,
}

impl Default for RepeatCollapse {
    fn default() -> Self {
        Self { last: String::new(), last_at: None, first_at: Instant::now(), repeats: 0 }
    }
}

impl RepeatCollapse {
    /// A repeat must come within this time of the previous one to be folded.
    pub const WINDOW: Duration = Duration::from_secs(5);
    /// A long run of repeats is still counted out at least this often.
    pub const MAX_HOLD: Duration = Duration::from_secs(60);

    /// For each message body (without its time stamp): the count line to write first, if any,
    /// and whether to write the message.
    pub fn offer(&mut self, body: &str, now: Instant) -> (Option<String>, bool) {
        if self.last == body && self.last_at.is_some_and(|t| now.saturating_duration_since(t) <= Self::WINDOW) {
            self.repeats += 1;
            self.last_at = Some(now);
            let flush = (now.saturating_duration_since(self.first_at) >= Self::MAX_HOLD).then(|| self.take(now)).flatten();
            return (flush, false);
        }
        let flush = self.take(now);
        self.last.clear();
        self.last.push_str(body);
        self.last_at = Some(now);
        self.first_at = now;
        (flush, true)
    }

    /// Called now and then (and at the end): the count line once the repeats have stopped.
    pub fn poll(&mut self, now: Instant, ending: bool) -> Option<String> {
        let quiet = self.last_at.is_none_or(|t| now.saturating_duration_since(t) > Self::WINDOW);
        if ending || quiet { self.take(now) } else { None }
    }

    fn take(&mut self, now: Instant) -> Option<String> {
        if self.repeats == 0 {
            return None;
        }
        let n = std::mem::take(&mut self.repeats);
        let t = self.last_at.unwrap_or(now).saturating_duration_since(self.first_at);
        self.first_at = self.last_at.unwrap_or(now);
        Some(format!("… (previous line repeated {n} more time{} in {:.1} s)", if n == 1 { "" } else { "s" }, t.as_secs_f64()))
    }
}

/// Keeps one log file under a size: past `cap` only important lines (warnings, errors) are
/// written, past `cap + cap/5` nothing; each limit is announced once in the file.
pub struct SizeCap {
    cap: u64,
    written: u64,
    stage: u8,
    held_back: u64,
}

impl SizeCap {
    pub const fn new(cap: u64) -> Self {
        Self { cap, written: 0, stage: 0, held_back: 0 }
    }

    /// For a line of `len` bytes: a notice to write first, and whether to write the line.
    pub fn check(&mut self, len: usize, important: bool) -> (Option<String>, bool) {
        let len = len as u64;
        let hard = self.cap + self.cap / 5;
        let mut notice = None;
        if self.stage == 0 && self.written + len > self.cap {
            self.stage = 1;
            notice = Some(format!(
                "[{}] log cap reached ({} MB): from here only warnings and errors are written, until the next start",
                codes::LOG_CAP,
                self.cap / (1024 * 1024)
            ));
        }
        if self.stage == 1 && self.written + len > hard {
            self.stage = 2;
            notice = Some(format!("[{}] hard log cap reached: nothing more is written until the next start", codes::LOG_CAP));
        }
        let write = self.stage == 0 || (self.stage == 1 && important);
        if write {
            self.written += len;
        } else {
            self.held_back += 1;
        }
        (notice, write)
    }

    /// Lines not written because of the cap.
    pub const fn held_back(&self) -> u64 {
        self.held_back
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_addresses_but_not_versions_times_or_loopback() {
        assert_eq!(mask_ips("Refused 203.0.113.7:27460: banned"), "Refused <ip>:27460: banned");
        assert_eq!(mask_ips("joined from 192.168.1.20:5000."), "joined from <lan-ip>:5000.");
        assert_eq!(mask_ips("peer [2001:db8::7]:27460 and 2001:db8::8:27460"), "peer [<ip>]:27460 and <ip>:27460");
        assert_eq!(mask_ips("fe80::1%3 / ::ffff:8.8.8.8"), "<lan-ip>%3 / <ip>");
        assert_eq!(mask_ips("Local 127.0.0.1:27460, bind 0.0.0.0, ::1"), "Local 127.0.0.1:27460, bind 0.0.0.0, ::1");
        for keep in [
            "Vice Link 0.17.1 game v1.0.2.1 build 1.0.2.1",
            "12:34:56.789 | INFO  | tick",
            "vicelink_mp_server::server",
            "model 0x1a2b3c4d at 1.5.6",
            "1.2.3.4.5 is not an address",
            "a::b c::d",
        ] {
            assert_eq!(mask_ips(keep), keep);
        }
        assert!(matches!(mask_ips("no address here"), Cow::Borrowed(_)));
    }

    #[test]
    fn user_names_in_paths_are_hidden() {
        assert_eq!(mask_home_dirs(r"DLL path: C:\Users\Jane Doe\Games\mods\ViceLink.dll"), r"DLL path: C:\Users\<user>\Games\mods\ViceLink.dll");
        assert_eq!(mask_home_dirs("data /home/jane/vicelink"), "data /home/<user>/vicelink");
        assert_eq!(mask_home_dirs(r"E:\Games\Larp\mods"), r"E:\Games\Larp\mods");
        assert_eq!(scrub(r"C:\users\bob\x 203.0.113.1"), r"C:\users\<user>\x <ip>");
    }

    #[test]
    fn repeats_fold_but_first_and_different_lines_always_show() {
        let t0 = Instant::now();
        let s = Duration::from_secs;
        let mut c = RepeatCollapse::default();
        assert_eq!(c.offer("WARN | x", t0), (None, true));
        assert_eq!(c.offer("WARN | x", t0 + s(1)), (None, false));
        assert_eq!(c.offer("WARN | x", t0 + s(2)), (None, false));
        let (flush, write) = c.offer("INFO | y", t0 + s(3));
        assert!(write);
        assert_eq!(flush.unwrap(), "… (previous line repeated 2 more times in 2.0 s)");
        assert_eq!(c.offer("INFO | y", t0 + s(4)), (None, false));
        assert!(c.poll(t0 + s(5), false).is_none(), "still within the window");
        assert_eq!(c.poll(t0 + s(10), false).unwrap(), "… (previous line repeated 1 more time in 1.0 s)");
        // After the window the same text is a new first line again.
        assert_eq!(c.offer("INFO | y", t0 + s(20)), (None, true));
    }

    #[test]
    fn endless_repeats_are_counted_out_every_minute() {
        let t0 = Instant::now();
        let mut c = RepeatCollapse::default();
        c.offer("x", t0);
        let mut flushed = 0;
        for k in 1..=130u64 {
            if c.offer("x", t0 + Duration::from_secs(k)).0.is_some() {
                flushed += 1;
            }
        }
        assert_eq!(flushed, 2);
        assert!(c.poll(t0, true).is_some());
    }

    #[test]
    fn size_cap_keeps_warnings_then_stops() {
        let mut cap = SizeCap::new(100);
        assert_eq!(cap.check(60, false), (None, true));
        let (n, w) = cap.check(60, false);
        assert!(n.unwrap().contains("VL-LOG-001] log cap reached"));
        assert!(!w);
        assert!(cap.check(10, true).1, "warnings still go in");
        let (n, w) = cap.check(500, true);
        assert!(n.unwrap().contains("hard log cap"));
        assert!(!w);
        assert_eq!(cap.check(1, true), (None, false));
        assert_eq!(cap.held_back(), 3);
    }
}
