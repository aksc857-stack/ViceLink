// SPDX-License-Identifier: GPL-3.0-or-later
//! `sendlogs [note]` on the dedicated server: a private log report (`.vlr`, see
//! `vicelink-report`) in `reports/` next to the INI. Nothing is uploaded.
//!
//! Inside: the newest daily logs (cleaned), `server.ini` without passwords, tokens or the tunnel
//! URL or owners, and only the NUMBER of entries in the server's own lists (players.txt, bans.txt,
//! economy.txt and the others it keeps). `server.id`, the lists' contents and anything else in
//! the folder never go in.

use std::path::{Path, PathBuf};

use vicelink_mp_proto::{MP_VERSION, PROTO_VERSION};
use vicelink_report::{Bundle, Meta, privacy};

use crate::logging::{unix_now, utc_parts};

/// Folder (next to the INI) the reports are written to.
pub const REPORTS_DIR: &str = "reports";
/// Newest daily logs put in a report.
const LOG_FILES: usize = 3;
/// Most of each log kept (its end).
const LOG_TAIL_BYTES: u64 = 5 * 1024 * 1024;
/// INI keys whose value is hidden besides password/secret/token ones: the named tunnel's address,
/// the machine path of cloudflared and the owners' account ids.
const HIDDEN_INI_KEYS: [&str; 4] = ["tunnel_url", "cloudflared", "owners", "owner"];

/// The console's `sendlogs [note]`: writes the report and returns what to tell the owner.
/// `files` are the server's own files (the INI first, then the lists and `server.id`).
pub fn sendlogs(data_dir: &Path, files: &[PathBuf], line: &str) -> Vec<String> {
    let note = line.trim().split_once(char::is_whitespace).map_or("", |(_, n)| n.trim());
    let now = unix_now();
    let bundle = bundle(data_dir, files, note, now);
    let written = vicelink_report::seal_for_team(&bundle)
        .map_err(|e| e.to_string())
        .and_then(|bytes| {
            let name = vicelink_report::file_name("ViceLink-server-report", utc_parts(now));
            vicelink_report::write_new(&data_dir.join(REPORTS_DIR), &name, &bytes).map_err(|e| e.to_string())
        });
    match written {
        Ok(path) => vec![
            format!("Report saved: {}", path.display()),
            "It is encrypted: only the Vice Link team can open it. Nothing was uploaded; send the file to the team yourself.".into(),
            "Inside: the last server logs (IP addresses, e-mails, passwords and tokens removed; player names kept), server.ini without its passwords, and how many entries the player, ban and money lists have.".into(),
        ],
        Err(e) => vec![format!("No report made: {e}")],
    }
}

/// The report's contents (cleaned by [`Bundle::add`]).
pub fn bundle(data_dir: &Path, files: &[PathBuf], note: &str, now: u64) -> Bundle {
    let mut b = Bundle::new(Meta {
        kind: "server".into(),
        version: MP_VERSION.into(),
        build: format!("{} {} {}", if cfg!(debug_assertions) { "debug" } else { "release" }, std::env::consts::OS, std::env::consts::ARCH),
        game_build: String::new(),
        created_unix: now,
        note: note.into(),
    });
    let mut info = format!("Vice Link server {MP_VERSION} (protocol {PROTO_VERSION})\n");
    for f in files {
        let name = f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if f.extension().is_some_and(|e| e.eq_ignore_ascii_case("ini")) {
            match std::fs::read_to_string(f) {
                Ok(text) => b.add("server.ini", &privacy::redact_ini(&text, &HIDDEN_INI_KEYS)),
                Err(e) => info.push_str(&format!("{name}: not readable ({e})\n")),
            }
        } else if name == crate::heartbeat::IDENTITY_FILE_NAME {
            // Its secret proves ownership of the server-list entry: only say whether it exists.
            info.push_str(&format!("{name}: {}\n", if f.is_file() { "present" } else { "absent" }));
        } else {
            match privacy::count_entries(f) {
                Some(n) => info.push_str(&format!("{name}: {n} entries\n")),
                None => info.push_str(&format!("{name}: absent\n")),
            }
        }
    }
    let mut logs: Vec<PathBuf> = std::fs::read_dir(data_dir.join("logs"))
        .map(|rd| {
            rd.flatten()
                .map(|e| e.path())
                .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("server-")) && p.extension().is_some_and(|e| e == "log"))
                .collect()
        })
        .unwrap_or_default();
    logs.sort();
    info.push_str(&format!("logs/: {} daily files, the newest {} are in this report\n", logs.len(), logs.len().min(LOG_FILES)));
    b.add("server-info.txt", &info);
    for p in logs.iter().rev().take(LOG_FILES) {
        if let Ok(text) = privacy::tail_text(p, LOG_TAIL_BYTES) {
            b.add(&p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(), &text);
        }
    }
    b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_report_holds_counts_not_contents_and_no_secrets() {
        let dir = std::env::temp_dir().join(format!("vl_srv_report_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("logs")).unwrap();
        let ini = dir.join("server.ini");
        std::fs::write(&ini, "name = Test\npassword = joinme\nadmin_password = Adm1n!pass\n[network]\ntunnel_token = eyJtok\ntunnel_url = https://mine.example.org\nowners = fluxer:4242\n").unwrap();
        std::fs::write(dir.join("players.txt"), "17 Bob acct-1\n18 Ann acct-2\n").unwrap();
        std::fs::write(dir.join("bans.txt"), "# bans\n203.0.113.50\n").unwrap();
        std::fs::write(dir.join("server.id"), "server_id = abcd\nsecret = topsecretvalue\n").unwrap();
        for d in 1..=4 {
            std::fs::write(dir.join("logs").join(format!("server-2026-12-0{d}.log")), format!("day {d}: Bob joined from 198.51.100.{d}:27460\n")).unwrap();
        }
        let files = [ini, dir.join("bans.txt"), dir.join("economy.txt"), dir.join("players.txt"), dir.join("server.id")];
        let b = bundle(&dir, &files, "lag at 20 players, pw=x", 1_765_000_000);

        let (private, public) = ([9u8; 32], vicelink_report::public_key_of(&[9u8; 32]));
        let opened = vicelink_report::open(&vicelink_report::seal(&b, &public).unwrap(), &private).unwrap();
        let all: String = opened.files().iter().map(|(n, t)| format!("== {n}\n{t}")).collect();
        for leak in ["joinme", "Adm1n!pass", "eyJtok", "mine.example.org", "4242", "topsecretvalue", "abcd", "acct-1", "203.0.113.50", "198.51.100", "day 1"] {
            assert!(!all.contains(leak), "{leak} leaked:\n{all}");
        }
        for want in ["players.txt: 2 entries", "bans.txt: 1 entries", "economy.txt: absent", "server.id: present", "== server-2026-12-04.log", "day 2: Bob joined from <ip>:27460", "password = <set>"] {
            assert!(all.contains(want), "{want} missing:\n{all}");
        }
        assert_eq!(opened.meta().kind, "server");
        assert_eq!(opened.meta().note, "lag at 20 players, pw=x");

        // With the team key the report is written, sealed: no secret is readable in the file.
        let reply = sendlogs(&dir, &files, "sendlogs it broke");
        assert!(reply[0].starts_with("Report saved: "), "{reply:?}");
        let made: Vec<_> = std::fs::read_dir(dir.join(REPORTS_DIR)).unwrap().flatten().collect();
        assert_eq!(made.len(), 1);
        let raw = std::fs::read(made[0].path()).unwrap();
        assert!(!raw.windows(6).any(|w| w == b"joinme"), "the saved report is sealed");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
