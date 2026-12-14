// SPDX-License-Identifier: GPL-3.0-or-later
//! Server Browser ping (0.20.0): one plain `InfoRequest` per listed server; the time to its
//! `InfoResponse` (same nonce) is the ping. Direct servers get it over UDP, tunnel servers through
//! their Cloudflare WebSocket (the server's WS bridge hands any frame to the server, and the server
//! answers `InfoRequest` before any secure session), so a tunnel ping is the real path a game takes.
//!
//! Bounded on purpose: [`WORKERS`] probes at a time, one try each with a timeout, never retried,
//! and a newer list cancels the probes not started yet.

use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use vicelink_mp_proto::{InfoRequest, MAX_DATAGRAM_SIZE, Packet, Payload};

use crate::session::{JoinTarget, parse_join_target};

/// Probes running at once.
pub const WORKERS: usize = 6;
/// Servers pinged per list (the rest show "n/a").
pub const MAX_TARGETS: usize = 60;
/// Wait for the `InfoResponse` after sending the request.
pub const REPLY_TIMEOUT: Duration = Duration::from_millis(1500);
/// Wait for a tunnel's WebSocket to open.
pub const WS_CONNECT_TIMEOUT_MS: u32 = 4000;

/// One server's ping: milliseconds (at least 1), or why there is none.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ping {
    Ms(u32),
    NotAvailable(String),
}

/// Pings `targets` (`(row, address)`) on up to [`WORKERS`] threads and sends `(round, row, ping)`
/// to `tx` as each one finishes. Returns at once. Setting `cancel` skips the probes not started.
pub fn spawn(round: u32, targets: Vec<(usize, String)>, tx: Sender<(u32, usize, Ping)>, cancel: Arc<AtomicBool>) {
    let queue = Arc::new(Mutex::new(targets));
    let mut started = 0;
    for _ in 0..WORKERS {
        let (queue, tx, cancel) = (queue.clone(), tx.clone(), cancel.clone());
        let worker = move || {
            while !cancel.load(Ordering::Relaxed) {
                let Some((row, addr)) = queue.lock().unwrap_or_else(|e| e.into_inner()).pop() else { break };
                if tx.send((round, row, probe(&addr))).is_err() {
                    break;
                }
            }
        };
        if std::thread::Builder::new().name("mp-browser-ping".into()).spawn(worker).is_ok() {
            started += 1;
        }
    }
    if started == 0 {
        // No thread: say so on every row instead of leaving them "measuring".
        for (row, _) in queue.lock().unwrap_or_else(|e| e.into_inner()).drain(..) {
            let _ = tx.send((round, row, Ping::NotAvailable("could not start the ping".into())));
        }
    }
}

/// Pings one listed address (blocking, at most [`WS_CONNECT_TIMEOUT_MS`] + [`REPLY_TIMEOUT`]).
pub fn probe(address: &str) -> Ping {
    match parse_join_target(address) {
        Ok(JoinTarget::Udp { host, port, .. }) => match host.parse::<IpAddr>() {
            Ok(ip) => probe_udp(SocketAddr::new(ip, port)),
            // shortcut: a name would need a DNS lookup we can't bound; listed addresses are IPs.
            Err(_) => Ping::NotAvailable("not an IP address".into()),
        },
        Ok(JoinTarget::Ws(ws)) => probe_ws(ws),
        Err(_) => Ping::NotAvailable("bad address".into()),
    }
}

fn nonce() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos()));
    h.finish()
}

fn request(nonce: u64) -> Vec<u8> {
    Packet::new(0, 0, 0, 0, Payload::InfoRequest(InfoRequest { nonce })).encode().unwrap_or_default()
}

fn is_reply(buf: &[u8], nonce: u64) -> bool {
    matches!(Packet::decode(buf), Ok(p) if matches!(p.payload, Payload::InfoResponse(ref r) if r.nonce == nonce))
}

fn ms(d: Duration) -> Ping {
    Ping::Ms(d.as_millis().clamp(1, 9_999) as u32)
}

