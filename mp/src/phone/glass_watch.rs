// SPDX-License-Identifier: GPL-3.0-or-later
//! What the game's phone screen is drawn into (0.25.0 study, `game_phone_test` only): the game
//! makes a picture for the phone's glass (`_ALLOCATE_RENDER_TARGET`), ties it to the phone model
//! in the hand (`_UPDATE_RENDER_TARGET_ON_ENTITY`) and lets it go (`_DEALLOCATE_RENDER_TARGET`).
//! These three natives are followed (the title's code first, then a note), and each picture made
//! is looked up once (`0x260C980`, its record) to log its size and pointers. Nothing is changed.
//!
//! Showing the Vice Link phone on the glass needs: the picture's id and kind, the model and slot
//! it is tied to, and where its pixels live. This finds them.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use vicelink_game::natives::Arg;

use crate::phone::entry_hook::{self, Entry, Hooked};
use crate::sync::TickCtx;
use crate::sync::coop_scene::call;

const GUARD: &str = "phone-glass-watch";
const ALLOC: Entry = Entry {
    what: "allocate render target",
    rva: 0x03C0_52D0,
    bytes: &[0x56, 0x57, 0x48, 0x83, 0xEC, 0x28, 0x83, 0x79, 0x10, 0x00, 0x48, 0x89, 0xCE],
    moved: 6,
};
const FREE: Entry = Entry {
    what: "free render target",
    rva: 0x03C0_6EF0,
    bytes: &[0x56, 0x57, 0x48, 0x83, 0xEC, 0x28, 0x83, 0x79, 0x10, 0x00, 0x48, 0x89, 0xCE],
    moved: 6,
};
const BIND: Entry = Entry {
    what: "render target on entity",
    rva: 0x03C1_7F90,
    bytes: &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x30, 0x83, 0x79, 0x10, 0x00, 0x48, 0x89, 0xCE],
    moved: 7,
};
/// The texture lookup by id: `(id) -> record + 0x58` or 0.
const LOOKUP: u64 = 0x0260_C980;
const GET_ENTITY_MODEL: u64 = vicelink_game::natives::rva::GET_ENTITY_MODEL;
const MOST_NOTES: usize = 64;

#[derive(Clone, Copy, Debug)]
enum Note {
    Alloc { args: [u64; 4], id: u64 },
    Free { id: u64 },
    Bind { handle: [u64; 2], id: u64, slot: u64, ret: u64 },
}

/// The VM's call context, as `natives::call` builds it.
#[repr(C)]
struct CallCtx {
    args: *const u64,
    ret: *const u64,
    argc: i32,
}

static TRAMPOLINES: [AtomicUsize; 3] = [const { AtomicUsize::new(0) }; 3];
static HOOKED: AtomicBool = AtomicBool::new(false);
static FIRST_CALL: AtomicBool = AtomicBool::new(false);
static NOTES: Mutex<Vec<Note>> = Mutex::new(Vec::new());
static UNDO: Mutex<Option<Hooked>> = Mutex::new(None);
/// The picture tied to the phone in the hand now, or -1.
static BOUND: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);

/// The picture on the phone's glass now (the game's own), if one is tied to a phone.
pub(crate) fn bound() -> Option<i32> {
    Some(BOUND.load(Ordering::Acquire)).filter(|&id| id >= 0)
}

fn keep(n: Note) {
    if let Ok(mut v) = NOTES.try_lock()
        && v.len() < MOST_NOTES
    {
        v.push(n);
    }
}

/// Reads `n` slots of the call's arguments and the first result slot.
fn read(ctx: *const CallCtx, n: usize) -> Option<([u64; 4], u64)> {
    if ctx.is_null() {
        return None;
    }
    // SAFETY: the VM's call context the handler was given; its args and result are ours to read
    // after the handler (argc checked).
    unsafe {
        let c = &*ctx;
        if c.args.is_null() || (c.argc as usize) < n || n > 4 {
            return None;
        }
        let mut a = [0u64; 4];
        for (i, v) in a.iter_mut().enumerate().take(n) {
            *v = *c.args.add(i);
        }
        let r = if c.ret.is_null() { 0 } else { *c.ret };
        Some((a, r))
    }
}

/// The first call through any of the hooks: its marker stays until the title's code came back.
fn first_through(go: impl FnOnce()) {
    let first = !FIRST_CALL.swap(true, Ordering::AcqRel);
    if first {
        crate::crash_guard::begin(GUARD);
    }
    go();
    if first {
        crate::crash_guard::end(GUARD);
    }
}

extern "system" fn on_alloc(ctx: *const CallCtx) {
    // SAFETY: set before the entry was patched; does what the title's entry did.
    let go: extern "system" fn(*const CallCtx) = unsafe { std::mem::transmute(TRAMPOLINES[0].load(Ordering::Acquire)) };
    first_through(|| go(ctx));
    if let Some((args, id)) = read(ctx, 4) {
        keep(Note::Alloc { args, id });
    }
}

extern "system" fn on_free(ctx: *const CallCtx) {
    let id = read(ctx, 1).map(|(a, _)| a[0]);
    // SAFETY: as in `on_alloc`.
    let go: extern "system" fn(*const CallCtx) = unsafe { std::mem::transmute(TRAMPOLINES[1].load(Ordering::Acquire)) };
    first_through(|| go(ctx));
    if let Some(id) = id {
        let _ = BOUND.compare_exchange(id as i32, -1, Ordering::AcqRel, Ordering::Acquire);
        keep(Note::Free { id });
    }
}

