// SPDX-License-Identifier: GPL-3.0-or-later
//! Server accounts (0.20.0, `server_accounts = true`): players register and sign in with a name
//! and password of this server only. Passwords are kept as Argon2id hashes with a random salt
//! (RustCrypto `argon2`) in `server_accounts.txt` next to `server.ini`, which never leaves the
//! server. A signed-in player's money, number and staff role are saved under `acct:<id>`, as
//! a verified Fluxer player's are under `fluxer:<sub>`.
//!
//! - Names: 3 to 24 of `A-Z a-z 0-9 _ -` (no look-alike letters), case ignored.
//! - Passwords: the strong-password rules of `admin_password` ([`password_weakness`]).
//! - Wrong passwords: the join-password limit ([`super::guard`]): 5 in 10 minutes from one
//!   address wait 15 minutes, then the player is kicked with that reason.
//! - Registrations: at most [`guard::MAX_TRIES`] per address in [`guard::WINDOW`], and
//!   [`MAX_ACCOUNTS`] in all.
//! - `account_approval`: `open`, `request` (staff `accounts approve <name>`) or `whitelist`
//!   (only names staff allowed first with `accounts allow <name>`).
//! - Hashing takes tens of milliseconds, so it runs on short worker threads, at most
//!   [`MAX_HASHING`] at once (more are refused with "busy, try again"); results are applied in
//!   `tick`, like the Fluxer ticket checks.
//! - Passwords only ever travel inside the encrypted session (protocol v5, asserted below) and
//!   are never logged or shown to staff.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Instant;

use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::{Algorithm, Argon2, Params, Version};

use super::{Datagram, Server, guard};
use crate::config::{AccountApproval, password_weakness};
use crate::logging::unix_now;
use crate::session_events::{encode_account_prompt, perm};

// Account passwords may only cross an encrypted connection. Protocol v5 seals every packet past
// the handshake (`secure.rs`): a plain HELLO or chat line never reaches the session logic.
const _: () = assert!(vicelink_mp_proto::PROTO_VERSION >= 5, "server accounts need the encrypted transport (protocol v5)");

/// Most accounts one server keeps.
pub const MAX_ACCOUNTS: usize = 100_000;
/// Hashing jobs running at once.
pub const MAX_HASHING: usize = 4;
/// Longest password accepted (hashing cost stays bounded).
pub const MAX_PASSWORD_BYTES: usize = 128;

/// The warning every account form shows.
pub const REUSE_WARNING: &str = "Use a password only for this server: its owner runs it, so never reuse one from anywhere else.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// Can sign in.
    Active,
    /// Registered, waits for staff to approve it (`account_approval = request`).
    Pending,
    /// Allowed by staff (whitelist), not registered yet: no password.
    Allowed,
}

