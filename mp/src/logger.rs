// SPDX-License-Identifier: GPL-3.0-or-later
//! Off-thread bounded log writer (`mp-log`) for `ViceLink.log` and `profile.log`.
//!
//! Design (S5 §4):
//! - One persistent `BufWriter<File>` per file (never open/close per line on game/Present threads).
//! - Bounded `sync_channel` (`try_send` only; drops increment an atomic counter instead of blocking).
//! - Flushed every 250 ms and immediately on important lines or shutdown.

use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

const LOG_CHANNEL_CAPACITY: usize = 8192;
const FLUSH_INTERVAL: Duration = Duration::from_millis(250);
/// At startup a log bigger than this is moved to `*.old.log` so the file stays easy to send.
// Big enough to keep a whole evening of detailed test logging.
const MAX_LOG_BYTES: u64 = 1024 * 1024 * 1024;

enum LogMsg {
    Line { important: bool, text: String },
    Profile(String),
    /// Co-op log (0.17.0): start a new `ViceLink-coop-<date>_<time>.log` next to the main log
    /// that gets every line too (`false`: close it).
    Coop(bool),
    /// A line for the co-op log only.
    CoopOnly(String),
    Flush,
    Shutdown,
}

/// Cloneable, lock-free-send handle to the dedicated `mp-log` writer thread.
#[derive(Clone)]
pub struct LogHandle {
    tx: SyncSender<LogMsg>,
    dropped: Arc<AtomicU64>,
    join: Arc<Mutex<Option<JoinHandle<()>>>>,
}

impl LogHandle {
    /// Spawns the background `mp-log` writer thread writing to `log_path` (and lazily opening
    /// `profile_path` when profiler output arrives).
    pub fn start(log_path: PathBuf, profile_path: PathBuf) -> Self {
        rotate_if_large(&log_path, MAX_LOG_BYTES);
        let (tx, rx) = mpsc::sync_channel::<LogMsg>(LOG_CHANNEL_CAPACITY);
        let dropped = Arc::new(AtomicU64::new(0));

        let handle = std::thread::Builder::new()
            .name("mp-log".into())
            .spawn(move || run_log_thread(log_path, profile_path, rx))
            .ok();

        Self {
            tx,
            dropped,
            join: Arc::new(Mutex::new(handle)),
        }
    }

    /// Enqueues a regular log line (flushed within 250 ms). Never blocks the caller.
    pub fn info(&self, msg: impl Into<String>) {
        self.send_line(false, format!("INFO  | {}", msg.into()));
    }

    /// Enqueues an important log line and flushes immediately on the writer thread.
    pub fn important(&self, msg: impl Into<String>) {
        self.send_line(true, format!("INFO  | {}", msg.into()));
    }

    /// Enqueues a warning line and flushes immediately on the writer thread.
    pub fn warn(&self, msg: impl Into<String>) {
        self.send_line(true, format!("WARN  | {}", msg.into()));
    }

    /// Enqueues an error line and flushes immediately on the writer thread.
    pub fn error(&self, msg: impl Into<String>) {
        self.send_line(true, format!("ERROR | {}", msg.into()));
    }

