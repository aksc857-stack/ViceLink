// SPDX-License-Identifier: GPL-3.0-or-later
//! Staff tools behind the in-game console tabs (0.20.0, phase 2): `/mute` `/unmute`,
//! `/invisible`, `/spectate` (go next to a player, hidden), the `/pinfo` query of the Players
//! tab, `/rules`, and the staff badge state (`$VLMP:SS`). Every action is checked here: the
//! console tabs only decide which buttons to show.
//!
//! Invisible is done by the server alone: it stops relaying that staff member's player, pose and
//! vehicle states (and actions that give a place away), so a modded client can't see them either.
//! Mutes live in memory under the player's key (a rejoin does not lift one; a restart does).

use std::time::{Duration, Instant};

use vicelink_mp_proto::{EventPayload, caps};

use super::{CONSOLE_ID, Datagram, Server};
use crate::session_events::{PLAYER_INFO_WEAPONS, PlayerInfo, encode_player_info, encode_staff_state, perm, role};

/// `/pinfo` at most once per this per player (the Players tab asks on each click).
pub const QUERY_GAP: Duration = Duration::from_secs(1);
/// `/mute <player>` without a time.
pub const DEFAULT_MUTE_SECS: u64 = 10 * 60;
/// Longest mute (mutes are not saved, so a restart lifts any).
pub const MAX_MUTE_SECS: u64 = 7 * 86_400;
/// Most lines `/rules` sends, and most bytes of `rules.txt` read.
pub const MAX_RULES_LINES: usize = 20;
const MAX_RULES_BYTES: u64 = 8 * 1024;

/// Per-player staff tool state.
#[derive(Clone, Debug, Default)]
pub struct ClientTools {
    /// Hidden from the other players (their states are not relayed).
    pub invisible: bool,
    /// Hidden by `/spectate` (shown again by `/spectate off`).
    pub spectate_hid: bool,
    /// Kills and deaths this visit, from the (checked) death reports.
    pub kills: u32,
    pub deaths: u32,
    /// Reports told to this staff member since they last read `/reports`.
    pub new_reports: u16,
    pub last_query: Option<Instant>,
}

/// Events an invisible player's game sends that are not relayed (they show where they are).
pub fn hidden_event(p: &EventPayload) -> bool {
    matches!(
        p,
        EventPayload::Jump { .. }
            | EventPayload::Climb { .. }
            | EventPayload::Vault { .. }
            | EventPayload::EnterVehicle { .. }
            | EventPayload::ExitVehicle { .. }
            | EventPayload::Ragdoll { .. }
            | EventPayload::Melee { .. }
            | EventPayload::Emote { .. }
            | EventPayload::Death { .. }
            | EventPayload::Respawn { .. }
            | EventPayload::PlayerHit { .. }
            | EventPayload::EntityHit { .. }
            | EventPayload::NpcHitPlayer { .. }
    )
}

/// `1m 30s`-style text for a wait.
fn left_text(d: Duration) -> String {
    let s = d.as_secs().max(1);
    match s {
        0..=59 => format!("{s} s"),
        60..=3599 => format!("{} min", s.div_ceil(60)),
        3600..=86_399 => format!("{} h", s.div_ceil(3600)),
        _ => format!("{} days", s.div_ceil(86_400)),
    }
}

impl Server {
    pub(super) fn is_invisible(&self, id: u16) -> bool {
        self.clients.iter().any(|c| c.id == id && c.tools.invisible)
    }

    /// What a mute is kept under: the player's key, or their name.
    fn mute_key(&self, id: u16) -> Option<String> {
        let c = self.clients.iter().find(|c| c.id == id)?;
        Some(c.number_key.clone().unwrap_or_else(|| format!("name:{}", c.name.to_lowercase())))
    }

    /// How long player `id` stays muted (`None`: not muted).
    pub(super) fn muted_for(&self, id: u16, now: Instant) -> Option<Duration> {
        let until = *self.mutes.get(&self.mute_key(id)?)?;
        Some(until.saturating_duration_since(now)).filter(|d| !d.is_zero())
    }

    /// Tells a muted player why nothing was sent; `true` when they are muted.
    pub(super) fn refuse_if_muted(&mut self, id: u16, now: Instant, out: &mut Vec<Datagram>) -> bool {
        let Some(left) = self.muted_for(id, now) else { return false };
        out.extend(self.tell(id, &format!("You are muted ({} left): nothing was sent", left_text(left)), now));
        true
    }

