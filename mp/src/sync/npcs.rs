// SPDX-License-Identifier: GPL-3.0-or-later
//! Shared NPCs and zones (`sync_npcs`, 0.8.0). Design: `docs/research/npc-sync/NOTES.md`.
//!
//! Runs only when the server granted `caps::NPC_SYNC` (host setting `npc_sync`, default off).
//! The server puts each player in a zone (`ZoneState`):
//! - **Owner** with followers: shares the ambient people around it (at most [`MAX_SHARED`]
//!   within [`SHARE_RADIUS_M`], kept until [`KEEP_RADIUS_M`]) as registry peds: admit, then
//!   states at 5 Hz, despawn when gone.
//! - **Follower**: holds its own ped population at 0 (people on foot within
//!   [`FOLLOWER_CLEAR_RADIUS_M`] are removed, cars and their occupants stay) and shows the
//!   owner's people as invincible copies.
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
    CompactEntityState, CompactPedState, DespawnReason, EntityAdmitRequest, EntityDespawn,
    EntityKind, EntityStateEntry, EntityStateMsg, EventPayload, caps, tflag,
};

use crate::logger::LogHandle;
use crate::net::InboundMsg;
use crate::sync::world::with_world;
use crate::sync::{SessionStartInfo, SyncModule, TickCtx};

/// An owner shares people this close to it…
// Kept small on purpose (0.9.0): 48 copies of many models within 200 m used up the game's
// model-load slots on a follower and the game stopped itself (fatal 0x21 in request_model_by_id).
pub const SHARE_RADIUS_M: f32 = 90.0;
/// …and keeps sharing them until they are this far.
pub const KEEP_RADIUS_M: f32 = 110.0;
/// People one owner shares at most.
pub const MAX_SHARED: usize = 16;
/// A follower removes its own people on foot within this radius.
pub const FOLLOWER_CLEAR_RADIUS_M: f32 = 130.0;
const SCAN_INTERVAL: Duration = Duration::from_millis(500);
// 3 Hz: copies are smoothed anyway, and player movement keeps the bandwidth (tunnels are TCP).
const STATE_INTERVAL: Duration = Duration::from_millis(333);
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
const SUMMARY_INTERVAL: Duration = Duration::from_secs(30);

/// Game access for one tick (`gt: None` in headless tests).
pub struct GameCtx<'a> {
    pub gt: Option<&'a GameThread>,
    pub base: u64,
    pub rvas: &'a RvaTable,
}

