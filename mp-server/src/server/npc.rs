// SPDX-License-Identifier: GPL-3.0-or-later
//! Shared NPCs and zones (0.8.0, `npc_sync` in `server.ini`, default off). Design:
//! `docs/research/npc-sync/NOTES.md`.
//!
//! - Once a second [`assign_zones`] puts every `NPC_SYNC` client in a zone: an owner shares the
//!   ambient people around it, a follower (within 250 m of an owner, kept until 350 m) shows them.
//!   Each client is told its zone with `ZoneState` when it changes.
//! - Ped `EntityAdmitRequest`s are accepted only from owners; admits, states and despawns of
//!   peds go only to the owner's followers. Admits are re-sent to followers every 2 s (a lost
//!   packet or a player who just joined the zone gets them).
//! - An owner who leaves or becomes a follower loses its peds: they are despawned, never handed
//!   to another player (no other game has that ped).

use std::collections::HashMap;
use std::time::{Duration, Instant};

use vicelink_mp_proto::{
    DespawnReason, EntityAdmitRequest, EntityAdmitted, EntityDespawn, EntityKind, EntityStateEntry,
    EntityStateMsg, EventPayload, Header, Packet, PacketType, Payload, caps, math::vec3_dist,
};

use super::{Datagram, Server};

/// A player closer than this to an owner joins its zone.
pub const ZONE_ENTER_M: f32 = 250.0;
/// A follower stays in its zone until it is farther than this from the owner.
pub const ZONE_EXIT_M: f32 = 350.0;
const ZONE_INTERVAL: Duration = Duration::from_secs(1);
const READMIT_INTERVAL: Duration = Duration::from_secs(2);
/// A ped its owner sent no state for this long is removed (a lost client despawn or admit).
const STALE_PED: Duration = Duration::from_secs(5);
/// Most peds one owner may have in the registry (the mod shares 48; slack for churn).
pub const MAX_PEDS_PER_OWNER: usize = 64;

/// Zone state of the session's `NPC_SYNC` clients.
#[derive(Debug, Default)]
pub struct Zones {
    /// Player id → its zone owner (itself for an owner).
    owner_of: HashMap<u16, u16>,
    /// Last `ZoneState` sent to each player: `(owner_id, followers)`.
    sent: HashMap<u16, (u16, u8)>,
    next_assign: Option<Instant>,
    next_readmit: Option<Instant>,
}

impl Zones {
    pub fn owner_of(&self, player: u16) -> Option<u16> {
        self.owner_of.get(&player).copied()
    }

    fn is_owner(&self, player: u16) -> bool {
        self.owner_of(player) == Some(player)
    }

    fn followers(&self, owner: u16) -> u8 {
        self.owner_of.iter().filter(|&(&p, &o)| o == owner && p != owner).count().min(255) as u8
    }
}

/// Assigns zones (pure). `players`: `(id, last known position)` of every `NPC_SYNC` client;
/// `prev`: the previous assignment. Returns player id → owner id (itself for an owner).
///
/// Ascending id order: a player keeps its previous owner while within [`ZONE_EXIT_M`], else
/// follows the nearest owner within [`ZONE_ENTER_M`], else owns a zone. Owners are never
/// followers, so there are no chains; no position → own zone.
#[cfg(test)]
pub fn assign_zones(players: &[(u16, Option<[f32; 3]>)], prev: &HashMap<u16, u16>) -> HashMap<u16, u16> {
    assign_zones_first(players, prev, &[])
}

