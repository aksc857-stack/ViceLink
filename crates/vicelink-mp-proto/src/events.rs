// SPDX-License-Identifier: GPL-3.0-or-later
//! Reliable ordered event types and the [`ReliableChannel`] ack/resend/reorder state machine.

use std::collections::{HashMap, VecDeque};

use crate::wire::{Reader, Writer, valid_pos, valid_vel};
use crate::{
    DecodeError, EncodeError, HEADER_SIZE, Header, MAX_PACKET_SIZE, Packet, PacketType, Payload,
    seq_newer,
};

/// Maximum UTF-8 bytes in a [`EventPayload::Chat`] message.
pub const MAX_CHAT_BYTES: usize = 200;
/// Most weapons in one [`EventPayload::Loadout`].
pub const MAX_LOADOUT_WEAPONS: usize = 16;
/// Most attachments on one weapon in [`EventPayload::WeaponMods`] (the game's own limit).
pub const MAX_WEAPON_MODS: usize = 40;
/// Maximum worn items in a single [`EventPayload::PedLooks`] event.
pub const MAX_PED_LOOKS_ITEMS: usize = 48;
/// Maximum serialized byte size of [`PedLooksState`] (excluding the 1-byte event tag).
pub const MAX_PED_LOOKS_BYTES: usize = 9 + MAX_PED_LOOKS_ITEMS * PedLooksItem::SIZE;
/// Maximum fitted mod parts in a single [`EventPayload::VehicleLooks`] event.
pub const MAX_VEHICLE_LOOKS_PARTS: usize = 64;
/// Maximum serialized byte size of [`VehicleLooksState`] (excluding the 1-byte event tag).
pub const MAX_VEHICLE_LOOKS_BYTES: usize =
    VehicleLooksState::HEAD_SIZE + MAX_VEHICLE_LOOKS_PARTS * VehicleLooksPart::SIZE + 5;
/// Maximum opaque payload bytes accepted for an [`EventPayload::Unknown`] future event.
pub const MAX_UNKNOWN_EVENT_BYTES: usize = MAX_PACKET_SIZE - HEADER_SIZE - 6;
/// Maximum reliable events packed into one `ReliableEvents` packet.
pub const MAX_EVENTS_PER_PACKET: usize = 32;
/// Maximum future sequence numbers buffered per sender before dropping far-future events.
pub const MAX_REORDER_WINDOW: u16 = 256;

/// Default initial retransmission timeout before the first RTT sample (ms).
pub const INITIAL_RTO_MS: u64 = 200;
/// Minimum RTT-based retransmission timeout (ms).
pub const MIN_RTO_MS: u64 = 50;
/// Maximum RTT-based retransmission timeout (ms).
pub const MAX_RTO_MS: u64 = 2000;

/// Emote playback flag bits for [`EventPayload::Emote`].
pub mod anim {
    /// Loop the clip continuously until stopped.
    pub const LOOP: u8 = 1 << 0;
    /// Play on upper body only (allow movement).
    pub const UPPER_BODY: u8 = 1 << 1;
    /// Hold the final frame when the clip finishes.
    pub const HOLD_LAST: u8 = 1 << 2;
}

/// World sync flag bits for [`WorldState::flags`].
pub mod wflag {
    /// Apply time of day (`hour`, `minute`).
    pub const APPLY_TIME: u8 = 1 << 0;
    /// Apply weather (`weather`).
    pub const APPLY_WEATHER: u8 = 1 << 1;
    /// Pause clock progression on clients.
    pub const FREEZE_TIME: u8 = 1 << 2;
    /// Host allows players to damage and kill each other (servers drop `PlayerHit` otherwise).
    pub const PVP: u8 = 1 << 3;
}

/// Authoritative world time and weather payload ([`EventPayload::World`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorldState {
    /// Hour of day (`0..=23`).
    pub hour: u8,
    /// Minute of hour (`0..=59`).
    pub minute: u8,
    /// Weather identifier or hash (`-1` = unchanged).
    pub weather: i32,
    /// [`wflag`] bits.
    pub flags: u8,
}

impl Default for WorldState {
    fn default() -> Self {
        Self { hour: 12, minute: 0, weather: -1, flags: wflag::APPLY_TIME }
    }
}

/// One worn MetaPed clothing item inside [`PedLooksState`] (12 bytes on the wire).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct PedLooksItem {
    /// Item catalog JOAAT hash.
    pub item_hash: u32,
    /// Variation / colorway JOAAT hash (`0` = default / unspecified).
    pub var_hash: u32,
    /// Category / slot JOAAT hash (`0` = unspecified).
    pub category_hash: u32,
}

impl PedLooksItem {
    pub const SIZE: usize = 12;

    fn write(&self, w: &mut Writer) {
        w.u32(self.item_hash).u32(self.var_hash).u32(self.category_hash);
    }

    fn read(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(Self {
            item_hash: r.u32()?,
            var_hash: r.u32()?,
            category_hash: r.u32()?,
        })
    }
}

/// Versioned player MetaPed appearance snapshot delivered over the reliable channel
/// ([`EventPayload::PedLooks`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PedLooksState {
    /// Monotonically increasing revision number for this player (bumps on real change).
    pub version: u32,
    /// Active MetaPed outfit preset hash (`0` = none / unknown).
    pub outfit_hash: u32,
    /// Equipped removable MetaPed items (capped at [`MAX_PED_LOOKS_ITEMS`]).
    pub items: Vec<PedLooksItem>,
}

impl PedLooksState {
    /// Fixed header bytes (`version: u32`, `outfit_hash: u32`, `count: u8`).
    pub const HEAD_SIZE: usize = 9;

    /// Serialized payload length excluding the 1-byte [`EventPayload`] tag.
    #[inline]
    pub fn payload_size(&self) -> usize {
        Self::HEAD_SIZE + self.items.len() * PedLooksItem::SIZE
    }

    /// Returns a copy with zero-hash items removed and item count capped to [`MAX_PED_LOOKS_ITEMS`].
    pub fn clamped(&self) -> Self {
        let mut items = Vec::with_capacity(self.items.len().min(MAX_PED_LOOKS_ITEMS));
        for &it in &self.items {
            if it.item_hash == 0 {
                continue;
            }
            if items.len() >= MAX_PED_LOOKS_ITEMS {
                break;
            }
            items.push(it);
        }
        Self {
            version: self.version,
            outfit_hash: self.outfit_hash,
            items,
        }
    }

    fn write(&self, w: &mut Writer) -> Result<(), EncodeError> {
        if self.items.len() > MAX_PED_LOOKS_ITEMS {
            return Err(EncodeError::TooManyItems {
                count: self.items.len(),
                max: MAX_PED_LOOKS_ITEMS,
            });
        }
        w.u32(self.version)
            .u32(self.outfit_hash)
            .u8(self.items.len() as u8);
        for it in &self.items {
            it.write(w);
        }
        Ok(())
    }

    fn read(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let version = r.u32()?;
        let outfit_hash = r.u32()?;
        let n = usize::from(r.u8()?);
        if n > MAX_PED_LOOKS_ITEMS {
            return Err(DecodeError::Malformed("ped looks item count exceeds limit"));
        }
        let mut items = Vec::with_capacity(n);
        for _ in 0..n {
            items.push(PedLooksItem::read(r)?);
        }
        Ok(Self { version, outfit_hash, items })
    }
}

