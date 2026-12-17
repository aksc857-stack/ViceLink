// SPDX-License-Identifier: GPL-3.0-or-later
//! Weapon attachments and taking a weapon away (0.14.0), through the game's own natives.
//!
//! Studied in the 1.0.2.1 exe (plans/دراسة-مزامنة-المال-والأسلحة-والأغراض.md):
//! - **Never call** `GET_WEAPON_OBJECT_FROM_PED` (`0x04A87B70`): it runs the game's drop path
//!   (`0x4aa9990` -> `0x5bb2730`, then `0xcb5900` and `0x1215fe0(obj, 5)`, as `MAKE_PED_DROP_WEAPON`)
//!   and the weapon leaves the hand (0.14.0/0.15.0 logs: hand empty ~25 ms after each read).
//! - `_GET_MODIFIER_KEYS_OF_OBJECT(obj, &array)` (`0x04A848B0` -> `0x4AAF1D0`) fills the array
//!   the cell points at when its capacity fits (count `+0x08`, capacity `+0x0C`, element size
//!   `+0x10`, keys from `+0x28`), else it would make a new one: ours holds [`CAPACITY`].
//! - `_ADD_WEAPON_OBJECT_COMPONENTS(obj, array)` (`0x04A7E7C0` -> `0x4ABDAB0`) reads the same
//!   layout (the array itself, not a cell).
//! - A weapon goes with `_REMOVE_WEAPON_FROM_PED_BY_GUID(ped, &guid, joaat("default"))`, the
//!   guid from `_INVENTORY_FIND_GUID_FROM_ITEMID(inventory of the ped, weapon hash)`: the ped
//!   handle in slots 0-1, a pointer to the GUID in slot 2 (see [`remove_weapon`]).
//! - A ped's inventory id has the top bit set (0xC0xxxxxx or 0xD0xxxxxx: `0x2EC0BE0` gives
//!   0xC0000001 by default and keeps only ids `0x4FD5F10` calls character inventories), so as an
//!   i32 it is negative; only -1 (0xFFFFFFFF) means "no inventory" (handler `0x3EA8150`).

use crate::entity::{GameThread, ScriptHandle};
use crate::natives::{self, Arg};

pub const GET_MODIFIER_KEYS_OF_OBJECT: u64 = 0x04A8_48B0;
pub const ADD_WEAPON_OBJECT_COMPONENTS: u64 = 0x04A7_E7C0;
pub const REMOVE_WEAPON_FROM_PED_BY_GUID: u64 = 0x04A8_D3D0;
pub const INVENTORY_GET_INVENTORY_ID_FROM_PED: u64 = 0x03E8_A2D0;
pub const INVENTORY_FIND_GUID_FROM_ITEMID: u64 = 0x03E8_9E90;
/// Handler `(ped)` -> `0x4AA54E0`: the ped's inventory (`[ped+0x9C]` -> `0x4DD470`), checked with
/// `0x2EC9A60(inv, joaat("default"))`, then `0x2ED7180(inv, &tx, 0x26A8A803, joaat("default"))`:
/// every item of the weapon category (rvas `weapon_category_hash`) goes. Writes no result.
pub const REMOVE_ALL_WEAPONS_OF_PED: u64 = 0x04A8_CD80;
/// The inventory's "no transaction" id (`.bss`, set at start): what the remove native returns
/// when it made no transaction (`0x114A4C0`: no item with that GUID; `0x4AA4F90`: no ped).
pub const INV_INVALID_TX_ID: u64 = 0x0AB3_CD80;
/// `joaat("default")`, the reason scripts pass when they take a weapon.
pub const REASON_DEFAULT: u32 = 0xE4DF_46D5;
pub const GET_DEFAULT_AMMO_TYPE_FOR_WEAPON: u64 = 0x04A8_2C20;
pub const GET_MAX_AMMO_BY_TYPE: u64 = 0x04A8_4070;
pub const SET_PED_AMMO_BY_TYPE: u64 = 0x04A9_0910;
/// `GET_PED_AMMO_BY_TYPE(ped, ammo type) -> int` (`0xAA86B93EC62DDFCE`, handler from SixM's
/// natives list for this build, next to the setter above).
pub const GET_PED_AMMO_BY_TYPE: u64 = 0x04A8_4F50;
/// Keys our array holds (the game keeps at most 40 per weapon).
pub const CAPACITY: usize = 256;

/// An array in the game's layout, owned by us.
#[repr(C, align(16))]
struct KeyArray {
    head: [u32; 10],
    keys: [u32; CAPACITY],
}

impl KeyArray {
    fn new(keys: &[u32]) -> Box<Self> {
        let mut a = Box::new(Self { head: [0; 10], keys: [0; CAPACITY] });
        let n = keys.len().min(CAPACITY);
        a.head[2] = n as u32; // +0x08 count
        a.head[3] = CAPACITY as u32; // +0x0C capacity
        a.head[4] = 4; // +0x10 element size
        a.keys[..n].copy_from_slice(&keys[..n]);
        a
    }

