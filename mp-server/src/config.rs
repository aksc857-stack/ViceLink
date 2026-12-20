// SPDX-License-Identifier: GPL-3.0-or-later
//! Configuration, optional INI loading, and relay distance-culling seam for `mp-server`.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use vicelink_mp_proto::math::vec3_dist;
use vicelink_mp_proto::{
    DEFAULT_PLAYER_TICK_HZ, DEFAULT_TRAFFIC_TICK_HZ, DEFAULT_VEHICLE_TICK_HZ, MAX_NAME_BYTES,
    MAX_PASSWORD_BYTES, MAX_SERVER_NAME_BYTES, caps,
};

use crate::logging::Logger;

/// Default UDP port for GotTwoApples MP v3 sessions.
pub const DEFAULT_PORT: u16 = 27460;
/// Default maximum simultaneous players.
pub const DEFAULT_MAX_PLAYERS: u8 = 8;
/// Most players in a co-op session.
pub const COOP_MAX_PLAYERS: u8 = 6;

/// Hard upper bound for `max_players` in configuration (fits the `u8` player counts on the wire).
pub const MAX_PLAYERS_LIMIT: u8 = 200;
/// Default client inactivity timeout (seconds).
pub const DEFAULT_TIMEOUT_SECS: u64 = 10;
/// Default server settings file name beside the standalone executable.
pub const CONFIG_FILE_NAME: &str = "vicelink-mp-server.ini";

/// Distance tier assigned to a `(sender, recipient)` pair for [`vicelink_mp_proto::PacketType::PlayerPose`] relay.
/// Ordered from the highest rate to none.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum PoseRelayTier {
    /// `0 ..= close_m` (default `<= 25 m`): full rate (`30 Hz`) including optional clothing rotations.
    Close,
    /// `close_m < d <= mid_m` (default `25..=60 m`): half rate (`15 Hz`), clothing stripped.
    Mid,
    /// `mid_m < d <= far_m` (default `60..=120 m`): third rate (`10 Hz`), clothing stripped.
    Far,
    /// `d > far_m` (default `> 120 m`): culled (`0 Hz`; receiver uses `PlayerState` task fallback).
    Culled,
}

/// Distance-tiered relay schedule for immediate unreliable `PlayerPose` forwarding.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PoseRelayTiers {
    /// Close-range upper distance bound in metres (default `25.0 m`).
    pub close_m: f32,
    /// Mid-range upper distance bound in metres (default `60.0 m`).
    pub mid_m: f32,
    /// Far-range upper distance bound in metres (default `120.0 m`).
    pub far_m: f32,
    /// Minimum relay interval at close range (default `0 ms` = pass every packet up to sender rate).
    pub close_interval: Duration,
    /// Minimum relay interval at mid range (default `60 ms` -> `15 Hz` at `30 Hz` input with jitter margin).
    pub mid_interval: Duration,
    /// Minimum relay interval at far range (default `90 ms` -> `10 Hz` at `30 Hz` input with jitter margin).
    pub far_interval: Duration,
    /// Minimum interval between keyframe-bypass forwards on mid/far tiers (default `400 ms`).
    pub keyframe_bypass_cooldown: Duration,
}

impl Default for PoseRelayTiers {
    fn default() -> Self {
        Self {
            // 0.25.0: full rate to every posing player (120 m); the crowd limit still thins a crowd.
            close_m: 120.0,
            mid_m: 120.0,
            far_m: 120.0,
            close_interval: Duration::ZERO,
            mid_interval: Duration::from_millis(60),
            far_interval: Duration::from_millis(90),
            keyframe_bypass_cooldown: Duration::from_millis(400),
        }
    }
}

/// Crowd limit on poses (0.21.0, after sixm's feed): per viewer, the nearest
/// [`POSE_FULL_NEAREST`] posing players keep their distance rate, the next ones up to
/// [`POSE_MID_NEAREST`] get at most the mid rate, up to [`POSE_FAR_NEAREST`] at most the far rate,
/// and the rest no poses (their copies use the `PlayerState` animation fallback). With 4 or fewer
/// players within `far_m` nothing changes.
pub const POSE_FULL_NEAREST: usize = 4;
pub const POSE_MID_NEAREST: usize = 10;
pub const POSE_FAR_NEAREST: usize = 20;
/// How often each viewer's nearest list is rebuilt.
pub const POSE_RANK_REFRESH: Duration = Duration::from_millis(250);

impl PoseRelayTier {
    /// The tier after the crowd limit, for a sender at `rank` (0 = nearest) in the viewer's
    /// nearest list, or `None` when it is not in the list.
    pub fn crowd_capped(self, rank: Option<usize>) -> Self {
        let cap = match rank {
            Some(r) if r < POSE_FULL_NEAREST => Self::Close,
            Some(r) if r < POSE_MID_NEAREST => Self::Mid,
            Some(r) if r < POSE_FAR_NEAREST => Self::Far,
            _ => Self::Culled,
        };
        self.max(cap)
    }
}

impl PoseRelayTiers {
    /// Classifies a Euclidean distance in metres into a [`PoseRelayTier`].
    #[inline]
    pub fn classify(&self, distance_m: f32) -> PoseRelayTier {
        if !distance_m.is_finite() || distance_m <= self.close_m {
            PoseRelayTier::Close
        } else if distance_m <= self.mid_m {
            PoseRelayTier::Mid
        } else if distance_m <= self.far_m {
            PoseRelayTier::Far
        } else {
            PoseRelayTier::Culled
        }
    }

    /// Returns the minimum inter-packet relay interval for `tier`, or `None` when culled (`0 Hz`).
    #[inline]
    pub fn min_interval(&self, tier: PoseRelayTier) -> Option<Duration> {
        match tier {
            PoseRelayTier::Close => Some(self.close_interval),
            PoseRelayTier::Mid => Some(self.mid_interval),
            PoseRelayTier::Far => Some(self.far_interval),
            PoseRelayTier::Culled => None,
        }
    }
}

/// Area of interest for `PlayerState` / `VehicleState` relay: each observer gets a state at a rate
/// set by its distance to the subject. Far players are thinned, never cut, so map blips still move.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StateRelayTiers {
    /// Every update up to this distance (default `60 m`).
    pub full_m: f32,
    /// ~10 Hz up to this distance (default `150 m`).
    pub mid_m: f32,
    /// ~5 Hz up to this distance (default `400 m`); ~1 Hz beyond.
    pub far_m: f32,
    /// Outside each other's zone (default `1000 m`, 0.19.0): only the map blip needs them, one
    /// state every 2.5 s (the mod forgets a player after 8 s of silence).
    pub zone_m: f32,
}

impl Default for StateRelayTiers {
    fn default() -> Self {
        // 0.25.0: every player in your zone at the full 30 a second (60 m before: 10 a second
        // beyond it made everyone a few streets away move in steps).
        Self { full_m: 1000.0, mid_m: 1000.0, far_m: 1000.0, zone_m: 1000.0 }
    }
}

impl StateRelayTiers {
    /// Shortest gap between two states relayed to an observer `distance_m` away. Each is a little
    /// under the nominal period so a 30 Hz stream with jitter still yields 10 / 5 / 1 Hz.
    pub fn min_interval(&self, distance_m: f32) -> Duration {
        let ms = if !distance_m.is_finite() || distance_m <= self.full_m {
            0
        } else if distance_m <= self.mid_m {
            90
        } else if distance_m <= self.far_m {
            190
        } else if distance_m <= self.zone_m {
            990
        } else {
            2490
        };
        Duration::from_millis(ms)
    }
}

/// Optional culling hook deciding whether a state update at `subject_pos` from `sender_id`
/// should be relayed to `recipient_id` (whose last known position is `recipient_pos`).
///
/// By default no culling is active: every update is forwarded immediately to every other client.
pub trait RelayFilter: Send + Sync {
    fn should_relay(
        &self,
        sender_id: u16,
        recipient_id: u16,
        subject_pos: [f32; 3],
        recipient_pos: Option<[f32; 3]>,
    ) -> bool;
}

/// Built-in spherical distance culler implementing [`RelayFilter`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DistanceCuller {
    /// Maximum distance in metres for relaying a state update.
    pub max_distance_m: f32,
}

impl RelayFilter for DistanceCuller {
    fn should_relay(
        &self,
        _sender_id: u16,
        _recipient_id: u16,
        subject_pos: [f32; 3],
        recipient_pos: Option<[f32; 3]>,
    ) -> bool {
        if !self.max_distance_m.is_finite() || self.max_distance_m <= 0.0 {
            return true;
        }
        match recipient_pos {
            Some(rpos) => vec3_dist(subject_pos, rpos) <= self.max_distance_m,
            // Recipients that have not reported a position yet still receive updates.
            None => true,
        }
    }
}

/// Cloneable optional [`RelayFilter`] slot stored in [`Config`].
#[derive(Clone, Default)]
pub struct RelayFilterSlot(pub Option<Arc<dyn RelayFilter>>);

