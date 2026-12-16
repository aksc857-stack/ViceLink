// SPDX-License-Identifier: GPL-3.0-or-later
//! Game-DLL side of the log diagnostics ([`vicelink_diag`]): the start header, the hang watcher
//! on the game thread, the session summary, and the breadcrumb dump for a crash handler.
//!
//! Step guards (one line each, game thread only):
//! - `let _s = crate::diag::step("ped.destroy");` for rare, risky calls (breadcrumbs);
//! - `let _s = crate::diag::step_n("model.request", hash);` with a number;
//! - `let _s = crate::diag::quiet("sync.npcs");` for every-frame work (no breadcrumbs).
//!
//! `vicelink-game` code uses the same guards as `vicelink_diag::step(...)`.

use std::fmt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use vicelink_diag::tally::RunTally;
use vicelink_diag::watch::{self, Level, WatchCfg};
use vicelink_diag::{GAME, SERVER, StepGuard, codes};

use crate::config::MpConfig;
use crate::logger::LogHandle;
use crate::paths::MpPaths;
use crate::session::RosterPlayer;

pub use vicelink_diag::{quiet, step, step_n};

static LOG: OnceLock<LogHandle> = OnceLock::new();
static WATCH_STOP: AtomicBool = AtomicBool::new(false);
static WATCHER: Mutex<Option<JoinHandle<()>>> = Mutex::new(None);
/// The running session's counts (touched on the game thread only, never by the watcher).
static SESSION: Mutex<Option<RunTally>> = Mutex::new(None);

/// The log, for a helper thread that has no handle of its own.
pub fn log() -> Option<&'static LogHandle> {
    LOG.get()
}

/// Gives the diagnostics the log (once, at start).
pub fn install(log: &LogHandle) {
    let _ = LOG.set(log.clone());
}

/// Top of the main tick: counts a frame for the watcher and opens the outermost step.
#[inline]
pub fn tick() -> StepGuard<'static> {
    GAME.frame();
    GAME.quiet("mp.tick")
}

/// Top of the pause-safe tick (it also runs while the game is paused).
#[inline]
pub fn pause_tick() -> StepGuard<'static> {
    GAME.frame();
    GAME.quiet("mp.pause_tick")
}

/// Starts the game-thread hang watcher (once the main tick is hooked).
pub fn start_watcher() {
    let Some(log) = LOG.get().cloned() else { return };
    let Ok(mut slot) = WATCHER.lock() else { return };
    if slot.is_some() {
        return;
    }
    let cfg = WatchCfg {
        label: "game thread",
        stuck: codes::HANG_STEP,
        idle: codes::HANG_GAME,
        idle_from: Duration::from_secs(15),
    };
    let started = watch::spawn(&GAME, cfg, || WATCH_STOP.load(Ordering::Acquire), move |level, line| match level {
        Level::Warn => log.warn(line),
        Level::Info => log.important(line),
    });
    match started {
        Ok(h) => *slot = Some(h),
        Err(e) => {
            if let Some(l) = LOG.get() {
                l.warn(format!("hang watcher not started: {e}"));
            }
        }
    }
}

/// Stops the watcher before the ticks are unhooked (they stop then, which is no hang).
/// `join` waits for the thread (not under the loader lock).
pub fn stop_watcher(join: bool) {
    WATCH_STOP.store(true, Ordering::Release);
    let handle = WATCHER.lock().ok().and_then(|mut s| s.take());
    if join && let Some(h) = handle {
        let _ = h.join();
    }
}