impl State {
    fn word(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Pending => "pending",
            Self::Allowed => "allowed",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        match s {
            "active" => Some(Self::Active),
            "pending" => Some(Self::Pending),
            "allowed" => Some(Self::Allowed),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Account {
    pub id: u32,
    /// As registered (its lowercase form is the key).
    pub name: String,
    pub state: State,
    pub created: u64,
    /// Argon2id PHC string; empty for [`State::Allowed`].
    pub hash: String,
}

impl Account {
    /// The key their data is saved under.
    pub fn key(&self) -> String {
        format!("acct:{}", self.id)
    }
}

/// `acct:<number>` (a key the server itself made).
pub fn valid_key(s: &str) -> bool {
    s.strip_prefix("acct:").is_some_and(|n| !n.is_empty() && n.len() <= 10 && n.bytes().all(|b| b.is_ascii_digit()))
}

/// A name as it may be registered, or why not.
pub fn valid_name(name: &str) -> Result<&str, String> {
    let n = name.trim();
    let len_ok = (3..=24).contains(&n.len());
    if !len_ok || !n.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') {
        return Err("A name has 3 to 24 letters, numbers, _ or - (no spaces)".to_owned());
    }
    Ok(n)
}

/// A password as it may be set, or why not.
pub fn check_new_password(name: &str, pw: &str) -> Result<(), String> {
    if pw.len() > MAX_PASSWORD_BYTES {
        return Err(format!("The password is longer than {MAX_PASSWORD_BYTES} bytes"));
    }
    if let Some(why) = password_weakness(pw) {
        return Err(format!("Password too weak: {why}"));
    }
    if pw.to_lowercase().contains(&name.to_lowercase()) {
        return Err("Password too weak: it contains the account name".to_owned());
    }
    Ok(())
}

/// Argon2id with the OWASP minimum (19 MiB, 2 passes, 1 lane); tests use a cheap setting
/// (a hash keeps its own settings, so verifying works either way).
fn hasher() -> Argon2<'static> {
    #[cfg(not(test))]
    let params = Params::default();
    #[cfg(test)]
    let params = Params::new(1024, 1, 1, None).unwrap_or_default();
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
}

/// A new salted hash of `pw` (PHC string).
pub fn hash_password(pw: &str) -> Result<String, String> {
    let salt_bytes = vicelink_mp_proto::secure::random_array::<16>().map_err(|e| e.to_string())?;
    let salt = SaltString::encode_b64(&salt_bytes).map_err(|e| e.to_string())?;
    hasher().hash_password(pw.as_bytes(), &salt).map(|h| h.to_string()).map_err(|e| e.to_string())
}

/// Whether `pw` matches `hash`. A missing account checks a stand-in hash instead, so a wrong
/// name takes as long as a wrong password (names can't be found by timing).
pub fn verify_password(hash: Option<&str>, pw: &str) -> bool {
    static STAND_IN: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    let stand_in = STAND_IN.get_or_init(|| hash_password("stand-in, never matches: Zx9!").unwrap_or_default());
    let (h, real) = match hash {
        Some(h) if !h.is_empty() => (h, true),
        _ => (stand_in.as_str(), false),
    };
    let ok = PasswordHash::new(h).is_ok_and(|parsed| Argon2::default().verify_password(pw.as_bytes(), &parsed).is_ok());
    ok && real
}

#[derive(Default)]
pub struct AccountBook {
    by_name: BTreeMap<String, Account>,
    /// Next id; ids are never given twice (kept in the file), so a removed account's data
    /// never goes to someone new.
    next: u32,
    file: Option<PathBuf>,
    pub bad_lines: usize,
}

impl AccountBook {
    pub fn load(file: Option<PathBuf>) -> Self {
        let mut b = Self { file, next: 1, ..Self::default() };
        if let Some(text) = b.file.as_ref().and_then(|f| std::fs::read_to_string(f).ok()) {
            for line in text.lines().map(|l| l.trim_end_matches('\r')).filter(|l| !l.trim().is_empty() && !l.starts_with(';')) {
                if let Some(n) = line.strip_prefix("next\t").and_then(|n| n.trim().parse::<u32>().ok()) {
                    b.next = b.next.max(n);
                    continue;
                }
                match Self::parse_line(line) {
                    Some(a) => {
                        b.next = b.next.max(a.id.saturating_add(1));
                        b.by_name.insert(a.name.to_lowercase(), a);
                    }
                    None => b.bad_lines += 1,
                }
            }
        }
        b
    }

    /// `id  name  state  created  hash`, tab separated.
    fn parse_line(line: &str) -> Option<Account> {
        let f: Vec<&str> = line.split('\t').collect();
        let [id, name, state, created, hash] = f[..] else { return None };
        let state = State::parse(state)?;
        let hash_ok = if state == State::Allowed { hash.is_empty() } else { PasswordHash::new(hash).is_ok() };
        let a = Account { id: id.parse().ok().filter(|&i| i > 0)?, name: valid_name(name).ok()?.to_owned(), state, created: created.parse().ok()?, hash: hash.to_owned() };
        hash_ok.then_some(a)
    }

    pub fn len(&self) -> usize {
        self.by_name.len()
    }

    pub fn get(&self, name: &str) -> Option<&Account> {
        self.by_name.get(&name.trim().to_lowercase())
    }

    pub fn by_id(&self, id: u32) -> Option<&Account> {
        self.by_name.values().find(|a| a.id == id)
    }

    pub fn pending(&self) -> Vec<&Account> {
        self.by_name.values().filter(|a| a.state == State::Pending).collect()
    }

    pub fn count(&self, s: State) -> usize {
        self.by_name.values().filter(|a| a.state == s).count()
    }

