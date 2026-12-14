// SPDX-License-Identifier: GPL-3.0-or-later
//! Bans (`bans.txt`, v2 in 0.20.0): each ban has an id, the player's key (account id, or
//! `name:<name>` like `players.txt`), their name, an optional IP (never loopback: tunnel and LAN
//! bridge players all share it), an end time (unix seconds, 0 = permanent), a reason, who banned
//! and when. Old files (one `name` or `ip:<addr>` per line) are read as permanent bans and
//! written back in the new form. Ended bans are dropped by themselves.

use std::net::IpAddr;
use std::path::PathBuf;

use crate::logging::utc_parts;

/// Longest ban reason kept (the refusal message has 128 bytes in all).
pub const MAX_BAN_REASON: usize = 80;
/// Longest timed ban a member without `ban_perm` may give.
pub const MAX_TEMP_BAN_SECS: u64 = 30 * 86_400;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BanEntry {
    pub id: u32,
    /// Account id or `name:<lowercase name>`; empty for an old IP-only line.
    pub key: String,
    pub name: String,
    pub ip: Option<IpAddr>,
    /// Unix seconds the ban ends; 0 = permanent.
    pub until: u64,
    pub reason: String,
    pub by: String,
    pub at: u64,
}

impl BanEntry {
    /// One `bans.txt` line (no line break): `id key name ip until by at reason`, tab separated.
    pub fn to_line(&self) -> String {
        let ip = self.ip.map_or_else(|| "-".to_owned(), |ip| ip.to_string());
        format!("{}\t{}\t{}\t{ip}\t{}\t{}\t{}\t{}", self.id, field(&self.key), field(&self.name), self.until, field(&self.by), self.at, field(&self.reason))
    }

    pub fn from_line(line: &str) -> Option<Self> {
        let f: Vec<&str> = line.splitn(8, '\t').collect();
        let [id, key, name, ip, until, by, at, reason] = f[..] else { return None };
        Some(Self {
            id: id.parse().ok().filter(|&i| i > 0)?,
            key: key.to_owned(),
            name: name.to_owned(),
            ip: if ip == "-" { None } else { Some(ip.parse::<IpAddr>().ok().filter(|ip| !ip.is_loopback())?) },
            until: until.parse().ok()?,
            reason: reason.to_owned(),
            by: by.to_owned(),
            at: at.parse().ok()?,
        })
    }

    /// "until 2026-12-21 14:00 UTC" or "permanently".
    pub fn how_long(&self) -> String {
        if self.until == 0 { "permanently".to_owned() } else { format!("until {}", utc_date(self.until)) }
    }

    /// What a banned player is told at the door.
    pub fn refusal(&self) -> String {
        let head = if self.until == 0 { "Banned permanently".to_owned() } else { format!("Banned until {}", utc_date(self.until)) };
        if self.reason.is_empty() { head } else { format!("{head} - {}", self.reason) }
    }

    /// For `/bans`: `#3 Bob (fluxer:1, ip) until ... by X: reason`.
    pub fn describe(&self) -> String {
        let who = if self.name.is_empty() { self.key.clone() } else { self.name.clone() };
        let ip = if self.ip.is_some() { ", and their IP" } else { "" };
        let who = if who.is_empty() { "an IP address".to_owned() } else { who };
        let by = if self.by.is_empty() { String::new() } else { format!(" by {}", self.by) };
        let why = if self.reason.is_empty() { String::new() } else { format!(": {}", self.reason) };
        format!("#{} {who}{ip} {}{by}{why}", self.id, self.how_long())
    }
}

/// A field for a tab-separated line: no tabs or line breaks.
fn field(s: &str) -> String {
    s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect()
}

/// `2026-12-21 14:00 UTC`.
pub fn utc_date(unix: u64) -> String {
    let (y, mo, d, h, mi, _) = utc_parts(unix);
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02} UTC")
}

/// `30m`, `2h`, `7d`, `2w` → seconds; `perm` / `permanent` → 0. `None`: not a duration.
pub fn parse_duration(s: &str) -> Option<u64> {
    let s = s.trim().to_ascii_lowercase();
    if matches!(s.as_str(), "perm" | "permanent" | "forever") {
        return Some(0);
    }
    let unit = match s.chars().last()? {
        'm' => 60,
        'h' => 3_600,
        'd' => 86_400,
        'w' => 7 * 86_400,
        _ => return None,
    };
    let n: u64 = s[..s.len() - 1].parse().ok().filter(|&n| n > 0 && n <= 100_000)?;
    Some(n * unit)
}

#[derive(Clone, Debug, Default)]
pub struct Bans {
    entries: Vec<BanEntry>,
    next_id: u32,
    file: Option<PathBuf>,
}

