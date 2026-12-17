// SPDX-License-Identifier: GPL-3.0-or-later
//! Chat commands (0.5.0): `/w` `/me` `/l` `/players` `/help`, and for staff (0.20.0, roles in
//! `staff.rs`, or `/login`) `/kick` `/ban` `/unban` `/bans` `/bring` `/announce` `/staff`
//! `/audit` `/undo` `/reports`; `/report` and `/whoami` for everyone. Only clients that negotiated [`caps::SERVER_EXTRAS`] send
//! them, so an older server never relays a whisper to everyone. Replies and notices go out as
//! server (`sender_id == 0`) session events, which players can't fake. Message text is never
//! logged, only who talked to whom.

use std::time::Instant;

use vicelink_mp_proto::math::vec3_dist;
use vicelink_mp_proto::{EventPayload, caps};

use super::bans::{BanEntry, MAX_TEMP_BAN_SECS, parse_duration};
use super::staff::{outranks, role_name};
use super::{Datagram, Server};
use crate::config::TeleportMode;
use crate::logging::unix_now;
use crate::session_events::{perm, role};
use crate::session_events::{encode_emote, encode_info, encode_nearby, encode_teleport, encode_teleport_ask, encode_update_notice, encode_whisper};

/// How long a `/tp` ask waits for `/accept`.
pub const TELEPORT_ASK_TTL: std::time::Duration = std::time::Duration::from_secs(30);

/// Wrong `/login` passwords before the player is kicked.
pub const MAX_LOGIN_FAILURES: u8 = 3;

/// `<player>` is a name, a player number (`17` or `No.17`, see `/players`) or `#<session id>`.
const HELP: &str = "/w <player> <text>   /r <text>   /me <action>   /l <text> (nearby)   /players   /tp <player>   /duel <player>   /forfeit   /accept   /deny   /money   /pay <player> <amount>   /deposit <amount>   /withdraw <amount>   /report <player> <what happened>   /rules   /whoami";

/// Staff commands and the permission each needs, for a role-aware `/help`.
const STAFF_HELP: [(u32, &str); 18] = [
    (perm::KICK, "/kick <player> [reason]"),
    (perm::MUTE, "/mute <player> [10m|2h|1d] [reason]   /unmute <player>"),
    (perm::INVISIBLE, "/invisible [on|off]"),
    (perm::SPECTATE, "/spectate <player> | off"),
    (perm::BAN, "/ban <player|number> [30m|2h|7d|2w|perm] [reason]   /bans"),
    (perm::UNBAN, "/unban <name|number|#ban id>"),
    (perm::TP, "/tp <player> (no asking)"),
    (perm::BRING, "/bring <player>"),
    (perm::ECONOMY, "/give <player> cash|bank <amount>   /give <player> weapon <name>   /take <player> cash|bank|weapon ..."),
    (perm::SEE_INVENTORY, "/inv <player>"),
    (perm::ANNOUNCE, "/announce <text>"),
    (perm::RULES, "/duelrules <kills> <minutes> <arena m> [own|set]   /rules add <line>   /rules remove <n>   /rules clear   /rules reload"),
    (perm::ACCOUNTS, "/accounts   /accounts approve|deny|allow|remove <name>"),
    (perm::STAFF, "/staff add <player|number> <admin|moderator|helper>   /staff remove <player|number>   /staff perms <player|number> +ban -kick"),
    (perm::LOGS, "/audit [n]   /reports [n]   /staff"),
    (perm::BAN | perm::UNBAN | perm::STAFF, "/undo <audit id>"),
    (perm::UPDATE, "/update-notice <seconds> <reason>   /update-cancel"),
    (perm::SERVER_CONTROL, "/restart [seconds] [reason]   /shutdown [seconds] [reason]   /cancel   /mods   /mods on|off <name>"),
];

/// Checks a ticket against the list service; returns the account id (`fluxer:<sub>`), the
/// Fluxer name it vouches for and the account picture's hash (if any).
pub type TicketVerifier = std::sync::Arc<dyn Fn(&str, &str) -> Result<Verified, String> + Send + Sync>;
pub type Verified = (String, String, Option<String>);

/// `/auth` checks in flight. Each runs on its own short thread so the tick never waits on
/// the network; results come back through the channel and are applied in `tick`.
/// A finished check: player id, name at ask time, `(account id, Fluxer name, picture)` or why not.
type CheckResult = (u16, String, Result<Verified, String>);

pub struct AccountChecks {
    tx: std::sync::mpsc::Sender<CheckResult>,
    rx: std::sync::mpsc::Receiver<CheckResult>,
    pub verifier: TicketVerifier,
}

impl Default for AccountChecks {
    fn default() -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        Self { tx, rx, verifier: std::sync::Arc::new(verify_ticket_http) }
    }
}

/// `POST {accounts_url}/v1/auth/verify` (see `cloud/src/index.js`).
fn verify_ticket_http(accounts_url: &str, ticket: &str) -> Result<Verified, String> {
    let master = crate::heartbeat::parse_master_url(accounts_url)?;
    let body = format!("{{\"ticket\":\"{ticket}\"}}");
    let (status, resp) = crate::heartbeat::http_request(&master, "POST", "/v1/auth/verify", &[], Some(&body))?;
    match status {
        200 => {
            let id = json_str_field(&resp, "account_id").filter(|id| valid_account_id(id));
            let name = json_str_field(&resp, "name");
            // Anything but 64 lowercase hex digits is no picture (it becomes a URL path on mods).
            let avatar = json_str_field(&resp, "avatar").filter(|h| crate::session_events::valid_avatar_hash(h));
            let (id, name) = id.zip(name).ok_or_else(|| "the list service sent no account id or name".to_owned())?;
            Ok((id, name, avatar))
        }
        401 => Err("ticket is not valid or was already used".to_owned()),
        other => Err(format!("list service answered HTTP {other}")),
    }
}

/// An id the list service gives (`fluxer:<sub>`): kept as a file key, so only plain characters.
pub(super) fn valid_account_id(id: &str) -> bool {
    id.strip_prefix("fluxer:").is_some_and(|sub| !sub.is_empty() && sub.len() <= 64 && sub.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'))
}

/// Reads one string field from a flat JSON object (our own Worker's reply).
fn json_str_field(json: &str, key: &str) -> Option<String> {
    let at = json.find(&format!("\"{key}\""))? + key.len() + 2;
    let rest = json[at..].trim_start().strip_prefix(':')?.trim_start().strip_prefix('"')?;
    let mut out = String::new();
    let mut chars = rest.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(out),
            '\\' => match chars.next()? {
                'u' => {
                    let hex: String = chars.by_ref().take(4).collect();
                    out.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?).unwrap_or('\u{FFFD}'));
                }
                'n' | 'r' | 't' => out.push(' '),
                other => out.push(other),
            },
            c => out.push(c),
        }
    }
    None
}

/// The sender id of commands typed in the server console. Never given to a player.
pub const CONSOLE_ID: u16 = 0;

/// Console commands run on the server thread (the rest are handled by the executable).
pub const CONSOLE_SERVER_COMMANDS: [&str; 29] = [
    "ban", "unban", "bans", "announce", "say", "give", "take", "inv", "money", "player", "kick", "save", "update-notice", "update-cancel", "staff", "audit", "undo",
    "reports", "password", "restart", "shutdown", "cancel", "mods", "backup", "mute", "unmute", "rules", "pinfo", "accounts",
];

/// Commands that talk to other players: refused while muted.
const TALK_COMMANDS: [&str; 10] = ["/w", "/whisper", "/msg", "/pm", "/tell", "/me", "/l", "/local", "/near", "/nearby"];

/// Seconds left at which an update countdown tells everyone.
const NOTICE_MARKS: [u32; 8] = [60, 30, 10, 5, 4, 3, 2, 1];

/// What a countdown ends in (`update-notice`, `restart`, `shutdown`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopKind {
    Update,
    Restart,
    Shutdown,
}

impl StopKind {
    /// The chat line's start: "Server restarting in 60 s: ...".
    pub fn label(self) -> &'static str {
        match self {
            Self::Update => "Server update",
            Self::Restart => "Server restarting",
            Self::Shutdown => "Server shutting down",
        }
    }

    /// The command and audit word.
    pub fn word(self) -> &'static str {
        match self {
            Self::Update => "update",
            Self::Restart => "restart",
            Self::Shutdown => "shutdown",
        }
    }

    /// The banner's reason: a restart or shutdown is marked so a 0.20 mod titles the banner
    /// right (and does not try to rejoin after a shutdown); older mods show the mark as text.
    pub fn banner(self, reason: &str) -> String {
        match self {
            Self::Update => reason.to_owned(),
            Self::Restart => format!("{}{reason}", crate::session_events::RESTART_NOTICE),
            Self::Shutdown => format!("{}{reason}", crate::session_events::SHUTDOWN_NOTICE),
        }
    }

    /// How the process ends: an update is a restart (with the new program).
    pub fn exit(self) -> ExitKind {
        if self == Self::Shutdown { ExitKind::Shutdown } else { ExitKind::Restart }
    }
}

/// How the server should end once a countdown is over (the host reads it from
/// [`Server::take_exit_request`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExitKind {
    /// Start again (the dedicated server exits with [`EXIT_RESTART`]; an in-game host restarts it).
    Restart,
    /// Stay stopped (exit code 0; an in-game host stops hosting).
    Shutdown,
}

