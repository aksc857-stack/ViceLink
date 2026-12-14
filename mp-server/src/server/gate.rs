// SPDX-License-Identifier: GPL-3.0-or-later
//! The join gate (0.20.0): server rules and server-account sign-in.
//!
//! A player who joins a server with rules (`rules.txt` next to `server.ini`) or its own accounts
//! (`server_accounts = true`) is held until they sign in (accounts first) and press "I agree"
//! on the rules. While held, nothing they send reaches the world: no state, pose, car, voice,
//! people or events is relayed or used, and of their chat only `/rules`, `/account`, `/auth`,
//! `/help` and `/whoami` are answered. Nobody else sees them in the world. A player still held
//! after [`GATE_TIMEOUT`] is kicked with the reason "rules not accepted" (or "not signed in").
//!
//! Rules are kept in `rules.txt` rather than a `server.ini` key: they are several lines in any
//! language and may contain `;` (a comment in `server.ini`), and the owner can edit them in any
//! text editor (`rules reload`) or live from the console. Their version is the first 16 hex
//! digits of the SHA-256 of the text; the version a player agreed to is kept in `players.txt`
//! (or for this visit only, while the player has no saved key yet). Agreeing again is asked
//! on the next join after a change; players online at the change are told.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use vicelink_mp_proto::caps;

use super::{CONSOLE_ID, Datagram, Server};
use crate::session_events::{MAX_RULES_PARTS, encode_gate_done, encode_rules, perm, rules_lines};

/// How long a joining player may take to sign in, or to read and agree to the rules.
pub const GATE_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// Most bytes of rules text.
pub const MAX_RULES_BYTES: usize = 4000;
/// Kick reasons.
pub const RULES_NOT_ACCEPTED: &str = "rules not accepted";
pub const NOT_SIGNED_IN: &str = "not signed in to a server account";

/// What a held player still has to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Account,
    Rules,
}

/// A held player: the step and since when (the timeout counts per step).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hold {
    pub stage: Stage,
    pub since: Instant,
}

/// Rules text as kept: no control characters but line breaks, no trailing spaces, no blank
/// lines at either end, `\r\n` as `\n`, no byte-order mark.
pub fn clean_rules(raw: &str) -> String {
    let raw = raw.trim_start_matches('\u{FEFF}');
    let lines: Vec<String> = raw
        .lines()
        .map(|l| l.chars().map(|c| if c == '\t' { ' ' } else { c }).filter(|c| !c.is_control()).collect::<String>().trim_end().to_owned())
        .collect();
    lines.join("\n").trim_matches('\n').to_owned()
}

/// First 16 hex digits of the SHA-256 of the (clean) rules; empty for no rules.
pub fn rules_version(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    Sha256::digest(text.as_bytes()).iter().take(8).map(|b| format!("{b:02x}")).collect()
}

/// The server rules and where they are kept.
#[derive(Debug, Default)]
pub struct Rules {
    text: String,
    version: String,
    file: Option<PathBuf>,
}

impl Rules {
    /// Reads `rules.txt` (missing = no rules). Too long: cut, with a note to log.
    pub fn load(file: Option<PathBuf>) -> (Self, Option<String>) {
        let mut r = Self { file, ..Self::default() };
        let note = r.reload().err();
        (r, note)
    }

    /// Reads the file again; `Err` says what was wrong (the rules stay as read, cut if needed).
    pub fn reload(&mut self) -> Result<(), String> {
        let raw = match self.file.as_ref().map(std::fs::read_to_string) {
            None => String::new(),
            Some(Ok(t)) => t,
            Some(Err(e)) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Some(Err(e)) => return Err(format!("cannot read rules.txt: {e}")),
        };
        let mut text = clean_rules(&raw);
        let mut note = None;
        if text.len() > MAX_RULES_BYTES {
            let mut end = MAX_RULES_BYTES;
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            text.truncate(end);
            note = Some(format!("rules.txt is longer than {MAX_RULES_BYTES} bytes: only the start is shown"));
        }
        self.set_mem(text);
        if self.parts() > MAX_RULES_PARTS {
            note = Some(format!("rules.txt has more than {MAX_RULES_PARTS} lines (long lines count as several): only the first are shown"));
        }
        note.map_or(Ok(()), Err)
    }