/// Wire flag bits for [`VehicleLooksState::flags`].
pub mod vlook_flag {
    /// [`VehicleLooksState::parts`] contains every fitted mod part on the vehicle (receiver may
    /// remove extra parts in slots not present in `parts`). When clear, the list was truncated and
    /// receivers only add missing parts.
    pub const PARTS_COMPLETE: u8 = 1 << 0;
    /// Wire-only bit: optional 4-byte `extras_mask: u32` follows `parts`.
    pub(crate) const HAS_EXTRAS: u8 = 1 << 1;
    /// Wire-only bit: optional 1-byte quantized `dirt_level: u8` (`0..=255` -> `0.0..=1.0`) follows.
    pub(crate) const HAS_DIRT: u8 = 1 << 2;
    /// Mask of wire-managed presence bits stripped from [`crate::VehicleLooksState::flags`].
    pub(crate) const WIRE_MASK: u8 = HAS_EXTRAS | HAS_DIRT;
    /// Mask of all defined [`vlook_flag`] bits.
    pub const ALL: u8 = PARTS_COMPLETE | WIRE_MASK;
}

/// One fitted vehicle mod part inside [`VehicleLooksState`] (8 bytes on the wire).
///
/// In GTA VI (`1.0.2.1`), paints (primary/secondary/tertiary/trim), liveries, stickers, wheels,
/// tyres, window tint, police light bars, and body/performance mods all live in the vehicle's mod
/// component as `(slot_hash, item_hash)` pairs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct VehicleLooksPart {
    /// Category / slot JOAAT hash (`0` = unspecified).
    pub slot_hash: u32,
    /// Installed mod item JOAAT hash.
    pub item_hash: u32,
}

impl VehicleLooksPart {
    pub const SIZE: usize = 8;

    fn write(&self, w: &mut Writer) {
        w.u32(self.slot_hash).u32(self.item_hash);
    }

    fn read(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(Self { slot_hash: r.u32()?, item_hash: r.u32()? })
    }
}

/// Versioned vehicle visual variant & mod snapshot delivered over the reliable channel
/// ([`EventPayload::VehicleLooks`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VehicleLooksState {
    /// Stable network id of the vehicle this look applies to.
    pub net_id: u32,
    /// Monotonically increasing revision number for this vehicle (bumps on real change).
    pub version: u32,
    /// Vehicle model hash (64-bit game hash) this look belongs to.
    pub model: u64,
    /// Mod kit JOAAT hash (`CVehicleModComp + 0x2E0`, `0` = none/default).
    pub kit: u32,
    /// Factory variant / agency preset JOAAT hash (`CVehicleModComp + 0x2E4`, `0` = none).
    pub preset: u32,
    /// [`vlook_flag`] bits (`PARTS_COMPLETE` is caller-controlled; `HAS_EXTRAS` and `HAS_DIRT`
    /// are automatically synchronized with `extras_mask` / `dirt_level` during encoding).
    pub flags: u8,
    /// Fitted mod items (capped at [`MAX_VEHICLE_LOOKS_PARTS`]).
    pub parts: Vec<VehicleLooksPart>,
    /// Optional vehicle extra bitmask (`None` when not populated).
    pub extras_mask: Option<u32>,
    /// Optional quantized dirt level (`0` = clean, `255` = maximum dirt).
    pub dirt_level: Option<u8>,
}

impl VehicleLooksState {
    /// Fixed header bytes (`net_id: u32`, `version: u32`, `model: u64`, `kit: u32`, `preset: u32`,
    /// `flags: u8`, `count: u8`).
    pub const HEAD_SIZE: usize = 26;

    /// Returns `true` when [`vlook_flag::PARTS_COMPLETE`] is set.
    #[inline]
    pub const fn parts_complete(&self) -> bool {
        (self.flags & vlook_flag::PARTS_COMPLETE) != 0
    }

    /// Serialized payload length excluding the 1-byte [`EventPayload`] tag.
    #[inline]
    pub fn payload_size(&self) -> usize {
        Self::HEAD_SIZE
            + self.parts.len() * VehicleLooksPart::SIZE
            + if self.extras_mask.is_some() { 4 } else { 0 }
            + if self.dirt_level.is_some() { 1 } else { 0 }
    }

    /// Returns a sanitized copy with zero-hash items removed, duplicate `item_hash` entries
    /// stripped, part count capped at [`MAX_VEHICLE_LOOKS_PARTS`], and `flags` synchronized.
    pub fn clamped(&self) -> Self {
        let mut parts = Vec::with_capacity(self.parts.len().min(MAX_VEHICLE_LOOKS_PARTS));
        let mut truncated = false;
        for &p in &self.parts {
            if p.item_hash == 0 {
                continue;
            }
            if parts.iter().any(|q: &VehicleLooksPart| q.item_hash == p.item_hash) {
                continue;
            }
            if parts.len() >= MAX_VEHICLE_LOOKS_PARTS {
                truncated = true;
                break;
            }
            parts.push(p);
        }
        let mut flags = self.flags & !vlook_flag::WIRE_MASK;
        if truncated {
            flags &= !vlook_flag::PARTS_COMPLETE;
        }
        Self {
            net_id: self.net_id,
            version: self.version,
            model: self.model,
            kit: self.kit,
            preset: self.preset,
            flags,
            parts,
            extras_mask: self.extras_mask,
            dirt_level: self.dirt_level,
        }
    }

    fn write(&self, w: &mut Writer) -> Result<(), EncodeError> {
        if self.parts.len() > MAX_VEHICLE_LOOKS_PARTS {
            return Err(EncodeError::TooManyItems {
                count: self.parts.len(),
                max: MAX_VEHICLE_LOOKS_PARTS,
            });
        }
        if (self.flags & !vlook_flag::ALL) != 0 {
            return Err(EncodeError::InvalidValue("unknown vehicle looks flags"));
        }
        let mut wire_flags = self.flags & !vlook_flag::WIRE_MASK;
        if self.extras_mask.is_some() {
            wire_flags |= vlook_flag::HAS_EXTRAS;
        }
        if self.dirt_level.is_some() {
            wire_flags |= vlook_flag::HAS_DIRT;
        }
        w.u32(self.net_id)
            .u32(self.version)
            .u64(self.model)
            .u32(self.kit)
            .u32(self.preset)
            .u8(wire_flags)
            .u8(self.parts.len() as u8);
        for p in &self.parts {
            p.write(w);
        }
        if let Some(extras) = self.extras_mask {
            w.u32(extras);
        }
        if let Some(dirt) = self.dirt_level {
            w.u8(dirt);
        }
        Ok(())
    }

    fn read(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let net_id = r.u32()?;
        let version = r.u32()?;
        let model = r.u64()?;
        let kit = r.u32()?;
        let preset = r.u32()?;
        let raw_flags = r.u8()?;
        if (raw_flags & !vlook_flag::ALL) != 0 {
            return Err(DecodeError::Malformed("unknown vehicle looks flags"));
        }
        let n = usize::from(r.u8()?);
        if n > MAX_VEHICLE_LOOKS_PARTS {
            return Err(DecodeError::Malformed("vehicle looks part count exceeds limit"));
        }
        let mut parts = Vec::with_capacity(n);
        for _ in 0..n {
            parts.push(VehicleLooksPart::read(r)?);
        }
        let extras_mask = if (raw_flags & vlook_flag::HAS_EXTRAS) != 0 {
            Some(r.u32()?)
        } else {
            None
        };
        let dirt_level = if (raw_flags & vlook_flag::HAS_DIRT) != 0 {
            Some(r.u8()?)
        } else {
            None
        };
        Ok(Self {
            net_id,
            version,
            model,
            kit,
            preset,
            flags: raw_flags & !vlook_flag::WIRE_MASK,
            parts,
            extras_mask,
            dirt_level,
        })
    }
}

