// SPDX-License-Identifier: GPL-3.0-or-later
//! The game's story saves (0.20.0, Me > Story Saves): listed with their mission and time, and
//! backed up into `mods\ViceLink\save-backups\`. Read only on the game's folder.
//!
//! Where (checked on real files, LarpCity): `<data>\7952987A\saves\0009000000000001\<guid>\
//! <NAME>~<hash>\v<N>\` with `<data>` = `LARP_DATA_DIR` or `<LarpRoot>\data`. Each container
//! keeps only its newest `v<N>` (the game writes `v<N+1>` and drops the old one); in it a
//! `manifest` (u32 LE length-prefixed strings: name, display name, blob names) and blobs `0`, `1`.
//! Blob `0` ("Save Game Data") starts `ASAV`; the slot title is UTF-16 LE from byte 40 up to a
//! NUL, the save time is u32 LE Unix seconds at byte 32 (it matched every file's write time).
//! Story saves are `SARC0000`.. (slot 1..) and the autosave (title "(Autosave) ...").
//!
//! No restore from inside the game: the running game writes the autosave and `Player`
//! containers on its own (seen: autosave `v2109` written during play), so a save put back while
//! it runs can be overwritten at once, and whether the game re-reads its list was not proven.
//! A backup holds the container folder as it was, to be copied back with the game closed.

use std::path::{Path, PathBuf};

pub const TITLE_ID: &str = "7952987A";
pub const USER: &str = "0009000000000001";
/// Folder in the mod's data folder.
pub const BACKUPS: &str = "save-backups";

/// One story save: a container's newest version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Save {
    /// Container folder name (`SARC0003~f3a9b3e1a0576ae3`).
    pub container: String,
    /// Manifest name (`SARC0003`).
    pub name: String,
    /// The mission the game named it after, "(Autosave)" taken off.
    pub mission: String,
    pub autosave: bool,
    /// Unix seconds (header), 0 when unknown.
    pub saved_at: u64,
    pub version: u32,
    /// The `v<N>` folder.
    pub dir: PathBuf,
}

impl Save {
    /// "Autosave" or "Slot 4".
    pub fn slot(&self) -> String {
        if self.autosave {
            return "Autosave".into();
        }
        match self.name.strip_prefix("SARC").and_then(|d| d.parse::<u32>().ok()) {
            Some(n) => format!("Slot {}", n + 1),
            None => self.name.clone(),
        }
    }

    fn order(&self) -> (bool, String) {
        (!self.autosave, self.name.clone())
    }
}

/// The manifest's strings (name, display name, blob names); `None` when it does not read.
pub fn manifest(b: &[u8]) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let n = u32::from_le_bytes(b.get(i..i + 4)?.try_into().ok()?) as usize;
        i += 4;
        out.push(String::from_utf8_lossy(b.get(i..i.checked_add(n)?)?).into_owned());
        i += n;
    }
    (out.len() >= 2).then_some(out)
}

/// Title and save time from a "Save Game Data" blob's start.
pub fn header(b: &[u8]) -> Option<(String, u64)> {
    if b.len() < 42 || &b[..4] != b"ASAV" {
        return None;
    }
    let time = u64::from(u32::from_le_bytes(b[32..36].try_into().ok()?));
    let units: Vec<u16> = b[40..b.len().min(40 + 240)].as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).take_while(|&u| u != 0).collect();
    Some((String::from_utf16_lossy(&units).trim().to_owned(), time))
}

/// The game's saves folder for this PC, if it is there.
pub fn saves_dir(larp_root: Option<&Path>) -> Option<PathBuf> {
    let data = std::env::var_os("LARP_DATA_DIR").filter(|v| !v.is_empty()).map(PathBuf::from).or_else(|| larp_root.map(|r| r.join("data")))?;
    let dir = data.join(TITLE_ID).join("saves").join(USER);
    dir.is_dir().then_some(dir)
}