/// For a crash handler: where the game thread (and an in-process server) is, and the last
/// breadcrumbs. Allocates nothing itself; give it a fixed buffer if allocating is unsafe.
pub fn write_breadcrumbs(out: &mut dyn fmt::Write) -> fmt::Result {
    for (label, track) in [("game thread", &GAME), ("server loop", &SERVER)] {
        if track.events() == 0 && track.frames() == 0 {
            continue;
        }
        write!(out, "Vice Link {label}: frame {}, open steps:", track.frames())?;
        let mut res = Ok(());
        let depth = track.open_steps(|o| {
            if res.is_ok() {
                res = if o.arg != 0 { write!(out, " > {} {:#x}", o.name, o.arg) } else { write!(out, " > {}", o.name) };
            }
        });
        res?;
        if depth == 0 {
            out.write_str(" none")?;
        }
        out.write_str("\nlast breadcrumbs (oldest first):\n")?;
        track.write_crumbs(out, watch::CRUMBS_IN_REPORT)?;
    }
    Ok(())
}

/// A session began (connected) on `server`; `me` is our own name (the history leaves it out).
pub fn session_start(server: &str, me: &str) {
    crate::history::session_started(server, me);
    GAME.reset_worst();
    if let Ok(mut s) = SESSION.lock() {
        *s = Some(RunTally::new(Instant::now(), Some(&GAME)));
    }
}

/// The roster changed: remembers who was in the session.
pub fn roster_seen(roster: &[RosterPlayer]) {
    if let Ok(mut s) = SESSION.lock()
        && let Some(t) = s.as_mut()
    {
        for p in roster {
            t.player(&p.name);
        }
        t.players_now(roster.len());
    }
}

fn bump(key: &str) {
    if let Ok(mut s) = SESSION.lock()
        && let Some(t) = s.as_mut()
    {
        t.bump(key);
    }
}

/// Counts a copy spawned (`kind`: "player", "vehicle", "npc").
pub fn spawn_ok(kind: &str) {
    bump(&format!("spawn ok: {kind}"));
}

/// Counts a failed spawn that is tried again. Put [`codes::SPAWN_FAILED`] in the log line.
pub fn spawn_failed(kind: &str, reason: &str) {
    bump(&format!("spawn failed: {kind} ({reason})"));
}

/// Counts a spawn given up. Put [`codes::SPAWN_GAVE_UP`] in the log line.
pub fn spawn_gave_up(kind: &str, reason: &str) {
    bump(&format!("spawn given up: {kind} ({reason})"));
}

/// The session ended: writes its summary.
pub fn session_end(reason: &str) {
    let Some(tally) = SESSION.lock().ok().and_then(|mut s| s.take()) else { return };
    crate::history::session_ended(tally.players());
    let Some(log) = LOG.get() else { return };
    log.important(session_summary(&tally, reason, log.dropped_total()));
}

fn session_summary(tally: &RunTally, reason: &str, dropped: u64) -> String {
    let reason = if reason.is_empty() { "(no reason given)" } else { reason };
    tally.summary(
        "Session summary (client)",
        Instant::now(),
        Some(&GAME),
        &[("disconnect", reason.to_owned()), ("log lines dropped", dropped.to_string())],
    )
}

/// The start header: versions, launcher, mods folder, Windows, hardware, settings.
pub fn start_header(paths: &MpPaths, config: &MpConfig) -> String {
    let mut s = String::from("==== Vice Link start ====\n");
    s.push_str(&format!(
        "  Vice Link {} (build {}, proto v{})\n",
        vicelink_mp_proto::MP_VERSION,
        vicelink_diag::BUILD,
        vicelink_mp_proto::PROTO_VERSION
    ));
    s.push_str(&format!("  launcher: {}\n", launcher_line(paths.larp_root.is_some())));
    s.push_str(&format!("  mods folder: {}\n", mods_folder_line(&paths.dll_dir)));
    s.push_str(&format!("  modsdk: {}\n", modsdk_line(&loader_modules())));
    s.push_str(&format!("  OS: {}\n", vicelink_diag::sysinfo::os_line()));
    s.push_str(&format!("  CPU: {}\n", vicelink_diag::sysinfo::cpu_line()));
    s.push_str(&format!("  RAM: {}\n", vicelink_diag::sysinfo::ram_line()));
    s.push_str(&format!("  GPU: {}\n", gpu_line()));
    s.push_str("  game build: written when the game image is found\n");
    s.push_str("  settings (mp.ini, secrets hidden):\n");
    for l in config.to_log_string().lines() {
        s.push_str("    ");
        s.push_str(l.trim_end());
        s.push('\n');
    }
    s.push_str("==== end of start header ====");
    s
}

