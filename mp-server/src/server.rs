// SPDX-License-Identifier: GPL-3.0-or-later
//! Pure protocol v3 session state machine (`Server`) with zero socket dependencies.
//!
//! All state transitions take an explicit `now: Instant` and return outbound `(SocketAddr, Vec<u8>)`
//! datagrams, making the core server logic deterministic and straightforward to test both in-memory
//! and behind real UDP / WebSocket transports.

use std::collections::{BTreeMap, HashMap};
use std::hash::{BuildHasher, RandomState};
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use vicelink_mp_proto::{
    Bye, ByeReason, DecodeError, EntityAdmitted, EntityStateMsg, EventPayload, Header, Hello,
    InfoRequest, InfoResponse, MAX_PACKET_SIZE, MAX_REASON_BYTES, MP_VERSION, STATUS_REQUEST_BYTES, ServerStatus, encode_info_within, PROTO_VERSION, Packet, PacketType,
    Payload, PedLooksState, Ping, PlayerPoseMsg, PlayerState, PlayerStateMsg, Pong, Refuse,
    RefuseReason, ReliableChannel, ReliableEventsMsg, VehicleLooksState, VehicleState, Welcome,
    WorldState, caps, math::vec3_dist, seq_newer, version_mismatch_message, wflag,
};

use crate::config::{Config, POSE_FAR_NEAREST, POSE_RANK_REFRESH, PoseRelayTier, sanitize_player_name, truncate_utf8};
use crate::registry::EntityRegistry;

mod commands;
mod content; // files for players by hash (0.24.0, `caps::CONTENT`)
mod control; // restart, shutdown, cancel, mods, save, backup, status (0.20.0)

/// Password check whose time does not depend on where the two first differ.
pub(crate) fn same_secret(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let diff = a.iter().zip(b.iter()).fold(a.len() ^ b.len(), |d, (x, y)| d | usize::from(x ^ y));
    diff == 0
}

/// [`same_secret`] for fixed-size keys.
fn same_key(a: &[u8; 32], b: &[u8; 32]) -> bool {
    a.iter().zip(b).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0
}
mod accounts; // server accounts (0.20.0, `server_accounts`)
mod audit;
mod bans;
mod calls; // phone calls (0.25.0)
mod duel;
mod economy;
mod gate; // server rules and the join gate (0.20.0)
mod guard;
mod moderation; // mute, invisible, spectate, /pinfo, /rules (0.20.0 console tabs)
mod npc;
mod park; // parked cars (0.21.0, `caps::VEHICLE_PARK`)
mod numbers;
mod query_limit; // browser queries per IP (0.20.0)
mod staff;
mod script_hooks; // owner scripts (Phase 7): every hook below is one `scripts_*` call
mod resource_hooks; // SixM-style Luau resources (docs/MODDING.md): the `res_*` calls
mod weapon_names;
mod dimension; // parts of the world for races (0.21.0)
mod race; // races (0.21.0)
mod tdm; // Team Deathmatch (0.25.0)
#[cfg(test)]
mod testkit;
pub use bans::{BanEntry, Bans, parse_duration};
pub use commands::{CONSOLE_ID, CONSOLE_SERVER_COMMANDS, EXIT_RESTART, ExitKind, RestartCountdown, StopKind};
pub use staff::staff_key;
use crate::session_events::{
    RosterEntry, encode_player_joined, encode_player_left, encode_roster_events,
};

/// An outbound datagram addressed to either a real UDP peer or a synthetic `127.0.2.x` WS peer.
pub type Datagram = (SocketAddr, Vec<u8>);

/// Minimum interval between version-mismatch refusal packets to the same address.
const REFUSAL_COOLDOWN: Duration = Duration::from_millis(250);
/// How often the diagnostics summaries (refused hits, pose crowd limit) are logged.
const DIAG_EVERY: Duration = Duration::from_secs(60);

/// The event's kind for the log ("PlayerHit", "Chat", ...): the name `Debug` prints first.
fn event_kind(p: &EventPayload) -> String {
    let d = format!("{p:?}");
    d.split([' ', '{', '(']).next().unwrap_or("?").to_owned()
}
/// Hard cap on cached [`VehicleLooksState`] entries kept by the server for late joiners.
const MAX_CACHED_VEHICLE_LOOKS: usize = 2 * crate::config::MAX_PLAYERS_LIMIT as usize; // Phase 5: two cars per player at 200

/// Public server metadata snapshot returned by [`Server::info`] and [`crate::ServerHandle::info`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerInfo {
    pub name: String,
    pub host_name: String,
    pub players: u8,
    pub max_players: u8,
    pub mp_version: String,
    pub proto_version: u8,
    pub public: bool,
    pub uses_tunnel: bool,
    /// Co-op server (0.17.0): shown as "Co-op" in the server list.
    pub coop: bool,
    /// Joining needs the password (`private` or a join `password`; live after `password`).
    pub password: bool,
    pub port: u16,
    pub ws_port: Option<u16>,
    pub tunnel_url: Option<String>,
}

/// Per-(sender -> recipient) pose relay timestamps for distance-tiered rate limiting.
#[derive(Clone, Copy, Debug)]
struct PoseRelayRecord {
    last_sent_at: Instant,
    last_keyframe_at: Option<Instant>,
}

/// Connected client state tracked by [`Server`].
#[derive(Clone, Debug)]
pub struct Client {
    pub id: u16,
    pub session_token: u32,
    pub hello_nonce: u32,
    /// Proved with [`Config::host_key`] in its HELLO that it is the in-game host (owner).
    pub is_host: bool,
    pub name: String,
    pub addr: SocketAddr,
    pub caps: u32,
    pub joined: Instant,
    pub last_rx: Instant,
    pub last_player_seq: Option<u16>,
    pub last_pose_seq: Option<u16>,
    last_pose_relay: HashMap<u16, PoseRelayRecord>,
    /// Nearest posing players to this client (ids, nearest first, at most
    /// [`crate::config::POSE_FAR_NEAREST`]) and when the list was built: the pose crowd limit.
    pose_nearest: (Option<Instant>, Vec<u16>),
    /// When a player state (key = sender id) or vehicle state (key = `1 << 32 | net_id`) was last
    /// relayed to this client, for the distance-tiered rate ([`crate::config::StateRelayTiers`]).
    last_state_relay: HashMap<u64, Instant>,
    /// Last `VehicleState` header per car: `(seq, timestamp_ms)`.
    pub last_vehicle_seq: HashMap<u32, (u16, u32)>,
    pub last_state: Option<PlayerState>,
    /// Latest versioned [`PedLooksState`] received from this client, replayed to late joiners.
    pub last_looks: Option<PedLooksState>,
    /// Friend id this client announced (`FriendId`), replayed to late joiners.
    pub friend_id: Option<u64>,
    /// Since when this player's states show a story character (Jason/Lucia); `None` = an MP one.
    pub story_since: Option<Instant>,
    /// Co-op: the story character (Jason/Lucia model) this player holds (two may share one).
    pub story_claim: Option<u64>,
    /// Co-op: what this player's game last said: (on a story mission, in a cutscene, mission hash).
    pub coop_story: (bool, bool, u32),
    /// Co-op: the other story character this player's save can switch to now (the game's
    /// partner character hash; `Some(0)` = only one, e.g. chapter 1 has only Jason).
    pub coop_partner: Option<u32>,
    /// Co-op: the last cutscene (its number in the mission) this player reached, the last one
    /// the server let play for them, and whether they voted to skip the current one.
    pub coop_scene: u32,
    pub coop_released: u32,
    pub coop_skip: bool,
    /// Co-op: this player's vote for a lock-on option (control hash) and its order.
    pub coop_choice: Option<(u32, u64)>,
    /// `/login` succeeded this session (0.5.0).
    pub is_admin: bool,
    /// Wrong `/login` passwords so far.
    pub login_failures: u8,
    /// Fluxer name the list service vouched for through `/auth` (0.5.0).
    pub account: Option<String>,
    /// Account id behind [`Self::account`] (`fluxer:<sub>`): what is saved under, not the name (0.20.0).
    pub account_id: Option<String>,
    /// SHA-256 of the account's picture at the list service (0.25.0), checked to be 64 hex digits.
    pub avatar: Option<String>,
    /// This player's number on this server and the key it is kept under ([`numbers`]).
    pub number: Option<u32>,
    pub number_key: Option<String>,
    /// When this player last used `/report` (0.20.0, one a minute).
    pub last_report: Option<Instant>,
    /// Held at the join gate (0.20.0): not signed in or not agreed to the rules yet; nothing
    /// they send reaches the world ([`gate`]).
    pub hold: Option<gate::Hold>,
    /// Rules version agreed to on this visit (kept in `players.txt` once the key is known).
    pub rules_agreed: Option<String>,
    pub reliable: ReliableChannel,
    pub needs_reliable_ack: bool,
    /// Smoothed round-trip time in milliseconds (`0` until first sample).
    pub ping_ms: u16,
    srtt_ms: Option<f64>,
    pending_ping: Option<(u32, Instant)>,
    next_ping_at: Instant,
    pub packets_rx: u64,
    /// Money, saved weapons and attachments (0.14.0).
    pub econ: economy::PlayerEcon,
    /// Staff tools: invisible, kills/deaths, report badge (0.20.0).
    pub tools: moderation::ClientTools,
    /// Part of the world this player is in ([`dimension::WORLD`] unless racing, 0.21.0).
    pub dimension: u32,
    /// Sent to a spot by the server (0.24.0, the plan's sync context): until a state arrives near
    /// it, or the time runs out, the states still on their way from the old spot are dropped (not
    /// kept, not relayed), so nobody sees the player jump back.
    pub fence: Option<([f32; 3], Instant)>,
    /// The `seq` and `timestamp_ms` of the state in `last_state` (for [`PacketType::FarStates`]).
    pub last_state_stamp: (u16, u32),
    /// When `last_state` came (0.24.0, for script areas: an old pose proves nothing).
    pub last_state_at: Option<Instant>,
    /// Far players (0.24.0): when they last went out to this player, and the `seq` of each one sent.
    pub far_sent: (Option<Instant>, HashMap<u16, u16>),
    /// Where this player's camera is while it is far from their body ([`caps::CAMERA_POS`]).
    pub cam: Option<[f32; 3]>,
    /// Files this player's mod asked for (0.24.0, [`caps::CONTENT`]).
    pub downloads: content::Downloads,
    /// 0.26.0: reads the newer events (tyres, locks, jacks, action counts); older players never get them.
    pub layer: bool,
}

/// Street car states go only to players this near the car (0.24.0).
pub const TRAFFIC_RELAY_M: f32 = 500.0;

impl Client {
    pub fn pos(&self) -> Option<[f32; 3]> {
        self.last_state.map(|s| s.pos)
    }

    /// How far this player sees `p` from: the nearer of their body and their camera (0.24.0).
    pub fn view_dist(&self, p: [f32; 3]) -> Option<f32> {
        let body = self.pos().map(|b| vec3_dist(p, b));
        match (body, self.cam.map(|c| vec3_dist(p, c))) {
            (Some(b), Some(c)) => Some(b.min(c)),
            (b, c) => b.or(c),
        }
    }

    /// A state at `pos` from this player: false while a teleport fence drops it. Arriving near
    /// the spot (or the fence running out) lifts the fence.
    pub fn past_fence(&mut self, pos: [f32; 3], now: Instant) -> bool {
        let Some((to, until)) = self.fence else { return true };
        let near = ((pos[0] - to[0]).powi(2) + (pos[1] - to[1]).powi(2)).sqrt() <= FENCE_ARRIVED_M;
        if near || now >= until {
            self.fence = None;
            return true;
        }
        false
    }
}

/// A teleported player has arrived when a state comes this near the spot (flat distance: the
/// game puts them on the ground or a roof).
pub const FENCE_ARRIVED_M: f32 = 60.0;
/// One game minute of the scripts' clock (the game's own pace).
pub const SCRIPT_MINUTE: Duration = Duration::from_millis(2000);
/// How often the scripts' clock goes out again, so every game keeps the same time.
pub const SCRIPT_WORLD_EVERY: Duration = Duration::from_secs(30);

/// Players farther than this from an observer with [`caps::FAR_STATES`] reach it only in the
/// once-a-second [`PacketType::FarStates`] (0.24.0). Beyond the mod's body range (600 m), so
/// these players are map blips there and need nothing more.
pub const FAR_BATCH_M: f32 = 650.0;
/// How often each observer gets its far players.
pub const FAR_BATCH_EVERY: Duration = Duration::from_millis(1000);

/// The longest the old spot's states are dropped after a teleport (a teleport the game refused).
pub const FENCE_FOR: Duration = Duration::from_secs(3);

