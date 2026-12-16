// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::{Header, Hello, InfoRequest, Ping, PlayerState, PlayerStateMsg, Welcome, caps};

fn addr(n: u8) -> SocketAddr {
    format!("203.0.113.{n}:5000{n}").parse().unwrap()
}

fn hello_bytes() -> Vec<u8> {
    Packet::new(
        1,
        0,
        0,
        10,
        Payload::Hello(Hello {
            nonce: 7,
            mp_version: "0.20.0".into(),
            player_name: "Alice".into(),
            caps: caps::ALL_V3,
            password: "hunter2-secret".into(),
            host_key: None,
        }),
    )
    .encode()
    .unwrap()
}

/// Runs the handshake for `src` and returns the client session plus the server key it saw.
fn connect(srv: &mut ServerEndpoint, src: SocketAddr, now: Instant) -> (Session, [u8; 32]) {
    let mut cli = ClientHandshake::new().unwrap();
    let first = srv.on_datagram(src, &cli.init_packet(), now);
    let ServerInbound::Reply { bytes: retry, note: None } = first else { panic!("{first:?}") };
    assert_eq!(retry.len(), RETRY_LEN);
    assert!(matches!(cli.on_datagram(&retry), ClientStep::Resend));
    let ServerInbound::Reply { bytes: accept, .. } = srv.on_datagram(src, &cli.init_packet(), now) else { panic!() };
    match cli.on_datagram(&accept) {
        ClientStep::Done { session, server_key } => (session, server_key),
        other => panic!("{other:?}"),
    }
}

fn deliver(r: ServerInbound) -> Vec<u8> {
    match r {
        ServerInbound::Deliver(p) => p,
        other => panic!("expected Deliver, got {other:?}"),
    }
}

#[test]
fn handshake_roundtrip_seals_both_ways_and_hides_the_password() {
    let now = Instant::now();
    let key = ServerKey::generate().unwrap();
    let public = key.public();
    let mut srv = ServerEndpoint::new(key, now).unwrap();
    let (mut cli, seen) = connect(&mut srv, addr(1), now);
    assert_eq!(seen, public);

    let hello = hello_bytes();
    let sealed = cli.seal(&hello).unwrap();
    assert_eq!(sealed.len(), hello.len() + SEAL_OVERHEAD);
    assert!(!sealed.windows(14).any(|w| w == b"hunter2-secret"), "password never on the wire in clear");
    assert!(!sealed.windows(5).any(|w| w == b"Alice"));
    assert_eq!(deliver(srv.on_datagram(addr(1), &sealed, now)), hello);
    assert_eq!(srv.session_count(), 1);

    let welcome = Packet::new(
        1,
        1,
        0,
        20,
        Payload::Welcome(Welcome {
            nonce: 7,
            session_token: 9,
            player_id: 1,
            server_name: "S".into(),
            host_player_name: "H".into(),
            max_players: 8,
            player_tick_hz: 30,
            vehicle_tick_hz: 30,
            traffic_tick_hz: 20,
            server_time_ms: 20,
            caps: caps::ALL_V3,
        }),
    )
    .encode()
    .unwrap();
    let down = srv.seal_for(addr(1), &welcome).unwrap();
    assert_eq!(cli.open(&down).unwrap(), welcome);
    // Another address has no session: nothing but browser answers and refusals leaves in clear.
    assert_eq!(srv.seal_for(addr(2), &welcome), Err(SecureError::NoSession));
}