    /// Enqueues a pre-formatted `profile.log` summary or hitch block. Never blocks the caller.
    pub fn profile(&self, block: String) {
        if let Err(TrySendError::Full(_)) = self.tx.try_send(LogMsg::Profile(block)) {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Starts a new co-op log file next to `ViceLink.log`: from now every line also goes there,
    /// with the [`Self::coop`] details. `false` closes it.
    pub fn coop_log(&self, on: bool) {
        let _ = self.tx.send(LogMsg::Coop(on));
    }

    /// A detail line for the co-op log only (dropped when no co-op log is open).
    pub fn coop(&self, msg: impl Into<String>) {
        let line = format!("{} | COOP  | {}\r\n", format_local_hms_ms(), msg.into());
        if let Err(TrySendError::Full(_)) = self.tx.try_send(LogMsg::CoopOnly(line)) {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Requests an asynchronous flush of both buffered writers.
    pub fn flush(&self) {
        let _ = self.tx.try_send(LogMsg::Flush);
    }

    /// Cumulative number of messages dropped because the bounded channel was full.
    #[inline]
    pub fn dropped_count(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Signals the log writer thread to flush and exit, then joins it.
    pub fn shutdown(&self) {
        let _ = self.tx.send(LogMsg::Shutdown);
        if let Ok(mut guard) = self.join.lock()
            && let Some(h) = guard.take()
        {
            let _ = h.join();
        }
    }

    fn send_line(&self, important: bool, body: String) {
        let line = format!("{} | {body}\r\n", format_local_hms_ms());
        match self.tx.try_send(LogMsg::Line {
            important,
            text: line,
        }) {
            Ok(()) => {
                // Report lines lost while the queue was full, so gaps in the log are visible.
                let lost = self.dropped.swap(0, Ordering::Relaxed);
                if lost > 0 {
                    let note = format!(
                        "{} | WARN  | {lost} log line(s) were dropped (log queue full)\r\n",
                        format_local_hms_ms()
                    );
                    if self.tx.try_send(LogMsg::Line { important: false, text: note }).is_err() {
                        self.dropped.fetch_add(lost, Ordering::Relaxed);
                    }
                }
            }
            Err(TrySendError::Full(_)) => {
                self.dropped.fetch_add(1, Ordering::Relaxed);
            }
            Err(TrySendError::Disconnected(_)) => {}
        }
    }
}

/// Moves `path` to `<stem>.old.log` (replacing an older one) when it exceeds `max_bytes`.
fn rotate_if_large(path: &PathBuf, max_bytes: u64) {
    if std::fs::metadata(path).is_ok_and(|m| m.len() > max_bytes) {
        let old = path.with_extension("old.log");
        let _ = std::fs::remove_file(&old);
        let _ = std::fs::rename(path, old);
    }
}

/// Logs every Rust panic in the mod (thread, file:line, message and backtrace) to `log` and
/// flushes at once. Panics are otherwise caught at the hook boundaries and would leave no trace.
pub fn install_panic_hook(log: LogHandle) {
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current();
        let name = thread.name().unwrap_or("unnamed");
        let msg = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| (*s).to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "<non-string panic payload>".into());
        let at = info
            .location()
            .map_or_else(|| "unknown location".into(), |l| format!("{}:{}", l.file(), l.line()));
        let bt = std::backtrace::Backtrace::force_capture();
        log.error(format!("PANIC in thread '{name}' at {at}: {msg}\n{bt}"));
        log.flush();
    }));
}

fn open_append_writer(path: &PathBuf) -> Option<BufWriter<File>> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        let _ = std::fs::create_dir_all(parent);
    }
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .ok()?;
    Some(BufWriter::with_capacity(8 * 1024, file))
}

