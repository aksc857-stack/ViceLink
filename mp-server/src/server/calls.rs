// SPDX-License-Identifier: GPL-3.0-or-later
//! Phone calls (0.25.0): two players hear each other from anywhere, in any part of the world.
//!
//! - A mod with the phone says so once (`/phone`, silent); only those can call or be called
//!   (older mods would show the call lines as chat).
//! - `/call <player>` rings them ([`RING_FOR`]); `/answer` takes the call; `/hangup` ends a call or
//!   a ring, or turns one down. One call (or ring) per player at a time.
//! - While talking, each one's voice reaches the other at full volume (`on_voice`), on top of the
//!   voices near them. A leave ends the call; so does no answer.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use super::{Datagram, Server};
use crate::session_events::{call_state, encode_call, encode_player_avatar, encode_player_number};

/// A ring with no answer ends after this long.
pub const RING_FOR: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Link {
    caller: u16,
    callee: u16,
    talking: bool,
    since: Instant,
}

#[derive(Default)]
pub struct Calls {
    phones: BTreeSet<u16>,
    links: Vec<Link>,
}

impl Calls {
    fn of(&self, id: u16) -> Option<Link> {
        self.links.iter().copied().find(|l| l.caller == id || l.callee == id)
    }

    /// Who `id` talks to (a call that was answered).
    pub fn partner(&self, id: u16) -> Option<u16> {
        self.of(id).filter(|l| l.talking).map(|l| if l.caller == id { l.callee } else { l.caller })
    }
}

impl Server {
    /// `/phone`, `/call`, `/answer`, `/hangup`; `None` for other commands.
    pub(super) fn calls_command(&mut self, sender: u16, cmd: &str, rest: &str, now: Instant) -> Option<Vec<Datagram>> {
        Some(match cmd {
            "/phone" => {
                // A 0.25.0 mod: the Player IDs and account pictures of everyone here.
                self.calls.phones.insert(sender);
                let ids: Vec<(u16, u32)> = self.clients.iter().filter_map(|c| Some((c.id, c.number?))).collect();
                let pics: Vec<(u16, String)> = self.clients.iter().filter_map(|c| Some((c.id, c.avatar.clone()?))).collect();
                let mut out: Vec<Datagram> = ids.into_iter().flat_map(|(p, n)| self.send_event(sender, 0, encode_player_number(p, n), now)).collect();
                out.extend(pics.into_iter().flat_map(|(p, h)| self.send_event(sender, 0, encode_player_avatar(p, &h), now)));
                out
            }
            "/call" => self.call(sender, rest.trim(), now),
            "/answer" => self.answer(sender, now),
            "/hangup" => self.hangup(sender, "Call ended", now),
            _ => return None,
        })
    }

    fn call(&mut self, from: u16, who: &str, now: Instant) -> Vec<Datagram> {
        if !self.calls.phones.contains(&from) {
            return self.tell(from, "Calls need the phone (Vice Link 0.25.0 or later)", now);
        }
        let Some(to) = self.find_player(who) else { return self.tell(from, &format!("No player called '{who}' here"), now) };
        if to == from {
            return self.tell(from, "That's you", now);
        }
        if !self.calls.phones.contains(&to) {
            let name = self.name_of(to);
            return self.tell(from, &format!("{name} can't take calls (an older Vice Link)"), now);
        }
        if self.calls.of(from).is_some() {
            return self.tell(from, "You are already on a call: /hangup first", now);
        }
        if self.calls.of(to).is_some() {
            let name = self.name_of(to);
            return self.tell(from, &format!("{name} is on another call"), now);
        }
        self.calls.links.push(Link { caller: from, callee: to, talking: false, since: now });
        let (a, b) = (self.name_of(from), self.name_of(to));
        self.cfg.logger.info(format!("[calls] {a} calls {b}"));
        let mut out = self.send_event(from, 0, encode_call(call_state::RINGING_OUT, to, ""), now);
        out.extend(self.send_event(to, 0, encode_call(call_state::RINGING_IN, from, ""), now));
        out
    }

    fn answer(&mut self, id: u16, now: Instant) -> Vec<Datagram> {
        let Some(i) = self.calls.links.iter().position(|l| l.callee == id && !l.talking) else {
            return self.tell(id, "Nobody is calling you", now);
        };
        self.calls.links[i].talking = true;
        self.calls.links[i].since = now;
        let caller = self.calls.links[i].caller;
        let mut out = self.send_event(caller, 0, encode_call(call_state::TALKING, id, ""), now);
        out.extend(self.send_event(id, 0, encode_call(call_state::TALKING, caller, ""), now));
        out
    }

