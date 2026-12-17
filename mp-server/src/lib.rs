// SPDX-License-Identifier: GPL-3.0-or-later
//! GotTwoApples MP v3 session server library (`vicelink_mp_server`).
//!
//! Usable both **in-process** (started on its own background threads by the MP DLL via [`start`])
//! and as a **standalone executable** (`vicelink-mp-server`).
//!
//! # Architecture
//! - [`Server`] (`server.rs`) is the pure protocol v3 state machine with immediate relay of
//!   `PlayerState` and `VehicleState`, per-client `ReliableChannel`, RTT/roster broadcasts,
//!   unconnected `INFO` queries, and the [`EntityRegistry`] seam.
//! - Every datagram passes the secure layer ([`vicelink_mp_proto::secure::ServerEndpoint`],
//!   protocol v5) on its way in and out of the session loop: the [`Server`] only ever sees plain
//!   packets from players who did the handshake, and everything it sends them is sealed.
//! - [`start`] spawns the dedicated UDP reader threads, optional loopback RFC 6455 WebSocket
//!   bridge ([`ws::WsHub`]), optional `cloudflared` tunnel supervisor ([`tunnel::TunnelRunner`]),
//!   optional UPnP port mapper ([`upnp::PortMapper`]), and the non-blocking session loop,
//!   returning a [`ServerHandle`].

pub mod config;
pub mod fsutil;
pub mod heartbeat;
pub mod logging;
pub mod perf;
pub mod registry;
pub mod release;
pub mod resources;
pub mod scripts;
pub mod report;
pub mod run_log;
pub mod safety;
pub mod server;
pub mod server_key;
pub mod session_events;
pub mod tunnel;
pub mod upnp;
pub mod ws;

use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use vicelink_mp_proto::MAX_DATAGRAM_SIZE;
use vicelink_mp_proto::outbox::stream_key;
use vicelink_mp_proto::secure::{ServerEndpoint, ServerInbound, ServerKey, fingerprint};

pub use config::{
    Config, HostKey, TeleportMode, DEFAULT_MAX_PLAYERS, DEFAULT_PORT, DEFAULT_TIMEOUT_SECS, DistanceCuller, PoseRelayTier,
    PoseRelayTiers, RelayFilter, RelayFilterSlot,
};
pub mod winhttp;
pub use logging::{LogCallback, LogLevel, Logger};
pub use perf::PerfReport;
pub use registry::{EntityRegistry, LeaveTransferOutcome, TrackedEntity};
pub use server::{Client, Datagram, EXIT_RESTART, ExitKind, Server, ServerInfo, StopKind};
pub use session_events::{
    MAX_LINE_KEYS, MAX_SPAWN_POINTS, MORE_KEYS_PER_LINE, hex_list, parse_hex_list, RosterAssembler, RosterEntry, SessionEvent, decode_session_event, encode_emote, encode_info,
    encode_nearby, encode_player_joined, encode_player_left, encode_roster_events, encode_duel_draw, encode_duel_end, encode_duel_invite, encode_duel_score, encode_duel_start, encode_spawn_points, encode_teleport, encode_teleport_ask, encode_update_notice, encode_whisper,
    parse_spawn_points, encode_role, perm, role, coop_role, race_kind, race_status, RaceTrackRow,
};
pub use tunnel::{TunnelOptions, TunnelState, TunnelStatus};
pub use upnp::{UpnpState, UpnpStatus};

/// Maintenance tick cadence for reliable resends, timeouts, pings, and 1 Hz roster broadcasts.
/// Incoming `PlayerState` and `VehicleState` packets are NEVER held for this interval.
const MAINTENANCE_TICK: Duration = Duration::from_millis(20);
/// Minimum datagram size accepted on the wire (enough for `peek_version` on legacy/invalid packets).
const MIN_WIRE_BYTES: usize = 5;
/// UDP socket read timeout so reader threads notice shutdown promptly.
const UDP_READ_TIMEOUT: Duration = Duration::from_millis(50);
/// Most UDP sender threads ([`UdpSenders`]).
const MAX_SENDER_THREADS: usize = 4;
/// Batches waiting per sender thread (~0.2 s of a 200-player server) before packets are dropped.
const SENDER_QUEUE_BATCHES: usize = 256;