#[test]
fn lost_accept_is_answered_again_without_new_key_work_and_retry_is_stateless() {
    let now = Instant::now();
    let mut srv = ServerEndpoint::new(ServerKey::generate().unwrap(), now).unwrap();
    let mut cli = ClientHandshake::new().unwrap();
    let ServerInbound::Reply { bytes: retry, .. } = srv.on_datagram(addr(1), &cli.init_packet(), now) else { panic!() };
    assert!(srv.pending.is_empty() && srv.live.is_empty(), "no state before a valid cookie");
    assert!(matches!(cli.on_datagram(&retry), ClientStep::Resend));
    let init = cli.init_packet();
    let ServerInbound::Reply { bytes: a1, .. } = srv.on_datagram(addr(1), &init, now) else { panic!() };
    let ServerInbound::Reply { bytes: a2, .. } = srv.on_datagram(addr(1), &init, now) else { panic!() };
    assert_eq!(a1, a2, "same Accept for a repeated Init");
    // A cookie is bound to the address: the same Init from elsewhere only gets a Retry.
    let ServerInbound::Reply { bytes: other, .. } = srv.on_datagram(addr(2), &init, now) else { panic!() };
    assert_eq!(other[5], KIND_RETRY);
    // ... and to its time slot: a minute later it is stale.
    let later = now + Duration::from_secs(COOKIE_SLOT_SECS * 2 + 1);
    srv.pending.clear();
    let ServerInbound::Reply { bytes: stale, .. } = srv.on_datagram(addr(1), &init, later) else { panic!() };
    assert_eq!(stale[5], KIND_RETRY);
    // No answer is ever larger than the request.
    assert!(a1.len() <= INIT_LEN && retry.len() <= INIT_LEN);
}

#[test]
fn tampered_packets_fail_and_the_session_keeps_working() {
    let (mut cli, mut srv) = session_pair();
    let plain = hello_bytes();
    let good = cli.seal(&plain).unwrap();
    for i in 0..good.len() {
        if i < 5 {
            continue; // magic and version: not ours at all
        }
        let mut bad = good.clone();
        bad[i] ^= 0x01;
        assert!(srv.open(&bad).is_err(), "flipped byte {i} must not open");
    }
    let mut short = good.clone();
    short.pop();
    assert_eq!(srv.open(&short), Err(SecureError::BadTag));
    assert_eq!(srv.open(&good).unwrap(), plain, "failures did not burn the counter");
}

#[test]
fn replays_are_dropped_and_reordering_inside_the_window_is_accepted() {
    let (mut cli, mut srv) = session_pair();
    let ping = |n: u32| Packet::new(n as u16, 0, 0, n, Payload::Ping(Ping { client_time_ms: n, nonce: n })).encode().unwrap();
    let sealed: Vec<Vec<u8>> = (0..2000).map(|n| cli.seal(&ping(n)).unwrap()).collect();
    for &i in &[5usize, 3, 9, 4, 0, 1, 2] {
        assert_eq!(srv.open(&sealed[i]).unwrap(), ping(i as u32));
    }
    assert_eq!(srv.open(&sealed[3]), Err(SecureError::Replayed));
    assert_eq!(srv.open(&sealed[1999]).unwrap(), ping(1999));
    // 1999 - REPLAY_WINDOW + 1 is the oldest still accepted.
    let edge = 1999 - REPLAY_WINDOW as usize + 1;
    assert_eq!(srv.open(&sealed[edge - 1]), Err(SecureError::Replayed), "too old");
    assert_eq!(srv.open(&sealed[edge]).unwrap(), ping(edge as u32));
    assert_eq!(srv.open(&sealed[edge]), Err(SecureError::Replayed));
}

#[test]
fn short_counter_rebuilds_exactly_within_half_the_32_bit_space() {
    const HALF: u64 = 1 << 31;
    let tops = [0u64, 1, 959, 960, HALF - 1, HALF, (1 << 32) - 961, (1 << 32) - 1, 1 << 32, (1 << 32) + 5, 7 << 32, (1 << 48) - 1];
    let offsets = [0i64, 1, -1, 2, -(REPLAY_WINDOW as i64), -(REPLAY_WINDOW as i64) - 1, 64_000, -(HALF as i64) + 1, HALF as i64];
    for next in tops {
        for d in offsets {
            let Some(n) = next.checked_add_signed(d) else { continue };
            assert_eq!(rebuild_counter(next, n as u32), n, "next={next} d={d}");
        }
        // One step past half the space is ambiguous by design: it rebuilds 2^32 away, never to itself.
        if let Some(n) = next.checked_sub(HALF)
            && n > 0
        {
            assert_eq!(rebuild_counter(next, n as u32), n + (1 << 32));
        }
    }
    assert_eq!(SEAL_OVERHEAD, 21, "kind 1 + counter 4 + tag 16");
}

