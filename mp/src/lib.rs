// SPDX-License-Identifier: GPL-3.0-or-later
//! `ViceLink.dll` — Vice Link (multiplayer mod) DLL loaded from
//! `<LarpRoot>\mods\ViceLink.dll` via LarpCity's `mods\` loader.
//!
//! Gate 1 skeleton:
//! - Loader-lock-safe `DllMain`: stores `HMODULE`, calls `DisableThreadLibraryCalls`, and spawns
//!   ONE init thread.
//! - Resolves `<dll dir>\ViceLink\` (`mp.ini`, `ViceLink.log`, `profile.log`), loads
//!   `rvas.json` via `vicelink-game`, attaches to `vicelink-hookhub`, starts standalone
//!   Present host when `bin\dxgi.dll` is absent, renders plain HUD + F11 / `RB + D-pad Right`
//!   MP menu shell via `vicelink-mp-ui`, reads local player position at 1 Hz under
//!   `FrameBudget`, and writes 5 s `profile.log` p50/p95/p99/max summaries when enabled.

#![allow(non_snake_case)]
#![cfg(all(windows, target_arch = "x86_64"))]

pub mod characters;
pub mod account;
pub mod chat;
pub mod config;
pub mod coop;
pub mod crash_log;
pub mod diag;
pub mod driver;
pub mod friends;
pub mod history;
pub mod game_icons;
pub mod game_bridge;
pub mod host;
pub mod input;
pub mod logger;
pub mod master;
pub mod menu;
pub mod net;
pub mod news;
pub mod paths;
pub mod profile;
pub mod online_profile;
pub mod pose;
pub mod profiler;
pub mod report;
pub mod runtime;
pub mod safety;
pub mod server_logos;
pub mod session;
pub mod staff;
pub mod sync;
pub mod toasts;
pub mod voice;
pub mod duel;
pub mod race;
pub mod tdm;
pub mod economy;
pub mod wallet;
pub mod crash_guard;
pub mod script_thread;
pub mod money_probe;
pub mod phone;
pub mod calls;
pub mod player_ids;
pub mod avatars;
pub mod sound;
pub mod stats;
pub mod story_saves;
pub mod weapons;
pub mod free_tools;
pub mod content;
pub mod gate;
pub mod resources;
pub mod cars_table;

#[cfg(test)]
mod e2e_tests;

use core::ffi::c_void;
use std::sync::atomic::Ordering;

use windows_sys::Win32::Foundation::CloseHandle;
use windows_sys::Win32::System::LibraryLoader::DisableThreadLibraryCalls;
use windows_sys::Win32::System::Threading::CreateThread;

const DLL_PROCESS_DETACH: u32 = 0;
const DLL_PROCESS_ATTACH: u32 = 1;

/// Standard Windows PE DLL entry point (the only entry point invoked by LarpCity's `mods\` loader).
///
/// Strictly loader-lock safe: stores `HMODULE`, calls `DisableThreadLibraryCalls`, and spawns ONE
/// Win32 init thread. Performs zero heap/I/O/HookHub/LoadLibrary work under loader lock.
// The OS loader calls this with a valid module handle; it cannot be an `unsafe fn` for callers.
#[allow(clippy::not_unsafe_ptr_arg_deref)]
#[unsafe(no_mangle)]
pub extern "system" fn DllMain(hinst: *mut c_void, reason: u32, reserved: *mut c_void) -> i32 {
    match reason {
        DLL_PROCESS_ATTACH => {
            runtime::DLL_HMODULE.store(hinst as usize, Ordering::Release);
            unsafe {
                let _ = DisableThreadLibraryCalls(hinst);
                let thread = CreateThread(
                    core::ptr::null(),
                    0,
                    Some(runtime::init_thread_entry),
                    core::ptr::null(),
                    0,
                    core::ptr::null_mut(),
                );
                if !thread.is_null() {
                    let _ = CloseHandle(thread);
                }
            }
        }
        DLL_PROCESS_DETACH => {
            if !reserved.is_null() {
                // Process terminating: mark fast exit so HookHub drops skip in_flight spins.
                vicelink_hookhub::unregister_fast_on_process_exit();
                // A recent fault the unhandled-exception filter did not report (may have been handled).
                crash_log::on_process_exit();
            } else {
                // Dynamic FreeLibrary unload: cleanly unregister everything (loader-lock safe).
                runtime::shutdown_from_dll_detach();
            }
        }
        _ => {}
    }
    1
}