/// Internal control messages sent from [`ServerHandle`] to the server thread.
enum Control {
    KickId { player_id: u16, reason: Option<String> },
    KickName { name: String, reason: Option<String> },
    /// A console line run as admin; the replies go back on `reply`.
    Console { line: String, reply: Sender<Vec<String>> },
    /// Load numbers since the last request (see [`perf`]).
    Perf { reply: Sender<PerfReport> },
    Stop,
}

struct Sockets {
    v4: Option<UdpSocket>,
    v6: Option<UdpSocket>,
}

impl Sockets {
    fn bind(port: u16) -> io::Result<(Self, u16)> {
        // Bind IPv6 first: on Linux dual-stack sockets also serve IPv4, so a follow-up IPv4 bind
        // on the same port may return EADDRINUSE, which is expected and safe.
        let v6 = UdpSocket::bind((Ipv6Addr::UNSPECIFIED, port)).ok();
        let p = v6
            .as_ref()
            .and_then(|s| s.local_addr().ok())
            .map_or(port, |a| a.port());
        let v4 = match UdpSocket::bind((Ipv4Addr::UNSPECIFIED, p)) {
            Ok(s) => Some(s),
            Err(e) if v6.is_none() => return Err(e),
            Err(_) => None,
        };
        let p = v4
            .as_ref()
            .or(v6.as_ref())
            .and_then(|s| s.local_addr().ok())
            .map_or(p, |a| a.port());
        Ok((Self { v4, v6 }, p))
    }

    fn send(&self, addr: SocketAddr, bytes: &[u8]) {
        let sock = match addr {
            SocketAddr::V4(_) => self.v4.as_ref().or(self.v6.as_ref()),
            SocketAddr::V6(_) => self.v6.as_ref(),
        };
        if let Some(s) = sock {
            let _ = s.send_to(bytes, addr);
        }
    }
}

/// UDP sends run off the server thread: the load test showed nearly all of that thread's time
/// went into `send_to` (game logic was ~5 %). Each address always uses the same sender thread,
/// so a player's packets keep their order. A full queue drops packets, as a full network
/// link would, instead of letting delays and memory grow without end.
struct UdpSenders {
    txs: Vec<mpsc::SyncSender<Vec<Datagram>>>,
    threads: Vec<JoinHandle<()>>,
    dropped: Arc<AtomicU64>,
}

impl UdpSenders {
    fn start(socks: &Arc<Sockets>) -> io::Result<Self> {
        let n = std::thread::available_parallelism().map_or(1, usize::from).saturating_sub(1).clamp(1, MAX_SENDER_THREADS);
        let mut senders = Self { txs: Vec::new(), threads: Vec::new(), dropped: Arc::new(AtomicU64::new(0)) };
        for _ in 0..n {
            let (tx, rx) = mpsc::sync_channel::<Vec<Datagram>>(SENDER_QUEUE_BATCHES);
            let socks = Arc::clone(socks);
            senders.threads.push(std::thread::Builder::new().name("g2a-mp-udp-tx".into()).spawn(move || {
                for batch in rx {
                    for (addr, bytes) in &batch {
                        socks.send(*addr, bytes);
                    }
                }
            })?);
            senders.txs.push(tx);
        }
        Ok(senders)
    }

    fn shard(addr: &SocketAddr, n: usize) -> usize {
        let ip = match addr.ip() {
            IpAddr::V4(a) => u64::from(u32::from(a)),
            IpAddr::V6(a) => a.octets().iter().fold(0u64, |h, b| h.rotate_left(8) ^ u64::from(*b)),
        };
        ((ip ^ (u64::from(addr.port()) << 32)).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 40) as usize % n
    }

    fn send(&self, out: Vec<Datagram>) {
        let n = self.txs.len();
        if out.is_empty() || n == 0 {
            return;
        }
        let mut shards: Vec<Vec<Datagram>> = (0..n).map(|_| Vec::new()).collect();
        if n == 1 {
            shards[0] = out;
        } else {
            for d in out {
                shards[Self::shard(&d.0, n)].push(d);
            }
        }
        for (tx, batch) in self.txs.iter().zip(shards) {
            if batch.is_empty() {
                continue;
            }
            if let Err(mpsc::TrySendError::Full(b) | mpsc::TrySendError::Disconnected(b)) = tx.try_send(batch) {
                self.dropped.fetch_add(b.len() as u64, Ordering::Relaxed);
            }
        }
    }

