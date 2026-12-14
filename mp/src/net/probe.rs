// SPDX-License-Identifier: GPL-3.0-or-later
//! Server Browser ping (0.20.0): one plain `InfoRequest` per listed server; the time to its
//! `InfoResponse` (same nonce) is the ping. Direct servers get it over UDP, tunnel servers through
//! their Cloudflare WebSocket (the server's WS bridge hands any frame to the server, and the server
//! answers `InfoRequest` before any secure session), so a tunnel ping is the real path a game takes.
//!
//! Bounded on purpose: [`WORKERS`] probes at a time, one try each with a timeout, never retried,
//! and a newer list cancels the probes not started yet.
//!
//! Each probe sends two requests at once: the 0.20.0 status query (names, rules, uptime) and the
//! plain one every server answers. The first answer is the ping; after a plain answer the status
//! answer gets [`STATUS_GRACE`] more (a server before 0.20.0 never sends one). [`lan_scan`] sends
//! the same pair once as a broadcast on each local network.

use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use vicelink_mp_proto::{DecodeError, InfoRequest, InfoResponse, MAX_DATAGRAM_SIZE, Packet, Payload};

use crate::session::{JoinTarget, parse_join_target};

/// Probes running at once.
pub const WORKERS: usize = 6;
/// Servers pinged per list (the rest show "n/a").
pub const MAX_TARGETS: usize = 60;
/// Wait for the `InfoResponse` after sending the request.
pub const REPLY_TIMEOUT: Duration = Duration::from_millis(1500);
/// Wait for a tunnel's WebSocket to open.
pub const WS_CONNECT_TIMEOUT_MS: u32 = 4000;
/// After a plain answer, how long the status answer may still take.
pub const STATUS_GRACE: Duration = Duration::from_millis(300);
/// [`lan_scan`] listens this long for answers.
pub const LAN_WAIT: Duration = Duration::from_millis(900);
/// Most servers [`lan_scan`] keeps.
pub const LAN_MAX: usize = 32;

/// One server's ping: milliseconds (at least 1), or why there is none.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ping {
    Ms(u32),
    NotAvailable(String),
}

/// What one probe learned: the ping, and the answer (with `status` from a 0.20.0 server).
pub type Answer = (Ping, Option<InfoResponse>);

/// Pings `targets` (`(row, address)`) on up to [`WORKERS`] threads and sends `(round, row, answer)`
/// to `tx` as each one finishes. Returns at once. Setting `cancel` skips the probes not started.
pub fn spawn(round: u32, targets: Vec<(usize, String)>, tx: Sender<(u32, usize, Answer)>, cancel: Arc<AtomicBool>) {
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
            let _ = tx.send((round, row, (Ping::NotAvailable("could not start the ping".into()), None)));
        }
    }
}

/// Pings one listed address (blocking, at most [`WS_CONNECT_TIMEOUT_MS`] + [`REPLY_TIMEOUT`]).
pub fn probe(address: &str) -> Answer {
    match parse_join_target(address) {
        Ok(JoinTarget::Udp { host, port, .. }) => match host.parse::<IpAddr>() {
            Ok(ip) => probe_udp(SocketAddr::new(ip, port)),
            // shortcut: a name would need a DNS lookup we can't bound; listed addresses are IPs.
            Err(_) => (Ping::NotAvailable("not an IP address".into()), None),
        },
        Ok(JoinTarget::Ws(ws)) => probe_ws(ws),
        Err(_) => (Ping::NotAvailable("bad address".into()), None),
    }
}

fn nonce() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos()));
    h.finish()
}

fn request(nonce: u64, status: bool) -> Vec<u8> {
    Packet::new(0, 0, 0, 0, Payload::InfoRequest(InfoRequest { nonce, status })).encode().unwrap_or_default()
}

/// The answer in `buf` when it carries `nonce`.
fn reply(buf: &[u8], nonce: u64) -> Option<InfoResponse> {
    match Packet::decode(buf) {
        Ok(Packet { payload: Payload::InfoResponse(r), .. }) if r.nonce == nonce => Some(r),
        _ => None,
    }
}

