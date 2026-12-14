// SPDX-License-Identifier: GPL-3.0-or-later
//! Session history (0.20.0, Me > Sessions): one line per play session in
//! `<data_dir>\sessions.txt`, from what the session summary already counts: when it started, how
//! long it ran, how many other players were met and the server's name. Never an address (names
//! are masked like the logs) and never a player's name. The newest [`KEEP`] are kept.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub const FILE_NAME: &str = "sessions.txt";
pub const KEEP: usize = 30;
const NAME_MAX: usize = 48;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// Unix seconds.
    pub start: u64,
    pub secs: u64,
    /// Other players seen.
    pub met: u32,
    pub server: String,
}

/// A server name as kept: no addresses, no tabs or line breaks, at most [`NAME_MAX`] characters.
fn clean(name: &str) -> String {
    let name = vicelink_diag::mask_ips(name).replace(['\t', '\r', '\n'], " ");
    let name: String = name.trim().chars().take(NAME_MAX).collect();
    if name.is_empty() { "Server".into() } else { name }
}

/// Lines `start<TAB>secs<TAB>met<TAB>server`, oldest first; bad lines are skipped.
pub fn parse(text: &str) -> Vec<Entry> {
    text.lines()
        .filter_map(|l| {
            let mut it = l.splitn(4, '\t');
            Some(Entry { start: it.next()?.trim().parse().ok()?, secs: it.next()?.trim().parse().ok()?, met: it.next()?.trim().parse().ok()?, server: clean(it.next()?) })
        })
        .collect()
}

pub fn render(entries: &[Entry]) -> String {
    entries.iter().map(|e| format!("{}\t{}\t{}\t{}\r\n", e.start, e.secs, e.met, clean(&e.server))).collect()
}

/// `entries` with `e` added, the newest [`KEEP`] only.
pub fn with(mut entries: Vec<Entry>, e: Entry) -> Vec<Entry> {
    entries.push(e);
    let extra = entries.len().saturating_sub(KEEP);
    entries.drain(..extra);
    entries
}

/// "45 min", "1 h 20 min", "under a minute".
pub fn duration(secs: u64) -> String {
    match (secs / 3600, secs % 3600 / 60) {
        (0, 0) => "under a minute".into(),
        (0, m) => format!("{m} min"),
        (h, 0) => format!("{h} h"),
        (h, m) => format!("{h} h {m} min"),
    }
}

struct Open {
    start: u64,
    server: String,
    me: String,
}

static PATH: Mutex<Option<PathBuf>> = Mutex::new(None);
static OPEN: Mutex<Option<Open>> = Mutex::new(None);

pub fn init(data_dir: &Path) {
    *PATH.lock().unwrap_or_else(|e| e.into_inner()) = Some(data_dir.join(FILE_NAME));
}

/// A session began on `server`; `me` is left out of the players met.
pub fn session_started(server: &str, me: &str) {
    *OPEN.lock().unwrap_or_else(|e| e.into_inner()) = Some(Open { start: crate::story_saves::unix_now(), server: server.to_owned(), me: me.to_owned() });
}

/// The session ended; `players` are everyone the session summary saw. Written at once.
pub fn session_ended<'a>(players: impl Iterator<Item = &'a str>) {
    let Some(open) = OPEN.lock().unwrap_or_else(|e| e.into_inner()).take() else { return };
    let Some(path) = PATH.lock().unwrap_or_else(|e| e.into_inner()).clone() else { return };
    let met = players.filter(|p| *p != open.me).count() as u32;
    let e = Entry { start: open.start, secs: crate::story_saves::unix_now().saturating_sub(open.start), met, server: open.server };
    let old = std::fs::read_to_string(&path).map(|t| parse(&t)).unwrap_or_default();
    if let Err(err) = std::fs::write(&path, render(&with(old, e)))
        && let Some(log) = crate::diag::log()
    {
        log.warn(format!("[history] {FILE_NAME} not written: {}", err.kind()));
    }
}

/// The kept sessions, newest first.
pub fn list() -> Vec<Entry> {
    let Some(path) = PATH.lock().unwrap_or_else(|e| e.into_inner()).clone() else { return Vec::new() };
    let mut v = std::fs::read_to_string(path).map(|t| parse(&t)).unwrap_or_default();
    v.reverse();
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_skips_bad_lines_and_hides_addresses() {
        let text = "1797279408\t2700\t3\tSunset Drive\r\nnonsense\n12\tx\t1\tBad\n1797280000\t40\t0\tJoin 198.51.100.4:27460\tnow\n";
        let e = parse(text);
        assert_eq!(e.len(), 2);
        assert_eq!(e[0], Entry { start: 1_797_279_408, secs: 2700, met: 3, server: "Sunset Drive".into() });
        assert!(!e[1].server.contains("198.51.100.4"), "{}", e[1].server);
        assert!(!e[1].server.contains('\t'));
        assert_eq!(parse(&render(&e)), e);
    }

    #[test]
    fn keeps_the_newest_thirty() {
        let mut v = Vec::new();
        for i in 0..40 {
            v = with(v, Entry { start: i, secs: 1, met: 0, server: "S".into() });
        }
        assert_eq!(v.len(), KEEP);
        assert_eq!(v[0].start, 10);
        assert_eq!(v[KEEP - 1].start, 39);
    }

    #[test]
    fn durations() {
        assert_eq!(duration(30), "under a minute");
        assert_eq!(duration(45 * 60), "45 min");
        assert_eq!(duration(3600), "1 h");
        assert_eq!(duration(4800), "1 h 20 min");
    }
}
