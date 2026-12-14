// SPDX-License-Identifier: GPL-3.0-or-later
//! Fluxer sign-in (0.5.0). The list service (`cloud/`) does the OAuth with Fluxer; the mod only
//! opens the page, polls for the result and keeps the token in `account.dat` next to `mp.ini`
//! (kept out of `mp.ini` so sharing a config never shares the sign-in). On joining a server that
//! checks accounts, a one-use ticket is sent as `/auth <ticket>`; the token itself never leaves
//! this PC except to the list service.
//!
//! `account.dat` is sealed with Windows DPAPI (0.20.0, `CryptProtectData`, current user, with
//! Vice Link's own entropy): a copy of the file is useless on another PC or Windows account.
//! A program running as this same Windows user can still open it (DPAPI's limit). A plain file
//! from an older version is sealed once at load. A file that does not open (another Windows
//! user, a restored backup) is logged and the player is asked to sign in again; never a crash.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::master::{AuthPoll, auth_poll, auth_start, auth_ticket};

pub const FILE_NAME: &str = "account.dat";
const POLL_EVERY: Duration = Duration::from_secs(2);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Status {
    /// Fluxer name when signed in.
    pub name: Option<String>,
    /// A sign-in is waiting for the browser.
    pub busy: bool,
    /// Last thing worth telling the player ("Finish signing in in your browser", errors).
    pub line: String,
}

struct State {
    status: Status,
    token: Option<String>,
    file: Option<PathBuf>,
    cancel: Option<Arc<AtomicBool>>,
    dirty: bool,
}

static STATE: Mutex<State> =
    Mutex::new(State { status: Status { name: None, busy: false, line: String::new() }, token: None, file: None, cancel: None, dirty: false });

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    let mut g = STATE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    f(&mut g)
}

pub fn status() -> Status {
    with(|s| s.status.clone())
}

pub fn token() -> Option<String> {
    with(|s| s.token.clone())
}

/// Whether the Account page needs a rebuild since the last call.
pub fn take_dirty() -> bool {
    with(|s| std::mem::take(&mut s.dirty))
}

fn set_line(line: impl Into<String>) {
    with(|s| {
        s.status.line = line.into();
        s.dirty = true;
    });
}

/// Start of a DPAPI-sealed `account.dat` (plain files start with the Fluxer name).
const SEALED_MAGIC: &[u8] = b"VLDPAPI1";

/// The `name\ntoken\n` text sealed for this Windows user (`SEALED_MAGIC` + DPAPI blob).
pub fn seal(text: &str) -> Result<Vec<u8>, String> {
    let blob = dpapi::protect(text.as_bytes())?;
    Ok([SEALED_MAGIC, &blob].concat())
}

/// What [`load_bytes`] found in `account.dat`.
#[derive(Debug, PartialEq, Eq)]
pub enum Saved {
    /// Sealed and opened.
    Sealed(String, String),
    /// An older plain file: to seal now.
    Plain(String, String),
    /// Could not be read: why (logged; the player signs in again).
    Unreadable(String),
}

/// Reads the bytes of `account.dat`.
pub fn load_bytes(bytes: &[u8]) -> Saved {
    match bytes.strip_prefix(SEALED_MAGIC) {
        Some(blob) => match dpapi::unprotect(blob) {
            Ok(plain) => match String::from_utf8(plain).ok().as_deref().and_then(parse_file) {
                Some((n, t)) => Saved::Sealed(n, t),
                None => Saved::Unreadable("it opened but holds no sign-in".to_owned()),
            },
            Err(e) => Saved::Unreadable(e),
        },
        None => match std::str::from_utf8(bytes).ok().and_then(parse_file) {
            Some((n, t)) => Saved::Plain(n, t),
            None => Saved::Unreadable("it is damaged".to_owned()),
        },
    }
}

/// `name\ntoken` → both, when the token looks like one of ours.
pub fn parse_file(text: &str) -> Option<(String, String)> {
    let mut lines = text.lines();
    let name = crate::master::sanitize_display_text(lines.next()?.trim(), crate::master::MAX_DISPLAY_CHARS);
    let token = lines.next()?.trim().to_owned();
    let ok = !name.is_empty()
        && !token.is_empty()
        && token.len() <= 1024
        && token.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b));
    ok.then_some((name, token))
}

/// Loads `account.dat` from the data folder (once at start); returns a line for the log when
/// something about it is worth telling (sealed now, or could not be read). Never the token.
pub fn load(data_dir: &Path) -> Option<String> {
    let file = data_dir.join(FILE_NAME);
    with(|s| {
        s.file = Some(file.clone());
        s.dirty = true;
    });
    let bytes = std::fs::read(&file).ok()?;
    let (name, token, note) = match load_bytes(&bytes) {
        Saved::Sealed(n, t) => (n, t, None),
        Saved::Plain(n, t) => {
            let note = match store(&n, &t) {
                Ok(()) => "[account] account.dat is now protected with Windows DPAPI (this Windows account only)".to_owned(),
                Err(e) => format!("[account] account.dat could not be protected, kept as it was: {e}"),
            };
            (n, t, Some(note))
        }
        Saved::Unreadable(why) => {
            set_line("Your saved sign-in can't be read here: sign in again");
            return Some(format!("[account] account.dat can't be read ({why}): sign in again (a file from another Windows account or PC does not open here)"));
        }
    };
    with(|s| {
        s.status.name = Some(name);
        s.token = Some(token);
    });
    note
}

