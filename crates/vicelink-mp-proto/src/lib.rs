// SPDX-License-Identifier: GPL-3.0-or-later
//! Wire protocol **v3** for **GotTwoApples MP** (`1.0.0`), shared by the game DLL, the dedicated
//! server, and the server browser / list service.
//!
//! Pure Rust with zero game or platform dependencies.
//!
//! # Wire Overview
//!
//! Every plain packet is little-endian, at most [`MAX_PACKET_SIZE`] (1179) bytes, and starts with
//! the fixed 18-byte [`Header`]. On the wire it travels sealed ([`secure`], protocol v5): at most
//! [`MAX_DATAGRAM_SIZE`] (1200) bytes, the same MTU-safe size as before encryption.
//!
//! | Offset | Size | Field |
//! | --- | --- | --- |
//! | 0 | 4 | Magic [`MAGIC`] (`VLMP`) |
//! | 4 | 1 | Protocol version ([`PROTO_VERSION`] = `6`) |
//! | 5 | 1 | [`PacketType`] discriminant |
//! | 6 | 2 | `seq`: wrapping `u16` sender packet sequence number |
//! | 8 | 2 | `ack`: latest received packet sequence number from peer |
//! | 10 | 4 | `ack_bits`: 32-bit ack bitfield (`bit i` = `ack - 1 - i` received) |
//! | 14 | 4 | `timestamp_ms`: sender monotonic timestamp in milliseconds |
//!
//! Packets carrying legacy v1/v2 magic (`MYCP`) or any other protocol version byte are rejected
//! with [`DecodeError::VersionMismatch`] and a human-readable diagnostic message.
//!
//! # Channels & Subsystems
//!
//! - **Connection & Browser** ([`conn`]): `Hello`, `Welcome`, `Refuse`, `Ping`, `Pong`, `Bye`,
//!   and unconnected `InfoRequest` / `InfoResponse` with 64-bit anti-spoof nonce.
//! - **Unreliable 30 Hz State** ([`player`], [`vehicle`]): immediate-relay [`PlayerState`]
//!   (with engine velocity, move-blend ratio, flags, discrete state enum) and [`VehicleState`]
//!   (with linear/angular velocity, class-gated [`DriverInputs`] or [`AircraftControls`], lights/siren/horn,
//!   and optional v2-compatible [`VehicleRadio`]).
//! - **Reliable Ordered Events** ([`events`]): [`ReliableChannel`] providing packet-level acks,
//!   RTT-based resends, sequence deduplication, and per-sender ordering for one-off gameplay events.
//! - **Authoritative Traffic Registry** ([`traffic`]): server-assigned stable net ids, ownership
//!   transfers, despawns, periodic generation digests, and compact quantized car/ped states.
//! - **Shared Client Math** ([`math`]): speed-scaled snap threshold `max(6.0, speed * 0.3)` and
//!   projective velocity blending.

pub mod conn;
pub mod events;
pub mod layer;
pub mod listing;
pub mod math;
pub mod outbox;
pub mod player;
pub mod pose;
pub mod secure;
pub mod traffic;
pub mod vehicle;
pub mod voice;
pub mod wire;

use std::fmt;