/// Exit code of a dedicated server that should be started again (`restart`, an update). Docker,
/// systemd (`RestartForceExitStatus=75`) and `run-server.cmd` start it again; `shutdown` exits 0.
pub const EXIT_RESTART: i32 = 75;

/// A running `update-notice`, `restart` or `shutdown` countdown.
#[derive(Clone, Debug)]
pub struct RestartCountdown {
    pub ends: Instant,
    pub reason: String,
    pub kind: StopKind,
    /// First entry of [`NOTICE_MARKS`] not told yet.
    next: usize,
}

/// What a countdown wants at a tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CountdownStep {
    Wait,
    Notice(u32),
    Done,
}

impl RestartCountdown {
    /// Starts at `seconds` (1..=3600); the first notice goes out at once.
    pub fn new(now: Instant, seconds: u32, reason: &str) -> Self {
        let secs = seconds.clamp(1, 3600);
        Self { ends: now + std::time::Duration::from_secs(u64::from(secs)), reason: reason.to_owned(), kind: StopKind::Update, next: 0 }
    }

    pub fn step(&mut self, now: Instant) -> CountdownStep {
        let left = self.ends.saturating_duration_since(now);
        if left.is_zero() {
            return CountdownStep::Done;
        }
        let left = left.as_secs() as u32 + u32::from(left.subsec_nanos() > 0);
        if self.next == 0 {
            // The opening notice, then only marks below it.
            while self.next < NOTICE_MARKS.len() && NOTICE_MARKS[self.next] >= left {
                self.next += 1;
            }
            return CountdownStep::Notice(left);
        }
        if self.next < NOTICE_MARKS.len() && left <= NOTICE_MARKS[self.next] {
            while self.next < NOTICE_MARKS.len() && NOTICE_MARKS[self.next] >= left {
                self.next += 1;
            }
            return CountdownStep::Notice(left);
        }
        CountdownStep::Wait
    }
}

/// Console replies and the update countdown.
#[derive(Debug, Default)]
pub struct Ops {
    /// Replies to the console command being run ([`CONSOLE_ID`]).
    console_out: Vec<String>,
    pub(super) restart: Option<RestartCountdown>,
    /// The countdown reached 0: the host stops (and starts again for a restart).
    pub(super) exit: Option<ExitKind>,
}

/// [`split_target`] for the other command modules.
pub(super) fn split_target_pub(rest: &str) -> (String, String) {
    split_target(rest)
}

/// `17`, `ID17` or `No.17` → 17.
fn player_number(t: &str) -> Option<u32> {
    let d = t.get(..3).filter(|p| p.eq_ignore_ascii_case("no.")).map_or(t, |_| &t[3..]);
    let d = d.get(..2).filter(|p| p.eq_ignore_ascii_case("id")).map_or(d, |_| &d[2..]);
    (!d.is_empty() && d.bytes().all(|b| b.is_ascii_digit())).then(|| d.parse().ok()).flatten().filter(|&n| n > 0)
}

/// Who a moderation command is about: online, or offline by player number.
#[derive(Clone, Debug)]
pub(super) struct Target {
    pub online: Option<u16>,
    /// `players.txt` key (`None`: online but not identified yet, e.g. not verified).
    pub key: Option<String>,
    pub name: String,
    pub number: Option<u32>,
    pub rank: u8,
}

impl Target {
    /// `Bob (No.5)`.
    pub fn label(&self) -> String {
        self.number.map_or_else(|| self.name.clone(), |n| format!("{} (ID {n})", self.name))
    }
}

/// Drops control characters and outer spaces.
fn clean(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).collect::<String>().trim().to_owned()
}

/// Splits `"name rest"` or `"\"two words\" rest"` into the player token and the rest.
fn split_target(rest: &str) -> (String, String) {
    let rest = rest.trim_start();
    if let Some(q) = rest.strip_prefix('"')
        && let Some((name, after)) = q.split_once('"')
    {
        return (name.to_owned(), after.trim().to_owned());
    }
    match rest.split_once(char::is_whitespace) {
        Some((a, b)) => (a.to_owned(), b.trim().to_owned()),
        None => (rest.to_owned(), String::new()),
    }
}

impl Server {
    /// An online player by player number (`17` or `No.17`), session id (`#5`, or plain digits
    /// no one online has as number), exact name (case ignored) or a prefix only one name has.
    pub(super) fn find_player(&self, token: &str) -> Option<u16> {
        let t = token.trim();
        if let Some(id) = t.strip_prefix('#').and_then(|d| d.parse::<u16>().ok()) {
            return self.clients.iter().any(|c| c.id == id).then_some(id);
        }
        let t = t.trim_start_matches('#');
        if t.is_empty() {
            return None;
        }
        if let Some(n) = player_number(t)
            && let Some(c) = self.clients.iter().find(|c| c.number == Some(n))
        {
            return Some(c.id);
        }
        if let Ok(id) = t.parse::<u16>()
            && self.clients.iter().any(|c| c.id == id)
        {
            return Some(id);
        }
        if let Some(c) = self.clients.iter().find(|c| c.name.eq_ignore_ascii_case(t)) {
            return Some(c.id);
        }
        let low = t.to_lowercase();
        let mut hits = self.clients.iter().filter(|c| c.name.to_lowercase().starts_with(&low));
        match (hits.next(), hits.next()) {
            (Some(c), None) => Some(c.id),
            _ => None,
        }
    }

    /// A player online ([`Self::find_player`]) or, by player number, one in `players.txt`.
    pub(super) fn resolve_target(&self, token: &str) -> Option<Target> {
        if let Some(id) = self.find_player(token) {
            let c = self.clients.iter().find(|c| c.id == id)?;
            return Some(Target { online: Some(id), key: c.number_key.clone(), name: c.name.clone(), number: c.number, rank: self.role_of(id).0 });
        }
        let t = token.trim();
        let n = if t.starts_with('#') { None } else { player_number(t) }?;
        let (key, e) = self.players.find(n)?;
        Some(Target { online: None, key: Some(key.to_owned()), name: e.name.clone(), number: Some(n), rank: self.role_of_key(key).0 })
    }

    /// `/kick` `/ban` `/bring` checks: not yourself, and only someone of lower rank.
    pub(super) fn may_act_on(&self, sender: u16, t: &Target) -> Result<(), String> {
        if t.online == Some(sender) {
            return Err("You can't do that to yourself".to_owned());
        }
        if !outranks(self.actor_rank(sender), t.rank) {
            return Err(if t.rank == role::OWNER { format!("{} is an owner: only the server console can do that", t.name) } else { format!("{} has the same rank as you or higher", t.name) });
        }
        Ok(())
    }

    /// Sends `items` to `id` joined by `sep`, as few chat lines as fit.
    fn tell_packed(&mut self, id: u16, items: Vec<String>, sep: &str, now: Instant) -> Vec<Datagram> {
        let mut out = Vec::new();
        let mut line = String::new();
        for item in items {
            if !line.is_empty() && line.len() + item.len() + sep.len() > 150 {
                out.extend(self.tell(id, &std::mem::take(&mut line), now));
            }
            if !line.is_empty() {
                line.push_str(sep);
            }
            line.push_str(&item);
        }
        if !line.is_empty() {
            out.extend(self.tell(id, &line, now));
        }
        out
    }

    pub(super) fn name_of(&self, id: u16) -> String {
        if id == CONSOLE_ID {
            return "Server".to_owned();
        }
        self.clients.iter().find(|c| c.id == id).map_or_else(|| format!("Player {id}"), |c| c.name.clone())
    }

    /// Queues `payload` (stamped `stamp`) to player `id` and flushes it.
    pub(super) fn send_event(&mut self, id: u16, stamp: u16, payload: EventPayload, now: Instant) -> Vec<Datagram> {
        let Some(i) = self.clients.iter().position(|c| c.id == id) else { return Vec::new() };
        self.clients[i].reliable.enqueue(stamp, payload);
        self.flush_reliable_for(i, now)
    }

    /// Sends player `id` to `pos` (next to player `to`, 0 for a spot) and fences off the states
    /// still coming from where they were ([`super::Client::fence`]).
    pub(super) fn send_teleport(&mut self, id: u16, to: u16, pos: [f32; 3], now: Instant) -> Vec<Datagram> {
        if let Some(c) = self.clients.iter_mut().find(|c| c.id == id) {
            c.fence = Some((pos, now + super::FENCE_FOR));
        }
        self.send_event(id, 0, encode_teleport(to, pos), now)
    }

    /// Sends `who` the place next to `to`, if `to` has been seen somewhere.
    pub(super) fn grant_teleport(&mut self, who: u16, to: u16, now: Instant) -> Vec<Datagram> {
        let Some(pos) = self.clients.iter().find(|c| c.id == to).and_then(|c| c.pos()) else {
            return self.tell(who, "Their position isn't known yet; try again in a moment", now);
        };
        self.cfg.logger.info(format!("[teleport] {} -> {}", self.name_of(who), self.name_of(to)));
        self.send_teleport(who, to, pos, now)
    }