/// Deterministic GotTwoApples MP v3 session server.
pub struct Server {
    pub cfg: Config,
    pub clients: Vec<Client>,
    pub registry: EntityRegistry,
    /// Co-op: order of lock-on option votes (a tie goes to the first).
    pub coop_choice_seq: u64,
    /// Co-op (0.20.0): who plays whom as last sent, and the players who got that list.
    coop_picks: (Vec<(u16, u8, String)>, Vec<u16>),
    pub started: Instant,
    next_player_id: u16,
    next_ping_nonce: u32,
    roster_generation: u32,
    next_roster_at: Instant,
    refused_at: HashMap<SocketAddr, Instant>,
    ws_port: Option<u16>,
    tunnel_url: Option<String>,
    /// Last reliable `World` event received from the session host, sent to late joiners.
    last_world: Option<(u16, WorldState)>,
    /// The clock and weather scripts set (0.24.0, a dedicated server only), and when: it moves on
    /// one game minute every [`SCRIPT_MINUTE`] unless frozen.
    script_world: Option<(crate::resources::ScriptWorld, Instant)>,
    /// When the script clock last went out to everyone.
    script_world_sent: Option<Instant>,
    /// Latest versioned [`VehicleLooksState`] per vehicle `net_id`, keyed by `net_id` with
    /// `(owner_id, state)`, replayed to late joiners that negotiate [`caps::VEHICLE_LOOKS`].
    vehicle_looks: HashMap<u32, (u16, VehicleLooksState)>,
    /// Current driver of each vehicle `net_id` and when its last `VehicleState` arrived.
    vehicle_owners: HashMap<u32, (u16, Instant)>,
    /// Parked cars (0.21.0), kept for late joiners.
    parked: park::ParkedCars,
    /// Bans (`bans.txt`; v2 with time, reason and account in 0.20.0).
    pub bans: Bans,
    /// Staff roles (`staff.txt`), staff actions (`audit.txt`), reports (`reports.txt`), 0.20.0.
    staff: staff::StaffBook,
    audit_log: audit::AuditLog,
    reports: audit::Reports,
    /// Wrong join and `/login` passwords per IP and name (memory only, 0.20.0).
    join_tries: guard::TryGuard,
    login_tries: guard::TryGuard,
    /// Server accounts (0.20.0): the accounts, their hashing workers, wrong passwords and
    /// registrations per address.
    accounts: accounts::AccountBook,
    acct_work: accounts::AccountWork,
    acct_tries: guard::TryGuard,
    register_tries: guard::TryGuard,
    /// Server rules (`rules.txt`, 0.20.0).
    rules: gate::Rules,
    /// `/auth` checks running on their own threads: `(player id, name at ask time, result)`.
    account_checks: commands::AccountChecks,
    /// Console replies and the update countdown (`commands.rs`).
    ops: commands::Ops,
    /// Open `/tp` asks: target id → (who asked, when).
    teleport_asks: HashMap<u16, (u16, Instant)>,
    /// Muted players by key ([`moderation`]), until when (memory only).
    mutes: HashMap<String, Instant>,
    /// 1v1 duels and their invites (0.7.0).
    duels: duel::Duels,
    /// Races, their invitations and saved tracks (0.21.0, `races.txt`).
    races: race::Races,
    tdm: tdm::Tdm,
    calls: calls::Calls,
    /// Shared NPC zones (0.8.0, `npc_sync`).
    zones: npc::Zones,
    /// Money, saved weapons and dropped weapons (0.14.0, `economy.txt`).
    economy: economy::Economy,
    /// Diagnostics (0.20.3): refused PvP hits since `.0` by (attacker, victim, why), logged every
    /// [`DIAG_EVERY`] (one-way damage reports).
    hit_refusals: (Option<Instant>, BTreeMap<(u16, u16, &'static str), u32>),
    /// Events each player sent, by kind, over [`DIAG_EVERY`] (0.22.0: a two-player report could
    /// not be read from the server log before).
    event_counts: (Option<Instant>, BTreeMap<(u16, String), u32>),
    /// Diagnostics (0.20.3): pose relays the crowd limit slowed, and the most posers one viewer
    /// had in its nearest list, since `.0`.
    pose_crowd: (Option<Instant>, u64, usize),
    /// Player numbers on this server (0.20.0, `players.txt`).
    players: numbers::PlayerBook,
    /// Owner scripts (`scripts/*.wasm`, docs/SCRIPTING.md).
    scripts: crate::scripts::ScriptHost,
    /// SixM-style resources (`resources/<name>/resource.toml`, docs/MODDING.md).
    resources: crate::resources::ResourceHost,
    /// Console lines resources asked for with `execute`, run a few a tick.
    res_console_queue: Vec<String>,
    /// Browser queries answered per IP and per second (0.20.0).
    info_limit: query_limit::QueryLimit,
}

/// Time a player may stay a story character (Jason/Lucia) while `require_character` is on.
pub const STORY_CHARACTER_GRACE: Duration = Duration::from_secs(120);
const STORY_MODELS: [u64; 2] = [0x6B13_B6B4_3F95_9856, 0xFBF1_DAE4_1545_B75D];

/// A vehicle may change driver only after its owner sent no state for this long. Kept below the
/// client's `TAKEOVER_OWNER_SILENCE` (350 ms) so a takeover the client allows is never refused.
const VEHICLE_TAKEOVER_SILENCE: Duration = Duration::from_millis(300);
/// While the owner's own `PlayerState` still shows them in the driver seat, the car changes hands
/// only after this much silence: a tunnel stall (gaps up to 1.6 s) no longer hands it to someone
/// else and back (ping-pong).
const VEHICLE_OWNER_LOST: Duration = Duration::from_secs(3);

/// Voice volume at `dist` metres: 255 up to 4 m, `(1 - t)^2` falloff, `None` past `range`.
pub fn voice_gain(dist: f32, range: f32) -> Option<u8> {
    if !dist.is_finite() || dist > range {
        return None;
    }
    let t = ((dist - 4.0) / (range - 4.0).max(1.0)).clamp(0.0, 1.0);
    let g = ((1.0 - t) * (1.0 - t) * 255.0).round() as u8;
    (g > 0).then_some(g)
}

impl Server {
    /// Creates a new protocol v3 server instance using `cfg` and start clock `now`.
    pub fn new(mut cfg: Config, now: Instant) -> Self {
        cfg.cap_coop_players();
        let next_roster_at = now + cfg.roster_interval;
        let bans = Bans::load(cfg.bans_file.clone());
        if !bans.is_empty() {
            cfg.logger.info(format!("{} ban entries loaded", bans.len()));
        }
        let economy = economy::Economy::new(cfg.economy_file.clone());
        if economy.ledger.len() > 0 {
            cfg.logger.info(format!("[economy] {} saved players loaded", economy.ledger.len()));
        }
        let players = numbers::PlayerBook::load(cfg.players_file.clone());
        if players.len() > 0 {
            cfg.logger.info(format!("[players] {} numbered players loaded", players.len()));
        }
        let staff = staff::StaffBook::load(cfg.staff_file.clone());
        if staff.len() > 0 || !cfg.owners.is_empty() {
            cfg.logger.info(format!("[staff] {} owners in the settings, {} staff members loaded", cfg.owners.len(), staff.len()));
        }
        if staff.bad_lines > 0 {
            cfg.logger.warn(format!("[staff] {} lines of staff.txt could not be read (skipped)", staff.bad_lines));
        }
        if !cfg.keys_by_account() && (staff.iter().next().is_some() || !cfg.owners.is_empty()) {
            cfg.logger.warn("[staff] this server checks no accounts: staff are known by name only, so their role counts only after /login with the admin password");
        }
        let accounts = accounts::AccountBook::load(cfg.accounts_file.clone());
        if cfg.server_accounts {
            cfg.logger.info(format!("[accounts] server accounts on ({:?}): {} accounts loaded", cfg.account_approval, accounts.len()));
        }
        if accounts.bad_lines > 0 {
            cfg.logger.warn(format!("[accounts] {} lines of server_accounts.txt could not be read (skipped)", accounts.bad_lines));
        }
        let (rules, rules_note) = gate::Rules::load(cfg.rules_file.clone());
        if let Some(n) = rules_note {
            cfg.logger.warn(format!("[gate] {n}"));
        }
        if !rules.is_empty() {
            cfg.logger.info(format!("[gate] server rules: {} lines, version {}", rules.text().lines().count(), rules.version()));
        }
        let scripts = crate::scripts::ScriptHost::new(cfg.scripts_dir.clone(), cfg.scripts.clone(), cfg.logger.clone(), now);
        let mut resources = crate::resources::ResourceHost::new(cfg.resources_dir.clone(), cfg.resources_dir.as_ref().map(|d| d.with_file_name("data").join("db")), cfg.logger.clone());
        resources.start_all();
        Self {
            scripts,
            resources,
            res_console_queue: Vec::new(),
            staff,
            audit_log: audit::AuditLog::load(cfg.audit_file.clone()),
            reports: audit::Reports::load(cfg.reports_file.clone()),
            join_tries: guard::TryGuard::default(),
            login_tries: guard::TryGuard::default(),
            accounts,
            acct_work: accounts::AccountWork::default(),
            acct_tries: guard::TryGuard::default(),
            register_tries: guard::TryGuard::default(),
            rules,
            economy,
            hit_refusals: (None, BTreeMap::new()),
            event_counts: (None, BTreeMap::new()),
            pose_crowd: (None, 0, 0),
            players,
            bans,
            account_checks: commands::AccountChecks::default(),
            ops: commands::Ops::default(),
            teleport_asks: HashMap::new(),
            mutes: HashMap::new(),
            duels: duel::Duels::default(),
            races: race::Races::new(cfg.races_file.clone()),
            tdm: tdm::Tdm::new(cfg.tdm_maps_file.clone()),
            calls: calls::Calls::default(),
            zones: npc::Zones::default(),
            cfg,
            clients: Vec::new(),
            registry: EntityRegistry::new(),
            coop_choice_seq: 0,
            coop_picks: (Vec::new(), Vec::new()),
            started: now,
            next_player_id: 0,
            next_ping_nonce: 1,
            roster_generation: 0,
            next_roster_at,
            refused_at: HashMap::new(),
            ws_port: None,
            tunnel_url: None,
            last_world: None,
            script_world: None,
            script_world_sent: None,
            vehicle_looks: HashMap::new(),
            vehicle_owners: HashMap::new(),
            parked: park::ParkedCars::default(),
            info_limit: query_limit::QueryLimit::default(),
        }
    }

    /// Updates transport runtime metadata (bound UDP port, loopback WS port, active tunnel URL).
    pub fn set_transport_meta(&mut self, port: u16, ws_port: Option<u16>, tunnel_url: Option<String>) {
        self.cfg.port = port;
        self.ws_port = ws_port;
        self.tunnel_url = tunnel_url;
    }

    /// Server monotonic clock in milliseconds (`u64` for [`ReliableChannel`]).
    #[inline]
    pub fn server_time_ms_u64(&self, now: Instant) -> u64 {
        now.saturating_duration_since(self.started).as_millis() as u64
    }

    /// Server monotonic clock in milliseconds (`u32`, wrapping, for wire headers).
    #[inline]
    pub fn server_time_ms(&self, now: Instant) -> u32 {
        self.server_time_ms_u64(now) as u32
    }

    /// Effective host name: configured `cfg.host_name` if non-empty, else the first connected player.
    pub fn host_name(&self) -> String {
        if let Some(ref configured) = self.cfg.host_name {
            let trimmed = configured.trim();
            if !trimmed.is_empty() {
                return truncate_utf8(trimmed, vicelink_mp_proto::MAX_NAME_BYTES);
            }
        }
        self.clients
            .iter()
            .min_by_key(|c| c.joined)
            .map(|c| c.name.clone())
            .unwrap_or_default()
    }

    /// Connected player ID of the effective session host, if currently connected. An in-game
    /// host's server knows its host only by key (0.20.0): never by name or join order, which
    /// anyone can copy.
    pub fn host_player_id(&self) -> Option<u16> {
        if self.cfg.host_key.is_some() {
            return self.clients.iter().find(|c| c.is_host).map(|c| c.id);
        }
        if let Some(ref configured) = self.cfg.host_name {
            let trimmed = configured.trim();
            if !trimmed.is_empty() {
                let target = truncate_utf8(trimmed, vicelink_mp_proto::MAX_NAME_BYTES);
                return self
                    .clients
                    .iter()
                    .find(|c| c.name.eq_ignore_ascii_case(&target))
                    .map(|c| c.id);
            }
        }
        self.clients
            .iter()
            .min_by_key(|c| c.joined)
            .map(|c| c.id)
    }

    /// Whether this server is configured/running in Cloudflare Tunnel mode.
    #[inline]
    pub fn uses_tunnel(&self) -> bool {
        self.cfg.tunnel || self.tunnel_url.is_some()
    }

    /// Returns a snapshot of the server's public metadata.
    pub fn info(&self) -> ServerInfo {
        ServerInfo {
            name: self.cfg.name.clone(),
            host_name: self.host_name(),
            players: self.clients.len().min(255) as u8,
            max_players: self.cfg.max_players,
            mp_version: MP_VERSION.to_owned(),
            proto_version: PROTO_VERSION,
            public: self.cfg.public,
            uses_tunnel: self.uses_tunnel(),
            coop: self.cfg.coop,
            password: self.cfg.needs_password(),
            port: self.cfg.port,
            ws_port: self.ws_port,
            tunnel_url: self.tunnel_url.clone(),
        }
    }

    /// Returns the current sorted roster `(id, name, ping_ms)`.
    pub fn roster(&self) -> Vec<RosterEntry> {
        let mut entries: Vec<RosterEntry> = self
            .clients
            .iter()
            .map(|c| RosterEntry {
                player_id: c.id,
                name: c.name.clone(),
                ping_ms: c.ping_ms,
            })
            .collect();
        entries.sort_by_key(|e| e.player_id);
        entries
    }

    pub fn client(&self, id: u16) -> Option<&Client> {
        self.clients.iter().find(|c| c.id == id)
    }

    pub fn client_by_addr(&self, addr: SocketAddr) -> Option<usize> {
        self.clients.iter().position(|c| c.addr == addr)
    }

    fn alloc_player_id(&mut self) -> u16 {
        loop {
            self.next_player_id = self.next_player_id.wrapping_add(1);
            if self.next_player_id != 0 && !self.clients.iter().any(|c| c.id == self.next_player_id)
            {
                return self.next_player_id;
            }
        }
    }

    fn alloc_session_token(&mut self) -> u32 {
        loop {
            // Each RandomState gets fresh OS-seeded SipHash keys, so the output cannot be predicted.
            let x = RandomState::new().hash_one(self.clients.len()) as u32;
            if x != 0 && !self.clients.iter().any(|c| c.session_token == x) {
                return x;
            }
        }
    }

    fn alloc_ping_nonce(&mut self) -> u32 {
        let n = self.next_ping_nonce;
        self.next_ping_nonce = self.next_ping_nonce.wrapping_add(1).max(1);
        n
    }

    fn unique_name(&self, raw: &str) -> String {
        let base = sanitize_player_name(raw);
        if !self.clients.iter().any(|c| c.name.eq_ignore_ascii_case(&base)) {
            return base;
        }
        for n in 2u32..=9999 {
            let suffix = format!(" ({n})");
            let prefix = truncate_utf8(
                &base,
                vicelink_mp_proto::MAX_NAME_BYTES.saturating_sub(suffix.len()),
            );
            let candidate = format!("{prefix}{suffix}");
            if !self
                .clients
                .iter()
                .any(|c| c.name.eq_ignore_ascii_case(&candidate))
            {
                return candidate;
            }
        }
        base
    }

    /// Processes one incoming datagram from `src` and returns all outbound datagrams to send
    /// immediately (never delaying `PlayerState` or `VehicleState` for a periodic tick).
    pub fn on_datagram(&mut self, src: SocketAddr, buf: &[u8], now: Instant) -> Vec<Datagram> {
        let pkt = match Packet::decode(buf) {
            Ok(p) => p,
            Err(DecodeError::VersionMismatch { found, expected }) => {
                return self.refuse_wire_version(src, found, expected, now);
            }
            Err(err) => {
                self.cfg.logger.debug(format!("Ignoring malformed packet from {src}: {err}"));
                return Vec::new();
            }
        };

        let header = pkt.header;
        // Held at the join gate: their world traffic keeps the session alive and acks the
        // reliable channel, and goes no further.
        if matches!(
            pkt.payload,
            Payload::PlayerState(_)
                | Payload::PlayerPose(_)
                | Payload::Voice(_)
                | Payload::VehicleState(_)
                | Payload::EntityAdmitRequest(_)
                | Payload::EntityState(_)
                | Payload::EntityDespawn(_)
        ) && let Some(idx) = self.client_by_addr(src)
            && self.held(idx)
        {
            let now_ms = self.server_time_ms_u64(now);
            let c = &mut self.clients[idx];
            c.last_rx = now;
            c.packets_rx += 1;
            c.reliable.process_header(&header, now_ms);
            return Vec::new();
        }
        match pkt.payload {
            Payload::InfoRequest(req) => self.on_info_request(src, req, now),
            Payload::Hello(hello) => self.on_hello(src, header, hello, now),
            Payload::Ping(ping) => self.on_ping(src, header, ping, now),
            Payload::Pong(pong) => {
                self.on_pong(src, header, pong, now);
                Vec::new()
            }
            Payload::Bye(bye) => self.on_bye(src, header, bye, now),
            Payload::PlayerState(msg) => self.on_player_state(src, header, msg, now),
            Payload::PlayerPose(msg) => self.on_player_pose(src, header, msg, now),
            Payload::Voice(msg) => self.on_voice(src, header, msg, now),
            Payload::VehicleState(vstate) => self.on_vehicle_state(src, header, vstate, now),
            Payload::ReliableEvents(msg) => self.on_reliable_events(src, header, msg, now),
            Payload::AckOnly => {
                self.on_ack_only(src, header, now);
                Vec::new()
            }
            Payload::EntityAdmitRequest(req) => self.on_entity_admit_request(src, header, req, now),
            Payload::EntityState(msg) => self.on_entity_state(src, header, msg, now),
            Payload::EntityDespawn(d) => self.on_client_entity_despawn(src, header, d, now),
            // Server-to-client packets ignored if received from a client.
            Payload::Welcome(_)
            | Payload::Refuse(_)
            | Payload::InfoResponse(_)
            | Payload::EntityAdmitted(_)
            | Payload::EntityOwnerChange(_)
            | Payload::EntityListDigest(_)
            | Payload::FarStates(_) => Vec::new(),
        }
    }

    fn refuse_wire_version(
        &mut self,
        src: SocketAddr,
        found: u8,
        expected: u8,
        now: Instant,
    ) -> Vec<Datagram> {
        if let Some(&last) = self.refused_at.get(&src)
            && now.saturating_duration_since(last) < REFUSAL_COOLDOWN
        {
            return Vec::new();
        }
        self.refused_at.insert(src, now);
        // Worded for the client who reads it: "ours" is theirs here.
        let msg = truncate_utf8(&version_mismatch_message(found, expected), MAX_REASON_BYTES);
        self.cfg
            .logger
            .warn(format!("[{}] Rejected {src} due to protocol version mismatch (found v{found}, expected v{expected}).", vicelink_diag::codes::NET_VERSION)); // diag: code
        let pkt = Packet::new(
            0,
            0,
            0,
            self.server_time_ms(now),
            Payload::Refuse(Refuse { reason: RefuseReason::VersionMismatch, message: msg }),
        );
        match pkt.encode() {
            Ok(bytes) => vec![(src, bytes)],
            Err(_) => Vec::new(),
        }
    }

    fn refuse_simple(
        &self,
        src: SocketAddr,
        reason: RefuseReason,
        message: String,
        now: Instant,
    ) -> Vec<Datagram> {
        // diag: the code goes to the player's notice and into the run summary.
        let code = vicelink_diag::codes::for_refusal(reason as u8);
        self.cfg.logger.tally(|t| t.bump(&format!("refused: {code} {reason:?}")));
        let message = format!("{} [{code}]", if message.is_empty() { reason.default_message() } else { &message });
        let pkt = Packet::new(
            0,
            0,
            0,
            self.server_time_ms(now),
            Payload::Refuse(Refuse {
                reason,
                message: truncate_utf8(&message, MAX_REASON_BYTES),
            }),
        );
        match pkt.encode() {
            Ok(bytes) => vec![(src, bytes)],
            Err(_) => Vec::new(),
        }
    }

    /// A browser query: the plain answer, or with [`ServerStatus`] for a status query (never
    /// longer than that query). Rate-limited per IP; over the limit the query goes unanswered.
    fn on_info_request(&mut self, src: SocketAddr, req: InfoRequest, now: Instant) -> Vec<Datagram> {
        if !self.info_limit.allow(src, now) {
            self.cfg.logger.tally(|t| t.bump("browser query over the rate limit"));
            return Vec::new();
        }
        let status = req.status.then(|| ServerStatus {
            password: self.cfg.needs_password(),
            pvp: self.pvp_enabled(),
            coop: self.cfg.coop,
            shared_people: self.cfg.npc_sync || self.cfg.coop,
            uptime_s: u32::try_from(now.saturating_duration_since(self.started).as_secs()).unwrap_or(u32::MAX),
            player_names: self.clients.iter().filter(|c| !c.tools.invisible).map(|c| truncate_utf8(&c.name, vicelink_mp_proto::MAX_NAME_BYTES)).collect(),
        });
        let resp = InfoResponse {
            nonce: req.nonce,
            server_name: self.cfg.name.clone(),
            host_name: self.host_name(),
            players: self.clients.len().min(255) as u8,
            max_players: self.cfg.max_players,
            mp_version: MP_VERSION.to_owned(),
            public: self.cfg.public,
            uses_tunnel: self.uses_tunnel(),
            status,
        };
        let max = if req.status { STATUS_REQUEST_BYTES } else { MAX_PACKET_SIZE };
        encode_info_within(self.server_time_ms(now), resp, max).map(|b| vec![(src, b)]).unwrap_or_default()
    }

    fn mp_version_compatible(&self, client_ver: &str) -> bool {
        if self.cfg.strict_mp_version {
            return client_ver == MP_VERSION;
        }
        if client_ver.is_empty() || client_ver == MP_VERSION {
            return true;
        }
        let our_major = MP_VERSION.split('.').next();
        let their_major = client_ver.split('.').next();
        our_major.is_some() && our_major == their_major
    }

    fn on_hello(
        &mut self,
        src: SocketAddr,
        header: Header,
        hello: Hello,
        now: Instant,
    ) -> Vec<Datagram> {
        if !self.mp_version_compatible(&hello.mp_version) {
            let msg = update_message(&hello.mp_version, MP_VERSION);
            self.cfg.logger.warn(format!("[{}] Refused {src}: {msg}", vicelink_diag::codes::NET_VERSION)); // diag: code
            return self.refuse_simple(src, RefuseReason::VersionMismatch, msg, now);
        }

        if (hello.caps & self.cfg.required_caps) != self.cfg.required_caps {
            let msg = format!(
                "Capability mismatch: client 0x{:08x} lacks required 0x{:08x}.",
                hello.caps, self.cfg.required_caps
            );
            self.cfg.logger.warn(format!("[{}] Refused {src}: {msg}", vicelink_diag::codes::NET_VERSION)); // diag: code
            return self.refuse_simple(src, RefuseReason::VersionMismatch, msg, now);
        }

        if self.cfg.needs_password() {
            let keys = guard::try_keys(src.ip(), &sanitize_player_name(&hello.player_name));
            if let Some(wait) = self.join_tries.locked(&keys, now) {
                let msg = format!("Too many wrong passwords: try again in {}", guard::wait_text(wait));
                self.cfg.logger.warn(format!("[{}] Refused {src} ('{}'): locked out after wrong passwords", vicelink_diag::codes::NET_PASSWORD, hello.player_name)); // diag: code
                return self.refuse_simple(src, RefuseReason::PasswordInvalid, msg, now);
            }
            // `private` with no password set can't start; refuse everyone if it happens anyway.
            if self.cfg.password.is_empty() || !same_secret(&hello.password, &self.cfg.password) {
                let msg = if hello.password.is_empty() {
                    "This server needs a password (Join page -> Password).".to_owned()
                } else {
                    RefuseReason::PasswordInvalid.default_message().to_owned()
                };
                self.cfg.logger.warn(format!("[{}] Refused {src} ('{}'): wrong or missing password", vicelink_diag::codes::NET_PASSWORD, hello.player_name)); // diag: code
                // A missing password is a forgotten one, not a guess.
                if !hello.password.is_empty() && self.join_tries.fail(&keys, now) {
                    self.cfg.logger.warn(format!(
                        "[security] {} wrong join passwords from <ip> as '{}': that address and name wait {}",
                        guard::MAX_TRIES,
                        hello.player_name,
                        guard::wait_text(guard::LOCKOUT)
                    ));
                }
                return self.refuse_simple(src, RefuseReason::PasswordInvalid, msg, now);
            }
            self.join_tries.success(&keys);
        }

        // In-game host key (0.20.0): only our own host's client has it; anything else that sends
        // one is refused, never silently made a normal player.
        let is_host = match hello.host_key {
            None => false,
            Some(k) if self.cfg.host_key.is_some_and(|h| same_key(&h.0, &k)) => true,
            Some(_) => {
                self.cfg.logger.warn(format!("[security] Refused {src} ('{}'): host key mismatch", hello.player_name));
                return self.refuse_simple(src, RefuseReason::Unknown, "host key mismatch".into(), now);
            }
        };

        let name_key = format!("name:{}", sanitize_player_name(&hello.player_name).to_lowercase());
        if let Some(ban) = self.bans.find(&[&name_key], Some(src.ip()), crate::logging::unix_now()) {
            self.cfg.logger.warn(format!("[{}] Refused {src} ('{}'): ban #{} {}", vicelink_diag::codes::NET_BANNED, hello.player_name, ban.id, ban.how_long())); // diag: code
            return self.refuse_simple(src, RefuseReason::Banned, ban.refusal(), now);
        }

        let now_ms = self.server_time_ms_u64(now);

        // Idempotent resend of HELLO (e.g. WELCOME was dropped).
        if let Some(idx) = self
            .clients
            .iter()
            .position(|c| c.addr == src && c.hello_nonce == hello.nonce)
        {
            self.clients[idx].last_rx = now;
            self.clients[idx].reliable.process_header(&header, now_ms);
            return self.encode_welcome_for(idx, now).into_iter().collect();
        }

        let mut out = Vec::new();

        // Same endpoint reconnecting with a new nonce: replace prior session cleanly.
        if let Some(old_idx) = self.client_by_addr(src) {
            out.extend(self.remove_client(old_idx, ByeReason::Leaving, now));
        }

        if self.clients.len() >= usize::from(self.cfg.max_players) {
            self.cfg
                .logger
                .info(format!("[{}] Refused {src} ({}): server full.", vicelink_diag::codes::NET_FULL, hello.player_name)); // diag: code
            out.extend(self.refuse_simple(src, RefuseReason::ServerFull, String::new(), now));
            return out;
        }

        let id = self.alloc_player_id();
        let session_token = self.alloc_session_token();
        let name = self.unique_name(&hello.player_name);
        let npc_mask = (if self.cfg.npc_sync || self.cfg.coop { u32::MAX } else { !caps::NPC_SYNC }) & if self.cfg.coop { u32::MAX } else { !caps::COOP };
        let negotiated_caps = hello.caps & self.cfg.server_caps & npc_mask;
        if !is_host && let Some(msg) = self.gate_refusal(negotiated_caps) {
            self.cfg.logger.warn(format!("[{}] Refused {src} ('{}'): {msg}", vicelink_diag::codes::NET_VERSION, hello.player_name)); // diag: code
            out.extend(self.refuse_simple(src, RefuseReason::VersionMismatch, msg, now));
            return out;
        }

        let mut reliable = ReliableChannel::new();
        reliable.process_header(&header, now_ms);

        let existing_players: Vec<(u16, String)> =
            self.clients.iter().map(|c| (c.id, c.name.clone())).collect();
        let existing_looks: Vec<(u16, PedLooksState)> = self
            .clients
            .iter()
            .filter_map(|c| c.last_looks.clone().map(|l| (c.id, l)))
            .collect();
        let existing_mods: Vec<(u16, u32, Vec<u32>)> =
            self.clients.iter().flat_map(|c| c.econ.mods.iter().map(move |(w, k)| (c.id, *w, k.clone()))).collect();
        let existing_friend_ids: Vec<(u16, u64)> =
            self.clients.iter().filter_map(|c| c.friend_id.map(|f| (c.id, f))).collect();
        let mut existing_veh_looks: Vec<(u16, VehicleLooksState)> = self
            .vehicle_looks
            .values()
            .filter(|(owner, _)| self.clients.iter().any(|c| c.id == *owner))
            .cloned()
            .collect();
        existing_veh_looks.sort_by_key(|(owner, l)| (*owner, l.net_id));
        let existing_parked = self.parked.all();

        self.clients.push(Client {
            id,
            session_token,
            hello_nonce: hello.nonce,
            is_host,
            name: name.clone(),
            addr: src,
            caps: negotiated_caps,
            joined: now,
            last_rx: now,
            last_player_seq: None,
            last_pose_seq: None,
            last_pose_relay: HashMap::new(),
            pose_nearest: (None, Vec::new()),
            last_state_relay: HashMap::new(),
            last_vehicle_seq: HashMap::new(),
            last_state: None,
            last_looks: None,
            friend_id: None,
            story_since: None,
            story_claim: None,
            coop_story: (false, false, 0),
            coop_partner: None,
            coop_scene: 0,
            coop_released: 0,
            coop_skip: false,
            coop_choice: None,
            is_admin: false,
            login_failures: 0,
            account: None,
            account_id: None,
            avatar: None,
            number: None,
            number_key: None,
            last_report: None,
            hold: None,
            rules_agreed: None,
            reliable,
            needs_reliable_ack: false,
            ping_ms: 0,
            srtt_ms: None,
            pending_ping: None,
            next_ping_at: now + self.cfg.ping_interval,
            packets_rx: 1,
            econ: economy::PlayerEcon::default(),
            tools: moderation::ClientTools::default(),
            dimension: dimension::WORLD,
            fence: None,
            last_state_stamp: (0, 0),
            last_state_at: None,
            far_sent: (None, HashMap::new()),
            cam: None,
            downloads: Default::default(),
            layer: vicelink_mp_proto::layer::version_reads_layer(&hello.mp_version),
        });
        let new_idx = self.clients.len() - 1;

        self.cfg.logger.info(format!(
            "Player '{name}' (id={id}) joined from {src} ({}/{} players). version={} pvp_support={} caps={:#x}",
            self.clients.len(),
            self.cfg.max_players,
            hello.mp_version,
            negotiated_caps & caps::PVP != 0,
            negotiated_caps
        ));
        let players_now = self.clients.len(); // diag: run summary
        self.cfg.logger.tally(|t| { t.player(&name); t.players_now(players_now); t.bump("joined"); }); // diag

        if let Some(d) = self.encode_welcome_for(new_idx, now) {
            out.push(d);
        }
        if self.clients[new_idx].layer {
            self.clients[new_idx].reliable.enqueue(0, vicelink_mp_proto::layer::server_ok());
        }

        // Send an immediate RTT probe to the new client.
        if let Some(d) = self.send_ping_to(new_idx, now) {
            out.push(d);
        }

        // Broadcast PlayerJoined for the newcomer to every other connected client.
        let join_ev = encode_player_joined(id, &name);
        for i in 0..self.clients.len() {
            if i == new_idx {
                continue;
            }
            self.clients[i].reliable.enqueue(0, join_ev.clone());
            out.extend(self.flush_reliable_for(i, now));
        }

        // Inform the newly joined client of players already in the session, followed by the
        // host's cached world time/weather state (after existing players so the newcomer's roster
        // already resolves the host's player_id when the World event arrives).
        let mut flush_new = false;
        if !existing_players.is_empty() {
            for (pid, pname) in existing_players {
                self.clients[new_idx]
                    .reliable
                    .enqueue(0, encode_player_joined(pid, &pname));
            }
            flush_new = true;
        }
        if let Some(world) = self.script_world_now(now) {
            self.clients[new_idx].reliable.enqueue(0, EventPayload::World(world));
            flush_new = true;
        } else {
            if let Some((host_id, world)) = self.last_world
                && host_id != id
                && self.host_player_id() == Some(host_id)
            {
                let world = self.with_server_pvp(world);
                self.clients[new_idx].reliable.enqueue(host_id, EventPayload::World(world));
                flush_new = true;
            }
            if self.server_owns_pvp() {
                // PvP only (no clock or weather in it): from the server, so every game, the
                // player host's included, takes it and nobody's own setting.
                let flags = if self.cfg.players_hurt_each_other { wflag::PVP } else { 0 };
                self.clients[new_idx].reliable.enqueue(0, EventPayload::World(WorldState { hour: 0, minute: 0, weather: -1, flags }));
                flush_new = true;
            }
        }
        if (negotiated_caps & caps::PED_LOOKS) != 0 {
            for (pid, looks) in existing_looks {
                self.clients[new_idx]
                    .reliable
                    .enqueue(pid, EventPayload::PedLooks(looks));
                flush_new = true;
            }
        }
        if (negotiated_caps & caps::SERVER_EXTRAS) != 0 {
            self.clients[new_idx].reliable.enqueue(0, crate::session_events::encode_free_tools(self.cfg.free_tools));
            flush_new = true;
        }
        if (negotiated_caps & caps::SERVER_EXTRAS) != 0 && !self.cfg.spawn_points.is_empty() {
            self.clients[new_idx]
                .reliable
                .enqueue(0, crate::session_events::encode_spawn_points(&self.cfg.spawn_points));
            flush_new = true;
        }
        if (negotiated_caps & caps::FRIENDS) != 0 {
            for (pid, id) in existing_friend_ids {
                self.clients[new_idx].reliable.enqueue(pid, EventPayload::FriendId { id });
                flush_new = true;
            }
        }
        if (negotiated_caps & caps::VEHICLE_LOOKS) != 0 {
            for (owner_id, vlooks) in existing_veh_looks {
                self.clients[new_idx]
                    .reliable
                    .enqueue(owner_id, EventPayload::VehicleLooks(vlooks));
                flush_new = true;
            }
        }
        if (negotiated_caps & caps::VEHICLE_PARK) != 0 {
            for (owner_id, state) in existing_parked {
                self.clients[new_idx].reliable.enqueue(owner_id, EventPayload::VehicleParked(state));
                flush_new = true;
            }
        }
        if (negotiated_caps & caps::ECONOMY) != 0 {
            for (pid, weapon, keys) in existing_mods {
                self.clients[new_idx].reliable.enqueue(pid, EventPayload::WeaponMods { weapon, keys });
                flush_new = true;
            }
        }
        // Players racing elsewhere (0.21.0 zones): out of sight both ways, still in the list.
        out.extend(self.hide_other_dimensions(new_idx, now));
        if flush_new {
            out.extend(self.flush_reliable_for(new_idx, now));
        }
        out.extend(self.econ_attach(id, now));
        out.extend(self.number_attach(id, now));
        out.extend(self.race_on_join(id, now));
        out.extend(self.send_role(id, now));
        out.extend(self.gate_next(id, now));
        out.extend(self.scripts_on_join(id, now));
        out.extend(self.res_on_join(id, now));

        out
    }

    fn encode_welcome_for(&mut self, idx: usize, now: Instant) -> Option<Datagram> {
        let now_ms = self.server_time_ms_u64(now);
        let host_name = self.host_name();
        let c = &mut self.clients[idx];
        let header = c.reliable.build_header(PacketType::Welcome, now_ms);
        c.needs_reliable_ack = false;
        let welcome = Welcome {
            nonce: c.hello_nonce,
            session_token: c.session_token,
            player_id: c.id,
            server_name: self.cfg.name.clone(),
            host_player_name: host_name,
            max_players: self.cfg.max_players,
            player_tick_hz: self.cfg.player_tick_hz,
            vehicle_tick_hz: self.cfg.vehicle_tick_hz,
            traffic_tick_hz: self.cfg.traffic_tick_hz,
            server_time_ms: now_ms as u32,
            caps: c.caps,
        };
        let pkt = Packet { header, payload: Payload::Welcome(welcome) };
        pkt.encode().ok().map(|b| (c.addr, b))
    }

    fn send_ping_to(&mut self, idx: usize, now: Instant) -> Option<Datagram> {
        let nonce = self.alloc_ping_nonce();
        let now_ms = self.server_time_ms_u64(now);
        let ping_interval = self.cfg.ping_interval;
        let c = &mut self.clients[idx];
        c.pending_ping = Some((nonce, now));
        c.next_ping_at = now + ping_interval;
        let header = c.reliable.build_header(PacketType::Ping, now_ms);
        c.needs_reliable_ack = false;
        let pkt = Packet {
            header,
            payload: Payload::Ping(Ping { client_time_ms: now_ms as u32, nonce }),
        };
        pkt.encode().ok().map(|b| (c.addr, b))
    }

    fn on_ping(&mut self, src: SocketAddr, header: Header, ping: Ping, now: Instant) -> Vec<Datagram> {
        let now_ms = self.server_time_ms_u64(now);
        let rx_ts = now_ms as u32;
        if let Some(idx) = self.client_by_addr(src) {
            let c = &mut self.clients[idx];
            c.last_rx = now;
            c.packets_rx += 1;
            c.reliable.process_header(&header, now_ms);
            Self::sync_reliable_rtt(c);
            let out_hdr = c.reliable.build_header(PacketType::Pong, now_ms);
            c.needs_reliable_ack = false;
            let pkt = Packet {
                header: out_hdr,
                payload: Payload::Pong(Pong {
                    client_time_ms: ping.client_time_ms,
                    server_rx_ms: rx_ts,
                    server_tx_ms: rx_ts,
                    nonce: ping.nonce,
                }),
            };
            return pkt.encode().ok().map(|b| (src, b)).into_iter().collect();
        }
        // Unconnected ping probe: still answer cleanly so latency tools work.
        let pkt = Packet::new(
            0,
            0,
            0,
            rx_ts,
            Payload::Pong(Pong {
                client_time_ms: ping.client_time_ms,
                server_rx_ms: rx_ts,
                server_tx_ms: rx_ts,
                nonce: ping.nonce,
            }),
        );
        pkt.encode().ok().map(|b| (src, b)).into_iter().collect()
    }

    fn on_pong(&mut self, src: SocketAddr, header: Header, pong: Pong, now: Instant) {
        let Some(idx) = self.client_by_addr(src) else { return };
        let now_ms = self.server_time_ms_u64(now);
        let c = &mut self.clients[idx];
        c.last_rx = now;
        c.packets_rx += 1;
        c.reliable.process_header(&header, now_ms);
        if let Some((expected_nonce, sent_at)) = c.pending_ping
            && expected_nonce == pong.nonce
        {
            c.pending_ping = None;
            let sample_ms = now.saturating_duration_since(sent_at).as_secs_f64() * 1000.0;
            let next_srtt = match c.srtt_ms {
                None => sample_ms,
                Some(prev) => 0.75 * prev + 0.25 * sample_ms,
            };
            c.srtt_ms = Some(next_srtt);
            c.ping_ms = next_srtt.round().clamp(0.0, f64::from(u16::MAX)) as u16;
        } else {
            Self::sync_reliable_rtt(c);
        }
    }

    fn sync_reliable_rtt(c: &mut Client) {
        if c.srtt_ms.is_none()
            && let Some(srtt) = c.reliable.srtt_ms()
        {
            c.ping_ms = srtt.round().clamp(0.0, f64::from(u16::MAX)) as u16;
        }
    }

    fn on_bye(&mut self, src: SocketAddr, header: Header, bye: Bye, now: Instant) -> Vec<Datagram> {
        // Only the player's own endpoint may end its session; a token alone is not enough.
        let Some(idx) = self.client_by_addr(src) else { return Vec::new() };
        if bye.session_token != 0 && self.clients[idx].session_token != bye.session_token {
            return Vec::new();
        }
        let now_ms = self.server_time_ms_u64(now);
        self.clients[idx].reliable.process_header(&header, now_ms);
        self.remove_client(idx, bye.reason, now)
    }

    fn on_ack_only(&mut self, src: SocketAddr, header: Header, now: Instant) {
        let Some(idx) = self.client_by_addr(src) else { return };
        let now_ms = self.server_time_ms_u64(now);
        let c = &mut self.clients[idx];
        c.last_rx = now;
        c.packets_rx += 1;
        c.reliable.process_header(&header, now_ms);
        Self::sync_reliable_rtt(c);
    }

    /// Immediately relays a `PlayerState` to every other permitted client, preserving the
    /// sender's `header.seq` and `header.timestamp_ms` verbatim.
    fn on_player_state(
        &mut self,
        src: SocketAddr,
        header: Header,
        mut msg: PlayerStateMsg,
        now: Instant,
    ) -> Vec<Datagram> {
        let Some(idx) = self.client_by_addr(src) else { return Vec::new() };
        let now_ms = self.server_time_ms_u64(now);
        let urgent;
        let sender_id = {
            let c = &mut self.clients[idx];
            c.last_rx = now;
            c.packets_rx += 1;
            c.reliable.process_header(&header, now_ms);
            Self::sync_reliable_rtt(c);
            if c.last_player_seq.is_some_and(|last| !seq_newer(header.seq, last)) {
                return Vec::new();
            }
            c.last_player_seq = Some(header.seq);
            if !c.past_fence(msg.state.pos, now) {
                return Vec::new();
            }
            // A new action (state, car, seat, model) reaches far observers at once, not on their next slot.
            urgent = c.last_state.is_none_or(|p| {
                (p.state_id, p.vehicle_net_id, p.seat, p.model_hash)
                    != (msg.state.state_id, msg.state.vehicle_net_id, msg.state.seat, msg.state.model_hash)
            });
            c.last_state = Some(msg.state);
            c.last_state_at = Some(now);
            c.last_state_stamp = (header.seq, header.timestamp_ms);
            if STORY_MODELS.contains(&msg.state.model_hash) {
                c.story_since.get_or_insert(now);
            } else if msg.state.model_hash != 0 {
                c.story_since = None;
            }
            c.id
        };
        let mut out = if self.cfg.coop { self.coop_story_claim(idx, msg.state.model_hash, now) } else { Vec::new() };
        if self.cfg.require_character
            && !self.cfg.coop
            && self.clients[idx].story_since.is_some_and(|t| now.saturating_duration_since(t) >= STORY_CHARACTER_GRACE)
        {
            self.cfg.logger.warn(format!("Kicking player {sender_id}: still a story character (Jason/Lucia) after {STORY_CHARACTER_GRACE:?}"));
            return self.kick(sender_id, Some("Choose a character (Profile) to play on this server"), now);
        }

        msg.player_id = sender_id;
        let relay_pkt = Packet {
            header: Header::new(
                PacketType::PlayerState,
                header.seq,
                0,
                0,
                header.timestamp_ms,
            ),
            payload: Payload::PlayerState(msg),
        };
        let Ok(base_bytes) = relay_pkt.encode() else {
            return out;
        };

        out.extend(self.relay_state_bytes(sender_id, msg.state.pos, &base_bytes, u64::from(sender_id), urgent, now));
        out
    }

    /// Co-op: who plays Jason or Lucia. 0.19.1: two players may play the same one (chapter 1
    /// has only Jason, and each save needs its own Jason to go on): nobody is kicked or made to
    /// change body. The second one is told once, and pointed to the free one if their save can
    /// switch. Thanks to LimeColobus.
    fn coop_story_claim(&mut self, idx: usize, model: u64, now: Instant) -> Vec<Datagram> {
        if model == 0 {
            return Vec::new();
        }
        let id = self.clients[idx].id;
        if !STORY_MODELS.contains(&model) {
            if let Some(old) = self.clients[idx].story_claim.take() {
                self.cfg.logger.info(format!("[coop] {} let go of story character {old:#x}", self.clients[idx].name));
            }
            return Vec::new();
        }
        if self.clients[idx].story_claim == Some(model) {
            return Vec::new();
        }
        self.clients[idx].story_claim = Some(model);
        let who = if model == STORY_MODELS[0] { "Lucia" } else { "Jason" };
        let name = self.clients[idx].name.clone();
        let holder = self.clients.iter().find(|c| c.id != id && c.story_claim == Some(model)).map(|c| c.name.clone());
        // On a story mission the story may switch this player: not worth a message.
        let Some(holder) = holder.filter(|_| !self.clients[idx].coop_story.0) else {
            self.cfg.logger.info(format!("[coop] {name} plays {who}"));
            return Vec::new();
        };
        let other = if model == STORY_MODELS[0] { STORY_MODELS[1] } else { STORY_MODELS[0] };
        let other_who = if other == STORY_MODELS[0] { "Lucia" } else { "Jason" };
        let other_free = !self.clients.iter().any(|c| c.id != id && c.story_claim == Some(other));
        let can_switch = other_free && self.clients[idx].coop_partner.is_some_and(|p| p != 0);
        self.cfg.logger.info(format!("[coop] {name} plays {who} too (shared with {holder})"));
        let line = if can_switch {
            format!("{holder} plays {who} too: you both play {who}. You can switch to {other_who} with the character wheel.")
        } else {
            format!("{holder} plays {who} too: you both play {who}.")
        };
        self.tell(id, &line, now)
    }

    /// Relays one voice frame to every `VOICE` peer within `voice_range_m`, with the volume set
    /// from distance (full up to 4 m, then falling off as a square to silence at the range).
    /// Peers whose position is not known yet don't get it.
    fn on_voice(&mut self, src: SocketAddr, header: Header, mut msg: vicelink_mp_proto::voice::VoiceMsg, now: Instant) -> Vec<Datagram> {
        let Some(idx) = self.client_by_addr(src) else { return Vec::new() };
        let now_ms = self.server_time_ms_u64(now);
        let (sender_id, sender_pos) = {
            let c = &mut self.clients[idx];
            c.last_rx = now;
            c.packets_rx += 1;
            c.reliable.process_header(&header, now_ms);
            if (c.caps & caps::VOICE) == 0 {
                return Vec::new();
            }
            (c.id, c.pos())
        };
        let range = self.cfg.voice_range_m;
        let sender_zone = self.dimension_of(sender_id);
        // On a phone call (0.25.0) the other one hears it at full volume from anywhere.
        let partner = self.call_partner(sender_id);
        let spos = sender_pos.filter(|_| range > 0.0);
        if spos.is_none() && partner.is_none() {
            return Vec::new();
        }
        msg.player_id = sender_id;
        let mut out = Vec::new();
        for other in &self.clients {
            if other.id == sender_id || (other.caps & caps::VOICE) == 0 {
                continue;
            }
            let near = || {
                let s = spos?;
                (other.dimension == sender_zone).then_some(())?;
                other.pos().and_then(|p| voice_gain(vec3_dist(s, p), range))
            };
            let Some(gain) = (if partner == Some(other.id) { Some(255) } else { near() }) else { continue };
            msg.gain = gain;
            let (ack, ack_bits) = other.reliable.ack_state();
            let pkt = Packet { header: Header::new(PacketType::Voice, header.seq, ack, ack_bits, header.timestamp_ms), payload: Payload::Voice(msg.clone()) };
            if let Ok(bytes) = pkt.encode() {
                out.push((other.addr, bytes));
            }
        }
        out
    }

    /// Ids of the posing players nearest to client `i` (at `rpos`) within `far_m`, nearest first,
    /// at most [`POSE_FAR_NEAREST`].
    fn nearest_posers(&self, i: usize, rpos: [f32; 3], far_m: f32) -> Vec<u16> {
        let mut near: Vec<(f32, u16)> = self
            .clients
            .iter()
            .enumerate()
            .filter(|&(j, c)| j != i && c.dimension == self.clients[i].dimension && (c.caps & caps::PED_POSE) != 0 && !self.is_invisible(c.id))
            .filter_map(|(_, c)| Some((vec3_dist(c.pos()?, rpos), c.id)))
            .filter(|&(d, _)| d <= far_m)
            .collect();
        near.sort_by(|a, b| a.0.total_cmp(&b.0));
        near.truncate(POSE_FAR_NEAREST);
        near.into_iter().map(|(_, id)| id).collect()
    }

    /// Immediately relays a `PlayerPose` (unreliable, latest-wins) only to peers that negotiated
    /// [`caps::PED_POSE`], rate-tiered by distance (`30 / 15 / 10 / 0 Hz` at `25 / 60 / 120 m`)
    /// using the positions tracked from `PlayerState`. Optional clothing rotations are preserved
    /// at close range (`<= 25 m`) and stripped beyond `25 m`.
    fn on_player_pose(
        &mut self,
        src: SocketAddr,
        header: Header,
        mut msg: PlayerPoseMsg,
        now: Instant,
    ) -> Vec<Datagram> {
        let Some(idx) = self.client_by_addr(src) else { return Vec::new() };
        let now_ms = self.server_time_ms_u64(now);
        let (sender_id, sender_pos) = {
            let c = &mut self.clients[idx];
            c.last_rx = now;
            c.packets_rx += 1;
            c.reliable.process_header(&header, now_ms);
            Self::sync_reliable_rtt(c);
            if (c.caps & caps::PED_POSE) == 0 {
                return Vec::new();
            }
            if c.last_pose_seq.is_some_and(|last| !seq_newer(msg.pose_seq, last)) {
                return Vec::new();
            }
            c.last_pose_seq = Some(msg.pose_seq);
            (c.id, c.pos())
        };

        msg.player_id = sender_id;
        let is_keyframe = msg.is_keyframe();
        let has_clothing = msg.has_clothing();
        let tiers = self.cfg.pose_tiers;

        // Decide which recipients receive this pose (and whether clothing should be stripped).
        let mut targets: Vec<(usize, bool)> =
            Vec::with_capacity(self.clients.len().saturating_sub(1));
        let hidden = self.is_invisible(sender_id);
        for i in 0..self.clients.len() {
            if hidden {
                break;
            }
            if self.clients[i].id == sender_id || self.clients[i].dimension != self.dimension_of(sender_id) {
                continue;
            }
            // Capability isolation: old clients without PED_POSE never receive packet type 19.
            if (self.clients[i].caps & caps::PED_POSE) == 0 {
                continue;
            }
            let rpos = self.clients[i].pos();
            if let Some(spos) = sender_pos
                && !self.cfg.should_relay(sender_id, self.clients[i].id, spos, rpos)
            {
                continue;
            }
            let tier = match (sender_pos, rpos) {
                (Some(spos), Some(rpos)) => {
                    if self.clients[i].pose_nearest.0.is_none_or(|t| now.saturating_duration_since(t) >= POSE_RANK_REFRESH) {
                        let list = self.nearest_posers(i, rpos, tiers.far_m);
                        self.clients[i].pose_nearest = (Some(now), list);
                    }
                    let list = &self.clients[i].pose_nearest.1;
                    // A sender missing from a list with room is new since the last rebuild: next in line.
                    let rank = list.iter().position(|&id| id == sender_id).or((list.len() < POSE_FAR_NEAREST).then_some(list.len()));
                    let by_distance = tiers.classify(vec3_dist(spos, rpos));
                    let capped = by_distance.crowd_capped(rank);
                    let busiest = self.clients[i].pose_nearest.1.len();
                    let pc = &mut self.pose_crowd;
                    pc.0.get_or_insert(now);
                    pc.2 = pc.2.max(busiest);
                    if capped != by_distance {
                        pc.1 += 1;
                    }
                    capped
                }
                // Before both peers report an initial PlayerState position, treat as close range.
                _ => PoseRelayTier::Close,
            };
            let Some(min_interval) = tiers.min_interval(tier) else {
                continue;
            };
            let allow = match self.clients[i].last_pose_relay.get(&sender_id) {
                None => true,
                Some(rec) => {
                    now.saturating_duration_since(rec.last_sent_at) >= min_interval
                        || (is_keyframe
                            && rec.last_keyframe_at.is_none_or(|t| {
                                now.saturating_duration_since(t) >= tiers.keyframe_bypass_cooldown
                            }))
                }
            };
            if !allow {
                continue;
            }
            let prev_kf = self.clients[i]
                .last_pose_relay
                .get(&sender_id)
                .and_then(|r| r.last_keyframe_at);
            self.clients[i].last_pose_relay.insert(
                sender_id,
                PoseRelayRecord {
                    last_sent_at: now,
                    last_keyframe_at: if is_keyframe { Some(now) } else { prev_kf },
                },
            );
            let strip_clothing = has_clothing && tier != PoseRelayTier::Close;
            targets.push((i, strip_clothing));
        }

        if targets.is_empty() {
            return Vec::new();
        }

        let need_full = targets.iter().any(|&(_, strip)| !strip);
        let need_stripped = targets.iter().any(|&(_, strip)| strip);

        let full_bytes = if need_full {
            let pkt = Packet {
                header: Header::new(
                    PacketType::PlayerPose,
                    header.seq,
                    0,
                    0,
                    header.timestamp_ms,
                ),
                payload: Payload::PlayerPose(msg.clone()),
            };
            match pkt.encode() {
                Ok(b) => Some(b),
                Err(_) => return Vec::new(),
            }
        } else {
            None
        };

        let stripped_bytes = if need_stripped {
            let mut stripped = msg;
            stripped.strip_clothing();
            let pkt = Packet {
                header: Header::new(
                    PacketType::PlayerPose,
                    header.seq,
                    0,
                    0,
                    header.timestamp_ms,
                ),
                payload: Payload::PlayerPose(stripped),
            };
            match pkt.encode() {
                Ok(b) => Some(b),
                Err(_) => return Vec::new(),
            }
        } else {
            None
        };

        let mut out = Vec::with_capacity(targets.len());
        for (i, strip) in targets {
            let Some(base) = (if strip { stripped_bytes.as_deref() } else { full_bytes.as_deref() })
            else {
                continue;
            };
            let other = &self.clients[i];
            let mut bytes = base.to_vec();
            let (ack, ack_bits) = other.reliable.ack_state();
            bytes[8..10].copy_from_slice(&ack.to_le_bytes());
            bytes[10..14].copy_from_slice(&ack_bits.to_le_bytes());
            out.push((other.addr, bytes));
        }
        out
    }

    /// Immediately relays a `VehicleState` to every other permitted client, preserving the
    /// sender's `header.seq` and `header.timestamp_ms` verbatim.
    fn on_vehicle_state(
        &mut self,
        src: SocketAddr,
        header: Header,
        mut vstate: VehicleState,
        now: Instant,
    ) -> Vec<Datagram> {
        let Some(idx) = self.client_by_addr(src) else { return Vec::new() };
        let now_ms = self.server_time_ms_u64(now);
        let sender_id = {
            let c = &mut self.clients[idx];
            c.last_rx = now;
            c.packets_rx += 1;
            c.reliable.process_header(&header, now_ms);
            Self::sync_reliable_rtt(c);
            if c.last_vehicle_seq
                .get(&vstate.net_id)
                .is_some_and(|&(last, _)| !seq_newer(header.seq, last))
            {
                return Vec::new();
            }
            c.last_vehicle_seq.insert(vstate.net_id, (header.seq, header.timestamp_ms));
            if !c.past_fence(vstate.pos, now) {
                return Vec::new();
            }
            c.id
        };

        if !self.may_drive(sender_id, vstate.net_id, now) {
            return Vec::new();
        }
        self.vehicle_owners.insert(vstate.net_id, (sender_id, now));
        // A parked car moves again (or another player took it): no longer kept for late joiners.
        self.parked.on_state(sender_id, vstate.net_id, now);

        vstate.owner_id = sender_id;
        let relay_pkt = Packet {
            header: Header::new(
                PacketType::VehicleState,
                header.seq,
                0,
                0,
                header.timestamp_ms,
            ),
            payload: Payload::VehicleState(vstate),
        };
        let Ok(base_bytes) = relay_pkt.encode() else {
            return Vec::new();
        };

        let mut out = self.relay_state_bytes(sender_id, vstate.pos, &base_bytes, (1 << 32) | u64::from(vstate.net_id), false, now);
        // A shared street car (0.18.0) is for the sender's followers only, until a player drives it.
        let driven = self
            .client(sender_id)
            .and_then(|c| c.last_state)
            .is_some_and(|s| s.in_vehicle() && s.vehicle_net_id == vstate.net_id && s.seat == 0);
        if vicelink_mp_proto::is_world_car(vstate.net_id) && !driven {
            out.retain(|(addr, _)| {
                self.clients.iter().find(|c| c.addr == *addr).is_some_and(|c| self.follows(c.id, sender_id))
            });
        }
        out
    }

    /// Whether players can hurt each other: the server's own setting, or with a player host
    /// (`host_key`) that host's latest `World` event.
    pub fn pvp_enabled(&self) -> bool {
        if self.server_owns_pvp() {
            return self.cfg.players_hurt_each_other;
        }
        self.last_world.is_some_and(|(_, w)| w.flags & wflag::PVP != 0)
    }

    /// No player host: PvP is the server's, whoever joins or leaves.
    fn server_owns_pvp(&self) -> bool {
        self.cfg.host_key.is_none()
    }

    /// `world` with the PvP bit the server decides (unchanged under a player host).
    fn with_server_pvp(&self, mut world: WorldState) -> WorldState {
        if self.server_owns_pvp() {
            world.flags &= !wflag::PVP;
            if self.cfg.players_hurt_each_other {
                world.flags |= wflag::PVP;
            }
        }
        world
    }

    /// Drops `PlayerHit` events unless the hit is allowed (PvP on, or both in the same duel; never
    /// across a duel's edge) and the victim is another connected player, and clears a `Death`
    /// killer the server cannot vouch for the same way.
    fn police_pvp_events(
        &self,
        sender_id: u16,
        events: Vec<vicelink_mp_proto::ReliableEvent>,
        refused: &mut Vec<(u16, u16, &'static str)>,
    ) -> Vec<vicelink_mp_proto::ReliableEvent> {
        let pvp = self.pvp_enabled();
        let other_player = |id: u16| id != sender_id && self.clients.iter().any(|c| c.id == id);
        events
            .into_iter()
            .filter_map(|mut ev| {
                match &mut ev.payload {
                    EventPayload::PlayerHit { victim_id, .. } => {
                        let why = if !other_player(*victim_id) {
                            Some("not another connected player")
                        } else if self.race_blocks_hit(sender_id, *victim_id) {
                            Some("racing")
                        } else if let Some(ok) = self.tdm.hit_allowed(sender_id, *victim_id) {
                            (!ok).then_some("team deathmatch rule")
                        } else if !self.duels.hit_allowed(sender_id, *victim_id, pvp) {
                            Some(if self.duels.of(sender_id).is_some() || self.duels.of(*victim_id).is_some() { "duel rule" } else { "PvP is off" })
                        } else {
                            None
                        };
                        if let Some(why) = why {
                            refused.push((sender_id, *victim_id, why));
                            return None;
                        }
                    }
                    EventPayload::Death { killer_id, .. } => {
                        // The sender is the victim.
                        let tdm = self.tdm.hit_allowed(*killer_id, sender_id);
                        let allowed = tdm.unwrap_or_else(|| self.duels.hit_allowed(*killer_id, sender_id, pvp));
                        if *killer_id != 0 && (!other_player(*killer_id) || !allowed || self.race_blocks_hit(*killer_id, sender_id)) {
                            *killer_id = 0;
                        }
                    }
                    _ => {}
                }
                Some(ev)
            })
            .collect()
    }

    /// Every [`DIAG_EVERY`]: refused PvP hits (who, whom, why) and how much the pose crowd limit
    /// slowed, so a report of one-way damage or jerky bodies in a crowd can be read from the log.
    fn diag_lines(&mut self, now: Instant) {
        if self.hit_refusals.0.is_some_and(|t| now.saturating_duration_since(t) >= DIAG_EVERY) {
            let (_, map) = std::mem::take(&mut self.hit_refusals);
            let parts: Vec<String> =
                map.iter().take(12).map(|((a, v, why), n)| format!("{} -> {}: {n} ({why})", self.name_of(*a), self.name_of(*v))).collect();
            let more = if map.len() > 12 { format!(" and {} more pairs", map.len() - 12) } else { String::new() };
            self.cfg.logger.info(format!("[pvp] hits refused in the last {} s: {}{more}", DIAG_EVERY.as_secs(), parts.join("; ")));
        }
        if self.event_counts.0.is_some_and(|t| now.saturating_duration_since(t) >= DIAG_EVERY) {
            let (_, map) = std::mem::take(&mut self.event_counts);
            let mut by_player: BTreeMap<u16, Vec<String>> = BTreeMap::new();
            for ((id, kind), n) in map {
                by_player.entry(id).or_default().push(format!("{kind} {n}"));
            }
            for (id, kinds) in by_player {
                self.cfg.logger.info(format!("[events] {} sent in the last {} s: {}", self.name_of(id), DIAG_EVERY.as_secs(), kinds.join(", ")));
            }
        }
        if self.pose_crowd.0.is_some_and(|t| now.saturating_duration_since(t) >= DIAG_EVERY) {
            let (_, slowed, busiest) = std::mem::replace(&mut self.pose_crowd, (None, 0, 0));
            if slowed > 0 {
                self.cfg.logger.info(format!(
                    "[pose] crowd limit in the last {} s: {slowed} body updates sent at a lower rate; the busiest player had {busiest} players posing near them",
                    DIAG_EVERY.as_secs()
                ));
            }
        }
    }

    /// Whether `sender` may publish state for vehicle `net_id`: it already drives it; the owner
    /// left the driver seat (by its `PlayerState`) and the sender sits there now, or the owner went
    /// quiet ([`VEHICLE_TAKEOVER_SILENCE`]); the owner still sits there but went silent for
    /// [`VEHICLE_OWNER_LOST`]; or the id is new and carries the sender's own `(player_id << 16)`
    /// prefix or that of a player who is no longer connected.
    fn may_drive(&self, sender: u16, net_id: u32, now: Instant) -> bool {
        let drives = |id: u16| {
            self.client(id)
                .and_then(|c| c.last_state)
                .is_some_and(|s| s.in_vehicle() && s.vehicle_net_id == net_id && s.seat == 0)
        };
        match self.vehicle_owners.get(&net_id) {
            Some(&(owner, last)) => {
                let silent = now.saturating_duration_since(last);
                owner == sender
                    || self.client(owner).is_none()
                    || if drives(owner) {
                        silent >= VEHICLE_OWNER_LOST
                    } else {
                        drives(sender) || silent >= VEHICLE_TAKEOVER_SILENCE
                    }
            }
            None => {
                let prefix = (net_id >> 16) as u16;
                prefix == sender || !self.clients.iter().any(|c| c.id == prefix)
            }
        }
    }

    /// Fans out an already-encoded state datagram to all other clients that pass the optional
    /// distance culling hook, at most as often as their distance tier allows for `stream` (unless
    /// `urgent`), patching each recipient's `(ack, ack_bits)` into header bytes `8..14`.
    fn relay_state_bytes(
        &mut self,
        sender_id: u16,
        subject_pos: [f32; 3],
        base_bytes: &[u8],
        stream: u64,
        urgent: bool,
        now: Instant,
    ) -> Vec<Datagram> {
        // An invisible staff member's states (and the car they drive) go to nobody.
        if self.is_invisible(sender_id) {
            return Vec::new();
        }
        let sender_zone = self.dimension_of(sender_id);
        let cfg = &self.cfg;
        let mut out = Vec::with_capacity(self.clients.len().saturating_sub(1));
        for other in &mut self.clients {
            if other.id == sender_id || other.dimension != sender_zone {
                continue;
            }
            if !cfg.should_relay(sender_id, other.id, subject_pos, other.pos()) {
                continue;
            }
            // Far, for a client that takes them in one packet: [`Self::far_states_tick`] sends them.
            let seen_from = other.view_dist(subject_pos);
            if other.caps & caps::FAR_STATES != 0 && seen_from.is_some_and(|d| d > FAR_BATCH_M) {
                continue;
            }
            // Recipients with no position yet get everything.
            let gap = seen_from.map_or(Duration::ZERO, |d| cfg.state_tiers.min_interval(d));
            if !urgent && other.last_state_relay.get(&stream).is_some_and(|&t| now.saturating_duration_since(t) < gap) {
                continue;
            }
            other.last_state_relay.insert(stream, now);
            let mut bytes = base_bytes.to_vec();
            let (ack, ack_bits) = other.reliable.ack_state();
            bytes[8..10].copy_from_slice(&ack.to_le_bytes());
            bytes[10..14].copy_from_slice(&ack_bits.to_le_bytes());
            out.push((other.addr, bytes));
        }
        out
    }

    fn on_reliable_events(
        &mut self,
        src: SocketAddr,
        header: Header,
        msg: ReliableEventsMsg,
        now: Instant,
    ) -> Vec<Datagram> {
        let Some(idx) = self.client_by_addr(src) else { return Vec::new() };
        let now_ms = self.server_time_ms_u64(now);

        let (sender_id, delivered) = {
            let c = &mut self.clients[idx];
            c.last_rx = now;
            c.packets_rx += 1;
            c.needs_reliable_ack = true;
            let evs = c.reliable.on_receive(&header, &msg.events, now_ms);
            Self::sync_reliable_rtt(c);
            (c.id, evs)
        };
        let extras = self.clients[idx].caps & caps::SERVER_EXTRAS != 0;
        let mut delivered = delivered;
        if self.held(idx) {
            // Held at the join gate: only their commands (`/rules accept`, `/account ...`).
            delivered.retain(|ev| extras && matches!(&ev.payload, EventPayload::Chat { text } if text.starts_with('/')));
        }
        let mut refused = Vec::new();
        let mut delivered = self.police_pvp_events(sender_id, delivered, &mut refused);
        for ev in &mut delivered {
            if let EventPayload::World(w) = ev.payload {
                ev.payload = EventPayload::World(self.with_server_pvp(w));
            }
        }
        if !delivered.is_empty() {
            let c = &mut self.event_counts;
            c.0.get_or_insert(now);
            for ev in &delivered {
                *c.1.entry((sender_id, event_kind(&ev.payload))).or_insert(0) += 1;
            }
        }
        if !refused.is_empty() {
            let r = &mut self.hit_refusals;
            r.0.get_or_insert(now);
            for k in refused {
                *r.1.entry(k).or_insert(0) += 1;
            }
        }
        // Zone states come from the server only.
        delivered.retain(|ev| !matches!(ev.payload, EventPayload::ZoneState { .. }));
        // File requests are for the server only (0.24.0).
        let wants: Vec<[u8; 32]> = delivered.iter().filter_map(|ev| if let EventPayload::ContentWant { hashes } = &ev.payload { Some(hashes.clone()) } else { None }).flatten().collect();
        if !wants.is_empty() && self.clients[idx].caps & caps::CONTENT != 0 {
            self.content_on_want(idx, &wants);
        }
        delivered.retain(|ev| !matches!(ev.payload, EventPayload::ContentWant { .. } | EventPayload::ContentChunk { .. }));
        // Our camera's place is for the server only (0.24.0).
        delivered.retain(|ev| {
            let EventPayload::CameraPos { pos } = ev.payload else { return true };
            self.clients[idx].cam = pos;
            false
        });
        // Shared world events (0.18.0): checked, and their side effects kept, before the relay.
        delivered.retain(|ev| self.world_event_accept(sender_id, &ev.payload));
        delivered.retain(|ev| !matches!(&ev.payload, EventPayload::VehicleParked(s) if !self.park_accept(sender_id, s, now)));
        // Resource lines are taken out first: they are for the server, never chat.
        let (delivered, res_out) = self.res_on_events(sender_id, delivered, now);
        let (delivered, mut script_out) = self.scripts_on_events(sender_id, delivered, now);
        script_out.extend(res_out);
        let died = delivered.iter().find_map(|ev| if let EventPayload::Death { killer_id, .. } = ev.payload { Some(killer_id) } else { None });
        self.count_deaths(sender_id, &delivered);
        // Chat commands are answered by the server, never relayed (0.5.0).
        let (commands, mut delivered): (Vec<_>, Vec<_>) = delivered.into_iter().partition(|ev| {
            extras && matches!(&ev.payload, EventPayload::Chat { text } if text.starts_with('/'))
        });

        let mut out = script_out;
        // A muted player's chat goes to nobody; they are told why.
        if delivered.iter().any(|ev| matches!(ev.payload, EventPayload::Chat { .. })) && self.refuse_if_muted(sender_id, now, &mut out) {
            delivered.retain(|ev| !matches!(ev.payload, EventPayload::Chat { .. }));
        }
        // An invisible staff member's actions that give a place away (and hits) go to nobody.
        if self.is_invisible(sender_id) {
            delivered.retain(|ev| !moderation::hidden_event(&ev.payload));
        }

        if !delivered.is_empty() {
            for ev in &delivered {
                match &ev.payload {
                    EventPayload::Loadout { weapons } => self.econ_on_loadout(sender_id, weapons, now),
                    EventPayload::WeaponMods { weapon, keys } => self.econ_on_mods(sender_id, *weapon, keys),
                    _ => {}
                }
                if let EventPayload::FriendId { id } = ev.payload {
                    self.clients[idx].friend_id = Some(id);
                }
                if let EventPayload::PedLooks(ref looks) = ev.payload {
                    let should_update = self.clients[idx]
                        .last_looks
                        .as_ref()
                        .is_none_or(|prev| looks.version >= prev.version);
                    if should_update {
                        self.clients[idx].last_looks = Some(looks.clone());
                    }
                } else if let EventPayload::VehicleLooks(ref vlooks) = ev.payload
                    && vlooks.net_id != 0
                {
                    let should_update = self.vehicle_looks.get(&vlooks.net_id).is_none_or(
                        |(prev_owner, prev)| {
                            *prev_owner != sender_id
                                || vlooks.model != prev.model
                                || vlooks.version >= prev.version
                        },
                    );
                    if should_update {
                        if self.vehicle_looks.len() >= MAX_CACHED_VEHICLE_LOOKS
                            && !self.vehicle_looks.contains_key(&vlooks.net_id)
                            && let Some(&evict_id) = self.vehicle_looks.keys().next()
                        {
                            self.vehicle_looks.remove(&evict_id);
                        }
                        self.vehicle_looks
                            .insert(vlooks.net_id, (sender_id, vlooks.clone()));
                    }
                }
            }
            if self.host_player_id() == Some(sender_id) {
                for ev in &delivered {
                    if let EventPayload::World(world) = ev.payload {
                        self.last_world = Some((sender_id, world));
                    }
                }
            }
            let sender_zone = self.dimension_of(sender_id);
            for i in 0..self.clients.len() {
                if self.clients[i].id == sender_id {
                    continue;
                }
                let other_zone = self.clients[i].dimension != sender_zone;
                let mut enqueued_any = false;
                for ev in &delivered {
                    if other_zone && !dimension::crosses_dimensions(&ev.payload) {
                        continue;
                    }
                    // The server's scripts own the clock and weather: a player's never goes out.
                    if self.script_world.is_some() && matches!(ev.payload, EventPayload::World(_)) {
                        continue;
                    }
                    if let EventPayload::PlayerHit { victim_id, .. } = ev.payload
                        && (self.clients[i].id != victim_id
                            || (self.clients[i].caps & caps::PVP) == 0)
                    {
                        // A hit goes only to its victim, and only if it understands tag 16.
                        continue;
                    }
                    if !self.world_event_to(sender_id, &ev.payload, i) {
                        continue;
                    }
                    // 0.26.0 events go to players that read them; the server's own note never from a player.
                    if let EventPayload::Unknown { tag, .. } = ev.payload
                        && vicelink_mp_proto::layer::tag::is_layer(tag)
                        && (!self.clients[i].layer || tag == vicelink_mp_proto::layer::tag::SERVER_OK)
                    {
                        continue;
                    }
                    if matches!(ev.payload, EventPayload::WeaponMods { .. })
                        && (self.clients[i].caps & caps::ECONOMY) == 0
                    {
                        // Tag 21 only to clients that know it (0.14.0).
                        continue;
                    }
                    if matches!(ev.payload, EventPayload::FriendId { .. })
                        && (self.clients[i].caps & caps::FRIENDS) == 0
                    {
                        continue;
                    }
                    if matches!(ev.payload, EventPayload::Health { .. })
                        && (self.clients[i].caps & caps::HEALTH) == 0
                    {
                        // Tag 17 only to clients that know it (0.2.0+).
                        continue;
                    }
                    if matches!(ev.payload, EventPayload::PedLooks(_))
                        && (self.clients[i].caps & caps::PED_LOOKS) == 0
                    {
                        // Do not send tag 14 to legacy 1.0.1 clients that did not negotiate PED_LOOKS.
                        continue;
                    }
                    if matches!(ev.payload, EventPayload::VehicleParked(_))
                        && (self.clients[i].caps & caps::VEHICLE_PARK) == 0
                    {
                        // Tag 26 only to 0.21.0+ (older ones get the server's keepalive).
                        continue;
                    }
                    if matches!(ev.payload, EventPayload::VehicleLooks(_))
                        && (self.clients[i].caps & caps::VEHICLE_LOOKS) == 0
                    {
                        // Do not send tag 15 to legacy 1.0.1 / pre-VEHICLE_LOOKS clients.
                        continue;
                    }
                    // Stamp authoritative non-zero sender_id; per-recipient ReliableChannel
                    // assigns monotonic per-sender event_seq starting at 0 for each recipient.
                    let mut payload = ev.payload.clone();
                    if let EventPayload::PlayerHit { bone, .. } = &mut payload
                        && (self.clients[i].caps & caps::HIT_BONE) == 0
                    {
                        // A 0.20.0 victim cannot decode the body part (0.21.0).
                        *bone = 0;
                    }
                    if let EventPayload::VehicleParked(s) = &mut payload {
                        s.owner_id = sender_id;
                    }
                    self.clients[i].reliable.enqueue(sender_id, payload);
                    enqueued_any = true;
                }
                if enqueued_any {
                    out.extend(self.flush_reliable_for(i, now));
                }
            }
        }

        // Flush any due reliable packets for the sender; if none were sent, emit an immediate AckOnly.
        out.extend(self.flush_reliable_for(idx, now));
        if self.clients[idx].needs_reliable_ack {
            if let Some(pkt) = self.clients[idx].reliable.poll_ack_packet(now_ms)
                && let Ok(bytes) = pkt.encode()
            {
                out.push((self.clients[idx].addr, bytes));
            }
            self.clients[idx].needs_reliable_ack = false;
        }
        if let Some(killer) = died {
            out.extend(self.duel_on_death(sender_id, killer, now));
            out.extend(self.tdm_on_death(sender_id, killer, now));
        }
        // Last: a command may kick someone and shift client indices.
        for ev in commands {
            if let EventPayload::Chat { text } = ev.payload {
                // Safety valve (0.25.0): a command that panics answers with an error, never
                // takes the server down.
                match crate::safety::run(|| self.run_command(sender_id, &text, now)) {
                    Ok(o) => out.extend(o),
                    Err(e) => {
                        let cmd = text.split_whitespace().next().unwrap_or("").chars().take(24).collect::<String>();
                        self.cfg.logger.error(format!("[safety] {cmd} from {} hit a server error and was skipped (send this log to fix): {e}", self.name_of(sender_id)));
                        out.extend(self.tell(sender_id, "That command hit a server error and was skipped. The server keeps running; the owner can send the log to fix it", now));
                    }
                }
            }
        }

        out
    }

    fn on_entity_admit_request(
        &mut self,
        src: SocketAddr,
        header: Header,
        req: vicelink_mp_proto::EntityAdmitRequest,
        now: Instant,
    ) -> Vec<Datagram> {
        let Some(idx) = self.client_by_addr(src) else { return Vec::new() };
        let now_ms = self.server_time_ms_u64(now);
        let sender_id = {
            let c = &mut self.clients[idx];
            c.last_rx = now;
            c.packets_rx += 1;
            c.reliable.process_header(&header, now_ms);
            Self::sync_reliable_rtt(c);
            c.id
        };

        if let Some(out) = self.npc_admit(sender_id, req, now) {
            return out;
        }
        let Some(admitted) = self.registry.admit(sender_id, req, now) else {
            return Vec::new();
        };

        let mut out = Vec::with_capacity(self.clients.len());
        for c in &mut self.clients {
            let payload = if c.id == sender_id {
                admitted
            } else {
                EntityAdmitted { local_token: 0, ..admitted }
            };
            let hdr = c.reliable.build_header(PacketType::EntityAdmitted, now_ms);
            c.needs_reliable_ack = false;
            let pkt = Packet { header: hdr, payload: Payload::EntityAdmitted(payload) };
            if let Ok(bytes) = pkt.encode() {
                out.push((c.addr, bytes));
            }
        }
        out
    }

    fn on_entity_state(
        &mut self,
        src: SocketAddr,
        header: Header,
        msg: EntityStateMsg,
        now: Instant,
    ) -> Vec<Datagram> {
        let Some(idx) = self.client_by_addr(src) else { return Vec::new() };
        let now_ms = self.server_time_ms_u64(now);
        let sender_id = {
            let c = &mut self.clients[idx];
            c.last_rx = now;
            c.packets_rx += 1;
            c.reliable.process_header(&header, now_ms);
            Self::sync_reliable_rtt(c);
            c.id
        };

        let (peds, accepted): (Vec<_>, Vec<_>) = self
            .registry
            .update_states(sender_id, &msg, now)
            .into_iter()
            .partition(|e| e.state.kind() != vicelink_mp_proto::EntityKind::Vehicle);
        let ped_out = self.npc_relay_states(sender_id, header, peds);
        if accepted.is_empty() {
            return ped_out;
        }
        // Only to players in the sender's zone (race zones hold no street cars), and of each
        // car only to players near it (0.24.0): nobody far away has a copy to move.
        let sender_zone = self.dimension_of(sender_id);
        let encode = |entries: Vec<vicelink_mp_proto::EntityStateEntry>| {
            Packet {
                header: Header::new(PacketType::EntityState, header.seq, 0, 0, header.timestamp_ms),
                payload: Payload::EntityState(EntityStateMsg { entries }),
            }
            .encode()
            .ok()
        };
        let Some(all_bytes) = encode(accepted.clone()) else {
            return ped_out;
        };
        let mut out = Vec::with_capacity(self.clients.len().saturating_sub(1));
        for other in &self.clients {
            if other.id == sender_id || other.dimension != sender_zone {
                continue;
            }
            let near: Vec<vicelink_mp_proto::EntityStateEntry> = match other.pos() {
                Some(p) => accepted.iter().filter(|e| vec3_dist(e.state.pos(), p) <= TRAFFIC_RELAY_M).copied().collect(),
                None => accepted.clone(),
            };
            if near.is_empty() {
                continue;
            }
            let Some(mut bytes) = (if near.len() == accepted.len() { Some(all_bytes.clone()) } else { encode(near) }) else {
                continue;
            };
            let (ack, ack_bits) = other.reliable.ack_state();
            bytes[8..10].copy_from_slice(&ack.to_le_bytes());
            bytes[10..14].copy_from_slice(&ack_bits.to_le_bytes());
            out.push((other.addr, bytes));
        }
        out.extend(ped_out);
        out
    }

    /// Once a second, each client with [`caps::FAR_STATES`] gets the latest state of every player
    /// in its zone farther than [`FAR_BATCH_M`] that sent a new one since (0.24.0).
    fn far_states_tick(&mut self, now: Instant) -> Vec<Datagram> {
        let senders: Vec<(u16, u32, [f32; 3], vicelink_mp_proto::FarState)> = self
            .clients
            .iter()
            .filter(|c| !self.is_invisible(c.id))
            .filter_map(|c| {
                let st = c.last_state?;
                let (seq, timestamp_ms) = c.last_state_stamp;
                Some((c.id, c.dimension, st.pos, vicelink_mp_proto::FarState { seq, timestamp_ms, msg: PlayerStateMsg { player_id: c.id, state: st } }))
            })
            .collect();
        let now_ms = self.server_time_ms_u64(now);
        let mut out = Vec::new();
        for c in &mut self.clients {
            if c.caps & caps::FAR_STATES == 0 || c.far_sent.0.is_some_and(|t| now.saturating_duration_since(t) < FAR_BATCH_EVERY) {
                continue;
            }
            if c.pos().is_none() {
                continue;
            }
            c.far_sent.0 = Some(now);
            let mut batch = Vec::new();
            for (id, zone, pos, st) in &senders {
                if *id == c.id || *zone != c.dimension || c.view_dist(*pos).is_none_or(|d| d <= FAR_BATCH_M) || c.far_sent.1.get(id) == Some(&st.seq) {
                    continue;
                }
                c.far_sent.1.insert(*id, st.seq);
                batch.push(*st);
            }
            c.far_sent.1.retain(|id, _| senders.iter().any(|s| s.0 == *id));
            for msg in vicelink_mp_proto::FarStatesMsg::split(&batch) {
                let header = c.reliable.build_header(PacketType::FarStates, now_ms);
                if let Ok(bytes) = (Packet { header, payload: Payload::FarStates(msg) }).encode() {
                    out.push((c.addr, bytes));
                }
            }
        }
        out
    }

    fn flush_reliable_for(&mut self, idx: usize, now: Instant) -> Vec<Datagram> {
        let now_ms = self.server_time_ms_u64(now);
        let c = &mut self.clients[idx];
        let pkts = c.reliable.poll_send(now_ms);
        if !pkts.is_empty() {
            c.needs_reliable_ack = false;
        }
        let addr = c.addr;
        let refused = c.reliable.take_refused();
        let name = c.name.clone();
        let mut failed = 0usize;
        let out = pkts
            .into_iter()
            .filter_map(|p| match p.encode() {
                Ok(b) => Some((addr, b)),
                Err(_) => {
                    failed += 1;
                    None
                }
            })
            .collect();
        if !refused.is_empty() {
            self.cfg.logger.warn(format!("[net] {} event(s) for {name} not sent (they would never arrive): {}", refused.len(), refused.join("; ")));
        }
        if failed > 0 {
            self.cfg.logger.warn(format!("[net] {failed} packet(s) for {name} did not encode"));
        }
        out
    }

    /// Removes client `idx`, broadcasts a reliable `PlayerLeft` event, and transfers/despawns
    /// any traffic entities owned by that player.
    fn remove_client(&mut self, idx: usize, reason: ByeReason, now: Instant) -> Vec<Datagram> {
        let leaving = self.clients.remove(idx);
        if let Some((sid, world)) = self.last_world
            && sid == leaving.id
        {
            // The world stays as the host left it (PvP above all) until the next host sends its
            // own; before 0.25.0 it was forgotten, and every hit was refused as "PvP is off".
            self.last_world = self.host_player_id().map(|h| (h, world));
        }
        self.vehicle_looks.retain(|_, (owner, _)| *owner != leaving.id);
        self.vehicle_owners.retain(|_, (owner, _)| *owner != leaving.id);
        self.parked.forget_owner(leaving.id);
        let now_ms = self.server_time_ms_u64(now);

        self.cfg.logger.info(format!(
            "Player '{}' (id={}) left ({reason:?}{}) after {} s, ping {} ms, {} packets. {}/{} players.", // diag: more facts
            leaving.name,
            leaving.id,
            if reason == ByeReason::Timeout { format!(", {}", vicelink_diag::codes::NET_TIMEOUT) } else { String::new() }, // diag
            now.saturating_duration_since(leaving.joined).as_secs(), // diag
            leaving.ping_ms, // diag
            leaving.packets_rx, // diag
            self.clients.len(),
            self.cfg.max_players
        ));
        self.cfg.logger.tally(|t| t.bump(&format!("left: {reason:?}"))); // diag

        let mut out = Vec::new();
        let leave_ev = encode_player_left(leaving.id, &leaving.name, reason);
        for i in 0..self.clients.len() {
            self.clients[i].last_pose_relay.remove(&leaving.id);
            self.clients[i].last_state_relay.remove(&u64::from(leaving.id));
            self.clients[i].reliable.forget_sender(leaving.id);
            self.clients[i].reliable.enqueue(0, leave_ev.clone());
            out.extend(self.flush_reliable_for(i, now));
        }

        out.extend(self.npc_on_leave(leaving.id, now));
        // Transfer or despawn traffic entities owned by the departing player.
        let remaining: Vec<(u16, Option<[f32; 3]>)> =
            self.clients.iter().map(|c| (c.id, c.pos())).collect();
        let outcome = self.registry.on_player_leave(leaving.id, &remaining);
        for change in outcome.owner_changes {
            for c in &mut self.clients {
                let hdr = c
                    .reliable
                    .build_header(PacketType::EntityOwnerChange, now_ms);
                c.needs_reliable_ack = false;
                let pkt = Packet { header: hdr, payload: Payload::EntityOwnerChange(change) };
                if let Ok(bytes) = pkt.encode() {
                    out.push((c.addr, bytes));
                }
            }
        }
        for despawn in outcome.despawns {
            for c in &mut self.clients {
                let hdr = c.reliable.build_header(PacketType::EntityDespawn, now_ms);
                c.needs_reliable_ack = false;
                let pkt = Packet { header: hdr, payload: Payload::EntityDespawn(despawn) };
                if let Ok(bytes) = pkt.encode() {
                    out.push((c.addr, bytes));
                }
            }
        }
        out.extend(self.duel_on_leave(leaving.id, &leaving.name, now));
        let race_key = leaving.number_key.clone().unwrap_or_else(|| format!("name:{}", leaving.name.to_lowercase()));
        out.extend(self.race_on_leave(leaving.id, race_key, now));
        out.extend(self.tdm_on_leave(leaving.id, now));
        out.extend(self.calls_on_leave(leaving.id, now));
        out.extend(self.scripts_on_leave(leaving.id, now));
        out.extend(self.res_on_leave(&leaving, now));

        out
    }

    /// Kicks a connected player by `player_id` with an optional message.
    /// Returns outbound datagrams (Refuse + Bye to the kicked client, plus leave/ownership updates
    /// to remaining clients).
    pub fn kick(
        &mut self,
        player_id: u16,
        reason: Option<&str>,
        now: Instant,
    ) -> Vec<Datagram> {
        let Some(idx) = self.clients.iter().position(|c| c.id == player_id) else {
            return Vec::new();
        };
        let now_ms = self.server_time_ms_u64(now);
        let addr = self.clients[idx].addr;
        let msg = truncate_utf8(reason.unwrap_or(""), MAX_REASON_BYTES);
        self.cfg.logger.warn(format!("[{}] Kicking '{}' (id={player_id}): {}", vicelink_diag::codes::NET_KICKED, self.clients[idx].name, if msg.is_empty() { "(no reason)" } else { &msg })); // diag

        let mut out = Vec::new();
        let refuse_hdr = self.clients[idx]
            .reliable
            .build_header(PacketType::Refuse, now_ms);
        if let Ok(bytes) = (Packet {
            header: refuse_hdr,
            payload: Payload::Refuse(Refuse { reason: RefuseReason::Kicked, message: msg }),
        })
        .encode()
        {
            out.push((addr, bytes));
        }

        let bye_hdr = self.clients[idx]
            .reliable
            .build_header(PacketType::Bye, now_ms);
        if let Ok(bytes) = (Packet {
            header: bye_hdr,
            payload: Payload::Bye(Bye { reason: ByeReason::Kicked, session_token: 0 }),
        })
        .encode()
        {
            out.push((addr, bytes));
        }

        out.extend(self.remove_client(idx, ByeReason::Kicked, now));
        out
    }

    /// Kicks a connected player by case-insensitive display name.
    pub fn kick_by_name(
        &mut self,
        name: &str,
        reason: Option<&str>,
        now: Instant,
    ) -> Vec<Datagram> {
        let Some(id) = self
            .clients
            .iter()
            .find(|c| c.name.eq_ignore_ascii_case(name))
            .map(|c| c.id)
        else {
            return Vec::new();
        };
        self.kick(id, reason, now)
    }

    /// Runs periodic maintenance:
    /// - disconnects clients silent for `>= cfg.timeout` (default 10 s);
    /// - resends unacknowledged reliable events whose RTO expired;
    /// - sends periodic `PING` probes for server-side RTT measurement;
    /// - broadcasts the compact roster `(id, name, ping_ms)` about once a second.
    ///
    /// Note: `PlayerState` and `VehicleState` are NEVER queued or held for `tick()`.
    pub fn tick(&mut self, now: Instant) -> Vec<Datagram> {
        // diag: each part of the tick is a step, so a slow tick or a hang names its part.
        use vicelink_diag::SERVER as D;
        let mut out = { let _s = D.step("srv.accounts"); self.finish_account_checks(now) };
        out.extend({ let _s = D.step("srv.server_accounts"); self.finish_account_work(now) });
        out.extend({ let _s = D.step("srv.gate"); self.gate_tick(now) });
        out.extend({ let _s = D.step("srv.economy"); self.econ_tick(now) });
        out.extend({ let _s = D.step("srv.duel"); self.duel_tick(now) });
        out.extend({ let _s = D.step("srv.race"); self.race_tick(now) });
        out.extend({ let _s = D.step("srv.tdm"); self.tdm_tick(now) });
        out.extend(self.calls_tick(now));
        self.diag_lines(now);
        out.extend({ let _s = D.step("srv.npc"); self.npc_tick(now) });
        out.extend({ let _s = D.step("srv.restart"); self.restart_tick(now) });
        out.extend({ let _s = D.step("srv.scripts"); self.scripts_tick(now) });
        out.extend({ let _s = D.step("srv.resources"); self.res_tick(now) });
        out.extend({ let _s = D.step("srv.park"); self.park_tick(now) });
        out.extend({ let _s = D.step("srv.far"); self.far_states_tick(now) });
        out.extend({ let _s = D.step("srv.content"); self.content_tick(now) });
        let now_ms = self.server_time_ms_u64(now);

        // 1. Check client timeouts.
        let timed_out_ids: Vec<u16> = self
            .clients
            .iter()
            .filter(|c| now.saturating_duration_since(c.last_rx) >= self.cfg.timeout)
            .map(|c| c.id)
            .collect();
        for pid in timed_out_ids {
            if let Some(idx) = self.clients.iter().position(|c| c.id == pid) {
                let addr = self.clients[idx].addr;
                let hdr = self.clients[idx]
                    .reliable
                    .build_header(PacketType::Bye, now_ms);
                if let Ok(bytes) = (Packet {
                    header: hdr,
                    payload: Payload::Bye(Bye { reason: ByeReason::Timeout, session_token: 0 }),
                })
                .encode()
                {
                    out.push((addr, bytes));
                }
                out.extend(self.remove_client(idx, ByeReason::Timeout, now));
            }
        }

        // 2. Send periodic PING probes to measure per-client RTT.
        for i in 0..self.clients.len() {
            if now >= self.clients[i].next_ping_at
                && let Some(d) = self.send_ping_to(i, now)
            {
                out.push(d);
            }
        }

        // 3. Broadcast compact roster roughly once per second.
        if !self.clients.is_empty() && now >= self.next_roster_at {
            self.next_roster_at = now + self.cfg.roster_interval;
            self.roster_generation = self.roster_generation.wrapping_add(1);
            let roster = self.roster();
            let payloads = encode_roster_events(self.roster_generation, &roster);
            for i in 0..self.clients.len() {
                for p in &payloads {
                    self.clients[i].reliable.enqueue(0, p.clone());
                }
            }
            out.extend(self.coop_picks_tick(now));
        }

        // 4. Flush due reliable events (new roster entries + retransmissions under packet loss).
        for i in 0..self.clients.len() {
            out.extend(self.flush_reliable_for(i, now));
        }

        // 5. Forget relay slots of vehicles nobody drives any more.
        for c in &mut self.clients {
            if c.last_state_relay.len() > 256 {
                c.last_state_relay.retain(|_, &mut t| now.saturating_duration_since(t) < Duration::from_secs(10));
            }
        }

        // 6. Prune stale refusal timestamps occasionally.
        if self.refused_at.len() > 256 {
            self.refused_at
                .retain(|_, &mut t| now.saturating_duration_since(t) < Duration::from_secs(60));
        }

        out
    }

    /// Notifies all connected clients of server shutdown and clears session state.
    pub fn stop_all(&mut self, now: Instant) -> Vec<Datagram> {
        // Resources save on `resource_stopping` (their lines to players are dropped with the Bye).
        let _ = self.res_stop_all(now);
        let now_ms = self.server_time_ms_u64(now);
        let mut out = Vec::with_capacity(self.clients.len());
        for c in &mut self.clients {
            let hdr = c.reliable.build_header(PacketType::Bye, now_ms);
            let pkt = Packet {
                header: hdr,
                payload: Payload::Bye(Bye {
                    reason: ByeReason::ServerShutdown,
                    session_token: 0,
                }),
            };
            if let Ok(bytes) = pkt.encode() {
                out.push((c.addr, bytes));
            }
        }
        self.clients.clear();
        self.registry.clear();
        self.zones = npc::Zones::default();
        self.last_world = None;
        self.vehicle_looks.clear();
        out
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn same_secret_matches_only_equal_text() {
        assert!(super::same_secret("hunter2", "hunter2"));
        for (a, b) in [("hunter2", "hunter3"), ("hunter2", "hunter"), ("", "x"), ("x", "")] {
            assert!(!super::same_secret(a, b), "{a} vs {b}");
        }
    }

    use super::*;
    use crate::session_events::{SessionEvent, decode_session_event};
    use vicelink_mp_proto::{EventPayload, caps};

    fn addr(n: u8) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], 30_000 + u16::from(n)))
    }