impl RelayFilterSlot {
    pub fn new(filter: impl RelayFilter + 'static) -> Self {
        Self(Some(Arc::new(filter)))
    }

    pub fn is_some(&self) -> bool {
        self.0.is_some()
    }
}

impl fmt::Debug for RelayFilterSlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("RelayFilterSlot").field(&self.0.is_some()).finish()
    }
}

/// Default duel weapons, all from the game's own weapon list (`weapons_table.rs`): Girardi ES9,
/// Wortham W-10, Duke 556, Girardi AZ1200.
pub const DEFAULT_DUEL_LOADOUT: [u32; 4] = [0x362c_337e, 0x241c_85a2, 0x298d_4e30, 0x2e40_179c];

/// Server-list page settings from `server.ini` (0.20.0), checked with the list service's rules.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ListingSettings {
    pub description: String,
    pub tags: Vec<String>,
    pub website: String,
    /// `None`: the default for the hosting mode (shown without a tunnel, hidden with one).
    pub show_address: Option<bool>,
    /// As written in the INI; relative paths are next to the INI.
    pub icon: Option<PathBuf>,
    pub mods: Vec<vicelink_mp_proto::listing::ModInfo>,
}

/// Who may make a server account (`account_approval`, 0.20.0).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccountApproval {
    /// Anyone may register and play at once.
    Open,
    /// Anyone may register; staff approve each new account (a join request) before it plays.
    Request,
    /// Only names staff allowed first (`accounts allow <name>`) may register.
    Whitelist,
}

/// Who may teleport to whom.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TeleportMode {
    Off,
    Ask,
    On,
}

/// The in-game host's secret (0.20.0): the client that sends it in its encrypted HELLO is the
/// host (owner). Only ever in memory: never in server.ini, the list or a log.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct HostKey(pub [u8; 32]);

impl std::fmt::Debug for HostKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("HostKey(..)")
    }
}

/// Full configuration for starting a GotTwoApples MP v3 server (in-process or standalone).
#[derive(Clone, Debug)]
pub struct Config {
    /// In-game host only: recognises the host by key instead of by name ([`HostKey`]).
    pub host_key: Option<HostKey>,
    /// Public server display name (clamped to [`MAX_SERVER_NAME_BYTES`]).
    pub name: String,
    /// Optional configured host display name. When `None`, the first connected player's name is used.
    pub host_name: Option<String>,
    /// UDP port to bind (`0` lets the OS pick an ephemeral port).
    pub port: u16,
    /// Maximum simultaneous connected players (default 8).
    pub max_players: u8,
    /// Whether the server advertises itself as public in `INFO_RESPONSE`.
    pub public: bool,
    /// Player state update rate advertised in `WELCOME` (default 30 Hz).
    pub player_tick_hz: u8,
    /// Vehicle state update rate advertised in `WELCOME` (default 30 Hz).
    pub vehicle_tick_hz: u8,
    /// Traffic entity state update rate advertised in `WELCOME` (default 20 Hz).
    pub traffic_tick_hz: u8,
    /// Inactivity timeout before disconnecting a silent client (default 10 s).
    pub timeout: Duration,
    /// Interval between server-initiated `PING` probes for RTT measurement (default 1 s).
    pub ping_interval: Duration,
    /// Interval between compact roster broadcasts (default 1 s).
    pub roster_interval: Duration,
    /// Capabilities supported by this server (negotiated via `client_caps & server_caps`).
    pub server_caps: u32,
    /// Capability bits that every connecting client MUST advertise (default `0` = none mandatory).
    pub required_caps: u32,
    /// 0.5.0: kick players still in a story character (Jason/Lucia) after
    /// [`crate::server::STORY_CHARACTER_GRACE`] (they get the picker on connect). Default off.
    pub require_character: bool,
    /// 0.5.0: where players come back after a death (nearest to where they died); empty = in place.
    pub spawn_points: Vec<([f32; 3], f32)>,
    /// 0.5.0: `/l` nearby chat reach in metres.
    pub nearby_chat_m: f32,
    /// 0.5.0: `/login <password>` makes a player admin for the session (`/kick`, `/ban`,
    /// `/unban`, `/announce`). Empty = no admins.
    pub admin_password: String,
    /// Proximity voice reach in metres; 0 = voice off (0.5.0).
    pub voice_range_m: f32,
    /// Shared NPCs and zones (0.8.0): grants `caps::NPC_SYNC`. Default off until proven in game.
    pub npc_sync: bool,
    /// Players can hurt and kill each other. A server without a player host (no `host_key`)
    /// decides this itself; before 0.25.0 the first player's game did, and it was lost when they left.
    pub players_hurt_each_other: bool,
    /// Co-op server (0.17.0): grants `caps::COOP` (and shared people); Jason and Lucia one each.
    pub coop: bool,
    /// Free tools (0.19.0): players may give themselves weapons, spawn and tune cars and
    /// teleport to their map waypoint from the Vice Link menu.
    pub free_tools: bool,
    /// 1v1 duels (`/duel`, 0.7.0).
    pub duel: bool,
    /// Kills that win a duel (1..=50).
    pub duel_first_to: u8,
    /// Arena radius in metres around the duel's centre (20..=300).
    pub duel_arena_m: f32,
    /// Duel time limit in minutes (0 = none, at most 120). At the end the most kills wins; equal is a draw.
    pub duel_minutes: u16,
    /// Weapons both duelists get (hashes from the game's weapon list, at most 8).
    pub duel_loadout: Vec<u32>,
    /// `true` (default): each duelist fights with the weapons they carry, nothing given or taken;
    /// `false`: both get `duel_loadout` (it stays in their inventory afterwards).
    pub duel_own_weapons: bool,
    /// `/tp`: `off`, `ask` (the other player accepts) or `on` (0.5.0).
    pub teleport: TeleportMode,
    /// List service that checks `/auth` tickets (0.5.0, https). Empty = no account checks.
    pub accounts_url: String,
    /// 0.5.0: where `/ban` keeps its list (one `name` or `ip:<addr>` per line); `None` = memory only.
    pub bans_file: Option<PathBuf>,
    /// Money and saved weapons per player (`economy.txt` next to `server.ini`, 0.14.0).
    pub economy_file: Option<PathBuf>,
    /// Races (`/race`, 0.21.0).
    pub races: bool,
    /// Who may save race tracks: `all`, `signed_in` (has a player number) or `staff` (rules permission).
    pub race_makers: String,
    /// Race tracks and best times (`races.txt`, 0.21.0).
    pub races_file: Option<PathBuf>,
    /// Team Deathmatch (`/tdm`, 0.25.0).
    pub tdm: bool,
    /// Kills a team needs to win, and the time limit in minutes.
    pub tdm_kills: u16,
    pub tdm_minutes: u16,
    /// Most players on one team.
    pub tdm_team_max: u16,
    /// Seconds before a player comes back after a death.
    pub tdm_respawn_s: u8,
    /// Which enemies show on the map: [`crate::session_events::tdm_blips`].
    pub tdm_enemy_blips: u8,
    /// Weapon sets players pick from: a name and weapon hashes (at most 8 each, 6 sets).
    pub tdm_loadouts: Vec<(String, Vec<u32>)>,
    /// Team Deathmatch maps (`tdm_maps.txt`).
    pub tdm_maps_file: Option<PathBuf>,
    /// `players.txt`: player numbers (0.20.0).
    pub players_file: Option<PathBuf>,
    /// Staff roles (`staff.txt`), staff actions (`audit.txt`) and player reports (`reports.txt`), 0.20.0.
    pub staff_file: Option<PathBuf>,
    pub audit_file: Option<PathBuf>,
    pub reports_file: Option<PathBuf>,
    /// Owners (0.20.0): account ids (`fluxer:<sub>`), or `name:<name>` keys on a server without
    /// account checks. Owners can do everything and only the console can act on them.
    pub owners: Vec<String>,
    /// Owner scripts to run, by name (`scripts/<name>.wasm`); empty = none (docs/SCRIPTING.md).
    pub scripts: Vec<String>,
    /// The `scripts` folder next to `server.ini`; `None` = no scripts (in-process hosts).
    pub scripts_dir: Option<PathBuf>,
    /// The `resources` folder next to `server.ini` (SixM-style Luau resources, docs/MODDING.md);
    /// `None` = none (in-process hosts). Their databases go to `data/db/` beside it.
    pub resources_dir: Option<PathBuf>,
    /// What the public server list shows besides the name (0.20.0).
    pub listing: ListingSettings,
    /// When `true`, `HELLO::mp_version` must exactly match [`vicelink_mp_proto::MP_VERSION`].
    /// When `false` (default), non-empty versions only need to match the major version number.
    pub strict_mp_version: bool,
    /// Password every joining client must send in `HELLO` (empty = open server).
    pub password: String,
    /// Private server (0.20.0): only players with the join `password` get in; the server
    /// refuses to start without one.
    pub private: bool,
    /// Server accounts (0.20.0): players register and sign in with a name and password of this
    /// server only, and everything is saved under `acct:<id>`. Separate from `password`.
    pub server_accounts: bool,
    /// Who may make a server account.
    pub account_approval: AccountApproval,
    /// `server_accounts.txt`: the accounts and their Argon2id hashes (server only); `None` = memory.
    pub accounts_file: Option<PathBuf>,
    /// `rules.txt`: the server rules every player agrees to (0.20.0); `None` = no rules.
    pub rules_file: Option<PathBuf>,
    /// The `server.ini` this came from (dedicated server), for `password <new>` and `mods`.
    pub ini_file: Option<PathBuf>,
    /// What starts the dedicated server again after a restart (`VICELINK_SUPERVISOR`: `Docker`,
    /// `systemd`, `run-server.cmd`); empty = nothing. Docker also restarts after a shutdown,
    /// so `shutdown` is refused there.
    pub supervisor: String,
    /// Enable Cloudflare Tunnel hosting (`cloudflared` + loopback WebSocket bridge).
    pub tunnel: bool,
    /// Start the loopback WebSocket bridge even when `tunnel == false` (useful for tests or
    /// external reverse proxies). Automatically active whenever `tunnel == true`.
    pub ws_bridge: bool,
    /// Loopback TCP port for the WebSocket bridge (`0` = OS-chosen ephemeral port on `127.0.0.1`).
    pub ws_port: u16,
    /// Optional Named Cloudflare Tunnel token (`cloudflared tunnel run --token ...`).
    /// Empty uses a zero-account Quick Tunnel (`trycloudflare.com`).
    pub tunnel_token: String,
    /// Optional display URL when using a Named Cloudflare Tunnel token.
    pub tunnel_url: String,
    /// Explicit path to the `cloudflared` binary.
    pub cloudflared_path: Option<PathBuf>,
    /// Optional DLL/app data folder searched for `cloudflared` alongside the executable directory.
    pub data_dir: Option<PathBuf>,
    /// Optional path where the active tunnel URL is written while running (removed on stop).
    pub tunnel_url_file: Option<PathBuf>,
    /// Enable optional UPnP IGD port mapping when `tunnel == false`.
    pub upnp: bool,
    /// Optional distance culling radius in metres (`None` = no culling, relay to everyone).
    pub max_relay_distance_m: Option<f32>,
    /// Optional custom relay filter hook (`None` = no custom culling).
    pub relay_filter: RelayFilterSlot,
    /// Distance-tiered relay schedule for `PlayerPose` (`30/15/10/0 Hz` at `25/60/120 m`).
    pub pose_tiers: PoseRelayTiers,
    /// Distance-tiered relay rate for player and vehicle states (full / 10 / 5 / 1 Hz).
    pub state_tiers: StateRelayTiers,
    /// Logger sink (always emits via [`log`]; optional in-process callback).
    pub logger: Logger,
    /// Dedicated server: days of daily log files kept in `logs/` next to the INI (0 = no files).
    pub log_days: u32,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            host_key: None,
            name: "Vice Link Server".to_owned(),
            host_name: None,
            port: DEFAULT_PORT,
            max_players: DEFAULT_MAX_PLAYERS,
            public: false,
            player_tick_hz: DEFAULT_PLAYER_TICK_HZ,
            vehicle_tick_hz: DEFAULT_VEHICLE_TICK_HZ,
            traffic_tick_hz: DEFAULT_TRAFFIC_TICK_HZ,
            timeout: Duration::from_secs(DEFAULT_TIMEOUT_SECS),
            ping_interval: Duration::from_secs(1),
            roster_interval: Duration::from_secs(1),
            server_caps: caps::ALL_V3 | caps::RACE | caps::TDM | caps::AMMO | caps::WALLET,
            required_caps: 0,
            require_character: false,
            spawn_points: Vec::new(),
            nearby_chat_m: 40.0,
            admin_password: String::new(),
            accounts_url: String::new(),
            teleport: TeleportMode::Ask,
            voice_range_m: 60.0,
            npc_sync: false,
            players_hurt_each_other: true,
            coop: false,
            free_tools: true,
            duel: true,
            duel_first_to: 10,
            duel_arena_m: 60.0,
            duel_minutes: 30,
            duel_loadout: DEFAULT_DUEL_LOADOUT.to_vec(),
            duel_own_weapons: true,
            bans_file: None,
            economy_file: None,
            races: true,
            race_makers: "all".into(),
            races_file: None,
            tdm: true,
            tdm_kills: 50,
            tdm_minutes: 10,
            tdm_team_max: 8,
            tdm_respawn_s: 5,
            tdm_enemy_blips: crate::session_events::tdm_blips::SHOOTING,
            tdm_loadouts: default_tdm_loadouts(),
            tdm_maps_file: None,
            players_file: None,
            staff_file: None,
            audit_file: None,
            reports_file: None,
            owners: Vec::new(),
            scripts: Vec::new(),
            scripts_dir: None,
            resources_dir: None,
            listing: ListingSettings::default(),
            strict_mp_version: false,
            password: String::new(),
            private: false,
            server_accounts: false,
            account_approval: AccountApproval::Open,
            accounts_file: None,
            rules_file: None,
            ini_file: None,
            supervisor: String::new(),
            tunnel: false,
            ws_bridge: false,
            ws_port: 0,
            tunnel_token: String::new(),
            tunnel_url: String::new(),
            cloudflared_path: None,
            data_dir: None,
            tunnel_url_file: None,
            upnp: false,
            max_relay_distance_m: None,
            relay_filter: RelayFilterSlot::default(),
            pose_tiers: PoseRelayTiers::default(),
            state_tiers: StateRelayTiers::default(),
            logger: Logger::new(),
            log_days: 14,
        }
    }
}

