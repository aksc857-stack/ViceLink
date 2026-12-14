// SPDX-License-Identifier: GPL-3.0-or-later
//! "Send logs to the Vice Link team" (About page) and `/sendlogs [note]` in chat: a private log
//! report (`.vlr`, see `vicelink-report`) in `mods\ViceLink\reports\`. Nothing is uploaded; the
//! player sends the file. Only the team's private key opens it.
//!
//! Inside (all cleaned of IPs, e-mails, home-folder names, passwords and tokens; player names
//! kept): the end of `ViceLink.log`, the newest co-op logs, the end of `profile.log`, the
//! settings as already written to the log (`MpConfig::to_log_string`) and the panics/errors seen
//! in the log. Never `account.dat`, friends, saved characters or any other file.

use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use vicelink_report::{Bundle, Meta, privacy};

use crate::logger::LogHandle;
use crate::toasts::{self, ToastKind};

/// Folder inside the data folder the reports are written to.
pub const REPORTS_DIR: &str = "reports";
/// The game build this version's offsets were verified on (not read from the game).
const GAME_BUILD: &str = "1.0.2.1 (supported build)";
const MAIN_LOG_TAIL: u64 = 8 * 1024 * 1024;
const COOP_LOGS: usize = 2;
const COOP_LOG_TAIL: u64 = 4 * 1024 * 1024;
const PROFILE_TAIL: u64 = 1024 * 1024;
/// Panic and error lines kept in `crash-summary.txt`.
const CRASH_LINES: usize = 40;

/// Makes a report off the calling thread and tells the player where it is (notification, chat
/// line and log). `settings` is `MpConfig::to_log_string()`.
pub fn start(data_dir: PathBuf, log_path: PathBuf, settings: String, note: String, log: LogHandle) {
    log.important("[report] making a log report for the Vice Link team");
    log.flush();
    let thread_log = log.clone();
    let spawned = std::thread::Builder::new().name("mp-report".into()).spawn(move || {
        let log = thread_log;
        // Let the log thread write what is queued (it flushes every 250 ms).
        std::thread::sleep(std::time::Duration::from_millis(400));
        let now = Instant::now();
        match make(&data_dir, &log_path, &settings, &note, unix_now()) {
            Ok(path) => {
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                log.important(format!("[report] saved {}", path.display()));
                toasts::push(ToastKind::Info, "Logs saved for the Vice Link team (see chat)", now);
                crate::chat::push_line(
                    "Vice Link",
                    &format!("Report saved: mods\\ViceLink\\{REPORTS_DIR}\\{name}. Only the Vice Link team can open it; send them the file. Nothing was uploaded."),
                    now,
                );
            }
            Err(e) => {
                log.warn(format!("[report] no report made: {e}"));
                toasts::push(ToastKind::Warn, format!("No report made: {e}"), now);
                crate::chat::push_line("Vice Link", &format!("No report made: {e}"), now);
            }
        }
    });
    if let Err(e) = spawned {
        log.warn(format!("[report] could not start: {e}"));
    }
}

fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Seals [`bundle`] with the team key and writes it to `<data_dir>\reports\`.
pub fn make(data_dir: &Path, log_path: &Path, settings: &str, note: &str, now: u64) -> Result<PathBuf, String> {
    let bytes = vicelink_report::seal_for_team(&bundle(data_dir, log_path, settings, note, now)).map_err(|e| e.to_string())?;
    let name = vicelink_report::file_name("ViceLink-report", vicelink_mp_server::logging::utc_parts(now));
    vicelink_report::write_new(&data_dir.join(REPORTS_DIR), &name, &bytes).map_err(|e| e.to_string())
}

/// The report's contents (cleaned by [`Bundle::add`]).
pub fn bundle(data_dir: &Path, log_path: &Path, settings: &str, note: &str, now: u64) -> Bundle {
    let mut b = Bundle::new(Meta {
        kind: "client".into(),
        version: vicelink_mp_proto::MP_VERSION.into(),
        build: format!("{} {} {}", if cfg!(debug_assertions) { "debug" } else { "release" }, std::env::consts::OS, std::env::consts::ARCH),
        game_build: GAME_BUILD.into(),
        created_unix: now,
        note: note.into(),
    });
    let main = privacy::tail_text(log_path, MAIN_LOG_TAIL).unwrap_or_else(|e| format!("[ViceLink.log not readable: {e}]\n"));
    let crashes: Vec<&str> = main.lines().filter(|l| l.contains("PANIC in thread") || l.contains("| ERROR |")).collect();
    let summary = if crashes.is_empty() {
        "No panics or errors in the part of ViceLink.log in this report.\n".to_owned()
    } else {
        crashes[crashes.len().saturating_sub(CRASH_LINES)..].join("\n") + "\n"
    };
    b.add("crash-summary.txt", &summary);
    b.add("ViceLink.log", &main);
    b.add("mp.ini", &privacy::redact_ini(settings, &[]));
    let mut coop: Vec<PathBuf> = std::fs::read_dir(data_dir)
        .map(|rd| {
            rd.flatten()
                .map(|e| e.path())
                .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("ViceLink-coop-")) && p.extension().is_some_and(|e| e == "log"))
                .collect()
        })
        .unwrap_or_default();
    // Names hold the date and time, so the last ones are the newest.
    coop.sort();
    for p in coop.iter().rev().take(COOP_LOGS) {
        if let Ok(text) = privacy::tail_text(p, COOP_LOG_TAIL) {
            b.add(&p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(), &text);
        }
    }
    if let Ok(text) = privacy::tail_text(&data_dir.join("profile.log"), PROFILE_TAIL) {
        b.add("profile.log", &text);
    }
    b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_report_is_cleaned_and_holds_only_the_logs() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let log = d.join("ViceLink.log");
        let home = ["C:", "Users", "Sam", "mods"].join("\\");
        std::fs::write(&log, format!("10:00:00.000 | INFO  | Data dir: {home}\r\n10:00:01.000 | INFO  | joining 203.0.113.9:27460 password=hunter2\r\n10:00:02.000 | ERROR | PANIC in thread 'mp-ui' at x.rs:1: boom\r\n")).unwrap();
        for t in ["2026-12-01_10-00-00", "2026-12-02_10-00-00", "2026-12-03_10-00-00"] {
            std::fs::write(d.join(format!("ViceLink-coop-{t}.log")), format!("coop {t} [2001:db8::5]:1\n")).unwrap();
        }
        std::fs::write(d.join("account.dat"), "TOKEN-SHOULD-NOT-LEAK").unwrap();
        let cfg = crate::config::MpConfig { join_password: "pw123".into(), server_password: "hostpw9".into(), last_server: "203.0.113.7:27460".into(), friend_key: 0xabcdef, player_name: "Sam".into(), ..Default::default() };
        let b = bundle(d, &log, &cfg.to_log_string(), "car vanished", 1_765_000_000);

        let (private, public) = ([5u8; 32], vicelink_report::public_key_of(&[5u8; 32]));
        let opened = vicelink_report::open(&vicelink_report::seal(&b, &public).unwrap(), &private).unwrap();
        let names: Vec<&str> = opened.files().iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["crash-summary.txt", "ViceLink.log", "mp.ini", "ViceLink-coop-2026-12-03_10-00-00.log", "ViceLink-coop-2026-12-02_10-00-00.log"]);
        let all: String = opened.files().iter().map(|(_, t)| t.as_str()).collect();
        for leak in ["TOKEN-SHOULD-NOT-LEAK", "hunter2", "pw123", "hostpw9", "203.0.113", "2001:db8", "abcdef", "\\Sam\\"] {
            assert!(!all.contains(leak), "{leak} leaked:\n{all}");
        }
        assert!(all.contains("player_name = Sam"), "player names stay:\n{all}");
        assert!(opened.files()[0].1.contains("PANIC in thread 'mp-ui'"));
        assert_eq!(opened.meta().kind, "client");
        assert_eq!(opened.meta().note, "car vanished");

        // With the team key the report is written, sealed: no secret is readable in the file.
        let path = make(d, &log, "", "", 1).unwrap();
        let raw = std::fs::read(&path).unwrap();
        assert!(!raw.windows(7).any(|w| w == b"hunter2"), "the saved report is sealed");
    }
}
