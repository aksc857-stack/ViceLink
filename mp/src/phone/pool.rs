// SPDX-License-Identifier: GPL-3.0-or-later
//! The few helpers the phone code from SixM (`mods/sixm/src/pool.rs`, GPL-3.0-or-later) uses:
//! where the game is mapped, guarded copies and readability checks, and code patches with every
//! other thread held still. Vice Link knows the game's base already (`set_title`).

use std::sync::OnceLock;

static BASE: OnceLock<usize> = OnceLock::new();

/// The game's base (the build is checked by each user's own byte comparisons).
pub fn set_title(base: u64) {
    if base != 0 {
        let _ = BASE.set(base as usize);
    }
}

pub(crate) fn title() -> Option<usize> {
    BASE.get().copied()
}

/// The log, as SixM's `Mod` gives it.
pub struct Mod;

impl Mod {
    pub fn log(&self, line: &str) {
        if let Some(l) = crate::diag::log() {
            l.info(format!("[phone] {line}"));
        }
    }
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn ReadProcessMemory(process: isize, at: *const u8, to: *mut u8, size: usize, got: *mut usize) -> i32;
    fn VirtualProtect(at: *const u8, len: usize, protect: u32, old: *mut u32) -> i32;
    fn FlushInstructionCache(process: isize, at: *const u8, len: usize) -> i32;
    fn CreateToolhelp32Snapshot(flags: u32, process: u32) -> isize;
    fn Thread32First(snap: isize, e: *mut [u32; 7]) -> i32;
    fn Thread32Next(snap: isize, e: *mut [u32; 7]) -> i32;
    fn OpenThread(access: u32, inherit: i32, id: u32) -> isize;
    fn SuspendThread(t: isize) -> u32;
    fn ResumeThread(t: isize) -> u32;
    fn CloseHandle(h: isize) -> i32;
    fn GetCurrentThreadId() -> u32;
    fn GetCurrentProcessId() -> u32;
}

/// Copies `to.len()` bytes from `at`, if all can be read (a bad address fails the call).
pub(crate) fn copy(at: usize, to: &mut [u8]) -> bool {
    let mut got = 0;
    // SAFETY: into our own buffer; from ourselves (-1), where a bad address fails the call.
    at > 0x1_0000 && unsafe { ReadProcessMemory(-1, at as *const u8, to.as_mut_ptr(), to.len(), &mut got) } != 0 && got == to.len()
}

/// Every page of `at..at + n` can be read.
pub fn readable(at: usize, n: usize) -> bool {
    let Some(last) = at.checked_add(n.saturating_sub(1)).filter(|&l| l < 0x7FFF_FFFF_0000) else { return false };
    let byte = |at| copy(at, &mut [0]);
    byte(at) && (at / 4096 + 1..=last / 4096).all(|page| byte(page * 4096))
}

/// Writes the title's code at `at` with every other thread stopped.
pub(crate) fn patch(at: usize, code: &[u8]) {
    patch_many(&[(at, code)]);
}

/// Writes several places of the title's code with every other thread stopped once for all.
pub(crate) fn patch_many(edits: &[(usize, &[u8])]) {
    let mut held = Vec::with_capacity(512);
    // SAFETY: every thread suspended here is resumed below; nothing between allocates or locks.
    // `at` is code of the title's the caller compared.
    unsafe {
        let snap = CreateToolhelp32Snapshot(4, 0);
        let mut e = [0u32; 7];
        e[0] = size_of_val(&e) as u32;
        let mut more = Thread32First(snap, &mut e);
        while more != 0 && held.len() < 512 {
            // THREADENTRY32: the thread's id at +8, its process's at +12.
            if e[3] == GetCurrentProcessId() && e[2] != GetCurrentThreadId() {
                let t = OpenThread(2, 0, e[2]);
                if t != 0 {
                    SuspendThread(t);
                    held.push(t);
                }
            }
            more = Thread32Next(snap, &mut e);
        }
        CloseHandle(snap);
        for &(at, code) in edits {
            let mut old = 0;
            if VirtualProtect(at as *const u8, code.len(), 0x40, &mut old) != 0 {
                std::ptr::copy_nonoverlapping(code.as_ptr(), at as *mut u8, code.len());
                VirtualProtect(at as *const u8, code.len(), old, &mut old);
                FlushInstructionCache(-1, at as *const u8, code.len());
            }
        }
        for t in held {
            ResumeThread(t);
            CloseHandle(t);
        }
    }
}