    /// Applies finished `/auth` checks (called from `tick`).
    pub(super) fn finish_account_checks(&mut self, now: Instant) -> Vec<Datagram> {
        let mut out = Vec::new();
        while let Ok((id, asked_as, result)) = self.account_checks.rx.try_recv() {
            // The id may belong to someone else by now: only the same player gets it.
            let Some(c) = self.clients.iter_mut().find(|c| c.id == id && c.name == asked_as) else { continue };
            match result {
                Ok((account_id, account, avatar)) => {
                    // Also drop bidi/zero-width marks, which `is_control` lets through.
                    let account: String = clean(&account)
                        .chars()
                        .filter(|c| !matches!(c, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}'))
                        .take(32)
                        .collect();
                    self.cfg.logger.info(format!("[account] {asked_as} (id={id}) verified as Fluxer {account} (picture: {})", if avatar.is_some() { "yes" } else { "none" }));
                    c.account = Some(account.clone());
                    c.account_id = Some(account_id.clone());
                    c.avatar = avatar.clone();
                    // A ban on the account holds whatever name they joined with.
                    if let Some(ban) = self.bans.find(&[&account_id], None, unix_now()) {
                        self.cfg.logger.warn(format!("[account] {asked_as} (id={id}) is banned (ban #{} {})", ban.id, ban.how_long()));
                        out.extend(self.kick(id, Some(&ban.refusal()), now));
                        continue;
                    }
                    out.extend(self.tell(id, &format!("Account verified: {account}"), now));
                    if let Some(hash) = avatar {
                        out.extend(self.tell_player_avatar(id, &hash, now));
                    }
                    out.extend(self.econ_attach(id, now));
                    out.extend(self.number_attach(id, now));
                    out.extend(self.send_role(id, now));
                    out.extend(self.gate_next(id, now));
                }
                Err(e) => {
                    self.cfg.logger.warn(format!("[account] {asked_as} (id={id}) not verified: {e}"));
                    out.extend(self.tell(id, "Your account could not be verified", now));
                }
            }
        }
        out
    }

    /// [`Self::tell`] for a refused race or duel command, also written to the server log.
    pub(super) fn refuse(&mut self, id: u16, text: &str, now: Instant) -> Vec<Datagram> {
        let who = self.name_of(id);
        self.cfg.logger.info(format!("[refused] {who} (#{id}): {text}"));
        self.tell(id, text, now)
    }

    pub(super) fn tell(&mut self, id: u16, text: &str, now: Instant) -> Vec<Datagram> {
        if id == CONSOLE_ID {
            self.ops.console_out.push(text.to_owned());
            return Vec::new();
        }
        self.send_event(id, 0, encode_info(text), now)
    }

    /// Co-op: a player's game reports its story state (`/coopstory <mission 0|1> <cutscene 0|1>
    /// <hash hex>`, sent by the mod on change). Kept for zones and story rules, relayed to the
    /// other co-op players. Answers nobody (it is not typed by people).
    fn coop_story_state(&mut self, sender: u16, rest: &str, now: Instant) -> Vec<Datagram> {
        let mut w = rest.split_whitespace();
        let (Some(m), Some(c), Some(h)) = (w.next(), w.next(), w.next().and_then(|h| u32::from_str_radix(h, 16).ok())) else {
            return Vec::new();
        };
        let story = (m == "1", c == "1", h);
        // 0.17.1: the partner character the save can switch to (absent from older mods).
        let partner = w.next().and_then(|p| u32::from_str_radix(p, 16).ok());
        let Some(idx) = self.clients.iter().position(|c| c.id == sender) else { return Vec::new() };
        if partner.is_some() && self.clients[idx].coop_partner != partner {
            self.clients[idx].coop_partner = partner;
            let name = self.clients[idx].name.clone();
            self.cfg.logger.info(format!("[coop] {name}'s story can switch to: {}", match partner { Some(0) => "nobody (one story character only)".to_string(), Some(p) => format!("{p:#x}"), None => String::new() }));
        }
        if !self.cfg.coop || self.clients[idx].coop_story == story {
            return Vec::new();
        }
        let was = std::mem::replace(&mut self.clients[idx].coop_story, story);
        if story.0 && !was.0 {
            // A new mission: its cutscenes count from 1 again.
            let c = &mut self.clients[idx];
            (c.coop_scene, c.coop_released, c.coop_skip) = (0, 0, false);
        }
        let name = self.name_of(sender);
        self.cfg.logger.info(format!(
            "[coop] {name}: on a mission {} (mission {h:#x}), cutscene {}{}",
            story.0,
            story.1,
            if story.0 && !was.0 { "; story character rules wait until the mission ends, and this player owns the people around it" } else { "" }
        ));
        let ids: Vec<u16> = self.clients.iter().filter(|c| c.id != sender && c.caps & caps::COOP != 0).map(|c| c.id).collect();
        let mut out = self.coop_same_mission_lines(sender, was, story, now);
        for id in ids {
            out.extend(self.send_event(id, 0, crate::session_events::encode_coop_story(sender, story.0, story.1, h), now));
        }
        // Someone left the mission: whoever waits for them at a cutscene goes on.
        out.extend(self.coop_release_ready(now));
        if was.1 && !story.1 {
            out.extend(self.coop_bring_waiting_players(now));
        } else if story.1 && !was.1 {
            out.extend(self.coop_tell_waiting_players(sender, now));
        }
        out
    }

    /// Co-op (0.20.0): who plays Jason, Lucia or their own character, read from the model each
    /// player's states show (two may play the same one). Sent to every co-op player when it
    /// changes and to each newcomer once (1 Hz, with the roster).
    pub(super) fn coop_picks_tick(&mut self, now: Instant) -> Vec<Datagram> {
        use crate::session_events::coop_role;
        if !self.cfg.coop {
            return Vec::new();
        }
        let picks: Vec<(u16, u8, String)> = self
            .clients
            .iter()
            .filter(|c| c.caps & caps::COOP != 0 && !c.tools.invisible)
            .filter_map(|c| {
                let role = match c.last_state?.model_hash {
                    0 => return None,
                    m if m == super::STORY_MODELS[1] => coop_role::JASON,
                    m if m == super::STORY_MODELS[0] => coop_role::LUCIA,
                    _ => coop_role::OWN,
                };
                Some((c.id, role, c.name.clone()))
            })
            .collect();
        if picks != self.coop_picks.0 {
            let desc: Vec<String> = picks.iter().map(|(_, r, n)| format!("{n}: {}", ["Jason", "Lucia", "own character"][usize::from(*r)])).collect();
            self.cfg.logger.info(format!("[coop] who plays whom: {}", if desc.is_empty() { "nobody yet".into() } else { desc.join(", ") }));
            self.coop_picks = (picks, Vec::new());
        }
        let to: Vec<u16> = self.clients.iter().filter(|c| c.caps & caps::COOP != 0 && !self.coop_picks.1.contains(&c.id)).map(|c| c.id).collect();
        let mut out = Vec::new();
        for id in to {
            self.coop_picks.1.push(id);
            let payload = crate::session_events::encode_coop_picks(id, &self.coop_picks.0);
            out.extend(self.send_event(id, 0, payload, now));
        }
        let clients = &self.clients;
        self.coop_picks.1.retain(|id| clients.iter().any(|c| c.id == *id));
        out
    }

    /// Co-op: each game runs its own copy of a mission, so it counts in a player's story only
    /// when their own copy ends. Players on the same mission (same mission hash) are told when
    /// one copy ends (the game does not tell us passed or failed) and when they start it together.
    fn coop_same_mission_lines(&mut self, sender: u16, was: (bool, bool, u32), story: (bool, bool, u32), now: Instant) -> Vec<Datagram> {
        let hash = if story.0 && !was.0 { story.2 } else if was.0 && !story.0 { was.2 } else { return Vec::new() };
        if hash == 0 {
            return Vec::new();
        }
        let others: Vec<u16> = self
            .clients
            .iter()
            .filter(|c| c.id != sender && c.caps & caps::COOP != 0 && c.coop_story.0 && c.coop_story.2 == hash)
            .map(|c| c.id)
            .collect();
        if others.is_empty() {
            return Vec::new();
        }
        let name = self.name_of(sender);
        let names = others.iter().map(|&id| self.name_of(id)).collect::<Vec<_>>().join(", ");
        let mut out = Vec::new();
        if story.0 {
            self.cfg.logger.info(format!("[coop] {name} starts mission {hash:#x} that {names} also play: each game runs its own copy"));
            let line = format!("{names} play this mission too. Each game runs its own copy: it counts in your story when you finish it in yours");
            out.extend(self.tell(sender, &line, now));
            return out;
        }
        self.cfg.logger.info(format!("[coop] {name}'s copy of mission {hash:#x} ended; still on it: {names}"));
        let line = format!("{name}'s copy of this mission ended (passed, failed or quit: the game does not say). Yours goes on: finish it in your game so it counts in your story");
        for id in others {
            out.extend(self.tell(id, &line, now));
        }
        out.extend(self.tell(sender, &format!("{names} still play this mission in their own game: it counts for them when they finish it"), now));
        out
    }

    /// Co-op players on a story mission (they play its cutscenes); the others wait for them.
    fn coop_on_mission(&self) -> Vec<usize> {
        (0..self.clients.len()).filter(|&i| self.clients[i].caps & caps::COOP != 0 && self.clients[i].coop_story.0).collect()
    }

    /// `/coopscene <n>`: this player's game reached cutscene `n` of its mission (and holds at its
    /// first frame if others are on the mission too).
    fn coop_scene(&mut self, sender: u16, rest: &str, now: Instant) -> Vec<Datagram> {
        let Some(n) = rest.split_whitespace().next().and_then(|w| w.parse::<u32>().ok()) else { return Vec::new() };
        let Some(idx) = self.clients.iter().position(|c| c.id == sender) else { return Vec::new() };
        if !self.cfg.coop {
            return Vec::new();
        }
        let c = &mut self.clients[idx];
        (c.coop_scene, c.coop_skip) = (c.coop_scene.max(n), false);
        let name = c.name.clone();
        self.cfg.logger.info(format!("[coop] {name} reached step {n} of the mission (cutscene or mission scene)"));
        let mut out = self.coop_release_ready(now);
        // Still held: the others on the mission are told where to go.
        if self.clients[idx].coop_released < n {
            let late: Vec<u16> =
                self.coop_on_mission().into_iter().filter(|&i| self.clients[i].coop_scene < n).map(|i| self.clients[i].id).collect();
            for id in late {
                let line = format!("{name} waits for you at the next mission step: go to them and press the same button (up to 60 s)");
                out.extend(self.tell(id, &line, now));
            }
        }
        out
    }

    /// Lets every held cutscene play once all players on the mission reached it.
    fn coop_release_ready(&mut self, now: Instant) -> Vec<Datagram> {
        let on = self.coop_on_mission();
        let Some(all_reached) = on.iter().map(|&i| self.clients[i].coop_scene).min() else { return Vec::new() };
        let mut out = Vec::new();
        for i in on {
            let c = &mut self.clients[i];
            if c.coop_scene > c.coop_released && c.coop_scene <= all_reached {
                c.coop_released = c.coop_scene;
                let (id, scene, name) = (c.id, c.coop_scene, c.name.clone());
                self.cfg.logger.info(format!("[coop] cutscene {scene}: everyone is there, {name} lets it play"));
                out.extend(self.send_event(id, 0, crate::session_events::encode_coop_release(scene), now));
            }
        }
        out
    }

    /// `/coopskip`: a vote to skip the cutscene playing now. Everyone in it must vote.
    fn coop_skip_vote(&mut self, sender: u16, now: Instant) -> Vec<Datagram> {
        let Some(idx) = self.clients.iter().position(|c| c.id == sender) else { return Vec::new() };
        if !self.cfg.coop || self.clients[idx].coop_skip {
            return Vec::new();
        }
        self.clients[idx].coop_skip = true;
        let watching: Vec<usize> = self.coop_on_mission().into_iter().filter(|&i| self.clients[i].coop_story.1).collect();
        let votes = watching.iter().filter(|&&i| self.clients[i].coop_skip).count();
        let name = self.name_of(sender);
        self.cfg.logger.info(format!("[coop] {name} votes to skip the cutscene ({votes}/{})", watching.len()));
        let mut out = Vec::new();
        if votes >= watching.len() {
            for i in watching {
                self.clients[i].coop_skip = false;
                let (id, scene) = (self.clients[i].id, self.clients[i].coop_scene);
                out.extend(self.send_event(id, 0, crate::session_events::encode_coop_skip(scene), now));
            }
        } else {
            let line = format!("{name} wants to skip the cutscene ({votes}/{}): press skip to agree", watching.len());
            for id in watching.iter().map(|&i| self.clients[i].id).collect::<Vec<_>>() {
                out.extend(self.tell(id, &line, now));
            }
        }
        out
    }

    /// `/coopchoice <control hex>`: a vote for a lock-on option (talk, insult, accept...). When
    /// everyone on the mission voted, the most voted wins (a tie: the first vote) and every one
    /// of them presses it.
    fn coop_choice_vote(&mut self, sender: u16, rest: &str, now: Instant) -> Vec<Datagram> {
        let Some(control) = rest.split_whitespace().next().and_then(|w| u32::from_str_radix(w, 16).ok()) else { return Vec::new() };
        let Some(idx) = self.clients.iter().position(|c| c.id == sender) else { return Vec::new() };
        if !self.cfg.coop {
            return Vec::new();
        }
        self.coop_choice_seq += 1;
        self.clients[idx].coop_choice = Some((control, self.coop_choice_seq));
        let on = self.coop_on_mission();
        let votes: Vec<(u32, u64)> = on.iter().filter_map(|&i| self.clients[i].coop_choice).collect();
        let name = self.name_of(sender);
        self.cfg.logger.info(format!("[coop] {name} chose option {control:#010x} ({}/{})", votes.len(), on.len()));
        let mut out = Vec::new();
        if votes.len() < on.len() {
            let line = format!("{name} chose an option ({}/{}): lock on to the same person and choose yours, it counts as a vote", votes.len(), on.len());
            for id in on.iter().filter(|&&i| self.clients[i].coop_choice.is_none()).map(|&i| self.clients[i].id).collect::<Vec<_>>() {
                out.extend(self.tell(id, &line, now));
            }
            return out;
        }
        let winner = coop_choice_winner(&votes);
        let agree = votes.iter().filter(|v| v.0 == winner).count();
        self.cfg.logger.info(format!("[coop] option {winner:#010x} chosen by {agree} of {}", votes.len()));
        let line = if agree == votes.len() {
            "Everyone chose the same option".to_string()
        } else {
            format!("Different options: {agree} of {} chose the one played (a tie goes to the first choice)", votes.len())
        };
        for i in on {
            self.clients[i].coop_choice = None;
            let id = self.clients[i].id;
            out.extend(self.send_event(id, 0, crate::session_events::encode_coop_choice(winner), now));
            out.extend(self.tell(id, &line, now));
        }
        out
    }

    /// A cutscene started for `lead`: the players who are not on the mission wait.
    fn coop_tell_waiting_players(&mut self, lead: u16, now: Instant) -> Vec<Datagram> {
        let name = self.name_of(lead);
        let waiting: Vec<u16> = self.clients.iter().filter(|c| c.caps & caps::COOP != 0 && !c.coop_story.0).map(|c| c.id).collect();
        let mut out = Vec::new();
        for id in waiting {
            out.extend(self.tell(id, &format!("{name} is in a story cutscene: wait, you will be brought to them after it"), now));
        }
        out
    }

    /// After a cutscene (nobody on the mission in one any more): players not on the mission who
    /// are far from it are brought next to the nearest player on it.
    fn coop_bring_waiting_players(&mut self, now: Instant) -> Vec<Datagram> {
        let on = self.coop_on_mission();
        if on.iter().any(|&i| self.clients[i].coop_story.1) {
            return Vec::new();
        }
        let leads: Vec<(u16, [f32; 3])> = on.iter().filter_map(|&i| Some((self.clients[i].id, self.clients[i].pos()?))).collect();
        let mut moves = Vec::new();
        for c in self.clients.iter().filter(|c| c.caps & caps::COOP != 0 && !c.coop_story.0) {
            let Some(p) = c.pos() else { continue };
            let near = leads.iter().map(|&(id, lp)| (id, lp, coop_dist(p, lp))).min_by(|a, b| a.2.total_cmp(&b.2));
            if let Some((to, lp, d)) = near
                && d > COOP_BRING_FROM_M
            {
                moves.push((c.id, to, lp));
            }
        }
        let mut out = Vec::new();
        for (id, to, pos) in moves {
            self.cfg.logger.info(format!("[coop] bringing {} next to {} after the cutscene", self.name_of(id), self.name_of(to)));
            out.extend(self.send_teleport(id, to, pos, now));
        }
        out
    }

    fn extras(&self, id: u16) -> bool {
        self.clients.iter().any(|c| c.id == id && c.caps & caps::SERVER_EXTRAS != 0)
    }

    /// Runs one `/command` from `sender`. Every outcome answers the sender with something.
    pub(super) fn run_command(&mut self, sender: u16, raw: &str, now: Instant) -> Vec<Datagram> {
        let raw = clean(raw);
        let (cmd, rest) = match raw.split_once(char::is_whitespace) {
            Some((c, r)) => (c.to_lowercase(), r.trim().to_owned()),
            None => (raw.to_lowercase(), String::new()),
        };
        // Held at the join gate: only what gets them in (the mod's own commands wait).
        if let Some(i) = self.clients.iter().position(|c| c.id == sender)
            && self.held(i)
            && !Self::allowed_while_held(&cmd)
        {
            return Vec::new();
        }
        if cmd == "/account" {
            return self.account_command(sender, &rest, now);
        }
        let perms = self.perms_of(sender);
        let me = self.name_of(sender);
        if let Some(out) = self.econ_command(sender, &cmd, &rest, perms, now) {
            return out;
        }
        if let Some(out) = self.calls_command(sender, &cmd, &rest, now) {
            return out;
        }
        if cmd == "/coopstory" {
            return self.coop_story_state(sender, &rest, now);
        }
        if cmd == "/coopscene" {
            return self.coop_scene(sender, &rest, now);
        }
        if cmd == "/coopskip" {
            return self.coop_skip_vote(sender, now);
        }
        if cmd == "/coopchoice" {
            return self.coop_choice_vote(sender, &rest, now);
        }
        let mut out = Vec::new();
        if TALK_COMMANDS.contains(&cmd.as_str()) && self.refuse_if_muted(sender, now, &mut out) {
            return out;
        }
        match cmd.as_str() {
            "/w" | "/whisper" | "/msg" | "/pm" | "/tell" => {
                let (who, text) = split_target(&rest);
                if text.is_empty() {
                    return self.tell(sender, "Usage: /w <player> <text>", now);
                }
                let Some(to) = self.find_player(&who) else {
                    return self.tell(sender, &format!("No player called '{who}' here"), now);
                };
                if to == sender {
                    return self.tell(sender, "That's you", now);
                }
                let incoming = if self.extras(to) {
                    (0, encode_whisper(sender, false, &text))
                } else {
                    (sender, EventPayload::Chat { text: format!("(whisper) {text}") })
                };
                out.extend(self.send_event(to, incoming.0, incoming.1, now));
                out.extend(self.send_event(sender, 0, encode_whisper(to, true, &text), now));
                self.cfg.logger.info(format!("[chat] whisper {me} -> {}", self.name_of(to)));
            }
            "/me" => {
                if rest.is_empty() {
                    return self.tell(sender, "Usage: /me <action>", now);
                }
                let ids: Vec<u16> = self.clients.iter().map(|c| c.id).collect();
                for id in ids {
                    let ev = if self.extras(id) {
                        (0, encode_emote(sender, &rest))
                    } else {
                        (sender, EventPayload::Chat { text: format!("* {rest}") })
                    };
                    out.extend(self.send_event(id, ev.0, ev.1, now));
                }
            }
            "/l" | "/local" | "/near" | "/nearby" => {
                if rest.is_empty() {
                    return self.tell(sender, "Usage: /l <text> (heard within a short distance)", now);
                }
                let Some(at) = self.clients.iter().find(|c| c.id == sender).and_then(|c| c.pos()) else {
                    return self.tell(sender, "Your position isn't known yet; try again in a moment", now);
                };
                let reach = self.cfg.nearby_chat_m;
                let near: Vec<u16> = self
                    .clients
                    .iter()
                    .filter(|c| c.id != sender && c.pos().is_some_and(|p| vec3_dist(p, at) <= reach))
                    .map(|c| c.id)
                    .collect();
                for &id in &near {
                    let ev = if self.extras(id) {
                        (0, encode_nearby(sender, &rest))
                    } else {
                        (sender, EventPayload::Chat { text: format!("(nearby) {rest}") })
                    };
                    out.extend(self.send_event(id, ev.0, ev.1, now));
                }
                out.extend(self.send_event(sender, 0, encode_nearby(sender, &rest), now));
                if near.is_empty() {
                    out.extend(self.tell(sender, &format!("Nobody within {reach:.0} m heard that"), now));
                }
            }
            "/tp" | "/goto" => {
                let Some(to) = self.find_player(rest.trim()) else {
                    return self.tell(sender, &format!("No player called '{}' here", rest.trim()), now);
                };
                if to == sender {
                    return self.tell(sender, "That's you", now);
                }
                let mode = if perms & perm::TP != 0 { TeleportMode::On } else { self.cfg.teleport };
                match mode {
                    TeleportMode::Off => return self.tell(sender, "Teleport is off on this server", now),
                    TeleportMode::On => out.extend(self.grant_teleport(sender, to, now)),
                    TeleportMode::Ask => {
                        if !self.extras(to) {
                            return self.tell(sender, "They can't answer teleport asks (older mod)", now);
                        }
                        self.teleport_asks.insert(to, (sender, now));
                        out.extend(self.send_event(to, 0, encode_teleport_ask(sender), now));
                        let them = self.name_of(to);
                        out.extend(self.tell(sender, &format!("Asked {them}; waiting for them to accept"), now));
                        self.cfg.logger.info(format!("[teleport] {me} asked to go to {them}"));
                    }
                }
            }
            "/duel" | "/1v1" => out.extend(self.duel_command(sender, &rest, now)),
            "/race" => out.extend(self.race_command(sender, &rest, perms, now)),
            "/tdm" => out.extend(self.tdm_command(sender, &rest, perms, now)),
            "/duelrules" => out.extend(self.duel_rules(sender, &rest, perms & perm::RULES != 0, now)),
            "/forfeit" | "/giveup" => out.extend(self.end_duel_of(sender, "forfeited", now)),
            "/accept" | "/deny" if self.duel_answer_pending(sender, now) => {
                out.extend(self.duel_answer(sender, cmd == "/accept", now));
            }
            "/accept" | "/deny" => {
                let ask = self.teleport_asks.remove(&sender).filter(|(from, at)| {
                    now.saturating_duration_since(*at) <= TELEPORT_ASK_TTL && self.clients.iter().any(|c| c.id == *from)
                });
                let Some((from, _)) = ask else {
                    return self.tell(sender, "Nobody is asking to teleport to you", now);
                };
                let from_name = self.name_of(from);
                if cmd == "/accept" {
                    out.extend(self.grant_teleport(from, sender, now));
                    out.extend(self.tell(sender, &format!("{from_name} is on the way"), now));
                } else {
                    out.extend(self.tell(from, &format!("{me} said no to the teleport"), now));
                    out.extend(self.tell(sender, "Teleport refused", now));
                }
            }
            "/rules" => out.extend(self.rules_command(sender, &rest, now)),
            "/accounts" => out.extend(self.accounts_command(sender, &rest, now)),
            "/auth" => {
                if self.cfg.accounts_url.is_empty() || self.cfg.server_accounts {
                    // Mods send this on every join; a server that doesn't check stays quiet.
                    // With server accounts players are known by those, not by Fluxer.
                    return Vec::new();
                }
                if rest.len() != 32 || !rest.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return self.tell(sender, "Usage: /auth <ticket> (sent by the mod when you are signed in)", now);
                }
                let (url, ticket, tx, verify) =
                    (self.cfg.accounts_url.clone(), rest.to_ascii_lowercase(), self.account_checks.tx.clone(), self.account_checks.verifier.clone());
                let asked_as = me.clone();
                let spawned = std::thread::Builder::new().name("mp-account-check".into()).spawn(move || {
                    let _ = tx.send((sender, asked_as, verify(&url, &ticket)));
                });
                if spawned.is_err() {
                    return self.tell(sender, "Your account could not be verified", now);
                }
            }
            "/players" | "/who" => {
                let mut line = String::new();
                let list: Vec<String> = self
                    .clients
                    .iter()
                    .map(|c| {
                        let no = c.number.map_or(String::new(), |n| format!(" ID {n}"));
                        match &c.account {
                            Some(a) if *a != c.name => format!("#{} {}{no} [{a}] ({} ms)", c.id, c.name, c.ping_ms),
                            Some(_) => format!("#{} {}{no} [verified] ({} ms)", c.id, c.name, c.ping_ms),
                            None => format!("#{} {}{no} ({} ms)", c.id, c.name, c.ping_ms),
                        }
                    })
                    .collect();
                for item in list {
                    if line.len() + item.len() + 3 > 150 {
                        out.extend(self.tell(sender, &std::mem::take(&mut line), now));
                    }
                    if !line.is_empty() {
                        line.push_str(" | ");
                    }
                    line.push_str(&item);
                }
                if !line.is_empty() {
                    out.extend(self.tell(sender, &line, now));
                }
            }
            "/help" | "/?" => {
                out.extend(self.tell(sender, HELP, now));
                let (r, _) = self.role_of(sender);
                let mine: Vec<String> = STAFF_HELP.iter().filter(|(need, _)| perms & need != 0).map(|(_, h)| (*h).to_owned()).collect();
                if !mine.is_empty() {
                    out.extend(self.tell(sender, &format!("{} commands (<player> = name or number):", role_name(r)), now));
                    out.extend(self.tell_packed(sender, mine, "   ", now));
                }
            }
            "/whoami" => {
                let (r, p) = self.role_of(sender);
                let Some(c) = self.clients.iter().find(|c| c.id == sender) else { return self.tell(sender, "You are the server console", now) };
                let no = c.number.map_or_else(|| "no Player ID yet".to_owned(), |n| format!("Player ID {n}"));
                let acc = c.account_id.clone().unwrap_or_else(|| "not signed in".to_owned());
                let line = format!("{}, {no}, account {acc}, role {}{}", c.name, role_name(r), if p != 0 { format!(" (can: {})", perm::names(p)) } else { String::new() });
                out.extend(self.tell(sender, &line, now));
            }
            "/report" => out.extend(self.report_command(sender, &rest, now)),
            "/mute" => out.extend(self.mute_command(sender, &rest, true, now)),
            "/unmute" => out.extend(self.mute_command(sender, &rest, false, now)),
            "/invisible" | "/invis" => out.extend(self.invisible_command(sender, &rest, now)),
            "/spectate" | "/spec" => out.extend(self.spectate_command(sender, &rest, now)),
            "/pinfo" => out.extend(self.pinfo_command(sender, &rest, now)),
            "/reports" => out.extend(self.reports_command(sender, &rest, now)),
            "/audit" | "/log" => out.extend(self.audit_command(sender, &rest, now)),
            "/undo" => out.extend(self.undo_command(sender, &rest, now)),
            "/staff" => out.extend(self.staff_command(sender, &rest, now)),
            "/login" => {
                if self.cfg.admin_password.is_empty() {
                    return self.tell(sender, "This server has no admins", now);
                }
                if sender == CONSOLE_ID || self.clients.iter().any(|c| c.id == sender && c.is_admin) {
                    return self.tell(sender, "You are already admin", now);
                }
                // Kicked after 3 wrong ones, so also counted per IP and name across rejoins.
                let keys = self.clients.iter().find(|c| c.id == sender).map_or_else(Vec::new, |c| super::guard::try_keys(c.addr.ip(), &c.name));
                if let Some(wait) = self.login_tries.locked(&keys, now) {
                    return self.tell(sender, &format!("Too many wrong admin passwords: try again in {}", super::guard::wait_text(wait)), now);
                }
                if super::same_secret(&rest, &self.cfg.admin_password) {
                    self.login_tries.success(&keys);
                    if let Some(c) = self.clients.iter_mut().find(|c| c.id == sender) {
                        c.is_admin = true;
                    }
                    self.cfg.logger.info(format!("[admin] {me} (id={sender}) logged in as admin"));
                    self.audit(sender, "login", "", "Admin by password until they leave", None);
                    out.extend(self.tell(sender, "You are admin now. /help lists your commands", now));
                    out.extend(self.send_role(sender, now));
                } else {
                    let fails = self.clients.iter_mut().find(|c| c.id == sender).map_or(0, |c| {
                        c.login_failures = c.login_failures.saturating_add(1);
                        c.login_failures
                    });
                    self.cfg.logger.warn(format!("[admin] wrong /login password from {me} (id={sender}), {fails}/{MAX_LOGIN_FAILURES}"));
                    if self.login_tries.fail(&keys, now) {
                        self.cfg.logger.warn(format!(
                            "[security] {} wrong /login passwords from <ip> as '{me}': that address and name wait {}",
                            super::guard::MAX_TRIES,
                            super::guard::wait_text(super::guard::LOCKOUT)
                        ));
                    }
                    if fails >= MAX_LOGIN_FAILURES {
                        return self.kick(sender, Some("Too many wrong admin passwords"), now);
                    }
                    out.extend(self.tell(sender, "Wrong password", now));
                }
            }
            "/password" => out.extend(self.password_command(sender, &rest, now)),
            "/kick" => {
                if perms & perm::KICK == 0 {
                    return self.tell(sender, "You can't kick (needs the kick permission)", now);
                }
                let (who, reason) = split_target(&rest);
                let Some(t) = self.find_player(&who).and_then(|id| self.resolve_target(&format!("#{id}"))) else {
                    return self.tell(sender, &format!("No player called '{who}' here"), now);
                };
                if let Err(e) = self.may_act_on(sender, &t) {
                    return self.tell(sender, &e, now);
                }
                let note = if reason.is_empty() { "Kicked by the staff".to_owned() } else { format!("Kicked: {reason}") };
                self.audit(sender, "kick", &t.label(), &reason, None);
                out.extend(self.kick(t.online.unwrap_or_default(), Some(&note), now));
                out.extend(self.tell_all(&format!("{} was kicked by {me}", t.name), now));
            }
            "/ban" => out.extend(self.ban_command(sender, &rest, now)),
            "/unban" => out.extend(self.unban_command(sender, &rest, now)),
            "/bans" => {
                if perms & (perm::BAN | perm::UNBAN) == 0 {
                    return self.tell(sender, "You can't see the bans (needs the ban or unban permission)", now);
                }
                self.bans.prune(unix_now());
                let list: Vec<String> = self.bans.entries().iter().map(|e| e.describe()).collect();
                if list.is_empty() {
                    return self.tell(sender, "Nobody is banned", now);
                }
                out.extend(self.tell(sender, &format!("Banned ({}), /unban #<id> lifts one:", list.len()), now));
                for l in list {
                    out.extend(self.tell(sender, &l, now));
                }
            }
            "/bring" => {
                if perms & perm::BRING == 0 {
                    return self.tell(sender, "You can't bring players (needs the bring permission)", now);
                }
                let Some(t) = self.find_player(rest.trim()).and_then(|id| self.resolve_target(&format!("#{id}"))) else {
                    return self.tell(sender, &format!("No player called '{}' here", rest.trim()), now);
                };
                if let Err(e) = self.may_act_on(sender, &t) {
                    return self.tell(sender, &e, now);
                }
                if self.clients.iter().find(|c| c.id == sender).and_then(|c| c.pos()).is_none() {
                    return self.tell(sender, "Your position isn't known yet; try again in a moment", now);
                }
                let target = t.online.unwrap_or_default();
                self.audit(sender, "bring", &t.label(), "", None);
                out.extend(self.grant_teleport(target, sender, now));
                out.extend(self.tell(target, &format!("{me} brought you to them"), now));
                out.extend(self.tell(sender, &format!("Bringing {}", t.name), now));
            }
            "/announce" => {
                if perms & perm::ANNOUNCE == 0 {
                    return self.tell(sender, "You can't announce (needs the announce permission)", now);
                }
                if rest.is_empty() {
                    return self.tell(sender, "Usage: /announce <text>", now);
                }
                self.audit(sender, "announce", "", &rest, None);
                out.extend(self.tell_all(&format!("[Server] {rest}"), now));
            }
            "/update-notice" | "/update-cancel" if perms & perm::UPDATE == 0 => {
                out.extend(self.tell(sender, "You can't do that (needs the update permission)", now));
            }
            "/update-notice" => {
                let (secs, reason) = split_target(&rest);
                let Ok(secs) = secs.parse::<u32>() else {
                    return self.tell(sender, "Usage: /update-notice <seconds> <reason>", now);
                };
                let reason = if reason.is_empty() { "Server update".to_owned() } else { reason };
                self.cfg.logger.info(format!("[admin] {me} started an update countdown: {secs} s, {reason}"));
                self.audit(sender, "update-notice", "", &format!("{secs} s: {reason}"), None);
                self.ops.restart = Some(RestartCountdown::new(now, secs, &reason));
                out.extend(self.restart_tick(now));
                let line = match (&self.ops.restart, &self.ops.exit) {
                    (Some(_), _) => "Countdown started (/update-cancel stops it)",
                    (None, Some(_)) => "Nobody is on the server: stopping for the update now",
                    (None, None) => "Update cancelled: the data could not be saved or backed up (see the log)",
                };
                out.extend(self.tell(sender, line, now));
            }
            "/update-cancel" => {
                match self.ops.restart.as_ref().map(|cd| cd.kind) {
                    None => return self.tell(sender, "No update countdown is running", now),
                    Some(StopKind::Update) => self.ops.restart = None,
                    Some(k) => return self.tell(sender, &format!("A {} countdown is running: /cancel stops it (needs the server_control permission)", k.word()), now),
                }
                self.cfg.logger.info(format!("[admin] {me} cancelled the update countdown"));
                self.audit(sender, "update-cancel", "", "", None);
                let ids: Vec<u16> = self.clients.iter().map(|c| c.id).collect();
                for id in ids {
                    out.extend(self.send_event(id, 0, encode_update_notice(0, ""), now));
                    out.extend(self.tell(id, "[Server] Update cancelled", now));
                }
                out.extend(self.tell(sender, "Update countdown cancelled", now));
            }
            "/restart" | "/shutdown" | "/cancel" | "/mods" | "/status" if perms & perm::SERVER_CONTROL == 0 => {
                out.extend(self.tell(sender, "You can't do that (needs the server_control permission, Owner only unless an owner grants it)", now));
            }
            "/restart" => out.extend(self.stop_command(sender, StopKind::Restart, &rest, now)),
            "/shutdown" => out.extend(self.stop_command(sender, StopKind::Shutdown, &rest, now)),
            "/cancel" => out.extend(self.cancel_command(sender, now)),
            "/mods" => out.extend(self.mods_command(sender, &rest, now)),
            "/status" => {
                for l in self.status_lines(now) {
                    out.extend(self.tell(sender, &l, now));
                }
            }
            _ => match self.res_command(sender, &cmd, &rest, now).or_else(|| self.scripts_command(sender, &cmd, &rest, now)) {
                Some(o) => out.extend(o), // a resource's or an owner script's command
                None => out.extend(self.tell(sender, &format!("Unknown command {cmd}. Type /help"), now)),
            },
        }
        out
    }
}

