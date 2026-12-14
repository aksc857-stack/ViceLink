// SPDX-License-Identifier: GPL-3.0-or-later
//! The icon atlas (`ViceLink\icons.rgba`): built at first run from the player's own game files
//! (crate `vicelink-icons`), rebuilt when the icon list changes, and the icon key of every weapon
//! and death cause.

use std::path::{Path, PathBuf};

use vicelink_icons::{Art, Dict, Icon};
use vicelink_mp_ui::icons::ui;

use crate::weapons::WeaponClass;

#[path = "weapon_icons.rs"]
mod table;

/// Keys of per-weapon pictures: `WEAPON_KEY + index` in [`table::WEAPON_ICONS`].
const WEAPON_KEY: u32 = 0x100;
/// Keys of death-cause pictures: `CAUSE_KEY + index` in [`CAUSE_ART`].
const CAUSE_KEY: u32 = 0x200;

/// Game menu icons (white art, tinted by the UI), keys of `vicelink_mp_ui::icons::ui`.
const UI_ART: &[(u8, Dict, &str)] = &[
    (ui::SETTINGS, Dict::PausemenuTextures, "index_settings"),
    (ui::PERSON, Dict::PausemenuTextures, "index_personal"),
    (ui::MAP, Dict::PausemenuTextures, "index_map"),
    (ui::GANGS, Dict::PausemenuTextures, "index_gangs"),
    (ui::FLAG, Dict::PausemenuTextures, "index_discoveries"),
    (ui::LOCATION, Dict::PausemenuTextures, "index_location"),
    (ui::SHIELD, Dict::PausemenuTextures, "index_public_service"),
    (ui::HELP, Dict::PausemenuTextures, "index_help"),
    (ui::HEADSET_ON, Dict::ControlsCore, "headset_on"),
    (ui::HEADSET_OFF, Dict::ControlsCore, "headset_off"),
    (ui::LOCK, Dict::ControlsCore, "lock"),
    (ui::CHECK, Dict::ControlsCore, "checkbox_tick"),
    (ui::CROSS, Dict::ControlsCore, "checkbox_cross"),
    (ui::ARROW, Dict::ControlsCore, "confirm_arrow"),
    (ui::HEALTH, Dict::HudTextures, "player_status_health"),
    (ui::STAR, Dict::Blips, "blip_wanted_star"),
    (ui::RACING, Dict::PausemenuTextures, "index_racing"),
    (ui::PROGRESS, Dict::PausemenuTextures, "index_progress"),
    (ui::BRIEF, Dict::PausemenuTextures, "index_brief"),
    (ui::GAMEPAD, Dict::PausemenuTextures, "index_gamepad"),
    (ui::QUIT, Dict::PausemenuTextures, "index_quit"),
    (ui::CASH, Dict::Blips, "blip_cash"),
    (ui::PIN, Dict::Blips, "blip_waypoint"),
    (ui::HEART, Dict::Blips, "blip_health"),
];

/// Map-blip pictures (colour) used for deaths that are not a held weapon.
const CAUSE_ART: &[&str] = &[
    "blip_emoji_bomb",
    "blip_emoji_fire",
    "blip_emoji_fist",
    "blip_emoji_vehicle",
    "blip_heli",
    "blip_emoji_ocean",
    "blip_emoji_paw_prints",
    "blip_emoji_shocked",
    "blip_emoji_skull",
    "blip_emoji_heart_broken",
];

/// Picture for a death cause hash (see `weapons_table.rs`), by name in [`CAUSE_ART`].
fn cause_art(hash: u32, class: WeaponClass) -> Option<&'static str> {
    Some(match (class, hash) {
        (WeaponClass::Unarmed, _) => "blip_emoji_fist",
        (WeaponClass::Animal, _) => "blip_emoji_paw_prints",
        (_, 0x2024_f4e8 | 0x8b20_4e99) => "blip_emoji_bomb",           // Explosion, Mine
        (_, 0xdf8e_89eb | 0xbd19_4338) => "blip_emoji_fire",           // Fire, Smoke
        (_, 0xa36d_413e | 0x07fc_7d7a) => "blip_emoji_vehicle",        // Run over, Rammed
        (_, 0xc53c_030c) => "blip_heli",                               // Rotors
        (_, 0x736f_5990 | 0xff58_c4fb) => "blip_emoji_ocean",          // Drowned
        (_, 0x92bd_4ebb) => "blip_emoji_shocked",                      // Electrocuted
        (_, 0x8b73_33fb) => "blip_emoji_heart_broken",                 // Bled out
        (_, 0xcdc1_74b0 | 0x154d_eaae | 0x8c2c_f5c7 | 0xdff1_1faf) => "blip_emoji_skull", // Fall, Poison, Machinery, Cactus
        _ => return None,
    })
}

