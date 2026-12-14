// SPDX-License-Identifier: GPL-3.0-or-later
//! Server control (0.20.0) for the console and the `server_control` permission: `restart`,
//! `shutdown` and `cancel` (a countdown for every player, then save, backup and stop), `mods`
//! (owner scripts and listed mods on and off in `server.ini`), `save`, `backup` and `status`.
//! Anything that can't be done is refused with the reason, and nothing is half changed.

use std::path::{Path, PathBuf};
use std::time::Instant;

use super::commands::{RestartCountdown, StopKind};
use super::{CONSOLE_ID, Datagram, Server};
use crate::logging::{unix_now, utc_parts};
use crate::session_events::encode_update_notice;

/// Longest `restart` / `shutdown` countdown.
pub const MAX_COUNTDOWN_SECS: u32 = 3600;
/// Countdown when none is given.
pub const DEFAULT_COUNTDOWN_SECS: u32 = 60;

/// `Restart`, `Shutdown`, `Update`.
fn title(kind: StopKind) -> &'static str {
    match kind {
        StopKind::Update => "Update",
        StopKind::Restart => "Restart",
        StopKind::Shutdown => "Shutdown",
    }
}

/// `2 h 05 min`, `3 min 10 s`.
fn duration_text(secs: u64) -> String {
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    if h > 0 { format!("{h} h {m:02} min") } else if m > 0 { format!("{m} min {s:02} s") } else { format!("{s} s") }
}

/// A script or listed mod `mods` knows.
enum Found {
    Script(String),
    Listed(String),
}

impl Server {
    /// `restart|shutdown [seconds] [reason]`.
    pub(super) fn stop_command(&mut self, sender: u16, kind: StopKind, rest: &str, now: Instant) -> Vec<Datagram> {
        let (first, more) = rest.split_once(char::is_whitespace).map_or((rest, ""), |(a, b)| (a, b.trim()));
        let (secs, reason) = match first.parse::<u32>() {
            Ok(n) => (n, more),
            Err(_) => (DEFAULT_COUNTDOWN_SECS, rest),
        };
        if secs > MAX_COUNTDOWN_SECS {
            return self.tell(sender, &format!("Not started: at most {MAX_COUNTDOWN_SECS} seconds. Usage: {} [seconds] [reason]", kind.word()), now);
        }
        if kind == StopKind::Shutdown && self.cfg.supervisor.eq_ignore_ascii_case("docker") {
            return self.tell(
                sender,
                "Not shut down: Docker starts this server again after any exit. Use restart, or stop it on the host: docker compose stop",
                now,
            );
        }
        if let Some(cd) = &self.ops.restart {
            let left = cd.ends.saturating_duration_since(now).as_secs();
            return self.tell(sender, &format!("Not started: a {} countdown is already running ({left} s left). cancel stops it", cd.kind.word()), now);
        }
        let reason = if reason.is_empty() {
            if kind == StopKind::Shutdown { "The server is closing" } else { "Back in a moment" }.to_owned()
        } else {
            reason.chars().filter(|c| !c.is_control()).take(120).collect()
        };
        let me = self.name_of(sender);
        self.audit(sender, kind.word(), "", &format!("{secs} s: {reason}"), None);
        if self.clients.is_empty() {
            let (out, done) = self.finish_countdown(kind, &reason, now);
            let mut out = out;
            let line = match done {
                Ok(note) => format!("Nobody is on the server: {} now ({note})", kind.word()),
                Err(e) => format!("{} cancelled: {e}", title(kind)),
            };
            out.extend(self.tell(sender, &line, now));
            return out;
        }
        self.cfg.logger.info(format!("[admin] {me} started a {} countdown: {secs} s, {reason}", kind.word()));
        let mut cd = RestartCountdown::new(now, secs, &reason);
        cd.kind = kind;
        self.ops.restart = Some(cd);
        let mut out = self.restart_tick(now);
        out.extend(self.tell(sender, &format!("{} in {} s (cancel stops it)", title(kind), secs.max(1)), now));
        out
    }

    /// `cancel`: stops any countdown (update, restart, shutdown).
    pub(super) fn cancel_command(&mut self, sender: u16, now: Instant) -> Vec<Datagram> {
        let Some(cd) = self.ops.restart.take() else {
            return self.tell(sender, "No restart, shutdown or update countdown is running", now);
        };
        self.audit(sender, "cancel", "", &format!("{}: {}", cd.kind.word(), cd.reason), None);
        let mut out = self.tell_cancelled(cd.kind, "", now);
        out.extend(self.tell(sender, &format!("{} countdown cancelled", title(cd.kind)), now));
        out
    }