extern "system" fn on_bind(ctx: *const CallCtx) {
    // SAFETY: as in `on_alloc`.
    let go: extern "system" fn(*const CallCtx) = unsafe { std::mem::transmute(TRAMPOLINES[2].load(Ordering::Acquire)) };
    first_through(|| go(ctx));
    if let Some((a, ret)) = read(ctx, 4) {
        // (entity, 0, picture id): the id is the last slot.
        if ret as i32 != 0 && (a[3] as i32) >= 0 {
            BOUND.store(a[3] as i32, Ordering::Release);
        }
        keep(Note::Bind { handle: [a[0], a[1]], id: a[2], slot: a[3], ret });
    }
}

#[derive(Default)]
pub(crate) struct GlassWatch {
    tried: bool,
}

impl GlassWatch {
    /// Game thread, every frame: hooks once (with `game_phone_test`), then logs what was seen.
    pub(crate) fn tick(&mut self, ctx: &TickCtx<'_>, out: &mut Vec<String>) {
        if ctx.game.is_none() || !crate::phone::apps::GAME_PHONE_TEST.load(Ordering::Relaxed) {
            return;
        }
        if !self.tried {
            self.tried = true;
            out.push(self.hook(ctx.title_base as usize));
        }
        if !HOOKED.load(Ordering::Acquire) {
            return;
        }
        let notes = NOTES.try_lock().map(|mut v| std::mem::take(&mut *v)).unwrap_or_default();
        for n in notes {
            match n {
                Note::Alloc { args, id } => {
                    out.push(format!(
                        "[phone-glass] picture made: id {} ({}x{}, kind {:#x}, flag {})",
                        id as i64, args[0] as i32, args[1] as i32, args[2] as u32, args[3] & 1
                    ));
                    let _ = crate::crash_guard::run(GUARD, || out.push(describe(ctx, id as i32)));
                }
                Note::Free { id } => out.push(format!("[phone-glass] picture let go: id {}", id as i32)),
                Note::Bind { handle, id, slot, ret } => {
                    let h = vicelink_game::entity::ScriptHandle(handle);
                    let model = if h.is_valid() { call(ctx, "native.get_entity_model", GET_ENTITY_MODEL, &[Arg::Handle(h)]).map_or(0, vicelink_game::natives::ret_u32) } else { 0 };
                    out.push(format!(
                        "[phone-glass] picture tied to a model: id {} slot {} entity {:#x}:{:#x} model {model:#010x} (returned {})",
                        id as i32, slot as i32, handle[0], handle[1], ret as i32
                    ));
                }
            }
        }
    }

    fn hook(&self, base: usize) -> String {
        if base == 0 {
            return "[phone-glass] no game base: not followed".into();
        }
        if !crate::crash_guard::begin(GUARD) {
            return "[phone-glass] turned off after a crash: not followed".into();
        }
        let r = entry_hook::prepare(base, &[(&ALLOC, on_alloc as *const () as usize), (&FREE, on_free as *const () as usize), (&BIND, on_bind as *const () as usize)]).and_then(|ready| {
            for (i, t) in ready.trampolines.iter().enumerate() {
                TRAMPOLINES[i].store(*t, Ordering::Release);
            }
            entry_hook::commit(ready)
        });
        crate::crash_guard::end(GUARD);
        match r {
            Ok(h) => {
                *UNDO.lock().unwrap_or_else(|e| e.into_inner()) = Some(h);
                HOOKED.store(true, Ordering::Release);
                "[phone-glass] following the phone screen's picture (made, tied to a model, let go)".into()
            }
            Err(e) => format!("[phone-glass] not followed: {e}"),
        }
    }
}

/// The picture's record: its size and the pointers where its pixels may live.
fn describe(ctx: &TickCtx<'_>, id: i32) -> String {
    if id < 0 {
        return "[phone-glass]   no record (id below 0)".into();
    }
    // SAFETY: the title's lookup (bytes logged and compared by the study): `(u32 id) -> ptr`.
    let f: extern "system" fn(u32) -> usize = unsafe { std::mem::transmute(ctx.title_base as usize + LOOKUP as usize) };
    let rec = f(id as u32);
    if rec == 0 {
        return format!("[phone-glass]   id {id}: no record");
    }
    let mut b = [0u8; 0x60];
    if !crate::phone::pool::copy(rec, &mut b) {
        return format!("[phone-glass]   id {id}: record {rec:#x} not readable");
    }
    let q = |o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap_or_default());
    let w = |o: usize| u16::from_le_bytes([b[o], b[o + 1]]);
    format!(
        "[phone-glass]   id {id}: record {rec:#x}; +0x18 {:#x} +0x20 {:#x} +0x28 {:#x}; size {}x{} mips {} format {:#x}; bytes {}",
        q(0x18),
        q(0x20),
        q(0x28),
        w(0x38),
        w(0x3A),
        w(0x3C),
        b[0x3F],
        b.iter().map(|x| format!("{x:02X}")).collect::<Vec<_>>().join(" ")
    )
}

/// Before the mod unloads: the entries back.
pub fn unhook() {
    BOUND.store(-1, Ordering::Release);
    if !HOOKED.swap(false, Ordering::AcqRel) {
        return;
    }
    if let Some(h) = UNDO.lock().unwrap_or_else(|e| e.into_inner()).take() {
        entry_hook::restore(&h);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_entries_can_move() {
        for e in [&ALLOC, &FREE, &BIND] {
            assert!(entry_hook::movable(e.bytes, e.moved), "{}", e.what);
        }
    }
}