pub const DEFAULT_INI: &str = "\
; Vice Link dedicated server settings. Read each time the server starts.

; Server display name shown in the server browser and Welcome packet (up to 64 bytes).
name = Vice Link Server

; Optional fixed host name (leave blank to use the first connected player's name).
; host_name =

; UDP port to listen on (default 27460).
port = 27460

; Maximum simultaneous players (1 to 200, default 8). More than 64 needs a strong machine:
; see docs/HOSTING.md (hardware) and docs/LOADTEST.md.
max_players = 8

; Advertise this server as public in INFO responses (true or false).
public = false

; Players must play an MP character, not Jason or Lucia: anyone still a story character
; 2 minutes after joining is kicked with a note (true or false, default false).
require_character = false

; Where players come back after a death: up to 7 points as x,y,z,heading separated by ;
; (the nearest one to where they died is used). Stand on a spot and read Pos on the About page.
; spawn_points = 100.5,-200.0,30.0,90; -50,25,12,180

; Reach of nearby chat (/l message) in metres.
nearby_chat_m = 40

; Password for /login in chat: whoever types it is Admin until they leave. Leave blank to have
; no password admins. Bans are kept in bans.txt next to this file.
; It must be strong or the server will not start: at least 12 characters with 3 of these 4:
; capital letters, small letters, numbers, symbols; not a common password. No ; in it (that
; starts a comment here). Make one with: vicelink-server gen-password
; Never reuse a password from anywhere else.
; admin_password =

; Join password: players type it on the Join page. Empty = anyone with the address can join.
; Same strength rules as admin_password.
; Change it while running with the console command: password <new> (or password off).
; password =

; Private server: nobody joins without the password above, and the server will not start
; without one. 5 wrong passwords in 10 minutes from one address or name wait 15 minutes.
private = false

; Server accounts: players make an account of this server only (a name and a password, kept
; as Argon2id hashes in server_accounts.txt next to this file) and sign in when they join. Their
; money, number and staff role are kept with that account. Separate from the join password.
server_accounts = false
; Who may make an account: open (anyone), request (staff approve each new account with
; accounts approve <name>) or whitelist (only names allowed first with accounts allow <name>).
account_approval = open

; Server rules: write them in rules.txt next to this file (plain text, up to 4000 bytes, any
; language). Every player sees them when they first join and again after they change, and must
; press I agree to play. Console: rules, rules add <line>, rules remove <n>, rules clear, rules reload.

; Owners: can do everything, and only the console can act on them. Their account ids, comma
; separated (a player sees theirs with /whoami when signed in), e.g. owners = fluxer:123, fluxer:456
; Other staff (Admin, Moderator, Helper) are added with /staff add <player> <role> or the
; console, and kept in staff.txt next to this file.
; owners =

; Proximity voice: how far players hear each other, in metres (0 turns voice off).
voice_range_m = 60

; Players can hurt and kill each other (true) or not (false). The server decides this, not a
; player's game.
players_hurt_each_other = true

; Shared NPCs (test feature): players near each other see the same people in the street, the
; ones around the nearest player who got there first. Off by default; true turns it on.
shared_npcs = false

; Co-op: the world stays exactly like story mode (traffic, people, police, random events,
; missions), people are shared between nearby players, and Jason and Lucia may be played:
; one player each (a second one gets 2 minutes to pick someone else). true or false.
coop = false

; Free tools: players may give themselves weapons, spawn, repair and tune cars, and teleport to
; their map waypoint from the Vice Link menu. true or false.
free_tools = true

; 1v1 duels: a player challenges another (/duel or the Players menu). Only the two can hurt each
; other until one has duel_first_to kills. They stay within duel_arena_m metres of where it began.
; duel_minutes: time limit (0 = none); when it runs out the most kills wins, equal kills is a draw.
duel = true
duel_first_to = 10
duel_arena_m = 60
duel_minutes = 30
; duel_weapons: own (each fights with what they carry) or set (both get duel_loadout below,
; which stays in their inventory afterwards).
duel_weapons = own
; Weapons both get, as hashes from the game's weapon list (comma separated, at most 8).
; Default: Girardi ES9 pistol, Wortham W-10 SMG, Duke 556 rifle, Girardi AZ1200 shotgun.
duel_loadout = 362c337e,241c85a2,298d4e30,2e40179c

; Races (/race or the Races menu): players open a race on a saved track, invite players or open it
; to everyone, and race in their own part of the world (no traffic, nobody else). Tracks and best
; times are kept in races.txt. race_makers: who may save tracks: all, signed_in or staff.
races = true
race_makers = all

; Team Deathmatch (/tdm or the Team Deathmatch menu): two teams in their own part of the world.
; Maps are kept in tdm_maps.txt (make one in the game: /tdm map new <name>); the zombie city of the
; arcade game is always there. tdm_enemy_blips: never, shooting (while they fire) or always.
; tdm_loadouts: name:hash+hash, comma separated (at most 6 sets of 8 weapons).
tdm = true
tdm_kills = 50
tdm_minutes = 10
tdm_team_max = 8
tdm_respawn_s = 5
tdm_enemy_blips = shooting
tdm_loadouts = Rifle:298d4e30+362c337e, SMG:241c85a2+362c337e, Shotgun:2e40179c+362c337e

; Teleport to a player (/tp or the Players menu): off, ask (they must /accept) or on.
; Admins never need to ask.
teleport = ask

; Players signed in with Fluxer show as verified. The dedicated server uses its https master URL;
; set this to use another list service, e.g. https://gottwoapples.example.workers.dev
; accounts_url =

; Server scripts: game modes written by the owner, run only here in a closed box (WebAssembly)
; with no access to files, the network or players' computers. Put <name>.wasm and <name>.toml in
; the scripts folder next to this file and list the names, comma separated (off by default).
; See docs/SCRIPTING.md. Console: scripts, scripts reload, scripts off <name>.
; scripts = welcome

; Dedicated server: keep a log file per day in logs/ next to this file, for this many days
; (0 = no log files, only the console).
log_days = 14

; Server list page (only when public = true and a master URL is set). All optional.
; description: one line, up to 200 characters (no ; in it, that starts a comment).
; description = Real-life roleplay: jobs, cars and police. Rules on the website.
; tags: up to 5 of roleplay, coop, pvp, freeroam, racing, drift, duel, chill, hardcore, events
; tags = roleplay, events
; website: an https:// page (rules, Discord invite, ...).
; website = https://example.org/rules
; icon: PNG (transparent is fine) or GIF, at most 64 KB and 256x256 pixels. A path next to this
; file or a full path. It is uploaded when the server starts and again when the file changes.
; icon = icon.png
; show_address: with tunnel = true, also list this machine's ip:port (from --public-address)
; so players can join directly. false (default with a tunnel) shows only the tunnel link.
; Without a tunnel the ip:port is how players join, so it is always shown.
; show_address = false
; Mods players need, one line each: name | version | public page | SHA-256 of the file.
; The page must be on github.com or git.gtahub.st; players download it from there and check
; the SHA-256 (Get-FileHash on Windows, sha256sum on Linux). Up to 20.
; mod = Example Menu | 1.2.0 | https://github.com/someone/example-menu/releases | <64 hex characters>

[network]
; Host through a bundled Cloudflare Tunnel (cloudflared) so friends join a trycloudflare.com URL
; without exposing your public IP or forwarding router ports.
tunnel = false
; Optional: Named Cloudflare Tunnel token (leave blank for a free Quick Tunnel).
; tunnel_token =
; tunnel_url = https://mp.example.com
; Optional: path to cloudflared executable.
; cloudflared =
; Optional: automatically ask the router to forward the UDP port via UPnP (ignored when tunnel = true).
upnp = false
; Movement of other players and cars is sent at full rate (30 a second) within relay_full_m metres,
; about 10 times a second within relay_10hz_m, 5 times within relay_5hz_m, once a second within
; relay_zone_m, and beyond that (outside each other's zone) only every 2.5 seconds for the map.
relay_full_m = 1000
relay_10hz_m = 1000
relay_5hz_m = 1000
relay_zone_m = 1000
";

/// The weapon sets a Team Deathmatch offers when `server.ini` names none.
pub fn default_tdm_loadouts() -> Vec<(String, Vec<u32>)> {
    vec![
        ("Rifle".into(), vec![0x298d_4e30, 0x362c_337e]),
        ("SMG".into(), vec![0x241c_85a2, 0x362c_337e]),
        ("Shotgun".into(), vec![0x2e40_179c, 0x362c_337e]),
    ]
}

/// `Rifle:298d4e30+362c337e, SMG:241c85a2` -> sets (at most 6 of 8 weapons, names up to 24 letters).
pub fn parse_tdm_loadouts(v: &str) -> Result<Vec<(String, Vec<u32>)>, String> {
    let mut sets = Vec::new();
    for item in v.split(',').map(str::trim).filter(|s| !s.is_empty()).take(6) {
        let (name, list) = item.split_once(':').ok_or_else(|| format!("tdm_loadouts: expected name:hash+hash, got {item}"))?;
        let name: String = name.trim().chars().filter(|c| !matches!(c, ':' | ',' | '\t' | '\n')).take(24).collect();
        let weapons = list
            .split('+')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|h| u32::from_str_radix(h.trim_start_matches("0x"), 16))
            .collect::<Result<Vec<u32>, _>>()
            .map_err(|_| format!("tdm_loadouts: expected hex weapon hashes in {item}"))?;
        if name.is_empty() || weapons.is_empty() {
            return Err(format!("tdm_loadouts: a set needs a name and a weapon: {item}"));
        }
        sets.push((name, weapons.into_iter().take(8).collect()));
    }
    if sets.is_empty() {
        return Err("tdm_loadouts: no sets".into());
    }
    Ok(sets)
}

pub fn parse_bool(s: &str) -> Option<bool> {
    match s.trim().to_ascii_lowercase().as_str() {
        "true" | "yes" | "on" | "1" => Some(true),
        "false" | "no" | "off" | "0" => Some(false),
        _ => None,
    }
}

/// Truncates `s` to at most `max_bytes` UTF-8 bytes without splitting a codepoint.
pub fn truncate_utf8(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_owned();
    }
    let mut end = 0usize;
    for (idx, ch) in s.char_indices() {
        let next = idx + ch.len_utf8();
        if next > max_bytes {
            break;
        }
        end = next;
    }
    s[..end].to_owned()
}

