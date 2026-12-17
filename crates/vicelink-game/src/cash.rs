// SPDX-License-Identifier: GPL-3.0-or-later
//! The story wallet and bank (0.25.0): read and set the money the game itself shows.
//!
//! For this image (game_scarlett_master 1.0.2.1):
//! - 1.0.2.1 has no `MONEY::` natives. Money is the inventory item `CURRENCY_CASH` (`0x7C407083`)
//!   with an `i64` quantity at `+0x18`, in stacks per bucket ("pathset"): wallet `0x96F2DE61`,
//!   bank `0x545AA73A` (tiered stacks, filled from the last).
//! - The stacks are found through the local player's inventory, the bucket's item definition and
//!   the inventory's for-each, with a callback that collects every `CURRENCY_CASH` stack; their
//!   quantities are written. An empty wallet has no stack: the game's own credit transaction
//!   makes one.
//! - The HUD (money display, map, wheel) shows the HUD script's own copy of the totals: two `i32`
//!   fields of one script object (class type `0x8DEBFB98`), bank right after wallet. After a
//!   change that object is found in script memory by the old totals, written, and the UI is told
//!   of each changed field, as the script does; then the game's own "wallet updated" broadcast.
//! - The UI's field notify reads the calling script's context: call [`refresh_display`] with
//!   `notify_ui` only on the script thread (inside a script native). From the game thread it
//!   reads through a null pointer and closes the game (0.25.0: crash on the first connect); there
//!   only the plain writes are made (`notify_ui = false`).
//!
//! Every function used is compared with the bytes 1.0.2.1 has there before the first use; on
//! another build nothing is called ([`resolve`] says why).

use std::ffi::c_void;
use std::sync::OnceLock;

use crate::entity::GameThread;
use crate::mem::veh_read;

pub const CURRENCY_CASH: u32 = 0x7C40_7083;
pub const WALLET: u32 = 0x96F2_DE61;
pub const BANK: u32 = 0x545A_A73A;
/// The game's own top (the HUD keeps `i32` copies).
pub const MAX_BALANCE: i64 = 999_999_999;

const LOCAL_INVENTORY: usize = 0x02ED_E700;
const ITEM_DEFINITION: usize = 0x0333_8D40;
const FOR_EACH: usize = 0x02EB_7360;
const QUANTITY_SUM: usize = 0x00B1_EF00;
const SCRIPT_MEMORY_CHECK: usize = 0x03E8_9870;
const SCRIPT_MEMORY_SIZE: usize = 0x0100_0000;
const CALLBACK_COPY: usize = 0x008D_04C0;
const CALLBACK_DESTROY: usize = 0x0000_4380;
const ITEM_LOOKUP: usize = 0x02EB_6CA0;
const INVENTORY_READY: usize = 0x0012_9270;
const PAY_CREDIT: usize = 0x011F_C930;
const NO_TRANSACTION_ID: usize = 0x0AB3_CD80;
const BANK_TOTAL: usize = 0x00B7_C910;
const STASH_TOTAL: usize = 0x00B7_C990;
const CASH_TOTAL: usize = 0x00B7_C9E0;
const ALL_TOTAL: usize = 0x00B7_CA30;
const HUD_WALLET_UPDATED: usize = 0x00B7_CA60;
/// The scripts' UI lock and the field notify (the same pair `crate::phone` uses).
const UI_LOCK: usize = 0x0AAD_44E0;
const LOCK: usize = 0x0000_4B40;
const UNLOCK: usize = 0x04D9_DAB0;
const NOTIFY_FIELD: usize = 0x0151_7F10;

const INVENTORY_ID_OFFSET: usize = 0x0C;
const INVENTORY_STORAGE_OFFSET: usize = 0x10;
const INVENTORY_QUERY_OFFSET: usize = 0x198;
const PAY_CREDIT_REASON: u32 = 0xBC94_03C8;
const MAX_STACKS: usize = 8;
const MONEY_CLASS_TYPE: u32 = 0x8DEB_FB98;
const CLASS_TYPE_OFFSET: usize = 0x18;

