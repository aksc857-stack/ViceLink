// SPDX-License-Identifier: GPL-3.0-or-later
//! Staff roles (0.20.0): Owner > Admin > Moderator > Helper, each with permission bits
//! ([`perm`]), plus per-member changes (`+ban -kick`). Members are kept in `staff.txt` next to
//! `server.ini`, under the same key as `players.txt` (the account id when the server checks
//! accounts, else `name:<name>`); owners also come from `server.ini` (`owners = ...`). The old
//! `/login` password makes a player Admin until they leave. The console can do everything.
//! Nobody acts on someone of equal or higher rank, and only the console acts on an owner.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Instant;

use super::{CONSOLE_ID, Datagram, Server};
use crate::session_events::{encode_role, perm, role};

/// What each role may do before per-member changes.
pub fn role_perms(r: u8) -> u32 {
    use perm::*;
    match r {
        role::OWNER => ALL,
        role::ADMIN => ALL & !STAFF & !SERVER_CONTROL,
        role::MODERATOR => KICK | BAN | UNBAN | TP | BRING | SPECTATE | INVISIBLE | SEE_INVENTORY | ANNOUNCE | LOGS | MUTE,
        role::HELPER => KICK | TP | SPECTATE | LOGS | MUTE,
        _ => 0,
    }
}

/// `helper` / `Moderator` / ... → role number (not `player`).
pub fn parse_role(s: &str) -> Option<u8> {
    role::NAMES.iter().position(|n| n.eq_ignore_ascii_case(s.trim())).map(|i| i as u8).filter(|&r| r != role::PLAYER)
}

pub fn role_name(r: u8) -> &'static str {
    let n = role::NAMES.get(usize::from(r)).copied().unwrap_or("player");
    match n {
        "owner" => "Owner",
        "admin" => "Admin",
        "moderator" => "Moderator",
        "helper" => "Helper",
        _ => "Player",
    }
}

/// `+ban -kick` → (added, removed) bits; `Err` names the first unknown word.
pub fn parse_perm_changes(s: &str) -> Result<(u32, u32), String> {
    let (mut add, mut remove) = (0, 0);
    for w in s.split([' ', ',']).filter(|w| !w.is_empty()) {
        let (plus, name) = match (w.strip_prefix('+'), w.strip_prefix('-')) {
            (Some(n), _) => (true, n),
            (_, Some(n)) => (false, n),
            _ => return Err(w.to_owned()),
        };
        let bit = if name.eq_ignore_ascii_case("all") { perm::ALL } else { perm::by_name(name).ok_or_else(|| w.to_owned())? };
        if plus {
            (add, remove) = (add | bit, remove & !bit);
        } else {
            (add, remove) = (add & !bit, remove | bit);
        }
    }
    Ok((add, remove))
}

/// `+ban -kick` text for a member's changes (empty when none).
pub fn perm_changes_text(add: u32, remove: u32) -> String {
    let mut v = Vec::new();
    for (i, n) in perm::NAMES.iter().enumerate() {
        if add & (1 << i) != 0 {
            v.push(format!("+{n}"));
        }
        if remove & (1 << i) != 0 {
            v.push(format!("-{n}"));
        }
    }
    v.join(" ")
}

/// A `players.txt` style key from what was typed in `server.ini`: an account id as is, a
/// `name:` key lowercased.
pub fn staff_key(s: &str) -> Option<String> {
    let s = s.trim();
    if super::commands::valid_account_id(s) || super::accounts::valid_key(s) {
        return Some(s.to_owned());
    }
    let name = s.strip_prefix("name:")?.trim();
    (!name.is_empty() && !name.contains(['\t', '\n', '\r'])).then(|| format!("name:{}", name.to_lowercase()))
}

/// A staff member in `staff.txt`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Member {
    pub role: u8,
    /// Permissions added to / taken from the role's.
    pub add: u32,
    pub remove: u32,
    /// Last known name, for lists.
    pub name: String,
}

impl Member {
    pub fn perms(&self) -> u32 {
        if self.role == role::OWNER { perm::ALL } else { (role_perms(self.role) | self.add) & !self.remove }
    }

