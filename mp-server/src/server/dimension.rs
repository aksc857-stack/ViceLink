// SPDX-License-Identifier: GPL-3.0-or-later
//! Dimensions (0.21.0; called zones until 0.24.0, MTA's word now; the wire names `ZoneState`,
//! `ZoneShown`, `ZoneHidden` stay): separate parts of one server's world, for races. Everyone joins
//! dimension
//! [`WORLD`]. Player and car states, poses, voice and actions (hits, deaths, vehicle events)
//! only pass between players in the same zone; chat, friend ids and looks pass everywhere, and
//! the player list keeps everyone.
//!
//! Only zone [`WORLD`] shares the game's own street people and cars (a player elsewhere neither
//! owns nor follows a street area), so a race zone holds only what its racers bring.
//!
//! Moving between zones looks to a game like the others leaving and coming back: a client with
//! `caps::RACE` is told `ZoneHidden` / `ZoneShown` (it keeps them in its player list), an older
//! one `PlayerLeft` / `PlayerJoined`. Either way the looks, friend id and parked cars of the
//! players it sees again are sent once more, as to a late joiner.
//! (The idea of zones comes from sixm's races; the code is ours.)

use std::time::Instant;

use vicelink_mp_proto::{ByeReason, EventPayload, caps};

use super::{Datagram, Server};
use crate::session_events::{encode_player_joined, encode_player_left, encode_zone_hidden, encode_zone_shown};

/// The shared world every player joins in.
pub const WORLD: u32 = 0;

/// Events that still reach players in other zones: chat and what the player list needs.
pub fn crosses_dimensions(p: &EventPayload) -> bool {
    matches!(p, EventPayload::Chat { .. } | EventPayload::FriendId { .. } | EventPayload::PedLooks(_))
}

impl Server {
    pub(super) fn dimension_of(&self, id: u16) -> u32 {
        self.clients.iter().find(|c| c.id == id).map_or(WORLD, |c| c.dimension)
    }

    /// Moves player `id` to `zone`. Returns what to send; nothing when already there or unknown.
    pub(super) fn set_dimension(&mut self, id: u16, zone: u32, now: Instant) -> Vec<Datagram> {
        let Some(idx) = self.clients.iter().position(|c| c.id == id) else { return Vec::new() };
        let old = self.clients[idx].dimension;
        if old == zone {
            return Vec::new();
        }
        let mut out = Vec::new();
        if old == WORLD {
            // No street people or cars of theirs, and none of the world's for them.
            out.extend(self.npc_on_leave(id, now));
        }
        let peers = |s: &Self, z: u32| -> Vec<usize> { (0..s.clients.len()).filter(|&i| i != idx && s.clients[i].dimension == z).collect() };
        for i in peers(self, old) {
            self.hide_from(i, idx);
            self.hide_from(idx, i);
        }
        self.clients[idx].dimension = zone;
        // Rates start afresh both ways (what they last got of each other no longer applies).
        self.clients[idx].last_pose_relay.clear();
        self.clients[idx].last_state_relay.clear();
        self.clients[idx].pose_nearest = (None, Vec::new());
        for c in &mut self.clients {
            c.last_pose_relay.remove(&id);
            c.last_state_relay.remove(&u64::from(id));
        }
        // Its street-area message is sent again: "follow nobody" outside the world, its real
        // area at the next assignment back in it.
        self.npc_area_again(id);
        if zone != WORLD && self.npc_client_any_zone(idx) {
            // "Follow nobody": its own zone with no one following (an owner id of 0 does not
            // encode; in 0.25.0 that held every later event of the session back).
            self.clients[idx].reliable.enqueue(0, EventPayload::ZoneState { owner_id: id, followers: 0 });
        }
        for i in peers(self, zone) {
            self.show_to(i, idx);
            self.show_to(idx, i);
        }
        for i in 0..self.clients.len() {
            out.extend(self.flush_reliable_for(i, now));
        }
        self.cfg.logger.info(format!("[zone] {} (#{id}) moved from zone {old:#x} to zone {zone:#x}", self.clients[idx].name));
        out
    }

    /// A newcomer (in [`WORLD`]) and the players in other zones are told of each other's absence.
    pub(super) fn hide_other_dimensions(&mut self, new_idx: usize, now: Instant) -> Vec<Datagram> {
        let zone = self.clients[new_idx].dimension;
        let away: Vec<usize> = (0..self.clients.len()).filter(|&i| i != new_idx && self.clients[i].dimension != zone).collect();
        let mut out = Vec::new();
        for i in away {
            self.hide_from(i, new_idx);
            self.hide_from(new_idx, i);
            out.extend(self.flush_reliable_for(i, now));
        }
        out
    }

    /// Tells client `to` that client `who` left its part of the world.
    fn hide_from(&mut self, to: usize, who: usize) {
        let (id, name) = (self.clients[who].id, self.clients[who].name.clone());
        let ev = if self.clients[to].caps & caps::RACE != 0 {
            encode_zone_hidden(id)
        } else {
            encode_player_left(id, &name, ByeReason::Leaving)
        };
        self.clients[to].reliable.enqueue(0, ev);
    }