fn ms(d: Duration) -> Ping {
    Ping::Ms(d.as_millis().clamp(1, 9_999) as u32)
}

/// Answers for one probe, in arrival order: the first is the ping, a status answer ends it.
struct Collect {
    start: Instant,
    nonces: (u64, u64),
    ping: Option<Ping>,
    info: Option<InfoResponse>,
    deadline: Instant,
}

impl Collect {
    fn new(start: Instant) -> Self {
        let n = nonce();
        Self { start, nonces: (n, n.wrapping_add(1)), ping: None, info: None, deadline: start + REPLY_TIMEOUT }
    }

    /// `(status query, plain query)`.
    fn requests(&self) -> (Vec<u8>, Vec<u8>) {
        (request(self.nonces.0, true), request(self.nonces.1, false))
    }

    /// One datagram that came back at `at`; `true` once nothing more is worth waiting for.
    fn take(&mut self, buf: &[u8], at: Instant) -> bool {
        let (r, status) = match (reply(buf, self.nonces.0), reply(buf, self.nonces.1)) {
            (Some(r), _) => (r, true),
            (_, Some(r)) => (r, false),
            _ => {
                // An older protocol's answer (0.19 servers speak v4): unreadable, but it is the
                // server answering, so it still gives the ping. Nothing more will come.
                if matches!(Packet::decode(buf), Err(DecodeError::VersionMismatch { .. })) {
                    self.ping.get_or_insert_with(|| ms(at.saturating_duration_since(self.start)));
                    return true;
                }
                return false;
            }
        };
        self.ping.get_or_insert_with(|| ms(at.saturating_duration_since(self.start)));
        if status {
            self.info = Some(r);
            return true;
        }
        self.info.get_or_insert(r);
        self.deadline = self.deadline.min(at + STATUS_GRACE);
        false
    }

    fn finish(self, why: &str) -> Answer {
        match self.ping {
            Some(p) => (p, self.info),
            None => (Ping::NotAvailable(why.into()), None),
        }
    }
}

fn probe_udp(addr: SocketAddr) -> Answer {
    let na = |why: &str| (Ping::NotAvailable(why.into()), None);
    let bind: SocketAddr = if addr.is_ipv4() { ([0, 0, 0, 0], 0).into() } else { ([0u16; 8], 0).into() };
    let Ok(sock) = UdpSocket::bind(bind) else { return na("no network") };
    if sock.connect(addr).is_err() {
        return na("no route");
    }
    let mut c = Collect::new(Instant::now());
    let (status, plain) = c.requests();
    if sock.send(&status).is_err() | sock.send(&plain).is_err() {
        return na("could not send");
    }
    let mut buf = [0u8; MAX_DATAGRAM_SIZE];
    loop {
        let left = c.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() || sock.set_read_timeout(Some(left)).is_err() {
            return c.finish("no answer");
        }
        match sock.recv(&mut buf) {
            Ok(len) => {
                if c.take(&buf[..len], Instant::now()) {
                    return c.finish("no answer");
                }
            }
            Err(_) => return c.finish("no answer"),
        }
    }
}

fn probe_ws(target: crate::net::ws_client::ParsedWsUrl) -> Answer {
    use crate::net::ws_client::{WsClient, WsEvent};
    let na = |why: String| (Ping::NotAvailable(why), None);
    let (client, rx) = match WsClient::connect(target, WS_CONNECT_TIMEOUT_MS, || {}) {
        Ok(c) => c,
        Err(e) => return na(format!("tunnel: {e}")),
    };
    let wait = |until: Instant| rx.recv_timeout(until.saturating_duration_since(Instant::now()));
    let opened = Instant::now() + Duration::from_millis(u64::from(WS_CONNECT_TIMEOUT_MS));
    let result = loop {
        match wait(opened) {
            Ok(WsEvent::Connected) => break None,
            Ok(WsEvent::Closed(_)) | Err(_) => break Some(na("tunnel did not open".into())),
            Ok(WsEvent::Datagram { .. }) => {}
        }
    };
    let result = result.unwrap_or_else(|| {
        let mut c = Collect::new(Instant::now());
        let (status, plain) = c.requests();
        if !client.try_send(None, &status) | !client.try_send(None, &plain) {
            return na("tunnel closed".into());
        }
        loop {
            match wait(c.deadline) {
                Ok(WsEvent::Datagram { received_at, bytes }) => {
                    if c.take(&bytes, received_at) {
                        return c.finish("no answer through the tunnel");
                    }
                }
                Ok(WsEvent::Connected) => {}
                Ok(WsEvent::Closed(_)) | Err(_) => return c.finish("no answer through the tunnel"),
            }
        }
    });
    client.shutdown(false);
    result
}