/// The first bytes of a blob (the header; a save is about 0.5 MB).
fn head(path: &Path) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut b = Vec::with_capacity(300);
    std::fs::File::open(path).ok()?.take(300).read_to_end(&mut b).ok()?;
    Some(b)
}

fn version_of(name: &str) -> Option<u32> {
    let n: u32 = name.strip_prefix('v')?.parse().ok()?;
    (format!("v{n}") == name).then_some(n)
}

/// The newest readable version of one container folder, as a story save (`None` for the
/// player profile, settings, or a folder that does not read).
pub fn read_container(folder: &Path) -> Option<Save> {
    let container = folder.file_name()?.to_string_lossy().into_owned();
    let mut versions: Vec<u32> = std::fs::read_dir(folder).ok()?.flatten().filter(|e| e.path().is_dir()).filter_map(|e| version_of(&e.file_name().to_string_lossy())).collect();
    versions.sort_unstable_by(|a, b| b.cmp(a));
    for version in versions {
        let dir = folder.join(format!("v{version}"));
        let Some(names) = std::fs::read(dir.join("manifest")).ok().and_then(|b| manifest(&b)) else { continue };
        let blob = names[2..].iter().position(|b| b == "Save Game Data").unwrap_or(0);
        let Some((title, saved_at)) = head(&dir.join(blob.to_string())).and_then(|b| header(&b)) else { continue };
        let autosave = title.starts_with("(Autosave)");
        if !autosave && !names[0].starts_with("SARC") {
            return None;
        }
        let mission = title.strip_prefix("(Autosave)").unwrap_or(&title).trim().to_owned();
        return Some(Save { container, name: names[0].clone(), mission, autosave, saved_at, version, dir });
    }
    None
}

/// Every story save under `user` (`...\0009000000000001` or a backup), autosave first.
pub fn list(user: &Path) -> Vec<Save> {
    let mut out = Vec::new();
    for config in std::fs::read_dir(user).into_iter().flatten().flatten().filter(|e| e.path().is_dir()) {
        for c in std::fs::read_dir(config.path()).into_iter().flatten().flatten() {
            if c.path().is_dir()
                && c.file_name().to_string_lossy().contains('~')
                && let Some(s) = read_container(&c.path())
            {
                out.push(s);
            }
        }
    }
    out.sort_by_key(Save::order);
    out
}

/// A folder name not taken yet under `parent`: `base`, then `base-2` .. `base-9`.
fn free_dir(parent: &Path, base: &str) -> Option<PathBuf> {
    std::iter::once(base.to_owned()).chain((2..=9).map(|i| format!("{base}-{i}"))).map(|n| parent.join(n)).find(|p| !p.exists())
}

/// How many times a backup is tried when the game writes the save while it is copied.
const BACKUP_TRIES: u32 = 2;

/// Copies `save` (its container folder with the newest version) to
/// `backups\<stamp>-<NAME>\<guid>\<container>\v<N>\`, so the folder under the stamp has the same
/// layout as the saves folder. Never writes over anything; checks the copy reads back. Gives up
/// with the reason after [`BACKUP_TRIES`] when the game keeps writing that save.
pub fn backup(save: &Save, backups: &Path, stamp: &str) -> Result<PathBuf, String> {
    let guid = save.dir.parent().and_then(Path::parent).and_then(Path::file_name).ok_or("the save's folder is not where it was")?;
    let root = free_dir(backups, &format!("{stamp}-{}", save.name)).ok_or("too many backups with this name and time")?;
    let mut why = String::new();
    for _ in 0..BACKUP_TRIES {
        let target = root.join(guid).join(&save.container).join(format!("v{}", save.version));
        let copied = (|| -> std::io::Result<()> {
            std::fs::create_dir_all(&target)?;
            for e in std::fs::read_dir(&save.dir)?.flatten() {
                if e.path().is_file() {
                    std::fs::copy(e.path(), target.join(e.file_name()))?;
                }
            }
            Ok(())
        })();
        // The game may have written a new version meanwhile: then this copy is not one save.
        let still = save.dir.parent().and_then(read_container).is_some_and(|s| s.version == save.version);
        let back = read_container(&root.join(guid).join(&save.container));
        match (copied, still, back) {
            (Ok(()), true, Some(b)) if b.mission == save.mission && b.saved_at == save.saved_at => return Ok(root),
            (Err(e), ..) => why = format!("copy failed ({})", e.kind()),
            (_, false, _) => why = "the game wrote this save while it was copied".into(),
            _ => why = "the copy does not read back".into(),
        }
        // Only our own half-made backup is removed.
        let _ = std::fs::remove_dir_all(&root);
        if why.starts_with("copy failed") {
            break;
        }
    }
    Err(why)
}