const CHECKS: &[(usize, &[u8])] = &[
    (LOCAL_INVENTORY, &[0x48, 0x8B, 0x05, 0x31, 0x87, 0xC7, 0x07, 0x48]),
    (ITEM_DEFINITION, &[0x56, 0x48, 0x8B, 0x05, 0x58, 0xE8, 0x87, 0x07]),
    (FOR_EACH, &[0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x81, 0xEC]),
    (QUANTITY_SUM, &[0x56, 0x57, 0x53, 0x48, 0x81, 0xEC, 0xA0]),
    (SCRIPT_MEMORY_CHECK, &[0x48, 0x2B, 0x0D]),
    (CALLBACK_COPY, &[0x48, 0x85, 0xC9, 0x74, 0x08, 0xC5, 0xF8, 0x10]),
    (CALLBACK_DESTROY, &[0xC3, 0xCC, 0xCC, 0xCC]),
    (ITEM_LOOKUP, &[0x56, 0x57, 0x66, 0x85, 0xD2, 0x74, 0x6D, 0x0F]),
    (INVENTORY_READY, &[0x48, 0x89, 0xD0, 0x48, 0x85, 0xD2, 0x74, 0x0A]),
    (PAY_CREDIT, &[0x4D, 0x85, 0xC9, 0x0F, 0x8F, 0xA7, 0x7E, 0xCC]),
    (BANK_TOTAL, &[0x48, 0x83, 0xEC, 0x28, 0x48, 0x8B, 0x05, 0x1D]),
    (STASH_TOTAL, &[0x48, 0x83, 0xEC, 0x28, 0x48, 0x8B, 0x05, 0x9D]),
    (CASH_TOTAL, &[0x48, 0x83, 0xEC, 0x28, 0x48, 0x8B, 0x05, 0x4D]),
    (ALL_TOTAL, &[0x48, 0x83, 0xEC, 0x28, 0x48, 0x8B, 0x05, 0xFD]),
    (HUD_WALLET_UPDATED, &[0x48, 0x83, 0xEC, 0x48, 0x48, 0x8D, 0x44, 0x24]),
    (NOTIFY_FIELD, &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x30, 0x48, 0x89, 0xCE, 0xE8]),
];

fn bytes_match(base: usize, rva: usize, want: &[u8]) -> bool {
    want.iter().enumerate().all(|(i, &b)| veh_read::<u8>(base + rva + i).is_some_and(|x| x == b))
}

/// The game's functions once they checked out: `Err` says why money stays as it is.
static RESOLVED: OnceLock<Result<usize, &'static str>> = OnceLock::new();

/// Compares every function with 1.0.2.1 (once). `Ok(image base)`.
pub fn resolve(base: u64) -> Result<usize, &'static str> {
    *RESOLVED.get_or_init(|| {
        let base = base as usize;
        if base == 0 {
            return Err("no game image");
        }
        if CHECKS.iter().all(|&(rva, b)| bytes_match(base, rva, b)) {
            Ok(base)
        } else {
            Err("the game's inventory code differs from 1.0.2.1")
        }
    })
}

#[repr(C)]
struct Item {
    _pad: [u8; 0x18],
    quantity: i64,
}

struct Collector {
    lookup: extern "system" fn(*const c_void, u16, u32, u32) -> *mut c_void,
    items: [*mut Item; MAX_STACKS],
    count: usize,
}

/// The game's `rage::function` closure as its for-each takes it (0x70 bytes: payload, then
/// invoke `+0x50`, copy `+0x58`, destroy `+0x60`).
#[repr(C, align(16))]
struct Closure {
    collector: *mut Collector,
    _pad: [u8; 0x48],
    invoke: usize,
    copy: usize,
    destroy: usize,
    _tail: u64,
}
const _: () = assert!(std::mem::size_of::<Closure>() == 0x70 && std::mem::offset_of!(Closure, invoke) == 0x50);