/// The game image's fingerprint, from its PE header in memory: tells builds apart.
pub fn game_build_line(base: u64) -> String {
    use vicelink_game::mem::veh_read;
    let b = base as usize;
    let pe = veh_read::<u32>(b + 0x3C).map(|o| b + o as usize);
    let fields = pe
        .filter(|&p| veh_read::<u32>(p) == Some(0x4550))
        .and_then(|p| Some((veh_read::<u32>(p + 8)?, veh_read::<u32>(p + 0x50)?)));
    match fields {
        Some((stamp, size)) => format!("game build: PE time stamp {stamp:#010x}, image size {size:#x}"),
        None => "game build: PE header not readable".into(),
    }
}

/// Which launcher runs the game, from the process and its modules (names only).
fn launcher_line(larp_root: bool) -> String {
    let exe = std::env::current_exe().ok();
    let exe_name = exe.as_deref().and_then(Path::file_name).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let modules = loader_modules();
    let guess = loader_guess(&exe_name, &modules, larp_root);
    let mut s = format!("{guess} (process {}", if exe_name.is_empty() { "?" } else { &exe_name });
    if let Some(p) = &exe {
        if let Some(v) = file_version(p) {
            s.push_str(&format!(" v{v}"));
        }
        if let Ok(m) = std::fs::metadata(p) {
            s.push_str(&format!(", {}", size_text(m.len())));
        }
    }
    s.push(')');
    if !modules.is_empty() {
        s.push_str(&format!("; loader modules: {}", modules.join(", ")));
    }
    s
}

/// Best guess of the launcher from the process name and the loaded module names.
fn loader_guess(exe: &str, modules: &[String], larp_root: bool) -> &'static str {
    let names: Vec<String> = std::iter::once(exe.to_ascii_lowercase()).chain(modules.iter().map(|m| m.to_ascii_lowercase())).collect();
    if names.iter().any(|n| n.contains("vodka")) {
        "VODKA"
    } else if names.iter().any(|n| n.contains("larp") && n.contains("amd")) {
        "larp-amd"
    } else if names.iter().any(|n| n.contains("larp")) || larp_root {
        "LarpCity"
    } else {
        "unknown launcher"
    }
}

fn size_text(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{} KB", bytes.div_ceil(1024))
    }
}

/// `ViceLink.dll (8.1 MB), Kerosene.asi (1.2 MB)`: the mod files next to ours, names and sizes.
fn mods_folder_line(dir: &Path) -> String {
    let Ok(rd) = std::fs::read_dir(dir) else { return "not readable".into() };
    let mut files: Vec<(String, u64)> = rd
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let ext = Path::new(&name).extension()?.to_string_lossy().to_ascii_lowercase();
            matches!(ext.as_str(), "dll" | "asi").then(|| (name, e.metadata().map_or(0, |m| m.len())))
        })
        .collect();
    files.sort();
    if files.is_empty() {
        return "no DLLs".into();
    }
    files.iter().map(|(n, len)| format!("{n} ({})", size_text(*len))).collect::<Vec<_>>().join(", ")
}