/// Icon key for a weapon or death-cause hash: its own picture, else a weapon of the same class.
pub fn key_for(hash: u32) -> Option<u32> {
    let own = |h: u32| table::WEAPON_ICONS.binary_search_by_key(&h, |e| e.0).ok().map(|i| WEAPON_KEY + i as u32);
    if let Some(k) = own(hash) {
        return Some(k);
    }
    let class = crate::weapons::class_of(hash)?;
    if let Some(name) = cause_art(hash, class) {
        return CAUSE_ART.iter().position(|&n| n == name).map(|i| CAUSE_KEY + i as u32);
    }
    if matches!(class, WeaponClass::Cause | WeaponClass::Special) {
        return None;
    }
    table::WEAPON_ICONS.iter().position(|&(h, _)| crate::weapons::class_of(h) == Some(class)).map(|i| WEAPON_KEY + i as u32)
}

/// Every icon of the atlas.
pub fn icon_list() -> Vec<Icon> {
    // The cash blip is a white `$` in a dark outline: kept in its colours (tinted, it is a blob).
    let ui = UI_ART.iter().map(|&(k, d, n)| Icon { key: u32::from(k), art: Art::Ui(d, n), white: k != ui::CASH });
    let weapons = table::WEAPON_ICONS.iter().enumerate().map(|(i, &(_, a))| Icon { key: WEAPON_KEY + i as u32, art: Art::Pool(a), white: false });
    let causes = CAUSE_ART.iter().enumerate().map(|(i, &n)| Icon { key: CAUSE_KEY + i as u32, art: Art::Ui(Dict::Blips, n), white: false });
    ui.chain(weapons).chain(causes).collect()
}

/// Folders that may hold the game files: LarpCity's `game-dir.txt`, then around the game exe.
fn game_dir_candidates(larp_root: Option<&Path>) -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Some(root) = larp_root
        && let Ok(s) = std::fs::read_to_string(root.join("game-dir.txt"))
    {
        let s = s.trim_start_matches('\u{feff}').trim();
        if !s.is_empty() {
            v.push(PathBuf::from(s));
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        v.extend(exe.ancestors().skip(1).take(3).map(Path::to_path_buf));
    }
    v.extend(arg_dirs(std::env::args_os().skip(1)));
    v
}

/// VODKA runs as `vodka.exe run <game folder or exe>`: the game is not near vodka.exe and there is
/// no `game-dir.txt`, so look at the launch arguments too (a folder as is, a file's folder).
fn arg_dirs(args: impl Iterator<Item = std::ffi::OsString>) -> Vec<PathBuf> {
    args.map(PathBuf::from)
        .filter_map(|p| if p.is_dir() { Some(p) } else if p.is_file() { p.parent().map(Path::to_path_buf) } else { None })
        .collect()
}

