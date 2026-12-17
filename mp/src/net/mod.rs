// SPDX-License-Identifier: GPL-3.0-or-later
//! Off-thread networking worker (`mp-net`) for GotTwoApples MP v3.
//!
//! Per `docs/research/mp2/s5-perf.md` §4:
//! - Owns the UDP socket or WinHTTP WebSocket (`WsClient`) exclusively on the `mp-net` thread.
//! - Performs DNS resolution, the secure handshake (protocol v5: every packet after it is sealed,
//!   see [`vicelink_mp_proto::secure`]; the server's key is checked against [`known_servers`]),
//!   `HELLO`/`WELCOME`/`REFUSE` handshake, `ReliableChannel` ack/resend/
//!   reordering, NTP-style `PING`/`PONG` RTT measurement, roster reassembly, and packet encode/
//!   decode completely off the game and UI threads.
//! - Exchanges decoded messages with the game thread exclusively via bounded non-blocking queues
//!   (`BoundedRingQueue`) with drop-oldest backpressure on state streams.

pub mod known_servers;
pub mod probe;
pub mod queue;
pub mod ws_client;

use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use vicelink_mp_proto::{
    Bye, ByeReason, DecodeError, EntityAdmitRequest, EntityAdmitted, EntityDespawn,
    EntityListDigest, EntityOwnerChange, EntityStateMsg, EventPayload, Hello, MAX_DATAGRAM_SIZE,
    MP_VERSION, Packet, Payload, Ping, PlayerPoseMsg, PlayerState, PlayerStateMsg, Pong,
    ReliableChannel, ReliableEvent, VehicleState, caps, version_mismatch_message,
};
use vicelink_mp_proto::outbox::stream_key;
use vicelink_mp_proto::secure::{ClientHandshake, ClientStep, SECURE_SINCE, SecureError, Session};
use vicelink_mp_server::{RosterAssembler, SessionEvent, decode_session_event};

use crate::logger::LogHandle;
use crate::net::queue::BoundedRingQueue;
use crate::net::ws_client::{WsClient, WsEvent};
use crate::profiler::MpProfiler;
use crate::session::{JoinTarget, RosterPlayer, WelcomeInfo};

/// Default handshake timeout before giving up on an unresponsive server (10 s).
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Default connected silence timeout before declaring lost connection (10 s).
pub const DEFAULT_LOST_TIMEOUT: Duration = Duration::from_secs(10);
/// Interval between `HELLO` retransmits while connecting.
const HELLO_RESEND_INTERVAL: Duration = Duration::from_millis(250);
/// Default interval between client-initiated `PING` probes for RTT measurement.
pub const DEFAULT_PING_INTERVAL: Duration = Duration::from_secs(1);
/// Maintenance cadence for reliable retransmits, delayed ACKs, pings, and timeouts.
const MAINTENANCE_INTERVAL: Duration = Duration::from_millis(20);
/// Idle wait slice on `mp-net` when waiting for UDP RX or outbound wakeups.
const NET_WAIT_SLICE: Duration = Duration::from_millis(2);
/// Maximum time to hold an unpiggybacked ACK before emitting `AckOnly`.
const DELAYED_ACK_MAX: Duration = Duration::from_millis(40);

/// Default bounded capacity for inbound unreliable state snapshots (drop-oldest).
pub const INBOUND_STATE_CAPACITY: usize = 256;
/// Default bounded capacity for inbound lifecycle / reliable / roster events.
pub const INBOUND_EVENT_CAPACITY: usize = 256;
/// Default bounded capacity for outbound unreliable state snapshots (drop-oldest).
pub const OUTBOUND_STATE_CAPACITY: usize = 128;
/// Default bounded capacity for outbound reliable events & control messages.
pub const OUTBOUND_EVENT_CAPACITY: usize = 256;

static NONCE_COUNTER: AtomicU32 = AtomicU32::new(1);

fn next_nonce() -> u32 {
    let seq = NONCE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let mix = seq
        .wrapping_mul(0x9E37_79B9)
        ^ pid.rotate_left(13)
        ^ 0xA5A5_5A5A;
    mix.max(1)
}

/// Decoded inbound gameplay message dispatched from `mp-net` to `SyncModule::on_message`.
#[derive(Clone, Debug)]
pub enum InboundMsg {
    PlayerState {
        seq: u16,
        timestamp_ms: u32,
        msg: PlayerStateMsg,
    },
    PlayerPose {
        seq: u16,
        timestamp_ms: u32,
        msg: PlayerPoseMsg,
    },
    VehicleState {
        seq: u16,
        timestamp_ms: u32,
        state: VehicleState,
    },
    ReliableEvent(ReliableEvent),
    EntityAdmitted(EntityAdmitted),
    EntityState {
        seq: u16,
        timestamp_ms: u32,
        msg: EntityStateMsg,
    },
    EntityOwnerChange(EntityOwnerChange),
    EntityDespawn(EntityDespawn),
    EntityListDigest(EntityListDigest),
}

/// Decoded session lifecycle, roster, RTT, or reliable gameplay event from `mp-net` to the game thread.
#[derive(Clone, Debug)]
pub enum NetEvent {
    Connected(WelcomeInfo),
    Disconnected(String),
    RttUpdated {
        rtt_ms: u32,
        clock_offset_ms: i64,
    },
    PlayerJoined {
        player_id: u16,
        name: String,
    },
    PlayerLeft {
        player_id: u16,
        name: String,
        reason: ByeReason,
    },
    RosterUpdated(Vec<RosterPlayer>),
    /// 0.5.0 server notices: whispers, emotes, nearby chat, server lines, spawn points.
    ServerNotice(SessionEvent),
    Message(InboundMsg),
}

/// Outbound unreliable state snapshot sent from the game thread to `mp-net` (drop-oldest queue).
#[derive(Clone, Debug)]
pub enum OutboundState {
    PlayerState(PlayerState),
    PlayerPose(PlayerPoseMsg),
    VehicleState(VehicleState),
    EntityState(EntityStateMsg),
}

/// Outbound reliable gameplay event or session control command from the game thread to `mp-net`.
#[derive(Clone, Debug)]
pub enum OutboundEvent {
    Reliable(EventPayload),
    EntityAdmitRequest(EntityAdmitRequest),
    /// Owner removes one of its shared peds (NPC sync, 0.8.0).
    EntityDespawn(EntityDespawn),
    Leave,
}

/// Point-in-time network queue depth and byte-count snapshot for 5-second `profile.log` output.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NetStatsSnapshot {
    pub bytes_in: u64,
    pub bytes_out: u64,
    pub packets_in: u64,
    pub packets_out: u64,
    pub poses_in: u64,
    pub poses_out: u64,
    pub pose_bytes_in: u64,
    pub pose_bytes_out: u64,
    pub inbound_event_depth: usize,
    pub inbound_state_depth: usize,
    pub outbound_event_depth: usize,
    pub outbound_state_depth: usize,
    pub inbound_state_high_water: usize,
    pub outbound_state_high_water: usize,
    pub inbound_drops: u64,
    pub outbound_drops: u64,
}

/// Shared bounded queues, wakeup primitive, and atomic telemetry connecting `mp-net` and the game thread.
pub struct NetQueues {
    pub inbound_events: BoundedRingQueue<NetEvent>,
    pub inbound_states: BoundedRingQueue<InboundMsg>,
    pub outbound_events: BoundedRingQueue<OutboundEvent>,
    pub outbound_states: BoundedRingQueue<OutboundState>,
    bytes_in: AtomicU64,
    bytes_out: AtomicU64,
    packets_in: AtomicU64,
    packets_out: AtomicU64,
    poses_in: AtomicU64,
    poses_out: AtomicU64,
    pose_bytes_in: AtomicU64,
    pose_bytes_out: AtomicU64,
    wake_lock: Mutex<()>,
    wake_cv: Condvar,
}

impl NetQueues {
    /// Creates queues with the default bounded capacities.
    pub fn new() -> Self {
        Self::with_capacities(
            INBOUND_EVENT_CAPACITY,
            INBOUND_STATE_CAPACITY,
            OUTBOUND_EVENT_CAPACITY,
            OUTBOUND_STATE_CAPACITY,
        )
    }