impl Server {
    /// A line from the server to every player.
    fn tell_all(&mut self, text: &str, now: Instant) -> Vec<Datagram> {
        let ids: Vec<u16> = self.clients.iter().map(|c| c.id).collect();
        let mut out = Vec::new();
        for id in ids {
            out.extend(self.tell(id, text, now));
        }
        out
    }

    /// `/ban <player|number|name> [30m|2h|7d|2w|perm] [reason]`. Online players are banned by
    /// their key and IP and kicked; offline ones by their number, or by a name nobody has.
    fn ban_command(&mut self, sender: u16, rest: &str, now: Instant) -> Vec<Datagram> {
        let perms = self.perms_of(sender);
        if perms & perm::BAN == 0 {
            return self.tell(sender, "You can't ban (needs the ban permission)", now);
        }
        let (who, after) = split_target(rest);
        if who.is_empty() {
            return self.tell(sender, "Usage: /ban <player|number> [30m|2h|7d|2w|perm] [reason]", now);
        }
        let (first, more) = after.split_once(char::is_whitespace).map_or((after.as_str(), ""), |(a, b)| (a, b.trim()));
        let (secs, reason) = match parse_duration(first) {
            Some(d) => (d, more.to_owned()),
            None => (0, after.clone()),
        };
        if (secs == 0 || secs > MAX_TEMP_BAN_SECS) && perms & perm::BAN_PERM == 0 {
            return self.tell(sender, "You can ban for up to 30 days, e.g. /ban <player> 7d <reason> (longer and permanent bans need ban_perm)", now);
        }
        let t = match self.resolve_target(&who) {
            Some(t) => t,
            // Not here and not a number: the name, so it can't come back.
            None if player_number(&who).is_none() && !who.starts_with('#') => {
                let key = format!("name:{}", who.to_lowercase());
                Target { online: None, rank: self.role_of_key(&key).0, number: self.players.number_of(&key), key: Some(key), name: who.clone() }
            }
            None => return self.tell(sender, &format!("No player '{who}' here or in the player list"), now),
        };
        if let Err(e) = self.may_act_on(sender, &t) {
            return self.tell(sender, &e, now);
        }
        let key = t.key.clone().unwrap_or_else(|| format!("name:{}", t.name.to_lowercase()));
        let ip = t.online.and_then(|id| self.clients.iter().find(|c| c.id == id)).map(|c| c.addr.ip());
        let at = unix_now();
        let entry = BanEntry { id: 0, key: key.clone(), name: t.name.clone(), ip, until: if secs == 0 { 0 } else { at + secs }, reason, by: self.name_of(sender), at };
        let (refusal, how_long, reason) = (entry.refusal(), entry.how_long(), entry.reason.clone());
        let mut out = Vec::new();
        let id = match self.bans.add(entry) {
            Ok(id) => id,
            Err(e) => {
                self.cfg.logger.error(format!("[admin] cannot save bans: {e}"));
                out.extend(self.tell(sender, &format!("Not saved to bans.txt: {e}"), now));
                self.bans.by_key(&key).map_or(0, |b| b.id)
            }
        };
        let details = format!("{}{}", if secs == 0 { "permanent".to_owned() } else { first.to_ascii_lowercase() }, if reason.is_empty() { String::new() } else { format!(": {reason}") });
        self.audit(sender, "ban", &t.label(), &details, Some(super::audit::Undo::Ban { id }));
        let online: Vec<u16> = self.clients.iter().filter(|c| Some(c.id) == t.online || c.number_key.as_deref() == Some(key.as_str())).map(|c| c.id).collect();
        for id in &online {
            out.extend(self.kick(*id, Some(&refusal), now));
        }
        if !online.is_empty() {
            out.extend(self.tell_all(&format!("{} was banned by {}", t.name, self.name_of(sender)), now));
        }
        out.extend(self.tell(sender, &format!("Ban #{id}: {} {how_long}{}", t.label(), if online.is_empty() { " (not online)" } else { "" }), now));
        out
    }