fn run_log_thread(log_path: PathBuf, profile_path: PathBuf, rx: mpsc::Receiver<LogMsg>) {
    let mut main_writer = open_append_writer(&log_path);
    let mut prof_writer: Option<BufWriter<File>> = None;
    let mut coop_writer: Option<BufWriter<File>> = None;
    let mut main_dirty = false;
    let mut prof_dirty = false;

    loop {
        match rx.recv_timeout(FLUSH_INTERVAL) {
            Ok(LogMsg::Line { important, text }) => {
                if let Some(w) = coop_writer.as_mut() {
                    let _ = w.write_all(text.as_bytes());
                    if important {
                        let _ = w.flush();
                    }
                }
                if main_writer.is_none() {
                    main_writer = open_append_writer(&log_path);
                }
                if let Some(w) = main_writer.as_mut() {
                    let _ = w.write_all(text.as_bytes());
                    if important {
                        let _ = w.flush();
                        main_dirty = false;
                    } else {
                        main_dirty = true;
                    }
                }
            }
            Ok(LogMsg::Profile(block)) => {
                if prof_writer.is_none() {
                    prof_writer = open_append_writer(&profile_path);
                }
                if let Some(w) = prof_writer.as_mut() {
                    let _ = w.write_all(block.as_bytes());
                    let _ = w.flush();
                    prof_dirty = false;
                }
            }
            Ok(LogMsg::Coop(on)) => {
                if let Some(mut w) = coop_writer.take() {
                    let _ = w.flush();
                }
                coop_writer = if on { open_append_writer(&coop_log_path(&log_path)) } else { None };
            }
            Ok(LogMsg::CoopOnly(text)) => {
                if let Some(w) = coop_writer.as_mut() {
                    let _ = w.write_all(text.as_bytes());
                }
            }
            Ok(LogMsg::Flush) => {
                if let Some(w) = coop_writer.as_mut() {
                    let _ = w.flush();
                }
                if main_dirty && let Some(w) = main_writer.as_mut() {
                    let _ = w.flush();
                    main_dirty = false;
                }
                if prof_dirty && let Some(w) = prof_writer.as_mut() {
                    let _ = w.flush();
                    prof_dirty = false;
                }
            }
            Ok(LogMsg::Shutdown) | Err(RecvTimeoutError::Disconnected) => {
                if let Some(w) = coop_writer.as_mut() {
                    let _ = w.flush();
                }
                if let Some(w) = main_writer.as_mut() {
                    let _ = w.flush();
                }
                if let Some(w) = prof_writer.as_mut() {
                    let _ = w.flush();
                }
                break;
            }
            Err(RecvTimeoutError::Timeout) => {
                if let Some(w) = coop_writer.as_mut() {
                    let _ = w.flush();
                }
                if main_dirty && let Some(w) = main_writer.as_mut() {
                    let _ = w.flush();
                    main_dirty = false;
                }
                if prof_dirty && let Some(w) = prof_writer.as_mut() {
                    let _ = w.flush();
                    prof_dirty = false;
                }
            }
        }
    }
}

/// `ViceLink-coop-YYYY-MM-DD_HH-MM-SS.log` next to the main log: one file per co-op session.
fn coop_log_path(main: &std::path::Path) -> PathBuf {
    let (y, mo, d) = local_ymd();
    let (h, m, s, _) = local_hms_ms();
    main.with_file_name(format!("ViceLink-coop-{y:04}-{mo:02}-{d:02}_{h:02}-{m:02}-{s:02}.log"))
}

#[cfg(windows)]
fn local_ymd() -> (u16, u16, u16) {
    use windows_sys::Win32::Foundation::SYSTEMTIME;
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;
    let mut st: SYSTEMTIME = unsafe { core::mem::zeroed() };
    // SAFETY: `st` is a valid stack-allocated `SYSTEMTIME`.
    unsafe { GetLocalTime(&mut st) };
    (st.wYear, st.wMonth, st.wDay)
}

#[cfg(not(windows))]
fn local_ymd() -> (u16, u16, u16) {
    (0, 0, 0)
}

/// Formats local wall-clock time as `HH:MM:SS` (for `profile.log` S5 §5.3 lines).
pub fn format_local_hms() -> String {
    let (h, m, s, _) = local_hms_ms();
    format!("{h:02}:{m:02}:{s:02}")
}

/// Formats local wall-clock time as `HH:MM:SS.mmm` (for `ViceLink.log`).
pub fn format_local_hms_ms() -> String {
    let (h, m, s, ms) = local_hms_ms();
    format!("{h:02}:{m:02}:{s:02}.{ms:03}")
}

#[cfg(windows)]
fn local_hms_ms() -> (u16, u16, u16, u16) {
    use windows_sys::Win32::Foundation::SYSTEMTIME;
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;
    let mut st: SYSTEMTIME = unsafe { core::mem::zeroed() };
    // SAFETY: `st` is a valid stack-allocated `SYSTEMTIME`.
    unsafe { GetLocalTime(&mut st) };
    (st.wHour, st.wMinute, st.wSecond, st.wMilliseconds)
}

#[cfg(not(windows))]
fn local_hms_ms() -> (u16, u16, u16, u16) {
    use std::time::{SystemTime, UNIX_EPOCH};
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let total_secs = dur.as_secs() % 86_400;
    let h = (total_secs / 3600) as u16;
    let m = ((total_secs % 3600) / 60) as u16;
    let s = (total_secs % 60) as u16;
    let ms = dur.subsec_millis() as u16;
    (h, m, s, ms)
}