pub use conn::{
    Bye, ByeReason, ClockSample, Hello, InfoRequest, InfoResponse, MAX_PASSWORD_BYTES, MAX_STATUS_NAMES, Ping, Pong,
    Refuse, RefuseReason, STATUS_MAGIC, STATUS_REQUEST_BYTES, ServerStatus, Welcome,
};
pub use events::{
    EventPayload, INITIAL_RTO_MS, MAX_CHAT_BYTES, MAX_EVENTS_PER_PACKET, MAX_PED_LOOKS_BYTES,
    MAX_PED_LOOKS_ITEMS, MAX_REORDER_WINDOW, MAX_RTO_MS, MAX_UNKNOWN_EVENT_BYTES,
    MAX_CONTENT_CHUNK, MAX_CONTENT_WANT, MAX_HIT_DAMAGE, MAX_LOADOUT_WEAPONS, MAX_PARKED_PER_PLAYER, PARK_ORDER_SLACK_MS, MAX_WEAPON_MODS, MAX_VEHICLE_LOOKS_BYTES, MAX_VEHICLE_LOOKS_PARTS, MIN_RTO_MS,
    PedLooksItem, PedLooksState, ReliableChannel, ReliableEvent, ReliableEventsMsg,
    VehicleLooksPart, VehicleLooksState, WorldState, anim, is_seq_acked,
    vlook_flag, wflag,
};
pub use math::{
    BlendedMotion, MIN_SNAP_THRESHOLD_M, SNAP_THRESHOLD_SPEED_FACTOR, heading_diff_deg,
    heading_from_quat, lerp_heading, nlerp, normalize_quat, projective_velocity_blend,
    projective_velocity_blend_accel, quat_angle_deg, quat_from_heading, snap_threshold,
    snap_threshold_from_vel, vec3_dist, vec3_len,
};
pub use player::{FarState, FarStatesMsg, MAX_MOVE_BLEND_RATIO, PlayerDiscreteState, PlayerState, PlayerStateMsg, pflag};
pub use pose::{
    BonePosition, BoneRotation, ClothingPartPose, MAX_BONE_POSITION_M, MAX_BONE_POSITIONS, DEFAULT_BONE_DELTA_THRESHOLD_DEG, MAX_BONES_PER_PACKET,
    MAX_CLOTHING_BONES_PER_PART, MAX_CLOTHING_PARTS, MAX_PELVIS_DELTA_M, MAX_POSE_BONE_INDEX,
    PELVIS_DELTA_SCALE, PLAYER_POSE_FIXED_SIZE, POSE_BONE_SET_PALETTE_V1, POSE_KEYFRAME_INTERVAL,
    PlayerPoseMsg, RootPoseData, dequantize_pelvis_delta, pose_flag, quantize_pelvis_delta,
};
pub use traffic::{
    CompactCarState, CompactEntityState, CompactPedState, DespawnReason, EntityAdmitRequest,
    EntityAdmitted, EntityDespawn, EntityKind, EntityListDigest, EntityOwnerChange,
    EntityStateEntry, EntityStateMsg, MAX_DIGEST_IDS_PER_PACKET, MAX_ENTITY_STATES_PER_PACKET,
    NpcState, nflag, tflag,
};
pub use vehicle::{
    AircraftControls, DriverInputs, LandingGearState, MAX_SIREN_STATE, RADIO_ENABLED,
    RADIO_HAS_TRACK, RADIO_HEARTBEAT_OFF_MS, RADIO_HEARTBEAT_ON_MS, RADIO_TIME_JUMP_MS,
    VehicleClass, VehicleControls, VehicleRadio, VehicleState, vflag,
};

/// Wire magic bytes for GotTwoApples MP v3 (`VLMP`).
pub const MAGIC: [u8; 4] = *b"VLMP";
/// Legacy v1/v2 co-op wire magic (`MYCP`), recognized so v3 peers emit a clear version-mismatch error.
pub const LEGACY_V2_MAGIC: [u8; 4] = *b"MYCP";
/// Protocol version number (4 since 0.10.0: `PlayerState` carries a shot counter; 5 since
/// 0.20.0: every packet is sealed by [`secure`], so older builds get a clear refusal; 6 since
/// 0.21.0: poses before the skeleton build; 7 since 0.22.0: rockets are fired again from the
/// shooter's copy, which only 0.22.0 guards against, so 0.21.0 is refused).
pub const PROTO_VERSION: u8 = 7;
/// Human-readable MP release version string.
pub const MP_VERSION: &str = "0.26.0";
/// Fixed header length in bytes (`magic[4] + ver[1] + type[1] + seq[2] + ack[2] + ack_bits[4] + ts[4]`).
pub const HEADER_SIZE: usize = 18;
/// Largest datagram on the wire (MTU-safe), sealed or not.
pub const MAX_DATAGRAM_SIZE: usize = 1200;
/// Largest plain packet [`Packet::encode`] produces: it still fits [`MAX_DATAGRAM_SIZE`] once
/// sealed (`1200 - 21 = 1179`). Every packer budgets from this, so nothing is cut on the wire.
pub const MAX_PACKET_SIZE: usize = MAX_DATAGRAM_SIZE - secure::SEAL_OVERHEAD;

/// Default player state update rate (Hz).
pub const DEFAULT_PLAYER_TICK_HZ: u8 = 30;
/// Default vehicle state update rate (Hz).
pub const DEFAULT_VEHICLE_TICK_HZ: u8 = 30;
/// Default traffic entity state update rate (Hz).
pub const DEFAULT_TRAFFIC_TICK_HZ: u8 = 20;

/// Maximum UTF-8 byte length for player / host names.
pub const MAX_NAME_BYTES: usize = 32;
/// Maximum UTF-8 byte length for server names.
pub const MAX_SERVER_NAME_BYTES: usize = 64;
/// Maximum UTF-8 byte length for version strings.
pub const MAX_VERSION_BYTES: usize = 32;
/// Maximum UTF-8 byte length for refuse reason messages.
pub const MAX_REASON_BYTES: usize = 128;