    /// `password <new>` / `password off` (console, or an owner in chat): changes the join
    /// password at once and saves it to `server.ini` (comments kept). Never repeated back.
    fn password_command(&mut self, sender: u16, rest: &str, now: Instant) -> Vec<Datagram> {
        if self.role_of(sender).0 != role::OWNER {
            return self.tell(sender, "Only an owner or the server console can change the join password", now);
        }
        let new = rest.trim();
        if new.is_empty() {
            let state = if self.cfg.password.is_empty() { "no join password".to_owned() } else { format!("a join password ({} characters)", self.cfg.password.chars().count()) };
            return self.tell(sender, &format!("The server has {state}{}. password <new> | password off", if self.cfg.private { " and is private" } else { "" }), now);
        }
        let new = if new.eq_ignore_ascii_case("off") { "" } else { new };
        if new.is_empty() && self.cfg.private {
            return self.tell(sender, "This server is private (private = true): it needs a password. Set private = false first", now);
        }
        if let Err(e) = crate::config::valid_password(new) {
            return self.tell(sender, &e, now);
        }
        if let Some(why) = (!new.is_empty()).then(|| crate::config::password_weakness(new)).flatten() {
            return self.tell(sender, &format!("Not changed, too weak: {why}. Make one with: vicelink-server gen-password"), now);
        }
        let mut note = String::new();
        if let Some(ini) = self.cfg.ini_file.clone() {
            let saved = std::fs::read_to_string(&ini)
                .and_then(|text| crate::fsutil::write_atomic(&ini, crate::config::set_ini_value(&text, "password", new).as_bytes()));
            if let Err(e) = saved {
                self.cfg.logger.error(format!("[admin] cannot save the join password to {}: {e}", ini.display()));
                return self.tell(sender, &format!("Not changed: could not save server.ini ({e})"), now);
            }
        } else {
            note = " (this session only: no server.ini)".to_owned();
        }
        self.cfg.password = new.to_owned();
        let what = if new.is_empty() { "turned off".to_owned() } else { format!("set ({} characters)", new.chars().count()) };
        self.audit(sender, "password", "", &what, None);
        self.tell(sender, &format!("Join password {what}{note}. Players already here stay"), now)
    }