    fn keys(&self) -> Vec<u32> {
        self.keys[..(self.head[2] as usize).min(CAPACITY)].to_vec()
    }
}

pub fn read_mods(gt: &GameThread, base: u64, obj: ScriptHandle) -> Option<Vec<u32>> {
    let arr = KeyArray::new(&[]);
    let mut cell: u64 = &*arr as *const KeyArray as u64;
    let ok = natives::call(gt, base, GET_MODIFIER_KEYS_OF_OBJECT, &[Arg::Handle(obj), Arg::U64(&mut cell as *mut u64 as u64)]).is_some_and(natives::ret_bool);
    // The game only swaps the cell for its own array when ours is too small, which [`CAPACITY`]
    // rules out; if it ever did, its array is left alone (never freed by us).
    (ok && cell == &*arr as *const KeyArray as u64).then(|| arr.keys())
}

/// Puts `keys` on weapon object `obj`.
pub fn add_mods(gt: &GameThread, base: u64, obj: ScriptHandle, keys: &[u32]) -> bool {
    if keys.is_empty() {
        return true;
    }
    let arr = KeyArray::new(keys);
    natives::call(gt, base, ADD_WEAPON_OBJECT_COMPONENTS, &[Arg::Handle(obj), Arg::U64(&*arr as *const KeyArray as u64)]).is_some_and(natives::ret_bool)
}

/// Takes `weapon` from `ped`. `false` when the game had no such weapon item for it, or made no
/// removal for it. `true` once the game took the removal (it may finish a frame later).
pub fn remove_weapon(gt: &GameThread, base: u64, ped: ScriptHandle, weapon: u32) -> bool {
    let Some(inv) = natives::call(gt, base, INVENTORY_GET_INVENTORY_ID_FROM_PED, &[Arg::Handle(ped)]).map(natives::ret_i32) else {
        return false;
    };
    // Until 0.21.0 every negative id stopped here, and a ped's id is always negative (module
    // doc), so no remove native was ever called (0.20.1 log: "remove all: 0 of 9 gone", twice).
    if inv == -1 {
        return false;
    }
    let find = || natives::call(gt, base, INVENTORY_FIND_GUID_FROM_ITEMID, &[Arg::U32(inv as u32), Arg::U32(weapon)]).filter(|g| *g != [0, 0]);
    let Some(guid) = find() else {
        return false;
    };
    // SAFETY: a u32 in the exe's own `.data`, mapped while the game runs.
    let no_tx = unsafe { core::ptr::read_volatile((base + INV_INVALID_TX_ID) as *const u32) };
    // 1.0.2.1 handler (0x04A8D3D0 -> 0x04AA4F90): slots 0-1 go to 0x526E340 like the ped handle
    // of INVENTORY_GET_INVENTORY_ID_FROM_PED (the item's owner), slot 2 is a pointer to the GUID,
    // slot 3 the reason; the scripts call it `(ped, &guid, joaat("default"))`. Until 0.21.0 the
    // GUID went in slots 0-1 and slot 2 was 0, so nothing was ever removed.
    // The GUID is read as four u32 (0x10FF7B0, see [`guid_words`]); FIND hands back the item's raw
    // 16 bytes. Which order the inventory keys on is not proven yet: the rebuilt raw order first,
    // then the bytes as FIND gave them. A GUID that matches no item removes nothing.
    for keep in [true, false] {
        let words = guid_words(guid, keep);
        let tx = natives::call(gt, base, REMOVE_WEAPON_FROM_PED_BY_GUID, &[Arg::Handle(ped), Arg::U64(words.as_ptr() as u64), Arg::U32(REASON_DEFAULT)]).map(natives::ret_u32);
        // The result is the removal's transaction id, or `no_tx` when the GUID matched no item.
        // The transaction is queued (`0xDAAC10`), so the item may still be listed this frame.
        if tx.is_some_and(|t| t != no_tx) || find().is_none() {
            return true;
        }
    }
    false
}

/// Takes every weapon-category item from `ped` in one call (see [`REMOVE_ALL_WEAPONS_OF_PED`]).
/// The game may finish it a frame later: read the carried list again after.
pub fn remove_all_weapons(gt: &GameThread, base: u64, ped: ScriptHandle) -> bool {
    natives::call(gt, base, REMOVE_ALL_WEAPONS_OF_PED, &[Arg::Handle(ped)]).is_some()
}

/// The four u32 the remove handler reads at the GUID pointer. It rebuilds the GUID as
/// `(w[0] << 32 | w[1], w[2] << 32 | w[3])`; `keep`: words that rebuild `guid` as it is, else
/// `guid`'s own bytes in memory order.
fn guid_words(guid: [u64; 2], keep: bool) -> [u32; 4] {
    let (lo, hi) = (|q: u64| q as u32, |q: u64| (q >> 32) as u32);
    if keep { [hi(guid[0]), lo(guid[0]), hi(guid[1]), lo(guid[1])] } else { [lo(guid[0]), hi(guid[0]), lo(guid[1]), hi(guid[1])] }
}

