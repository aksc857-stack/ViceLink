// SPDX-License-Identifier: GPL-3.0-or-later
//! The player's profile (`<data_dir>\player_profile.ini`, 0.5.0): the character this player
//! plays in multiplayer, its look, and up to [`MAX_SAVED`] saved characters.
//!
//! The story leads (Jason, Lucia) are never a valid MP character ([`is_story_lead`]): they stay
//! the single-player character, kept hidden while a session runs (`sync::character`).
//!
//! The live wish (`desired()`) is what `sync::character` puts the player in. It is the saved
//! character, or a preview while the character picker is open.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

/// Lucia (`player_story000_00`) and Jason model keys (Kerosene/sixm/Protagonist Swap agree).
pub const LUCIA_MODEL: u64 = 0x6B13_B6B4_3F95_9856;
pub const JASON_MODEL: u64 = 0xFBF1_DAE4_1545_B75D;

pub fn is_story_lead(model: u64) -> bool {
    model == LUCIA_MODEL || model == JASON_MODEL
}

pub const MAX_SAVED: usize = 5;
pub const FILE_NAME: &str = "player_profile.ini";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Character {
    pub model: u64,
    /// MetaPed outfit (look) hash, 0 = the model's default.
    pub outfit: u32,
    /// Shown name (the model's list name).
    pub name: String,
}

impl Character {
    pub fn is_valid(&self) -> bool {
        self.model != 0 && !is_story_lead(self.model)
    }

    fn encode(&self) -> String {
        format!("{:016x},{:08x},{}", self.model, self.outfit, self.name.replace(['\r', '\n'], " "))
    }

    fn decode(raw: &str) -> Option<Self> {
        let mut it = raw.trim().splitn(3, ',');
        let model = u64::from_str_radix(it.next()?.trim().trim_start_matches("0x"), 16).ok()?;
        let outfit = u32::from_str_radix(it.next()?.trim().trim_start_matches("0x"), 16).ok()?;
        let name = it.next().unwrap_or("").trim().chars().take(64).collect();
        let c = Self { model, outfit, name };
        c.is_valid().then_some(c)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Profile {
    pub character: Option<Character>,
    pub saved: Vec<Character>,
    /// When the character or the saved list last changed (Unix ms, 0 = unknown). 0.13.0: the
    /// newer of this PC's and the online copy wins, so one account carries one character.
    pub changed_ms: u64,
}

impl Profile {
    pub fn parse(text: &str) -> Self {
        let mut p = Self::default();
        for line in text.lines() {
            let line = line.split(';').next().unwrap_or("").trim();
            let Some((k, v)) = line.split_once('=') else { continue };
            match k.trim() {
                "character" => p.character = Character::decode(v),
                "changed" => p.changed_ms = v.trim().parse().unwrap_or(0),
                k if k.starts_with("saved") => {
                    if let Some(c) = Character::decode(v)
                        && p.saved.len() < MAX_SAVED
                        && !p.saved.contains(&c)
                    {
                        p.saved.push(c);
                    }
                }
                _ => {}
            }
        }
        p
    }

    pub fn to_ini(&self) -> String {
        let mut out = String::from(
            "; GotTwoApples MP player profile: the character you play in multiplayer.\r\n\
             ; Format: model key (hex), look hash (hex), name. Jason and Lucia are not allowed.\r\n\
             ; Delete this file (or use Profile > Delete my profile) to choose again.\r\n",
        );
        if let Some(c) = &self.character {
            out.push_str(&format!("character = {}\r\n", c.encode()));
        }
        for (i, c) in self.saved.iter().enumerate() {
            out.push_str(&format!("saved{} = {}\r\n", i + 1, c.encode()));
        }
        if self.changed_ms != 0 {
            out.push_str(&format!("changed = {}\r\n", self.changed_ms));
        }
        out
    }

    /// The `character` part of the online profile (same text as the ini lines).
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "current": self.character.as_ref().map(Character::encode),
            "saved": self.saved.iter().map(Character::encode).collect::<Vec<_>>(),
            "changed_ms": self.changed_ms,
        })
    }

    /// Reads [`Self::to_json`] back; story characters and junk are dropped like in the ini.
    pub fn from_json(v: &serde_json::Value) -> Option<Self> {
        let changed_ms = v.get("changed_ms")?.as_u64()?;
        let character = v.get("current").and_then(|c| c.as_str()).and_then(Character::decode);
        let mut saved = Vec::new();
        for c in v.get("saved").and_then(|s| s.as_array()).into_iter().flatten().filter_map(|c| c.as_str()).filter_map(Character::decode) {
            if saved.len() < MAX_SAVED && !saved.contains(&c) {
                saved.push(c);
            }
        }
        Some(Self { character, saved, changed_ms })
    }

    /// Saves `c` as a slot (newest first, no duplicates, at most [`MAX_SAVED`]).
    pub fn remember(&mut self, c: Character) {
        if !c.is_valid() {
            return;
        }
        self.saved.retain(|s| s.model != c.model || s.outfit != c.outfit);
        self.saved.insert(0, c);
        self.saved.truncate(MAX_SAVED);
    }
}