    fn set_mem(&mut self, text: String) {
        self.version = rules_version(&text);
        self.text = text;
    }

    /// Lines as sent (long lines wrapped).
    fn parts(&self) -> usize {
        rules_lines(&self.text).len()
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn version(&self) -> &str {
        &self.version
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Replaces the rules and saves them (nothing changes when saving fails or it is too long).
    pub fn set(&mut self, text: &str) -> Result<(), String> {
        let text = clean_rules(text);
        if text.len() > MAX_RULES_BYTES {
            return Err(format!("Not changed: the rules would be longer than {MAX_RULES_BYTES} bytes"));
        }
        if rules_lines(&text).len() > MAX_RULES_PARTS {
            return Err(format!("Not changed: more than {MAX_RULES_PARTS} lines"));
        }
        if let Some(f) = &self.file {
            let mut bytes = text.clone().into_bytes();
            if !bytes.is_empty() {
                bytes.push(b'\n');
            }
            crate::fsutil::write_atomic(f, &bytes).map_err(|e| format!("Not changed: could not save rules.txt ({e})"))?;
        }
        self.set_mem(text);
        Ok(())
    }
}

impl Server {
    /// Whether this server holds joining players at all (and so needs [`caps::SERVER_GATE`]).
    pub(super) fn gate_on(&self) -> bool {
        self.cfg.server_accounts || !self.rules.is_empty()
    }

    /// Whether the client at `idx` is held.
    pub(super) fn held(&self, idx: usize) -> bool {
        self.clients.get(idx).is_some_and(|c| c.hold.is_some())
    }

    /// Moves player `id` on: to the account form, to the rules, or into the world. Called on
    /// join, after signing in, after `/auth`, after agreeing, and when the rules change.
    pub(super) fn gate_next(&mut self, id: u16, now: Instant) -> Vec<Datagram> {
        let Some(i) = self.clients.iter().position(|c| c.id == id) else { return Vec::new() };
        if self.clients[i].is_host {
            return Vec::new();
        }
        let stage_now = self.clients[i].hold.map(|h| h.stage);
        if self.cfg.server_accounts && self.server_account_of(id).is_none() {
            if stage_now == Some(Stage::Account) {
                return Vec::new();
            }
            self.clients[i].hold = Some(Hold { stage: Stage::Account, since: now });
            self.cfg.logger.info(format!("[gate] {} (id={id}) waits to sign in to a server account", self.clients[i].name));
            return self.account_prompt(id, "", now);
        }
        let version = self.rules.version().to_owned();
        if !version.is_empty() {
            let key = self.clients[i].number_key.clone();
            let stored = key.as_deref().and_then(|k| self.players.rules_of(k)).map(str::to_owned);
            let agreed = stored.as_deref() == Some(version.as_str()) || self.clients[i].rules_agreed.as_deref() == Some(version.as_str());
            if !agreed {
                if stage_now == Some(Stage::Rules) {
                    return Vec::new();
                }
                self.clients[i].hold = Some(Hold { stage: Stage::Rules, since: now });
                self.cfg.logger.info(format!("[gate] {} (id={id}) is shown the rules (version {version})", self.clients[i].name));
                return self.send_rules(id, now);
            }
            // Agreed this visit before the key was known: keep it with the key now.
            if let Some(k) = key.filter(|_| stored.as_deref() != Some(version.as_str())) {
                self.players.set_rules(&k, &version);
                if let Some(e) = self.players.save_error.take() {
                    self.cfg.logger.warn(format!("[players] {e}"));
                }
            }
        }
        if self.clients[i].hold.take().is_none() {
            return Vec::new();
        }
        self.cfg.logger.info(format!("[gate] {} (id={id}) may play now", self.clients[i].name));
        let mut out = self.send_event(id, 0, encode_gate_done(), now);
        out.extend(self.tell(id, "Welcome: have fun", now));
        out
    }

    /// The rules to `id` as `$VLMP:RL` lines.
    fn send_rules(&mut self, id: u16, now: Instant) -> Vec<Datagram> {
        let Some(i) = self.clients.iter().position(|c| c.id == id) else { return Vec::new() };
        for ev in encode_rules(self.rules.version(), self.rules.text()) {
            self.clients[i].reliable.enqueue(0, ev);
        }
        self.flush_reliable_for(i, now)
    }

    /// Kicks players held for longer than [`GATE_TIMEOUT`] (called from `tick`).
    pub(super) fn gate_tick(&mut self, now: Instant) -> Vec<Datagram> {
        let late: Vec<(u16, Stage)> = self
            .clients
            .iter()
            .filter_map(|c| c.hold.filter(|h| now.saturating_duration_since(h.since) >= GATE_TIMEOUT).map(|h| (c.id, h.stage)))
            .collect();
        let mut out = Vec::new();
        for (id, stage) in late {
            out.extend(self.kick(id, Some(if stage == Stage::Rules { RULES_NOT_ACCEPTED } else { NOT_SIGNED_IN }), now));
        }
        out
    }

    /// A HELLO's refusal text when this server holds players and the mod can't show the prompt.
    pub(super) fn gate_refusal(&self, negotiated_caps: u32) -> Option<String> {
        let need = caps::SERVER_GATE | caps::SERVER_EXTRAS;
        (self.gate_on() && negotiated_caps & need != need)
            .then(|| "This server has rules or its own accounts: update Vice Link to 0.20.0 or later to join".to_owned())
    }

    /// Commands a held player may use.
    pub(super) fn allowed_while_held(cmd: &str) -> bool {
        matches!(cmd, "/rules" | "/account" | "/auth" | "/help" | "/?" | "/whoami")
    }

    /// `/rules`, `/rules accept <version>`, and for the `rules` (`edit_rules`) permission
    /// `/rules add <line>`, `/rules remove <n>`, `/rules clear`, `/rules reload`.
    pub(super) fn rules_command(&mut self, sender: u16, rest: &str, now: Instant) -> Vec<Datagram> {
        let (sub, arg) = rest.split_once(char::is_whitespace).map_or((rest.trim(), ""), |(a, b)| (a, b.trim()));
        let sub = sub.to_ascii_lowercase();
        match sub.as_str() {
            "" | "show" => {
                if self.rules.is_empty() {
                    return self.tell(sender, "This server has no rules", now);
                }
                // Staff who edit them see line numbers (for `rules remove <n>`); players see the text.
                let numbered = self.perms_of(sender) & perm::RULES != 0;
                let lines: Vec<String> = self
                    .rules
                    .text()
                    .lines()
                    .enumerate()
                    .filter(|(_, l)| numbered || !l.trim().is_empty())
                    .map(|(n, l)| if numbered { format!("{}: {l}", n + 1) } else { l.to_owned() })
                    .collect();
                let mut out = self.tell(sender, "Server rules:", now);
                for l in lines {
                    out.extend(self.tell(sender, &l, now));
                }
                out
            }
            "accept" | "agree" => {
                let Some(i) = self.clients.iter().position(|c| c.id == sender) else { return Vec::new() };
                if self.rules.is_empty() {
                    return self.gate_next(sender, now);
                }
                if arg != self.rules.version() {
                    // The rules changed while they read: show the new ones.
                    let mut out = self.tell(sender, "The rules just changed: read them again", now);
                    if self.clients[i].hold.is_some_and(|h| h.stage == Stage::Rules) {
                        out.extend(self.send_rules(sender, now));
                    }
                    return out;
                }
                self.clients[i].rules_agreed = Some(self.rules.version().to_owned());
                let name = self.clients[i].name.clone();
                self.cfg.logger.info(format!("[gate] {name} (id={sender}) agreed to the rules (version {})", self.rules.version()));
                self.gate_next(sender, now)
            }
            "add" | "remove" | "clear" | "reload" => {
                if self.perms_of(sender) & perm::RULES == 0 {
                    return self.tell(sender, "You can't change the rules (needs the rules permission)", now);
                }
                self.rules_edit(sender, &sub, arg, now)
            }
            _ => self.tell(sender, "Usage: /rules | /rules add <line> | /rules remove <number> | /rules clear | /rules reload", now),
        }
    }

    fn rules_edit(&mut self, sender: u16, sub: &str, arg: &str, now: Instant) -> Vec<Datagram> {
        let before = self.rules.version().to_owned();
        let result = match sub {
            "add" if arg.is_empty() => Err("Usage: rules add <line>".to_owned()),
            "add" => {
                let text = if self.rules.is_empty() { arg.to_owned() } else { format!("{}\n{arg}", self.rules.text()) };
                self.rules.set(&text).map(|()| format!("Added as rule line {}", self.rules.text().lines().count()))
            }
            "remove" => {
                let lines: Vec<&str> = self.rules.text().lines().collect();
                match arg.parse::<usize>().ok().filter(|n| (1..=lines.len()).contains(n)) {
                    Some(n) => {
                        let text: Vec<&str> = lines.iter().enumerate().filter(|(i, _)| i + 1 != n).map(|(_, l)| *l).collect();
                        self.rules.set(&text.join("\n")).map(|()| format!("Removed rule line {n}"))
                    }
                    None => Err(format!("Usage: rules remove <1 to {}>", lines.len())),
                }
            }
            "clear" => self.rules.set("").map(|()| "Rules removed: players are no longer asked".to_owned()),
            _ => match self.rules.reload() {
                Ok(()) => Ok(format!("rules.txt read again ({} lines)", self.rules.text().lines().count())),
                Err(e) => {
                    self.cfg.logger.warn(format!("[gate] {e}"));
                    Ok(format!("rules.txt read again, but {e}"))
                }
            },
        };
        let line = match result {
            Ok(l) => l,
            Err(e) => return self.tell(sender, &e, now),
        };
        let mut out = self.tell(sender, &line, now);
        let after = self.rules.version().to_owned();
        if after == before {
            return out;
        }
        self.audit(sender, &format!("rules {sub}"), "", &format!("version {after}"), None);
        // Held players see the new rules now (or go in, when there are none any more); the rest
        // are told, and agree on their next join.
        let ids: Vec<(u16, bool)> = self.clients.iter().map(|c| (c.id, c.hold.is_some_and(|h| h.stage == Stage::Rules))).collect();
        for (id, reading) in ids {
            if reading {
                if let Some(c) = self.clients.iter_mut().find(|c| c.id == id) {
                    c.hold = None;
                }
                out.extend(self.gate_next(id, now));
            } else if id != CONSOLE_ID && !after.is_empty() {
                out.extend(self.tell(id, "The server rules changed: type /rules to read them (you agree to them on your next join)", now));
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_text_is_cleaned_versioned_and_bounded() {
        assert_eq!(clean_rules("\u{FEFF}\r\n 1. Be nice \t\r\n2. No\x07 cheats\r\n\r\n"), " 1. Be nice\n2. No cheats");
        assert_eq!(rules_version(""), "");
        let v = rules_version("1. Be nice");
        assert_eq!(v.len(), 16);
        assert_ne!(v, rules_version("1. Be nice!"));
        let dir = std::env::temp_dir().join(format!("g2mp_rules_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let f = dir.join("rules.txt");
        let _ = std::fs::remove_file(&f);
        let (mut r, note) = Rules::load(Some(f.clone()));
        assert!(r.is_empty() && note.is_none(), "no file = no rules");
        r.set("1. Be nice\n٢. لا غش").unwrap();
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "1. Be nice\n٢. لا غش\n");
        let (back, _) = Rules::load(Some(f.clone()));
        assert_eq!((back.text(), back.version()), (r.text(), r.version()));
        assert!(r.set(&"x".repeat(MAX_RULES_BYTES + 1)).is_err());
        assert_eq!(r.text(), "1. Be nice\n٢. لا غش", "unchanged after a refusal");
        std::fs::write(&f, "y".repeat(MAX_RULES_BYTES + 50)).unwrap();
        let (cut, note) = Rules::load(Some(f));
        assert_eq!(cut.text().len(), MAX_RULES_BYTES);
        assert!(note.unwrap().contains("longer than"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