#[test]
fn sealing_across_the_32_bit_wrap_reorders_and_rejects_replays() {
    let (mut cli, mut srv) = session_pair();
    let ping = |n: u32| Packet::new(n as u16, 0, 0, n, Payload::Ping(Ping { client_time_ms: n, nonce: n })).encode().unwrap();
    let start = (1u64 << 32) - 1000;
    cli.tx_next = start;
    let sealed: Vec<Vec<u8>> = (0..2000).map(|n| cli.seal(&ping(n)).unwrap()).collect();
    // Low 32 bits wrap between packet 999 and 1000; the wire counters are 0xFFFF_FC18.. and 0..
    assert_eq!(&sealed[999][PREFIX_LEN..DATA_HEADER_LEN], &u32::MAX.to_le_bytes());
    assert_eq!(&sealed[1000][PREFIX_LEN..DATA_HEADER_LEN], &0u32.to_le_bytes());
    // The receiver follows the sender's counter (packet 0 rebuilds from a fresh window: it is
    // within 2^31 of 0). Then newest first (past the wrap), then older ones from before it.
    for &i in &[0usize, 1100, 1000, 999, 1050, 500, 998, 1001] {
        assert_eq!(srv.open(&sealed[i]).unwrap(), ping(i as u32), "packet {i}");
    }
    assert_eq!(srv.window.next, start + 1101);
    for &i in &[999usize, 1000, 1100] {
        assert_eq!(srv.open(&sealed[i]), Err(SecureError::Replayed), "replay of {i}");
    }
    // Window edge, measured on the rebuilt 64-bit counters.
    let edge = 1100 - REPLAY_WINDOW as usize + 1;
    assert_eq!(srv.open(&sealed[edge - 1]), Err(SecureError::Replayed), "too old");
    assert_eq!(srv.open(&sealed[edge]).unwrap(), ping(edge as u32));
    assert_eq!(srv.open(&sealed[1999]).unwrap(), ping(1999));
}

#[test]
fn an_old_packet_never_opens_once_its_short_counter_comes_round_again() {
    let (mut cli, mut srv) = session_pair();
    let first = cli.seal(&hello_bytes()).unwrap();
    assert!(srv.open(&first).is_ok());
    // Pretend 2^31 .. 2^32 more packets went by: counter 0's low bits now rebuild to 2^32, whose
    // nonce differs from the one it was sealed with, so the tag fails and nothing is marked.
    for top in [1u64 << 31, (1 << 31) + 1, (1 << 32) - 5, 1 << 32, (1 << 32) + 500] {
        srv.window = ReplayWindow { next: top, bits: [0; WINDOW_WORDS] };
        assert_eq!(srv.open(&first), Err(SecureError::BadTag), "top={top}");
        assert_eq!(srv.window.next, top, "a failed open marks nothing");
    }
    // Less than half the space later it still rebuilds to 0, which is far too old.
    srv.window = ReplayWindow { next: (1 << 31) - 1, bits: [0; WINDOW_WORDS] };
    assert_eq!(srv.open(&first), Err(SecureError::Replayed));
}

#[test]
fn replay_window_matches_a_simple_model() {
    let mut w = ReplayWindow::default();
    let mut seen = std::collections::HashSet::new();
    let mut top: Option<u64> = None;
    let mut x = 0x9E37_79B9_7F4A_7C15u64;
    for _ in 0..200_000 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        let base = top.unwrap_or(0);
        let n = match x % 10 {
            0 => base + 1 + x % 3000, // jump ahead, sometimes past the whole window
            1..=6 => base.saturating_sub(x % 1100), // around the edge of the window
            _ => base + (x % 3),
        };
        let expected = !seen.contains(&n) && top.is_none_or(|t| n > t || t - n < REPLAY_WINDOW);
        assert_eq!(w.fresh(n), expected, "n={n} top={top:?}");
        if expected {
            w.mark(n);
            seen.insert(n);
            top = Some(top.map_or(n, |t| t.max(n)));
        }
    }
}

