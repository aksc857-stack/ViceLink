// SPDX-License-Identifier: GPL-3.0-or-later
//! The privacy pass every report text goes through: IP addresses, e-mail addresses, the user
//! name inside home-folder paths, and values of password/secret/token settings are replaced.
//! Player names stay: they are needed to follow a session in the log.

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// Setting names whose value is never kept (matched inside the key, any case).
const SECRET_WORDS: [&str; 6] = ["password", "passwd", "secret", "token", "private", "ticket"];
/// Words in free text whose `= value` / `: value` is hidden.
const SECRET_LINE_WORDS: [&str; 7] = ["password", "passwd", "secret", "token", "api_key", "apikey", "private_key"];
/// Chat commands whose argument is a secret.
const SECRET_COMMANDS: [&str; 2] = ["/login", "/auth"];
const HIDDEN: &str = "<hidden>";

/// Every line of `text` through [`scrub_line`]; line breaks are kept.
pub fn scrub_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        let body = line.trim_end_matches(['\r', '\n']);
        out.push_str(&scrub_line(body));
        out.push_str(&line[body.len()..]);
    }
    out
}

/// One line with IPs, e-mails, home-folder user names and secret values hidden.
pub fn scrub_line(line: &str) -> String {
    mask_secrets(&mask_home_dirs(&mask_emails(&mask_ips(line))))
}

/// One implementation for logs and reports, in `vicelink-diag`.
pub use vicelink_diag::text::{mask_home_dirs, mask_ips};

/// An e-mail address (`name` at `example.com`) becomes `<email>`.
pub fn mask_emails(line: &str) -> String {
    let b = line.as_bytes();
    let local = |c: u8| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'%' | b'+' | b'-');
    let domain = |c: u8| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-');
    let mut out = String::with_capacity(line.len());
    let mut copied = 0;
    for (at, _) in line.match_indices('@') {
        if at < copied {
            continue;
        }
        let mut l = at;
        while l > copied && local(b[l - 1]) {
            l -= 1;
        }
        let mut r = at + 1;
        while r < b.len() && domain(b[r]) {
            r += 1;
        }
        let host = line[at + 1..r].trim_end_matches(['.', '-']);
        let tld = host.rsplit_once('.').map_or("", |(_, t)| t);
        if l < at && tld.len() >= 2 && tld.bytes().all(|c| c.is_ascii_alphabetic()) {
            out.push_str(&line[copied..l]);
            out.push_str("<email>");
            copied = at + 1 + host.len();
        }
    }
    out.push_str(&line[copied..]);
    out
}

/// `password = x`, `token: x`, `"secret":"x"`, `/login x` and `/auth x` keep the word and hide
/// the value.
pub fn mask_secrets(line: &str) -> String {
    let lower = line.to_ascii_lowercase();
    let b = line.as_bytes();
    // (value start, value end) pairs to hide.
    let mut hide: Vec<(usize, usize)> = Vec::new();
    let value_end = |mut j: usize, quoted: bool| {
        while j < b.len() && if quoted { b[j] != b'"' } else { !b[j].is_ascii_whitespace() && !matches!(b[j], b',' | b';' | b'&' | b'"') } {
            j += 1;
        }
        j
    };
    for word in SECRET_LINE_WORDS {
        for (at, _) in lower.match_indices(word) {
            let mut j = at + word.len();
            // Rest of a longer key (`password_hash`), a closing quote, then `=` or `:`.
            while j < b.len() && (b[j].is_ascii_alphanumeric() || b[j] == b'_') {
                j += 1;
            }
            if b.get(j) == Some(&b'"') {
                j += 1;
            }
            while j < b.len() && b[j] == b' ' {
                j += 1;
            }
            if !matches!(b.get(j), Some(b'=' | b':')) {
                continue;
            }
            j += 1;
            while j < b.len() && b[j] == b' ' {
                j += 1;
            }
            let quoted = b.get(j) == Some(&b'"');
            let start = j + usize::from(quoted);
            let end = value_end(start, quoted);
            // `<set>`, `<hidden>`, `<ip>`: already a placeholder.
            if end > start && b[start] != b'<' {
                hide.push((start, end));
            }
        }
    }
    for cmd in SECRET_COMMANDS {
        for (at, _) in lower.match_indices(cmd) {
            let mut j = at + cmd.len();
            if b.get(j) != Some(&b' ') {
                continue;
            }
            while j < b.len() && b[j] == b' ' {
                j += 1;
            }
            let end = value_end(j, false);
            if end > j {
                hide.push((j, end));
            }
        }
    }
    if hide.is_empty() {
        return line.to_owned();
    }
    hide.sort_unstable();
    let mut out = String::with_capacity(line.len());
    let mut copied = 0;
    for (s, e) in hide {
        if s < copied {
            continue;
        }
        out.push_str(&line[copied..s]);
        out.push_str(HIDDEN);
        copied = e;
    }
    out.push_str(&line[copied..]);
    out
}

/// An INI file for a report: comments and blank lines dropped, `[sections]` kept, and the value
/// of any key naming a password/secret/token/private/ticket, or listed in `hide`, replaced by
/// `<set>` or `<empty>`. The rest then goes through [`scrub_text`].
pub fn redact_ini(text: &str, hide: &[&str]) -> String {
    let mut out = String::with_capacity(text.len());
    for line in text.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with(';') || t.starts_with('#') {
            continue;
        }
        match t.split_once('=') {
            Some((k, v)) => {
                let key = k.trim().to_ascii_lowercase();
                if SECRET_WORDS.iter().any(|w| key.contains(w)) || hide.iter().any(|h| key == h.to_ascii_lowercase()) {
                    let v = v.split(';').next().unwrap_or("").trim();
                    out.push_str(&format!("{} = {}", k.trim(), if v.is_empty() { "<empty>" } else { "<set>" }));
                } else {
                    out.push_str(t);
                }
            }
            None => out.push_str(t),
        }
        out.push('\n');
    }
    scrub_text(&out)
}

/// The last `max_bytes` of a text file, starting at a whole line, with a note when the start was
/// left out (logs can be very large).
pub fn tail_text(path: &Path, max_bytes: u64) -> std::io::Result<String> {
    let mut f = std::fs::File::open(path)?;
    let len = f.metadata()?.len();
    let cut = len > max_bytes;
    if cut {
        f.seek(SeekFrom::Start(len - max_bytes))?;
    }
    let mut buf = Vec::new();
    f.take(max_bytes).read_to_end(&mut buf)?;
    let text = String::from_utf8_lossy(&buf);
    if !cut {
        return Ok(text.into_owned());
    }
    let rest = text.split_once('\n').map_or("", |(_, r)| r);
    Ok(format!("[Vice Link report: the first {} MB of this log were left out]\n{rest}", (len - max_bytes).div_ceil(1024 * 1024)))
}

/// Entries in a list file (non-empty lines that are not `#`/`;` comments); `None` if unreadable.
pub fn count_entries(path: &Path) -> Option<usize> {
    let text = std::fs::read_to_string(path).ok()?;
    Some(text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#') && !l.starts_with(';')).count())
}