    /// `key  role  +ban -kick  name`, tab separated.
    pub fn to_line(&self, key: &str) -> String {
        let name: String = self.name.chars().filter(|c| !c.is_control()).collect();
        format!("{key}\t{}\t{}\t{name}", role::NAMES[usize::from(self.role.min(role::OWNER))], perm_changes_text(self.add, self.remove))
    }

    pub fn from_line(line: &str) -> Option<(String, Self)> {
        let f: Vec<&str> = line.splitn(4, '\t').collect();
        let [key, r, changes, name] = f[..] else { return None };
        let key = staff_key(key)?;
        let (add, remove) = parse_perm_changes(changes).ok()?;
        Some((key, Self { role: parse_role(r)?, add, remove, name: name.to_owned() }))
    }
}

#[derive(Default)]
pub struct StaffBook {
    members: BTreeMap<String, Member>,
    file: Option<PathBuf>,
    /// Lines that could not be read at start (logged once).
    pub bad_lines: usize,
}

impl StaffBook {
    pub fn load(file: Option<PathBuf>) -> Self {
        let mut b = Self { file, ..Self::default() };
        if let Some(text) = b.file.as_ref().and_then(|f| std::fs::read_to_string(f).ok()) {
            for line in text.lines().map(|l| l.trim_end_matches('\r')).filter(|l| !l.trim().is_empty() && !l.starts_with(';')) {
                match Member::from_line(line) {
                    Some((k, m)) => {
                        b.members.insert(k, m);
                    }
                    None => b.bad_lines += 1,
                }
            }
        }
        b
    }

    pub fn len(&self) -> usize {
        self.members.len()
    }

    pub fn get(&self, key: &str) -> Option<&Member> {
        self.members.get(key)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&String, &Member)> {
        self.members.iter()
    }

    /// Puts `m` (or removes the member when `None`); returns what was there. Saves.
    pub fn set(&mut self, key: &str, m: Option<Member>) -> std::io::Result<Option<Member>> {
        let before = match m {
            Some(m) => self.members.insert(key.to_owned(), m),
            None => self.members.remove(key),
        };
        self.save().map(|()| before)
    }

    fn save(&self) -> std::io::Result<()> {
        let Some(f) = &self.file else { return Ok(()) };
        let mut text = String::from("; Vice Link staff: key, role (admin, moderator, helper or owner), permission changes (+ban -kick), name. Tab separated.\n");
        for (k, m) in &self.members {
            text.push_str(&m.to_line(k));
            text.push('\n');
        }
        crate::fsutil::write_atomic(f, text.as_bytes())
    }
}

/// May someone of rank `actor` act on someone of rank `target`? The console (`None`) always may;
/// nobody else may act on an owner or on an equal or higher rank.
pub fn outranks(actor: Option<u8>, target: u8) -> bool {
    match actor {
        None => true,
        Some(a) => target < role::OWNER && a > target,
    }
}

impl Server {
    /// Role and permissions of the player saved under `key` (owner from `server.ini`, else
    /// `staff.txt`).
    pub(super) fn role_of_key(&self, key: &str) -> (u8, u32) {
        if self.cfg.owners.iter().any(|o| o == key) {
            return (role::OWNER, perm::ALL);
        }
        self.staff.get(key).map_or((role::PLAYER, 0), |m| (m.role, m.perms()))
    }