/// One status query (and a plain one) broadcast to `ports` on every local IPv4 network, then
/// [`LAN_WAIT`] of listening: `(address, ping, answer)` for each server that answered, at most
/// [`LAN_MAX`]. One socket, one round, never retried; `Err` says why nothing was sent.
pub fn lan_scan(ports: &[u16]) -> Result<Vec<(SocketAddr, Ping, InfoResponse)>, String> {
    let sock = UdpSocket::bind(("0.0.0.0", 0)).map_err(|_| "no network".to_owned())?;
    sock.set_broadcast(true).map_err(|_| "broadcast not allowed".to_owned())?;
    let start = Instant::now();
    let c = Collect::new(start);
    let (status, plain) = c.requests();
    let mut sent = 0;
    for ip in broadcast_addresses() {
        for &port in ports {
            let to = SocketAddr::from((ip, port));
            sent += usize::from(sock.send_to(&status, to).is_ok()) + usize::from(sock.send_to(&plain, to).is_ok());
        }
    }
    if sent == 0 {
        return Err("could not send on the local network".into());
    }
    let deadline = start + LAN_WAIT;
    let mut found: Vec<(SocketAddr, Ping, InfoResponse)> = Vec::new();
    let mut buf = [0u8; MAX_DATAGRAM_SIZE];
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() || sock.set_read_timeout(Some(left)).is_err() {
            break;
        }
        let Ok((len, from)) = sock.recv_from(&mut buf) else { break };
        let (r, status) = match (reply(&buf[..len], c.nonces.0), reply(&buf[..len], c.nonces.1)) {
            (Some(r), _) => (r, true),
            (_, Some(r)) => (r, false),
            _ => continue,
        };
        // One server reached on two of its addresses (home network and a VPN adapter): the
        // first answer stands. shortcut: two different LAN servers with the same name, owner and
        // port would show once; upgrade with a server id in the answer if that ever matters.
        if found.iter().any(|(a, _, f)| *a != from && a.port() == from.port() && same_server(f, &r)) {
            continue;
        }
        match found.iter().position(|(a, _, _)| *a == from) {
            // The status answer replaces the plain one; the ping stays the first answer's.
            Some(i) if status => found[i].2 = r,
            Some(_) => {}
            None if found.len() < LAN_MAX => found.push((from, ms(start.elapsed()), r)),
            None => {}
        }
    }
    Ok(found)
}

/// The directed broadcast address of each IPv4 network this PC is on (VPN adapters too), and
/// 255.255.255.255; loopback left out. At most 16.
fn same_server(a: &InfoResponse, b: &InfoResponse) -> bool {
    a.server_name == b.server_name && a.host_name == b.host_name && a.mp_version == b.mp_version && a.max_players == b.max_players
}

/// `true` when `ip` is one of this PC's own addresses (or loopback).
pub fn is_this_pc(ip: IpAddr) -> bool {
    ip.is_loopback() || matches!(ip, IpAddr::V4(v4) if local_networks().iter().any(|(a, _)| *a == v4))
}