    fn decode_for(out: &[Datagram], target: SocketAddr) -> Vec<Packet> {
        out.iter()
            .filter(|(a, _)| *a == target)
            .filter_map(|(_, b)| Packet::decode(b).ok())
            .collect()
    }

    fn hello_caps(nonce: u32, name: &str, caps: u32) -> Vec<u8> {
        Packet::new(
            1,
            0,
            0,
            10,
            Payload::Hello(Hello {
                nonce,
                mp_version: MP_VERSION.into(),
                player_name: name.into(),
                caps,
                password: String::new(),
                host_key: None,
            }),
        )
        .encode()
        .unwrap()
    }

    fn hello_bytes(nonce: u32, name: &str) -> Vec<u8> {
        Packet::new(
            1,
            0,
            0,
            10,
            Payload::Hello(Hello {
                nonce,
                mp_version: MP_VERSION.into(),
                player_name: name.into(),
                caps: caps::ALL_V3,
                password: String::new(),
                host_key: None,
            }),
        )
        .encode()
        .unwrap()
    }

    #[test]
    fn duplicate_names_are_uniquified_and_first_player_becomes_host() {
        let t0 = Instant::now();
        let mut srv = Server::new(Config::default(), t0);

        let _ = srv.on_datagram(addr(1), &hello_bytes(10, "Alice"), t0);
        let out2 = srv.on_datagram(addr(2), &hello_bytes(20, "Alice"), t0 + Duration::from_millis(5));
        let _ = srv.on_datagram(addr(3), &hello_bytes(30, "alice"), t0 + Duration::from_millis(10));

        assert_eq!(srv.clients.len(), 3);
        assert_eq!(srv.clients[0].name, "Alice");
        assert_eq!(srv.clients[1].name, "Alice (2)");
        assert_eq!(srv.clients[2].name, "alice (3)");
        assert_eq!(srv.host_name(), "Alice");

        let welcome2 = decode_for(&out2, addr(2))
            .into_iter()
            .find_map(|p| match p.payload {
                Payload::Welcome(w) => Some(w),
                _ => None,
            })
            .expect("welcome for player 2");
        assert_eq!(welcome2.host_player_name, "Alice");
    }