/// Discriminant tags for [`EventPayload`].
pub(crate) mod ev_tag {
    pub const JUMP: u8 = 1;
    pub const CLIMB: u8 = 2;
    pub const VAULT: u8 = 3;
    pub const ENTER_VEHICLE: u8 = 4;
    pub const EXIT_VEHICLE: u8 = 5;
    pub const RAGDOLL: u8 = 6;
    pub const MELEE: u8 = 7;
    pub const EMOTE: u8 = 8;
    pub const DEATH: u8 = 9;
    pub const RESPAWN: u8 = 10;
    /// Retired: `WeaponFire` (shot batches) was never sent or used. The number stays taken.
    pub const WEAPON_FIRE: u8 = 11;
    pub const CHAT: u8 = 12;
    pub const WORLD: u8 = 13;
    pub const PED_LOOKS: u8 = 14;
    pub const VEHICLE_LOOKS: u8 = 15;
    pub const PLAYER_HIT: u8 = 16;
    pub const HEALTH: u8 = 17;
    pub const FRIEND_ID: u8 = 18;
    pub const ZONE_STATE: u8 = 19;
    pub const LOADOUT: u8 = 20;
    pub const WEAPON_MODS: u8 = 21;
    pub const NPC_LOOKS: u8 = 22;
    pub const ENTITY_HIT: u8 = 23;
    pub const NPC_HIT_PLAYER: u8 = 24;
    pub const VEHICLE_RELEASE: u8 = 25;
    pub const VEHICLE_PARKED: u8 = 26;
    pub const CAMERA_POS: u8 = 27;
    pub const CONTENT_WANT: u8 = 28;
    pub const CONTENT_CHUNK: u8 = 29;
    /// Highest known tag; anything above decodes as [`super::EventPayload::Unknown`].
    pub const LAST_KNOWN: u8 = CONTENT_CHUNK;
}

/// Largest health damage one [`EventPayload::PlayerHit`] may carry.
pub const MAX_HIT_DAMAGE: u16 = 1_000;
/// Wire-only bit in a [`EventPayload::PlayerHit`] `damage` (0.21.0): a 4-byte `bone` follows.
/// Sent only to peers that negotiated [`crate::caps::HIT_BONE`]; older decoders reject it.
const HIT_HAS_BONE: u16 = 0x8000;
/// Most parked cars one player keeps announced (0.21.0, [`EventPayload::VehicleParked`]): the
/// owner drops its oldest past this, and the server too (oldest per owner first).
pub const MAX_PARKED_PER_PLAYER: usize = 4;
/// Most file hashes in one [`EventPayload::ContentWant`].
pub const MAX_CONTENT_WANT: usize = 32;
/// Most bytes of a file in one [`EventPayload::ContentChunk`] (one chunk fits a packet).
pub const MAX_CONTENT_CHUNK: usize = 960;
/// A `VehicleState` that arrives within this long after a car's `VehicleParked` may have been
/// sent before it (states are unreliable, the park is reliable): it does not wake the car.
pub const PARK_ORDER_SLACK_MS: u64 = 1_000;

/// One-off gameplay event payload delivered over the reliable ordered channel.
#[derive(Clone, Debug, PartialEq)]
pub enum EventPayload {
    /// Player jumped (position and heading at take-off).
    Jump { pos: [f32; 3], heading_deg: f32 },
    /// Player started climbing an obstacle (position and heading at take-off).
    Climb { pos: [f32; 3], heading_deg: f32 },
    /// Player started vaulting an obstacle (position and heading at take-off).
    Vault { pos: [f32; 3], heading_deg: f32 },
    /// Player began entering a vehicle.
    EnterVehicle { vehicle_net_id: u32, seat: u8 },
    /// Player began exiting a vehicle.
    ExitVehicle { vehicle_net_id: u32, seat: u8 },
    /// Player entered ragdoll physics.
    Ragdoll { pos: [f32; 3], vel: [f32; 3], duration_ms: u16 },
    /// Player performed a melee strike.
    Melee { target_net_id: u32, pos: [f32; 3], heading_deg: f32, move_id: u16 },
    /// Player started playing an emote animation (`dict_hash` / `clip_hash`).
    Emote { dict_hash: u32, clip_hash: u32, flags: u8 },
    /// Player died.
    Death { pos: [f32; 3], killer_id: u16, weapon_hash: u32 },
    /// Player respawned.
    Respawn { pos: [f32; 3], heading_deg: f32 },
    /// Short UTF-8 chat message (at most [`MAX_CHAT_BYTES`] bytes).
    Chat { text: String },
    /// Authoritative world time and weather update.
    World(WorldState),
    /// Versioned player MetaPed outfit and worn items snapshot (at most [`MAX_PED_LOOKS_ITEMS`]).
    PedLooks(PedLooksState),
    /// Versioned vehicle kit, preset, and fitted mod parts snapshot (at most [`MAX_VEHICLE_LOOKS_PARTS`]).
    VehicleLooks(VehicleLooksState),
    /// Shooter -> victim: the sender's bullet hit `victim_id`'s copy for `damage` health.
    /// The victim applies it to its own ped (victim-authoritative health).
    /// `bone` (0.21.0, [`crate::caps::HIT_BONE`]): the game's bone-name hash of the body part hit
    /// on the copy (`GET_PED_LAST_DAMAGE_BONE`), `0` = unknown (and always `0` to older peers).
    PlayerHit { victim_id: u16, damage: u16, weapon_hash: u32, bone: u32 },
    /// The sender's own health and total armour, for nameplates (`hp <= max`, `max > 0`).
    Health { hp: u16, max: u16, armor: u16 },
    /// The sender's stable friend id (random per install, never 0). Its last 4 decimal digits
    /// are the `#1234` part of the friend code.
    FriendId { id: u64 },
    /// Server -> client (NPC sync, 0.8.0, only to `NPC_SYNC` clients): the receiver's zone.
    /// `owner_id` = the player whose ambient people the receiver sees (its own id: it owns its
    /// zone); `followers` = how many players follow the receiver's zone (0 unless it owns one).
    ZoneState { owner_id: u16, followers: u8 },
    /// The weapons the sender carries (at most [`MAX_LOADOUT_WEAPONS`], 0.10.0), so copies carry
    /// them too and holstered guns show on the body.
    Loadout { weapons: Vec<u32> },
    /// The attachments (weapon modifier keys, at most [`MAX_WEAPON_MODS`]) on the sender's
    /// `weapon` (0.14.0, only to [`crate::caps::ECONOMY`] clients), so copies show them too.
    WeaponMods { weapon: u32, keys: Vec<u32> },
    /// Zone owner -> server -> followers (0.18.0): the clothes of shared person `net_id`.
    NpcLooks { net_id: u32, looks: PedLooksState },
    /// Follower -> server -> owner (0.18.0): the sender hurt the copy of shared person `net_id`
    /// (or shared vehicle `net_id` when `vehicle`) by `damage`; the owner applies it to the real one.
    EntityHit { vehicle: bool, net_id: u32, damage: u16, weapon_hash: u32 },
    /// Zone owner -> server -> victim (0.18.0): a person in the owner's game hurt `victim_id`'s
    /// copy by `damage`; the victim applies it to its own ped.
    NpcHitPlayer { victim_id: u16, damage: u16, weapon_hash: u32 },
    /// Owner -> server -> others (0.18.0): shared vehicle `net_id` is gone; remove its copy now.
    VehicleRelease { net_id: u32 },
    /// Owner -> server -> others (0.21.0, [`crate::caps::VEHICLE_PARK`]): the car the sender left
    /// has settled here (no controls, no radio). Copies keep it with no further sending; the
    /// server keeps the last one for late joiners. Ends with a newer `VehicleState` (the car moves
    /// again), `VehicleRelease`, or the owner leaving.
    VehicleParked(crate::VehicleState),
    /// Client -> server only (0.24.0, [`crate::caps::CAMERA_POS`]): our camera is far from our
    /// body (sky camera, spectating) at `Some(pos)`, or back with it (`None`). The server counts
    /// the nearer of the two when it thins other players' states for us. Never relayed.
    CameraPos { pos: Option<[f32; 3]> },
    /// Client -> server only (0.24.0, [`crate::caps::CONTENT`]): send me these files (by SHA-256).
    ContentWant { hashes: Vec<[u8; 32]> },
    /// Server -> one client (0.24.0, [`crate::caps::CONTENT`]): `data` is the file `hash`'s bytes
    /// from `offset`, of `total`. Chunks of one file come in order (the reliable channel's order).
    ContentChunk { hash: [u8; 32], offset: u32, total: u32, data: Vec<u8> },
    /// Unrecognized future event tag preserved opaquely so older clients ignore it without
    /// breaking the reliable channel and servers can relay it unchanged.
    Unknown { tag: u8, data: Vec<u8> },
}

