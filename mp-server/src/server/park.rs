// SPDX-License-Identifier: GPL-3.0-or-later
//! Parked cars (0.21.0, [`caps::VEHICLE_PARK`]).
//!
//! A car its owner left is announced once (`VehicleParked`). The server keeps the last one per car
//! so players who join later get it, and removes it only when the car moves again (a newer
//! `VehicleState`), its owner releases it or leaves, or the owner has more than
//! [`MAX_PARKED_PER_PLAYER`] (oldest first). Clients without the cap get the parked state as a
//! `VehicleState` every [`LEGACY_KEEPALIVE`], which is what a 0.20.0 owner sent itself.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use vicelink_mp_proto::{EventPayload, Header, MAX_PARKED_PER_PLAYER, PARK_ORDER_SLACK_MS, Packet, PacketType, Payload, VehicleState, caps};

use super::{Datagram, Server};

/// The 0.20.0 parked keepalive rate (its copies drop a car silent for 10 s).
pub(super) const LEGACY_KEEPALIVE: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug)]
pub(super) struct Parked {
    pub owner: u16,
    pub state: VehicleState,
    pub at: Instant,
    /// The owner's last `VehicleState` header for this car (`seq`, `timestamp_ms`): the legacy
    /// keepalive repeats that seq with a later timestamp, which a 0.20.0 copy accepts as newer.
    hdr: Option<(u16, u32)>,
    kept: Instant,
}

#[derive(Default)]
pub(super) struct ParkedCars {
    cars: HashMap<u32, Parked>,
}

impl ParkedCars {
    /// Keeps `state` as parked by `owner`; returns the cars of that owner dropped past the cap
    /// (oldest first).
    pub fn park(&mut self, owner: u16, state: VehicleState, hdr: Option<(u16, u32)>, now: Instant) -> Vec<u32> {
        self.cars.insert(state.net_id, Parked { owner, state, at: now, hdr, kept: now });
        let mut dropped = Vec::new();
        loop {
            let mine = self.cars.iter().filter(|(_, p)| p.owner == owner);
            if mine.clone().count() <= MAX_PARKED_PER_PLAYER {
                return dropped;
            }
            let Some(oldest) = mine.min_by_key(|(id, p)| (p.at, **id)).map(|(id, _)| *id) else { return dropped };
            self.cars.remove(&oldest);
            dropped.push(oldest);
        }
    }

    /// `sender`'s `VehicleState` for `net_id` was accepted: the car moves again (or another
    /// player took it). A state from its owner within [`PARK_ORDER_SLACK_MS`] of the park may
    /// have been sent before it and is ignored. `true` when the car was parked.
    pub fn on_state(&mut self, sender: u16, net_id: u32, now: Instant) -> bool {
        let woken = self.cars.get(&net_id).is_some_and(|p| {
            p.owner != sender || now.saturating_duration_since(p.at) >= Duration::from_millis(PARK_ORDER_SLACK_MS)
        });
        woken && self.cars.remove(&net_id).is_some()
    }

    pub fn remove(&mut self, net_id: u32) -> Option<Parked> {
        self.cars.remove(&net_id)
    }

    pub fn forget_owner(&mut self, owner: u16) {
        self.cars.retain(|_, p| p.owner != owner);
    }

    /// Every parked car as `(owner, state)`, in a stable order (for a late joiner).
    pub fn all(&self) -> Vec<(u16, VehicleState)> {
        let mut v: Vec<(u16, VehicleState)> = self.cars.values().map(|p| (p.owner, p.state)).collect();
        v.sort_by_key(|(o, s)| (*o, s.net_id));
        v
    }

    /// Cars whose legacy keepalive is due now: `(owner, state, seq, timestamp_ms)`.
    pub fn keepalive_due(&mut self, now: Instant) -> Vec<(u16, VehicleState, u16, u32)> {
        let mut due = Vec::new();
        for p in self.cars.values_mut() {
            if let Some((seq, ts)) = p.hdr
                && now.saturating_duration_since(p.kept) >= LEGACY_KEEPALIVE
            {
                p.kept = now;
                let later = now.saturating_duration_since(p.at).as_millis().max(1) as u32;
                due.push((p.owner, p.state, seq, ts.wrapping_add(later)));
            }
        }
        due.sort_by_key(|(o, s, ..)| (*o, s.net_id));
        due
    }