    /// Adds or replaces the account under its name; a new one gets the next id. Saves.
    pub fn put(&mut self, mut a: Account) -> std::io::Result<Account> {
        let k = a.name.to_lowercase();
        match self.by_name.get(&k) {
            Some(old) => a.id = old.id,
            None => {
                a.id = self.next;
                self.next = self.next.saturating_add(1);
            }
        }
        let before = self.by_name.insert(k.clone(), a.clone());
        if let Err(e) = self.save() {
            match before {
                Some(b) => self.by_name.insert(k, b),
                None => self.by_name.remove(&k),
            };
            return Err(e);
        }
        Ok(a)
    }

    /// Removes an account (its id is not given again). Saves.
    pub fn remove(&mut self, name: &str) -> std::io::Result<Option<Account>> {
        let k = name.trim().to_lowercase();
        let Some(a) = self.by_name.remove(&k) else { return Ok(None) };
        if let Err(e) = self.save() {
            self.by_name.insert(k, a);
            return Err(e);
        }
        Ok(Some(a))
    }

    fn save(&self) -> std::io::Result<()> {
        let Some(f) = &self.file else { return Ok(()) };
        let mut text = String::from(
            "; Vice Link server accounts: id, name, state (active, pending, allowed), created (unix seconds), Argon2id hash.\n\
             ; Server only: never share this file. Remove a line to delete an account (its id is never given again).\n",
        );
        text.push_str(&format!("next\t{}\n", self.next));
        let mut rows: Vec<&Account> = self.by_name.values().collect();
        rows.sort_by_key(|a| a.id);
        for a in rows {
            text.push_str(&format!("{}\t{}\t{}\t{}\t{}\n", a.id, a.name, a.state.word(), a.created, a.hash));
        }
        crate::fsutil::write_atomic(f, text.as_bytes())
    }
}

/// What a hashing worker does.
enum Job {
    Login { hash: Option<String>, pw: String },
    Register { pw: String },
    Change { hash: String, old: String, new: String },
}

/// A finished job: who asked (player id, name at ask time), the account name, and the outcome.
struct Done {
    id: u16,
    asked_as: String,
    name: String,
    kind: Kind,
    result: Result<Option<String>, String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Login,
    Register,
    Change,
}

pub struct AccountWork {
    tx: Sender<Done>,
    rx: Receiver<Done>,
    busy: usize,
}

impl Default for AccountWork {
    fn default() -> Self {
        let (tx, rx) = channel();
        Self { tx, rx, busy: 0 }
    }
}

impl AccountWork {
    /// Starts `job` on its own thread; `false` when [`MAX_HASHING`] are running or no thread.
    fn start(&mut self, id: u16, asked_as: String, name: String, job: Job) -> bool {
        if self.busy >= MAX_HASHING {
            return false;
        }
        let tx = self.tx.clone();
        let kind = match job {
            Job::Login { .. } => Kind::Login,
            Job::Register { .. } => Kind::Register,
            Job::Change { .. } => Kind::Change,
        };
        // Ok(Some(hash)): a new hash to keep; Ok(None): the password matched; Err: why not.
        let run = move || {
            let result = match job {
                Job::Login { hash, pw } => {
                    if verify_password(hash.as_deref(), &pw) { Ok(None) } else { Err("Wrong name or password".to_owned()) }
                }
                Job::Register { pw } => hash_password(&pw).map(Some),
                Job::Change { hash, old, new } => {
                    if verify_password(Some(&hash), &old) { hash_password(&new).map(Some) } else { Err("The old password is wrong".to_owned()) }
                }
            };
            let _ = tx.send(Done { id, asked_as, name, kind, result });
        };
        if std::thread::Builder::new().name("mp-account-hash".into()).spawn(run).is_err() {
            return false;
        }
        self.busy += 1;
        true
    }
}

impl Server {
    /// A server-account key (`acct:<id>`) this player signed in to, if any.
    pub(super) fn server_account_of(&self, id: u16) -> Option<&str> {
        self.clients.iter().find(|c| c.id == id)?.account_id.as_deref().filter(|k| valid_key(k))
    }

    /// The account form again, with `note` and the reuse warning.
    pub(super) fn account_prompt(&mut self, id: u16, note: &str, now: Instant) -> Vec<Datagram> {
        let mode = match self.cfg.account_approval {
            AccountApproval::Open => "",
            AccountApproval::Request => " New accounts wait for staff to approve them.",
            AccountApproval::Whitelist => " Only names the staff allowed can register.",
        };
        let note = if note.is_empty() { format!("Sign in or make an account of this server.{mode}") } else { note.to_owned() };
        let mut out = self.send_event(id, 0, encode_account_prompt(&note), now);
        out.extend(self.tell(id, REUSE_WARNING, now));
        out
    }

