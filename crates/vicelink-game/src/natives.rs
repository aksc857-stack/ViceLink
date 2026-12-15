// SPDX-License-Identifier: GPL-3.0-or-later
//! Calls script native *handlers* the way the script VM does (0.5.0, character bodies).
//!
//! Every 1.0.2.1 handler read so far (`SET_ENTITY_VISIBLE` 0x03C14F80, `PLAYER_PED_ID`
//! 0x04504480, `GET_ENTITY_COORDS` 0x03C09D00, `NETWORK_RESURRECT_LOCAL_PLAYER` 0x04C15360,
//! `_CHANGE_PLAYER_TO_PED` 0x044FCEA0, `SET_PLAYER_MODEL` 0x044FCDC0) has the same shape:
//!
//! ```text
//! cmp dword [rcx+0x10], 0 ; js -> registration path (argc < 0 writes the native hash)
//! lock  [namespace mutex] (0x4B40)
//! rax = [rcx]             ; args: 8-byte slots, a handle or a vector takes two (16 bytes)
//! ... inner call ...
//! [[rcx+8]] = result      ; up to 16 bytes (a handle or a vector)
//! unlock (0x4D9DAB0)
//! ```
//!
//! So a handler is called with a small context `{ args, ret, argc }` and takes the same lock
//! scripts take. Only call on the game thread (`&GameThread`), only with handles of live
//! entities. Returns `None` when the table has no address for the handler.

use crate::entity::{GameThread, ScriptHandle};

/// One native argument. Handles and vectors fill two 8-byte slots, like the VM's.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Arg {
    Handle(ScriptHandle),
    /// "No entity" (two zero slots), e.g. `SET_ENTITY_HEALTH`'s damage source.
    NoEntity,
    Vec3([f32; 3]),
    I32(i32),
    U32(u32),
    F32(f32),
    Bool(bool),
    U64(u64),
}

/// Upper bound of argument slots any native used here needs.
pub const MAX_SLOTS: usize = 16;

/// Packs `args` into the VM's slot layout. `None` when they need more than [`MAX_SLOTS`].
pub fn pack_args(args: &[Arg]) -> Option<([u64; MAX_SLOTS], usize)> {
    let mut slots = [0u64; MAX_SLOTS];
    let mut n = 0usize;
    for a in args {
        let need = match a {
            Arg::Handle(_) | Arg::NoEntity | Arg::Vec3(_) => 2,
            _ => 1,
        };
        if n + need > MAX_SLOTS {
            return None;
        }
        match *a {
            Arg::Handle(h) => {
                slots[n] = h.0[0];
                slots[n + 1] = h.0[1];
            }
            Arg::NoEntity => {}
            Arg::Vec3([x, y, z]) => {
                slots[n] = u64::from(x.to_bits()) | (u64::from(y.to_bits()) << 32);
                slots[n + 1] = u64::from(z.to_bits());
            }
            Arg::I32(v) => slots[n] = v as i64 as u64,
            Arg::U32(v) => slots[n] = u64::from(v),
            Arg::F32(v) => slots[n] = u64::from(v.to_bits()),
            Arg::Bool(v) => slots[n] = u64::from(v),
            Arg::U64(v) => slots[n] = v,
        }
        n += need;
    }
    Some((slots, n))
}

#[repr(C, align(16))]
struct Slots([u64; MAX_SLOTS]);

#[repr(C, align(16))]
struct Ret([u64; 2]);

/// The VM's call context: args at +0, result at +8, argc at +0x10. Zero padding after it in
/// case a handler reads further (none of the ones read does).
#[repr(C)]
struct CallCtx {
    args: *mut u64,
    ret: *mut u64,
    argc: i32,
    _pad: [u32; 31],
}