#[test]
fn a_server_without_the_pinned_key_cannot_finish_the_handshake() {
    let now = Instant::now();
    let real = ServerKey::generate().unwrap();
    let real_public = real.public();
    let mut fake = ServerEndpoint::new(ServerKey::generate().unwrap(), now).unwrap();
    let mut cli = ClientHandshake::new().unwrap();
    let ServerInbound::Reply { bytes: retry, .. } = fake.on_datagram(addr(1), &cli.init_packet(), now) else { panic!() };
    assert!(matches!(cli.on_datagram(&retry), ClientStep::Resend));
    let ServerInbound::Reply { bytes: mut accept, .. } = fake.on_datagram(addr(1), &cli.init_packet(), now) else { panic!() };
    // The impostor claims the real server's key: the confirm tag gives it away.
    accept[PREFIX_LEN + KEY_LEN..PREFIX_LEN + 2 * KEY_LEN].copy_from_slice(&real_public);
    assert!(matches!(cli.on_datagram(&accept), ClientStep::Nothing));
    assert_eq!(cli.forged_replies(), 1);
    // A low-order (all zero) server key is refused too.
    let mut zero = accept.clone();
    zero[PREFIX_LEN..PREFIX_LEN + 2 * KEY_LEN].fill(0);
    assert!(matches!(cli.on_datagram(&zero), ClientStep::Nothing));
    assert_eq!(cli.forged_replies(), 2);
}

#[test]
fn version_mismatch_is_a_clear_refusal_both_ways() {
    let now = Instant::now();
    let mut srv = ServerEndpoint::new(ServerKey::generate().unwrap(), now).unwrap();
    // An old (v4) client's Hello gets a v4 Refuse it can read.
    let mut old_hello = hello_bytes();
    old_hello[4] = 4;
    let ServerInbound::Reply { bytes, note: Some(note) } = srv.on_datagram(addr(1), &old_hello, now) else { panic!() };
    assert!(note.contains("protocol v4"), "{note}");
    assert_eq!(bytes[4], 4);
    let mut as_v5 = bytes.clone();
    as_v5[4] = PROTO_VERSION;
    let Payload::Refuse(r) = Packet::decode(&as_v5).unwrap().payload else { panic!() };
    assert_eq!(r.reason, RefuseReason::VersionMismatch);
    assert!(r.message.contains(crate::MP_VERSION) && r.message.len() <= crate::MAX_REASON_BYTES, "{}", r.message);
    assert!(matches!(srv.on_datagram(addr(1), &old_hello, now), ServerInbound::Drop(_)), "told once per cooldown");

    // A new client meeting an old server: the old server's v4 refusal becomes our message.
    let mut cli = ClientHandshake::new().unwrap();
    match cli.on_datagram(&bytes) {
        ClientStep::Refused(m) => assert!(m.contains("older Vice Link (protocol v4)") && m.contains(crate::MP_VERSION), "{m}"),
        other => panic!("{other:?}"),
    }
    let mut newer = bytes.clone();
    newer[4] = PROTO_VERSION + 1;
    assert!(matches!(cli.on_datagram(&newer), ClientStep::Refused(m) if m.contains("newer Vice Link")));
}

#[test]
fn plain_packets_other_than_browser_queries_never_reach_the_session_logic() {
    let now = Instant::now();
    let mut srv = ServerEndpoint::new(ServerKey::generate().unwrap(), now).unwrap();
    assert!(matches!(srv.on_datagram(addr(1), &hello_bytes(), now), ServerInbound::Drop(_)));
    let state = Packet::new(1, 0, 0, 0, Payload::PlayerState(PlayerStateMsg { player_id: 1, state: PlayerState::default() }))
        .encode()
        .unwrap();
    assert!(matches!(srv.on_datagram(addr(1), &state, now), ServerInbound::Drop(_)));
    let info = Packet::new(0, 0, 0, 0, Payload::InfoRequest(InfoRequest { nonce: 5, status: false })).encode().unwrap();
    assert_eq!(deliver(srv.on_datagram(addr(1), &info, now)), info);
    // A spoofed sealed packet from a connected player's address does not open.
    let (mut cli, _) = connect(&mut srv, addr(3), now);
    let (mut stranger, _) = session_pair();
    let forged = stranger.seal(&state).unwrap();
    assert!(matches!(srv.on_datagram(addr(3), &forged, now), ServerInbound::Drop(_)));
    assert_eq!(deliver(srv.on_datagram(addr(3), &cli.seal(&state).unwrap(), now)), state);
}