    /// Takes the banner down and tells everyone the countdown was cancelled (`why` may be empty).
    fn tell_cancelled(&mut self, kind: StopKind, why: &str, now: Instant) -> Vec<Datagram> {
        let line = if why.is_empty() { format!("[Server] {} cancelled", title(kind)) } else { format!("[Server] {} cancelled: {why}", title(kind)) };
        let ids: Vec<u16> = self.clients.iter().map(|c| c.id).collect();
        let mut out = Vec::new();
        for id in ids {
            out.extend(self.send_event(id, 0, encode_update_notice(0, ""), now));
            out.extend(self.tell(id, &line, now));
        }
        out
    }

    /// The countdown is over: save and back up, then ask the host to stop. If that fails the stop
    /// is cancelled, everyone is told why, and the server keeps running.
    pub(super) fn finish_countdown(&mut self, kind: StopKind, reason: &str, now: Instant) -> (Vec<Datagram>, Result<String, String>) {
        match self.save_and_backup() {
            Ok(note) => {
                self.cfg.logger.info(format!("[admin] {} countdown over ({reason}): {note}", kind.word()));
                self.audit(CONSOLE_ID, &format!("server-{}", kind.word()), "", reason, None);
                self.ops.exit = Some(kind.exit());
                (Vec::new(), Ok(note))
            }
            Err(e) => {
                self.cfg.logger.error(format!("[admin] {} cancelled: {e}", kind.word()));
                self.audit(CONSOLE_ID, "cancel", "", &format!("{}: {e}", kind.word()), None);
                (self.tell_cancelled(kind, &e, now), Err(e))
            }
        }
    }

    /// Saves bans, economy and script stores; the error names what could not be saved.
    pub(super) fn save_all(&mut self) -> Result<String, String> {
        self.economy.ledger.save();
        self.scripts.flush();
        let mut errors = Vec::new();
        if let Some(e) = self.economy.ledger.take_save_error() {
            errors.push(e);
        }
        if let Err(e) = self.bans.save() {
            errors.push(format!("could not save bans: {e}"));
        }
        if errors.is_empty() {
            Ok(format!("saved bans, economy and script data ({} players)", self.economy.ledger.len()))
        } else {
            self.cfg.logger.error(format!("[admin] {}", errors.join("; ")));
            Err(errors.join("; "))
        }
    }

    /// Copies the saved files into `backups/<date>` next to `server.ini` (the newest
    /// [`crate::fsutil::BACKUPS_KEPT`] are kept).
    pub(super) fn backup_now(&self) -> Result<(PathBuf, usize), String> {
        let ini = self.cfg.ini_file.as_ref().ok_or("this server has no server.ini (an in-game host): nothing to back up")?;
        let data_dir = ini.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        let (y, mo, d, h, mi, _) = utc_parts(unix_now());
        let stamp = format!("{y:04}-{mo:02}-{d:02}_{h:02}{mi:02}");
        let (dir, n) = crate::fsutil::backup(data_dir, &self.cfg.saved_files(data_dir), &stamp, crate::fsutil::BACKUPS_KEPT)
            .map_err(|e| format!("backup failed: {e}"))?;
        self.cfg.logger.info(format!("[admin] backup: {n} files in {}", dir.display()));
        Ok((dir, n))
    }

    /// Before a planned stop: everything saved, and a backup when there is a `server.ini`.
    fn save_and_backup(&mut self) -> Result<String, String> {
        let saved = self.save_all()?;
        if self.cfg.ini_file.is_none() {
            return Ok(saved);
        }
        let (dir, n) = self.backup_now()?;
        Ok(format!("{saved}, backed up {n} files to {}", dir.display()))
    }