/// Maximum allowed absolute coordinate on any world axis (metres).
pub const MAX_COORD: f32 = 100_000.0;
/// Maximum allowed linear velocity component on any axis (m/s).
pub const MAX_SPEED: f32 = 1_000.0;
/// Maximum allowed angular velocity component on any axis (rad/s).
pub const MAX_ANG_SPEED: f32 = 100.0;

/// Capability bitmask (`u32`) negotiated during `HELLO` / `WELCOME`.
/// Bit 15 of a vehicle `net_id` (0.18.0): a street car a zone owner shares with its followers
/// (`(owner << 16) | WORLD_CAR_BIT | counter`). Player cars keep it clear. The server sends such a
/// car's state only to the sender's followers unless the sender is driving it.
pub const WORLD_CAR_BIT: u32 = 0x8000;

/// Whether `net_id` is a zone owner's shared street car.
#[inline]
pub const fn is_world_car(net_id: u32) -> bool {
    net_id & WORLD_CAR_BIT != 0
}

pub mod caps {
    /// Reliable ordered event channel (`ReliableEvents`).
    pub const RELIABLE_EVENTS: u32 = 1 << 0;
    /// Server-authoritative traffic registry (`EntityAdmit*`, `EntityState`, `EntityOwnerChange`, `EntityDespawn`, `EntityListDigest`).
    pub const TRAFFIC_REGISTRY: u32 = 1 << 1;
    /// Aircraft control surface & landing gear sync in `VehicleState`.
    pub const AIRCRAFT_SYNC: u32 = 1 << 2;
    /// Vehicle radio sub-record sync in `VehicleState`.
    pub const VEHICLE_RADIO: u32 = 1 << 3;
    /// Text chat events over the reliable channel.
    pub const CHAT: u32 = 1 << 4;
    /// Authoritative world time/weather sync over the reliable channel.
    pub const WORLD_SYNC: u32 = 1 << 5;
    /// Real-time player MetaPed outfit & clothing sync over the reliable channel.
    pub const PED_LOOKS: u32 = 1 << 6;
    /// Real-time vehicle variant, livery, preset, and visual mod sync over the reliable channel.
    pub const VEHICLE_LOOKS: u32 = 1 << 7;
    /// Real-time 1:1 ped skeleton pose streaming (`PacketType::PlayerPose`).
    pub const PED_POSE: u32 = 1 << 8;
    /// Player-vs-player hits ([`crate::EventPayload::PlayerHit`]) and kill attribution.
    pub const PVP: u32 = 1 << 9;
    /// Player health for nameplates ([`crate::EventPayload::Health`], tag 17).
    pub const HEALTH: u32 = 1 << 10;
    /// Friend codes ([`crate::EventPayload::FriendId`], tag 18).
    pub const FRIENDS: u32 = 1 << 11;
    /// Server chat commands (`/w`, `/me`, `/l`, admin commands) and server notices
    /// (whispers, emotes, nearby chat, spawn points) over `$VLMP:` session events (0.5.0).
    /// A client only sends `/` commands to a server that negotiated this, so an older server never
    /// relays a whisper to everyone.
    pub const SERVER_EXTRAS: u32 = 1 << 12;
    /// Proximity voice (`PacketType::Voice`, 0.5.0).
    pub const VOICE: u32 = 1 << 13;
    /// 1v1 duels (`/duel`, `$VLMP:D*` session events, 0.7.0). Only players with this
    /// can be challenged, so an older mod never sees an invite it can't answer.
    pub const DUEL: u32 = 1 << 14;
    /// Shared NPCs and zones (0.8.0): `ZoneState` events (tag 19), ped `EntityAdmit*` /
    /// `EntityState` only between a zone owner and its followers, and client `EntityDespawn`.
    /// The mod always offers it; a server grants it only when its host turned `npc_sync` on.
    pub const NPC_SYNC: u32 = 1 << 15;
    /// Money, saved weapons, weapon attachments and dropped weapons (0.14.0):
    /// [`crate::EventPayload::WeaponMods`] (tag 21) and the `$VLMP:E*` session events.
    pub const ECONOMY: u32 = 1 << 16;
    /// Weapons with more than 15 attachments (0.15.0): the extra keys travel in `$VLMP:EK`
    /// lines before `GiveWeapon` / `DropSpawn`, and in `/dropkeys` commands before `/drop`.
    pub const ECONOMY_KEYS: u32 = 1 << 17;
    /// Co-op server (0.17.0): the whole story world stays on (traffic, people, police, events,
    /// missions), Jason and Lucia may be played (one player each). Granted only when the host
    /// turned `coop` on.
    pub const COOP: u32 = 1 << 18;
    /// Full shared world (0.18.0): people travel as `EntityKind::Npc` (weapon, aim, shots, seat,
    /// death), with `NpcLooks`, `EntityHit`, `NpcHitPlayer` and `VehicleRelease` events, and zone
    /// owners share their cars through `VehicleState`. A server gives zones only to clients with
    /// both this and [`NPC_SYNC`], so an older mod keeps its own people and cars.
    pub const NPC_FULL: u32 = 1 << 19;
    /// Encrypted transport (0.20.0, protocol v5): every packet is sealed ([`crate::secure`]).
    /// Always on in v5, where it is the only way in; the bit says so in `Welcome`.
    pub const ENCRYPTED: u32 = 1 << 20;
    /// Server rules and server accounts (0.20.0): the client shows the `$VLMP:RL` rules prompt
    /// and the `$VLMP:GA` account form, and answers with `/rules accept` and `/account`. A
    /// server with rules or its own accounts refuses a client without it (it could never get in).
    pub const SERVER_GATE: u32 = 1 << 21;
    /// Body part in hits (0.21.0): [`crate::EventPayload::PlayerHit`] may carry a `bone`. A client
    /// sends one only to a server that negotiated this, and a server strips it for a victim
    /// without it (a 0.20.0 decoder rejects the extra bytes).
    pub const HIT_BONE: u32 = 1 << 22;
    /// Parked cars (0.21.0): a car its owner left is announced once with
    /// [`crate::EventPayload::VehicleParked`] (tag 26) and stays on every screen with no repeated
    /// sending; the server keeps it for late joiners and removes it with `VehicleRelease`. A server
    /// sends tag 26 only to clients with this; for the others it repeats the parked state as a
    /// `VehicleState` every 2 s (the 0.20.0 keepalive), and a client without it on the server
    /// keeps the 0.20.0 keepalive itself.
    pub const VEHICLE_PARK: u32 = 1 << 23;
    /// Races and zones (0.21.0): the client understands the race events and `ZoneHidden` /
    /// `ZoneShown` (a player went to another part of the server's world and comes back), so a
    /// server tells it those instead of `PlayerLeft` / `PlayerJoined`, and may invite it to races.
    /// Not in [`ALL_V3`] (a server advertises it on its own); the 0.24.0 mod sends it.
    pub const RACE: u32 = 1 << 24;
    /// SixM-style resources (docs/MODDING.md): the client runs the Luau client scripts a
    /// server sends as `$VLMP:XR:` lines and sends its own as `$VLMP:XC:` chat lines. A server sends
    /// those lines only to clients with this (an older client would show them as chat). Bit 30, far
    /// from the next race/sync bits, so parallel work does not collide.
    pub const RESOURCES: u32 = 1 << 30;
    /// Far players in one packet (0.24.0, the plan's batched far sync): a player farther than the
    /// server's far line gets [`crate::PacketType::FarStates`] about once a second, holding the
    /// latest state of every far player, instead of each far player's states one by one.
    pub const FAR_STATES: u32 = 1 << 25;
    /// Camera position (0.24.0): the client sends [`crate::EventPayload::CameraPos`] while its
    /// camera is far from its body, and the server sends it full detail near the camera too.
    pub const CAMERA_POS: u32 = 1 << 26;
    /// Server content (0.24.0): the client fetches a server's package files by SHA-256 with
    /// [`crate::EventPayload::ContentWant`] / `ContentChunk` and keeps them in its cache, instead
    /// of getting whole resources in chat lines.
    pub const CONTENT: u32 = 1 << 27;
    /// Team Deathmatch (0.25.0): the client understands the `$VLMP:M?:` match events and may be
    /// asked to a match. Not in [`ALL_V3`], like [`RACE`] (a server advertises it on its own).
    pub const TDM: u32 = 1 << 28;
    /// Saved ammo (0.25.0): the client reports each carried weapon's rounds (`/ammo`) and reads
    /// the saved ones (`$VLMP:EA:`) before its weapons come back. Not in [`ALL_V3`].
    pub const AMMO: u32 = 1 << 29;
    /// The game's own wallet (0.25.0): the client shows the server's money there and reports
    /// money that left it in the game (`/spent <n>`). Not in [`ALL_V3`].
    pub const WALLET: u32 = 1 << 31;
    /// All capabilities supported by MP v3 (backward-compatible with 1.0.1 via capability bits).
    pub const ALL_V3: u32 = RELIABLE_EVENTS
        | TRAFFIC_REGISTRY
        | AIRCRAFT_SYNC
        | VEHICLE_RADIO
        | CHAT
        | WORLD_SYNC
        | PED_LOOKS
        | VEHICLE_LOOKS
        | PED_POSE
        | PVP
        | HEALTH
        | FRIENDS
        | SERVER_EXTRAS
        | VOICE
        | DUEL
        | NPC_SYNC
        | ECONOMY
        | ECONOMY_KEYS
        | COOP
        | NPC_FULL
        | ENCRYPTED
        | SERVER_GATE
        | HIT_BONE
        | VEHICLE_PARK
        | RESOURCES
        | FAR_STATES
        | CAMERA_POS
        | CONTENT;
}