#[test]
fn a_replayed_init_never_replaces_a_live_session() {
    let now = Instant::now();
    let mut srv = ServerEndpoint::new(ServerKey::generate().unwrap(), now).unwrap();
    let (mut cli, _) = connect(&mut srv, addr(1), now);
    deliver(srv.on_datagram(addr(1), &cli.seal(&hello_bytes()).unwrap(), now));
    // Someone replays a fresh handshake from the same address: the old session keeps working.
    let (_other, _) = connect(&mut srv, addr(1), now);
    assert_eq!(srv.pending.len(), 1);
    deliver(srv.on_datagram(addr(1), &cli.seal(&hello_bytes()).unwrap(), now));
    // A real reconnect (the new session is used) replaces it.
    let (mut again, _) = connect(&mut srv, addr(1), now);
    deliver(srv.on_datagram(addr(1), &again.seal(&hello_bytes()).unwrap(), now));
    assert!(matches!(srv.on_datagram(addr(1), &cli.seal(&hello_bytes()).unwrap(), now), ServerInbound::Drop(_)));
    assert_eq!(srv.session_count(), 1);
}

#[test]
fn the_load_test_ip_is_limited_port_by_port_and_others_are_not_affected() {
    let now = Instant::now();
    let mut srv = ServerEndpoint::new(ServerKey::generate().unwrap(), now).unwrap();
    srv.set_load_test_ip(Some("203.0.113.50".parse().unwrap()));
    // 40 bots from the test PC: past the 32-per-address cap and the 8-handshake burst.
    for port in 3000..3040u16 {
        connect(&mut srv, format!("203.0.113.50:{port}").parse().unwrap(), now);
    }
    // Linux dual-stack sockets show the same IPv4 peer as ::ffff:203.0.113.50.
    for port in 3040..3080u16 {
        connect(&mut srv, format!("[::ffff:203.0.113.50]:{port}").parse().unwrap(), now);
    }
    // Another address still has its own limits.
    let mut refused = false;
    for port in 4000..4020u16 {
        let src: SocketAddr = format!("203.0.113.51:{port}").parse().unwrap();
        let mut cli = ClientHandshake::new().unwrap();
        let ServerInbound::Reply { bytes: retry, .. } = srv.on_datagram(src, &cli.init_packet(), now) else { panic!() };
        cli.on_datagram(&retry);
        let ServerInbound::Reply { bytes, .. } = srv.on_datagram(src, &cli.init_packet(), now) else { panic!() };
        refused |= matches!(cli.on_datagram(&bytes), ClientStep::Refused(_));
    }
    assert!(refused);
}