fn probe_udp(addr: SocketAddr) -> Ping {
    let bind: SocketAddr = if addr.is_ipv4() { ([0, 0, 0, 0], 0).into() } else { ([0u16; 8], 0).into() };
    let Ok(sock) = UdpSocket::bind(bind) else { return Ping::NotAvailable("no network".into()) };
    if sock.connect(addr).is_err() {
        return Ping::NotAvailable("no route".into());
    }
    let n = nonce();
    let start = Instant::now();
    if sock.send(&request(n)).is_err() {
        return Ping::NotAvailable("could not send".into());
    }
    let mut buf = [0u8; MAX_DATAGRAM_SIZE];
    loop {
        let left = REPLY_TIMEOUT.saturating_sub(start.elapsed());
        if left.is_zero() || sock.set_read_timeout(Some(left)).is_err() {
            return Ping::NotAvailable("no answer".into());
        }
        match sock.recv(&mut buf) {
            Ok(len) if is_reply(&buf[..len], n) => return ms(start.elapsed()),
            Ok(_) => {}
            Err(_) => return Ping::NotAvailable("no answer".into()),
        }
    }
}

fn probe_ws(target: crate::net::ws_client::ParsedWsUrl) -> Ping {
    use crate::net::ws_client::{WsClient, WsEvent};
    let (client, rx) = match WsClient::connect(target, WS_CONNECT_TIMEOUT_MS, || {}) {
        Ok(c) => c,
        Err(e) => return Ping::NotAvailable(format!("tunnel: {e}")),
    };
    let wait = |until: Instant| rx.recv_timeout(until.saturating_duration_since(Instant::now()));
    let opened = Instant::now() + Duration::from_millis(u64::from(WS_CONNECT_TIMEOUT_MS));
    let result = loop {
        match wait(opened) {
            Ok(WsEvent::Connected) => break None,
            Ok(WsEvent::Closed(_)) | Err(_) => break Some(Ping::NotAvailable("tunnel did not open".into())),
            Ok(WsEvent::Datagram { .. }) => {}
        }
    };
    let result = result.unwrap_or_else(|| {
        let n = nonce();
        let start = Instant::now();
        if !client.try_send(None, &request(n)) {
            return Ping::NotAvailable("tunnel closed".into());
        }
        loop {
            match wait(start + REPLY_TIMEOUT) {
                Ok(WsEvent::Datagram { received_at, bytes }) if is_reply(&bytes, n) => {
                    return ms(received_at.saturating_duration_since(start));
                }
                Ok(WsEvent::Datagram { .. } | WsEvent::Connected) => {}
                Ok(WsEvent::Closed(_)) | Err(_) => return Ping::NotAvailable("no answer through the tunnel".into()),
            }
        }
    });
    client.shutdown(false);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bad_and_name_addresses_say_why_without_a_lookup() {
        assert_eq!(probe("not an address!"), Ping::NotAvailable("bad address".into()));
        assert_eq!(probe("example.invalid:27460"), Ping::NotAvailable("not an IP address".into()));
    }

    #[test]
    fn a_silent_udp_server_times_out_once_within_the_bound() {
        // A bound socket that never answers.
        let quiet = UdpSocket::bind("127.0.0.1:0").unwrap();
        let start = Instant::now();
        assert_eq!(probe(&quiet.local_addr().unwrap().to_string()), Ping::NotAvailable("no answer".into()));
        assert!(start.elapsed() < REPLY_TIMEOUT + Duration::from_millis(500), "{:?}", start.elapsed());
    }

    #[test]
    fn spawn_answers_every_row_and_cancel_stops_new_probes() {
        let (tx, rx) = std::sync::mpsc::channel();
        let rows: Vec<(usize, String)> = (0..10).map(|i| (i, "bad address!".to_owned())).collect();
        spawn(7, rows, tx, Arc::new(AtomicBool::new(false)));
        let mut got: Vec<usize> = rx.iter().map(|(round, row, p)| {
            assert_eq!((round, p), (7, Ping::NotAvailable("bad address".into())));
            row
        }).collect();
        got.sort_unstable();
        assert_eq!(got, (0..10).collect::<Vec<_>>());

        let (tx, rx) = std::sync::mpsc::channel();
        spawn(8, vec![(0, "x!".into())], tx, Arc::new(AtomicBool::new(true)));
        assert!(rx.iter().next().is_none(), "a cancelled round probes nothing");
    }
}