    #[test]
    fn kick_api_disconnects_client_and_broadcasts_leave() {
        let t0 = Instant::now();
        let mut srv = Server::new(Config::default(), t0);
        let _ = srv.on_datagram(addr(1), &hello_bytes(1, "Host"), t0);
        let _ = srv.on_datagram(addr(2), &hello_bytes(2, "Guest"), t0);
        let guest_id = srv.clients[1].id;

        let out = srv.kick(guest_id, Some("behaving badly"), t0 + Duration::from_millis(50));
        assert_eq!(srv.clients.len(), 1);

        let guest_pkts = decode_for(&out, addr(2));
        assert!(guest_pkts.iter().any(|p| matches!(
            &p.payload,
            Payload::Refuse(Refuse { reason: RefuseReason::Kicked, message }) if message == "behaving badly"
        )));
        assert!(guest_pkts.iter().any(|p| matches!(
            &p.payload,
            Payload::Bye(Bye { reason: ByeReason::Kicked, .. })
        )));

        let host_events: Vec<SessionEvent> = decode_for(&out, addr(1))
            .into_iter()
            .filter_map(|p| match p.payload {
                Payload::ReliableEvents(m) => Some(m.events),
                _ => None,
            })
            .flatten()
            .filter_map(|ev| decode_session_event(&ev))
            .collect();
        assert!(host_events.contains(&SessionEvent::PlayerLeft {
            player_id: guest_id,
            name: "Guest".into(),
            reason: ByeReason::Kicked,
        }));
    }

    #[test]
    fn vehicle_state_requires_ownership_and_allows_takeover_after_silence() {
        let t0 = Instant::now();
        let mut srv = Server::new(Config::default(), t0);
        let _ = srv.on_datagram(addr(1), &hello_bytes(1, "Alice"), t0);
        let _ = srv.on_datagram(addr(2), &hello_bytes(2, "Bob"), t0);
        let _ = srv.on_datagram(addr(3), &hello_bytes(3, "Eve"), t0);
        let (alice, bob) = (srv.clients[0].id, srv.clients[1].id);
        let car = (u32::from(alice) << 16) | 1;
        let send = |srv: &mut Server, from: u8, seq: u16, net_id: u32, at: Instant| {
            let pkt = Packet {
                header: Header::new(PacketType::VehicleState, seq, 0, 0, 0),
                payload: Payload::VehicleState(VehicleState { net_id, ..VehicleState::default() }),
            };
            srv.on_datagram(addr(from), &pkt.encode().unwrap(), at)
        };

        // Eve cannot claim a new vehicle id under Alice's prefix.
        assert!(send(&mut srv, 3, 1, car, t0).is_empty());
        // Alice drives her own car; relayed to Bob and Eve.
        assert_eq!(send(&mut srv, 1, 1, car, t0).len(), 2);
        // Eve cannot hijack while Alice is still sending.
        let t1 = t0 + Duration::from_millis(100);
        assert!(send(&mut srv, 3, 2, car, t1).is_empty());
        // Bob takes over once Alice has been quiet long enough.
        let t2 = t0 + VEHICLE_TAKEOVER_SILENCE;
        assert_eq!(send(&mut srv, 2, 1, car, t2).len(), 2);
        assert_eq!(srv.vehicle_owners.get(&car).map(|o| o.0), Some(bob));
        // Now Alice is the one who must wait.
        assert!(send(&mut srv, 1, 2, car, t2 + Duration::from_millis(50)).is_empty());
    }

    #[test]
    fn vehicle_hand_off_follows_the_driver_seat_without_ping_pong() {
        let t0 = Instant::now();
        let mut srv = Server::new(Config::default(), t0);
        let _ = srv.on_datagram(addr(1), &hello_bytes(1, "Alice"), t0);
        let _ = srv.on_datagram(addr(2), &hello_bytes(2, "Bob"), t0);
        let (alice, bob) = (srv.clients[0].id, srv.clients[1].id);
        let car = (u32::from(alice) << 16) | 1;
        let mut seq = [0u16; 3];
        let mut veh = |srv: &mut Server, from: u8, at: Instant| {
            seq[usize::from(from)] += 1;
            let pkt = Packet::new(seq[usize::from(from)], 0, 0, 0, Payload::VehicleState(VehicleState { net_id: car, ..VehicleState::default() }));
            !srv.on_datagram(addr(from), &pkt.encode().unwrap(), at).is_empty()
        };
        let seat = |srv: &mut Server, from: u8, s: u16, in_car: bool, at: Instant| {
            let state = if in_car {
                PlayerState { flags: vicelink_mp_proto::pflag::IN_VEHICLE, vehicle_net_id: car, seat: 0, ..PlayerState::default() }
            } else {
                PlayerState { flags: vicelink_mp_proto::pflag::ON_FOOT, ..PlayerState::default() }
            };
            let pkt = Packet::new(s, 0, 0, 0, Payload::PlayerState(PlayerStateMsg { player_id: 0, state }));
            let _ = srv.on_datagram(addr(from), &pkt.encode().unwrap(), at);
        };
        let ms = |n: u64| t0 + Duration::from_millis(n);
        seat(&mut srv, 1, 100, true, t0);
        seat(&mut srv, 2, 100, false, t0);
        assert!(veh(&mut srv, 1, t0));
        // Alice still at the wheel but stalled 1 s (tunnel): Bob cannot grab it.
        assert!(!veh(&mut srv, 2, ms(1_000)));
        assert!(veh(&mut srv, 1, ms(1_100)), "Alice's burst still counts");
        // Alice gets out, Bob gets in: the car is Bob's at once, even with Alice's
        // post-exit updates still coming every 250 ms.
        seat(&mut srv, 1, 101, false, ms(1_200));
        assert!(veh(&mut srv, 1, ms(1_250)), "post-exit update, nobody else drives yet");
        seat(&mut srv, 2, 101, true, ms(1_300));
        assert!(veh(&mut srv, 2, ms(1_310)));
        assert_eq!(srv.vehicle_owners.get(&car).map(|o| o.0), Some(bob));
        // Alice's next post-exit update and a Bob stall do not hand it back.
        assert!(!veh(&mut srv, 1, ms(1_500)));
        assert!(!veh(&mut srv, 1, ms(2_500)), "Bob silent 1.2 s but still in the seat");
        assert!(veh(&mut srv, 2, ms(2_600)));
        // Bob gone silent for good while seated: after VEHICLE_OWNER_LOST anyone may take it.
        assert!(veh(&mut srv, 1, ms(2_600) + VEHICLE_OWNER_LOST));
    }

    #[test]
    fn pvp_hits_reach_only_the_victim_and_only_when_host_enables_pvp() {
        use vicelink_mp_proto::ReliableEvent;
        let t0 = Instant::now();
        let mut srv = Server::new(Config { players_hurt_each_other: false, ..Config::default() }, t0);
        let _ = srv.on_datagram(addr(1), &hello_bytes(1, "Host"), t0);
        let _ = srv.on_datagram(addr(2), &hello_bytes(2, "Bob"), t0);
        let _ = srv.on_datagram(addr(3), &hello_bytes(3, "Carol"), t0);
        let (host, bob, carol) = (srv.clients[0].id, srv.clients[1].id, srv.clients[2].id);
        let mut seqs = HashMap::<u8, u16>::new();
        let mut send = |srv: &mut Server, from: u8, sender: u16, payload: EventPayload| {
            let s = seqs.entry(from).or_insert(0);
            let pkt = Packet::new(
                *s + 1,
                0,
                0,
                0,
                Payload::ReliableEvents(ReliableEventsMsg {
                    events: vec![ReliableEvent { event_seq: *s, sender_id: sender, payload }],
                }),
            );
            *s += 1;
            srv.on_datagram(addr(from), &pkt.encode().unwrap(), t0)
        };
        let events_for = |out: &[Datagram], to: u8| -> Vec<EventPayload> {
            decode_for(out, addr(to))
                .into_iter()
                .filter_map(|p| match p.payload {
                    Payload::ReliableEvents(m) => Some(m.events),
                    _ => None,
                })
                .flatten()
                .map(|e| e.payload)
                .collect()
        };
        let hit = EventPayload::PlayerHit { victim_id: carol, damage: 40, weapon_hash: 7, bone: 0 };
        let death = EventPayload::Death { pos: [1.0, 2.0, 3.0], killer_id: bob, weapon_hash: 7 };

        // PvP off (the server's setting): the hit is dropped and the death loses its killer.
        let out = send(&mut srv, 2, bob, hit.clone());
        assert!(events_for(&out, 3).is_empty() && events_for(&out, 1).is_empty());
        let out = send(&mut srv, 3, carol, death.clone());
        assert!(events_for(&out, 1).contains(&EventPayload::Death {
            pos: [1.0, 2.0, 3.0],
            killer_id: 0,
            weapon_hash: 7
        }));

        // The host's game saying PvP on changes nothing: the server decides.
        let world = WorldState { flags: wflag::PVP, ..WorldState::default() };
        let _ = send(&mut srv, 1, host, EventPayload::World(world));
        assert!(!srv.pvp_enabled());
        srv.cfg.players_hurt_each_other = true;
        assert!(srv.pvp_enabled());

        // The hit now reaches Carol only; a death keeps its killer.
        let out = send(&mut srv, 2, bob, hit.clone());
        assert_eq!(events_for(&out, 3), vec![hit.clone()]);
        assert!(events_for(&out, 1).is_empty());
        let out = send(&mut srv, 3, carol, death.clone());
        assert!(events_for(&out, 2).contains(&death));

        // 0.21.0: the body part reaches a victim that knows it, and is stripped for a 0.20.0 one.
        let leg = EventPayload::PlayerHit { victim_id: carol, damage: 40, weapon_hash: 7, bone: 0x3314_F242 };
        let out = send(&mut srv, 2, bob, leg.clone());
        assert_eq!(events_for(&out, 3), vec![leg]);
        srv.clients[2].caps &= !caps::HIT_BONE;
        let out = send(&mut srv, 2, bob, EventPayload::PlayerHit { victim_id: carol, damage: 40, weapon_hash: 7, bone: 0x3314_F242 });
        assert_eq!(events_for(&out, 3), vec![hit]);

        // A player cannot hit themselves or someone who is not connected.
        let out = send(&mut srv, 2, bob, EventPayload::PlayerHit { victim_id: bob, damage: 5, weapon_hash: 0, bone: 0 });
        assert!(events_for(&out, 1).is_empty() && events_for(&out, 3).is_empty());
        let out = send(&mut srv, 2, bob, EventPayload::PlayerHit { victim_id: 999, damage: 5, weapon_hash: 0, bone: 0 });
        assert!(events_for(&out, 1).is_empty() && events_for(&out, 3).is_empty());

        // 0.25.0: the first player leaves; PvP stays (it is the server's).
        let _ = srv.remove_client(0, ByeReason::Timeout, Instant::now());
        assert!(srv.pvp_enabled(), "PvP is not forgotten with the host");
        let out = send(&mut srv, 2, bob, EventPayload::PlayerHit { victim_id: carol, damage: 5, weapon_hash: 7, bone: 0 });
        assert!(!events_for(&out, 3).is_empty(), "hits still land");
    }

    #[test]
    fn password_server_refuses_wrong_or_missing_password() {
        let t0 = Instant::now();
        let cfg = Config { password: "pw1".into(), ..Config::default() };
        let mut srv = Server::new(cfg, t0);
        let hello = |nonce, pw: &str| {
            Packet::new(1, 0, 0, 10, Payload::Hello(Hello {
                nonce,
                mp_version: MP_VERSION.into(),
                player_name: format!("P{nonce}"),
                caps: caps::ALL_V3,
                password: pw.into(),
                host_key: None,
            }))
            .encode()
            .unwrap()
        };
        let _ = srv.on_datagram(addr(1), &hello(1, ""), t0);
        let _ = srv.on_datagram(addr(2), &hello(2, "nope"), t0);
        assert!(srv.clients.is_empty());
        let _ = srv.on_datagram(addr(3), &hello(3, "pw1"), t0);
        assert_eq!(srv.clients.len(), 1);
        // Open servers ignore a password sent anyway.
        let mut open = Server::new(Config::default(), t0);
        let _ = open.on_datagram(addr(4), &hello(4, "whatever"), t0);
        assert_eq!(open.clients.len(), 1);
    }

    #[test]
    fn bye_from_other_address_cannot_disconnect_player() {
        let t0 = Instant::now();
        let mut srv = Server::new(Config::default(), t0);
        let _ = srv.on_datagram(addr(1), &hello_bytes(1, "Host"), t0);
        let _ = srv.on_datagram(addr(2), &hello_bytes(2, "Guest"), t0);
        let token = srv.clients[1].session_token;
        assert_ne!(token, srv.clients[0].session_token);
        let bye = |tok| {
            Packet {
                header: Header::new(PacketType::Bye, 1, 0, 0, 0),
                payload: Payload::Bye(Bye { reason: ByeReason::Leaving, session_token: tok }),
            }
            .encode()
            .unwrap()
        };

        // Attacker knows the guest's token but sends from its own address.
        let _ = srv.on_datagram(addr(9), &bye(token), t0);
        assert_eq!(srv.clients.len(), 2);

        // Right address with a wrong token is ignored too.
        let _ = srv.on_datagram(addr(2), &bye(token ^ 1), t0);
        assert_eq!(srv.clients.len(), 2);

        let _ = srv.on_datagram(addr(2), &bye(token), t0);
        assert_eq!(srv.clients.len(), 1);
    }

    #[test]
    fn kick_sends_bye_kicked_clears_roster_and_allows_rejoin() {
        let t0 = Instant::now();
        let mut srv = Server::new(Config::default(), t0);
        let _ = srv.on_datagram(addr(1), &hello_bytes(1, "Host"), t0);
        let _ = srv.on_datagram(addr(2), &hello_bytes(2, "Guest"), t0 + Duration::from_millis(5));
        let guest_id = srv.clients[1].id;
        assert_eq!(srv.roster().len(), 2);

        let reason = "You were kicked by the host.";
        let out = srv.kick(guest_id, Some(reason), t0 + Duration::from_millis(50));
        assert_eq!(srv.clients.len(), 1);
        assert!(srv.roster().iter().all(|e| e.player_id != guest_id));

        let guest_pkts = decode_for(&out, addr(2));
        assert!(guest_pkts.iter().any(|p| matches!(
            &p.payload,
            Payload::Refuse(Refuse { reason: RefuseReason::Kicked, message }) if message == reason
        )));
        assert!(guest_pkts.iter().any(|p| matches!(
            &p.payload,
            Payload::Bye(Bye { reason: ByeReason::Kicked, .. })
        )));

        // Kicked player is not banned and can rejoin cleanly with a new HELLO.
        let rejoin_out =
            srv.on_datagram(addr(2), &hello_bytes(3, "Guest"), t0 + Duration::from_millis(200));
        let rejoined_welcome = decode_for(&rejoin_out, addr(2))
            .into_iter()
            .find_map(|p| match p.payload {
                Payload::Welcome(w) => Some(w),
                _ => None,
            })
            .expect("kicked player must be allowed to rejoin");
        assert_eq!(srv.clients.len(), 2);
        assert!(srv.roster().iter().any(|e| e.player_id == rejoined_welcome.player_id && e.name == "Guest"));
    }

    #[test]
    fn require_character_kicks_story_characters_after_grace_only() {
        let state = |seq: u16, model: u64| {
            Packet::new(seq, 0, 0, 20, Payload::PlayerState(PlayerStateMsg {
                player_id: 0,
                state: PlayerState { model_hash: model, ..PlayerState::default() },
            }))
            .encode()
            .unwrap()
        };
        for require in [false, true] {
            let t0 = Instant::now();
            let mut cfg = Config::default();
            cfg.require_character = require;
            let mut srv = Server::new(cfg, t0);
            let _ = srv.on_datagram(addr(1), &hello_bytes(1, "Host"), t0);
            let _ = srv.on_datagram(addr(2), &hello_bytes(2, "Lucia"), t0);
            let _ = srv.on_datagram(addr(2), &state(1, STORY_MODELS[0]), t0 + Duration::from_secs(1));
            let _ = srv.on_datagram(addr(2), &state(2, STORY_MODELS[0]), t0 + Duration::from_secs(60));
            assert_eq!(srv.clients.len(), 2, "inside the grace time");
            let _ = srv.on_datagram(addr(2), &state(3, STORY_MODELS[1]), t0 + Duration::from_secs(122));
            assert_eq!(srv.clients.len(), if require { 1 } else { 2 });
        }
        // An MP character resets the clock.
        let t0 = Instant::now();
        let mut cfg = Config::default();
        cfg.require_character = true;
        let mut srv = Server::new(cfg, t0);
        let _ = srv.on_datagram(addr(2), &hello_bytes(2, "P"), t0);
        let _ = srv.on_datagram(addr(2), &state(1, STORY_MODELS[0]), t0);
        let _ = srv.on_datagram(addr(2), &state(2, 0x1234), t0 + Duration::from_secs(100));
        let _ = srv.on_datagram(addr(2), &state(3, STORY_MODELS[0]), t0 + Duration::from_secs(130));
        assert_eq!(srv.clients.len(), 1);
    }