    /// Console `status` (after the executable's own line).
    pub(super) fn status_lines(&self, now: Instant) -> Vec<String> {
        let mut lines = vec![format!(
            "Up {} | {} players | runs under: {}",
            duration_text(now.saturating_duration_since(self.started).as_secs()),
            self.clients.len(),
            if self.cfg.supervisor.is_empty() { "nothing that restarts it (start it again yourself after a restart)" } else { &self.cfg.supervisor }
        )];
        let scripts: Vec<&str> = self.cfg.scripts.iter().map(String::as_str).filter(|n| self.scripts.is_running(n)).collect();
        let listed: Vec<String> = self.cfg.listing.mods.iter().map(|m| format!("{} {}", m.name, m.version)).collect();
        lines.push(format!(
            "Mods on: scripts {} | listed {}{}",
            if scripts.is_empty() { "none".to_owned() } else { scripts.join(", ") },
            if listed.is_empty() { "none".to_owned() } else { listed.join(", ") },
            if self.listed_mods_changed() { " (server.ini has changes: they apply after a restart)" } else { "" }
        ));
        lines.push(match &self.ops.restart {
            Some(cd) => format!("Pending: {} in {} s: {}", cd.kind.word(), cd.ends.saturating_duration_since(now).as_secs(), cd.reason),
            None if self.ops.exit.is_some() => "Pending: stopping now".to_owned(),
            None => "Pending: nothing".to_owned(),
        });
        let last = self.audit_log.last(super::audit::KEEP_RECENT).into_iter().rev().find(|e| e.action.starts_with("server-"));
        lines.push(match last {
            Some(e) => format!("Last restart: {} ({}): {}", super::bans::utc_date(e.at), e.action.trim_start_matches("server-"), e.details),
            None => "Last restart: none recorded".to_owned(),
        });
        lines
    }

    /// The listed mods in `server.ini` differ from the ones this run announces.
    fn listed_mods_changed(&self) -> bool {
        let Some(text) = self.cfg.ini_file.as_ref().and_then(|f| std::fs::read_to_string(f).ok()) else { return false };
        let on: Vec<String> = crate::config::ini_mods(&text).into_iter().filter(|m| m.on).filter_map(|m| m.info.ok()).map(|m| m.name).collect();
        let running: Vec<String> = self.cfg.listing.mods.iter().map(|m| m.name.clone()).collect();
        on != running
    }

