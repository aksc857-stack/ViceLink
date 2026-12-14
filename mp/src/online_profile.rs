// SPDX-License-Identifier: GPL-3.0-or-later
//! The account's profile on every PC (0.13.0). Once per sign-in the online copy is read first:
//! the stats are merged (each count keeps its larger value) and the newer character wins
//! (`changed_ms`). Only then may this PC upload, so a stale copy never overwrites the online one.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

/// The token whose online profile has been read (uploads wait for it).
static PULLED_FOR: Mutex<Option<String>> = Mutex::new(None);
static RUNNING: AtomicBool = AtomicBool::new(false);
/// Last try, so a failing read waits [`RETRY_EVERY`] instead of trying every frame.
static LAST_TRY: Mutex<Option<std::time::Instant>> = Mutex::new(None);
const RETRY_EVERY: std::time::Duration = std::time::Duration::from_secs(30);

/// Whether this sign-in's online profile was read, so this PC may upload.
pub fn ready(token: &str) -> bool {
    PULLED_FOR.lock().unwrap_or_else(|e| e.into_inner()).as_deref() == Some(token)
}

/// What to do with the online profile `online` given ours.
#[derive(Debug, PartialEq, Eq)]
pub enum CharacterChoice {
    KeepOurs,
    TakeOnline(crate::profile::Profile),
}

pub fn choose(ours: &crate::profile::Profile, online: &serde_json::Value) -> CharacterChoice {
    match online.get("character").and_then(crate::profile::Profile::from_json) {
        Some(o) if o.changed_ms > ours.changed_ms && (o.character.is_some() || !o.saved.is_empty()) => CharacterChoice::TakeOnline(o),
        _ => CharacterChoice::KeepOurs,
    }
}

/// Reads the online profile in the background once for `token`; failures retry next call.
pub fn pull_if_needed(master_url: &str, token: &str, log: crate::logger::LogHandle) {
    if ready(token) {
        return;
    }
    {
        let mut last = LAST_TRY.lock().unwrap_or_else(|e| e.into_inner());
        let now = std::time::Instant::now();
        if last.is_some_and(|t| now.saturating_duration_since(t) < RETRY_EVERY) || RUNNING.swap(true, Ordering::AcqRel) {
            return;
        }
        *last = Some(now);
    }
    let (url, token) = (master_url.to_owned(), token.to_owned());
    let spawned = std::thread::Builder::new().name("mp-profile-pull".into()).spawn(move || {
        match crate::master::get_profile(&url, &token) {
            Ok(online) => {
                if let Some(s) = online.get("stats") {
                    crate::stats::merge_online(crate::stats::from_json(s));
                } else {
                    crate::stats::mark_unsent();
                }
                match choose(&crate::profile::current(), &online) {
                    CharacterChoice::TakeOnline(p) => {
                        let name = p.character.as_ref().map_or("none", |c| c.name.as_str()).to_owned();
                        match crate::profile::adopt_online(p) {
                            Ok(()) => log.info(format!("[account] online profile is newer: character '{name}' taken from it")),
                            Err(e) => log.warn(format!("[account] online character taken but not saved here: {e}")),
                        }
                    }
                    CharacterChoice::KeepOurs => log.info("[account] online profile read: this PC's character is the newest, it will be sent".to_owned()),
                }
                if crate::free_tools::adopt_online(online.get("tools")) {
                    log.info(format!("[account] saved weapons and cars taken from the online profile: {} weapons, {} cars", crate::free_tools::loadout().len(), crate::free_tools::saved_cars().len()));
                }
                *PULLED_FOR.lock().unwrap_or_else(|e| e.into_inner()) = Some(token);
            }
            Err(e) => log.warn(format!("[account] online profile not read yet (retry soon): {e}")),
        }
        RUNNING.store(false, Ordering::Release);
    });
    if spawned.is_err() {
        RUNNING.store(false, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::{CharacterChoice, choose};
    use crate::profile::{Character, Profile};

    fn prof(model: u64, changed_ms: u64) -> Profile {
        let c = Character { model, outfit: 0, name: "A".into() };
        Profile { character: Some(c.clone()), saved: vec![c], changed_ms }
    }

    #[test]
    fn the_newer_character_wins_and_an_empty_online_profile_never_replaces_ours() {
        let ours = prof(0x1111, 2_000);
        let newer = serde_json::json!({ "character": prof(0x2222, 3_000).to_json() });
        let older = serde_json::json!({ "character": prof(0x2222, 1_000).to_json() });
        assert_eq!(choose(&ours, &newer), CharacterChoice::TakeOnline(prof(0x2222, 3_000)));
        assert_eq!(choose(&ours, &older), CharacterChoice::KeepOurs);
        assert_eq!(choose(&ours, &serde_json::json!({ "stats": {} })), CharacterChoice::KeepOurs, "0.12.0 profiles had only stats");
        let empty = serde_json::json!({ "character": Profile { changed_ms: 9_000, ..Profile::default() }.to_json() });
        assert_eq!(choose(&ours, &empty), CharacterChoice::KeepOurs);
        // Story characters never come in from the online copy.
        let story = serde_json::json!({ "character": { "current": format!("{:016x},00000000,Jason", crate::profile::JASON_MODEL), "saved": [], "changed_ms": 9_000 } });
        assert_eq!(choose(&ours, &story), CharacterChoice::KeepOurs);
    }

    #[test]
    fn stats_merge_keeps_every_larger_count() {
        use crate::stats::{Stats, merged};
        let a = Stats { kills: 5, deaths: 1, duel_wins: 0, duel_losses: 2, duel_draws: 0 };
        let b = Stats { kills: 3, deaths: 4, duel_wins: 1, duel_losses: 0, duel_draws: 0 };
        assert_eq!(merged(a, b), Stats { kills: 5, deaths: 4, duel_wins: 1, duel_losses: 2, duel_draws: 0 });
        let round = crate::stats::from_json(&serde_json::from_str::<serde_json::Value>(&crate::stats::profile_json(&a)).unwrap()["stats"]);
        assert_eq!(round, a);
    }

    #[test]
    fn profile_json_and_ini_keep_the_change_time() {
        let p = prof(0x3333, 1_234);
        assert_eq!(Profile::from_json(&p.to_json()), Some(p.clone()));
        assert_eq!(Profile::parse(&p.to_ini()), p);
    }
}