// ---- process-wide state --------------------------------------------------------------------

static PATH: Mutex<Option<PathBuf>> = Mutex::new(None);
static PROFILE: Mutex<Option<Profile>> = Mutex::new(None);
static DESIRED_MODEL: AtomicU64 = AtomicU64::new(0);
static DESIRED_OUTFIT: AtomicU32 = AtomicU32::new(0);
/// Bumped on every new wish so `sync::character` sees a look change of the same model.
static DESIRED_GEN: AtomicU32 = AtomicU32::new(0);
static PREVIEWING: AtomicBool = AtomicBool::new(false);

fn set_desired(c: Option<&Character>) {
    DESIRED_MODEL.store(c.map_or(0, |c| c.model), Ordering::Release);
    DESIRED_OUTFIT.store(c.map_or(0, |c| c.outfit), Ordering::Release);
    DESIRED_GEN.fetch_add(1, Ordering::AcqRel);
}

/// Loads `<data_dir>\player_profile.ini` (missing file = no character chosen yet).
pub fn init(data_dir: &Path) -> Profile {
    let path = data_dir.join(FILE_NAME);
    let p = std::fs::read_to_string(&path).map(|t| Profile::parse(&t)).unwrap_or_default();
    set_desired(p.character.as_ref());
    *PATH.lock().unwrap_or_else(|e| e.into_inner()) = Some(path);
    *PROFILE.lock().unwrap_or_else(|e| e.into_inner()) = Some(p.clone());
    p
}

pub fn current() -> Profile {
    PROFILE.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_default()
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// A change made on this PC: stamped now, saved, and queued for the online profile.
fn store(mut p: Profile) -> std::io::Result<()> {
    p.changed_ms = now_ms();
    crate::stats::mark_unsent();
    write(p)
}

/// The online copy is newer (0.13.0): wear it and keep its time, so the next upload sends it
/// back unchanged. Not while the player is trying a character in the picker.
pub fn adopt_online(p: Profile) -> std::io::Result<()> {
    if !is_previewing() && !wearing_story_body() {
        set_desired(p.character.as_ref());
    }
    write(p)
}

fn write(p: Profile) -> std::io::Result<()> {
    let path = PATH.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let r = match &path {
        Some(path) => std::fs::write(path, p.to_ini()),
        None => Ok(()),
    };
    *PROFILE.lock().unwrap_or_else(|e| e.into_inner()) = Some(p);
    r
}

/// Makes `c` the player's character (saved now) and ends any preview.
pub fn choose(c: Character) -> std::io::Result<()> {
    if !c.is_valid() {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "story characters can't be chosen"));
    }
    let mut p = current();
    p.remember(c.clone());
    p.character = Some(c.clone());
    PREVIEWING.store(false, Ordering::Release);
    set_desired(Some(&c));
    store(p)
}

/// Co-op: back to the story character (Jason or Lucia); saved characters are kept.
pub fn play_story() -> std::io::Result<()> {
    let mut p = current();
    p.character = None;
    PREVIEWING.store(false, Ordering::Release);
    set_desired(None);
    store(p)
}

/// Co-op: back to the player's own character (the chosen one, else the newest saved one), when
/// their story character is taken. `false`: they have none yet.
pub fn play_own() -> bool {
    let p = current();
    match p.character.clone().or_else(|| p.saved.first().cloned()).filter(|c| c.is_valid() && !is_story_lead(c.model)) {
        Some(c) => choose(c).is_ok(),
        None => false,
    }
}