/// Sanitizes a server display name to printable single-line UTF-8 within [`MAX_SERVER_NAME_BYTES`].
pub fn sanitize_server_name(raw: &str) -> String {
    let cleaned: String = raw.trim().chars().filter(|c| !c.is_control()).collect();
    if cleaned.is_empty() {
        "Vice Link Server".to_owned()
    } else {
        truncate_utf8(&cleaned, MAX_SERVER_NAME_BYTES)
    }
}

/// Sanitizes a player/host display name to printable single-line UTF-8 within [`MAX_NAME_BYTES`].
pub fn sanitize_player_name(raw: &str) -> String {
    let cleaned: String = raw.trim().chars().filter(|c| !c.is_control()).collect();
    if cleaned.is_empty() {
        "Player".to_owned()
    } else {
        truncate_utf8(&cleaned, MAX_NAME_BYTES)
    }
}

impl Config {
    /// Applies `key = value` lines from INI text; returns diagnostic messages for invalid lines.
    pub fn apply_ini(&mut self, text: &str) -> Vec<String> {
        let mut problems = Vec::new();
        for (n, raw) in text.lines().enumerate() {
            let line = raw.split(';').next().unwrap_or("").trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if line.starts_with('[') && line.ends_with(']') {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else {
                problems.push(format!("line {}: expected key = value", n + 1));
                continue;
            };
            if let Err(e) = self.set(k.trim(), v.trim()) {
                problems.push(format!("line {}: {e}", n + 1));
            }
        }
        problems
    }

    pub fn set(&mut self, key: &str, v: &str) -> Result<(), String> {
        match key.to_ascii_lowercase().as_str() {
            "name" => {
                let cleaned: String = v.trim().chars().filter(|c| !c.is_control()).collect();
                if cleaned.is_empty() {
                    return Err("name is empty".into());
                }
                self.name = truncate_utf8(&cleaned, MAX_SERVER_NAME_BYTES);
            }
            "host_name" | "host" => {
                let cleaned: String = v.trim().chars().filter(|c| !c.is_control()).collect();
                if cleaned.is_empty() {
                    self.host_name = None;
                } else {
                    self.host_name = Some(truncate_utf8(&cleaned, MAX_NAME_BYTES));
                }
            }
            "port" => {
                self.port = v.parse().map_err(|_| format!("port: not a valid u16: {v}"))?;
            }
            "max_players" => {
                let n: u8 = v.parse().map_err(|_| format!("max_players: not a number: {v}"))?;
                if n == 0 {
                    return Err("max_players: must be at least 1".into());
                }
                self.max_players = n.clamp(1, MAX_PLAYERS_LIMIT);
            }
            "spawn_points" => {
                self.spawn_points = crate::session_events::parse_spawn_points(v);
                if self.spawn_points.is_empty() && !v.trim().is_empty() {
                    return Err(format!("spawn_points: expected x,y,z,heading; ... not {v}"));
                }
            }
            "nearby_chat_m" => {
                let m: f32 = v.parse().map_err(|_| format!("nearby_chat_m: not a number: {v}"))?;
                self.nearby_chat_m = if m.is_finite() { m.clamp(5.0, 500.0) } else { 40.0 };
            }
            "admin_password" => {
                self.admin_password = v.trim().to_owned();
            }
            "password" => {
                self.password = valid_password(v.trim())?.to_owned();
            }
            "private" => {
                self.private = parse_bool(v).ok_or_else(|| format!("private: true or false, not {v}"))?;
            }
            "server_accounts" => {
                self.server_accounts = parse_bool(v).ok_or_else(|| format!("server_accounts: true or false, not {v}"))?;
            }
            "account_approval" => {
                self.account_approval = match v.trim().to_ascii_lowercase().as_str() {
                    "open" => AccountApproval::Open,
                    "request" => AccountApproval::Request,
                    "whitelist" => AccountApproval::Whitelist,
                    other => return Err(format!("account_approval: open, request or whitelist, not {other}")),
                };
            }
            "owners" | "owner" => {
                let mut list = Vec::new();
                for o in v.split(',').map(str::trim).filter(|o| !o.is_empty()) {
                    list.push(crate::server::staff_key(o).ok_or_else(|| format!("owners: {o} is not an account id (fluxer:<number> or acct:<number>) or name:<name>"))?);
                }
                self.owners = list;
            }
            // 0.9.0: renamed so the 0.8.0 template's `npc_sync = true` turns off; old key ignored.
            "npc_sync" => {}
            "players_hurt_each_other" | "pvp" => {
                self.players_hurt_each_other = parse_bool(v).ok_or_else(|| format!("players_hurt_each_other: expected true/false, got {v}"))?;
            }
            "shared_npcs" => {
                self.npc_sync = parse_bool(v).ok_or_else(|| format!("shared_npcs: expected true/false, got {v}"))?;
            }
            "coop" => {
                self.coop = parse_bool(v).ok_or_else(|| format!("coop: expected true/false, got {v}"))?;
            }
            "scripts" => {
                self.scripts = v.split(',').map(str::trim).filter(|n| !n.is_empty()).map(str::to_owned).collect();
            }
            "free_tools" => {
                self.free_tools = parse_bool(v).ok_or_else(|| format!("free_tools: expected true/false, got {v}"))?;
            }
            "duel" => {
                self.duel = parse_bool(v).ok_or_else(|| format!("duel: expected true/false, got {v}"))?;
            }
            "races" => {
                self.races = parse_bool(v).ok_or_else(|| format!("races: expected true/false, got {v}"))?;
            }
            "tdm" => {
                self.tdm = parse_bool(v).ok_or_else(|| format!("tdm: expected true/false, got {v}"))?;
            }
            "tdm_kills" => {
                let n: u16 = v.parse().map_err(|_| format!("tdm_kills: not a number 5-500: {v}"))?;
                self.tdm_kills = n.clamp(5, 500);
            }
            "tdm_minutes" => {
                let n: u16 = v.parse().map_err(|_| format!("tdm_minutes: not a number 2-60: {v}"))?;
                self.tdm_minutes = n.clamp(2, 60);
            }
            "tdm_team_max" => {
                let n: u16 = v.parse().map_err(|_| format!("tdm_team_max: not a number 1-16: {v}"))?;
                self.tdm_team_max = n.clamp(1, 16);
            }
            "tdm_respawn_s" => {
                let n: u8 = v.parse().map_err(|_| format!("tdm_respawn_s: not a number 2-20: {v}"))?;
                self.tdm_respawn_s = n.clamp(2, 20);
            }
            "tdm_enemy_blips" => {
                use crate::session_events::tdm_blips;
                self.tdm_enemy_blips = match v.trim().to_ascii_lowercase().as_str() {
                    "never" | "off" => tdm_blips::NEVER,
                    "shooting" => tdm_blips::SHOOTING,
                    "always" | "on" => tdm_blips::ALWAYS,
                    _ => return Err(format!("tdm_enemy_blips: expected never, shooting or always, got {v}")),
                };
            }
            "tdm_loadouts" => {
                self.tdm_loadouts = parse_tdm_loadouts(v)?;
            }
            "race_makers" => {
                let m = v.trim().to_ascii_lowercase();
                if !matches!(m.as_str(), "all" | "signed_in" | "staff") {
                    return Err(format!("race_makers: expected all, signed_in or staff, got {v}"));
                }
                self.race_makers = m;
            }
            "duel_first_to" => {
                let n: u8 = v.parse().map_err(|_| format!("duel_first_to: not a number 1-50: {v}"))?;
                self.duel_first_to = n.clamp(1, 50);
            }
            "duel_arena_m" => {
                let m: f32 = v.parse().map_err(|_| format!("duel_arena_m: not a number: {v}"))?;
                self.duel_arena_m = if m.is_finite() { m.clamp(20.0, 300.0) } else { 60.0 };
            }
            "duel_weapons" => {
                self.duel_own_weapons = match v.trim().to_ascii_lowercase().as_str() {
                    "own" => true,
                    "set" => false,
                    _ => return Err(format!("duel_weapons: expected own or set, got {v}")),
                };
            }
            "duel_minutes" => {
                let n: u16 = v.parse().map_err(|_| format!("duel_minutes: not a number 0-120: {v}"))?;
                self.duel_minutes = n.min(120);
            }
            "duel_loadout" => {
                let list: Vec<u32> = v
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| u32::from_str_radix(s.trim_start_matches("0x"), 16))
                    .collect::<Result<_, _>>()
                    .map_err(|_| format!("duel_loadout: expected hex weapon hashes, got {v}"))?;
                self.duel_loadout = list.into_iter().take(8).collect();
            }
            "voice_range_m" => {
                let m: f32 = v.parse().map_err(|_| format!("voice_range_m: not a number: {v}"))?;
                self.voice_range_m = if m.is_finite() { m.clamp(0.0, 500.0) } else { 60.0 };
            }
            "teleport" => {
                self.teleport = match v.trim().to_ascii_lowercase().as_str() {
                    "off" | "false" | "no" => TeleportMode::Off,
                    "ask" => TeleportMode::Ask,
                    "on" | "true" | "yes" => TeleportMode::On,
                    other => return Err(format!("teleport: off, ask or on, not {other}")),
                };
            }
            "accounts_url" => {
                let u = v.trim().trim_end_matches('/');
                if !u.is_empty() && !u.starts_with("https://") {
                    return Err(format!("accounts_url must start with https://, not {u}"));
                }
                self.accounts_url = u.to_owned();
            }
            "require_character" => {
                self.require_character =
                    parse_bool(v).ok_or_else(|| format!("require_character: true or false, not {v}"))?;
            }
            "public" => {
                self.public = parse_bool(v).ok_or_else(|| format!("public: true or false, not {v}"))?;
            }
            "tunnel" => {
                self.tunnel = parse_bool(v).ok_or_else(|| format!("tunnel: true or false, not {v}"))?;
            }
            "tunnel_token" => self.tunnel_token = v.trim().to_owned(),
            "tunnel_url" => self.tunnel_url = v.trim().to_owned(),
            "cloudflared" | "cloudflared_path" => {
                let trimmed = v.trim();
                self.cloudflared_path = if trimmed.is_empty() { None } else { Some(PathBuf::from(trimmed)) };
            }
            "upnp" => {
                self.upnp = parse_bool(v).ok_or_else(|| format!("upnp: true or false, not {v}"))?;
            }
            "description" => {
                self.listing.description = vicelink_mp_proto::listing::validate_description(v)?.unwrap_or_default();
            }
            "tags" => {
                let list: Vec<&str> = v.split(',').map(str::trim).filter(|t| !t.is_empty()).collect();
                self.listing.tags = vicelink_mp_proto::listing::validate_tags(&list)?;
            }
            "website" => {
                self.listing.website = if v.trim().is_empty() {
                    String::new()
                } else {
                    vicelink_mp_proto::listing::validate_https_url("website", v, &[])?
                };
            }
            "show_address" => {
                self.listing.show_address =
                    Some(parse_bool(v).ok_or_else(|| format!("show_address: true or false, not {v}"))?);
            }
            "icon" => {
                let t = v.trim();
                self.listing.icon = (!t.is_empty()).then(|| PathBuf::from(t));
            }
            "mod" => {
                let parts: Vec<&str> = v.split('|').collect();
                let [name, version, url, sha] = parts[..] else {
                    return Err("mod: expected name | version | https page | sha256".into());
                };
                if self.listing.mods.len() >= vicelink_mp_proto::listing::MAX_MODS {
                    return Err(format!("mod: at most {}", vicelink_mp_proto::listing::MAX_MODS));
                }
                self.listing.mods.push(vicelink_mp_proto::listing::validate_mod(name, version, url, sha)?);
            }
            "log_days" => {
                self.log_days = v.trim().parse().ok().filter(|d| *d <= 3650).ok_or_else(|| format!("log_days: 0 to 3650, not {v}"))?;
            }
            "max_relay_distance_m" | "stream_radius" => {
                let trimmed = v.trim();
                if trimmed.eq_ignore_ascii_case("off") || trimmed.eq_ignore_ascii_case("none") || trimmed == "0" {
                    self.max_relay_distance_m = None;
                } else {
                    let dist: f32 = trimmed
                        .parse()
                        .map_err(|_| format!("{key}: not a number: {v}"))?;
                    if !dist.is_finite() || dist < 10.0 || dist > 100_000.0 {
                        return Err(format!("{key}: must be 10..=100000 or off"));
                    }
                    self.max_relay_distance_m = Some(dist);
                }
            }
            "relay_full_m" | "relay_10hz_m" | "relay_5hz_m" | "relay_zone_m" => {
                let d: f32 = v.trim().parse().map_err(|_| format!("{key}: not a number: {v}"))?;
                if !d.is_finite() || !(0.0..=100_000.0).contains(&d) {
                    return Err(format!("{key}: must be 0..=100000"));
                }
                let t = &mut self.state_tiers;
                match key.to_ascii_lowercase().as_str() {
                    "relay_full_m" => t.full_m = d,
                    "relay_10hz_m" => t.mid_m = d,
                    "relay_zone_m" => t.zone_m = d,
                    _ => t.far_m = d,
                }
            }
            other => return Err(format!("unknown setting: {other}")),
        }
        Ok(())
    }