    /// Sends what is queued, then ends the threads.
    fn finish(self) {
        drop(self.txs);
        for t in self.threads {
            let _ = t.join();
        }
    }
}

/// Handle to a running GotTwoApples MP v3 server hosted on its own background threads.
///
/// Safe to hold in the MP DLL across frames (`tunnel_status()`, `info()`, `roster()` are cheap
/// snapshot reads). Calling [`ServerHandle::stop`] (or dropping the handle) cleanly disconnects
/// players, kills `cloudflared`, closes the WebSocket bridge and UDP sockets, and removes any
/// UPnP port mapping.
pub struct ServerHandle {
    port: u16,
    ws_port: Option<u16>,
    v4: bool,
    v6: bool,
    /// Public half of the server's long-term key (published in the server list).
    public_key: [u8; 32],
    ctrl_tx: Sender<Control>,
    stop: Arc<AtomicBool>,
    tunnel: TunnelState,
    upnp: UpnpState,
    info_snapshot: Arc<Mutex<ServerInfo>>,
    roster_snapshot: Arc<Mutex<Vec<RosterEntry>>>,
    /// Set when a countdown ran out: 1 = restart, 2 = shutdown ([`ExitKind`]).
    exit_requested: Arc<AtomicU8>,
    thread: Option<JoinHandle<io::Result<()>>>,
}

/// Starts a GotTwoApples MP v3 server on its own background threads and returns a [`ServerHandle`].
///
/// UDP socket binding happens synchronously before returning so port-in-use errors are surfaced
/// immediately to the caller.
pub fn start(mut cfg: Config) -> io::Result<ServerHandle> {
    cfg.check_start().map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    cfg.cap_coop_players();
    let key = load_server_key(&cfg)?;
    let public_key = key.public();
    let (socks, port) = Sockets::bind(cfg.port)?;
    let (v4, v6) = (socks.v4.is_some(), socks.v6.is_some());
    let (ctrl_tx, ctrl_rx) = mpsc::channel::<Control>();
    let (ws_tx, ws_rx) = mpsc::channel::<Option<u16>>();
    let stop = Arc::new(AtomicBool::new(false));

    let tunnel = TunnelState::new(if cfg.tunnel {
        TunnelStatus::Starting
    } else {
        TunnelStatus::Off
    });
    let upnp = UpnpState::new(if !cfg.tunnel && cfg.upnp && v4 {
        UpnpStatus::Mapping
    } else {
        UpnpStatus::Off
    });

    let initial_info = ServerInfo {
        name: cfg.name.clone(),
        host_name: cfg.host_name.clone().unwrap_or_default(),
        players: 0,
        max_players: cfg.max_players,
        mp_version: vicelink_mp_proto::MP_VERSION.to_owned(),
        proto_version: vicelink_mp_proto::PROTO_VERSION,
        public: cfg.public,
        uses_tunnel: cfg.tunnel,
        coop: cfg.coop,
        password: cfg.needs_password(),
        port,
        ws_port: None,
        tunnel_url: None,
    };
    let info_snapshot = Arc::new(Mutex::new(initial_info));
    let roster_snapshot = Arc::new(Mutex::new(Vec::new()));
    let exit_requested = Arc::new(AtomicU8::new(0));

    let thread = {
        let stop = stop.clone();
        let tunnel = tunnel.clone();
        let upnp = upnp.clone();
        let info_snapshot = info_snapshot.clone();
        let roster_snapshot = roster_snapshot.clone();
        let exit_requested = exit_requested.clone();
        std::thread::Builder::new()
            .name("g2a-mp-server".into())
            .spawn(move || {
                serve(
                    cfg,
                    socks,
                    port,
                    ctrl_rx,
                    stop,
                    tunnel,
                    upnp,
                    info_snapshot,
                    roster_snapshot,
                    exit_requested,
                    Some(ws_tx),
                    key,
                )
            })?
    };

    let ws_port = ws_rx.recv_timeout(Duration::from_secs(2)).ok().flatten();
    if let Ok(mut info) = info_snapshot.lock() {
        info.ws_port = ws_port;
    }

    Ok(ServerHandle {
        port,
        ws_port,
        v4,
        v6,
        public_key,
        ctrl_tx,
        stop,
        tunnel,
        upnp,
        info_snapshot,
        roster_snapshot,
        exit_requested,
        thread: Some(thread),
    })
}