    #[test]
    fn coop_lets_two_players_share_a_story_character() {
        let state = |seq: u16, model: u64| {
            Packet::new(seq, 0, 0, 20, Payload::PlayerState(PlayerStateMsg {
                player_id: 0,
                state: PlayerState { model_hash: model, ..PlayerState::default() },
            }))
            .encode()
            .unwrap()
        };
        let (lucia, jason) = (STORY_MODELS[0], STORY_MODELS[1]);
        let t0 = Instant::now();
        let mut srv = Server::new(Config { coop: true, require_character: true, ..Config::default() }, t0);
        for n in 1..=4 {
            let _ = srv.on_datagram(addr(n), &hello_bytes(u32::from(n), &format!("P{n}")), t0);
        }
        assert!(srv.clients.iter().all(|c| c.caps & caps::COOP != 0 && c.caps & caps::NPC_SYNC != 0));
        let _ = srv.on_datagram(addr(1), &state(1, jason), t0);
        let _ = srv.on_datagram(addr(2), &state(1, lucia), t0);
        // P3's save has only Jason (chapter 1, LimeColobus's case): shares Jason with P1.
        let _ = srv.run_command(srv.clients[2].id, "/coopstory 0 0 0 0", t0);
        let _ = srv.on_datagram(addr(3), &state(1, jason), t0);
        let _ = srv.on_datagram(addr(4), &state(1, 0x1234), t0);
        assert_eq!(srv.clients[0].story_claim, Some(jason));
        assert_eq!(srv.clients[1].story_claim, Some(lucia));
        assert_eq!(srv.clients[2].story_claim, Some(jason));
        // Long past the old 2-minute rule: nobody is kicked.
        let late = t0 + STORY_CHARACTER_GRACE * 3;
        for n in 1..=3 {
            let _ = srv.on_datagram(addr(n), &state(2, if n == 2 { lucia } else { jason }), late);
        }
        assert_eq!(srv.clients.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["P1", "P2", "P3", "P4"]);
        // Their own character: the claim goes.
        let _ = srv.on_datagram(addr(3), &state(3, 0x5678), late);
        assert!(srv.clients[2].story_claim.is_none());
        // A mission switches P2 (Lucia) to Jason: fine too.
        let _ = srv.run_command(srv.clients[1].id, "/coopstory 1 0 abc", late);
        assert_eq!(srv.clients[1].coop_story, (true, false, 0xabc));
        let _ = srv.on_datagram(addr(2), &state(3, jason), late);
        assert_eq!(srv.clients[1].story_claim, Some(jason));
        assert_eq!(srv.clients.len(), 4);
        // Without coop nothing changes: no claims, no COOP cap.
        let mut plain = Server::new(Config::default(), t0);
        let _ = plain.on_datagram(addr(1), &hello_bytes(1, "A"), t0);
        let _ = plain.on_datagram(addr(1), &state(1, jason), t0);
        assert!(plain.clients[0].story_claim.is_none() && plain.clients[0].caps & caps::COOP == 0);
    }

    #[test]
    fn coop_cutscene_waits_for_everyone_and_skips_by_vote() {
        let t0 = Instant::now();
        let mut srv = Server::new(Config { coop: true, ..Config::default() }, t0);
        for n in 1..=3 {
            let _ = srv.on_datagram(addr(n), &hello_bytes(u32::from(n), &format!("P{n}")), t0);
        }
        let (a, b) = (srv.clients[0].id, srv.clients[1].id);
        let has = |out: &[Datagram], n: u8, ev: SessionEvent| events_for(out, addr(n)).iter().filter_map(decode_session_event).any(|e| e == ev);
        let _ = srv.run_command(a, "/coopstory 1 0 1", t0);
        let _ = srv.run_command(b, "/coopstory 1 0 2", t0);
        // A reaches scene 1 first: nobody released until B gets there too.
        let out = srv.run_command(a, "/coopscene 1", t0);
        assert!(!has(&out, 1, SessionEvent::CoopRelease { scene: 1 }));
        let out = srv.run_command(b, "/coopscene 1", t0);
        assert!(has(&out, 1, SessionEvent::CoopRelease { scene: 1 }) && has(&out, 2, SessionEvent::CoopRelease { scene: 1 }));
        // Both watch it; P3 (not on the mission) is told to wait.
        let out = srv.run_command(a, "/coopstory 1 1 1", t0);
        assert!(events_for(&out, addr(3)).iter().filter_map(decode_session_event).any(|e| matches!(e, SessionEvent::Info { ref text } if text.contains("wait"))));
        let _ = srv.run_command(b, "/coopstory 1 1 2", t0);
        // One vote is not enough; the second makes everyone skip.
        let out = srv.run_command(a, "/coopskip", t0);
        assert!(!has(&out, 1, SessionEvent::CoopSkip { scene: 1 }));
        let out = srv.run_command(b, "/coopskip", t0);
        assert!(has(&out, 1, SessionEvent::CoopSkip { scene: 1 }) && has(&out, 2, SessionEvent::CoopSkip { scene: 1 }));
        // Lock-on choices: A votes, B is asked; B votes differently: the first vote wins (tie).
        let out = srv.run_command(a, "/coopchoice 26a18f47", t0);
        assert!(!has(&out, 1, SessionEvent::CoopChoice { control: 0x26a1_8f47 }));
        let out = srv.run_command(b, "/coopchoice f63a17f9", t0);
        assert!(has(&out, 1, SessionEvent::CoopChoice { control: 0x26a1_8f47 }) && has(&out, 2, SessionEvent::CoopChoice { control: 0x26a1_8f47 }));
        // B leaves the mission while A waits at scene 2: A goes on.
        let _ = srv.run_command(a, "/coopscene 2", t0);
        let out = srv.run_command(b, "/coopstory 0 0 0", t0);
        assert!(has(&out, 1, SessionEvent::CoopRelease { scene: 2 }));
    }

    #[test]
    fn coop_story_roster_goes_to_everyone_and_same_mission_players_are_told() {
        use crate::session_events::coop_role::{JASON, LUCIA, OWN};
        let state = |seq: u16, model: u64| {
            Packet::new(seq, 0, 0, 20, Payload::PlayerState(PlayerStateMsg { player_id: 0, state: PlayerState { model_hash: model, ..PlayerState::default() } }))
                .encode()
                .unwrap()
        };
        let (lucia, jason) = (STORY_MODELS[0], STORY_MODELS[1]);
        let t0 = Instant::now();
        let mut srv = Server::new(Config { coop: true, ..Config::default() }, t0);
        for n in 1..=4 {
            let _ = srv.on_datagram(addr(n), &hello_bytes(u32::from(n), &format!("P{n}")), t0);
        }
        let ids: Vec<u16> = srv.clients.iter().map(|c| c.id).collect();
        let _ = srv.on_datagram(addr(1), &state(1, jason), t0);
        let _ = srv.on_datagram(addr(2), &state(1, jason), t0);
        let _ = srv.on_datagram(addr(3), &state(1, 0x1234), t0);
        // P4 sent no state yet: not listed, but gets the list.
        let picks = |out: &[Datagram], n: u8| events_for(out, addr(n)).iter().filter_map(decode_session_event).find_map(|e| match e {
            SessionEvent::CoopPicks { you, players } => Some((you, players)),
            _ => None,
        });
        let out = srv.coop_picks_tick(t0);
        let want = vec![(ids[0], JASON, "P1".to_owned()), (ids[1], JASON, "P2".to_owned()), (ids[2], OWN, "P3".to_owned())];
        for n in 1..=4u8 {
            assert_eq!(picks(&out, n), Some((ids[usize::from(n) - 1], want.clone())), "player {n}");
        }
        // Nothing changed: nothing sent again.
        assert!(srv.coop_picks_tick(t0).is_empty());
        // P2 switches to Lucia (character wheel): everyone gets the new list.
        let _ = srv.on_datagram(addr(2), &state(2, lucia), t0);
        let out = srv.coop_picks_tick(t0);
        assert_eq!(picks(&out, 3).unwrap().1[1], (ids[1], LUCIA, "P2".to_owned()));
        // Two Jasons on the same mission: told when they start it together and when one copy ends.
        let _ = srv.on_datagram(addr(2), &state(3, jason), t0);
        let _ = srv.run_command(ids[0], "/coopstory 1 0 abc", t0);
        let out = srv.run_command(ids[1], "/coopstory 1 0 abc", t0);
        let info = |out: &[Datagram], n: u8, part: &str| {
            events_for(out, addr(n)).iter().filter_map(decode_session_event).any(|e| matches!(e, SessionEvent::Info { ref text } if text.contains(part)))
        };
        assert!(info(&out, 2, "P1 play this mission too"));
        let out = srv.run_command(ids[0], "/coopstory 0 0 0", t0);
        assert!(info(&out, 2, "P1's copy of this mission ended") && info(&out, 1, "P2 still play this mission"));
        assert!(!info(&out, 3, "mission ended"), "not on that mission: not told");
        // A different mission: nobody told.
        let _ = srv.run_command(ids[0], "/coopstory 1 0 def", t0);
        let out = srv.run_command(ids[0], "/coopstory 0 0 0", t0);
        assert!(!info(&out, 2, "ended"));
        // Without coop: no list.
        let mut plain = Server::new(Config::default(), t0);
        let _ = plain.on_datagram(addr(1), &hello_bytes(1, "A"), t0);
        assert!(plain.coop_picks_tick(t0).is_empty());
    }

    #[test]
    fn distance_culling_seam_filters_out_of_range_when_enabled() {
        let t0 = Instant::now();
        let mut cfg = Config::default();
        cfg.max_relay_distance_m = Some(100.0);
        let mut srv = Server::new(cfg, t0);

        let _ = srv.on_datagram(addr(1), &hello_bytes(1, "P1"), t0);
        let _ = srv.on_datagram(addr(2), &hello_bytes(2, "P2"), t0);
        let _ = srv.on_datagram(addr(3), &hello_bytes(3, "P3"), t0);

        // Place P2 nearby (x=20) and P3 far away (x=500).
        let p2_state = Packet::new(
            2,
            0,
            0,
            20,
            Payload::PlayerState(PlayerStateMsg {
                player_id: 0,
                state: PlayerState { pos: [20.0, 0.0, 0.0], ..PlayerState::default() },
            }),
        )
        .encode()
        .unwrap();
        let _ = srv.on_datagram(addr(2), &p2_state, t0);

        let p3_state = Packet::new(
            2,
            0,
            0,
            20,
            Payload::PlayerState(PlayerStateMsg {
                player_id: 0,
                state: PlayerState { pos: [500.0, 0.0, 0.0], ..PlayerState::default() },
            }),
        )
        .encode()
        .unwrap();
        let _ = srv.on_datagram(addr(3), &p3_state, t0);

        // P1 moves at origin -> P2 gets it, P3 is culled.
        let p1_state = Packet::new(
            2,
            0,
            0,
            30,
            Payload::PlayerState(PlayerStateMsg {
                player_id: 0,
                state: PlayerState { pos: [0.0, 0.0, 0.0], ..PlayerState::default() },
            }),
        )
        .encode()
        .unwrap();
        let out = srv.on_datagram(addr(1), &p1_state, t0);
        assert_eq!(decode_for(&out, addr(2)).len(), 1);
        assert_eq!(decode_for(&out, addr(3)).len(), 0);
    }

    fn chat_pkt(seq: u16, event_seq: u16, text: &str) -> Vec<u8> {
        Packet::new(seq, 0, 0, 50, Payload::ReliableEvents(ReliableEventsMsg {
            events: vec![vicelink_mp_proto::ReliableEvent { event_seq, sender_id: 0, payload: EventPayload::Chat { text: text.into() } }],
        }))
        .encode()
        .unwrap()
    }

    fn events_for(out: &[Datagram], target: SocketAddr) -> Vec<vicelink_mp_proto::ReliableEvent> {
        decode_for(out, target)
            .into_iter()
            .filter_map(|p| match p.payload {
                Payload::ReliableEvents(m) => Some(m.events),
                _ => None,
            })
            .flatten()
            .collect()
    }

    fn pos_pkt(seq: u16, x: f32) -> Vec<u8> {
        Packet::new(seq, 0, 0, 20, Payload::PlayerState(PlayerStateMsg {
            player_id: 0,
            state: PlayerState { pos: [x, 0.0, 0.0], ..PlayerState::default() },
        }))
        .encode()
        .unwrap()
    }

    #[test]
    fn a_far_camera_brings_the_players_near_it_in_full() {
        let t0 = Instant::now();
        let mut srv = Server::new(Config::default(), t0);
        for (n, x) in [(1u8, 0.0f32), (2, 3_000.0)] {
            let _ = srv.on_datagram(addr(n), &hello_bytes(u32::from(n), &format!("P{n}")), t0);
            let _ = srv.on_datagram(addr(n), &pos_pkt(1, x), t0);
        }
        let count = |srv: &mut Server, from: u64| {
            let mut n = 0;
            for i in 0..20u16 {
                let at = t0 + Duration::from_millis(from + u64::from(i) * 33);
                n += decode_for(&srv.on_datagram(addr(2), &pos_pkt(from as u16 + 2 + i, 3_000.0), at), addr(1)).len();
            }
            n
        };
        assert_eq!(count(&mut srv, 100), 0, "3 km away: only the once-a-second batch");
        srv.clients[0].cam = Some([2_990.0, 0.0, 50.0]);
        assert!(count(&mut srv, 2_000) >= 19, "the camera is right there: every state");
        srv.clients[0].cam = None;
        assert_eq!(count(&mut srv, 4_000), 0, "camera back: far again");
    }

    #[test]
    fn far_players_come_once_a_second_in_one_packet() {
        let t0 = Instant::now();
        let mut srv = Server::new(Config::default(), t0);
        for (n, x) in [(1u8, 0.0f32), (2, 2_000.0), (3, 2_010.0), (4, 30.0)] {
            let _ = srv.on_datagram(addr(n), &hello_bytes(u32::from(n), &format!("P{n}")), t0);
            let _ = srv.on_datagram(addr(n), &pos_pkt(1, x), t0);
        }
        let _ = srv.tick(t0); // the first batch goes out at once
        let mut single = 0;
        for i in 0..30u16 {
            let at = t0 + Duration::from_millis(100 + u64::from(i) * 33);
            let out = srv.on_datagram(addr(2), &pos_pkt(2 + i, 2_000.0 + f32::from(i)), at);
            single += decode_for(&out, addr(1)).len();
            assert!(!decode_for(&out, addr(3)).is_empty(), "near players still get every state");
        }
        assert_eq!(single, 0, "a far player's states do not go one by one");
        let out = srv.tick(t0 + Duration::from_millis(1_200));
        let far: Vec<_> = decode_for(&out, addr(1))
            .into_iter()
            .filter_map(|p| if let Payload::FarStates(m) = p.payload { Some(m) } else { None })
            .collect();
        assert_eq!(far.len(), 1, "one packet");
        let ids: Vec<u16> = far[0].states.iter().map(|s| s.msg.player_id).collect();
        assert_eq!(ids, vec![srv.clients[1].id], "only P2: P3's one state went in the first batch");
        let p2 = far[0].states.iter().find(|s| s.msg.player_id == srv.clients[1].id).unwrap();
        assert_eq!(p2.msg.state.pos[0], 2_029.0, "the latest state");
        let out = srv.tick(t0 + Duration::from_millis(2_300));
        let again = decode_for(&out, addr(1)).iter().filter(|p| matches!(p.payload, Payload::FarStates(_))).count();
        assert_eq!(again, 0, "nothing new: nothing sent");
    }

    #[test]
    fn states_from_before_a_teleport_are_dropped_until_the_player_arrives() {
        let t0 = Instant::now();
        let mut srv = Server::new(Config::default(), t0);
        for n in [1u8, 2] {
            let _ = srv.on_datagram(addr(n), &hello_bytes(u32::from(n), &format!("P{n}")), t0);
            let _ = srv.on_datagram(addr(n), &pos_pkt(1, 0.0), t0);
        }
        let p1 = srv.clients[0].id;
        let _ = srv.send_teleport(p1, 0, [500.0, 0.0, 0.0], t0);
        let relayed = |out: &[Datagram]| decode_for(out, addr(2)).iter().any(|p| matches!(p.payload, Payload::PlayerState(_)));
        let out = srv.on_datagram(addr(1), &pos_pkt(2, 1.0), t0 + Duration::from_millis(40));
        assert!(!relayed(&out), "a state from the old spot is dropped");
        assert_eq!(srv.clients[0].pos(), Some([0.0, 0.0, 0.0]), "and not kept");
        let out = srv.on_datagram(addr(1), &pos_pkt(3, 510.0), t0 + Duration::from_millis(400));
        assert!(relayed(&out), "arrived: relayed again");
        let out = srv.on_datagram(addr(1), &pos_pkt(4, 2.0), t0 + Duration::from_millis(440));
        assert!(relayed(&out), "the fence is gone once they arrived (they may drive back)");
        // A teleport the game never made: the fence runs out.
        let _ = srv.send_teleport(p1, 0, [-400.0, 0.0, 0.0], t0 + Duration::from_secs(1));
        let out = srv.on_datagram(addr(1), &pos_pkt(5, 3.0), t0 + Duration::from_secs(1) + FENCE_FOR);
        assert!(relayed(&out), "after FENCE_FOR states pass wherever they are");
    }

    #[test]
    fn street_car_states_stay_in_the_zone_and_near_the_car() {
        use vicelink_mp_proto::{CompactCarState, CompactEntityState, EntityAdmitRequest, EntityStateEntry, EntityStateMsg};
        let t0 = Instant::now();
        let mut srv = Server::new(Config::default(), t0);
        for (n, x) in [(1u8, 0.0f32), (2, 10.0), (3, 2_000.0), (4, 20.0)] {
            let _ = srv.on_datagram(addr(n), &hello_bytes(u32::from(n), &format!("P{n}")), t0);
            let _ = srv.on_datagram(addr(n), &pos_pkt(1, x), t0);
        }
        let car_state = CompactEntityState::Vehicle(CompactCarState { pos: [5.0, 0.0, 0.0], ..CompactCarState::default() });
        let admit = Packet::new(2, 0, 0, 0, Payload::EntityAdmitRequest(EntityAdmitRequest { local_token: 1, model: 7, state: car_state }));
        let out = srv.on_datagram(addr(1), &admit.encode().unwrap(), t0);
        let net_id = decode_for(&out, addr(1))
            .into_iter()
            .find_map(|p| if let Payload::EntityAdmitted(a) = p.payload { Some(a.net_id) } else { None })
            .expect("the car is admitted");
        let p4 = srv.clients[3].id;
        let _ = srv.set_dimension(p4, 9, t0);
        let st = Packet::new(3, 0, 0, 0, Payload::EntityState(EntityStateMsg { entries: vec![EntityStateEntry { net_id, state: car_state }] }));
        let out = srv.on_datagram(addr(1), &st.encode().unwrap(), t0 + Duration::from_millis(50));
        let got = |n: u8| decode_for(&out, addr(n)).iter().any(|p| matches!(p.payload, Payload::EntityState(_)));
        assert!(got(2), "a player beside the car gets it");
        assert!(!got(3), "a player 2 km away does not");
        assert!(!got(4), "a player in a race zone does not");
    }

    #[test]
    fn far_observers_get_states_thinned_by_distance_but_never_cut() {
        let t0 = Instant::now();
        let mut srv = Server::new(Config { state_tiers: crate::config::StateRelayTiers { full_m: 60.0, mid_m: 150.0, far_m: 400.0, zone_m: 1000.0 }, ..Config::default() }, t0);
        for (n, x) in [(1u8, 0.0f32), (2, 10.0), (3, 100.0), (4, 250.0), (5, 1_000.0)] {
            // P5 is an older mod (no far batch): it still gets far states one by one, thinned.
            let hello = if n == 5 { hello_caps(u32::from(n), "P5", caps::ALL_V3 & !caps::FAR_STATES) } else { hello_bytes(u32::from(n), &format!("P{n}")) };
            let _ = srv.on_datagram(addr(n), &hello, t0);
            let _ = srv.on_datagram(addr(n), &pos_pkt(1, x), t0);
        }
        let car = (u32::from(srv.clients[0].id) << 16) | 7;
        let mut got = [0usize; 6];
        let mut cars = [0usize; 6];
        // P1 runs for 3 s at 30 Hz and drives a car beside it.
        for i in 0..90u16 {
            let at = t0 + Duration::from_millis(u64::from(i) * 33);
            let out = srv.on_datagram(addr(1), &pos_pkt(2 + i, f32::from(i) * 0.1), at);
            let veh = Packet::new(1_000 + i, 0, 0, 0, Payload::VehicleState(VehicleState { net_id: car, ..VehicleState::default() }));
            let vout = srv.on_datagram(addr(1), &veh.encode().unwrap(), at);
            for n in 2..=5u8 {
                got[usize::from(n)] += decode_for(&out, addr(n)).len();
                cars[usize::from(n)] += decode_for(&vout, addr(n)).len();
            }
        }
        // First state is urgent (new player); the rest follow the tier.
        assert_eq!(got[2], 90, "within 60 m: every update");
        assert!((28..=35).contains(&got[3]), "100 m: ~10 Hz, got {}", got[3]);
        assert!((14..=18).contains(&got[4]), "250 m: ~5 Hz, got {}", got[4]);
        assert!((3..=5).contains(&got[5]), "1 km: ~1 Hz (blips keep moving), got {}", got[5]);
        assert_eq!(cars[2], 90);
        assert!((3..=4).contains(&cars[5]), "far cars ~1 Hz, got {}", cars[5]);

        // A new action reaches even the farthest observer at once.
        let at = t0 + Duration::from_millis(90 * 33 + 5);
        let jump = Packet::new(500, 0, 0, 20, Payload::PlayerState(PlayerStateMsg {
            player_id: 0,
            state: PlayerState { pos: [9.0, 0.0, 0.0], state_id: vicelink_mp_proto::PlayerDiscreteState::Jumping, ..PlayerState::default() },
        }));
        let out = srv.on_datagram(addr(1), &jump.encode().unwrap(), at);
        assert_eq!(decode_for(&out, addr(5)).len(), 1);
    }

    #[test]
    fn chat_commands_reach_only_who_they_should() {
        let t0 = Instant::now();
        let mut srv = Server::new(Config::default(), t0);
        for (n, name) in [(1, "Ann"), (2, "Bob"), (3, "Cid")] {
            let _ = srv.on_datagram(addr(n), &hello_bytes(u32::from(n), name), t0);
        }
        let (a, b) = (srv.clients[0].id, srv.clients[1].id);
        // Whisper: Bob gets it from the server, Ann gets her copy, Cid nothing.
        let out = srv.on_datagram(addr(1), &chat_pkt(2, 0, "/w bob meet at the pier"), t0);
        let to_b: Vec<_> = events_for(&out, addr(2)).iter().filter_map(decode_session_event).collect();
        assert_eq!(to_b, vec![SessionEvent::Whisper { peer: a, outgoing: false, text: "meet at the pier".into() }]);
        let to_a: Vec<_> = events_for(&out, addr(1)).iter().filter_map(decode_session_event).collect();
        assert_eq!(to_a, vec![SessionEvent::Whisper { peer: b, outgoing: true, text: "meet at the pier".into() }]);
        assert!(events_for(&out, addr(3)).is_empty(), "nobody else sees a whisper");
        // /me goes to everyone including the sender.
        let out = srv.on_datagram(addr(2), &chat_pkt(2, 0, "/me waves"), t0);
        for n in 1..=3 {
            assert!(events_for(&out, addr(n)).iter().filter_map(decode_session_event).any(|e| e == SessionEvent::Emote { from: b, text: "waves".into() }));
        }
        // /l: only players within 40 m.
        let _ = srv.on_datagram(addr(1), &pos_pkt(3, 0.0), t0);
        let _ = srv.on_datagram(addr(2), &pos_pkt(3, 30.0), t0);
        let _ = srv.on_datagram(addr(3), &pos_pkt(2, 500.0), t0);
        let out = srv.on_datagram(addr(1), &chat_pkt(4, 1, "/l psst"), t0);
        let near = |n| events_for(&out, addr(n)).iter().filter_map(decode_session_event).any(|e| matches!(e, SessionEvent::Nearby { .. }));
        assert!(near(1) && near(2) && !near(3));
        // Unknown and admin-only commands answer the sender only.
        let out = srv.on_datagram(addr(3), &chat_pkt(3, 0, "/kick Ann"), t0);
        assert!(matches!(events_for(&out, addr(3)).iter().find_map(decode_session_event), Some(SessionEvent::Info { .. })));
        assert_eq!(srv.clients.len(), 3);
        // Plain chat is still relayed as before.
        let out = srv.on_datagram(addr(3), &chat_pkt(4, 1, "hello all"), t0);
        assert_eq!(events_for(&out, addr(1)).len(), 1);
    }

    #[test]
    fn legacy_server_peers_and_older_clients_get_plain_fallbacks() {
        let t0 = Instant::now();
        let mut srv = Server::new(Config::default(), t0);
        let _ = srv.on_datagram(addr(1), &hello_bytes(1, "New"), t0);
        let old = Packet::new(1, 0, 0, 10, Payload::Hello(Hello {
            nonce: 2,
            mp_version: MP_VERSION.into(),
            player_name: "Old".into(),
            caps: caps::ALL_V3 & !caps::SERVER_EXTRAS,
            password: String::new(),
            host_key: None,
        }))
        .encode()
        .unwrap();
        let _ = srv.on_datagram(addr(2), &old, t0);
        let new_id = srv.clients[0].id;
        let out = srv.on_datagram(addr(1), &chat_pkt(2, 0, "/w Old hi"), t0);
        let to_old = events_for(&out, addr(2));
        assert_eq!(to_old.len(), 1);
        assert_eq!(to_old[0].sender_id, new_id);
        assert_eq!(to_old[0].payload, EventPayload::Chat { text: "(whisper) hi".into() });
        // A client without the cap sends "/w x" as plain chat: relayed as typed (its own choice).
        let out = srv.on_datagram(addr(2), &chat_pkt(2, 0, "/w New hi"), t0);
        assert_eq!(events_for(&out, addr(1)).len(), 1);
    }

    /// Info lines `out` carries to `n`.
    fn infos(out: &[Datagram], n: u8) -> Vec<String> {
        events_for(out, addr(n))
            .iter()
            .filter_map(decode_session_event)
            .filter_map(|e| match e {
                SessionEvent::Info { text } => Some(text),
                _ => None,
            })
            .collect()
    }

    fn role_ev(out: &[Datagram], n: u8) -> Option<(u8, u32)> {
        events_for(out, addr(n)).iter().filter_map(decode_session_event).find_map(|e| match e {
            SessionEvent::Role { role, perms } => Some((role, perms)),
            _ => None,
        })
    }

    fn refusal(out: &[Datagram], n: u8) -> Option<String> {
        refusal_at(out, addr(n))
    }

    #[test]
    fn roles_ranks_numbers_bans_undo_and_reports() {
        use crate::session_events::{perm, role};
        let t0 = Instant::now();
        let cfg = Config { owners: vec!["name:olga".into()], admin_password: "Adm1n-pass-strong".into(), ..Config::default() };
        let mut srv = Server::new(cfg, t0);
        // Numbers 1..4 in join order; session ids 1..4 too, so No.2 vs #2 is tested after a rejoin.
        let out = srv.on_datagram(addr(1), &hello_bytes(1, "Olga"), t0);
        // No account checks here: a name alone gives nothing (anyone can type it) until /login.
        assert_eq!(role_ev(&out, 1), Some((role::PLAYER, 0)), "a name owner is a player until /login");
        let out = srv.on_datagram(addr(2), &hello_bytes(2, "Mod"), t0);
        assert_eq!(role_ev(&out, 2), Some((role::PLAYER, 0)));
        for (n, name) in [(3u8, "Pat"), (4, "Ann")] {
            let _ = srv.on_datagram(addr(n), &hello_bytes(u32::from(n), name), t0);
        }
        // Reliable event numbers run per connection (a rejoin starts again at 0).
        let mut seqs: HashMap<SocketAddr, (u32, u16)> = HashMap::new();
        let mut say = |srv: &mut Server, n: u8, text: &str| {
            let token = srv.clients.iter().find(|c| c.addr == addr(n)).map_or(0, |c| c.session_token);
            let s = seqs.entry(addr(n)).or_insert((token, 0));
            if s.0 != token {
                *s = (token, 0);
            }
            s.1 += 1;
            srv.on_datagram(addr(n), &chat_pkt(s.1 + 1, s.1 - 1, text), t0)
        };

        let out = say(&mut srv, 1, "/login Adm1n-pass-strong");
        assert_eq!(role_ev(&out, 1), Some((role::OWNER, perm::ALL)), "owner from server.ini after /login");
        let _ = say(&mut srv, 2, "/login Adm1n-pass-strong");

        // The console makes Mod a moderator, by player number; Mod is told at once.
        srv.console_command("staff add 2 moderator", t0);
        assert_eq!(srv.take_console_out(), vec!["Mod is now Moderator".to_owned()]);
        assert_eq!(srv.role_of(srv.clients[1].id), (role::MODERATOR, super::staff::role_perms(role::MODERATOR)));

        // Rank rules: a moderator kicks a player but not the owner, and not without a time for a ban.
        let out = say(&mut srv, 2, "/kick Olga");
        assert_eq!(infos(&out, 2), vec!["Olga is an owner: only the server console can do that".to_owned()]);
        let out = say(&mut srv, 2, "/ban Pat cheating");
        assert!(infos(&out, 2)[0].starts_with("You can ban for up to 30 days"));
        let out = say(&mut srv, 2, "/ban 3 7d cheating");
        assert!(refusal(&out, 3).is_some_and(|m| m.starts_with("Banned until ") && m.ends_with(" UTC - cheating")), "{:?}", refusal(&out, 3));
        assert_eq!(srv.clients.len(), 3);
        assert!(infos(&out, 2).iter().any(|l| l.starts_with("Ban #1: Pat (ID 3) until ")));
        // Pat is refused at the door with the end time and reason.
        let out = srv.on_datagram(addr(3), &hello_bytes(33, "pat"), t0);
        assert!(refusal(&out, 3).is_some_and(|m| m.starts_with("Banned until ") && m.ends_with("cheating")));
        // A helper can't touch a moderator; nobody can make someone their own rank.
        srv.console_command("staff add Ann helper", t0);
        let _ = srv.take_console_out();
        let _ = say(&mut srv, 4, "/login Adm1n-pass-strong");
        let out = say(&mut srv, 4, "/kick Mod");
        assert_eq!(infos(&out, 4), vec!["Mod has the same rank as you or higher".to_owned()]);
        let out = say(&mut srv, 1, "/staff add Ann owner");
        assert_eq!(infos(&out, 1), vec!["You can only give roles below yours (Owner)".to_owned()]);
        let out = say(&mut srv, 2, "/staff add Ann admin");
        assert!(infos(&out, 2)[0].contains("needs the staff permission"));

        // Undo: the ban (needs unban), then the unban, through the owner; a kick can't be undone.
        let ban_aid = srv.audit_log.last(50).iter().find(|e| e.action == "ban").unwrap().id;
        let out = say(&mut srv, 1, &format!("/undo {ban_aid}"));
        assert_eq!(infos(&out, 1), vec!["Undone: Pat can join again (ban #1 removed)".to_owned()]);
        assert!(srv.bans.is_empty());
        let out = say(&mut srv, 1, &format!("/undo #{ban_aid}"));
        assert!(infos(&out, 1)[0].starts_with(&format!("#{ban_aid} was already undone")));
        let undo_id = srv.audit_log.last(1)[0].id;
        let _ = say(&mut srv, 1, &format!("/undo {undo_id}"));
        assert_eq!(srv.bans.len(), 1, "undoing the undo bans again");
        let out = say(&mut srv, 2, "/kick Ann bye");
        assert!(out.iter().any(|(a, _)| *a == addr(4)));
        let kick_id = srv.audit_log.last(1)[0].id;
        let out = say(&mut srv, 1, &format!("/undo {kick_id}"));
        assert_eq!(infos(&out, 1), vec!["A kick cannot be undone (the player can simply join again)".to_owned()]);

        // Staff changes undo too, and the player's role event follows.
        let out = say(&mut srv, 1, "/staff perms Mod +economy -kick");
        assert!(infos(&out, 1)[0].contains("can now:"));
        let mod_perms = role_ev(&out, 2).unwrap().1;
        assert!(mod_perms & perm::ECONOMY != 0 && mod_perms & perm::KICK == 0);
        let last = srv.audit_log.last(1)[0].id;
        let out = say(&mut srv, 1, &format!("/undo {last}"));
        assert_eq!(role_ev(&out, 2), Some((role::MODERATOR, super::staff::role_perms(role::MODERATOR))));

        // Numbers beat session ids; '#' means the session id. Pat rejoined? No: banned. Ann left.
        // Rejoin Ann: number 4 stays, session id is new (5).
        let _ = srv.on_datagram(addr(4), &hello_bytes(44, "Ann"), t0);
        let ann = srv.clients.iter().find(|c| c.name == "Ann").unwrap();
        assert_eq!((ann.number, ann.id), (Some(4), 5));
        assert_eq!(srv.find_player("4"), Some(5));
        assert_eq!(srv.find_player("No.4"), Some(5));
        assert_eq!(srv.find_player("#4"), None, "#4 is a session id nobody has now");
        assert_eq!(srv.find_player("5"), Some(5), "no number 5 online: the session id");
        assert_eq!(srv.resolve_target("3").map(|t| (t.online, t.name)), Some((None, "Pat".into())), "offline by number");

        // Reports reach staff who read logs, once a minute per player.
        let out = say(&mut srv, 4, "/report Mod spawn killing");
        assert!(infos(&out, 1).iter().any(|l| l.starts_with("[Report #1] Ann (ID 4) reported Mod (ID 2): spawn killing")));
        assert!(infos(&out, 2).is_empty(), "the reported one is not told");
        let out = say(&mut srv, 4, "/report Mod again");
        assert!(infos(&out, 4)[0].starts_with("Please wait"));

        // /help shows only what the role may do.
        let _ = srv.on_datagram(addr(6), &hello_bytes(6, "Zed"), t0);
        let out = say(&mut srv, 6, "/help");
        assert_eq!(infos(&out, 6).len(), 1, "a player sees only the player commands");
        let out = say(&mut srv, 4, "/help");
        assert_eq!(infos(&out, 4).len(), 1, "after a rejoin a name role needs /login again");
        let _ = say(&mut srv, 4, "/login Adm1n-pass-strong");
        let out = say(&mut srv, 4, "/help");
        assert!(infos(&out, 4).join(" ").contains("Helper commands"), "Ann is still a helper after rejoining and /login");
        let out = say(&mut srv, 2, "/help");
        let help = infos(&out, 2).join(" ");
        assert!(help.starts_with("/w ") && help.contains("Moderator commands") && help.contains("/ban ") && !help.contains("/staff add"));

        // Unban by player number removes the whole entry; the console acts on owners.
        let out = say(&mut srv, 2, "/unban 3");
        assert_eq!(infos(&out, 2), vec!["Pat can join again (ban #1 removed)".to_owned()], "an undone unban brings the same ban id back");
        srv.console_command("kick Olga", t0);
        assert!(srv.clients.iter().all(|c| c.name != "Olga"));
        let entries: Vec<String> = srv.audit_log.last(50).iter().map(|e| e.action.clone()).collect();
        assert!(entries.contains(&"staff add".to_owned()) && entries.contains(&"unban".to_owned()) && entries.contains(&"kick".to_owned()));
    }

