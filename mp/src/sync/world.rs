// SPDX-License-Identifier: GPL-3.0-or-later
//! Game-thread shared state between sync modules.
//!
//! The player module and the vehicle module each own their copies, but they need to find each
//! other's: a remote player sitting in a remote car must be seated in that car's copy, and the
//! local player's `PlayerState.vehicle_net_id` must name the id the vehicle module gave our car.
//!
//! One process-wide table behind a mutex. It used to be thread-local, but `on_session_end` runs on
//! the `mp-net` thread, so its clears never reached the game thread's copy and stale entries
//! survived a reconnect. Modules must clear what they own in `on_session_end` ([`clear`] wipes
//! everything, for the registry's own session teardown). Tests keep a per-thread table so
//! parallel test threads don't share state.

use std::collections::{HashMap, HashSet};

/// A remote vehicle's copy in our game.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VehicleCopy {
    /// Game entity pointer of the copy (`0` while its spawn is still pending).
    pub entity: u64,
    /// Player id that owns (drives) the vehicle and sends its `VehicleState`.
    pub owner_id: u16,
    /// Model hash of the vehicle.
    pub model: u64,
}

/// A remote player's ped copy in our game.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlayerCopy {
    /// Game entity pointer of the ped copy (`0` while its spawn is still pending).
    pub entity: u64,
}

/// Latest known world position and posture of a remote player, published by the
/// player module for `markers` (far-player coords blips and nameplate anchors).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RemotePlayerPos {
    pub pos: [f32; 3],
    pub in_vehicle: bool,
    pub crouched: bool,
    pub dead: bool,
}

/// Shared lookup tables, written by the module that owns each kind of copy.
#[derive(Debug, Default)]
pub struct SyncWorld {
    /// Remote vehicle copies by `vehicle_net_id`. Written by the vehicle module only.
    pub vehicle_copies: HashMap<u32, VehicleCopy>,
    /// Remote player ped copies by player id. Written by the player module only.
    pub player_copies: HashMap<u16, PlayerCopy>,
    /// Script handle of each copy, with the entity it was for (stale when that no longer matches
    /// `player_copies`). Written by the player module; markers checks line of sight with it.
    pub player_copy_handles: HashMap<u16, (u64, vicelink_game::entity::ScriptHandle)>,
    /// Latest known world position & posture per remote player id. Written by the player module only.
    pub player_positions: HashMap<u16, RemotePlayerPos>,
    /// Live `CBlip` handles owned by the `markers` module (both entity-attached and far-player
    /// coords blips). Written by the markers module; read by `mission_lock` so our player blips
    /// are never hidden.
    pub marker_blips: HashSet<u32>,
    /// The `vehicle_net_id` the vehicle module assigned to the vehicle the LOCAL player is in,
    /// with our seat (`0` = driver). `None` on foot. Written by the vehicle module only; the
    /// player module copies it into the outgoing `PlayerState`.
    pub local_vehicle: Option<(u32, u8)>,
    /// Entity pointer of the vehicle the local player is in (`0` on foot), as read this frame.
    /// Written by the vehicle module only.
    pub local_vehicle_entity: u64,
    /// The local character body and the hidden story ped (`sync::character`): never cleared.
    pub local_character_peds: Vec<u64>,
    /// Shared NPC copies we spawned (`sync::npcs`, 0.8.0). Written by the npcs module only.
    pub npc_copies: HashSet<u64>,
    /// Zone owner (0.18.0): people seated in the cars we share, `ped → (vehicle entity, its
    /// net id, logical seat)`. Written by the vehicle module; the npcs module shares only
    /// people on foot or in one of these cars.
    pub shared_vehicle_seats: HashMap<u64, (u64, u32, u8)>,
    /// Our zone role (0.18.0), written by the npcs module: `Some(true)` owner with followers,
    /// `Some(false)` follower, `None` neither. The vehicle module shares cars only as an owner.
    pub zone_sharing: Option<bool>,
    /// 0.21.0: the shared car the local player is getting into (`0` = none), as sent in our
    /// `EnteringVehicle` state. Written by the player module; the vehicle module holds that copy's
    /// doors meanwhile (the owner's game plays our entry on its real car and sends the door back).
    pub local_entering_net_id: u32,
    /// 0.26.0: the car we walk into that the vehicle module shared at the first step (id, entity).
    pub local_entering_shared: Option<(u32, u64)>,
    /// 0.26.0: the server passes on the newer events (it said so after our hello).
    pub layer_ok: bool,
}