/// [`assign_zones`], but players in `first` are placed before everyone (co-op: a player on a
/// story mission owns the zone, so the mission's enemies are the ones shared).
pub fn assign_zones_first(players: &[(u16, Option<[f32; 3]>)], prev: &HashMap<u16, u16>, first: &[u16]) -> HashMap<u16, u16> {
    let mut sorted = players.to_vec();
    sorted.sort_unstable_by_key(|&(id, _)| (!first.contains(&id), id));
    let mut owners: Vec<(u16, [f32; 3])> = Vec::new();
    let mut out = HashMap::with_capacity(sorted.len());
    for (id, pos) in sorted {
        let Some(pos) = pos else {
            out.insert(id, id);
            continue;
        };
        let kept = prev
            .get(&id)
            .filter(|&&o| o != id)
            .and_then(|o| owners.iter().find(|(oid, _)| oid == o))
            .filter(|(_, opos)| vec3_dist(pos, *opos) <= ZONE_EXIT_M)
            .map(|(oid, _)| *oid);
        let nearest = || {
            owners
                .iter()
                .map(|(oid, opos)| (*oid, vec3_dist(pos, *opos)))
                .filter(|&(_, d)| d <= ZONE_ENTER_M)
                .min_by(|a, b| a.1.total_cmp(&b.1))
                .map(|(oid, _)| oid)
        };
        match kept.or_else(nearest) {
            Some(owner) => {
                out.insert(id, owner);
            }
            None => {
                owners.push((id, pos));
                out.insert(id, id);
            }
        }
    }
    out
}

impl Server {
    fn npc_client(&self, idx: usize) -> bool {
        self.clients[idx].caps & caps::NPC_SYNC != 0
    }

    /// Sends one entity packet to client `idx` (same header handling as the registry paths).
    fn npc_packet(&mut self, idx: usize, payload: Payload, now_ms: u64) -> Option<Datagram> {
        let c = &mut self.clients[idx];
        let header = c.reliable.build_header(payload.packet_type(), now_ms);
        c.needs_reliable_ack = false;
        Packet { header, payload }.encode().ok().map(|b| (c.addr, b))
    }

    fn npc_follower_indices(&self, owner: u16) -> Vec<usize> {
        (0..self.clients.len())
            .filter(|&i| {
                let id = self.clients[i].id;
                id != owner && self.npc_client(i) && self.zones.owner_of(id) == Some(owner)
            })
            .collect()
    }

    /// Despawns every ped `owner` has in the registry, telling all `NPC_SYNC` clients.
    fn npc_drop_owned(&mut self, owner: u16, reason: DespawnReason, now: Instant) -> Vec<Datagram> {
        let now_ms = self.server_time_ms_u64(now);
        let peds: Vec<u32> = self
            .registry
            .entities_owned_by(owner)
            .into_iter()
            .filter(|id| self.registry.get(*id).is_some_and(|e| e.kind == EntityKind::Ped))
            .collect();
        let mut out = Vec::new();
        for net_id in &peds {
            let Some(d) = self.registry.despawn(*net_id, reason) else { continue };
            for i in 0..self.clients.len() {
                if self.npc_client(i)
                    && let Some(p) = self.npc_packet(i, Payload::EntityDespawn(d), now_ms)
                {
                    out.push(p);
                }
            }
        }
        if !peds.is_empty() {
            self.cfg.logger.info(format!(
                "[npc] removed {} people of player #{owner} ({reason:?})",
                peds.len()
            ));
        }
        out
    }

    /// Zone assignment (1 Hz) and admit re-sends to followers (every 2 s).
    pub(super) fn npc_tick(&mut self, now: Instant) -> Vec<Datagram> {
        let mut out = Vec::new();
        if self.zones.next_assign.is_none_or(|t| now >= t) {
            self.zones.next_assign = Some(now + ZONE_INTERVAL);
            out.extend(self.npc_assign(now));
        }
        if self.zones.next_readmit.is_none_or(|t| now >= t) {
            self.zones.next_readmit = Some(now + READMIT_INTERVAL);
            out.extend(self.npc_readmit(now));
        }
        out
    }