/// The backups: folder name under `backups` and the save in it, newest folder first.
pub fn backups(backups: &Path) -> Vec<(String, Save)> {
    let mut out: Vec<(String, Save)> = std::fs::read_dir(backups)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().is_dir())
        .flat_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            list(&e.path()).into_iter().map(move |s| (name.clone(), s))
        })
        .collect();
    out.sort_by(|a, b| b.0.cmp(&a.0));
    out
}

/// "just now", "5 min ago", "3 h ago", "2 days ago" (no time zone needed).
pub fn ago(now: u64, then: u64) -> String {
    if then == 0 || then > now + 60 {
        return "time unknown".into();
    }
    let s = now.saturating_sub(then);
    match s {
        0..60 => "just now".into(),
        60..3600 => format!("{} min ago", s / 60),
        3600..86_400 => format!("{} h ago", s / 3600),
        86_400..172_800 => "yesterday".into(),
        _ => format!("{} days ago", s / 86_400),
    }
}

// ---- the mod's own folders (set once at start) -----------------------------------------------

/// `(backups folder, the game's saves folder if found)`.
static DIRS: std::sync::Mutex<Option<(PathBuf, Option<PathBuf>)>> = std::sync::Mutex::new(None);

fn log(line: String) {
    if let Some(l) = crate::diag::log() {
        l.info(line);
    }
}

/// Finds the saves folder (logged without the path: it may hold the Windows user name).
pub fn init(data_dir: &Path, larp_root: Option<&Path>) {
    let saves = saves_dir(larp_root);
    log(match &saves {
        Some(d) => format!("[saves] {} story saves in the game's data folder", list(d).len()),
        None => "[saves] the game's story saves were not found (LarpCity's data folder only)".into(),
    });
    *DIRS.lock().unwrap_or_else(|e| e.into_inner()) = Some((data_dir.join(BACKUPS), saves));
}