#[test]
fn per_address_handshake_rate_limit_refuses_clearly_and_sessions_expire() {
    let now = Instant::now();
    let mut srv = ServerEndpoint::new(ServerKey::generate().unwrap(), now).unwrap();
    let mut refused = None;
    for i in 0..20u16 {
        let src: SocketAddr = format!("203.0.113.9:{}", 1000 + i).parse().unwrap();
        let mut cli = ClientHandshake::new().unwrap();
        let ServerInbound::Reply { bytes: retry, .. } = srv.on_datagram(src, &cli.init_packet(), now) else { panic!() };
        cli.on_datagram(&retry);
        let ServerInbound::Reply { bytes, .. } = srv.on_datagram(src, &cli.init_packet(), now) else { panic!() };
        if let ClientStep::Refused(m) = cli.on_datagram(&bytes) {
            refused = Some((i, m));
            break;
        }
    }
    let (i, m) = refused.expect("rate limit hit");
    assert_eq!(i, HS_BURST as u16, "burst allowed, then refused");
    assert!(m.contains("busy"), "{m}");
    // Loopback peers (tunnel players through the WebSocket bridge) are limited one by one.
    for port in 2000..2020u16 {
        let src: SocketAddr = format!("127.0.2.1:{port}").parse().unwrap();
        connect(&mut srv, src, now);
    }
    srv.expire(now + PENDING_TTL + Duration::from_secs(1));
    assert!(srv.pending.is_empty());
    let (mut cli, _) = connect(&mut srv, addr(4), now + Duration::from_secs(100));
    deliver(srv.on_datagram(addr(4), &cli.seal(&hello_bytes()).unwrap(), now + Duration::from_secs(100)));
    srv.expire(now + Duration::from_secs(100) + SESSION_IDLE);
    assert_eq!(srv.session_count(), 0);
}

#[test]
fn relay_header_rewrite_is_authenticated_per_recipient() {
    // The server encodes a relayed state once and writes each recipient's (ack, ack_bits) into
    // bytes 8..14 before sealing that copy: each recipient reads its own values, and nobody on
    // the path can change them.
    let (mut alice_cli, mut alice_srv) = session_pair();
    let (mut bob_cli, mut bob_srv) = session_pair();
    let base = Packet {
        header: Header::new(PacketType::PlayerState, 77, 0, 0, 1234),
        payload: Payload::PlayerState(PlayerStateMsg { player_id: 3, state: PlayerState::default() }),
    }
    .encode()
    .unwrap();
    let mut out = Vec::new();
    for (srv, ack, bits) in [(&mut alice_srv, 11u16, 0xAAAA_AAAAu32), (&mut bob_srv, 22, 0x5555_5555)] {
        let mut b = base.clone();
        b[8..10].copy_from_slice(&ack.to_le_bytes());
        b[10..14].copy_from_slice(&bits.to_le_bytes());
        out.push(srv.seal(&b).unwrap());
    }
    let a = Packet::decode(&alice_cli.open(&out[0]).unwrap()).unwrap();
    let b = Packet::decode(&bob_cli.open(&out[1]).unwrap()).unwrap();
    assert_eq!((a.header.ack, a.header.ack_bits, a.header.seq), (11, 0xAAAA_AAAA, 77));
    assert_eq!((b.header.ack, b.header.ack_bits, b.header.seq), (22, 0x5555_5555, 77));
    assert!(bob_cli.open(&out[0]).is_err(), "Alice's copy does not open for Bob");
}

#[test]
fn seal_rejects_what_must_not_leave_and_keys_retire_at_the_limit() {
    let (mut cli, _) = session_pair();
    let mut big = hello_bytes();
    big.resize(MAX_PACKET_SIZE + 1, 0);
    assert_eq!(cli.seal(&big), Err(SecureError::TooLarge));
    let mut fits = hello_bytes();
    fits.resize(MAX_PACKET_SIZE, 0);
    assert_eq!(cli.seal(&fits).unwrap().len(), MAX_DATAGRAM_SIZE);
    let mut v4 = hello_bytes();
    v4[4] = 4;
    assert_eq!(cli.seal(&v4), Err(SecureError::NotOurs));
    cli.tx_next = MAX_MESSAGES_PER_KEY;
    assert_eq!(cli.seal(&hello_bytes()), Err(SecureError::KeysUsedUp));
}

#[test]
fn key_text_and_fingerprint_helpers() {
    let k = ServerKey::generate().unwrap();
    let again = ServerKey::from_secret(from_hex32(&k.secret_hex()).unwrap());
    assert_eq!(again.public(), k.public());
    assert!(!format!("{k:?}").contains(&k.secret_hex()), "Debug never shows the secret");
    let fp = fingerprint(&k.public());
    assert_eq!(fp.len(), 24);
    assert_eq!(fp.matches('-').count(), 4);
    assert!(from_hex32("zz").is_none());
}