fn broadcast_addresses() -> Vec<std::net::Ipv4Addr> {
    use std::net::Ipv4Addr;
    let mut out: Vec<Ipv4Addr> = local_networks()
        .into_iter()
        .filter(|(ip, _)| !ip.is_loopback() && !ip.is_unspecified())
        .map(|(ip, mask)| Ipv4Addr::from(u32::from(ip) | !u32::from(mask)))
        .collect();
    out.push(Ipv4Addr::BROADCAST);
    out.sort_unstable();
    out.dedup();
    out.truncate(16);
    out
}

/// `(address, mask)` of each IPv4 address on this PC (`GetIpAddrTable`).
#[cfg(windows)]
fn local_networks() -> Vec<(std::net::Ipv4Addr, std::net::Ipv4Addr)> {
    use windows_sys::Win32::NetworkManagement::IpHelper::{GetIpAddrTable, MIB_IPADDRROW_XP, MIB_IPADDRTABLE};
    // Room for 64 rows; a bigger table is not read (fail safe: only 255.255.255.255 is used).
    const ROWS: usize = 64;
    let mut buf = vec![0u32; (4 + ROWS * size_of::<MIB_IPADDRROW_XP>()) / 4 + 1];
    let mut size = (buf.len() * 4) as u32;
    // SAFETY: `buf` is `size` bytes, u32-aligned like `MIB_IPADDRTABLE`; the call writes at most `size` bytes.
    if unsafe { GetIpAddrTable(buf.as_mut_ptr().cast::<MIB_IPADDRTABLE>(), &mut size, 0) } != 0 {
        return Vec::new();
    }
    let n = (buf[0] as usize).min(ROWS);
    // SAFETY: the call succeeded, so `buf` holds `dwNumEntries` rows after the count, and n <= ROWS fit.
    let rows = unsafe { std::slice::from_raw_parts(buf.as_ptr().add(1).cast::<MIB_IPADDRROW_XP>(), n) };
    // The table holds addresses in network byte order.
    rows.iter().map(|r| (std::net::Ipv4Addr::from(u32::from_be(r.dwAddr)), std::net::Ipv4Addr::from(u32::from_be(r.dwMask)))).collect()
}