    /// `/account login <name> <password>`, `/account register <name> <password>`,
    /// `/account password <old> <new>`. Sent by the mod's account form; never echoed or logged.
    pub(super) fn account_command(&mut self, sender: u16, rest: &str, now: Instant) -> Vec<Datagram> {
        if !self.cfg.server_accounts {
            return self.tell(sender, "This server has no server accounts", now);
        }
        let Some(c) = self.clients.iter().find(|c| c.id == sender) else { return Vec::new() };
        let (me, ip) = (c.name.clone(), c.addr.ip());
        let mut w = rest.split_whitespace();
        let (sub, a, b) = (w.next().unwrap_or("").to_ascii_lowercase(), w.next().unwrap_or(""), w.next().unwrap_or(""));
        if w.next().is_some() {
            return self.account_prompt(sender, "Names and passwords have no spaces", now);
        }
        let signed_in = self.server_account_of(sender).is_some();
        match sub.as_str() {
            "login" | "register" if signed_in => self.tell(sender, "You are already signed in", now),
            "login" | "register" if a.is_empty() || b.is_empty() => self.account_prompt(sender, "Type a name and a password", now),
            "login" => {
                let keys = guard::try_keys(ip, &me);
                if let Some(wait) = self.acct_tries.locked(&keys, now) {
                    return self.kick(sender, Some(&format!("Too many wrong passwords: try again in {}", guard::wait_text(wait))), now);
                }
                // An allowed name with no password yet, or no account: the stand-in hash.
                let hash = self.accounts.get(a).map(|x| x.hash.clone()).filter(|h| !h.is_empty());
                let job = Job::Login { hash, pw: b.to_owned() };
                if !self.acct_work.start(sender, me, a.to_owned(), job) {
                    return self.account_prompt(sender, "The server is busy: try again in a moment", now);
                }
                Vec::new()
            }
            "register" => {
                let name = match valid_name(a) {
                    Ok(n) => n.to_owned(),
                    Err(e) => return self.account_prompt(sender, &e, now),
                };
                if let Err(e) = check_new_password(&name, b) {
                    return self.account_prompt(sender, &e, now);
                }
                let existing = self.accounts.get(&name).map(|x| x.state);
                let allowed = existing == Some(State::Allowed);
                if existing.is_some() && !allowed {
                    return self.account_prompt(sender, "That name is taken: pick another, or sign in", now);
                }
                if self.cfg.account_approval == AccountApproval::Whitelist && !allowed {
                    return self.account_prompt(sender, "This server only takes names its staff allowed: ask them to allow yours", now);
                }
                if existing.is_none() && self.accounts.len() >= MAX_ACCOUNTS {
                    return self.account_prompt(sender, "This server has no room for more accounts", now);
                }
                let keys = guard::try_keys(ip, &me);
                if let Some(wait) = self.register_tries.locked(&keys, now) {
                    return self.account_prompt(sender, &format!("Too many new accounts from here: try again in {}", guard::wait_text(wait)), now);
                }
                if !self.acct_work.start(sender, me, name, Job::Register { pw: b.to_owned() }) {
                    return self.account_prompt(sender, "The server is busy: try again in a moment", now);
                }
                // Every registration counts, so one address makes at most 5 per 10 minutes.
                self.register_tries.fail(&keys, now);
                Vec::new()
            }
            "password" => {
                let Some(key) = self.server_account_of(sender).map(str::to_owned) else {
                    return self.tell(sender, "Sign in first", now);
                };
                let Some(acct) = key[5..].parse::<u32>().ok().and_then(|n| self.accounts.by_id(n)).cloned() else {
                    return self.tell(sender, "Your account was removed", now);
                };
                if a.is_empty() || b.is_empty() {
                    return self.tell(sender, "Usage: /account password <old> <new>", now);
                }
                if let Err(e) = check_new_password(&acct.name, b) {
                    return self.tell(sender, &e, now);
                }
                let job = Job::Change { hash: acct.hash, old: a.to_owned(), new: b.to_owned() };
                if !self.acct_work.start(sender, me, acct.name, job) {
                    return self.tell(sender, "The server is busy: try again in a moment", now);
                }
                Vec::new()
            }
            _ => self.account_prompt(sender, "", now),
        }
    }