/// GTAHub modsdk next to us (0.24.0, the plan's D2): loaded or not, and how many mods its folder
/// (`%LOCALAPPDATA%\\larp\\mods\\modsdk\\mods`) holds. Both run together: our hooks chain behind
/// any it put first (see `pose/frame.rs`), and we claim nothing for ourselves alone.
fn modsdk_line(modules: &[String]) -> String {
    let loaded: Vec<&String> = modules.iter().filter(|m| m.to_ascii_lowercase().contains("modsdk")).collect();
    let folder = std::env::var_os("LOCALAPPDATA").map(|d| Path::new(&d).join("larp").join("mods").join("modsdk").join("mods"));
    let mods = folder.as_deref().and_then(|f| std::fs::read_dir(f).ok()).map(|d| d.filter_map(Result::ok).filter(|e| e.path().is_dir()).count());
    match (loaded.is_empty(), mods) {
        (true, None) => "not found".into(),
        (true, Some(n)) => format!("not loaded (its folder has {n} mods)"),
        (false, n) => format!(
            "loaded ({}){}: running side by side",
            loaded.iter().map(|m| m.as_str()).collect::<Vec<_>>().join(", "),
            n.map_or(String::new(), |n| format!(", {n} mods in its folder"))
        ),
    }
}

/// Loaded module names that look like a launcher's (`larp`, `vodka`) or modsdk's, the process exe excluded.
#[cfg(windows)]
fn loader_modules() -> Vec<String> {
    use windows_sys::Win32::Foundation::HMODULE;
    use windows_sys::Win32::System::ProcessStatus::{K32EnumProcessModules, K32GetModuleBaseNameW};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut mods: Vec<HMODULE> = vec![core::ptr::null_mut(); 1024];
    let mut needed = 0u32;
    // SAFETY: the pseudo handle of this process; `mods` holds `cb` bytes.
    let ok = unsafe {
        K32EnumProcessModules(GetCurrentProcess(), mods.as_mut_ptr(), (mods.len() * size_of::<HMODULE>()) as u32, &mut needed)
    };
    if ok == 0 {
        return Vec::new();
    }
    let n = (needed as usize / size_of::<HMODULE>()).min(mods.len());
    let mut out = Vec::new();
    for &m in mods.iter().take(n).skip(1) {
        let mut buf = [0u16; 260];
        // SAFETY: `buf` holds 260 UTF-16 units.
        let len = unsafe { K32GetModuleBaseNameW(GetCurrentProcess(), m, buf.as_mut_ptr(), buf.len() as u32) } as usize;
        let name = String::from_utf16_lossy(&buf[..len.min(buf.len())]);
        let low = name.to_ascii_lowercase();
        if low.contains("larp") || low.contains("vodka") || low.contains("modsdk") {
            out.push(name);
        }
    }
    out
}

#[cfg(not(windows))]
fn loader_modules() -> Vec<String> {
    Vec::new()
}

/// `1.3.0.0` from a file's version resource, if it has one.
#[cfg(windows)]
fn file_version(path: &Path) -> Option<String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VS_FIXEDFILEINFO, VerQueryValueW};
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut handle = 0u32;
    // SAFETY: NUL-terminated path.
    let size = unsafe { GetFileVersionInfoSizeW(wide.as_ptr(), &mut handle) };
    if size == 0 {
        return None;
    }
    let mut data = vec![0u8; size as usize];
    // SAFETY: `data` holds `size` bytes.
    if unsafe { GetFileVersionInfoW(wide.as_ptr(), 0, size, data.as_mut_ptr().cast()) } == 0 {
        return None;
    }
    let root: Vec<u16> = "\\".encode_utf16().chain(Some(0)).collect();
    let mut info: *mut core::ffi::c_void = core::ptr::null_mut();
    let mut len = 0u32;
    // SAFETY: `data` is the version block just read; `info` points into it.
    if unsafe { VerQueryValueW(data.as_ptr().cast(), root.as_ptr(), &mut info, &mut len) } == 0
        || info.is_null()
        || (len as usize) < size_of::<VS_FIXEDFILEINFO>()
    {
        return None;
    }
    // SAFETY: checked non-null and large enough above; `data` is still alive.
    let f = unsafe { &*(info as *const VS_FIXEDFILEINFO) };
    Some(format!(
        "{}.{}.{}.{}",
        f.dwFileVersionMS >> 16,
        f.dwFileVersionMS & 0xFFFF,
        f.dwFileVersionLS >> 16,
        f.dwFileVersionLS & 0xFFFF
    ))
}