/// Calls the handler at `title_base + handler_rva` with `args`; returns the 16 result bytes.
pub fn call(_gt: &GameThread, title_base: u64, handler_rva: u64, args: &[Arg]) -> Option<[u64; 2]> {
    if title_base == 0 || handler_rva == 0 {
        return None;
    }
    for a in args {
        if let Arg::Handle(h) = a
            && (!h.is_valid() || h.has_unsettled_guid_lane())
        {
            return None;
        }
    }
    // A crash inside the game's handler names it in the crash log (open steps).
    let _s = vicelink_diag::quiet_n("native", handler_rva);
    let (packed, n) = pack_args(args)?;
    let mut slots = Slots(packed);
    let mut ret = Ret([0; 2]);
    let mut ctx = CallCtx {
        args: slots.0.as_mut_ptr(),
        ret: ret.0.as_mut_ptr(),
        argc: n as i32,
        _pad: [0; 31],
    };
    // SAFETY: handler shape verified (module doc); game thread; handles checked above.
    let f: extern "system" fn(*mut CallCtx) = unsafe { core::mem::transmute((title_base + handler_rva) as usize) };
    f(&mut ctx);
    Some(ret.0)
}

/// Result helpers.
pub fn ret_bool(r: [u64; 2]) -> bool {
    (r[0] & 0xFFFF_FFFF) != 0
}
pub fn ret_i32(r: [u64; 2]) -> i32 {
    r[0] as u32 as i32
}
pub fn ret_u32(r: [u64; 2]) -> u32 {
    r[0] as u32
}
pub fn ret_handle(r: [u64; 2]) -> ScriptHandle {
    ScriptHandle(r)
}
pub fn ret_vec3(r: [u64; 2]) -> [f32; 3] {
    [f32::from_bits(r[0] as u32), f32::from_bits((r[0] >> 32) as u32), f32::from_bits(r[1] as u32)]
}

