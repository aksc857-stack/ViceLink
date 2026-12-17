// SPDX-License-Identifier: GPL-3.0-or-later
//! 1v1 duels (0.7.0). The server is the referee:
//! - `/duel <player>` sends an invite (answered with `/duel accept` / `/duel deny`, or `/accept` /
//!   `/deny`, within [`DUEL_INVITE_TTL`]).
//! - While a duel runs, only its two players can hurt each other ([`Duels::hit_allowed`]),
//!   whatever the session's PvP switch says; nobody else can hurt them.
//! - Every death of a duelist is a point for the other (a fall or suicide too, so dying on
//!   purpose never helps). First to `duel_first_to` wins.
//! - Leaving the server, `/forfeit` and `/duel left` (the mod: 10 s outside the arena) end it.
//! - With a time limit (`duel_minutes`), when it runs out the most kills wins; equal kills is a draw.
//! - `/duelrules <kills> <minutes> <arena m>` (host or admin) changes the rules for the next duels.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use vicelink_mp_proto::caps;

use super::{Datagram, Server};
use crate::session_events::{encode_duel_draw, encode_duel_end, encode_duel_invite, encode_duel_score, encode_duel_start};

pub const DUEL_INVITE_TTL: Duration = Duration::from_secs(20);
/// Farther apart than this when accepted: the invited player is brought to the inviter.
const DUEL_GATHER_M: f32 = 60.0;
/// The 3-2-1 the mod shows before the fight: the time limit starts after it.
const DUEL_COUNTDOWN: Duration = Duration::from_secs(3);
/// Two deaths of one duelist closer than this are one death sent twice (a body takes 2.5 s to
/// come back, then has spawn protection): the second scores nothing (0.24.0).
const DUEL_DEATH_GAP: Duration = Duration::from_secs(3);

#[derive(Clone, Debug, PartialEq)]
pub struct Duel {
    pub a: u16,
    pub b: u16,
    pub a_kills: u8,
    pub b_kills: u8,
    pub center: [f32; 3],
    pub started: Instant,
    /// The rules this duel started with (a later `/duelrules` only changes the next ones).
    pub first_to: u8,
    pub limit: Option<Duration>,
    /// The last death that scored: who died, when.
    pub last_death: Option<(u16, Instant)>,
}

impl Duel {
    pub fn has(&self, id: u16) -> bool {
        self.a == id || self.b == id
    }

    pub fn other(&self, id: u16) -> u16 {
        if self.a == id { self.b } else { self.a }
    }
}

#[derive(Default)]
pub struct Duels {
    /// Invited player -> (inviter, when).
    invites: HashMap<u16, (u16, Instant)>,
    running: Vec<Duel>,
}

impl Duels {
    pub fn of(&self, id: u16) -> Option<&Duel> {
        self.running.iter().find(|d| d.has(id))
    }

    /// Whether `attacker` may hurt `victim`: inside a duel only the two, outside it the session
    /// PvP switch (`pvp`) decides, and nobody outside can touch a duelist.
    pub fn hit_allowed(&self, attacker: u16, victim: u16, pvp: bool) -> bool {
        match (self.of(attacker), self.of(victim)) {
            (Some(d), _) => d.has(victim),
            (None, Some(_)) => false,
            (None, None) => pvp,
        }
    }

    fn take_invite(&mut self, invited: u16, now: Instant) -> Option<u16> {
        self.invites.remove(&invited).filter(|(_, at)| now.saturating_duration_since(*at) <= DUEL_INVITE_TTL).map(|(from, _)| from)
    }

    pub fn has_invite(&self, invited: u16, now: Instant) -> bool {
        self.invites.get(&invited).is_some_and(|(_, at)| now.saturating_duration_since(*at) <= DUEL_INVITE_TTL)
    }
}

fn mid(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [(a[0] + b[0]) / 2.0, (a[1] + b[1]) / 2.0, (a[2] + b[2]) / 2.0]
}