fn dirs() -> Option<(PathBuf, Option<PathBuf>)> {
    DIRS.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The story saves (`None`: the folder is not known) and the backups.
pub fn current() -> (Option<Vec<Save>>, Vec<(String, Save)>) {
    let Some((b, s)) = dirs() else { return (None, Vec::new()) };
    (s.map(|s| list(&s)), backups(&b))
}

/// Backs up the save in `container` now: the backup's folder name, or why not.
pub fn back_up(container: &str) -> Result<String, String> {
    let (b, s) = dirs().ok_or("the mod's folder is not known")?;
    let save = s.map(|s| list(&s)).unwrap_or_default().into_iter().find(|x| x.container == container).ok_or("this save is gone")?;
    let stamp = crate::logger::local_stamp();
    match backup(&save, &b, &stamp) {
        Ok(dir) => {
            let name = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            log(format!("[saves] backed up {} ({}, v{}) to {BACKUPS}\\{name}", save.name, save.mission, save.version));
            Ok(name)
        }
        Err(why) => {
            log(format!("[saves] backup of {} not made: {why}", save.name));
            Err(why)
        }
    }
}

pub fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn man(names: &[&str]) -> Vec<u8> {
        names.iter().flat_map(|n| (n.len() as u32).to_le_bytes().into_iter().chain(n.bytes())).collect()
    }

    fn blob(title: &str, time: u32) -> Vec<u8> {
        let mut b = b"ASAV".to_vec();
        b.extend([2u32, 1, 3, 384, 368, 400_000, 1_300_000].iter().flat_map(|v| v.to_le_bytes()));
        b.extend(time.to_le_bytes());
        b.extend(0u32.to_le_bytes());
        b.extend(title.encode_utf16().flat_map(u16::to_le_bytes));
        b.extend([0, 0, 0x41, 0]);
        b
    }

    fn container(user: &Path, folder: &str, name: &str, v: u32, title: &str, time: u32) {
        let dir = user.join("00000000-0000-0000-0000-00007952987a").join(folder).join(format!("v{v}"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("manifest"), man(&[name, name, "Save Game Data", "Save Game Header"])).unwrap();
        std::fs::write(dir.join("0"), blob(title, time)).unwrap();
        std::fs::write(dir.join("1"), [6u8, 0, 0, 0]).unwrap();
    }

    #[test]
    fn header_and_manifest_as_the_game_writes_them() {
        assert_eq!(header(&blob("Mami Knows Best", 1_796_777_891)), Some(("Mami Knows Best".into(), 1_796_777_891)));
        assert_eq!(header(b"ASAX0000000000000000000000000000000000000000"), None);
        assert_eq!(header(b"ASAV"), None);
        assert_eq!(manifest(&man(&["SARC0013", "SARC0013", "Save Game Data"])).unwrap()[2], "Save Game Data");
        assert_eq!(manifest(&[9, 0, 0, 0, b'a']), None, "a length past the end");
        assert_eq!(manifest(&man(&["Player"])), None);
    }

    #[test]
    fn lists_story_saves_backs_one_up_and_reads_it_back() {
        let tmp = std::env::temp_dir().join(format!("vl-saves-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let user = tmp.join("saves").join(USER);
        container(&user, "SARC0003~f3a9b3e1a0576ae3", "SARC0003", 2, "Slam Dunk", 1_796_116_120);
        container(&user, "SARC0015~f3ad35e1a05a7da0", "SARC0015", 2109, "(Autosave) Dubious Provenance", 1_797_279_408);
        container(&user, "Player~333dc56ddffd8ea0", "Player", 231, "Player", 1_797_278_542);
        // An older version left behind is never the one read.
        container(&user, "SARC0003~f3a9b3e1a0576ae3", "SARC0003", 1, "Old", 1);
        let saves = list(&user);
        assert_eq!(saves.iter().map(|s| (s.slot(), s.mission.as_str())).collect::<Vec<_>>(), [("Autosave".to_owned(), "Dubious Provenance"), ("Slot 4".to_owned(), "Slam Dunk")]);
        assert_eq!(saves[1].version, 2);

        let bdir = tmp.join(BACKUPS);
        let first = backup(&saves[1], &bdir, "20261214-221648").unwrap();
        let second = backup(&saves[1], &bdir, "20261214-221648").unwrap();
        assert_ne!(first, second, "a second backup never lands on the first");
        let all = backups(&bdir);
        assert_eq!(all.len(), 2);
        assert!(all.iter().all(|(_, s)| s.mission == "Slam Dunk" && s.saved_at == 1_796_116_120));
        assert!(user.join("00000000-0000-0000-0000-00007952987a/SARC0003~f3a9b3e1a0576ae3/v2/0").is_file(), "the game's save is untouched");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn ages() {
        assert_eq!(ago(1000, 990), "just now");
        assert_eq!(ago(10_000, 10_000 - 300), "5 min ago");
        assert_eq!(ago(100_000, 100_000 - 7200), "2 h ago");
        assert_eq!(ago(1_000_000, 1_000_000 - 90_000), "yesterday");
        assert_eq!(ago(1_000_000, 1_000_000 - 3 * 86_400), "3 days ago");
        assert_eq!(ago(1_000_000, 0), "time unknown");
    }
}