/// For-each callback: every `CURRENCY_CASH` stack of an element, once.
extern "system" fn collect(payload: *mut c_void, element: *const c_void, variant: u32) -> u32 {
    if payload.is_null() || element.is_null() {
        return 1;
    }
    // SAFETY: the payload is our closure's first field (a pointer to our collector), and the
    // element is the game's (item list at +0x08, count at +0x10). 
    unsafe {
        let c = *(payload as *const *mut Collector);
        let Some(c) = c.as_mut() else { return 1 };
        let list = *((element as *const u8).add(0x08) as *const *const c_void);
        let count = *((element as *const u8).add(0x10) as *const u16);
        let found = (c.lookup)(list, count, CURRENCY_CASH, variant) as *mut Item;
        if !found.is_null() && c.count < MAX_STACKS && !c.items[..c.count].contains(&found) {
            c.items[c.count] = found;
            c.count += 1;
        }
    }
    1
}

/// The local player's inventory, `None` when there is none or it is not ready.
fn local_inventory(base: usize) -> Option<usize> {
    // SAFETY: compared functions of this build: `() -> inventory*`, `(id, storage) -> bool`.
    let inv = unsafe { std::mem::transmute::<usize, extern "system" fn() -> usize>(base + LOCAL_INVENTORY)() };
    if inv < 0x10000 {
        return None;
    }
    let id = veh_read::<u32>(inv + INVENTORY_ID_OFFSET)?;
    let storage = veh_read::<u64>(inv + INVENTORY_STORAGE_OFFSET)?;
    let ready = unsafe { std::mem::transmute::<usize, extern "system" fn(u32, u64) -> u32>(base + INVENTORY_READY)(id, storage) };
    (ready != 0).then_some(inv)
}

/// The local inventory's id (to tell the story characters apart), when there is one.
pub fn inventory_id(_gt: &GameThread, base: u64) -> Option<u32> {
    let base = resolve(base).ok()?;
    veh_read::<u32>(local_inventory(base)? + INVENTORY_ID_OFFSET)
}

/// `(wallet, bank)` as the game counts them; `None` without an inventory.
pub fn totals(_gt: &GameThread, base: u64) -> Option<(i64, i64)> {
    totals_at(resolve(base).ok()?)
}

fn totals_at(base: usize) -> Option<(i64, i64)> {
    let inv = local_inventory(base)?;
    // SAFETY: compared: `(inventory, item, pathset) -> summed quantity`.
    let sum = unsafe { std::mem::transmute::<usize, extern "system" fn(usize, u32, u32) -> i64>(base + QUANTITY_SUM) };
    Some((sum(inv, CURRENCY_CASH, WALLET).clamp(0, MAX_BALANCE), sum(inv, CURRENCY_CASH, BANK).clamp(0, MAX_BALANCE)))
}

fn stacks(base: usize, inv: usize, pathset: u32) -> Vec<*mut Item> {
    // SAFETY: compared: `(pathset) -> definition*`, `(inventory, definition, closure*)`.
    let def = unsafe { std::mem::transmute::<usize, extern "system" fn(u32) -> usize>(base + ITEM_DEFINITION)(pathset) };
    if def < 0x10000 {
        return Vec::new();
    }
    let mut c = Collector {
        lookup: unsafe { std::mem::transmute::<usize, extern "system" fn(*const c_void, u16, u32, u32) -> *mut c_void>(base + ITEM_LOOKUP) },
        items: [std::ptr::null_mut(); MAX_STACKS],
        count: 0,
    };
    let mut closure = Closure { collector: &mut c, _pad: [0; 0x48], invoke: collect as extern "system" fn(*mut c_void, *const c_void, u32) -> u32 as usize, copy: base + CALLBACK_COPY, destroy: base + CALLBACK_DESTROY, _tail: 0 };
    let for_each = unsafe { std::mem::transmute::<usize, extern "system" fn(usize, usize, *mut Closure)>(base + FOR_EACH) };
    for_each(inv, def, &mut closure);
    c.items[..c.count].to_vec()
}

/// What [`set`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SetResult {
    /// The bucket now holds this much.
    Done(i64),
    /// No inventory (loading, between bodies): try again later.
    NotReady,
    /// The bucket has no stack and the game did not make one.
    NoStack,
    /// Not this game build.
    Unavailable,
}