/// Co-op (0.20.0): wears a body of the other story character (`model` is Jason's or Lucia's)
/// for this session. Never saved: the profile file refuses story characters, and the session's
/// end ([`end_story_body`]) puts the saved character back as the wish.
pub fn wear_story_body(model: u64) -> bool {
    if !is_story_lead(model) {
        return false;
    }
    PREVIEWING.store(false, Ordering::Release);
    set_desired(Some(&Character { model, outfit: 0, name: String::new() }));
    true
}

/// Whether the wish is a story character's body ([`wear_story_body`]).
pub fn wearing_story_body() -> bool {
    is_story_lead(DESIRED_MODEL.load(Ordering::Acquire))
}

/// Ends a story character's body (session start/end): the saved character is wished again.
pub fn end_story_body() {
    if wearing_story_body() {
        set_desired(current().character.as_ref());
    }
}

/// Wears `c` for a moment (picker "Try"); not saved.
pub fn preview(c: &Character) {
    if c.is_valid() {
        PREVIEWING.store(true, Ordering::Release);
        set_desired(Some(c));
    }
}

/// Ends a preview without saving: back to the saved character.
pub fn cancel_preview() {
    if PREVIEWING.swap(false, Ordering::AcqRel) {
        set_desired(current().character.as_ref());
    }
}

pub fn is_previewing() -> bool {
    PREVIEWING.load(Ordering::Acquire)
}

/// Deletes the profile file and forgets the character (the picker asks again).
pub fn delete() -> std::io::Result<()> {
    let path = PATH.lock().unwrap_or_else(|e| e.into_inner()).clone();
    *PROFILE.lock().unwrap_or_else(|e| e.into_inner()) = Some(Profile::default());
    PREVIEWING.store(false, Ordering::Release);
    set_desired(None);
    match path {
        Some(p) if p.exists() => std::fs::remove_file(p),
        _ => Ok(()),
    }
}

/// What the player should be wearing now: `(model, outfit, generation)`; model 0 = nothing.
pub fn desired() -> (u64, u32, u32) {
    (
        DESIRED_MODEL.load(Ordering::Acquire),
        DESIRED_OUTFIT.load(Ordering::Acquire),
        DESIRED_GEN.load(Ordering::Acquire),
    )
}

/// True once [`init`] loaded the profile (the picker is only forced then).
pub fn is_loaded() -> bool {
    PATH.lock().unwrap_or_else(|e| e.into_inner()).is_some()
}

pub fn has_character() -> bool {
    current().character.is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_story_leads_refused() {
        let mut p = Profile::default();
        p.character = Some(Character { model: 0x63073d1ee4a0783a, outfit: 0x1234, name: "Cuban genpop".into() });
        p.remember(p.character.clone().unwrap());
        p.remember(Character { model: LUCIA_MODEL, outfit: 0, name: "Lucia".into() });
        assert_eq!(p.saved.len(), 1, "a story lead is never saved");
        let back = Profile::parse(&p.to_ini());
        assert_eq!(back, p);
        let text = format!("character = {:016x},0,Jason\r\n", JASON_MODEL);
        assert_eq!(Profile::parse(&text).character, None, "Jason in the file is ignored");
    }

    #[test]
    fn saved_slots_are_capped_and_newest_first() {
        let mut p = Profile::default();
        for i in 1..=7u64 {
            p.remember(Character { model: i, outfit: 0, name: format!("m{i}") });
        }
        assert_eq!(p.saved.len(), MAX_SAVED);
        assert_eq!(p.saved[0].model, 7);
        p.remember(Character { model: 5, outfit: 0, name: "m5".into() });
        assert_eq!(p.saved[0].model, 5);
        assert_eq!(p.saved.iter().filter(|c| c.model == 5).count(), 1);
    }

    #[test]
    fn a_story_body_is_never_saved_and_ends_with_the_session() {
        assert!(!wear_story_body(0x1234), "only Jason or Lucia");
        assert!(wear_story_body(LUCIA_MODEL));
        assert_eq!(desired().0, LUCIA_MODEL);
        assert!(current().character.is_none() && !current().to_ini().contains("6b13b6b4"), "not in the profile");
        end_story_body();
        assert_eq!(desired().0, 0, "back to the saved wish (none here)");
        assert!(!wearing_story_body());
    }

    #[test]
    fn bad_lines_are_ignored() {
        let p = Profile::parse("character = zz,1,x\nsaved1 = 10,zz,y\n; comment\nnonsense\n");
        assert_eq!(p, Profile::default());
    }
}
