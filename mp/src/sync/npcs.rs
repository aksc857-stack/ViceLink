// SPDX-License-Identifier: GPL-3.0-or-later
//! Shared people and zones (`sync_npcs`, 0.8.0, full in 0.18.0). Design:
//! `docs/research/npc-sync/NOTES.md`.
//!
//! Runs only when the server granted `caps::NPC_SYNC` and `caps::NPC_FULL`. The server puts
//! each player in a zone (`ZoneState`):
//! - **Owner** with followers: shares the people around it (at most [`MAX_SHARED`] within
//!   [`SHARE_RADIUS_M`], kept until [`KEEP_RADIUS_M`]) as `EntityKind::Npc` registry entities:
//!   the full player-style state (movement, weapon, aim, shots, ragdoll, death, the shared car
//!   and seat) 5 times a second, and their clothes once (`NpcLooks`). People in a car are shared
//!   only when the vehicle module shares that car. On a co-op story mission, the mission's people
//!   are shared too. A follower's hit (`EntityHit`) is applied to the real person.
//! - **Follower**: hides its own people and cars nearby and shows the owner's people as copies
//!   driven by the player-copy code (walk, weapon, aim, zero-damage shots, seat, death). Its own
//!   hits on a copy are sent to the owner. On its own story mission it keeps the mission's
//!   people and shows no copies of the owner's (they would be doubled).
//!
//! Only entities this module spawned are ever despawned: Jason/Lucia (the local body and the
//! hidden story ped) are excluded from every scan and sweep. Every decision is an `[npc]` line.

use std::collections::{HashMap, HashSet};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use vicelink_game::budget::FrameBudget;
use vicelink_game::entity::GameThread;
use vicelink_game::rva::RvaTable;
use vicelink_mp_proto::{
    CompactEntityState, DespawnReason, EntityAdmitRequest, EntityDespawn, EntityKind, EntityStateEntry,
    EntityStateMsg, EventPayload, NpcState, PedLooksState, PlayerState, caps, nflag, player::pflag,
};

use crate::logger::LogHandle;
use crate::net::InboundMsg;
use crate::sync::world::with_world;
use crate::sync::{SessionStartInfo, SyncModule, TickCtx};

/// An owner shares people this close to it…
// Kept moderate (0.9.0): many copies of many models used up the game's model-load slots on a
// follower and the game stopped itself (fatal 0x21 in request_model_by_id).
pub const SHARE_RADIUS_M: f32 = 120.0;
/// …and keeps sharing them until they are this far.
pub const KEEP_RADIUS_M: f32 = 140.0;
/// People one owner shares at most.
pub const MAX_SHARED: usize = 24;
/// A follower removes its own people on foot and street cars within this radius.
pub const FOLLOWER_CLEAR_RADIUS_M: f32 = 150.0;
const SCAN_INTERVAL: Duration = Duration::from_millis(500);
/// 5 Hz: copies are smoothed, and player movement keeps the bandwidth (tunnels are TCP).
const STATE_INTERVAL: Duration = Duration::from_millis(200);
const ADMIT_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_PENDING: usize = 8;
/// A copy whose owner sent nothing for this long is removed.
pub const COPY_STALE: Duration = Duration::from_secs(3);
const MAX_SPAWNS_PER_TICK: usize = 1;
/// At least this long between two copy spawns: model loads stay spread out.
const SPAWN_GAP: Duration = Duration::from_millis(300);
/// Copies use at most this many different models at once; others wait for one to free up.
pub const MAX_COPY_MODELS: usize = 6;
const SPAWN_RETRY: Duration = Duration::from_secs(5);
const MAX_SPAWN_FAILS: u32 = 3;
/// A copy waits this long for its clothes before it is spawned in the model's default ones.
const LOOKS_WAIT: Duration = Duration::from_secs(1);
const SUMMARY_INTERVAL: Duration = Duration::from_secs(30);

/// Game access for one tick (`gt: None` in headless tests).
pub struct GameCtx<'a> {
    pub gt: Option<&'a GameThread>,
    pub base: u64,
    pub rvas: &'a RvaTable,
}

/// One person the owner's game has, read in full.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SeenPed {
    pub entity: u64,
    /// Pool slot flags when seen (carry the slot generation: a reused address is another ped).
    pub slot_flags: u32,
    pub model: u64,
    /// The full state sent to followers (position inside).
    pub state: PlayerState,
    /// [`nflag`] bits.
    pub extra: u8,
    /// Distance to the local player.
    pub dist: f32,
}

/// Why a copy could not be spawned this time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SpawnFail {
    /// The model is still streaming in: try again next tick.
    Loading,
    Failed(String),
}

