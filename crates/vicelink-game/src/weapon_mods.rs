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
//!   guid from `_INVENTORY_FIND_GUID_FROM_ITEMID(inventory of the ped, weapon hash)`.

use crate::entity::{GameThread, ScriptHandle};
use crate::natives::{self, Arg};

pub const GET_MODIFIER_KEYS_OF_OBJECT: u64 = 0x04A8_48B0;
pub const ADD_WEAPON_OBJECT_COMPONENTS: u64 = 0x04A7_E7C0;
pub const REMOVE_WEAPON_FROM_PED_BY_GUID: u64 = 0x04A8_D3D0;
pub const INVENTORY_GET_INVENTORY_ID_FROM_PED: u64 = 0x03E8_A2D0;
pub const INVENTORY_FIND_GUID_FROM_ITEMID: u64 = 0x03E8_9E90;
/// `joaat("default")`, the reason scripts pass when they take a weapon.
pub const REASON_DEFAULT: u32 = 0xE4DF_46D5;
pub const GET_DEFAULT_AMMO_TYPE_FOR_WEAPON: u64 = 0x04A8_2C20;
pub const GET_MAX_AMMO_BY_TYPE: u64 = 0x04A8_4070;
pub const SET_PED_AMMO_BY_TYPE: u64 = 0x04A9_0910;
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

/// Takes `weapon` from `ped`. `false` when the game had no such weapon item for it.
pub fn remove_weapon(gt: &GameThread, base: u64, ped: ScriptHandle, weapon: u32) -> bool {
    let Some(inv) = natives::call(gt, base, INVENTORY_GET_INVENTORY_ID_FROM_PED, &[Arg::Handle(ped)]).map(natives::ret_i32) else {
        return false;
    };
    if inv < 0 {
        return false;
    }
    let find = || natives::call(gt, base, INVENTORY_FIND_GUID_FROM_ITEMID, &[Arg::I32(inv), Arg::U32(weapon)]).filter(|g| *g != [0, 0]);
    let Some(guid) = find() else {
        return false;
    };
    // The handler reads the GUID by value from slots 0-1, an optional out pointer from slot 2 and the
    // reason from slot 3; the ped comes from the item itself (0x04A8D3D0 -> 0x04AA4F90).
    natives::call(gt, base, REMOVE_WEAPON_FROM_PED_BY_GUID, &[Arg::U64(guid[0]), Arg::U64(guid[1]), Arg::U64(0), Arg::U32(REASON_DEFAULT)]);
    // Its status code is not proven, so the inventory is asked again.
    find().is_none()
}

/// Fills `ped`'s ammo for `weapon` up to the game's maximum for its ammo type. `None` when the
/// weapon has no ammo type (melee, tools); else the amount set. Slots read from the 1.0.2.1
/// handlers: `(weapon) -> type`, `(ped[2], *out, type) -> bool`, `(ped[2], type, amount, reason)`.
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
}
