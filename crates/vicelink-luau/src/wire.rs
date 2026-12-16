//! Resource messages over Vice Link's reliable chat lines (at most 200 bytes each): one message
//! (a JSON text) is cut into numbered lines `<msg>:<i>/<n>:<data>` and put back together on the
//! other side. Every partial message has a size bound and a time bound; past either it is
//! dropped with the reason.

use std::collections::HashMap;
use std::time::{Duration, Instant};

/// Bytes of message text a line carries (the head and `$VLMP:Xx:` fit in the rest).
pub const LINE_DATA: usize = 160;
/// A partial message older than this is dropped.
pub const PART_TIMEOUT: Duration = Duration::from_secs(30);

/// `text` as numbered lines of message `msg`, cut at character boundaries.
pub fn split(msg: u32, text: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut rest = text;
    while !rest.is_empty() || parts.is_empty() {
        let mut cut = rest.len().min(LINE_DATA);
        while !rest.is_char_boundary(cut) {
            cut -= 1;
        }
        parts.push(&rest[..cut]);
        rest = &rest[cut..];
    }
    let n = parts.len();
    parts.iter().enumerate().map(|(i, d)| format!("{msg}:{i}/{n}:{d}")).collect()
}

struct Partial {
    started: Instant,
    parts: Vec<Option<String>>,
    bytes: usize,
}

/// Puts lines back into messages.
pub struct Joiner {
    max_bytes: usize,
    max_pending: usize,
    pending: HashMap<u32, Partial>,
}

impl Joiner {
    /// Messages up to `max_bytes`, at most `max_pending` unfinished at once.
    pub fn new(max_bytes: usize, max_pending: usize) -> Joiner {
        Joiner { max_bytes, max_pending, pending: HashMap::new() }
    }

    /// One line. `Ok(Some(text))` when it finished a message; `Err` says why a line or its
    /// message was dropped.
    pub fn push(&mut self, line: &str, now: Instant) -> Result<Option<String>, String> {
        let bad = || format!("a malformed resource line ({} bytes)", line.len());
        let (msg, rest) = line.split_once(':').ok_or_else(bad)?;
        let (pos, data) = rest.split_once(':').ok_or_else(bad)?;
        let (i, n) = pos.split_once('/').ok_or_else(bad)?;
        let (msg, i, n): (u32, usize, usize) = (msg.parse().map_err(|_| bad())?, i.parse().map_err(|_| bad())?, n.parse().map_err(|_| bad())?);
        if n == 0 || i >= n || n > self.max_bytes / LINE_DATA + 1 {
            return Err(format!("a resource message of {n} lines (most {})", self.max_bytes / LINE_DATA + 1));
        }
        if n == 1 {
            return Ok(Some(data.to_owned()));
        }
        if !self.pending.contains_key(&msg) && self.pending.len() >= self.max_pending {
            return Err(format!("more than {} resource messages arriving at once", self.max_pending));
        }
        let p = self.pending.entry(msg).or_insert_with(|| Partial { started: now, parts: vec![None; n], bytes: 0 });
        if p.parts.len() != n {
            self.pending.remove(&msg);
            return Err(format!("resource message {msg} changed its length"));
        }
        if p.parts[i].is_none() {
            p.bytes += data.len();
            p.parts[i] = Some(data.to_owned());
        }
        if p.bytes > self.max_bytes {
            self.pending.remove(&msg);
            return Err(format!("a resource message larger than {} KiB", self.max_bytes / 1024));
        }
        if p.parts.iter().all(Option::is_some) {
            let p = self.pending.remove(&msg).expect("present");
            return Ok(Some(p.parts.into_iter().flatten().collect()));
        }
        Ok(None)
    }

    /// Drops messages that waited longer than [`PART_TIMEOUT`]; says which.
    pub fn expire(&mut self, now: Instant) -> Vec<String> {
        let old: Vec<u32> = self.pending.iter().filter(|(_, p)| now.duration_since(p.started) > PART_TIMEOUT).map(|(m, _)| *m).collect();
        old.into_iter()
            .map(|m| {
                let p = self.pending.remove(&m).expect("present");
                format!("resource message {m} dropped: {} of {} lines after {} s", p.parts.iter().flatten().count(), p.parts.len(), PART_TIMEOUT.as_secs())
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_and_join_round_trip() {
        let now = Instant::now();
        let text = "é".repeat(500) + "tail";
        let lines = split(7, &text);
        assert!(lines.len() > 1 && lines.iter().all(|l| l.len() <= LINE_DATA + 16));
        let mut j = Joiner::new(64 * 1024, 4);
        let mut got = None;
        for l in lines.iter().rev() {
            got = j.push(l, now).unwrap();
        }
        assert_eq!(got.as_deref(), Some(text.as_str()));
        assert_eq!(split(1, "")[0], "1:0/1:");
        assert_eq!(j.push("1:0/1:", now).unwrap().as_deref(), Some(""));
    }

    #[test]
    fn bounds_hold() {
        let now = Instant::now();
        let mut j = Joiner::new(1000, 1);
        assert!(j.push("x", now).is_err());
        assert!(j.push("1:0/99:a", now).is_err(), "too many lines");
        assert!(j.push("1:0/2:a", now).unwrap().is_none());
        assert!(j.push("2:0/2:a", now).is_err(), "one pending at most");
        assert_eq!(j.expire(now + PART_TIMEOUT + Duration::from_secs(1)).len(), 1);
        assert!(j.push("2:0/2:a", now).unwrap().is_none(), "room again");
    }
}