/// Everything [`NpcModule`] needs from the game; the live one is [`LiveNpcBackend`].
pub trait NpcBackend: Send {
    /// `true` only for test backends (they run without `&GameThread`).
    fn allows_headless(&self) -> bool {
        false
    }
    /// Once per tick before anything else (pool refresh, model streaming).
    fn begin_tick(&mut self, _g: &GameCtx<'_>) {}
    /// People within `radius_m` of the local player, nearest first: on foot or in a car we
    /// share, never the local ped, a player or anything in `exclude`.
    fn scan(&mut self, g: &GameCtx<'_>, radius_m: f32, exclude: &[u64]) -> Vec<SeenPed>;
    /// Fresh read of one shared ped; `None` when it is gone (or its slot holds another ped).
    fn read(&mut self, g: &GameCtx<'_>, entity: u64, slot_flags: u32) -> Option<SeenPed>;
    /// Clothes of a shared ped (owner side).
    fn read_looks(&mut self, _g: &GameCtx<'_>, _entity: u64) -> Option<PedLooksState> {
        None
    }
    /// Owner: applies a follower's hit to the real ped (`attacker`: the follower's player id).
    fn apply_hit(&mut self, _g: &GameCtx<'_>, _entity: u64, _damage: u16, _weapon: u32, _attacker: u16) -> String {
        String::new()
    }
    fn spawn(&mut self, g: &GameCtx<'_>, model: u64, state: &PlayerState, outfit: u32) -> Result<u64, SpawnFail>;
    /// Moves a copy toward `state` (kills it once when `state` is dead). `false`: copy gone.
    fn drive(&mut self, g: &GameCtx<'_>, entity: u64, state: &NpcState, dt: f32) -> bool;
    /// Follower: damage the local player did to a copy since the last call `(damage, weapon)`;
    /// the copy's health is put back (the owner's game decides).
    fn take_hit(&mut self, _g: &GameCtx<'_>, _entity: u64, _dead: bool) -> Option<(u16, u32)> {
        None
    }
    /// Removes a copy; returns the outcome for the log.
    fn despawn(&mut self, g: &GameCtx<'_>, entity: u64) -> String;
    /// Follower hold: `on` every tick while following (returns people removed this tick),
    /// `off` once when it ends.
    fn hold_own_peds(&mut self, g: &GameCtx<'_>, on: bool, exclude: &[u64], budget: &mut FrameBudget) -> u32;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Role {
    Off,
    Owner { followers: u8 },
    Follower { owner: u16 },
}

#[derive(Clone, Copy, Debug)]
struct Shared {
    slot_flags: u32,
    model: u64,
    token: u32,
    net_id: Option<u32>,
    asked_at: Instant,
    pos: [f32; 3],
    looks_sent: bool,
}

#[derive(Clone, Debug)]
struct NpcCopy {
    owner: u16,
    model: u64,
    target: Option<NpcState>,
    /// Stamped with the tick clock: first tick that saw it, and last tick after a state arrived.
    created: Option<Instant>,
    last_rx: Option<Instant>,
    /// A state arrived since the last tick.
    fresh: bool,
    entity: Option<u64>,
    fails: u32,
    next_try: Option<Instant>,
    /// MetaPed outfit from `NpcLooks` (`Some(0)`: none).
    outfit: Option<u32>,
    /// One of the owner's story-mission people while we are on our own mission: never shown.
    skip: bool,
}

#[derive(Default)]
struct Summary {
    shared: u32,
    unshared: u32,
    spawned: u32,
    removed: u32,
    own_removed: u32,
    failed: u32,
    hits_sent: u32,
    hits_applied: u32,
}

/// The `npcs` sync module.
pub struct NpcModule {
    backend: Box<dyn NpcBackend>,
    logger: Option<LogHandle>,
    local_id: u16,
    granted: bool,
    role: Role,
    applied: Role,
    /// Owner side: shared people by entity, and their admit tokens.
    shared: HashMap<u64, Shared>,
    next_token: u32,
    /// Tokens of people dropped before their admit came back: despawn on arrival.
    dropped_tokens: HashSet<u32>,
    /// Despawns decided in `on_message`, sent on the next tick.
    pending_unshare: Vec<(u32, DespawnReason)>,
    /// Owner side: followers' hits to apply `(net id, damage, weapon, attacker)`.
    pending_hits: Vec<(u32, u16, u32, u16)>,
    /// Follower side: copies by net id, and copy entities to remove next tick.
    copies: HashMap<u32, NpcCopy>,
    pending_removals: Vec<(u64, String)>,
    holding: bool,
    next_scan: Option<Instant>,
    next_state: Option<Instant>,
    next_summary: Option<Instant>,
    summary: Summary,
    empty_world_noted: bool,
    game_thread: Option<ThreadId>,
    cached: Option<(u64, RvaTable)>,
    exclude: Vec<u64>,
    last_spawn: Option<Instant>,
    /// 0.21.0: copies wait while the game's Pool memory is nearly full (logged on change).
    pool_wait: bool,
    pool_wait_since: Option<Instant>,
}

impl NpcModule {
    pub fn new(logger: Option<LogHandle>) -> Self {
        Self::with_backend(Box::new(LiveNpcBackend::default()), logger)
    }

    pub fn with_backend(backend: Box<dyn NpcBackend>, logger: Option<LogHandle>) -> Self {
        Self {
            backend,
            logger,
            local_id: 0,
            granted: false,
            role: Role::Off,
            applied: Role::Off,
            shared: HashMap::new(),
            next_token: 1,
            dropped_tokens: HashSet::new(),
            pending_unshare: Vec::new(),
            pending_hits: Vec::new(),
            copies: HashMap::new(),
            pending_removals: Vec::new(),
            holding: false,
            next_scan: None,
            next_state: None,
            next_summary: None,
            summary: Summary::default(),
            empty_world_noted: false,
            last_spawn: None,
            pool_wait: false,
            pool_wait_since: None,
            game_thread: None,
            cached: None,
            exclude: Vec::new(),
        }
    }

    fn log(&self, msg: impl Into<String>) {
        if let Some(l) = &self.logger {
            l.info(format!("[npc] {}", msg.into()));
        }
    }

    fn warn(&self, msg: impl Into<String>) {
        if let Some(l) = &self.logger {
            l.warn(format!("[npc] {}", msg.into()));
        }
    }

    /// Copy entities currently live (for tests and `SyncWorld`).
    pub fn copy_entities(&self) -> Vec<u64> {
        let mut v: Vec<u64> = self.copies.values().filter_map(|c| c.entity).collect();
        v.sort_unstable();
        v
    }

    /// Net ids this owner shares (bound only).
    pub fn shared_net_ids(&self) -> Vec<u32> {
        let mut v: Vec<u32> = self.shared.values().filter_map(|s| s.net_id).collect();
        v.sort_unstable();
        v
    }

    fn publish_copies(&self) {
        let set: HashSet<u64> = self.copies.values().filter_map(|c| c.entity).collect();
        with_world(|w| w.npc_copies = set);
    }

    fn publish_role(&self) {
        let r = match self.role {
            Role::Owner { followers } if followers > 0 => Some(true),
            Role::Follower { .. } => Some(false),
            _ => None,
        };
        with_world(|w| w.zone_sharing = r);
    }

    fn collect_exclusions(&mut self) {
        self.exclude.clear();
        let ex = &mut self.exclude;
        with_world(|w| {
            ex.extend(w.player_copies.values().map(|c| c.entity).filter(|&e| e != 0));
            ex.extend(w.local_character_peds.iter().copied());
            ex.extend(w.npc_copies.iter().copied());
        });
    }

    fn on_zone(&mut self, owner_id: u16, followers: u8) {
        let role = if owner_id == self.local_id {
            Role::Owner { followers }
        } else {
            Role::Follower { owner: owner_id }
        };
        if role == self.role {
            return;
        }
        match role {
            Role::Owner { followers } => self.log(format!("zone: you own your zone ({followers} following)")),
            Role::Follower { owner } => self.log(format!("zone: you follow player #{owner}: their people and cars are shown here")),
            Role::Off => {}
        }
        self.role = role;
        self.publish_role();
    }

    fn unshare(&mut self, ctx: &TickCtx<'_>, entity: u64, reason: DespawnReason, why: &str) {
        let Some(s) = self.shared.remove(&entity) else { return };
        match s.net_id {
            Some(net_id) => {
                let _ = ctx.outbound.send_entity_despawn(EntityDespawn { net_id, reason, generation: 0 });
                self.summary.unshared += 1;
                self.log(format!("unshare #{net_id} ({why})"));
            }
            None => {
                self.dropped_tokens.insert(s.token);
            }
        }
    }

    fn unshare_all(&mut self, ctx: &TickCtx<'_>, why: &str) {
        let ents: Vec<u64> = self.shared.keys().copied().collect();
        if !ents.is_empty() {
            self.log(format!("owner: stopped sharing {} people ({why})", ents.len()));
        }
        for e in ents {
            self.unshare(ctx, e, DespawnReason::OutOfRange, why);
        }
    }

    fn remove_copy(&mut self, g: &GameCtx<'_>, net_id: u32, why: &str) {
        let Some(c) = self.copies.remove(&net_id) else { return };
        if let Some(e) = c.entity {
            let outcome = self.backend.despawn(g, e);
            self.summary.removed += 1;
            self.log(format!("copy #{net_id} removed ({why}): {outcome}"));
        }
    }

    fn remove_all_copies(&mut self, g: &GameCtx<'_>, why: &str) {
        let ids: Vec<u32> = self.copies.keys().copied().collect();
        for id in ids {
            self.remove_copy(g, id, why);
        }
        for (e, why) in std::mem::take(&mut self.pending_removals) {
            let outcome = self.backend.despawn(g, e);
            self.log(format!("copy removed ({why}): {outcome}"));
        }
        self.publish_copies();
    }

    /// Applies a role change: the old role's things go before the new role starts.
    fn apply_role(&mut self, ctx: &TickCtx<'_>, g: &GameCtx<'_>, budget: &mut FrameBudget) {
        if self.role == self.applied {
            return;
        }
        let sharing = |r: Role| matches!(r, Role::Owner { followers } if followers > 0);
        if sharing(self.applied) && !sharing(self.role) {
            let why = if matches!(self.role, Role::Owner { .. }) { "nobody follows your zone" } else { "you joined another zone" };
            self.unshare_all(ctx, why);
            self.pending_hits.clear();
        }
        if let Role::Follower { owner } = self.applied
            && self.role != (Role::Follower { owner })
        {
            self.remove_all_copies(g, "left the zone");
            self.copies.clear();
            if self.holding {
                self.backend.hold_own_peds(g, false, &[], budget);
                self.holding = false;
                self.log("follower: your own people and cars are given back");
            }
        }
        self.applied = self.role;
    }

    fn tick_owner(&mut self, ctx: &TickCtx<'_>, g: &GameCtx<'_>) {
        let now = ctx.now;
        let pending = self.shared.values().filter(|s| s.net_id.is_none()).count();
        // Admits that never came back.
        let timed_out: Vec<u64> = self
            .shared
            .iter()
            .filter(|(_, s)| s.net_id.is_none() && now.saturating_duration_since(s.asked_at) >= ADMIT_TIMEOUT)
            .map(|(&e, _)| e)
            .collect();
        for e in timed_out {
            if let Some(s) = self.shared.remove(&e) {
                self.dropped_tokens.insert(s.token);
                self.warn(format!("admit for {e:#x} (model {:#x}) timed out after 5 s: asked again later", s.model));
            }
        }
        // Followers' hits on our people.
        for (net_id, damage, weapon, attacker) in std::mem::take(&mut self.pending_hits) {
            let Some((&e, _)) = self.shared.iter().find(|(_, s)| s.net_id == Some(net_id)) else { continue };
            let outcome = self.backend.apply_hit(g, e, damage, weapon, attacker);
            self.summary.hits_applied += 1;
            self.log(format!("player #{attacker} hit #{net_id} for {damage}: {outcome}"));
        }
        if self.next_scan.is_none_or(|t| now >= t) {
            self.next_scan = Some(now + SCAN_INTERVAL);
            if crate::config::live_empty_world() && !crate::config::live_light_world() && !self.empty_world_noted {
                self.empty_world_noted = true;
                self.log("owner: Empty World clears all ambient people, nothing to share (turn it off or use Light World)");
            }
            self.collect_exclusions();
            let seen = self.backend.scan(g, KEEP_RADIUS_M, &self.exclude);
            let gone: Vec<u64> = self
                .shared
                .iter()
                .filter(|(e, s)| !seen.iter().any(|p| p.entity == **e && p.slot_flags == s.slot_flags))
                .map(|(&e, _)| e)
                .collect();
            for e in gone {
                self.unshare(ctx, e, DespawnReason::OutOfRange, "gone or out of range");
            }
            let mut pending = pending;
            for p in &seen {
                if self.shared.len() >= MAX_SHARED || pending >= MAX_PENDING {
                    break;
                }
                if p.dist > SHARE_RADIUS_M || p.model == 0 || self.shared.contains_key(&p.entity) || !p.state.is_valid() {
                    continue;
                }
                let token = self.next_token;
                self.next_token = self.next_token.wrapping_add(1).max(1);
                let state = NpcState { state: p.state, extra: p.extra };
                let req = EntityAdmitRequest { local_token: token, model: p.model, state: CompactEntityState::Npc(state) };
                if !ctx.outbound.send_entity_admit_request(req) {
                    self.warn("admit not sent: outbound queue full");
                    break;
                }
                pending += 1;
                self.shared.insert(
                    p.entity,
                    Shared {
                        slot_flags: p.slot_flags,
                        model: p.model,
                        token,
                        net_id: None,
                        asked_at: now,
                        pos: p.state.pos,
                        looks_sent: false,
                    },
                );
            }
        }
        if self.next_state.is_none_or(|t| now >= t) {
            self.next_state = Some(now + STATE_INTERVAL);
            let mut entries = Vec::new();
            let mut gone = Vec::new();
            let bound: Vec<(u64, Shared)> = self.shared.iter().filter(|(_, s)| s.net_id.is_some()).map(|(&e, &s)| (e, s)).collect();
            for (e, s) in bound {
                let Some(p) = self.backend.read(g, e, s.slot_flags) else {
                    gone.push(e);
                    continue;
                };
                let Some(net_id) = s.net_id else { continue };
                if !s.looks_sent
                    && let Some(looks) = self.backend.read_looks(g, e)
                {
                    let _ = ctx.outbound.send_reliable_event(EventPayload::NpcLooks { net_id, looks });
                }
                if let Some(sh) = self.shared.get_mut(&e) {
                    sh.pos = p.state.pos;
                    sh.looks_sent = true;
                }
                if p.state.is_valid() {
                    entries.push(EntityStateEntry { net_id, state: CompactEntityState::Npc(NpcState { state: p.state, extra: p.extra }) });
                }
            }
            for e in gone {
                self.unshare(ctx, e, DespawnReason::Destroyed, "removed by the game");
            }
            for msg in EntityStateMsg::split(&entries) {
                ctx.outbound.send_entity_state(msg);
            }
        }
    }

    fn tick_follower(&mut self, ctx: &TickCtx<'_>, g: &GameCtx<'_>, budget: &mut FrameBudget, owner: u16) {
        let now = ctx.now;
        self.collect_exclusions();
        if !self.holding {
            self.holding = true;
            self.log(format!(
                "follower: hiding your own people and street cars within {FOLLOWER_CLEAR_RADIUS_M:.0} m (player #{owner}'s are shown)"
            ));
        }
        let ex = std::mem::take(&mut self.exclude);
        self.summary.own_removed += self.backend.hold_own_peds(g, true, &ex, budget);
        self.exclude = ex;

        for (e, why) in std::mem::take(&mut self.pending_removals) {
            let outcome = self.backend.despawn(g, e);
            self.summary.removed += 1;
            self.log(format!("copy removed ({why}): {outcome}"));
        }
        // On our own story mission, the owner's mission people are already in our game.
        let own_mission = crate::coop::sharing_mission();
        // 0.20.0: a paused owner (pause menu) sends no people states; keep its people like its
        // cars (vehicles.rs) instead of removing them after 3 s and remaking them on resume.
        let owner_paused = crate::coop::player_paused(owner);
        let mut skipped_now = Vec::new();
        for (&id, c) in &mut self.copies {
            c.created.get_or_insert(now);
            if std::mem::take(&mut c.fresh) || (owner_paused && c.last_rx.is_some()) {
                c.last_rx = Some(now);
            }
            let skip = own_mission && c.target.is_some_and(|t| t.extra & nflag::MISSION != 0);
            if skip != c.skip {
                c.skip = skip;
                if skip {
                    skipped_now.push(id);
                }
            }
        }
        for id in skipped_now {
            if let Some(e) = self.copies.get_mut(&id).and_then(|c| c.entity.take()) {
                let outcome = self.backend.despawn(g, e);
                self.summary.removed += 1;
                self.log(format!("copy #{id} removed (a person of your own story mission): {outcome}"));
            }
        }
        let stale: Vec<u32> = self
            .copies
            .iter()
            .filter(|(_, c)| c.last_rx.or(c.created).is_some_and(|t| now.saturating_duration_since(t) >= COPY_STALE))
            .map(|(&id, _)| id)
            .collect();
        for id in stale {
            if self.copies.get(&id).is_some_and(|c| c.entity.is_none() && c.last_rx.is_none()) {
                self.copies.remove(&id);
                continue;
            }
            self.remove_copy(g, id, "no state from the owner for 3 s");
        }
        let mut spawned = 0usize;
        let mut models_in_use: HashSet<u64> = self.copies.values().filter(|c| c.entity.is_some()).map(|c| c.model).collect();
        let mut gap_ok = self.last_spawn.is_none_or(|t| now.saturating_duration_since(t) >= SPAWN_GAP);
        // 0.21.0: no new copies while the game's Pool memory is nearly full (see vicelink_game::heap).
        if gap_ok && self.copies.values().any(|c| c.entity.is_none() && c.target.is_some()) {
            let tight = vicelink_game::heap::pool_tight(g.base);
            if tight != self.pool_wait {
                self.pool_wait = tight;
                let pool = vicelink_game::heap::pool_text(g.base);
                if tight {
                    self.pool_wait_since = Some(now);
                    self.log(format!("new copies wait: the game's Pool memory is nearly full ({pool})"));
                } else {
                    let waited = self.pool_wait_since.take().map_or(0.0, |t| now.saturating_duration_since(t).as_secs_f32());
                    self.log(format!("copies resume after {waited:.1} s: the game's Pool memory has room again ({pool})"));
                }
            }
            gap_ok = !tight;
        }
        let ids: Vec<u32> = self.copies.keys().copied().collect();
        for id in ids {
            let Some(c) = self.copies.get(&id).cloned() else { continue };
            let Some(target) = c.target else { continue };
            if c.skip {
                continue;
            }
            match c.entity {
                Some(e) => {
                    if !self.backend.drive(g, e, &target, ctx.dt_secs) {
                        // 0.20.0: a copy the game keeps removing counts toward the same give-up
                        // as failed spawns (before: remade every SPAWN_GAP forever).
                        let fails = c.fails + 1;
                        if let Some(c) = self.copies.get_mut(&id) {
                            c.entity = None;
                            c.fails = fails;
                        }
                        let tail = if fails >= MAX_SPAWN_FAILS { "gave up on it after 3 losses" } else { "spawned again" };
                        self.warn(format!("copy #{id} ({e:#x}) is gone from the game: {tail}"));
                        continue;
                    }
                    let dead = target.state.has_flag(pflag::DEAD);
                    if let Some((damage, weapon_hash)) = self.backend.take_hit(g, e, dead) {
                        let sent = ctx.outbound.send_reliable_event(EventPayload::EntityHit { vehicle: false, net_id: id, damage, weapon_hash });
                        self.summary.hits_sent += 1;
                        self.log(format!("you hit #{id} for {damage} (sent to player #{}: {sent})", c.owner));
                    }
                }
                None => {
                    if !gap_ok || spawned >= MAX_SPAWNS_PER_TICK || c.fails >= MAX_SPAWN_FAILS || c.next_try.is_some_and(|t| now < t) {
                        continue;
                    }
                    if !models_in_use.contains(&c.model) && models_in_use.len() >= MAX_COPY_MODELS {
                        continue;
                    }
                    if c.outfit.is_none() && c.created.is_some_and(|t| now.saturating_duration_since(t) < LOOKS_WAIT) {
                        continue;
                    }
                    match self.backend.spawn(g, c.model, &target.state, c.outfit.unwrap_or(0)) {
                        Ok(e) => {
                            spawned += 1;
                            self.last_spawn = Some(now);
                            models_in_use.insert(c.model);
                            self.summary.spawned += 1;
                            if let Some(c) = self.copies.get_mut(&id) {
                                c.entity = Some(e);
                            }
                            let p = target.state.pos;
                            self.log(format!(
                                "copy #{id} spawned {e:#x} model={:#x} outfit={:#x} at ({:.1}, {:.1}, {:.1}) for player #{}{}",
                                c.model,
                                c.outfit.unwrap_or(0),
                                p[0],
                                p[1],
                                p[2],
                                c.owner,
                                if target.extra & nflag::MISSION != 0 { " (story mission)" } else { "" }
                            ));
                        }
                        Err(SpawnFail::Loading) => {
                            // A load was asked for (or is waiting): counts toward the spacing.
                            spawned += 1;
                            self.last_spawn = Some(now);
                        }
                        Err(SpawnFail::Failed(why)) => {
                            self.summary.failed += 1;
                            let fails = c.fails + 1;
                            if let Some(c) = self.copies.get_mut(&id) {
                                c.fails = fails;
                                c.next_try = Some(now + SPAWN_RETRY);
                            }
                            let tail = if fails >= MAX_SPAWN_FAILS { ": giving up on this one" } else { ": trying again in 5 s" };
                            self.warn(format!("copy #{id} spawn failed (model {:#x}): {why}{tail}", c.model));
                        }
                    }
                }
            }
        }
        self.publish_copies();
    }

    fn summary_line(&mut self, now: Instant) {
        if self.next_summary.is_none_or(|t| now >= t) {
            self.next_summary = Some(now + SUMMARY_INTERVAL);
            let s = std::mem::take(&mut self.summary);
            let shown = self.copies.values().filter(|c| c.entity.is_some()).count();
            if !matches!(self.role, Role::Off) {
                self.log(format!(
                    "30 s: role {:?}, sharing {} (+{} -{}), copies {} (+{} -{}, {} failed), own people removed {}, hits sent {} applied {}",
                    self.role,
                    self.shared.len(),
                    s.shared,
                    s.unshared,
                    shown,
                    s.spawned,
                    s.removed,
                    s.failed,
                    s.own_removed,
                    s.hits_sent,
                    s.hits_applied
                ));
            }
        }
    }
}

impl SyncModule for NpcModule {
    fn name(&self) -> &'static str {
        "npcs"
    }

    fn attach_logger(&mut self, logger: LogHandle) {
        self.logger = Some(logger);
    }

    fn on_session_start(&mut self, info: &SessionStartInfo) {
        self.local_id = info.local_player_id;
        let both = caps::NPC_SYNC | caps::NPC_FULL;
        self.granted = info.negotiated_caps & both == both;
        self.role = Role::Off;
        self.applied = Role::Off;
        self.empty_world_noted = false;
        self.next_summary = None;
        self.publish_role();
        if self.granted {
            self.log(format!("on: shared people and cars for this session (you are player #{}), waiting for your zone", self.local_id));
        } else {
            self.log("off: the server did not turn on shared people (or is older than 0.18.0): you keep your own people");
        }
    }

    fn on_session_end(&mut self, reason: &str) {
        let on_game_thread = self.game_thread == Some(std::thread::current().id());
        if on_game_thread
            && let Some((base, rvas)) = self.cached.take()
        {
            // SAFETY: `game_thread` was recorded in `on_tick` with `game: Some(&GameThread)`.
            let gt = unsafe { GameThread::assert_current_thread() };
            let g = GameCtx { gt: Some(&gt), base, rvas: &rvas };
            self.remove_all_copies(&g, "session ended");
            if self.holding {
                let mut budget = FrameBudget::start_frame();
                self.backend.hold_own_peds(&g, false, &[], &mut budget);
                self.log("follower: your own people and cars are given back");
            }
        } else if !self.copies.is_empty() {
            self.warn(format!("session ended off the game thread: {} copies left to the game", self.copies.len()));
        }
        if self.granted {
            self.log(format!("session ended ({reason}): {} shared, {} copies dropped", self.shared.len(), self.copies.len()));
        }
        self.copies.clear();
        self.pending_removals.clear();
        self.shared.clear();
        self.dropped_tokens.clear();
        self.pending_unshare.clear();
        self.pending_hits.clear();
        self.holding = false;
        self.granted = false;
        self.role = Role::Off;
        self.applied = Role::Off;
        self.next_scan = None;
        self.next_state = None;
        with_world(|w| {
            w.npc_copies.clear();
            w.zone_sharing = None;
        });
    }

    fn on_message(&mut self, msg: &InboundMsg) {
        if !self.granted {
            return;
        }
        match msg {
            InboundMsg::ReliableEvent(ev) => match &ev.payload {
                EventPayload::ZoneState { owner_id, followers } if ev.sender_id == 0 => self.on_zone(*owner_id, *followers),
                EventPayload::NpcLooks { net_id, looks } => {
                    if let Some(c) = self.copies.get_mut(net_id)
                        && c.owner == ev.sender_id
                    {
                        c.outfit = Some(looks.outfit_hash);
                    }
                }
                EventPayload::EntityHit { vehicle: false, net_id, damage, weapon_hash } => {
                    if matches!(self.role, Role::Owner { .. }) && ev.sender_id != 0 && ev.sender_id != self.local_id {
                        self.pending_hits.push((*net_id, *damage, *weapon_hash, ev.sender_id));
                    }
                }
                _ => {}
            },
            InboundMsg::EntityAdmitted(adm) if matches!(adm.kind, EntityKind::Npc | EntityKind::Ped) => {
                if adm.local_token != 0 && adm.owner_id == self.local_id {
                    if let Some(s) = self.shared.values_mut().find(|s| s.token == adm.local_token && s.net_id.is_none()) {
                        s.net_id = Some(adm.net_id);
                        self.summary.shared += 1;
                        let (model, pos) = (s.model, s.pos);
                        self.log(format!("share #{} model={model:#x} at ({:.1}, {:.1}, {:.1})", adm.net_id, pos[0], pos[1], pos[2]));
                    } else if self.dropped_tokens.remove(&adm.local_token) {
                        self.pending_unshare.push((adm.net_id, DespawnReason::OutOfRange));
                    }
                    return;
                }
                if let Role::Follower { owner } = self.role
                    && adm.owner_id == owner
                    && !self.copies.contains_key(&adm.net_id)
                {
                    self.copies.insert(
                        adm.net_id,
                        NpcCopy {
                            owner,
                            model: adm.model,
                            target: None,
                            created: None,
                            last_rx: None,
                            fresh: false,
                            entity: None,
                            fails: 0,
                            next_try: None,
                            outfit: None,
                            skip: false,
                        },
                    );
                }
            }
            InboundMsg::EntityState { msg, .. } => {
                for e in &msg.entries {
                    if let CompactEntityState::Npc(n) = e.state
                        && let Some(c) = self.copies.get_mut(&e.net_id)
                    {
                        c.target = Some(n);
                        c.fresh = true;
                    }
                }
            }
            InboundMsg::EntityDespawn(d) => {
                if let Some(c) = self.copies.remove(&d.net_id) {
                    if let Some(e) = c.entity {
                        self.pending_removals.push((e, format!("#{} {:?} by the owner", d.net_id, d.reason)));
                    }
                } else if let Some((&e, _)) = self.shared.iter().find(|(_, s)| s.net_id == Some(d.net_id)) {
                    self.shared.remove(&e);
                    self.log(format!("unshare #{} (server removed it: {:?})", d.net_id, d.reason));
                }
            }
            InboundMsg::EntityOwnerChange(ch) => {
                if let Some(c) = self.copies.get(&ch.net_id)
                    && c.owner != ch.new_owner_id
                    && let Some(c) = self.copies.remove(&ch.net_id)
                    && let Some(e) = c.entity
                {
                    self.pending_removals.push((e, format!("#{} changed owner", ch.net_id)));
                }
                if ch.new_owner_id != self.local_id
                    && let Some((&e, _)) = self.shared.iter().find(|(_, s)| s.net_id == Some(ch.net_id))
                {
                    self.shared.remove(&e);
                }
            }
            _ => {}
        }
    }

    fn on_tick(&mut self, ctx: &mut TickCtx<'_>) {
        if !self.granted {
            return;
        }
        let headless = self.backend.allows_headless();
        if !headless && (ctx.game.is_none() || ctx.title_base == 0) {
            return;
        }
        if ctx.game.is_some() {
            self.game_thread = Some(std::thread::current().id());
            if self.cached.as_ref().is_none_or(|(b, _)| *b != ctx.title_base) {
                self.cached = Some((ctx.title_base, ctx.rvas.clone()));
            }
        }
        let g = GameCtx { gt: ctx.game, base: ctx.title_base, rvas: ctx.rvas };
        self.backend.begin_tick(&g);
        for (net_id, reason) in std::mem::take(&mut self.pending_unshare) {
            let _ = ctx.outbound.send_entity_despawn(EntityDespawn { net_id, reason, generation: 0 });
        }
        let mut budget = std::mem::replace(ctx.budget, FrameBudget::start_frame());
        self.apply_role(ctx, &g, &mut budget);
        match self.role {
            Role::Owner { followers } if followers > 0 => self.tick_owner(ctx, &g),
            Role::Follower { owner } => self.tick_follower(ctx, &g, &mut budget, owner),
            _ => {}
        }
        *ctx.budget = budget;
        self.summary_line(ctx.now);
    }
}

// ---------------------------------------------------------------------------
// Live game backend
// ---------------------------------------------------------------------------

use vicelink_game::entity::{ScriptHandle, get_script_handle};
use vicelink_game::natives::{self, Arg};
use vicelink_game::ped::{
    CopyHandle, CopySpawnOptions, DiscreteApplyOptions, InvincibilityMode, ModelRequestBook, PedContext,
    PedOrderBudget, PedOrderTier, RemotePedTarget, SpawnError, apply_copy_movement, apply_discrete_state,
    arm_ped_with_weapon, despawn_player_copy, read_ped_clip_ammo, read_ped_looks, read_ped_model_hash64,
    read_ped_state, reap_model_requests, set_ped_health, spawn_player_copy,
};
use vicelink_game::pools::WorldPools;
use vicelink_game::population::{
    AmbientCandidate, AmbientClearer, ClearConfig, POPTYPE_MISSION, is_ped_a_player, local_player_ped_pos,
    ped_in_any_vehicle, set_ped_density, set_vehicle_density,
};

/// `PED::APPLY_DAMAGE_TO_PED` (`0x04BD88B0`), read in the exe: `(ped, int damage, int bone (-1 =
/// none), damager entity, bool, int)`; the worker turns the damage into a float and skips the bone
/// lookup for -1.
const RVA_APPLY_DAMAGE_TO_PED: u64 = 0x04BD_88B0;
/// `PED::IS_PED_IN_COMBAT(ped, target)` (`0x03CD46A0`, target "no entity" = anyone).
const RVA_IS_PED_IN_COMBAT: u64 = 0x03CD_46A0;
/// Aim lines go to the nearest player within this distance in front of the person.
const AIM_PLAYER_RANGE_M: f32 = 80.0;

/// Owner-side memory of one shared person (shot counting from its clip).
#[derive(Clone, Copy, Default)]
struct OwnerTrack {
    ammo: Option<i32>,
    shots: u8,
    pop: u8,
}

/// Follower-side memory of one copy.
#[derive(Clone, Copy, Default)]
struct CopyTrack {
    prev: Option<RemotePedTarget>,
    last_wire_shots: Option<u8>,
    shot_count: u16,
    weapon: u32,
    killed: bool,
    max_health: f32,
}

/// [`NpcBackend`] over the game crate: the ped pool, `spawn_player_copy` & co.
pub struct LiveNpcBackend {
    pools: WorldPools,
    models: ModelRequestBook,
    order: PedOrderBudget,
    frame: u64,
    copies: HashMap<u64, CopyHandle>,
    tracks: HashMap<u64, CopyTrack>,
    owned: HashMap<u64, OwnerTrack>,
    clearer: AmbientClearer,
    started: Instant,
    cands: Vec<AmbientCandidate>,
}

impl Default for LiveNpcBackend {
    fn default() -> Self {
        // The owner's people and cars replace the local ones, so local ones go even in view.
        let clearer = AmbientClearer::new(ClearConfig { keep_in_view: false, ..ClearConfig::default() });
        Self {
            pools: WorldPools::new(),
            // Two loads in flight at most: the game's own streaming shares these slots.
            models: ModelRequestBook::new(2, 10_000.0),
            order: PedOrderBudget::default(),
            frame: 0,
            copies: HashMap::new(),
            tracks: HashMap::new(),
            owned: HashMap::new(),
            clearer,
            started: Instant::now(),
            cands: Vec::with_capacity(64),
        }
    }
}

fn dist3(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

impl LiveNpcBackend {
    fn now_ms(&self) -> f64 {
        self.started.elapsed().as_secs_f64() * 1000.0
    }

    fn ctx<'a>(pools: &'a WorldPools, g: &'a GameCtx<'_>) -> PedContext<'a> {
        PedContext::new(g.base, g.rvas, pools.peds.as_ref().map(|p| &p.slab), pools.vehicles.as_ref().map(|v| &v.slab))
    }

    fn handle(gt: &GameThread, g: &GameCtx<'_>, e: u64) -> Option<ScriptHandle> {
        get_script_handle(gt, g.base, g.rvas, e)
    }

    /// Full read of one person: on foot (`seat: None`) or seated in a shared car.
    fn read_full(
        &mut self,
        g: &GameCtx<'_>,
        gt: &GameThread,
        entity: u64,
        slot_flags: u32,
        center: [f32; 3],
        seat: Option<(u64, u32, u8)>,
    ) -> Option<SeenPed> {
        let _s = vicelink_diag::quiet_n("npc.read", entity);
        let ctx = Self::ctx(&self.pools, g);
        let local = read_ped_state(gt, &ctx, entity, seat.map_or(0, |s| s.0))?;
        let model = read_ped_model_hash64(&ctx, entity);
        let mut wire = local.to_wire_state(seat.map_or(0, |s| s.1));
        if let Some((_, _, s)) = seat {
            wire.seat = s;
        }
        let ammo = read_ped_clip_ammo(gt, &ctx, local.entity_id);
        let h = Self::handle(gt, g, entity);
        let combat = h.is_some_and(|h| {
            natives::call(gt, g.base, g.rvas.get("native.is_ped_in_combat").unwrap_or(RVA_IS_PED_IN_COMBAT), &[Arg::Handle(h), Arg::NoEntity])
                .is_some_and(natives::ret_bool)
        });
        let t = self.owned.entry(entity).or_default();
        // Shots: what left the clip since the last read (a reload refills it).
        if let (Some(before), Some(now)) = (t.ammo, ammo)
            && now < before
        {
            t.shots = t.shots.wrapping_add((before - now).min(8) as u8);
        } else if ammo.is_none() && wire.flags & pflag::SHOOTING != 0 {
            t.shots = t.shots.wrapping_add(1);
        }
        t.ammo = ammo;
        wire.shots = t.shots;
        let pop = t.pop;
        let mut state = crate::sync::players::track::wire_to_proto(&wire);
        if state.flags & (pflag::AIMING | pflag::SHOOTING) != 0 {
            state.aim_target = aim_point(state.pos, state.heading_deg, center);
        }
        let mut extra = 0u8;
        if pop == POPTYPE_MISSION {
            extra |= nflag::MISSION;
        }
        if combat {
            extra |= nflag::COMBAT;
        }
        Some(SeenPed { entity, slot_flags, model, state, extra, dist: dist3(state.pos, center) })
    }
}

/// Where a person aims: the nearest player in front of it within [`AIM_PLAYER_RANGE_M`] (chest
/// height), else nothing (the copy aims straight ahead).
fn aim_point(pos: [f32; 3], heading_deg: f32, local: [f32; 3]) -> Option<[f32; 3]> {
    let (sn, cs) = heading_deg.to_radians().sin_cos();
    let fwd = [-sn, cs];
    let mut players: Vec<[f32; 3]> = with_world(|w| w.player_positions.values().filter(|p| !p.dead).map(|p| p.pos).collect());
    players.push(local);
    players
        .into_iter()
        .filter(|p| {
            let d = [p[0] - pos[0], p[1] - pos[1]];
            let len = d[0].hypot(d[1]);
            len > 0.5 && len < AIM_PLAYER_RANGE_M && (d[0] * fwd[0] + d[1] * fwd[1]) / len > 0.34
        })
        .min_by(|a, b| dist3(*a, pos).total_cmp(&dist3(*b, pos)))
        .map(|p| [p[0], p[1], p[2] + 0.4])
}

impl NpcBackend for LiveNpcBackend {
    fn begin_tick(&mut self, g: &GameCtx<'_>) {
        let Some(gt) = g.gt else { return };
        self.pools.refresh_frame(g.base, g.rvas);
        self.frame = self.frame.wrapping_add(1);
        self.order.begin_frame(self.frame);
        let ctx = Self::ctx(&self.pools, g);
        let now_ms = self.now_ms();
        let _ = reap_model_requests(gt, &ctx, &mut self.models, now_ms);
    }

    fn scan(&mut self, g: &GameCtx<'_>, radius_m: f32, exclude: &[u64]) -> Vec<SeenPed> {
        let _s = vicelink_diag::quiet("npc.owner_scan");
        let Some(gt) = g.gt else { return Vec::new() };
        let Some(slab) = self.pools.peds.as_ref().map(|p| p.slab) else { return Vec::new() };
        let Some((local, center)) = local_player_ped_pos(g.base, g.rvas, Some(&slab)) else { return Vec::new() };
        let mut cursor = 0usize;
        let mut cands = std::mem::take(&mut self.cands);
        // Co-op: on a story mission its enemies and crew are shared too (read only, never removed).
        let mission = crate::coop::sharing_mission();
        vicelink_game::population::scan_candidates_of(
            &slab,
            &mut cursor,
            slab.max_count,
            128,
            center,
            radius_m,
            g.rvas,
            |_, e| e == local || exclude.contains(&e),
            |pop| vicelink_game::population::is_ambient_pop_type(pop) || (mission && pop == POPTYPE_MISSION),
            &mut cands,
        );
        let seats = with_world(|w| w.shared_vehicle_seats.clone());
        let mut out = Vec::new();
        for c in &cands {
            if is_ped_a_player(gt, g.base, g.rvas, Some(&slab), c.entity) {
                continue;
            }
            let seat = match ped_in_any_vehicle(gt, g.base, g.rvas, c.entity) {
                Some(false) => None,
                // In a car: shared only with the car.
                Some(true) => match seats.get(&c.entity) {
                    Some(&s) => Some(s),
                    None => continue,
                },
                None => continue,
            };
            self.owned.entry(c.entity).or_default().pop = c.pop;
            if let Some(p) = self.read_full(g, gt, c.entity, c.flags, center, seat) {
                out.push(p);
            }
        }
        let seen: HashSet<u64> = out.iter().map(|p| p.entity).collect();
        self.owned.retain(|e, _| seen.contains(e));
        self.cands = cands;
        out.sort_by(|a, b| a.dist.total_cmp(&b.dist));
        out
    }

    fn read(&mut self, g: &GameCtx<'_>, entity: u64, slot_flags: u32) -> Option<SeenPed> {
        let gt = g.gt?;
        let slab = self.pools.peds.as_ref()?.slab;
        let (_, flags) = slab.slot_if_live(entity as usize, None)?;
        if flags != slot_flags {
            return None;
        }
        let center = local_player_ped_pos(g.base, g.rvas, Some(&slab)).map(|(_, p)| p).unwrap_or_default();
        let seat = match ped_in_any_vehicle(gt, g.base, g.rvas, entity) {
            Some(true) => Some(with_world(|w| w.shared_vehicle_seats.get(&entity).copied())?),
            _ => None,
        };
        self.read_full(g, gt, entity, slot_flags, center, seat)
    }

    fn read_looks(&mut self, g: &GameCtx<'_>, entity: u64) -> Option<PedLooksState> {
        let _s = vicelink_diag::step_n("npc.read_looks", entity);
        let gt = g.gt?;
        let ctx = Self::ctx(&self.pools, g);
        let looks = read_ped_looks(gt, &ctx, entity)?;
        Some(crate::sync::players::looks::game_to_proto_looks(1, &looks))
    }

    fn apply_hit(&mut self, g: &GameCtx<'_>, entity: u64, damage: u16, weapon: u32, attacker: u16) -> String {
        let _s = vicelink_diag::step_n("npc.apply_hit", entity);
        let Some(gt) = g.gt else { return "no game thread".into() };
        let Some(h) = Self::handle(gt, g, entity) else { return "no handle".into() };
        // The follower's copy is the one that hurt it, so the game's kill credit and reactions point there.
        let by = with_world(|w| {
            let e = w.player_entity(attacker)?;
            w.player_copy_handles.get(&attacker).filter(|(ent, _)| *ent == e).map(|(_, h)| *h)
        });
        let args = [
            Arg::Handle(h),
            Arg::I32(i32::from(damage)),
            Arg::I32(-1),
            by.map_or(Arg::NoEntity, Arg::Handle),
            Arg::Bool(false),
            Arg::U32(weapon),
        ];
        let r = g.rvas.get("native.apply_damage_to_ped").unwrap_or(RVA_APPLY_DAMAGE_TO_PED);
        if natives::call(gt, g.base, r, &args).is_some() {
            return format!("applied (by your copy: {})", by.is_some());
        }
        // Fallback: the health component directly.
        let ctx = Self::ctx(&self.pools, g);
        match crate::sync::players::read_ped_health(g.base, g.rvas, entity) {
            Some((cur, _)) => {
                let hp = (cur - f32::from(damage)).max(0.0);
                format!("health set to {hp:.0} (native refused): {}", set_ped_health(gt, &ctx, entity, hp))
            }
            None => "health unreadable".into(),
        }
    }

    fn spawn(&mut self, g: &GameCtx<'_>, model: u64, state: &PlayerState, outfit: u32) -> Result<u64, SpawnFail> {
        let gt = g.gt.ok_or_else(|| SpawnFail::Failed("no game thread".into()))?;
        let ctx = Self::ctx(&self.pools, g);
        // Not proofed: the follower's bullets must reach it (its health is put back each tick).
        let opts = CopySpawnOptions {
            tier: PedOrderTier::Traffic,
            invincibility: InvincibilityMode::None,
            initial_outfit_hash: outfit,
            ..CopySpawnOptions::default()
        };
        let now_ms = self.now_ms();
        match spawn_player_copy(gt, &ctx, &mut self.models, model, state.pos, state.heading_deg, opts, now_ms) {
            Ok(h) => {
                let e = h.entity;
                self.copies.insert(e, h);
                self.tracks.insert(e, CopyTrack::default());
                Ok(e)
            }
            Err(SpawnError::ModelLoading(_) | SpawnError::ModelQueueFull(_)) => Err(SpawnFail::Loading),
            Err(e) => Err(SpawnFail::Failed(format!("{e:?}"))),
        }
    }

    fn drive(&mut self, g: &GameCtx<'_>, entity: u64, state: &NpcState, dt: f32) -> bool {
        let _s = vicelink_diag::quiet_n("npc.drive", entity);
        let Some(gt) = g.gt else { return false };
        let ped_slab = self.pools.peds.as_ref().map(|p| p.slab);
        let veh_slab = self.pools.vehicles.as_ref().map(|v| v.slab);
        let ctx = PedContext::new(g.base, g.rvas, ped_slab.as_ref(), veh_slab.as_ref());
        let now_ms = self.now_ms();
        let Some(h) = self.copies.get_mut(&entity) else { return false };
        if !h.is_live(ped_slab.as_ref()) {
            self.copies.remove(&entity);
            self.tracks.remove(&entity);
            return false;
        }
        let t = self.tracks.entry(entity).or_default();
        let st = &state.state;
        if st.has_flag(pflag::DEAD) {
            if !t.killed {
                t.killed = true;
                let _ = set_ped_health(gt, &ctx, entity, 0.0);
            }
            return true;
        }
        // Died here while the owner's person lives (a car, a fall): spawn it again.
        if crate::sync::players::read_ped_health(g.base, g.rvas, entity).is_some_and(|(cur, _)| cur <= 0.0) {
            let mut h = self.copies.remove(&entity).expect("checked above");
            let _ = despawn_player_copy(gt, &ctx, &mut h);
            self.tracks.remove(&entity);
            return false;
        }
        let mut target = RemotePedTarget::from_wire_state(&crate::sync::players::track::proto_to_wire(st), now_ms);
        // Shots arrive as a wrapping 8-bit count; the replay wants a running 16-bit one.
        if let Some(last) = t.last_wire_shots {
            t.shot_count = t.shot_count.wrapping_add(u16::from(st.shots.wrapping_sub(last)));
        }
        t.last_wire_shots = Some(st.shots);
        target.shot_count = t.shot_count;
        // Seat in the shared car's copy (the vehicle module spawns and drives it).
        let veh = if st.in_vehicle() { with_world(|w| w.vehicle_entity(st.vehicle_net_id)) } else { None };
        if let Some(v) = veh {
            target.vehicle_ptr = v;
            if h.active_vehicle_ptr != v {
                crate::sync::players::seat::stop_copy_tasks(gt, &ctx, entity);
                if crate::sync::players::seat::warp_ped_into_vehicle_seat(gt, &ctx, entity, v, st.seat) {
                    h.active_vehicle_ptr = v;
                    h.active_seat = Some(st.seat);
                }
            }
        } else if h.active_vehicle_ptr != 0 {
            // On foot now, or (0.20.0) its car copy went away: out of the car this tick, never
            // left seated in a car the vehicle module deletes.
            crate::sync::players::seat::detach_ped_from_vehicle(gt, &ctx, entity);
            h.active_vehicle_ptr = 0;
            h.active_seat = None;
            h.walker.reset_handback();
        }
        if st.weapon_hash != t.weapon {
            t.weapon = st.weapon_hash;
            if st.weapon_hash != 0 {
                let _ = arm_ped_with_weapon(gt, &ctx, entity, h.entity_id, st.weapon_hash);
            }
        }
        if veh.is_none() && !st.in_vehicle() {
            let _ = apply_copy_movement(gt, &ctx, h, &target, &mut self.order, dt);
        }
        let prev = t.prev.unwrap_or(RemotePedTarget { state_id: target.state_id, discrete_flags: target.discrete_flags, shot_count: target.shot_count, ..RemotePedTarget::default() });
        let opts = DiscreteApplyOptions { sync_vehicle_seat: false, ..DiscreteApplyOptions::default() };
        let _ = apply_discrete_state(gt, &ctx, h, &prev, &target, opts);
        t.prev = Some(target);
        true
    }

    fn take_hit(&mut self, g: &GameCtx<'_>, entity: u64, dead: bool) -> Option<(u16, u32)> {
        let gt = g.gt?;
        if dead || !self.copies.contains_key(&entity) {
            return None;
        }
        let (cur, max) = crate::sync::players::read_ped_health(g.base, g.rvas, entity)?;
        let t = self.tracks.entry(entity).or_default();
        if t.max_health <= 0.0 {
            t.max_health = max;
        }
        let full = t.max_health.max(1.0);
        if cur >= full - 0.5 {
            return None;
        }
        let me = local_player_ped_pos(g.base, g.rvas, self.pools.peds.as_ref().map(|p| &p.slab)).map(|(p, _)| p)?;
        let by_us = match (Self::handle(gt, g, entity), Self::handle(gt, g, me)) {
            (Some(copy_h), Some(me_h)) => {
                let key = |k: &str, f: u64| g.rvas.get(k).unwrap_or(f);
                let hit = natives::call(
                    gt,
                    g.base,
                    key("native.has_entity_been_damaged_by_entity", natives::rva::HAS_ENTITY_BEEN_DAMAGED_BY_ENTITY),
                    &[Arg::Handle(copy_h), Arg::Handle(me_h), Arg::Bool(true), Arg::Bool(false)],
                )
                .is_some_and(natives::ret_bool);
                let _ = natives::call(gt, g.base, key("native.clear_entity_last_damage_entity", natives::rva::CLEAR_ENTITY_LAST_DAMAGE_ENTITY), &[Arg::Handle(copy_h)]);
                hit
            }
            _ => false,
        };
        let drop = (full - cur.max(0.0)).round();
        // The owner's game decides its health: put it back.
        if cur > 0.0 {
            let ctx = Self::ctx(&self.pools, g);
            let _ = set_ped_health(gt, &ctx, entity, full);
        }
        (by_us && drop >= 1.0).then(|| (drop.min(f32::from(vicelink_mp_proto::MAX_HIT_DAMAGE)) as u16, 0))
    }

    fn despawn(&mut self, g: &GameCtx<'_>, entity: u64) -> String {
        self.tracks.remove(&entity);
        let Some(gt) = g.gt else { return "no game thread".into() };
        let Some(mut h) = self.copies.remove(&entity) else { return "not ours (skipped)".into() };
        let ctx = Self::ctx(&self.pools, g);
        format!("{:?}", despawn_player_copy(gt, &ctx, &mut h))
    }

    fn hold_own_peds(&mut self, g: &GameCtx<'_>, on: bool, exclude: &[u64], budget: &mut FrameBudget) -> u32 {
        let _s = vicelink_diag::quiet("npc.hold_own");
        let Some(gt) = g.gt else { return 0 };
        let full_empty = crate::config::live_empty_world() && !crate::config::live_light_world();
        if !on {
            self.clearer.reset();
            // Empty World keeps writing its own densities; otherwise give the game's back.
            if !crate::config::live_empty_world() {
                set_ped_density(gt, g.base, g.rvas, 1.0);
                set_vehicle_density(gt, g.base, g.rvas, 1.0);
            }
            return 0;
        }
        set_ped_density(gt, g.base, g.rvas, 0.0);
        set_vehicle_density(gt, g.base, g.rvas, 0.0);
        if full_empty {
            return 0; // Empty World already removes every ambient person and car.
        }
        let mut ex: Vec<u64> = exclude.to_vec();
        ex.extend(self.copies.keys().copied());
        ex.extend(with_world(|w| w.vehicle_copies.values().map(|c| c.entity).filter(|&e| e != 0).collect::<Vec<_>>()));
        self.clearer.step(gt, g.base, g.rvas, FOLLOWER_CLEAR_RADIUS_M, &ex, budget).peds_removed
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::net::{NetQueues, OutboundEvent, OutboundState};
    use crate::session::SessionSnapshot;
    use std::sync::{Arc, Mutex};
    use vicelink_mp_proto::{EntityAdmitted, EntityStateMsg, ReliableEvent};

    /// Headless backend: a list of "world" people and a record of what was spawned/removed.
    #[derive(Default)]
    pub struct FakeWorld {
        pub people: Vec<SeenPed>,
        pub spawned: Vec<(u64, u64, u32)>,
        pub despawned: Vec<u64>,
        pub held: bool,
        pub next_entity: u64,
        pub hits: Vec<(u64, u16, u16)>,
        /// Damage the next `take_hit` reports.
        pub pending_hit: Option<u16>,
    }

    pub struct FakeBackend(pub Arc<Mutex<FakeWorld>>);

    impl NpcBackend for FakeBackend {
        fn allows_headless(&self) -> bool {
            true
        }
        fn scan(&mut self, _g: &GameCtx<'_>, radius_m: f32, exclude: &[u64]) -> Vec<SeenPed> {
            let w = self.0.lock().unwrap();
            let mut v: Vec<SeenPed> =
                w.people.iter().copied().filter(|p| p.dist <= radius_m && !exclude.contains(&p.entity)).collect();
            v.sort_by(|a, b| a.dist.total_cmp(&b.dist));
            v
        }
        fn read(&mut self, _g: &GameCtx<'_>, entity: u64, slot_flags: u32) -> Option<SeenPed> {
            self.0.lock().unwrap().people.iter().copied().find(|p| p.entity == entity && p.slot_flags == slot_flags)
        }
        fn read_looks(&mut self, _g: &GameCtx<'_>, _entity: u64) -> Option<PedLooksState> {
            Some(PedLooksState { version: 1, outfit_hash: 0xC10, items: Vec::new() })
        }
        fn apply_hit(&mut self, _g: &GameCtx<'_>, entity: u64, damage: u16, _weapon: u32, attacker: u16) -> String {
            self.0.lock().unwrap().hits.push((entity, damage, attacker));
            "applied".into()
        }
        fn spawn(&mut self, _g: &GameCtx<'_>, model: u64, _s: &PlayerState, outfit: u32) -> Result<u64, SpawnFail> {
            let mut w = self.0.lock().unwrap();
            w.next_entity += 1;
            let e = 0x9000_0000 + w.next_entity;
            w.spawned.push((e, model, outfit));
            Ok(e)
        }
        fn drive(&mut self, _g: &GameCtx<'_>, entity: u64, _s: &NpcState, _dt: f32) -> bool {
            !self.0.lock().unwrap().despawned.contains(&entity)
        }
        fn take_hit(&mut self, _g: &GameCtx<'_>, _entity: u64, _dead: bool) -> Option<(u16, u32)> {
            self.0.lock().unwrap().pending_hit.take().map(|d| (d, 0))
        }
        fn despawn(&mut self, _g: &GameCtx<'_>, entity: u64) -> String {
            self.0.lock().unwrap().despawned.push(entity);
            "Destroyed".into()
        }
        fn hold_own_peds(&mut self, _g: &GameCtx<'_>, on: bool, _ex: &[u64], _b: &mut FrameBudget) -> u32 {
            self.0.lock().unwrap().held = on;
            0
        }
    }

    pub fn person(entity: u64, dist: f32) -> SeenPed {
        let state = PlayerState { pos: [dist, 0.0, 10.0], heading_deg: 90.0, model_hash: 0xABCD_0000 + entity, ..PlayerState::default() };
        SeenPed { entity, slot_flags: 7, model: 0xABCD_0000 + entity, state, extra: 0, dist }
    }

    fn start(m: &mut NpcModule, id: u16, granted: bool) {
        m.on_session_start(&SessionStartInfo {
            local_player_id: id,
            local_player_name: "Tester".into(),
            server_name: "Test".into(),
            host_name: "Host".into(),
            max_players: 8,
            player_tick_hz: 30,
            vehicle_tick_hz: 30,
            traffic_tick_hz: 20,
            negotiated_caps: if granted { caps::ALL_V3 } else { caps::ALL_V3 & !caps::NPC_FULL },
            is_hosting: false,
        });
    }

    fn tick(m: &mut NpcModule, q: &Arc<NetQueues>, now: Instant) {
        let out = q.outbound_sender();
        let rvas = RvaTable::default();
        let mut budget = FrameBudget::start_frame();
        let snap = SessionSnapshot::default();
        let mut ctx = TickCtx {
            game: None,
            title_base: 0,
            rvas: &rvas,
            budget: &mut budget,
            outbound: &out,
            session: &snap,
            now,
            dt_secs: 0.016,
            logger: None,
        };
        m.on_tick(&mut ctx);
    }

    fn zone(owner_id: u16, followers: u8) -> InboundMsg {
        InboundMsg::ReliableEvent(ReliableEvent { event_seq: 0, sender_id: 0, payload: EventPayload::ZoneState { owner_id, followers } })
    }

    fn drain_events(q: &NetQueues) -> Vec<OutboundEvent> {
        std::iter::from_fn(|| q.outbound_events.pop()).collect()
    }

    fn reliable(q: &NetQueues) -> Vec<EventPayload> {
        drain_events(q).into_iter().filter_map(|e| if let OutboundEvent::Reliable(p) = e { Some(p) } else { None }).collect()
    }

    #[test]
    fn owner_shares_nearest_people_only_with_followers_and_unshares_when_gone() {
        crate::sync::world::clear();
        let w = Arc::new(Mutex::new(FakeWorld::default()));
        w.lock().unwrap().people = (1..=60).map(|i| person(i, i as f32 * 4.0)).collect(); // 4..240 m
        let mut m = NpcModule::with_backend(Box::new(FakeBackend(w.clone())), None);
        let q = Arc::new(NetQueues::new());
        start(&mut m, 1, true);
        let t0 = Instant::now();
        m.on_message(&zone(1, 0));
        tick(&mut m, &q, t0);
        assert!(drain_events(&q).is_empty(), "no followers: nothing shared");

        m.on_message(&zone(1, 1));
        tick(&mut m, &q, t0);
        let mut net = 100;
        assert_eq!(answer_admits(&q, &mut m, &mut net), MAX_PENDING, "at most 8 admits in flight");
        for step in 1..=6 {
            tick(&mut m, &q, t0 + SCAN_INTERVAL * step);
            answer_admits(&q, &mut m, &mut net);
        }
        assert_eq!(m.shared_net_ids().len(), MAX_SHARED);
        assert!(m.shared.keys().all(|&e| e as f32 * 4.0 <= SHARE_RADIUS_M), "only people within the share radius");

        // Full states go out for bound people, and their clothes once.
        let states: Vec<EntityStateMsg> = std::iter::from_fn(|| q.outbound_states.pop())
            .filter_map(|s| if let OutboundState::EntityState(m) = s { Some(m) } else { None })
            .collect();
        assert!(states.iter().flat_map(|m| &m.entries).all(|e| matches!(e.state, CompactEntityState::Npc(_))));
        assert!(!states.is_empty());

        // Person 1 vanishes: its net id is despawned.
        let gone_net = m.shared[&1].net_id.unwrap();
        w.lock().unwrap().people.retain(|p| p.entity != 1);
        tick(&mut m, &q, t0 + SCAN_INTERVAL * 20);
        assert!(drain_events(&q).iter().any(|e| matches!(e, OutboundEvent::EntityDespawn(d) if d.net_id == gone_net)));

        // Last follower left: everything is unshared.
        m.on_message(&zone(1, 0));
        tick(&mut m, &q, t0 + SCAN_INTERVAL * 21);
        assert!(m.shared.is_empty());
    }

    /// Answers every admit request queued so far (as the server would); returns how many.
    fn answer_admits(q: &NetQueues, m: &mut NpcModule, net: &mut u32) -> usize {
        let reqs: Vec<EntityAdmitRequest> =
            drain_events(q).into_iter().filter_map(|e| if let OutboundEvent::EntityAdmitRequest(r) = e { Some(r) } else { None }).collect();
        for r in &reqs {
            *net += 1;
            m.on_message(&InboundMsg::EntityAdmitted(EntityAdmitted {
                local_token: r.local_token,
                net_id: *net,
                owner_id: 1,
                kind: EntityKind::Npc,
                model: r.model,
                generation: 0,
            }));
        }
        reqs.len()
    }

    fn npc(extra: u8) -> NpcState {
        NpcState { state: PlayerState { pos: [1.0, 2.0, 3.0], ..PlayerState::default() }, extra }
    }

    fn state_msg(ids: &[u32], n: NpcState) -> InboundMsg {
        InboundMsg::EntityState {
            seq: 0,
            timestamp_ms: 0,
            msg: EntityStateMsg { entries: ids.iter().map(|&net_id| EntityStateEntry { net_id, state: CompactEntityState::Npc(n) }).collect() },
        }
    }

    fn adm(net_id: u32) -> InboundMsg {
        InboundMsg::EntityAdmitted(EntityAdmitted { local_token: 0, net_id, owner_id: 1, kind: EntityKind::Npc, model: 0x55, generation: 0 })
    }

    #[test]
    fn a_copy_the_game_keeps_removing_is_given_up_not_remade_forever() {
        crate::sync::world::clear();
        let w = Arc::new(Mutex::new(FakeWorld::default()));
        let mut m = NpcModule::with_backend(Box::new(FakeBackend(w.clone())), None);
        let q = Arc::new(NetQueues::new());
        start(&mut m, 2, true);
        m.on_message(&zone(1, 0));
        m.on_message(&adm(10));
        m.on_message(&InboundMsg::ReliableEvent(ReliableEvent {
            event_seq: 0,
            sender_id: 1,
            payload: EventPayload::NpcLooks { net_id: 10, looks: PedLooksState { version: 1, outfit_hash: 0x0F17, items: Vec::new() } },
        }));
        let t0 = Instant::now();
        for step in 0..20u32 {
            m.on_message(&state_msg(&[10], npc(0)));
            tick(&mut m, &q, t0 + SPAWN_GAP * step);
            // The game removes every copy right away.
            let spawned: Vec<u64> = w.lock().unwrap().spawned.iter().map(|s| s.0).collect();
            w.lock().unwrap().despawned.extend(spawned);
        }
        assert_eq!(w.lock().unwrap().spawned.len(), MAX_SPAWN_FAILS as usize, "made 3 times, then given up");
    }

    #[test]
    fn follower_spawns_drives_and_removes_copies_and_holds_population() {
        crate::sync::world::clear();
        let w = Arc::new(Mutex::new(FakeWorld::default()));
        let mut m = NpcModule::with_backend(Box::new(FakeBackend(w.clone())), None);
        let q = Arc::new(NetQueues::new());
        start(&mut m, 2, true);
        m.on_message(&zone(1, 0));
        for id in [10, 11, 12] {
            m.on_message(&adm(id));
        }
        m.on_message(&adm(10)); // re-sent admit: no duplicate
        for id in [10, 11, 12] {
            m.on_message(&InboundMsg::ReliableEvent(ReliableEvent {
                event_seq: 0,
                sender_id: 1,
                payload: EventPayload::NpcLooks { net_id: id, looks: PedLooksState { version: 1, outfit_hash: 0x0F17, items: Vec::new() } },
            }));
        }
        m.on_message(&state_msg(&[10, 11, 12], npc(0)));
        let t0 = Instant::now();
        tick(&mut m, &q, t0);
        assert!(w.lock().unwrap().held, "own people held while following");
        assert_eq!(w.lock().unwrap().spawned.len(), 1, "one spawn a tick");
        assert_eq!(w.lock().unwrap().spawned[0].2, 0x0F17, "spawned in the owner's clothes");
        tick(&mut m, &q, t0 + Duration::from_millis(100));
        assert_eq!(w.lock().unwrap().spawned.len(), 1, "spawns stay SPAWN_GAP apart");
        tick(&mut m, &q, t0 + SPAWN_GAP);
        tick(&mut m, &q, t0 + SPAWN_GAP * 2);
        assert_eq!(m.copy_entities().len(), 3);
        assert_eq!(crate::sync::world::with_world(|w| w.npc_copies.len()), 3, "Empty World sees them");

        // The owner despawns #10; #11 goes stale; #12 stays fed.
        m.on_message(&InboundMsg::EntityDespawn(EntityDespawn { net_id: 10, reason: DespawnReason::OutOfRange, generation: 0 }));
        tick(&mut m, &q, t0 + Duration::from_secs(1));
        assert_eq!(w.lock().unwrap().despawned.len(), 1);
        m.on_message(&state_msg(&[12], npc(0)));
        tick(&mut m, &q, t0 + COPY_STALE + Duration::from_millis(100));
        assert_eq!(m.copy_entities().len(), 1, "#11 removed for silence, #12 kept");

        // Leaving the zone removes the rest and gives the population back.
        m.on_message(&zone(2, 0));
        tick(&mut m, &q, t0 + Duration::from_secs(5));
        assert!(m.copy_entities().is_empty());
        assert!(!w.lock().unwrap().held);
        assert_eq!(w.lock().unwrap().despawned.len(), 3);
    }

    #[test]
    fn a_paused_owners_people_stay_until_it_goes_on() {
        crate::sync::world::clear();
        // Own owner id: the paused list is process-wide and other tests use owner 1.
        const OWNER: u16 = 47;
        let w = Arc::new(Mutex::new(FakeWorld::default()));
        let mut m = NpcModule::with_backend(Box::new(FakeBackend(w.clone())), None);
        let q = Arc::new(NetQueues::new());
        start(&mut m, 2, true);
        m.on_message(&zone(OWNER, 0));
        m.on_message(&InboundMsg::EntityAdmitted(EntityAdmitted { local_token: 0, net_id: 10, owner_id: OWNER, kind: EntityKind::Npc, model: 0x55, generation: 0 }));
        m.on_message(&state_msg(&[10], npc(0)));
        let t0 = Instant::now();
        tick(&mut m, &q, t0);
        tick(&mut m, &q, t0 + LOOKS_WAIT);
        assert_eq!(m.copy_entities().len(), 1);
        // The owner pauses: no states for longer than COPY_STALE, the copy stays.
        crate::coop::set_player_paused(OWNER, true);
        tick(&mut m, &q, t0 + COPY_STALE * 3);
        assert_eq!(m.copy_entities().len(), 1, "kept while the owner is paused");
        // It goes on: the copy has the full COPY_STALE again, then silence removes it as before.
        crate::coop::set_player_paused(OWNER, false);
        tick(&mut m, &q, t0 + COPY_STALE * 3 + Duration::from_millis(100));
        assert_eq!(m.copy_entities().len(), 1, "not removed on the first tick after the pause");
        tick(&mut m, &q, t0 + COPY_STALE * 4 + Duration::from_millis(100));
        assert!(m.copy_entities().is_empty(), "silence after the pause still removes it");
    }

    #[test]
    fn hits_go_from_the_follower_to_the_owner_and_are_applied_there() {
        crate::sync::world::clear();
        // Follower: its hit on copy #10 becomes an EntityHit.
        let w = Arc::new(Mutex::new(FakeWorld::default()));
        let mut f = NpcModule::with_backend(Box::new(FakeBackend(w.clone())), None);
        let q = Arc::new(NetQueues::new());
        start(&mut f, 2, true);
        f.on_message(&zone(1, 0));
        f.on_message(&adm(10));
        f.on_message(&state_msg(&[10], npc(0)));
        let t0 = Instant::now();
        tick(&mut f, &q, t0);
        tick(&mut f, &q, t0 + LOOKS_WAIT);
        assert_eq!(f.copy_entities().len(), 1, "no clothes after 1 s: spawned anyway");
        w.lock().unwrap().pending_hit = Some(35);
        f.on_message(&state_msg(&[10], npc(0)));
        tick(&mut f, &q, t0 + LOOKS_WAIT + Duration::from_millis(50));
        let hits: Vec<EventPayload> = reliable(&q).into_iter().filter(|e| matches!(e, EventPayload::EntityHit { .. })).collect();
        assert_eq!(hits, vec![EventPayload::EntityHit { vehicle: false, net_id: 10, damage: 35, weapon_hash: 0 }]);

        // Owner: the hit lands on the real person behind #101.
        let w = Arc::new(Mutex::new(FakeWorld::default()));
        w.lock().unwrap().people = vec![person(1, 5.0)];
        let mut o = NpcModule::with_backend(Box::new(FakeBackend(w.clone())), None);
        let q = Arc::new(NetQueues::new());
        start(&mut o, 1, true);
        o.on_message(&zone(1, 1));
        tick(&mut o, &q, t0);
        let mut net = 100;
        answer_admits(&q, &mut o, &mut net);
        o.on_message(&InboundMsg::ReliableEvent(ReliableEvent {
            event_seq: 0,
            sender_id: 2,
            payload: EventPayload::EntityHit { vehicle: false, net_id: 101, damage: 35, weapon_hash: 0 },
        }));
        tick(&mut o, &q, t0 + Duration::from_millis(250));
        assert_eq!(w.lock().unwrap().hits, vec![(1, 35, 2)]);
        // Its clothes went out once, after the admit.
        let looks = reliable(&q).into_iter().filter(|e| matches!(e, EventPayload::NpcLooks { net_id: 101, .. })).count();
        assert_eq!(looks, 1);
    }

    #[test]
    fn a_follower_on_its_own_mission_shows_no_copies_of_mission_people() {
        crate::sync::world::clear();
        crate::coop::set_active(true);
        crate::coop::set_on_mission(true);
        let w = Arc::new(Mutex::new(FakeWorld::default()));
        let mut m = NpcModule::with_backend(Box::new(FakeBackend(w.clone())), None);
        let q = Arc::new(NetQueues::new());
        start(&mut m, 2, true);
        m.on_message(&zone(1, 0));
        m.on_message(&adm(20));
        m.on_message(&adm(21));
        m.on_message(&InboundMsg::EntityState {
            seq: 0,
            timestamp_ms: 0,
            msg: EntityStateMsg {
                entries: vec![
                    EntityStateEntry { net_id: 20, state: CompactEntityState::Npc(npc(nflag::MISSION)) },
                    EntityStateEntry { net_id: 21, state: CompactEntityState::Npc(npc(0)) },
                ],
            },
        });
        let t0 = Instant::now();
        for i in 0..6 {
            tick(&mut m, &q, t0 + LOOKS_WAIT + SPAWN_GAP * i);
        }
        crate::coop::set_on_mission(false);
        crate::coop::set_active(false);
        assert_eq!(w.lock().unwrap().spawned.len(), 1, "only the street person");
        assert_eq!(w.lock().unwrap().spawned[0].1, 0x55);
    }

    #[test]
    fn off_without_the_caps_and_forged_zone_states_are_ignored() {
        crate::sync::world::clear();
        let w = Arc::new(Mutex::new(FakeWorld::default()));
        w.lock().unwrap().people = vec![person(1, 5.0)];
        let mut m = NpcModule::with_backend(Box::new(FakeBackend(w.clone())), None);
        let q = Arc::new(NetQueues::new());
        start(&mut m, 1, false);
        m.on_message(&zone(1, 3));
        tick(&mut m, &q, Instant::now());
        assert!(drain_events(&q).is_empty());

        start(&mut m, 1, true);
        // A zone state relayed from a player (sender_id != 0) is not the server's.
        m.on_message(&InboundMsg::ReliableEvent(ReliableEvent {
            event_seq: 0,
            sender_id: 5,
            payload: EventPayload::ZoneState { owner_id: 1, followers: 3 },
        }));
        tick(&mut m, &q, Instant::now());
        assert!(drain_events(&q).is_empty());
    }

    #[test]
    fn excluded_story_ped_and_player_copies_are_never_shared() {
        crate::sync::world::clear();
        let w = Arc::new(Mutex::new(FakeWorld::default()));
        w.lock().unwrap().people = vec![person(1, 5.0), person(2, 6.0), person(3, 7.0)];
        crate::sync::world::with_world(|wd| {
            wd.local_character_peds.push(1); // hidden Jason/Lucia
            wd.player_copies.insert(9, crate::sync::world::PlayerCopy { entity: 2 });
        });
        let mut m = NpcModule::with_backend(Box::new(FakeBackend(w)), None);
        let q = Arc::new(NetQueues::new());
        start(&mut m, 1, true);
        m.on_message(&zone(1, 1));
        tick(&mut m, &q, Instant::now());
        let ents: Vec<u64> = m.shared.keys().copied().collect();
        assert_eq!(ents, vec![3]);
    }
}