/// One ambient person the owner's game has.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SeenPed {
    pub entity: u64,
    /// Pool slot flags when seen (carry the slot generation: a reused address is another ped).
    pub slot_flags: u32,
    pub model: u64,
    pub pos: [f32; 3],
    pub heading_deg: f32,
    /// Health fraction, `0.0` = dead.
    pub health: f32,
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
    /// Ambient people on foot within `radius_m` of the local player, nearest first, never the
    /// local ped, a player or anything in `exclude`.
    fn scan(&mut self, g: &GameCtx<'_>, radius_m: f32, exclude: &[u64]) -> Vec<SeenPed>;
    /// Fresh read of one shared ped; `None` when it is gone (or its slot holds another ped).
    fn read(&mut self, g: &GameCtx<'_>, entity: u64, slot_flags: u32) -> Option<SeenPed>;
    fn spawn(&mut self, g: &GameCtx<'_>, model: u64, state: &CompactPedState) -> Result<u64, SpawnFail>;
    /// Moves a copy toward `state` (kills it once when `state` is dead). `false`: copy gone.
    fn drive(&mut self, g: &GameCtx<'_>, entity: u64, state: &CompactPedState, dt: f32) -> bool;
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
    last: Option<([f32; 3], Instant)>,
}

#[derive(Clone, Debug)]
struct NpcCopy {
    owner: u16,
    model: u64,
    target: Option<CompactPedState>,
    /// Stamped with the tick clock: first tick that saw it, and last tick after a state arrived.
    created: Option<Instant>,
    last_rx: Option<Instant>,
    /// A state arrived since the last tick.
    fresh: bool,
    entity: Option<u64>,
    fails: u32,
    next_try: Option<Instant>,
}

#[derive(Default)]
struct Summary {
    shared: u32,
    unshared: u32,
    spawned: u32,
    removed: u32,
    own_removed: u32,
    failed: u32,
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
            copies: HashMap::new(),
            pending_removals: Vec::new(),
            holding: false,
            next_scan: None,
            next_state: None,
            next_summary: None,
            summary: Summary::default(),
            empty_world_noted: false,
            last_spawn: None,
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
            Role::Follower { owner } => self.log(format!("zone: you follow player #{owner}: their people are shown here")),
            Role::Off => {}
        }
        self.role = role;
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
        }
        if let Role::Follower { owner } = self.applied
            && self.role != (Role::Follower { owner })
        {
            self.remove_all_copies(g, "left the zone");
            self.copies.clear();
            if self.holding {
                self.backend.hold_own_peds(g, false, &[], budget);
                self.holding = false;
                self.log("follower: your own people are given back");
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
                if p.dist > SHARE_RADIUS_M || p.model == 0 || self.shared.contains_key(&p.entity) {
                    continue;
                }
                let token = self.next_token;
                self.next_token = self.next_token.wrapping_add(1).max(1);
                let state = ped_state(p, [0.0; 3]);
                if !state.is_valid() {
                    continue;
                }
                let req = EntityAdmitRequest { local_token: token, model: p.model, state: CompactEntityState::Ped(state) };
                if !ctx.outbound.send_entity_admit_request(req) {
                    self.warn("admit not sent: outbound queue full");
                    break;
                }
                pending += 1;
                self.shared.insert(
                    p.entity,
                    Shared { slot_flags: p.slot_flags, model: p.model, token, net_id: None, asked_at: now, last: Some((p.pos, now)) },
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
                let vel = match s.last {
                    Some((pos, at)) => {
                        let dt = now.saturating_duration_since(at).as_secs_f32();
                        if dt > 0.02 { std::array::from_fn(|i| ((p.pos[i] - pos[i]) / dt).clamp(-50.0, 50.0)) } else { [0.0; 3] }
                    }
                    None => [0.0; 3],
                };
                if let Some(sh) = self.shared.get_mut(&e) {
                    sh.last = Some((p.pos, now));
                }
                let state = ped_state(&p, vel);
                if let (Some(net_id), true) = (s.net_id, state.is_valid()) {
                    entries.push(EntityStateEntry { net_id, state: CompactEntityState::Ped(state) });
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
            self.log(format!("follower: hiding your own people on foot within {FOLLOWER_CLEAR_RADIUS_M:.0} m (player #{owner}'s are shown)"));
        }
        let ex = std::mem::take(&mut self.exclude);
        self.summary.own_removed += self.backend.hold_own_peds(g, true, &ex, budget);
        self.exclude = ex;

        for (e, why) in std::mem::take(&mut self.pending_removals) {
            let outcome = self.backend.despawn(g, e);
            self.summary.removed += 1;
            self.log(format!("copy removed ({why}): {outcome}"));
        }
        for c in self.copies.values_mut() {
            c.created.get_or_insert(now);
            if std::mem::take(&mut c.fresh) {
                c.last_rx = Some(now);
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
        let gap_ok = self.last_spawn.is_none_or(|t| now.saturating_duration_since(t) >= SPAWN_GAP);
        let ids: Vec<u32> = self.copies.keys().copied().collect();
        for id in ids {
            let Some(c) = self.copies.get(&id).cloned() else { continue };
            let Some(target) = c.target else { continue };
            match c.entity {
                Some(e) => {
                    if !self.backend.drive(g, e, &target, ctx.dt_secs) {
                        self.warn(format!("copy #{id} ({e:#x}) is gone from the game: spawned again"));
                        if let Some(c) = self.copies.get_mut(&id) {
                            c.entity = None;
                        }
                    }
                }
                None => {
                    if !gap_ok || spawned >= MAX_SPAWNS_PER_TICK || c.fails >= MAX_SPAWN_FAILS || c.next_try.is_some_and(|t| now < t) {
                        continue;
                    }
                    if !models_in_use.contains(&c.model) && models_in_use.len() >= MAX_COPY_MODELS {
                        continue;
                    }
                    match self.backend.spawn(g, c.model, &target) {
                        Ok(e) => {
                            spawned += 1;
                            self.last_spawn = Some(now);
                            models_in_use.insert(c.model);
                            self.summary.spawned += 1;
                            if let Some(c) = self.copies.get_mut(&id) {
                                c.entity = Some(e);
                            }
                            self.log(format!(
                                "copy #{id} spawned {e:#x} model={:#x} at ({:.1}, {:.1}, {:.1}) for player #{}",
                                c.model, target.pos[0], target.pos[1], target.pos[2], c.owner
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
                    "30 s: role {:?}, sharing {} (+{} -{}), copies {} (+{} -{}, {} failed), own people removed {}",
                    self.role,
                    self.shared.len(),
                    s.shared,
                    s.unshared,
                    shown,
                    s.spawned,
                    s.removed,
                    s.failed,
                    s.own_removed
                ));
            }
        }
    }
}

/// Compact wire state of a seen ped.
fn ped_state(p: &SeenPed, vel: [f32; 3]) -> CompactPedState {
    let mut flags = 0;
    if p.health <= 0.0 {
        flags |= tflag::DEAD;
    }
    if vel[0].hypot(vel[1]) < 0.2 {
        flags |= tflag::PARKED;
    }
    CompactPedState {
        pos: p.pos,
        vel,
        heading_deg: p.heading_deg.rem_euclid(360.0),
        flags,
        health: (p.health.clamp(0.0, 1.0) * 255.0).round() as u8,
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
        self.granted = info.negotiated_caps & caps::NPC_SYNC != 0;
        self.role = Role::Off;
        self.applied = Role::Off;
        self.empty_world_noted = false;
        self.next_summary = None;
        if self.granted {
            self.log(format!("on: shared NPCs for this session (you are player #{}), waiting for your zone", self.local_id));
        } else {
            self.log("off: the server did not turn on npc_sync (or is older than 0.8.0): you keep your own people");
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
                self.log("follower: your own people are given back");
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
        self.holding = false;
        self.granted = false;
        self.role = Role::Off;
        self.applied = Role::Off;
        self.next_scan = None;
        self.next_state = None;
        with_world(|w| w.npc_copies.clear());
    }

    fn on_message(&mut self, msg: &InboundMsg) {
        if !self.granted {
            return;
        }
        match msg {
            InboundMsg::ReliableEvent(ev) => {
                if let EventPayload::ZoneState { owner_id, followers } = ev.payload
                    && ev.sender_id == 0
                {
                    self.on_zone(owner_id, followers);
                }
            }
            InboundMsg::EntityAdmitted(adm) if adm.kind == EntityKind::Ped => {
                if adm.local_token != 0 && adm.owner_id == self.local_id {
                    if let Some(s) = self.shared.values_mut().find(|s| s.token == adm.local_token && s.net_id.is_none()) {
                        s.net_id = Some(adm.net_id);
                        self.summary.shared += 1;
                        let model = s.model;
                        let pos = s.last.map(|l| l.0).unwrap_or_default();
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
                        },
                    );
                }
            }
            InboundMsg::EntityState { msg, .. } => {
                for e in &msg.entries {
                    if let CompactEntityState::Ped(p) = e.state
                        && let Some(c) = self.copies.get_mut(&e.net_id)
                    {
                        c.target = Some(p);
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

use vicelink_game::entity::{read_heading_deg_in_slab, read_position_in_slab};
use vicelink_game::ped::{
    CopyHandle, CopySpawnOptions, ModelRequestBook, PedContext, PedOrderBudget, PedOrderTier, RemotePedTarget, SpawnError,
    apply_copy_movement, despawn_player_copy, read_ped_health_fraction, read_ped_model_hash64,
    reap_model_requests, set_ped_health, spawn_player_copy,
};
use vicelink_game::pools::WorldPools;
use vicelink_game::population::{
    AmbientCandidate, AmbientClearer, ClearConfig, is_ped_a_player, local_player_ped_pos, ped_in_any_vehicle,
    set_ped_density,
};

/// [`NpcBackend`] over the game crate: the ped pool, `spawn_player_copy` & co.
pub struct LiveNpcBackend {
    pools: WorldPools,
    models: ModelRequestBook,
    order: PedOrderBudget,
    frame: u64,
    copies: HashMap<u64, CopyHandle>,
    killed: HashSet<u64>,
    clearer: AmbientClearer,
    started: Instant,
    cands: Vec<AmbientCandidate>,
}

impl Default for LiveNpcBackend {
    fn default() -> Self {
        // The host's people replace the local ones, so local ones go even in view.
        let mut clearer = AmbientClearer::new(ClearConfig { keep_in_view: false, ..ClearConfig::default() });
        clearer.set_peds_only(true);
        Self {
            pools: WorldPools::new(),
            // Two loads in flight at most: the game's own streaming shares these slots.
            models: ModelRequestBook::new(2, 10_000.0),
            order: PedOrderBudget::default(),
            frame: 0,
            copies: HashMap::new(),
            killed: HashSet::new(),
            clearer,
            started: Instant::now(),
            cands: Vec::with_capacity(64),
        }
    }
}

impl LiveNpcBackend {
    fn now_ms(&self) -> f64 {
        self.started.elapsed().as_secs_f64() * 1000.0
    }

    fn seen(&self, g: &GameCtx<'_>, gt: &GameThread, entity: u64, slot_flags: u32, center: [f32; 3]) -> Option<SeenPed> {
        let slab = &self.pools.peds.as_ref()?.slab;
        let ctx = PedContext::new(g.base, g.rvas, Some(slab), self.pools.vehicles.as_ref().map(|v| &v.slab));
        let pos = read_position_in_slab(slab, entity as usize, g.rvas)?;
        let heading_deg = read_heading_deg_in_slab(slab, entity as usize, g.rvas).unwrap_or(0.0);
        let health = read_ped_health_fraction(gt, &ctx, entity).unwrap_or(1.0);
        let model = read_ped_model_hash64(&ctx, entity);
        let d = [pos[0] - center[0], pos[1] - center[1], pos[2] - center[2]];
        Some(SeenPed { entity, slot_flags, model, pos, heading_deg, health, dist: (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt() })
    }
}

impl NpcBackend for LiveNpcBackend {
    fn begin_tick(&mut self, g: &GameCtx<'_>) {
        let Some(gt) = g.gt else { return };
        self.pools.refresh_frame(g.base, g.rvas);
        self.frame = self.frame.wrapping_add(1);
        self.order.begin_frame(self.frame);
        let ped_slab = self.pools.peds.as_ref().map(|p| &p.slab);
        let veh_slab = self.pools.vehicles.as_ref().map(|v| &v.slab);
        let ctx = PedContext::new(g.base, g.rvas, ped_slab, veh_slab);
        let now_ms = self.now_ms();
        let _ = reap_model_requests(gt, &ctx, &mut self.models, now_ms);
    }

    fn scan(&mut self, g: &GameCtx<'_>, radius_m: f32, exclude: &[u64]) -> Vec<SeenPed> {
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
            |pop| vicelink_game::population::is_ambient_pop_type(pop) || (mission && pop == vicelink_game::population::POPTYPE_MISSION),
            &mut cands,
        );
        let mut out: Vec<SeenPed> = cands
            .iter()
            .filter(|c| !is_ped_a_player(gt, g.base, g.rvas, Some(&slab), c.entity))
            .filter(|c| ped_in_any_vehicle(gt, g.base, g.rvas, c.entity) == Some(false))
            .filter_map(|c| self.seen(g, gt, c.entity, c.flags, center))
            .collect();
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
        self.seen(g, gt, entity, slot_flags, center)
    }

    fn spawn(&mut self, g: &GameCtx<'_>, model: u64, state: &CompactPedState) -> Result<u64, SpawnFail> {
        let gt = g.gt.ok_or_else(|| SpawnFail::Failed("no game thread".into()))?;
        let ped_slab = self.pools.peds.as_ref().map(|p| &p.slab);
        let veh_slab = self.pools.vehicles.as_ref().map(|v| &v.slab);
        let ctx = PedContext::new(g.base, g.rvas, ped_slab, veh_slab);
        let opts = CopySpawnOptions { tier: PedOrderTier::Traffic, ..CopySpawnOptions::default() };
        let now_ms = self.now_ms();
        match spawn_player_copy(gt, &ctx, &mut self.models, model, state.pos, state.heading_deg, opts, now_ms) {
            Ok(h) => {
                let e = h.entity;
                self.copies.insert(e, h);
                Ok(e)
            }
            Err(SpawnError::ModelLoading(_) | SpawnError::ModelQueueFull(_)) => Err(SpawnFail::Loading),
            Err(e) => Err(SpawnFail::Failed(format!("{e:?}"))),
        }
    }

    fn drive(&mut self, g: &GameCtx<'_>, entity: u64, state: &CompactPedState, dt: f32) -> bool {
        let Some(gt) = g.gt else { return false };
        let ped_slab = self.pools.peds.as_ref().map(|p| &p.slab);
        let veh_slab = self.pools.vehicles.as_ref().map(|v| &v.slab);
        let ctx = PedContext::new(g.base, g.rvas, ped_slab, veh_slab);
        let Some(h) = self.copies.get_mut(&entity) else { return false };
        if !h.is_live(ped_slab) {
            self.copies.remove(&entity);
            return false;
        }
        if state.flags & tflag::DEAD != 0 {
            if self.killed.insert(entity) {
                let _ = set_ped_health(gt, &ctx, entity, 0.0);
            }
            return true;
        }
        let speed = state.vel[0].hypot(state.vel[1]);
        let target = RemotePedTarget {
            pos: state.pos,
            vel: state.vel,
            heading_deg: state.heading_deg,
            move_blend_ratio: if speed < 0.2 { 0.0 } else if speed < 2.6 { 1.0 } else if speed < 5.0 { 2.0 } else { 3.0 },
            model_hash: h.model_hash,
            timestamp_ms: self.started.elapsed().as_secs_f64() * 1000.0,
            ..RemotePedTarget::default()
        };
        let _ = apply_copy_movement(gt, &ctx, h, &target, &mut self.order, dt);
        true
    }

    fn despawn(&mut self, g: &GameCtx<'_>, entity: u64) -> String {
        self.killed.remove(&entity);
        let Some(gt) = g.gt else { return "no game thread".into() };
        let Some(mut h) = self.copies.remove(&entity) else { return "not ours (skipped)".into() };
        let ped_slab = self.pools.peds.as_ref().map(|p| &p.slab);
        let veh_slab = self.pools.vehicles.as_ref().map(|v| &v.slab);
        let ctx = PedContext::new(g.base, g.rvas, ped_slab, veh_slab);
        format!("{:?}", despawn_player_copy(gt, &ctx, &mut h))
    }

    fn hold_own_peds(&mut self, g: &GameCtx<'_>, on: bool, exclude: &[u64], budget: &mut FrameBudget) -> u32 {
        let Some(gt) = g.gt else { return 0 };
        let full_empty = crate::config::live_empty_world() && !crate::config::live_light_world();
        if !on {
            self.clearer.reset();
            // Empty World keeps writing its own densities; otherwise give the game's back.
            if !crate::config::live_empty_world() {
                set_ped_density(gt, g.base, g.rvas, 1.0);
            }
            return 0;
        }
        set_ped_density(gt, g.base, g.rvas, 0.0);
        if full_empty {
            return 0; // Empty World already removes every ambient person.
        }
        let mut ex: Vec<u64> = exclude.to_vec();
        ex.extend(self.copies.keys().copied());
        self.clearer.step(gt, g.base, g.rvas, FOLLOWER_CLEAR_RADIUS_M, &ex, budget).peds_removed
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::net::{NetQueues, OutboundEvent, OutboundState};
    use crate::session::SessionSnapshot;
    use vicelink_mp_proto::{EntityAdmitted, ReliableEvent};
    use std::sync::{Arc, Mutex};

    /// Headless backend: a list of "world" people and a record of what was spawned/removed.
    #[derive(Default)]
    pub struct FakeWorld {
        pub people: Vec<SeenPed>,
        pub spawned: Vec<(u64, u64)>,
        pub despawned: Vec<u64>,
        pub held: bool,
        pub next_entity: u64,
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
        fn spawn(&mut self, _g: &GameCtx<'_>, model: u64, _s: &CompactPedState) -> Result<u64, SpawnFail> {
            let mut w = self.0.lock().unwrap();
            w.next_entity += 1;
            let e = 0x9000_0000 + w.next_entity;
            w.spawned.push((e, model));
            Ok(e)
        }
        fn drive(&mut self, _g: &GameCtx<'_>, entity: u64, _s: &CompactPedState, _dt: f32) -> bool {
            !self.0.lock().unwrap().despawned.contains(&entity)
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
        SeenPed { entity, slot_flags: 7, model: 0xABCD_0000 + entity, pos: [dist, 0.0, 10.0], heading_deg: 90.0, health: 1.0, dist }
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
            negotiated_caps: if granted { caps::ALL_V3 } else { caps::ALL_V3 & !caps::NPC_SYNC },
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
        // More admits follow on later scans, up to 48, never past 200 m.
        for step in 1..=6 {
            tick(&mut m, &q, t0 + SCAN_INTERVAL * step);
            answer_admits(&q, &mut m, &mut net);
        }
        assert_eq!(m.shared_net_ids().len(), MAX_SHARED);
        assert!(m.shared.keys().all(|&e| e <= 50), "only people within 200 m");

        // States go out for bound peds.
        let states = std::iter::from_fn(|| q.outbound_states.pop())
            .filter(|s| matches!(s, OutboundState::EntityState(_)))
            .count();
        assert!(states > 0);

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
                kind: EntityKind::Ped,
                model: r.model,
                generation: 0,
            }));
        }
        reqs.len()
    }

    #[test]
    fn follower_spawns_drives_and_removes_copies_and_holds_population() {
        crate::sync::world::clear();
        let w = Arc::new(Mutex::new(FakeWorld::default()));
        let mut m = NpcModule::with_backend(Box::new(FakeBackend(w.clone())), None);
        let q = Arc::new(NetQueues::new());
        start(&mut m, 2, true);
        m.on_message(&zone(1, 0));
        let adm = |net_id| {
            InboundMsg::EntityAdmitted(EntityAdmitted { local_token: 0, net_id, owner_id: 1, kind: EntityKind::Ped, model: 0x55, generation: 0 })
        };
        for id in [10, 11, 12] {
            m.on_message(&adm(id));
        }
        m.on_message(&adm(10)); // re-sent admit: no duplicate
        let st = CompactPedState { pos: [1.0, 2.0, 3.0], ..CompactPedState::default() };
        let state_msg = |ids: &[u32]| InboundMsg::EntityState {
            seq: 0,
            timestamp_ms: 0,
            msg: EntityStateMsg {
                entries: ids.iter().map(|&net_id| EntityStateEntry { net_id, state: CompactEntityState::Ped(st) }).collect(),
            },
        };
        m.on_message(&state_msg(&[10, 11, 12]));
        let t0 = Instant::now();
        tick(&mut m, &q, t0);
        assert!(w.lock().unwrap().held, "own people held while following");
        assert_eq!(w.lock().unwrap().spawned.len(), 1, "one spawn a tick");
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
        m.on_message(&state_msg(&[12]));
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
    fn off_without_the_cap_and_forged_zone_states_are_ignored() {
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