impl EventPayload {
    /// Exact serialized byte length of this payload (including its 1-byte tag).
    pub fn wire_size(&self) -> usize {
        1 + match self {
            Self::Jump { .. } | Self::Climb { .. } | Self::Vault { .. } | Self::Respawn { .. } => 16,
            Self::EnterVehicle { .. } | Self::ExitVehicle { .. } => 5,
            Self::Ragdoll { .. } => 26,
            Self::Melee { .. } => 22,
            Self::Emote { .. } => 9,
            Self::Death { .. } => 18,
            Self::Chat { text } => 1 + text.len(),
            Self::World(_) => 7,
            Self::PedLooks(looks) => looks.payload_size(),
            Self::VehicleLooks(looks) => looks.payload_size(),
            Self::PlayerHit { bone, .. } => if *bone == 0 { 8 } else { 12 },
            Self::Health { .. } => 6,
            Self::FriendId { .. } => 8,
            Self::ZoneState { .. } => 3,
            Self::Loadout { weapons } => 1 + 4 * weapons.len(),
            Self::WeaponMods { keys, .. } => 5 + 4 * keys.len(),
            Self::NpcLooks { looks, .. } => 4 + looks.payload_size(),
            Self::EntityHit { .. } => 11,
            Self::NpcHitPlayer { .. } => 8,
            Self::VehicleRelease { .. } => 4,
            Self::VehicleParked(s) => crate::VehicleState::BASE_SIZE + usize::from(s.doors_open != 0),
            Self::CameraPos { pos } => if pos.is_some() { 13 } else { 1 },
            Self::ContentWant { hashes } => 1 + 32 * hashes.len(),
            Self::ContentChunk { data, .. } => 32 + 4 + 4 + 2 + data.len(),
            Self::Unknown { data, .. } => data.len(),
        }
    }

    fn write(&self, w: &mut Writer) -> Result<(), EncodeError> {
        match self {
            Self::Jump { pos, heading_deg } => {
                if !valid_pos(pos) || !heading_deg.is_finite() {
                    return Err(EncodeError::InvalidValue("invalid jump event"));
                }
                w.u8(ev_tag::JUMP).f32s(pos)?.f32(*heading_deg)?;
            }
            Self::Climb { pos, heading_deg } => {
                if !valid_pos(pos) || !heading_deg.is_finite() {
                    return Err(EncodeError::InvalidValue("invalid climb event"));
                }
                w.u8(ev_tag::CLIMB).f32s(pos)?.f32(*heading_deg)?;
            }
            Self::Vault { pos, heading_deg } => {
                if !valid_pos(pos) || !heading_deg.is_finite() {
                    return Err(EncodeError::InvalidValue("invalid vault event"));
                }
                w.u8(ev_tag::VAULT).f32s(pos)?.f32(*heading_deg)?;
            }
            Self::EnterVehicle { vehicle_net_id, seat } => {
                w.u8(ev_tag::ENTER_VEHICLE).u32(*vehicle_net_id).u8(*seat);
            }
            Self::ExitVehicle { vehicle_net_id, seat } => {
                w.u8(ev_tag::EXIT_VEHICLE).u32(*vehicle_net_id).u8(*seat);
            }
            Self::Ragdoll { pos, vel, duration_ms } => {
                if !valid_pos(pos) || !valid_vel(vel) {
                    return Err(EncodeError::InvalidValue("invalid ragdoll event"));
                }
                w.u8(ev_tag::RAGDOLL).f32s(pos)?.f32s(vel)?.u16(*duration_ms);
            }
            Self::Melee { target_net_id, pos, heading_deg, move_id } => {
                if !valid_pos(pos) || !heading_deg.is_finite() {
                    return Err(EncodeError::InvalidValue("invalid melee event"));
                }
                w.u8(ev_tag::MELEE)
                    .u32(*target_net_id)
                    .f32s(pos)?
                    .f32(*heading_deg)?
                    .u16(*move_id);
            }
            Self::Emote { dict_hash, clip_hash, flags } => {
                w.u8(ev_tag::EMOTE).u32(*dict_hash).u32(*clip_hash).u8(*flags);
            }
            Self::Death { pos, killer_id, weapon_hash } => {
                if !valid_pos(pos) {
                    return Err(EncodeError::InvalidValue("invalid death event"));
                }
                w.u8(ev_tag::DEATH).f32s(pos)?.u16(*killer_id).u32(*weapon_hash);
            }
            Self::Respawn { pos, heading_deg } => {
                if !valid_pos(pos) || !heading_deg.is_finite() {
                    return Err(EncodeError::InvalidValue("invalid respawn event"));
                }
                w.u8(ev_tag::RESPAWN).f32s(pos)?.f32(*heading_deg)?;
            }
            Self::Chat { text } => {
                w.u8(ev_tag::CHAT);
                w.str_u8(text, MAX_CHAT_BYTES)?;
            }
            Self::World(world) => {
                if world.hour > 23 || world.minute > 59 {
                    return Err(EncodeError::InvalidValue("world time out of range"));
                }
                w.u8(ev_tag::WORLD)
                    .u8(world.hour)
                    .u8(world.minute)
                    .i32(world.weather)
                    .u8(world.flags);
            }
            Self::PedLooks(looks) => {
                w.u8(ev_tag::PED_LOOKS);
                looks.write(w)?;
            }
            Self::VehicleLooks(looks) => {
                w.u8(ev_tag::VEHICLE_LOOKS);
                looks.write(w)?;
            }
            Self::PlayerHit { victim_id, damage, weapon_hash, bone } => {
                if *victim_id == 0 || *damage == 0 || *damage > MAX_HIT_DAMAGE {
                    return Err(EncodeError::InvalidValue("invalid player hit event"));
                }
                let flag = if *bone == 0 { 0 } else { HIT_HAS_BONE };
                w.u8(ev_tag::PLAYER_HIT).u16(*victim_id).u16(*damage | flag).u32(*weapon_hash);
                if *bone != 0 {
                    w.u32(*bone);
                }
            }
            Self::Health { hp, max, armor } => {
                if *max == 0 || hp > max {
                    return Err(EncodeError::InvalidValue("invalid health event"));
                }
                w.u8(ev_tag::HEALTH).u16(*hp).u16(*max).u16(*armor);
            }
            Self::FriendId { id } => {
                if *id == 0 {
                    return Err(EncodeError::InvalidValue("zero friend id"));
                }
                w.u8(ev_tag::FRIEND_ID).u64(*id);
            }
            Self::ZoneState { owner_id, followers } => {
                if *owner_id == 0 {
                    return Err(EncodeError::InvalidValue("zone owner id cannot be 0"));
                }
                w.u8(ev_tag::ZONE_STATE).u16(*owner_id).u8(*followers);
            }
            Self::NpcLooks { net_id, looks } => {
                if *net_id == 0 {
                    return Err(EncodeError::InvalidValue("npc looks net_id cannot be 0"));
                }
                w.u8(ev_tag::NPC_LOOKS).u32(*net_id);
                looks.write(w)?;
            }
            Self::EntityHit { vehicle, net_id, damage, weapon_hash } => {
                if *net_id == 0 || *damage == 0 || *damage > MAX_HIT_DAMAGE {
                    return Err(EncodeError::InvalidValue("invalid entity hit event"));
                }
                w.u8(ev_tag::ENTITY_HIT).u8(u8::from(*vehicle)).u32(*net_id).u16(*damage).u32(*weapon_hash);
            }
            Self::NpcHitPlayer { victim_id, damage, weapon_hash } => {
                if *victim_id == 0 || *damage == 0 || *damage > MAX_HIT_DAMAGE {
                    return Err(EncodeError::InvalidValue("invalid npc hit event"));
                }
                w.u8(ev_tag::NPC_HIT_PLAYER).u16(*victim_id).u16(*damage).u32(*weapon_hash);
            }
            Self::VehicleRelease { net_id } => {
                if *net_id == 0 {
                    return Err(EncodeError::InvalidValue("vehicle release net_id cannot be 0"));
                }
                w.u8(ev_tag::VEHICLE_RELEASE).u32(*net_id);
            }
            Self::ContentWant { hashes } => {
                if hashes.is_empty() || hashes.len() > MAX_CONTENT_WANT {
                    return Err(EncodeError::TooManyItems { count: hashes.len(), max: MAX_CONTENT_WANT });
                }
                w.u8(ev_tag::CONTENT_WANT).u8(hashes.len() as u8);
                for h in hashes {
                    w.bytes(h);
                }
            }
            Self::ContentChunk { hash, offset, total, data } => {
                if data.len() > MAX_CONTENT_CHUNK || u64::from(*offset) + data.len() as u64 > u64::from(*total) {
                    return Err(EncodeError::InvalidValue("invalid content chunk"));
                }
                w.u8(ev_tag::CONTENT_CHUNK).bytes(hash).u32(*offset).u32(*total).u16(data.len() as u16).bytes(data);
            }
            Self::CameraPos { pos } => {
                w.u8(ev_tag::CAMERA_POS);
                match pos {
                    Some(p) if p.iter().all(|v| v.is_finite()) => {
                        w.u8(1).f32(p[0])?.f32(p[1])?.f32(p[2])?;
                    }
                    Some(_) => return Err(EncodeError::NonFiniteFloat),
                    None => {
                        w.u8(0);
                    }
                }
            }
            Self::VehicleParked(s) => {
                if s.net_id == 0 || !matches!(s.controls, crate::VehicleControls::None) || s.radio.is_some() {
                    return Err(EncodeError::InvalidValue("invalid vehicle parked event"));
                }
                w.u8(ev_tag::VEHICLE_PARKED);
                s.write(w)?;
            }
            Self::Loadout { weapons } => {
                if weapons.len() > MAX_LOADOUT_WEAPONS || weapons.contains(&0) {
                    return Err(EncodeError::InvalidValue("invalid loadout event"));
                }
                w.u8(ev_tag::LOADOUT).u8(weapons.len() as u8);
                for &h in weapons {
                    w.u32(h);
                }
            }
            Self::WeaponMods { weapon, keys } => {
                if *weapon == 0 || keys.len() > MAX_WEAPON_MODS {
                    return Err(EncodeError::InvalidValue("invalid weapon mods event"));
                }
                w.u8(ev_tag::WEAPON_MODS).u32(*weapon).u8(keys.len() as u8);
                for &k in keys {
                    w.u32(k);
                }
            }
            Self::Unknown { tag, data } => {
                if *tag == 0 || *tag <= ev_tag::LAST_KNOWN {
                    return Err(EncodeError::InvalidValue("unknown event tag overlaps known tag"));
                }
                if data.len() > MAX_UNKNOWN_EVENT_BYTES {
                    return Err(EncodeError::Oversize {
                        len: data.len(),
                        max: MAX_UNKNOWN_EVENT_BYTES,
                    });
                }
                w.u8(*tag).bytes(data);
            }
        }
        Ok(())
    }