    /// Counts kills and deaths from the death reports (already checked by the PvP rules).
    pub(super) fn count_deaths(&mut self, victim: u16, events: &[vicelink_mp_proto::ReliableEvent]) {
        for ev in events {
            if let EventPayload::Death { killer_id, .. } = ev.payload {
                if let Some(c) = self.clients.iter_mut().find(|c| c.id == victim) {
                    c.tools.deaths = c.tools.deaths.saturating_add(1);
                }
                if killer_id != 0
                    && let Some(c) = self.clients.iter_mut().find(|c| c.id == killer_id)
                {
                    c.tools.kills = c.tools.kills.saturating_add(1);
                }
            }
        }
    }

    /// Sends staff member `id` their badge state (`$VLMP:SS`). Players without a role and without
    /// anything to show get nothing.
    pub(super) fn send_staff_state(&mut self, id: u16, now: Instant) -> Vec<Datagram> {
        let Some(c) = self.clients.iter().find(|c| c.id == id && c.caps & caps::SERVER_EXTRAS != 0) else { return Vec::new() };
        let (inv, n) = (c.tools.invisible, c.tools.new_reports);
        if self.role_of(id).0 == role::PLAYER && !inv && n == 0 {
            return Vec::new();
        }
        self.send_event(id, 0, encode_staff_state(inv, n), now)
    }

    /// A report was told to staff member `id`: one more on their badge.
    pub(super) fn note_report_for(&mut self, id: u16, now: Instant) -> Vec<Datagram> {
        if let Some(c) = self.clients.iter_mut().find(|c| c.id == id) {
            c.tools.new_reports = c.tools.new_reports.saturating_add(1);
        }
        self.send_staff_state(id, now)
    }

    /// `/reports` was read: the badge count starts again.
    pub(super) fn reports_read(&mut self, id: u16, now: Instant) -> Vec<Datagram> {
        match self.clients.iter_mut().find(|c| c.id == id) {
            Some(c) if c.tools.new_reports != 0 => c.tools.new_reports = 0,
            _ => return Vec::new(),
        }
        self.send_staff_state(id, now)
    }

    /// Turns invisible on or off for `id` (a hidden staff member who loses the permission is
    /// shown again by [`Self::send_role`]).
    pub(super) fn set_invisible(&mut self, id: u16, on: bool, now: Instant) -> Vec<Datagram> {
        let Some(c) = self.clients.iter_mut().find(|c| c.id == id) else { return Vec::new() };
        if c.tools.invisible == on {
            return Vec::new();
        }
        c.tools.invisible = on;
        if !on {
            c.tools.spectate_hid = false;
        }
        let name = c.name.clone();
        self.cfg.logger.info(format!("[staff] {name} (id={id}) is {} to the other players", if on { "hidden" } else { "visible again" }));
        self.send_staff_state(id, now)
    }

    /// `/mute <player> [10m|2h|1d] [reason]` and `/unmute <player>`.
    pub(super) fn mute_command(&mut self, sender: u16, rest: &str, mute: bool, now: Instant) -> Vec<Datagram> {
        if self.perms_of(sender) & perm::MUTE == 0 {
            return self.tell(sender, "You can't mute (needs the mute permission)", now);
        }
        let (who, after) = super::commands::split_target_pub(rest);
        if who.is_empty() {
            return self.tell(sender, if mute { "Usage: /mute <player> [10m|2h|1d] [reason]" } else { "Usage: /unmute <player>" }, now);
        }
        let Some(t) = self.find_player(&who).and_then(|id| self.resolve_target(&format!("#{id}"))) else {
            return self.tell(sender, &format!("No player called '{who}' here"), now);
        };
        if let Err(e) = self.may_act_on(sender, &t) {
            return self.tell(sender, &e, now);
        }
        let id = t.online.unwrap_or_default();
        let Some(key) = self.mute_key(id) else { return Vec::new() };
        let mut out = Vec::new();
        if !mute {
            if self.mutes.remove(&key).is_none_or(|until| until <= now) {
                return self.tell(sender, &format!("{} is not muted", t.name), now);
            }
            self.audit(sender, "unmute", &t.label(), "", None);
            out.extend(self.tell(id, "You can chat again", now));
            out.extend(self.tell(sender, &format!("{} can chat again", t.name), now));
            return out;
        }
        let (first, more) = after.split_once(char::is_whitespace).map_or((after.as_str(), ""), |(a, b)| (a, b.trim()));
        let (secs, reason) = match super::bans::parse_duration(first) {
            Some(0) => return self.tell(sender, "A mute needs a time (at most 7 days), e.g. /mute <player> 1h spam", now),
            Some(s) => (s, more.to_owned()),
            None => (DEFAULT_MUTE_SECS, after.clone()),
        };
        if secs > MAX_MUTE_SECS {
            return self.tell(sender, "A mute lasts at most 7 days (use /ban for longer)", now);
        }
        let len = Duration::from_secs(secs);
        self.mutes.retain(|_, until| *until > now);
        self.mutes.insert(key, now + len);
        let details = format!("{}{}", left_text(len), if reason.is_empty() { String::new() } else { format!(": {reason}") });
        self.audit(sender, "mute", &t.label(), &details, None);
        let note = if reason.is_empty() { String::new() } else { format!(" ({reason})") };
        out.extend(self.tell(id, &format!("You are muted for {} by the staff{note}", left_text(len)), now));
        out.extend(self.tell(sender, &format!("{} is muted for {}", t.name, left_text(len)), now));
        out
    }

