// SPDX-License-Identifier: GPL-3.0-or-later
//! Is a person or car the game is removing still safe to read? (0.20.0)
//!
//! The game keeps an entity live in its pool slot for a while after it started taking it apart
//! (docs/research/traffic/NOTES.md 2.5 and 2.7). Two host crashes on 2026-12-14 (VODKA stacks,
//! symbolized against the player's own PDB) were exactly that:
//! - `read_ped_core` -> `IS_PED_GETTING_INTO_A_VEHICLE` on a person whose task component was
//!   already gone (game 0x02146676 read [0 + 0x650]);
//! - `read_vehicle` -> `GET_ENTITY_SPEED_VECTOR` on a handle whose car was already freed
//!   (game 0x007BA64D, vtable read of a freed object).
//!
//! All lookups below are pure reads in the exe (id -> component slot, 0 when there is none).

use crate::mem::veh_read;
use crate::ped::rvas::resolve_rva;
use crate::rva::RvaTable;

/// `ped_delete_record(id)`: the person's delete record (component 0x12), 0 = torn down.
pub const RVA_PED_DELETE_RECORD: u64 = 0x04E5_9150;
/// `veh_delete_record(id)`: the car's delete record (component 0xD), 0 = none.
pub const RVA_VEH_DELETE_RECORD: u64 = 0x04DB_6340;
/// The person's task component (0x46); the natives that crashed read `+0x650` of it.
pub const RVA_PED_TASK_COMP: u64 = 0x04DA_10F0;

const KIND_MASK: u32 = 0x3E_0000;
const KIND_CAR: u32 = 0x4_0000;
const KIND_PED: u32 = 0x6_0000;

/// Why an entity is not safe to read now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotSettled {
    /// No delete record: already torn down, or never had one.
    NoRecord,
    /// Queued for removal (`destroy_entity` or the game's own population code).
    Queued,
    /// The removal is running.
    Removing,
    /// A person without its task component (half taken apart).
    NoTasks,
}

/// `Ok(())` when entity `id` can be read and passed to natives. `strict = false` lets an entity
/// with no delete record through (used for the local player's own car, which is unproven to
/// always have one); a record that says "being removed" still refuses. Unknown kinds and id 0
/// (could not read it) pass: nothing to check.
pub fn check(base: u64, rvas: &RvaTable, id: u32, strict: bool) -> Result<(), NotSettled> {
    if base == 0 || id == 0 {
        return Ok(());
    }
    let call = |rva_key: &str, fallback: u64| -> u64 {
        let rva = resolve_rva(rvas, rva_key, fallback);
        if rva == 0 {
            return 1; // no address: keep the old behaviour rather than refuse everything
        }
        // SAFETY: id -> component address lookups, pure reads (see the module docs).
        let f: extern "system" fn(u32) -> u64 = unsafe { core::mem::transmute((base + rva) as usize) };
        f(id)
    };
    match id & KIND_MASK {
        KIND_PED => {
            let rec = call("ped_delete_record", RVA_PED_DELETE_RECORD);
            if rec == 0 {
                return if strict { Err(NotSettled::NoRecord) } else { Ok(()) };
            }
            if rec > 1 {
                if veh_read::<u8>((rec + 0x10) as usize).is_some_and(|f| f & 0x6 != 0) {
                    return Err(NotSettled::Removing);
                }
                if veh_read::<u32>((rec + 0x14) as usize).is_some_and(|f| f & 1 != 0) {
                    return Err(NotSettled::Queued);
                }
            }
            if call("ped_task_comp", RVA_PED_TASK_COMP) == 0 {
                return Err(NotSettled::NoTasks);
            }
            Ok(())
        }
        KIND_CAR => {
            let rec = call("veh_delete_record", RVA_VEH_DELETE_RECORD);
            if rec == 0 {
                return if strict { Err(NotSettled::NoRecord) } else { Ok(()) };
            }
            if rec > 1 {
                if veh_read::<u32>((rec + 0x6A4) as usize).is_some_and(|f| f & 1 != 0) {
                    return Err(NotSettled::Queued);
                }
                if veh_read::<u32>((rec + 0x6A0) as usize).is_some_and(|f| f & 0xA != 0) {
                    return Err(NotSettled::Removing);
                }
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn no_game_means_no_check() {
        let rvas = crate::rva::RvaTable::default();
        assert_eq!(super::check(0, &rvas, 0x6_0005, true), Ok(()));
        assert_eq!(super::check(0x1000, &rvas, 0, true), Ok(()));
    }
}