    /// Player data is saved by account (a verified Fluxer id or a server account), not by name.
    pub fn keys_by_account(&self) -> bool {
        !self.accounts_url.is_empty() || self.server_accounts
    }

    /// Players need a password to join (for the server list's lock icon).
    pub fn needs_password(&self) -> bool {
        self.private || !self.password.is_empty()
    }

    /// Settings the server can't start with.
    pub fn check_start(&self) -> Result<(), String> {
        if self.private && self.password.is_empty() {
            return Err("private = true needs a join password: set password = <something> in server.ini (or private = false)".into());
        }
        Ok(())
    }

    /// Capability bits a joining mod gets from this server (what `server.rs` negotiates against):
    /// shared people only with `shared_npcs` or `coop`, co-op only with `coop`.
    pub fn advertised_caps(&self) -> u32 {
        let mut c = self.server_caps;
        if !(self.npc_sync || self.coop) {
            c &= !caps::NPC_SYNC;
        }
        if !self.coop {
            c &= !caps::COOP;
        }
        if !self.tdm {
            c &= !caps::TDM;
        }
        c
    }

    /// Co-op sessions hold [`COOP_MAX_PLAYERS`] at most (the story world is shared with each of them).
    pub fn cap_coop_players(&mut self) {
        if self.coop {
            self.max_players = self.max_players.min(COOP_MAX_PLAYERS);
        }
    }