/// Returns `true` if wrapping 16-bit sequence `a` is strictly newer than `b`.
#[inline]
pub fn seq_newer(a: u16, b: u16) -> bool {
    let diff = a.wrapping_sub(b);
    diff != 0 && diff < 0x8000
}

/// Returns `true` if wrapping 16-bit sequence `a` is strictly older than `b`.
#[inline]
pub fn seq_older(a: u16, b: u16) -> bool {
    seq_newer(b, a)
}

/// Human-readable version mismatch message comparing our protocol version against a remote peer's.
pub fn version_mismatch_message(ours: u8, theirs: u8) -> String {
    if theirs > ours {
        format!(
            "A newer version of Vice Link is out. Update yours to join this server (protocol v{theirs}, you have v{ours})."
        )
    } else if theirs < ours {
        format!(
            "This player or server still runs an older Vice Link (protocol v{theirs}, this one needs v{ours}). They need to update."
        )
    } else {
        format!("Protocol versions match (v{ours}).")
    }
}

/// Peeks the protocol version byte of any `VLMP` (or legacy `MYCP`) datagram without decoding it.
pub fn peek_version(buf: &[u8]) -> Option<u8> {
    if buf.len() >= 5 && (buf[0..4] == MAGIC || buf[0..4] == LEGACY_V2_MAGIC) {
        Some(buf[4])
    } else {
        None
    }
}