    /// `/unban <name|number|#ban id>`: removes the whole ban (account, name and IP).
    fn unban_command(&mut self, sender: u16, rest: &str, now: Instant) -> Vec<Datagram> {
        if self.perms_of(sender) & perm::UNBAN == 0 {
            return self.tell(sender, "You can't unban (needs the unban permission)", now);
        }
        let (who, _) = split_target(rest);
        if who.is_empty() {
            return self.tell(sender, "Usage: /unban <name|number|#ban id> (/bans lists them)", now);
        }
        self.bans.prune(unix_now());
        let by_number = player_number(&who).and_then(|n| self.players.find(n)).and_then(|(k, _)| self.bans.by_key(k)).map(|b| b.id);
        let by_id = who.trim_start_matches('#').parse::<u32>().ok().filter(|id| self.bans.by_id(*id).is_some());
        let found: Vec<u32> = if who.starts_with('#') {
            by_id.into_iter().collect()
        } else if let Some(id) = by_number.or(by_id) {
            vec![id]
        } else {
            let mut ids: Vec<u32> = self.bans.by_name(&who).iter().map(|b| b.id).collect();
            if let Some(b) = self.bans.by_key(&format!("name:{}", who.to_lowercase())) {
                ids.push(b.id);
            }
            ids.sort_unstable();
            ids.dedup();
            ids
        };
        match found[..] {
            [] => self.tell(sender, &format!("'{who}' is not banned (/bans lists the bans)"), now),
            [id] => {
                let entry = match self.bans.remove_id(id) {
                    Ok(e) => e,
                    Err(e) => {
                        self.cfg.logger.error(format!("[admin] cannot save bans: {e}"));
                        return self.tell(sender, &format!("Could not save bans.txt: {e}"), now);
                    }
                };
                let Some(entry) = entry else { return self.tell(sender, &format!("'{who}' is not banned"), now) };
                let name = if entry.name.is_empty() { "That address".to_owned() } else { entry.name.clone() };
                self.audit(sender, "unban", &name, &format!("ban #{id}"), Some(super::audit::Undo::Unban(entry)));
                self.tell(sender, &format!("{name} can join again (ban #{id} removed)"), now)
            }
            _ => {
                let list: Vec<String> = found.iter().filter_map(|id| self.bans.by_id(*id)).map(|b| b.describe()).collect();
                let mut out = self.tell(sender, &format!("More than one ban for '{who}': /unban #<id>"), now);
                for l in list {
                    out.extend(self.tell(sender, &l, now));
                }
                out
            }
        }
    }

