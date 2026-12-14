// SPDX-License-Identifier: GPL-3.0-or-later
//! Your own totals (0.7.0): PvP kills and deaths, 1v1 wins, losses and draws. Kept in
//! `stats.txt` in the mod folder and, while signed in, sent to your online profile
//! (`PUT /v1/profile`) at most once a minute. Only numbers: no names, no places, no times.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const UPLOAD_EVERY: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub kills: u32,
    pub deaths: u32,
    pub duel_wins: u32,
    pub duel_losses: u32,
    pub duel_draws: u32,
}

#[derive(Default)]
struct State {
    stats: Stats,
    path: Option<PathBuf>,
    /// Changed since the last upload.
    unsent: bool,
    last_upload: Option<Instant>,
    /// The Account page needs a redraw.
    dirty: bool,
    log: Option<crate::logger::LogHandle>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(State::default))
}

pub fn parse(text: &str) -> Stats {
    let mut s = Stats::default();
    for line in text.lines() {
        let Some((k, v)) = line.split_once('=') else { continue };
        let Ok(n) = v.trim().parse::<u32>() else { continue };
        match k.trim() {
            "kills" => s.kills = n,
            "deaths" => s.deaths = n,
            "duel_wins" => s.duel_wins = n,
            "duel_losses" => s.duel_losses = n,
            "duel_draws" => s.duel_draws = n,
            _ => {}
        }
    }
    s
}

pub fn render(s: &Stats) -> String {
    format!(
        "kills = {}\r\ndeaths = {}\r\nduel_wins = {}\r\nduel_losses = {}\r\nduel_draws = {}\r\n",
        s.kills, s.deaths, s.duel_wins, s.duel_losses, s.duel_draws
    )
}

/// The profile body: `{"stats": {...}, "character": {...}}`. One body, because `PUT /v1/profile`
/// replaces the whole profile (0.13.0: the character rides along so it follows the account).
pub fn profile_json(s: &Stats) -> String {
    let mut v = serde_json::json!({ "stats": {
        "kills": s.kills, "deaths": s.deaths,
        "duel_wins": s.duel_wins, "duel_losses": s.duel_losses, "duel_draws": s.duel_draws,
    }, "character": crate::profile::current().to_json() });
    // 0.19.0: saved weapons and cars too, in what is left of the online limit.
    let left = profile_limit().saturating_sub(v.to_string().len() + 16);
    v["tools"] = crate::free_tools::to_json(left);
    v.to_string()
}

/// The list service's limit for one profile (`maxProfileBytes` in `cloud/src/index.js`, 0.19.0).
pub const PROFILE_MAX_BYTES: usize = 20 * 1024;
/// The limit before 0.19.0, used when the list service refuses a bigger profile.
pub const OLD_PROFILE_MAX_BYTES: usize = 4 * 1024;
static PROFILE_LIMIT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(PROFILE_MAX_BYTES);

fn profile_limit() -> usize {
    PROFILE_LIMIT.load(std::sync::atomic::Ordering::Acquire)
}

/// The list service refused the profile as too big (an older one, 4 KB): send fewer cars,
/// at once. `true` when the limit was lowered now.
pub fn profile_too_big(error: &str) -> bool {
    let old = error.contains("at most") || error.contains("too large");
    old && PROFILE_LIMIT.swap(OLD_PROFILE_MAX_BYTES, std::sync::atomic::Ordering::AcqRel) != OLD_PROFILE_MAX_BYTES
}

/// Stats from the online profile's `stats` object (missing fields = 0).
pub fn from_json(v: &serde_json::Value) -> Stats {
    let n = |k: &str| v.get(k).and_then(serde_json::Value::as_u64).map_or(0, |n| n.min(u64::from(u32::MAX)) as u32);
    Stats { kills: n("kills"), deaths: n("deaths"), duel_wins: n("duel_wins"), duel_losses: n("duel_losses"), duel_draws: n("duel_draws") }
}

/// Field by field the larger of two copies: counts only grow, so nothing played is lost when
/// two PCs share one account.
pub fn merged(a: Stats, b: Stats) -> Stats {
    Stats {
        kills: a.kills.max(b.kills),
        deaths: a.deaths.max(b.deaths),
        duel_wins: a.duel_wins.max(b.duel_wins),
        duel_losses: a.duel_losses.max(b.duel_losses),
        duel_draws: a.duel_draws.max(b.duel_draws),
    }
}

/// Takes in the online counts after sign-in; the result is saved and sent back.
pub fn merge_online(online: Stats) {
    with(|s| {
        let m = merged(s.stats, online);
        if m != s.stats {
            s.stats = m;
            s.dirty = true;
            if let Some(p) = &s.path {
                let _ = std::fs::write(p, render(&s.stats));
            }
            if let Some(l) = &s.log {
                l.info(format!("[stats] merged with the online profile: {}", summary(&s.stats)));
            }
        }
        s.unsent = true;
    });
}

/// Something in the profile changed (the character): send it with the next upload.
pub fn mark_unsent() {
    with(|s| s.unsent = true);
}