/// Wire packet type discriminants carried in [`Header::packet_type`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum PacketType {
    Hello = 1,
    Welcome = 2,
    Refuse = 3,
    Ping = 4,
    Pong = 5,
    Bye = 6,
    InfoRequest = 7,
    InfoResponse = 8,
    PlayerState = 9,
    VehicleState = 10,
    ReliableEvents = 11,
    EntityAdmitRequest = 12,
    EntityAdmitted = 13,
    EntityState = 14,
    EntityOwnerChange = 15,
    EntityDespawn = 16,
    EntityListDigest = 17,
    AckOnly = 18,
    PlayerPose = 19,
    Voice = 20,
    /// Server -> client: the latest states of far players ([`caps::FAR_STATES`], 0.24.0).
    FarStates = 21,
}

impl PacketType {
    /// Converts a wire byte into a [`PacketType`].
    pub fn from_u8(v: u8) -> Option<Self> {
        Some(match v {
            1 => Self::Hello,
            2 => Self::Welcome,
            3 => Self::Refuse,
            4 => Self::Ping,
            5 => Self::Pong,
            6 => Self::Bye,
            7 => Self::InfoRequest,
            8 => Self::InfoResponse,
            9 => Self::PlayerState,
            10 => Self::VehicleState,
            11 => Self::ReliableEvents,
            12 => Self::EntityAdmitRequest,
            13 => Self::EntityAdmitted,
            14 => Self::EntityState,
            15 => Self::EntityOwnerChange,
            16 => Self::EntityDespawn,
            17 => Self::EntityListDigest,
            18 => Self::AckOnly,
            19 => Self::PlayerPose,
            20 => Self::Voice,
            21 => Self::FarStates,
            _ => return None,
        })
    }
}

/// Fixed 18-byte common header present on every protocol v3 datagram.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    /// Protocol version byte (always [`PROTO_VERSION`]).
    pub version: u8,
    /// Packet payload type discriminant.
    pub packet_type: PacketType,
    /// Wrapping 16-bit sender packet sequence number.
    pub seq: u16,
    /// Latest packet sequence number received from the peer.
    pub ack: u16,
    /// 32-bit ack bitfield (`bit i` = `ack.wrapping_sub(1 + i)` received).
    pub ack_bits: u32,
    /// Sender's monotonic timestamp in milliseconds (wrapping `u32`).
    pub timestamp_ms: u32,
}