    pub fn load_or_create(path: &Path) -> (Self, Vec<String>) {
        let mut cfg = Self { bans_file: Some(path.with_file_name("bans.txt")), economy_file: Some(path.with_file_name("economy.txt")),
            players_file: Some(path.with_file_name("players.txt")),
            staff_file: Some(path.with_file_name("staff.txt")),
            audit_file: Some(path.with_file_name("audit.txt")),
            reports_file: Some(path.with_file_name("reports.txt")),
            races_file: Some(path.with_file_name("races.txt")),
            tdm_maps_file: Some(path.with_file_name("tdm_maps.txt")),
            accounts_file: Some(path.with_file_name("server_accounts.txt")),
            rules_file: Some(path.with_file_name("rules.txt")),
            ini_file: Some(path.to_path_buf()),
            scripts_dir: Some(path.with_file_name("scripts")),
            resources_dir: Some(path.with_file_name("resources")),
            ..Self::default()
        };
        if let Ok(text) = std::fs::read_to_string(path) {
            let problems = cfg.apply_ini(&text);
            return (cfg, problems);
        }
        let _ = std::fs::write(path, DEFAULT_INI);
        let problems = cfg.apply_ini(DEFAULT_INI);
        (cfg, problems)
    }

    /// Evaluates whether a state update at `subject_pos` from `sender_id` should be relayed
    /// to `recipient_id` at `recipient_pos`. Returns `true` by default when no culling is configured.
    pub fn should_relay(
        &self,
        sender_id: u16,
        recipient_id: u16,
        subject_pos: [f32; 3],
        recipient_pos: Option<[f32; 3]>,
    ) -> bool {
        if let Some(max_d) = self.max_relay_distance_m {
            let culler = DistanceCuller { max_distance_m: max_d };
            if !culler.should_relay(sender_id, recipient_id, subject_pos, recipient_pos) {
                return false;
            }
        }
        if let Some(filter) = &self.relay_filter.0
            && !filter.should_relay(sender_id, recipient_id, subject_pos, recipient_pos)
        {
            return false;
        }
        true
    }
}

/// A join password `server.ini` can hold: no `;` (starts a comment there), no control
/// characters, at most [`MAX_PASSWORD_BYTES`] (all the game's Join page sends).
pub fn valid_password(p: &str) -> Result<&str, String> {
    if p.contains(';') || p.chars().any(char::is_control) || p.len() > MAX_PASSWORD_BYTES {
        return Err(format!("password: at most {MAX_PASSWORD_BYTES} bytes, no ; and no control characters"));
    }
    Ok(p)
}

/// `text` (an INI file) with `key = value` set: the first line setting `key` is replaced (its
/// trailing `; comment` kept), else a commented-out `; key =` line, else the line goes before
/// the first `[section]`. Every other line, comments included, stays as it was.
pub fn set_ini_value(text: &str, key: &str, value: &str) -> String {
    let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    let key_of = |l: &str| l.split(';').next().and_then(|b| b.split_once('=')).map(|(k, _)| k.trim().to_ascii_lowercase());
    let new_line = format!("{key} = {value}");
    if let Some(i) = lines.iter().position(|l| key_of(l).as_deref() == Some(key)) {
        let comment = lines[i].find(';').map(|c| format!(" {}", lines[i][c..].trim_end())).unwrap_or_default();
        lines[i] = format!("{new_line}{comment}");
    } else if let Some(i) = lines.iter().position(|l| {
        let t = l.trim_start();
        t.starts_with(';') && key_of(t.trim_start_matches(';')).as_deref() == Some(key)
    }) {
        lines[i] = new_line;
    } else {
        let at = lines.iter().position(|l| l.trim_start().starts_with('[')).unwrap_or(lines.len());
        lines.insert(at, new_line);
    }
    let mut out = lines.join(eol);
    out.push_str(eol);
    out
}

/// Letters-only cores of passwords everyone tries first. A password whose letters are one of
/// these (plus digits and symbols) is weak however long it is: `Password1234!`, `Vicelink2026?`.
const COMMON_PASSWORD_WORDS: &[&str] = &[
    "password", "passwort", "passw", "pass", "admin", "administrator", "root", "qwerty", "qwertyuiop", "asdf",
    "asdfgh", "asdfghjkl", "zxcvbnm", "azerty", "letmein", "welcome", "iloveyou", "monkey", "dragon",
    "master", "login", "abc", "abcdef", "abcdefgh", "changeme", "secret", "server", "vicelink", "gta",
    "gtavi", "gtasix", "vice", "vicecity", "leonida", "jason", "lucia", "football", "baseball", "superman",
    "batman", "trustno", "sunshine", "princess", "shadow", "michael", "test", "testing", "default", "guest",
    "user", "owner", "",
];
/// Whole passwords that are common and long enough to pass the length rule.
const COMMON_PASSWORDS: &[&str] = &[
    "123456789012", "1234567890123", "12345678901234", "1q2w3e4r5t6y", "1qaz2wsx3edc", "q1w2e3r4t5y6",
    "qazwsxedcrfv", "zaq12wsxcde3", "!qaz2wsx#edc", "1q2w3e4r5t6y7u", "0987654321!@", "!@#$%^&*()_+",
];