    /// Tells client `to` that client `who` is in its part of the world, with what a late joiner gets of them.
    fn show_to(&mut self, to: usize, who: usize) {
        let (id, name) = (self.clients[who].id, self.clients[who].name.clone());
        let to_caps = self.clients[to].caps;
        let ev = if to_caps & caps::RACE != 0 { encode_zone_shown(id) } else { encode_player_joined(id, &name) };
        self.clients[to].reliable.enqueue(0, ev);
        if to_caps & caps::PED_LOOKS != 0
            && let Some(looks) = self.clients[who].last_looks.clone()
        {
            self.clients[to].reliable.enqueue(id, EventPayload::PedLooks(looks));
        }
        if to_caps & caps::FRIENDS != 0
            && let Some(fid) = self.clients[who].friend_id
        {
            self.clients[to].reliable.enqueue(id, EventPayload::FriendId { id: fid });
        }
        if to_caps & caps::VEHICLE_PARK != 0 {
            for (owner, state) in self.parked.all().into_iter().filter(|(o, _)| *o == id) {
                self.clients[to].reliable.enqueue(owner, EventPayload::VehicleParked(state));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::server::testkit::*;
    use crate::session_events::SessionEvent;
    use std::time::Duration;

    #[test]
    fn a_player_in_another_zone_is_out_of_sight_but_hears_chat_and_comes_back() {
        let t = Instant::now();
        let mut srv = Server::new(Config::default(), t);
        let all = caps::ALL_V3 | caps::RACE;
        let a = join(&mut srv, 1, "Ana", all, t);
        let b = join(&mut srv, 2, "Bo", all, t);
        let _c = join(&mut srv, 3, "Cy", caps::ALL_V3, t); // older mod
        for (n, x) in [(1, 0.0), (2, 3.0), (3, 6.0)] {
            let _ = at(&mut srv, n, [x, 0.0, 0.0], 10, t);
        }
        let out = srv.set_dimension(b, 0x5243_0001, t);
        assert!(session(&out, 1).contains(&SessionEvent::ZoneHidden { player: b }), "a race-aware mod hears 'hidden'");
        assert!(session(&out, 2).contains(&SessionEvent::ZoneHidden { player: a }));
        assert!(session(&out, 3).iter().any(|e| matches!(e, SessionEvent::PlayerLeft { player_id, .. } if *player_id == b)), "an older mod hears 'left'");
        let t1 = t + Duration::from_millis(200);
        let out = at(&mut srv, 1, [1.0, 0.0, 0.0], 11, t1);
        assert!(!states_from(&out, 2).contains(&a), "no states across zones");
        assert!(states_from(&out, 3).contains(&a));
        let out = at(&mut srv, 2, [3.0, 1.0, 0.0], 11, t1);
        assert!(out.is_empty(), "the racer's states reach nobody in the world");
        let out = say(&mut srv, 1, 0, "hello all", t1);
        assert!(events(&out, 2).iter().any(|e| matches!(&e.payload, EventPayload::Chat { text } if text == "hello all")), "chat crosses zones");
        let out = srv.set_dimension(b, WORLD, t1);
        assert!(session(&out, 1).contains(&SessionEvent::ZoneShown { player: b }));
        assert!(session(&out, 3).iter().any(|e| matches!(e, SessionEvent::PlayerJoined { player_id, .. } if *player_id == b)));
        // A newcomer does not see a racer.
        let _ = srv.set_dimension(b, 7, t1);
        let late = Instant::now();
        let _d = join(&mut srv, 4, "Di", all, late);
        assert_eq!(srv.dimension_of(b), 7);
    }

    /// 0.25.0: opening a race sent the racer a zone owner of 0, which does not encode; every
    /// later event to that player was held back (no new players, calls or invites all session).
    #[test]
    fn a_racer_still_hears_everything_after_the_race_zone() {
        let t = Instant::now();
        let mut srv = Server::new(Config { npc_sync: true, ..Config::default() }, t);
        let all = caps::ALL_V3 | caps::RACE | caps::NPC_SYNC | caps::NPC_FULL;
        let _a = join(&mut srv, 1, "Ana", all, t);
        let b = join(&mut srv, 2, "Bo", all, t);
        let out = srv.set_dimension(b, 0x5243_0001, t);
        let ev = events(&out, 2);
        assert!(ev.iter().any(|e| matches!(e.payload, EventPayload::ZoneState { owner_id, followers: 0 } if owner_id == b)), "follow nobody: its own zone: {ev:?}");
        let out = srv.set_dimension(b, WORLD, t + Duration::from_millis(100));
        let _ = out;
        let late = t + Duration::from_millis(200);
        let out = join(&mut srv, 3, "Cy", all, late);
        let _ = out;
        let out = say(&mut srv, 1, 0, "still here", late + Duration::from_millis(50));
        assert!(events(&out, 2).iter().any(|e| matches!(&e.payload, EventPayload::Chat { text } if text == "still here")), "later events still reach the racer");
        let i = srv.clients.iter().position(|c| c.id == b).unwrap();
        assert!(srv.clients[i].reliable.take_refused().is_empty());
    }

    #[test]
    fn only_chat_friend_ids_and_looks_cross_zones() {
        assert!(crosses_dimensions(&EventPayload::Chat { text: "hi".into() }));
        assert!(crosses_dimensions(&EventPayload::FriendId { id: 1 }));
        assert!(!crosses_dimensions(&EventPayload::ZoneState { owner_id: 1, followers: 0 }));
    }
}