    fn hangup(&mut self, id: u16, why: &str, now: Instant) -> Vec<Datagram> {
        let Some(i) = self.calls.links.iter().position(|l| l.caller == id || l.callee == id) else { return Vec::new() };
        let l = self.calls.links.remove(i);
        // A ring turned down says so to the caller.
        let why = if !l.talking && id == l.callee { "Call declined" } else { why };
        let mut out = self.send_event(l.caller, 0, encode_call(call_state::ENDED, l.callee, why), now);
        out.extend(self.send_event(l.callee, 0, encode_call(call_state::ENDED, l.caller, why), now));
        out
    }

    pub(super) fn calls_on_leave(&mut self, id: u16, now: Instant) -> Vec<Datagram> {
        self.calls.phones.remove(&id);
        let Some(i) = self.calls.links.iter().position(|l| l.caller == id || l.callee == id) else { return Vec::new() };
        let l = self.calls.links.remove(i);
        let other = if l.caller == id { l.callee } else { l.caller };
        self.send_event(other, 0, encode_call(call_state::ENDED, id, "They left the server"), now)
    }

    pub(super) fn calls_tick(&mut self, now: Instant) -> Vec<Datagram> {
        let late: Vec<u16> = self.calls.links.iter().filter(|l| !l.talking && now.saturating_duration_since(l.since) >= RING_FOR).map(|l| l.caller).collect();
        let mut out = Vec::new();
        for caller in late {
            out.extend(self.hangup(caller, "No answer", now));
        }
        out
    }

    /// `player` has Player ID `number` now: the mods that know Player IDs hear it.
    pub(super) fn tell_player_number(&mut self, player: u16, number: u32, now: Instant) -> Vec<Datagram> {
        let to: Vec<u16> = self.calls.phones.iter().copied().collect();
        to.into_iter().flat_map(|id| self.send_event(id, 0, encode_player_number(player, number), now)).collect()
    }

    /// `player`'s account picture is `hash` now: the mods with the phone hear it.
    pub(super) fn tell_player_avatar(&mut self, player: u16, hash: &str, now: Instant) -> Vec<Datagram> {
        let to: Vec<u16> = self.calls.phones.iter().copied().collect();
        to.into_iter().flat_map(|id| self.send_event(id, 0, encode_player_avatar(player, hash), now)).collect()
    }

    /// Who hears `id` on a call.
    pub(super) fn call_partner(&self, id: u16) -> Option<u16> {
        self.calls.partner(id)
    }
}

#[cfg(test)]
mod tests {
    use super::super::*;
    use super::RING_FOR;
    use crate::config::Config;
    use crate::session_events::{SessionEvent, call_state, decode_session_event};
    use std::net::SocketAddr;
    use vicelink_mp_proto::{Hello, MP_VERSION, Packet, Payload, ReliableEventsMsg};