impl ServerHandle {
    /// Bound UDP port (the configured port, or the OS-assigned port when `cfg.port == 0`).
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Bound loopback WebSocket bridge port (`127.0.0.1:<port>`) when tunnel or WS bridge mode is active.
    pub fn ws_port(&self) -> Option<u16> {
        self.ws_port
    }

    /// Whether IPv4 and IPv6 UDP sockets are bound.
    pub fn listening(&self) -> (bool, bool) {
        (self.v4, self.v6)
    }

    /// Public half of the server's long-term encryption key (`server_key` in the server list).
    pub fn public_key(&self) -> [u8; 32] {
        self.public_key
    }

    /// Current Cloudflare Tunnel status. Safe to poll every frame from the game DLL.
    pub fn tunnel_status(&self) -> TunnelStatus {
        self.tunnel.get()
    }

    /// Active Cloudflare Tunnel URL (`https://<sub >.trycloudflare.com`), once ready.
    pub fn tunnel_url(&self) -> Option<String> {
        self.tunnel.url()
    }

    /// Current optional UPnP port-mapping status.
    pub fn upnp_status(&self) -> UpnpStatus {
        self.upnp.get()
    }

    /// Live snapshot of public server info (`name`, `host_name`, `players`, `max_players`,
    /// `mp_version`, `proto_version`, `uses_tunnel`, ports, tunnel URL).
    pub fn info(&self) -> ServerInfo {
        let mut snap = self
            .info_snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        snap.tunnel_url = self.tunnel.url();
        snap
    }

    /// A cheap, thread-safe reader of [`ServerHandle::info`] for background threads
    /// (e.g. the server-list heartbeat). Keeps working until the handle is stopped.
    pub fn info_reader(&self) -> impl Fn() -> ServerInfo + Send + Sync + 'static {
        let snapshot = Arc::clone(&self.info_snapshot);
        let tunnel = self.tunnel.clone();
        move || {
            let mut snap = snapshot.lock().unwrap_or_else(|e| e.into_inner()).clone();
            snap.tunnel_url = tunnel.url();
            snap
        }
    }

    /// Live snapshot of connected players (`player_id`, `name`, `ping_ms`).
    pub fn roster(&self) -> Vec<RosterEntry> {
        self.roster_snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Kicks a connected player by `player_id` with an optional human-readable reason.
    pub fn kick(&self, player_id: u16, reason: Option<String>) {
        let _ = self.ctrl_tx.send(Control::KickId { player_id, reason });
    }

    /// Kicks a connected player by case-insensitive display name.
    pub fn kick_by_name(&self, name: impl Into<String>, reason: Option<String>) {
        let _ = self
            .ctrl_tx
            .send(Control::KickName { name: name.into(), reason });
    }

    /// Runs a console line (`ban Bob`, `give Bob cash 500`, `update-notice 60 New version`) as
    /// an admin on the server thread and returns its replies (empty if the server is gone).
    pub fn console(&self, line: &str) -> Vec<String> {
        let (reply, rx) = mpsc::channel();
        if self.ctrl_tx.send(Control::Console { line: line.to_owned(), reply }).is_err() {
            return Vec::new();
        }
        rx.recv_timeout(Duration::from_secs(5)).unwrap_or_default()
    }

    /// Load numbers (packets, bytes, tick times, CPU) since the previous call or the start;
    /// `None` if the server is gone. Each call starts a new measuring window.
    pub fn perf(&self) -> Option<PerfReport> {
        let (reply, rx) = mpsc::channel();
        self.ctrl_tx.send(Control::Perf { reply }).ok()?;
        rx.recv_timeout(Duration::from_secs(5)).ok()
    }

    /// `true` after an update, restart or shutdown countdown reached 0 (the data is saved and
    /// backed up): stop the server like `stop`.
    pub fn exit_requested(&self) -> bool {
        self.exit_kind().is_some()
    }

    /// How to end after a countdown: start again (`Restart`) or stay stopped (`Shutdown`).
    pub fn exit_kind(&self) -> Option<ExitKind> {
        match self.exit_requested.load(Ordering::Relaxed) {
            1 => Some(ExitKind::Restart),
            2 => Some(ExitKind::Shutdown),
            _ => None,
        }
    }

    /// Returns `true` while the server loop thread is alive.
    pub fn is_running(&self) -> bool {
        self.thread.as_ref().is_some_and(|t| !t.is_finished())
    }

    /// Cleanly stops the server: notifies connected clients, terminates `cloudflared`, closes the
    /// WebSocket bridge and UDP sockets, removes any UPnP mapping, and joins all worker threads.
    pub fn stop(mut self) -> io::Result<()> {
        self.shutdown()
    }

    fn shutdown(&mut self) -> io::Result<()> {
        self.stop.store(true, Ordering::Relaxed);
        let _ = self.ctrl_tx.send(Control::Stop);
        match self.thread.take().map(JoinHandle::join) {
            Some(Ok(r)) => r,
            Some(Err(_)) => Err(io::Error::other("mp-server thread panicked")),
            None => Ok(()),
        }
    }
}