/// `line` with IP addresses hidden, for lines that may end up in a log players send to others.
/// IPv4 `a.b.c.d` becomes `<ip>` (loopback and `0.x` stay); a bracketed IPv6 `[..]` becomes `[<ip>]`.
// shortcut: an IPv4 whose four parts are all single digits (the game build "1.0.2.1") is kept,
// so 1.1.1.1-style addresses are kept too; upgrade to a real IP scan if that ever matters.
pub fn mask_ips(line: &str) -> String {
    let b = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'[' {
            if let Some(end) = line[i..].find(']') {
                let inner = &line[i + 1..i + end];
                if inner.contains(':') && inner.chars().all(|c| c.is_ascii_hexdigit() || c == ':' || c == '.' || c == '%') {
                    out.push_str("[<ip>]");
                    i += end + 1;
                    continue;
                }
            }
        }
        let starts_token = b[i].is_ascii_digit() && (i == 0 || !(b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'.'));
        if starts_token {
            let mut j = i;
            let mut parts: Vec<u32> = Vec::new();
            loop {
                let k = j;
                while j < b.len() && b[j].is_ascii_digit() && j - k < 4 {
                    j += 1;
                }
                if j == k {
                    break;
                }
                parts.push(line[k..j].parse().unwrap_or(999));
                if parts.len() < 4 && j + 1 < b.len() && b[j] == b'.' && b[j + 1].is_ascii_digit() {
                    j += 1;
                } else {
                    break;
                }
            }
            let ends_token = j >= b.len() || !(b[j].is_ascii_alphanumeric() || (b[j] == b'.' && b.get(j + 1).is_some_and(u8::is_ascii_digit)));
            if parts.len() == 4 && ends_token && parts.iter().all(|&p| p <= 255) {
                let keep = parts[0] == 127 || parts[0] == 0 || parts.iter().all(|&p| p < 10);
                out.push_str(if keep { &line[i..j] } else { "<ip>" });
                i = j;
                continue;
            }
            out.push_str(&line[i..j.max(i + 1)]);
            i = j.max(i + 1);
            continue;
        }
        let ch = line[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn mask_ips_hides_addresses_only() {
        use super::mask_ips;
        assert_eq!(mask_ips("joined from 203.0.113.9:27460 ok"), "joined from <ip>:27460 ok");
        assert_eq!(mask_ips("from [2001:db8::1]:27460"), "from [<ip>]:27460");
        assert_eq!(mask_ips("127.0.0.1:27460 build 1.0.2.1 v0.19.1"), "127.0.0.1:27460 build 1.0.2.1 v0.19.1");
        assert_eq!(mask_ips("LAN 192.168.1.20, x1.2.3.4 999.1.1.1 ع 10.0.0.5"), "LAN <ip>, x1.2.3.4 999.1.1.1 ع <ip>");
        assert_eq!(mask_ips("1.2.3.4.5 and [abc]"), "1.2.3.4.5 and [abc]");
    }

    use super::*;
    use tempfile::tempdir;

    #[test]
    fn log_writer_flushes_important_regular_and_profile_lines() {
        let dir = tempdir().expect("tempdir");
        let log_path = dir.path().join("GotTwoApplesMP.log");
        let prof_path = dir.path().join("profile.log");

        let log = LogHandle::start(log_path.clone(), prof_path.clone());
        log.important("startup banner");
        log.info("regular buffered line");
        log.profile("12:00:00 | 60 fps\r\n".into());
        log.shutdown();

        let main_text = std::fs::read_to_string(&log_path).expect("read main log");
        assert!(main_text.contains("startup banner"));
        assert!(main_text.contains("regular buffered line"));

        let prof_text = std::fs::read_to_string(&prof_path).expect("read profile log");
        assert!(prof_text.contains("12:00:00 | 60 fps"));
        assert_eq!(log.dropped_count(), 0);
    }
}
