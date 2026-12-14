// SPDX-License-Identifier: GPL-3.0-or-later
//! Staff action log and player reports (0.20.0).
//!
//! `audit.txt` (next to `server.ini`) gets one line per staff action, appended:
//! `id  unix time  actor  action  target  details  undo`, tab separated. The undo column holds
//! what `/undo <id>` needs (a ban's id, a removed ban, a staff entry before the change), so
//! undo also works after a restart for the last [`KEEP_RECENT`] actions. `reports.txt` gets
//! one line per `/report`: `id  unix time  by  target  reason`.

use std::collections::VecDeque;
use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use super::bans::{BanEntry, MAX_TEMP_BAN_SECS, utc_date};
use super::staff::{Member, outranks, role_name, staff_key};
use super::{CONSOLE_ID, Datagram, Server};
use crate::logging::unix_now;
use crate::session_events::{perm, role};

/// Audit lines and reports kept in memory (and readable by `/audit`, `/undo`, `/reports`).
pub const KEEP_RECENT: usize = 200;
/// Time between two reports from the same player.
pub const REPORT_COOLDOWN: Duration = Duration::from_secs(60);
const MAX_REPORT_REASON: usize = 120;

/// How to reverse an action.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Undo {
    /// A ban: remove ban `id`.
    Ban { id: u32 },
    /// An unban: put this ban back.
    Unban(BanEntry),
    /// A staff change: put back what `key` had (`None`: not staff).
    Staff { key: String, before: Option<Member> },
}

/// Escapes tabs and line breaks so a whole line fits in one column.
fn esc(s: &str) -> String {
    s.replace('\\', "\\\\").replace('\t', "\\t").replace('\n', "\\n").replace('\r', "\\r")
}

fn unesc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('t') => out.push('\t'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some(o) => out.push(o),
            None => {}
        }
    }
    out
}

/// A column: control characters become spaces.
fn col(s: &str) -> String {
    s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect()
}

impl Undo {
    fn encode(&self) -> String {
        match self {
            Self::Ban { id } => format!("ban:{id}"),
            Self::Unban(e) => format!("unban:{}", esc(&e.to_line())),
            Self::Staff { key, before } => format!("staff:{}", esc(&before.as_ref().map_or_else(|| key.clone(), |m| m.to_line(key)))),
        }
    }