    #[cfg(test)]
    pub fn get(&self, net_id: u32) -> Option<&Parked> {
        self.cars.get(&net_id)
    }
}

impl Server {
    /// A `VehicleParked` from `sender`: kept when the sender may publish that car (the same rule
    /// as its `VehicleState`); the owner's oldest cars past the cap are released to everyone.
    pub(super) fn park_accept(&mut self, sender: u16, state: &VehicleState, now: Instant) -> bool {
        let net_id = state.net_id;
        // Shared street cars (0.18.0) keep their own rules (zone owner, followers only).
        if vicelink_mp_proto::is_world_car(net_id) || self.is_invisible(sender) || !self.may_drive(sender, net_id, now) {
            return false;
        }
        self.vehicle_owners.insert(net_id, (sender, now));
        // The car's looks go with it to whoever parks it (late joiners get both).
        if let Some(l) = self.vehicle_looks.get_mut(&net_id) {
            l.0 = sender;
        }
        let hdr = self.client(sender).and_then(|c| c.last_vehicle_seq.get(&net_id).copied());
        let mut parked = *state;
        parked.owner_id = sender;
        for old in self.parked.park(sender, parked, hdr, now) {
            self.vehicle_owners.remove(&old);
            self.cfg.logger.info(format!("Parked car {old:#x} of player id={sender} released: more than {MAX_PARKED_PER_PLAYER} parked."));
            for c in &mut self.clients {
                if c.id != sender && c.caps & (caps::VEHICLE_PARK | caps::NPC_FULL) != 0 {
                    c.reliable.enqueue(sender, EventPayload::VehicleRelease { net_id: old });
                }
            }
        }
        true
    }