    /// Applies finished hashing jobs (called from `tick`).
    pub(super) fn finish_account_work(&mut self, now: Instant) -> Vec<Datagram> {
        let mut out = Vec::new();
        while let Ok(d) = self.acct_work.rx.try_recv() {
            self.acct_work.busy = self.acct_work.busy.saturating_sub(1);
            // The id may belong to someone else by now: only the same player gets it.
            let Some(c) = self.clients.iter().find(|c| c.id == d.id && c.name == d.asked_as) else { continue };
            let keys = guard::try_keys(c.addr.ip(), &c.name);
            match (d.kind, d.result) {
                (Kind::Login, Ok(_)) => {
                    let Some(acct) = self.accounts.get(&d.name).cloned() else { continue };
                    self.acct_tries.success(&keys);
                    out.extend(self.account_signed_in(d.id, &acct, now));
                }
                (Kind::Login, Err(e)) => {
                    let who = d.asked_as.clone();
                    if self.acct_tries.fail(&keys, now) {
                        self.cfg.logger.warn(format!(
                            "[security] {} wrong account passwords from <ip> as '{who}': that address waits {}",
                            guard::MAX_TRIES,
                            guard::wait_text(guard::LOCKOUT)
                        ));
                    }
                    self.cfg.logger.info(format!("[accounts] {who} (id={}): wrong account name or password", d.id));
                    match self.acct_tries.locked(&keys, now) {
                        Some(wait) => out.extend(self.kick(d.id, Some(&format!("Too many wrong passwords: try again in {}", guard::wait_text(wait))), now)),
                        None => out.extend(self.account_prompt(d.id, &e, now)),
                    }
                }
                (Kind::Register, Ok(Some(hash))) => out.extend(self.account_registered(d.id, &d.name, hash, now)),
                (Kind::Change, Ok(Some(hash))) => {
                    let line = match self.accounts.get(&d.name).cloned() {
                        Some(mut a) => {
                            a.hash = hash;
                            match self.accounts.put(a) {
                                Ok(_) => {
                                    self.cfg.logger.info(format!("[accounts] {} changed their password", d.name));
                                    "Password changed".to_owned()
                                }
                                Err(e) => format!("Not changed: the server could not save it ({e})"),
                            }
                        }
                        None => "Your account was removed".to_owned(),
                    };
                    out.extend(self.tell(d.id, &line, now));
                }
                (Kind::Change, Err(e)) => out.extend(self.tell(d.id, &e, now)),
                (_, Ok(None)) | (Kind::Register, Err(_)) => {
                    out.extend(self.account_prompt(d.id, "Something went wrong on the server: try again", now));
                }
            }
        }
        out
    }

    fn account_registered(&mut self, id: u16, name: &str, hash: String, now: Instant) -> Vec<Datagram> {
        let existing = self.accounts.get(name).map(|a| a.state);
        if existing.is_some_and(|s| s != State::Allowed) {
            return self.account_prompt(id, "That name was just taken: pick another", now);
        }
        let state = if self.cfg.account_approval == AccountApproval::Request { State::Pending } else { State::Active };
        let acct = Account { id: 0, name: name.to_owned(), state, created: unix_now(), hash };
        let acct = match self.accounts.put(acct) {
            Ok(a) => a,
            Err(e) => {
                self.cfg.logger.error(format!("[accounts] cannot save server_accounts.txt: {e}"));
                return self.account_prompt(id, "The server could not save your account: try again later", now);
            }
        };
        self.cfg.logger.info(format!("[accounts] {} (id={id}) registered account {} ({})", self.name_of(id), acct.name, acct.key()));
        if state == State::Pending {
            let mut out = self.staff_alert(&format!("Join request: account {} waits for approval (accounts approve {})", acct.name, acct.name), now);
            out.extend(self.kick(id, Some("Join request sent: staff must approve your account before you can play. Try again later."), now));
            return out;
        }
        self.account_signed_in(id, &acct, now)
    }