    /// Creates queues with explicit capacities (useful for backpressure unit tests).
    pub fn with_capacities(
        in_events: usize,
        in_states: usize,
        out_events: usize,
        out_states: usize,
    ) -> Self {
        Self {
            inbound_events: BoundedRingQueue::new(in_events),
            inbound_states: BoundedRingQueue::new(in_states),
            outbound_events: BoundedRingQueue::new(out_events),
            outbound_states: BoundedRingQueue::new(out_states),
            bytes_in: AtomicU64::new(0),
            bytes_out: AtomicU64::new(0),
            packets_in: AtomicU64::new(0),
            packets_out: AtomicU64::new(0),
            poses_in: AtomicU64::new(0),
            poses_out: AtomicU64::new(0),
            pose_bytes_in: AtomicU64::new(0),
            pose_bytes_out: AtomicU64::new(0),
            wake_lock: Mutex::new(()),
            wake_cv: Condvar::new(),
        }
    }

    /// Returns a cheaply cloneable non-blocking [`OutboundSender`] for `TickCtx` / sync modules.
    pub fn outbound_sender(self: &Arc<Self>) -> OutboundSender {
        OutboundSender {
            queues: Arc::clone(self),
        }
    }

    /// Wakes `mp-net` immediately when outbound work or shutdown arrives.
    #[inline]
    pub fn wake_net(&self) {
        self.wake_cv.notify_one();
    }

    fn wait_briefly(&self, dur: Duration) {
        if let Ok(guard) = self.wake_lock.lock() {
            let _ = self.wake_cv.wait_timeout(guard, dur);
        }
    }

    #[inline]
    fn record_rx(&self, bytes: usize) {
        self.bytes_in.fetch_add(bytes as u64, Ordering::Relaxed);
        self.packets_in.fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    fn record_tx(&self, bytes: usize) {
        self.bytes_out.fetch_add(bytes as u64, Ordering::Relaxed);
        self.packets_out.fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    fn record_pose_rx(&self, bytes: usize) {
        self.poses_in.fetch_add(1, Ordering::Relaxed);
        self.pose_bytes_in.fetch_add(bytes as u64, Ordering::Relaxed);
    }

    #[inline]
    fn record_pose_tx(&self, bytes: usize) {
        self.poses_out.fetch_add(1, Ordering::Relaxed);
        self.pose_bytes_out.fetch_add(bytes as u64, Ordering::Relaxed);
    }

    /// Snapshots cumulative byte/packet counters and current/high-water queue depths.
    pub fn stats_snapshot(&self) -> NetStatsSnapshot {
        NetStatsSnapshot {
            bytes_in: self.bytes_in.load(Ordering::Relaxed),
            bytes_out: self.bytes_out.load(Ordering::Relaxed),
            packets_in: self.packets_in.load(Ordering::Relaxed),
            packets_out: self.packets_out.load(Ordering::Relaxed),
            poses_in: self.poses_in.load(Ordering::Relaxed),
            poses_out: self.poses_out.load(Ordering::Relaxed),
            pose_bytes_in: self.pose_bytes_in.load(Ordering::Relaxed),
            pose_bytes_out: self.pose_bytes_out.load(Ordering::Relaxed),
            inbound_event_depth: self.inbound_events.len(),
            inbound_state_depth: self.inbound_states.len(),
            outbound_event_depth: self.outbound_events.len(),
            outbound_state_depth: self.outbound_states.len(),
            inbound_state_high_water: self.inbound_states.take_high_water(),
            outbound_state_high_water: self.outbound_states.take_high_water(),
            inbound_drops: self.inbound_events.dropped_count()
                + self.inbound_states.dropped_count(),
            outbound_drops: self.outbound_events.dropped_count()
                + self.outbound_states.dropped_count(),
        }
    }
}

impl std::fmt::Debug for NetQueues {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NetQueues")
            .field("in_ev", &self.inbound_events.len())
            .field("in_st", &self.inbound_states.len())
            .field("out_ev", &self.outbound_events.len())
            .field("out_st", &self.outbound_states.len())
            .finish()
    }
}

impl Default for NetQueues {
    fn default() -> Self {
        Self::new()
    }
}

/// Non-blocking outbound handle passed to `SyncModule::on_tick(&mut TickCtx)`.
///
/// Never blocks the game thread: state queues drop the oldest queued state when saturated.
#[derive(Clone)]
pub struct OutboundSender {
    queues: Arc<NetQueues>,
}

impl OutboundSender {
    /// Queues a local `PlayerState` for immediate transmission on `mp-net` (drop-oldest on full).
    /// Returns `true` if queued without dropping an older state.
    pub fn send_player_state(&self, state: PlayerState) -> bool {
        let evicted = self
            .queues
            .outbound_states
            .push_drop_oldest(OutboundState::PlayerState(state));
        self.queues.wake_net();
        !evicted
    }

    /// Queues a local `PlayerPoseMsg` for immediate unreliable transmission on `mp-net`
    /// (drop-oldest on full; zero socket work on the game thread).
    /// Returns `true` if queued without dropping an older state.
    pub fn send_player_pose(&self, pose: PlayerPoseMsg) -> bool {
        let evicted = self
            .queues
            .outbound_states
            .push_drop_oldest(OutboundState::PlayerPose(pose));
        self.queues.wake_net();
        !evicted
    }

    /// Queues a `VehicleState` for immediate transmission on `mp-net` (drop-oldest on full).
    /// Returns `true` if queued without dropping an older state.
    pub fn send_vehicle_state(&self, state: VehicleState) -> bool {
        let evicted = self
            .queues
            .outbound_states
            .push_drop_oldest(OutboundState::VehicleState(state));
        self.queues.wake_net();
        !evicted
    }

    /// Queues a compact traffic `EntityStateMsg` for transmission (drop-oldest on full).
    /// Returns `true` if queued without dropping an older state.
    pub fn send_entity_state(&self, msg: EntityStateMsg) -> bool {
        // NPC states give way: past half the queue they are skipped, so they never push a
        // player's own movement out (drop-oldest would evict it). The next 3 Hz update follows.
        let q = &self.queues.outbound_states;
        if q.len() * 2 >= q.capacity() {
            return false;
        }
        let evicted = self
            .queues
            .outbound_states
            .push_drop_oldest(OutboundState::EntityState(msg));
        self.queues.wake_net();
        !evicted
    }

    /// Queues a reliable ordered gameplay event. Returns `false` only if the bounded reliable
    /// outbound queue is completely saturated (never blocks).
    pub fn send_reliable_event(&self, payload: EventPayload) -> bool {
        let ok = self
            .queues
            .outbound_events
            .try_push(OutboundEvent::Reliable(payload))
            .is_ok();
        if ok {
            self.queues.wake_net();
        }
        ok
    }

    /// Asks `mp-net` to leave the session (sends `Bye(Leaving)`), for sync modules that must end
    /// the session themselves (e.g. the mission lock refusing a session started mid-mission).
    /// `mp-net` then reports `NetEvent::Disconnected`, so the session and the registry end
    /// normally and the control thread stops the in-process server if we were hosting.
    /// Returns `false` only if the outbound event queue is saturated.
    pub fn send_leave(&self) -> bool {
        let ok = self.queues.outbound_events.try_push(OutboundEvent::Leave).is_ok();
        if ok {
            self.queues.wake_net();
        }
        ok
    }

    /// Queues an `EntityAdmitRequest`. Returns `false` if the outbound event queue is full.
    pub fn send_entity_admit_request(&self, req: EntityAdmitRequest) -> bool {
        let ok = self
            .queues
            .outbound_events
            .try_push(OutboundEvent::EntityAdmitRequest(req))
            .is_ok();
        if ok {
            self.queues.wake_net();
        }
        ok
    }

    /// Queues a client `EntityDespawn` for one of our shared peds. Returns `false` if the
    /// outbound event queue is full.
    pub fn send_entity_despawn(&self, d: EntityDespawn) -> bool {
        let ok = self.queues.outbound_events.try_push(OutboundEvent::EntityDespawn(d)).is_ok();
        if ok {
            self.queues.wake_net();
        }
        ok
    }

    /// Current outbound queue depths `(events, states)`.
    pub fn queue_depths(&self) -> (usize, usize) {
        (
            self.queues.outbound_events.len(),
            self.queues.outbound_states.len(),
        )
    }