    fn addr(n: u8) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], 33_000 + u16::from(n)))
    }

    fn server(names: &[&str], t0: Instant) -> (Server, Vec<u16>) {
        let mut srv = Server::new(Config::default(), t0);
        for (i, name) in names.iter().enumerate() {
            let n = i as u8 + 1;
            let h = Hello { nonce: u32::from(n), mp_version: MP_VERSION.into(), player_name: (*name).into(), caps: caps::ALL_V3, password: String::new(), host_key: None };
            let _ = srv.on_datagram(addr(n), &Packet::new(1, 0, 0, 10, Payload::Hello(h)).encode().unwrap(), t0);
        }
        let ids = srv.clients.iter().map(|c| c.id).collect();
        (srv, ids)
    }

    fn calls_to(out: &[Datagram], n: u8) -> Vec<(u8, u16, String)> {
        out.iter()
            .filter(|(a, _)| *a == addr(n))
            .filter_map(|(_, b)| Packet::decode(b).ok())
            .filter_map(|p| if let Payload::ReliableEvents(ReliableEventsMsg { events }) = p.payload { Some(events) } else { None })
            .flatten()
            .filter_map(|e| decode_session_event(&e))
            .filter_map(|e| if let SessionEvent::Call { state, with, reason } = e { Some((state, with, reason)) } else { None })
            .collect()
    }

    #[test]
    fn a_call_rings_is_answered_carries_voice_and_ends() {
        let t = Instant::now();
        let (mut srv, ids) = server(&["Ana", "Ben", "Cy"], t);
        let (ana, ben, cy) = (ids[0], ids[1], ids[2]);
        for id in [ana, ben] {
            let _ = srv.run_command(id, "/phone", t);
        }
        assert!(calls_to(&srv.run_command(ana, "/call Cy", t), 3).is_empty(), "Cy has no phone: nothing reaches Cy");
        let out = srv.run_command(ana, "/call Ben", t);
        assert_eq!(calls_to(&out, 1), vec![(call_state::RINGING_OUT, ben, String::new())]);
        assert_eq!(calls_to(&out, 2), vec![(call_state::RINGING_IN, ana, String::new())]);
        assert_eq!(srv.call_partner(ana), None, "not before the answer");
        let _ = srv.run_command(cy, "/phone", t);
        assert!(calls_to(&srv.run_command(cy, "/call Ben", t), 2).is_empty(), "Ben is busy");
        let out = srv.run_command(ben, "/answer", t);
        assert_eq!(calls_to(&out, 1), vec![(call_state::TALKING, ben, String::new())]);
        assert_eq!((srv.call_partner(ana), srv.call_partner(ben)), (Some(ben), Some(ana)));
        let out = srv.run_command(ana, "/hangup", t);
        assert_eq!(calls_to(&out, 2), vec![(call_state::ENDED, ana, "Call ended".into())]);
        assert_eq!(srv.call_partner(ben), None);
    }

    #[test]
    fn a_new_mod_hears_everyones_player_id_and_old_mods_do_not() {
        let t = Instant::now();
        let (mut srv, ids) = server(&["Ana", "Ben"], t);
        let numbers = |out: &[Datagram], n: u8| -> Vec<(u16, u32)> {
            out.iter()
                .filter(|(a, _)| *a == addr(n))
                .filter_map(|(_, b)| Packet::decode(b).ok())
                .filter_map(|p| if let Payload::ReliableEvents(ReliableEventsMsg { events }) = p.payload { Some(events) } else { None })
                .flatten()
                .filter_map(|e| decode_session_event(&e))
                .filter_map(|e| if let SessionEvent::PlayerNumber { player, number } = e { Some((player, number)) } else { None })
                .collect()
        };
        let want: Vec<(u16, u32)> = srv.clients.iter().filter_map(|c| Some((c.id, c.number?))).collect();
        assert_eq!(want.len(), 2, "both have Player IDs");
        let out = srv.run_command(ids[0], "/phone", t);
        let mut got = numbers(&out, 1);
        got.sort();
        got.dedup();
        assert_eq!(got, want);
        assert!(numbers(&out, 2).is_empty(), "Ben never said /phone");
    }

    #[test]
    fn account_pictures_reach_only_mods_with_the_phone() {
        let t = Instant::now();
        let (mut srv, ids) = server(&["Ana", "Ben", "Cy"], t);
        let pics = |out: &[Datagram], n: u8| -> Vec<(u16, String)> {
            out.iter()
                .filter(|(a, _)| *a == addr(n))
                .filter_map(|(_, b)| Packet::decode(b).ok())
                .filter_map(|p| if let Payload::ReliableEvents(ReliableEventsMsg { events }) = p.payload { Some(events) } else { None })
                .flatten()
                .filter_map(|e| decode_session_event(&e))
                .filter_map(|e| if let SessionEvent::PlayerAvatar { player, hash } = e { Some((player, hash)) } else { None })
                .collect()
        };
        let (a, b) = ("a".repeat(64), "b".repeat(64));
        srv.clients[0].avatar = Some(a.clone());
        let out = srv.run_command(ids[1], "/phone", t);
        assert_eq!(pics(&out, 2), vec![(ids[0], a.clone())], "the phone hears who has a picture");
        assert!(pics(&out, 1).is_empty() && pics(&out, 3).is_empty());
        // Cy's ticket is verified: only Ben's phone hears it.
        srv.clients[2].avatar = Some(b.clone());
        let out = srv.tell_player_avatar(ids[2], &b, t);
        assert_eq!(pics(&out, 2), vec![(ids[2], b)]);
        assert!(pics(&out, 1).is_empty() && pics(&out, 3).is_empty(), "old mods never get it");
    }

    #[test]
    fn declines_no_answer_and_leaves_end_calls() {
        let t = Instant::now();
        let (mut srv, ids) = server(&["Ana", "Ben"], t);
        let (ana, ben) = (ids[0], ids[1]);
        for id in [ana, ben] {
            let _ = srv.run_command(id, "/phone", t);
        }
        let _ = srv.run_command(ana, "/call Ben", t);
        let out = srv.run_command(ben, "/hangup", t);
        assert_eq!(calls_to(&out, 1).last(), Some(&(call_state::ENDED, ben, "Call declined".into())), "the last call line (unacked lines come again)");
        let _ = srv.run_command(ana, "/call Ben", t);
        assert!(srv.calls_tick(t + RING_FOR / 2).is_empty());
        let out = srv.calls_tick(t + RING_FOR);
        assert_eq!(calls_to(&out, 1).last(), Some(&(call_state::ENDED, ben, "No answer".into())), "the last call line (unacked lines come again)");
        let _ = srv.run_command(ana, "/call Ben", t);
        let _ = srv.run_command(ben, "/answer", t);
        let out = srv.calls_on_leave(ana, t);
        assert_eq!(calls_to(&out, 2).last(), Some(&(call_state::ENDED, ana, "They left the server".into())), "the last call line (unacked lines come again)");
        assert_eq!(srv.call_partner(ben), None);
    }
}