#[cfg(not(windows))]
fn file_version(_path: &Path) -> Option<String> {
    None
}

/// Display adapters with their driver version, from the registry (no graphics API call).
#[cfg(windows)]
fn gpu_line() -> String {
    const CLASS: &str = r"SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}";
    let mut gpus = Vec::new();
    for i in 0..8 {
        let key = format!(r"{CLASS}\{i:04}");
        if let Some(name) = vicelink_diag::sysinfo::reg_string(&key, "DriverDesc") {
            let driver = vicelink_diag::sysinfo::reg_string(&key, "DriverVersion").map(|v| format!(" (driver v{v})")).unwrap_or_default();
            gpus.push(format!("{name}{driver}"));
        }
    }
    if gpus.is_empty() { "unknown".into() } else { gpus.join(", ") }
}

#[cfg(not(windows))]
fn gpu_line() -> String {
    "unknown".into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn launcher_guess_from_names() {
        assert_eq!(loader_guess("vodka.exe", &[], false), "VODKA");
        assert_eq!(loader_guess("larp-amd.exe", &[], true), "larp-amd");
        assert_eq!(loader_guess("larp.exe", &[], true), "LarpCity");
        assert_eq!(loader_guess("game.exe", &["larp_hook.dll".into()], false), "LarpCity");
        assert_eq!(loader_guess("game.exe", &[], false), "unknown launcher");
    }

    #[test]
    fn header_shows_versions_and_settings_but_no_secrets() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("ViceLink.dll"), vec![0u8; 3000]).unwrap();
        std::fs::write(dir.path().join("Other.asi"), b"x").unwrap();
        std::fs::write(dir.path().join("notes.txt"), b"x").unwrap();
        let paths = MpPaths::from_dll_path_with_larp_root(dir.path().join("ViceLink.dll"), Some(PathBuf::from("C:/Larp")));
        let cfg = MpConfig {
            player_name: "Tester".into(),
            join_password: "hunter2-secret".into(),
            last_server: "203.0.113.50:27460".into(),
            friend_key: 0x1234_5678_9abc_def0,
            ..MpConfig::default()
        };
        let h = start_header(&paths, &cfg);
        assert!(h.contains(vicelink_mp_proto::MP_VERSION) && h.contains(vicelink_diag::BUILD), "{h}");
        assert!(h.contains("mods folder: Other.asi (1 KB), ViceLink.dll (3 KB)"), "{h}");
        assert!(!h.contains("notes.txt"));
        assert!(h.contains("player_name = Tester"), "{h}");
        for secret in ["hunter2-secret", "203.0.113.50", "123456789abcdef0"] {
            assert!(!h.contains(secret), "{secret} leaked into the header:\n{h}");
        }
        assert!(h.contains("OS: ") && h.contains("CPU: ") && h.contains("RAM: ") && h.contains("GPU: "));
    }

    #[test]
    fn summary_counts_spawns_and_never_shows_addresses() {
        let mut t = RunTally::new(Instant::now(), Some(&GAME));
        t.player("Alex");
        t.bump("spawn ok: player");
        t.bump("spawn given up: vehicle (model not loaded)");
        let s = session_summary(&t, "Lost connection to 198.51.100.4:27460", 3);
        assert!(s.contains("spawn given up: vehicle (model not loaded): 1"), "{s}");
        assert!(s.contains("disconnect: Lost connection to <ip>:27460"), "{s}");
        assert!(s.contains("log lines dropped: 3"));
        assert!(!s.contains("198.51.100.4"));
    }

    #[test]
    fn breadcrumb_dump_names_the_open_step() {
        let mut out = String::new();
        {
            let _t = GAME.quiet("test.dump_outer");
            let _s = GAME.step("test.dump_inner");
            write_breadcrumbs(&mut out).unwrap();
        }
        assert!(out.contains("Vice Link game thread"), "{out}");
        assert!(out.contains("> test.dump_inner"), "{out}");
    }
}