    /// Role and permissions of player `id` now; the console is an owner with everything.
    pub(super) fn role_of(&self, id: u16) -> (u8, u32) {
        if id == CONSOLE_ID {
            return (role::OWNER, perm::ALL);
        }
        let Some(c) = self.clients.iter().find(|c| c.id == id) else { return (role::PLAYER, 0) };
        // The in-game host, proved by its host key (0.20.0), owns its own server.
        if c.is_host {
            return (role::OWNER, perm::ALL);
        }
        // Only a key the server set (a verified account, or the name when it checks none). A name
        // can be typed by anyone, so a role saved under a name counts only after `/login` with
        // the admin password in this session.
        // After `/login` the saved name role applies as it is (a moderator stays a moderator).
        // shortcut: on such servers everyone with the admin password can reach Admin under
        // another name, so ranks are only real with account checks (`accounts_url`); documented.
        let by_name = c.number_key.as_deref().is_some_and(|k| k.starts_with("name:"));
        let (mut r, mut p) = match c.number_key.as_deref() {
            Some(_) if by_name && !c.is_admin => (role::PLAYER, 0),
            Some(k) => self.role_of_key(k),
            None => (role::PLAYER, 0),
        };
        if c.is_admin && r < role::ADMIN && !(by_name && r > role::PLAYER) {
            (r, p) = (role::ADMIN, p | role_perms(role::ADMIN));
        }
        (r, p)
    }

    pub(super) fn perms_of(&self, id: u16) -> u32 {
        self.role_of(id).1
    }

    /// Rank for [`outranks`]: `None` for the console.
    pub(super) fn actor_rank(&self, id: u16) -> Option<u8> {
        (id != CONSOLE_ID).then(|| self.role_of(id).0)
    }

    /// Tells player `id` its role and permissions (`$VLMP:ROLE`).
    pub(super) fn send_role(&mut self, id: u16, now: Instant) -> Vec<Datagram> {
        if id == CONSOLE_ID {
            return Vec::new();
        }
        let (r, p) = self.role_of(id);
        let mut out = self.send_event(id, 0, encode_role(r, p), now);
        if p & perm::INVISIBLE == 0 && self.is_invisible(id) {
            out.extend(self.set_invisible(id, false, now));
        }
        out.extend(self.send_staff_state(id, now));
        out
    }

    /// Sends the role again to whoever is online under `key`.
    pub(super) fn send_role_to_key(&mut self, key: &str, now: Instant) -> Vec<Datagram> {
        let ids: Vec<u16> = self.clients.iter().filter(|c| c.number_key.as_deref() == Some(key)).map(|c| c.id).collect();
        let mut out = Vec::new();
        for id in ids {
            out.extend(self.send_role(id, now));
        }
        out
    }