impl Header {
    /// Constructs a v3 header with [`PROTO_VERSION`].
    pub const fn new(
        packet_type: PacketType,
        seq: u16,
        ack: u16,
        ack_bits: u32,
        timestamp_ms: u32,
    ) -> Self {
        Self { version: PROTO_VERSION, packet_type, seq, ack, ack_bits, timestamp_ms }
    }

    pub(crate) fn write(&self, w: &mut wire::Writer) -> Result<(), EncodeError> {
        if self.version != PROTO_VERSION {
            return Err(EncodeError::InvalidValue("header version must be PROTO_VERSION"));
        }
        w.bytes(&MAGIC)
            .u8(self.version)
            .u8(self.packet_type as u8)
            .u16(self.seq)
            .u16(self.ack)
            .u32(self.ack_bits)
            .u32(self.timestamp_ms);
        Ok(())
    }

    pub(crate) fn read(buf: &[u8]) -> Result<Self, DecodeError> {
        if buf.len() > MAX_PACKET_SIZE {
            return Err(DecodeError::Oversize { len: buf.len(), max: MAX_PACKET_SIZE });
        }
        if buf.len() < 5 {
            return Err(DecodeError::NotOurs);
        }
        if buf[0..4] == LEGACY_V2_MAGIC {
            return Err(DecodeError::VersionMismatch { found: buf[4], expected: PROTO_VERSION });
        }
        if buf[0..4] != MAGIC {
            return Err(DecodeError::NotOurs);
        }
        let version = buf[4];
        if version != PROTO_VERSION {
            return Err(DecodeError::VersionMismatch { found: version, expected: PROTO_VERSION });
        }
        if buf.len() < HEADER_SIZE {
            return Err(DecodeError::Truncated);
        }
        let packet_type = PacketType::from_u8(buf[5]).ok_or(DecodeError::UnknownPacketType(buf[5]))?;
        let seq = u16::from_le_bytes([buf[6], buf[7]]);
        let ack = u16::from_le_bytes([buf[8], buf[9]]);
        let ack_bits = u32::from_le_bytes([buf[10], buf[11], buf[12], buf[13]]);
        let timestamp_ms = u32::from_le_bytes([buf[14], buf[15], buf[16], buf[17]]);
        Ok(Self { version, packet_type, seq, ack, ack_bits, timestamp_ms })
    }
}

/// Errors returned when encoding a [`Packet`] fails validation or exceeds [`MAX_PACKET_SIZE`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EncodeError {
    /// Encoded datagram would exceed [`MAX_PACKET_SIZE`] (1200 bytes).
    Oversize { len: usize, max: usize },
    /// A floating-point field is `NaN` or infinite.
    NonFiniteFloat,
    /// A string exceeds its maximum allowed byte length.
    StringTooLong { len: usize, max: usize },
    /// A batch contains more items than the protocol limit.
    TooManyItems { count: usize, max: usize },
    /// A field violates a protocol invariant (e.g. control/class mismatch, zero net id).
    InvalidValue(&'static str),
}

impl fmt::Display for EncodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Oversize { len, max } => {
                write!(f, "encoded packet is {len} bytes, exceeding max {max} bytes")
            }
            Self::NonFiniteFloat => write!(f, "cannot encode non-finite float (NaN/inf)"),
            Self::StringTooLong { len, max } => {
                write!(f, "string is {len} bytes, exceeding max {max} bytes")
            }
            Self::TooManyItems { count, max } => {
                write!(f, "batch has {count} items, exceeding max {max}")
            }
            Self::InvalidValue(msg) => write!(f, "invalid value: {msg}"),
        }
    }
}

impl std::error::Error for EncodeError {}