/// Why `pw` is not strong enough, or `None` when it is. The rules: at least 12 characters,
/// 3 of 4 kinds (capital, small, number, symbol), and not a common password.
pub fn password_weakness(pw: &str) -> Option<String> {
    if pw.chars().count() < 12 {
        return Some("it has fewer than 12 characters".into());
    }
    let kinds = [
        pw.chars().any(|c| c.is_uppercase()),
        pw.chars().any(|c| c.is_lowercase()),
        pw.chars().any(|c| c.is_ascii_digit()),
        pw.chars().any(|c| !c.is_alphanumeric()),
    ];
    if kinds.iter().filter(|k| **k).count() < 3 {
        return Some("it needs 3 of these 4: capital letters, small letters, numbers, symbols".into());
    }
    let lower = pw.to_lowercase();
    let letters: String = lower.chars().filter(|c| c.is_alphabetic()).collect();
    if COMMON_PASSWORDS.contains(&lower.as_str()) || COMMON_PASSWORD_WORDS.contains(&letters.as_str()) {
        return Some("it is a common password (a common word plus numbers or symbols)".into());
    }
    None
}

impl Config {
    /// Every set password that is too weak for a dedicated server, as `setting: reason` lines.
    pub fn weak_passwords(&self) -> Vec<String> {
        [("admin_password", &self.admin_password), ("password", &self.password)]
            .into_iter()
            .filter(|(_, pw)| !pw.is_empty())
            .filter_map(|(key, pw)| password_weakness(pw).map(|why| format!("{key} is too weak: {why}")))
            .collect()
    }
}

/// [`DEFAULT_INI`] with `settings` filled in (the setup scripts use it through
/// `vicelink-server new-config`): each `key = value` replaces that key's line or its commented
/// example, or is added at the end. Every value must be a valid setting.
pub fn default_ini_with(settings: &[(&str, &str)]) -> Result<String, String> {
    let mut lines: Vec<String> = DEFAULT_INI.lines().map(str::to_owned).collect();
    for (key, value) in settings {
        let key = key.trim().to_ascii_lowercase();
        let value = value.trim();
        if value.contains([';', '\r', '\n']) {
            return Err(format!("{key}: no ; or line breaks in a value (; starts a comment)"));
        }
        Config::default().set(&key, value)?;
        let is_key = |l: &String| {
            let t = l.trim_start_matches(';').trim();
            t.split_once('=').is_some_and(|(k, _)| k.trim().eq_ignore_ascii_case(&key))
        };
        let line = format!("{key} = {value}");
        match lines.iter().position(is_key) {
            Some(i) => lines[i] = line,
            None => lines.push(line),
        }
    }
    Ok(lines.join("\n") + "\n")
}

/// A `mod = name | version | page | sha256` line of `server.ini`, on (`mod = ...`) or off
/// (commented out: `; mod = ...`); the value as checked by the list's rules, or why not.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IniMod {
    pub line: usize,
    pub on: bool,
    pub info: Result<vicelink_mp_proto::listing::ModInfo, String>,
}

impl IniMod {
    /// The name as written, also for a line that does not pass the checks.
    pub fn name(&self, text: &str) -> String {
        let value = ini_mod_value(text.lines().nth(self.line).unwrap_or("")).map_or("", |(_, v)| v);
        value.split('|').next().unwrap_or("").trim().to_owned()
    }
}

/// `(on, value)` of a `mod = ...` or `; mod = ...` line.
fn ini_mod_value(line: &str) -> Option<(bool, &str)> {
    let t = line.trim_start();
    let (on, body) = match t.strip_prefix(';') {
        Some(rest) => (false, rest.trim_start_matches(';').trim_start()),
        None => (true, t),
    };
    let body = body.split(';').next().unwrap_or("");
    let (k, v) = body.split_once('=')?;
    k.trim().eq_ignore_ascii_case("mod").then_some((on, v.trim()))
}

/// Every `mod` line of `server.ini` text, on and off.
pub fn ini_mods(text: &str) -> Vec<IniMod> {
    text.lines()
        .enumerate()
        .filter_map(|(i, l)| {
            let (on, v) = ini_mod_value(l)?;
            let parts: Vec<&str> = v.split('|').collect();
            let info = match parts[..] {
                [name, version, url, sha] => vicelink_mp_proto::listing::validate_mod(name, version, url, sha),
                _ => Err("expected name | version | https page | sha256".to_owned()),
            };
            Some(IniMod { line: i, on, info })
        })
        .collect()
}

/// `text` with listed mod `name` (case ignored) turned on (its `; mod = ...` line uncommented) or
/// off (its line commented out). Every other line stays as it was. `Err` says why not.
pub fn set_ini_mod(text: &str, name: &str, on: bool) -> Result<String, String> {
    let mods = ini_mods(text);
    let named: Vec<&IniMod> = mods.iter().filter(|m| m.name(text).eq_ignore_ascii_case(name.trim())).collect();
    if named.is_empty() {
        return Err(format!("no listed mod called '{name}' in server.ini"));
    }
    if named.iter().any(|m| m.on) == on {
        return Err(format!("{name} is already {}", if on { "on" } else { "off" }));
    }
    let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    if on {
        let m = named.iter().find(|m| m.info.is_ok()).or(named.first()).copied().ok_or("no such mod")?;
        if let Err(e) = &m.info {
            return Err(format!("its line in server.ini is not valid: {e}"));
        }
        if mods.iter().filter(|m| m.on).count() >= vicelink_mp_proto::listing::MAX_MODS {
            return Err(format!("at most {} mods can be on", vicelink_mp_proto::listing::MAX_MODS));
        }
        let l = &lines[m.line];
        lines[m.line] = l.trim_start().trim_start_matches(';').trim_start().to_owned();
    } else {
        for m in named.iter().filter(|m| m.on) {
            lines[m.line] = format!("; {}", lines[m.line].trim_start());
        }
    }
    let mut out = lines.join(eol);
    out.push_str(eol);
    Ok(out)
}

impl Config {
    /// Every file worth a backup: `server.ini`, the data files next to it, `server.id` in
    /// `data_dir`, and the owner scripts' stores (`scripts/*.kv`).
    pub fn saved_files(&self, data_dir: &Path) -> Vec<PathBuf> {
        let mut files: Vec<PathBuf> = [
            &self.ini_file,
            &self.bans_file,
            &self.economy_file,
            &self.players_file,
            &self.staff_file,
            &self.audit_file,
            &self.reports_file,
            &self.races_file,
            &self.tdm_maps_file,
            &self.accounts_file,
            &self.rules_file,
        ]
            .into_iter()
            .flatten()
            .cloned()
            .collect();
        files.push(data_dir.join(crate::heartbeat::IDENTITY_FILE_NAME));
        // 0.20.0 encryption: back up the server key with the other saved files.
        files.push(data_dir.join(crate::server_key::KEY_FILE_NAME));
        if let Some(Ok(rd)) = self.scripts_dir.as_deref().map(std::fs::read_dir) {
            files.extend(rd.filter_map(Result::ok).map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "kv")));
        }
        files
    }
}

/// Default INI path (`vicelink-mp-server.ini` beside the executable).
pub fn default_ini_path() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_default()
        .join(CONFIG_FILE_NAME)
}

#[cfg(test)]
mod tests {
    #[test]
    fn pose_crowd_cap_by_rank() {
        assert_eq!(PoseRelayTier::Close.crowd_capped(Some(3)), PoseRelayTier::Close);
        assert_eq!(PoseRelayTier::Close.crowd_capped(Some(4)), PoseRelayTier::Mid);
        assert_eq!(PoseRelayTier::Far.crowd_capped(Some(0)), PoseRelayTier::Far);
        assert_eq!(PoseRelayTier::Close.crowd_capped(Some(12)), PoseRelayTier::Far);
        assert_eq!(PoseRelayTier::Close.crowd_capped(None), PoseRelayTier::Culled);
    }

    use super::*;

    #[test]
    fn weak_passwords_are_named_and_strong_ones_pass() {
        for weak in ["", "short1A!", "alllowercaseletters", "ALLUPPER12345", "Password1234!", "Vicelink-2026?", "123456789012", "1q2w3e4r5t6y"] {
            assert!(password_weakness(weak).is_some(), "{weak}");
        }
        for strong in ["Tr0ub4dor&3xyz", "kV7-pq9!Zr2m", "correct horse Battery 9"] {
            assert_eq!(password_weakness(strong), None, "{strong}");
        }
        let mut cfg = Config::default();
        assert!(cfg.weak_passwords().is_empty(), "blank = none, allowed");
        assert!(cfg.apply_ini("admin_password = admin12345!\npassword = kV7-pq9!Zr2m").is_empty());
        assert_eq!(cfg.password, "kV7-pq9!Zr2m");
        let weak = cfg.weak_passwords();
        assert_eq!(weak.len(), 1);
        assert!(weak[0].starts_with("admin_password is too weak"), "{weak:?}");
        assert!(cfg.set("password", &"x".repeat(33)).is_err(), "the game sends at most 32 bytes");
    }