#[cfg(not(windows))]
fn local_networks() -> Vec<(std::net::Ipv4Addr, std::net::Ipv4Addr)> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bad_and_name_addresses_say_why_without_a_lookup() {
        assert_eq!(probe("not an address!"), (Ping::NotAvailable("bad address".into()), None));
        assert_eq!(probe("example.invalid:27460"), (Ping::NotAvailable("not an IP address".into()), None));
    }

    #[test]
    fn a_silent_udp_server_times_out_once_within_the_bound() {
        // A bound socket that never answers.
        let quiet = UdpSocket::bind("127.0.0.1:0").unwrap();
        let start = Instant::now();
        assert_eq!(probe(&quiet.local_addr().unwrap().to_string()), (Ping::NotAvailable("no answer".into()), None));
        assert!(start.elapsed() < REPLY_TIMEOUT + Duration::from_millis(500), "{:?}", start.elapsed());
    }

    #[test]
    fn spawn_answers_every_row_and_cancel_stops_new_probes() {
        let (tx, rx) = std::sync::mpsc::channel();
        let rows: Vec<(usize, String)> = (0..10).map(|i| (i, "bad address!".to_owned())).collect();
        spawn(7, rows, tx, Arc::new(AtomicBool::new(false)));
        let mut got: Vec<usize> = rx.iter().map(|(round, row, p)| {
            assert_eq!((round, p), (7, (Ping::NotAvailable("bad address".into()), None)));
            row
        }).collect();
        got.sort_unstable();
        assert_eq!(got, (0..10).collect::<Vec<_>>());

        let (tx, rx) = std::sync::mpsc::channel();
        spawn(8, vec![(0, "x!".into())], tx, Arc::new(AtomicBool::new(true)));
        assert!(rx.iter().next().is_none(), "a cancelled round probes nothing");
    }

    /// A server on loopback answering `n` queries: plain ones always, status ones only when `new`
    /// (an older server drops them as malformed).
    #[test]
    fn an_older_protocol_server_still_gives_the_ping() {
        let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        let addr = sock.local_addr().unwrap();
        std::thread::spawn(move || {
            sock.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            let mut buf = [0u8; MAX_DATAGRAM_SIZE];
            let Ok((_, from)) = sock.recv_from(&mut buf) else { return };
            let r = InfoResponse { nonce: 1, server_name: "Old".into(), ..Default::default() };
            let mut bytes = Packet::new(0, 0, 0, 0, Payload::InfoResponse(r)).encode().unwrap();
            bytes[4] = vicelink_mp_proto::PROTO_VERSION - 1; // a 0.19 (v4) answer
            let _ = sock.send_to(&bytes, from);
        });
        let (ping, info) = probe(&addr.to_string());
        assert!(matches!(ping, Ping::Ms(_)), "{ping:?}");
        assert!(info.is_none());
    }

    fn fake_server(new: bool, n: usize) -> SocketAddr {
        use vicelink_mp_proto::{ServerStatus, encode_info_within, STATUS_REQUEST_BYTES};
        let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        let addr = sock.local_addr().unwrap();
        std::thread::spawn(move || {
            sock.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            let mut buf = [0u8; MAX_DATAGRAM_SIZE];
            for _ in 0..n {
                let Ok((len, from)) = sock.recv_from(&mut buf) else { return };
                let Ok(Packet { payload: Payload::InfoRequest(q), .. }) = Packet::decode(&buf[..len]) else { continue };
                if q.status && !new {
                    continue;
                }
                let status = q.status.then(|| ServerStatus { pvp: true, uptime_s: 60, player_names: vec!["Ana".into()], ..Default::default() });
                let r = InfoResponse { nonce: q.nonce, server_name: "Lab".into(), host_name: String::new(), players: 1, max_players: 8, mp_version: "0.20.0".into(), public: true, uses_tunnel: false, status };
                let bytes = encode_info_within(0, r, if q.status { STATUS_REQUEST_BYTES } else { 1179 }).unwrap();
                assert!(!q.status || bytes.len() <= len, "no amplification");
                let _ = sock.send_to(&bytes, from);
            }
        });
        addr
    }

    #[test]
    fn a_new_server_gives_its_status_an_old_one_its_plain_answer_within_the_grace() {
        let (ping, info) = probe(&fake_server(true, 2).to_string());
        assert!(matches!(ping, Ping::Ms(_)), "{ping:?}");
        let st = info.unwrap().status.expect("status from a 0.20.0 server");
        assert_eq!((st.pvp, st.uptime_s, st.player_names), (true, 60, vec!["Ana".to_owned()]));

        let start = Instant::now();
        let (ping, info) = probe(&fake_server(false, 2).to_string());
        assert!(matches!(ping, Ping::Ms(_)), "an old server is still pinged: {ping:?}");
        let info = info.unwrap();
        assert_eq!((info.server_name.as_str(), info.status), ("Lab", None));
        assert!(start.elapsed() < STATUS_GRACE + Duration::from_millis(400), "waits only the grace for a status: {:?}", start.elapsed());
    }

    #[test]
    fn broadcast_targets_are_bounded_and_skip_loopback() {
        let b = broadcast_addresses();
        assert!(b.contains(&std::net::Ipv4Addr::BROADCAST) && b.len() <= 16);
        assert!(b.iter().all(|ip| !ip.is_loopback()));
    }

    #[test]
    fn lan_scan_ends_within_its_wait() {
        let start = Instant::now();
        // A port nobody uses: whatever the network, the scan stops on time.
        let r = lan_scan(&[9]);
        assert!(start.elapsed() < LAN_WAIT + Duration::from_millis(500), "{:?}", start.elapsed());
        if let Ok(found) = r {
            assert!(found.len() <= LAN_MAX);
        }
    }
}

#[cfg(test)]
mod live_probe {
    /// Manual: `VL_PROBE=<address> cargo test -p vicelink-mp --lib live_probe -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn probe_a_live_server() {
        let a = std::env::var("VL_PROBE").expect("VL_PROBE");
        let (ping, info) = super::probe(&a);
        println!("ping={ping:?} info={}", info.is_some());
    }
}