    fn decode(s: &str) -> Option<Self> {
        let (kind, body) = s.split_once(':')?;
        match kind {
            "ban" => Some(Self::Ban { id: body.parse().ok()? }),
            "unban" => Some(Self::Unban(BanEntry::from_line(&unesc(body))?)),
            "staff" => {
                let body = unesc(body);
                if body.contains('\t') {
                    let (key, m) = Member::from_line(&body)?;
                    Some(Self::Staff { key, before: Some(m) })
                } else {
                    Some(Self::Staff { key: staff_key(&body)?, before: None })
                }
            }
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuditEntry {
    pub id: u32,
    pub at: u64,
    pub actor: String,
    pub action: String,
    pub target: String,
    pub details: String,
    pub undo: Option<Undo>,
    /// Undone by a later `/undo` (its audit id).
    pub undone_by: Option<u32>,
}

impl AuditEntry {
    fn to_line(&self) -> String {
        let undo = self.undo.as_ref().map_or_else(|| "-".to_owned(), Undo::encode);
        format!("{}\t{}\t{}\t{}\t{}\t{}\t{undo}", self.id, self.at, col(&self.actor), col(&self.action), col(&self.target), col(&self.details))
    }

    fn from_line(line: &str) -> Option<Self> {
        let f: Vec<&str> = line.splitn(7, '\t').collect();
        let [id, at, actor, action, target, details, undo] = f[..] else { return None };
        Some(Self {
            id: id.parse().ok().filter(|&i| i > 0)?,
            at: at.parse().ok()?,
            actor: actor.to_owned(),
            action: action.to_owned(),
            target: target.to_owned(),
            details: details.to_owned(),
            undo: Undo::decode(undo),
            undone_by: None,
        })
    }

    /// For `/audit`.
    pub fn describe(&self) -> String {
        let details = if self.details.is_empty() { String::new() } else { format!(": {}", self.details) };
        let target = if self.target.is_empty() { String::new() } else { format!(" {}", self.target) };
        let undone = self.undone_by.map_or(String::new(), |u| format!(" (undone by #{u})"));
        format!("#{} {} {} {}{target}{details}{undone}", self.id, utc_date(self.at), self.actor, self.action)
    }
}

/// Appends one line to `file` (created if missing).
fn append_line(file: &Option<PathBuf>, header: &str, line: &str) -> std::io::Result<()> {
    let Some(f) = file else { return Ok(()) };
    let new = !f.exists();
    let mut opts = std::fs::OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    let mut h = opts.open(f)?;
    if new {
        writeln!(h, "{header}")?;
    }
    writeln!(h, "{line}")
}

/// Non-comment lines of `file`, if it can be read.
fn read_lines(file: &Option<PathBuf>) -> Vec<String> {
    let Some(text) = file.as_ref().and_then(|f| std::fs::read_to_string(f).ok()) else { return Vec::new() };
    text.lines().map(|l| l.trim_end_matches('\r')).filter(|l| !l.trim().is_empty() && !l.starts_with(';')).map(str::to_owned).collect()
}

const AUDIT_HEADER: &str = "; Vice Link staff actions: id, unix time, who, action, target, details, undo data. Tab separated.";
const REPORTS_HEADER: &str = "; Vice Link player reports: id, unix time, by, target, reason. Tab separated.";

#[derive(Default)]
pub struct AuditLog {
    recent: VecDeque<AuditEntry>,
    next_id: u32,
    file: Option<PathBuf>,
}

impl AuditLog {
    pub fn load(file: Option<PathBuf>) -> Self {
        let mut log = Self { file, next_id: 1, ..Self::default() };
        // shortcut: reads the whole file at start; fine for years of staff actions (a line each).
        for line in read_lines(&log.file) {
            let Some(e) = AuditEntry::from_line(&line) else { continue };
            log.next_id = log.next_id.max(e.id.saturating_add(1));
            log.push(e);
        }
        log
    }

    fn push(&mut self, e: AuditEntry) {
        // An undo line marks the action it reversed.
        if e.action == "undo"
            && let Some(id) = e.target.strip_prefix('#').and_then(|t| t.parse::<u32>().ok())
            && let Some(o) = self.recent.iter_mut().find(|o| o.id == id)
        {
            o.undone_by = Some(e.id);
        }
        self.recent.push_back(e);
        while self.recent.len() > KEEP_RECENT {
            self.recent.pop_front();
        }
    }

    /// Records an action; returns its id.
    pub fn add(&mut self, actor: &str, action: &str, target: &str, details: &str, undo: Option<Undo>) -> (u32, std::io::Result<()>) {
        let e = AuditEntry { id: self.next_id, at: unix_now(), actor: actor.into(), action: action.into(), target: target.into(), details: details.into(), undo, undone_by: None };
        self.next_id += 1;
        let saved = append_line(&self.file, AUDIT_HEADER, &e.to_line());
        let id = e.id;
        self.push(e);
        (id, saved)
    }

    pub fn get(&self, id: u32) -> Option<&AuditEntry> {
        self.recent.iter().find(|e| e.id == id)
    }

    /// The last `n`, oldest first.
    pub fn last(&self, n: usize) -> Vec<&AuditEntry> {
        self.recent.iter().skip(self.recent.len().saturating_sub(n)).collect()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    pub id: u32,
    pub at: u64,
    pub by: String,
    pub target: String,
    pub reason: String,
}

#[derive(Default)]
pub struct Reports {
    recent: VecDeque<Report>,
    next_id: u32,
    file: Option<PathBuf>,
}

impl Reports {
    pub fn load(file: Option<PathBuf>) -> Self {
        let mut r = Self { file, next_id: 1, ..Self::default() };
        for line in read_lines(&r.file) {
            let f: Vec<&str> = line.splitn(5, '\t').collect();
            let [id, at, by, target, reason] = f[..] else { continue };
            let (Ok(id), Ok(at)) = (id.parse::<u32>(), at.parse()) else { continue };
            r.next_id = r.next_id.max(id.saturating_add(1));
            r.recent.push_back(Report { id, at, by: by.into(), target: target.into(), reason: reason.into() });
            if r.recent.len() > KEEP_RECENT {
                r.recent.pop_front();
            }
        }
        r
    }

    pub fn add(&mut self, by: &str, target: &str, reason: &str) -> (Report, std::io::Result<()>) {
        let rep = Report { id: self.next_id, at: unix_now(), by: col(by), target: col(target), reason: col(reason) };
        self.next_id += 1;
        let saved = append_line(&self.file, REPORTS_HEADER, &format!("{}\t{}\t{}\t{}\t{}", rep.id, rep.at, rep.by, rep.target, rep.reason));
        self.recent.push_back(rep.clone());
        if self.recent.len() > KEEP_RECENT {
            self.recent.pop_front();
        }
        (rep, saved)
    }

    pub fn last(&self, n: usize) -> Vec<&Report> {
        self.recent.iter().skip(self.recent.len().saturating_sub(n)).collect()
    }
}

impl Server {
    /// `Name (No.3)`, or `Server console`.
    pub(super) fn label_of(&self, id: u16) -> String {
        if id == CONSOLE_ID {
            return "Server console".to_owned();
        }
        match self.clients.iter().find(|c| c.id == id) {
            Some(c) => c.number.map_or_else(|| c.name.clone(), |n| format!("{} (No.{n})", c.name)),
            None => format!("Player {id}"),
        }
    }

    /// Records a staff action in `audit.txt` and the server log; returns its id.
    pub(super) fn audit(&mut self, actor: u16, action: &str, target: &str, details: &str, undo: Option<Undo>) -> u32 {
        let who = self.label_of(actor);
        let (id, saved) = self.audit_log.add(&who, action, target, details, undo);
        if let Err(e) = saved {
            self.cfg.logger.error(format!("[audit] cannot write audit.txt: {e}"));
        }
        self.cfg.logger.info(format!("[audit] #{id} {who} {action} {target}{}", if details.is_empty() { String::new() } else { format!(": {details}") }));
        id
    }

    /// `/audit [n]`.
    pub(super) fn audit_command(&mut self, sender: u16, rest: &str, now: Instant) -> Vec<Datagram> {
        if self.perms_of(sender) & perm::LOGS == 0 {
            return self.tell(sender, "You can't read the staff log (needs the logs permission)", now);
        }
        let n = rest.trim().parse::<usize>().unwrap_or(10).clamp(1, 50);
        let lines: Vec<String> = self.audit_log.last(n).into_iter().map(AuditEntry::describe).collect();
        if lines.is_empty() {
            return self.tell(sender, "No staff actions yet", now);
        }
        let mut out = Vec::new();
        for l in lines {
            out.extend(self.tell(sender, &l, now));
        }
        out
    }

    /// `/undo <audit id>`: reverses a ban, an unban or a staff change. Needs the permission the
    /// reverse action needs, and the rank rules hold as for the action itself.
    pub(super) fn undo_command(&mut self, sender: u16, rest: &str, now: Instant) -> Vec<Datagram> {
        let Some(aid) = rest.trim().trim_start_matches('#').parse::<u32>().ok() else {
            return self.tell(sender, "Usage: /undo <audit id> (see /audit)", now);
        };
        let Some(entry) = self.audit_log.get(aid).cloned() else {
            return self.tell(sender, &format!("No recent staff action #{aid} (see /audit)"), now);
        };
        if let Some(by) = entry.undone_by {
            return self.tell(sender, &format!("#{aid} was already undone (#{by})"), now);
        }
        let Some(undo) = entry.undo.clone() else {
            let why = if entry.action == "kick" { "A kick cannot be undone (the player can simply join again)" } else { "That action cannot be undone" };
            return self.tell(sender, why, now);
        };
        let (me, p) = (self.actor_rank(sender), self.perms_of(sender));
        let mut out = Vec::new();
        let (text, reverse) = match undo {
            Undo::Ban { id } => {
                if p & perm::UNBAN == 0 {
                    return self.tell(sender, "Undoing a ban needs the unban permission", now);
                }
                let Some(ban) = self.bans.by_id(id).cloned() else {
                    return self.tell(sender, &format!("Ban #{id} is already gone"), now);
                };
                if !outranks(me, self.role_of_key(&ban.key).0) {
                    return self.tell(sender, "They have the same rank as you or higher", now);
                }
                if let Err(e) = self.bans.remove_id(id) {
                    self.cfg.logger.error(format!("[admin] cannot save bans: {e}"));
                }
                (format!("Undone: {} can join again (ban #{id} removed)", ban.name), Undo::Unban(ban))
            }
            Undo::Unban(ban) => {
                let left = if ban.until == 0 { u64::MAX } else { ban.until.saturating_sub(unix_now()) };
                if p & perm::BAN == 0 || (left > MAX_TEMP_BAN_SECS && p & perm::BAN_PERM == 0) {
                    return self.tell(sender, "Putting that ban back needs the ban permission (and ban_perm for a permanent or long ban)", now);
                }
                if left == 0 {
                    return self.tell(sender, "That ban would have ended already", now);
                }
                if !outranks(me, self.role_of_key(&ban.key).0) {
                    return self.tell(sender, "They have the same rank as you or higher", now);
                }
                let (name, key, refusal) = (ban.name.clone(), ban.key.clone(), ban.refusal());
                let id = match self.bans.add(ban) {
                    Ok(id) => id,
                    Err(e) => {
                        self.cfg.logger.error(format!("[admin] cannot save bans: {e}"));
                        return self.tell(sender, &format!("Could not save bans.txt: {e}"), now);
                    }
                };
                let online: Vec<u16> = self.clients.iter().filter(|c| !key.is_empty() && c.number_key.as_deref() == Some(key.as_str())).map(|c| c.id).collect();
                for id in online {
                    out.extend(self.kick(id, Some(&refusal), now));
                }
                (format!("Undone: {name} is banned again (ban #{id})"), Undo::Ban { id })
            }
            Undo::Staff { key, before } => {
                if p & perm::STAFF == 0 {
                    return self.tell(sender, "Undoing a staff change needs the staff permission", now);
                }
                if self.cfg.owners.contains(&key) {
                    return self.tell(sender, "They are an owner in server.ini; change it there", now);
                }
                let now_rank = self.staff.get(&key).map_or(role::PLAYER, |m| m.role);
                let back_rank = before.as_ref().map_or(role::PLAYER, |m| m.role);
                if !outranks(me, now_rank) || (me.is_some() && back_rank != role::PLAYER && !outranks(me, back_rank)) {
                    return self.tell(sender, "That change involves a rank equal to yours or higher", now);
                }
                let current = match self.staff.set(&key, before.clone()) {
                    Ok(c) => c,
                    Err(e) => {
                        self.cfg.logger.error(format!("[staff] cannot save staff.txt: {e}"));
                        return self.tell(sender, &format!("Could not save staff.txt: {e}"), now);
                    }
                };
                out.extend(self.send_role_to_key(&key, now));
                let name = before.as_ref().or(current.as_ref()).map_or(key.clone(), |m| m.name.clone());
                (format!("Undone: {name} is {}", before.as_ref().map_or("no longer staff".to_owned(), |m| format!("{} again", role_name(m.role)))), Undo::Staff { key, before: current })
            }
        };
        self.audit(sender, "undo", &format!("#{aid}"), &format!("{} {}", entry.action, entry.target), Some(reverse));
        out.extend(self.tell(sender, &text, now));
        out
    }

    /// `/report <player|number> <reason>`: saved, and shown to staff online who read logs.
    pub(super) fn report_command(&mut self, sender: u16, rest: &str, now: Instant) -> Vec<Datagram> {
        let (who, reason) = super::commands::split_target_pub(rest);
        if who.is_empty() || reason.is_empty() {
            return self.tell(sender, "Usage: /report <player|number> <what happened>", now);
        }
        if let Some(c) = self.clients.iter().find(|c| c.id == sender)
            && let Some(at) = c.last_report
            && now.saturating_duration_since(at) < REPORT_COOLDOWN
        {
            let wait = REPORT_COOLDOWN.saturating_sub(now.saturating_duration_since(at)).as_secs().max(1);
            return self.tell(sender, &format!("Please wait {wait} s before the next report"), now);
        }
        let Some(t) = self.resolve_target(&who) else {
            return self.tell(sender, &format!("No player '{who}' here or in the player list"), now);
        };
        if t.online == Some(sender) {
            return self.tell(sender, "That's you", now);
        }
        if let Some(c) = self.clients.iter_mut().find(|c| c.id == sender) {
            c.last_report = Some(now);
        }
        let by = self.label_of(sender);
        let reason = crate::config::truncate_utf8(&reason, MAX_REPORT_REASON);
        let (rep, saved) = self.reports.add(&by, &t.label(), &reason);
        if let Err(e) = saved {
            self.cfg.logger.error(format!("[report] cannot write reports.txt: {e}"));
        }
        self.cfg.logger.info(format!("[report] #{} {by} reported {}", rep.id, rep.target));
        // Not the reported player, even when they are staff themselves (they still see it in /reports).
        let staff: Vec<u16> = self.clients.iter().map(|c| c.id).filter(|&id| id != sender && Some(id) != t.online && self.perms_of(id) & perm::LOGS != 0).collect();
        let line = format!("[Report #{}] {by} reported {}: {reason} (/reports)", rep.id, rep.target);
        let mut out = Vec::new();
        for id in &staff {
            out.extend(self.tell(*id, &line, now));
            out.extend(self.note_report_for(*id, now));
        }
        let text = if staff.is_empty() { "Report saved; the staff will read it (none online now)".to_owned() } else { format!("Report sent to {} staff online", staff.len()) };
        out.extend(self.tell(sender, &text, now));
        out
    }

    /// `/reports [n]`.
    pub(super) fn reports_command(&mut self, sender: u16, rest: &str, now: Instant) -> Vec<Datagram> {
        if self.perms_of(sender) & perm::LOGS == 0 {
            return self.tell(sender, "You can't read reports (needs the logs permission)", now);
        }
        let n = rest.trim().parse::<usize>().unwrap_or(10).clamp(1, 50);
        let mut out = self.reports_read(sender, now);
        let lines: Vec<String> =
            self.reports.last(n).into_iter().map(|r| format!("#{} {} {} reported {}: {}", r.id, utc_date(r.at), r.by, r.target, r.reason)).collect();
        if lines.is_empty() {
            out.extend(self.tell(sender, "No reports", now));
            return out;
        }
        for l in lines {
            out.extend(self.tell(sender, &l, now));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("g2mp_{name}_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let f = dir.join(format!("{name}.txt"));
        let _ = std::fs::remove_file(&f);
        f
    }

    #[test]
    fn escape_roundtrips() {
        for s in ["", "a\tb\\c\nd\re", "\\t", "end\\"] {
            assert_eq!(unesc(&esc(s)), s, "{s:?}");
            assert!(!esc(s).contains(['\t', '\n']));
        }
    }

    #[test]
    fn undo_data_roundtrips() {
        let ban = BanEntry { id: 4, key: "fluxer:1".into(), name: "Bob".into(), ip: Some("8.8.4.4".parse().unwrap()), until: 0, reason: "x".into(), by: "Mod".into(), at: 9 };
        let m = Member { role: role::HELPER, add: perm::BAN, remove: 0, name: "Ann".into() };
        for u in [
            Undo::Ban { id: 7 },
            Undo::Unban(ban),
            Undo::Staff { key: "fluxer:2".into(), before: Some(m) },
            Undo::Staff { key: "name:zed".into(), before: None },
        ] {
            assert_eq!(Undo::decode(&u.encode()), Some(u.clone()), "{u:?}");
            assert!(!u.encode().contains('\t'));
        }
    }

    #[test]
    fn audit_log_reloads_with_undo_data_and_marks() {
        let f = tmp("audit");
        let mut log = AuditLog::load(Some(f.clone()));
        assert_eq!(log.add("Mod (No.2)", "ban", "Bob\t(No.5)", "7d: spam", Some(Undo::Ban { id: 3 })).0, 1);
        assert_eq!(log.add("Mod (No.2)", "kick", "Ann", "", None).0, 2);
        assert_eq!(log.add("Owner", "undo", "#1", "ban Bob", Some(Undo::Unban(BanEntry { id: 3, key: "fluxer:5".into(), name: "Bob".into(), ip: None, until: 0, reason: String::new(), by: "Mod".into(), at: 1 }))).0, 3);
        assert_eq!(log.get(1).unwrap().undone_by, Some(3));
        let back = AuditLog::load(Some(f));
        assert_eq!(back.get(1).unwrap().undo, Some(Undo::Ban { id: 3 }));
        assert_eq!(back.get(1).unwrap().target, "Bob (No.5)");
        assert_eq!(back.get(1).unwrap().undone_by, Some(3), "the mark survives a restart");
        assert_eq!(back.get(2).unwrap().undo, None);
        assert_eq!(back.last(2).iter().map(|e| e.id).collect::<Vec<_>>(), vec![2, 3]);
        assert!(back.get(1).unwrap().describe().ends_with("(undone by #3)"));
    }

    #[test]
    fn reports_reload() {
        let f = tmp("reports");
        let mut r = Reports::load(Some(f.clone()));
        r.add("Ann (No.1)", "Bob (No.2)", "spawn\tkilling").1.unwrap();
        r.add("Cy", "Bob (No.2)", "again").1.unwrap();
        let back = Reports::load(Some(f));
        assert_eq!(back.last(5).len(), 2);
        assert_eq!(back.last(1)[0].reason, "again");
        assert_eq!(back.last(5)[0].reason, "spawn killing");
        assert_eq!(back.next_id, 3);
    }
}