impl Drop for ServerHandle {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

#[allow(clippy::too_many_arguments)]
fn serve(
    cfg: Config,
    socks: Sockets,
    port: u16,
    ctrl_rx: Receiver<Control>,
    stop: Arc<AtomicBool>,
    tunnel: TunnelState,
    upnp: UpnpState,
    info_snapshot: Arc<Mutex<ServerInfo>>,
    roster_snapshot: Arc<Mutex<Vec<RosterEntry>>>,
    exit_requested: Arc<AtomicU8>,
    ws_port_out: Option<Sender<Option<u16>>>,
    key: ServerKey,
) -> io::Result<()> {
    let logger = cfg.logger.clone();
    let mut secure = ServerEndpoint::new(key, Instant::now()).map_err(io::Error::other)?;
    // Owner-only switch for a load test from one PC (docs/LOADTEST.md); never set by default.
    if let Some(ip) = std::env::var("VICELINK_LOADTEST_IP").ok().and_then(|s| s.trim().parse::<std::net::IpAddr>().ok()) {
        secure.set_load_test_ip(Some(ip));
        logger.warn("LOAD TEST: per-address connection limits are off for one IP (VICELINK_LOADTEST_IP). Remove it after the test.".to_owned());
    }
    logger.info(format!(
        "Vice Link {} (protocol {}) server \"{}\" listening on UDP port {port} (max {} players).",
        vicelink_mp_proto::MP_VERSION,
        vicelink_mp_proto::PROTO_VERSION,
        cfg.name,
        cfg.max_players
    ));
    logger.info(run_log::start_header(&cfg, port));
    let _ = logger.take_tally(Some(&vicelink_diag::SERVER));
    let mut timer = run_log::PassTimer::default();
    let mut stop_reason = "stopped by the owner or the host";

    let mapper = if !cfg.tunnel && cfg.upnp && socks.v4.is_some() {
        let log_upnp = logger.clone();
        Some(upnp::PortMapper::start(
            port,
            upnp::MapperOptions::default(),
            upnp.clone(),
            move |line| log_upnp.info(line),
        ))
    } else {
        upnp.set(UpnpStatus::Off);
        None
    };

    let socks = Arc::new(socks);
    let (pkt_tx, pkt_rx) = mpsc::channel::<(SocketAddr, Vec<u8>)>();

    let enable_ws = cfg.tunnel || cfg.ws_bridge;
    let (mut ws_hub, tunnel_runner) = if enable_ws {
        match ws::WsHub::start_on(cfg.ws_port, pkt_tx.clone(), stop.clone()) {
            Ok(hub) => {
                let ws_port = hub.port();
                if let Some(tx) = ws_port_out {
                    let _ = tx.send(Some(ws_port));
                }
                let runner = if cfg.tunnel {
                    let log_tun = logger.clone();
                    Some(tunnel::TunnelRunner::start(
                        ws_port,
                        TunnelOptions {
                            binary: cfg.cloudflared_path.clone(),
                            data_dir: cfg.data_dir.clone(),
                            token: cfg.tunnel_token.clone(),
                            custom_url: cfg.tunnel_url.clone(),
                            url_file: cfg.tunnel_url_file.clone(),
                        },
                        tunnel.clone(),
                        move |line| log_tun.info(line),
                    ))
                } else {
                    tunnel.set(TunnelStatus::Off);
                    None
                };
                (Some(hub), runner)
            }
            Err(e) => {
                if let Some(tx) = ws_port_out {
                    let _ = tx.send(None);
                }
                let st =
                    TunnelStatus::Failed(format!("could not start local WebSocket bridge: {e}"));
                logger.error(st.describe());
                tunnel.set(st);
                (None, None)
            }
        }
    } else {
        if let Some(tx) = ws_port_out {
            let _ = tx.send(None);
        }
        tunnel.set(TunnelStatus::Off);
        (None, None)
    };

    // `key` is the latest-wins stream of a state packet, taken from the plain bytes (the sealed
    // bytes hide it).
    let send_wire = |addr: SocketAddr, key: Option<u64>, bytes: &[u8], socks: &Sockets, ws_hub: Option<&ws::WsHub>| {
        if let Some(ws) = ws_hub
            && ws.send(addr, key, bytes)
        {
            return;
        }
        if !ws::WsHub::is_ws_addr(addr) {
            socks.send(addr, bytes);
        }
    };
    // Everything the session loop sends is sealed for its player (or refused, see `seal_for`).
    let send_datagram = |d: &Datagram, secure: &mut ServerEndpoint, socks: &Sockets, ws_hub: Option<&ws::WsHub>| {
        match secure.seal_for(d.0, &d.1) {
            Ok(wire) => send_wire(d.0, stream_key(&d.1), &wire, socks, ws_hub),
            Err(e) => logger.debug(format!("Not sent to {}: {e}", d.0)),
        }
    };
    // Safety valve (0.25.0): a message or tick that panics is skipped and logged; the loop goes on.
    safety::install();
    let packet_faults = std::cell::Cell::new(0u64);
    let mut tick_faults = 0u64;
    // One datagram in: the secure layer opens it for the session loop or answers it itself.
    let on_wire = |src: SocketAddr, bytes: &[u8], now: Instant, server: &mut Server, secure: &mut ServerEndpoint| -> Vec<Datagram> {
        match secure.on_datagram(src, bytes, now) {
            ServerInbound::Deliver(plain) => match safety::run(|| server.on_datagram(src, &plain, now)) {
                Ok(out) => out,
                Err(e) => {
                    packet_faults.set(packet_faults.get() + 1);
                    if safety::worth_logging(packet_faults.get()) {
                        logger.error(format!("[safety] a message from a player hit a server error and was skipped ({} so far; the server keeps running, send this log to fix): {e}", packet_faults.get()));
                    }
                    Vec::new()
                }
            },
            ServerInbound::Reply { bytes, note } => {
                if let Some(n) = note {
                    logger.info(n);
                }
                send_wire(src, None, &bytes, &socks, ws_hub.as_ref());
                Vec::new()
            }
            ServerInbound::Drop(why) => {
                logger.debug(format!("Ignored a datagram from {src}: {why}"));
                Vec::new()
            }
        }
    };
    let senders = UdpSenders::start(&socks)?;
    let mut perf = perf::PerfWindow::new(Instant::now());
    // Seals a batch for each player here (the keys live on this thread), then sends it: WebSocket
    // peers here, UDP through the sender threads. Counted for `perf`.
    let emit = |perf: &mut perf::PerfWindow, secure: &mut ServerEndpoint, out: Vec<Datagram>| {
        let started = Instant::now();
        perf.pkts_out += out.len() as u64;
        let mut udp = Vec::with_capacity(out.len());
        for d in out {
            perf.bytes_out += d.1.len() as u64;
            if ws::WsHub::is_ws_addr(d.0) {
                send_datagram(&d, secure, &socks, ws_hub.as_ref());
                continue;
            }
            match secure.seal_for(d.0, &d.1) {
                Ok(wire) => udp.push((d.0, wire)),
                Err(e) => logger.debug(format!("Not sent to {}: {e}", d.0)),
            }
        }
        senders.send(udp);
        perf.sending += started.elapsed();
    };

    let mut readers = Vec::new();
    for s in [socks.v4.as_ref(), socks.v6.as_ref()].into_iter().flatten() {
        let s = s.try_clone()?;
        let _ = s.set_read_timeout(Some(UDP_READ_TIMEOUT));
        let tx = pkt_tx.clone();
        let stop_r = stop.clone();
        readers.push(
            std::thread::Builder::new()
                .name("g2a-mp-udp-rx".into())
                .spawn(move || {
                    let mut buf = [0u8; MAX_DATAGRAM_SIZE + 1];
                    while !stop_r.load(Ordering::Relaxed) {
                        match s.recv_from(&mut buf) {
                            Ok((n, src)) if (MIN_WIRE_BYTES..=MAX_DATAGRAM_SIZE).contains(&n) => {
                                if tx.send((src, buf[..n].to_vec())).is_err() {
                                    break;
                                }
                            }
                            _ => {}
                        }
                    }
                })?,
        );
    }
    drop(pkt_tx);

    let ws_port_val = ws_hub.as_ref().map(ws::WsHub::port);
    let mut server = Server::new(cfg, Instant::now());
    server.set_transport_meta(port, ws_port_val, tunnel.url());

    let sync_snapshots = |server: &Server| {
        if let Ok(mut guard) = info_snapshot.lock() {
            *guard = server.info();
        }
        if let Ok(mut guard) = roster_snapshot.lock() {
            *guard = server.roster();
        }
    };
    sync_snapshots(&server);

    let mut next_tick = Instant::now() + MAINTENANCE_TICK;
    // Started last: every early return above leaves no watcher behind.
    let watcher = run_log::start_watcher(&logger, stop.clone());

    while !stop.load(Ordering::Relaxed) {
        vicelink_diag::SERVER.frame();
        let wait = next_tick
            .saturating_duration_since(Instant::now())
            .min(MAINTENANCE_TICK);

        match pkt_rx.recv_timeout(wait) {
            Ok((src, bytes)) => {
                let started = Instant::now();
                perf.pkts_in += 1;
                perf.bytes_in += bytes.len() as u64;
                let kind = u64::from(bytes.get(5).copied().unwrap_or(0));
                let out = timer.time(&logger, "srv.packet", kind, || on_wire(src, &bytes, started, &mut server, &mut secure));
                sync_snapshots(&server);
                emit(&mut perf, &mut secure, out);
                // Drain burst immediately with zero sleep (capped per batch to keep control responsive).
                for _ in 0..255 {
                    match pkt_rx.try_recv() {
                        Ok((src, bytes)) => {
                            let now = Instant::now();
                            perf.pkts_in += 1;
                            perf.bytes_in += bytes.len() as u64;
                            let kind = u64::from(bytes.get(5).copied().unwrap_or(0));
                            let out = timer.time(&logger, "srv.packet", kind, || on_wire(src, &bytes, now, &mut server, &mut secure));
                            sync_snapshots(&server);
                            emit(&mut perf, &mut secure, out);
                        }
                        Err(_) => break,
                    }
                }
                perf.busy += started.elapsed();
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                stop_reason = "the packet readers ended";
                break;
            }
        }

        // Process control commands from ServerHandle.
        while let Ok(cmd) = ctrl_rx.try_recv() {
            let now = Instant::now();
            match cmd {
                Control::KickId { player_id, reason } => {
                    let out = server.kick(player_id, reason.as_deref(), now);
                    sync_snapshots(&server);
                    emit(&mut perf, &mut secure, out);
                }
                Control::KickName { name, reason } => {
                    let out = server.kick_by_name(&name, reason.as_deref(), now);
                    sync_snapshots(&server);
                    emit(&mut perf, &mut secure, out);
                }
                Control::Console { line, reply } => {
                    let out = match timer.time(&logger, "srv.console", 0, || safety::run(|| server.console_command(&line, now))) {
                        Ok(out) => out,
                        Err(e) => {
                            logger.error(format!("[safety] a console command hit a server error and was skipped (send this log to fix): {e}"));
                            Vec::new()
                        }
                    };
                    let _ = reply.send(server.take_console_out());
                    sync_snapshots(&server);
                    emit(&mut perf, &mut secure, out);
                }
                Control::Perf { reply } => {
                    let mut report = perf.take(now);
                    report.dropped_out = senders.dropped.swap(0, Ordering::Relaxed);
                    let _ = reply.send(report);
                }
                Control::Stop => {
                    stop.store(true, Ordering::Relaxed);
                }
            }
        }

        let now = Instant::now();
        if now >= next_tick {
            next_tick += MAINTENANCE_TICK;
            if next_tick < now {
                next_tick = now + MAINTENANCE_TICK;
            }
            server.set_transport_meta(port, ws_port_val, tunnel.url());
            secure.expire(now);
            let out = timer.time(&logger, "srv.tick", 0, || safety::run(|| server.tick(now))).unwrap_or_else(|e| {
                tick_faults += 1;
                if safety::worth_logging(tick_faults) {
                    logger.error(format!("[safety] the server tick hit an error and was skipped ({tick_faults} so far; the server keeps running, send this log to fix): {e}"));
                }
                Vec::new()
            });
            if let Some(kind) = server.take_exit_request() {
                exit_requested.store(if kind == ExitKind::Restart { 1 } else { 2 }, Ordering::Relaxed);
                stop_reason = match kind {
                    ExitKind::Restart => "the server asked to restart (restart or update countdown)",
                    ExitKind::Shutdown => "the server asked to shut down (shutdown countdown)",
                };
            }
            sync_snapshots(&server);
            emit(&mut perf, &mut secure, out);
            let took = now.elapsed();
            perf.record_tick(took);
            perf.busy += took;
        }
    }

    // Notify remaining clients (after everything queued) and tear down transports cleanly.
    senders.finish();
    for d in server.stop_all(Instant::now()) {
        send_datagram(&d, &mut secure, &socks, ws_hub.as_ref());
    }
    sync_snapshots(&server);
    stop.store(true, Ordering::Relaxed);

    drop(tunnel_runner);
    if let Some(ref mut ws) = ws_hub {
        ws.shutdown();
    }
    drop(mapper);
    for r in readers {
        let _ = r.join();
    }
    if let Some(w) = watcher {
        let _ = w.join();
    }

    logger.info(run_log::summary(&logger, stop_reason));
    logger.info("Vice Link server stopped.");
    Ok(())
}

/// The server's long-term key ([`server_key`]): loaded or made next to `server.ini` / in the
/// data folder; with neither, a new one for this run only (returning players are then refused,
/// so the log says so). A damaged key file stops the start instead of being replaced silently.
fn load_server_key(cfg: &Config) -> io::Result<ServerKey> {
    let key = match server_key::key_path(cfg) {
        Some(path) => {
            let (key, new) = server_key::load_or_create(&path).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            if new {
                cfg.logger.info(format!("New server key saved in {} (keep it private, back it up).", server_key::KEY_FILE_NAME));
            }
            key
        }
        None => {
            cfg.logger.warn("No folder to keep the server key in: using a new key for this run only.");
            ServerKey::generate().map_err(io::Error::other)?
        }
    };
    cfg.logger.info(format!("Connections are encrypted. Server key fingerprint: {}", fingerprint(&key.public())));
    Ok(key)
}

/// Discovers this machine's outbound LAN IPv4 and global IPv6 addresses via the OS routing table
/// (no packets are transmitted).
pub fn local_addresses() -> (Option<IpAddr>, Option<IpAddr>) {
    let probe = |bind: SocketAddr, to: SocketAddr| {
        let s = UdpSocket::bind(bind).ok()?;
        s.connect(to).ok()?;
        s.local_addr()
            .ok()
            .map(|a| a.ip())
            .filter(|ip| !ip.is_unspecified() && !ip.is_loopback())
    };
    let v4 = probe((Ipv4Addr::UNSPECIFIED, 0).into(), "192.0.2.1:9".parse().unwrap());
    let v6 = probe(
        (Ipv6Addr::UNSPECIFIED, 0).into(),
        "[2001:db8::1]:9".parse().unwrap(),
    )
    .filter(|ip| matches!(ip, IpAddr::V6(a) if (a.segments()[0] & 0xE000) == 0x2000));
    (v4, v6)
}