    fn npc_assign(&mut self, now: Instant) -> Vec<Datagram> {
        let players: Vec<(u16, Option<[f32; 3]>)> = (0..self.clients.len())
            .filter(|&i| self.npc_client(i))
            .map(|i| (self.clients[i].id, self.clients[i].pos()))
            .collect();
        let on_mission: Vec<u16> = if self.cfg.coop {
            self.clients.iter().filter(|c| c.coop_story.0).map(|c| c.id).collect()
        } else {
            Vec::new()
        };
        let next = assign_zones_first(&players, &self.zones.owner_of, &on_mission);
        let mut out = Vec::new();
        // Owners that stopped owning lose their people before anyone is told the new zones.
        let lost: Vec<u16> = self
            .zones
            .owner_of
            .iter()
            .filter(|&(&p, &o)| o == p && next.get(&p) != Some(&p))
            .map(|(&p, _)| p)
            .collect();
        for p in lost {
            out.extend(self.npc_drop_owned(p, DespawnReason::ServerRemoved, now));
        }
        if next != self.zones.owner_of {
            let mut desc: Vec<String> = next
                .iter()
                .map(|(&p, &o)| if p == o { format!("#{p} owns") } else { format!("#{p}->#{o}") })
                .collect();
            desc.sort();
            self.cfg.logger.info(format!("[npc] zones: {}", desc.join(", ")));
        }
        self.zones.owner_of = next;
        self.zones.sent.retain(|p, _| self.zones.owner_of.contains_key(p));
        for i in 0..self.clients.len() {
            let id = self.clients[i].id;
            let Some(owner) = self.zones.owner_of(id) else { continue };
            let followers = if owner == id { self.zones.followers(id) } else { 0 };
            if self.zones.sent.get(&id) == Some(&(owner, followers)) {
                continue;
            }
            self.zones.sent.insert(id, (owner, followers));
            self.clients[i]
                .reliable
                .enqueue(0, EventPayload::ZoneState { owner_id: owner, followers });
            out.extend(self.flush_reliable_for(i, now));
        }
        out
    }

    fn npc_readmit(&mut self, now: Instant) -> Vec<Datagram> {
        let now_ms = self.server_time_ms_u64(now);
        let mut out = Vec::new();
        let stale: Vec<(u32, u16)> = self
            .registry
            .iter()
            .filter(|e| e.kind == EntityKind::Ped && now.saturating_duration_since(e.last_updated) >= STALE_PED)
            .map(|e| (e.net_id, e.owner_id))
            .collect();
        for (net_id, owner) in stale {
            let Some(d) = self.registry.despawn(net_id, DespawnReason::ServerRemoved) else { continue };
            self.cfg.logger.debug(format!("[npc] #{net_id} of player #{owner}: no state for 5 s, removed"));
            for i in self.npc_follower_indices(owner) {
                out.extend(self.npc_packet(i, Payload::EntityDespawn(d), now_ms));
            }
        }
        let peds: Vec<EntityAdmitted> = self
            .registry
            .iter()
            .filter(|e| e.kind == EntityKind::Ped)
            .map(|e| EntityAdmitted {
                local_token: 0,
                net_id: e.net_id,
                owner_id: e.owner_id,
                kind: e.kind,
                model: e.model,
                generation: self.registry.generation(),
            })
            .collect();
        for adm in peds {
            for i in self.npc_follower_indices(adm.owner_id) {
                out.extend(self.npc_packet(i, Payload::EntityAdmitted(adm), now_ms));
            }
        }
        out
    }

    /// Ped admit requests (`None`: not a ped, the caller handles it as before).
    pub(super) fn npc_admit(
        &mut self,
        sender_id: u16,
        req: EntityAdmitRequest,
        now: Instant,
    ) -> Option<Vec<Datagram>> {
        if req.kind() != EntityKind::Ped {
            return None;
        }
        let refuse = if !self.zones.is_owner(sender_id) {
            Some("not a zone owner")
        } else if self.zones.followers(sender_id) == 0 {
            Some("nobody follows the zone")
        } else if self.registry.entities_owned_by(sender_id).len() >= MAX_PEDS_PER_OWNER {
            Some("per-owner limit reached")
        } else {
            None
        };
        if let Some(why) = refuse {
            self.cfg.logger.debug(format!("[npc] admit refused for player #{sender_id}: {why}"));
            return Some(Vec::new());
        }
        let Some(adm) = self.registry.admit(sender_id, req, now) else {
            self.cfg.logger.warn(format!("[npc] admit refused for player #{sender_id}: registry full"));
            return Some(Vec::new());
        };
        let now_ms = self.server_time_ms_u64(now);
        let mut out = Vec::new();
        if let Some(idx) = self.clients.iter().position(|c| c.id == sender_id) {
            out.extend(self.npc_packet(idx, Payload::EntityAdmitted(adm), now_ms));
        }
        for i in self.npc_follower_indices(sender_id) {
            let other = EntityAdmitted { local_token: 0, ..adm };
            out.extend(self.npc_packet(i, Payload::EntityAdmitted(other), now_ms));
        }
        Some(out)
    }