/// Handler RVAs (1.0.2.1, VISE natives profile). Overridable in `rvas.json` under `native.<name>`.
pub mod rva {
    pub const CHANGE_PLAYER_TO_PED: u64 = 0x044F_CEA0;
    pub const PLAYER_PED_ID: u64 = 0x0450_4480;
    /// Do not call from the main tick: it allocates from the script thread's pool and crashes there.
    pub const PLAYER_ID: u64 = 0x022D_3120;
    pub const SET_ENTITY_VISIBLE: u64 = 0x03C1_4F80;
    pub const IS_ENTITY_VISIBLE: u64 = 0x03C0_E7D0;
    pub const SET_ENTITY_COLLISION: u64 = 0x03C1_34D0;
    pub const FREEZE_ENTITY_POSITION: u64 = 0x03C0_8A00;
    pub const SET_ENTITY_INVINCIBLE: u64 = 0x03C1_4370;
    pub const SET_ENTITY_COORDS_NO_OFFSET: u64 = 0x03C1_36D0;
    pub const GET_ENTITY_COORDS: u64 = 0x03C0_9D00;
    pub const GET_ENTITY_HEADING: u64 = 0x03C0_9ED0;
    pub const SET_ENTITY_HEADING: u64 = 0x03C1_3B80;
    pub const IS_ENTITY_DEAD: u64 = 0x03C0_DDB0;
    pub const DOES_ENTITY_EXIST: u64 = 0x03C0_7510;
    pub const DELETE_ENTITY: u64 = 0x03C0_6FF0;
    pub const SET_ENTITY_AS_MISSION_ENTITY: u64 = 0x03C1_2F00;
    pub const GET_ENTITY_HEALTH: u64 = 0x03C0_9F50;
    pub const SET_ENTITY_HEALTH: u64 = 0x03C1_3BE0;
    pub const GET_ENTITY_MAX_HEALTH: u64 = 0x03C0_A3E0;
    pub const SET_ENTITY_MAX_HEALTH: u64 = 0x03C1_4790;
    pub const GET_PED_RELATIONSHIP_GROUP_HASH: u64 = 0x04BC_D6A0;
    pub const SET_PED_RELATIONSHIP_GROUP_HASH: u64 = 0x04BD_A5D0;
    pub const GET_PED_RELATIONSHIP_GROUP_DEFAULT_HASH: u64 = 0x04BC_D640;
    pub const SET_PED_RELATIONSHIP_GROUP_DEFAULT_HASH: u64 = 0x04BD_A570;
    pub const GET_PED_BRAWLING_STYLE: u64 = 0x04BC_C070;
    pub const SET_PED_BRAWLING_STYLE: u64 = 0x04BD_7E70;
    pub const SET_PED_HEALTH_CONFIG: u64 = 0x04BD_9160;
    pub const GET_PED_CONFIG_FLAG: u64 = 0x04BC_C150;
    pub const SET_PED_CONFIG_FLAG: u64 = 0x04BD_8670;
    pub const HAS_PED_GOT_WEAPON: u64 = 0x04A8_81D0;
    pub const GET_DEFAULT_UNARMED_WEAPON_HASH: u64 = 0x04A8_2C80;
    pub const SET_CURRENT_PED_WEAPON: u64 = 0x04A8_ECA0;
    /// `(ped) -> bool`: the ped is in a fist / melee fight (handler checked in the exe, 0.10.0).
    pub const IS_PED_IN_MELEE_COMBAT: u64 = 0x04BD_0AF0;
    /// `PED::IS_PED_GETTING_INTO_A_VEHICLE(ped) -> bool` (`0xA8DDB87144F9D4D4`, read for 0.13.0).
    pub const IS_PED_GETTING_INTO_A_VEHICLE: u64 = 0x04BF_5B70;
    /// `VEHICLE::IS_VEHICLE_WRECKED(vehicle) -> bool` (`0x3F617F44825B0699`).
    pub const IS_VEHICLE_WRECKED: u64 = 0x04A8_AC90;
    /// `VEHICLE::IS_VEHICLE_WINDOW_INTACT(vehicle, int) -> bool` (`0xC1FA4ED3F186EF59`; handler
    /// read for 0.21.0: the handle, then the window at `+0x10`).
    pub const IS_VEHICLE_WINDOW_INTACT: u64 = 0x04A8_ABD0;
    /// `VEHICLE::_IS_VEHICLE_DOOR_BROKEN(vehicle, int) -> bool` (`0xFD52CBFD168644A9`; read 0.21.0).
    pub const IS_VEHICLE_DOOR_BROKEN: u64 = 0x04A8_9F20;
    /// `VEHICLE::REMOVE_VEHICLE_WINDOW(vehicle, int)` (`0xEA0D220E8BA0EA5D`; read 0.21.0).
    pub const REMOVE_VEHICLE_WINDOW: u64 = 0x04A8_D2D0;
    /// `VEHICLE::SET_VEHICLE_DOOR_BROKEN(vehicle, int, bool delete)` (`0x5E39287F699930DF`; the bool
    /// at `+0x18`, read 0.21.0).
    pub const SET_VEHICLE_DOOR_BROKEN: u64 = 0x04A9_2BC0;
    /// `VEHICLE::SET_VEHICLE_FIXED(vehicle)` (`0x562E51A9867EED7D`).
    pub const SET_VEHICLE_FIXED: u64 = 0x04A9_3300;
    /// `VEHICLE::SET_VEHICLE_CAN_BREAK(vehicle, bool)` (`0x4B9B99EE3A1262A6`).
    pub const SET_VEHICLE_CAN_BREAK: u64 = 0x04A9_22D0;
    /// `VEHICLE::EXPLODE_VEHICLE(vehicle, bool, bool, culprit)` (`0x13A896288A231261`): the handle,
    /// a slot the handler never reads, the bool at `+0x18`, the culprit handle at `+0x20`.
    pub const EXPLODE_VEHICLE: u64 = 0x04A8_1600;
    /// `PED::GET_VEHICLE_PED_IS_ENTERING(ped, bool) -> vehicle handle` (`0x27C85A0306D96E51`).
    pub const GET_VEHICLE_PED_IS_ENTERING: u64 = 0x04BF_4FC0;
    /// `PED::GET_SEAT_PED_IS_TRYING_TO_ENTER(ped) -> script seat` (`-1` driver; `0x29BE432D90B37A53`).
    pub const GET_SEAT_PED_IS_TRYING_TO_ENTER: u64 = 0x04BC_E880;
    /// `(entity, damager, bool, bool) -> bool`.
    pub const HAS_ENTITY_BEEN_DAMAGED_BY_ENTITY: u64 = 0x03C0_D1A0;
    /// `(entity)`: forgets who last damaged it.
    pub const CLEAR_ENTITY_LAST_DAMAGE_ENTITY: u64 = 0x03C0_63A0;
    /// `PED::GET_PED_LAST_DAMAGE_BONE(ped, *u32 out) -> bool` (`0x42615B6328A69F09`, 0.21.0): the
    /// handler passes slot 2 as the out pointer to `0x4BDD7A0`, which writes the lowercase JOAAT
    /// bone-name hash (the default it writes first, `0x6686685C`, is `SKEL_ROOT`).
    pub const GET_PED_LAST_DAMAGE_BONE: u64 = 0x04BD_CFE0;
    /// `(ped, bool)`: every weapon of the ped never runs out (duels, 0.7.0).
    pub const SET_PED_INFINITE_AMMO_ALL: u64 = 0x04A9_0BD0;
    /// `(ped) -> weapon hash` in hand.
    pub const GET_SELECTED_PED_WEAPON: u64 = 0x04A8_5C40;
    /// (Handle, Handle, Bool, Bool) -> Bool (handler read: two 16-byte handles, then two flags
    /// that only set probe options).
    pub const HAS_ENTITY_CLEAR_LOS_TO_ENTITY: u64 = 0x03C0_D2C0;
    /// Game UI sounds (handlers read): `(u32 set hash) -> i32 set id`.
    pub const AUDIO_SOUND_SET_CREATE: u64 = 0x04BF_1A10;
    /// `(u32 set id, u32 sound hash) -> i32 sound id`.
    pub const AUDIO_SOUND_SET_SOUND_CREATE: u64 = 0x04BF_1B10;
    /// `(u32 sound id)`: plays it as a UI sound (not placed in the world).
    pub const AUDIO_SOUND_SET_SOUND_PLAY_FRONTEND: u64 = 0x04BF_1B70;
    /// `_AUDIO_SOUND_SET_CLEANUP(u32 set id)`: frees a set made with `AUDIO_SOUND_SET_CREATE`
    /// (`0xDD9CFCED8AC3AD81`; handler reads one u32 slot, returns nothing; 0.14.0).
    pub const AUDIO_SOUND_SET_CLEANUP: u64 = 0x04BF_19C0;
    /// `(u32 sound id)`: frees a sound made with `AUDIO_SOUND_SET_SOUND_CREATE`.
    pub const AUDIO_SOUND_SET_SOUND_CLEANUP: u64 = 0x04BF_1AC0;
    pub const IS_SCREEN_FADED_OUT: u64 = 0x03CD_4910;
    pub const IS_PLAYER_SWITCH_IN_PROGRESS: u64 = 0x0445_FE00;
    pub const IS_PED_IN_ANY_VEHICLE: u64 = 0x04BF_5E90;
    /// `ENTITY::GET_ENTITY_MODEL(entity) -> hash` (`0x6DEF2C9A2589560C`, 16-byte handle, 0.14.0).
    pub const GET_ENTITY_MODEL: u64 = 0x03C0_A460;
    /// `PED::IS_PED_USING_ANY_SCENARIO(ped) -> bool` (`0x7F07AEBCA854B5CF`, 0.14.0).
    pub const IS_PED_USING_ANY_SCENARIO: u64 = 0x0445_FC30;
    /// `PED::_GET_ROLE_AREA_AMBIENT_TYPE_OF_PED(ped) -> int` (`0x21C0E8FEBFE08354`): model info
    /// `+0x128` -> definition `0x0511B7D0` -> attribute `0x78` (data-driven, `0x02145130`).
    pub const GET_ROLE_AREA_AMBIENT_TYPE_OF_PED: u64 = 0x04BC_E500;
    /// `(ped) -> bool`: aiming out of a vehicle (handler read, 0.11.0).
    pub const IS_PED_DOING_DRIVEBY: u64 = 0x04BD_0110;
    /// `(ped, Vec3)`: seated aim pose toward a point, no shots; the game's vehicle-gun task in its
    /// aim mode (ctor `0x017712D0` mode 1), script command `0xC8` (handler read, 0.11.0).
    pub const TASK_VEHICLE_AIM_AT_COORD: u64 = 0x044C_BF90;
    pub const IS_MODEL_A_PED: u64 = 0x0446_04E0;
    /// `OBJECT::IS_PICKUP_WEAPON_OBJECT_VALID(object) -> bool` (`0xFC9F28BE7220A67E`, 0.15.0):
    /// one 16-byte handle; inner `0x04C1E9C0` takes the object (`0x0133BBD0`) and checks its
    /// `+0x9C` id is a weapon pickup (type 4 in bits 17..21) with a table entry.
    pub const IS_PICKUP_WEAPON_OBJECT_VALID: u64 = 0x04C1_4230;
    /// `ENTITY::IS_ENTITY_ATTACHED_TO_ANY_PED(entity) -> bool` (`0x12D3576537BEEAC2`, one handle).
    pub const IS_ENTITY_ATTACHED_TO_ANY_PED: u64 = 0x03C0_DB60;
    /// `ENTITY::IS_ENTITY_ATTACHED_TO_ANY_VEHICLE(entity) -> bool` (`0xD18C98B6ED2091F2`, one handle).
    pub const IS_ENTITY_ATTACHED_TO_ANY_VEHICLE: u64 = 0x03C0_DBC0;
    /// `OBJECT::PREVENT_COLLECTION_OF_PORTABLE_PICKUP(object, toggle, p2)` (`0x91D6BFDC6D5104A0`).
    pub const PREVENT_COLLECTION_OF_PORTABLE_PICKUP: u64 = 0x04C1_60F0;
    pub const NETWORK_RESURRECT_LOCAL_PLAYER: u64 = 0x04C1_5360;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handles_and_vectors_take_two_slots() {
        let h = ScriptHandle([0x1111, 0x2222]);
        let (s, n) = pack_args(&[Arg::I32(-1), Arg::Handle(h), Arg::Vec3([1.0, 2.0, 3.0]), Arg::Bool(true)]).unwrap();
        assert_eq!(n, 6);
        assert_eq!(s[0], u64::MAX, "i32 -1 is sign-extended like the VM's");
        assert_eq!((s[1], s[2]), (0x1111, 0x2222));
        assert_eq!(s[3], u64::from(1.0f32.to_bits()) | (u64::from(2.0f32.to_bits()) << 32));
        assert_eq!(s[4], u64::from(3.0f32.to_bits()));
        assert_eq!(s[5], 1);
    }

    #[test]
    fn resurrect_layout_matches_the_handler() {
        // NETWORK_RESURRECT_LOCAL_PLAYER reads vec @0, f32 @0x10, i32 @0x18, vec @0x28, bool @0x38.
        let (s, n) = pack_args(&[
            Arg::Vec3([5.0, 6.0, 7.0]),
            Arg::F32(1.5),
            Arg::I32(0),
            Arg::I32(0),
            Arg::Vec3([0.0; 3]),
            Arg::Bool(false),
        ])
        .unwrap();
        assert_eq!(n, 8);
        assert_eq!(s[2], u64::from(1.5f32.to_bits()), "heading at +0x10");
        assert_eq!(s[7], 0, "bool at +0x38");
    }

    #[test]
    fn too_many_slots_is_refused() {
        let many = [Arg::Vec3([0.0; 3]); 9];
        assert!(pack_args(&many).is_none());
    }

    #[test]
    fn vector_result_unpacks() {
        let r = [u64::from(1.0f32.to_bits()) | (u64::from(2.0f32.to_bits()) << 32), u64::from(3.0f32.to_bits())];
        assert_eq!(ret_vec3(r), [1.0, 2.0, 3.0]);
    }
}