    /// Cumulative outbound drops due to backpressure.
    pub fn dropped_count(&self) -> u64 {
        self.queues.outbound_events.dropped_count() + self.queues.outbound_states.dropped_count()
    }
}

/// Configuration for [`NetClient::connect`].
#[derive(Clone, Debug)]
pub struct NetConfig {
    pub connect_timeout: Duration,
    pub lost_timeout: Duration,
    pub ping_interval: Duration,
    pub caps: u32,
    pub mp_version: String,
    /// Server password sent in `HELLO` (empty = none).
    pub password: String,
    pub queues: Option<Arc<NetQueues>>,
    /// Server keys remembered on first visit ([`known_servers`]); `None` = do not remember.
    pub known_servers: Option<PathBuf>,
    /// The key the server list shows for this server (joined from the list, 0.20.0): a server
    /// whose key differs is refused ([`known_servers::check_listed`]). `None`: trust on first use.
    pub listed_key: Option<[u8; 32]>,
    /// In-game host joining its own server: the key that server was started with
    /// ([`crate::host::HostManager::host_key`]); sent only inside the encrypted HELLO.
    pub host_key: Option<[u8; 32]>,
}

/// What this mod asks a server for. `pose_sync` off leaves out `PED_POSE`. Races (0.24.0): the mod
/// side ships, so we take part in them and their zones (`RACE` is not in `ALL_V3`).
pub fn client_caps(pose_sync: bool) -> u32 {
    let all = caps::ALL_V3 | caps::RACE | caps::TDM | caps::AMMO | caps::WALLET;
    if pose_sync { all } else { all & !caps::PED_POSE }
}

impl Default for NetConfig {
    fn default() -> Self {
        Self {
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            lost_timeout: DEFAULT_LOST_TIMEOUT,
            ping_interval: DEFAULT_PING_INTERVAL,
            caps: client_caps(true),
            mp_version: MP_VERSION.to_owned(),
            password: String::new(),
            queues: None,
            known_servers: None,
            listed_key: None,
            host_key: None,
        }
    }
}

/// Running client connection handle owning the background `mp-net` worker thread.
pub struct NetClient {
    queues: Arc<NetQueues>,
    stop: Arc<AtomicBool>,
    leave_requested: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl NetClient {
    /// True once the `mp-net` worker thread has exited (disconnect, timeout, server gone, or a
    /// leave requested by a sync module). The control thread then releases this client.
    pub fn is_finished(&self) -> bool {
        self.thread.as_ref().is_none_or(|t| t.is_finished())
    }

    /// Spawns the `mp-net` worker thread to connect to `target` as `player_name`.
    pub fn connect(
        target: JoinTarget,
        player_name: String,
        cfg: NetConfig,
        logger: Option<LogHandle>,
        profiler: Option<&'static MpProfiler>,
    ) -> Result<Self, String> {
        let queues = cfg.queues.clone().unwrap_or_else(|| Arc::new(NetQueues::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let leave_requested = Arc::new(AtomicBool::new(false));

        let q_bg = Arc::clone(&queues);
        let stop_bg = Arc::clone(&stop);
        let leave_bg = Arc::clone(&leave_requested);

        let thread = std::thread::Builder::new()
            .name("mp-net".into())
            .spawn(move || {
                run_net_thread(target, player_name, cfg, q_bg, stop_bg, leave_bg, logger, profiler);
            })
            .map_err(|e| format!("Could not start mp-net thread: {e}"))?;

        Ok(Self {
            queues,
            stop,
            leave_requested,
            thread: Some(thread),
        })
    }

    /// Returns the shared bounded queues for draining inbound messages or polling telemetry.
    pub fn queues(&self) -> &Arc<NetQueues> {
        &self.queues
    }

    /// Returns a cloneable non-blocking [`OutboundSender`].
    pub fn outbound_sender(&self) -> OutboundSender {
        self.queues.outbound_sender()
    }

    /// Signals a clean leave (`Bye(Leaving)`) and waits for `mp-net` to exit cleanly.
    pub fn leave(mut self) {
        self.leave_inner(true);
    }

    /// Clean leave that never blocks the caller: signals `Bye(Leaving)` now and lets a short-lived
    /// reaper thread wait for `mp-net` to exit. Used by the menu thread, which must stay
    /// responsive even when the old connection is stuck (e.g. still connecting to an address
    /// that does not answer).
    pub fn leave_in_background(self) {
        if self.is_finished() {
            self.leave();
            return;
        }
        self.leave_requested.store(true, Ordering::Release);
        let _ = self.queues.outbound_events.try_push(OutboundEvent::Leave);
        self.queues.wake_net();
        let spawned = std::thread::Builder::new()
            .name("mp-net-reaper".into())
            .spawn(move || self.leave());
        // If even a thread cannot be spawned, `Drop` of the moved client already signalled stop.
        drop(spawned);
    }

    /// Non-blocking stop signal safe under `DllMain` loader lock (does not join threads).
    pub fn signal_stop(&self) {
        self.leave_requested.store(true, Ordering::Release);
        let _ = self.queues.outbound_events.try_push(OutboundEvent::Leave);
        self.stop.store(true, Ordering::Release);
        self.queues.wake_net();
    }

    /// Clean shutdown with optional thread join.
    pub fn shutdown(mut self, join: bool) {
        self.leave_inner(join);
    }

    fn leave_inner(&mut self, join: bool) {
        self.leave_requested.store(true, Ordering::Release);
        let _ = self.queues.outbound_events.try_push(OutboundEvent::Leave);
        self.queues.wake_net();
        if !join {
            self.stop.store(true, Ordering::Release);
            self.queues.wake_net();
            return;
        }
        if let Some(h) = self.thread.take() {
            // Give `mp-net` a brief window to flush `Bye(Leaving)` before forcing stop.
            let deadline = Instant::now() + Duration::from_millis(250);
            while !h.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            self.stop.store(true, Ordering::Release);
            self.queues.wake_net();
            let _ = h.join();
        }
    }
}

impl Drop for NetClient {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.queues.wake_net();
    }
}

// ---------------------------------------------------------------------------
// Transport abstraction owned strictly by `mp-net`
// ---------------------------------------------------------------------------

enum Wire {
    Udp {
        sock: UdpSocket,
        remote: SocketAddr,
    },
    Ws {
        client: WsClient,
        rx: Receiver<WsEvent>,
        ready: bool,
    },
}

/// The wire plus the secure session (protocol v5): game packets leave only sealed.
struct Transport {
    wire: Wire,
    secure: Option<Session>,
    /// The session sent [`vicelink_mp_proto::secure::MAX_MESSAGES_PER_KEY`] packets.
    keys_used_up: bool,
}

impl Transport {
    fn open(target: &JoinTarget, cfg: &NetConfig, queues: &Arc<NetQueues>) -> Result<Self, String> {
        match target {
            JoinTarget::Udp { .. } => {
                let remote = target.resolve_udp_addr()?;
                let bind_addr = match remote.ip() {
                    IpAddr::V4(_) => SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0)),
                    IpAddr::V6(_) => SocketAddr::from((Ipv6Addr::UNSPECIFIED, 0)),
                };
                let sock = UdpSocket::bind(bind_addr)
                    .map_err(|e| format!("UDP socket bind failed: {e}"))?;
                sock.set_nonblocking(true)
                    .map_err(|e| format!("UDP non-blocking setup failed: {e}"))?;
                Ok(Self { wire: Wire::Udp { sock, remote }, secure: None, keys_used_up: false })
            }
            JoinTarget::Ws(ws_url) => {
                let timeout_ms = cfg
                    .connect_timeout
                    .as_millis()
                    .min(u128::from(u32::MAX)) as u32;
                let q_wake = Arc::clone(queues);
                let (client, rx) = WsClient::connect(ws_url.clone(), timeout_ms, move || {
                    q_wake.wake_net();
                })?;
                Ok(Self { wire: Wire::Ws { client, rx, ready: false }, secure: None, keys_used_up: false })
            }
        }
    }

    fn is_ready(&self) -> bool {
        match &self.wire {
            Wire::Udp { .. } => true,
            Wire::Ws { ready, .. } => *ready,
        }
    }

    fn is_udp(&self) -> bool {
        matches!(self.wire, Wire::Udp { .. })
    }