    /// Script names: the `.wasm` files in the scripts folder and the ones `server.ini` lists.
    fn script_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .cfg
            .scripts_dir
            .as_deref()
            .and_then(|d| std::fs::read_dir(d).ok())
            .map(|rd| rd.filter_map(Result::ok).filter_map(|e| e.file_name().to_str().and_then(|n| n.strip_suffix(".wasm")).map(str::to_owned)).collect())
            .unwrap_or_default();
        names.extend(self.cfg.scripts.iter().cloned());
        names.sort();
        names.dedup();
        names
    }

    /// `mods`, `mods on <name>`, `mods off <name>`.
    pub(super) fn mods_command(&mut self, sender: u16, rest: &str, now: Instant) -> Vec<Datagram> {
        let (sub, name) = rest.split_once(char::is_whitespace).map_or((rest.trim(), ""), |(a, b)| (a, b.trim()));
        let on = match sub.to_ascii_lowercase().as_str() {
            "" | "list" => return self.mods_list(sender, now),
            "on" => true,
            "off" => false,
            _ => return self.tell(sender, "Usage: mods | mods on <name> | mods off <name>", now),
        };
        if name.is_empty() {
            return self.tell(sender, "Usage: mods on <name> | mods off <name> ('mods' lists the names)", now);
        }
        let found = match self.find_mod(name) {
            Ok(f) => f,
            Err(e) => return self.tell(sender, &format!("Not changed: {e}"), now),
        };
        let result = match &found {
            Found::Script(id) => self.set_script(id, on, now),
            Found::Listed(n) => self.edit_ini(|text| crate::config::set_ini_mod(text, n, on)).map(|()| {
                format!(
                    "{n} is {} in server.ini. Players see the change in the server list after a restart: restart [seconds] [reason]",
                    if on { "on" } else { "off" }
                )
            }),
        };
        match result {
            Ok(line) => {
                let (kind, id) = match &found {
                    Found::Script(id) => ("script", id.as_str()),
                    Found::Listed(n) => ("listed mod", n.as_str()),
                };
                self.audit(sender, if on { "mods-on" } else { "mods-off" }, id, kind, None);
                self.tell(sender, &line, now)
            }
            Err(e) => self.tell(sender, &format!("Not changed: {e}"), now),
        }
    }

    /// The script or listed mod called `name` (case ignored); refused when unknown or both.
    fn find_mod(&self, name: &str) -> Result<Found, String> {
        let script = self.script_names().into_iter().find(|n| n.eq_ignore_ascii_case(name));
        let listed = self.cfg.ini_file.as_ref().and_then(|f| std::fs::read_to_string(f).ok()).and_then(|text| {
            crate::config::ini_mods(&text).iter().map(|m| m.name(&text)).find(|n| n.eq_ignore_ascii_case(name))
        });
        match (script, listed) {
            (Some(_), Some(_)) => Err(format!("'{name}' is both a script and a listed mod: rename one in server.ini")),
            (Some(s), None) => Ok(Found::Script(s)),
            (None, Some(l)) => Ok(Found::Listed(l)),
            (None, None) => Err(format!("no script or listed mod called '{name}' ('mods' lists them)")),
        }
    }

    /// Turns script `id` on (started now, added to `scripts =`) or off (stopped, taken off).
    fn set_script(&mut self, id: &str, on: bool, now: Instant) -> Result<String, String> {
        let listed = self.cfg.scripts.iter().any(|n| n == id);
        let running = self.scripts.is_running(id);
        if on && listed && running {
            return Err(format!("{id} is already on"));
        }
        if !on && !listed {
            return Err(format!("{id} is already off"));
        }
        let mut names = self.cfg.scripts.clone();
        if on {
            self.scripts.enable(id, now).map_err(|e| format!("{id} could not start: {e}"))?;
            if listed {
                return Ok(format!("{id} was listed but not running: started again"));
            }
            names.push(id.to_owned());
            if let Err(e) = self.edit_ini(|text| Ok(crate::config::set_ini_value(text, "scripts", &names.join(", ")))) {
                self.scripts.disable(id);
                return Err(e);
            }
            self.cfg.scripts = names;
            Ok(format!("{id} is on: running now and listed in server.ini"))
        } else {
            names.retain(|n| n != id);
            self.edit_ini(|text| Ok(crate::config::set_ini_value(text, "scripts", &names.join(", "))))?;
            self.cfg.scripts = names;
            self.scripts.disable(id);
            Ok(format!("{id} is off: stopped now and taken out of server.ini"))
        }
    }

    /// Changes `server.ini` with `edit` and saves it atomically, if the result still reads cleanly.
    fn edit_ini(&self, edit: impl FnOnce(&str) -> Result<String, String>) -> Result<(), String> {
        let ini = self.cfg.ini_file.as_ref().ok_or("this server has no server.ini (an in-game host)")?;
        let text = std::fs::read_to_string(ini).map_err(|e| format!("could not read {}: {e}", ini.display()))?;
        let new = edit(&text)?;
        let problems = |t: &str| crate::Config::default().apply_ini(t).len();
        if problems(&new) > problems(&text) {
            return Err("the change would leave server.ini with a setting it can't read".to_owned());
        }
        crate::fsutil::write_atomic(ini, new.as_bytes()).map_err(|e| format!("could not save server.ini ({e})"))
    }

    /// `mods`: scripts and listed mods, on or off, with their SHA-256.
    fn mods_list(&mut self, sender: u16, now: Instant) -> Vec<Datagram> {
        let mut lines = Vec::new();
        let names = self.script_names();
        if names.is_empty() {
            lines.push("Scripts: none (scripts folder next to server.ini, docs/SCRIPTING.md)".to_owned());
        } else {
            lines.push("Scripts (on = listed in server.ini; on and off at once):".to_owned());
        }
        for n in names {
            let listed = self.cfg.scripts.contains(&n);
            let state = match (listed, self.scripts.is_running(&n)) {
                (true, true) => "on".to_owned(),
                (true, false) => format!("on but not running: {}", self.scripts.off_reason(&n).unwrap_or("not loaded")),
                (false, _) => "off".to_owned(),
            };
            let sha = self
                .cfg
                .scripts_dir
                .as_ref()
                .and_then(|d| std::fs::read(d.join(format!("{n}.wasm"))).ok())
                .map_or_else(|| "file missing".to_owned(), |b| format!("sha256 {}", vicelink_mp_proto::listing::sha256_hex(&b)));
            lines.push(format!("  {n}: {state} | {sha}"));
        }
        let text = self.cfg.ini_file.as_ref().and_then(|f| std::fs::read_to_string(f).ok()).unwrap_or_default();
        let mods: Vec<_> = crate::config::ini_mods(&text).into_iter().filter(|m| m.on || m.info.is_ok()).collect();
        if mods.is_empty() {
            lines.push("Listed mods: none (mod = name | version | page | sha256 lines in server.ini)".to_owned());
        } else {
            lines.push("Listed mods (players download these; a change needs a restart):".to_owned());
        }
        for m in mods {
            let running = self.cfg.listing.mods.iter().any(|r| r.name.eq_ignore_ascii_case(&m.name(&text)));
            let pending = if running != m.on { " (after the next restart)" } else { "" };
            lines.push(match &m.info {
                Ok(i) => format!("  {} {}: {}{pending} | sha256 {} | {}", i.name, i.version, if m.on { "on" } else { "off" }, i.sha256, i.url),
                Err(e) => format!("  {}: on but not valid ({e})", m.name(&text)),
            });
        }
        lines.push("mods on <name> | mods off <name>".to_owned());
        let mut out = Vec::new();
        for l in lines {
            out.extend(self.tell(sender, &l, now));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;
    use std::time::Duration;

    use vicelink_mp_proto::{Hello, MP_VERSION, Packet, Payload, caps};

    use super::super::commands::ExitKind;
    use super::*;
    use crate::Config;
    use crate::session_events::{SessionEvent, decode_session_event};

    fn addr(n: u8) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], 32_000 + u16::from(n)))
    }

    fn join(srv: &mut Server, n: u8, name: &str, now: Instant) -> u16 {
        let h = Hello { nonce: u32::from(n), mp_version: MP_VERSION.into(), player_name: name.into(), caps: caps::ALL_V3, password: String::new(), host_key: None };
        let _ = srv.on_datagram(addr(n), &Packet::new(1, 0, 0, 10, Payload::Hello(h)).encode().unwrap(), now);
        srv.clients.iter().find(|c| c.name == name).unwrap().id
    }

    fn notices(out: &[Datagram], n: u8) -> Vec<SessionEvent> {
        out.iter()
            .filter(|(a, _)| *a == addr(n))
            .filter_map(|(_, b)| Packet::decode(b).ok())
            .filter_map(|p| match p.payload {
                Payload::ReliableEvents(m) => Some(m.events),
                _ => None,
            })
            .flatten()
            .filter_map(|e| decode_session_event(&e))
            .collect()
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("vl_control_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// A dedicated-server setup in `dir` with `ini` as server.ini.
    fn dedicated(dir: &Path, ini: &str) -> Server {
        std::fs::write(dir.join("server.ini"), ini).unwrap();
        let (mut cfg, problems) = Config::load_or_create(&dir.join("server.ini"));
        assert!(problems.is_empty(), "{problems:?}");
        cfg.owners = vec!["name:boss".into()];
        Server::new(cfg, Instant::now())
    }

    #[test]
    fn only_server_control_may_restart_shut_down_cancel_or_change_mods() {
        let t0 = Instant::now();
        // No account checks here: name roles count after /login (staff.rs).
        let mut srv = Server::new(Config { owners: vec!["name:boss".into()], admin_password: "pw".into(), ..Config::default() }, t0);
        let pleb = join(&mut srv, 1, "Pleb", t0);
        let boss = join(&mut srv, 2, "Boss", t0);
        let _ = srv.run_command(boss, "/login pw", t0);
        for cmd in ["/restart 30 x", "/shutdown", "/cancel", "/mods", "/mods off x", "/status"] {
            let out = srv.run_command(pleb, cmd, t0);
            let said: Vec<_> = notices(&out, 1);
            assert!(said.iter().any(|e| matches!(e, SessionEvent::Info { text } if text.contains("server_control"))), "{cmd}: {said:?}");
        }
        assert!(srv.ops.restart.is_none());
        // An admin (by password or by role) has no server_control until an owner grants it.
        let _ = srv.run_command(pleb, "/login pw", t0);
        let _ = srv.run_command(pleb, "/restart 30 x", t0);
        assert!(srv.ops.restart.is_none(), "password admins can't");
        srv.console_command("staff add Pleb admin", t0);
        let _ = srv.run_command(pleb, "/restart 30 x", t0);
        assert!(srv.ops.restart.is_none(), "admins can't by default");
        let _ = srv.run_command(boss, "/staff perms Pleb +server_control", t0);
        let _ = srv.run_command(pleb, "/restart 30 Weekly", t0);
        assert_eq!(srv.ops.restart.as_ref().map(|c| c.kind), Some(StopKind::Restart), "granted by an owner");
        let _ = srv.run_command(boss, "/cancel", t0);
        assert!(srv.ops.restart.is_none());
        // /status in chat (0.20.0): the console's status lines, to the asker only.
        let said: Vec<_> = notices(&srv.run_command(pleb, "/status", t0), 1);
        assert!(said.iter().any(|e| matches!(e, SessionEvent::Info { text } if text.starts_with("Mods on:"))), "{said:?}");
    }

    #[test]
    fn countdown_tells_players_and_cancel_stops_it() {
        let t0 = Instant::now();
        let mut srv = Server::new(Config::default(), t0);
        join(&mut srv, 1, "Ana", t0);
        let out = srv.console_command("restart 30 New map", t0);
        assert_eq!(srv.take_console_out(), vec!["Restart in 30 s (cancel stops it)".to_owned()]);
        let ev = notices(&out, 1);
        assert!(ev.contains(&SessionEvent::UpdateNotice { secs: 30, reason: StopKind::Restart.banner("New map") }), "{ev:?}");
        assert!(ev.contains(&SessionEvent::Info { text: "[Server] Server restarting in 30 s: New map".into() }), "{ev:?}");
        srv.console_command("shutdown 10", t0);
        assert!(srv.take_console_out()[0].starts_with("Not started: a restart countdown is already running"));
        let out = srv.console_command("cancel", t0);
        assert_eq!(srv.take_console_out(), vec!["Restart countdown cancelled".to_owned()]);
        let ev = notices(&out, 1);
        assert!(ev.contains(&SessionEvent::UpdateNotice { secs: 0, reason: String::new() }));
        assert!(ev.contains(&SessionEvent::Info { text: "[Server] Restart cancelled".into() }));
        let _ = srv.tick(t0 + Duration::from_secs(1));
        assert!(srv.ops.restart.is_none());
        assert_eq!(srv.take_exit_request(), None, "cancelled");
        srv.console_command("cancel", t0);
        assert_eq!(srv.take_console_out(), vec!["No restart, shutdown or update countdown is running".to_owned()]);
        // update-cancel (the update permission) stops only updates.
        srv.console_command("restart 30", t0);
        srv.console_command("update-cancel", t0);
        assert_eq!(srv.take_console_out()[1], "A restart countdown is running: /cancel stops it (needs the server_control permission)");
        srv.console_command("cancel", t0);
        srv.console_command("update-notice 30 v2", t0);
        srv.console_command("update-cancel", t0);
        assert_eq!(srv.take_console_out().last().map(String::as_str), Some("Update countdown cancelled"));
        srv.console_command("restart 4000", t0);
        assert!(srv.take_console_out()[0].starts_with("Not started: at most 3600 seconds"));

        // Run to the end: a shutdown, once.
        srv.console_command("shutdown 2 Bye", t0);
        let _ = srv.tick(t0 + Duration::from_secs(1));
        assert_eq!(srv.take_exit_request(), None);
        let _ = srv.tick(t0 + Duration::from_secs(2));
        assert_eq!(srv.take_exit_request(), Some(ExitKind::Shutdown));
        assert_eq!(srv.take_exit_request(), None, "only once");
        srv.console_command("status", t0);
        assert!(srv.take_console_out().iter().any(|l| l.ends_with("(shutdown): Bye")));
    }

    #[test]
    fn an_empty_server_stops_at_once_and_docker_refuses_shutdown() {
        let t0 = Instant::now();
        let mut srv = Server::new(Config::default(), t0);
        srv.console_command("restart 300 Patch", t0);
        assert!(srv.take_console_out()[0].starts_with("Nobody is on the server: restart now"));
        assert_eq!(srv.take_exit_request(), Some(ExitKind::Restart));

        // Someone was there and left: the countdown ends at the next tick.
        join(&mut srv, 1, "Ana", t0);
        srv.console_command("update-notice 300 v2", t0);
        srv.clients.clear();
        let _ = srv.tick(t0 + Duration::from_millis(50));
        assert_eq!(srv.take_exit_request(), Some(ExitKind::Restart), "an update ends in a restart");

        let mut docker = Server::new(Config { supervisor: "Docker".into(), ..Config::default() }, t0);
        docker.console_command("shutdown", t0);
        assert!(docker.take_console_out()[0].contains("docker compose stop"));
        assert_eq!(docker.take_exit_request(), None);
    }

    #[test]
    fn the_exit_codes() {
        assert_eq!(StopKind::Restart.exit(), ExitKind::Restart);
        assert_eq!(StopKind::Update.exit(), ExitKind::Restart);
        assert_eq!(StopKind::Shutdown.exit(), ExitKind::Shutdown);
        assert_eq!(super::super::commands::EXIT_RESTART, 75);
    }

    #[test]
    fn a_countdown_saves_and_backs_up_and_a_failed_backup_cancels_it() {
        let dir = temp_dir("backup");
        let mut srv = dedicated(&dir, "name = Test\n");
        let t0 = Instant::now();
        srv.console_command("restart 5 x", t0);
        let line = srv.take_console_out().remove(0);
        assert!(line.contains("backed up"), "{line}");
        assert_eq!(srv.take_exit_request(), Some(ExitKind::Restart));
        let backups: Vec<_> = std::fs::read_dir(dir.join("backups")).unwrap().collect();
        assert_eq!(backups.len(), 1);

        // A file where the backups folder should be: the restart is cancelled, the server stays.
        let _ = std::fs::remove_dir_all(dir.join("backups"));
        std::fs::write(dir.join("backups"), "not a folder").unwrap();
        join(&mut srv, 1, "Ana", t0);
        srv.console_command("restart 1 x", t0);
        let out = srv.tick(t0 + Duration::from_secs(2));
        assert_eq!(srv.take_exit_request(), None);
        assert!(notices(&out, 1).iter().any(|e| matches!(e, SessionEvent::Info { text } if text.starts_with("[Server] Restart cancelled: backup failed"))));
        let _ = std::fs::remove_dir_all(&dir);
    }

    const WAT: &str = r#"(module (memory (export "memory") 1))"#;

    #[test]
    #[cfg(feature = "scripts")]
    fn scripts_turn_on_and_off_live_and_in_server_ini() {
        let dir = temp_dir("scripts");
        std::fs::create_dir_all(dir.join("scripts")).unwrap();
        std::fs::write(dir.join("scripts").join("race.wasm"), wat::parse_str(WAT).unwrap()).unwrap();
        std::fs::write(dir.join("scripts").join("race.toml"), "name = \"Race\"\npermissions = []\n").unwrap();
        let ini = "; my server\nname = Test ; keep me\n; scripts = welcome\nport = 27460\n[network]\nupnp = false\n";
        let mut srv = dedicated(&dir, ini);
        let t0 = Instant::now();
        srv.console_command("mods", t0);
        let lines = srv.take_console_out();
        assert!(lines.iter().any(|l| l.starts_with("  race: off | sha256 ")), "{lines:?}");

        srv.console_command("mods on RACE", t0);
        assert_eq!(srv.take_console_out(), vec!["race is on: running now and listed in server.ini".to_owned()]);
        assert!(srv.scripts.is_running("race"));
        let text = std::fs::read_to_string(dir.join("server.ini")).unwrap();
        assert_eq!(text, "; my server\nname = Test ; keep me\nscripts = race\nport = 27460\n[network]\nupnp = false\n");
        srv.console_command("mods on race", t0);
        assert_eq!(srv.take_console_out(), vec!["Not changed: race is already on".to_owned()]);

        srv.console_command("mods off race", t0);
        assert_eq!(srv.take_console_out(), vec!["race is off: stopped now and taken out of server.ini".to_owned()]);
        assert!(!srv.scripts.is_running("race"));
        assert!(std::fs::read_to_string(dir.join("server.ini")).unwrap().contains("\nscripts = \nport = 27460\n"));

        // A broken script is refused and server.ini stays as it was.
        std::fs::write(dir.join("scripts").join("bad.wasm"), b"not wasm").unwrap();
        std::fs::write(dir.join("scripts").join("bad.toml"), "name = \"Bad\"\npermissions = []\n").unwrap();
        let before = std::fs::read_to_string(dir.join("server.ini")).unwrap();
        srv.console_command("mods on bad", t0);
        assert!(srv.take_console_out()[0].starts_with("Not changed: bad could not start: not a valid WebAssembly module"));
        assert_eq!(std::fs::read_to_string(dir.join("server.ini")).unwrap(), before);
        let audit: Vec<String> = srv.audit_log.last(10).iter().map(|e| e.action.clone()).collect();
        assert_eq!(audit, ["mods-on", "mods-off"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn listed_mods_change_in_server_ini_and_need_a_restart() {
        let dir = temp_dir("listed");
        let sha = "ab".repeat(32);
        let ini = format!("; top\nname = Test\nmod = Menu | 1.2 | https://github.com/a/menu | {sha} ; ours\n; mod = Radio | 2 | https://github.com/a/radio | {sha}\n; mod = Example | 1 | https://github.com/x | <64 hex>\n[network]\nupnp = false\n");
        let mut srv = dedicated(&dir, &ini);
        let t0 = Instant::now();
        srv.console_command("mods", t0);
        let lines = srv.take_console_out();
        assert!(lines.iter().any(|l| l.starts_with(&format!("  Menu 1.2: on | sha256 {sha}"))), "{lines:?}");
        assert!(lines.iter().any(|l| l.starts_with("  Radio 2: off |")), "{lines:?}");

        srv.console_command("mods off menu", t0);
        assert!(srv.take_console_out()[0].starts_with("Menu is off in server.ini. Players see the change in the server list after a restart"));
        let text = std::fs::read_to_string(dir.join("server.ini")).unwrap();
        assert!(text.contains(&format!("\n; mod = Menu | 1.2 | https://github.com/a/menu | {sha} ; ours\n")), "{text}");
        assert!(text.starts_with("; top\nname = Test\n") && text.ends_with("[network]\nupnp = false\n"));
        srv.console_command("status", t0);
        assert!(srv.take_console_out().iter().any(|l| l.contains("Mods on: scripts none | listed Menu 1.2 (server.ini has changes")));

        srv.console_command("mods on Radio", t0);
        assert!(srv.take_console_out()[0].starts_with("Radio is on in server.ini"));
        assert!(std::fs::read_to_string(dir.join("server.ini")).unwrap().contains(&format!("\nmod = Radio | 2 | https://github.com/a/radio | {sha}\n")));

        for (cmd, why) in [
            ("mods on Nothing", "Not changed: no script or listed mod called 'Nothing'"),
            ("mods on Example", "Not changed: its line in server.ini is not valid"),
            ("mods off menu", "Not changed: Menu is already off"),
            ("mods sideways x", "Usage: mods"),
        ] {
            srv.console_command(cmd, t0);
            let got = srv.take_console_out();
            assert!(got[0].starts_with(why), "{cmd}: {got:?}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_in_game_host_has_no_server_ini_to_change() {
        let t0 = Instant::now();
        let mut srv = Server::new(Config::default(), t0);
        srv.console_command("mods", t0);
        assert!(srv.take_console_out().iter().any(|l| l.starts_with("Scripts: none")));
        srv.console_command("mods off x", t0);
        assert_eq!(srv.take_console_out(), vec!["Not changed: no script or listed mod called 'x' ('mods' lists them)".to_owned()]);
        srv.console_command("backup", t0);
        assert_eq!(srv.take_console_out().last().map(String::as_str), Some("Backup failed: this server has no server.ini (an in-game host): nothing to back up"));
    }

    #[test]
    fn the_in_game_host_may_restart_by_its_key_and_a_same_name_player_may_not() {
        let t0 = Instant::now();
        let key = [7u8; 32];
        let cfg = Config { host_key: Some(crate::config::HostKey(key)), host_name: Some("Host".into()), ..Config::default() };
        let mut srv = Server::new(cfg, t0);
        // Same name, no key: an ordinary player.
        let fake = join(&mut srv, 1, "Host", t0);
        let _ = srv.run_command(fake, "/restart 30 x", t0);
        assert!(srv.ops.restart.is_none(), "a name is not the host");
        let h = Hello { nonce: 2, mp_version: MP_VERSION.into(), player_name: "Host".into(), caps: caps::ALL_V3, password: String::new(), host_key: Some(key) };
        let _ = srv.on_datagram(addr(2), &Packet::new(1, 0, 0, 10, Payload::Hello(h)).encode().unwrap(), t0);
        let host = srv.clients.iter().find(|c| c.is_host).expect("host joined").id;
        let _ = srv.run_command(host, "/restart 30 New map", t0);
        assert_eq!(srv.ops.restart.as_ref().map(|c| c.kind), Some(StopKind::Restart));
    }
}