/// Fills `ped`'s ammo for `weapon` up to the game's maximum for its ammo type. `None` when the
/// weapon has no ammo type (melee, tools); else the amount set. Slots read from the 1.0.2.1
/// handlers: `(weapon) -> type`, `(ped[2], *out, type) -> bool`, `(ped[2], type, amount, reason)`.
/// Rounds `ped` has for `weapon` (its default ammo type, shared by weapons of that type);
/// `None` for a weapon without ammo (melee, tools) or when the read fails.
pub fn ammo_of(gt: &GameThread, base: u64, ped: ScriptHandle, weapon: u32) -> Option<i32> {
    let ty = natives::call(gt, base, GET_DEFAULT_AMMO_TYPE_FOR_WEAPON, &[Arg::U32(weapon)]).map(natives::ret_u32).filter(|&t| t != 0)?;
    natives::call(gt, base, GET_PED_AMMO_BY_TYPE, &[Arg::Handle(ped), Arg::U32(ty)]).map(natives::ret_i32).filter(|&n| n >= 0)
}

/// Sets `ped`'s rounds for `weapon` to `rounds` (capped by the type's maximum when the game
/// gives one). `None` for a weapon without ammo or when the call fails.
pub fn set_ammo(gt: &GameThread, base: u64, ped: ScriptHandle, weapon: u32, rounds: i32) -> Option<i32> {
    let ty = natives::call(gt, base, GET_DEFAULT_AMMO_TYPE_FOR_WEAPON, &[Arg::U32(weapon)]).map(natives::ret_u32).filter(|&t| t != 0)?;
    let mut max: i32 = 0;
    let ok = natives::call(gt, base, GET_MAX_AMMO_BY_TYPE, &[Arg::Handle(ped), Arg::U64(&mut max as *mut i32 as u64), Arg::U32(ty)]).is_some_and(natives::ret_bool);
    let amount = if ok && max > 0 { rounds.clamp(0, max) } else { rounds.max(0) };
    natives::call(gt, base, SET_PED_AMMO_BY_TYPE, &[Arg::Handle(ped), Arg::U32(ty), Arg::I32(amount), Arg::U32(REASON_DEFAULT)])?;
    Some(amount)
}

pub fn fill_ammo(gt: &GameThread, base: u64, ped: ScriptHandle, weapon: u32) -> Option<i32> {
    let ty = natives::call(gt, base, GET_DEFAULT_AMMO_TYPE_FOR_WEAPON, &[Arg::U32(weapon)]).map(natives::ret_u32).filter(|&t| t != 0)?;
    let mut max: i32 = 0;
    let ok = natives::call(gt, base, GET_MAX_AMMO_BY_TYPE, &[Arg::Handle(ped), Arg::U64(&mut max as *mut i32 as u64), Arg::U32(ty)]).is_some_and(natives::ret_bool);
    // shortcut: 250 when the game gives no maximum for the type; raise if a type needs more.
    let amount = if ok && max > 0 { max } else { 250 };
    natives::call(gt, base, SET_PED_AMMO_BY_TYPE, &[Arg::Handle(ped), Arg::U32(ty), Arg::I32(amount), Arg::U32(REASON_DEFAULT)])?;
    Some(amount)
}

#[cfg(test)]
mod tests {
    #[test]
    fn key_array_has_the_game_layout() {
        let a = super::KeyArray::new(&[7, 9]);
        let p = &*a as *const super::KeyArray as *const u8;
        // SAFETY: reading our own boxed struct.
        unsafe {
            assert_eq!(*(p.add(0x08) as *const u32), 2);
            assert_eq!(*(p.add(0x0C) as *const u32), super::CAPACITY as u32);
            assert_eq!(*(p.add(0x10) as *const u32), 4);
            assert_eq!(*(p.add(0x28) as *const u32), 7);
            assert_eq!(*(p.add(0x2C) as *const u32), 9);
        }
        assert_eq!(a.keys(), vec![7, 9]);
    }

    #[test]
    fn guid_words_rebuild_like_the_game() {
        // 0x10FF7B0: q0 = w[0] << 32 | w[1], q1 = w[2] << 32 | w[3].
        let rebuild = |w: [u32; 4]| [u64::from(w[0]) << 32 | u64::from(w[1]), u64::from(w[2]) << 32 | u64::from(w[3])];
        let g = [0x1111_2222_3333_4444, 0x5555_6666_7777_8888];
        assert_eq!(rebuild(super::guid_words(g, true)), g);
        let raw = super::guid_words(g, false);
        // SAFETY: reading the 16 bytes of a local array.
        assert_eq!(raw, unsafe { core::mem::transmute::<[u64; 2], [u32; 4]>(g) }, "memory order");
    }
}
