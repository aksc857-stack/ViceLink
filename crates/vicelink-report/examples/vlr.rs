// SPDX-License-Identifier: GPL-3.0-or-later
//! Vice Link team tool for `.vlr` reports. Not shipped to players.
//!
//! ```text
//! cargo run -p vicelink-report --example vlr -- keygen <folder outside the repository>
//! cargo run -p vicelink-report --example vlr -- pubkey <private key file>
//! cargo run -p vicelink-report --example vlr -- open <private key file> <report.vlr> [out folder]
//! ```

use std::path::{Path, PathBuf};
use std::process::exit;

use vicelink_report::{key_from_hex, open, public_key_of, to_hex};

const KEY_FILE_NAME: &str = "vicelink-report.key";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    match a.as_slice() {
        ["keygen", dir] => keygen(Path::new(dir)),
        ["pubkey", key] => print_public(&public_key_of(&read_key(Path::new(key)))),
        ["open", key, report] => open_report(Path::new(key), Path::new(report), None),
        ["open", key, report, out] => open_report(Path::new(key), Path::new(report), Some(PathBuf::from(out))),
        _ => {
            eprintln!(
                "usage:\n  vlr keygen <folder outside the repository>\n  vlr pubkey <private key file>\n  vlr open <private key file> <report.vlr> [out folder]"
            );
            exit(2);
        }
    }
}

fn fail(msg: String) -> ! {
    eprintln!("error: {msg}");
    exit(1);
}

fn keygen(dir: &Path) {
    let (private, public) = vicelink_report::generate_keypair().unwrap_or_else(|e| fail(e.to_string()));
    let _ = std::fs::create_dir_all(dir);
    let path = dir.join(KEY_FILE_NAME);
    let body = format!(
        "# Vice Link report PRIVATE key. Anyone with this file can read every report.\n\
         # Keep it off the repository, back it up offline.\n{}\n",
        to_hex(&private)
    );
    // Never replaces a key: losing the old one would make every report made for it unreadable.
    vicelink_report::write_new(dir, KEY_FILE_NAME, body.as_bytes())
        .unwrap_or_else(|e| fail(format!("cannot write {}: {e} (an existing key is never replaced)", path.display())));
    println!("Private key written to {}", path.display());
    print_public(&public);
}

fn print_public(public: &[u8; 32]) {
    println!("Public key (hex): {}", to_hex(public));
    let bytes: Vec<String> = public.iter().map(|b| format!("0x{b:02x}")).collect();
    println!("Paste into crates/vicelink-report/src/lib.rs:\npub const TEAM_PUBLIC_KEY: [u8; 32] = [{}];", bytes.join(", "));
}

fn read_key(path: &Path) -> [u8; 32] {
    let text = std::fs::read_to_string(path).unwrap_or_else(|e| fail(format!("cannot read {}: {e}", path.display())));
    let hex = text.lines().map(str::trim).find(|l| !l.is_empty() && !l.starts_with('#')).unwrap_or("");
    key_from_hex(hex).unwrap_or_else(|| fail(format!("{} has no 64-digit hex key", path.display())))
}

fn open_report(key: &Path, report: &Path, out: Option<PathBuf>) {
    let private = read_key(key);
    let data = std::fs::read(report).unwrap_or_else(|e| fail(format!("cannot read {}: {e}", report.display())));
    let bundle = open(&data, &private).unwrap_or_else(|e| fail(e.to_string()));
    let out = out.unwrap_or_else(|| report.with_extension(""));
    std::fs::create_dir_all(&out).unwrap_or_else(|e| fail(format!("cannot create {}: {e}", out.display())));
    let m = bundle.meta();
    println!("{} report, Vice Link {} ({}), game {}, made at {} (unix)", m.kind, m.version, m.build, m.game_build, m.created_unix);
    println!("Note: {}", if m.note.is_empty() { "(none)" } else { &m.note });
    let meta = serde_json::to_string_pretty(m).unwrap_or_default();
    write(&out.join("report-meta.json"), meta.as_bytes());
    // Names were checked when opening (only A-Z a-z 0-9 . _ -), so they stay inside `out`.
    for (name, text) in bundle.files() {
        write(&out.join(name), text.as_bytes());
        println!("  {name} ({} bytes)", text.len());
    }
    println!("Written to {}", out.display());
}

fn write(path: &Path, bytes: &[u8]) {
    std::fs::write(path, bytes).unwrap_or_else(|e| fail(format!("cannot write {}: {e}", path.display())));
}
