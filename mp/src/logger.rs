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
use std::time::{Duration, Instant};

use vicelink_diag::text::{RepeatCollapse, SizeCap};

const LOG_CHANNEL_CAPACITY: usize = 8192;
const FLUSH_INTERVAL: Duration = Duration::from_millis(250);
/// Size cap of one run's `ViceLink.log`: past it only warnings and errors are written
/// ([`SizeCap`]). A whole evening of detailed logging stays well below it.
pub const MAX_LOG_BYTES: u64 = 50 * 1024 * 1024;
/// Earlier runs kept at start: `ViceLink.1.log` (the last run) … `ViceLink.5.log`.
pub const KEEP_RUNS: u32 = 5;
/// Co-op session logs (`ViceLink-coop-*.log`) kept, newest first.
const KEEP_COOP_LOGS: usize = 10;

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
    /// Every line ever dropped (`dropped` is reset each time the loss is written to the log).
    dropped_total: Arc<AtomicU64>,
    join: Arc<Mutex<Option<JoinHandle<()>>>>,
}

impl LogHandle {
    /// Spawns the background `mp-log` writer thread writing to `log_path` (and lazily opening
    /// `profile_path` when profiler output arrives).
    pub fn start(log_path: PathBuf, profile_path: PathBuf) -> Self {
        rotate_runs(&log_path, KEEP_RUNS);
        prune_coop_logs(&log_path, KEEP_COOP_LOGS);
        let (tx, rx) = mpsc::sync_channel::<LogMsg>(LOG_CHANNEL_CAPACITY);
        let dropped = Arc::new(AtomicU64::new(0));

        let handle = std::thread::Builder::new()
            .name("mp-log".into())
            .spawn(move || run_log_thread(log_path, profile_path, rx))
            .ok();

        Self {
            tx,
            dropped,
            dropped_total: Arc::new(AtomicU64::new(0)),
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
            self.note_drop();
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
            self.note_drop();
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

    /// Every line dropped since start (for the session summary).
    pub fn dropped_total(&self) -> u64 {
        self.dropped_total.load(Ordering::Relaxed)
    }

    fn note_drop(&self) {
        self.dropped.fetch_add(1, Ordering::Relaxed);
        self.dropped_total.fetch_add(1, Ordering::Relaxed);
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
                        "{} | WARN  | [{}] {lost} log line(s) were dropped (log queue full)\r\n",
                        format_local_hms_ms(),
                        vicelink_diag::codes::LOG_DROPPED
                    );
                    if self.tx.try_send(LogMsg::Line { important: false, text: note }).is_err() {
                        self.dropped.fetch_add(lost, Ordering::Relaxed);
                    }
                }
            }
            Err(TrySendError::Full(_)) => {
                self.note_drop();
            }
            Err(TrySendError::Disconnected(_)) => {}
        }
    }
}

/// `ViceLink.log` -> `ViceLink.<n>.log`.
fn run_log_path(path: &std::path::Path, n: u32) -> PathBuf {
    path.with_extension(format!("{n}.log"))
}

/// At start: the last run's log becomes `<stem>.1.log`, older ones move up, and the one past
/// `keep` is deleted. So a player who restarts after a crash still has the crash run's log.
fn rotate_runs(path: &std::path::Path, keep: u32) {
    if !path.exists() || keep == 0 {
        return;
    }
    let _ = std::fs::remove_file(run_log_path(path, keep));
    for n in (1..keep).rev() {
        let _ = std::fs::rename(run_log_path(path, n), run_log_path(path, n + 1));
    }
    let _ = std::fs::rename(path, run_log_path(path, 1));
}

