// SPDX-License-Identifier: GPL-3.0-or-later
//! Simulated players for server tests (0.21.0 zones and races): join, move, send events, and
//! read what each one received.

use std::net::SocketAddr;
use std::time::Instant;

use vicelink_mp_proto::{EventPayload, Hello, MP_VERSION, Packet, Payload, PlayerState, PlayerStateMsg, ReliableEvent, ReliableEventsMsg};

use super::{Datagram, Server};
use crate::session_events::{SessionEvent, decode_session_event};

pub fn addr(n: u8) -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], 32_000 + u16::from(n)))
}

/// Joins simulated player `n` with `caps`; returns its player id.
/// Joins simulated player `n` and returns what the server sent at once.
pub fn join_out(srv: &mut Server, n: u8, name: &str, caps: u32, now: Instant) -> Vec<Datagram> {
    let h = Hello { nonce: u32::from(n), mp_version: MP_VERSION.into(), player_name: name.into(), caps, password: String::new(), host_key: None };
    srv.on_datagram(addr(n), &Packet::new(1, 0, 0, 10, Payload::Hello(h)).encode().unwrap(), now)
}

pub fn join(srv: &mut Server, n: u8, name: &str, caps: u32, now: Instant) -> u16 {
    let h = Hello { nonce: u32::from(n), mp_version: MP_VERSION.into(), player_name: name.into(), caps, password: String::new(), host_key: None };
    let _ = srv.on_datagram(addr(n), &Packet::new(1, 0, 0, 10, Payload::Hello(h)).encode().unwrap(), now);
    srv.clients.iter().find(|c| c.addr == addr(n)).expect("joined").id
}

/// Simulated player `n` reports a state at `pos` (`seq` must grow per player).
pub fn at(srv: &mut Server, n: u8, pos: [f32; 3], seq: u16, now: Instant) -> Vec<Datagram> {
    at_state(srv, n, PlayerState { pos, ..PlayerState::default() }, seq, now)
}

pub fn at_state(srv: &mut Server, n: u8, state: PlayerState, seq: u16, now: Instant) -> Vec<Datagram> {
    let st = PlayerStateMsg { player_id: 0, state };
    srv.on_datagram(addr(n), &Packet::new(seq, 0, 0, 10, Payload::PlayerState(st)).encode().unwrap(), now)
}

/// Simulated player `n` sends one reliable event (`seq`: 0 for its first, then one more each).
pub fn send(srv: &mut Server, n: u8, seq: u16, payload: EventPayload, now: Instant) -> Vec<Datagram> {
    let ev = ReliableEvent { event_seq: seq, sender_id: 0, payload };
    let pkt = Packet::new(seq, 0, 0, 10, Payload::ReliableEvents(ReliableEventsMsg { events: vec![ev] }));
    srv.on_datagram(addr(n), &pkt.encode().unwrap(), now)
}

/// A chat line or command from simulated player `n`.
pub fn say(srv: &mut Server, n: u8, seq: u16, text: &str, now: Instant) -> Vec<Datagram> {
    send(srv, n, seq, EventPayload::Chat { text: text.into() }, now)
}

pub fn packets(out: &[Datagram], n: u8) -> Vec<Packet> {
    out.iter().filter(|(a, _)| *a == addr(n)).filter_map(|(_, b)| Packet::decode(b).ok()).collect()
}

/// Reliable events simulated player `n` received.
pub fn events(out: &[Datagram], n: u8) -> Vec<ReliableEvent> {
    packets(out, n)
        .into_iter()
        .filter_map(|p| if let Payload::ReliableEvents(ReliableEventsMsg { events }) = p.payload { Some(events) } else { None })
        .flatten()
        .collect()
}

/// Server session events (`$VLMP:`) simulated player `n` received.
pub fn session(out: &[Datagram], n: u8) -> Vec<SessionEvent> {
    events(out, n).iter().filter_map(decode_session_event).collect()
}

/// Server text lines (command replies) simulated player `n` received.
pub fn lines(out: &[Datagram], n: u8) -> Vec<String> {
    session(out, n).into_iter().filter_map(|e| if let SessionEvent::Info { text } = e { Some(text) } else { None }).collect()
}

/// Player states simulated player `n` received, by sender.
pub fn states_from(out: &[Datagram], n: u8) -> Vec<u16> {
    packets(out, n).into_iter().filter_map(|p| if let Payload::PlayerState(s) = p.payload { Some(s.player_id) } else { None }).collect()
}

#[cfg(test)]
mod layer_tests {
    use super::*;
    use crate::Config;
    use vicelink_mp_proto::caps;
    use vicelink_mp_proto::layer::{LayerEvent, tag};

    fn join_as(srv: &mut Server, n: u8, name: &str, ver: &str, now: Instant) -> Vec<Datagram> {
        let h = Hello { nonce: u32::from(n), mp_version: ver.into(), player_name: name.into(), caps: caps::ALL_V3, password: String::new(), host_key: None };
        srv.on_datagram(addr(n), &Packet::new(1, 0, 0, 10, Payload::Hello(h)).encode().unwrap(), now)
    }

    fn layer_events(out: &[Datagram], n: u8) -> Vec<EventPayload> {
        events(out, n).into_iter().map(|e| e.payload).filter(|p| matches!(p, EventPayload::Unknown { tag, .. } if tag::is_layer(*tag))).collect()
    }

    #[test]
    fn newer_events_reach_only_players_that_read_them_and_old_players_still_decode_everything() {
        let t0 = Instant::now();
        let mut srv = Server::new(Config::default(), t0);
        let new_out = join_as(&mut srv, 1, "New", MP_VERSION, t0);
        let ok: Vec<_> = layer_events(&new_out, 1);
        assert_eq!(ok, vec![vicelink_mp_proto::layer::server_ok()], "a 0.26.0 player is told");
        let old_out = join_as(&mut srv, 2, "Old", "0.25.1", t0);
        assert!(layer_events(&old_out, 2).is_empty(), "a 0.25.1 player is not");
        let _ = join_as(&mut srv, 3, "New2", MP_VERSION, t0);

        let tyres = LayerEvent::Tyres { net_id: 0x1_0001, burst: 0b11 }.to_payload();
        let out = send(&mut srv, 1, 0, tyres.clone(), t0);
        assert_eq!(layer_events(&out, 3), vec![tyres], "relayed to the other new player");
        assert!(layer_events(&out, 2).is_empty(), "never to the old one");
        // Every packet the server sent decodes (an unknown tag is always the last of its packet).
        for (_, b) in &out {
            assert!(Packet::decode(b).is_ok());
        }
        // A player cannot speak for the server.
        let out = send(&mut srv, 1, 1, vicelink_mp_proto::layer::server_ok(), t0);
        assert!(layer_events(&out, 3).is_empty());
    }
}