    fn read(r: &mut Reader<'_>, is_last_in_packet: bool) -> Result<Self, DecodeError> {
        let tag = r.u8()?;
        Ok(match tag {
            ev_tag::JUMP => Self::Jump { pos: r.pos()?, heading_deg: r.f32()? },
            ev_tag::CLIMB => Self::Climb { pos: r.pos()?, heading_deg: r.f32()? },
            ev_tag::VAULT => Self::Vault { pos: r.pos()?, heading_deg: r.f32()? },
            ev_tag::ENTER_VEHICLE => {
                Self::EnterVehicle { vehicle_net_id: r.u32()?, seat: r.u8()? }
            }
            ev_tag::EXIT_VEHICLE => {
                Self::ExitVehicle { vehicle_net_id: r.u32()?, seat: r.u8()? }
            }
            ev_tag::RAGDOLL => {
                Self::Ragdoll { pos: r.pos()?, vel: r.vel()?, duration_ms: r.u16()? }
            }
            ev_tag::MELEE => Self::Melee {
                target_net_id: r.u32()?,
                pos: r.pos()?,
                heading_deg: r.f32()?,
                move_id: r.u16()?,
            },
            ev_tag::EMOTE => {
                Self::Emote { dict_hash: r.u32()?, clip_hash: r.u32()?, flags: r.u8()? }
            }
            ev_tag::DEATH => {
                Self::Death { pos: r.pos()?, killer_id: r.u16()?, weapon_hash: r.u32()? }
            }
            ev_tag::RESPAWN => Self::Respawn { pos: r.pos()?, heading_deg: r.f32()? },
            ev_tag::WEAPON_FIRE => return Err(DecodeError::Malformed("retired weapon fire event")),
            ev_tag::CHAT => Self::Chat { text: r.str_u8(MAX_CHAT_BYTES)? },
            ev_tag::WORLD => {
                let hour = r.u8()?;
                let minute = r.u8()?;
                let weather = r.i32()?;
                let flags = r.u8()?;
                if hour > 23 || minute > 59 {
                    return Err(DecodeError::Malformed("world hour/minute out of range"));
                }
                Self::World(WorldState { hour, minute, weather, flags })
            }
            ev_tag::PED_LOOKS => Self::PedLooks(PedLooksState::read(r)?),
            ev_tag::VEHICLE_LOOKS => Self::VehicleLooks(VehicleLooksState::read(r)?),
            ev_tag::PLAYER_HIT => {
                let (victim_id, raw, weapon_hash) = (r.u16()?, r.u16()?, r.u32()?);
                let damage = raw & !HIT_HAS_BONE;
                let bone = if raw & HIT_HAS_BONE != 0 { r.u32()? } else { 0 };
                if victim_id == 0 || damage == 0 || damage > MAX_HIT_DAMAGE || (raw & HIT_HAS_BONE != 0 && bone == 0) {
                    return Err(DecodeError::Malformed("invalid player hit event"));
                }
                Self::PlayerHit { victim_id, damage, weapon_hash, bone }
            }
            ev_tag::HEALTH => {
                let (hp, max, armor) = (r.u16()?, r.u16()?, r.u16()?);
                if max == 0 || hp > max {
                    return Err(DecodeError::Malformed("invalid health event"));
                }
                Self::Health { hp, max, armor }
            }
            ev_tag::FRIEND_ID => {
                let id = r.u64()?;
                if id == 0 {
                    return Err(DecodeError::Malformed("zero friend id"));
                }
                Self::FriendId { id }
            }
            ev_tag::ZONE_STATE => {
                let (owner_id, followers) = (r.u16()?, r.u8()?);
                if owner_id == 0 {
                    return Err(DecodeError::Malformed("zone owner id cannot be 0"));
                }
                Self::ZoneState { owner_id, followers }
            }
            ev_tag::NPC_LOOKS => {
                let net_id = r.u32()?;
                if net_id == 0 {
                    return Err(DecodeError::Malformed("npc looks net_id cannot be 0"));
                }
                Self::NpcLooks { net_id, looks: PedLooksState::read(r)? }
            }
            ev_tag::ENTITY_HIT => {
                let (vehicle, net_id, damage, weapon_hash) = (r.u8()? != 0, r.u32()?, r.u16()?, r.u32()?);
                if net_id == 0 || damage == 0 || damage > MAX_HIT_DAMAGE {
                    return Err(DecodeError::Malformed("invalid entity hit event"));
                }
                Self::EntityHit { vehicle, net_id, damage, weapon_hash }
            }
            ev_tag::NPC_HIT_PLAYER => {
                let (victim_id, damage, weapon_hash) = (r.u16()?, r.u16()?, r.u32()?);
                if victim_id == 0 || damage == 0 || damage > MAX_HIT_DAMAGE {
                    return Err(DecodeError::Malformed("invalid npc hit event"));
                }
                Self::NpcHitPlayer { victim_id, damage, weapon_hash }
            }
            ev_tag::VEHICLE_RELEASE => {
                let net_id = r.u32()?;
                if net_id == 0 {
                    return Err(DecodeError::Malformed("vehicle release net_id cannot be 0"));
                }
                Self::VehicleRelease { net_id }
            }
            ev_tag::CONTENT_WANT => {
                let n = usize::from(r.u8()?);
                if n == 0 || n > MAX_CONTENT_WANT {
                    return Err(DecodeError::Malformed("content want count"));
                }
                let mut hashes = Vec::with_capacity(n);
                for _ in 0..n {
                    hashes.push(r.take::<32>()?);
                }
                Self::ContentWant { hashes }
            }
            ev_tag::CONTENT_CHUNK => {
                let hash = r.take::<32>()?;
                let offset = r.u32()?;
                let total = r.u32()?;
                let len = usize::from(r.u16()?);
                if len > MAX_CONTENT_CHUNK || u64::from(offset) + len as u64 > u64::from(total) {
                    return Err(DecodeError::Malformed("content chunk out of range"));
                }
                Self::ContentChunk { hash, offset, total, data: r.slice(len)?.to_vec() }
            }
            ev_tag::CAMERA_POS => match r.u8()? {
                0 => Self::CameraPos { pos: None },
                1 => {
                    let p = [r.f32()?, r.f32()?, r.f32()?];
                    if !crate::wire::valid_pos(&p) {
                        return Err(DecodeError::Malformed("camera position out of range"));
                    }
                    Self::CameraPos { pos: Some(p) }
                }
                _ => return Err(DecodeError::Malformed("camera position flag")),
            },
            ev_tag::VEHICLE_PARKED => {
                let s = crate::VehicleState::read(r)?;
                if s.net_id == 0 || !matches!(s.controls, crate::VehicleControls::None) || s.radio.is_some() {
                    return Err(DecodeError::Malformed("invalid vehicle parked event"));
                }
                Self::VehicleParked(s)
            }
            ev_tag::LOADOUT => {
                let n = usize::from(r.u8()?);
                if n > MAX_LOADOUT_WEAPONS {
                    return Err(DecodeError::Malformed("loadout too large"));
                }
                let mut weapons = Vec::with_capacity(n);
                for _ in 0..n {
                    let h = r.u32()?;
                    if h == 0 {
                        return Err(DecodeError::Malformed("zero loadout weapon"));
                    }
                    weapons.push(h);
                }
                Self::Loadout { weapons }
            }
            ev_tag::WEAPON_MODS => {
                let weapon = r.u32()?;
                let n = usize::from(r.u8()?);
                if weapon == 0 || n > MAX_WEAPON_MODS {
                    return Err(DecodeError::Malformed("invalid weapon mods event"));
                }
                let mut keys = Vec::with_capacity(n);
                for _ in 0..n {
                    keys.push(r.u32()?);
                }
                Self::WeaponMods { weapon, keys }
            }
            0 => return Err(DecodeError::Malformed("zero reliable event tag")),
            other => {
                if !is_last_in_packet {
                    return Err(DecodeError::Malformed("unknown reliable event tag before end of batch"));
                }
                let rem = r.remaining();
                if rem > MAX_UNKNOWN_EVENT_BYTES {
                    return Err(DecodeError::Malformed("unknown reliable event exceeds limit"));
                }
                let data = r.slice(rem)?.to_vec();
                Self::Unknown { tag: other, data }
            }
        })
    }
}