fn store(name: &str, token: &str) -> Result<(), String> {
    let file = with(|s| s.file.clone()).ok_or("no data folder")?;
    let sealed = seal(&format!("{name}\n{token}\n"))?;
    std::fs::write(&file, sealed).map_err(|e| format!("cannot save {}: {e}", file.display()))
}

/// Windows DPAPI for the current user, with Vice Link's entropy (another program asking
/// DPAPI without it gets nothing).
mod dpapi {
    #[cfg(windows)]
    const ENTROPY: &[u8] = b"Vice Link account.dat v1";

    #[cfg(windows)]
    fn call(input: &[u8], protect: bool) -> Result<Vec<u8>, String> {
        use windows_sys::Win32::Foundation::{GetLastError, LocalFree};
        use windows_sys::Win32::Security::Cryptography::{CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData};
        let len = u32::try_from(input.len()).map_err(|_| "too large".to_owned())?;
        let data_in = CRYPT_INTEGER_BLOB { cbData: len, pbData: input.as_ptr().cast_mut() };
        let entropy = CRYPT_INTEGER_BLOB { cbData: ENTROPY.len() as u32, pbData: ENTROPY.as_ptr().cast_mut() };
        let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
        // SAFETY: the in blobs point at live slices DPAPI only reads; on success DPAPI allocates
        // `out` with LocalAlloc, which is copied and then freed exactly once below.
        let ok = unsafe {
            if protect {
                CryptProtectData(&data_in, std::ptr::null(), &entropy, std::ptr::null(), std::ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
            } else {
                CryptUnprotectData(&data_in, std::ptr::null_mut(), &entropy, std::ptr::null(), std::ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
            }
        };
        if ok == 0 || out.pbData.is_null() {
            // SAFETY: no arguments; reads this thread's last error.
            let code = unsafe { GetLastError() };
            let what = if protect { "CryptProtectData" } else { "CryptUnprotectData" };
            return Err(format!("{what} failed (Windows error {code:#x})"));
        }
        // SAFETY: DPAPI returned `cbData` readable bytes at `pbData`.
        let bytes = unsafe { std::slice::from_raw_parts(out.pbData, out.cbData as usize) }.to_vec();
        // SAFETY: `pbData` came from DPAPI's LocalAlloc and is freed once.
        unsafe { LocalFree(out.pbData.cast()) };
        Ok(bytes)
    }

    #[cfg(windows)]
    pub fn protect(plain: &[u8]) -> Result<Vec<u8>, String> {
        call(plain, true)
    }

    #[cfg(windows)]
    pub fn unprotect(blob: &[u8]) -> Result<Vec<u8>, String> {
        call(blob, false)
    }

    #[cfg(not(windows))]
    pub fn protect(_: &[u8]) -> Result<Vec<u8>, String> {
        Err("DPAPI needs Windows".to_owned())
    }

    #[cfg(not(windows))]
    pub fn unprotect(_: &[u8]) -> Result<Vec<u8>, String> {
        Err("DPAPI needs Windows".to_owned())
    }
}

pub fn sign_out() {
    let file = with(|s| {
        s.status = Status { line: "Signed out".into(), ..Status::default() };
        s.token = None;
        if let Some(c) = s.cancel.take() {
            c.store(true, Ordering::Release);
        }
        s.dirty = true;
        s.file.clone()
    });
    if let Some(f) = file {
        let _ = std::fs::remove_file(f);
    }
}

pub fn cancel() {
    with(|s| {
        if let Some(c) = s.cancel.take() {
            c.store(true, Ordering::Release);
        }
        s.status.busy = false;
        s.status.line = "Sign-in cancelled".into();
        s.dirty = true;
    });
}

/// Opens `url` in the default browser.
fn open_browser(url: &str) -> bool {
    // url.dll takes the URL as one argument, so nothing in it reaches a shell.
    std::process::Command::new("rundll32.exe").args(["url.dll,FileProtocolHandler", url]).spawn().is_ok()
}

/// Starts a sign-in on its own thread; `log` gets the outcome (never the token).
pub fn begin_sign_in(master_url: String, log: impl Fn(String) + Send + 'static) {
    let cancel = Arc::new(AtomicBool::new(false));
    let started = with(|s| {
        if s.status.busy {
            return false;
        }
        s.status.busy = true;
        s.status.line = "Contacting the server list...".into();
        s.cancel = Some(cancel.clone());
        s.dirty = true;
        true
    });
    if !started {
        return;
    }
    let run = move || {
        let result = (|| -> Result<Option<(String, String)>, String> {
            let start = auth_start(&master_url)?;
            if !open_browser(&start.url) {
                return Err("could not open the browser".into());
            }
            set_line("Finish signing in in your browser");
            let deadline = Instant::now() + Duration::from_secs(start.expires_in_secs.clamp(30, 900));
            while Instant::now() < deadline {
                std::thread::sleep(POLL_EVERY);
                if cancel.load(Ordering::Acquire) {
                    return Ok(None);
                }
                if let AuthPoll::Done { token, name } = auth_poll(&master_url, &start)? {
                    return Ok(Some((name, token)));
                }
            }
            Err("the sign-in took too long".into())
        })();
        if cancel.load(Ordering::Acquire) {
            return;
        }
        match result {
            Ok(Some((name, token))) => {
                let saved = store(&name, &token);
                log(format!("[account] signed in as {name}{}", saved.as_ref().err().map(|e| format!(" (not saved: {e})")).unwrap_or_default()));
                crate::toasts::push(crate::toasts::ToastKind::Friend, format!("Signed in as {name}"), Instant::now());
                with(|s| {
                    s.status = Status { name: Some(name), busy: false, line: String::new() };
                    s.token = Some(token);
                    s.cancel = None;
                    s.dirty = true;
                });
            }
            Ok(None) => {}
            Err(e) => {
                log(format!("[account] sign-in failed: {e}"));
                with(|s| {
                    s.status.busy = false;
                    s.status.line = format!("Sign-in failed: {e}");
                    s.cancel = None;
                    s.dirty = true;
                });
            }
        }
    };
    if std::thread::Builder::new().name("mp-account-sign-in".into()).spawn(run).is_err() {
        with(|s| {
            s.status.busy = false;
            s.status.line = "Sign-in failed: no thread".into();
            s.dirty = true;
        });
    }
}

/// After joining a server that checks accounts: fetch a ticket and hand back `/auth <ticket>`.
/// A rejected token (expired, revoked) signs us out so the menu says so.
pub fn request_join_ticket(master_url: String, send: impl FnOnce(String) + Send + 'static, log: impl Fn(String) + Send + 'static) {
    let Some(token) = token() else { return };
    let _ = std::thread::Builder::new().name("mp-account-ticket".into()).spawn(move || match auth_ticket(&master_url, &token) {
        Ok(ticket) => send(format!("/auth {ticket}")),
        Err(e) => {
            log(format!("[account] no join ticket: {e}"));
            if e.starts_with("HTTP 401") {
                sign_out();
                set_line("Your sign-in expired; sign in again");
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn dpapi_seals_for_this_user_and_old_plain_files_still_load() {
        let sealed = seal("Tide\nabc.DEF-_1\n").unwrap();
        assert!(sealed.starts_with(SEALED_MAGIC));
        assert!(!sealed.windows(10).any(|w| w == b"abc.DEF-_1"), "the token is not in the file");
        assert_eq!(load_bytes(&sealed), Saved::Sealed("Tide".into(), "abc.DEF-_1".into()));
        // A plain file from before 0.20.0 is read (and sealed by `load`).
        assert_eq!(load_bytes(b"Tide\nabc.DEF-_1\n"), Saved::Plain("Tide".into(), "abc.DEF-_1".into()));
        // A changed or foreign blob does not open: a reason, never a panic.
        let mut bad = sealed.clone();
        let last = bad.len() - 1;
        bad[last] ^= 0xFF;
        assert!(matches!(load_bytes(&bad), Saved::Unreadable(why) if why.contains("CryptUnprotectData failed")));
        assert!(matches!(load_bytes(SEALED_MAGIC), Saved::Unreadable(_)));
        assert!(matches!(load_bytes(&[0xFF, 0xFE, 0]), Saved::Unreadable(_)));

        // `load` seals an old plain file once, in place.
        let dir = std::env::temp_dir().join(format!("g2mp_account_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        std::fs::write(dir.join(FILE_NAME), "Tide\nabc.DEF-_1\n").unwrap();
        let note = load(&dir).unwrap();
        assert!(note.contains("now protected"), "{note}");
        assert!(std::fs::read(dir.join(FILE_NAME)).unwrap().starts_with(SEALED_MAGIC));
        assert_eq!(token().as_deref(), Some("abc.DEF-_1"));
        assert_eq!(load(&dir), None, "sealed now: nothing to tell");
        assert_eq!(status().name.as_deref(), Some("Tide"));
        std::fs::write(dir.join(FILE_NAME), &bad).unwrap();
        with(|s| {
            s.token = None;
            s.status = Status::default();
        });
        assert!(load(&dir).unwrap().contains("sign in again"));
        assert_eq!(token(), None);
        assert!(status().line.contains("sign in again"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn account_file_roundtrip_and_rejects_junk() {
        assert_eq!(parse_file("Tide\nabc.DEF-_1\n"), Some(("Tide".into(), "abc.DEF-_1".into())));
        assert_eq!(parse_file("Tide\n"), None);
        assert_eq!(parse_file("Tide\nbad token\n"), None);
        assert_eq!(parse_file("\nabc\n"), None);
    }
}