/// Sets `pathset` (wallet or bank) to `target`. Adds into the first stack (the bank: the last,
/// its highest tier), takes from the last stacks first.
pub fn set(gt: &GameThread, base: u64, pathset: u32, target: i64) -> SetResult {
    let Ok(b) = resolve(base) else { return SetResult::Unavailable };
    let Some(inv) = local_inventory(b) else { return SetResult::NotReady };
    let target = target.clamp(0, MAX_BALANCE);
    let mut items = stacks(b, inv, pathset);
    if items.is_empty() {
        if pathset != WALLET || target == 0 {
            return if target == 0 { SetResult::Done(0) } else { SetResult::NoStack };
        }
        // An empty wallet has no stack: the game's own credit makes one.
        let Some(query) = veh_read::<u64>(inv + INVENTORY_QUERY_OFFSET).filter(|&q| q >= 0x10000) else { return SetResult::NoStack };
        let none = veh_read::<u32>(b + NO_TRANSACTION_ID).unwrap_or(u32::MAX);
        let mut tx = none;
        let flags = 0u8;
        // SAFETY: compared: `(query, &tx, item, amount, reason, &flags)`.
        let pay = unsafe { std::mem::transmute::<usize, extern "system" fn(u64, *mut u32, u32, i64, u32, *const u8)>(b + PAY_CREDIT) };
        pay(query, &mut tx, CURRENCY_CASH, target, PAY_CREDIT_REASON, &flags);
        return if tx != none { SetResult::Done(target) } else { SetResult::NoStack };
    }
    // SAFETY: the stacks the game's own lookup returned, read and written in place.
    unsafe {
        let mut q: Vec<i64> = items.iter().map(|&i| (*i).quantity.clamp(0, MAX_BALANCE)).collect();
        let total: i64 = q.iter().sum::<i64>().min(MAX_BALANCE);
        let delta = target - total;
        if delta > 0 {
            let dst = if pathset == BANK { items.len() - 1 } else { 0 };
            q[dst] = (q[dst] + delta).min(MAX_BALANCE);
            (*items[dst]).quantity = q[dst];
        } else if delta < 0 {
            let mut left = -delta;
            for i in (0..items.len()).rev() {
                let take = q[i].min(left);
                q[i] -= take;
                (*items[i]).quantity = q[i];
                left -= take;
                if left == 0 {
                    break;
                }
            }
        }
        let _ = gt;
        SetResult::Done(items.iter().map(|&i| (*i).quantity.clamp(0, MAX_BALANCE)).sum::<i64>().min(MAX_BALANCE))
    }
}

/// Puts the new totals on the HUD after [`set`]: the HUD script's copy (found by the totals it
/// held before); with `notify_ui` (script thread only, see the module notes) each changed field
/// is told to the UI, then the game's own "wallet updated". Returns what was done, for the log.
pub fn refresh_display(base: u64, before: (i64, i64), field: &mut usize, notify_ui: bool) -> &'static str {
    let Ok(b) = resolve(base) else { return "not this game build" };
    let Some(after) = totals_at(b) else { return "no inventory" };
    let mut what = "the HUD already showed it";
    if after != before {
        let ok = (*field != 0 && holds(*field, before)) || {
            *field = find_money_field(b, before).unwrap_or(0);
            *field != 0
        };
        what = if !ok {
            "the HUD's money object was not found (it shows the old amount until the game books money)"
        } else {
            let (w, k) = (after.0.min(i64::from(i32::MAX)) as i32, after.1.min(i64::from(i32::MAX)) as i32);
            // SAFETY: `field` (the bank) and the wallet before it are the money object's fields,
            // checked again just above; plain `i32` writes, as the script makes them.
            unsafe {
                *((*field - 4) as *mut i32) = w;
                *(*field as *mut i32) = k;
            }
            if !notify_ui {
                return "the HUD's copy was written (shown the next time the game draws money)";
            }
            let told = (after.0 == before.0 || notify(b, *field - 4)) && (after.1 == before.1 || notify(b, *field));
            if told { "the HUD shows it" } else { "the HUD's copy was written but the UI was not told" }
        };
    }
    if !notify_ui {
        return what;
    }
    // SAFETY: compared: `() -> i64` totals and `(total, cash, stash, bank)`.
    unsafe {
        let get = |rva: usize| std::mem::transmute::<usize, extern "system" fn() -> i64>(b + rva)();
        let (cash, bank, stash, all) = (get(CASH_TOTAL), get(BANK_TOTAL), get(STASH_TOTAL), get(ALL_TOTAL));
        std::mem::transmute::<usize, extern "system" fn(i64, i64, i64, i64)>(b + HUD_WALLET_UPDATED)(all, cash, stash, bank);
    }
    what
}