    /// `/staff`, `/staff add <player> <role>`, `/staff remove <player>`, `/staff perms <player> +ban -kick`.
    pub(super) fn staff_command(&mut self, sender: u16, rest: &str, now: Instant) -> Vec<Datagram> {
        let (sub, args) = rest.split_once(char::is_whitespace).map_or((rest.trim(), ""), |(a, b)| (a, b.trim()));
        let (r, p) = self.role_of(sender);
        let sub = sub.to_ascii_lowercase();
        if sub.is_empty() || sub == "list" {
            if r == role::PLAYER {
                return self.tell(sender, "Staff only", now);
            }
            return self.staff_list(sender, now);
        }
        if p & perm::STAFF == 0 {
            return self.tell(sender, "You can't change the staff (needs the staff permission)", now);
        }
        let usage = "Usage: /staff | /staff add <player|number> <admin|moderator|helper> | /staff remove <player|number> | /staff perms <player|number> +ban -kick";
        let (who, more) = super::commands::split_target_pub(args);
        if who.is_empty() || !matches!(sub.as_str(), "add" | "remove" | "perms") {
            return self.tell(sender, usage, now);
        }
        let Some(t) = self.resolve_target(&who) else {
            return self.tell(sender, &format!("No player '{who}' here or in the player list (a number works for players offline)"), now);
        };
        let Some(key) = t.key.clone() else {
            return self.tell(sender, &format!("{} has no saved identity yet (they must sign in with their account first)", t.name), now);
        };
        if t.online == Some(sender) {
            return self.tell(sender, "You can't change your own role", now);
        }
        if self.cfg.owners.contains(&key) {
            return self.tell(sender, &format!("{} is an owner in server.ini; change it there", t.name), now);
        }
        let me = self.actor_rank(sender);
        let before = self.staff.get(&key).cloned();
        if !outranks(me, t.rank) {
            return self.tell(sender, &format!("{} has the same rank as you or higher", t.name), now);
        }
        let after = match sub.as_str() {
            "add" => {
                let Some(new_role) = parse_role(&more) else { return self.tell(sender, usage, now) };
                if me.is_some() && !outranks(me, new_role) {
                    return self.tell(sender, &format!("You can only give roles below yours ({})", role_name(r)), now);
                }
                Some(Member { role: new_role, add: 0, remove: 0, name: t.name.clone() })
            }
            "remove" => {
                if before.is_none() {
                    return self.tell(sender, &format!("{} is not staff", t.name), now);
                }
                None
            }
            _ => {
                let Some(mut m) = before.clone() else {
                    return self.tell(sender, &format!("{} is not staff: /staff add them first", t.name), now);
                };
                let (add, remove) = match parse_perm_changes(&more) {
                    Ok(ch) if ch != (0, 0) => ch,
                    Ok(_) => return self.tell(sender, usage, now),
                    Err(w) => return self.tell(sender, &format!("Unknown permission '{w}'. Permissions: {}", perm::NAMES.join(", ")), now),
                };
                // Nobody hands out what they don't have themselves.
                if (add | remove) & !p != 0 {
                    return self.tell(sender, &format!("You don't have: {}", perm::names((add | remove) & !p)), now);
                }
                let base = role_perms(m.role);
                m.add = ((m.add & !remove) | add) & !base;
                m.remove = ((m.remove & !add) | remove) & base;
                m.name = t.name.clone();
                Some(m)
            }
        };
        let text = match &after {
            Some(m) if sub == "add" => format!("{} is now {}", t.name, role_name(m.role)),
            Some(m) => format!("{}: {} can now: {}", t.name, role_name(m.role), perm::names(m.perms())),
            None => format!("{} is no longer staff", t.name),
        };
        if let Err(e) = self.staff.set(&key, after.clone()) {
            self.cfg.logger.error(format!("[staff] cannot save staff.txt: {e}"));
            return self.tell(sender, &format!("Could not save staff.txt: {e}"), now);
        }
        let details = after.as_ref().map_or_else(|| "removed".to_owned(), |m| format!("{} {}", role_name(m.role), perm_changes_text(m.add, m.remove)).trim().to_owned());
        self.audit(sender, &format!("staff {sub}"), &t.label(), &details, Some(super::audit::Undo::Staff { key: key.clone(), before }));
        let mut out = self.tell(sender, &text, now);
        if let Some(id) = t.online {
            out.extend(self.tell(id, &format!("Your staff role on this server: {}", after.as_ref().map_or("none", |m| role_name(m.role))), now));
        }
        out.extend(self.send_role_to_key(&key, now));
        out
    }