/// A sequenced reliable event carrying sender identity and per-sender sequence number.
#[derive(Clone, Debug, PartialEq)]
pub struct ReliableEvent {
    /// Per-sender strictly monotonic wrapping sequence number (for deduplication & ordering).
    pub event_seq: u16,
    /// Player id that originated this event (`0` for server-originated or client pre-relay).
    pub sender_id: u16,
    /// Event body.
    pub payload: EventPayload,
}

impl ReliableEvent {
    /// Fixed envelope overhead (`event_seq: u16`, `sender_id: u16`).
    pub const HEAD_SIZE: usize = 4;

    /// Exact serialized size of this event in bytes.
    pub fn wire_size(&self) -> usize {
        Self::HEAD_SIZE + self.payload.wire_size()
    }

    pub(crate) fn write(&self, w: &mut Writer) -> Result<(), EncodeError> {
        w.u16(self.event_seq).u16(self.sender_id);
        self.payload.write(w)
    }

    pub(crate) fn read(r: &mut Reader<'_>, is_last_in_packet: bool) -> Result<Self, DecodeError> {
        let event_seq = r.u16()?;
        let sender_id = r.u16()?;
        let payload = EventPayload::read(r, is_last_in_packet)?;
        Ok(Self { event_seq, sender_id, payload })
    }
}

/// Wire packet payload for `PKT_RELIABLE_EVENTS`: a batch of [`ReliableEvent`]s.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ReliableEventsMsg {
    pub events: Vec<ReliableEvent>,
}

impl ReliableEventsMsg {
    pub(crate) fn write(&self, w: &mut Writer) -> Result<(), EncodeError> {
        if self.events.len() > MAX_EVENTS_PER_PACKET {
            return Err(EncodeError::TooManyItems {
                count: self.events.len(),
                max: MAX_EVENTS_PER_PACKET,
            });
        }
        w.u8(self.events.len() as u8);
        for ev in &self.events {
            ev.write(w)?;
        }
        Ok(())
    }

    pub(crate) fn read(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let n = usize::from(r.u8()?);
        if n > MAX_EVENTS_PER_PACKET {
            return Err(DecodeError::Malformed("too many reliable events in packet"));
        }
        let mut events = Vec::with_capacity(n);
        for i in 0..n {
            events.push(ReliableEvent::read(r, i + 1 == n)?);
        }
        Ok(Self { events })
    }
}

/// Returns `true` if `packet_seq` is acknowledged by `(ack, ack_bits)`.
///
/// `ack` acknowledges itself, and bit `i` (`0..32`) in `ack_bits` acknowledges
/// `ack.wrapping_sub(1 + i)`.
#[inline]
pub fn is_seq_acked(packet_seq: u16, ack: u16, ack_bits: u32) -> bool {
    if packet_seq == ack {
        return true;
    }
    let diff = ack.wrapping_sub(packet_seq);
    if (1..=32).contains(&diff) {
        (ack_bits & (1u32 << (diff - 1))) != 0
    } else {
        false
    }
}