/// Reads `icons.rgba` from `data_dir`, building it first when it is missing or out of date.
/// `log(warn, line)` receives one line per step.
pub fn load_or_build(data_dir: &Path, larp_root: Option<&Path>, log: &mut dyn FnMut(bool, String)) -> Option<Vec<u8>> {
    let (path, stamp_path) = (data_dir.join("icons.rgba"), data_dir.join("icons.stamp"));
    let icons = icon_list();
    let stamp = vicelink_icons::stamp(&icons);
    let current = std::fs::read_to_string(&stamp_path).is_ok_and(|s| s.trim() == stamp);
    if current && let Ok(bytes) = std::fs::read(&path) {
        return Some(bytes);
    }
    let old = std::fs::read(&path).ok();
    let Some(files) = game_dir_candidates(larp_root).iter().find_map(|d| vicelink_icons::GameFiles::in_dir(d)) else {
        log(true, "[ui] icons: game files not found (game-dir.txt / exe folder); keeping the old icons if any".into());
        return old;
    };
    log(false, format!("[ui] icons: building {} icons from {}", icons.len(), files.exe.parent().map_or(String::new(), |p| p.display().to_string())));
    let t = std::time::Instant::now();
    match vicelink_icons::build(&files, &icons, &mut |line| log(true, format!("[ui] icons: {line}"))) {
        Ok(bytes) => {
            let saved = std::fs::write(&path, &bytes).and_then(|_| std::fs::write(&stamp_path, &stamp));
            log(saved.is_err(), format!("[ui] icons: built in {} ms{}", t.elapsed().as_millis(), saved.err().map_or(String::new(), |e| format!(", not saved: {e}"))));
            Some(bytes)
        }
        Err(e) => {
            log(true, format!("[ui] icons: build failed: {e}; keeping the old icons if any"));
            old
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The players' path on real game files: every icon is found.
    /// `VICELINK_LARP_ROOT=<Larp folder> VICELINK_ICONS_OUT=<folder> cargo test -p vicelink-mp --lib every_icon_builds -- --ignored`
    #[test]
    #[ignore = "needs the game files"]
    fn every_icon_builds_from_the_game_files() {
        let root = std::path::PathBuf::from(std::env::var("VICELINK_LARP_ROOT").expect("VICELINK_LARP_ROOT"));
        let out = std::path::PathBuf::from(std::env::var("VICELINK_ICONS_OUT").expect("VICELINK_ICONS_OUT"));
        let _ = std::fs::remove_file(out.join("icons.stamp"));
        let mut lines = Vec::new();
        let bytes = load_or_build(&out, Some(&root), &mut |warn, l| lines.push((warn, l)));
        assert!(bytes.is_some(), "{lines:?}");
        let warns: Vec<_> = lines.iter().filter(|(w, l)| *w && !l.contains("built in")).collect();
        assert!(warns.is_empty(), "icons not found: {warns:?}");
    }

    #[test]
    fn tables_are_sorted_and_keys_fit() {
        assert!(table::WEAPON_ICONS.windows(2).all(|w| w[0].0 < w[1].0));
        assert!(WEAPON_KEY + (table::WEAPON_ICONS.len() as u32) <= CAUSE_KEY);
        assert!(CAUSE_KEY + (CAUSE_ART.len() as u32) <= vicelink_mp_ui::icons::KEY_END);
        let keys: Vec<u32> = icon_list().iter().map(|i| i.key).collect();
        let mut dedup = keys.clone();
        dedup.sort_unstable();
        dedup.dedup();
        assert_eq!(dedup.len(), keys.len(), "keys are unique");
    }

    #[test]
    fn every_weapon_and_cause_has_an_icon() {
        let es9 = table::WEAPON_ICONS.binary_search_by_key(&0x362c_337e, |e| e.0).unwrap() as u32;
        assert_eq!(key_for(0x362c_337e), Some(WEAPON_KEY + es9), "Girardi ES9 has its own picture");
        assert_eq!(key_for(0xdf8e_89eb), Some(CAUSE_KEY + 1), "Fire");
        assert_eq!(key_for(0), Some(CAUSE_KEY + 2), "fists");
        // Named weapons without their own picture fall back to their class.
        assert_eq!(crate::weapons::class_of(0x7f02_43fe), Some(WeaponClass::Pistol));
        assert!(key_for(0x7f02_43fe).is_some(), "generic Pistol");
        for (h, c, n) in crate::weapons::all() {
            if !n.is_empty() && c != WeaponClass::Special {
                assert!(key_for(h).is_some(), "{n} ({h:#010x}, {c:?}) has no icon");
            }
        }
        // Each cause picture is used.
        for (i, n) in CAUSE_ART.iter().enumerate() {
            assert!(crate::weapons::all().any(|(h, _, _)| key_for(h) == Some(CAUSE_KEY + i as u32)), "{n} unused");
        }
    }

    #[test]
    fn launch_arguments_name_the_game_folder() {
        let dir = std::env::temp_dir().join(format!("vicelink-argdirs-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("game_scarlett_master.exe");
        std::fs::write(&exe, b"").unwrap();
        let args = ["run".into(), dir.clone().into_os_string(), exe.into_os_string(), "--no-such-path".into()];
        assert_eq!(arg_dirs(args.into_iter()), vec![dir.clone(), dir.clone()], "a folder, and a file's folder; words are skipped");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Full first-run build from the game files in `VICELINK_GAME_DIR` (skipped when unset): every icon is in the
    /// atlas, the atlas parses, and a second start reuses the file instead of rebuilding.
    #[test]
    fn builds_every_icon_from_the_game_files() {
        let Some(game) = std::env::var_os("VICELINK_GAME_DIR").map(PathBuf::from).filter(|d| vicelink_icons::GameFiles::in_dir(d).is_some()) else {
            return;
        };
        let dir = std::env::temp_dir().join(format!("vicelink-icons-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("game-dir.txt"), format!("\u{feff}{}\r\n", game.display())).unwrap();
        let mut lines = Vec::new();
        let t = std::time::Instant::now();
        let bytes = load_or_build(&dir, Some(&dir), &mut |w, l| lines.push((w, l))).expect("built");
        eprintln!("built in {:?}: {lines:#?}", t.elapsed());
        assert!(lines.iter().all(|(w, _)| !w), "no warnings: {lines:?}");
        let a = vicelink_mp_ui::icons::IconAtlas::parse(&bytes).expect("atlas parses");
        for i in icon_list() {
            assert!(a.keys.contains(&i.key), "{:?} missing", i.art);
        }
        if let Ok(out) = std::env::var("VICELINK_ICONS_OUT") {
            std::fs::write(out, &bytes).unwrap();
        }
        lines.clear();
        assert_eq!(load_or_build(&dir, Some(&dir), &mut |w, l| lines.push((w, l))).as_deref(), Some(&bytes[..]));
        assert!(lines.is_empty(), "second start reuses the file: {lines:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