    /// Seals an encoded plain packet and sends it; nothing leaves before the secure handshake.
    fn send(&mut self, bytes: &[u8], queues: &NetQueues) -> bool {
        let Some(session) = self.secure.as_mut() else { return false };
        match session.seal(bytes) {
            Ok(sealed) => self.send_wire(stream_key(bytes), &sealed, queues),
            Err(e) => {
                self.keys_used_up |= e == SecureError::KeysUsedUp;
                false
            }
        }
    }

    /// Sends bytes exactly as given (handshake packets, or already sealed).
    fn send_wire(&self, key: Option<u64>, bytes: &[u8], queues: &NetQueues) -> bool {
        let ok = match &self.wire {
            Wire::Udp { sock, remote } => sock.send_to(bytes, remote).is_ok(),
            Wire::Ws { client, ready, .. } => *ready && client.try_send(key, bytes),
        };
        if ok {
            queues.record_tx(bytes.len());
        }
        ok
    }

    fn shutdown(self) {
        if let Wire::Ws { client, .. } = self.wire {
            client.shutdown(true);
        }
    }
}

enum Phase {
    /// Secure handshake (protocol v5) before anything else is sent.
    Securing {
        started: Instant,
        next_init: Instant,
        hs: ClientHandshake,
    },
    Connecting {
        started: Instant,
        next_hello: Instant,
        nonce: u32,
    },
    Connected {
        player_id: u16,
        session_token: u32,
        negotiated_caps: u32,
        last_rx: Instant,
        last_tx: Instant,
        next_ping_at: Instant,
        pending_ping: Option<(u32, Instant)>,
    },
}

/// How often the `[net]` ping line is written.
const PING_LOG_INTERVAL: Duration = Duration::from_secs(30);

/// Our pings over one window (0.21.0): a ping still unanswered when the next goes out is lost.
/// This thread runs while our game stands, so unlike `[smooth]` it measures the network alone.
#[derive(Default)]
struct PingWindow {
    sent: u32,
    lost: u32,
    answered: u32,
    rtt_sum: u64,
    rtt_min: u32,
    rtt_max: u32,
}

impl PingWindow {
    fn on_sent(&mut self, previous_unanswered: bool) {
        self.sent += 1;
        self.lost += u32::from(previous_unanswered);
    }

    fn on_answer(&mut self, rtt_ms: u32) {
        self.rtt_min = if self.answered == 0 { rtt_ms } else { self.rtt_min.min(rtt_ms) };
        self.rtt_max = self.rtt_max.max(rtt_ms);
        self.rtt_sum += u64::from(rtt_ms);
        self.answered += 1;
    }