/// The bank field at `field` (wallet right before it) still holds `totals` in a money object.
fn holds(field: usize, totals: (i64, i64)) -> bool {
    veh_read::<i32>(field - 4).is_some_and(|w| i64::from(w) == totals.0)
        && veh_read::<i32>(field).is_some_and(|k| i64::from(k) == totals.1)
        && is_money_object(field - 4)
}

fn is_money_object(wallet: usize) -> bool {
    veh_read::<usize>(wallet - 8)
        .filter(|&k| k >= 0x10000)
        .and_then(|k| veh_read::<u32>(k + CLASS_TYPE_OFFSET))
        .is_some_and(|t| t == MONEY_CLASS_TYPE)
}

/// Walks the script memory (16 MiB, committed readable pages only) for the money object.
fn find_money_field(base: usize, totals: (i64, i64)) -> Option<usize> {
    let (w, k) = (i32::try_from(totals.0).ok()?, i32::try_from(totals.1).ok()?);
    let disp = veh_read::<i32>(base + SCRIPT_MEMORY_CHECK + 3)?;
    let start = veh_read::<usize>((base + SCRIPT_MEMORY_CHECK + 7).wrapping_add_signed(disp as isize)).filter(|&s| s != 0)?;
    let stop = start + SCRIPT_MEMORY_SIZE;
    let mut at = start;
    while at < stop {
        let (readable, end) = region(at)?;
        let end = end.min(stop);
        if end <= at {
            return None;
        }
        if readable {
            // SAFETY: a committed, readable, non-guard region, read in place as `i32`s.
            let cells = unsafe { std::slice::from_raw_parts(at as *const i32, (end - at) / 4) };
            // The wallet is 8-aligned, after the object's 8-byte class pointer.
            let mut i = 2;
            while i + 1 < cells.len() {
                if cells[i] == w && cells[i + 1] == k && is_money_object(at + i * 4) {
                    return Some(at + (i + 1) * 4);
                }
                i += 2;
            }
        }
        at = end;
    }
    None
}

#[cfg(windows)]
fn region(at: usize) -> Option<(bool, usize)> {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, PAGE_GUARD, PAGE_READONLY, PAGE_READWRITE, VirtualQuery};
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a query of our own process's address space.
    if unsafe { VirtualQuery(at as *const c_void, &mut info, std::mem::size_of::<MEMORY_BASIC_INFORMATION>()) } == 0 {
        return None;
    }
    let end = info.BaseAddress as usize + info.RegionSize;
    let ok = info.State == MEM_COMMIT && info.Protect & (PAGE_READONLY | PAGE_READWRITE | PAGE_EXECUTE_READ | PAGE_EXECUTE_READWRITE) != 0 && info.Protect & PAGE_GUARD == 0;
    Some((ok, end))
}

#[cfg(not(windows))]
fn region(_at: usize) -> Option<(bool, usize)> {
    None
}

/// Tells the UI one field changed, with the scripts' UI lock held.
fn notify(base: usize, field: usize) -> bool {
    // SAFETY: the lock pair is the title's (checked on this build); notify compared above.
    unsafe {
        let lock = std::mem::transmute::<usize, extern "system" fn(usize)>(base + LOCK);
        let unlock = std::mem::transmute::<usize, extern "system" fn(usize)>(base + UNLOCK);
        let f = std::mem::transmute::<usize, extern "system" fn(usize)>(base + NOTIFY_FIELD);
        lock(base + UI_LOCK);
        f(field);
        unlock(base + UI_LOCK);
    }
    true
}