    /// Tells everyone a restart is coming. The single place restart notices go out (a later
    /// version may send a countdown event here instead of a chat line).
    pub fn broadcast_restart_notice(&mut self, kind: StopKind, seconds_left: u32, reason: &str, now: Instant) -> Vec<Datagram> {
        // The banner counts down by itself; each mark re-syncs it. Chat keeps a line only at 10 s and up.
        let text = format!("[Server] {} in {seconds_left} s: {reason}", kind.label());
        let banner = kind.banner(reason);
        let ids: Vec<u16> = self.clients.iter().map(|c| c.id).collect();
        let mut out = Vec::new();
        for id in ids {
            out.extend(self.send_event(id, 0, encode_update_notice(seconds_left, &banner), now));
            if seconds_left >= 10 {
                out.extend(self.tell(id, &text, now));
            }
        }
        out
    }

    /// Runs the update / restart / shutdown countdown (called from `tick`). It ends early when
    /// nobody is on the server.
    pub(super) fn restart_tick(&mut self, now: Instant) -> Vec<Datagram> {
        let Some(mut cd) = self.ops.restart.take() else { return Vec::new() };
        let step = if self.clients.is_empty() { CountdownStep::Done } else { cd.step(now) };
        match step {
            CountdownStep::Wait => {
                self.ops.restart = Some(cd);
                Vec::new()
            }
            CountdownStep::Notice(left) => {
                let out = self.broadcast_restart_notice(cd.kind, left, &cd.reason, now);
                self.ops.restart = Some(cd);
                out
            }
            CountdownStep::Done => self.finish_countdown(cd.kind, &cd.reason, now).0,
        }
    }

    /// Once (after a countdown ended and the data was saved and backed up): how the host
    /// should end.
    pub fn take_exit_request(&mut self) -> Option<ExitKind> {
        self.ops.exit.take()
    }