    fn account_signed_in(&mut self, id: u16, acct: &Account, now: Instant) -> Vec<Datagram> {
        let key = acct.key();
        match acct.state {
            State::Active => {}
            State::Pending => return self.kick(id, Some("Your account waits for staff approval. Try again later."), now),
            State::Allowed => return self.account_prompt(id, "Wrong name or password", now),
        }
        if self.clients.iter().any(|c| c.id != id && c.account_id.as_deref() == Some(key.as_str())) {
            return self.account_prompt(id, "This account is already playing on the server", now);
        }
        if let Some(ban) = self.bans.find(&[&key], None, unix_now()) {
            self.cfg.logger.warn(format!("[accounts] {} (id={id}) is banned (ban #{} {})", acct.name, ban.id, ban.how_long()));
            return self.kick(id, Some(&ban.refusal()), now);
        }
        let Some(c) = self.clients.iter_mut().find(|c| c.id == id) else { return Vec::new() };
        c.account = Some(acct.name.clone());
        c.account_id = Some(key.clone());
        self.cfg.logger.info(format!("[accounts] {} (id={id}) signed in as {} ({key})", self.name_of(id), acct.name));
        let mut out = self.tell(id, &format!("Signed in as {}", acct.name), now);
        out.extend(self.econ_attach(id, now));
        out.extend(self.number_attach(id, now));
        out.extend(self.send_role(id, now));
        out.extend(self.gate_next(id, now));
        out
    }

    /// A line to every online staff member who can handle accounts.
    fn staff_alert(&mut self, text: &str, now: Instant) -> Vec<Datagram> {
        let ids: Vec<u16> = self.clients.iter().map(|c| c.id).filter(|&i| self.perms_of(i) & perm::ACCOUNTS != 0).collect();
        let mut out = Vec::new();
        for i in ids {
            out.extend(self.tell(i, text, now));
        }
        out
    }