    /// `/invisible [on|off]` (no word: switch).
    pub(super) fn invisible_command(&mut self, sender: u16, rest: &str, now: Instant) -> Vec<Datagram> {
        if sender == CONSOLE_ID {
            return self.tell(sender, "The console has no character to hide", now);
        }
        if self.perms_of(sender) & perm::INVISIBLE == 0 {
            return self.tell(sender, "You can't turn invisible (needs the invisible permission)", now);
        }
        let on = match rest.trim().to_ascii_lowercase().as_str() {
            "" => !self.is_invisible(sender),
            "on" => true,
            "off" => false,
            _ => return self.tell(sender, "Usage: /invisible [on|off]", now),
        };
        if on == self.is_invisible(sender) {
            return self.tell(sender, if on { "You are already invisible" } else { "You are already visible" }, now);
        }
        self.audit(sender, "invisible", "", if on { "on" } else { "off" }, None);
        let mut out = self.set_invisible(sender, on, now);
        let line = if on { "You are invisible: the other players no longer get your position (/invisible off shows you again)" } else { "You are visible again" };
        out.extend(self.tell(sender, line, now));
        out
    }

    /// `/spectate <player>`: go next to them, hidden when we may be invisible. `/spectate off`
    /// shows us again if spectating hid us. The camera stays on our own character: a camera that
    /// follows another player is not proven in this game build (docs/research/staff-tools).
    pub(super) fn spectate_command(&mut self, sender: u16, rest: &str, now: Instant) -> Vec<Datagram> {
        if sender == CONSOLE_ID {
            return self.tell(sender, "The console has no character to move", now);
        }
        let p = self.perms_of(sender);
        if p & perm::SPECTATE == 0 {
            return self.tell(sender, "You can't spectate (needs the spectate permission)", now);
        }
        let arg = rest.trim();
        if arg.is_empty() {
            return self.tell(sender, "Usage: /spectate <player> | /spectate off", now);
        }
        if arg.eq_ignore_ascii_case("off") {
            let hid = self.clients.iter().any(|c| c.id == sender && c.tools.spectate_hid);
            if !hid {
                return self.tell(sender, "Spectating did not hide you (nothing to undo)", now);
            }
            self.audit(sender, "spectate", "", "off", None);
            let mut out = self.set_invisible(sender, false, now);
            out.extend(self.tell(sender, "Stopped spectating: you are visible again", now));
            return out;
        }
        let Some(to) = self.find_player(arg) else {
            return self.tell(sender, &format!("No player called '{arg}' here"), now);
        };
        if to == sender {
            return self.tell(sender, "That's you", now);
        }
        if self.clients.iter().find(|c| c.id == to).and_then(|c| c.pos()).is_none() {
            return self.tell(sender, "Their position isn't known yet; try again in a moment", now);
        }
        let label = self.label_of(to);
        self.audit(sender, "spectate", &label, "", None);
        let mut out = Vec::new();
        let hide = p & perm::INVISIBLE != 0 && !self.is_invisible(sender);
        if hide {
            out.extend(self.set_invisible(sender, true, now));
            if let Some(c) = self.clients.iter_mut().find(|c| c.id == sender) {
                c.tools.spectate_hid = true;
            }
        }
        out.extend(self.grant_teleport(sender, to, now));
        let how = match (hide, self.is_invisible(sender)) {
            (true, _) => "hidden; /spectate off shows you again",
            (false, true) => "you were already hidden",
            (false, false) => "you are VISIBLE: hiding needs the invisible permission",
        };
        out.extend(self.tell(sender, &format!("Going to {} ({how})", self.name_of(to)), now));
        out
    }