    fn staff_list(&mut self, sender: u16, now: Instant) -> Vec<Datagram> {
        let online = |s: &Self, key: &str| s.clients.iter().any(|c| c.number_key.as_deref() == Some(key));
        let mut lines: Vec<String> = Vec::new();
        for o in &self.cfg.owners {
            let name = self.players.name_of_key(o).unwrap_or(o.as_str()).to_owned();
            lines.push(format!("Owner: {name}{} (server.ini)", if online(self, o) { " (online)" } else { "" }));
        }
        for (k, m) in self.staff.iter().filter(|(k, _)| !self.cfg.owners.contains(k)) {
            let no = self.players.number_of(k).map_or(String::new(), |n| format!(" No.{n}"));
            let ch = perm_changes_text(m.add, m.remove);
            let ch = if ch.is_empty() { String::new() } else { format!(" [{ch}]") };
            lines.push(format!("{}: {}{no}{ch}{}", role_name(m.role), m.name, if online(self, k) { " (online)" } else { "" }));
        }
        let pw: Vec<String> = self.clients.iter().filter(|c| c.is_admin).map(|c| c.name.clone()).collect();
        if !pw.is_empty() {
            lines.push(format!("Admin by password this session: {}", pw.join(", ")));
        }
        if lines.is_empty() {
            lines.push("No staff yet. /staff add <player|number> <admin|moderator|helper>".to_owned());
        }
        let mut out = Vec::new();
        for l in lines {
            out.extend(self.tell(sender, &l, now));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roles_have_the_planned_permissions() {
        assert_eq!(role_perms(role::OWNER), perm::ALL);
        assert_eq!(role_perms(role::ADMIN), perm::ALL & !perm::STAFF & !perm::SERVER_CONTROL);
        let m = role_perms(role::MODERATOR);
        assert!(m & perm::BAN != 0 && m & perm::BAN_PERM == 0 && m & perm::ECONOMY == 0 && m & perm::NOCLIP == 0);
        assert_eq!(role_perms(role::HELPER), perm::KICK | perm::TP | perm::SPECTATE | perm::LOGS | perm::MUTE);
        assert_eq!(role_perms(role::PLAYER), 0);
        assert_eq!(parse_role("Moderator"), Some(role::MODERATOR));
        assert_eq!(parse_role("player"), None);
        assert_eq!(parse_role("boss"), None);
    }

    #[test]
    fn rank_rules() {
        let (o, a, m, h, p) = (role::OWNER, role::ADMIN, role::MODERATOR, role::HELPER, role::PLAYER);
        assert!(outranks(None, o), "the console acts on owners");
        assert!(!outranks(Some(o), o), "an owner can't act on an owner");
        assert!(outranks(Some(o), a));
        assert!(!outranks(Some(a), a), "equal rank");
        assert!(!outranks(Some(m), a), "higher rank");
        assert!(outranks(Some(h), p));
        assert!(!outranks(Some(p), p));
    }

    #[test]
    fn perm_changes_parse_and_apply() {
        assert_eq!(parse_perm_changes("+ban -kick"), Ok((perm::BAN, perm::KICK)));
        assert_eq!(parse_perm_changes("+ban,-ban"), Ok((0, perm::BAN)), "the last word wins");
        assert_eq!(parse_perm_changes("ban"), Err("ban".into()));
        assert_eq!(parse_perm_changes("+fly"), Err("+fly".into()));
        let m = Member { role: role::HELPER, add: perm::BAN, remove: perm::KICK, name: "Ann".into() };
        assert_eq!(m.perms(), perm::TP | perm::SPECTATE | perm::LOGS | perm::MUTE | perm::BAN);
        assert_eq!(perm_changes_text(m.add, m.remove), "-kick +ban");
        let line = m.to_line("fluxer:7");
        assert_eq!(Member::from_line(&line), Some(("fluxer:7".into(), m)));
        let owner = Member { role: role::OWNER, add: 0, remove: perm::ALL, name: String::new() };
        assert_eq!(owner.perms(), perm::ALL, "owners always have everything");
    }

    #[test]
    fn staff_keys() {
        assert_eq!(staff_key(" fluxer:12 ").as_deref(), Some("fluxer:12"));
        assert_eq!(staff_key("name:Big Bob").as_deref(), Some("name:big bob"));
        assert_eq!(staff_key("Bob"), None);
        assert_eq!(staff_key("name:"), None);
        assert_eq!(staff_key("fluxer:a b"), None);
    }

    #[test]
    fn staff_file_roundtrip() {
        let dir = std::env::temp_dir().join(format!("g2mp_staff_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let f = dir.join("staff.txt");
        let _ = std::fs::remove_file(&f);
        let mut b = StaffBook::load(Some(f.clone()));
        let m = Member { role: role::MODERATOR, add: perm::ECONOMY, remove: 0, name: "Mo".into() };
        assert_eq!(b.set("fluxer:3", Some(m.clone())).unwrap(), None);
        b.set("name:zed", Some(Member { role: role::HELPER, add: 0, remove: 0, name: "Zed".into() })).unwrap();
        std::fs::write(&f, format!("{}garbage line\n", std::fs::read_to_string(&f).unwrap())).unwrap();
        let mut back = StaffBook::load(Some(f.clone()));
        assert_eq!((back.len(), back.bad_lines), (2, 1));
        assert_eq!(back.get("fluxer:3"), Some(&m));
        assert_eq!(back.set("fluxer:3", None).unwrap(), Some(m));
        assert_eq!(StaffBook::load(Some(f)).len(), 1);
    }
}