    #[test]
    fn staff_tools_mute_invisible_spectate_pinfo_rules_and_badge() {
        use crate::session_events::PlayerInfo;
        let t0 = Instant::now();
        let dir = std::env::temp_dir().join(format!("vl_tools_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::remove_file(dir.join("rules.txt"));
        let cfg = Config { admin_password: "Adm1n-pass-strong".into(), ini_file: Some(dir.join("server.ini")), rules_file: Some(dir.join("rules.txt")), ..Config::default() };
        let mut srv = Server::new(cfg, t0);
        for (n, name) in [(1u8, "Ann"), (2, "Bob"), (3, "Cid")] {
            let _ = srv.on_datagram(addr(n), &hello_bytes(u32::from(n), name), t0);
            let _ = srv.on_datagram(addr(n), &pos_pkt(1, f32::from(n) * 10.0), t0);
        }
        let (ann, bob) = (srv.clients[0].id, srv.clients[1].id);
        let mut seqs: HashMap<SocketAddr, u16> = HashMap::new();
        let chat = |t: &str| EventPayload::Chat { text: t.into() };
        let mut say = |srv: &mut Server, n: u8, payload: EventPayload, at: Instant| {
            let s = seqs.entry(addr(n)).or_insert(0);
            *s += 1;
            let pkt = Packet::new(*s + 1, 0, 0, 50, Payload::ReliableEvents(ReliableEventsMsg {
                events: vec![vicelink_mp_proto::ReliableEvent { event_seq: *s - 1, sender_id: 0, payload }],
            }));
            srv.on_datagram(addr(n), &pkt.encode().unwrap(), at)
        };
        // Unacked replies are sent again later, so a reply is the last line, not the first.
        let last = |out: &[Datagram], n: u8| infos(out, n).pop().unwrap_or_default();
        let evs = |out: &[Datagram], n: u8| events_for(out, addr(n)).iter().filter_map(decode_session_event).collect::<Vec<_>>();
        // The last one: unacked older events are sent again with newer ones.
        let badge = |out: &[Datagram], n: u8| evs(out, n).into_iter().rev().find_map(|e| match e {
            SessionEvent::StaffState { invisible, new_reports } => Some((invisible, new_reports)),
            _ => None,
        });
        let pinfo = |out: &[Datagram], n: u8| evs(out, n).into_iter().rev().find_map(|e| match e {
            SessionEvent::PlayerInfo(p) => Some(p),
            _ => None,
        });
        let _ = say(&mut srv, 1, chat("/login Adm1n-pass-strong"), t0); // Ann: admin
        srv.console_command("staff add Cid helper", t0);
        let _ = srv.take_console_out();
        let _ = say(&mut srv, 3, chat("/login Adm1n-pass-strong"), t0); // Cid: helper

        // A player gets none of the tools, and sees no money in a query.
        let out = say(&mut srv, 2, chat("/invisible"), t0);
        assert!(last(&out, 2).contains("needs the invisible permission"));
        let out = say(&mut srv, 2, chat("/mute Cid"), t0);
        assert!(last(&out, 2).contains("needs the mute permission"));
        let out = say(&mut srv, 2, chat("/spectate Ann"), t0);
        assert!(last(&out, 2).contains("needs the spectate permission"));
        let out = say(&mut srv, 2, chat("/pinfo Ann"), t0);
        let p = pinfo(&out, 2).expect("player info");
        assert_eq!((p.id, p.money, p.weapons), (ann, None, None), "money and weapons need see_inventory");
        // Staff with see_inventory get them; a second ask within a second gets nothing.
        let out = say(&mut srv, 1, chat("/pinfo Bob"), t0);
        assert!(matches!(pinfo(&out, 1), Some(PlayerInfo { money: Some(_), weapons: Some(_), .. })));
        let out = say(&mut srv, 1, chat("/pinfo Bob"), t0);
        assert!(pinfo(&out, 1).is_none(), "rate limited");

        // Deaths count from the death reports.
        let _ = say(&mut srv, 2, EventPayload::Death { pos: [0.0; 3], killer_id: 0, weapon_hash: 1 }, t0);

        let t1 = t0 + Duration::from_secs(2);
        let out = say(&mut srv, 1, chat("/pinfo Bob"), t1);
        assert_eq!(pinfo(&out, 1).map(|p| (p.deaths, p.secs)), Some((1, 2)));

        // Mute: chat and whispers go nowhere until unmuted; a helper can't mute an admin.
        let out = say(&mut srv, 3, chat("/mute Ann"), t1);
        assert!(last(&out, 3).contains("same rank as you or higher"));
        let out = say(&mut srv, 3, chat("/mute Bob 2h spam"), t1);
        assert_eq!(last(&out, 3), "Bob is muted for 2 h");
        assert!(infos(&out, 2).iter().any(|l| l.starts_with("You are muted for 2 h")));
        let heard = |out: &[Datagram], text: &str| events_for(out, addr(1)).iter().any(|e| e.sender_id == bob && e.payload == chat(text));
        let out = say(&mut srv, 2, chat("hello all"), t1);
        assert!(!heard(&out, "hello all") && last(&out, 2).starts_with("You are muted"));
        let out = say(&mut srv, 2, chat("/w Ann psst"), t1);
        assert!(!evs(&out, 1).iter().any(|e| matches!(e, SessionEvent::Whisper { .. })) && last(&out, 2).starts_with("You are muted"));
        let out = say(&mut srv, 3, chat("/mute Bob perm"), t1);
        assert!(last(&out, 3).contains("needs a time"));
        let _ = say(&mut srv, 1, chat("/unmute Bob"), t1);
        let out = say(&mut srv, 2, chat("hello again"), t1);
        assert!(heard(&out, "hello again"));
        // A mute ends by itself.
        let _ = say(&mut srv, 1, chat("/mute Bob 1m"), t1);
        let out = say(&mut srv, 2, chat("back"), t1 + Duration::from_secs(61));
        assert!(heard(&out, "back"));

        // Invisible: Ann's states reach nobody until she shows again.
        let out = say(&mut srv, 1, chat("/invisible"), t1);
        assert_eq!(badge(&out, 1), Some((true, 0)));
        let states = |out: &[Datagram], n: u8| decode_for(out, addr(n)).iter().filter(|p| matches!(p.payload, Payload::PlayerState(_))).count();
        let out = srv.on_datagram(addr(1), &pos_pkt(5, 3.0), t1);
        assert_eq!(states(&out, 2) + states(&out, 3), 0);
        let out = say(&mut srv, 1, chat("/invisible off"), t1);
        assert_eq!(badge(&out, 1), Some((false, 0)));
        let out = srv.on_datagram(addr(1), &pos_pkt(6, 4.0), t1 + Duration::from_secs(1));
        assert_eq!(states(&out, 2), 1);

        // Spectate: the helper goes there but stays visible; the admin goes hidden.
        let out = say(&mut srv, 3, chat("/spectate Bob"), t1);
        assert!(evs(&out, 3).iter().any(|e| matches!(e, SessionEvent::Teleport { to, .. } if *to == bob)));
        assert!(infos(&out, 3).iter().any(|l| l.contains("VISIBLE")));
        let out = say(&mut srv, 1, chat("/spectate Bob"), t1);
        assert_eq!(badge(&out, 1), Some((true, 0)));
        assert!(evs(&out, 1).iter().any(|e| matches!(e, SessionEvent::Teleport { to, .. } if *to == bob)));
        let out = say(&mut srv, 1, chat("/spectate off"), t1);
        assert_eq!(badge(&out, 1), Some((false, 0)));

        // A report bumps the badge of staff who read logs; reading /reports clears it.
        let out = say(&mut srv, 2, chat("/report Cid rude"), t1);
        assert_eq!(badge(&out, 1), Some((false, 1)));
        let out = say(&mut srv, 1, chat("/reports"), t1);
        assert_eq!(badge(&out, 1), Some((false, 0)));

        // Rules (the join gate's store): none yet, then the file after `rules reload`; players see
        // the text, staff who may edit it see line numbers.
        let out = say(&mut srv, 2, chat("/rules"), t1);
        assert_eq!(last(&out, 2), "This server has no rules");
        std::fs::write(dir.join("rules.txt"), "1. Be nice\n\n2. No spawn killing\n").unwrap();
        srv.console_command("rules reload", t1);
        assert_eq!(srv.take_console_out(), vec!["rules.txt read again (3 lines)".to_owned()]);
        let out = say(&mut srv, 2, chat("/rules"), t1);
        assert!(infos(&out, 2).ends_with(&["Server rules:".to_owned(), "1. Be nice".to_owned(), "2. No spawn killing".to_owned()]));
        srv.console_command("rules", t1);
        assert_eq!(srv.take_console_out(), vec!["Server rules:", "1: 1. Be nice", "2: ", "3: 2. No spawn killing"]);
        let actions: Vec<String> = srv.audit_log.last(50).iter().map(|e| e.action.clone()).collect();
        for a in ["mute", "unmute", "invisible", "spectate"] {
            assert!(actions.iter().any(|x| x == a), "{a} is audited");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn login_admin_gets_role_and_account_bans_hold_after_auth() {
        use crate::session_events::{perm, role};
        let t0 = Instant::now();
        let cfg = Config { admin_password: "s3cret".into(), accounts_url: "https://list.example.workers.dev".into(), ..Config::default() };
        let mut srv = Server::new(cfg, t0);
        srv.account_checks.verifier = std::sync::Arc::new(|_: &str, _: &str| Ok(("fluxer:77".into(), "Evader".into(), None)));
        let _ = srv.on_datagram(addr(1), &hello_bytes(1, "Boss"), t0);
        let out = srv.on_datagram(addr(1), &chat_pkt(2, 0, "/login s3cret"), t0);
        assert_eq!(role_ev(&out, 1), Some((role::ADMIN, perm::ALL & !perm::STAFF & !perm::SERVER_CONTROL)));
        // The account is banned; joining under a new name passes the door, then /auth kicks.
        let _ = srv.bans.add(super::bans::BanEntry { id: 0, key: "fluxer:77".into(), name: "Evader".into(), ip: None, until: 0, reason: "griefing".into(), by: "Boss".into(), at: 1 });
        let _ = srv.on_datagram(addr(2), &hello_bytes(2, "NewName"), t0);
        assert_eq!(srv.clients.len(), 2);
        let _ = srv.on_datagram(addr(2), &chat_pkt(2, 0, &format!("/auth {}", "a".repeat(32))), t0);
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut msg = None;
        while msg.is_none() && Instant::now() < deadline {
            msg = refusal(&srv.tick(t0), 2);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(msg.as_deref(), Some("Banned permanently - griefing"));
        assert_eq!(srv.clients.len(), 1);
        // An unverified player has no key, so no staff role by name on an account server.
        let _ = srv.on_datagram(addr(3), &hello_bytes(3, "Boss2"), t0);
        srv.console_command("staff add Boss2 helper", t0);
        assert_eq!(srv.take_console_out(), vec!["Boss2 has no saved identity yet (they must sign in with their account first)".to_owned()]);
    }

    fn hello_pw(nonce: u32, name: &str, pw: &str) -> Vec<u8> {
        Packet::new(1, 0, 0, 10, Payload::Hello(Hello { nonce, mp_version: MP_VERSION.into(), player_name: name.into(), caps: caps::ALL_V3, password: pw.into(), host_key: None }))
            .encode()
            .unwrap()
    }

    #[test]
    fn in_game_host_is_known_by_key_not_by_name_address_or_join_order() {
        use crate::session_events::{perm, role};
        let t0 = Instant::now();
        let key = [7u8; 32];
        let cfg = Config { host_key: Some(crate::config::HostKey(key)), host_name: Some("Host".into()), ..Config::default() };
        let mut srv = Server::new(cfg, t0);
        let with_key = |nonce: u32, name: &str, k: [u8; 32]| {
            Packet::new(1, 0, 0, 10, Payload::Hello(Hello { nonce, mp_version: MP_VERSION.into(), player_name: name.into(), caps: caps::ALL_V3, password: String::new(), host_key: Some(k) }))
                .encode()
                .unwrap()
        };
        // A same-name impostor joining first from this PC's address (as tunnel/LAN players do).
        let tunnel = SocketAddr::from(([127, 0, 0, 1], 40000));
        let _ = srv.on_datagram(tunnel, &hello_bytes(1, "Host"), t0);
        let impostor = srv.clients[0].id;
        assert_eq!(srv.host_player_id(), None);
        assert_eq!(srv.role_of(impostor).0, role::PLAYER);
        // A wrong key is refused and logged, never a normal join.
        let out = srv.on_datagram(addr(2), &with_key(2, "Host", [8u8; 32]), t0);
        assert_eq!(refusal(&out, 2).as_deref(), Some("host key mismatch"));
        assert_eq!(srv.clients.len(), 1);
        // The real host proves it with the key and is the owner.
        let out = srv.on_datagram(addr(3), &with_key(3, "Host", key), t0);
        assert_eq!(role_ev(&out, 3), Some((role::OWNER, perm::ALL)));
        let host = srv.clients.iter().find(|c| c.addr == addr(3)).unwrap().id;
        assert_eq!(srv.host_player_id(), Some(host));
        assert_eq!(srv.role_of(impostor).0, role::PLAYER);
        // A dedicated server (no host key) refuses any key: only the in-game host has one.
        let mut dedicated = Server::new(Config::default(), t0);
        let out = dedicated.on_datagram(addr(4), &with_key(4, "Host", key), t0);
        assert_eq!(refusal(&out, 4).as_deref(), Some("host key mismatch"));
    }

    #[test]
    fn private_server_locks_out_password_guessers_and_owner_changes_it_live() {
        let t0 = Instant::now();
        let dir = std::env::temp_dir().join(format!("g2mp_private_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let ini = dir.join("server.ini");
        std::fs::write(&ini, "; my server\nname = Mine\nprivate = true\npassword = old-pw ; keep this note\n[network]\nupnp = false\n").unwrap();
        let (cfg, problems) = Config::load_or_create(&ini);
        assert!(problems.is_empty(), "{problems:?}");
        assert!(cfg.check_start().is_ok());
        assert!(Config { private: true, ..Config::default() }.check_start().is_err(), "private without a password can't start");
        let mut srv = Server::new(cfg, t0);
        // A guesser from one address: 5 wrong tries, then even the right password waits.
        let guesser = SocketAddr::from(([203, 0, 113, 9], 4000));
        let tries = |srv: &mut Server, pw: &str, at: Instant| refusal_at(&srv.on_datagram(guesser, &hello_pw(1, "Guess", pw), at), guesser);
        assert!(tries(&mut srv, "", t0).unwrap().contains("needs a password"));
        for i in 0..5 {
            assert_eq!(tries(&mut srv, &format!("nope{i}"), t0).as_deref(), Some(RefuseReason::PasswordInvalid.default_message()), "try {i}");
        }
        assert_eq!(tries(&mut srv, "old-pw", t0).as_deref(), Some("Too many wrong passwords: try again in 15 min"));
        let raw = decode_for(&srv.on_datagram(guesser, &hello_pw(1, "Guess", "old-pw"), t0), guesser);
        assert!(raw.iter().any(|p| matches!(&p.payload, Payload::Refuse(r) if r.message.ends_with(" [VL-NET-003]"))), "lockout refusal carries its code");
        // Same address, another name: still locked. Not a ban: nothing in bans.
        let other = refusal_at(&srv.on_datagram(guesser, &hello_pw(2, "Other", "old-pw"), t0), guesser);
        assert!(other.unwrap().starts_with("Too many wrong passwords"));
        assert!(srv.bans.is_empty());
        // After 15 minutes the right password gets in.
        let later = t0 + guard::LOCKOUT + Duration::from_secs(1);
        assert_eq!(tries(&mut srv, "old-pw", later), None);
        assert_eq!(srv.clients.len(), 1);

        // Only an owner or the console changes it; it is saved with the comments and never shown.
        let out = srv.on_datagram(guesser, &chat_pkt(2, 0, "/password hacked"), later);
        let said: Vec<String> = events_for(&out, guesser).iter().filter_map(decode_session_event).filter_map(|e| match e { SessionEvent::Info { text } => Some(text), _ => None }).collect();
        assert_eq!(said, vec!["Only an owner or the server console can change the join password".to_owned()]);
        assert_eq!(srv.cfg.password, "old-pw");
        srv.console_command("password off", later);
        assert!(srv.take_console_out()[0].starts_with("This server is private"));
        srv.console_command("password n3w;pw", later);
        assert!(srv.take_console_out()[0].contains("no ;"));
        srv.console_command("password brand-new-pw", later);
        assert!(srv.take_console_out()[0].starts_with("Not changed, too weak"), "same strength rule as at start");
        assert_eq!(srv.cfg.password, "old-pw");
        srv.console_command("password Brand-new-pw", later);
        let reply = srv.take_console_out();
        assert_eq!(reply, vec!["Join password set (12 characters). Players already here stay".to_owned()]);
        assert_eq!(srv.cfg.password, "Brand-new-pw");
        let text = std::fs::read_to_string(&ini).unwrap();
        assert_eq!(text, "; my server\nname = Mine\nprivate = true\npassword = Brand-new-pw ; keep this note\n[network]\nupnp = false\n");
        assert_eq!(srv.audit_log.last(1)[0].details, "set (12 characters)");
        let audit = std::fs::read_to_string(dir.join("audit.txt")).unwrap();
        assert!(audit.contains("\tpassword\t") && !audit.contains("Brand-new-pw"), "audited, never the password");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn login_guesses_are_limited_across_rejoins() {
        let t0 = Instant::now();
        let mut srv = Server::new(Config { admin_password: "s3cret".into(), ..Config::default() }, t0);
        let a = SocketAddr::from(([203, 0, 113, 7], 4000));
        let mut nonce = 0;
        let mut seq = 0u16;
        // Kicked after 3, rejoins, 2 more: the address and name are locked for 15 minutes.
        for i in 0..5 {
            if !srv.clients.iter().any(|c| c.addr == a) {
                nonce += 1;
                let _ = srv.on_datagram(a, &hello_pw(nonce, "Guess", ""), t0);
                seq = 0;
            }
            seq += 1;
            let _ = srv.on_datagram(a, &chat_pkt(seq + 1, seq - 1, &format!("/login wrong{i}")), t0);
        }
        nonce += 1;
        let _ = srv.on_datagram(a, &hello_pw(nonce, "Guess", ""), t0);
        let out = srv.on_datagram(a, &chat_pkt(2, 0, "/login s3cret"), t0);
        let said: Vec<String> = events_for(&out, a).iter().filter_map(decode_session_event).filter_map(|e| match e { SessionEvent::Info { text } => Some(text), _ => None }).collect();
        assert_eq!(said, vec!["Too many wrong admin passwords: try again in 15 min".to_owned()]);
        assert!(!srv.clients.iter().any(|c| c.is_admin));
    }

    /// The refusal text without the log code a door refusal ends with (`... [VL-NET-002]`);
    /// kicks carry only their reason.
    fn refusal_at(out: &[Datagram], to: SocketAddr) -> Option<String> {
        decode_for(out, to).into_iter().find_map(|p| match p.payload {
            Payload::Refuse(Refuse { reason, message }) => {
                let tail = format!(" [{}]", vicelink_diag::codes::for_refusal(reason as u8));
                Some(message.strip_suffix(&tail).unwrap_or(&message).to_owned())
            }
            _ => None,
        })
    }

    #[test]
    fn admin_login_kick_ban_and_spawn_points_on_join() {
        let t0 = Instant::now();
        let mut cfg = Config::default();
        cfg.admin_password = "s3cret".into();
        cfg.spawn_points = vec![([1.0, 2.0, 3.0], 90.0)];
        let mut srv = Server::new(cfg, t0);
        let out = srv.on_datagram(addr(1), &hello_bytes(1, "Boss"), t0);
        assert!(events_for(&out, addr(1)).iter().filter_map(decode_session_event).any(|e| matches!(e, SessionEvent::SpawnPoints(ref p) if p.len() == 1)));
        let _ = srv.on_datagram(addr(2), &hello_bytes(2, "Griefer"), t0);
        let _ = srv.on_datagram(addr(1), &chat_pkt(2, 0, "/login s3cret"), t0);
        assert!(srv.clients[0].is_admin);
        let _ = srv.on_datagram(addr(1), &chat_pkt(3, 1, "/ban griefer spam"), t0);
        assert_eq!(srv.clients.len(), 1);
        let out = srv.on_datagram(addr(3), &hello_bytes(3, "Griefer"), t0);
        assert!(decode_for(&out, addr(3)).iter().any(|p| matches!(p.payload, Payload::Refuse(Refuse { reason: RefuseReason::Banned, .. }))));
        // Three wrong passwords and you're out.
        let _ = srv.on_datagram(addr(4), &hello_bytes(4, "Guess"), t0);
        for i in 0..3u16 {
            let _ = srv.on_datagram(addr(4), &chat_pkt(2 + i, i, "/login nope"), t0);
        }
        assert!(srv.clients.iter().all(|c| c.name != "Guess"));
    }

    #[test]
    fn voice_reaches_only_peers_in_range_with_distance_gain() {
        use vicelink_mp_proto::voice::{CODEC_IMA_ADPCM, FRAME_BYTES, VoiceMsg};
        assert_eq!(voice_gain(2.0, 60.0), Some(255));
        assert!(voice_gain(30.0, 60.0).unwrap() < voice_gain(10.0, 60.0).unwrap());
        assert_eq!(voice_gain(61.0, 60.0), None);
        let t0 = Instant::now();
        let mut srv = Server::new(Config::default(), t0);
        for (i, name, x) in [(1u8, "Talker", 0.0f32), (2, "Near", 10.0), (3, "Far", 200.0), (4, "Unplaced", 0.0)] {
            let _ = srv.on_datagram(addr(i), &hello_bytes(u32::from(i), name), t0);
            if name != "Unplaced" {
                let _ = srv.on_datagram(addr(i), &pos_pkt(2, x), t0);
            }
        }
        let frame = Packet::new(3, 0, 0, 30, Payload::Voice(VoiceMsg { player_id: 999, frame_seq: 7, gain: 255, codec: CODEC_IMA_ADPCM, data: vec![0; FRAME_BYTES] }))
            .encode()
            .unwrap();
        let out = srv.on_datagram(addr(1), &frame, t0);
        assert_eq!(out.len(), 1, "only Near hears it");
        let got = decode_for(&out, addr(2));
        let Payload::Voice(ref v) = got[0].payload else { panic!() };
        assert_eq!((v.player_id, v.frame_seq), (srv.clients[0].id, 7));
        assert!(v.gain > 100 && v.gain < 255);
    }

    #[test]
    fn duel_invite_accept_hits_score_and_end() {
        let t0 = Instant::now();
        let evs = |out: &[Datagram], a| events_for(out, a).iter().filter_map(decode_session_event).collect::<Vec<_>>();
        let ev_pkt = |seq: u16, event_seq: u16, payload: EventPayload| {
            Packet::new(seq, 0, 0, 50, Payload::ReliableEvents(ReliableEventsMsg {
                events: vec![vicelink_mp_proto::ReliableEvent { event_seq, sender_id: 0, payload }],
            }))
            .encode()
            .unwrap()
        };
        let mut cfg = Config::default();
        cfg.duel_first_to = 2;
        cfg.players_hurt_each_other = false;
        let mut srv = Server::new(cfg, t0);
        for (i, name, x) in [(1u8, "Ann", 0.0f32), (2, "Bob", 10.0), (3, "Cal", 5.0)] {
            let _ = srv.on_datagram(addr(i), &hello_bytes(u32::from(i), name), t0);
            let _ = srv.on_datagram(addr(i), &pos_pkt(2, x), t0);
        }
        let (ann, bob, cal) = (srv.clients[0].id, srv.clients[1].id, srv.clients[2].id);
        let mut seq = [10u16; 4];
        let mut eseq = [0u16; 4];
        // Deaths count only after the 3-2-1: they come 4 s after the start, then 5 s apart (two
        // deaths closer than 3 s are one death sent twice).
        let mut deaths = 0u64;
        let mut send = |srv: &mut Server, who: u8, payload: EventPayload| {
            let i = usize::from(who);
            let at = if matches!(payload, EventPayload::Death { .. }) {
                deaths += 1;
                t0 + Duration::from_secs(4 + 5 * (deaths - 1))
            } else {
                t0
            };
            seq[i] += 1;
            let p = ev_pkt(seq[i], eseq[i], payload);
            eseq[i] += 1;
            srv.on_datagram(addr(who), &p, at)
        };
        let chat = |t: &str| EventPayload::Chat { text: t.into() };

        let out = send(&mut srv, 1, chat("/duel bob"));
        assert!(evs(&out, addr(2)).contains(&SessionEvent::DuelInvite { from: ann, first_to: 2, secs: 20, minutes: 30 }));
        // Cal can't challenge Bob while Ann's invite waits.
        let out = send(&mut srv, 3, chat("/duel bob"));
        assert!(evs(&out, addr(3)).iter().any(|e| matches!(e, SessionEvent::Info { text } if text.contains("waiting"))));
        // `/accept` answers the duel (not a teleport); everyone duel-capable learns it started.
        let out = send(&mut srv, 2, chat("/accept"));
        for a in [addr(1), addr(2), addr(3)] {
            assert!(evs(&out, a).iter().any(|e| matches!(e, SessionEvent::DuelStart { a, b, center, .. } if *a == ann && *b == bob && center[0] == 5.0)));
        }
        // PvP is off, yet the duelists hit each other; Cal can't hit either, nor be hit.
        let hit = |victim_id| EventPayload::PlayerHit { victim_id, damage: 30, weapon_hash: 7, bone: 0 };
        assert_eq!(events_for(&send(&mut srv, 1, hit(bob)), addr(2)).len(), 1);
        assert!(events_for(&send(&mut srv, 3, hit(ann)), addr(1)).is_empty());
        assert!(events_for(&send(&mut srv, 2, hit(cal)), addr(3)).is_empty());
        // Bob dies twice (once by Ann, once on his own): Ann wins 2-0.
        let death = |killer_id| EventPayload::Death { pos: [0.0; 3], killer_id, weapon_hash: 0 };
        let out = send(&mut srv, 2, death(ann));
        assert!(evs(&out, addr(1)).contains(&SessionEvent::DuelScore { a: ann, a_kills: 1, b: bob, b_kills: 0 }));
        let out = send(&mut srv, 2, death(0));
        assert!(evs(&out, addr(3)).iter().any(|e| matches!(e, SessionEvent::DuelEnd { winner, loser, winner_kills: 2, loser_kills: 0, .. } if *winner == ann && *loser == bob)));
        // Over: Cal can hit Ann again only if PvP allows (it's off), and a new duel can start.
        assert!(events_for(&send(&mut srv, 3, hit(ann)), addr(1)).is_empty());
        let _ = send(&mut srv, 3, chat("/duel ann"));
        let _ = send(&mut srv, 1, chat("/duel accept"));
        // Cal leaves mid-duel: Ann wins.
        let idx = srv.clients.iter().position(|c| c.id == cal).unwrap();
        let out = srv.remove_client(idx, ByeReason::Leaving, t0);
        assert!(evs(&out, addr(1)).iter().any(|e| matches!(e, SessionEvent::DuelEnd { winner, reason, .. } if *winner == ann && reason.contains("left"))));
    }

    #[test]
    fn duel_time_limit_draw_and_host_rules() {
        let t0 = Instant::now();
        let evs = |out: &[Datagram], a| events_for(out, a).iter().filter_map(decode_session_event).collect::<Vec<_>>();
        let mut cfg = Config::default();
        cfg.duel_minutes = 1;
        cfg.timeout = Duration::from_secs(100_000);
        let mut srv = Server::new(cfg, t0);
        for (i, name, x) in [(1u8, "Ann", 0.0f32), (2, "Bob", 10.0)] {
            let _ = srv.on_datagram(addr(i), &hello_bytes(u32::from(i), name), t0);
            let _ = srv.on_datagram(addr(i), &pos_pkt(2, x), t0);
        }
        let (ann, bob) = (srv.clients[0].id, srv.clients[1].id);
        let _ = srv.run_command(ann, "/duel bob", t0);
        let out = srv.run_command(bob, "/accept", t0);
        // Default: own weapons, so no weapon list is sent.
        assert!(evs(&out, addr(1)).iter().any(|e| matches!(e, SessionEvent::DuelStart { limit_secs: 60, loadout, .. } if loadout.is_empty())));
        let _ = srv.duel_on_death(bob, ann, t0 + Duration::from_secs(4));
        // The same death sent twice scores once.
        let _ = srv.duel_on_death(bob, ann, t0 + Duration::from_secs(5));
        // Not yet: the minute starts after the 3-2-1.
        let ended = |out: &[Datagram]| evs(out, addr(1)).iter().any(|e| matches!(e, SessionEvent::DuelEnd { .. } | SessionEvent::DuelDraw { .. }));
        assert!(!ended(&srv.tick(t0 + Duration::from_secs(62))));
        let out = srv.tick(t0 + Duration::from_secs(64));
        assert!(evs(&out, addr(2)).iter().any(|e| matches!(e, SessionEvent::DuelEnd { winner, winner_kills: 1, loser_kills: 0, reason, .. } if *winner == ann && reason == "time up")));
        // Level when time runs out: a draw.
        let _ = srv.run_command(ann, "/duel bob", t0);
        let _ = srv.run_command(bob, "/accept", t0);
        let out = srv.tick(t0 + Duration::from_secs(64));
        assert!(evs(&out, addr(1)).iter().any(|e| matches!(e, SessionEvent::DuelDraw { kills: 0, .. })));
        // Only the host (first to join, Ann) changes the rules; they apply to the next duel.
        let out = srv.run_command(bob, "/duelrules 5 0 100", t0);
        assert!(evs(&out, addr(2)).iter().any(|e| matches!(e, SessionEvent::Info { text } if text.contains("Only the host"))));
        let _ = srv.run_command(ann, "/duelrules 5 0 100 set", t0);
        let _ = srv.run_command(ann, "/duel bob", t0);
        let out = srv.run_command(bob, "/accept", t0);
        assert!(evs(&out, addr(1)).iter().any(|e| matches!(e, SessionEvent::DuelStart { first_to: 5, limit_secs: 0, radius, loadout, .. } if *radius == 100.0 && loadout.len() == 4)));
        let out = srv.run_command(ann, "/duelrules 5 0 100 knives", t0);
        assert!(evs(&out, addr(1)).iter().any(|e| matches!(e, SessionEvent::Info { text } if text.contains("Usage"))));
        assert!(srv.duels.of(ann).is_some() && srv.duels.of(ann).unwrap().limit.is_none(), "no limit: still running");
    }

    #[test]
    fn teleport_off_ask_on() {
        use crate::config::TeleportMode;
        let t0 = Instant::now();
        let evs = |out: &[Datagram], a| events_for(out, a).iter().filter_map(decode_session_event).collect::<Vec<_>>();
        let setup = |mode| {
            let mut cfg = Config::default();
            cfg.teleport = mode;
            let mut srv = Server::new(cfg, t0);
            let _ = srv.on_datagram(addr(1), &hello_bytes(1, "Tide"), t0);
            let _ = srv.on_datagram(addr(2), &hello_bytes(2, "Bob"), t0);
            let _ = srv.on_datagram(addr(2), &pos_pkt(2, 55.0), t0);
            srv
        };
        let bob = |srv: &Server| srv.clients[1].id;

        let mut srv = setup(TeleportMode::Off);
        let out = srv.on_datagram(addr(1), &chat_pkt(2, 0, "/tp bob"), t0);
        assert!(evs(&out, addr(1)).iter().any(|e| matches!(e, SessionEvent::Info { text } if text.contains("off"))));

        let mut srv = setup(TeleportMode::On);
        let out = srv.on_datagram(addr(1), &chat_pkt(2, 0, "/tp bob"), t0);
        let b = bob(&srv);
        assert!(evs(&out, addr(1)).contains(&SessionEvent::Teleport { to: b, pos: [55.0, 0.0, 0.0] }));

        let mut srv = setup(TeleportMode::Ask);
        let tide = srv.clients[0].id;
        let out = srv.on_datagram(addr(1), &chat_pkt(2, 0, "/tp bob"), t0);
        assert!(evs(&out, addr(2)).contains(&SessionEvent::TeleportAsk { from: tide }));
        assert!(!evs(&out, addr(1)).iter().any(|e| matches!(e, SessionEvent::Teleport { .. })));
        // Bob says no, then a second ask is accepted.
        let out = srv.on_datagram(addr(2), &chat_pkt(3, 0, "/deny"), t0);
        assert!(evs(&out, addr(1)).iter().any(|e| matches!(e, SessionEvent::Info { text } if text.contains("said no"))));
        let out = srv.on_datagram(addr(2), &chat_pkt(4, 1, "/accept"), t0);
        assert!(evs(&out, addr(2)).iter().any(|e| matches!(e, SessionEvent::Info { text } if text.contains("Nobody"))));
        let _ = srv.on_datagram(addr(1), &chat_pkt(3, 1, &format!("/tp #{}", bob(&srv))), t0);
        let out = srv.on_datagram(addr(2), &chat_pkt(5, 2, "/accept"), t0);
        assert!(evs(&out, addr(1)).iter().any(|e| matches!(e, SessionEvent::Teleport { .. })));
        // An ask older than 30 s is gone.
        let _ = srv.on_datagram(addr(1), &chat_pkt(4, 2, "/tp bob"), t0);
        let late = t0 + commands::TELEPORT_ASK_TTL + Duration::from_secs(1);
        let _ = srv.on_datagram(addr(1), &pos_pkt(5, 1.0), late);
        let out = srv.on_datagram(addr(2), &chat_pkt(6, 3, "/accept"), late);
        assert!(!evs(&out, addr(1)).iter().any(|e| matches!(e, SessionEvent::Teleport { .. })));
    }

    #[test]
    fn auth_ticket_is_checked_off_the_tick_and_shown_in_players() {
        let t0 = Instant::now();
        let mut cfg = Config::default();
        let mut srv = Server::new(cfg.clone(), t0);
        let _ = srv.on_datagram(addr(1), &hello_bytes(1, "Tide"), t0);
        let out = srv.on_datagram(addr(1), &chat_pkt(2, 0, &format!("/auth {}", "a".repeat(32))), t0);
        assert!(events_for(&out, addr(1)).iter().filter_map(decode_session_event).all(|e| !matches!(e, SessionEvent::Info { .. })));

        cfg.accounts_url = "https://list.example.workers.dev".into();
        let mut srv = Server::new(cfg, t0);
        srv.account_checks.verifier = std::sync::Arc::new(|url: &str, ticket: &str| {
            assert_eq!(url, "https://list.example.workers.dev");
            if ticket == "a".repeat(32) { Ok(("fluxer:123".into(), "Tide\u{202E} Fluxer".into(), None)) } else { Err("ticket is not valid".into()) }
        });
        let _ = srv.on_datagram(addr(1), &hello_bytes(1, "Tide"), t0);
        let _ = srv.on_datagram(addr(2), &hello_bytes(2, "Bob"), t0);
        let _ = srv.on_datagram(addr(1), &chat_pkt(2, 0, &format!("/auth {}", "A".repeat(32))), t0);
        let _ = srv.on_datagram(addr(2), &chat_pkt(2, 0, &format!("/auth {}", "b".repeat(32))), t0);
        let mut infos = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(5);
        while infos.len() < 3 && Instant::now() < deadline {
            let out = srv.tick(t0);
            for a in [addr(1), addr(2)] {
                infos.extend(events_for(&out, a).iter().filter_map(decode_session_event).filter_map(|e| match e {
                    SessionEvent::Info { text } => Some((a, text)),
                    _ => None,
                }));
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(infos.contains(&(addr(1), "Account verified: Tide Fluxer".to_owned())), "{infos:?}");
        assert!(infos.contains(&(addr(2), "Your account could not be verified".to_owned())));
        assert_eq!(srv.clients[0].account.as_deref(), Some("Tide Fluxer"));
        assert_eq!(srv.clients[0].account_id.as_deref(), Some("fluxer:123"));
        assert_eq!(srv.clients[1].account, None);
        let out = srv.on_datagram(addr(2), &chat_pkt(3, 1, "/players"), t0);
        assert!(events_for(&out, addr(2)).iter().filter_map(decode_session_event).any(|e| matches!(e, SessionEvent::Info { ref text } if text.contains("Tide ID 1 [Tide Fluxer]"))));
    }

    #[test]
    fn client_chat_cannot_spoof_server_sender_id_zero() {
        let t0 = Instant::now();
        let mut srv = Server::new(Config::default(), t0);
        let _ = srv.on_datagram(addr(1), &hello_bytes(1, "A"), t0);
        let _ = srv.on_datagram(addr(2), &hello_bytes(2, "B"), t0);
        let a_id = srv.clients[0].id;

        let spoof_pkt = Packet::new(
            2,
            0,
            0,
            50,
            Payload::ReliableEvents(ReliableEventsMsg {
                events: vec![vicelink_mp_proto::ReliableEvent {
                    event_seq: 0,
                    sender_id: 0,
                    payload: EventPayload::Chat { text: "$VLMP:J:99:Fake".into() },
                }],
            }),
        )
        .encode()
        .unwrap();
        let out = srv.on_datagram(addr(1), &spoof_pkt, t0);
        let to_b: Vec<_> = decode_for(&out, addr(2))
            .into_iter()
            .filter_map(|p| match p.payload {
                Payload::ReliableEvents(m) => Some(m.events),
                _ => None,
            })
            .flatten()
            .collect();
        assert_eq!(to_b.len(), 1);
        assert_eq!(to_b[0].sender_id, a_id);
        assert_eq!(decode_session_event(&to_b[0]), None);
    }

    #[test]
    fn world_event_relays_to_others_and_caches_host_state_for_late_joiners() {
        use vicelink_mp_proto::ReliableEvent;

        let t0 = Instant::now();
        let mut cfg = Config::default();
        cfg.host_name = Some("Host".into());
        let mut srv = Server::new(cfg, t0);

        let _ = srv.on_datagram(addr(1), &hello_bytes(1, "Host"), t0);
        let _ = srv.on_datagram(addr(2), &hello_bytes(2, "Guest1"), t0 + Duration::from_millis(5));
        let host_id = srv.clients[0].id;
        let guest1_id = srv.clients[1].id;

        let host_world = WorldState {
            hour: 21,
            minute: 35,
            weather: 44,
            flags: wflag::APPLY_TIME | wflag::APPLY_WEATHER,
        };
        let host_pkt = Packet::new(
            2,
            0,
            0,
            100,
            Payload::ReliableEvents(ReliableEventsMsg {
                events: vec![ReliableEvent {
                    event_seq: 0,
                    sender_id: host_id,
                    payload: EventPayload::World(host_world),
                }],
            }),
        )
        .encode()
        .unwrap();

        let out = srv.on_datagram(addr(1), &host_pkt, t0 + Duration::from_millis(10));
        let relayed_to_g1: Vec<_> = decode_for(&out, addr(2))
            .into_iter()
            .filter_map(|p| match p.payload {
                Payload::ReliableEvents(m) => Some(m.events),
                _ => None,
            })
            .flatten()
            .collect();
        assert_eq!(relayed_to_g1.len(), 1);
        assert_eq!(relayed_to_g1[0].sender_id, host_id);
        // The PvP bit is the server's (on by default), whatever the host's game sent.
        let host_world = WorldState { flags: host_world.flags | wflag::PVP, ..host_world };
        assert_eq!(relayed_to_g1[0].payload, EventPayload::World(host_world));

        // Non-host sending a World event must not overwrite the cached host World state.
        let spoof_world = WorldState {
            hour: 3,
            minute: 10,
            weather: 148,
            flags: wflag::APPLY_TIME | wflag::APPLY_WEATHER,
        };
        let guest_pkt = Packet::new(
            2,
            0,
            0,
            120,
            Payload::ReliableEvents(ReliableEventsMsg {
                events: vec![ReliableEvent {
                    event_seq: 0,
                    sender_id: guest1_id,
                    payload: EventPayload::World(spoof_world),
                }],
            }),
        )
        .encode()
        .unwrap();
        let _ = srv.on_datagram(addr(2), &guest_pkt, t0 + Duration::from_millis(15));

        // Late joiner Guest2 receives existing PlayerJoined events followed by the cached host World.
        let out_g2 =
            srv.on_datagram(addr(3), &hello_bytes(3, "Guest2"), t0 + Duration::from_millis(20));
        let g2_events: Vec<_> = decode_for(&out_g2, addr(3))
            .into_iter()
            .filter_map(|p| match p.payload {
                Payload::ReliableEvents(m) => Some(m.events),
                _ => None,
            })
            .flatten()
            .collect();
        let world_idx = g2_events
            .iter()
            .position(|ev| ev.payload == EventPayload::World(host_world))
            .expect("late joiner must receive cached host World event");
        assert_eq!(g2_events[world_idx].sender_id, host_id);
        let host_join_idx = g2_events
            .iter()
            .position(|ev| {
                decode_session_event(ev)
                    == Some(SessionEvent::PlayerJoined {
                        player_id: host_id,
                        name: "Host".into(),
                    })
            })
            .expect("late joiner must receive Host PlayerJoined");
        assert!(
            host_join_idx < world_idx,
            "Host PlayerJoined must precede cached World event"
        );

        // If host leaves, cached World state is cleared so subsequent joiners don't receive stale state.
        let bye_pkt = Packet::new(
            3,
            0,
            0,
            150,
            Payload::Bye(Bye { reason: ByeReason::Leaving, session_token: 0 }),
        )
        .encode()
        .unwrap();
        let _ = srv.on_datagram(addr(1), &bye_pkt, t0 + Duration::from_millis(30));

        let out_g3 =
            srv.on_datagram(addr(4), &hello_bytes(4, "Guest3"), t0 + Duration::from_millis(40));
        let g3_has_world = decode_for(&out_g3, addr(4))
            .into_iter()
            .filter_map(|p| match p.payload {
                Payload::ReliableEvents(m) => Some(m.events),
                _ => None,
            })
            .flatten()
            .any(|ev| matches!(ev.payload, EventPayload::World(w) if w.flags & wflag::APPLY_TIME != 0));
        assert!(!g3_has_world, "stale host World must not be sent after host leaves");
        let g3_pvp = decode_for(&out_g3, addr(4))
            .into_iter()
            .filter_map(|p| match p.payload {
                Payload::ReliableEvents(m) => Some(m.events),
                _ => None,
            })
            .flatten()
            .any(|ev| ev.sender_id == 0 && matches!(ev.payload, EventPayload::World(w) if w.flags == wflag::PVP));
        assert!(g3_pvp, "a joiner learns the server's PvP from the server itself");
    }

    #[test]
    fn ped_looks_relays_caches_for_late_joiners_and_skips_legacy_1_0_1_clients() {
        use vicelink_mp_proto::{PedLooksItem, PedLooksState, ReliableEvent};

        let t0 = Instant::now();
        let mut srv = Server::new(Config::default(), t0);

        // Alice (modern) and LegacyBob (1.0.1 caps without PED_LOOKS) join.
        let _ = srv.on_datagram(addr(1), &hello_bytes(1, "Alice"), t0);
        let legacy_caps = caps::ALL_V3 & !caps::PED_LOOKS;
        let legacy_hello = Packet::new(
            1,
            0,
            0,
            10,
            Payload::Hello(Hello {
                nonce: 2,
                mp_version: "0.1.0".into(),
                player_name: "LegacyBob".into(),
                caps: legacy_caps,
                password: String::new(),
                host_key: None,
            }),
        )
        .encode()
        .unwrap();
        let _ = srv.on_datagram(addr(2), &legacy_hello, t0 + Duration::from_millis(5));
        let _ = srv.on_datagram(addr(3), &hello_bytes(3, "ModernCarol"), t0 + Duration::from_millis(10));

        let alice_id = srv.clients[0].id;

        let looks_v1 = PedLooksState {
            version: 1,
            outfit_hash: 0x2F68_63DD,
            items: vec![PedLooksItem {
                item_hash: 0x1111_2222,
                var_hash: 0x44E2_1C90,
                category_hash: 0xAAAA_BBBB,
            }],
        };
        let looks_v2 = PedLooksState {
            version: 2,
            outfit_hash: 0xABCD_0002,
            items: vec![
                PedLooksItem {
                    item_hash: 0x3333_4444,
                    var_hash: 0x5555_6666,
                    category_hash: 0x7777_8888,
                },
            ],
        };

        let send_looks = |seq: u16, ev_seq: u16, looks: PedLooksState| {
            Packet::new(
                seq,
                0,
                0,
                100 + u32::from(seq),
                Payload::ReliableEvents(ReliableEventsMsg {
                    events: vec![ReliableEvent {
                        event_seq: ev_seq,
                        sender_id: 0, // server must stamp authoritative sender_id
                        payload: EventPayload::PedLooks(looks),
                    }],
                }),
            )
            .encode()
            .unwrap()
        };

        // Alice sends v1 -> Carol receives it verbatim with sender_id == alice_id; LegacyBob does NOT.
        let out1 = srv.on_datagram(
            addr(1),
            &send_looks(2, 0, looks_v1.clone()),
            t0 + Duration::from_millis(20),
        );
        let carol_evs: Vec<_> = decode_for(&out1, addr(3))
            .into_iter()
            .filter_map(|p| match p.payload {
                Payload::ReliableEvents(m) => Some(m.events),
                _ => None,
            })
            .flatten()
            .collect();
        assert_eq!(carol_evs.len(), 1);
        assert_eq!(carol_evs[0].sender_id, alice_id);
        assert_eq!(carol_evs[0].payload, EventPayload::PedLooks(looks_v1.clone()));

        let legacy_bob_has_looks = decode_for(&out1, addr(2))
            .into_iter()
            .filter_map(|p| match p.payload {
                Payload::ReliableEvents(m) => Some(m.events),
                _ => None,
            })
            .flatten()
            .any(|ev| matches!(ev.payload, EventPayload::PedLooks(_)));
        assert!(!legacy_bob_has_looks, "1.0.1 client must never receive PedLooks tag 14");

        // Alice sends v2, then a stale v1 -> cache keeps v2.
        let _ = srv.on_datagram(
            addr(1),
            &send_looks(3, 1, looks_v2.clone()),
            t0 + Duration::from_millis(30),
        );
        let _ = srv.on_datagram(
            addr(1),
            &send_looks(4, 2, looks_v1),
            t0 + Duration::from_millis(40),
        );

        // Late joiner Dave (modern) joins and receives Alice's cached v2 AFTER PlayerJoined.
        let out_dave = srv.on_datagram(addr(4), &hello_bytes(4, "Dave"), t0 + Duration::from_millis(50));
        let dave_evs: Vec<_> = decode_for(&out_dave, addr(4))
            .into_iter()
            .filter_map(|p| match p.payload {
                Payload::ReliableEvents(m) => Some(m.events),
                _ => None,
            })
            .flatten()
            .collect();
        let join_idx = dave_evs
            .iter()
            .position(|ev| {
                decode_session_event(ev)
                    == Some(SessionEvent::PlayerJoined {
                        player_id: alice_id,
                        name: "Alice".into(),
                    })
            })
            .expect("late joiner must receive Alice PlayerJoined");
        let looks_idx = dave_evs
            .iter()
            .position(|ev| ev.payload == EventPayload::PedLooks(looks_v2.clone()))
            .expect("late joiner must receive Alice's cached v2 PedLooks");
        assert_eq!(dave_evs[looks_idx].sender_id, alice_id);
        assert!(join_idx < looks_idx, "PlayerJoined must precede cached PedLooks");

        // Legacy 1.0.1 late joiner Eve does NOT receive cached PedLooks.
        let legacy_eve = Packet::new(
            1,
            0,
            0,
            10,
            Payload::Hello(Hello {
                nonce: 5,
                mp_version: "0.1.0".into(),
                player_name: "LegacyEve".into(),
                caps: legacy_caps,
                password: String::new(),
                host_key: None,
            }),
        )
        .encode()
        .unwrap();
        let out_eve = srv.on_datagram(addr(5), &legacy_eve, t0 + Duration::from_millis(60));
        let eve_has_looks = decode_for(&out_eve, addr(5))
            .into_iter()
            .filter_map(|p| match p.payload {
                Payload::ReliableEvents(m) => Some(m.events),
                _ => None,
            })
            .flatten()
            .any(|ev| matches!(ev.payload, EventPayload::PedLooks(_)));
        assert!(!eve_has_looks, "1.0.1 late joiner must not receive cached PedLooks");

        // After Alice leaves, a new joiner Frank must not receive Alice's old looks.
        let bye_alice = Packet::new(
            5,
            0,
            0,
            150,
            Payload::Bye(Bye { reason: ByeReason::Leaving, session_token: 0 }),
        )
        .encode()
        .unwrap();
        let _ = srv.on_datagram(addr(1), &bye_alice, t0 + Duration::from_millis(70));
        let out_frank = srv.on_datagram(addr(6), &hello_bytes(6, "Frank"), t0 + Duration::from_millis(80));
        let frank_has_alice_looks = decode_for(&out_frank, addr(6))
            .into_iter()
            .filter_map(|p| match p.payload {
                Payload::ReliableEvents(m) => Some(m.events),
                _ => None,
            })
            .flatten()
            .any(|ev| ev.sender_id == alice_id && matches!(ev.payload, EventPayload::PedLooks(_)));
        assert!(!frank_has_alice_looks, "departed player's cached looks must be dropped");
    }

    #[test]
    fn vehicle_looks_relays_caches_for_late_joiners_and_skips_legacy_clients() {
        use vicelink_mp_proto::{
            ReliableEvent, VehicleLooksPart, VehicleLooksState, vlook_flag,
        };

        let t0 = Instant::now();
        let mut srv = Server::new(Config::default(), t0);

        // Alice (modern), LegacyBob (1.0.1/beta caps without VEHICLE_LOOKS), and ModernCarol join.
        let _ = srv.on_datagram(addr(1), &hello_bytes(1, "Alice"), t0);
        let legacy_caps = caps::ALL_V3 & !caps::VEHICLE_LOOKS;
        let legacy_hello = Packet::new(
            1,
            0,
            0,
            10,
            Payload::Hello(Hello {
                nonce: 2,
                mp_version: "0.1.0".into(),
                player_name: "LegacyBob".into(),
                caps: legacy_caps,
                password: String::new(),
                host_key: None,
            }),
        )
        .encode()
        .unwrap();
        let _ = srv.on_datagram(addr(2), &legacy_hello, t0 + Duration::from_millis(5));
        let _ = srv.on_datagram(addr(3), &hello_bytes(3, "ModernCarol"), t0 + Duration::from_millis(10));

        let alice_id = srv.clients[0].id;
        let car_net_id = (u32::from(alice_id) << 16) | 1;

        let cop_v1 = VehicleLooksState {
            net_id: car_net_id,
            version: 1,
            model: 0xC09C_A200_0000_0001,
            kit: 0x0010_0001,
            preset: 0x0020_0001,
            flags: vlook_flag::PARTS_COMPLETE,
            parts: vec![
                VehicleLooksPart { slot_hash: 0x805D_8F10, item_hash: 0xAAAA_0001 },
                VehicleLooksPart { slot_hash: 0xBC96_A7E5, item_hash: 0xBBBB_0001 },
            ],
            extras_mask: None,
            dirt_level: None,
        };
        let cop_v2 = VehicleLooksState {
            version: 2,
            preset: 0x0020_0002,
            parts: vec![
                VehicleLooksPart { slot_hash: 0x805D_8F10, item_hash: 0xAAAA_0002 },
                VehicleLooksPart { slot_hash: 0xBC96_A7E5, item_hash: 0xBBBB_0002 },
            ],
            ..cop_v1.clone()
        };

        let send_vlooks = |seq: u16, ev_seq: u16, looks: VehicleLooksState| {
            Packet::new(
                seq,
                0,
                0,
                100 + u32::from(seq),
                Payload::ReliableEvents(ReliableEventsMsg {
                    events: vec![ReliableEvent {
                        event_seq: ev_seq,
                        sender_id: 0,
                        payload: EventPayload::VehicleLooks(looks),
                    }],
                }),
            )
            .encode()
            .unwrap()
        };

        // Alice sends cop_v1 -> ModernCarol receives it with sender_id == alice_id; LegacyBob does NOT.
        let out1 = srv.on_datagram(
            addr(1),
            &send_vlooks(2, 0, cop_v1.clone()),
            t0 + Duration::from_millis(20),
        );
        let carol_evs: Vec<_> = decode_for(&out1, addr(3))
            .into_iter()
            .filter_map(|p| match p.payload {
                Payload::ReliableEvents(m) => Some(m.events),
                _ => None,
            })
            .flatten()
            .collect();
        assert_eq!(carol_evs.len(), 1);
        assert_eq!(carol_evs[0].sender_id, alice_id);
        assert_eq!(carol_evs[0].payload, EventPayload::VehicleLooks(cop_v1.clone()));

        let legacy_bob_got_vlooks = decode_for(&out1, addr(2))
            .into_iter()
            .filter_map(|p| match p.payload {
                Payload::ReliableEvents(m) => Some(m.events),
                _ => None,
            })
            .flatten()
            .any(|ev| matches!(ev.payload, EventPayload::VehicleLooks(_)));
        assert!(
            !legacy_bob_got_vlooks,
            "legacy client without VEHICLE_LOOKS must never receive tag 15"
        );

        // Alice sends v2, then stale v1 -> cache keeps v2.
        let _ = srv.on_datagram(
            addr(1),
            &send_vlooks(3, 1, cop_v2.clone()),
            t0 + Duration::from_millis(30),
        );
        let _ = srv.on_datagram(
            addr(1),
            &send_vlooks(4, 2, cop_v1),
            t0 + Duration::from_millis(40),
        );

        // Late joiner Dave (modern) receives Alice's cached v2 AFTER PlayerJoined.
        let out_dave =
            srv.on_datagram(addr(4), &hello_bytes(4, "Dave"), t0 + Duration::from_millis(50));
        let dave_evs: Vec<_> = decode_for(&out_dave, addr(4))
            .into_iter()
            .filter_map(|p| match p.payload {
                Payload::ReliableEvents(m) => Some(m.events),
                _ => None,
            })
            .flatten()
            .collect();
        let join_idx = dave_evs
            .iter()
            .position(|ev| {
                decode_session_event(ev)
                    == Some(SessionEvent::PlayerJoined {
                        player_id: alice_id,
                        name: "Alice".into(),
                    })
            })
            .expect("late joiner must receive Alice PlayerJoined");
        let looks_idx = dave_evs
            .iter()
            .position(|ev| ev.payload == EventPayload::VehicleLooks(cop_v2.clone()))
            .expect("late joiner must receive Alice's cached v2 VehicleLooks");
        assert_eq!(dave_evs[looks_idx].sender_id, alice_id);
        assert!(join_idx < looks_idx, "PlayerJoined must precede cached VehicleLooks");

        // Legacy late joiner Eve does NOT receive cached VehicleLooks.
        let legacy_eve = Packet::new(
            1,
            0,
            0,
            10,
            Payload::Hello(Hello {
                nonce: 5,
                mp_version: "0.1.0".into(),
                player_name: "LegacyEve".into(),
                caps: legacy_caps,
                password: String::new(),
                host_key: None,
            }),
        )
        .encode()
        .unwrap();
        let out_eve = srv.on_datagram(addr(5), &legacy_eve, t0 + Duration::from_millis(60));
        let eve_has_vlooks = decode_for(&out_eve, addr(5))
            .into_iter()
            .filter_map(|p| match p.payload {
                Payload::ReliableEvents(m) => Some(m.events),
                _ => None,
            })
            .flatten()
            .any(|ev| matches!(ev.payload, EventPayload::VehicleLooks(_)));
        assert!(!eve_has_vlooks, "legacy late joiner must not receive cached VehicleLooks");

        // After Alice leaves, a new joiner Frank must not receive Alice's old vehicle looks.
        let bye_alice = Packet::new(
            5,
            0,
            0,
            150,
            Payload::Bye(Bye { reason: ByeReason::Leaving, session_token: 0 }),
        )
        .encode()
        .unwrap();
        let _ = srv.on_datagram(addr(1), &bye_alice, t0 + Duration::from_millis(70));
        let out_frank =
            srv.on_datagram(addr(6), &hello_bytes(6, "Frank"), t0 + Duration::from_millis(80));
        let frank_has_alice_vlooks = decode_for(&out_frank, addr(6))
            .into_iter()
            .filter_map(|p| match p.payload {
                Payload::ReliableEvents(m) => Some(m.events),
                _ => None,
            })
            .flatten()
            .any(|ev| matches!(ev.payload, EventPayload::VehicleLooks(_)));
        assert!(
            !frank_has_alice_vlooks,
            "departed player's cached vehicle looks must be dropped"
        );
    }

    #[test]
    fn player_pose_relays_immediately_enforces_latest_wins_and_isolates_legacy_clients() {
        use vicelink_mp_proto::{BoneRotation, ClothingPartPose, pose_flag};

        let t0 = Instant::now();
        let mut srv = Server::new(Config::default(), t0);

        // Alice (modern), LegacyBob (no PED_POSE), ModernCarol (modern) join.
        let _ = srv.on_datagram(addr(1), &hello_bytes(1, "Alice"), t0);
        let legacy_caps = caps::ALL_V3 & !caps::PED_POSE;
        let legacy_hello = Packet::new(
            1,
            0,
            0,
            10,
            Payload::Hello(Hello {
                nonce: 2,
                mp_version: "0.1.0".into(),
                player_name: "LegacyBob".into(),
                caps: legacy_caps,
                password: String::new(),
                host_key: None,
            }),
        )
        .encode()
        .unwrap();
        let bob_out = srv.on_datagram(addr(2), &legacy_hello, t0 + Duration::from_millis(5));
        let bob_welcome = decode_for(&bob_out, addr(2))
            .into_iter()
            .find_map(|p| match p.payload {
                Payload::Welcome(w) => Some(w),
                _ => None,
            })
            .expect("LegacyBob must receive Welcome");
        assert_eq!(bob_welcome.caps & caps::PED_POSE, 0);

        let _ = srv.on_datagram(addr(3), &hello_bytes(3, "ModernCarol"), t0 + Duration::from_millis(10));
        let alice_id = srv.clients[0].id;

        // Place all three within 10 m via PlayerState.
        for (idx, x) in [(1u8, 0.0f32), (2, 5.0), (3, 10.0)] {
            let st = Packet::new(
                10,
                0,
                0,
                100,
                Payload::PlayerState(PlayerStateMsg {
                    player_id: 0,
                    state: PlayerState { pos: [x, 0.0, 0.0], ..PlayerState::default() },
                }),
            )
            .encode()
            .unwrap();
            let _ = srv.on_datagram(addr(idx), &st, t0 + Duration::from_millis(20));
        }

        let make_pose = |hdr_seq: u16, pose_seq: u16| {
            Packet::new(
                hdr_seq,
                0,
                0,
                1000 + u32::from(pose_seq) * 33,
                Payload::PlayerPose(PlayerPoseMsg {
                    player_id: 0,
                    pose_seq,
                    sender_timestamp_ms: 1000 + u32::from(pose_seq) * 33,
                    model_hash: 0xFBF1_DAE4_1545_B75D,
                    bone_set_id: 0x560,
                    flags: pose_flag::KEYFRAME,
                    bones: (0..155u16)
                        .map(|i| BoneRotation::new(i, [0.0, 0.0, 0.0, 1.0]))
                        .collect(),
                    positions: Vec::new(),
                    clothing_parts: vec![ClothingPartPose {
                        part_hash: 0xCAFE,
                        bones: vec![BoneRotation::new(0, [0.0, 0.0, 0.0, 1.0])],
                    }],
                    ..PlayerPoseMsg::default()
                }),
            )
            .encode()
            .unwrap()
        };

        // Alice sends pose_seq = 5 -> ModernCarol receives it immediately with stamped player_id,
        // preserved header seq/timestamp, and clothing intact; LegacyBob gets NOTHING.
        let out = srv.on_datagram(addr(1), &make_pose(20, 5), t0 + Duration::from_millis(30));
        let carol_pkts = decode_for(&out, addr(3));
        assert_eq!(carol_pkts.len(), 1);
        assert_eq!(carol_pkts[0].header.seq, 20);
        assert_eq!(carol_pkts[0].header.timestamp_ms, 1000 + 5 * 33);
        let Payload::PlayerPose(got) = &carol_pkts[0].payload else {
            panic!("expected PlayerPose");
        };
        assert_eq!(got.player_id, alice_id);
        assert_eq!(got.pose_seq, 5);
        assert_eq!(got.bones.len(), 155);
        assert!(got.has_clothing(), "close peer must keep optional clothing");

        assert!(
            decode_for(&out, addr(2)).is_empty(),
            "legacy client without PED_POSE must never receive PlayerPose"
        );

        // Latest-wins: stale pose_seq = 4 and duplicate pose_seq = 5 are dropped.
        assert!(srv.on_datagram(addr(1), &make_pose(21, 4), t0 + Duration::from_millis(40)).is_empty());
        assert!(srv.on_datagram(addr(1), &make_pose(22, 5), t0 + Duration::from_millis(50)).is_empty());

        // Newer pose_seq = 6 relays immediately.
        let out2 = srv.on_datagram(addr(1), &make_pose(23, 6), t0 + Duration::from_millis(63));
        assert_eq!(decode_for(&out2, addr(3)).len(), 1);
        assert!(decode_for(&out2, addr(2)).is_empty());

        // Spoofed pose from LegacyBob (who never negotiated PED_POSE) is ignored.
        let spoof_out = srv.on_datagram(addr(2), &make_pose(30, 1), t0 + Duration::from_millis(70));
        assert!(spoof_out.is_empty());
    }

    #[test]
    fn player_pose_distance_tiered_rates_and_clothing_stripping() {
        use vicelink_mp_proto::{BoneRotation, ClothingPartPose, pose_flag};

        let t0 = Instant::now();
        let mut srv = Server::new(Config { pose_tiers: crate::config::PoseRelayTiers { close_m: 25.0, mid_m: 60.0, ..Default::default() }, ..Config::default() }, t0);

        // Sender at origin; 4 modern recipients at 15 m (Close), 40 m (Mid), 90 m (Far), 150 m (Culled).
        let _ = srv.on_datagram(addr(1), &hello_bytes(1, "Sender"), t0);
        let _ = srv.on_datagram(addr(2), &hello_bytes(2, "ClosePeer"), t0);
        let _ = srv.on_datagram(addr(3), &hello_bytes(3, "MidPeer"), t0);
        let _ = srv.on_datagram(addr(4), &hello_bytes(4, "FarPeer"), t0);
        let _ = srv.on_datagram(addr(5), &hello_bytes(5, "CulledPeer"), t0);

        for (idx, x) in [(1u8, 0.0f32), (2, 15.0), (3, 40.0), (4, 90.0), (5, 150.0)] {
            let st = Packet::new(
                10,
                0,
                0,
                100,
                Payload::PlayerState(PlayerStateMsg {
                    player_id: 0,
                    state: PlayerState { pos: [x, 0.0, 0.0], ..PlayerState::default() },
                }),
            )
            .encode()
            .unwrap();
            let _ = srv.on_datagram(addr(idx), &st, t0 + Duration::from_millis(10));
        }

        let mut close_rx = 0usize;
        let mut mid_rx = 0usize;
        let mut far_rx = 0usize;
        let mut culled_rx = 0usize;
        let mut close_clothing_seen = 0usize;
        let mut mid_clothing_seen = 0usize;
        let mut far_clothing_seen = 0usize;

        // Stream 1 second of 30 Hz poses (frames 0..30, keyframe every 15 frames).
        for frame in 0..30u16 {
            let is_kf = frame % 15 == 0;
            let flags = if is_kf { pose_flag::KEYFRAME } else { pose_flag::DELTA };
            let bones: Vec<BoneRotation> = (0..(if is_kf { 150u16 } else { 50u16 }))
                .map(|i| BoneRotation::new(i, [0.0, 0.0, 0.0, 1.0]))
                .collect();
            let raw = Packet::new(
                100 + frame,
                0,
                0,
                u32::from(frame) * 33,
                Payload::PlayerPose(PlayerPoseMsg {
                    player_id: 0,
                    pose_seq: frame + 1,
                    sender_timestamp_ms: u32::from(frame) * 33,
                    model_hash: 0xFBF1_DAE4_1545_B75D,
                    bone_set_id: 0x560,
                    flags,
                    bones,
                    positions: Vec::new(),
                    clothing_parts: vec![ClothingPartPose {
                        part_hash: 0x1111,
                        bones: vec![BoneRotation::new(0, [0.0, 0.0, 0.0, 1.0])],
                    }],
                    ..PlayerPoseMsg::default()
                }),
            )
            .encode()
            .unwrap();

            let now = t0 + Duration::from_millis(20 + u64::from(frame) * 33);
            let out = srv.on_datagram(addr(1), &raw, now);

            for p in decode_for(&out, addr(2)) {
                close_rx += 1;
                if let Payload::PlayerPose(m) = p.payload
                    && m.has_clothing()
                {
                    close_clothing_seen += 1;
                }
            }
            for p in decode_for(&out, addr(3)) {
                mid_rx += 1;
                if let Payload::PlayerPose(m) = p.payload
                    && m.has_clothing()
                {
                    mid_clothing_seen += 1;
                }
            }
            for p in decode_for(&out, addr(4)) {
                far_rx += 1;
                if let Payload::PlayerPose(m) = p.payload
                    && m.has_clothing()
                {
                    far_clothing_seen += 1;
                }
            }
            culled_rx += decode_for(&out, addr(5)).len();
        }

        assert_eq!(close_rx, 30, "Close (<= 25 m) must receive full 30 Hz");
        assert!(
            (15..=16).contains(&mid_rx),
            "Mid (25..60 m) must receive ~15 Hz (+ keyframe guarantee), got {mid_rx}"
        );
        assert!(
            (10..=11).contains(&far_rx),
            "Far (60..120 m) must receive ~10 Hz, got {far_rx}"
        );
        assert_eq!(culled_rx, 0, "Culled (> 120 m) must receive 0 Hz");
        assert_eq!(close_clothing_seen, 30, "Close peer must retain optional clothing");
        assert_eq!(mid_clothing_seen, 0, "Mid peer must have clothing stripped");
        assert_eq!(far_clothing_seen, 0, "Far peer must have clothing stripped");
    }

    #[test]
    fn player_pose_crowd_limit_gives_the_sixth_nearest_half_rate() {
        use vicelink_mp_proto::{BoneRotation, pose_flag};

        let t0 = Instant::now();
        let mut srv = Server::new(Config::default(), t0);
        // Viewer at x = 0; six posing players at 1..6 m. The one at 6 m is 6th nearest (rank 5).
        for idx in 1u8..=7 {
            let _ = srv.on_datagram(addr(idx), &hello_bytes(u32::from(idx), &format!("P{idx}")), t0);
            let st = Packet::new(10, 0, 0, 100, Payload::PlayerState(PlayerStateMsg {
                player_id: 0,
                state: PlayerState { pos: [f32::from(idx - 1), 0.0, 0.0], ..PlayerState::default() },
            }))
            .encode()
            .unwrap();
            let _ = srv.on_datagram(addr(idx), &st, t0 + Duration::from_millis(10));
        }
        let mut viewer_rx = 0usize;
        let mut near_rx = 0usize;
        for frame in 0..30u16 {
            let raw = Packet::new(100 + frame, 0, 0, u32::from(frame) * 33, Payload::PlayerPose(PlayerPoseMsg {
                pose_seq: frame + 1,
                model_hash: 0xFBF1_DAE4_1545_B75D,
                bone_set_id: 0x560,
                flags: if frame == 0 { pose_flag::KEYFRAME } else { pose_flag::DELTA },
                bones: vec![BoneRotation::new(0, [0.0, 0.0, 0.0, 1.0])],
                ..PlayerPoseMsg::default()
            }))
            .encode()
            .unwrap();
            let out = srv.on_datagram(addr(7), &raw, t0 + Duration::from_millis(20 + u64::from(frame) * 33));
            viewer_rx += decode_for(&out, addr(1)).len();
            near_rx += decode_for(&out, addr(6)).len(); // at 4 m: the sender is its nearest
        }
        assert!((15..=16).contains(&viewer_rx), "6th nearest must be capped to ~15 Hz, got {viewer_rx}");
        assert_eq!(near_rx, 30, "the nearest player keeps the full rate");
    }

    #[test]
    fn player_pose_8_player_byte_budget() {
        use vicelink_mp_proto::{BoneRotation, POSE_KEYFRAME_INTERVAL, pose_flag};

        let t0 = Instant::now();
        let mut srv = Server::new(Config { max_players: 8, pose_tiers: crate::config::PoseRelayTiers { close_m: 25.0, mid_m: 60.0, ..Default::default() }, ..Config::default() }, t0);

        // 8 modern players spread along a realistic street:
        // cluster A at x = 0, 8, 16, 22 m; mid group at x = 45, 55, 65 m; far player at x = 105 m.
        let positions: [f32; 8] = [0.0, 8.0, 16.0, 22.0, 45.0, 55.0, 65.0, 105.0];
        for i in 0..8u8 {
            let _ = srv.on_datagram(addr(i + 1), &hello_bytes(u32::from(i + 1), &format!("P{}", i + 1)), t0);
            let st = Packet::new(
                10,
                0,
                0,
                100,
                Payload::PlayerState(PlayerStateMsg {
                    player_id: 0,
                    state: PlayerState {
                        pos: [positions[i as usize], 0.0, 0.0],
                        ..PlayerState::default()
                    },
                }),
            )
            .encode()
            .unwrap();
            let _ = srv.on_datagram(addr(i + 1), &st, t0 + Duration::from_millis(5));
        }

        // Simulate 1 full second (30 frames @ 33 ms) of all 8 players actively streaming
        // 160-bone keyframes every 15 frames (2 Hz) + 55-bone sparse deltas (28 Hz).
        let mut rx_bytes_per_client = [0usize; 8];
        let mut total_server_tx_bytes = 0usize;
        let mut total_client_tx_bytes = 0usize;

        for frame in 0..30u16 {
            let is_kf = frame % POSE_KEYFRAME_INTERVAL == 0;
            let bone_count = if is_kf { 160u16 } else { 55u16 };
            let flags = if is_kf { pose_flag::KEYFRAME } else { pose_flag::DELTA };
            let bones: Vec<BoneRotation> = (0..bone_count)
                .map(|b| BoneRotation::new(b, [0.0, 0.0, 0.0, 1.0]))
                .collect();

            let now = t0 + Duration::from_millis(20 + u64::from(frame) * 33);
            for sender_i in 0..8u8 {
                let raw = Packet::new(
                    100 + frame,
                    0,
                    0,
                    u32::from(frame) * 33,
                    Payload::PlayerPose(PlayerPoseMsg {
                        player_id: 0,
                        pose_seq: frame + 1,
                        sender_timestamp_ms: u32::from(frame) * 33,
                        model_hash: 0xFBF1_DAE4_1545_B75D,
                        bone_set_id: 0x560,
                        flags,
                        bones: bones.clone(),
                        ..PlayerPoseMsg::default()
                    }),
                )
                .encode()
                .unwrap();
                assert!(raw.len() <= vicelink_mp_proto::MAX_PACKET_SIZE);
                if sender_i == 0 {
                    total_client_tx_bytes += raw.len();
                }

                let out = srv.on_datagram(addr(sender_i + 1), &raw, now);
                for (dst, bytes) in out {
                    total_server_tx_bytes += bytes.len();
                    let dst_idx = (dst.port() - 30_001) as usize;
                    rx_bytes_per_client[dst_idx] += bytes.len();
                }
            }
        }

        let max_client_rx_bytes = *rx_bytes_per_client.iter().max().unwrap();
        // Single-player TX (~14 kB/s) is less than half of the reference mod's ~31 kB/s.
        assert!(
            total_client_tx_bytes <= 18_000,
            "single player 160-bone TX {total_client_tx_bytes} B/s exceeded 18 kB/s"
        );
        // With 8 players and distance-tiered 30/15/10/0 Hz relay, peak client RX stays <= 80 kB/s
        // and total server egress stays <= 550 kB/s (< 4.5 Mbps, comfortable on home upload / Tunnel).
        assert!(
            max_client_rx_bytes <= 80_000,
            "8-player peak client RX {max_client_rx_bytes} B/s exceeded 80 kB/s"
        );
        assert!(
            total_server_tx_bytes <= 550_000,
            "8-player server TX {total_server_tx_bytes} B/s exceeded 550 kB/s"
        );
        assert!(
            rx_bytes_per_client[7] < rx_bytes_per_client[0],
            "far player at 105 m ({} B/s) must receive less pose data than clustered player ({} B/s)",
            rx_bytes_per_client[7],
            rx_bytes_per_client[0]
        );
    }

    fn gate_events(out: &[Datagram], n: u8) -> Vec<SessionEvent> {
        events_for(out, addr(n)).iter().filter_map(decode_session_event).collect()
    }

    /// The rules version in the `$VLMP:RL` lines `n` got, if any.
    fn rules_shown(out: &[Datagram], n: u8) -> Option<String> {
        gate_events(out, n).into_iter().find_map(|e| match e {
            SessionEvent::RulesPart { version, .. } => Some(version),
            _ => None,
        })
    }

    fn gate_done(out: &[Datagram], n: u8) -> bool {
        gate_events(out, n).contains(&SessionEvent::GateDone)
    }

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("g2mp_gate_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn rules_hold_a_player_until_they_agree_and_again_after_a_change() {
        let t0 = Instant::now();
        let dir = temp_dir("rules");
        std::fs::write(dir.join("rules.txt"), "1. Be nice\n2. No cheats\n").unwrap();
        let cfg = Config { rules_file: Some(dir.join("rules.txt")), ..Config::default() };
        let mut srv = Server::new(cfg, t0);
        let version = srv.rules.version().to_owned();
        // Bob has no rules to agree to yet? He does: everyone does. Bob agrees first.
        let out = srv.on_datagram(addr(1), &hello_bytes(1, "Bob"), t0);
        assert_eq!(rules_shown(&out, 1).as_deref(), Some(version.as_str()));
        let _ = srv.on_datagram(addr(1), &chat_pkt(2, 0, &format!("/rules accept {version}")), t0);
        assert!(srv.clients[0].hold.is_none());
        // Ann joins and is held.
        let out = srv.on_datagram(addr(2), &hello_bytes(2, "Ann"), t0);
        assert!(rules_shown(&out, 2).is_some() && srv.held(1));
        // Nothing Ann sends reaches Bob: no state, no chat, no command but the gate's.
        let out = srv.on_datagram(addr(2), &pos_pkt(2, 1.0), t0);
        assert!(decode_for(&out, addr(1)).is_empty(), "a held player's state is not relayed");
        assert!(srv.clients[1].last_state.is_none());
        let out = srv.on_datagram(addr(2), &chat_pkt(3, 0, "hello"), t0);
        assert!(events_for(&out, addr(1)).is_empty(), "nor their chat");
        let out = srv.on_datagram(addr(2), &chat_pkt(4, 1, "/me waves"), t0);
        assert!(events_for(&out, addr(1)).is_empty() && events_for(&out, addr(2)).is_empty(), "nor other commands");
        // Staff tools wait too: /invisible and /spectate are dropped before any permission check.
        for (i, cmd) in ["/invisible on", "/spectate Bob"].iter().enumerate() {
            let out = srv.on_datagram(addr(2), &chat_pkt(5 + i as u16, 2 + i as u16, cmd), t0);
            assert!(events_for(&out, addr(2)).is_empty(), "{cmd}");
        }
        assert!(!srv.clients[1].tools.invisible && !srv.clients[1].tools.spectate_hid);
        // A stale version shows the rules again; the right one lets her in.
        let out = srv.on_datagram(addr(2), &chat_pkt(7, 4, "/rules accept 0000000000000000"), t0);
        assert!(rules_shown(&out, 2).is_some() && srv.held(1));
        let out = srv.on_datagram(addr(2), &chat_pkt(8, 5, &format!("/rules accept {version}")), t0);
        assert!(gate_done(&out, 2) && !srv.held(1));
        let out = srv.on_datagram(addr(2), &pos_pkt(9, 1.0), t0);
        assert_eq!(decode_for(&out, addr(1)).len(), 1, "relayed once she agreed");
        assert_eq!(srv.players.rules_of("name:ann"), Some(version.as_str()), "kept with her player number");
        // A rejoin is not asked again.
        let _ = srv.kick_by_name("Ann", None, t0);
        let out = srv.on_datagram(addr(2), &hello_bytes(3, "Ann"), t0);
        assert!(rules_shown(&out, 2).is_none() && !srv.clients.iter().any(|c| c.hold.is_some()));
        // The owner adds a rule live: online players are told, and asked on their next join.
        let out = srv.console_command("rules add 3. لا سب", t0);
        assert_eq!(srv.take_console_out(), vec!["Added as rule line 3".to_owned()]);
        assert!(infos(&out, 2).iter().any(|l| l.starts_with("The server rules changed")));
        assert_eq!(std::fs::read_to_string(dir.join("rules.txt")).unwrap(), "1. Be nice\n2. No cheats\n3. لا سب\n");
        assert_eq!(srv.audit_log.last(1)[0].action, "rules add");
        let _ = srv.kick_by_name("Ann", None, t0);
        let out = srv.on_datagram(addr(2), &hello_bytes(4, "Ann"), t0);
        let v2 = srv.rules.version().to_owned();
        assert_ne!(v2, version);
        assert_eq!(rules_shown(&out, 2).as_deref(), Some(v2.as_str()), "asked again after the change");
        // Only staff with the rules permission edit them.
        let out = srv.on_datagram(addr(1), &chat_pkt(3, 1, "/rules clear"), t0);
        assert_eq!(infos(&out, 1), vec!["You can't change the rules (needs the rules permission)".to_owned()]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_player_who_never_agrees_is_kicked_after_the_timeout_and_old_mods_are_refused() {
        let t0 = Instant::now();
        let dir = temp_dir("timeout");
        std::fs::write(dir.join("rules.txt"), "Be nice").unwrap();
        let mut srv = Server::new(Config { rules_file: Some(dir.join("rules.txt")), ..Config::default() }, t0);
        let _ = srv.on_datagram(addr(1), &hello_bytes(1, "Idle"), t0);
        // Their game keeps the session alive (pings, states) while they don't answer.
        let mut at = t0;
        while at < t0 + gate::GATE_TIMEOUT - Duration::from_secs(5) {
            at += Duration::from_secs(5);
            let _ = srv.on_datagram(addr(1), &pos_pkt(2, 0.0), at);
            assert!(refusal(&srv.tick(at), 1).is_none(), "not kicked before the timeout");
        }
        let out = srv.tick(t0 + gate::GATE_TIMEOUT);
        assert_eq!(refusal(&out, 1).as_deref(), Some(gate::RULES_NOT_ACCEPTED));
        assert!(srv.clients.is_empty());
        // A mod that can't show the rules can never get in: refused at the door with the reason.
        let old = Packet::new(1, 0, 0, 10, Payload::Hello(Hello { nonce: 9, mp_version: MP_VERSION.into(), player_name: "Old".into(), caps: caps::ALL_V3 & !caps::SERVER_GATE, password: String::new(), host_key: None }))
            .encode()
            .unwrap();
        let out = srv.on_datagram(addr(2), &old, t0);
        assert!(refusal(&out, 2).unwrap().contains("update Vice Link"));
        assert!(srv.clients.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Ticks until `n` gets a refusal or a session event matching `f` (hashing runs on threads);
    /// gives up after 10 s.
    fn wait_for(srv: &mut Server, t: Instant, mut f: impl FnMut(&[Datagram]) -> bool) -> Vec<Datagram> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let out = srv.tick(t);
            if f(&out) {
                return out;
            }
            assert!(Instant::now() < deadline, "no answer from the account worker in 10 s");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn prompt_note(out: &[Datagram], n: u8) -> Option<String> {
        gate_events(out, n).into_iter().find_map(|e| match e {
            SessionEvent::AccountPrompt { note } => Some(note),
            _ => None,
        })
    }

    #[test]
    fn server_accounts_register_sign_in_lock_out_and_key_the_player_data() {
        let t0 = Instant::now();
        let dir = temp_dir("accounts");
        std::fs::write(dir.join("rules.txt"), "Be nice").unwrap();
        let cfg = Config {
            server_accounts: true,
            accounts_file: Some(dir.join("server_accounts.txt")),
            rules_file: Some(dir.join("rules.txt")),
            accounts_url: "https://list.example.workers.dev".into(),
            ..Config::default()
        };
        let mut srv = Server::new(cfg, t0);
        let out = srv.on_datagram(addr(1), &hello_bytes(1, "Tide"), t0);
        assert!(prompt_note(&out, 1).is_some(), "asked to sign in first");
        assert!(infos(&out, 1).iter().any(|l| l.contains("never reuse")), "warned about reused passwords");
        assert!(rules_shown(&out, 1).is_none(), "rules come after signing in");
        // Weak passwords and bad names are refused before any hashing.
        let out = srv.on_datagram(addr(1), &chat_pkt(2, 0, "/account register Tide password1234"), t0);
        assert!(prompt_note(&out, 1).unwrap().starts_with("Password too weak"));
        let out = srv.on_datagram(addr(1), &chat_pkt(3, 1, "/account register T Blue-Kettle-93!"), t0);
        assert!(prompt_note(&out, 1).unwrap().starts_with("A name has"));
        // Fluxer tickets are ignored on a server-account server.
        let out = srv.on_datagram(addr(1), &chat_pkt(4, 2, &format!("/auth {}", "a".repeat(32))), t0);
        assert!(infos(&out, 1).is_empty());
        let _ = srv.on_datagram(addr(1), &chat_pkt(5, 3, "/account register Tide Blue-Kettle-93!"), t0);
        let out = wait_for(&mut srv, t0, |o| rules_shown(o, 1).is_some());
        assert!(infos(&out, 1).contains(&"Signed in as Tide".to_owned()));
        assert_eq!(srv.clients[0].account_id.as_deref(), Some("acct:1"));
        assert_eq!(srv.clients[0].number_key.as_deref(), Some("acct:1"), "number and money saved by account");
        let version = srv.rules.version().to_owned();
        let out = srv.on_datagram(addr(1), &chat_pkt(6, 4, &format!("/rules accept {version}")), t0);
        assert!(gate_done(&out, 1));
        let saved = std::fs::read_to_string(dir.join("server_accounts.txt")).unwrap();
        assert!(saved.contains("\tTide\tactive\t") && saved.contains("$argon2id$") && !saved.contains("Blue-Kettle"), "{saved}");
        // A staff role kept under the account counts for that account.
        srv.console_command("staff add Tide moderator", t0);
        assert_eq!(srv.role_of(srv.clients[0].id).0, crate::session_events::role::MODERATOR);

        // Someone else tries the name with wrong passwords: 5 lock their address, then a kick.
        let guesser = SocketAddr::from(([203, 0, 113, 5], 5000));
        let _ = srv.on_datagram(guesser, &hello_bytes(7, "Guess"), t0);
        let mut seq = 1u16;
        let mut kicked = None;
        for i in 0..guard::MAX_TRIES {
            seq += 1;
            let _ = srv.on_datagram(guesser, &chat_pkt(seq, seq - 2, &format!("/account login Tide wrong-{i}")), t0);
            let out = wait_for(&mut srv, t0, |o| prompt_note_at(o, guesser).is_some() || refusal_at(o, guesser).is_some());
            kicked = refusal_at(&out, guesser);
            if i + 1 < guard::MAX_TRIES {
                assert_eq!(prompt_note_at(&out, guesser).as_deref(), Some("Wrong name or password"));
            }
        }
        assert_eq!(kicked.as_deref(), Some("Too many wrong passwords: try again in 15 min"));
        // Even the right password waits now.
        let _ = srv.on_datagram(guesser, &hello_bytes(8, "Guess"), t0);
        let out = srv.on_datagram(guesser, &chat_pkt(2, 0, "/account login Tide Blue-Kettle-93!"), t0);
        assert_eq!(refusal_at(&out, guesser).as_deref(), Some("Too many wrong passwords: try again in 15 min"));

        // After a restart the account, its number and the agreed rules are still there.
        let _ = srv.kick_by_name("Tide", None, t0);
        let players = srv.players.rules_of("acct:1").map(str::to_owned);
        assert_eq!(players.as_deref(), Some(version.as_str()));
        let mut back = Server::new(srv.cfg.clone(), t0);
        assert_eq!(back.accounts.get("tide").map(|a| a.id), Some(1));
        let _ = back.on_datagram(addr(1), &hello_bytes(9, "AnyName"), t0);
        let _ = back.on_datagram(addr(1), &chat_pkt(2, 0, "/account login tide Blue-Kettle-93!"), t0);
        let out = wait_for(&mut back, t0, |o| gate_done(o, 1) || rules_shown(o, 1).is_some());
        assert!(rules_shown(&out, 1).is_some(), "players.txt is memory-only here, so the rules are asked again");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn prompt_note_at(out: &[Datagram], to: SocketAddr) -> Option<String> {
        events_for(out, to).iter().filter_map(decode_session_event).find_map(|e| match e {
            SessionEvent::AccountPrompt { note } => Some(note),
            _ => None,
        })
    }

    #[test]
    fn join_requests_wait_for_approval_and_a_whitelist_takes_only_allowed_names() {
        use crate::config::AccountApproval;
        let t0 = Instant::now();
        let mut srv = Server::new(Config { server_accounts: true, account_approval: AccountApproval::Request, ..Config::default() }, t0);
        let _ = srv.on_datagram(addr(1), &hello_bytes(1, "Neo"), t0);
        let _ = srv.on_datagram(addr(1), &chat_pkt(2, 0, "/account register Neo Blue-Kettle-93!"), t0);
        let out = wait_for(&mut srv, t0, |o| refusal(o, 1).is_some());
        assert!(refusal(&out, 1).unwrap().starts_with("Join request sent"));
        srv.console_command("accounts", t0);
        assert!(srv.take_console_out()[0].contains("Waiting: Neo"));
        // Signing in before approval: told to wait (only after the right password).
        let _ = srv.on_datagram(addr(1), &hello_bytes(3, "Neo"), t0);
        let _ = srv.on_datagram(addr(1), &chat_pkt(2, 0, "/account login neo Blue-Kettle-93!"), t0);
        let out = wait_for(&mut srv, t0, |o| refusal(o, 1).is_some());
        assert!(refusal(&out, 1).unwrap().contains("waits for staff approval"));
        srv.console_command("accounts approve neo", t0);
        assert_eq!(srv.take_console_out(), vec!["Neo approved: they can sign in now".to_owned()]);
        let _ = srv.on_datagram(addr(1), &hello_bytes(4, "Neo"), t0);
        let _ = srv.on_datagram(addr(1), &chat_pkt(2, 0, "/account login neo Blue-Kettle-93!"), t0);
        let out = wait_for(&mut srv, t0, |o| gate_done(o, 1));
        assert!(infos(&out, 1).contains(&"Signed in as Neo".to_owned()));
        assert_eq!(srv.audit_log.last(1)[0].action, "accounts approve");

        let mut wl = Server::new(Config { server_accounts: true, account_approval: AccountApproval::Whitelist, ..Config::default() }, t0);
        let _ = wl.on_datagram(addr(2), &hello_bytes(1, "Zed"), t0);
        let out = wl.on_datagram(addr(2), &chat_pkt(2, 0, "/account register Zed Blue-Kettle-93!"), t0);
        assert!(prompt_note(&out, 2).unwrap().contains("only takes names its staff allowed"));
        wl.console_command("accounts allow Zed", t0);
        assert_eq!(wl.take_console_out(), vec!["Zed may register now".to_owned()]);
        let out = wl.on_datagram(addr(2), &chat_pkt(3, 1, "/account login Zed Blue-Kettle-93!"), t0);
        assert!(prompt_note(&out, 2).is_none(), "answered by the worker, not at once");
        let out = wait_for(&mut wl, t0, |o| prompt_note(o, 2).is_some());
        assert_eq!(prompt_note(&out, 2).as_deref(), Some("Wrong name or password"), "an allowed name has no password yet");
        let _ = wl.on_datagram(addr(2), &chat_pkt(4, 2, "/account register Zed Blue-Kettle-93!"), t0);
        let out = wait_for(&mut wl, t0, |o| gate_done(o, 2));
        assert_eq!(wl.clients[0].account_id.as_deref(), Some("acct:1"));
        assert!(infos(&out, 2).contains(&"Signed in as Zed".to_owned()));
        // Players can't manage accounts.
        let out = wl.on_datagram(addr(2), &chat_pkt(5, 3, "/accounts approve x1x"), t0);
        assert_eq!(infos(&out, 2), vec!["You can't manage accounts (needs the accounts permission)".to_owned()]);
    }

    #[test]
    fn status_query_answers_names_and_rules_within_its_size_and_is_rate_limited() {
        let t0 = Instant::now();
        let cfg = Config { password: "pw".into(), npc_sync: true, ..Config::default() };
        let mut srv = Server::new(cfg, t0);
        let _ = srv.on_datagram(addr(1), &hello_pw(1, "Ana", "pw"), t0);
        let _ = srv.on_datagram(addr(2), &hello_pw(2, "Ben", "pw"), t0);
        srv.clients[1].tools.invisible = true;
        let ask = |status: bool, nonce: u64| Packet::new(0, 0, 0, 0, Payload::InfoRequest(InfoRequest { nonce, status })).encode().unwrap();
        let far = SocketAddr::from(([198, 51, 100, 7], 50_000));
        let t1 = t0 + Duration::from_secs(90);
        let q = ask(true, 77);
        let out = srv.on_datagram(far, &q, t1);
        assert_eq!(out.len(), 1);
        assert!(out[0].1.len() <= q.len(), "never more bytes than the query");
        let Payload::InfoResponse(r) = Packet::decode(&out[0].1).unwrap().payload else { panic!() };
        let st = r.status.unwrap();
        assert_eq!((r.nonce, r.players, st.password, st.shared_people, st.coop, st.uptime_s), (77, 2, true, true, false, 90));
        assert_eq!(st.player_names, vec!["Ana".to_owned()], "invisible staff are not named");
        // A plain query gets the answer older mods know (no status bytes).
        let out = srv.on_datagram(far, &ask(false, 78), t1);
        let Payload::InfoResponse(r) = Packet::decode(&out[0].1).unwrap().payload else { panic!() };
        assert!(r.status.is_none());
        // One IP: a burst, then nothing until its bucket refills.
        let answered = (0..20).filter(|i| !srv.on_datagram(far, &ask(true, *i), t1).is_empty()).count();
        assert_eq!(answered, 6, "8 in the burst, 2 used above");
        assert!(!srv.on_datagram(SocketAddr::from(([198, 51, 100, 8], 1)), &ask(true, 1), t1).is_empty(), "other IPs still answered");
    }
}

/// The refusal a player sees when their Vice Link differs from the server's.
fn update_message(client: &str, server: &str) -> String {
    let parse = |v: &str| v.trim_start_matches(['v', 'V']).split('.').map(|p| p.parse::<u32>().unwrap_or(0)).collect::<Vec<_>>();
    if parse(client) < parse(server) {
        format!("Vice Link {server} is out! This server runs it. Update yours (you have {client}) to join.")
    } else {
        format!("This server still runs Vice Link {server} (you have {client}). Ask the host to update.")
    }
}

#[cfg(test)]
mod update_message_tests {
    #[test]
    fn older_client_is_told_to_update_newer_client_is_told_the_host_must() {
        assert!(super::update_message("0.20.0", "0.21.0").starts_with("Vice Link 0.21.0 is out!"));
        assert!(super::update_message("0.9.0", "0.10.0").contains("Update yours"));
        assert!(super::update_message("0.22.0", "0.21.0").contains("Ask the host to update"));
    }
}