    /// Runs one console line (`ban Bob cheating`) as an admin. Replies come from
    /// [`Server::take_console_out`].
    pub fn console_command(&mut self, line: &str, now: Instant) -> Vec<Datagram> {
        let line = clean(line);
        let (cmd, rest) = match line.split_once(char::is_whitespace) {
            Some((c, r)) => (c.to_lowercase(), r.trim().to_owned()),
            None => (line.to_lowercase(), String::new()),
        };
        match cmd.as_str() {
            "save" => {
                let text = match self.save_all() {
                    Ok(s) => format!("S{}", &s[1..]),
                    Err(e) => format!("Not all saved: {e}"),
                };
                self.tell(CONSOLE_ID, &text, now)
            }
            "backup" => {
                let mut lines = vec![match self.save_all() {
                    Ok(s) => format!("S{}", &s[1..]),
                    Err(e) => format!("Not all saved: {e}"),
                }];
                lines.push(match self.backup_now() {
                    Ok((dir, n)) => format!("Backed up {n} files to {} (the last {} are kept)", dir.display(), crate::fsutil::BACKUPS_KEPT),
                    Err(e) => format!("Backup failed: {}", e.trim_start_matches("backup failed: ")),
                });
                let mut out = Vec::new();
                for l in lines {
                    out.extend(self.tell(CONSOLE_ID, &l, now));
                }
                out
            }
            "status" => {
                let mut out = Vec::new();
                for l in self.status_lines(now) {
                    out.extend(self.tell(CONSOLE_ID, &l, now));
                }
                out
            }
            "say" if !rest.is_empty() => {
                let ids: Vec<u16> = self.clients.iter().map(|c| c.id).collect();
                let mut out = Vec::new();
                for id in ids {
                    out.extend(self.tell(id, &format!("Server: {rest}"), now));
                }
                self.cfg.logger.info("[admin] Server said something in chat");
                out.extend(self.tell(CONSOLE_ID, &format!("Said to {} players", self.clients.len()), now));
                out
            }
            "money" => self.run_command(CONSOLE_ID, &format!("/inv {rest}"), now),
            "scripts" => self.scripts_console(&rest, now),
            "resources" | "refresh" | "start" | "stop" | "ensure" | "packages" => self.res_console(&cmd, &rest, now).unwrap_or_default(),
            "restart" if rest.split_whitespace().next().is_some_and(|n| self.resources.folders().iter().any(|f| f == n)) => self.res_console(&cmd, &rest, now).unwrap_or_default(),
            "player" => {
                let line = match player_number(rest.trim()).and_then(|n| self.players.find(n)) {
                    Some((key, e)) => {
                        let (r, _) = self.role_of_key(key);
                        let ban = self.bans.by_key(key).map_or(String::new(), |b| format!(", banned {} (ban #{})", b.how_long(), b.id));
                        format!(
                            "ID {}: {} ({key}), {}, first seen {}, last seen {} UTC{ban}",
                            e.number,
                            e.name,
                            role_name(r),
                            super::bans::utc_date(e.first_seen),
                            super::bans::utc_date(e.last_seen)
                        )
                    }
                    None => "Usage: player <ID> (a Player ID on this server)".to_owned(),
                };
                self.tell(CONSOLE_ID, &line, now)
            }
            c if CONSOLE_SERVER_COMMANDS.contains(&c) => self.run_command(CONSOLE_ID, &format!("/{cmd} {rest}"), now),
            _ => match self.res_console(&cmd, &rest, now) {
                Some(o) => o, // a resource's own command
                None => self.tell(CONSOLE_ID, &format!("Unknown command: {cmd} (type 'help')"), now),
            },
        }
    }

    /// Replies collected for the console since the last call.
    pub fn take_console_out(&mut self) -> Vec<String> {
        std::mem::take(&mut self.ops.console_out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Spends the ticket `worker_list_and_sign_in_roundtrip` (mp crate) left behind, against
    /// the same local Worker; skipped unless `VICELINK_WORKER_URL` is set.
    #[test]
    #[ignore]
    fn worker_verifies_a_ticket_once() {
        let Ok(base) = std::env::var("VICELINK_WORKER_URL") else { return };
        let ticket = std::fs::read_to_string(std::env::temp_dir().join("g2mp_ticket.txt")).unwrap();
        assert_eq!(super::verify_ticket_http(&base, ticket.trim()).map(|(_, n, _)| n).as_deref(), Ok("Tide"));
        assert!(super::verify_ticket_http(&base, ticket.trim()).is_err());
    }

    #[test]
    fn account_ids_are_plain_file_keys() {
        assert!(super::valid_account_id("fluxer:123456789"));
        for bad in ["fluxer:", "123", "fluxer:a b", "fluxer:a\tb", "name:tide", &format!("fluxer:{}", "1".repeat(65))] {
            assert!(!super::valid_account_id(bad), "{bad}");
        }
    }

    #[test]
    fn json_str_field_reads_escapes() {
        let j = r#"{"account_id":"fluxer:1","name":"Ti\"de \u00e9"}"#;
        assert_eq!(super::json_str_field(j, "name").as_deref(), Some("Ti\"de é"));
        assert_eq!(super::json_str_field(j, "nope"), None);
        assert_eq!(super::json_str_field(r#"{"name":"cut"#, "name"), None);
    }

    #[test]
    fn split_target_handles_quotes() {
        assert_eq!(split_target("Bob hi there"), ("Bob".into(), "hi there".into()));
        assert_eq!(split_target("\"Big Bob\" hi"), ("Big Bob".into(), "hi".into()));
        assert_eq!(split_target("Bob"), ("Bob".into(), String::new()));
    }

    #[test]
    fn countdown_notices_then_done() {
        let t0 = Instant::now();
        let s = std::time::Duration::from_secs;
        let mut cd = RestartCountdown::new(t0, 60, "New version");
        assert_eq!(cd.step(t0), CountdownStep::Notice(60));
        assert_eq!(cd.step(t0 + s(1)), CountdownStep::Wait);
        assert_eq!(cd.step(t0 + s(30)), CountdownStep::Notice(30));
        assert_eq!(cd.step(t0 + s(31)), CountdownStep::Wait);
        assert_eq!(cd.step(t0 + s(50)), CountdownStep::Notice(10));
        // A late tick skips the marks it missed.
        assert_eq!(cd.step(t0 + s(57)), CountdownStep::Notice(3));
        assert_eq!(cd.step(t0 + s(57) + std::time::Duration::from_millis(500)), CountdownStep::Wait);
        assert_eq!(cd.step(t0 + s(58)), CountdownStep::Notice(2));
        assert_eq!(cd.step(t0 + s(59)), CountdownStep::Notice(1));
        assert_eq!(cd.step(t0 + s(60)), CountdownStep::Done);
        let mut short = RestartCountdown::new(t0, 7, "x");
        assert_eq!(short.step(t0), CountdownStep::Notice(7));
        assert_eq!(short.step(t0 + s(2)), CountdownStep::Notice(5));
    }

    #[test]
    fn console_runs_admin_commands_and_the_countdown() {
        let t0 = Instant::now();
        let mut srv = Server::new(crate::Config::default(), t0);
        srv.console_command("ban Ghost", t0);
        assert_eq!(srv.take_console_out(), vec!["Ban #1: Ghost permanently (not online)".to_owned()]);
        assert!(srv.bans.find(&["name:ghost"], None, unix_now()).is_some());
        srv.console_command("bans", t0);
        assert_eq!(srv.take_console_out().last().map(String::as_str), Some("#1 Ghost permanently by Server"));
        srv.console_command("unban ghost", t0);
        assert_eq!(srv.take_console_out(), vec!["Ghost can join again (ban #1 removed)".to_owned()]);
        srv.console_command("kick Nobody", t0);
        assert_eq!(srv.take_console_out(), vec!["No player called 'Nobody' here".to_owned()]);
        srv.console_command("w Bob hi", t0);
        assert_eq!(srv.take_console_out(), vec!["Unknown command: w (type 'help')".to_owned()]);

        srv.console_command("update-cancel", t0);
        assert_eq!(srv.take_console_out(), vec!["No update countdown is running".to_owned()]);
        // Nobody is on: it stops at once (control.rs tests the countdown with players).
        srv.console_command("update-notice 2 New version", t0);
        assert_eq!(srv.take_console_out(), vec!["Nobody is on the server: stopping for the update now".to_owned()]);
        assert_eq!(srv.take_exit_request(), Some(ExitKind::Restart));
        assert_eq!(srv.take_exit_request(), None, "only once");
    }
}

/// Players waiting for a cutscene are brought over only from farther than this.
const COOP_BRING_FROM_M: f32 = 5.0;

fn coop_dist(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

/// Most voted option; a tie goes to the one voted first.
fn coop_choice_winner(votes: &[(u32, u64)]) -> u32 {
    let mut best = (0usize, u64::MAX, 0u32);
    for &(c, _) in votes {
        let n = votes.iter().filter(|v| v.0 == c).count();
        let first = votes.iter().filter(|v| v.0 == c).map(|v| v.1).min().unwrap_or(u64::MAX);
        if n > best.0 || (n == best.0 && first < best.1) {
            best = (n, first, c);
        }
    }
    best.2
}

#[cfg(test)]
mod coop_choice_tests {
    #[test]
    fn majority_then_first_vote() {
        assert_eq!(super::coop_choice_winner(&[(1, 2), (2, 1)]), 2);
        assert_eq!(super::coop_choice_winner(&[(1, 1), (2, 2), (2, 3)]), 2);
        assert_eq!(super::coop_choice_winner(&[(5, 9)]), 5);
    }
}