    /// Relays accepted ped state entries from `sender_id` to its followers only.
    pub(super) fn npc_relay_states(
        &mut self,
        sender_id: u16,
        header: Header,
        entries: Vec<EntityStateEntry>,
    ) -> Vec<Datagram> {
        if entries.is_empty() {
            return Vec::new();
        }
        let pkt = Packet {
            header: Header::new(PacketType::EntityState, header.seq, 0, 0, header.timestamp_ms),
            payload: Payload::EntityState(EntityStateMsg { entries }),
        };
        let Ok(base) = pkt.encode() else { return Vec::new() };
        self.npc_follower_indices(sender_id)
            .into_iter()
            .map(|i| {
                let mut bytes = base.clone();
                let (ack, ack_bits) = self.clients[i].reliable.ack_state();
                bytes[8..10].copy_from_slice(&ack.to_le_bytes());
                bytes[10..14].copy_from_slice(&ack_bits.to_le_bytes());
                (self.clients[i].addr, bytes)
            })
            .collect()
    }

    /// A client removes one of its own peds (gone, out of range, or it stopped sharing).
    pub(super) fn on_client_entity_despawn(
        &mut self,
        src: std::net::SocketAddr,
        header: Header,
        d: EntityDespawn,
        now: Instant,
    ) -> Vec<Datagram> {
        let Some(idx) = self.client_by_addr(src) else { return Vec::new() };
        let now_ms = self.server_time_ms_u64(now);
        let sender_id = {
            let c = &mut self.clients[idx];
            c.last_rx = now;
            c.packets_rx += 1;
            c.reliable.process_header(&header, now_ms);
            c.id
        };
        if !self.npc_client(idx)
            || self.registry.get(d.net_id).is_none_or(|e| e.owner_id != sender_id || e.kind != EntityKind::Ped)
        {
            return Vec::new();
        }
        let Some(out_d) = self.registry.despawn(d.net_id, d.reason) else { return Vec::new() };
        self.npc_follower_indices(sender_id)
            .into_iter()
            .filter_map(|i| self.npc_packet(i, Payload::EntityDespawn(out_d), now_ms))
            .collect()
    }