#[derive(Clone, Debug)]
struct PendingEvent {
    event: ReliableEvent,
    last_sent_ms: Option<u64>,
    attempts: u32,
}

#[derive(Clone, Debug)]
struct InFlightPacket {
    packet_seq: u16,
    sent_at_ms: u64,
    event_keys: Vec<(u16, u16)>,
}

#[derive(Clone, Debug, Default)]
struct SenderRxState {
    next_expected: u16,
    buffered: HashMap<u16, ReliableEvent>,
}

/// Reliable ordered event channel with packet-level `(seq, ack, ack_bits)` tracking,
/// RTT-based retransmission timeouts, sequence deduplication, and per-sender in-order delivery.
///
/// # Usage
/// 1. Enqueue outgoing events via [`ReliableChannel::enqueue`].
/// 2. Periodically call [`ReliableChannel::poll_send`] with a steady millisecond clock (`now_ms`)
///    to obtain `ReliableEvents` packets to transmit (each guaranteed `<= MAX_PACKET_SIZE`).
/// 3. Feed incoming headers/events to [`ReliableChannel::on_receive`] (or
///    [`ReliableChannel::process_header`] for unreliable packets) to update acks, adapt RTT,
///    retire acknowledged events, and obtain in-order deduplicated events.
/// 4. If no outbound packet was sent after receiving remote packets, call
///    [`ReliableChannel::poll_ack_packet`] to emit a compact 18-byte `AckOnly` packet.
#[derive(Clone, Debug)]
pub struct ReliableChannel {
    next_packet_seq: u16,
    next_tx_event_seq: HashMap<u16, u16>,
    send_queue: VecDeque<PendingEvent>,
    in_flight: VecDeque<InFlightPacket>,
    has_remote_ack: bool,
    remote_ack: u16,
    remote_ack_bits: u32,
    ack_dirty: bool,
    srtt_ms: Option<f64>,
    rttvar_ms: f64,
    rx_by_sender: HashMap<u16, SenderRxState>,
    /// Events refused at enqueue: they would not encode, and one that never arrives holds every
    /// later event of its sender back on the other side (0.25.0: a whole session stood still).
    refused: Vec<&'static str>,
}

impl Default for ReliableChannel {
    fn default() -> Self {
        Self::new()
    }
}

impl ReliableChannel {
    /// Maximum tracked in-flight packets kept for ack/RTT correlation.
    const MAX_IN_FLIGHT: usize = 256;

    /// Creates a fresh reliable channel.
    pub fn new() -> Self {
        Self {
            // Start packet seq at 1 so an initial peer header with (ack=0, ack_bits=0)
            // never falsely acknowledges our first packet before any exchange occurs.
            next_packet_seq: 1,
            next_tx_event_seq: HashMap::new(),
            send_queue: VecDeque::new(),
            in_flight: VecDeque::new(),
            has_remote_ack: false,
            remote_ack: 0,
            remote_ack_bits: 0,
            ack_dirty: false,
            srtt_ms: None,
            rttvar_ms: 50.0,
            rx_by_sender: HashMap::new(),
            refused: Vec::new(),
        }
    }