    #[test]
    fn setup_scripts_fill_in_the_default_ini() {
        let pw = "kV7-pq9!Zr2m";
        let text = default_ini_with(&[("name", "My City"), ("max_players", "64"), ("host_name", "Owner"), ("admin_password", pw), ("port", "27461")]).unwrap();
        let mut cfg = Config::default();
        assert!(cfg.apply_ini(&text).is_empty());
        assert_eq!((cfg.name.as_str(), cfg.max_players, cfg.host_name.as_deref(), cfg.admin_password.as_str(), cfg.port), ("My City", 64, Some("Owner"), pw, 27461));
        assert_eq!(text.matches("name = My City").count(), 1, "replaced, not added");
        assert!(text.contains("; It must be strong"), "the notes stay");
        assert!(default_ini_with(&[("name", "a;b")]).is_err());
        assert!(default_ini_with(&[("max_players", "lots")]).is_err());
        assert!(default_ini_with(&[("colour", "red")]).is_err());
    }

    #[test]
    fn server_accounts_and_approval_parse_and_key_by_account() {
        let mut c = Config::default();
        assert!(!c.keys_by_account());
        assert!(c.apply_ini("server_accounts = true\naccount_approval = Request\n").is_empty());
        assert!(c.server_accounts && c.keys_by_account());
        assert_eq!(c.account_approval, AccountApproval::Request);
        assert!(c.apply_ini("account_approval = whitelist").is_empty());
        assert_eq!(c.account_approval, AccountApproval::Whitelist);
        let errs = c.apply_ini("account_approval = maybe");
        assert!(errs.iter().any(|e| e.contains("open, request or whitelist")), "{errs:?}");
        assert_eq!(c.account_approval, AccountApproval::Whitelist, "a bad value changes nothing");
        // The default server.ini has the new keys, off.
        let mut d = Config::default();
        assert!(d.apply_ini(DEFAULT_INI).is_empty());
        assert!(!d.server_accounts && d.account_approval == AccountApproval::Open);
    }

    #[test]
    fn max_players_goes_to_200() {
        let mut cfg = Config::default();
        cfg.set("max_players", "200").unwrap();
        assert_eq!(cfg.max_players, 200);
        cfg.set("max_players", "255").unwrap();
        assert_eq!(cfg.max_players, MAX_PLAYERS_LIMIT);
        assert!(cfg.set("max_players", "256").is_err());
    }

    #[test]
    fn private_needs_a_password_and_passwords_are_ini_safe() {
        let mut cfg = Config::default();
        assert!(cfg.apply_ini("private = true").is_empty());
        assert!(cfg.check_start().is_err());
        assert!(cfg.needs_password());
        assert!(cfg.apply_ini("password = hunter2  ; the comment").is_empty());
        assert_eq!(cfg.password, "hunter2");
        assert!(cfg.check_start().is_ok());
        assert!(cfg.set("password", "a;b").is_err());
        assert!(!Config::default().needs_password());
    }

    #[test]
    fn set_ini_value_keeps_comments() {
        let text = "; top\nname = X\n; password =\nport = 1 ; keep me\n[network]\ntunnel = false\n";
        let a = set_ini_value(text, "password", "pw");
        assert_eq!(a, "; top\nname = X\npassword = pw\nport = 1 ; keep me\n[network]\ntunnel = false\n");
        let b = set_ini_value(&a, "password", "");
        assert!(b.contains("\npassword = \n"));
        assert!(set_ini_value(text, "port", "2").contains("port = 2 ; keep me"));
        assert_eq!(set_ini_value("a = 1\r\n[n]\r\n", "private", "true"), "a = 1\r\nprivate = true\r\n[n]\r\n");
        let mut cfg = Config::default();
        assert!(cfg.apply_ini(&set_ini_value(DEFAULT_INI, "password", "pw")).is_empty());
        assert_eq!(cfg.password, "pw");
    }

    #[test]
    fn default_ini_parses_cleanly() {
        let mut cfg = Config::default();
        let problems = cfg.apply_ini(DEFAULT_INI);
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(cfg.port, DEFAULT_PORT);
        assert_eq!(cfg.max_players, DEFAULT_MAX_PLAYERS);
        let mut coop = Config { coop: true, max_players: 16, ..Config::default() };
        coop.cap_coop_players();
        assert_eq!(coop.max_players, COOP_MAX_PLAYERS);
        assert!(!cfg.tunnel);
        assert!(!cfg.upnp);
        assert!(!cfg.public);
        assert!(cfg.max_relay_distance_m.is_none());
        assert_eq!(cfg.state_tiers, StateRelayTiers::default());
    }

    #[test]
    fn state_relay_tiers_thin_by_distance_and_are_configurable() {
        assert_eq!(StateRelayTiers::default().min_interval(999.0), Duration::ZERO, "the whole zone at full rate");
        let t = StateRelayTiers { full_m: 60.0, mid_m: 150.0, far_m: 400.0, zone_m: 1000.0 };
        assert_eq!(t.min_interval(59.0), Duration::ZERO);
        assert_eq!(t.min_interval(100.0), Duration::from_millis(90));
        assert_eq!(t.min_interval(399.0), Duration::from_millis(190));
        assert_eq!(t.min_interval(900.0), Duration::from_millis(990), "far is thinned, not cut");
        assert_eq!(t.min_interval(5_000.0), Duration::from_millis(2490), "outside the zone: map only, still not cut");
        let mut cfg = Config::default();
        assert!(cfg.apply_ini("relay_full_m = 30\nrelay_10hz_m = 80\nrelay_5hz_m = 200").is_empty());
        assert_eq!(cfg.state_tiers, StateRelayTiers { full_m: 30.0, mid_m: 80.0, far_m: 200.0, zone_m: 1000.0 });
        assert_eq!(cfg.state_tiers.min_interval(1500.0), Duration::from_millis(2490), "outside the zone: map only");
        assert!(cfg.set("relay_5hz_m", "far").is_err());
    }

    #[test]
    fn relay_filter_defaults_to_allow_and_supports_distance_culling() {
        let mut cfg = Config::default();
        assert!(cfg.should_relay(1, 2, [0.0, 0.0, 0.0], Some([50_000.0, 0.0, 0.0])));
        cfg.max_relay_distance_m = Some(500.0);
        assert!(cfg.should_relay(1, 2, [0.0, 0.0, 0.0], Some([400.0, 0.0, 0.0])));
        assert!(!cfg.should_relay(1, 2, [0.0, 0.0, 0.0], Some([600.0, 0.0, 0.0])));
        assert!(cfg.should_relay(1, 2, [0.0, 0.0, 0.0], None));
    }

    #[test]
    fn listing_settings_from_the_ini() {
        let sha = "AB".repeat(32);
        let mut cfg = Config::default();
        let ini = format!(
            "description =  Real-life RP, jobs and cars  \ntags = Roleplay, events\nwebsite = https://Example.org/rules\n\
             icon = icon.png\nshow_address = true\nmod = Menu | 1.2.0 | https://github.com/someone/menu | {sha}\n\
             mod = Radio | 2 | https://git.gtahub.st/a/radio | {sha}\n"
        );
        let problems = cfg.apply_ini(&ini);
        assert!(problems.is_empty(), "{problems:?}");
        let l = &cfg.listing;
        assert_eq!(l.description, "Real-life RP, jobs and cars");
        assert_eq!(l.tags, ["roleplay", "events"]);
        assert_eq!(l.website, "https://example.org/rules");
        assert_eq!((l.icon.as_deref(), l.show_address), (Some(Path::new("icon.png")), Some(true)));
        assert_eq!(l.mods.len(), 2);
        assert_eq!(l.mods[0].sha256, "ab".repeat(32));

        let mut bad = Config::default();
        let problems = bad.apply_ini(&format!(
            "tags = pvp, nsfw\nwebsite = http://example.org\nmod = Menu | 1 | https://evil.org/x | {sha}\nmod = only two | parts\n\
             description = bad\u{202E}text\nshow_address = maybe\n"
        ));
        assert_eq!(problems.len(), 6, "{problems:?}");
        assert_eq!(bad.listing, ListingSettings::default(), "nothing invalid is kept");
    }

    #[test]
    fn advertised_caps_match_what_a_mod_is_granted() {
        let plain = Config::default().advertised_caps();
        assert_eq!(plain & (caps::COOP | caps::NPC_SYNC), 0);
        let shared = Config { npc_sync: true, ..Config::default() }.advertised_caps();
        assert_eq!(shared & (caps::COOP | caps::NPC_SYNC), caps::NPC_SYNC);
        assert_eq!(Config { coop: true, ..Config::default() }.advertised_caps(), caps::ALL_V3 | caps::RACE | caps::TDM | caps::AMMO | caps::WALLET);
    }
}