/// Loads `stats.txt` from the mod folder (missing = all zero).
pub fn init(data_dir: &Path, log: Option<crate::logger::LogHandle>) {
    let path = data_dir.join("stats.txt");
    let (stats, how) = match std::fs::read_to_string(&path) {
        Ok(t) => (parse(&t), "loaded".to_owned()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (Stats::default(), "new (no stats.txt yet)".to_owned()),
        Err(e) => (Stats::default(), format!("could not read stats.txt ({e}), starting from zero")),
    };
    if let Some(l) = &log {
        l.info(format!("[stats] {how}: {}", summary(&stats)));
    }
    with(|s| {
        s.stats = stats;
        s.path = Some(path);
        s.dirty = true;
        s.log = log;
    });
}

fn summary(s: &Stats) -> String {
    format!("kills {} deaths {} | 1v1 won {} lost {} draw {}", s.kills, s.deaths, s.duel_wins, s.duel_losses, s.duel_draws)
}


pub fn current() -> Stats {
    with(|s| s.stats)
}

fn add(what: &str, f: impl FnOnce(&mut Stats)) {
    with(|s| {
        f(&mut s.stats);
        s.unsent = true;
        s.dirty = true;
        let saved = match s.path.as_ref().map(|p| std::fs::write(p, render(&s.stats))) {
            Some(Ok(())) => String::new(),
            Some(Err(e)) => format!(" (NOT saved: {e})"),
            None => " (not saved: stats not started)".to_owned(),
        };
        if let Some(l) = &s.log {
            l.info(format!("[stats] +1 {what}: {}{saved}", summary(&s.stats)));
        }
    });
}

pub fn on_kill() {
    add("kill", |s| s.kills = s.kills.saturating_add(1));
}

pub fn on_death() {
    add("death", |s| s.deaths = s.deaths.saturating_add(1));
}

/// A 1v1 of ours ended: `Some(true)` won, `Some(false)` lost, `None` a draw.
pub fn on_duel(won: Option<bool>) {
    let what = match won {
        Some(true) => "1v1 win",
        Some(false) => "1v1 loss",
        None => "1v1 draw",
    };
    add(what, |s| match won {
        Some(true) => s.duel_wins = s.duel_wins.saturating_add(1),
        Some(false) => s.duel_losses = s.duel_losses.saturating_add(1),
        None => s.duel_draws = s.duel_draws.saturating_add(1),
    });
}

/// Whether the Account page should redraw.
pub fn take_dirty() -> bool {
    with(|s| std::mem::take(&mut s.dirty))
}

/// The profile body to send now (changed, and a minute since the last try), marking it sent.
pub fn upload_due(now: Instant) -> Option<String> {
    with(|s| {
        if !s.unsent || s.last_upload.is_some_and(|t| now.saturating_duration_since(t) < UPLOAD_EVERY) {
            return None;
        }
        s.unsent = false;
        s.last_upload = Some(now);
        Some(profile_json(&s.stats))
    })
}

/// The upload failed: try again next time.
pub fn upload_failed() {
    with(|s| s.unsent = true);
}

/// "12 kills · 7 deaths" and "1v1: 3 won · 1 lost · 0 draws" for the Account page.
pub fn lines(s: &Stats) -> (String, String) {
    (
        format!("{} kills · {} deaths", s.kills, s.deaths),
        format!("{} won · {} lost · {} draws", s.duel_wins, s.duel_losses, s.duel_draws),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stats_file_roundtrip_ignores_junk_and_uploads_once_a_minute() {
        let s = Stats { kills: 12, deaths: 7, duel_wins: 3, duel_losses: 1, duel_draws: 2 };
        assert_eq!(parse(&render(&s)), s);
        assert_eq!(parse("kills = x\njunk\ndeaths=4"), Stats { deaths: 4, ..Stats::default() });
        let body: serde_json::Value = serde_json::from_str(&profile_json(&s)).unwrap();
        assert_eq!(body["stats"].to_string(), r#"{"deaths":7,"duel_draws":2,"duel_losses":1,"duel_wins":3,"kills":12}"#);
        assert!(body["character"].is_object(), "the character rides along (0.13.0)");
        assert!(body["tools"]["changed_ms"].is_u64(), "saved weapons and cars ride along (0.19.0)");
        assert!(profile_json(&s).len() <= PROFILE_MAX_BYTES);
        let t = Instant::now();
        with(|st| *st = State::default());
        assert!(upload_due(t).is_none(), "nothing changed");
        on_kill();
        on_duel(None);
        assert_eq!((current().kills, current().duel_draws), (1, 1));
        assert!(upload_due(t).is_some());
        on_death();
        assert!(upload_due(t + Duration::from_secs(30)).is_none(), "at most once a minute");
        assert!(upload_due(t + UPLOAD_EVERY).is_some());
        upload_failed();
        assert!(upload_due(t + UPLOAD_EVERY * 2).is_some(), "retried after a failure");
    }
}