    /// The line, then a fresh window.
    fn take_line(&mut self) -> String {
        let avg = self.rtt_sum / u64::from(self.answered.max(1));
        let line = format!(
            "[net] 30 s: pings {} sent, {} lost (no answer within 1 s), round trip min {} avg {avg} max {} ms",
            self.sent, self.lost, self.rtt_min, self.rtt_max
        );
        *self = Self::default();
        line
    }
}

fn bye_reason_text(reason: ByeReason) -> String {
    match reason {
        ByeReason::Leaving => "Disconnected by server.".to_owned(),
        ByeReason::Timeout => "Connection timed out.".to_owned(),
        ByeReason::Kicked => "You were kicked from the server.".to_owned(),
        ByeReason::ServerShutdown => "The server shut down.".to_owned(),
        ByeReason::Error => "Disconnected due to server error.".to_owned(),
    }
}

#[allow(clippy::too_many_arguments)]
fn run_net_thread(
    target: JoinTarget,
    player_name: String,
    cfg: NetConfig,
    queues: Arc<NetQueues>,
    stop: Arc<AtomicBool>,
    leave_requested: Arc<AtomicBool>,
    logger: Option<LogHandle>,
    profiler: Option<&'static MpProfiler>,
) {
    if let Some(ref log) = logger {
        log.important(format!(
            "mp-net connecting to {} as '{}'",
            crate::logger::mask_ips(&target.display()),
            player_name
        ));
    }

    let mut transport = match Transport::open(&target, &cfg, &queues) {
        Ok(t) => t,
        Err(err) => {
            if let Some(ref log) = logger {
                log.warn(format!("mp-net transport open failed: {err}"));
            }
            let _ = queues.inbound_events.try_push(NetEvent::Disconnected(err));
            return;
        }
    };

    let epoch = Instant::now();
    let mut reliable = ReliableChannel::new();
    let mut roster_asm = RosterAssembler::new();
    let mut next_ping_nonce = 1u32;
    let mut pings = PingWindow::default();
    let mut ping_log_at = Instant::now() + PING_LOG_INTERVAL;

    let now = Instant::now();
    let mut phase = match ClientHandshake::new() {
        Ok(hs) => Phase::Securing { started: now, next_init: now, hs },
        Err(e) => {
            let reason = format!("Could not start a secure connection: {e}.");
            if let Some(ref log) = logger {
                log.warn(format!("mp-net {reason}"));
            }
            let _ = queues.inbound_events.try_push(NetEvent::Disconnected(reason));
            transport.shutdown();
            return;
        }
    };
    let mut next_maint = now + MAINTENANCE_INTERVAL;

    let mut udp_buf = [0u8; MAX_DATAGRAM_SIZE + 1];
    let mut out_ev_scratch: Vec<OutboundEvent> = Vec::with_capacity(32);
    let mut out_st_scratch: Vec<OutboundState> = Vec::with_capacity(32);

    let now_ms_of = |t: Instant| t.saturating_duration_since(epoch).as_millis() as u64;

    let send_packet = |transport: &mut Transport,
                       reliable: &mut ReliableChannel,
                       payload: Payload,
                       now: Instant,
                       queues: &NetQueues|
     -> Option<usize> {
        let hdr = reliable.build_header(payload.packet_type(), now_ms_of(now));
        let pkt = Packet {
            header: hdr,
            payload,
        };
        if let Ok(bytes) = pkt.encode()
            && transport.send(&bytes, queues)
        {
            Some(bytes.len())
        } else {
            None
        }
    };

    let disconnect_and_exit = |reason: String, emit: bool| {
        if let Some(ref log) = logger {
            log.important(format!("mp-net disconnected: {reason}"));
        }
        if emit {
            // Ensure disconnect reason is always delivered even if inbound event queue was busy.
            queues
                .inbound_events
                .push_drop_oldest(NetEvent::Disconnected(reason));
        }
    };

    while !stop.load(Ordering::Acquire) {
        let iter_start = profiler.and_then(|p| p.is_enabled().then(Instant::now));
        let mut did_work = false;
        let now = Instant::now();

        // 1. Check leave request / outbound control commands first.
        out_ev_scratch.clear();
        let ev_n = queues.outbound_events.drain_into(&mut out_ev_scratch, 64);
        let mut user_left = leave_requested.load(Ordering::Acquire);
        if ev_n > 0 {
            did_work = true;
            for cmd in out_ev_scratch.drain(..) {
                match cmd {
                    OutboundEvent::Leave => {
                        user_left = true;
                    }
                    OutboundEvent::Reliable(mut payload) => {
                        if let Phase::Connected {
                            player_id,
                            negotiated_caps,
                            ref mut last_tx,
                            ..
                        } = phase
                        {
                            strip_unsupported(&mut payload, negotiated_caps);
                            reliable.enqueue(player_id, payload);
                            for pkt in reliable.poll_send(now_ms_of(now)) {
                                if let Ok(bytes) = pkt.encode()
                                    && transport.send(&bytes, &queues)
                                {
                                    *last_tx = now;
                                }
                            }
                        }
                    }
                    OutboundEvent::EntityAdmitRequest(req) => {
                        if let Phase::Connected {
                            ref mut last_tx, ..
                        } = phase
                            && send_packet(
                                &mut transport,
                                &mut reliable,
                                Payload::EntityAdmitRequest(req),
                                now,
                                &queues,
                            )
                            .is_some()
                        {
                            *last_tx = now;
                        }
                    }
                    OutboundEvent::EntityDespawn(d) => {
                        if let Phase::Connected {
                            ref mut last_tx, ..
                        } = phase
                            && send_packet(&mut transport, &mut reliable, Payload::EntityDespawn(d), now, &queues)
                                .is_some()
                        {
                            *last_tx = now;
                        }
                    }
                }
            }
        }

        if user_left {
            if let Phase::Connected { session_token, .. } = phase {
                let bye = Payload::Bye(Bye {
                    reason: ByeReason::Leaving,
                    session_token,
                });
                let repeats = if transport.is_udp() { 2 } else { 1 };
                for _ in 0..repeats {
                    let _ = send_packet(&mut transport, &mut reliable, bye.clone(), now, &queues);
                }
            }
            if let Some(ref log) = logger {
                log.info("mp-net clean leave complete");
            }
            // A leave asked for by a sync module (not by the user / control thread) must still end
            // the session on the game thread, so report it like any other disconnect.
            if !leave_requested.load(Ordering::Acquire) {
                queues
                    .inbound_events
                    .push_drop_oldest(NetEvent::Disconnected("Left the session".into()));
            }
            break;
        }

        // 2. Drain outbound unreliable states when connected.
        if let Phase::Connected {
            player_id,
            negotiated_caps,
            ref mut last_tx,
            ..
        } = phase
        {
            out_st_scratch.clear();
            let st_n = queues.outbound_states.drain_into(&mut out_st_scratch, 64);
            if st_n > 0 {
                did_work = true;
                for st in out_st_scratch.drain(..) {
                    match st {
                        OutboundState::PlayerState(state) => {
                            let payload =
                                Payload::PlayerState(PlayerStateMsg { player_id, state });
                            if send_packet(&mut transport, &mut reliable, payload, now, &queues)
                                .is_some()
                            {
                                *last_tx = now;
                            }
                        }
                        OutboundState::PlayerPose(mut pose) => {
                            // Never send PacketType::PlayerPose to servers that did not negotiate PED_POSE.
                            if (negotiated_caps & caps::PED_POSE) == 0 {
                                continue;
                            }
                            pose.player_id = player_id;
                            if let Some(sent_bytes) = send_packet(
                                &mut transport,
                                &mut reliable,
                                Payload::PlayerPose(pose),
                                now,
                                &queues,
                            ) {
                                queues.record_pose_tx(sent_bytes);
                                *last_tx = now;
                            }
                        }
                        OutboundState::VehicleState(mut vstate) => {
                            vstate.owner_id = player_id;
                            if send_packet(
                                &mut transport,
                                &mut reliable,
                                Payload::VehicleState(vstate),
                                now,
                                &queues,
                            )
                            .is_some()
                            {
                                *last_tx = now;
                            }
                        }
                        OutboundState::EntityState(msg) => {
                            if send_packet(
                                &mut transport,
                                &mut reliable,
                                Payload::EntityState(msg),
                                now,
                                &queues,
                            )
                            .is_some()
                            {
                                *last_tx = now;
                            }
                        }
                    }
                }
            }
            // Voice frames from the mp-voice thread, only to servers that negotiated VOICE.
            if (negotiated_caps & caps::VOICE) != 0 {
                while let Some(v) = crate::voice::take_outgoing() {
                    did_work = true;
                    if send_packet(&mut transport, &mut reliable, Payload::Voice(v), now, &queues).is_some() {
                        *last_tx = now;
                    }
                }
            }
        }

        // 3a. Secure handshake (protocol v5) before HELLO: Init until the server answers.
        if let Phase::Securing {
            started,
            ref mut next_init,
            ref hs,
        } = phase
        {
            if now.saturating_duration_since(started) >= cfg.connect_timeout {
                let secs = cfg.connect_timeout.as_secs().max(1);
                let reason = match hs.forged_replies() {
                    0 => format!(
                        "Secure connection timed out (no answer after {secs} s). The server may be offline, \
                         blocked by a firewall, or run a Vice Link older than {SECURE_SINCE}."
                    ),
                    n => format!(
                        "Could not connect securely: {n} answer(s) claiming to be the server failed verification. \
                         Someone may be tampering with the connection."
                    ),
                };
                disconnect_and_exit(reason, true);
                break;
            }
            if transport.is_ready() && now >= *next_init {
                did_work = true;
                transport.send_wire(None, &hs.init_packet(), &queues);
                *next_init = now + HELLO_RESEND_INTERVAL;
            }
        }
        if transport.keys_used_up {
            disconnect_and_exit("The secure session used up its keys. Join again.".into(), true);
            break;
        }

        // 3. Handshake HELLO transmissions while Connecting.
        if let Phase::Connecting {
            started,
            ref mut next_hello,
            nonce,
        } = phase
        {
            if now.saturating_duration_since(started) >= cfg.connect_timeout {
                let secs = cfg.connect_timeout.as_secs().max(1);
                disconnect_and_exit(
                    format!("Connection timed out (no response after {secs} s)."),
                    true,
                );
                break;
            }
            if transport.is_ready() && now >= *next_hello {
                did_work = true;
                let hello = Payload::Hello(Hello {
                    nonce,
                    mp_version: cfg.mp_version.clone(),
                    player_name: player_name.clone(),
                    caps: cfg.caps,
                    password: cfg.password.clone(),
                    host_key: cfg.host_key,
                });
                let _ = send_packet(&mut transport, &mut reliable, hello, now, &queues);
                *next_hello = now + HELLO_RESEND_INTERVAL;
            }
        }

        // 4. Receive inbound datagrams from UDP or WS transport.
        let mut terminal_disconnect: Option<String> = None;

        for _ in 0..128 {
            let maybe_datagram: Option<(Instant, Vec<u8>)> = match &mut transport.wire {
                Wire::Udp { sock, remote } => match sock.recv_from(&mut udp_buf) {
                    Ok((n, src)) => {
                        // Accept only packets from the server endpoint (allow unspecified/loopback match).
                        if src == *remote && n <= MAX_DATAGRAM_SIZE {
                            Some((Instant::now(), udp_buf[..n].to_vec()))
                        } else {
                            continue;
                        }
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => None,
                    Err(e) if e.kind() == ErrorKind::ConnectionReset => {
                        // Windows UDP WSAECONNRESET (ICMP port unreachable): ignore and let timeout handle it.
                        continue;
                    }
                    Err(_) => None,
                },
                Wire::Ws { rx, ready, .. } => match rx.try_recv() {
                    Ok(WsEvent::Connected) => {
                        *ready = true;
                        did_work = true;
                        if let Phase::Securing {
                            ref mut next_init, ..
                        } = phase
                        {
                            // Start the secure handshake right after the HTTP 101 upgrade.
                            *next_init = Instant::now();
                        }
                        continue;
                    }
                    Ok(WsEvent::Datagram { received_at, bytes }) => Some((received_at, bytes)),
                    Ok(WsEvent::Closed(reason)) => {
                        terminal_disconnect = Some(reason);
                        break;
                    }
                    Err(TryRecvError::Empty) => None,
                    Err(TryRecvError::Disconnected) => {
                        terminal_disconnect = Some("Tunnel transport closed.".to_owned());
                        break;
                    }
                },
            };

            let Some((rx_time, raw)) = maybe_datagram else {
                break;
            };
            did_work = true;
            queues.record_rx(raw.len());

            // Protocol v5: only sealed packets of our session are read; before the session exists
            // only the secure handshake listens.
            let raw = match transport.secure.as_mut() {
                Some(session) => match session.open(&raw) {
                    Ok(plain) => plain,
                    Err(_) => continue,
                },
                None => {
                    if let Phase::Securing { started, ref mut hs, .. } = phase {
                        match hs.on_datagram(&raw) {
                            ClientStep::Nothing => {}
                            ClientStep::Resend => {
                                transport.send_wire(None, &hs.init_packet(), &queues);
                            }
                            ClientStep::Refused(reason) => {
                                terminal_disconnect = Some(reason);
                                break;
                            }
                            ClientStep::Done { session, server_key } => {
                                match known_servers::check_listed(cfg.known_servers.as_deref(), &target, cfg.listed_key.as_ref(), &server_key) {
                                    Ok(note) => {
                                        // Server content (0.24.0): its cache sits beside the known-servers file.
                                        if let Some(dir) = cfg.known_servers.as_deref().and_then(std::path::Path::parent) {
                                            crate::content::set_dir(dir);
                                        }
                                        crate::content::on_secure(server_key.as_ref());
                                        if let (Some(log), Some(note)) = (logger.as_ref(), note) {
                                            log.info(format!("mp-net {}", crate::logger::mask_ips(&note)));
                                        }
                                        transport.secure = Some(session);
                                        phase = Phase::Connecting { started, next_hello: Instant::now(), nonce: next_nonce() };
                                    }
                                    Err(reason) => {
                                        terminal_disconnect = Some(reason);
                                        break;
                                    }
                                }
                            }
                        }
                    }
                    continue;
                }
            };

            let pkt = match Packet::decode(&raw) {
                Ok(p) => p,
                Err(DecodeError::VersionMismatch { found, expected }) => {
                    terminal_disconnect = Some(version_mismatch_message(expected, found));
                    break;
                }
                Err(_) => continue,
            };

            let rx_ms = now_ms_of(rx_time);

            match pkt.payload {
                Payload::Welcome(w) => {
                    if let Phase::Connecting { nonce, .. } = phase
                        && w.nonce == nonce
                    {
                        reliable.process_header(&pkt.header, rx_ms);
                        let info = WelcomeInfo::from(w);
                        if let Some(ref log) = logger {
                            log.important(format!(
                                "mp-net connected: id={} server='{}' host='{}' max={} caps={:#x}",
                                info.player_id, info.server_name, info.host_name, info.max_players, info.negotiated_caps
                            ));
                        }
                        let pid = info.player_id;
                        let tok = info.session_token;
                        let negotiated_caps = info.negotiated_caps;
                        queues
                            .inbound_events
                            .push_drop_oldest(NetEvent::Connected(info));

                        // Send an immediate Ping so RTT populates right away.
                        let pnonce = next_ping_nonce;
                        next_ping_nonce = next_ping_nonce.wrapping_add(1).max(1);
                        let ping_pkt = Payload::Ping(Ping {
                            client_time_ms: rx_ms as u32,
                            nonce: pnonce,
                        });
                        let _ = send_packet(&mut transport, &mut reliable, ping_pkt, rx_time, &queues);

                        phase = Phase::Connected {
                            player_id: pid,
                            session_token: tok,
                            negotiated_caps,
                            last_rx: rx_time,
                            last_tx: rx_time,
                            next_ping_at: rx_time + cfg.ping_interval,
                            pending_ping: Some((pnonce, rx_time)),
                        };
                    }
                }
                Payload::Refuse(refuse) => {
                    reliable.process_header(&pkt.header, rx_ms);
                    terminal_disconnect = Some(refuse.display_message().to_owned());
                    break;
                }
                Payload::Bye(bye) => {
                    if matches!(phase, Phase::Connected { .. }) {
                        reliable.process_header(&pkt.header, rx_ms);
                        terminal_disconnect = Some(bye_reason_text(bye.reason));
                        break;
                    }
                }
                Payload::Ping(ping) => {
                    if let Phase::Connected {
                        ref mut last_rx,
                        ref mut last_tx,
                        ..
                    } = phase
                    {
                        *last_rx = rx_time;
                        reliable.process_header(&pkt.header, rx_ms);
                        let ts = rx_ms as u32;
                        let pong = Payload::Pong(Pong {
                            client_time_ms: ping.client_time_ms,
                            server_rx_ms: ts,
                            server_tx_ms: ts,
                            nonce: ping.nonce,
                        });
                        if send_packet(&mut transport, &mut reliable, pong, rx_time, &queues).is_some()
                        {
                            *last_tx = rx_time;
                        }
                    }
                }
                Payload::Pong(pong) => {
                    if let Phase::Connected {
                        ref mut last_rx,
                        ref mut pending_ping,
                        ..
                    } = phase
                    {
                        *last_rx = rx_time;
                        reliable.process_header(&pkt.header, rx_ms);
                        if let Some((expected_nonce, _)) = *pending_ping
                            && expected_nonce == pong.nonce
                        {
                            *pending_ping = None;
                            let sample = pong.compute_sample(rx_ms as u32);
                            pings.on_answer(sample.rtt_ms);
                            // 0.19.1: while the game thread stands (pause menu, loading) one ping a
                            // second filled the event queue in ~4 min, and then real events (zone
                            // changes, chat, co-op) were dropped. Only the newest ping matters.
                            // Thanks to LimeColobus.
                            if queues.inbound_events.len() < INBOUND_EVENT_CAPACITY / 4 {
                                let _ = queues.inbound_events.try_push(NetEvent::RttUpdated {
                                    rtt_ms: sample.rtt_ms,
                                    clock_offset_ms: sample.clock_offset_ms,
                                });
                            }
                        }
                    }
                }
                Payload::AckOnly => {
                    if let Phase::Connected {
                        ref mut last_rx, ..
                    } = phase
                    {
                        *last_rx = rx_time;
                        reliable.process_header(&pkt.header, rx_ms);
                    }
                }
                Payload::ReliableEvents(msg) => {
                    if let Phase::Connected {
                        ref mut last_rx,
                        ref mut last_tx,
                        ..
                    } = phase
                    {
                        *last_rx = rx_time;
                        let delivered = reliable.on_receive(&pkt.header, &msg.events, rx_ms);
                        for ev in delivered {
                            // Server content (0.24.0): put together here, never queued for the game.
                            if let EventPayload::ContentChunk { hash, offset, total, data } = &ev.payload {
                                if ev.sender_id == 0 {
                                    crate::content::on_chunk(*hash, *offset, *total, data);
                                }
                                continue;
                            }
                            if let Some(sev) = decode_session_event(&ev) {
                                match sev {
                                    SessionEvent::PlayerJoined { player_id, name } => {
                                        let _ = queues.inbound_events.try_push(
                                            NetEvent::PlayerJoined { player_id, name },
                                        );
                                    }
                                    SessionEvent::PlayerLeft {
                                        player_id,
                                        name,
                                        reason,
                                    } => {
                                        let _ = queues.inbound_events.try_push(
                                            NetEvent::PlayerLeft {
                                                player_id,
                                                name,
                                                reason,
                                            },
                                        );
                                    }
                                    SessionEvent::RosterPart {
                                        generation,
                                        part,
                                        parts,
                                        entries,
                                    } => {
                                        if let Some(full) =
                                            roster_asm.push(generation, part, parts, entries)
                                        {
                                            let players: Vec<RosterPlayer> =
                                                full.into_iter().map(RosterPlayer::from).collect();
                                            let _ = queues
                                                .inbound_events
                                                .try_push(NetEvent::RosterUpdated(players));
                                        }
                                    }
                                    other => {
                                        // Co-op release/skip must work while our game (and its main tick) is paused.
                                        crate::coop::on_net_event(&other);
                                        let _ = queues.inbound_events.try_push(NetEvent::ServerNotice(other));
                                    }
                                }
                            } else {
                                let _ = queues
                                    .inbound_events
                                    .try_push(NetEvent::Message(InboundMsg::ReliableEvent(ev)));
                            }
                        }
                        // Acknowledge reliable events promptly so server stops retransmitting.
                        if let Some(ack_pkt) = reliable.poll_ack_packet(rx_ms)
                            && let Ok(bytes) = ack_pkt.encode()
                            && transport.send(&bytes, &queues)
                        {
                            *last_tx = rx_time;
                        }
                    }
                }
                // Relayed unreliable states: header.seq belongs to the remote player, NOT the
                // server's ReliableChannel, so do NOT pass header to `reliable.process_header`.
                Payload::PlayerState(msg) => {
                    if let Phase::Connected {
                        ref mut last_rx, ..
                    } = phase
                    {
                        *last_rx = rx_time;
                        crate::sync::markers::note_live_pos(msg.player_id, msg.state.pos);
                        queues.inbound_states.push_drop_oldest(InboundMsg::PlayerState {
                            seq: pkt.header.seq,
                            timestamp_ms: pkt.header.timestamp_ms,
                            msg,
                        });
                    }
                }
                // Far players in one packet (0.24.0): the server's own packet (its header goes to
                // the reliable channel like `AckOnly`), each state as if relayed on its own.
                Payload::FarStates(far) => {
                    if let Phase::Connected { ref mut last_rx, .. } = phase {
                        *last_rx = rx_time;
                        reliable.process_header(&pkt.header, rx_ms);
                        for st in far.states {
                            crate::sync::markers::note_live_pos(st.msg.player_id, st.msg.state.pos);
                            queues.inbound_states.push_drop_oldest(InboundMsg::PlayerState { seq: st.seq, timestamp_ms: st.timestamp_ms, msg: st.msg });
                        }
                    }
                }
                Payload::Voice(msg) => {
                    if let Phase::Connected { ref mut last_rx, .. } = phase {
                        *last_rx = rx_time;
                        crate::voice::on_incoming(&msg);
                    }
                }
                Payload::PlayerPose(msg) => {
                    if let Phase::Connected {
                        ref mut last_rx, ..
                    } = phase
                    {
                        *last_rx = rx_time;
                        queues.record_pose_rx(raw.len());
                        queues.inbound_states.push_drop_oldest(InboundMsg::PlayerPose {
                            seq: pkt.header.seq,
                            timestamp_ms: pkt.header.timestamp_ms,
                            msg,
                        });
                    }
                }
                Payload::VehicleState(state) => {
                    if let Phase::Connected {
                        ref mut last_rx, ..
                    } = phase
                    {
                        *last_rx = rx_time;
                        queues.inbound_states.push_drop_oldest(InboundMsg::VehicleState {
                            seq: pkt.header.seq,
                            timestamp_ms: pkt.header.timestamp_ms,
                            state,
                        });
                    }
                }
                Payload::EntityState(msg) => {
                    if let Phase::Connected {
                        ref mut last_rx, ..
                    } = phase
                    {
                        *last_rx = rx_time;
                        queues.inbound_states.push_drop_oldest(InboundMsg::EntityState {
                            seq: pkt.header.seq,
                            timestamp_ms: pkt.header.timestamp_ms,
                            msg,
                        });
                    }
                }
                Payload::EntityAdmitted(m) => {
                    if let Phase::Connected {
                        ref mut last_rx, ..
                    } = phase
                    {
                        *last_rx = rx_time;
                        reliable.process_header(&pkt.header, rx_ms);
                        let _ = queues
                            .inbound_events
                            .try_push(NetEvent::Message(InboundMsg::EntityAdmitted(m)));
                    }
                }
                Payload::EntityOwnerChange(m) => {
                    if let Phase::Connected {
                        ref mut last_rx, ..
                    } = phase
                    {
                        *last_rx = rx_time;
                        reliable.process_header(&pkt.header, rx_ms);
                        let _ = queues
                            .inbound_events
                            .try_push(NetEvent::Message(InboundMsg::EntityOwnerChange(m)));
                    }
                }
                Payload::EntityDespawn(m) => {
                    if let Phase::Connected {
                        ref mut last_rx, ..
                    } = phase
                    {
                        *last_rx = rx_time;
                        reliable.process_header(&pkt.header, rx_ms);
                        let _ = queues
                            .inbound_events
                            .try_push(NetEvent::Message(InboundMsg::EntityDespawn(m)));
                    }
                }
                Payload::EntityListDigest(m) => {
                    if let Phase::Connected {
                        ref mut last_rx, ..
                    } = phase
                    {
                        *last_rx = rx_time;
                        reliable.process_header(&pkt.header, rx_ms);
                        let _ = queues
                            .inbound_events
                            .try_push(NetEvent::Message(InboundMsg::EntityListDigest(m)));
                    }
                }
                // Client ignores client-only or unconnected query packets.
                Payload::Hello(_)
                | Payload::InfoRequest(_)
                | Payload::InfoResponse(_)
                | Payload::EntityAdmitRequest(_) => {}
            }
        }

        if let Some(reason) = terminal_disconnect {
            disconnect_and_exit(reason, true);
            break;
        }

        // 5. Periodic maintenance: reliable resends, delayed ACKs, client pings, lost-conn check.
        let now_after = Instant::now();
        if now_after >= next_maint {
            next_maint = now_after + MAINTENANCE_INTERVAL;
            if let Phase::Connected {
                last_rx,
                ref mut last_tx,
                ref mut next_ping_at,
                ref mut pending_ping,
                ..
            } = phase
            {
                if now_after.saturating_duration_since(last_rx) >= cfg.lost_timeout {
                    let secs = cfg.lost_timeout.as_secs().max(1);
                    disconnect_and_exit(
                        format!("Lost connection to server (no response for {secs} s)."),
                        true,
                    );
                    break;
                }

                let ms = now_ms_of(now_after);
                let resends = reliable.poll_send(ms);
                if !resends.is_empty() {
                    did_work = true;
                    for pkt in resends {
                        if let Ok(bytes) = pkt.encode()
                            && transport.send(&bytes, &queues)
                        {
                            *last_tx = now_after;
                        }
                    }
                }

                if now_after >= *next_ping_at {
                    did_work = true;
                    let pnonce = next_ping_nonce;
                    next_ping_nonce = next_ping_nonce.wrapping_add(1).max(1);
                    let ping = Payload::Ping(Ping {
                        client_time_ms: ms as u32,
                        nonce: pnonce,
                    });
                    if send_packet(&mut transport, &mut reliable, ping, now_after, &queues).is_some() {
                        *last_tx = now_after;
                        pings.on_sent(pending_ping.is_some());
                        *pending_ping = Some((pnonce, now_after));
                    }
                    *next_ping_at = now_after + cfg.ping_interval;
                    if now_after >= ping_log_at {
                        ping_log_at = now_after + PING_LOG_INTERVAL;
                        let line = pings.take_line();
                        if let Some(ref log) = logger {
                            log.info(line);
                        }
                    }
                }

                if reliable.needs_ack()
                    && now_after.saturating_duration_since(*last_tx) >= DELAYED_ACK_MAX
                    && let Some(ack_pkt) = reliable.poll_ack_packet(ms)
                    && let Ok(bytes) = ack_pkt.encode()
                    && transport.send(&bytes, &queues)
                {
                    did_work = true;
                    *last_tx = now_after;
                }
            }
        }

        if let (Some(prof), Some(t0)) = (profiler, iter_start)
            && did_work
        {
            let us = t0.elapsed().as_micros().min(u128::from(u32::MAX)) as u32;
            prof.record_net_worker_us(us);
        }

        if !did_work {
            queues.wait_briefly(NET_WAIT_SLICE);
        }
    }

    transport.shutdown();
}

/// A 0.20.0 server rejects a `PlayerHit` with a body part (the whole batch would never be
/// acked): only a server that negotiated [`caps::HIT_BONE`] gets one (0.21.0).
fn strip_unsupported(payload: &mut EventPayload, negotiated_caps: u32) {
    if let EventPayload::PlayerHit { bone, .. } = payload
        && negotiated_caps & caps::HIT_BONE == 0
    {
        *bone = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vicelink_mp_proto::{BoneRotation, pose_flag};
    use vicelink_mp_server::{Config as ServerConfig, start as start_server};

    #[test]
    fn the_mod_asks_for_races_when_it_joins_or_hosts() {
        // 0.24.0 shipped with the join and host paths asking for ALL_V3 only: races stayed off.
        for pose in [true, false] {
            assert_ne!(client_caps(pose) & caps::RACE, 0, "pose_sync={pose}");
            assert_ne!(client_caps(pose) & caps::TDM, 0, "pose_sync={pose}");
            assert_eq!(client_caps(pose) & caps::ALL_V3 & !caps::PED_POSE, caps::ALL_V3 & !caps::PED_POSE);
        }
        assert_eq!(client_caps(false) & caps::PED_POSE, 0);
        assert_eq!(NetConfig::default().caps, client_caps(true));
    }

    #[test]
    fn ping_window_counts_lost_and_round_trips() {
        let mut w = PingWindow::default();
        w.on_sent(false);
        w.on_answer(80);
        w.on_sent(false); // this one never comes back
        w.on_sent(true);
        w.on_answer(120);
        assert_eq!(w.take_line(), "[net] 30 s: pings 3 sent, 1 lost (no answer within 1 s), round trip min 80 avg 100 max 120 ms");
        assert_eq!(w.sent, 0, "fresh window");
    }

    #[test]
    fn hit_bone_goes_only_to_a_server_that_knows_it() {
        let hit = || EventPayload::PlayerHit { victim_id: 2, damage: 5, weapon_hash: 1, bone: 0x3314_F242 };
        let mut p = hit();
        strip_unsupported(&mut p, caps::ALL_V3);
        assert_eq!(p, hit());
        strip_unsupported(&mut p, caps::ALL_V3 & !caps::HIT_BONE);
        assert_eq!(p, EventPayload::PlayerHit { victim_id: 2, damage: 5, weapon_hash: 1, bone: 0 });
    }
    use std::sync::atomic::AtomicU16;

    #[test]
    fn npc_states_never_push_player_movement_out_of_the_queue() {
        let q = Arc::new(NetQueues::with_capacities(4, 4, 4, 4));
        let out = OutboundSender { queues: q.clone() };
        assert!(out.send_entity_state(EntityStateMsg { entries: Vec::new() }));
        assert!(out.send_player_state(PlayerState::default()));
        assert!(!out.send_entity_state(EntityStateMsg { entries: Vec::new() }), "half full: NPC state skipped");
        assert_eq!(q.outbound_states.len(), 2);
        assert_eq!(q.outbound_states.dropped_count(), 0, "nothing evicted");
    }

    static NET_TEST_PORT_CURSOR: AtomicU16 = AtomicU16::new(10);

    fn alloc_net_test_port() -> u16 {
        let Ok(base_s) = std::env::var("HANGAR_PORT_BASE") else {
            return 0;
        };
        let Ok(base) = base_s.parse::<u16>() else {
            return 0;
        };
        let count = std::env::var("HANGAR_PORT_COUNT")
            .ok()
            .and_then(|s| s.parse::<u16>().ok())
            .filter(|&c| c > 0)
            .unwrap_or(20);
        let offset = NET_TEST_PORT_CURSOR.fetch_add(1, Ordering::Relaxed) % count;
        base + offset
    }

    fn wait_connected(queues: &NetQueues, timeout: Duration) -> WelcomeInfo {
        let deadline = Instant::now() + timeout;
        let mut scratch = Vec::new();
        while Instant::now() < deadline {
            scratch.clear();
            queues.inbound_events.drain_into(&mut scratch, 32);
            for ev in scratch.drain(..) {
                if let NetEvent::Connected(info) = ev {
                    return info;
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("timed out waiting for NetEvent::Connected");
    }

    #[test]
    fn player_pose_queues_drop_oldest_without_blocking() {
        let queues = Arc::new(NetQueues::with_capacities(4, 4, 4, 4));
        let outbound = queues.outbound_sender();

        let t0 = Instant::now();
        for seq in 0..20u16 {
            let pose = PlayerPoseMsg {
                pose_seq: seq,
                sender_timestamp_ms: u32::from(seq) * 33,
                flags: pose_flag::DELTA,
                bones: vec![BoneRotation::new(seq % 64, [0.0, 0.0, 0.0, 1.0])],
                ..PlayerPoseMsg::default()
            };
            let no_drop = outbound.send_player_pose(pose);
            assert_eq!(no_drop, seq < 4);
        }
        assert!(t0.elapsed() < Duration::from_millis(50));
        assert_eq!(queues.outbound_states.len(), 4);
        assert_eq!(queues.outbound_states.dropped_count(), 16);

        let mut out_drained = Vec::with_capacity(8);
        queues.outbound_states.drain_into(&mut out_drained, 8);
        let out_seqs: Vec<u16> = out_drained
            .into_iter()
            .map(|s| match s {
                OutboundState::PlayerPose(p) => p.pose_seq,
                other => panic!("unexpected {other:?}"),
            })
            .collect();
        assert_eq!(out_seqs, vec![16, 17, 18, 19]);

        for seq in 0..20u16 {
            let evicted = queues.inbound_states.push_drop_oldest(InboundMsg::PlayerPose {
                seq,
                timestamp_ms: u32::from(seq) * 33,
                msg: PlayerPoseMsg {
                    player_id: 2,
                    pose_seq: seq,
                    ..PlayerPoseMsg::default()
                },
            });
            assert_eq!(evicted, seq >= 4);
        }
        assert_eq!(queues.inbound_states.len(), 4);
        assert_eq!(queues.inbound_states.dropped_count(), 16);

        let mut in_drained = Vec::with_capacity(8);
        queues.inbound_states.drain_into(&mut in_drained, 8);
        let in_seqs: Vec<u16> = in_drained
            .into_iter()
            .map(|m| match m {
                InboundMsg::PlayerPose { msg, .. } => msg.pose_seq,
                other => panic!("unexpected {other:?}"),
            })
            .collect();
        assert_eq!(in_seqs, vec![16, 17, 18, 19]);
    }

    #[test]
    fn player_pose_net_client_roundtrip_updates_profiler_counters() {
        let server = start_server(ServerConfig {
            name: "Net Pose Lab".into(),
            port: alloc_net_test_port(),
            max_players: 4,
            ..ServerConfig::default()
        })
        .expect("start mp-server");
        let target = JoinTarget::Udp {
            host: "127.0.0.1".into(),
            port: server.port(),
            display: format!("127.0.0.1:{}", server.port()),
        };

        let alice = NetClient::connect(target.clone(), "Alice".into(), NetConfig::default(), None, None)
            .expect("connect Alice");
        let bob = NetClient::connect(target, "Bob".into(), NetConfig::default(), None, None)
            .expect("connect Bob");

        let w_alice = wait_connected(alice.queues(), Duration::from_secs(2));
        let w_bob = wait_connected(bob.queues(), Duration::from_secs(2));
        assert_ne!(w_alice.negotiated_caps & caps::PED_POSE, 0);
        assert_ne!(w_bob.negotiated_caps & caps::PED_POSE, 0);

        let pose = PlayerPoseMsg {
            player_id: 0,
            pose_seq: 7,
            sender_timestamp_ms: 4242,
            model_hash: 0xFBF1_DAE4_1545_B75D,
            bone_set_id: 0x560,
            flags: pose_flag::KEYFRAME,
            bones: (0..155u16)
                .map(|i| BoneRotation::new(i, [0.0, 0.0, 0.0, 1.0]))
                .collect(),
            ..PlayerPoseMsg::default()
        };
        let expected_wire_bytes = pose.wire_packet_size() as u64;
        assert!(alice.outbound_sender().send_player_pose(pose));

        let mut received = None;
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut scratch = Vec::new();
        while Instant::now() < deadline && received.is_none() {
            scratch.clear();
            bob.queues().inbound_states.drain_into(&mut scratch, 32);
            for msg in scratch.drain(..) {
                if let InboundMsg::PlayerPose { msg: p, .. } = msg {
                    received = Some(p);
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        }

        let got = received.expect("Bob did not receive Alice's PlayerPose via mp-net");
        assert_eq!(got.player_id, w_alice.player_id);
        assert_eq!(got.pose_seq, 7);
        assert_eq!(got.sender_timestamp_ms, 4242);
        assert_eq!(got.bones.len(), 155);

        let alice_stats = alice.queues().stats_snapshot();
        assert_eq!(alice_stats.poses_out, 1);
        assert_eq!(alice_stats.pose_bytes_out, expected_wire_bytes);
        assert_eq!(alice_stats.poses_in, 0);

        let bob_stats = bob.queues().stats_snapshot();
        assert_eq!(bob_stats.poses_in, 1);
        assert_eq!(bob_stats.pose_bytes_in, expected_wire_bytes);
        assert_eq!(bob_stats.poses_out, 0);

        alice.leave();
        bob.leave();
        server.stop().unwrap();
    }

    #[test]
    fn player_pose_outbound_suppressed_when_server_lacks_ped_pose_cap() {
        let server = start_server(ServerConfig {
            name: "Legacy No-Pose Server".into(),
            port: alloc_net_test_port(),
            max_players: 4,
            server_caps: caps::ALL_V3 & !caps::PED_POSE,
            ..ServerConfig::default()
        })
        .expect("start legacy mp-server");
        let target = JoinTarget::Udp {
            host: "127.0.0.1".into(),
            port: server.port(),
            display: format!("127.0.0.1:{}", server.port()),
        };

        let alice = NetClient::connect(target, "Alice".into(), NetConfig::default(), None, None)
            .expect("connect Alice");
        let w_alice = wait_connected(alice.queues(), Duration::from_secs(2));
        assert_eq!(w_alice.negotiated_caps & caps::PED_POSE, 0);

        assert!(alice.outbound_sender().send_player_pose(PlayerPoseMsg {
            pose_seq: 1,
            flags: pose_flag::KEYFRAME,
            bones: vec![BoneRotation::new(0, [0.0, 0.0, 0.0, 1.0])],
            ..PlayerPoseMsg::default()
        }));
        std::thread::sleep(Duration::from_millis(50));

        let stats = alice.queues().stats_snapshot();
        assert_eq!(stats.poses_out, 0, "must not transmit PlayerPose without PED_POSE cap");
        assert_eq!(stats.pose_bytes_out, 0);

        alice.leave();
        server.stop().unwrap();
    }
}