/// Errors returned when decoding raw bytes into a [`Packet`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DecodeError {
    /// Buffer does not carry our magic prefix (or is shorter than 5 bytes).
    NotOurs,
    /// Packet is a GotTwoApples packet of a different protocol version.
    VersionMismatch { found: u8, expected: u8 },
    /// Buffer exceeds [`MAX_PACKET_SIZE`] (1200 bytes).
    Oversize { len: usize, max: usize },
    /// Buffer ended unexpectedly before all fields could be read.
    Truncated,
    /// Packet type discriminant is not recognized in v3.
    UnknownPacketType(u8),
    /// Field data failed validation (non-finite float, out-of-range value, bad UTF-8, etc.).
    Malformed(&'static str),
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotOurs => write!(f, "datagram does not match GotTwoApples MP magic"),
            Self::VersionMismatch { found, expected } => {
                f.write_str(&version_mismatch_message(*expected, *found))
            }
            Self::Oversize { len, max } => {
                write!(f, "datagram is {len} bytes, exceeding max {max} bytes")
            }
            Self::Truncated => write!(f, "datagram truncated before end of packet"),
            Self::UnknownPacketType(t) => write!(f, "unknown MP v3 packet type {t}"),
            Self::Malformed(msg) => write!(f, "malformed MP v3 packet: {msg}"),
        }
    }
}

impl std::error::Error for DecodeError {}

/// Typed payload of a protocol v3 [`Packet`].
#[derive(Clone, Debug, PartialEq)]
pub enum Payload {
    Hello(Hello),
    Welcome(Welcome),
    Refuse(Refuse),
    Ping(Ping),
    Pong(Pong),
    Bye(Bye),
    InfoRequest(InfoRequest),
    InfoResponse(InfoResponse),
    PlayerState(PlayerStateMsg),
    VehicleState(VehicleState),
    ReliableEvents(ReliableEventsMsg),
    EntityAdmitRequest(EntityAdmitRequest),
    EntityAdmitted(EntityAdmitted),
    EntityState(EntityStateMsg),
    EntityOwnerChange(EntityOwnerChange),
    EntityDespawn(EntityDespawn),
    EntityListDigest(EntityListDigest),
    AckOnly,
    PlayerPose(PlayerPoseMsg),
    Voice(voice::VoiceMsg),
    FarStates(FarStatesMsg),
}

impl Payload {
    /// Returns the matching [`PacketType`] discriminant for this payload variant.
    pub fn packet_type(&self) -> PacketType {
        match self {
            Self::Hello(_) => PacketType::Hello,
            Self::Welcome(_) => PacketType::Welcome,
            Self::Refuse(_) => PacketType::Refuse,
            Self::Ping(_) => PacketType::Ping,
            Self::Pong(_) => PacketType::Pong,
            Self::Bye(_) => PacketType::Bye,
            Self::InfoRequest(_) => PacketType::InfoRequest,
            Self::InfoResponse(_) => PacketType::InfoResponse,
            Self::PlayerState(_) => PacketType::PlayerState,
            Self::VehicleState(_) => PacketType::VehicleState,
            Self::ReliableEvents(_) => PacketType::ReliableEvents,
            Self::EntityAdmitRequest(_) => PacketType::EntityAdmitRequest,
            Self::EntityAdmitted(_) => PacketType::EntityAdmitted,
            Self::EntityState(_) => PacketType::EntityState,
            Self::EntityOwnerChange(_) => PacketType::EntityOwnerChange,
            Self::EntityDespawn(_) => PacketType::EntityDespawn,
            Self::EntityListDigest(_) => PacketType::EntityListDigest,
            Self::AckOnly => PacketType::AckOnly,
            Self::PlayerPose(_) => PacketType::PlayerPose,
            Self::Voice(_) => PacketType::Voice,
            Self::FarStates(_) => PacketType::FarStates,
        }
    }
}