impl SyncWorld {
    /// The copy entity for a remote vehicle id, if spawned.
    pub fn vehicle_entity(&self, net_id: u32) -> Option<u64> {
        self.vehicle_copies
            .get(&net_id)
            .map(|c| c.entity)
            .filter(|&e| e != 0)
    }

    /// The ped copy entity for a remote player, if spawned.
    pub fn player_entity(&self, player_id: u16) -> Option<u64> {
        self.player_copies
            .get(&player_id)
            .map(|c| c.entity)
            .filter(|&e| e != 0)
    }

    /// True when `entity` is any of our remote copies (players or vehicles). Used by the
    /// mission lock to exempt copy blips, and by readers to skip copies.
    pub fn is_copy(&self, entity: u64) -> bool {
        entity != 0
            && (self.vehicle_copies.values().any(|c| c.entity == entity)
                || self.player_copies.values().any(|c| c.entity == entity)
                || self.npc_copies.contains(&entity))
    }

    /// True when `handle` is one of our MP player marker blips (entity-attached or coords).
    pub fn is_marker_blip(&self, handle: u32) -> bool {
        handle != 0 && self.marker_blips.contains(&handle)
    }
}

#[cfg(not(test))]
static WORLD: std::sync::LazyLock<std::sync::Mutex<SyncWorld>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(SyncWorld::default()));

#[cfg(test)]
thread_local! {
    static WORLD: std::cell::RefCell<SyncWorld> = std::cell::RefCell::new(SyncWorld::default());
}

/// Runs `f` with shared access to the [`SyncWorld`].
///
/// Do not call `with_world` again from inside `f` (it would deadlock, or panic in tests).
#[cfg(not(test))]
pub fn with_world<R>(f: impl FnOnce(&mut SyncWorld) -> R) -> R {
    let mut w = WORLD.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    f(&mut w)
}

/// Runs `f` with shared access to the [`SyncWorld`] (per test thread).
#[cfg(test)]
pub fn with_world<R>(f: impl FnOnce(&mut SyncWorld) -> R) -> R {
    WORLD.with(|w| f(&mut w.borrow_mut()))
}

/// Clears every table (session teardown).
pub fn clear() {
    with_world(|w| *w = SyncWorld::default());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lookups_skip_pending_spawns_and_clear_resets() {
        clear();
        with_world(|w| {
            w.vehicle_copies.insert(7, VehicleCopy { entity: 0, owner_id: 2, model: 1 });
            w.player_copies.insert(2, PlayerCopy { entity: 0xABC });
            w.player_positions.insert(
                2,
                RemotePlayerPos {
                    pos: [10.0, 20.0, 30.0],
                    in_vehicle: false,
                    crouched: false,
                    dead: false,
                },
            );
            w.marker_blips.insert(0x0105);
        });
        with_world(|w| {
            assert_eq!(w.vehicle_entity(7), None, "pending spawn is not an entity yet");
            assert_eq!(w.player_entity(2), Some(0xABC));
            assert!(w.is_copy(0xABC));
            assert!(!w.is_copy(0));
            assert!(w.is_marker_blip(0x0105));
            assert!(!w.is_marker_blip(0));
            assert!(!w.is_marker_blip(0x0205));
            assert_eq!(w.player_positions.get(&2).map(|p| p.pos), Some([10.0, 20.0, 30.0]));
        });
        clear();
        with_world(|w| {
            assert!(w.player_copies.is_empty());
            assert!(w.player_positions.is_empty());
            assert!(w.marker_blips.is_empty());
            assert!(w.local_vehicle.is_none());
        });
    }
}