    /// Repeats each parked car to clients without [`caps::VEHICLE_PARK`] (0.20.0 keepalive).
    pub(super) fn park_tick(&mut self, now: Instant) -> Vec<Datagram> {
        if self.clients.iter().all(|c| c.caps & caps::VEHICLE_PARK != 0) {
            return Vec::new();
        }
        let mut out = Vec::new();
        for (owner, state, seq, ts) in self.parked.keepalive_due(now) {
            let pkt = Packet { header: Header::new(PacketType::VehicleState, seq, 0, 0, ts), payload: Payload::VehicleState(state) };
            let Ok(bytes) = pkt.encode() else { continue };
            let mut sent = self.relay_state_bytes(owner, state.pos, &bytes, (1 << 32) | u64::from(state.net_id), true, now);
            sent.retain(|(addr, _)| self.clients.iter().any(|c| c.addr == *addr && c.caps & caps::VEHICLE_PARK == 0));
            out.extend(sent);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use std::net::SocketAddr;
    use vicelink_mp_proto::{Hello, MP_VERSION, PlayerState, PlayerStateMsg, ReliableEvent, ReliableEventsMsg};

    fn addr(n: u8) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], 32_000 + u16::from(n)))
    }

    fn hello(nonce: u32, name: &str, caps: u32) -> Vec<u8> {
        let h = Hello { nonce, mp_version: MP_VERSION.into(), player_name: name.into(), caps, password: String::new(), host_key: None };
        Packet::new(1, 0, 0, 10, Payload::Hello(h)).encode().unwrap()
    }

    fn packets_for(out: &[Datagram], n: u8) -> Vec<Packet> {
        out.iter().filter(|(a, _)| *a == addr(n)).filter_map(|(_, b)| Packet::decode(b).ok()).collect()
    }

    fn events_for(out: &[Datagram], n: u8) -> Vec<EventPayload> {
        packets_for(out, n)
            .into_iter()
            .filter_map(|p| if let Payload::ReliableEvents(ReliableEventsMsg { events }) = p.payload { Some(events) } else { None })
            .flatten()
            .map(|e| e.payload)
            .collect()
    }

    fn parks_for(out: &[Datagram], n: u8) -> Vec<VehicleState> {
        events_for(out, n).into_iter().filter_map(|e| if let EventPayload::VehicleParked(s) = e { Some(s) } else { None }).collect()
    }

    fn states_for(out: &[Datagram], n: u8) -> Vec<(u16, u32, VehicleState)> {
        packets_for(out, n)
            .into_iter()
            .filter_map(|p| if let Payload::VehicleState(s) = p.payload { Some((p.header.seq, p.header.timestamp_ms, s)) } else { None })
            .collect()
    }

    /// `ev_seq`: the sender's reliable event number (from 0, in order); `seq`: the packet's.
    fn send_event(srv: &mut Server, n: u8, seq: u16, ev_seq: u16, payload: EventPayload, now: Instant) -> Vec<Datagram> {
        let ev = ReliableEvent { event_seq: ev_seq, sender_id: 0, payload };
        let pkt = Packet::new(seq, 0, 0, 10, Payload::ReliableEvents(ReliableEventsMsg { events: vec![ev] }));
        srv.on_datagram(addr(n), &pkt.encode().unwrap(), now)
    }

    fn send_state(srv: &mut Server, n: u8, seq: u16, ts: u32, s: VehicleState, now: Instant) -> Vec<Datagram> {
        srv.on_datagram(addr(n), &Packet::new(seq, 0, 0, ts, Payload::VehicleState(s)).encode().unwrap(), now)
    }

    fn car(owner: u16, n: u32) -> VehicleState {
        VehicleState { net_id: (u32::from(owner) << 16) | n, model: 0x99, pos: [10.0, 0.0, 10.0], ..VehicleState::default() }
    }

    #[test]
    fn the_store_caps_each_owner_oldest_first_and_ignores_a_state_sent_before_the_park() {
        let t0 = Instant::now();
        let mut p = ParkedCars::default();
        for i in 1..=MAX_PARKED_PER_PLAYER as u32 {
            assert!(p.park(1, car(1, i), None, t0 + Duration::from_secs(u64::from(i))).is_empty());
        }
        assert!(p.park(2, car(2, 1), None, t0).is_empty(), "another owner's car does not count");
        let t = t0 + Duration::from_secs(60);
        assert_eq!(p.park(1, car(1, 9), None, t), vec![car(1, 1).net_id], "the oldest goes");
        // Parking the same car again replaces it, no eviction.
        assert!(p.park(1, car(1, 9), None, t).is_empty());
        // A state from the owner right after the park: sent before it, the car stays.
        assert!(!p.on_state(1, car(1, 9).net_id, t + Duration::from_millis(PARK_ORDER_SLACK_MS - 1)));
        assert!(p.get(car(1, 9).net_id).is_some());
        // Another player's state: taken now.
        assert!(p.on_state(3, car(1, 9).net_id, t));
        assert!(p.get(car(1, 9).net_id).is_none());
        // The owner's later state wakes it.
        assert!(p.on_state(1, car(1, 2).net_id, t + Duration::from_millis(PARK_ORDER_SLACK_MS)));
        p.forget_owner(1);
        assert_eq!(p.all().iter().map(|(o, _)| *o).collect::<Vec<_>>(), vec![2]);
    }

    #[test]
    fn a_parked_car_reaches_new_clients_once_late_joiners_too_and_old_clients_as_a_keepalive() {
        let t0 = Instant::now();
        let mut srv = Server::new(Config::default(), t0);
        let _ = srv.on_datagram(addr(1), &hello(1, "Ana", caps::ALL_V3), t0);
        let _ = srv.on_datagram(addr(2), &hello(2, "Ben", caps::ALL_V3), t0);
        let _ = srv.on_datagram(addr(3), &hello(3, "Old", caps::ALL_V3 & !caps::VEHICLE_PARK), t0);
        let ana = srv.clients[0].id;
        let v = car(ana, 1);
        let t1 = t0 + Duration::from_millis(100);
        let _ = send_state(&mut srv, 1, 40, 5_000, v, t1);

        // The park goes to Ben (new), not to Old; nothing is stored for a stranger's car.
        let t2 = t1 + Duration::from_secs(3);
        let out = send_event(&mut srv, 1, 41, 0, EventPayload::VehicleParked(v), t2);
        assert!(matches!(parks_for(&out, 2).as_slice(), [s] if s.net_id == v.net_id && s.owner_id == ana));
        assert!(parks_for(&out, 3).is_empty());
        let out = send_event(&mut srv, 2, 41, 0, EventPayload::VehicleParked(car(ana, 2)), t2);
        assert!(parks_for(&out, 1).is_empty(), "Ben may not park Ana's other car");

        // Old gets the parked state as a VehicleState every 2 s: same seq, a later timestamp.
        assert!(states_for(&srv.tick(t2 + Duration::from_millis(1_900)), 3).is_empty());
        let got = states_for(&srv.tick(t2 + LEGACY_KEEPALIVE), 3);
        assert_eq!(got.len(), 1);
        assert_eq!((got[0].0, got[0].2.net_id), (40, v.net_id));
        assert!(got[0].1 > 5_000);
        assert!(states_for(&srv.tick(t2 + LEGACY_KEEPALIVE), 2).is_empty(), "never to a new client");

        // A late joiner with the cap gets it.
        let t3 = t2 + Duration::from_secs(5);
        let out = srv.on_datagram(addr(4), &hello(4, "Cal", caps::ALL_V3), t3);
        assert!(parks_for(&out, 4).iter().any(|s| s.net_id == v.net_id));

        // Ben bumps it and sends it: the park is over, nothing more for late joiners or Old.
        let ben = srv.clients[1].id;
        let pos = PlayerStateMsg { player_id: ben, state: PlayerState::default() };
        let _ = srv.on_datagram(addr(2), &Packet::new(50, 0, 0, 10, Payload::PlayerState(pos)).encode().unwrap(), t3);
        let out = send_state(&mut srv, 2, 51, 9_000, v, t3);
        assert!(!states_for(&out, 1).is_empty(), "Ben's state reaches Ana");
        assert!(srv.parked.get(v.net_id).is_none());
        let out = srv.on_datagram(addr(5), &hello(5, "Dee", caps::ALL_V3), t3);
        assert!(parks_for(&out, 5).is_empty());
    }

    #[test]
    fn release_and_leaving_remove_a_parked_car_and_the_cap_releases_the_oldest() {
        let t0 = Instant::now();
        let mut srv = Server::new(Config::default(), t0);
        let _ = srv.on_datagram(addr(1), &hello(1, "Ana", caps::ALL_V3), t0);
        let _ = srv.on_datagram(addr(2), &hello(2, "Ben", caps::ALL_V3), t0);
        let ana = srv.clients[0].id;
        let mut seq = 10;
        for i in 1..=MAX_PARKED_PER_PLAYER as u32 + 1 {
            seq += 1;
            let out = send_event(&mut srv, 1, seq, i as u16 - 1, EventPayload::VehicleParked(car(ana, i)), t0 + Duration::from_secs(u64::from(i)));
            if i as usize > MAX_PARKED_PER_PLAYER {
                assert!(events_for(&out, 2).contains(&EventPayload::VehicleRelease { net_id: car(ana, 1).net_id }), "oldest released");
            }
        }
        assert!(srv.parked.get(car(ana, 1).net_id).is_none());
        let out = send_event(&mut srv, 1, seq + 1, MAX_PARKED_PER_PLAYER as u16 + 1, EventPayload::VehicleRelease { net_id: car(ana, 2).net_id }, t0 + Duration::from_secs(9));
        assert!(events_for(&out, 2).contains(&EventPayload::VehicleRelease { net_id: car(ana, 2).net_id }), "reaches a client without NPC_FULL");
        assert!(srv.parked.get(car(ana, 2).net_id).is_none());
        let _ = srv.on_datagram(addr(1), &Packet::new(seq + 2, 0, 0, 10, Payload::Bye(vicelink_mp_proto::Bye { reason: vicelink_mp_proto::ByeReason::Leaving, session_token: srv.clients[0].session_token })).encode().unwrap(), t0 + Duration::from_secs(10));
        assert!(srv.parked.all().is_empty(), "the owner left");
    }
}