impl Bans {
    pub fn load(file: Option<PathBuf>) -> Self {
        let mut b = Self { file, next_id: 1, ..Self::default() };
        let mut legacy = false;
        if let Some(text) = b.file.as_ref().and_then(|f| std::fs::read_to_string(f).ok()) {
            for line in text.lines().map(|l| l.trim_end_matches('\r')).filter(|l| !l.trim().is_empty() && !l.starts_with(';') && !l.starts_with('#')) {
                if line.contains('\t') {
                    if let Some(e) = BanEntry::from_line(line) {
                        b.next_id = b.next_id.max(e.id.saturating_add(1));
                        b.entries.push(e);
                    }
                    continue;
                }
                // Before 0.20.0: `name` or `ip:<addr>`, permanent.
                legacy = true;
                let line = line.trim();
                let mut e = BanEntry { id: 0, key: String::new(), name: String::new(), ip: None, until: 0, reason: String::new(), by: String::new(), at: 0 };
                match line.strip_prefix("ip:").map(|ip| ip.trim().parse::<IpAddr>()) {
                    Some(Ok(ip)) if !ip.is_loopback() => e.ip = Some(ip),
                    Some(_) => continue,
                    None => (e.key, e.name) = (format!("name:{}", line.to_lowercase()), line.to_owned()),
                }
                b.entries.push(e);
            }
        }
        for e in b.entries.iter_mut().filter(|e| e.id == 0) {
            e.id = b.next_id;
            b.next_id += 1;
        }
        if legacy {
            let _ = b.save();
        }
        b
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Drops bans that ended by `now` (unix seconds); `true` if any did (and the file was saved).
    pub fn prune(&mut self, now: u64) -> bool {
        let before = self.entries.len();
        self.entries.retain(|e| e.until == 0 || e.until > now);
        let gone = self.entries.len() != before;
        if gone {
            let _ = self.save();
        }
        gone
    }

    /// The ban that stops a player with one of `keys` or from `ip` (loopback never matches).
    pub fn find(&mut self, keys: &[&str], ip: Option<IpAddr>, now: u64) -> Option<BanEntry> {
        self.prune(now);
        // Linux dual-stack sockets show IPv4 players as ::ffff:a.b.c.d: compare the plain form.
        let ip = ip.map(|ip| ip.to_canonical()).filter(|ip| !ip.is_loopback());
        self.entries
            .iter()
            .find(|e| (!e.key.is_empty() && keys.contains(&e.key.as_str())) || (ip.is_some() && e.ip.map(|i| i.to_canonical()) == ip))
            .cloned()
    }

    /// Adds a ban (a new id unless `e.id` is set and free, as when an unban is undone); a ban
    /// already on the same key is replaced. Returns the id.
    pub fn add(&mut self, mut e: BanEntry) -> std::io::Result<u32> {
        if !e.key.is_empty() {
            self.entries.retain(|o| o.key != e.key);
        }
        e.ip = e.ip.map(|ip| ip.to_canonical()).filter(|ip| !ip.is_loopback());
        e.reason = crate::config::truncate_utf8(&field(e.reason.trim()), MAX_BAN_REASON);
        if e.id == 0 || self.entries.iter().any(|o| o.id == e.id) {
            e.id = self.next_id;
        }
        self.next_id = self.next_id.max(e.id.saturating_add(1));
        let id = e.id;
        self.entries.push(e);
        self.save().map(|()| id)
    }

    /// Removes the whole entry (key and IP) with this id.
    pub fn remove_id(&mut self, id: u32) -> std::io::Result<Option<BanEntry>> {
        let Some(i) = self.entries.iter().position(|e| e.id == id) else { return Ok(None) };
        let e = self.entries.remove(i);
        self.save().map(|()| Some(e))
    }

    /// The ban on `key`.
    pub fn by_key(&self, key: &str) -> Option<&BanEntry> {
        self.entries.iter().find(|e| e.key == key)
    }

    pub fn by_id(&self, id: u32) -> Option<&BanEntry> {
        self.entries.iter().find(|e| e.id == id)
    }

    /// Bans whose name is `name` (case ignored).
    pub fn by_name(&self, name: &str) -> Vec<&BanEntry> {
        self.entries.iter().filter(|e| e.name.eq_ignore_ascii_case(name)).collect()
    }

    pub fn entries(&self) -> &[BanEntry] {
        &self.entries
    }

    /// Writes the file (crash-safe).
    pub fn save(&self) -> std::io::Result<()> {
        let Some(f) = &self.file else { return Ok(()) };
        let mut text = String::from(
            "; Vice Link bans v2: id, key, name, ip (- = none), until (unix seconds, 0 = permanent), by, at, reason. Tab separated.\n",
        );
        for e in &self.entries {
            text.push_str(&e.to_line());
            text.push('\n');
        }
        crate::fsutil::write_atomic(f, text.as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("g2mp_{name}_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let f = dir.join("bans.txt");
        let _ = std::fs::remove_file(&f);
        f
    }

    fn ban(key: &str, ip: Option<&str>, until: u64) -> BanEntry {
        BanEntry { id: 0, key: key.into(), name: "Bob".into(), ip: ip.map(|i| i.parse().unwrap()), until, reason: "spam\there".into(), by: "Mod".into(), at: 100 }
    }

    #[test]
    fn durations_parse() {
        assert_eq!(parse_duration("30m"), Some(1_800));
        assert_eq!(parse_duration("2H"), Some(7_200));
        assert_eq!(parse_duration("7d"), Some(604_800));
        assert_eq!(parse_duration("2w"), Some(1_209_600));
        assert_eq!(parse_duration("perm"), Some(0));
        assert_eq!(parse_duration("permanent"), Some(0));
        for bad in ["", "d", "0d", "-1d", "7x", "cheating", "1.5h", "999999w"] {
            assert_eq!(parse_duration(bad), None, "{bad}");
        }
    }

    #[test]
    fn legacy_file_is_read_and_rewritten() {
        let f = tmp("bans_legacy");
        std::fs::write(&f, "; old\nGriefer\nip:8.8.4.4\nip:127.0.0.1\nip:nonsense\n").unwrap();
        let mut b = Bans::load(Some(f.clone()));
        assert_eq!(b.len(), 2, "loopback and broken lines dropped");
        assert_eq!(b.find(&["name:griefer"], None, 5).map(|e| (e.id, e.until)), Some((1, 0)));
        assert_eq!(b.find(&["name:x"], Some("8.8.4.4".parse().unwrap()), 5).map(|e| e.id), Some(2));
        // A Linux server sees the same player as ::ffff:8.8.4.4.
        assert_eq!(b.find(&["name:x"], Some("::ffff:8.8.4.4".parse().unwrap()), 5).map(|e| e.id), Some(2));
        assert!(std::fs::read_to_string(&f).unwrap().contains("1\tname:griefer\tGriefer\t-\t0\t"), "written back as v2");
        let again = Bans::load(Some(f));
        assert_eq!(again.entries(), b.entries());
    }

    #[test]
    fn bans_expire_roundtrip_and_skip_loopback() {
        let f = tmp("bans_v2");
        let mut b = Bans::load(Some(f.clone()));
        let id = b.add(ban("fluxer:1", Some("127.0.0.1"), 1_000)).unwrap();
        let ext = b.add(ban("name:other", Some("8.8.4.4"), 0)).unwrap();
        assert_eq!((id, ext), (1, 2));
        assert_eq!(b.by_id(1).unwrap().ip, None, "loopback never kept");
        assert_eq!(b.by_id(1).unwrap().reason, "spam here");
        let lo: IpAddr = "127.0.0.1".parse().unwrap();
        assert!(b.find(&["name:someone"], Some(lo), 999).is_none(), "loopback is never banned");
        assert!(b.find(&["name:someone"], Some("::ffff:127.0.0.1".parse().unwrap()), 999).is_none(), "nor mapped loopback");
        assert_eq!(b.find(&["name:bob", "fluxer:1"], None, 999).map(|e| e.id), Some(1));
        assert_eq!(b.find(&[], Some("8.8.4.4".parse().unwrap()), 999).map(|e| e.id), Some(2));
        let mut back = Bans::load(Some(f.clone()));
        assert_eq!(back.entries(), b.entries());
        // At its end time the ban drops by itself, also from the file.
        assert!(back.find(&["fluxer:1"], None, 1_000).is_none());
        assert_eq!(Bans::load(Some(f.clone())).len(), 1);
        // Unban removes the whole entry, IP too.
        assert_eq!(back.remove_id(2).unwrap().map(|e| e.key), Some("name:other".into()));
        assert!(back.find(&[], Some("8.8.4.4".parse().unwrap()), 0).is_none());
        // A second ban on the same key replaces the first; a freed id can come back (undo).
        let mut e = ban("fluxer:9", None, 0);
        e.id = 2;
        assert_eq!(back.add(e).unwrap(), 2);
        assert_eq!(back.add(ban("fluxer:9", None, 0)).unwrap(), 3);
        assert_eq!(back.len(), 1);
    }

    #[test]
    fn refusal_says_until_when_and_why() {
        let mut e = ban("fluxer:1", None, 1_766_325_600);
        e.reason = "cheating".into();
        assert_eq!(e.refusal(), "Banned until 2025-12-21 14:00 UTC - cheating");
        e.until = 0;
        assert_eq!(e.refusal(), "Banned permanently - cheating");
        e.reason.clear();
        assert_eq!(e.refusal(), "Banned permanently");
    }
}