/// Complete protocol v3 datagram: 18-byte [`Header`] plus typed [`Payload`].
/// An `InfoResponse` packet no longer than `max` bytes: listed player names are dropped from
/// the end until it fits (the player count stays exact). `None` when even that is too long.
/// A status answer uses [`STATUS_REQUEST_BYTES`], the size of the query it answers.
pub fn encode_info_within(timestamp_ms: u32, mut resp: InfoResponse, max: usize) -> Option<Vec<u8>> {
    if let Some(st) = resp.status.as_mut() {
        st.player_names.truncate(MAX_STATUS_NAMES);
    }
    loop {
        // Too long for one packet is an error too: cut names the same way.
        match Packet::new(0, 0, 0, timestamp_ms, Payload::InfoResponse(resp.clone())).encode() {
            Ok(bytes) if bytes.len() <= max => return Some(bytes),
            _ => resp.status.as_mut()?.player_names.pop()?,
        };
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Packet {
    pub header: Header,
    pub payload: Payload,
}

impl Packet {
    /// Creates a new v3 packet whose header `version` and `packet_type` match `payload`.
    pub fn new(seq: u16, ack: u16, ack_bits: u32, timestamp_ms: u32, payload: Payload) -> Self {
        let header = Header::new(payload.packet_type(), seq, ack, ack_bits, timestamp_ms);
        Self { header, payload }
    }

    /// Encodes the packet into little-endian wire bytes, verifying all invariants and enforcing
    /// `bytes.len() <= MAX_PACKET_SIZE` (1200 bytes).
    pub fn encode(&self) -> Result<Vec<u8>, EncodeError> {
        if self.header.packet_type != self.payload.packet_type() {
            return Err(EncodeError::InvalidValue("header packet_type does not match payload"));
        }
        let mut w = wire::Writer::with_capacity(128);
        self.header.write(&mut w)?;
        match &self.payload {
            Payload::Hello(m) => m.write(&mut w)?,
            Payload::Welcome(m) => m.write(&mut w)?,
            Payload::Refuse(m) => m.write(&mut w)?,
            Payload::Ping(m) => m.write(&mut w),
            Payload::Pong(m) => m.write(&mut w),
            Payload::Bye(m) => m.write(&mut w),
            Payload::InfoRequest(m) => m.write(&mut w),
            Payload::InfoResponse(m) => m.write(&mut w)?,
            Payload::PlayerState(m) => m.write(&mut w)?,
            Payload::VehicleState(m) => m.write(&mut w)?,
            Payload::ReliableEvents(m) => m.write(&mut w)?,
            Payload::EntityAdmitRequest(m) => m.write(&mut w)?,
            Payload::EntityAdmitted(m) => m.write(&mut w)?,
            Payload::EntityState(m) => m.write(&mut w)?,
            Payload::EntityOwnerChange(m) => m.write(&mut w)?,
            Payload::EntityDespawn(m) => m.write(&mut w)?,
            Payload::EntityListDigest(m) => m.write(&mut w)?,
            Payload::AckOnly => {}
            Payload::PlayerPose(m) => m.write(&mut w)?,
            Payload::Voice(m) => m.write(&mut w)?,
            Payload::FarStates(m) => m.write(&mut w)?,
        }
        w.into_bytes()
    }

    /// Decodes a protocol v3 packet from raw datagram bytes. Never panics on untrusted input.
    pub fn decode(buf: &[u8]) -> Result<Self, DecodeError> {
        let header = Header::read(buf)?;
        let mut r = wire::Reader::new(buf, HEADER_SIZE);
        let payload = match header.packet_type {
            PacketType::Hello => Payload::Hello(Hello::read(&mut r)?),
            PacketType::Welcome => Payload::Welcome(Welcome::read(&mut r)?),
            PacketType::Refuse => Payload::Refuse(Refuse::read(&mut r)?),
            PacketType::Ping => Payload::Ping(Ping::read(&mut r)?),
            PacketType::Pong => Payload::Pong(Pong::read(&mut r)?),
            PacketType::Bye => Payload::Bye(Bye::read(&mut r)?),
            PacketType::InfoRequest => Payload::InfoRequest(InfoRequest::read(&mut r)?),
            PacketType::InfoResponse => Payload::InfoResponse(InfoResponse::read(&mut r)?),
            PacketType::PlayerState => Payload::PlayerState(PlayerStateMsg::read(&mut r)?),
            PacketType::VehicleState => Payload::VehicleState(VehicleState::read(&mut r)?),
            PacketType::ReliableEvents => Payload::ReliableEvents(ReliableEventsMsg::read(&mut r)?),
            PacketType::EntityAdmitRequest => {
                Payload::EntityAdmitRequest(EntityAdmitRequest::read(&mut r)?)
            }
            PacketType::EntityAdmitted => Payload::EntityAdmitted(EntityAdmitted::read(&mut r)?),
            PacketType::EntityState => Payload::EntityState(EntityStateMsg::read(&mut r)?),
            PacketType::EntityOwnerChange => {
                Payload::EntityOwnerChange(EntityOwnerChange::read(&mut r)?)
            }
            PacketType::EntityDespawn => Payload::EntityDespawn(EntityDespawn::read(&mut r)?),
            PacketType::EntityListDigest => {
                Payload::EntityListDigest(EntityListDigest::read(&mut r)?)
            }
            PacketType::AckOnly => Payload::AckOnly,
            PacketType::PlayerPose => Payload::PlayerPose(PlayerPoseMsg::read(&mut r)?),
            PacketType::Voice => Payload::Voice(voice::VoiceMsg::read(&mut r)?),
            PacketType::FarStates => Payload::FarStates(FarStatesMsg::read(&mut r)?),
        };
        r.finish()?;
        Ok(Self { header, payload })
    }
}

#[cfg(test)]
mod tests;