/// Deletes all but the newest `keep` co-op session logs (their names sort by date).
fn prune_coop_logs(main: &std::path::Path, keep: usize) {
    let Some(dir) = main.parent() else { return };
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut names: Vec<String> = rd
        .filter_map(Result::ok)
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n.starts_with("ViceLink-coop-") && n.ends_with(".log"))
        .collect();
    names.sort();
    let extra = names.len().saturating_sub(keep);
    for n in &names[..extra] {
        let _ = std::fs::remove_file(dir.join(n));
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

/// What the writer thread does to each line before writing it: fold repeats, keep the size
/// cap, hide IP addresses and user names in paths.
struct LineGate {
    repeats: RepeatCollapse,
    cap: SizeCap,
}

impl LineGate {
    /// The lines to write for `text` (`"<time> | <LEVEL> | msg\r\n"`), each with its importance.
    fn lines(&mut self, text: &str, important: bool, now: Instant) -> Vec<(String, bool)> {
        let (stamp, body) = text.split_once(" | ").unwrap_or(("", text));
        let (flush, write) = self.repeats.offer(body.trim_end(), now);
        let mut out = Vec::new();
        if let Some(f) = flush {
            self.push(&mut out, format!("{stamp} | INFO  | {f}\r\n"), false);
        }
        if write {
            self.push(&mut out, vicelink_diag::text::scrub(text).into_owned(), important);
        }
        out
    }

    /// The count line of repeats that have stopped (`ending`: whatever is left).
    fn poll(&mut self, now: Instant, ending: bool) -> Vec<(String, bool)> {
        let mut out = Vec::new();
        if let Some(f) = self.repeats.poll(now, ending) {
            self.push(&mut out, format!("{} | INFO  | {f}\r\n", format_local_hms_ms()), false);
        }
        out
    }

    fn push(&mut self, out: &mut Vec<(String, bool)>, line: String, important: bool) {
        let (notice, write) = self.cap.check(line.len(), important);
        if let Some(n) = notice {
            out.push((format!("{} | WARN  | {n}\r\n", format_local_hms_ms()), true));
        }
        if write {
            out.push((line, important));
        }
    }
}

fn run_log_thread(log_path: PathBuf, profile_path: PathBuf, rx: mpsc::Receiver<LogMsg>) {
    let mut main_writer = open_append_writer(&log_path);
    let mut prof_writer: Option<BufWriter<File>> = None;
    let mut coop_writer: Option<BufWriter<File>> = None;
    let mut main_dirty = false;
    let mut prof_dirty = false;
    let mut gate = LineGate { repeats: RepeatCollapse::default(), cap: SizeCap::new(MAX_LOG_BYTES) };

    let write_lines = |lines: Vec<(String, bool)>,
                           main_writer: &mut Option<BufWriter<File>>,
                           coop_writer: &mut Option<BufWriter<File>>,
                           main_dirty: &mut bool| {
        for (text, important) in lines {
            if let Some(w) = coop_writer.as_mut() {
                let _ = w.write_all(text.as_bytes());
                if important {
                    let _ = w.flush();
                }
            }
            if main_writer.is_none() {
                *main_writer = open_append_writer(&log_path);
            }
            if let Some(w) = main_writer.as_mut() {
                let _ = w.write_all(text.as_bytes());
                if important {
                    let _ = w.flush();
                    *main_dirty = false;
                } else {
                    *main_dirty = true;
                }
            }
        }
    };

    loop {
        match rx.recv_timeout(FLUSH_INTERVAL) {
            Ok(LogMsg::Line { important, text }) => {
                let lines = gate.lines(&text, important, Instant::now());
                write_lines(lines, &mut main_writer, &mut coop_writer, &mut main_dirty);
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
                    let _ = w.write_all(vicelink_diag::text::scrub(&text).as_bytes());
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
                let lines = gate.poll(Instant::now(), true);
                write_lines(lines, &mut main_writer, &mut coop_writer, &mut main_dirty);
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
                let lines = gate.poll(Instant::now(), false);
                write_lines(lines, &mut main_writer, &mut coop_writer, &mut main_dirty);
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

/// Local date and time as `yyyyMMdd-HHmmss` (backup folder names).
pub fn local_stamp() -> String {
    let (y, mo, d) = local_ymd();
    let (h, m, s, _) = local_hms_ms();
    format!("{y:04}{mo:02}{d:02}-{h:02}{m:02}{s:02}")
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

/// IP addresses hidden from a log line (shared with the reports, see `vicelink_report::privacy`).
pub use vicelink_report::mask_ips;

/// At most one line per period for a chatty event (0.21.0: key hints, radio seeks); the lines
/// skipped in between are counted into the next one that passes.
#[derive(Clone, Copy, Debug, Default)]
pub struct LineThrottle {
    last: Option<Instant>,
    skipped: u32,
}

impl LineThrottle {
    /// `Some(lines skipped since the last one)` when this line may be written.
    pub fn pass(&mut self, now: Instant, every: Duration) -> Option<u32> {
        if self.last.is_some_and(|t| now.saturating_duration_since(t) < every) {
            self.skipped = self.skipped.saturating_add(1);
            return None;
        }
        self.last = Some(now);
        Some(std::mem::take(&mut self.skipped))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn line_throttle_passes_one_line_per_period_and_counts_the_rest() {
        let mut t = LineThrottle::default();
        let t0 = Instant::now();
        let every = Duration::from_secs(60);
        assert_eq!(t.pass(t0, every), Some(0));
        assert_eq!(t.pass(t0 + Duration::from_secs(1), every), None);
        assert_eq!(t.pass(t0 + Duration::from_secs(59), every), None);
        assert_eq!(t.pass(t0 + every, every), Some(2));
        assert_eq!(t.pass(t0 + every * 3, every), Some(0));
    }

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

    #[test]
    fn each_start_keeps_the_earlier_runs() {
        let dir = tempdir().expect("tempdir");
        let log_path = dir.path().join("ViceLink.log");
        for run in 1..=7 {
            let log = LogHandle::start(log_path.clone(), dir.path().join("profile.log"));
            log.important(format!("run {run}"));
            log.shutdown();
        }
        let read = |name: &str| std::fs::read_to_string(dir.path().join(name)).unwrap_or_default();
        assert!(read("ViceLink.log").contains("run 7") && !read("ViceLink.log").contains("run 6"));
        assert!(read("ViceLink.1.log").contains("run 6"));
        assert!(read("ViceLink.5.log").contains("run 2"));
        assert!(!dir.path().join("ViceLink.6.log").exists());
    }

    #[test]
    fn coop_logs_past_the_newest_ten_are_deleted() {
        let dir = tempdir().expect("tempdir");
        for i in 0..12 {
            std::fs::write(dir.path().join(format!("ViceLink-coop-2026-12-{:02}_10-00-00.log", i + 1)), "x").unwrap();
        }
        prune_coop_logs(&dir.path().join("ViceLink.log"), 10);
        assert!(!dir.path().join("ViceLink-coop-2026-12-02_10-00-00.log").exists());
        assert!(dir.path().join("ViceLink-coop-2026-12-03_10-00-00.log").exists());
    }

    #[test]
    fn written_lines_hide_addresses_and_fold_repeats() {
        let dir = tempdir().expect("tempdir");
        let log_path = dir.path().join("ViceLink.log");
        let log = LogHandle::start(log_path.clone(), dir.path().join("profile.log"));
        log.info("connecting to 203.0.113.5:27460");
        for _ in 0..5 {
            log.warn("model not loaded");
        }
        log.info("next");
        log.shutdown();
        let text = std::fs::read_to_string(&log_path).unwrap();
        assert!(text.contains("connecting to <ip>:27460") && !text.contains("203.0.113.5"), "{text}");
        assert_eq!(text.matches("model not loaded").count(), 1, "{text}");
        assert!(text.contains("(previous line repeated 4 more times in"), "{text}");
        assert!(text.contains("next"));
    }

    #[test]
    fn the_size_cap_keeps_warnings_and_says_so() {
        let mut gate = LineGate { repeats: RepeatCollapse::default(), cap: SizeCap::new(200) };
        let now = Instant::now();
        let mut written = Vec::new();
        for i in 0..10 {
            written.extend(gate.lines(&format!("12:00:00.000 | INFO  | line {i} with some padding text\r\n"), false, now));
        }
        written.extend(gate.lines("12:00:00.000 | WARN  | still here\r\n", true, now));
        let all: String = written.iter().map(|(l, _)| l.as_str()).collect();
        assert!(all.contains("[VL-LOG-001] log cap reached"), "{all}");
        assert!(all.contains("still here"));
        assert!(!all.contains("line 9"));
    }
}