    /// `/accounts`, `/accounts approve|deny|allow|remove <name>` (console, `accounts` permission).
    pub(super) fn accounts_command(&mut self, sender: u16, rest: &str, now: Instant) -> Vec<Datagram> {
        if self.perms_of(sender) & perm::ACCOUNTS == 0 {
            return self.tell(sender, "You can't manage accounts (needs the accounts permission)", now);
        }
        if !self.cfg.server_accounts {
            return self.tell(sender, "Server accounts are off (server_accounts = false in server.ini)", now);
        }
        let (sub, name) = rest.split_once(char::is_whitespace).map_or((rest.trim(), ""), |(a, b)| (a, b.trim()));
        let usage = "Usage: accounts | accounts approve <name> | accounts deny <name> | accounts allow <name> | accounts remove <name>";
        if sub.is_empty() || sub.eq_ignore_ascii_case("list") {
            let pending: Vec<String> = self.accounts.pending().iter().map(|a| a.name.clone()).collect();
            let line = format!(
                "{} accounts: {} active, {} waiting for approval, {} allowed but not registered (approval: {:?}){}",
                self.accounts.len(),
                self.accounts.count(State::Active),
                pending.len(),
                self.accounts.count(State::Allowed),
                self.cfg.account_approval,
                if pending.is_empty() { String::new() } else { format!(". Waiting: {}", pending.join(", ")) }
            );
            return self.tell(sender, &line, now);
        }
        let name = match valid_name(name) {
            Ok(n) => n.to_owned(),
            Err(e) => return self.tell(sender, &format!("{e}. {usage}"), now),
        };
        let current = self.accounts.get(&name).cloned();
        let result: Result<String, String> = match (sub.to_ascii_lowercase().as_str(), current) {
            ("approve", Some(mut a)) if a.state == State::Pending => {
                a.state = State::Active;
                self.accounts.put(a).map(|a| format!("{} approved: they can sign in now", a.name)).map_err(|e| e.to_string())
            }
            ("approve", _) => Err(format!("{name} is not waiting for approval")),
            ("deny", Some(a)) if a.state == State::Pending => {
                self.accounts.remove(&name).map(|_| format!("{} denied: the request is removed", a.name)).map_err(|e| e.to_string())
            }
            ("deny", _) => Err(format!("{name} is not waiting for approval")),
            ("allow", Some(a)) => Err(format!("{} already exists ({})", a.name, a.state.word())),
            ("allow", None) => {
                let a = Account { id: 0, name: name.clone(), state: State::Allowed, created: unix_now(), hash: String::new() };
                self.accounts.put(a).map(|a| format!("{} may register now", a.name)).map_err(|e| e.to_string())
            }
            ("remove", Some(a)) => self
                .accounts
                .remove(&name)
                .map(|_| format!("{} removed ({}): its saved data stays under that key, and the name is free", a.name, a.key()))
                .map_err(|e| e.to_string()),
            ("remove", None) => Err(format!("No account called {name}")),
            _ => Err(usage.to_owned()),
        };
        match result {
            Ok(line) => {
                self.audit(sender, &format!("accounts {}", sub.to_ascii_lowercase()), &name, "", None);
                self.tell(sender, &line, now)
            }
            Err(e) => self.tell(sender, &e, now),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_keys_and_passwords_follow_the_rules() {
        assert_eq!(valid_name(" Tide_99 "), Ok("Tide_99"));
        for bad in ["ab", "a b c", "Tidé", "x".repeat(25).as_str(), "semi;colon", ""] {
            assert!(valid_name(bad).is_err(), "{bad}");
        }
        assert!(valid_key("acct:12") && !valid_key("acct:") && !valid_key("acct:1x") && !valid_key("fluxer:1"));
        assert!(check_new_password("tide", "short").is_err());
        assert!(check_new_password("tide", "Password1234!").is_err(), "common");
        assert!(check_new_password("tide", "My-tide-Pass-2026").is_err(), "contains the name");
        assert!(check_new_password("tide", &format!("Aa1!{}", "x".repeat(130))).is_err(), "too long");
        assert!(check_new_password("tide", "Blue-Kettle-93!").is_ok());
    }

    #[test]
    fn hash_round_trip_and_salts_differ() {
        let h1 = hash_password("Blue-Kettle-93!").unwrap();
        let h2 = hash_password("Blue-Kettle-93!").unwrap();
        assert!(h1.starts_with("$argon2id$v=19$"), "{h1}");
        assert_ne!(h1, h2, "a new random salt each time");
        assert!(verify_password(Some(&h1), "Blue-Kettle-93!"));
        assert!(!verify_password(Some(&h1), "blue-kettle-93!"));
        assert!(!verify_password(None, "Blue-Kettle-93!"), "no account never matches");
        assert!(!verify_password(Some("not a hash"), "x"));
    }

    #[test]
    fn production_setting_is_argon2id_owasp_minimum() {
        // The real setting (not the cheap test one) and that it is what the default verifies.
        let p = Params::default();
        assert_eq!((p.m_cost(), p.t_cost(), p.p_cost()), (19_456, 2, 1));
        let salt = SaltString::encode_b64(&[7u8; 16]).unwrap();
        let h = Argon2::new(Algorithm::Argon2id, Version::V0x13, p).hash_password(b"Blue-Kettle-93!", &salt).unwrap().to_string();
        assert!(h.starts_with("$argon2id$v=19$m=19456,t=2,p=1$"), "{h}");
        assert!(verify_password(Some(&h), "Blue-Kettle-93!"));
    }

    #[test]
    fn book_saves_loads_and_never_reuses_an_id() {
        let dir = std::env::temp_dir().join(format!("g2mp_accounts_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let f = dir.join("server_accounts.txt");
        let _ = std::fs::remove_file(&f);
        let mut b = AccountBook::load(Some(f.clone()));
        let h = hash_password("Blue-Kettle-93!").unwrap();
        let a = b.put(Account { id: 0, name: "Tide".into(), state: State::Active, created: 1, hash: h.clone() }).unwrap();
        let z = b.put(Account { id: 0, name: "Zed".into(), state: State::Allowed, created: 2, hash: String::new() }).unwrap();
        assert_eq!((a.id, z.id), (1, 2));
        assert_eq!(b.remove("zed").unwrap().map(|a| a.id), Some(2));
        let mut back = AccountBook::load(Some(f.clone()));
        assert_eq!(back.len(), 1);
        assert_eq!(back.get("TIDE").map(|a| (a.id, a.hash.clone(), a.state)), Some((1, h, State::Active)));
        let n = back.put(Account { id: 0, name: "Neo".into(), state: State::Pending, created: 3, hash: hash_password("Blue-Kettle-94!").unwrap() }).unwrap();
        assert_eq!(n.id, 3, "id 2 belonged to a removed account");
        // Junk lines are counted, not loaded; a hash that is not a PHC string is junk.
        std::fs::write(&f, "next\t9\n5\tBad\tactive\t1\tnot-a-hash\n6\tok_name\tweird\t1\t\nrubbish\n").unwrap();
        let junk = AccountBook::load(Some(f));
        assert_eq!((junk.len(), junk.bad_lines, junk.next), (0, 3, 9));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