fn dist(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

impl Server {
    fn duel_capable(&self, id: u16) -> bool {
        self.clients.iter().any(|c| c.id == id && c.caps & caps::DUEL != 0)
    }

    /// Sends `payload` to every duel-capable player (others don't need to know).
    fn tell_duel_players(&mut self, payload: &vicelink_mp_proto::EventPayload, now: Instant) -> Vec<Datagram> {
        let ids: Vec<u16> = self.clients.iter().filter(|c| c.caps & caps::DUEL != 0).map(|c| c.id).collect();
        let mut out = Vec::new();
        for id in ids {
            out.extend(self.send_event(id, 0, payload.clone(), now));
        }
        out
    }

    /// `/duel ...` from `sender`.
    pub(super) fn duel_command(&mut self, sender: u16, rest: &str, now: Instant) -> Vec<Datagram> {
        if !self.cfg.duel {
            return self.refuse(sender, "Duels are off on this server", now);
        }
        match rest.trim().to_ascii_lowercase().as_str() {
            "" => self.tell(sender, "Usage: /duel <player>, /duel accept, /duel deny, /forfeit", now),
            "accept" | "yes" | "y" => self.duel_answer(sender, true, now),
            "deny" | "no" | "n" | "decline" => self.duel_answer(sender, false, now),
            "left" => self.end_duel_of(sender, "left the arena", now),
            _ => self.duel_invite(sender, rest.trim(), now),
        }
    }

    fn duel_invite(&mut self, sender: u16, who: &str, now: Instant) -> Vec<Datagram> {
        let Some(to) = self.find_player(who) else {
            return self.refuse(sender, &format!("No player called '{who}' here"), now);
        };
        if to == sender {
            return self.refuse(sender, "You can't duel yourself", now);
        }
        if !self.duel_capable(to) {
            return self.refuse(sender, "They can't duel (older mod)", now);
        }
        if self.duels.of(sender).is_some() {
            return self.refuse(sender, "Finish your duel first (/forfeit to give up)", now);
        }
        let them = self.name_of(to);
        if self.duels.of(to).is_some() {
            return self.refuse(sender, &format!("{them} is in a duel"), now);
        }
        if self.tdm.of(sender).is_some() || self.tdm.of(to).is_some() {
            return self.refuse(sender, "Not during a team deathmatch", now);
        }
        if self.duels.has_invite(to, now) {
            return self.refuse(sender, &format!("{them} already has a challenge waiting"), now);
        }
        self.duels.invites.insert(to, (sender, now));
        let me = self.name_of(sender);
        self.cfg.logger.info(format!("[duel] {me} challenged {them}"));
        let invite = encode_duel_invite(sender, self.cfg.duel_first_to, DUEL_INVITE_TTL.as_secs() as u8, self.cfg.duel_minutes);
        let mut out = self.send_event(to, 0, invite, now);
        out.extend(self.tell(sender, &format!("Challenge sent to {them}"), now));
        out
    }

    /// `true` when `sender` had a duel invite (so `/accept` / `/deny` were for it).
    pub(super) fn duel_answer_pending(&self, sender: u16, now: Instant) -> bool {
        self.duels.has_invite(sender, now)
    }

    pub(super) fn duel_answer(&mut self, sender: u16, accept: bool, now: Instant) -> Vec<Datagram> {
        let Some(from) = self.duels.take_invite(sender, now).filter(|f| self.clients.iter().any(|c| c.id == *f)) else {
            return self.refuse(sender, "Nobody is challenging you", now);
        };
        let (me, them) = (self.name_of(sender), self.name_of(from));
        if !accept {
            self.cfg.logger.info(format!("[duel] {me} declined {them}"));
            let mut out = self.tell(from, &format!("{me} declined the duel"), now);
            out.extend(self.tell(sender, "Duel declined", now));
            return out;
        }
        if self.duels.of(from).is_some() || self.duels.of(sender).is_some() {
            return self.refuse(sender, &format!("{them} is already in a duel"), now);
        }
        let pos = |id: u16| self.clients.iter().find(|c| c.id == id).and_then(|c| c.pos());
        let (Some(pa), Some(pb)) = (pos(from), pos(sender)) else {
            return self.refuse(sender, "Positions aren't known yet; try again in a moment", now);
        };
        let mut out = Vec::new();
        // Far apart: start at the inviter's place and bring the invited player there.
        let center = if dist(pa, pb) > DUEL_GATHER_M {
            out.extend(self.send_teleport(sender, from, pa, now));
            pa
        } else {
            mid(pa, pb)
        };
        let first_to = self.cfg.duel_first_to;
        let limit = (self.cfg.duel_minutes > 0).then(|| Duration::from_secs(u64::from(self.cfg.duel_minutes) * 60));
        self.duels.running.push(Duel { a: from, b: sender, a_kills: 0, b_kills: 0, center, started: now, first_to, limit, last_death: None });
        self.cfg.logger.info(format!(
            "[duel] {them} vs {me} started at ({:.0}, {:.0}, {:.0}), first to {first_to}, {} min, arena {:.0} m, {} weapons",
            center[0], center[1], center[2], self.cfg.duel_minutes, self.cfg.duel_arena_m, if self.cfg.duel_own_weapons { "own" } else { "duel set" }
        ));
        let secs = limit.map_or(0, |l| l.as_secs() as u32);
        // Own weapons: an empty list, so the mods give nothing and enforce nothing.
        let loadout = if self.cfg.duel_own_weapons { Vec::new() } else { self.cfg.duel_loadout.clone() };
        let start = encode_duel_start(from, sender, center, self.cfg.duel_arena_m, first_to, &loadout, secs);
        out.extend(self.tell_duel_players(&start, now));
        out
    }

    /// A death reported by `victim` (`Death` event, `killer` as the server passed it on): a point
    /// for the other duelist, whoever killed them (a fall too, so dying on purpose never helps).
    pub(super) fn duel_on_death(&mut self, victim: u16, killer: u16, now: Instant) -> Vec<Datagram> {
        let Some(i) = self.duels.running.iter().position(|d| d.has(victim)) else { return Vec::new() };
        let (vn, kn) = (self.name_of(victim), if killer == 0 { "nobody (a fall or the world)".to_owned() } else { self.name_of(killer) });
        let d = &mut self.duels.running[i];
        let since = now.saturating_duration_since(d.started);
        // 0.19.0: a death during the 3-2-1 (a fall while landing) is no point.
        if since < DUEL_COUNTDOWN {
            self.cfg.logger.info(format!("[duel] {vn} died during the 3-2-1 (killer {kn}): no point"));
            return Vec::new();
        }
        if let Some((who, at)) = d.last_death
            && who == victim
            && now.saturating_duration_since(at) < DUEL_DEATH_GAP
        {
            self.cfg.logger.info(format!("[duel] {vn} died again {:.1} s after the last point: the same death sent twice, no point", now.saturating_duration_since(at).as_secs_f32()));
            return Vec::new();
        }
        d.last_death = Some((victim, now));
        let first_to = d.first_to;
        if d.a == victim {
            d.b_kills = d.b_kills.saturating_add(1);
        } else {
            d.a_kills = d.a_kills.saturating_add(1);
        }
        let d = d.clone();
        let (an, bn) = (self.name_of(d.a), self.name_of(d.b));
        self.cfg.logger.info(format!(
            "[duel] point: {an} {} - {} {bn} ({vn} died, killer {kn}, {:.0} s in, first to {first_to})",
            d.a_kills,
            d.b_kills,
            since.saturating_sub(DUEL_COUNTDOWN).as_secs_f32()
        ));
        let mut out = self.tell_duel_players(&encode_duel_score(d.a, d.a_kills, d.b, d.b_kills), now);
        let winner = d.other(victim);
        if d.a_kills.max(d.b_kills) >= first_to {
            out.extend(self.finish_duel(&d, winner, &format!("first to {first_to}"), now));
        }
        out
    }

    /// Ends `id`'s duel with the other player as winner (forfeit, left the arena, disconnect).
    pub(super) fn end_duel_of(&mut self, id: u16, why: &str, now: Instant) -> Vec<Datagram> {
        let Some(d) = self.duels.of(id).cloned() else {
            return self.tell(id, "You're not in a duel", now);
        };
        let who = self.name_of(id);
        self.finish_duel(&d, d.other(id), &format!("{who} {why}"), now)
    }

    /// Called when a player leaves the server.
    pub(super) fn duel_on_leave(&mut self, id: u16, name: &str, now: Instant) -> Vec<Datagram> {
        self.duels.invites.retain(|to, (from, _)| *to != id && *from != id);
        match self.duels.of(id).cloned() {
            Some(d) => self.finish_duel(&d, d.other(id), &format!("{name} left the server"), now),
            None => Vec::new(),
        }
    }

    /// Every tick: duels whose time ran out end (most kills wins, equal is a draw).
    pub(super) fn duel_tick(&mut self, now: Instant) -> Vec<Datagram> {
        let due: Vec<Duel> = self
            .duels
            .running
            .iter()
            .filter(|d| d.limit.is_some_and(|l| now.saturating_duration_since(d.started) >= l + DUEL_COUNTDOWN))
            .cloned()
            .collect();
        let mut out = Vec::new();
        for d in due {
            if d.a_kills == d.b_kills {
                out.extend(self.draw_duel(&d, now));
            } else {
                let winner = if d.a_kills > d.b_kills { d.a } else { d.b };
                out.extend(self.finish_duel(&d, winner, "time up", now));
            }
        }
        out
    }

    fn draw_duel(&mut self, d: &Duel, now: Instant) -> Vec<Datagram> {
        self.duels.running.retain(|x| x != d);
        let (an, bn) = (self.name_of(d.a), self.name_of(d.b));
        self.cfg.logger.info(format!("[duel] {an} and {bn} drew {}-{} (time up)", d.a_kills, d.b_kills));
        let mut out = self.tell_duel_players(&encode_duel_draw(d.a, d.b, d.a_kills, "time up"), now);
        let line = format!("{an} and {bn} drew a 1v1 ({}-{})", d.a_kills, d.b_kills);
        let ids: Vec<u16> = self.clients.iter().filter(|c| c.caps & caps::DUEL == 0).map(|c| c.id).collect();
        for id in ids {
            out.extend(self.tell(id, &line, now));
        }
        out
    }

    /// `/duelrules <kills> <minutes> <arena m> [own|set]` from the host or an admin: rules for the next duels.
    pub(super) fn duel_rules(&mut self, sender: u16, rest: &str, admin: bool, now: Instant) -> Vec<Datagram> {
        if !admin && self.host_player_id() != Some(sender) {
            return self.refuse(sender, "Only the host can change the duel rules", now);
        }
        let n: Vec<&str> = rest.split_whitespace().collect();
        let weapons = match n.get(3).map(|w| w.to_ascii_lowercase()) {
            None => Some(self.cfg.duel_own_weapons),
            Some(w) if w == "own" => Some(true),
            Some(w) if w == "set" => Some(false),
            Some(_) => None,
        };
        let parsed = match n.as_slice() {
            [k, m, a] | [k, m, a, _] => k.parse::<u8>().ok().zip(m.parse::<u16>().ok()).zip(a.parse::<f32>().ok().filter(|a| a.is_finite())),
            _ => None,
        };
        let (Some(((kills, minutes), arena)), Some(own)) = (parsed, weapons) else {
            return self.refuse(sender, "Usage: /duelrules <kills 1-50> <minutes 0-120, 0 = no limit> <arena metres 20-300> [own|set]", now);
        };
        self.cfg.duel_own_weapons = own;
        self.cfg.duel_first_to = kills.clamp(1, 50);
        self.cfg.duel_minutes = minutes.min(120);
        self.cfg.duel_arena_m = arena.clamp(20.0, 300.0);
        let line = format!(
            "Duel rules: first to {}, {}, arena {:.0} m, {}",
            self.cfg.duel_first_to,
            if self.cfg.duel_minutes == 0 { "no time limit".to_owned() } else { format!("{} min", self.cfg.duel_minutes) },
            self.cfg.duel_arena_m,
            if own { "your own weapons" } else { "the duel weapon set" }
        );
        self.cfg.logger.info(format!("[duel] {line} (set by {})", self.name_of(sender)));
        self.tell(sender, &line, now)
    }

    fn finish_duel(&mut self, d: &Duel, winner: u16, reason: &str, now: Instant) -> Vec<Datagram> {
        self.duels.running.retain(|x| x != d);
        let loser = d.other(winner);
        let (wk, lk) = if winner == d.a { (d.a_kills, d.b_kills) } else { (d.b_kills, d.a_kills) };
        let (wn, ln) = (self.name_of(winner), self.name_of(loser));
        self.cfg.logger.info(format!("[duel] {wn} beat {ln} {wk}-{lk} ({reason}) after {:?}", now.saturating_duration_since(d.started)));
        let mut out = self.tell_duel_players(&encode_duel_end(winner, loser, wk, lk, reason), now);
        // Everyone else hears the result in chat.
        let line = format!("{wn} won a 1v1 against {ln} ({wk}-{lk})");
        let ids: Vec<u16> = self.clients.iter().filter(|c| c.caps & caps::DUEL == 0).map(|c| c.id).collect();
        for id in ids {
            out.extend(self.tell(id, &line, now));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_two_duelists_hit_each_other() {
        let t = Instant::now();
        let mut d = Duels::default();
        d.running.push(Duel { a: 1, b: 2, a_kills: 0, b_kills: 0, center: [0.0; 3], started: t, first_to: 10, limit: None, last_death: None });
        assert!(d.hit_allowed(1, 2, false), "duel ignores the PvP switch");
        assert!(d.hit_allowed(2, 1, false));
        assert!(!d.hit_allowed(3, 1, true), "outsider can't hurt a duelist");
        assert!(!d.hit_allowed(1, 3, true), "duelist can't hurt an outsider");
        assert!(d.hit_allowed(3, 4, true) && !d.hit_allowed(3, 4, false), "others follow PvP");
    }

    #[test]
    fn invites_expire() {
        let t = Instant::now();
        let mut d = Duels::default();
        d.invites.insert(2, (1, t));
        assert!(d.has_invite(2, t + Duration::from_secs(19)));
        assert_eq!(d.take_invite(2, t + DUEL_INVITE_TTL + Duration::from_secs(1)), None);
        assert!(!d.has_invite(2, t));
    }
}