    /// Why `payload` would never go out (it does not encode or does not fit a packet), if so.
    fn unsendable(payload: &EventPayload) -> Option<&'static str> {
        let mut w = Writer::with_capacity(64);
        if let Err(e) = payload.write(&mut w) {
            return Some(match e {
                EncodeError::InvalidValue(why) => why,
                _ => "it does not encode",
            });
        }
        let max_payload_bytes = MAX_PACKET_SIZE - HEADER_SIZE - 1;
        (ReliableEvent::HEAD_SIZE + payload.wire_size() > max_payload_bytes).then_some("it is too big for a packet")
    }

    /// The events refused since the last call (why each was), for the log.
    pub fn take_refused(&mut self) -> Vec<&'static str> {
        std::mem::take(&mut self.refused)
    }

    /// Allocates the next wrapping 16-bit packet sequence number.
    pub fn next_packet_seq(&mut self) -> u16 {
        let s = self.next_packet_seq;
        self.next_packet_seq = self.next_packet_seq.wrapping_add(1);
        s
    }

    /// Builds a [`Header`] for any outgoing packet, piggybacking the latest `(ack, ack_bits)`.
    pub fn build_header(&mut self, packet_type: PacketType, now_ms: u64) -> Header {
        let seq = self.next_packet_seq();
        self.ack_dirty = false;
        Header::new(packet_type, seq, self.remote_ack, self.remote_ack_bits, now_ms as u32)
    }

    /// Current smoothed RTT estimate in milliseconds, if at least one ack sample has been recorded.
    pub fn srtt_ms(&self) -> Option<f64> {
        self.srtt_ms
    }

    /// Current RTT-based retransmission timeout in milliseconds (RFC 6298 style, clamped to
    /// `[MIN_RTO_MS, MAX_RTO_MS]`).
    pub fn rto_ms(&self) -> u64 {
        match self.srtt_ms {
            Some(srtt) => (srtt + 4.0 * self.rttvar_ms)
                .round()
                .clamp(MIN_RTO_MS as f64, MAX_RTO_MS as f64) as u64,
            None => INITIAL_RTO_MS,
        }
    }

    /// Number of unacknowledged reliable events still waiting in the send queue.
    pub fn pending_count(&self) -> usize {
        self.send_queue.len()
    }

    /// Latest remote packet sequence and 32-bit ack bitfield we will stamp on outgoing headers.
    pub fn ack_state(&self) -> (u16, u32) {
        (self.remote_ack, self.remote_ack_bits)
    }

    /// Returns `true` if we received packets whose acknowledgements have not been sent yet.
    pub fn needs_ack(&self) -> bool {
        self.ack_dirty
    }

    /// Enqueues a new reliable event for `sender_id`, assigning the next per-sender `event_seq`.
    pub fn enqueue(&mut self, sender_id: u16, payload: EventPayload) -> u16 {
        if let Some(why) = Self::unsendable(&payload) {
            // Not sent and no sequence number taken: the events after it still arrive.
            if self.refused.len() < 64 {
                self.refused.push(why);
            }
            return self.next_tx_event_seq.get(&sender_id).copied().unwrap_or(0);
        }
        let seq_slot = self.next_tx_event_seq.entry(sender_id).or_insert(0);
        let event_seq = *seq_slot;
        *seq_slot = seq_slot.wrapping_add(1);
        self.send_queue.push_back(PendingEvent {
            event: ReliableEvent { event_seq, sender_id, payload },
            last_sent_ms: None,
            attempts: 0,
        });
        event_seq
    }

    /// Enqueues an already-sequenced [`ReliableEvent`] (e.g. when a server forwards an event),
    /// ignoring it if `(sender_id, event_seq)` is already queued.
    pub fn enqueue_event(&mut self, event: ReliableEvent) {
        let key = (event.sender_id, event.event_seq);
        if self
            .send_queue
            .iter()
            .any(|p| (p.event.sender_id, p.event.event_seq) == key)
        {
            return;
        }
        self.send_queue.push_back(PendingEvent { event, last_sent_ms: None, attempts: 0 });
    }

    /// Produces zero or more `ReliableEvents` packets for newly queued or timed-out events.
    ///
    /// Every returned packet is guaranteed to encode within [`MAX_PACKET_SIZE`] bytes.
    pub fn poll_send(&mut self, now_ms: u64) -> Vec<Packet> {
        let base_rto = self.rto_ms();
        let max_payload_bytes = MAX_PACKET_SIZE - HEADER_SIZE - 1; // 1 byte event count

        // Identify indices of due events.
        let mut due_indices = Vec::new();
        for (idx, pending) in self.send_queue.iter().enumerate() {
            let due = match pending.last_sent_ms {
                None => true,
                Some(last) => {
                    let shift = pending.attempts.saturating_sub(1).min(3);
                    let timeout = base_rto.saturating_mul(1u64 << shift).min(MAX_RTO_MS);
                    now_ms.saturating_sub(last) >= timeout
                }
            };
            if due {
                due_indices.push(idx);
            }
        }
        if due_indices.is_empty() {
            return Vec::new();
        }

        // Pack due events into <= MAX_PACKET_SIZE packets.
        let mut packets = Vec::new();
        let mut cur_events: Vec<ReliableEvent> = Vec::new();
        let mut cur_keys: Vec<(u16, u16)> = Vec::new();
        let mut cur_bytes = 0usize;

        for idx in due_indices {
            let ev_size = self.send_queue[idx].event.wire_size();
            if ev_size > max_payload_bytes {
                // Should never happen for valid events, skip rather than loop forever.
                continue;
            }
            if !cur_events.is_empty()
                && (cur_bytes + ev_size > max_payload_bytes
                    || cur_events.len() >= MAX_EVENTS_PER_PACKET)
            {
                let pkt = self.emit_event_packet(now_ms, cur_events, cur_keys);
                packets.push(pkt);
                cur_events = Vec::new();
                cur_keys = Vec::new();
                cur_bytes = 0;
            }
            let pending = &mut self.send_queue[idx];
            pending.last_sent_ms = Some(now_ms);
            pending.attempts = pending.attempts.saturating_add(1);
            cur_bytes += ev_size;
            cur_keys.push((pending.event.sender_id, pending.event.event_seq));
            cur_events.push(pending.event.clone());
            // An unknown tag has no length on the wire: it can only be read as the last event.
            if matches!(pending.event.payload, EventPayload::Unknown { .. }) {
                let pkt = self.emit_event_packet(now_ms, std::mem::take(&mut cur_events), std::mem::take(&mut cur_keys));
                packets.push(pkt);
                cur_bytes = 0;
            }
        }

        if !cur_events.is_empty() {
            packets.push(self.emit_event_packet(now_ms, cur_events, cur_keys));
        }

        packets
    }

    fn emit_event_packet(
        &mut self,
        now_ms: u64,
        events: Vec<ReliableEvent>,
        event_keys: Vec<(u16, u16)>,
    ) -> Packet {
        let header = self.build_header(PacketType::ReliableEvents, now_ms);
        if self.in_flight.len() >= Self::MAX_IN_FLIGHT {
            self.in_flight.pop_front();
        }
        self.in_flight.push_back(InFlightPacket {
            packet_seq: header.seq,
            sent_at_ms: now_ms,
            event_keys,
        });
        Packet { header, payload: Payload::ReliableEvents(ReliableEventsMsg { events }) }
    }

    /// Emits a standalone 18-byte `AckOnly` packet if new remote packets have not yet been acked.
    pub fn poll_ack_packet(&mut self, now_ms: u64) -> Option<Packet> {
        if !self.ack_dirty {
            return None;
        }
        let header = self.build_header(PacketType::AckOnly, now_ms);
        Some(Packet { header, payload: Payload::AckOnly })
    }

    /// Processes an incoming packet [`Header`]: updates our receive ack bitfield, processes
    /// the peer's `(ack, ack_bits)` to retire acknowledged events, and updates the RTT estimate.
    pub fn process_header(&mut self, header: &Header, now_ms: u64) {
        self.record_remote_seq(header.seq);
        self.process_acks(header.ack, header.ack_bits, now_ms);
    }

    fn record_remote_seq(&mut self, seq: u16) {
        self.ack_dirty = true;
        if !self.has_remote_ack {
            self.has_remote_ack = true;
            self.remote_ack = seq;
            self.remote_ack_bits = 0;
            return;
        }
        if seq == self.remote_ack {
            return;
        }
        if seq_newer(seq, self.remote_ack) {
            let shift = u32::from(seq.wrapping_sub(self.remote_ack));
            if shift >= 32 {
                self.remote_ack_bits = 0;
            } else {
                self.remote_ack_bits = (self.remote_ack_bits << shift) | (1u32 << (shift - 1));
            }
            self.remote_ack = seq;
        } else {
            let diff = u32::from(self.remote_ack.wrapping_sub(seq));
            if (1..=32).contains(&diff) {
                self.remote_ack_bits |= 1u32 << (diff - 1);
            }
        }
    }

    fn process_acks(&mut self, ack: u16, ack_bits: u32, now_ms: u64) {
        let mut acked_keys: Vec<(u16, u16)> = Vec::new();
        let mut rtt_samples: Vec<u64> = Vec::new();
        let mut remaining = VecDeque::with_capacity(self.in_flight.len());

        while let Some(pkt) = self.in_flight.pop_front() {
            if is_seq_acked(pkt.packet_seq, ack, ack_bits) {
                rtt_samples.push(now_ms.saturating_sub(pkt.sent_at_ms));
                acked_keys.extend(pkt.event_keys);
            } else {
                remaining.push_back(pkt);
            }
        }
        self.in_flight = remaining;

        for sample in rtt_samples {
            self.update_rtt(sample as f64);
        }

        if !acked_keys.is_empty() {
            self.send_queue
                .retain(|p| !acked_keys.contains(&(p.event.sender_id, p.event.event_seq)));
        }
    }

    fn update_rtt(&mut self, sample_ms: f64) {
        match self.srtt_ms {
            None => {
                self.srtt_ms = Some(sample_ms);
                self.rttvar_ms = (sample_ms / 2.0).max(10.0);
            }
            Some(srtt) => {
                // RFC 6298 smoothing (alpha = 1/8, beta = 1/4).
                let diff = (srtt - sample_ms).abs();
                self.rttvar_ms = 0.75 * self.rttvar_ms + 0.25 * diff;
                self.srtt_ms = Some(0.875 * srtt + 0.125 * sample_ms);
            }
        }
    }

    /// Processes an incoming `ReliableEvents` packet: updates acks/RTT, deduplicates by
    /// `(sender_id, event_seq)`, buffers out-of-order events, and returns all newly deliverable
    /// events in strict per-sender sequence order.
    pub fn on_receive(
        &mut self,
        header: &Header,
        events: &[ReliableEvent],
        now_ms: u64,
    ) -> Vec<ReliableEvent> {
        self.process_header(header, now_ms);
        let mut delivered = Vec::new();
        for ev in events {
            let rx = self.rx_by_sender.entry(ev.sender_id).or_default();
            if ev.event_seq == rx.next_expected {
                delivered.push(ev.clone());
                rx.next_expected = rx.next_expected.wrapping_add(1);
                while let Some(buffered) = rx.buffered.remove(&rx.next_expected) {
                    delivered.push(buffered);
                    rx.next_expected = rx.next_expected.wrapping_add(1);
                }
            } else if seq_newer(ev.event_seq, rx.next_expected) {
                let gap = ev.event_seq.wrapping_sub(rx.next_expected);
                if gap <= MAX_REORDER_WINDOW {
                    rx.buffered.entry(ev.event_seq).or_insert_with(|| ev.clone());
                }
            }
            // Otherwise ev.event_seq is older than rx.next_expected -> duplicate, ignore.
        }
        delivered
    }

    /// Resets per-sender receive state (e.g. when a player disconnects and their id may be reused).
    pub fn forget_sender(&mut self, sender_id: u16) {
        self.rx_by_sender.remove(&sender_id);
        self.next_tx_event_seq.remove(&sender_id);
        self.send_queue.retain(|p| p.event.sender_id != sender_id);
    }
}
