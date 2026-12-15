// SPDX-License-Identifier: GPL-3.0-or-later
//! Weapon facts read from the game files once (see `weapons_table.rs`): the class of every weapon
//! hash the game sends, its display name, and whether it fires bullets.

#[path = "weapons_table.rs"]
mod table;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WeaponClass {
    Unarmed,
    Pistol,
    Revolver,
    Smg,
    Rifle,
    Shotgun,
    Sniper,
    Heavy,
    Launcher,
    Thrown,
    Melee,
    Sports,
    Tool,
    Special,
    /// A death cause that is not a held weapon (fall, fire, run over ...).
    Cause,
    Animal,
}

impl WeaponClass {
    /// Weapons whose attack is a gunshot (mirrored as bullets + sound on the other side).
    pub fn fires_bullets(self) -> bool {
        matches!(
            self,
            Self::Pistol | Self::Revolver | Self::Smg | Self::Rifle | Self::Shotgun | Self::Sniper | Self::Heavy
        )
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Unarmed => "Fists",
            Self::Pistol => "Pistol",
            Self::Revolver => "Revolver",
            Self::Smg => "SMG",
            Self::Rifle => "Rifle",
            Self::Shotgun => "Shotgun",
            Self::Sniper => "Sniper",
            Self::Heavy => "Machine gun",
            Self::Launcher => "Launcher",
            Self::Thrown => "Thrown",
            Self::Melee => "Melee",
            Self::Sports => "Sports",
            Self::Tool => "Tool",
            Self::Special => "Special",
            Self::Cause => "",
            Self::Animal => "Animal",
        }
    }
}

fn entry(hash: u32) -> Option<&'static (u32, WeaponClass, &'static str)> {
    table::WEAPONS
        .binary_search_by_key(&hash, |e| e.0)
        .ok()
        .map(|i| &table::WEAPONS[i])
}

/// Class of `hash`, `None` for a hash the game files do not list.
/// Every named weapon a ped can carry (for carrying a loadout into a new body).
pub fn carriable_hashes() -> impl Iterator<Item = u32> {
    table::WEAPONS.iter().filter(|(_, c, n)| !n.is_empty() && !matches!(c, WeaponClass::Unarmed | WeaponClass::Cause | WeaponClass::Animal | WeaponClass::Special)).map(|(h, _, _)| *h)
}

/// Weapon groups of the Weapons menu (0.19.0), with their shown names.
pub const MENU_CLASSES: &[(WeaponClass, &str)] = &[
    (WeaponClass::Pistol, "Pistols"),
    (WeaponClass::Revolver, "Revolvers"),
    (WeaponClass::Smg, "SMGs"),
    (WeaponClass::Rifle, "Rifles"),
    (WeaponClass::Shotgun, "Shotguns"),
    (WeaponClass::Sniper, "Snipers"),
    (WeaponClass::Heavy, "Heavy"),
    (WeaponClass::Launcher, "Launchers"),
    (WeaponClass::Thrown, "Thrown"),
    (WeaponClass::Melee, "Melee"),
    (WeaponClass::Sports, "Sports"),
    (WeaponClass::Tool, "Tools"),
];

/// The carriable weapons of `class`, sorted by name.
pub fn of_class(class: WeaponClass) -> Vec<u32> {
    let mut v: Vec<u32> = carriable_hashes().filter(|&h| class_of(h) == Some(class)).collect();
    v.sort_by_key(|&h| display_name(h));
    v
}

pub fn class_of(hash: u32) -> Option<WeaponClass> {
    if hash == 0 {
        return Some(WeaponClass::Unarmed);
    }
    entry(hash).map(|e| e.1)
}

/// Display name for a kill feed: the weapon's own name, else its class, else its hash.
pub fn display_name(hash: u32) -> String {
    match entry(hash) {
        Some((_, _, name)) if !name.is_empty() => (*name).to_string(),
        Some((_, class, _)) => class.label().to_string(),
        None if hash == 0 => WeaponClass::Unarmed.label().to_string(),
        None => format!("{hash:#010x}"),
    }
}

/// Icon character for the kill feed (`""` without an icon; the renderer also draws nothing for
/// keys missing from `icons.rgba`).
pub fn icon_text(hash: u32) -> String {
    crate::game_icons::key_for(hash).map_or(String::new(), |k| format!("{} ", vicelink_mp_ui::icons::icon_char(k)))
}

/// Every hash the game files list, with class and name.
#[cfg(test)]
pub fn all() -> impl Iterator<Item = (u32, WeaponClass, &'static str)> {
    table::WEAPONS.iter().copied()
}

/// `true` when holding `hash` and pressing attack fires a gun.
pub fn fires_bullets(hash: u32) -> bool {
    class_of(hash).is_some_and(WeaponClass::fires_bullets)
}

/// The melee weapon in `carried` that keeps melee weapon `w` out (`None` for other classes).
/// The game carries one melee weapon: a second one is put in the hand, swapped with the first
/// every ~0.6 s and then dropped (0.20.0 logs: two Claw Hammers for 60 s, then one on the ground).
pub fn melee_in_the_way(w: u32, carried: &[u32]) -> Option<u32> {
    let melee = |x: u32| class_of(x) == Some(WeaponClass::Melee);
    if !melee(w) {
        return None;
    }
    carried.iter().copied().find(|&c| c != w && melee(c))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_melee_weapon_at_a_time() {
        // Claw Hammer 0x573fe73a, Claw Hammer 0xf59f9d17, Baton, Girardi ES9.
        assert_eq!(melee_in_the_way(0x573f_e73a, &[0x362c_337e, 0xf59f_9d17]), Some(0xf59f_9d17));
        assert_eq!(melee_in_the_way(0x573f_e73a, &[0x362c_337e, 0x573f_e73a]), None, "the same one again");
        assert_eq!(melee_in_the_way(0x3043_58ed, &[0x362c_337e]), None);
        assert_eq!(melee_in_the_way(0x362c_337e, &[0x3043_58ed]), None, "a gun is never kept out");
    }

    #[test]
    fn table_is_sorted_for_binary_search() {
        assert!(table::WEAPONS.windows(2).all(|w| w[0].0 < w[1].0));
    }

    #[test]
    fn weapons_seen_in_test_logs() {
        assert_eq!(class_of(0x362c337e), Some(WeaponClass::Pistol));
        assert_eq!(display_name(0x362c337e), "Girardi ES9");
        assert!(fires_bullets(0x9b877501)); // Vom Feuer VF5 (SMG)
        assert!(fires_bullets(0x2e40179c)); // Girardi AZ1200 (shotgun)
        assert!(!fires_bullets(0xed6e6008)); // Machete
        assert!(!fires_bullets(0));
        assert_eq!(display_name(0xdead_beef), "0xdeadbeef");
    }

    #[test]
    fn kill_feed_icons_use_the_atlas_key() {
        let k = crate::game_icons::key_for(0x362c_337e).unwrap();
        assert_eq!(icon_text(0x362c_337e), format!("{} ", vicelink_mp_ui::icons::icon_char(k)));
        assert_eq!(icon_text(0xdead_beef), "", "unknown hash has no icon");
    }
}