    /// `/pinfo <player>`: what the server knows of them, for the Players tab (`$VLMP:PI`).
    pub(super) fn pinfo_command(&mut self, sender: u16, rest: &str, now: Instant) -> Vec<Datagram> {
        if let Some(c) = self.clients.iter_mut().find(|c| c.id == sender) {
            if c.tools.last_query.is_some_and(|at| now.saturating_duration_since(at) < QUERY_GAP) {
                return Vec::new(); // the tab asks again on the next click
            }
            c.tools.last_query = Some(now);
        }
        let Some(id) = self.find_player(rest.trim()) else {
            return self.tell(sender, &format!("No player called '{}' here", rest.trim()), now);
        };
        let Some(info) = self.player_info(sender, id, now) else { return Vec::new() };
        if sender == CONSOLE_ID {
            let money = info.money.map_or("hidden".to_owned(), |(c, b)| format!("cash {c}, bank {b}"));
            return self.tell(sender, &format!("{}: ping {} ms, {} s here, {} kills, {} deaths, {money}", self.name_of(id), info.ping_ms, info.secs, info.kills, info.deaths), now);
        }
        if !self.clients.iter().any(|c| c.id == sender && c.caps & caps::SERVER_EXTRAS != 0) {
            return Vec::new();
        }
        self.send_event(sender, 0, encode_player_info(&info), now)
    }

    /// [`PlayerInfo`] of `id` as `asker` may see it: money and weapons need `see_inventory`.
    pub(super) fn player_info(&self, asker: u16, id: u16, now: Instant) -> Option<PlayerInfo> {
        let c = self.clients.iter().find(|c| c.id == id)?;
        let inv = self.perms_of(asker) & perm::SEE_INVENTORY != 0 && c.caps & caps::ECONOMY != 0;
        let acc = inv.then(|| self.account_of(id));
        Some(PlayerInfo {
            id,
            ping_ms: c.ping_ms,
            secs: now.saturating_duration_since(c.joined).as_secs().min(u64::from(u32::MAX)) as u32,
            kills: c.tools.kills,
            deaths: c.tools.deaths,
            money: acc.as_ref().map(|a| (a.cash, a.bank)),
            weapons: acc.map(|a| (a.weapons.len().min(usize::from(u16::MAX)) as u16, a.weapons.iter().take(PLAYER_INFO_WEAPONS).map(|w| w.0).collect())),
        })
    }

    /// The server's rules (`rules.txt` next to `server.ini`), blank lines and `;` comments
    /// left out; empty when there are none.
    pub(super) fn rules_lines(&self) -> Vec<String> {
        let Some(file) = self.cfg.ini_file.as_ref().map(|f| f.with_file_name("rules.txt")) else { return Vec::new() };
        let Ok(f) = std::fs::File::open(&file) else { return Vec::new() };
        let mut text = String::new();
        if std::io::Read::read_to_string(&mut std::io::Read::take(f, MAX_RULES_BYTES), &mut text).is_err() {
            self.cfg.logger.warn(format!("[rules] {} could not be read as text", file.display()));
            return Vec::new();
        }
        text.lines()
            .map(|l| l.chars().filter(|c| !c.is_control()).collect::<String>().trim().to_owned())
            .filter(|l| !l.is_empty() && !l.starts_with(';'))
            .map(|l| crate::config::truncate_utf8(&l, 150))
            .take(MAX_RULES_LINES)
            .collect()
    }

    /// `/rules`: shows the rules text, read-only.
    pub(super) fn rules_command(&mut self, sender: u16, now: Instant) -> Vec<Datagram> {
        let lines = self.rules_lines();
        if lines.is_empty() {
            return self.tell(sender, "This server has no rules text yet", now);
        }
        let mut out = self.tell(sender, "Server rules:", now);
        for l in lines {
            out.extend(self.tell(sender, &l, now));
        }
        out
    }
}