    /// Before the registry hands a leaver's entities on: its people go with it.
    pub(super) fn npc_on_leave(&mut self, leaving_id: u16, now: Instant) -> Vec<Datagram> {
        let out = self.npc_drop_owned(leaving_id, DespawnReason::OwnerLeft, now);
        self.zones.owner_of.remove(&leaving_id);
        self.zones.sent.remove(&leaving_id);
        // Its followers are re-assigned at once (next tick).
        self.zones.next_assign = None;
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use vicelink_mp_proto::{
        CompactEntityState, CompactPedState, Hello, MP_VERSION, PlayerState, PlayerStateMsg, ReliableEventsMsg,
    };
    use std::net::SocketAddr;

    fn addr(n: u8) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], 31_000 + u16::from(n)))
    }

    fn hello(nonce: u32, name: &str, caps: u32) -> Vec<u8> {
        let h = Hello { nonce, mp_version: MP_VERSION.into(), player_name: name.into(), caps, password: String::new() };
        Packet::new(1, 0, 0, 10, Payload::Hello(h)).encode().unwrap()
    }

    fn at_pos(srv: &mut Server, n: u8, id: u16, x: f32, seq: u16, now: Instant) -> Vec<Datagram> {
        let st = PlayerStateMsg { player_id: id, state: PlayerState { pos: [x, 0.0, 10.0], ..PlayerState::default() } };
        srv.on_datagram(addr(n), &Packet::new(seq, 0, 0, 10, Payload::PlayerState(st)).encode().unwrap(), now)
    }

    fn packets_for(out: &[Datagram], n: u8) -> Vec<Packet> {
        out.iter().filter(|(a, _)| *a == addr(n)).filter_map(|(_, b)| Packet::decode(b).ok()).collect()
    }

    fn zone_events(out: &[Datagram], n: u8) -> Vec<(u16, u8)> {
        packets_for(out, n)
            .into_iter()
            .filter_map(|p| if let Payload::ReliableEvents(ReliableEventsMsg { events }) = p.payload { Some(events) } else { None })
            .flatten()
            .filter_map(|e| if let EventPayload::ZoneState { owner_id, followers } = e.payload { Some((owner_id, followers)) } else { None })
            .collect()
    }

    #[test]
    fn npc_cap_is_off_by_default_and_granted_when_the_host_turns_it_on() {
        let t0 = Instant::now();
        let mut srv = Server::new(Config::default(), t0);
        let _ = srv.on_datagram(addr(1), &hello(1, "Ana", caps::ALL_V3), t0);
        assert_eq!(srv.clients[0].caps & caps::NPC_SYNC, 0);
        let mut srv = Server::new(Config { npc_sync: true, ..Config::default() }, t0);
        let _ = srv.on_datagram(addr(1), &hello(1, "Ana", caps::ALL_V3), t0);
        assert_ne!(srv.clients[0].caps & caps::NPC_SYNC, 0);
    }

    #[test]
    fn zones_reach_only_npc_clients_and_ped_states_only_followers() {
        let t0 = Instant::now();
        let mut srv = Server::new(Config { npc_sync: true, ..Config::default() }, t0);
        let _ = srv.on_datagram(addr(1), &hello(1, "Ana", caps::ALL_V3), t0);
        let _ = srv.on_datagram(addr(2), &hello(2, "Ben", caps::ALL_V3), t0);
        let _ = srv.on_datagram(addr(3), &hello(3, "Old", caps::ALL_V3 & !caps::NPC_SYNC), t0);
        let _ = srv.on_datagram(addr(4), &hello(4, "Far", caps::ALL_V3), t0);
        let ids: Vec<u16> = srv.clients.iter().map(|c| c.id).collect();
        let t1 = t0 + Duration::from_millis(10);
        for (n, x) in [(1u8, 0.0f32), (2, 30.0), (3, 10.0), (4, 2000.0)] {
            let _ = at_pos(&mut srv, n, ids[n as usize - 1], x, 2, t1);
        }
        let out = srv.tick(t0 + Duration::from_secs(2));
        assert_eq!(zone_events(&out, 1), vec![(ids[0], 1)], "Ana owns, one follower");
        assert_eq!(zone_events(&out, 2), vec![(ids[0], 0)], "Ben follows Ana");
        assert!(zone_events(&out, 3).is_empty(), "an old mod never gets tag 19");
        assert_eq!(zone_events(&out, 4), vec![(ids[3], 0)], "far away: own zone");

        // Ana admits a person: Ben gets it, Old and Far do not.
        let t2 = t0 + Duration::from_millis(2100);
        let ped = CompactPedState { pos: [5.0, 0.0, 10.0], ..CompactPedState::default() };
        let req = EntityAdmitRequest { local_token: 9, model: 0x77, state: CompactEntityState::Ped(ped) };
        let out = srv.on_datagram(addr(1), &Packet::new(3, 0, 0, 10, Payload::EntityAdmitRequest(req)).encode().unwrap(), t2);
        let admitted = |n| packets_for(&out, n).into_iter().find_map(|p| if let Payload::EntityAdmitted(a) = p.payload { Some(a) } else { None });
        let mine = admitted(1).expect("owner gets its admit");
        assert_eq!(mine.local_token, 9);
        assert_eq!(admitted(2).map(|a| (a.net_id, a.local_token)), Some((mine.net_id, 0)));
        assert!(admitted(3).is_none() && admitted(4).is_none());
        // A follower can't admit peds.
        let out = srv.on_datagram(addr(2), &Packet::new(3, 0, 0, 10, Payload::EntityAdmitRequest(req)).encode().unwrap(), t2);
        assert!(out.iter().all(|(_, b)| !matches!(Packet::decode(b).map(|p| p.payload), Ok(Payload::EntityAdmitted(_)))));

        // States go to Ben only.
        let msg = EntityStateMsg { entries: vec![EntityStateEntry { net_id: mine.net_id, state: CompactEntityState::Ped(ped) }] };
        let out = srv.on_datagram(addr(1), &Packet::new(4, 0, 0, 10, Payload::EntityState(msg)).encode().unwrap(), t2);
        let got = |n| packets_for(&out, n).iter().any(|p| matches!(p.payload, Payload::EntityState(_)));
        assert!(got(2) && !got(3) && !got(4));

        // Ana leaves: Ben is told the person is gone.
        let ana = srv.clients.iter().position(|c| c.id == ids[0]).unwrap();
        let out = srv.remove_client(ana, vicelink_mp_proto::ByeReason::Leaving, t2);
        assert!(packets_for(&out, 2).iter().any(|p| matches!(p.payload, Payload::EntityDespawn(d) if d.net_id == mine.net_id)));
        assert!(srv.registry.is_empty(), "the owner's people are never handed on");
    }

    fn at(x: f32) -> Option<[f32; 3]> {
        Some([x, 0.0, 0.0])
    }

    #[test]
    fn lowest_id_owns_near_players_follow_far_players_own() {
        let z = assign_zones(&[(3, at(50.0)), (1, at(0.0)), (2, at(1000.0)), (4, None)], &HashMap::new());
        assert_eq!(z[&1], 1);
        assert_eq!(z[&3], 1, "50 m from #1: follows");
        assert_eq!(z[&2], 2, "1 km away: own zone");
        assert_eq!(z[&4], 4, "no position yet: own zone");
    }

    #[test]
    fn hysteresis_keeps_a_follower_until_exit_distance() {
        let prev = HashMap::from([(1, 1), (2, 1)]);
        let z = assign_zones(&[(1, at(0.0)), (2, at(300.0))], &prev);
        assert_eq!(z[&2], 1, "300 m < 350 m: still follows");
        let z = assign_zones(&[(1, at(0.0)), (2, at(300.0))], &HashMap::new());
        assert_eq!(z[&2], 2, "300 m > 250 m without history: owns");
        let z = assign_zones(&[(1, at(0.0)), (2, at(400.0))], &prev);
        assert_eq!(z[&2], 2, "past 350 m: leaves");
    }

    #[test]
    fn followers_pick_the_nearest_owner_and_never_chain() {
        // #2 owns 500 m from #1; #3 sits 200 m from #2 and 700 m from #1.
        let z = assign_zones(&[(1, at(0.0)), (2, at(500.0)), (3, at(700.0))], &HashMap::new());
        assert_eq!((z[&1], z[&2], z[&3]), (1, 2, 2));
        // #3 between them but nearer #1: follows #1, and #2 never follows a follower.
        let z = assign_zones(&[(1, at(0.0)), (2, at(500.0)), (3, at(200.0))], &HashMap::new());
        // Co-op: player 2 runs a mission, so it owns the zone and player 1 (owner before) follows.
        let prev: HashMap<u16, u16> = [(1, 1), (2, 1)].into_iter().collect();
        let m = assign_zones_first(&[(1, at(0.0)), (2, at(100.0))], &prev, &[2]);
        assert_eq!((m[&1], m[&2]), (2, 2));
        assert_eq!((z[&2], z[&3]), (2, 1));
    }
}
