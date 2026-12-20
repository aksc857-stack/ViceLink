// SPDX-License-Identifier: GPL-3.0-or-later
//! Built-in `players` sync module:
//! - Sends the local player's [`PlayerState`] at 30 Hz on change (and >= 5 Hz when idle),
//!   populating `vehicle_net_id` / `seat` from `world.local_vehicle` (or sending on-foot-less
//!   "in vehicle, unknown" flags when seated locally before the vehicle module assigns an id).
//! - Receives remote [`PlayerState`] packets per peer into a bounded, `seq`/`timestamp_ms`-ordered
//!   [`PlayerTrack`], dropping duplicates and out-of-order packets.
//! - Spawns at most one remote ped copy per player asynchronously across frames via
//!   `vicelink_game::ped`, registers it in `world.player_copies`, respawns it if it dies or
//!   vanishes, and despawns it on leave, 8-second timeout, or session end.
//! - Drives each remote copy within `FrameBudget` (friends always prioritized closest-first) using
//!   ~100 ms Hermite interpolation (`apply_copy_movement` + `apply_discrete_state`), or seats /
//!   hides the copy according to the vehicle seat decision table.
//! - Publishes each remote player's latest position/posture and copy handle through [`crate::sync::world::SyncWorld`]
//!   so `markers` can maintain map-wide player blips and simple nameplates.
//! - Emits 5-second `sync_players` counters to `profile.log` and event log lines for spawns,
//!   despawns, and teleports with reasons.

pub mod flinch;
pub mod layer;
pub mod looks;
pub mod pose;
pub mod seat;
pub mod smooth;
pub mod track;

use std::collections::HashMap;
use std::sync::Arc;
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use vicelink_game::entity::{
    GameThread, read_matrix_in_slab, read_matrix_veh, read_position_in_slab, read_position_veh,
};
use vicelink_game::mem::{USER_MIN_ADDR, veh_read, veh_write};
use vicelink_game::ped::pose::{
    BoneTransform, CORE_BONE_COUNT, Part0BoneSet,
};
use vicelink_game::ped::skeleton::{
    PedSkeletonSet, SkeletonCache, SkeletonRefresh, build_skeleton_cache,
    read_selected_object_transforms, refresh_skeleton_cache, resolve_ped_skeleton_chain,
    resolve_ped_skeleton_set,
};
use vicelink_game::ped::{
    CopyHandle, CopySpawnOptions, DiscreteApplyOptions, DiscreteFlags, EnqueueResult,
    JumpEdgeStatus, LocalPlayerReader, MetaPedItemQueue, MissingRvaLogOnce, ModelRequestBook,
    OutfitApplyResult, PedContext, PedOrderBudget, PedOrderTier, RemotePedTarget, SpawnError,
    WalkHold, apply_copy_movement, apply_discrete_state, apply_ped_outfit, check_item_rvas,
    check_read_rvas, despawn_player_copy, dist_3d, phys_unfreeze_entity,
    plan_dress, poll_or_request_ped_model, read_ped_looks,
    read_ped_outfit_hash, read_worn_items, reap_model_requests, release_all_model_requests,
    remove_ped_categories, rvas as ped_rvas, set_entity_collision, set_ped_can_ragdoll, set_ped_health,
    ped_flag, PedDiscreteState,
    spawn_player_copy, speed_xy, step_metaped_item_queue,
};
use vicelink_game::pools::WorldPools;
use vicelink_game::rva::RvaTable;
use vicelink_game::vehicle::{
    clear_vehicle_exclusive_drivers, read_vehicle_exclusive_driver_raw,
    set_vehicle_exclusive_driver,
};
use vicelink_mp_proto::{
    DEFAULT_PLAYER_TICK_HZ, EventPayload, PedLooksState, PlayerDiscreteState, PlayerPoseMsg,
    PlayerState, caps, pflag,
};

use vicelink_game::attempts::Attempts;

use crate::config::live_pose_sync;
use crate::logger::{LogHandle, format_local_hms};
use crate::net::InboundMsg;
use crate::pose::hooks::PoseHookEngine;
use crate::session::{RosterChange, RosterPlayer};
use crate::sync::players::looks::{
    LocalLooksTracker, ModelSwapAction, ModelSwapTracker, RemoteLooksAction, RemoteLooksController,
    format_outcome_failures,
};
use crate::sync::players::pose::{
    LocalPlaces, PoseMode, PoseModeController, PoseModeInput, PosePushOutcome, PoseSender, PoseTrack,
    SampledPose, is_locomotion_active,
};
use crate::sync::players::seat::{
    SEAT_EXIT_GRACE, SEAT_LOST_GRACE, SEAT_RETRY_INTERVAL, SeatDecision, SeatInput,
    decide_vehicle_seat, detach_ped_from_vehicle, hide_ped_copy, is_vehicle_live,
    park_hidden_ped_near, unhide_ped_copy, warp_ped_into_vehicle_seat,
};
use crate::sync::players::track::{
    PlayerTrack, PushOutcome, SampledPlayerState, SendCadence, build_outbound_player_state,
};
use crate::sync::world::{PlayerCopy, RemotePlayerPos, with_world};
use crate::sync::{SessionStartInfo, SyncModule, TickCtx};

/// Timeout without incoming `PlayerState` packets before despawning a remote player's copy.
pub const REMOTE_PLAYER_TIMEOUT: Duration = Duration::from_secs(8);
/// Zone (0.19.0): a player farther than this gets no body here yet, only the map blip; the
/// server sends them rarely too. The body comes as soon as they are inside.
pub const PLAYER_ZONE_M: f32 = 600.0;
/// Time to wait for a remote player's exact ped model to stream before allowing fallback model.
pub const MODEL_FALLBACK_AFTER: Duration = Duration::from_secs(5);
/// Backoff after a hard spawn failure (`CreateFailed` / `ModelInvalid`) before retrying.
pub const SPAWN_FAILURE_BACKOFF: Duration = Duration::from_millis(500);
/// 0.20.0: a copy that could not be made for this long (every try failed: model refused or never
/// streamed, create failed) is cancelled; the player stays a map marker with the reason logged.
pub const PLAYER_SPAWN_GIVE_UP: Duration = Duration::from_secs(30);
/// 0.20.0: a copy lost this many times (vanished or died here) within [`RESPAWN_LOOP_WINDOW`]
/// is not made again in a loop.
pub const RESPAWN_LOOP_MAX: u32 = 6;
pub const RESPAWN_LOOP_WINDOW: Duration = Duration::from_secs(60);
/// After a give-up the copy is tried once more after this long, or at once when the player's
/// model changes (their game sends a new model).
pub const PLAYER_GIVE_UP_COOLDOWN: Duration = Duration::from_secs(120);
/// Interval between 5-second `sync_players` counter flushes to `profile.log`.
pub const DIAG_FLUSH_INTERVAL: Duration = Duration::from_secs(5);
/// Minimum interval between jump-edge diagnostic log lines per remote player.
const JUMP_EDGE_LOG_COOLDOWN: Duration = Duration::from_millis(400);
/// Minimum interval between vehicle-lookup-miss diagnostic log lines per remote player.
const VEH_LOOKUP_MISS_LOG_COOLDOWN: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LocalJumpFlagsSnapshot {
    on_foot: bool,
    native_jumping: bool,
    inferred_jumping: bool,
    in_air: bool,
    falling: bool,
    climbing: bool,
    vaulting: bool,
}

impl LocalJumpFlagsSnapshot {
    fn from_local(local: &vicelink_game::ped::LocalPedState) -> Self {
        Self {
            on_foot: local.on_foot,
            native_jumping: local.native_jumping,
            inferred_jumping: local.inferred_jumping,
            in_air: local.discrete_flags.contains(DiscreteFlags::IN_AIR),
            falling: local.discrete_flags.contains(DiscreteFlags::FALLING),
            climbing: local.discrete_flags.contains(DiscreteFlags::CLIMBING),
            vaulting: local.discrete_flags.contains(DiscreteFlags::VAULTING),
        }
    }

    const fn any_air_flag(self) -> bool {
        self.native_jumping
            || self.inferred_jumping
            || self.in_air
            || self.falling
            || self.climbing
            || self.vaulting
    }
}

/// Per-5-second diagnostic counters for `sync_players`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PlayerSyncDiag {
    pub states_in: u64,
    pub states_out: u64,
    pub dropped_old: u64,
    pub teleports: u64,
    pub spawns: u64,
    pub despawns: u64,
    pub poses_in: u64,
    pub poses_out: u64,
}

impl PlayerSyncDiag {
    /// Formats a single S5-style `profile.log` line for `sync_players`.
    pub fn format_profile_line(&self, ts_hms: &str, active_peers: usize, live_copies: usize) -> String {
        format!(
            "{ts_hms} | sync_players(5s): states_in {}, states_out {}, dropped_old {}, teleports {}, spawns {}, despawns {}, peers {}, live_copies {}\r\n",
            self.states_in,
            self.states_out,
            self.dropped_old,
            self.teleports,
            self.spawns,
            self.despawns,
            active_peers,
            live_copies,
        )
    }
}

enum CopySlot {
    PendingSpawn {
        first_requested_at: Instant,
        last_failure_at: Option<Instant>,
        last_failure_logged: Option<SpawnError>,
        reason: &'static str,
        /// Failed tries since the first one in the zone (0.20.0 give-up bound).
        attempts: Attempts,
    },
    Live(CopyHandle),
    /// 0.20.0: the copy could not be made (see [`PLAYER_SPAWN_GIVE_UP`] / [`RESPAWN_LOOP_MAX`]);
    /// the player stays a map marker. Tried again after [`PLAYER_GIVE_UP_COOLDOWN`] or when
    /// `model` changes.
    GaveUp { at: Instant, model: u64 },
}

struct RemotePoseState {
    /// Per-remote-player pose ring buffer sampled on the exact same `t_play` clock as `track`.
    track: PoseTrack,
    /// `TaskOnly <-> PoseDriven <-> BlendingOut` mode & 150 ms cross-fade controller.
    mode: PoseModeController,
    /// Network copy slot (`1..32`) allocated in [`PoseHookEngine`] while pose-driven.
    slot: Option<usize>,
    /// Cached humanoid bind-pose & parent-chain model for this copy ped.
    cache: Option<SkeletonCache>,
    /// Deterministic `part0` skeleton fingerprint (`Part0BoneSet::fingerprint_part0`) for same-model matching.
    bone_set_id: u32,
    /// All live `crSkeleton*` aliases registered for this copy (primary + clothing sub-skeletons).
    skel_set: PedSkeletonSet,
    /// Monotonic topology generation incremented whenever `cache` rebuilds.
    topo_gen: u64,
    /// Tracks whether pose sync disabled local Euphoria ragdoll on this copy.
    ragdoll_disabled: bool,
    /// Tracks whether pose sync froze physics integration on this copy.
    phys_frozen: bool,
    /// Tracks whether pose sync temporarily disabled entity collision on this copy.
    collision_disabled: bool,
    /// Last logged [`PoseMode`] to keep mode transition logs one-shot and readable.
    last_mode_logged: PoseMode,
}

impl RemotePoseState {
    fn new() -> Self {
        Self {
            track: PoseTrack::new(),
            mode: PoseModeController::new(),
            slot: None,
            cache: None,
            bone_set_id: 0,
            skel_set: PedSkeletonSet::default(),
            topo_gen: 0,
            ragdoll_disabled: false,
            phys_frozen: false,
            collision_disabled: false,
            last_mode_logged: PoseMode::TaskOnly,
        }
    }

    fn release_slot_only(&mut self, engine: Option<&PoseHookEngine>) {
        if let Some(c) = &self.cache {
            crate::pose::frame::forget(c.header.skel);
        }
        if let Some(slot) = self.slot.take()
            && let Some(eng) = engine
        {
            eng.release_network_slot(slot);
        }
    }

    fn restore_physics(
        &mut self,
        entity: u64,
        hidden_for_vehicle: bool,
        gt: &GameThread,
        ped_ctx: &PedContext<'_>,
    ) {
        if entity == 0 {
            self.phys_frozen = false;
            self.ragdoll_disabled = false;
            self.collision_disabled = false;
            return;
        }
        if self.phys_frozen {
            if !hidden_for_vehicle {
                let _ = phys_unfreeze_entity(gt, ped_ctx, entity);
            }
            self.phys_frozen = false;
        }
        if self.ragdoll_disabled {
            let _ = set_ped_can_ragdoll(gt, ped_ctx, entity, true);
            self.ragdoll_disabled = false;
        }
        if self.collision_disabled {
            if !hidden_for_vehicle {
                let _ = set_entity_collision(gt, ped_ctx, entity, true);
            }
            self.collision_disabled = false;
        }
    }

    /// Unregisters this copy's slot from [`PoseHookEngine`] (blocking until `in_flight == 0`),
    /// invalidates its cached skeleton pointers, resets mode to `TaskOnly`, and optionally
    /// restores physics/ragdoll/collision state.
    fn unregister_and_invalidate(
        &mut self,
        engine: Option<&PoseHookEngine>,
        entity: u64,
        hidden_for_vehicle: bool,
        gt: Option<&GameThread>,
        ped_ctx: Option<&PedContext<'_>>,
        restore_physics: bool,
    ) {
        self.release_slot_only(engine);
        self.mode.reset();
        self.last_mode_logged = PoseMode::TaskOnly;
        self.cache = None;
        self.bone_set_id = 0;
        self.skel_set = PedSkeletonSet::default();
        if restore_physics
            && let (Some(gt), Some(ped_ctx)) = (gt, ped_ctx)
        {
            self.restore_physics(entity, hidden_for_vehicle, gt, ped_ctx);
        } else {
            self.phys_frozen = false;
            self.ragdoll_disabled = false;
            self.collision_disabled = false;
        }
    }
}

struct RemotePlayer {
    name: String,
    track: PlayerTrack,
    last_sampled: Option<SampledPlayerState>,
    prev_target: Option<RemotePedTarget>,
    /// 0.26.0: actions seen in this player's states, and their last report (theirs, ours then).
    actions_seen: layer::ActionCounter,
    actions_report: Option<([u8; vicelink_mp_proto::layer::action::COUNT], [u8; vicelink_mp_proto::layer::action::COUNT])>,
    copy: CopySlot,
    hidden_for_vehicle: bool,
    last_seat_try: Option<Instant>,
    /// Car-entry animation in progress: `(vehicle copy, started)`.
    enter_task: Option<(u64, Instant)>,
    /// 0.26.0: the copy slides to the next seat with the game's own animation (car, seat, since).
    shuffle_task: Option<(u64, u8, Instant)>,
    /// When the copy started getting out of its car with the game's animation (0.10.0).
    exit_task: Option<Instant>,
    /// Shots held back since then: the copy did not hold the new gun yet (see [`SHOT_HOLD`]).
    shot_hold_since: Option<Instant>,
    /// When the copy was told to open a parachute: its state is read back once, a second later.
    parachute_check: Option<Instant>,
    /// The car the copy was last seated in, checked once on foot so it is never left inside.
    last_car: u64,
    last_seat_target: Option<(u64, u8)>,
    /// Updates/gaps/error/teleports for the `[smooth]` log line.
    smooth: smooth::SmoothStats,
    /// Our shot just hit this copy: a short bend shown until the victim's own reaction arrives.
    flinch: Option<flinch::Flinch>,
    /// Bones driven by the player's pose while they fall or ragdoll (logged once per fall:
    /// a suspect for twisted bodies seen in the 0.16.0 test).
    pose_in_ragdoll: bool,
    /// Co-op log: when this player's snapshot was last written there.
    coop_at: Option<Instant>,
    /// Last boarding decision written to the log (one line per change, not per frame).
    last_seat_decision: Option<std::mem::Discriminant<SeatDecision>>,
    /// Last respawn because the copy died on our side (rate-limits a respawn loop).
    died_respawn_at: Option<Instant>,
    /// Copies lost (vanished / died here) in the current [`RESPAWN_LOOP_WINDOW`] (0.20.0).
    respawns: Attempts,
    /// The give-up notice was shown for this player (one per player).
    give_up_noticed: bool,
    /// Failed seatings for the current seat target, and whether we stopped trying (0.20.0).
    reseats: Attempts,
    seat_given_up: bool,
    /// Last logged `(state_id, flags, weapon, vehicle, seat)` received from this player.
    last_logged_state: Option<String>,
    /// Vehicle `net_id` this copy was last warped into (`None` when on foot).
    seated_net_id: Option<u32>,
    /// Live `CVehicle*` on which we set this copy as exclusive driver (`0` = none).
    exclusive_driver_veh: u64,
    /// Since when the remote's vehicle copy has been unresolved / not live while they drive.
    seat_lost_since: Option<Instant>,
    /// Since when `!remote_in_vehicle` has held while this copy is still seated in a live vehicle.
    seat_exit_since: Option<Instant>,
    /// Rate-limit timestamp for `[players] jump edge` logs.
    last_jump_edge_log: Option<Instant>,
    /// Rate-limit timestamp for vehicle lookup miss logs while staying seated.
    last_veh_miss_log: Option<Instant>,
    was_remote_dead: bool,
    /// Seamless mid-session model change pre-streaming tracker.
    model_swap: ModelSwapTracker,
    /// Per-copy MetaPed outfit & clothing item sync state machine.
    looks: RemoteLooksController,
    /// Per-copy networked on-foot pose sync state (track, mode, hook slot, skeleton cache).
    pose: RemotePoseState,
}

/// Counts one lost copy; `true` when that makes [`RESPAWN_LOOP_MAX`] within the window.
fn note_copy_lost(a: &mut Attempts, now: Instant) -> bool {
    note_in_window(a, now, RESPAWN_LOOP_MAX, RESPAWN_LOOP_WINDOW)
}

/// Counts one failure; `true` when `max` of them fall within `window` of the first.
fn note_in_window(a: &mut Attempts, now: Instant, max: u32, window: Duration) -> bool {
    if a.elapsed(now) >= window {
        a.reset();
    }
    a.fail(now);
    a.tries() >= max
}

/// 0.20.0: a copy that will not stay in (or get into) its seat this often within the window is
/// left hidden by the car (its marker stays) instead of being warped again and again; a new
/// car or seat starts over.
const SEAT_LOOP_MAX: u32 = 6;
const SEAT_LOOP_WINDOW: Duration = Duration::from_secs(60);

/// A failed spawn try: `Some(reason)` when the copy must be given up now.
fn spawn_give_up_reason(a: &mut Attempts, err: SpawnError, now: Instant) -> Option<String> {
    a.fail(now);
    let why = match err {
        SpawnError::ModelGaveUp(_, reason) => reason.to_string(),
        _ if a.exhausted(now, u32::MAX, PLAYER_SPAWN_GIVE_UP) => format!("still failing: {err:?}"),
        _ => return None,
    };
    Some(format!("{}: {why}", a.summary(now)))
}

/// Logs a give-up (every time) and shows one notice per player.
fn copy_given_up(log: Option<&LogHandle>, remote: &mut RemotePlayer, player_id: u16, why: &str, now: Instant) {
    if let Some(log) = log {
        log.info(format!(
            "[players] gave up on the copy of player #{player_id} after {why}; on the map only, tried again in {} s or on a new model",
            PLAYER_GIVE_UP_COOLDOWN.as_secs()
        ));
    }
    if !std::mem::replace(&mut remote.give_up_noticed, true) {
        crate::toasts::push(crate::toasts::ToastKind::Warn, format!("{} can't be shown here (map marker only)", remote.name), now);
    }
}

/// Whether a given-up copy may be tried again (cooldown over, or the player has a new model).
fn give_up_retry_due(at: Instant, model: u64, now_model: u64, now: Instant) -> bool {
    now.saturating_duration_since(at) >= PLAYER_GIVE_UP_COOLDOWN || (now_model != 0 && now_model != model)
}

impl RemotePlayer {
    fn new(name: String, now: Instant) -> Self {
        Self {
            name,
            track: PlayerTrack::new(),
            last_sampled: None,
            prev_target: None,
            actions_seen: layer::ActionCounter::default(),
            actions_report: None,
            copy: CopySlot::PendingSpawn {
                first_requested_at: now,
                attempts: Attempts::new(),
                last_failure_at: None,
                last_failure_logged: None,
                reason: "first state",
            },
            hidden_for_vehicle: false,
            last_seat_try: None,
            enter_task: None,
            shuffle_task: None,
            exit_task: None,
            shot_hold_since: None,
            parachute_check: None,
            last_car: 0,
            last_seat_target: None,
            smooth: smooth::SmoothStats::default(),
            flinch: None,
            pose_in_ragdoll: false,
            coop_at: None,
            last_seat_decision: None,
            died_respawn_at: None,
            respawns: Attempts::new(),
            give_up_noticed: false,
            reseats: Attempts::new(),
            seat_given_up: false,
            last_logged_state: None,
            seated_net_id: None,
            exclusive_driver_veh: 0,
            seat_lost_since: None,
            seat_exit_since: None,
            last_jump_edge_log: None,
            last_veh_miss_log: None,
            was_remote_dead: false,
            model_swap: ModelSwapTracker::new(),
            looks: RemoteLooksController::new(),
            pose: RemotePoseState::new(),
        }
    }

    #[inline]
    fn live_entity(&self) -> u64 {
        match &self.copy {
            CopySlot::Live(h) if h.is_valid() => h.entity,
            _ => 0,
        }
    }
}

struct PendingDespawn {
    player_id: u16,
    name: String,
    copy: Option<CopyHandle>,
    exclusive_driver_veh: u64,
    reason: &'static str,
    /// Not deleted before this (a dead copy stays a while as the player's body, 0.21.0).
    not_before: Option<Instant>,
}

/// Built-in `players` [`SyncModule`] bridging `mp-net` and `vicelink_game::ped`.
pub struct PlayerSyncModule {
    logger: Option<LogHandle>,
    session_active: bool,
    local_player_id: u16,
    negotiated_caps: u32,
    session_epoch: Instant,
    last_tick_now: Option<Instant>,
    /// Time between our previous two frames (a long one explains gaps in what we received).
    last_frame_gap: Duration,
    /// Our hitches and send gaps for the `[smooth] us` line.
    local_smooth: smooth::LocalSmooth,
    frame: u64,

    // Local player reading & send cadence
    local_reader: LocalPlayerReader,
    /// Our own ped (for "who damaged this copy" checks).
    local_entity: u64,
    /// Real shots fired by the local player, for the wire `shots` counter (0.10.0).
    local_shots: crate::sync::players::track::LocalShotCounter,
    /// Weapons we carry, last sent as `Loadout`, and when we last looked / sent (0.10.0).
    loadout: LocalLoadout,
    /// New weapon objects on the ground near us (real drops, 0.15.0).
    drop_scan: DropScan,
    /// What each remote player carries, given to their copy one weapon per tick.
    remote_loadouts: HashMap<u16, RemoteLoadout>,
    local_model_hash: u64,
    local_pos: [f32; 3],
    send_cadence: SendCadence,
    last_local_jump_flags: Option<LocalJumpFlagsSnapshot>,
    local_looks: LocalLooksTracker,
    /// Base-body parts left out of the last local looks reading (to log their changes).
    local_base_not_sent: Vec<(u32, u32)>,
    // Local player networked pose capture & sparse encoder
    local_pose_cache: Option<SkeletonCache>,
    local_pose_bone_set: Option<Part0BoneSet>,
    local_pose_obj_scratch: Vec<BoneTransform>,
    local_pose_valid_scratch: Vec<bool>,
    /// Our skeleton's rig (skeleton, shared bones, print, parents) for the pose we send (0.21.0).
    local_pose_rig: Option<(u64, usize, u32, Vec<Option<usize>>)>,
    local_pose_places: LocalPlaces,
    /// The skeleton-build hooks ([`crate::pose::frame`]): tried once, the answer kept.
    frame_hooks: Option<Result<String, String>>,
    pose_sender: PoseSender,

    // Remote players, async model book, per-frame order budget, looks queue, and pools
    remotes: HashMap<u16, RemotePlayer>,
    roster_names: HashMap<u16, String>,
    /// PvP hits, deaths and kill counter (pure logic; fed from this module's game reads).
    combat: crate::sync::combat::CombatState,
    /// Our `FriendId` went out this session.
    friend_id_sent: bool,
    /// 0.26.0: our player keeps its seat (no automatic slide into the driver's seat).
    seat_flag: layer::LocalSeatFlag,
    /// 0.26.0: the car we told its driver we pull them out of (sent once per entry).
    jack_sent: Option<u32>,
    /// 0.26.0: our own action counts and when they were last sent.
    local_actions: layer::ActionCounter,
    actions_sent: Option<([u8; vicelink_mp_proto::layer::action::COUNT], Instant)>,
    /// 0.26.0: a player pulls us out of our seat: (them, car, when it came).
    jacked_by: Option<(u16, u32, Instant)>,
    /// Our camera as last told to the server ([`caps::CAMERA_POS`]): where, and when.
    cam_sent: Option<(Option<[f32; 3]>, Instant)>,
    /// Last logged description of our own outgoing state (`[local]` lines on change).
    last_logged_local_state: Option<String>,
    /// Co-op log: when our own state was last written there.
    coop_local_at: Option<Instant>,
    /// Our state is held while stepping between bodies (see `character::between_bodies`).
    holding_between_bodies: bool,
    /// Cached `PedLooks` received before a peer's first `PlayerState` creates its `RemotePlayer`.
    pending_looks: HashMap<u16, PedLooksState>,
    /// Cached `PlayerPose` received before a peer's first `PlayerState` creates its `RemotePlayer`.
    pending_poses: HashMap<u16, (u32, PlayerPoseMsg, Instant)>,
    pending_despawns: Vec<PendingDespawn>,
    models: ModelRequestBook,
    looks_queue: MetaPedItemQueue,
    missing_rva_log: MissingRvaLogOnce,
    order_budget: PedOrderBudget,
    pools: WorldPools,
    // Shared lazy pose-hook engine (acquired only when the first pose-driven copy appears)
    pose_engine: Option<Arc<PoseHookEngine>>,
    pose_engine_hook_attempted: bool,
    sampled_pose_scratch: SampledPose,

    // Game-thread context cached on first live tick so `on_session_end` can despawn cleanly.
    game_thread_id: Option<ThreadId>,
    cached_title_base: u64,
    cached_rvas: Option<RvaTable>,

    // Per-5-second diagnostics
    diag: PlayerSyncDiag,
    last_flushed_diag: PlayerSyncDiag,
    diag_window_start: Option<Instant>,
}

impl PlayerSyncModule {
    pub fn new(logger: Option<LogHandle>) -> Self {
        Self {
            logger,
            session_active: false,
            local_player_id: 0,
            negotiated_caps: 0,
            session_epoch: Instant::now(),
            last_tick_now: None,
            last_frame_gap: Duration::ZERO,
            local_smooth: smooth::LocalSmooth::default(),
            frame: 0,
            local_reader: LocalPlayerReader::new(),
            local_entity: 0,
            local_shots: Default::default(),
            loadout: LocalLoadout::default(),
            drop_scan: DropScan::default(),
            remote_loadouts: HashMap::new(),
            local_model_hash: 0,
            local_pos: [0.0; 3],
            send_cadence: SendCadence::new(DEFAULT_PLAYER_TICK_HZ),
            last_local_jump_flags: None,
            local_looks: LocalLooksTracker::default(),
            local_base_not_sent: Vec::new(),
            local_pose_cache: None,
            local_pose_bone_set: None,
            local_pose_rig: None,
            local_pose_places: LocalPlaces::default(),
            frame_hooks: None,
            local_pose_obj_scratch: Vec::new(),
            local_pose_valid_scratch: Vec::new(),
            pose_sender: PoseSender::new(),
            remotes: HashMap::new(),
            roster_names: HashMap::new(),
            combat: crate::sync::combat::CombatState::default(),
            friend_id_sent: false,
            seat_flag: layer::LocalSeatFlag::default(),
            jack_sent: None,
            local_actions: layer::ActionCounter::default(),
            actions_sent: None,
            jacked_by: None,
            cam_sent: None,
            last_logged_local_state: None,
            coop_local_at: None,
            holding_between_bodies: false,
            pending_looks: HashMap::new(),
            pending_poses: HashMap::new(),
            pending_despawns: Vec::new(),
            models: ModelRequestBook::default(),
            looks_queue: MetaPedItemQueue::default(),
            missing_rva_log: MissingRvaLogOnce::new(),
            order_budget: PedOrderBudget::default(),
            pools: WorldPools::new(),
            pose_engine: None,
            pose_engine_hook_attempted: false,
            sampled_pose_scratch: SampledPose::default(),
            game_thread_id: None,
            cached_title_base: 0,
            cached_rvas: None,
            diag: PlayerSyncDiag::default(),
            last_flushed_diag: PlayerSyncDiag::default(),
            diag_window_start: None,
        }
    }

    /// Number of currently tracked remote players.
    #[inline]
    pub fn remote_player_count(&self) -> usize {
        self.remotes.len()
    }

    /// Number of remote players currently holding a live spawned copy handle.
    pub fn live_copy_count(&self) -> usize {
        self.remotes
            .values()
            .filter(|r| matches!(r.copy, CopySlot::Live(ref h) if h.is_valid()))
            .count()
    }

    /// Returns the newest accepted raw [`PlayerState`] for `player_id`, if any.
    pub fn remote_latest_state(&self, player_id: u16) -> Option<PlayerState> {
        self.remotes
            .get(&player_id)
            .and_then(|r| r.track.latest().copied())
    }

    /// Returns the most recently sampled interpolated target for `player_id` (updated in `on_tick`).
    pub fn remote_sampled_target(&self, player_id: u16) -> Option<SampledPlayerState> {
        self.remotes.get(&player_id).and_then(|r| r.last_sampled)
    }

    /// Returns the latest received [`PedLooksState`] for `player_id`, if any.
    pub fn remote_looks(&self, player_id: u16) -> Option<&PedLooksState> {
        self.remotes
            .get(&player_id)
            .and_then(|r| r.looks.desired())
            .or_else(|| self.pending_looks.get(&player_id))
    }

    /// Returns the current [`PoseMode`] of `player_id`, if tracked.
    pub fn remote_pose_mode(&self, player_id: u16) -> Option<PoseMode> {
        self.remotes.get(&player_id).map(|r| r.pose.mode.mode())
    }

    /// Returns the current pose blend weight (`0.0..=1.0`) of `player_id`, if tracked.
    pub fn remote_pose_blend_weight(&self, player_id: u16) -> Option<f32> {
        self.remotes
            .get(&player_id)
            .map(|r| r.pose.mode.blend_weight())
    }

    /// Returns the active [`PoseHookEngine`] copy slot allocated to `player_id`, if any.
    pub fn remote_pose_slot(&self, player_id: u16) -> Option<usize> {
        self.remotes.get(&player_id).and_then(|r| r.pose.slot)
    }

    /// Number of remote copies currently driven by networked pose sync (`PoseDriven` or
    /// `BlendingOut`).
    pub fn active_pose_driven_copies(&self) -> u32 {
        self.remotes
            .values()
            .filter(|r| r.pose.mode.mode() != PoseMode::TaskOnly && r.pose.mode.blend_weight() > 0.0)
            .count() as u32
    }

    /// Returns `true` when this module has attached to a [`PoseHookEngine`] (i.e. hooks were
    /// lazily installed for at least one pose-driven copy, or a test engine was injected).
    #[inline]
    pub fn pose_engine_attached(&self) -> bool {
        self.pose_engine.is_some()
    }

    /// Injects an isolated [`PoseHookEngine`] for headless unit tests without installing
    /// process-wide `HookHub` stubs.
    pub fn set_test_pose_engine(&mut self, engine: Arc<PoseHookEngine>) {
        self.pose_engine = Some(engine);
        self.pose_engine_hook_attempted = true;
    }

    /// Current active 5-second window counters.
    #[inline]
    pub const fn diag(&self) -> PlayerSyncDiag {
        self.diag
    }

    /// Counters from the most recently flushed 5-second profiler window.
    #[inline]
    pub const fn last_flushed_diag(&self) -> PlayerSyncDiag {
        self.last_flushed_diag
    }

    #[inline]
    fn current_rx_time(&self) -> Instant {
        let wall = Instant::now();
        self.last_tick_now.map_or(wall, |t| t.max(wall))
    }

    #[inline]
    fn local_ms_of(&self, now: Instant) -> f64 {
        now.saturating_duration_since(self.session_epoch)
            .as_secs_f64()
            * 1000.0
    }

    /// One failed spawn try of `player_id`'s copy; cancels it when the bound is reached.
    fn note_spawn_failure(&mut self, ctx: &TickCtx<'_>, player_id: u16, model: u64, err: SpawnError) {
        let Some(remote) = self.remotes.get_mut(&player_id) else { return };
        let CopySlot::PendingSpawn { ref mut attempts, .. } = remote.copy else { return };
        let Some(why) = spawn_give_up_reason(attempts, err, ctx.now) else { return };
        remote.copy = CopySlot::GaveUp { at: ctx.now, model };
        copy_given_up(ctx.logger.or(self.logger.as_ref()), remote, player_id, &why, ctx.now);
    }

    fn log_info(&self, ctx_logger: Option<&LogHandle>, msg: impl Into<String>) {
        if let Some(log) = ctx_logger.or(self.logger.as_ref()) {
            log.info(msg);
        }
    }

    fn player_display_name(&self, player_id: u16) -> String {
        self.roster_names
            .get(&player_id)
            .cloned()
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| format!("Player #{player_id}"))
    }

    fn remove_remote_player(&mut self, player_id: u16, reason: &'static str, ctx_logger: Option<&LogHandle>) {
        crate::economy::on_remote_left(player_id);
        with_world(|w| {
            w.player_copies.remove(&player_id);
            w.player_copy_handles.remove(&player_id);
            w.player_positions.remove(&player_id);
        });
        self.pending_looks.remove(&player_id);
        self.pending_poses.remove(&player_id);
        let Some(mut remote) = self.remotes.remove(&player_id) else {
            return;
        };
        // Unregister any active `PoseHookEngine` slot (blocking until `in_flight == 0`) BEFORE
        // the copy ped can be queued for despawn.
        let entity = remote.live_entity();
        remote.pose.unregister_and_invalidate(
            self.pose_engine.as_deref(),
            entity,
            remote.hidden_for_vehicle,
            None,
            None,
            false,
        );
        if entity != 0 {
            self.looks_queue.cancel_ped(entity);
        }
        let copy = match remote.copy {
            CopySlot::Live(h) => Some(h),
            CopySlot::PendingSpawn { .. } | CopySlot::GaveUp { .. } => None,
        };
        self.diag.despawns = self.diag.despawns.saturating_add(1);
        self.log_info(
            ctx_logger,
            format!(
                "[players] despawned copy {entity:#x} for '{}' (#{player_id}) ({reason})",
                remote.name
            ),
        );
        self.pending_despawns.push(PendingDespawn {
            player_id,
            name: remote.name,
            copy,
            exclusive_driver_veh: remote.exclusive_driver_veh,
            reason,
            not_before: None,
        });
    }

    fn drain_pending_despawns(
        &mut self,
        gt: &GameThread,
        base: u64,
        rvas: &RvaTable,
        ctx_logger: Option<&LogHandle>,
        now: Option<Instant>,
    ) {
        if self.pending_despawns.is_empty() {
            return;
        }
        let ped_slab = self.pools.peds.as_ref().map(|p| &p.slab);
        let veh_slab = self.pools.vehicles.as_ref().map(|v| &v.slab);
        let ped_ctx = PedContext::new(base, rvas, ped_slab, veh_slab);
        let items = std::mem::take(&mut self.pending_despawns);
        // `now = None` (session end) deletes everything, kept bodies too.
        let (later, items): (Vec<_>, Vec<_>) =
            items.into_iter().partition(|i| matches!((now, i.not_before), (Some(n), Some(t)) if n < t));
        self.pending_despawns = later;
        for mut item in items {
            if item.exclusive_driver_veh != 0 && is_vehicle_live(veh_slab, item.exclusive_driver_veh)
            {
                let _ = clear_vehicle_exclusive_drivers(
                    gt,
                    base,
                    rvas,
                    veh_slab,
                    item.exclusive_driver_veh,
                );
            }
            if let Some(ref mut handle) = item.copy {
                let outcome = despawn_player_copy(gt, &ped_ctx, handle);
                self.log_info(
                    ctx_logger,
                    format!(
                        "[players] finished ped despawn for '{}' (#{}): {outcome:?} ({})",
                        item.name, item.player_id, item.reason
                    ),
                );
            }
        }
    }

    fn flush_diag_if_due(&mut self, now: Instant, ctx_logger: Option<&LogHandle>) {
        let learned = crate::pose::frame::take_learned();
        if !learned.is_empty() {
            let saved = crate::pose::frame::save_rigs();
            if let Some(log) = ctx_logger.or(self.logger.as_ref()) {
                for line in learned {
                    log.info(line);
                }
                match saved {
                    Ok(()) => log.info("[pose] learned rigs saved for the next game".to_string()),
                    Err(e) => log.warn(format!("[pose] learned rigs not saved: {e}")),
                }
            }
        }
        if let Some(line) = self.local_smooth.line_due(now)
            && let Some(log) = ctx_logger.or(self.logger.as_ref())
        {
            log.info(line);
        }
        for (id, r) in &mut self.remotes {
            if let Some(line) = r.smooth.line_due(now, || format!("'{}' (#{id})", r.name), r.track.stats())
                && let Some(log) = ctx_logger.or(self.logger.as_ref())
            {
                log.info(line);
            }
        }
        let start = *self.diag_window_start.get_or_insert(now);
        if now.saturating_duration_since(start) < DIAG_FLUSH_INTERVAL {
            return;
        }
        let line = self.diag.format_profile_line(
            &format_local_hms(),
            self.remotes.len(),
            self.live_copy_count(),
        );
        if let Some(log) = ctx_logger.or(self.logger.as_ref()) {
            log.profile(line);
        }
        self.last_flushed_diag = self.diag;
        self.diag = PlayerSyncDiag::default();
        self.diag_window_start = Some(now);
    }
}

/// The entity a remote player's `vehicle_net_id` refers to in our game: a vehicle copy, or our
/// own vehicle when the remote is a passenger in the car we are driving (our car has no copy
/// here, so without this their passenger copy could never be seated and stayed hidden).
fn resolve_seat_vehicle(w: &crate::sync::world::SyncWorld, net_id: u32) -> Option<u64> {
    if net_id == 0 {
        return None;
    }
    w.vehicle_entity(net_id).or_else(|| {
        (w.local_vehicle.map(|(id, _)| id) == Some(net_id) && w.local_vehicle_entity != 0)
            .then_some(w.local_vehicle_entity)
    })
}

/// Attack held with a gun in hand = shooting (aimed, hip fire or drive-by), even when the game's own
/// shooting reads stay false (1.0.2 tests: they never fired). Sets BOTH the discrete flag (local
/// combat) and `flags`, the field `to_wire_state` sends (0.3.0 set only the first: no remote shots).
fn mark_local_shooting(local: &mut vicelink_game::ped::LocalPedState, attack: bool) {
    // 0.22.0: rockets too (each one counted from the clip, then fired from our copy elsewhere).
    // Thrown weapons stay out: they have no clip to count from.
    let launcher = crate::weapons::class_of(local.weapon_hash) == Some(crate::weapons::WeaponClass::Launcher);
    if attack && (crate::weapons::fires_bullets(local.weapon_hash) || launcher) {
        local.discrete_flags.set(DiscreteFlags::SHOOTING, true);
        local.flags |= ped_flag::SHOOTING;
    }
}

/// The bones we send (0.21.0): the rig's print as the set's name, then once the game has shown
/// which bones its animations move, those (roots 0..3 always). Before that, `fallback`.
fn local_pose_bone_set(print: u32, bones: &crate::pose::frame::Bones, fallback: &[u16]) -> Part0BoneSet {
    let bone_indices = if bones.known() {
        // shortcut: over the packet cap the lowest indices win, not SixM's reach ranking; a
        // person's ~80 animated bones are well under the 186 cap.
        (0..bones.shared().min(usize::from(u16::MAX)))
            .filter(|&i| i < 4 || bones.animated(i))
            .take(vicelink_mp_proto::MAX_BONES_PER_PACKET)
            .map(|i| i as u16)
            .collect()
    } else {
        fallback.to_vec()
    };
    // 0 and 1 are reserved (no set, the cross-model palette).
    Part0BoneSet { bone_set_id: print.max(2), bone_indices }
}

/// Metres between a ped's weapon object and its weapon hand point (`PH_R_Hand`), in the world.
/// For the log only (0.21.0): ours is the baseline, a copy's shows whether the gun follows its
/// posed hand. `None` without a weapon object or a readable hand.
fn gun_hand_gap(gt: &GameThread, base: u64, rvas: &vicelink_game::rva::RvaTable, entity: u64, cache: &SkeletonCache) -> Option<f32> {
    let ctx = PedContext::new(base, rvas, None, None);
    let gun = vicelink_game::ped::read_ped_weapon_entity_pos(gt, &ctx, entity)?;
    let hand = u16::try_from(*cache.bind.palette_bone_idx.get(29)?).ok()?;
    let (mut obj, mut valid) = (Vec::new(), Vec::new());
    if read_selected_object_transforms(&cache.header, &[hand], &mut obj, &mut valid) == 0 {
        return None;
    }
    let p = obj.get(usize::from(hand))?.pos;
    let tf = read_matrix_veh(entity as usize, rvas)?;
    let world: [f32; 3] = std::array::from_fn(|k| tf.pos[k] + tf.right[k] * p[0] + tf.forward[k] * p[1] + tf.up[k] * p[2]);
    Some(dist_3d(world, gun))
}

#[cfg(test)]
mod shooting_wire_tests {
    use super::*;

    #[test]
    fn attack_with_gun_reaches_the_wire() {
        let mut local = vicelink_game::ped::LocalPedState { weapon_hash: 0x362c337e, ..Default::default() };
        mark_local_shooting(&mut local, true);
        assert_ne!(local.to_wire_state(0).flags & vicelink_mp_proto::player::pflag::SHOOTING, 0);
    }

    #[test]
    fn melee_or_no_attack_is_not_a_shot() {
        let mut knife = vicelink_game::ped::LocalPedState { weapon_hash: 0xed6e6008, ..Default::default() };
        mark_local_shooting(&mut knife, true);
        let mut idle = vicelink_game::ped::LocalPedState { weapon_hash: 0x362c337e, ..Default::default() };
        mark_local_shooting(&mut idle, false);
        for s in [knife, idle] {
            assert_eq!(s.to_wire_state(0).flags & vicelink_mp_proto::player::pflag::SHOOTING, 0);
        }
    }
}

#[cfg(test)]
mod seat_vehicle_tests {
    use super::resolve_seat_vehicle;
    use crate::sync::world::{SyncWorld, VehicleCopy};

    #[test]
    fn passenger_in_our_car_resolves_to_our_vehicle() {
        let mut w = SyncWorld::default();
        w.local_vehicle = Some((0x10001, 0));
        w.local_vehicle_entity = 0x2000_0100;
        w.vehicle_copies.insert(0x20001, VehicleCopy { entity: 0x2000_0200, owner_id: 2, model: 1 });
        assert_eq!(resolve_seat_vehicle(&w, 0x10001), Some(0x2000_0100), "our own car");
        assert_eq!(resolve_seat_vehicle(&w, 0x20001), Some(0x2000_0200), "a remote car copy");
        assert_eq!(resolve_seat_vehicle(&w, 0x30001), None, "unknown car");
        assert_eq!(resolve_seat_vehicle(&w, 0), None, "on foot");
        w.local_vehicle_entity = 0;
        assert_eq!(resolve_seat_vehicle(&w, 0x10001), None, "no entity known yet");
    }
}

impl SyncModule for PlayerSyncModule {
    fn name(&self) -> &'static str {
        "players"
    }

    fn attach_logger(&mut self, logger: LogHandle) {
        self.logger = Some(logger);
    }

    fn on_session_start(&mut self, info: &SessionStartInfo) {
        let now = Instant::now();
        self.session_active = true;
        self.local_player_id = info.local_player_id;
        self.negotiated_caps = info.negotiated_caps;
        self.cam_sent = None;
        self.combat.reset(info.local_player_id);
        crate::sync::combat::set_session_pvp(false);
        crate::sync::combat::forget_remote_health(None);
        crate::friends::clear_player_ids();
        self.friend_id_sent = false;
        self.loadout = LocalLoadout::default();
        self.drop_scan = DropScan::default();
        self.remote_loadouts.clear();
        self.session_epoch = now;
        self.last_tick_now = Some(now);
        self.last_frame_gap = Duration::ZERO;
        self.local_smooth = smooth::LocalSmooth::default();
        self.frame = 0;
        self.local_reader.invalidate();
        self.send_cadence.reset(info.player_tick_hz);
        self.last_local_jump_flags = None;
        self.local_looks.reset();
        self.local_base_not_sent.clear();
        self.local_pose_cache = None;
        self.local_pose_bone_set = None;
        self.local_pose_rig = None;
        self.local_pose_places = LocalPlaces::default();
        self.pose_sender.reset();
        let old_ids: Vec<u16> = self.remotes.keys().copied().collect();
        for id in old_ids {
            if let Some(mut r) = self.remotes.remove(&id) {
                let ent = r.live_entity();
                r.pose.unregister_and_invalidate(
                    self.pose_engine.as_deref(),
                    ent,
                    r.hidden_for_vehicle,
                    None,
                    None,
                    false,
                );
            }
        }
        self.roster_names.clear();
        self.pending_looks.clear();
        self.pending_poses.clear();
        self.pending_despawns.clear();
        self.looks_queue.clear();
        self.pose_engine_hook_attempted = false;
        self.diag = PlayerSyncDiag::default();
        self.last_flushed_diag = PlayerSyncDiag::default();
        self.diag_window_start = Some(now);
        with_world(|w| {
            w.player_copies.clear();
            w.player_copy_handles.clear();
            w.player_positions.clear();
        });
        self.log_info(
            None,
            format!(
                "[players] session started (local_id={}, tick_hz={})",
                info.local_player_id, info.player_tick_hz
            ),
        );
    }

    fn on_session_end(&mut self, reason: &str) {
        // Bones seen since a rig became known (new animations) are kept too.
        if let Err(e) = crate::pose::frame::save_rigs()
            && let Some(log) = self.logger.as_ref()
        {
            log.warn(format!("[pose] learned rigs not saved: {e}"));
        }
        clear_remote_diagnostics();
        leave_race_hold();
        self.combat.reset(0);
        crate::sync::combat::set_session_pvp(false);
        crate::sync::combat::forget_remote_health(None);
        crate::friends::clear_player_ids();
        self.friend_id_sent = false;
        self.loadout = LocalLoadout::default();
        self.drop_scan = DropScan::default();
        self.remote_loadouts.clear();
        if !self.session_active && self.remotes.is_empty() && self.pending_despawns.is_empty() {
            with_world(|w| {
                w.player_copies.clear();
            w.player_copy_handles.clear();
                w.player_positions.clear();
            });
            return;
        }
        self.session_active = false;
        self.local_reader.invalidate();

        let ids: Vec<u16> = self.remotes.keys().copied().collect();
        for id in ids {
            self.remove_remote_player(id, "session ended", None);
        }
        with_world(|w| {
            w.player_copies.clear();
            w.player_copy_handles.clear();
            w.player_positions.clear();
        });

        // If we are on the same game thread that ran `on_tick`, tear down live engine entities
        // and streaming requests immediately so nothing lingers in single-player.
        let on_game_thread = self.game_thread_id == Some(std::thread::current().id())
            && self.cached_title_base != 0;
        if on_game_thread
            && let Some(rvas) = self.cached_rvas.clone()
        {
            let base = self.cached_title_base;
            // SAFETY: `self.game_thread_id` was recorded inside `on_tick` with `game: Some(&GameThread)`
            // and matches the current thread (`SessionDriver` is single-owner on `MainTick`).
            let gt = unsafe { GameThread::assert_current_thread() };
            self.pools.refresh_frame(base, &rvas);
            self.drain_pending_despawns(&gt, base, &rvas, None, None);
            let ped_slab = self.pools.peds.as_ref().map(|p| &p.slab);
            let veh_slab = self.pools.vehicles.as_ref().map(|v| &v.slab);
            let ped_ctx = PedContext::new(base, &rvas, ped_slab, veh_slab);
            let _ = release_all_model_requests(&gt, &ped_ctx, &mut self.models);
        } else {
            self.pending_despawns.clear();
        }

        self.roster_names.clear();
        self.pending_looks.clear();
        self.pending_poses.clear();
        self.looks_queue.clear();
        self.local_looks.reset();
        self.local_base_not_sent.clear();
        self.local_pose_cache = None;
        self.local_pose_bone_set = None;
        self.local_pose_rig = None;
        self.local_pose_places = LocalPlaces::default();
        self.pose_sender.reset();
        self.pose_engine = None;
        self.pose_engine_hook_attempted = false;
        self.local_player_id = 0;
        self.negotiated_caps = 0;
        self.last_tick_now = None;
        self.last_local_jump_flags = None;
        self.log_info(None, format!("[players] session ended: {reason}"));
    }

    fn on_roster_change(&mut self, change: &RosterChange, roster: &[RosterPlayer]) {
        for p in roster {
            if p.id != 0 {
                self.roster_names.insert(p.id, p.name.clone());
                if let Some(remote) = self.remotes.get_mut(&p.id)
                    && !p.name.is_empty()
                {
                    remote.name = p.name.clone();
                }
            }
        }
        match change {
            RosterChange::Joined { player_id, name } => {
                // A newcomer needs our loadout too.
                self.loadout.sent_at = None;
                if *player_id != 0 {
                    self.roster_names.insert(*player_id, name.clone());
                    if let Some(remote) = self.remotes.get_mut(player_id)
                        && !name.is_empty()
                    {
                        remote.name = name.clone();
                    }
                    if *player_id != self.local_player_id
                        && (self.negotiated_caps & caps::PED_LOOKS) != 0
                    {
                        let rx_at = self.current_rx_time();
                        self.local_looks.on_newcomer_joined(rx_at);
                    }
                    if *player_id != self.local_player_id {
                        self.combat.resend_health_for_newcomer();
                    }
                }
            }
            RosterChange::Left {
                player_id, reason, ..
            } => {
                self.roster_names.remove(player_id);
                self.combat.forget_player(*player_id);
                crate::sync::combat::forget_remote_health(Some(*player_id));
                crate::friends::forget_player(*player_id);
                let label = match reason {
                    vicelink_mp_proto::ByeReason::Timeout => "roster timeout",
                    vicelink_mp_proto::ByeReason::Kicked => "player kicked",
                    _ => "player left",
                };
                self.remove_remote_player(*player_id, label, None);
            }
            RosterChange::Hidden { player_id } => {
                crate::sync::combat::forget_remote_health(Some(*player_id));
                self.remove_remote_player(*player_id, "went to a race (another zone)", None);
            }
            RosterChange::Shown { player_id, .. } => {
                // Their looks come again from the server; ours go to them as to a newcomer.
                if *player_id != self.local_player_id && (self.negotiated_caps & caps::PED_LOOKS) != 0 {
                    let rx_at = self.current_rx_time();
                    self.local_looks.on_newcomer_joined(rx_at);
                    self.combat.resend_health_for_newcomer();
                }
            }
            RosterChange::Synced => {}
        }
    }

    // 0.5.0: kill notices are notifications and the death screen now, not top-left text.

    fn on_message(&mut self, msg: &InboundMsg) {
        if !self.session_active {
            return;
        }
        match msg {
            InboundMsg::ReliableEvent(ev) => {
                let now = self.current_rx_time();
                if let Some(vicelink_mp_proto::layer::LayerEvent::Actions { counts }) = vicelink_mp_proto::layer::LayerEvent::from_payload(&ev.payload) {
                    if let Some(r) = self.remotes.get_mut(&ev.sender_id) {
                        let seen = r.actions_seen.counts;
                        if let Some((before, seen_before)) = r.actions_report {
                            let missed = layer::missed_actions(counts, before, seen, seen_before);
                            if missed.iter().any(|&m| m > 0)
                                && let Some(log) = self.logger.as_ref()
                            {
                                let what: Vec<String> = missed.iter().enumerate().filter(|(_, m)| **m > 0).map(|(i, m)| format!("{m} {}", vicelink_mp_proto::layer::action::NAMES[i])).collect();
                                log.info(format!("[actions] '{}' (#{}): {} not seen in their states (lost packets; the body still showed them)", r.name, ev.sender_id, what.join(", ")));
                            }
                        }
                        r.actions_report = Some((counts, seen));
                    }
                    return;
                }
                if let Some(vicelink_mp_proto::layer::LayerEvent::Jack { net_id, seat }) = vicelink_mp_proto::layer::LayerEvent::from_payload(&ev.payload) {
                    // Only a player we see getting into that very car, and only if we sit in that seat.
                    let entering = self.remotes.get(&ev.sender_id).and_then(|r| r.last_sampled.as_ref()).is_some_and(|s| {
                        s.state.state_id == PlayerDiscreteState::EnteringVehicle && s.state.vehicle_net_id == net_id
                    });
                    if entering && with_world(|w| w.local_vehicle) == Some((net_id, seat)) {
                        self.jacked_by = Some((ev.sender_id, net_id, now));
                    } else if let Some(log) = self.logger.as_ref() {
                        log.info(format!("[jack] #{} says they pull us out of seat {seat} of {net_id:#x}: not so here (they are not getting in, or we are not there)", ev.sender_id));
                    }
                    return;
                }
                match ev.payload {
                    EventPayload::FriendId { id } => {
                        let name = self.roster_names.get(&ev.sender_id).cloned().unwrap_or_default();
                        if crate::friends::note_player_id(ev.sender_id, &name, id) {
                            let line = format!("{} (friend) is here", crate::friends::code_of(&name, id));
                            crate::chat::push_line("Friends", &line, now);
                            crate::toasts::push(crate::toasts::ToastKind::Friend, line.clone(), now);
                            let _ = crate::sound::play(crate::sound::Cue::Friend);
                        }
                        return;
                    }
                    EventPayload::Health { hp, max, armor } => {
                        crate::sync::combat::set_remote_health(ev.sender_id, hp, max, armor);
                        return;
                    }
                    EventPayload::WeaponMods { weapon, ref keys } => {
                        crate::economy::on_remote_mods(ev.sender_id, weapon, keys.clone());
                        return;
                    }
                    EventPayload::Loadout { ref weapons } => {
                        let l = self.remote_loadouts.entry(ev.sender_id).or_default();
                        if l.weapons != *weapons {
                            // What the player no longer carries leaves their copy too.
                            let gone: Vec<u32> = l.given.iter().copied().filter(|w| !weapons.contains(w)).collect();
                            l.taken.extend(gone);
                            l.weapons = weapons.clone();
                            l.given.retain(|w| weapons.contains(w));
                        }
                        return;
                    }
                    EventPayload::PlayerHit { victim_id, damage, weapon_hash, bone } => {
                        let pvp = crate::sync::combat::pvp_with(ev.sender_id);
                        // Rockets and grenades are not shown on our side yet (0.21.0 log, to size
                        // the projectile and explosion sync): a hit from one says so.
                        if victim_id == self.local_player_id
                            && matches!(crate::weapons::class_of(weapon_hash), Some(crate::weapons::WeaponClass::Launcher | crate::weapons::WeaponClass::Thrown))
                        {
                            log_line(self.logger.as_ref(), format!(
                                "[projectile] player #{} hit us for {damage} with {:#x} ({}); its rocket/grenade and explosion were not shown here (not synced yet)",
                                ev.sender_id,
                                weapon_hash,
                                crate::weapons::class_of(weapon_hash).map_or("?", |c| c.label())
                            ));
                        }
                        self.combat.on_hit(ev.sender_id, victim_id, damage, weapon_hash, bone, now, pvp);
                        return;
                    }
                    // A person in our zone owner's game hit us (0.18.0; the server checked we follow them).
                    EventPayload::NpcHitPlayer { victim_id, damage, weapon_hash } => {
                        if victim_id == self.local_player_id {
                            self.combat.on_hit(0, victim_id, damage, weapon_hash, 0, now, true);
                            log_line(self.logger.as_ref(), format!("[combat] a person in player #{}'s zone hit you for {damage}", ev.sender_id));
                        }
                        return;
                    }
                    EventPayload::Death { killer_id, weapon_hash, .. } => {
                        let names = &self.roster_names;
                        let name = |id: u16| {
                            names.get(&id).cloned().unwrap_or_else(|| format!("Player {id}"))
                        };
                        if killer_id != 0 && killer_id == self.local_player_id && ev.sender_id != self.local_player_id {
                            crate::stats::on_kill();
                        }
                        let before = self.combat.notice(now).map(str::to_owned);
                        crate::tdm::on_death(ev.sender_id, killer_id, now);
                        if let Some(line) = self.combat.on_remote_death(ev.sender_id, killer_id, weapon_hash, now, name) {
                            crate::chat::push_line("PvP", &line, now);
                        }
                        // "You killed X  2 - 0" as a notification (the combat notice changed). Not
                        // in a 1v1 against them: its own score bar and callout say it (0.24.0: the
                        // two different counts read as a wrong score).
                        if crate::duel::opponent() != Some(ev.sender_id)
                            && !crate::tdm::playing()
                            && let Some(text) = self.combat.notice(now).filter(|t| Some(*t) != before.as_deref())
                        {
                            crate::toasts::push(crate::toasts::ToastKind::Kill, text, now);
                        }
                        return;
                    }
                    _ => {}
                }
                if let EventPayload::PedLooks(looks) = &ev.payload {
                    let sender_id = ev.sender_id;
                    if sender_id == 0 || sender_id == self.local_player_id {
                        return;
                    }
                    if let Some(remote) = self.remotes.get_mut(&sender_id) {
                        let _ = remote.looks.on_received(looks.clone());
                    } else {
                        let should_store = self
                            .pending_looks
                            .get(&sender_id)
                            .is_none_or(|prev| looks.version >= prev.version);
                        if should_store {
                            self.pending_looks.insert(sender_id, looks.clone());
                        }
                    }
                }
                return;
            }
            InboundMsg::PlayerPose {
                timestamp_ms,
                msg,
                ..
            } => {
                if !live_pose_sync()
                    || (self.negotiated_caps & caps::PED_POSE) == 0
                    || msg.player_id == 0
                    || msg.player_id == self.local_player_id
                {
                    return;
                }
                let rx_at = self.current_rx_time();
                let player_id = msg.player_id;
                if let Some(remote) = self.remotes.get_mut(&player_id) {
                    let anchor = remote.track.timestamp_anchor();
                    if remote.pose.track.push(*timestamp_ms, msg, rx_at, anchor)
                        == PosePushOutcome::Added
                    {
                        self.diag.poses_in = self.diag.poses_in.saturating_add(1);
                    }
                } else {
                    self.pending_poses
                        .insert(player_id, (*timestamp_ms, msg.clone(), rx_at));
                }
                return;
            }
            InboundMsg::PlayerState { .. } => {}
            _ => return,
        }
        let InboundMsg::PlayerState {
            seq,
            timestamp_ms,
            msg,
        } = msg
        else {
            return;
        };
        if msg.player_id == 0
            || msg.player_id == self.local_player_id
            || !msg.state.is_valid()
        {
            return;
        }

        let rx_at = self.current_rx_time();
        let local_now_ms = self.local_ms_of(rx_at);
        let player_id = msg.player_id;
        let is_new = !self.remotes.contains_key(&player_id);
        let display_name = if is_new {
            Some(self.player_display_name(player_id))
        } else {
            None
        };
        let cached_looks = if is_new {
            self.pending_looks.remove(&player_id)
        } else {
            None
        };
        let cached_pose = if is_new {
            self.pending_poses.remove(&player_id)
        } else {
            None
        };

        let remote = self.remotes.entry(player_id).or_insert_with(|| {
            let mut r = RemotePlayer::new(
                display_name.unwrap_or_else(|| format!("Player #{player_id}")),
                rx_at,
            );
            if let Some(looks) = cached_looks {
                let _ = r.looks.on_received(looks);
            }
            r
        });
        remote.actions_seen.step(&msg.state);

        // What explains a long gap before this state (checked before it changes the paused flag).
        let our_stand = self.last_tick_now.map_or(Duration::ZERO, |t| rx_at.saturating_duration_since(t)).max(self.last_frame_gap);
        let gap_cause = if our_stand > smooth::STUTTER_GAP {
            smooth::GapCause::OurGameStood
        } else if crate::coop::player_paused(player_id) || msg.state.flags & pflag::PAUSED != 0 {
            smooth::GapCause::TheyPaused
        } else if self.local_pos != [0.0; 3]
            && vicelink_mp_proto::vec3_len(std::array::from_fn(|i| self.local_pos[i] - msg.state.pos[i])) > smooth::FULL_RATE_M
        {
            smooth::GapCause::FarAway
        } else {
            smooth::GapCause::Unexplained
        };
        match remote
            .track
            .push(*seq, *timestamp_ms, msg.state, local_now_ms, rx_at)
        {
            PushOutcome::Added | PushOutcome::Jumped => {
                self.diag.states_in = self.diag.states_in.saturating_add(1);
                remote.smooth.on_state(rx_at, remote.track.sender_mode(), gap_cause);
                let paused = msg.state.flags & pflag::PAUSED != 0;
                if paused != crate::coop::player_paused(player_id)
                    && let Some(log) = self.logger.as_ref()
                {
                    log.info(format!("[pause] '{}' (#{player_id}): {}", remote.name, if paused { "their game is paused" } else { "their game is back" }));
                }
                crate::coop::set_player_paused(player_id, paused);
                let desc = describe_player_state(&msg.state);
                if remote.last_logged_state.as_deref() != Some(desc.as_str()) {
                    let line = format!("[remote] '{}' (#{player_id}): {desc}", remote.name);
                    remote.last_logged_state = Some(desc);
                    if let Some(log) = self.logger.as_ref() {
                        log.info(line);
                    }
                }
                if let Some((pose_ts_ms, pose_msg, pose_rx_at)) = cached_pose {
                    let anchor = remote.track.timestamp_anchor();
                    if remote
                        .pose
                        .track
                        .push(pose_ts_ms, &pose_msg, pose_rx_at, anchor)
                        == PosePushOutcome::Added
                    {
                        self.diag.poses_in = self.diag.poses_in.saturating_add(1);
                    }
                }
                let marker_pos = remote_pos_from_state(&msg.state);
                // Team Deathmatch: an enemy who fires shows on the map for a moment.
                if msg.state.flags & vicelink_mp_proto::player::pflag::SHOOTING != 0 {
                    crate::tdm::on_shot(player_id, Instant::now());
                }
                with_world(|w| {
                    if is_new {
                        w.player_copies
                            .entry(player_id)
                            .or_insert(PlayerCopy { entity: 0 });
                    }
                    w.player_positions.insert(player_id, marker_pos);
                });
            }
            PushOutcome::DroppedOld => {
                self.diag.dropped_old = self.diag.dropped_old.saturating_add(1);
                if is_new {
                    self.remotes.remove(&player_id);
                }
            }
        }
    }

    fn on_tick(&mut self, ctx: &mut TickCtx<'_>) {
        if !self.session_active {
            return;
        }
        self.frame = self.frame.saturating_add(1);
        self.last_frame_gap = self.last_tick_now.map_or(Duration::ZERO, |t| ctx.now.saturating_duration_since(t));
        self.local_smooth.on_frame(ctx.now, self.last_frame_gap);
        self.last_tick_now = Some(ctx.now);
        let local_now_ms = self.local_ms_of(ctx.now);
        let mut pose_sync_us_total: u64 = 0;

        // Cache game-thread identity + RVAs once so `on_session_end` can safely tear down.
        if ctx.game.is_some() && ctx.title_base != 0 {
            self.game_thread_id = Some(std::thread::current().id());
            if self.cached_title_base != ctx.title_base || self.cached_rvas.is_none() {
                self.cached_title_base = ctx.title_base;
                self.cached_rvas = Some(ctx.rvas.clone());
            }
            self.pools.refresh_frame(ctx.title_base, ctx.rvas);
        }

        // 1. Drain any pending despawns first (WorkPriority::Despawn = 0).
        if let Some(gt) = ctx.game
            && ctx.title_base != 0
        {
            self.drain_pending_despawns(gt, ctx.title_base, ctx.rvas, ctx.logger, Some(ctx.now));
        } else {
            self.pending_despawns.clear();
        }

        // 2. Read and send local player state at 30 Hz on change (>= 5 Hz idle).
        if let Some(gt) = ctx.game
            && ctx.title_base != 0
        {
            let ped_slab = self.pools.peds.as_ref().map(|p| &p.slab);
            let veh_slab = self.pools.vehicles.as_ref().map(|v| &v.slab);
            let ped_ctx = PedContext::new(ctx.title_base, ctx.rvas, ped_slab, veh_slab);
            if let Some(mut local) = self.local_reader.read(gt, &ped_ctx) {
                // 0.25.0: an open parachute was never read, so the others saw a plain fall.
                type Df = DiscreteFlags;
                if local.on_foot
                    && (local.discrete_flags.contains(Df::IN_AIR) || local.discrete_flags.contains(Df::FALLING))
                    && !matches!(local.state_id, PedDiscreteState::Dead | PedDiscreteState::Ragdoll)
                    && parachute_open(gt, &ped_ctx, local.entity)
                {
                    local.discrete_flags.set(Df::PARACHUTING, true);
                    local.state_id = PedDiscreteState::Parachuting;
                }
                self.local_pos = local.pos;
                self.local_entity = local.entity;
                // The body's own "no weapon" item (0xeba4bbde on MP bodies) is not a weapon to copy.
                if local.weapon_hash != 0
                    && let Some(h) = vicelink_game::entity::get_script_handle(gt, ctx.title_base, ctx.rvas, local.entity)
                    && vicelink_game::natives::call(
                        gt,
                        ctx.title_base,
                        ctx.rvas.get("native.get_default_unarmed_weapon_hash").unwrap_or(vicelink_game::natives::rva::GET_DEFAULT_UNARMED_WEAPON_HASH),
                        &[vicelink_game::natives::Arg::Handle(h)],
                    )
                    .map(vicelink_game::natives::ret_u32)
                        == Some(local.weapon_hash)
                {
                    local.weapon_hash = 0;
                }
                let attack = crate::input::attack_input_down();
                mark_local_shooting(&mut local, attack);
                self.combat.local_attack = attack;
                // Real aim point from the game camera while aiming or shooting (was never sent, so
                // copies aimed and fired along their heading; in a car, straight ahead).
                if local.flags & (ped_flag::AIMING | ped_flag::SHOOTING) != 0
                    && local.weapon_hash != 0
                    && let Some(cam) = vicelink_game::camera::read_camera_frame(ctx.title_base, ctx.rvas)
                {
                    let peers: Vec<(u16, [f32; 3])> = with_world(|w| w.player_positions.iter().map(|(&id, p)| (id, p.pos)).collect());
                    let mut at = crate::sync::markers::aim_point(cam.pos, cam.forward, &peers);
                    // 0.13.0: what the crosshair really hits (ground, wall, car) when it is nearer,
                    // instead of a point 50 m down the camera ray behind it.
                    let own = with_world(|w| w.local_vehicle_entity);
                    if let Some((hit, _)) = crate::sync::markers::camera_ray_hit(gt, ctx.title_base, ctx.rvas, cam.pos, cam.forward, local.pos, if own != 0 { own } else { local.entity }, 200.0)
                        && dist_3d(cam.pos, hit) < dist_3d(cam.pos, at)
                    {
                        at = hit;
                    }
                    local.aim_target = Some(at);
                }
                if local.model_hash != 0 {
                    if self.local_model_hash != 0 && local.model_hash != self.local_model_hash {
                        self.local_looks.trigger_immediate_poll(ctx.now);
                        self.local_pose_cache = None;
                        self.local_pose_bone_set = None;
                        self.pose_sender.reset();
                    }
                    self.local_model_hash = local.model_hash;
                }
                let jump_snap = LocalJumpFlagsSnapshot::from_local(&local);
                let log_jump_change = match self.last_local_jump_flags {
                    Some(prev) => prev != jump_snap && (prev.any_air_flag() || jump_snap.any_air_flag()),
                    None => jump_snap.any_air_flag(),
                };
                self.last_local_jump_flags = Some(jump_snap);
                // A ragdoll or a body on the ground flips the air flags every few frames: not a jump.
                let tumbling = matches!(local.state_id, PedDiscreteState::Ragdoll | PedDiscreteState::Dead);
                if log_jump_change && !tumbling {
                    self.log_info(
                        ctx.logger,
                        format!(
                            "[players] local jump flags: on_foot={} native_jump={} inferred_jump={} in_air={} falling={} climb={} vault={} state={:?} speed={:.2} vz={:.2} mbr={:.2}",
                            jump_snap.on_foot,
                            jump_snap.native_jumping,
                            jump_snap.inferred_jumping,
                            jump_snap.in_air,
                            jump_snap.falling,
                            jump_snap.climbing,
                            jump_snap.vaulting,
                            local.state_id,
                            speed_xy(local.vel),
                            local.vel[2],
                            local.move_blend_ratio,
                        ),
                    );
                }
                let log = ctx.logger.or(self.logger.as_ref());
                if !self.friend_id_sent {
                    let id = crate::friends::my_id();
                    self.friend_id_sent = id == 0 || ctx.outbound.send_reliable_event(EventPayload::FriendId { id });
                }
                tick_local_combat(&mut self.combat, &self.roster_names, log, gt, &ped_ctx, &local, ctx);
                if let Some(line) = self.seat_flag.tick(gt, &ped_ctx, local.entity, local.vehicle_ptr != 0, ctx.now) {
                    log_line(log, line);
                }
                tick_local_race(log, gt, &local, ctx);
                tick_camera_pos(&mut self.cam_sent, self.negotiated_caps, log, local.pos, ctx);
                crate::resources::note_me(local.pos, local.heading_deg);
                note_local_carried(log, &local, ctx.now);
                if local.weapon_hash != self.loadout.held {
                    // A weapon left our hand: read the carried list soon, not in up to 3 s.
                    if self.loadout.held != 0 && crate::economy::balance().is_some() {
                        crate::economy::on_held_change(self.loadout.held, ctx.now);
                        self.loadout.due = Some(ctx.now + HELD_CHANGE_POLL);
                    }
                    self.loadout.held = local.weapon_hash;
                }
                let before = self.loadout.sent.clone();
                let polled = self.loadout.poll(gt, &ped_ctx, local.entity, ctx.now);
                self.drop_scan.tick(log, gt, &ped_ctx, self.pools.objects.as_mut(), local.pos, ctx, local_now_ms);
                let hold = tick_local_economy(log, gt, &ped_ctx, &local, (&before, polled.as_deref()), self.pools.objects.as_ref(), ctx);
                if tick_free_weapons(log, gt, &ped_ctx, &local, polled.as_deref().unwrap_or(&before), ctx) {
                    self.loadout.due = Some(ctx.now + HELD_CHANGE_POLL);
                }
                if let Some(all) = polled {
                    log_line(log, format!("[weapons] carrying {} weapons: {}", all.len(), all.iter().map(|&w| crate::weapons::display_name(w)).collect::<Vec<_>>().join(", ")));
                    let weapons = all[..all.len().min(vicelink_mp_proto::MAX_LOADOUT_WEAPONS)].to_vec();
                    if hold {
                        // Dead or changing bodies: the server keeps the weapons we had (sent once back).
                        self.loadout.sent_at = None;
                    } else if ctx.outbound.send_reliable_event(EventPayload::Loadout { weapons }) {
                        self.loadout.sent_at = Some(ctx.now);
                    }
                }
                let world_local_veh = with_world(|w| w.local_vehicle);
                let mut out_state = build_outbound_player_state(&local, world_local_veh);
                if let Some((net_id, seat)) = entering_vehicle_target(gt, &ped_ctx, &local, &out_state) {
                    // Still on foot, walking to the door: the others' copy starts its own entry now.
                    out_state.vehicle_net_id = net_id;
                    out_state.seat = seat;
                }
                let entering = if out_state.state_id == PlayerDiscreteState::EnteringVehicle { out_state.vehicle_net_id } else { 0 };
                with_world(|w| w.local_entering_net_id = entering);
                tick_jack(&mut self.jack_sent, &mut self.jacked_by, log, gt, &ped_ctx, &local, &out_state, &self.remotes, ctx);
                // Action counts (0.26.0): at most 4 a second, only when one changed.
                self.local_actions.step(&out_state);
                let counts = self.local_actions.counts;
                if with_world(|w| w.layer_ok)
                    && self.actions_sent.is_none_or(|(c, at)| c != counts && ctx.now.saturating_duration_since(at) >= Duration::from_millis(250))
                    && ctx.outbound.send_reliable_event(vicelink_mp_proto::layer::LayerEvent::Actions { counts }.to_payload())
                {
                    self.actions_sent = Some((counts, ctx.now));
                }
                // A thrown weapon has no clip: its count is the ped's ammo of that type.
                let clip = if crate::weapons::class_of(out_state.weapon_hash) == Some(crate::weapons::WeaponClass::Thrown) {
                    vicelink_game::entity::get_script_handle(gt, ctx.title_base, ctx.rvas, local.entity)
                        .and_then(|h| vicelink_game::weapon_mods::ammo_of(gt, ctx.title_base, h, out_state.weapon_hash))
                } else {
                    vicelink_game::ped::read_ped_clip_ammo(gt, &ped_ctx, local.entity_id)
                };
                out_state.shots = self.local_shots.step(&out_state, clip, local_now_ms);
                let desc = describe_player_state(&out_state);
                if crate::coop::active()
                    && self.coop_local_at.is_none_or(|t| ctx.now.saturating_duration_since(t) >= COOP_SNAPSHOT_EVERY)
                    && let Some(l) = log
                {
                    self.coop_local_at = Some(ctx.now);
                    l.coop(format!(
                        "[coop] me: {desc} at ({:.2}, {:.2}, {:.2}) heading {:.0} speed {:.1} model {:#018x} health {:.0}/{:.0} shots {}",
                        out_state.pos[0], out_state.pos[1], out_state.pos[2], out_state.heading_deg,
                        vicelink_mp_proto::vec3_len(out_state.vel), out_state.model_hash, local.health, local.max_health, out_state.shots
                    ));
                }
                if self.last_logged_local_state.as_deref() != Some(desc.as_str()) {
                    log_line(log, format!("[local] {desc} health={:.0}/{:.0}", local.health, local.max_health));
                    self.last_logged_local_state = Some(desc);
                }
                let stepping = crate::sync::character::between_bodies(ctx.now);
                if stepping != self.holding_between_bodies {
                    self.holding_between_bodies = stepping;
                    log_line(log, if stepping {
                        "[local] between two bodies: holding our state so copies do not swap twice"
                    } else {
                        "[local] in the new body: sending our state again"
                    });
                }
                // Kept for the pause tick: repeated (flagged PAUSED) while our game is paused.
                crate::coop::note_main_tick(Some(out_state));
                if !stepping && self.send_cadence.should_send(ctx.now, &out_state) {
                    let _ = ctx.outbound.send_player_state(out_state);
                    self.send_cadence.mark_sent(ctx.now, out_state);
                    self.local_smooth.on_send(ctx.now);
                    self.diag.states_out = self.diag.states_out.saturating_add(1);
                }

                // 2b. Poll local MetaPed looks (~500 ms, debounced) and send on join / change / newcomer.
                // Not between bodies either: the story character's clothes are not ours.
                if (self.negotiated_caps & caps::PED_LOOKS) != 0 && !ctx.budget.overrun() && !stepping {
                    if let Some(resend) = self.local_looks.take_newcomer_resend(ctx.now) {
                        if ctx
                            .outbound
                            .send_reliable_event(EventPayload::PedLooks(resend.clone()))
                        {
                            self.log_info(
                                ctx.logger,
                                format!(
                                    "[players] looks sent v{}: outfit={:#x} items={} (newcomer)",
                                    resend.version,
                                    resend.outfit_hash,
                                    resend.items.len()
                                ),
                            );
                        }
                    } else if self.local_looks.poll_due(ctx.now) {
                        if let Some(missing_key) = check_read_rvas(ctx.rvas) {
                            if self.missing_rva_log.should_log(missing_key) {
                                self.log_info(
                                    ctx.logger,
                                    format!(
                                        "[players] looks read skipped: missing rvas key '{missing_key}'"
                                    ),
                                );
                            }
                        } else if let Some(reading) = read_ped_looks(gt, &ped_ctx, local.entity) {
                            let base = vicelink_game::ped::looks::last_base_skipped();
                            if let Some(change) = looks::base_not_sent_change(&self.local_base_not_sent, &base) {
                                self.log_info(ctx.logger, format!("[players] base body changed (not sent to others): {change}"));
                            }
                            self.local_base_not_sent = base;
                            if let Some(wire) = self.local_looks.observe(ctx.now, &reading)
                                && ctx
                                    .outbound
                                    .send_reliable_event(EventPayload::PedLooks(wire.clone()))
                            {
                            self.log_info(
                                ctx.logger,
                                format!(
                                    "[players] looks sent v{}: outfit={:#x} items={} [{}]; base body not sent: [{}]",
                                    wire.version,
                                    wire.outfit_hash,
                                    wire.items.len(),
                                    wire.items.iter().map(|i| format!("{:#x}/{:#x}", i.category_hash, i.item_hash)).collect::<Vec<_>>().join(" "),
                                    vicelink_game::ped::looks::last_base_skipped()
                                        .iter()
                                        .map(|(c, i)| format!("{c:#x}/{i:#x}"))
                                        .collect::<Vec<_>>()
                                        .join(" ")
                                ),
                            );
                            }
                        }
                    }
                }

                // 2c. Networked on-foot pose capture & send (30 Hz moving / ~10 Hz idle, sparse part0).
                if live_pose_sync()
                    && (self.negotiated_caps & caps::PED_POSE) != 0
                    && !ctx.budget.overrun()
                {
                    let local_dead = out_state.has_flag(pflag::DEAD)
                        || out_state.state_id == PlayerDiscreteState::Dead;
                    // 0.21.0: seated too (the receiver writes it where the skeleton is built).
                    if local_dead {
                        self.pose_sender.reset_stream_baseline();
                    } else if self.local_model_hash != 0 && self.pose_sender.capture_due(ctx.now) {
                        let t_pose_tx = Instant::now();
                        let chain = resolve_ped_skeleton_chain(
                            gt,
                            ctx.title_base,
                            ctx.rvas,
                            local.entity,
                        );
                        if chain.is_valid() {
                            let need_rebuild = match self.local_pose_cache.as_mut() {
                                Some(cache) => match refresh_skeleton_cache(
                                    cache,
                                    chain.skel,
                                    self.local_model_hash,
                                ) {
                                    SkeletonRefresh::Unchanged => false,
                                    SkeletonRefresh::ClothingUpdated => false,
                                    SkeletonRefresh::RebuildRequired => true,
                                },
                                None => true,
                            };
                            if need_rebuild {
                                self.local_pose_cache = build_skeleton_cache(
                                    gt,
                                    ctx.title_base,
                                    ctx.rvas,
                                    chain.skel,
                                    self.local_model_hash,
                                );
                                self.local_pose_bone_set = self
                                    .local_pose_cache
                                    .as_ref()
                                    .map(|c| Part0BoneSet::from_bind(&c.bind));
                            }
                            // 0.21.0 (SixM's way): the rig print names the bones, the game shows
                            // which ones an animation moves, and only those go.
                            if self.local_pose_rig.as_ref().is_none_or(|r| r.0 != chain.skel || self.frame % 120 == 0) {
                                self.local_pose_rig = crate::pose::frame::rig_of(chain.skel).and_then(|(shared, print)| {
                                    Some((chain.skel, shared, print, crate::pose::frame::parents_of(chain.skel, shared)?))
                                });
                            }
                            if self.frame_hooks.is_none() {
                                let r = crate::pose::frame::install(ctx.title_base);
                                self.log_info(ctx.logger, match &r {
                                    Ok(how) => format!("[pose] skeleton-build hooks installed (poses are written where the game builds the skeleton): {how}"),
                                    Err(why) => format!("[pose] skeleton-build hooks not installed: {why}; other players' poses are not shown here, ours are still sent (fixed bone list)"),
                                });
                                self.frame_hooks = Some(r);
                            }
                            let sending_set = match (&self.local_pose_rig, self.local_pose_bone_set.as_ref()) {
                                // 0.22.0: without our hooks the rig is never learned and the fixed
                                // list goes (0.21.0 sent nothing then); receivers write the bones
                                // their own game showed to be animated.
                                (Some((skel, shared, print, _)), Some(fallback)) => {
                                    let bones = crate::pose::frame::rig_bones(*print, *shared);
                                    if matches!(self.frame_hooks, Some(Ok(_))) {
                                        crate::pose::frame::learn_own(*skel, bones.clone());
                                    }
                                    Some(local_pose_bone_set(*print, &bones, &fallback.bone_indices))
                                }
                                _ => None,
                            };
                            let all: Vec<u16> = (0..self.local_pose_rig.as_ref().map_or(0, |r| r.1) as u16).collect();
                            if let (Some(cache), Some(bone_set), Some((_, _, _, parents))) = (
                                self.local_pose_cache.as_ref(),
                                sending_set.as_ref(),
                                self.local_pose_rig.as_ref(),
                            ) && cache.bind.mapped_core_count >= 10
                                && read_selected_object_transforms(
                                    &cache.header,
                                    &all,
                                    &mut self.local_pose_obj_scratch,
                                    &mut self.local_pose_valid_scratch,
                                ) > 0
                            {
                                // Upright: the copy's own entity stands where ours does.
                                let root_tilt = [0.0, 0.0, 0.0, 1.0];
                                let positions = self.local_pose_places.observe(&self.local_pose_obj_scratch, &self.local_pose_valid_scratch, parents);
                                // Our own gun to hand: the baseline the copies' numbers are read against.
                                if out_state.weapon_hash != 0
                                    && self.frame % 15 == 0
                                    && let Some(m) = gun_hand_gap(gt, ctx.title_base, ctx.rvas, local.entity, cache)
                                {
                                    self.local_smooth.gun.add(m);
                                }
                                let learned = self.local_pose_rig.as_ref().is_some_and(|r| crate::pose::frame::rig_bones(r.2, r.1).known());
                                let (sent_bones, sent_places) = (bone_set.bone_indices.len(), positions.len());
                                let sender_ts_ms = (local_now_ms as u64) as u32;
                                let is_moving = is_locomotion_active(&out_state);
                                let is_ragdoll = out_state.has_flag(pflag::RAGDOLL)
                                    || out_state.state_id == PlayerDiscreteState::Ragdoll;
                                if let Some(pose_msg) = self
                                    .pose_sender
                                    .try_build_from_object_transforms(
                                        ctx.now,
                                        sender_ts_ms,
                                        self.local_model_hash,
                                        is_moving,
                                        is_ragdoll,
                                        &cache.bind,
                                        bone_set,
                                        &self.local_pose_obj_scratch,
                                        &self.local_pose_valid_scratch,
                                        root_tilt,
                                        positions,
                                    )
                                    && ctx.outbound.send_player_pose(pose_msg)
                                {
                                    self.diag.poses_out = self.diag.poses_out.saturating_add(1);
                                    self.local_smooth.on_pose_sent(sent_bones, sent_places, learned);
                                }
                            }
                        }
                        pose_sync_us_total =
                            pose_sync_us_total.saturating_add(t_pose_tx.elapsed().as_micros() as u64);
                    }
                } else {
                    self.pose_sender.reset_stream_baseline();
                }
            }
        }

        // 3. Expire timed-out remote players (8 s without states).
        let timed_out_ids: Vec<u16> = self
            .remotes
            .iter()
            .filter_map(|(&id, r)| {
                let last_rx = r.track.last_rx_at()?;
                (ctx.now.saturating_duration_since(last_rx) >= REMOTE_PLAYER_TIMEOUT)
                    .then_some(id)
            })
            .collect();
        for id in timed_out_ids {
            self.remove_remote_player(id, "timeout (8s without states)", ctx.logger);
        }
        if let Some(gt) = ctx.game
            && ctx.title_base != 0
        {
            self.drain_pending_despawns(gt, ctx.title_base, ctx.rvas, ctx.logger, Some(ctx.now));
        } else {
            self.pending_despawns.clear();
        }

        // 4. Reap async ped model streaming requests and advance MetaPed item streaming once per frame.
        if let Some(gt) = ctx.game
            && ctx.title_base != 0
        {
            let ped_slab = self.pools.peds.as_ref().map(|p| &p.slab);
            let veh_slab = self.pools.vehicles.as_ref().map(|v| &v.slab);
            let ped_ctx = PedContext::new(ctx.title_base, ctx.rvas, ped_slab, veh_slab);
            let _ = reap_model_requests(gt, &ped_ctx, &mut self.models, local_now_ms);
            if !self.looks_queue.is_empty() && !ctx.budget.overrun() {
                // Unregister any pose-driven copy whose MetaPed wardrobe is about to be mutated
                // so clothing sub-skeleton rebuilds never race `skin_mtx_*` hooks.
                for remote in self.remotes.values_mut() {
                    let ent = remote.live_entity();
                    if ent != 0 && self.looks_queue.has_pending_for(ent) {
                        remote.pose.unregister_and_invalidate(
                            self.pose_engine.as_deref(),
                            ent,
                            remote.hidden_for_vehicle,
                            Some(gt),
                            Some(&ped_ctx),
                            true,
                        );
                    }
                }
                let _ = step_metaped_item_queue(gt, &ped_ctx, &mut self.looks_queue, self.frame);
            }
        }

        // 5. Sort friends closest-first (friends always served first, deterministic tie-break).
        let local_pos = self.local_pos;
        let mut order: Vec<(u16, f32)> = self
            .remotes
            .iter()
            .map(|(&id, r)| {
                let d = r
                    .track
                    .latest()
                    .map_or(f32::MAX, |s| dist_3d(local_pos, s.pos));
                (id, d)
            })
            .collect();
        order.sort_by(|a, b| a.1.total_cmp(&b.1).then_with(|| a.0.cmp(&b.0)));

        self.order_budget.begin_frame(self.frame);
        let mut spawned_this_frame = false;

        // 6. Advance each remote player's track, copy lifecycle, vehicle seat, and on-foot motion.
        for (player_id, _) in order {
            if ctx.budget.overrun() {
                ctx.budget.record_deferred();
                break;
            }

            let sampled = {
                let Some(remote) = self.remotes.get_mut(&player_id) else {
                    continue;
                };
                let Some(s) = remote.track.sample(local_now_ms) else {
                    continue;
                };
                remote.last_sampled = Some(s);
                s
            };
            with_world(|w| {
                w.player_positions
                    .insert(player_id, remote_pos_from_state(&sampled.state));
            });

            let Some(gt) = ctx.game else {
                // Headless tick (no game thread): keep `PoseTrack` + `PoseModeController` in sync
                // on the exact `t_play` clock without installing any `HookHub` stubs.
                if let Some(remote) = self.remotes.get_mut(&player_id) {
                    if sampled.snapped {
                        remote.pose.track.reset_on_snap();
                    }
                    let pose_sync_enabled =
                        live_pose_sync() && (self.negotiated_caps & caps::PED_POSE) != 0;
                    let remote_is_dead = sampled.state.has_flag(pflag::DEAD)
                        || sampled.state.state_id == PlayerDiscreteState::Dead;
                    let has_valid_pose = !remote.pose.track.is_empty()
                        && remote
                            .pose
                            .track
                            .sample_into(sampled.at_ms, &mut self.sampled_pose_scratch)
                        && !self.sampled_pose_scratch.bones.is_empty();
                    let _ = remote.pose.mode.step(PoseModeInput {
                        pose_sync_enabled,
                        remote_is_dead,
                        has_valid_pose,
                        pose_age_ms: remote.pose.track.age_ms(ctx.now),
                        dt_ms: ctx.dt_secs * 1000.0,
                    });
                }
                continue;
            };
            if ctx.title_base == 0 {
                continue;
            }

            let ped_slab = self.pools.peds.as_ref().map(|p| &p.slab);
            let veh_slab = self.pools.vehicles.as_ref().map(|v| &v.slab);
            let ped_ctx = PedContext::new(ctx.title_base, ctx.rvas, ped_slab, veh_slab);

            let remote_is_dead = sampled.state.has_flag(pflag::DEAD)
                || sampled.state.state_id == PlayerDiscreteState::Dead;

            // 6a. Check if existing live copy vanished, died locally, needs respawn on revive,
            //     or needs a seamless mid-session model swap.
            let mut just_spawned = false;
            let mut just_spawned_with_outfit = false;
            let mut preserved_seat_veh: Option<(u64, u8)> = None;

            // PvP: report health our bullets took from this copy, then heal the copy back. The
            // victim's own game decides its health; the copy only mirrors it.
            let (copy_ped, copy_ent_id) = match self.remotes.get(&player_id).map(|r| &r.copy) {
                Some(CopySlot::Live(copy)) => (copy.entity, copy.entity_id),
                _ => (0, 0),
            };
            if copy_ped != 0 {
                let log = ctx.logger.or(self.logger.as_ref());
                let pvp = !remote_is_dead && crate::sync::combat::pvp_with(player_id);
                let name = self.roster_names.get(&player_id).map_or("?", String::as_str);
                // Zone owner (0.18.0): our people may shoot this follower's copy; that damage is theirs.
                let npc_hits = !remote_is_dead && crate::sync::world::with_world(|w| w.zone_sharing) == Some(true);
                tick_copy_armour(&mut self.combat, log, gt, &ped_ctx, player_id, name, copy_ped, copy_ent_id, pvp, npc_hits);
                let near = dist_3d(self.local_pos, sampled.state.pos) <= crate::sync::combat::MELEE_RANGE_M;
                if npc_hits {
                    tick_copy_npc_hits(&mut self.combat, log, gt, &ped_ctx, player_id, (copy_ped, self.local_entity), (pvp, near), ctx);
                }
                if !remote_is_dead {
                    tick_copy_weapon(
                        &mut self.combat,
                        log,
                        gt,
                        &ped_ctx,
                        (player_id, name),
                        (copy_ped, copy_ent_id),
                        sampled.state.weapon_hash,
                        ctx.now,
                    );
                    if let Some(l) = self.remote_loadouts.get_mut(&player_id) {
                        l.give_next(log, gt, &ped_ctx, (player_id, name), (copy_ped, copy_ent_id));
                    }
                }
                if pvp {
                    if let Some(bone) = tick_copy_combat(&mut self.combat, log, gt, &ped_ctx, player_id, (copy_ped, self.local_entity), near, ctx)
                        && let Some(remote) = self.remotes.get_mut(&player_id)
                    {
                        // Unknown bone: the body, where most hits land.
                        let part = crate::sync::combat::body_part(bone).unwrap_or(crate::sync::combat::BodyPart::Torso);
                        remote.flinch = flinch::Flinch::new(part, self.local_pos, sampled.state.pos, local_now_ms);
                    }
                }
            }

            let respawn_reason: Option<&'static str> = {
                let remote = self.remotes.get(&player_id).unwrap();
                match &remote.copy {
                    CopySlot::Live(copy) => {
                        if !copy.is_live(ped_slab) {
                            Some("copy vanished from ped pool")
                        } else if remote.was_remote_dead && !remote_is_dead {
                            Some("remote player revived")
                        } else if !remote_is_dead
                            && remote
                                .died_respawn_at
                                .is_none_or(|t| ctx.now.saturating_duration_since(t) >= COPY_DEATH_RESPAWN_COOLDOWN)
                            && is_copy_ped_dead(
                                gt,
                                ctx.title_base,
                                ctx.rvas,
                                copy.entity,
                                copy.entity_id,
                            )
                        {
                            Some("copy died locally")
                        } else {
                            None
                        }
                    }
                    CopySlot::PendingSpawn { .. } | CopySlot::GaveUp { .. } => None,
                }
            };

            if let Some(reason) = respawn_reason {
                let mut loop_summary: Option<String> = None;
                let (old_entity, name, old_copy, old_excl_veh) = {
                    let remote = self.remotes.get_mut(&player_id).unwrap();
                    if reason == "copy died locally" {
                        remote.died_respawn_at = Some(ctx.now);
                    }
                    // A revive is the player's own doing; only losses here count as a loop.
                    if reason != "remote player revived" && note_copy_lost(&mut remote.respawns, ctx.now) {
                        loop_summary = Some(remote.respawns.summary(ctx.now));
                        remote.respawns.reset();
                    }
                    let old_entity = remote.live_entity();
                    // Unregister pose hook slot (waits for `in_flight == 0`) BEFORE despawn.
                    remote.pose.unregister_and_invalidate(
                        self.pose_engine.as_deref(),
                        old_entity,
                        remote.hidden_for_vehicle,
                        Some(gt),
                        Some(&ped_ctx),
                        false,
                    );
                    let old_excl_veh = std::mem::take(&mut remote.exclusive_driver_veh);
                    let next_slot = if loop_summary.is_some() {
                        CopySlot::GaveUp { at: ctx.now, model: sampled.state.model_hash }
                    } else {
                        CopySlot::PendingSpawn {
                            first_requested_at: ctx.now,
                            attempts: Attempts::new(),
                            last_failure_at: None,
                            last_failure_logged: None,
                            reason,
                        }
                    };
                    let old_slot = std::mem::replace(&mut remote.copy, next_slot);
                    remote.prev_target = None;
                    remote.hidden_for_vehicle = false;
                    remote.last_seat_try = None;
                    remote.last_seat_target = None;
                    remote.seated_net_id = None;
                    remote.seat_lost_since = None;
                    remote.seat_exit_since = None;
                    remote.model_swap.reset();
                    remote.looks.on_copy_replaced();
                    let old_copy = match old_slot {
                        CopySlot::Live(h) => Some(h),
                        CopySlot::PendingSpawn { .. } | CopySlot::GaveUp { .. } => None,
                    };
                    (old_entity, remote.name.clone(), old_copy, old_excl_veh)
                };
                if old_excl_veh != 0 && is_vehicle_live(veh_slab, old_excl_veh) {
                    let _ = clear_vehicle_exclusive_drivers(
                        gt,
                        ctx.title_base,
                        ctx.rvas,
                        veh_slab,
                        old_excl_veh,
                    );
                }
                if old_entity != 0 {
                    self.looks_queue.cancel_ped(old_entity);
                }
                if let Some(mut old_h) = old_copy {
                    // 0.22.0: no body kept after a death. 0.21.0 kept the old copy 5 s; players
                    // saw it standing, alive and frozen, beside the respawned player almost every
                    // time (the copy only dies in our game when the revive comes).
                    let _ = despawn_player_copy(gt, &ped_ctx, &mut old_h);
                }
                with_world(|w| {
                    w.player_copies.insert(player_id, PlayerCopy { entity: 0 });
                });
                self.diag.despawns = self.diag.despawns.saturating_add(1);
                self.log_info(
                    ctx.logger,
                    format!(
                        "[players] despawned copy {old_entity:#x} for '{name}' (#{player_id}) ({reason}); scheduling respawn"
                    ),
                );
                if let Some(summary) = loop_summary
                    && let Some(remote) = self.remotes.get_mut(&player_id)
                {
                    let why = format!("{summary}: the copy keeps vanishing or dying here ({reason})");
                    copy_given_up(ctx.logger.or(self.logger.as_ref()), remote, player_id, &why, ctx.now);
                }
            } else {
                // 6a-swap. Seamless mid-session model change: pre-stream the new model while
                // keeping the existing copy visible, then swap in a single frame at the exact
                // same position/heading, preserving vehicle seat and re-applying looks.
                let swap_probe: Option<(u64, u64)> = {
                    let remote = self.remotes.get_mut(&player_id).unwrap();
                    if let CopySlot::Live(ref copy) = remote.copy {
                        match remote.model_swap.evaluate(
                            copy.model_hash,
                            sampled.state.model_hash,
                            None,
                            ctx.now,
                        ) {
                            ModelSwapAction::NeedPoll(target) => Some((copy.model_hash, target)),
                            _ => None,
                        }
                    } else {
                        None
                    }
                };
                if let Some((cur_model, target_model)) = swap_probe {
                    let poll = poll_or_request_ped_model(
                        gt,
                        &ped_ctx,
                        &mut self.models,
                        target_model,
                        local_now_ms,
                    );
                    let action = {
                        let remote = self.remotes.get_mut(&player_id).unwrap();
                        remote.model_swap.evaluate(cur_model, target_model, Some(poll), ctx.now)
                    };
                    match action {
                        ModelSwapAction::SwapNow {
                            from_model,
                            to_model,
                        } if !spawned_this_frame => {
                            let (
                                old_entity,
                                name,
                                old_copy,
                                swap_pos,
                                swap_heading,
                                old_seat_veh,
                                desired_outfit,
                            ) = {
                                let remote = self.remotes.get_mut(&player_id).unwrap();
                                let old_entity = remote.live_entity();
                                // Unregister pose hook slot BEFORE model swap despawn.
                                remote.pose.unregister_and_invalidate(
                                    self.pose_engine.as_deref(),
                                    old_entity,
                                    remote.hidden_for_vehicle,
                                    Some(gt),
                                    Some(&ped_ctx),
                                    false,
                                );
                                let (swap_pos, swap_heading) = read_copy_pose(
                                    ped_slab,
                                    old_entity,
                                    ctx.rvas,
                                )
                                .unwrap_or((sampled.state.pos, sampled.state.heading_deg));
                                let old_seat_veh = match &remote.copy {
                                    CopySlot::Live(h) if h.active_vehicle_ptr != 0 => {
                                        Some((h.active_vehicle_ptr, h.active_seat.unwrap_or(sampled.state.seat)))
                                    }
                                    _ => None,
                                };
                                let desired_outfit = remote.looks.desired_outfit_hash();
                                let old_slot = std::mem::replace(
                                    &mut remote.copy,
                                    CopySlot::PendingSpawn {
                                        first_requested_at: ctx.now,
                                        attempts: Attempts::new(),
                                        last_failure_at: None,
                                        last_failure_logged: None,
                                        reason: "model change",
                                    },
                                );
                                remote.prev_target = None;
                                remote.hidden_for_vehicle = false;
                                remote.last_seat_try = None;
                                remote.last_seat_target = None;
                                remote.seated_net_id = None;
                                remote.seat_lost_since = None;
                                remote.seat_exit_since = None;
                                remote.looks.on_copy_replaced();
                                let old_copy = match old_slot {
                                    CopySlot::Live(h) => Some(h),
                                    CopySlot::PendingSpawn { .. } | CopySlot::GaveUp { .. } => None,
                                };
                                (
                                    old_entity,
                                    remote.name.clone(),
                                    old_copy,
                                    swap_pos,
                                    swap_heading,
                                    old_seat_veh,
                                    desired_outfit,
                                )
                            };
                            if old_entity != 0 {
                                self.looks_queue.cancel_ped(old_entity);
                            }
                            if let Some(mut old_h) = old_copy {
                                let _ = despawn_player_copy(gt, &ped_ctx, &mut old_h);
                            }
                            self.diag.despawns = self.diag.despawns.saturating_add(1);

                            let swap_opts = CopySpawnOptions {
                                tier: PedOrderTier::Friend,
                                fallback_model_hash: from_model,
                                allow_fallback_while_loading: false,
                                initial_outfit_hash: desired_outfit,
                                ..CopySpawnOptions::default()
                            };
                            match spawn_player_copy(
                                gt,
                                &ped_ctx,
                                &mut self.models,
                                to_model,
                                swap_pos,
                                swap_heading,
                                swap_opts,
                                local_now_ms,
                            ) {
                                Ok(mut new_handle) => {
                                    let rel_grp = configure_friendly_copy_ped(gt, &ped_ctx, &mut new_handle);
                                    let new_entity = new_handle.entity;
                                    let actual_model = new_handle.model_hash;
                                    spawned_this_frame = true;
                                    just_spawned = true;
                                    just_spawned_with_outfit = desired_outfit != 0;
                                    preserved_seat_veh = old_seat_veh;
                                    let remote = self.remotes.get_mut(&player_id).unwrap();
                                    let new_sh = new_handle.script_handle;
                                    remote.copy = CopySlot::Live(new_handle);
                                    with_world(|w| {
                                        w.player_copies
                                            .insert(player_id, PlayerCopy { entity: new_entity });
                                        if let Some(sh) = new_sh {
                                            w.player_copy_handles.insert(player_id, (new_entity, sh));
                                        }
                                    });
                                    self.diag.spawns = self.diag.spawns.saturating_add(1);
                                    self.log_info(
                                        ctx.logger,
                                        format!(
                                            "[players] swapped model for '{name}' (#{player_id}): {from_model:#x} -> {actual_model:#x} (copy {old_entity:#x} -> {new_entity:#x}, seated={}, rel_group={:#x})",
                                            old_seat_veh.is_some(),
                                            rel_grp.unwrap_or(0),
                                        ),
                                    );
                                }
                                Err(err) => {
                                    let old_excl_veh = self
                                        .remotes
                                        .get_mut(&player_id)
                                        .map_or(0, |r| std::mem::take(&mut r.exclusive_driver_veh));
                                    if old_excl_veh != 0 && is_vehicle_live(veh_slab, old_excl_veh)
                                    {
                                        let _ = clear_vehicle_exclusive_drivers(
                                            gt,
                                            ctx.title_base,
                                            ctx.rvas,
                                            veh_slab,
                                            old_excl_veh,
                                        );
                                    }
                                    with_world(|w| {
                                        w.player_copies
                                            .insert(player_id, PlayerCopy { entity: 0 });
                                    });
                                    self.log_info(
                                        ctx.logger,
                                        format!(
                                            "[players] model swap spawn failed for '{name}' (#{player_id}) {from_model:#x} -> {to_model:#x}: {err:?}; retrying via respawn"
                                        ),
                                    );
                                }
                            }
                        }
                        ModelSwapAction::Failed {
                            target_model,
                            reason,
                        } => {
                            let name = self.remotes.get(&player_id).map(|r| r.name.clone()).unwrap_or_default();
                            self.log_info(
                                ctx.logger,
                                format!(
                                    "[players] model change skipped for '{name}' (#{player_id}) target={target_model:#x} ({reason})"
                                ),
                            );
                        }
                        ModelSwapAction::SwapNow { .. }
                        | ModelSwapAction::Streaming
                        | ModelSwapAction::KeepCurrent
                        | ModelSwapAction::NeedPoll(_) => {}
                    }
                }
            }

            // 0.20.0: a given-up copy is tried once more after the cooldown or a new model.
            if let Some(remote) = self.remotes.get_mut(&player_id)
                && let CopySlot::GaveUp { at, model } = remote.copy
                && give_up_retry_due(at, model, sampled.state.model_hash, ctx.now)
            {
                remote.copy = CopySlot::PendingSpawn {
                    first_requested_at: ctx.now,
                    attempts: Attempts::new(),
                    last_failure_at: None,
                    last_failure_logged: None,
                    reason: "trying again after giving up",
                };
            }

            // 6b. Async across-frames spawn (at most 1 spawn per frame per S5 budget).
            let needs_spawn = matches!(
                self.remotes.get(&player_id).map(|r| &r.copy),
                Some(CopySlot::PendingSpawn { .. })
            ) && (self.local_pos == [0.0; 3] || dist_3d(self.local_pos, sampled.state.pos) <= PLAYER_ZONE_M);
            if needs_spawn {
                if spawned_this_frame {
                    continue;
                }
                let (allow_fallback, retry_ok, spawn_reason, name, desired_outfit) = {
                    let remote = self.remotes.get(&player_id).unwrap();
                    let CopySlot::PendingSpawn {
                        first_requested_at,
                        last_failure_at,
                        reason,
                        ..
                    } = remote.copy
                    else {
                        continue;
                    };
                    let allow_fb =
                        ctx.now.saturating_duration_since(first_requested_at) >= MODEL_FALLBACK_AFTER;
                    let retry_ok = last_failure_at.is_none_or(|t| {
                        ctx.now.saturating_duration_since(t) >= SPAWN_FAILURE_BACKOFF
                    });
                    (
                        allow_fb,
                        retry_ok,
                        reason,
                        remote.name.clone(),
                        remote.looks.desired_outfit_hash(),
                    )
                };
                if !retry_ok {
                    continue;
                }

                let fallback_hash = if self.local_model_hash != 0 {
                    self.local_model_hash
                } else {
                    ctx.rvas.protag_model_hash_0
                };
                let req_model = if sampled.state.model_hash != 0 {
                    sampled.state.model_hash
                } else {
                    fallback_hash
                };
                let spawn_opts = CopySpawnOptions {
                    tier: PedOrderTier::Friend,
                    fallback_model_hash: fallback_hash,
                    allow_fallback_while_loading: allow_fallback,
                    initial_outfit_hash: desired_outfit,
                    ..CopySpawnOptions::default()
                };

                match spawn_player_copy(
                    gt,
                    &ped_ctx,
                    &mut self.models,
                    req_model,
                    sampled.state.pos,
                    sampled.state.heading_deg,
                    spawn_opts,
                    local_now_ms,
                ) {
                    Ok(mut handle) => {
                        let rel_grp = configure_friendly_copy_ped(gt, &ped_ctx, &mut handle);
                        let entity = handle.entity;
                        let actual_model = handle.model_hash;
                        spawned_this_frame = true;
                        just_spawned = true;
                        just_spawned_with_outfit = desired_outfit != 0;
                        let remote = self.remotes.get_mut(&player_id).unwrap();
                        let sh = handle.script_handle;
                        remote.copy = CopySlot::Live(handle);
                        remote.prev_target = None;
                        remote.hidden_for_vehicle = false;
                        remote.last_seat_try = None;
                        remote.last_seat_target = None;
                        remote.seated_net_id = None;
                        remote.seat_lost_since = None;
                        remote.seat_exit_since = None;
                        remote.model_swap.reset();
                        remote.looks.on_copy_replaced();
                        self.combat.copy_respawned(player_id);
                        with_world(|w| {
                            w.player_copies.insert(player_id, PlayerCopy { entity });
                            if let Some(sh) = sh {
                                w.player_copy_handles.insert(player_id, (entity, sh));
                            }
                        });
                        self.diag.spawns = self.diag.spawns.saturating_add(1);
                        self.log_info(
                            ctx.logger,
                            format!(
                                "[players] spawned copy {entity:#x} for '{name}' (#{player_id}) model={actual_model:#x} ({spawn_reason}, rel_group={:#x})",
                                rel_grp.unwrap_or(0),
                            ),
                        );
                    }
                    Err(err @ (SpawnError::ModelLoading(_) | SpawnError::ModelQueueFull(_))) => {
                        // Async model streaming in progress; retry next frame without stalling,
                        // up to the give-up bound (0.20.0).
                        self.note_spawn_failure(ctx, player_id, sampled.state.model_hash, err);
                        continue;
                    }
                    Err(err) => {
                        let should_log = {
                            let remote = self.remotes.get_mut(&player_id).unwrap();
                            if let CopySlot::PendingSpawn {
                                ref mut last_failure_at,
                                ref mut last_failure_logged,
                                ..
                            } = remote.copy
                            {
                                *last_failure_at = Some(ctx.now);
                                let changed = *last_failure_logged != Some(err);
                                *last_failure_logged = Some(err);
                                changed
                            } else {
                                false
                            }
                        };
                        self.note_spawn_failure(ctx, player_id, sampled.state.model_hash, err);
                        if should_log {
                            self.log_info(
                                ctx.logger,
                                format!(
                                    "[players] spawn deferred for '{name}' (#{player_id}) model={req_model:#x}: {err:?}"
                                ),
                            );
                        }
                        continue;
                    }
                }
            }

            // 6c. Drive the live copy: vehicle seat decision table + discrete edges + on-foot motion.
            let mut target = sampled.to_remote_target();
            if just_spawned {
                // Copy was just placed at `sampled.state.pos`; suppress the initial track snap flag
                // so spawn never triggers a redundant `(Jumped)` teleport on frame 0.
                target.snapped = false;
            }
            // Walking to the door of a shared car counts as getting in: the copy starts its entry
            // with the player instead of after they already sat (0.12.0 test: 6 late warps).
            let entering_early = target.on_foot()
                && target.state_id == PedDiscreteState::EnteringVehicle
                && target.vehicle_net_id != 0;
            let (mut resolved_veh, local_veh, world_veh_count) = with_world(|w| {
                let veh = resolve_seat_vehicle(w, target.vehicle_net_id);
                (veh, w.local_vehicle, w.vehicle_copies.len())
            });
            // Only once the player is at the door, so the copy walks the same last steps.
            let entering_early = entering_early
                && resolved_veh.is_some_and(|v| {
                    veh_slab
                        .and_then(|s| read_position_in_slab(s, v as usize, ctx.rvas))
                        .or_else(|| read_position_veh(v as usize, ctx.rvas))
                        .is_some_and(|car| dist_3d(car, target.pos) <= seat::ENTER_TASK_MAX_DIST_M)
                });
            let remote_in_vehicle = !target.on_foot() || entering_early;
            if resolved_veh.is_none()
                && remote_in_vehicle
                && let Some((prev_veh, prev_seat)) = preserved_seat_veh
                && is_vehicle_live(veh_slab, prev_veh)
            {
                resolved_veh = Some(prev_veh);
                if target.vehicle_net_id == 0 {
                    target.seat = prev_seat;
                }
            }
            let veh_live = resolved_veh.is_some_and(|v| is_vehicle_live(veh_slab, v));
            let local_same_seat = target.vehicle_net_id != 0
                && local_veh == Some((target.vehicle_net_id, target.seat));

            let mut teleport_log: Option<String> = None;
            let mut seat_log: Option<String> = None;
            let mut jump_log: Option<String> = None;
            let mut drive_by_log: Option<String> = None;
            let mut rocket_log: Option<String> = None;
            let mut stance_log: Option<String> = None;
            let mut looks_log: Option<String> = None;
            let mut pose_log: Option<String> = None;

            if let Some(remote) = self.remotes.get_mut(&player_id)
                && let CopySlot::Live(ref mut copy) = remote.copy
            {
                let desired_seat_target = resolved_veh.filter(|_| remote_in_vehicle && veh_live).map(|v| (v, target.seat));
                if desired_seat_target != remote.last_seat_target {
                    remote.last_seat_try = None;
                    remote.last_seat_target = desired_seat_target;
                    remote.reseats.reset();
                    remote.seat_given_up = false;
                }
                // While the entry animation plays the decision must stay WarpIntoSeat (not hide).
                let entering = remote
                    .enter_task
                    .is_some_and(|(_, t)| ctx.now.saturating_duration_since(t) < seat::ENTER_TASK_MAX);
                let seat_retry_due = !remote.seat_given_up
                    && (entering
                        || remote
                            .last_seat_try
                            .is_none_or(|t| ctx.now.saturating_duration_since(t) >= SEAT_RETRY_INTERVAL));

                if !remote_in_vehicle || veh_live {
                    remote.seat_lost_since = None;
                } else if remote.seat_lost_since.is_none() {
                    remote.seat_lost_since = Some(ctx.now);
                }
                let seat_lost_grace = remote
                    .seat_lost_since
                    .is_none_or(|t| ctx.now.saturating_duration_since(t) < SEAT_LOST_GRACE);

                if remote_in_vehicle || copy.active_vehicle_ptr == 0 {
                    remote.seat_exit_since = None;
                } else if remote.seat_exit_since.is_none() {
                    remote.seat_exit_since = Some(ctx.now);
                }
                let seat_exit_grace = remote
                    .seat_exit_since
                    .is_none_or(|t| ctx.now.saturating_duration_since(t) < SEAT_EXIT_GRACE);

                let seated_vehicle_live = copy.active_vehicle_ptr != 0
                    && is_vehicle_live(veh_slab, copy.active_vehicle_ptr);

                let seat_decision = decide_vehicle_seat(&SeatInput {
                    remote_in_vehicle,
                    vehicle_net_id: target.vehicle_net_id,
                    seat: target.seat,
                    resolved_vehicle_entity: resolved_veh,
                    vehicle_is_live: veh_live,
                    currently_seated_veh: copy.active_vehicle_ptr,
                    currently_seated_net_id: remote.seated_net_id,
                    currently_seated_seat: copy.active_seat,
                    currently_hidden: remote.hidden_for_vehicle,
                    local_occupies_same_seat: local_same_seat,
                    seat_retry_due,
                    target_pos: target.pos,
                    seated_vehicle_live,
                    seat_lost_grace,
                    seat_exit_grace,
                });

                // Seat agreement for the `[smooth]` line (0.21.0): the copy in the player's seat,
                // looked at every 5th frame; a mismatch over a second gets its own line.
                {
                    let changed = remote.prev_target.is_some_and(|p| p.seat != target.seat || p.vehicle_net_id != target.vehicle_net_id);
                    let matches = (remote_in_vehicle && self.frame % 5 == 0).then(|| match &seat_decision {
                        SeatDecision::KeepInSeat { veh_entity, seat } => {
                            seat::copy_seat_check(gt, &ped_ctx, copy.entity, *veh_entity, *seat) != Some(false)
                        }
                        SeatDecision::WarpIntoSeat { .. } => false,
                        _ => true,
                    });
                    if remote.smooth.on_seat(ctx.now, matches, changed)
                        && let Some(log) = ctx.logger.or(self.logger.as_ref())
                    {
                        let seats = copy.active_vehicle_ptr != 0;
                        log.info(format!(
                            "[seat] '{}' (#{player_id}): copy not in the player's seat for over {} s (player seat {} in {:#x}; copy seated={seats} seat {:?}, decision {seat_decision:?})",
                            remote.name,
                            smooth::SEAT_OFF_LOG.as_secs(),
                            target.seat,
                            target.vehicle_net_id,
                            copy.active_seat,
                        ));
                    }
                }

                // Compare the kind only: hide variants carry a position that changes every frame.
                if remote.last_seat_decision != Some(std::mem::discriminant(&seat_decision)) {
                    remote.last_seat_decision = Some(std::mem::discriminant(&seat_decision));
                    let line = format!(
                        "[seat] '{}' (#{player_id}): {seat_decision:?} (remote_in_vehicle={remote_in_vehicle} net_id={:#x} seat={} found_vehicle={} vehicle_live={veh_live} copy_seated_in={:#x} hidden={} you_in_that_seat={local_same_seat})",
                        remote.name,
                        target.vehicle_net_id,
                        target.seat,
                        resolved_veh.is_some(),
                        copy.active_vehicle_ptr,
                        remote.hidden_for_vehicle,
                    );
                    if let Some(log) = ctx.logger.or(self.logger.as_ref()) {
                        log.info(line);
                    }
                }
                if !matches!(seat_decision, SeatDecision::WarpIntoSeat { .. }) && crate::coop::set_stand_in(player_id, None) {
                    seat_log = Some(format!("[coop] '{}' (#{player_id}): no story stand-in any more, the copy is shown", remote.name));
                }
                match seat_decision {
                    SeatDecision::OnFoot => {
                        remote.exit_task = None;
                        let last_car = std::mem::take(&mut remote.last_car);
                        if last_car != 0
                            && remote.enter_task.is_none()
                            && is_vehicle_live(veh_slab, last_car)
                            && seat::copy_in_any_seat(gt, &ped_ctx, copy.entity, last_car)
                        {
                            // Our books lost the seat but the game still has the copy inside.
                            let animated = seat::task_leave_vehicle(gt, &ped_ctx, copy.entity);
                            if !animated {
                                detach_ped_from_vehicle(gt, &ped_ctx, copy.entity);
                            }
                            seat_log = Some(format!("[seat] '{}' (#{player_id}): copy was still in the car, {}", remote.name, if animated { "getting it out" } else { "taken out" }));
                        }
                        if let Some((veh, _)) = remote.enter_task.take() {
                            // Remote got out before the copy got in: stop the entry (0.9.0 left it
                            // running, so the copy kept climbing in while walking away) and take
                            // it out again if the game already seated it.
                            seat::stop_copy_tasks(gt, &ped_ctx, copy.entity);
                            if seat::copy_in_any_seat(gt, &ped_ctx, copy.entity, veh) {
                                detach_ped_from_vehicle(gt, &ped_ctx, copy.entity);
                            }
                            copy.walk_hold = WalkHold::Normal;
                            copy.walker.reset_handback();
                            seat_log = Some(format!("[seat] '{}' (#{player_id}): car entry cancelled, remote is on foot", remote.name));
                        }
                        // 0.12.0 test: an entry stopped mid-way was finished by the game a moment
                        // later, so the copy sat in the car while our books said "on foot" and
                        // 2051 teleports in a row could not move it. Ask the game itself.
                        if remote.enter_task.is_none()
                            && remote.exit_task.is_none()
                            && copy.frame % seat::STUCK_IN_CAR_CHECK_FRAMES == 0
                            && seat::ped_seated_in_any_car(gt, &ped_ctx, copy.entity) == Some(true)
                        {
                            let ejected = seat::eject_from_car_now(gt, &ped_ctx, copy.entity);
                            if !ejected || seat::ped_seated_in_any_car(gt, &ped_ctx, copy.entity) == Some(true) {
                                detach_ped_from_vehicle(gt, &ped_ctx, copy.entity);
                            }
                            copy.walk_hold = WalkHold::Normal;
                            copy.walker.reset_handback();
                            let still = seat::ped_seated_in_any_car(gt, &ped_ctx, copy.entity);
                            seat_log = Some(format!(
                                "[seat] '{}' (#{player_id}): copy was left sitting in a car while the player is on foot: taken out (still in a car: {still:?})",
                                remote.name
                            ));
                        }
                        if remote.exclusive_driver_veh != 0 {
                            let old_veh = std::mem::take(&mut remote.exclusive_driver_veh);
                            if is_vehicle_live(veh_slab, old_veh) {
                                let _ = clear_vehicle_exclusive_drivers(
                                    gt,
                                    ctx.title_base,
                                    ctx.rvas,
                                    veh_slab,
                                    old_veh,
                                );
                            }
                        }
                    }
                    SeatDecision::DetachToOnFoot { unhide } => {
                        let remote_fell = sampled.state.has_flag(pflag::RAGDOLL);
                        let seat_now = copy.active_seat.and_then(|s| seat::copy_seat_check(gt, &ped_ctx, copy.entity, copy.active_vehicle_ptr, s));
                        let exiting = match remote.exit_task {
                            None if !unhide && !remote_fell && seat_now == Some(true) && seat::task_leave_vehicle(gt, &ped_ctx, copy.entity) => {
                                remote.exit_task = Some(ctx.now);
                                seat_log = Some(format!("[seat] '{}' (#{player_id}): copy gets out with the animation", remote.name));
                                true
                            }
                            Some(t) => {
                                let age = ctx.now.saturating_duration_since(t);
                                let done = seat_now != Some(true) || age >= seat::EXIT_TASK_MAX || remote_fell;
                                if done {
                                    remote.exit_task = None;
                                    if let Some(log) = ctx.logger.or(self.logger.as_ref()) {
                                        log.info(format!("[seat] '{}' (#{player_id}): {} after {:.1} s", remote.name, if seat_now == Some(true) { "still seated, taking the copy out" } else { "got out with the animation" }, age.as_secs_f32()));
                                    }
                                }
                                !done
                            }
                            None => false,
                        };
                        if exiting {
                            copy.walk_hold = WalkHold::InVehicle;
                            copy.walker.forget();
                        } else {
                        let old_veh = if remote.exclusive_driver_veh != 0 {
                            std::mem::take(&mut remote.exclusive_driver_veh)
                        } else if copy.active_seat == Some(0) {
                            copy.active_vehicle_ptr
                        } else {
                            0
                        };
                        if old_veh != 0 && is_vehicle_live(veh_slab, old_veh) {
                            let _ = clear_vehicle_exclusive_drivers(
                                gt,
                                ctx.title_base,
                                ctx.rvas,
                                veh_slab,
                                old_veh,
                            );
                        }
                        detach_ped_from_vehicle(gt, &ped_ctx, copy.entity);
                        if unhide {
                            unhide_ped_copy(gt, &ped_ctx, copy.entity);
                            remote.hidden_for_vehicle = false;
                        }
                        copy.active_vehicle_ptr = 0;
                        copy.active_seat = None;
                        remote.seated_net_id = None;
                        remote.seat_exit_since = None;
                        copy.walk_hold = WalkHold::Normal;
                        copy.walker.reset_handback();
                        remote.last_seat_try = None;
                        seat_log = Some(format!(
                            "[players] detached copy {:#x} for '{}' (#{player_id}) back to on-foot (cleared_excl={})",
                            copy.entity,
                            remote.name,
                            old_veh != 0,
                        ));
                        }
                    }
                    SeatDecision::UnhideToOnFoot => {
                        if remote.exclusive_driver_veh != 0 {
                            let old_veh = std::mem::take(&mut remote.exclusive_driver_veh);
                            if is_vehicle_live(veh_slab, old_veh) {
                                let _ = clear_vehicle_exclusive_drivers(
                                    gt,
                                    ctx.title_base,
                                    ctx.rvas,
                                    veh_slab,
                                    old_veh,
                                );
                            }
                        }
                        unhide_ped_copy(gt, &ped_ctx, copy.entity);
                        remote.hidden_for_vehicle = false;
                        remote.seated_net_id = None;
                        remote.seat_exit_since = None;
                        copy.walk_hold = WalkHold::Normal;
                        copy.walker.reset_handback();
                        remote.last_seat_try = None;
                    }
                    SeatDecision::WarpIntoSeat {
                        veh_entity,
                        seat,
                        unhide_first,
                    } => 'warp: {
                        // The mission seated the story's own Jason/Lucia where this player sits: it
                        // plays them there (shown), the copy stays hidden instead of fighting for the seat.
                        if let Some(stand_in) = seat::story_stand_in(gt, &ped_ctx, copy.entity, veh_entity, seat) {
                            if !remote.hidden_for_vehicle {
                                hide_ped_copy(gt, &ped_ctx, copy.entity);
                                remote.hidden_for_vehicle = true;
                            }
                            copy.walk_hold = WalkHold::InVehicle;
                            copy.walker.forget();
                            if crate::coop::set_stand_in(player_id, Some(stand_in)) {
                                use vicelink_game::natives::{self, Arg, rva};
                                if let Some(h) = vicelink_game::entity::get_script_handle(gt, ctx.title_base, ctx.rvas, stand_in) {
                                    let _ = natives::call(gt, ctx.title_base, ctx.rvas.get("native.set_entity_visible").unwrap_or(rva::SET_ENTITY_VISIBLE), &[Arg::Handle(h), Arg::Bool(true), Arg::Bool(false)]);
                                }
                                seat_log = Some(format!(
                                    "[coop] '{}' (#{player_id}): the story's own character {stand_in:#x} sits in seat {seat} of veh {veh_entity:#x}: it plays them there, the copy is hidden",
                                    remote.name
                                ));
                            }
                            break 'warp;
                        }
                        // Vehicles are Phase 4 scope: fall back to TaskOnly & unregister before warp.
                        remote.pose.unregister_and_invalidate(
                            self.pose_engine.as_deref(),
                            copy.entity,
                            remote.hidden_for_vehicle,
                            Some(gt),
                            Some(&ped_ctx),
                            true,
                        );
                        if unhide_first {
                            unhide_ped_copy(gt, &ped_ctx, copy.entity);
                            remote.hidden_for_vehicle = false;
                        }
                        let task_age = remote
                            .enter_task
                            .filter(|(v, _)| *v == veh_entity)
                            .map(|(_, t)| ctx.now.saturating_duration_since(t));
                        let near_car = || {
                            let here = read_copy_pos(ped_slab, copy.entity, ctx.rvas)?;
                            let car = veh_slab
                                .and_then(|s| read_position_in_slab(s, veh_entity as usize, ctx.rvas))
                                .or_else(|| read_position_veh(veh_entity as usize, ctx.rvas))?;
                            let d = ((here[0] - car[0]).powi(2) + (here[1] - car[1]).powi(2) + (here[2] - car[2]).powi(2)).sqrt();
                            Some(d).filter(|d| *d <= seat::ENTER_TASK_MAX_DIST_M)
                        };
                        // Seat change inside the same car (0.9.0: the copy ran the "get in" task from
                        // inside for 6 s). Take it out of its old seat first, then warp.
                        let moving_seats = task_age.is_none()
                            && seat::copy_in_any_seat(gt, &ped_ctx, copy.entity, veh_entity)
                            && !seat::copy_in_seat(gt, &ped_ctx, copy.entity, veh_entity, seat);
                        // 0.26.0: front passenger <-> driver slides over with the game's animation
                        // (0.25.x warped it out and back in). Bounded: warped after SHUFFLE_MAX.
                        let slide = remote.shuffle_task.filter(|&(v, s, _)| v == veh_entity && s == seat);
                        if slide.is_none() {
                            remote.shuffle_task = None;
                        }
                        let slid = slide.is_some() && seat::copy_in_seat(gt, &ped_ctx, copy.entity, veh_entity, seat);
                        if slid
                            && let Some((_, _, t)) = slide
                            && let Some(log) = ctx.logger.or(self.logger.as_ref())
                        {
                            log.info(format!("[seat] '{}' (#{player_id}): slid to seat {seat} after {:.1} s", remote.name, ctx.now.saturating_duration_since(t).as_secs_f32()));
                        }
                        if moving_seats && !slid {
                            match slide {
                                Some((_, _, t)) if ctx.now.saturating_duration_since(t) < layer::SHUFFLE_MAX => break 'warp,
                                Some(_) => {
                                    remote.shuffle_task = None;
                                    if let Some(log) = ctx.logger.or(self.logger.as_ref()) {
                                        log.info(format!("[seat] '{}' (#{player_id}): slide to seat {seat} not done after {} ms, seating the copy", remote.name, layer::SHUFFLE_MAX.as_millis()));
                                    }
                                }
                                None if copy.active_seat.is_some_and(|from| layer::can_slide(from, seat))
                                    && layer::task_shuffle_seat(gt, &ped_ctx, copy.entity, veh_entity) =>
                                {
                                    remote.shuffle_task = Some((veh_entity, seat, ctx.now));
                                    if let Some(log) = ctx.logger.or(self.logger.as_ref()) {
                                        log.info(format!("[seat] '{}' (#{player_id}): slides from seat {:?} to seat {seat} (game animation)", remote.name, copy.active_seat));
                                    }
                                    break 'warp;
                                }
                                None => {}
                            }
                        }
                        let moving_seats = moving_seats && !slid;
                        if moving_seats {
                            seat::stop_copy_tasks(gt, &ped_ctx, copy.entity);
                            detach_ped_from_vehicle(gt, &ped_ctx, copy.entity);
                            if let Some(log) = ctx.logger.or(self.logger.as_ref()) {
                                log.info(format!("[seat] '{}' (#{player_id}): moves to seat {seat} in the same car", remote.name));
                            }
                        }
                        // Only while the player is still getting in: one already seated (the copy
                        // fell out of its seat, 0.16.0 test) is warped back, not walked in for 6 s.
                        let start_task = task_age.is_none()
                            && !moving_seats
                            && target.state_id == PedDiscreteState::EnteringVehicle
                            && seat::enter_anim_enabled()
                            && copy.active_vehicle_ptr == 0
                            && !unhide_first
                            && !remote.hidden_for_vehicle;
                        let started = if start_task
                            && let Some(d) = near_car()
                        {
                                seat_log = Some(format!(
                                    "[seat] '{}' (#{player_id}): copy {:#x} walks into veh {veh_entity:#x} seat {seat} ({d:.1} m, real entry, warp after {} s)",
                                    remote.name,
                                    copy.entity,
                                    seat::ENTER_TASK_MAX.as_secs()
                                ));
                                seat::task_enter_vehicle(gt, &ped_ctx, copy.entity, veh_entity, seat)
                        } else {
                            false
                        };
                        // The game seated the copy itself: the animation finished, nothing to warp.
                        let in_by_anim = slid || (task_age.is_some() && seat::copy_in_seat(gt, &ped_ctx, copy.entity, veh_entity, seat));
                        if slid {
                            remote.shuffle_task = None;
                        }
                        let mut entry_note: Option<String> = None;
                        if started {
                            remote.enter_task = Some((veh_entity, ctx.now));
                            copy.walk_hold = WalkHold::InVehicle;
                            copy.walker.forget();
                        } else if !in_by_anim
                            && task_age.is_some_and(|a| a < seat::ENTER_TASK_MAX)
                            // 0.22.0: the player already sits (0.21.0 test: the copy was still
                            // climbing, "on top of the car", while the real player drove off).
                            && !(target.state_id != PedDiscreteState::EnteringVehicle && task_age.is_some_and(|a| a >= seat::ENTER_SEATED_GRACE))
                        {
                            // Entry animation still playing.
                        } else {
                        if let Some(age) = task_age {
                            remote.enter_task = None;
                            entry_note = Some(if in_by_anim {
                                format!("[seat] '{}' (#{player_id}): got in with the animation after {:.1} s", remote.name, age.as_secs_f32())
                            } else if age < seat::ENTER_TASK_MAX {
                                seat::stop_copy_tasks(gt, &ped_ctx, copy.entity);
                                format!("[seat] '{}' (#{player_id}): the player sits already, entry cut after {:.1} s, seating the copy", remote.name, age.as_secs_f32())
                            } else {
                                // Warping mid-task left copies standing in the moving car: stop the task first.
                                seat::stop_copy_tasks(gt, &ped_ctx, copy.entity);
                                format!("[seat] '{}' (#{player_id}): entry not done after {} s, tasks stopped, seating the copy", remote.name, seat::ENTER_TASK_MAX.as_secs())
                            });
                        }
                        if let Some(note) = entry_note.take()
                            && let Some(log) = ctx.logger.or(self.logger.as_ref())
                        {
                            log.info(note);
                        }
                        remote.last_seat_try = Some(ctx.now);
                        if in_by_anim || warp_ped_into_vehicle_seat(gt, &ped_ctx, copy.entity, veh_entity, seat) {
                            let mut excl_ok = false;
                            if seat == 0 {
                                let _ = configure_friendly_copy_ped(gt, &ped_ctx, copy);
                                if remote.exclusive_driver_veh != 0
                                    && remote.exclusive_driver_veh != veh_entity
                                    && is_vehicle_live(veh_slab, remote.exclusive_driver_veh)
                                {
                                    let _ = clear_vehicle_exclusive_drivers(
                                        gt,
                                        ctx.title_base,
                                        ctx.rvas,
                                        veh_slab,
                                        remote.exclusive_driver_veh,
                                    );
                                }
                                excl_ok = set_vehicle_exclusive_driver(
                                    gt,
                                    ctx.title_base,
                                    ctx.rvas,
                                    veh_slab,
                                    veh_entity,
                                    copy.entity,
                                );
                                remote.exclusive_driver_veh = if excl_ok { veh_entity } else { 0 };
                            } else if remote.exclusive_driver_veh != 0 {
                                let old_veh = std::mem::take(&mut remote.exclusive_driver_veh);
                                if is_vehicle_live(veh_slab, old_veh) {
                                    let _ = clear_vehicle_exclusive_drivers(
                                        gt,
                                        ctx.title_base,
                                        ctx.rvas,
                                        veh_slab,
                                        old_veh,
                                    );
                                }
                            }
                            copy.active_vehicle_ptr = veh_entity;
                            copy.active_seat = Some(seat);
                            // 0.26.0: the game must not move a passenger copy into the driver's seat.
                            if seat != 0 {
                                let _ = layer::keep_no_auto_shuffle(gt, &ped_ctx, copy.entity, true);
                            }
                            remote.last_car = veh_entity;
                            remote.seated_net_id =
                                (target.vehicle_net_id != 0).then_some(target.vehicle_net_id);
                            remote.seat_exit_since = None;
                            copy.walk_hold = WalkHold::InVehicle;
                            copy.walker.forget();
                            seat_log = Some(format!(
                                "[players] seated copy {:#x} for '{}' (#{player_id}) in veh {veh_entity:#x} (net_id={}, seat={seat}, excl_driver={excl_ok})",
                                copy.entity, remote.name, target.vehicle_net_id
                            ));
                        } else {
                            // Warp failed: keep hidden near vehicle until next retry (bounded).
                            if !remote.hidden_for_vehicle {
                                hide_ped_copy(gt, &ped_ctx, copy.entity);
                                remote.hidden_for_vehicle = true;
                            }
                            if note_in_window(&mut remote.reseats, ctx.now, SEAT_LOOP_MAX, SEAT_LOOP_WINDOW) {
                                remote.seat_given_up = true;
                                seat_log = Some(format!(
                                    "[seat] player #{player_id}: gave up seating the copy after {}: the game refuses the seat; it stays hidden by the car",
                                    remote.reseats.summary(ctx.now)
                                ));
                            }
                            copy.walk_hold = WalkHold::InVehicle;
                            copy.walker.forget();
                        }
                        }
                    }
                    SeatDecision::KeepInSeat { veh_entity, seat } => {
                        copy.walk_hold = WalkHold::InVehicle;
                        copy.walker.forget();
                        let settled = remote.last_seat_try.is_none_or(|t| ctx.now.saturating_duration_since(t) >= seat::SEATED_CHECK_AFTER);
                        if settled
                            && self.frame % seat::SEATED_CHECK_FRAMES == 0
                            && seat::copy_seat_check(gt, &ped_ctx, copy.entity, veh_entity, seat) == Some(false)
                        {
                            // Our books say seated, the game says not: the copy would stand in the
                            // moving car. Forget the seat so the next frame seats it again.
                            seat::stop_copy_tasks(gt, &ped_ctx, copy.entity);
                            copy.active_vehicle_ptr = 0;
                            copy.active_seat = None;
                            remote.seated_net_id = None;
                            remote.last_seat_try = None;
                            seat_log = Some(if note_in_window(&mut remote.reseats, ctx.now, SEAT_LOOP_MAX, SEAT_LOOP_WINDOW) {
                                // 0.20.0: it keeps falling out: hidden by the car, not warped again.
                                remote.seat_given_up = true;
                                if !remote.hidden_for_vehicle {
                                    hide_ped_copy(gt, &ped_ctx, copy.entity);
                                    remote.hidden_for_vehicle = true;
                                }
                                format!(
                                    "[seat] player #{player_id}: gave up seating the copy after {}: it does not stay in seat {seat}; it stays hidden by the car",
                                    remote.reseats.summary(ctx.now)
                                )
                            } else {
                                format!(
                                    "[seat] '{}' (#{player_id}): copy {:#x} is no longer in seat {seat} of veh {veh_entity:#x}: seating it again",
                                    remote.name, copy.entity
                                )
                            });
                        }
                        if seat == 0 && is_vehicle_live(veh_slab, veh_entity) {
                            let need_reassert = remote.exclusive_driver_veh != veh_entity
                                || (self.frame % 15 == 0
                                    && read_vehicle_exclusive_driver_raw(
                                        gt,
                                        ctx.title_base,
                                        ctx.rvas,
                                        veh_slab,
                                        veh_entity,
                                    )
                                    .is_none());
                            if need_reassert {
                                if set_vehicle_exclusive_driver(
                                    gt,
                                    ctx.title_base,
                                    ctx.rvas,
                                    veh_slab,
                                    veh_entity,
                                    copy.entity,
                                ) {
                                    remote.exclusive_driver_veh = veh_entity;
                                }
                            }
                        } else if seat != 0 && remote.exclusive_driver_veh != 0 {
                            let old_veh = std::mem::take(&mut remote.exclusive_driver_veh);
                            if is_vehicle_live(veh_slab, old_veh) {
                                let _ = clear_vehicle_exclusive_drivers(
                                    gt,
                                    ctx.title_base,
                                    ctx.rvas,
                                    veh_slab,
                                    old_veh,
                                );
                            }
                        }
                        if remote_in_vehicle
                            && target.vehicle_net_id != 0
                            && resolved_veh.is_none()
                            && seated_vehicle_live
                            && remote.last_veh_miss_log.is_none_or(|t| {
                                ctx.now.saturating_duration_since(t) >= VEH_LOOKUP_MISS_LOG_COOLDOWN
                            })
                        {
                            remote.last_veh_miss_log = Some(ctx.now);
                            seat_log = Some(format!(
                                "[players] vehicle lookup miss for '{}' (#{player_id}) while seated in live veh {:#x} (net_id={}, seated_net_id={:?}, world_vehs={}, tid={:?}) -> staying seated",
                                remote.name,
                                copy.active_vehicle_ptr,
                                target.vehicle_net_id,
                                remote.seated_net_id,
                                world_veh_count,
                                std::thread::current().id(),
                            ));
                        }
                    }
                    SeatDecision::DetachAndHide { pos } => {
                        remote.pose.unregister_and_invalidate(
                            self.pose_engine.as_deref(),
                            copy.entity,
                            remote.hidden_for_vehicle,
                            Some(gt),
                            Some(&ped_ctx),
                            true,
                        );
                        let old_veh = if remote.exclusive_driver_veh != 0 {
                            std::mem::take(&mut remote.exclusive_driver_veh)
                        } else if copy.active_seat == Some(0) {
                            copy.active_vehicle_ptr
                        } else {
                            0
                        };
                        if old_veh != 0 && is_vehicle_live(veh_slab, old_veh) {
                            let _ = clear_vehicle_exclusive_drivers(
                                gt,
                                ctx.title_base,
                                ctx.rvas,
                                veh_slab,
                                old_veh,
                            );
                        }
                        seat_log = Some(format!(
                            "[players] pulled copy {:#x} for '{}' (#{player_id}) out of veh {:#x} and hid it (net_id={}, seated_net_id={:?}, resolved={}, live={veh_live}, seated_live={seated_vehicle_live}, world_vehs={world_veh_count})",
                            copy.entity, remote.name, copy.active_vehicle_ptr, target.vehicle_net_id,
                            remote.seated_net_id, resolved_veh.is_some()
                        ));
                        detach_ped_from_vehicle(gt, &ped_ctx, copy.entity);
                        copy.active_vehicle_ptr = 0;
                        copy.active_seat = None;
                        remote.seated_net_id = None;
                        remote.seat_exit_since = None;
                        if !remote.hidden_for_vehicle {
                            hide_ped_copy(gt, &ped_ctx, copy.entity);
                            remote.hidden_for_vehicle = true;
                        }
                        copy.walk_hold = WalkHold::InVehicle;
                        copy.walker.forget();
                        let here = read_copy_pos(ped_slab, copy.entity, ctx.rvas);
                        park_hidden_ped_near(gt, &ped_ctx, copy.entity, here, pos);
                    }
                    SeatDecision::HideNearPosition {
                        pos,
                        apply_hide_flags,
                    } => {
                        remote.pose.unregister_and_invalidate(
                            self.pose_engine.as_deref(),
                            copy.entity,
                            remote.hidden_for_vehicle,
                            Some(gt),
                            Some(&ped_ctx),
                            true,
                        );
                        if remote.exclusive_driver_veh != 0 {
                            let old_veh = std::mem::take(&mut remote.exclusive_driver_veh);
                            if is_vehicle_live(veh_slab, old_veh) {
                                let _ = clear_vehicle_exclusive_drivers(
                                    gt,
                                    ctx.title_base,
                                    ctx.rvas,
                                    veh_slab,
                                    old_veh,
                                );
                            }
                        }
                        if apply_hide_flags {
                            hide_ped_copy(gt, &ped_ctx, copy.entity);
                            remote.hidden_for_vehicle = true;
                        }
                        copy.walk_hold = WalkHold::InVehicle;
                        copy.walker.forget();
                        let here = read_copy_pos(ped_slab, copy.entity, ctx.rvas);
                        park_hidden_ped_near(gt, &ped_ctx, copy.entity, here, pos);
                    }
                }

                // 6c-pose. Sample `PoseTrack` on the exact same `t_play = sampled.at_ms` clock,
                // decode same-model (`LocalPoseFrame`, LIVE-relative clothing reattach) or
                // cross-model (`RestNormalized`) fallback, lazily acquire `PoseHookEngine` on the
                // first pose-driven copy, and step `TaskOnly <-> PoseDriven <-> BlendingOut`.
                let t_pose_rx = Instant::now();
                if sampled.snapped {
                    remote.pose.track.reset_on_snap();
                }
                let pose_sync_enabled =
                    live_pose_sync() && (self.negotiated_caps & caps::PED_POSE) != 0;
                let looks_busy = self.looks_queue.has_pending_for(copy.entity);
                // 0.21.0: seated copies take the pose too (SixM); a copy parked hidden does not.
                // While the copy plays its own get-in animation the pose stays off: the seat code
                // turned it off every frame and it came back the next (0.25.0 test: 280 restarts,
                // the copy shook all the way to the door).
                let vehicle_blocked = remote.hidden_for_vehicle || remote.enter_task.is_some();
                let _ = remote_in_vehicle;

                let mut frame_pose = None;
                let mut pose_path_label = "none";

                if pose_sync_enabled
                    && !vehicle_blocked
                    && !remote_is_dead
                    && !looks_busy
                    && crate::pose::frame::hooked()
                    && !remote.pose.track.is_empty()
                    && remote
                        .pose
                        .track
                        .sample_into(sampled.at_ms, &mut self.sampled_pose_scratch)
                {
                    let chain = resolve_ped_skeleton_chain(
                        gt,
                        ctx.title_base,
                        ctx.rvas,
                        copy.entity,
                    );
                    if chain.is_valid() {
                        let need_rebuild = match remote.pose.cache.as_mut() {
                            Some(cache) => match refresh_skeleton_cache(
                                cache,
                                chain.skel,
                                copy.model_hash,
                            ) {
                                SkeletonRefresh::Unchanged => false,
                                SkeletonRefresh::ClothingUpdated => {
                                    remote.pose.topo_gen = remote.pose.topo_gen.wrapping_add(1);
                                    remote.pose.skel_set = resolve_ped_skeleton_set(
                                        gt,
                                        ctx.title_base,
                                        ctx.rvas,
                                        copy.entity,
                                    );
                                    false
                                }
                                SkeletonRefresh::RebuildRequired => true,
                            },
                            None => true,
                        };
                        if need_rebuild {
                            remote.pose.cache = build_skeleton_cache(
                                gt,
                                ctx.title_base,
                                ctx.rvas,
                                chain.skel,
                                copy.model_hash,
                            );
                            if remote.pose.cache.is_some() {
                                remote.pose.topo_gen = remote.pose.topo_gen.wrapping_add(1);
                                // The rig print, as the sender names its bone set (0.21.0).
                                remote.pose.bone_set_id = crate::pose::frame::rig_of(chain.skel)
                                    .map_or(0, |(_, print)| print.max(2));
                                remote.pose.skel_set = resolve_ped_skeleton_set(
                                    gt,
                                    ctx.title_base,
                                    ctx.rvas,
                                    copy.entity,
                                );
                            } else {
                                remote.pose.bone_set_id = 0;
                                remote.pose.skel_set = PedSkeletonSet::default();
                            }
                        } else if remote.pose.skel_set.count == 0 || self.frame % 30 == 0 {
                            let refreshed = resolve_ped_skeleton_set(
                                gt,
                                ctx.title_base,
                                ctx.rvas,
                                copy.entity,
                            );
                            if refreshed.count > 0 {
                                remote.pose.skel_set = refreshed;
                            }
                        }

                        // Same model and rig only (SixM): bone numbers mean the same bones.
                        let pose = &self.sampled_pose_scratch;
                        if let Some(ref cache) = remote.pose.cache
                            && remote.pose.bone_set_id != 0
                            && pose.model_hash == copy.model_hash
                            && pose.bone_set_id == remote.pose.bone_set_id
                            && !pose.is_cross_model_palette()
                            && !pose.bones.is_empty()
                            && let Some((shared, print)) = crate::pose::frame::rig_of(cache.header.skel)
                        {
                            let mut rot = vec![None; shared];
                            for &(i, q) in &pose.bones {
                                if let Some(r) = rot.get_mut(usize::from(i)) {
                                    *r = Some(q);
                                }
                            }
                            let pos = pose.positions.iter().map(|&(i, p)| (usize::from(i), p)).collect();
                            frame_pose = Some((cache.header.skel, rot, pos, crate::pose::frame::rig_bones(print, shared)));
                            pose_path_label = "skeleton_build";
                        }
                    }
                }

                if frame_pose.is_none() && pose_sync_enabled && !remote_is_dead {
                    use smooth::PoseSkip;
                    let p = &self.sampled_pose_scratch;
                    remote.smooth.on_pose_skip(if !crate::pose::frame::hooked() {
                        PoseSkip::NoHooks
                    } else if vehicle_blocked || looks_busy {
                        PoseSkip::Hidden
                    } else if remote.pose.track.is_empty() || p.bones.is_empty() {
                        PoseSkip::NoPose
                    } else if p.model_hash != copy.model_hash {
                        PoseSkip::OtherModel
                    } else if remote.pose.bone_set_id != 0 && p.bone_set_id != remote.pose.bone_set_id {
                        PoseSkip::OtherRig
                    } else {
                        PoseSkip::NoSkeleton
                    });
                }
                let has_valid_pose = frame_pose.is_some();
                let pose_step = remote.pose.mode.step(PoseModeInput {
                    pose_sync_enabled: pose_sync_enabled && !looks_busy && !vehicle_blocked,
                    remote_is_dead,
                    has_valid_pose,
                    pose_age_ms: remote.pose.track.age_ms(ctx.now),
                    dt_ms: ctx.dt_secs * 1000.0,
                });

                if pose_step.is_pose_active()
                    && let Some((skel, rot, pos, bones)) = frame_pose
                {
                    // Our own hit shows the game's reaction (SixM): the pose lets go for 160 ms,
                    // then comes back over 80 ms.
                    // 0.25.1: not while they fight with fists or a melee weapon. The 2-player log
                    // showed the pose let go 119 times in one 30 s fist fight, so the copy stood in
                    // its idle task instead of throwing their punches.
                    let close_fight = matches!(
                        crate::weapons::class_of(sampled.state.weapon_hash),
                        Some(crate::weapons::WeaponClass::Unarmed | crate::weapons::WeaponClass::Melee)
                    );
                    let hit_weight = remote.flinch.filter(|_| !close_fight).map_or(1.0, |f| {
                        let e = (local_now_ms - f.at_ms) as f32;
                        ((e - 160.0) / 80.0).clamp(0.0, 1.0)
                    });
                    if hit_weight >= 1.0 {
                        remote.flinch = None;
                    }
                    remote.smooth.on_pose(self.sampled_pose_scratch.holding, bones.known(), hit_weight < 1.0);
                    // Gun to the posed hand: near 0 once the game's own skeleton holds the pose.
                    if sampled.state.weapon_hash != 0
                        && self.frame % 10 == 0
                        && let Some(cache) = remote.pose.cache.as_ref()
                        && let Some(m) = gun_hand_gap(gt, ctx.title_base, ctx.rvas, copy.entity, cache)
                    {
                        remote.smooth.on_gun_gap(m);
                    }
                    crate::pose::frame::publish(skel, crate::pose::frame::FramePose {
                        rot,
                        pos,
                        weight: pose_step.blend_weight * hit_weight,
                        bones,
                        at: Instant::now(),
                    });
                } else {
                    remote.pose.release_slot_only(self.pose_engine.as_deref());
                }

                let ragdoll = sampled.state.has_flag(pflag::RAGDOLL) || sampled.state.state_id == PlayerDiscreteState::Ragdoll;
                let in_ragdoll = ragdoll && pose_step.mode != PoseMode::TaskOnly;
                if in_ragdoll && !remote.pose_in_ragdoll {
                    if let Some(log) = ctx.logger.or(self.logger.as_ref()) {
                        log.info(format!(
                            "[players] pose of '{}' (#{player_id}) drives the copy while they ragdoll (state {:?}, mode {:?}, w={:.2})",
                            remote.name, sampled.state.state_id, pose_step.mode, pose_step.blend_weight
                        ));
                    }
                }
                remote.pose_in_ragdoll = in_ragdoll;
                if pose_step.mode != remote.pose.last_mode_logged {
                    let prev_logged = remote.pose.last_mode_logged;
                    remote.pose.last_mode_logged = pose_step.mode;
                    pose_log = Some(format!(
                        "[players] pose mode for '{}' (#{player_id}): {prev_logged:?} -> {:?} (path={pose_path_label}, w={:.2}, slot={:?}, skels={}, bones={}, core_min={})",
                        remote.name,
                        pose_step.mode,
                        pose_step.blend_weight,
                        remote.pose.slot,
                        remote.pose.skel_set.count,
                        self.sampled_pose_scratch.bones.len(),
                        CORE_BONE_COUNT,
                    ));
                }

                if pose_sync_enabled {
                    pose_sync_us_total =
                        pose_sync_us_total.saturating_add(t_pose_rx.elapsed().as_micros() as u64);
                }

                // 0.21.0: never frozen or placed by hand (SixM): the copy walks with its tasks
                // and the pose sits on top, so jumps, ragdolls and collisions stay the game's.
                let use_kinematic_root = false;

                // Discrete edges (jump/climb/vault/ragdoll/aim/stance/death); seat handled above.
                // On first live observation after spawn, baseline takeoff/air flags from `target`
                // so jumps/climbs that began before the copy spawned do not replay spuriously,
                // while still letting initial stance/emote/death apply cleanly.
                let prev = remote.prev_target.unwrap_or_else(|| first_prev_target(&target));
                let disc_opts = DiscreteApplyOptions {
                    sync_jump: !use_kinematic_root,
                    sync_ragdoll: !use_kinematic_root,
                    sync_vehicle_seat: false,
                    enable_unverified_natives: false,
                    ..DiscreteApplyOptions::default()
                };
                // A shot right after a weapon change: the copy may not hold that gun yet, and the
                // game then fires its stand-in gun with its own sound (0.25.0 test). The shots wait
                // for the gun up to SHOT_HOLD, then go as they are.
                let mut target = target;
                let gun = !matches!(
                    crate::weapons::class_of(target.weapon_hash),
                    None | Some(crate::weapons::WeaponClass::Unarmed | crate::weapons::WeaponClass::Melee | crate::weapons::WeaponClass::Thrown | crate::weapons::WeaponClass::Sports | crate::weapons::WeaponClass::Tool)
                );
                if target.shot_count != prev.shot_count
                    && gun
                    && remote.exit_task.is_none()
                    && vicelink_game::ped::read_ped_weapon_hash(gt, &ped_ctx, copy.entity_id) != target.weapon_hash
                    && ctx.now.saturating_duration_since(*remote.shot_hold_since.get_or_insert(ctx.now)) < SHOT_HOLD
                {
                    target.shot_count = prev.shot_count;
                } else {
                    remote.shot_hold_since = None;
                }
                // While the copy plays its get-out animation, on-foot tasks would cancel it.
                // A throw from the copy is new (0.25.0): under the crash guard, so a game that
                // falls over on it turns throws off at the next start and keeps the rest.
                if target.state_id == PedDiscreteState::Parachuting && prev.state_id != PedDiscreteState::Parachuting {
                    let r = open_copy_parachute(gt, &ped_ctx, copy.entity);
                    remote.parachute_check = Some(ctx.now);
                    log_line(ctx.logger.or(self.logger.as_ref()), format!(
                        "[players] '{}' (#{player_id}) opened a parachute: their copy opens one ({})",
                        remote.name,
                        match r { Some(true) => "done", Some(false) => "the call failed", None => "off after a crash" }
                    ));
                }
                if remote.parachute_check.is_some_and(|t| ctx.now.saturating_duration_since(t) >= std::time::Duration::from_secs(1)) {
                    remote.parachute_check = None;
                    let st = copy_parachute_state(gt, &ped_ctx, copy.entity);
                    log_line(ctx.logger.or(self.logger.as_ref()), format!(
                        "[players] '{}' (#{player_id}) copy's parachute a second later: state {st:?} (1 opening, 2 open; -1 or 0 none)",
                        remote.name
                    ));
                }
                let throwing = target.shot_count != prev.shot_count
                    && crate::weapons::class_of(target.weapon_hash) == Some(crate::weapons::WeaponClass::Thrown);
                let disc_out = if remote.exit_task.is_some() {
                    Default::default()
                } else if throwing {
                    crate::crash_guard::run("remote-throw", || apply_discrete_state(gt, &ped_ctx, copy, &prev, &target, disc_opts))
                        .unwrap_or_else(|| {
                            let mut held = target;
                            held.shot_count = prev.shot_count;
                            apply_discrete_state(gt, &ped_ctx, copy, &prev, &held, disc_opts)
                        })
                } else {
                    apply_discrete_state(gt, &ped_ctx, copy, &prev, &target, disc_opts)
                };
                let thrown_now = crate::weapons::class_of(target.weapon_hash) == Some(crate::weapons::WeaponClass::Thrown);
                if disc_out.bullets_fired > 0 && thrown_now {
                    // Their grenade, thrown here from their copy (0.25.0): its blast is theirs to report.
                    crate::sync::combat::note_mirrored_blast_for(ctx.now, crate::sync::combat::MIRRORED_THROW_WINDOW);
                    rocket_log = Some(format!(
                        "[projectile] '{}' (#{player_id}) threw {} x {:#x} from their copy; explosions here are not reported for {} s",
                        remote.name,
                        disc_out.bullets_fired,
                        target.weapon_hash,
                        crate::sync::combat::MIRRORED_THROW_WINDOW.as_secs()
                    ));
                }
                if disc_out.bullets_fired > 0
                    && crate::weapons::class_of(target.weapon_hash) == Some(crate::weapons::WeaponClass::Launcher)
                {
                    crate::sync::combat::note_mirrored_blast(ctx.now);
                    rocket_log = Some(format!(
                        "[projectile] fired {} rocket(s) of '{}' (#{player_id}) from their copy (weapon {:#x}); explosions here are not reported for {} s",
                        disc_out.bullets_fired,
                        remote.name,
                        target.weapon_hash,
                        crate::sync::combat::MIRRORED_BLAST_WINDOW.as_secs()
                    ));
                }
                if disc_out.bullets_fired > 0 {
                    self.combat.counters.bullets_mirrored += u32::from(disc_out.bullets_fired);
                    // Logged to match odd-sounding shots against the copy's hand in the next test.
                    if vicelink_game::ped::read_ped_weapon_hash(gt, &ped_ctx, copy.entity_id) != target.weapon_hash {
                        remote.smooth.on_shots_without_gun(disc_out.bullets_fired);
                    }
                }
                let skipped = if remote.exit_task.is_some() { target.shot_count.wrapping_sub(prev.shot_count) } else { 0 };
                let late = remote.track.take_late_shots();
                if (disc_out.bullets_fired, disc_out.bullets_dropped + late, skipped) != (0, 0, 0) {
                    remote.smooth.on_shots(disc_out.bullets_fired, disc_out.bullets_dropped + late, skipped);
                }
                // The copy's gun is read only on a frame it fired.
                let copy_weapon = if disc_out.bullets_fired > 0 { vicelink_game::ped::read_ped_weapon_hash(gt, &ped_ctx, copy.entity_id) } else { 0 };
                for line in remote_diagnostics(player_id, &remote.name, &target, disc_out.bullets_fired, copy_weapon) {
                    log_line(ctx.logger.or(self.logger.as_ref()), line);
                }
                if disc_out.stance_changed {
                    // 0.22.1: crouching reached the other side (`[remote] ... crouching`) but
                    // nothing said whether the copy was told to crouch.
                    stance_log = Some(format!("[players] copy of '{}' (#{player_id}) stance -> {:?}", remote.name, copy.applied_stance));
                }
                if let Some(on) = disc_out.drive_by_aim {
                    drive_by_log = Some(format!(
                        "[players] copy of '{}' (#{player_id}) {} (weapon={:#x})",
                        remote.name,
                        if on { "leans out to aim from the car" } else { "stops aiming from the car" },
                        target.weapon_hash
                    ));
                }
                let jump_diag = disc_out.jump_edge_status.or_else(|| {
                    disc_out
                        .air_entered_fallback
                        .then_some(JumpEdgeStatus::Fallback("did_not_engage_12f"))
                });
                if let Some(status) = jump_diag
                    && remote.last_jump_edge_log.is_none_or(|t| {
                        ctx.now.saturating_duration_since(t) >= JUMP_EDGE_LOG_COOLDOWN
                    })
                {
                    remote.last_jump_edge_log = Some(ctx.now);
                    let speed = speed_xy(target.vel);
                    let dist = disc_out.jump_edge_dist_m.unwrap_or_else(|| {
                        read_copy_pos(ped_slab, copy.entity, ctx.rvas)
                            .map_or(-1.0, |h| dist_3d(h, target.pos))
                    });
                    let verdict = match status {
                        JumpEdgeStatus::Triggered => "triggered".to_string(),
                        JumpEdgeStatus::Fallback(reason) => format!("fallback({reason})"),
                        JumpEdgeStatus::Blocked(reason) => format!("blocked({reason})"),
                    };
                    jump_log = Some(format!(
                        "[players] jump edge for '{}' (speed={speed:.2} dist={dist:.2}) -> {verdict}",
                        remote.name
                    ));
                }

                // On-foot root motion:
                // - `PoseDriven`: kinematic root placement on the exact same `t_play` target
                //   (with physics frozen so gravity never fights jumps/climbs/vaults/ragdolls,
                //   while `pelvis_delta_m` drives vertical hip shift inside the skeleton and the
                //   copy's underlying task animation stays alive underneath).
                // - `BlendingOut` / `TaskOnly`: unfreeze physics & hand straight back to
                //   `apply_copy_movement` so the copy walks/runs smoothly as bones blend out.
                if seat_decision.run_on_foot_movement() && !remote_is_dead && remote.exit_task.is_none() {
                    let was_pose_phys = remote.pose.phys_frozen
                        || remote.pose.ragdoll_disabled
                        || remote.pose.collision_disabled;
                    if was_pose_phys {
                        remote.pose.restore_physics(
                            copy.entity,
                            remote.hidden_for_vehicle,
                            gt,
                            &ped_ctx,
                        );
                        copy.walker.reset_handback();
                    }
                    let mv = apply_copy_movement(
                        gt,
                        &ped_ctx,
                        copy,
                        &target,
                        &mut self.order_budget,
                        ctx.dt_secs,
                    );
                    remote.smooth.on_error(mv.err_m);
                    if crate::coop::active()
                        && remote.coop_at.is_none_or(|t| ctx.now.saturating_duration_since(t) >= COOP_SNAPSHOT_EVERY)
                        && let Some(l) = ctx.logger.or(self.logger.as_ref())
                    {
                        remote.coop_at = Some(ctx.now);
                        let st = &sampled.state;
                        l.coop(format!(
                            "[coop] '{}' (#{player_id}): {} at ({:.2}, {:.2}, {:.2}) heading {:.0} speed {:.1} model {:#018x}; copy {:#x} is {:.2} m off",
                            remote.name, describe_player_state(st), st.pos[0], st.pos[1], st.pos[2], st.heading_deg,
                            vicelink_mp_proto::vec3_len(st.vel), st.model_hash, copy.entity, mv.err_m
                        ));
                    }
                    if let Some(reason) = mv.snapped {
                        remote.smooth.on_teleport();
                        self.diag.teleports = self.diag.teleports.saturating_add(1);
                        teleport_log = Some(format!(
                            "[players] teleported copy {:#x} for '{}' (#{player_id}) err={:.2}m thresh={:.2}m ({reason:?})",
                            copy.entity, remote.name, mv.err_m, mv.snap_threshold_m
                        ));
                    }
                } else if remote.pose.phys_frozen
                    || remote.pose.ragdoll_disabled
                    || remote.pose.collision_disabled
                {
                    remote.pose.restore_physics(
                        copy.entity,
                        remote.hidden_for_vehicle,
                        gt,
                        &ped_ctx,
                    );
                }

                remote.prev_target = Some(target);
                remote.was_remote_dead = remote_is_dead;

                // 6d. Apply & verify received MetaPed looks on the live copy (within frame budget).
                if !ctx.budget.overrun() {
                    let copy_entity = copy.entity;
                    let copy_ent_id = copy.entity_id;
                    let remote_name = remote.name.clone();
                    match remote
                        .looks
                        .poll_action(copy_entity, just_spawned_with_outfit, ctx.now)
                    {
                        RemoteLooksAction::None => {}
                        RemoteLooksAction::ApplyOutfit {
                            version,
                            outfit_hash,
                            item_count,
                        } => {
                            // Unregister pose slot & invalidate skeleton cache BEFORE outfit swap.
                            remote.pose.unregister_and_invalidate(
                                self.pose_engine.as_deref(),
                                copy_entity,
                                remote.hidden_for_vehicle,
                                Some(gt),
                                Some(&ped_ctx),
                                true,
                            );
                            let res = apply_ped_outfit(gt, &ped_ctx, copy_entity, outfit_hash);
                            match res {
                                OutfitApplyResult::Applied(_) => {
                                    remote.looks.on_outfit_applied(true, ctx.now);
                                    if item_count == 0 && remote.looks.allow_log(ctx.now) {
                                        looks_log = Some(format!(
                                            "[players] looks applied to player {player_id} ('{remote_name}') v{version}: outfit={outfit_hash:#x} 0/0 items"
                                        ));
                                    }
                                }
                                OutfitApplyResult::MissingRva(key) => {
                                    remote.looks.on_outfit_applied(false, ctx.now);
                                    if self.missing_rva_log.should_log(key) {
                                        looks_log = Some(format!(
                                            "[players] looks outfit skipped: missing rvas key '{key}'"
                                        ));
                                    }
                                }
                                other => {
                                    remote.looks.on_outfit_applied(false, ctx.now);
                                    if remote.looks.allow_log(ctx.now) {
                                        looks_log = Some(format!(
                                            "[players] looks outfit for player {player_id} ('{remote_name}') v{version} outfit={outfit_hash:#x} skipped ({other:?})"
                                        ));
                                    }
                                }
                            }
                        }
                        RemoteLooksAction::RunItemRound {
                            version,
                            round,
                            want,
                        } => {
                            if let Some(missing_key) = check_item_rvas(ctx.rvas) {
                                remote.looks.disable_items();
                                if self.missing_rva_log.should_log(missing_key) {
                                    looks_log = Some(format!(
                                        "[players] looks items skipped (outfit only): missing rvas key '{missing_key}'"
                                    ));
                                }
                            } else if let Some(worn) = read_worn_items(gt, &ped_ctx, copy_entity) {
                                let plan = plan_dress(&want, &worn);
                                if !plan.take_off.is_empty() || !plan.put_on.is_empty() {
                                    // Unregister pose slot BEFORE mutating MetaPed items / clothing skeletons.
                                    remote.pose.unregister_and_invalidate(
                                        self.pose_engine.as_deref(),
                                        copy_entity,
                                        remote.hidden_for_vehicle,
                                        Some(gt),
                                        Some(&ped_ctx),
                                        true,
                                    );
                                }
                                if !plan.take_off.is_empty()
                                    && let Err(reason) = remove_ped_categories(
                                        gt,
                                        &ped_ctx,
                                        copy_entity,
                                        &plan.take_off,
                                    )
                                    && reason == "metaped_remove_categories"
                                    && self.missing_rva_log.should_log(reason)
                                {
                                    looks_log = Some(format!(
                                        "[players] looks category removal skipped: missing rvas key '{reason}'"
                                    ));
                                }
                                let mut queued = 0usize;
                                let mut capped = 0usize;
                                for &(item_hash, var_hash) in &plan.put_on {
                                    match self.looks_queue.enqueue(copy_entity, item_hash, var_hash) {
                                        EnqueueResult::Queued => queued += 1,
                                        EnqueueResult::PedLimitReached
                                        | EnqueueResult::GlobalLimitReached => capped += 1,
                                        EnqueueResult::Duplicate | EnqueueResult::Invalid => {}
                                    }
                                }
                                remote.looks.on_round_queued(round, &plan, queued, ctx.now);
                                if queued == 0 && plan.take_off.is_empty() && remote.looks.allow_log(ctx.now) {
                                    looks_log = Some(format!(
                                        "[players] looks applied to player {player_id} ('{remote_name}') v{version}: {}/{} items",
                                        plan.worn,
                                        want.items.len()
                                    ));
                                } else if capped > 0 && remote.looks.allow_log(ctx.now) {
                                    looks_log = Some(format!(
                                        "[players] looks queue capped for player {player_id} ('{remote_name}') v{version}: queued={queued}, deferred={capped}"
                                    ));
                                }
                            } else {
                                remote.looks.on_round_no_metaped(round, ctx.now);
                                if round > 0 && remote.looks.allow_log(ctx.now) {
                                    looks_log = Some(format!(
                                        "[players] looks items failed for player {player_id} ('{remote_name}') v{version}: reason=no_metaped_data"
                                    ));
                                }
                            }
                        }
                        RemoteLooksAction::CheckItems {
                            version,
                            round,
                            settled,
                            timed_out,
                            queued_count,
                            want,
                        } => {
                            if !settled {
                                if self.looks_queue.has_pending_for(copy_entity) && !timed_out {
                                    remote.looks.on_items_still_pending(ctx.now);
                                } else {
                                    remote.looks.on_items_queue_drained(ctx.now);
                                }
                            } else {
                                let outcomes = self.looks_queue.take_outcomes(copy_entity);
                                let (applied_now, fail_summary) =
                                    format_outcome_failures(&outcomes);
                                let timeout_note = if timed_out { " (queue_timeout)" } else { "" };
                                if let Some(worn) = read_worn_items(gt, &ped_ctx, copy_entity) {
                                    let plan = plan_dress(&want, &worn);
                                    let fell_back = remote.looks.on_items_verified(
                                        round,
                                        applied_now,
                                        &plan,
                                        ctx.now,
                                    );
                                    if remote.looks.allow_log(ctx.now) {
                                        let fb_note = if fell_back {
                                            " (fallback: outfit only)"
                                        } else {
                                            ""
                                        };
                                        looks_log = Some(format!(
                                            "[players] looks applied to player {player_id} ('{remote_name}') v{version}: {}/{} items (queued={queued_count}, applied={applied_now}{fail_summary}{timeout_note}{fb_note})",
                                            plan.worn,
                                            want.items.len()
                                        ));
                                    }
                                } else {
                                    let empty_plan = plan_dress(&want, &[]);
                                    let _ = remote.looks.on_items_verified(
                                        round,
                                        applied_now,
                                        &empty_plan,
                                        ctx.now,
                                    );
                                    if remote.looks.allow_log(ctx.now) {
                                        looks_log = Some(format!(
                                            "[players] looks verify failed for player {player_id} ('{remote_name}') v{version}: reason=read_back_unavailable{fail_summary}{timeout_note}"
                                        ));
                                    }
                                }
                            }
                        }
                        RemoteLooksAction::DriftCheck { version, .. } => {
                            let cur_outfit = read_ped_outfit_hash(gt, &ped_ctx, copy_ent_id);
                            let cur_worn = read_worn_items(gt, &ped_ctx, copy_entity);
                            if remote
                                .looks
                                .on_drift_checked(cur_outfit, cur_worn.as_deref(), ctx.now)
                                && remote.looks.allow_log(ctx.now)
                            {
                                looks_log = Some(format!(
                                    "[players] looks drift detected on player {player_id} ('{remote_name}') v{version}; re-applying once"
                                ));
                            }
                        }
                    }
                }
            }

            if let Some(msg) = seat_log {
                self.log_info(ctx.logger, msg);
            }
            if let Some(msg) = jump_log {
                self.log_info(ctx.logger, msg);
            }
            if let Some(msg) = drive_by_log {
                self.log_info(ctx.logger, msg);
            }
            if let Some(msg) = rocket_log {
                self.log_info(ctx.logger, msg);
            }
            if let Some(msg) = stance_log {
                self.log_info(ctx.logger, msg);
            }
            if let Some(msg) = teleport_log {
                self.log_info(ctx.logger, msg);
            }
            if let Some(msg) = looks_log {
                self.log_info(ctx.logger, msg);
            }
            if let Some(msg) = pose_log {
                self.log_info(ctx.logger, msg);
            }
        }

        // 7. Publish pose sync telemetry to the shared 5-second profiler and emit `sync_players`.
        let copies_driven = self.active_pose_driven_copies();
        let skin_hits = self
            .pose_engine
            .as_ref()
            .map_or(0, |eng| eng.applied_calls());
        crate::profiler::publish_pose_sync_frame(
            pose_sync_us_total.min(u64::from(u32::MAX)) as u32,
            copies_driven,
            skin_hits,
        );
        self.flush_diag_if_due(ctx.now, ctx.logger);
    }
}

#[inline]
fn remote_pos_from_state(state: &PlayerState) -> RemotePlayerPos {
    RemotePlayerPos {
        pos: state.pos,
        in_vehicle: state.has_flag(pflag::IN_VEHICLE)
            || state.state_id == PlayerDiscreteState::InVehicle
            || state.vehicle_net_id != 0,
        crouched: state.has_flag(pflag::CROUCHING)
            || state.state_id == PlayerDiscreteState::Crouch,
        dead: state.has_flag(pflag::DEAD) || state.state_id == PlayerDiscreteState::Dead,
    }
}

/// Reads a live copy ped's world position via Tier 1 `PoolSlab` (or Tier 2 VEH fallback).
#[inline]
fn read_copy_pos(
    ped_slab: Option<&vicelink_game::mem::PoolSlab>,
    ped: u64,
    rvas: &RvaTable,
) -> Option<[f32; 3]> {
    match ped_slab {
        Some(slab) => read_position_in_slab(slab, ped as usize, rvas)
            .or_else(|| read_position_veh(ped as usize, rvas)),
        None => read_position_veh(ped as usize, rvas),
    }
}

/// Reads a live copy ped's exact `(position, heading_deg)` via Tier 1 `PoolSlab` (or Tier 2 VEH).
#[inline]
fn read_copy_pose(
    ped_slab: Option<&vicelink_game::mem::PoolSlab>,
    ped: u64,
    rvas: &RvaTable,
) -> Option<([f32; 3], f32)> {
    let tf = match ped_slab {
        Some(slab) => read_matrix_in_slab(slab, ped as usize, rvas)
            .or_else(|| read_matrix_veh(ped as usize, rvas)),
        None => read_matrix_veh(ped as usize, rvas),
    }?;
    Some((tf.pos, tf.heading_deg()))
}

/// Checks whether a live copy ped died locally using `fn_is_ped_dead(u32 ent_id) -> u8`
/// (never passing raw `CPed*` pointer!), falling back to `CHealthComponent` (`cur <= 0 && max > 0`).
fn is_copy_ped_dead(
    _gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    ped: u64,
    ent_id: u32,
) -> bool {
    if base == 0 {
        return false;
    }
    if rvas.fn_is_ped_dead != 0 && ent_id != 0 {
        // SAFETY: verified 1-arg `is_ped_dead(u32 ent_id) -> u8` on main thread (`src/hook.rs:43065`).
        let f: extern "system" fn(u32) -> u8 =
            unsafe { core::mem::transmute((base + rvas.fn_is_ped_dead) as usize) };
        return f(ent_id) != 0;
    }
    read_ped_health(base, rvas, ped).is_some_and(|(cur, _)| cur <= 0.0)
}

/// Local side of PvP: remembers when we fire, applies damage other players reported, and
/// announces our death (with the last attacker as killer) once per life.
#[allow(clippy::too_many_arguments)]
fn tick_local_combat(
    combat: &mut crate::sync::combat::CombatState,
    names: &HashMap<u16, String>,
    log: Option<&LogHandle>,
    gt: &GameThread,
    ped_ctx: &PedContext<'_>,
    local: &vicelink_game::ped::LocalPedState,
    ctx: &mut TickCtx<'_>,
) {
    keep_normal_speed(ped_ctx.base, combat, log);
    if !combat.reported_caps {
        combat.reported_caps = true;
        let have = |k: &str| if ctx.rvas.get(k).is_some() { "ok" } else { "built-in" };
        let offs = ctx.rvas.health_comp_cur_off != 0 && ctx.rvas.health_comp_max_off != 0;
        log_line(
            log,
            format!(
                "[combat] ready: host_pvp_setting={} health_comp={} set_health={} health_offsets={} shot_native={} shooting_comp={}",
                crate::sync::combat::host_pvp_setting(),
                have("get_ped_health_comp"),
                have("health_comp_set_health"),
                if offs { "ok" } else { "MISSING (PvP damage disabled)" },
                have("shoot_single_bullet_between_coords_h"),
                have("ped_shooting_comp"),
            ),
        );
    }
    if let Some(line) = combat.summary_due(ctx.now, crate::sync::combat::session_pvp()) {
        log_line(log, line);
    }
    if local.weapon_hash != combat.last_local_weapon {
        log_line(log, format!("[weapons] local weapon {:#x} -> {:#x}", combat.last_local_weapon, local.weapon_hash));
        combat.last_local_weapon = local.weapon_hash;
    }
    let firing = local.discrete_flags.contains(DiscreteFlags::SHOOTING);
    let attacking = firing || combat.local_attack || local.discrete_flags.contains(DiscreteFlags::MELEE);
    // 0.25.0: attacking ends your own spawn protection (no shooting from behind a shield).
    if attacking {
        combat.end_spawn_protection();
    }
    if attacking && !combat.local_firing {
        log_line(
            log,
            format!(
                "[combat] local attack started (weapon={:#x} {}, shooting={firing}, attack_button={}, aiming={}, pvp={}){}",
                local.weapon_hash,
                crate::weapons::class_of(local.weapon_hash).map_or("?", |c| c.label()),
                combat.local_attack,
                local.discrete_flags.contains(DiscreteFlags::AIMING),
                crate::sync::combat::session_pvp(),
                match crate::weapons::class_of(local.weapon_hash) {
                    Some(crate::weapons::WeaponClass::Launcher) => "; [projectile] each rocket is fired again from our copy in the others' games",
                    Some(crate::weapons::WeaponClass::Thrown) => "; [projectile] each throw is thrown again from our copy in the others' games",
                    _ => "",
                }
            ),
        );
    }
    combat.local_firing = attacking;
    // The weapon read can fail (0) while the game still reports shooting: still attribute hits.
    if firing {
        combat.note_local_firing(ctx.now, local.weapon_hash);
    } else if attacking {
        combat.note_local_melee(ctx.now, local.weapon_hash);
    }
    // 0.22.0: our player ignores explosions while another player's mirrored rocket flies.
    {
        use std::sync::atomic::Ordering;
        let proof = &crate::sync::combat::EXPLOSION_PROOF_BODY;
        let want = if crate::sync::combat::mirrored_blast_active(ctx.now) { local.entity } else { 0 };
        let cur = proof.load(Ordering::Relaxed);
        if want != cur {
            // Only the body we control now is touched: an older one may be gone.
            if cur != 0 && cur == local.entity {
                vicelink_game::ped::set_explosion_proof(gt, ped_ctx, cur, 0, false);
            }
            if want != 0 {
                vicelink_game::ped::set_explosion_proof(gt, ped_ctx, want, 0, true);
            }
            proof.store(want, Ordering::Relaxed);
            log_line(log, format!("[projectile] our player {} explosions ({})", if want != 0 { "ignores" } else { "takes" }, if want != 0 { "another player's rocket is flying here; its shooter reports the hits" } else { "the rocket window ended" }));
        }
    }
    let pvp = crate::sync::combat::any_pvp();
    let dead = (local.flags & ped_flag::DEAD) != 0
        || local.state_id == PedDiscreteState::Dead
        || (local.max_health > 0.0 && local.health <= 0.0);
    if let Some(line) = low_health_watch(local.health, local.max_health, dead, local.vehicle_ptr != 0, ctx.now) {
        log_line(log, line);
    }
    if pvp
        && let Some((hp, max, armor)) = combat.health_to_send(local.health, local.max_health, local.armour, ctx.now)
    {
        let _ = ctx.outbound.send_reliable_event(EventPayload::Health { hp, max, armor });
    }
    // The game's damage differs from the number it was given (its own modifiers; the 0.20.0 log:
    // "69 -> 23", then 32 read back; "32 -> 0", then 4 and no death): put the planned health back.
    let mut health = local.health;
    if !dead
        && local.entity != 0
        && let Some(fix) = combat.health_fix(local.health, ctx.now)
        && set_ped_health(gt, ped_ctx, local.entity, fix)
    {
        log_line(log, format!("[combat] the game's damage left health {:.0}, planned {fix:.0}: set to the plan", local.health));
        health = fix;
    }
    let damage = combat.take_pending_damage();
    if damage > 0.0 && !(pvp && !dead && local.entity != 0 && local.health.is_finite()) {
        // Was dropped without a word before 0.21.0.
        log_line(log, format!("[combat] {damage:.0} damage from a hit dropped (pvp={pvp}, dead={dead}, have_ped={})", local.entity != 0));
    }
    if pvp && damage > 0.0 && !dead && local.entity != 0 && local.health.is_finite() {
        let hp = (health - damage).max(0.0);
        // Through the game's own damage (blood, flinch, the attacker's direction); 0.12.0 only set
        // the health number, so a hit showed nothing but the bar going down.
        let attacker = combat.last_hit_attacker().and_then(|id| {
            with_world(|w| {
                let e = w.player_copies.get(&id)?.entity;
                w.player_copy_handles.get(&id).filter(|(pe, _)| *pe == e && e != 0).map(|(_, h)| *h)
            })
        });
        let weapon = combat.last_hit_weapon().unwrap_or(0);
        let bone = combat.last_hit_bone();
        let real = apply_real_damage(gt, ped_ctx, local.entity, damage, attacker, weapon, bone);
        if real {
            // Checked on the next ticks, once the game's damage shows in the health.
            combat.note_damage_applied(health, hp, local.armour, ctx.now);
        }
        if real || set_ped_health(gt, ped_ctx, local.entity, hp) {
            // Armour goes first in the game's damage, so the health can stay up: logged to tell.
            let part = crate::sync::combat::body_part(bone).map_or("unknown".to_owned(), |p| format!("{p:?}"));
            log_line(log, format!("[combat] took {damage:.0} damage ({part}): health {health:.0} -> {hp:.0} planned, armour {:.0} ({})", local.armour, if real { "game damage" } else { "health set" }));
        } else {
            log_line(log, format!("[combat] {damage:.0} damage from a hit could not be applied (the game refused both ways)"));
        }
        if let Some(w) = combat.last_hit_weapon()
            && combat.knocks_down(damage, w, hp)
        {
            vicelink_game::ped::knock_down_ped(gt, ped_ctx, local.entity);
            log_line(log, format!("[combat] knocked down by a {} hit", crate::weapons::display_name(w)));
        }
    }
    let name = |id: u16| names.get(&id).cloned().unwrap_or_else(|| format!("Player {id}"));
    let died = combat.on_local_state(dead, ctx.now, name);
    if let Some((killer_id, weapon_hash)) = died {
        crate::tdm::on_local_death(killer_id, ctx.now);
        crate::toasts::on_local_death((killer_id != 0).then(|| name(killer_id)), weapon_hash, ctx.now);
    } else if !dead {
        crate::toasts::on_local_alive(ctx.now);
    }
    if let Some((killer_id, weapon_hash)) = died
        && pvp
    {
        let _ = ctx.outbound.send_reliable_event(EventPayload::Death {
            pos: local.pos,
            killer_id,
            weapon_hash,
        });
        crate::stats::on_death();
        if killer_id != 0 {
            let line = crate::sync::combat::kill_line(&name(killer_id), "you", weapon_hash);
            crate::chat::push_line("PvP", &line, ctx.now);
        }
        log_line(log, format!("[combat] died, killer={killer_id} weapon={weapon_hash:#x}"));
    }
}

/// On foot, not falling, walking pace or less, yet moving faster than a sprint: carried by
/// something (a moving car's roof or back, a boat, a train).
const CARRIED_MPS: f32 = 8.5;

fn carried(on_foot: bool, in_car: bool, vel: [f32; 3], mbr: f32, flags: DiscreteFlags) -> Option<f32> {
    let speed = vel[0].hypot(vel[1]);
    let airborne = flags.contains(DiscreteFlags::FALLING) || flags.contains(DiscreteFlags::IN_AIR) || flags.contains(DiscreteFlags::RAGDOLL);
    (on_foot && !in_car && !airborne && mbr < 2.5 && speed.is_finite() && speed > CARRIED_MPS).then_some(speed)
}

/// Since when we ride something moving (0.24.0 log: standing on a moving NPC car).
static LOCAL_CARRIED: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);

/// Logs when we start and stop riding something moving: in the others' games that car is not
/// the same one (NPC cars are each game's own), so our copy there walks or falls instead.
fn note_local_carried(log: Option<&LogHandle>, local: &vicelink_game::ped::LocalPedState, now: Instant) {
    let ride = carried(local.on_foot, local.vehicle_ptr != 0, local.vel, local.move_blend_ratio, local.discrete_flags);
    let mut g = LOCAL_CARRIED.lock().unwrap_or_else(|e| e.into_inner());
    match (ride, *g) {
        (Some(speed), None) => {
            *g = Some(now);
            log_line(log, format!("[players] we stand on something moving at {speed:.1} m/s (walking pace {:.2}): a car, boat or train; the others' games do not have it under our copy, so the copy there slides or falls", local.move_blend_ratio));
        }
        (None, Some(since)) => {
            *g = None;
            log_line(log, format!("[players] off the moving thing after {:.1} s", now.saturating_duration_since(since).as_secs_f32()));
        }
        _ => {}
    }
}

/// Per remote player: (carried since, thrown weapon logged, weapons whose shots were logged).
static REMOTE_DIAG: std::sync::Mutex<Option<HashMap<u16, (bool, u32, Vec<u32>)>>> = std::sync::Mutex::new(None);

/// Logs for what a copy cannot show (0.24.0): the player rides something moving; the player holds
/// a thrown weapon (grenades are not shown here); the first shots of each gun, with what the copy
/// holds (a different gun or none plays the game's stand-in gun and its sound).
fn remote_diagnostics(player_id: u16, name: &str, target: &vicelink_game::ped::RemotePedTarget, fired: u16, copy_weapon: u32) -> Vec<String> {
    let mut out = Vec::new();
    let mut g = REMOTE_DIAG.lock().unwrap_or_else(|e| e.into_inner());
    let e = g.get_or_insert_with(HashMap::new).entry(player_id).or_insert((false, 0, Vec::new()));
    let in_car = target.flags & pflag::IN_VEHICLE != 0;
    let ride = carried(!in_car, in_car, target.vel, target.move_blend_ratio, target.discrete_flags);
    if ride.is_some() != e.0 {
        e.0 = ride.is_some();
        out.push(match ride {
            Some(speed) => format!("[players] '{name}' (#{player_id}) stands on something moving at {speed:.1} m/s; it is not under their copy here (each game has its own NPC cars), so the copy follows on foot and may fall"),
            None => format!("[players] '{name}' (#{player_id}) is off the moving thing"),
        });
    }
    let thrown = crate::weapons::class_of(target.weapon_hash) == Some(crate::weapons::WeaponClass::Thrown);
    if thrown && e.1 != target.weapon_hash {
        e.1 = target.weapon_hash;
        out.push(format!("[projectile] '{name}' (#{player_id}) holds thrown weapon {:#x}: each throw is thrown again from their copy (a sticky bomb is not set off here)", target.weapon_hash));
    } else if !thrown {
        e.1 = 0;
    }
    if fired > 0 && !e.2.contains(&target.weapon_hash) && e.2.len() < 32 {
        e.2.push(target.weapon_hash);
        out.push(format!(
            "[players] first shots of '{name}' (#{player_id}) with {:#x}: their copy holds {:#x} ({}){}",
            target.weapon_hash,
            copy_weapon,
            if copy_weapon == target.weapon_hash { "the same gun: its own sound" } else { "another gun or none: the game's stand-in gun and its sound" },
            if in_car { ", from a car" } else { "" }
        ));
    }
    out
}

#[cfg(test)]
#[test]
fn carried_means_fast_on_foot_at_walking_pace() {
    let none = DiscreteFlags::default();
    assert_eq!(carried(true, false, [12.0, 0.0, 0.0], 0.0, none), Some(12.0), "standing on a car at 43 km/h");
    assert!(carried(true, false, [7.0, 0.0, 0.0], 3.0, none).is_none(), "sprinting");
    assert!(carried(true, false, [12.0, 0.0, 0.0], 3.0, none).is_none(), "fast but running: not carried");
    assert!(carried(true, false, [12.0, 0.0, 0.0], 0.0, DiscreteFlags(DiscreteFlags::FALLING)).is_none(), "falling");
    assert!(carried(false, true, [30.0, 0.0, 0.0], 0.0, none).is_none(), "driving");
}

/// Forget the per-player notes (a session ended).
fn clear_remote_diagnostics() {
    *REMOTE_DIAG.lock().unwrap_or_else(|e| e.into_inner()) = None;
    *LOCAL_CARRIED.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// The car we hold still during a race countdown: its pointer and script handle.
static RACE_HELD_CAR: std::sync::Mutex<Option<(u64, vicelink_game::entity::ScriptHandle)>> = std::sync::Mutex::new(None);
/// A held car the session left behind (it ended mid-countdown): let go on the next game frame.
static RACE_ORPHAN_CAR: std::sync::Mutex<Option<vicelink_game::entity::ScriptHandle>> = std::sync::Mutex::new(None);
/// The game's controls that leave a car (named controls are hashed by the game).
const LEAVE_CAR_CONTROLS: [u32; 2] = [
    vicelink_game::ped::pose::joaat_lower_const(b"input_veh_exit"),
    vicelink_game::ped::pose::joaat_lower_const(b"input_enter"),
];
/// `PAD::DISABLE_CONTROL_ACTION(pad, control, flag)`, per frame (`0xF863094301664992`).
const DISABLE_CONTROL_ACTION: u64 = 0x04BC_94F0;
/// Under this up-vector height a car lies on its side or roof: leaving it is allowed.
const FLIPPED_UP_Z: f32 = 0.5;
/// Under this height the car is in the sea: leaving it is allowed.
const SUNK_Z: f32 = -0.5;

/// Freeze or free a car by its script handle, only while the game still has it.
fn race_freeze(gt: &GameThread, base: u64, rvas: &vicelink_game::rva::RvaTable, h: vicelink_game::entity::ScriptHandle, on: bool) -> bool {
    use vicelink_game::natives::{Arg, call, ret_bool, rva};
    let exists = call(gt, base, rvas.get("native.does_entity_exist").unwrap_or(rva::DOES_ENTITY_EXIST), &[Arg::Handle(h)]).is_some_and(ret_bool);
    exists && call(gt, base, rvas.get("native.freeze_entity_position").unwrap_or(rva::FREEZE_ENTITY_POSITION), &[Arg::Handle(h), Arg::Bool(on)]).is_some()
}

/// The session ended: a car still held is let go on the next game frame (by [`release_orphan_race_car`]).
fn leave_race_hold() {
    if let Some((_, h)) = RACE_HELD_CAR.lock().unwrap_or_else(|e| e.into_inner()).take() {
        *RACE_ORPHAN_CAR.lock().unwrap_or_else(|e| e.into_inner()) = Some(h);
    }
}

/// Every game frame, in a session or not: frees a car a finished session left held still.
pub fn release_orphan_race_car(gt: &GameThread, base: u64, rvas: &vicelink_game::rva::RvaTable) -> Option<String> {
    let h = RACE_ORPHAN_CAR.lock().unwrap_or_else(|e| e.into_inner()).take()?;
    let ok = race_freeze(gt, base, rvas, h, false);
    Some(format!("[race] session ended during the countdown: our car {}", if ok { "let go" } else { "is gone: nothing to let go" }))
}

/// The camera counts as away from the body farther than this (sky camera, spectating, free cam).
const CAM_AWAY_M: f32 = 150.0;
/// It counts as back nearer than this.
const CAM_BACK_M: f32 = 100.0;
/// While away, a new place goes out at most this often, and only after it moved this far.
const CAM_EVERY: Duration = Duration::from_secs(1);
const CAM_MOVED_M: f32 = 25.0;

/// Tells the server where our camera is while it is far from us (0.24.0, the plan's camera
/// interest), so the players near the camera come in full detail; and when it is back.
fn tick_camera_pos(cam_sent: &mut Option<(Option<[f32; 3]>, Instant)>, negotiated_caps: u32, log: Option<&LogHandle>, body: [f32; 3], ctx: &mut TickCtx<'_>) {
    if negotiated_caps & caps::CAMERA_POS == 0 {
        return;
    }
    let Some(cam) = vicelink_game::camera::read_camera_frame(ctx.title_base, ctx.rvas).map(|f| f.pos) else { return };
    let dist = |a: [f32; 3], b: [f32; 3]| vicelink_mp_proto::vec3_len(std::array::from_fn(|i| a[i] - b[i]));
    let away_now = dist(cam, body);
    let last = cam_sent.and_then(|(p, _)| p);
    let want = if away_now > CAM_AWAY_M || (last.is_some() && away_now > CAM_BACK_M) { Some(cam) } else { None };
    let due = match (*cam_sent, want) {
        (None, None) => false,
        (None, Some(_)) => true,
        (Some((None, _)), w) => w.is_some(),
        (Some((Some(_), _)), None) => true,
        (Some((Some(p), t)), Some(q)) => ctx.now.saturating_duration_since(t) >= CAM_EVERY && dist(p, q) >= CAM_MOVED_M,
    };
    if !due || !ctx.outbound.send_reliable_event(EventPayload::CameraPos { pos: want }) {
        return;
    }
    if want.is_some() != last.is_some() {
        log_line(log, match want {
            Some(_) => format!("[players] our camera is {away_now:.0} m from us: the server is told where it is"),
            None => "[players] our camera is back with us".to_owned(),
        });
    }
    *cam_sent = Some((want, ctx.now));
}

/// Races (0.24.0): checkpoint claims and "ready" go out; the car is held still during the count,
/// and we stay in it until we finish (0.24.0: leaving the car is blocked, except from a car on its
/// side or roof or in the sea).
fn tick_local_race(log: Option<&LogHandle>, gt: &GameThread, local: &vicelink_game::ped::LocalPedState, ctx: &mut TickCtx<'_>) {
    let in_car = local.vehicle_ptr != 0;
    let (cmds, lines) = crate::race::tick_local(local.pos, in_car, ctx.now);
    for line in lines {
        log_line(log, line);
    }
    for text in cmds {
        if !ctx.outbound.send_reliable_event(EventPayload::Chat { text: text.clone() }) {
            log_line(log, format!("[race] could not send '{text}' (the send queue is full)"));
        }
    }
    let mut held = RACE_HELD_CAR.lock().unwrap_or_else(|e| e.into_inner());
    let want = if crate::race::hold_still(ctx.now) { local.vehicle_ptr } else { 0 };
    // Let go first: the count ended, we left the car or we sit in another one. By handle, and
    // only while the game still has the car (a pointer may already belong to something else).
    if let Some((car, h)) = *held
        && car != want
    {
        let ok = race_freeze(gt, ctx.title_base, ctx.rvas, h, false);
        let why = if want == 0 && local.vehicle_ptr == car { "GO" } else if local.vehicle_ptr == 0 { "we left it during the count" } else { "we changed cars" };
        log_line(log, format!("[race] {why}: our car {car:#x} {}", if ok { "let go" } else { "is gone: nothing to let go" }));
        *held = None;
    }
    if want != 0 {
        // Every frame while it counts: a teleport letting go must not free the car early.
        let h = held.map(|(_, h)| h).or_else(|| vicelink_game::entity::get_script_handle(gt, ctx.title_base, ctx.rvas, want));
        let ok = h.is_some_and(|h| race_freeze(gt, ctx.title_base, ctx.rvas, h, true));
        if held.is_none() {
            log_line(log, format!("[race] countdown: our car {want:#x} held still ({})", if ok { "done" } else { "FAILED: it can roll before GO" }));
        }
        *held = h.map(|h| (want, h));
    }
    drop(held);
    tick_keep_in_car(log, gt, local, ctx);
}

/// Whether leaving the car is blocked now (logged on change).
static KEEPING_IN_CAR: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn tick_keep_in_car(log: Option<&LogHandle>, gt: &GameThread, local: &vicelink_game::ped::LocalPedState, ctx: &mut TickCtx<'_>) {
    use std::sync::atomic::Ordering;
    let car = local.vehicle_ptr;
    let stuck = car != 0
        && vicelink_game::entity::read_matrix_veh(car as usize, ctx.rvas)
            .is_some_and(|m| m.up[2] < FLIPPED_UP_Z || m.pos[2] < SUNK_Z);
    let keep = car != 0 && !stuck && crate::race::keep_in_car();
    if keep {
        let f = ctx.rvas.get("native.disable_control_action").unwrap_or(DISABLE_CONTROL_ACTION);
        for c in LEAVE_CAR_CONTROLS {
            let _ = vicelink_game::natives::call(gt, ctx.title_base, f, &[vicelink_game::natives::Arg::I32(0), vicelink_game::natives::Arg::U32(c), vicelink_game::natives::Arg::Bool(true)]);
        }
    }
    if KEEPING_IN_CAR.swap(keep, Ordering::Relaxed) != keep {
        log_line(log, if keep {
            "[race] racing: leaving the car is blocked until we finish".to_owned()
        } else if stuck {
            "[race] our car is on its side, on its roof or in the sea: leaving it is allowed".to_owned()
        } else {
            "[race] leaving the car is allowed again".to_owned()
        });
    }
}

/// Game speed, read for 0.13.0: `SET_TIME_SCALE` (`0x3E91720` -> `0x3E957B0`) keeps one scale per
/// source in seven slots at `0x6DD88F0..=0x6DD8908` (scripts, focus `0xC4A8B0`, camera effects
/// `0xF52110`/`0xF88DE0`) and stores the slowest in `0x6DF5B80`, which the frame step uses.
const TIME_SCALE_SLOTS_RVA: u64 = 0x06DD_88F0;
const TIME_SCALE_FINAL_RVA: u64 = 0x06DF_5B80;

/// In a session the world is shared: no slow motion on death, in focus or in a hard crash.
/// A scale of 0 (the game paused) and speed-ups are left alone.
fn keep_normal_speed(base: u64, combat: &mut crate::sync::combat::CombatState, log: Option<&LogHandle>) {
    use vicelink_game::mem::{veh_read, veh_write};
    let mut slowed = 0u16;
    for i in 0..8u64 {
        let rva = if i < 7 { TIME_SCALE_SLOTS_RVA + i * 4 } else { TIME_SCALE_FINAL_RVA };
        let addr = (base + rva) as usize;
        if veh_read::<f32>(addr).is_some_and(|v| v > 0.01 && v < 0.999) && veh_write(addr, 1.0f32) {
            slowed |= 1 << i;
        }
    }
    if slowed != 0 {
        combat.slowmo_fixes += 1;
        if combat.slowmo_fixes == 1 || combat.slowmo_fixes % 600 == 0 {
            log_line(log, format!("[combat] the game slowed down (slots {slowed:#06b}): back to normal speed ({} frames so far)", combat.slowmo_fixes));
        }
    }
}

/// `PED::APPLY_DAMAGE_TO_PED` handler (`0x29C0E72B968EA831`), read for 0.13.0:
/// `(ped, i32 damage, u32 bone, attacker handle, bool, u32 weapon)` into `0x4BE15B0`, which
/// (0.21.0 reading: slot 3 is a bone hash, not "armour first", see `combat::damage_bone_arg`)
/// turns the attacker handle into its entity, applies the damage (`0x2B836F0`) and raises the game's
/// damage event (`0x152D830`) that plays the hit reaction and the blood. Weapon `-1` = none.
const RVA_APPLY_DAMAGE_TO_PED_H: u64 = 0x04BD_88B0;

fn apply_real_damage(
    gt: &GameThread,
    ped_ctx: &PedContext<'_>,
    ped: u64,
    damage: f32,
    attacker: Option<vicelink_game::entity::ScriptHandle>,
    weapon_hash: u32,
    bone: u32,
) -> bool {
    use vicelink_game::natives::{self, Arg};
    let Some(me) = vicelink_game::entity::get_script_handle(gt, ped_ctx.base, ped_ctx.rvas, ped) else { return false };
    let f = ped_ctx.rvas.get("native.apply_damage_to_ped").unwrap_or(RVA_APPLY_DAMAGE_TO_PED_H);
    let who = attacker.filter(|h| h.is_valid()).map_or(Arg::NoEntity, Arg::Handle);
    let weapon = if weapon_hash == 0 { u32::MAX } else { weapon_hash };
    natives::call(
        gt,
        ped_ctx.base,
        f,
        &[Arg::Handle(me), Arg::I32(damage.round() as i32), Arg::U32(crate::sync::combat::damage_bone_arg(bone)), who, Arg::Bool(false), Arg::U32(weapon)],
    )
    .is_some()
}

/// Shooter side of PvP for one live copy: sends `PlayerHit` for health our bullets took and
/// heals the copy back to full so it never dies locally from our hits.
/// 0.26.0 jacks. Ours: when our game starts pulling someone out of the shared car we get into,
/// its driver's game is told once (`IS_PED_JACKING`). Theirs: we get out of the seat they pull
/// us from, if they are within reach of us, at most 3 s after they said so.
#[allow(clippy::too_many_arguments)]
fn tick_jack(
    sent: &mut Option<u32>,
    jacked_by: &mut Option<(u16, u32, Instant)>,
    log: Option<&LogHandle>,
    gt: &GameThread,
    ped_ctx: &PedContext<'_>,
    local: &vicelink_game::ped::LocalPedState,
    out: &vicelink_mp_proto::PlayerState,
    remotes: &HashMap<u16, RemotePlayer>,
    ctx: &TickCtx<'_>,
) {
    use vicelink_game::natives::{self, Arg};
    const IS_PED_JACKING: u64 = 0x04BD_0E20;
    const JACK_REACH_M: f32 = 8.0;
    const JACK_MAX_AGE: Duration = Duration::from_secs(3);
    let layer_ok = with_world(|w| w.layer_ok);
    if out.state_id != PlayerDiscreteState::EnteringVehicle || out.vehicle_net_id == 0 {
        *sent = None;
    } else if layer_ok && *sent != Some(out.vehicle_net_id) {
        let someone_there = remotes.values().any(|r| {
            r.last_sampled.as_ref().is_some_and(|s| s.state.vehicle_net_id == out.vehicle_net_id && s.state.seat == out.seat && s.state.in_vehicle())
        });
        let jacking = someone_there
            && crate::crash_guard::run("jack-check", || {
                let h = vicelink_game::entity::get_script_handle(gt, ped_ctx.base, ped_ctx.rvas, local.entity)?;
                let f = ped_ctx.rvas.get("native.is_ped_jacking").unwrap_or(IS_PED_JACKING);
                natives::call(gt, ped_ctx.base, f, &[Arg::Handle(h)]).map(natives::ret_bool)
            })
            .flatten()
            .unwrap_or(false);
        if jacking {
            *sent = Some(out.vehicle_net_id);
            let ev = vicelink_mp_proto::layer::LayerEvent::Jack { net_id: out.vehicle_net_id, seat: out.seat };
            if ctx.outbound.send_reliable_event(ev.to_payload()) {
                log_line(log, format!("[jack] we pull the player in seat {} of {:#x} out (they are told)", out.seat, out.vehicle_net_id));
            }
        }
    }
    let Some((who, net_id, at)) = *jacked_by else { return };
    *jacked_by = None;
    let age = ctx.now.saturating_duration_since(at);
    let near = remotes.get(&who).and_then(|r| r.last_sampled.as_ref()).is_some_and(|s| {
        let d = [s.state.pos[0] - local.pos[0], s.state.pos[1] - local.pos[1], s.state.pos[2] - local.pos[2]];
        (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt() <= JACK_REACH_M
    });
    let still_in = with_world(|w| w.local_vehicle.is_some_and(|(id, _)| id == net_id));
    if age > JACK_MAX_AGE || !near || !still_in {
        log_line(log, format!("[jack] #{who} pulling us out of {net_id:#x} not done (age {} ms, near {near}, still in {still_in})", age.as_millis()));
        return;
    }
    let ok = crate::crash_guard::run("jack-leave", || seat::task_leave_vehicle(gt, ped_ctx, local.entity)).unwrap_or(false);
    log_line(log, format!("[jack] #{who} pulls us out of {net_id:#x}: {}", if ok { "we get out" } else { "getting out failed" }));
}

#[allow(clippy::too_many_arguments)]
/// The shared car (and logical seat, `0` = driver) the local player is walking into, read from
/// the game (`GET_VEHICLE_PED_IS_ENTERING` / `GET_SEAT_PED_IS_TRYING_TO_ENTER`, both read for
/// 0.13.0) while the state is `EnteringVehicle` and on foot. `None` for a car nobody shares yet.
fn entering_vehicle_target(
    gt: &GameThread,
    ped_ctx: &PedContext<'_>,
    local: &vicelink_game::ped::LocalPedState,
    out: &vicelink_mp_proto::PlayerState,
) -> Option<(u32, u8)> {
    use vicelink_game::natives::{self, Arg, ret_handle, ret_i32, rva};
    if out.state_id != PlayerDiscreteState::EnteringVehicle || out.flags & pflag::ON_FOOT == 0 || out.vehicle_net_id != 0 {
        return None;
    }
    let me = vicelink_game::entity::get_script_handle(gt, ped_ctx.base, ped_ctx.rvas, local.entity)?;
    let f_veh = ped_ctx.rvas.get("native.get_vehicle_ped_is_entering").unwrap_or(rva::GET_VEHICLE_PED_IS_ENTERING);
    let veh = natives::call(gt, ped_ctx.base, f_veh, &[Arg::Handle(me), Arg::Bool(false)]).map(ret_handle)?;
    if !veh.is_valid() {
        return None;
    }
    let f_seat = ped_ctx.rvas.get("native.get_seat_ped_is_trying_to_enter").unwrap_or(rva::GET_SEAT_PED_IS_TRYING_TO_ENTER);
    let script_seat = natives::call(gt, ped_ctx.base, f_seat, &[Arg::Handle(me)]).map(ret_i32)?;
    let seat = u8::try_from(script_seat + 1).ok()?;
    let candidates: Vec<(u32, u64)> = with_world(|w| {
        let mut v: Vec<(u32, u64)> = w.vehicle_copies.iter().map(|(id, c)| (*id, c.entity)).collect();
        if let Some((id, _)) = w.local_vehicle {
            v.push((id, w.local_vehicle_entity));
        }
        if let Some((id, ent)) = w.local_entering_shared {
            v.push((id, ent));
        }
        v
    });
    candidates
        .into_iter()
        .filter(|(_, ent)| *ent != 0)
        .find(|(_, ent)| vicelink_game::entity::get_script_handle(gt, ped_ctx.base, ped_ctx.rvas, *ent) == Some(veh))
        .map(|(id, _)| (id, seat))
}

/// Baseline "previous" state for a copy's first frame (new copy, respawn, model swap): takeoffs
/// and flags as now, and the shot counter as now too. 0.20.0 started it at 0, so a fresh copy
/// fired the player's whole shot count (up to 4 phantom shots while it was 1..=8) and later
/// counted it as "not played" (the 0.20.0 log's "not played 396 / 430 / 492" with 0 played).
fn first_prev_target(target: &RemotePedTarget) -> RemotePedTarget {
    RemotePedTarget {
        takeoff: target.takeoff,
        state_id: target.state_id,
        discrete_flags: target.discrete_flags,
        shot_count: target.shot_count,
        ..RemotePedTarget::default()
    }
}

/// One-line description of a wire state for the `[local]` / `[remote]` change logs.
fn describe_player_state(st: &vicelink_mp_proto::PlayerState) -> String {
    const NAMES: [(u16, &str); 11] = [
        (pflag::ON_FOOT, "on_foot"),
        (pflag::IN_VEHICLE, "in_vehicle"),
        (pflag::AIMING, "aiming"),
        (pflag::SPRINTING, "sprinting"),
        (pflag::SWIMMING, "swimming"),
        (pflag::RAGDOLL, "ragdoll"),
        (pflag::DEAD, "dead"),
        (pflag::CROUCHING, "crouching"),
        (pflag::SHOOTING, "shooting"),
        (pflag::IN_AIR, "in_air"),
        (pflag::PAUSED, "paused"),
    ];
    let flags: Vec<&str> = NAMES.iter().filter(|(b, _)| st.flags & b != 0).map(|(_, n)| *n).collect();
    let mut s = format!("state {:?} [{}] weapon {:#x}", st.state_id, flags.join(" "), st.weapon_hash);
    if st.vehicle_net_id != 0 {
        s.push_str(&format!(" vehicle {:#x} seat {}", st.vehicle_net_id, st.seat));
    }
    s
}

/// A copy that died on our side is respawned at most this often (the 1.0.2 test looped ~10/s).
const COPY_DEATH_RESPAWN_COOLDOWN: Duration = Duration::from_millis(1_500);

/// Reports health our hits took from a copy; returns the hit bone (`0` = unknown) when it sent a hit.
fn tick_copy_combat(
    combat: &mut crate::sync::combat::CombatState,
    log: Option<&LogHandle>,
    gt: &GameThread,
    ped_ctx: &PedContext<'_>,
    player_id: u16,
    (ped, local_ped): (u64, u64),
    within_melee_range: bool,
    ctx: &mut TickCtx<'_>,
) -> Option<u32> {
    if ped == 0 {
        return None;
    }
    // Hits must not knock the copy over: only the victim's own game decides if they fall
    // (their fall still shows through the synced pose).
    let _ = set_ped_can_ragdoll(gt, ped_ctx, ped, false);
    let (cur, max) = read_ped_health(ctx.title_base, ctx.rvas, ped)?;
    // The copy's own bar (damage is scaled against it), read before the pool is raised.
    let nominal = combat.copy_nominal_max(player_id, ped, max);
    if combat.copy_pool_try_due(player_id, ped) && max < crate::sync::combat::COPY_HEALTH_POOL {
        let ok = raise_copy_health_pool(gt, ped_ctx, ped);
        combat.copy_respawned(player_id); // the raised health is a new baseline, not a heal
        log_line(log, format!("[combat] copy of player {player_id}: health pool {nominal:.0} -> {:.0} so our hits never kill it here (set={ok})", crate::sync::combat::COPY_HEALTH_POOL));
        return None;
    }
    let prev = combat.last_copy_health(player_id, ped);
    // Did the game record our ped as the one that hurt the copy? Cleared after each read.
    let damaged_by_us = {
        use vicelink_game::natives::{self, Arg, rva};
        let h = |p| vicelink_game::entity::get_script_handle(gt, ctx.title_base, ctx.rvas, p);
        match (h(ped), (local_ped != 0).then(|| h(local_ped)).flatten()) {
            (Some(copy_h), Some(me)) => {
                let key = |k: &str, f: u64| ctx.rvas.get(k).unwrap_or(f);
                let hit = natives::call(gt, ctx.title_base, key("native.has_entity_been_damaged_by_entity", rva::HAS_ENTITY_BEEN_DAMAGED_BY_ENTITY), &[Arg::Handle(copy_h), Arg::Handle(me), Arg::Bool(true), Arg::Bool(false)])
                    .is_some_and(natives::ret_bool);
                if hit {
                    let _ = natives::call(gt, ctx.title_base, key("native.clear_entity_last_damage_entity", rva::CLEAR_ENTITY_LAST_DAMAGE_ENTITY), &[Arg::Handle(copy_h)]);
                }
                hit
            }
            _ => false,
        }
    };
    // A mirrored rocket of another player hit this copy here: its shooter reports it.
    if !damaged_by_us && crate::sync::combat::mirrored_blast_active(ctx.now) {
        if cur < max && cur > 0.0 && set_ped_health(gt, ped_ctx, ped, max) {
            combat.copy_health_reset(player_id, ped, max);
        }
        return None;
    }
    let sample = combat.copy_health_sample(player_id, ped, cur, ctx.now, true, within_melee_range, damaged_by_us);
    if sample.is_none()
        && let Some(prev) = prev
        && prev - cur.max(0.0) >= 1.0
    {
        log_line(
            log,
            format!(
                "[combat] copy of player {player_id} lost {:.0} health ({prev:.0} -> {cur:.0}) but it was not credited to us (no shot/punch of ours in time, within_melee_range={within_melee_range})",
                prev - cur.max(0.0)
            ),
        );
    }
    let mut hit_bone = None;
    if let Some((drop, weapon_hash)) = sample {
        let victim_max = crate::sync::combat::remote_health(player_id).map(|(_, m)| m);
        let mut damage = crate::sync::combat::scale_hit_damage(drop, nominal, victim_max);
        let bone = crate::sync::combat::bone_to_send(copy_last_damage_bone(gt, ctx, ped));
        // The copy no longer takes the game's critical headshot (flag 209 above): a gun to the
        // head still kills, as it did when the copy died of it.
        if crate::sync::combat::body_part(bone) == Some(crate::sync::combat::BodyPart::Head)
            && crate::sync::combat::is_critical_gun(weapon_hash)
            && let Some(vmax) = victim_max
        {
            damage = damage.max(vmax);
        }
        let sent = ctx.outbound.send_reliable_event(EventPayload::PlayerHit {
            victim_id: player_id,
            damage,
            weapon_hash,
            bone,
        });
        combat.counters.hits_sent += 1;
        let part = crate::sync::combat::body_part(bone).map_or("unknown".to_owned(), |p| format!("{p:?}"));
        log_line(log, format!("[combat] hit player {player_id} for {damage} ({part}) (copy lost {drop} of {nominal:.0}, health {cur:.0}/{max:.0}, victim max {victim_max:?}, weapon {}, sent={sent})", crate::weapons::display_name(weapon_hash)));
        hit_bone = Some(bone);
    }
    if cur < max && cur > 0.0 && set_ped_health(gt, ped_ctx, ped, max) {
        combat.copy_health_reset(player_id, ped, max);
    }
    hit_bone
}

/// The bone the game recorded for the copy's last damage (`GET_PED_LAST_DAMAGE_BONE`).
fn copy_last_damage_bone(gt: &GameThread, ctx: &TickCtx<'_>, ped: u64) -> Option<u32> {
    use vicelink_game::natives::{self, Arg, rva};
    let h = vicelink_game::entity::get_script_handle(gt, ctx.title_base, ctx.rvas, ped)?;
    let mut out: u32 = 0;
    let f = ctx.rvas.get("native.get_ped_last_damage_bone").unwrap_or(rva::GET_PED_LAST_DAMAGE_BONE);
    let ok = natives::call(gt, ctx.title_base, f, &[Arg::Handle(h), Arg::U64(&mut out as *mut u32 as u64)]).is_some_and(natives::ret_bool);
    ok.then_some(out)
}

/// `SET_ENTITY_MAX_HEALTH` (the native `character.rs` already uses for bodies) to
/// [`crate::sync::combat::COPY_HEALTH_POOL`], then the health to match.
fn raise_copy_health_pool(gt: &GameThread, ped_ctx: &PedContext<'_>, ped: u64) -> bool {
    use vicelink_game::natives::{self, Arg, rva};
    let pool = crate::sync::combat::COPY_HEALTH_POOL;
    let Some(h) = vicelink_game::entity::get_script_handle(gt, ped_ctx.base, ped_ctx.rvas, ped) else { return false };
    let f = ped_ctx.rvas.get("native.set_entity_max_health").unwrap_or(rva::SET_ENTITY_MAX_HEALTH);
    natives::call(gt, ped_ctx.base, f, &[Arg::Handle(h), Arg::I32(pool as i32)]).is_some() && set_ped_health(gt, ped_ctx, ped, pool)
}

/// Switches a copy's damage proofs with PvP: off -> fully proofed (spawn default), on -> no
/// proofs at all (bullets, melee, fire, explosions, falls) and friendly fire is allowed. A zone
/// owner (0.18.0, `npc_hits`) leaves bullets through with PvP off, so its people can hit followers.
#[allow(clippy::too_many_arguments)]
fn tick_copy_armour(
    combat: &mut crate::sync::combat::CombatState,
    log: Option<&LogHandle>,
    gt: &GameThread,
    ped_ctx: &PedContext<'_>,
    player_id: u16,
    name: &str,
    ped: u64,
    ent_id: u32,
    pvp: bool,
    npc_hits: bool,
) {
    let mode = if pvp { 2 } else if npc_hits { 1 } else { 0 };
    if !combat.armour_change_needed(player_id, ped, mode) {
        return;
    }
    use vicelink_game::ped::{InvincibilityMode, apply_invincibility};
    let (proofs, what) = match mode {
        2 => (InvincibilityMode::None, "can now be shot (PvP on)"),
        1 => (InvincibilityMode::AiHazardsOnly, "can be shot by the people of your zone (PvP off)"),
        _ => (InvincibilityMode::Full, "is bullet-proof (PvP off)"),
    };
    apply_invincibility(gt, ped_ctx, ped, ent_id, proofs);
    // 464 = PCF_CanBeAttackedByFriendlyPed (copies share the player's relationship group).
    set_copy_ped_config_flag(gt, ped_ctx.base, ped_ctx.rvas, ent_id, 464, pvp);
    // 209 = PCF_NoCriticalHits: a headshot killed the copy here at once whatever its health
    // (0.25.0 test: 8 copies deleted and made again mid-fight). The kill is sent instead.
    set_copy_ped_config_flag(gt, ped_ctx.base, ped_ctx.rvas, ent_id, 209, true);
    combat.armour_applied(player_id, ped, mode);
    log_line(log, format!("[combat] copy of '{name}' (#{player_id}) {what}"));
}

/// `ENTITY::HAS_ENTITY_BEEN_DAMAGED_BY_ANY_PED(entity)`.
const HAS_ENTITY_BEEN_DAMAGED_BY_ANY_PED: u64 = 0x03C0_D050;

/// Zone owner (0.18.0): health the copy of follower `player_id` lost to anything but us (our
/// people's bullets) is sent to that follower as `NpcHitPlayer`, then healed back. Our own hits
/// are left to [`tick_copy_combat`] (PvP).
fn tick_copy_npc_hits(
    combat: &mut crate::sync::combat::CombatState,
    log: Option<&LogHandle>,
    gt: &GameThread,
    ped_ctx: &PedContext<'_>,
    player_id: u16,
    (ped, local_ped): (u64, u64),
    (pvp, near): (bool, bool),
    ctx: &mut TickCtx<'_>,
) {
    let Some((cur, max)) = read_ped_health(ctx.title_base, ctx.rvas, ped) else { return };
    let drop = max - cur.max(0.0);
    // A dead copy is the player's own death shown here (or one just revived, its copy not made
    // again yet): never a hit. The 2026-12-18 log: a revived player got 867 more from it.
    if drop < 1.0 || cur <= 0.0 {
        return;
    }
    // Ours, by timing: the PvP path reports it (and heals the copy).
    if pvp && combat.our_recent_attack(ctx.now, near, drop) {
        return;
    }
    // A mirrored rocket of another player blew up here (0.22.0): its shooter's game reports the
    // hits; this copy's loss here is not news for anyone.
    if crate::sync::combat::mirrored_blast_active(ctx.now) {
        if cur > 0.0 && set_ped_health(gt, ped_ctx, ped, max) {
            combat.copy_health_reset(player_id, ped, max);
        }
        return;
    }
    let by_us = {
        use vicelink_game::natives::{self, Arg, rva};
        let h = |p| vicelink_game::entity::get_script_handle(gt, ctx.title_base, ctx.rvas, p);
        match (h(ped), (local_ped != 0).then(|| h(local_ped)).flatten()) {
            (Some(copy_h), Some(me)) => natives::call(
                gt,
                ctx.title_base,
                ctx.rvas.get("native.has_entity_been_damaged_by_entity").unwrap_or(rva::HAS_ENTITY_BEEN_DAMAGED_BY_ENTITY),
                &[Arg::Handle(copy_h), Arg::Handle(me), Arg::Bool(true), Arg::Bool(false)],
            )
            .is_some_and(natives::ret_bool),
            _ => false,
        }
    };
    if by_us && pvp {
        return; // a PvP hit of ours: tick_copy_combat reports it
    }
    // Only a person's hit is news: a fall, a crash or a fire on the copy is the copy's own (its
    // player never had it). The 2026-12-18 log: a parachute landing sent 767 to the player.
    let by_a_person = !by_us && {
        use vicelink_game::natives::{self, Arg, rva};
        let key = |k: &str, d: u64| ctx.rvas.get(k).unwrap_or(d);
        let h = vicelink_game::entity::get_script_handle(gt, ctx.title_base, ctx.rvas, ped);
        h.is_some_and(|h| {
            let any_ped = natives::call(gt, ctx.title_base, key("native.has_entity_been_damaged_by_any_ped", HAS_ENTITY_BEEN_DAMAGED_BY_ANY_PED), &[Arg::Handle(h)]).is_some_and(natives::ret_bool);
            let _ = natives::call(gt, ctx.title_base, key("native.clear_entity_last_damage_entity", rva::CLEAR_ENTITY_LAST_DAMAGE_ENTITY), &[Arg::Handle(h)]);
            any_ped
        })
    };
    if !by_us && !by_a_person {
        log_line(log, format!("[combat] copy of player {player_id} lost {drop:.0} to no person (a fall, a crash or a fire here): not sent, healed"));
    }
    if by_a_person {
        let drop_u = drop.round().clamp(1.0, f32::from(vicelink_mp_proto::MAX_HIT_DAMAGE)) as u16;
        let victim_max = crate::sync::combat::remote_health(player_id).map(|(_, m)| m);
        let damage = crate::sync::combat::scale_hit_damage(drop_u, combat.copy_nominal_max(player_id, ped, max), victim_max);
        let sent = ctx.outbound.send_reliable_event(EventPayload::NpcHitPlayer { victim_id: player_id, damage, weapon_hash: 0 });
        log_line(log, format!("[combat] a person of your zone hit player {player_id} for {damage} (copy lost {drop:.0} of {max:.0}, sent={sent})"));
    }
    if cur > 0.0 && set_ped_health(gt, ped_ctx, ped, max) {
        combat.copy_health_reset(player_id, ped, max);
    }
}

/// Sends an economy command (`/drop`, `/pickup`, ...) to the server, logged.
fn send_economy(log: Option<&LogHandle>, ctx: &TickCtx<'_>, cmd: String) {
    log_line(log, format!("[economy] {cmd}"));
    if !ctx.outbound.send_reliable_event(EventPayload::Chat { text: cmd }) {
        log_line(log, "[economy] not sent (not connected)");
    }
}

/// An object-pool slot and generation as one number (the economy's object id).
fn object_id(key: vicelink_game::pools::EntityKey) -> u64 {
    (u64::from(key.slot) << 16) | u64::from(key.generation)
}

fn object_key(id: u64) -> vicelink_game::pools::EntityKey {
    vicelink_game::pools::EntityKey { slot: (id >> 16) as u16, generation: id as u16 }
}

/// Object-pool slots looked at per tick (the whole pool in a few frames).
const DROP_SCAN_SLOTS: usize = 256;
/// Weapon objects near us are checked this often while a weapon waits for one.
const DROP_CHECK_EVERY: Duration = Duration::from_millis(250);

/// Watches the object pool for objects that appear next to us (0.15.0): a weapon dropped through
/// the game's weapon wheel lies there as a weapon object. Only objects that show up after the
/// first full pass count (never the ones already around), and only those checked with the
/// game's `IS_PICKUP_WEAPON_OBJECT_VALID` and attached to no ped or vehicle become drops.
#[derive(Default)]
struct DropScan {
    /// Pool storage the scan warmed up on (a reloaded pool starts over).
    storage: usize,
    scanned: usize,
    events: Vec<vicelink_game::pools::PoolEvent>,
    /// New objects near us: (key, first seen).
    recent: Vec<(vicelink_game::pools::EntityKey, Instant)>,
    checked_at: Option<Instant>,
    /// Last check result per object, so each is logged once (and again when it changes).
    logged: HashMap<u64, bool>,
}

impl DropScan {
    #[allow(clippy::too_many_arguments)]
    fn tick(
        &mut self,
        log: Option<&LogHandle>,
        gt: &GameThread,
        ped_ctx: &PedContext<'_>,
        pool: Option<&mut vicelink_game::pools::PoolIndex>,
        me: [f32; 3],
        ctx: &TickCtx<'_>,
        now_ms: f64,
    ) {
        use vicelink_game::natives::{self, Arg, rva};
        use vicelink_game::pools::PoolEvent;
        let Some(pool) = pool else { return };
        if crate::economy::balance().is_none() {
            return;
        }
        let now = ctx.now;
        if pool.slab.storage != self.storage {
            log_line(log, format!("[economy] watching {} object slots for dropped weapons", pool.slab.max_count));
            *self = Self { storage: pool.slab.storage, ..Self::default() };
        }
        self.events.clear();
        let offsets = vicelink_game::pools::PoolOffsets::from_rvas(ped_ctx.rvas);
        pool.scan_slice(DROP_SCAN_SLOTS, &offsets, now_ms, Some(&mut self.events));
        let warm = self.scanned >= pool.slab.max_count;
        self.scanned = self.scanned.saturating_add(DROP_SCAN_SLOTS);
        if warm {
            for ev in &self.events {
                let key = match *ev {
                    PoolEvent::Spawned { key, .. } | PoolEvent::Recycled { new_key: key, .. } => key,
                    PoolEvent::Despawned { .. } => continue,
                };
                // Room for the throw: it is checked against DROP_SCAN_M where it lies.
                if pool.get_by_key(key).is_some_and(|e| dist_3d(e.last_pos, me) <= crate::economy::DROP_SCAN_M + 2.0) {
                    self.recent.push((key, now));
                }
            }
        }
        self.recent.retain(|(k, t)| now.saturating_duration_since(*t) < Duration::from_secs(8) && pool.is_key_live(*k));
        let n = |key: &str, fallback: u64, args: &[Arg]| natives::call(gt, ped_ctx.base, ped_ctx.rvas.get(key).unwrap_or(fallback), args);
        for id in crate::economy::take_hidden_objects() {
            let h = pool.get_by_key(object_key(id)).and_then(|e| vicelink_game::entity::get_script_handle(gt, ped_ctx.base, ped_ctx.rvas, e.ptr as u64));
            let Some(h) = h else {
                log_line(log, format!("[economy] our taken drop's object {id:#x} is already gone"));
                continue;
            };
            n("native.set_entity_visible", rva::SET_ENTITY_VISIBLE, &[Arg::Handle(h), Arg::Bool(false), Arg::Bool(false)]);
            n("native.set_entity_collision", rva::SET_ENTITY_COLLISION, &[Arg::Handle(h), Arg::Bool(false), Arg::Bool(false), Arg::Bool(false)]);
            n("native.prevent_collection_of_portable_pickup", rva::PREVENT_COLLECTION_OF_PORTABLE_PICKUP, &[Arg::Handle(h), Arg::Bool(true), Arg::Bool(false)]);
            let visible = n("native.is_entity_visible", rva::IS_ENTITY_VISIBLE, &[Arg::Handle(h)]).is_some_and(natives::ret_bool);
            log_line(log, format!("[economy] hid our taken drop's object {id:#x}: still visible {visible}"));
        }
        self.logged.retain(|id, _| self.recent.iter().any(|(k, _)| object_id(*k) == *id));
        if !crate::economy::wants_ground_at(now) || self.checked_at.is_some_and(|t| now.saturating_duration_since(t) < DROP_CHECK_EVERY) {
            return;
        }
        self.checked_at = Some(now);
        for &(key, _) in &self.recent {
            let id = object_id(key);
            if crate::economy::object_known(id) {
                continue;
            }
            let Some(e) = pool.get_by_key(key) else { continue };
            let Some(h) = vicelink_game::entity::get_script_handle(gt, ped_ctx.base, ped_ctx.rvas, e.ptr as u64) else {
                if self.logged.insert(id, false).is_none() {
                    log_line(log, format!("[economy] new object {id:#x} {:.1} m away: no script handle, skipped", dist_3d(e.last_pos, me)));
                }
                continue;
            };
            let flag = |k: &str, rva: u64| n(k, rva, &[Arg::Handle(h)]).is_some_and(natives::ret_bool);
            let weapon = flag("native.is_pickup_weapon_object_valid", rva::IS_PICKUP_WEAPON_OBJECT_VALID);
            let on_ped = flag("native.is_entity_attached_to_any_ped", rva::IS_ENTITY_ATTACHED_TO_ANY_PED);
            let on_vehicle = flag("native.is_entity_attached_to_any_vehicle", rva::IS_ENTITY_ATTACHED_TO_ANY_VEHICLE);
            let pos = n("native.get_entity_coords", rva::GET_ENTITY_COORDS, &[Arg::Handle(h), Arg::Bool(false)]).map_or(e.last_pos, natives::ret_vec3);
            let away = dist_3d(pos, me);
            let ok = weapon && !on_ped && !on_vehicle && away <= crate::economy::DROP_SCAN_M;
            if self.logged.insert(id, ok) != Some(ok) {
                let model = n("native.get_entity_model", rva::GET_ENTITY_MODEL, &[Arg::Handle(h)]).map_or(0, natives::ret_u32);
                log_line(
                    log,
                    format!(
                        "[economy] new object {id:#x} model {model:#010x} {away:.1} m away at ({:.2}, {:.2}, {:.2}): weapon pickup {weapon}, on a ped {on_ped}, on a vehicle {on_vehicle} -> {}",
                        pos[0],
                        pos[1],
                        pos[2],
                        if ok { "a dropped weapon" } else { "not ours" }
                    ),
                );
            }
            if ok {
                for cmd in crate::economy::on_ground_weapon(id, pos, now) {
                    send_economy(log, ctx, cmd);
                }
            }
        }
    }
}

/// Fills the ammo of a weapon just given (the inventory add gives none): "full", "none" for a
/// weapon without ammo (melee, tools) or "failed".
fn give_ammo(gt: &GameThread, ped_ctx: &PedContext<'_>, ped: u64, w: u32) -> String {
    let Some(h) = vicelink_game::entity::get_script_handle(gt, ped_ctx.base, ped_ctx.rvas, ped) else { return "failed (no handle)".into() };
    match vicelink_game::weapon_mods::fill_ammo(gt, ped_ctx.base, h, w) {
        Some(n) => n.to_string(),
        None => "none".into(),
    }
}

/// How soon the carried list is read after a weapon left our hand.
const HELD_CHANGE_POLL: Duration = Duration::from_millis(500);

/// Our side of the server economy, once per tick on the game thread: weapons the server gave or
/// took, attachments of the weapon in hand, drops and pickups (0.14.0, `crate::economy`).
/// Returns whether our carried list must not go to the server now (dead or changing bodies).
/// Free tools (0.19.0): one weapon request per frame. `true` when weapons changed.
fn tick_free_weapons(
    log: Option<&LogHandle>,
    gt: &GameThread,
    ped_ctx: &PedContext<'_>,
    local: &vicelink_game::ped::LocalPedState,
    carried: &[u32],
    ctx: &TickCtx<'_>,
) -> bool {
    use crate::free_tools::{self as ft, WeaponReq as R};
    use crate::toasts::{ToastKind, push};
    let names = |l: &[u32]| l.iter().map(|&w| crate::weapons::display_name(w)).collect::<Vec<_>>().join(", ");
    let check = REMOVE_CHECK.lock().ok().and_then(|mut c| c.take_if(|c| ctx.now >= c.at));
    if let Some(c) = check {
        let Some(h) = vicelink_game::entity::get_script_handle(gt, ped_ctx.base, ped_ctx.rvas, local.entity) else { return false };
        let kept = carried_weapons(gt, ped_ctx, h);
        if kept.is_empty() || c.fallback_used {
            let gone = c.total.saturating_sub(kept.len());
            log_line(log, format!("[free_tools] remove all: {gone} of {} gone; still carried: [{}]", c.total, names(&kept)));
            push(if kept.is_empty() { ToastKind::Info } else { ToastKind::Warn }, format!("Removed {gone} of {} weapons", c.total), ctx.now);
        } else {
            // One try of the game's own remove-all, then one last read: never more.
            let called = vicelink_game::weapon_mods::remove_all_weapons(gt, ped_ctx.base, h);
            log_line(log, format!("[free_tools] remove all: still carried after {REMOVE_CHECK_AFTER:?}: [{}]; the game's remove-all-weapons native, once: called={called}", names(&kept)));
            if let Ok(mut slot) = REMOVE_CHECK.lock() {
                *slot = Some(RemoveCheck { at: ctx.now + REMOVE_CHECK_AFTER, fallback_used: true, ..c });
            }
        }
        return true;
    }
    let Some(req) = ft::take_weapon() else { return false };
    if (local.flags & ped_flag::DEAD) != 0 || crate::sync::character::between_bodies(ctx.now) {
        return false;
    }
    match req {
        R::Give(w, from) => {
            use std::sync::atomic::{AtomicU32, Ordering};
            static NO_ROOM: AtomicU32 = AtomicU32::new(0);
            let r = vicelink_game::ped::give_ped_weapon(gt, ped_ctx, local.entity, local.entity_id, w, false);
            if matches!(r, vicelink_game::ped::ArmResult::Failed) {
                NO_ROOM.fetch_add(1, Ordering::Relaxed);
                log_line(log, format!("[free_tools] no room for {} ({from}): the game's carry limit", crate::weapons::display_name(w)));
            } else {
                let ammo = give_ammo(gt, ped_ctx, local.entity, w);
                log_line(log, format!("[free_tools] gave {} ({from}): {r:?}, ammo {ammo}", crate::weapons::display_name(w)));
            }
            if ft::weapons_idle() {
                let n = NO_ROOM.swap(0, Ordering::Relaxed);
                if n > 0 {
                    push(ToastKind::Info, format!("No room for {n} weapons: the game's carry limit"), ctx.now);
                }
            }
            true
        }
        R::Class(i) => {
            let Some(&(class, name)) = crate::weapons::MENU_CLASSES.get(i) else { return false };
            let list = ft::group_weapons(class);
            let line = if list.is_empty() { "You carry one melee weapon: pick it from the list".to_owned() } else { format!("{name}: {} weapons", list.len()) };
            push(ToastKind::Info, line, ctx.now);
            log_line(log, format!("[free_tools] Give All {name} (menu): {} weapons", list.len()));
            ft::queue_weapons_first(list, "Give All <class>");
            false
        }
        R::All => {
            let list = ft::WEAPON_SET.to_vec();
            push(ToastKind::Info, format!("Weapon set: {} weapons", list.len()), ctx.now);
            log_line(log, format!("[free_tools] Give Weapon Set (menu): {}", names(&list)));
            ft::queue_weapons_first(list, "Give Weapon Set");
            false
        }
        R::LoadLoadout => {
            let saved = ft::loadout();
            let list = ft::loadout_to_give(saved.clone());
            let line = if list.is_empty() { "No saved loadout yet".to_owned() } else { format!("Saved loadout: {} weapons", list.len()) };
            push(ToastKind::Info, line, ctx.now);
            log_line(log, format!("[free_tools] Load Saved Loadout (menu): giving [{}]; left out (tools, sports items, extra melee): {}", names(&list), saved.len() - list.len()));
            ft::queue_weapons_first(list, "Load Saved Loadout");
            false
        }
        R::SaveLoadout => {
            ft::save_loadout(carried.to_vec());
            push(ToastKind::Info, format!("Loadout saved: {} weapons", carried.len()), ctx.now);
            log_line(log, format!("[free_tools] loadout saved: {}", carried.iter().map(|&w| crate::weapons::display_name(w)).collect::<Vec<_>>().join(", ")));
            false
        }
        R::RemoveAll => {
            let Some(h) = vicelink_game::entity::get_script_handle(gt, ped_ctx.base, ped_ctx.rvas, local.entity) else { return false };
            // Every weapon carried, not only the 16 sent to the server (`carried`).
            let all = carried_weapons(gt, ped_ctx, h);
            let (taken, refused): (Vec<u32>, Vec<u32>) = all.iter().partition(|&&w| vicelink_game::weapon_mods::remove_weapon(gt, ped_ctx.base, h, w));
            // The game queues each removal, so what is gone is read again a little later.
            log_line(log, format!("[free_tools] Remove All Weapons (menu): {} of {} removals taken; refused: [{}]; checking in {REMOVE_CHECK_AFTER:?}", taken.len(), all.len(), names(&refused)));
            if let Ok(mut slot) = REMOVE_CHECK.lock() {
                *slot = Some(RemoveCheck { at: ctx.now + REMOVE_CHECK_AFTER, total: all.len(), fallback_used: false });
            }
            true
        }
    }
}

/// How long after Remove All the carried list is read again (the removals are queued).
const REMOVE_CHECK_AFTER: Duration = Duration::from_millis(500);

/// The pending re-read after Remove All: at most two (a second one after the one fallback).
struct RemoveCheck {
    at: Instant,
    total: usize,
    fallback_used: bool,
}

static REMOVE_CHECK: std::sync::Mutex<Option<RemoveCheck>> = std::sync::Mutex::new(None);

/// Lowest health that is "almost dead" for [`low_health_watch`].
const LOW_HEALTH: f32 = 10.0;
/// How long health may sit at [`LOW_HEALTH`] or less, alive, before it is logged.
const LOW_HEALTH_FOR: Duration = Duration::from_secs(5);

/// Open problem (0.20.2): after repeated crashes the player's health stopped at 4-6 and they
/// never died. One line when health sits that low, alive, for [`LOW_HEALTH_FOR`], and one when it
/// ends (died or healed), with what we knew, so the next log shows whether it happens again.
fn low_health_watch(health: f32, max: f32, dead: bool, in_car: bool, now: Instant) -> Option<String> {
    static W: std::sync::Mutex<(Option<Instant>, bool)> = std::sync::Mutex::new((None, false));
    let mut w = W.lock().ok()?;
    let low = !dead && max > 0.0 && health > 0.0 && health <= LOW_HEALTH;
    match (low, w.0) {
        (true, None) => {
            w.0 = Some(now);
            None
        }
        (true, Some(t)) if !w.1 && now.saturating_duration_since(t) >= LOW_HEALTH_FOR => {
            w.1 = true;
            Some(format!(
                "[health] stuck low: {health:.1} of {max:.0} for {} s and not dead ({}); the game did not end it",
                LOW_HEALTH_FOR.as_secs(),
                if in_car { "in a car" } else { "on foot" }
            ))
        }
        (false, Some(t)) => {
            let logged = w.1;
            *w = (None, false);
            logged.then(|| {
                format!(
                    "[health] low health ended after {:.0} s: {}",
                    now.saturating_duration_since(t).as_secs_f32(),
                    if dead { "died".to_owned() } else { format!("health {health:.0}") }
                )
            })
        }
        _ => None,
    }
}

fn tick_local_economy(
    log: Option<&LogHandle>,
    gt: &GameThread,
    ped_ctx: &PedContext<'_>,
    local: &vicelink_game::ped::LocalPedState,
    (before, polled): (&[u32], Option<&[u32]>),
    objects: Option<&vicelink_game::pools::PoolIndex>,
    ctx: &TickCtx<'_>,
) -> bool {
    use vicelink_game::weapon_mods as wm;
    if crate::economy::balance().is_none() {
        return false;
    }
    let now = ctx.now;
    let Some(h) = vicelink_game::entity::get_script_handle(gt, ped_ctx.base, ped_ctx.rvas, local.entity) else { return false };
    let send = |cmd: String| send_economy(log, ctx, cmd);
    let grant = crate::economy::next_grant(now);
    // A saved list from before 0.21.0 may hold several melee weapons: a second would be put in
    // the hand, swapped and dropped (read live: grants come one per tick, faster than the poll).
    let in_the_way = grant
        .as_ref()
        .filter(|(w, _)| crate::weapons::class_of(*w) == Some(crate::weapons::WeaponClass::Melee))
        .and_then(|(w, _)| crate::weapons::melee_in_the_way(*w, &carried_weapons(gt, ped_ctx, h)));
    if let (Some((w, _)), Some(m)) = (&grant, in_the_way) {
        log_line(log, format!("[economy] server gave {}: not given, we carry {} and the game keeps one melee weapon", crate::weapons::display_name(*w), crate::weapons::display_name(m)));
    } else if let Some((w, keys)) = grant {
        let r = vicelink_game::ped::give_ped_weapon(gt, ped_ctx, local.entity, local.entity_id, w, false);
        // The saved rounds (0.25.0), or full for a weapon the server has none for; read back
        // later, as the rounds were found at 0 after rejoining.
        let saved = crate::economy::saved_rounds(w);
        let ammo = match saved {
            Some(n) => wm::set_ammo(gt, ped_ctx.base, h, w, n),
            None => wm::fill_ammo(gt, ped_ctx.base, h, w),
        };
        if let Some(n) = ammo {
            crate::economy::check_rounds_later(w, n, 0, now);
        }
        let what = match (saved, ammo) {
            (_, None) => "no ammo type (melee or a tool)".to_owned(),
            (Some(_), Some(n)) => format!("{n} saved rounds"),
            (None, Some(n)) => format!("{n} rounds (full)"),
        };
        // Attachments are not put on: the only way to reach the weapon object drops it (0.16.0).
        log_line(log, format!("[economy] server gave {} ({} saved attachments, not put on): {r:?}, ammo: {what}", crate::weapons::display_name(w), keys.len()));
    }
    if let Some((w, wanted, tries)) = crate::economy::due_rounds_check(now) {
        let have = wm::ammo_of(gt, ped_ctx.base, h, w);
        if have.is_some_and(|n| n >= wanted) {
            log_line(log, format!("[economy] {}: {wanted} rounds took (try {tries})", crate::weapons::display_name(w)));
        } else if tries >= crate::economy::AMMO_TRIES {
            log_line(log, format!("[economy] {}: wanted {wanted} rounds, has {have:?} after {tries} tries; giving up (the game keeps its own count)", crate::weapons::display_name(w)));
        } else {
            let set = wm::set_ammo(gt, ped_ctx.base, h, w, wanted);
            log_line(log, format!("[economy] {}: wanted {wanted} rounds, has {have:?}; set again ({set:?}), try {}", crate::weapons::display_name(w), tries + 1));
            crate::economy::check_rounds_later(w, wanted, tries, now);
        }
    }
    if let Some(w) = crate::economy::next_take(now) {
        let all: Vec<u32> = if w == 0 { before.to_vec() } else { vec![w] };
        for t in all {
            let ok = wm::remove_weapon(gt, ped_ctx.base, h, t);
            log_line(log, format!("[economy] server took {}: {}", crate::weapons::display_name(t), if ok { "gone" } else { "not carried" }));
        }
    }
    let dead = (local.flags & ped_flag::DEAD) != 0 || (local.max_health > 0.0 && local.health <= 0.0);
    // A 1v1 or a Team Deathmatch hands out its own weapons with endless ammo: while one runs the
    // server keeps what we brought (no carried list, no rounds, no drops) (0.25.0).
    let in_duel = crate::duel::opponent().is_some() || crate::duel::wants_loadout().is_some() || crate::tdm::wants_loadout().is_some();
    let own_body = !dead && !crate::sync::character::between_bodies(now);
    for w in crate::economy::lost_carried(before, now) {
        let ok = wm::remove_weapon(gt, ped_ctx.base, h, w);
        log_line(log, format!("[economy] our dropped {} was picked up by someone else: {}", crate::weapons::display_name(w), if ok { "taken off us" } else { "could not take it off" }));
    }
    if let Some(after) = polled {
        let alive = own_body && !in_duel;
        let object_live = |id: u64| objects.is_none_or(|p| p.is_key_live(object_key(id)));
        let (cmds, remove) = crate::economy::on_local_loadout(before, after, local.pos, alive, now, &object_live);
        for w in remove {
            let ok = wm::remove_weapon(gt, ped_ctx.base, h, w);
            log_line(log, format!("[economy] {} was picked up by someone else first: {}", crate::weapons::display_name(w), if ok { "taken off again" } else { "could not take it off" }));
        }
        cmds.into_iter().for_each(send);
    }
    let hold = crate::economy::tick_life(own_body, in_duel, before, now) || in_duel;
    if !hold && own_body && crate::economy::ammo_report_due(now) {
        let read: Vec<(u32, i32)> = before.iter().filter_map(|&w| wm::ammo_of(gt, ped_ctx.base, h, w).map(|n| (w, n))).collect();
        crate::economy::ammo_lines(&read).into_iter().for_each(send);
    }
    crate::wallet::take_lines().into_iter().for_each(send);
    let ui_open = crate::input::MP_INPUT_STATE.block_menu_nav.load(std::sync::atomic::Ordering::Acquire);
    if let Some(cmd) = crate::economy::poll_pickup(local.pos, crate::input::key_down(crate::economy::PICKUP_VK), ui_open || dead) {
        send(cmd);
    }
    for note in crate::economy::take_notes() {
        log_line(log, format!("[economy] {note}"));
    }
    hold
}

/// Co-op log: how often each player's snapshot is written there.
const COOP_SNAPSHOT_EVERY: Duration = Duration::from_secs(1);

/// How often our own carried weapons are checked (about 200 game calls each time).
const LOADOUT_POLL: Duration = Duration::from_secs(3);

#[derive(Default)]
struct LocalLoadout {
    /// Every weapon carried at the last read, guns first; the server gets the first 16. The
    /// economy compares whole lists: 0.20.0 log, 36 carried, weapons crossing the 16th place
    /// "left" and one was sent as a drop.
    sent: Vec<u32>,
    polled_at: Option<Instant>,
    sent_at: Option<Instant>,
    /// The weapon in hand last tick (0: none).
    held: u32,
    /// Read again at this time (a weapon just left our hand).
    due: Option<Instant>,
    /// How many weapons the last read found (logged once when over the limit).
    over: usize,
}

impl LocalLoadout {
    /// Every carried weapon when the list changed since the last send (or a newcomer needs them).
    fn poll(&mut self, gt: &GameThread, ped_ctx: &PedContext<'_>, ped: u64, now: Instant) -> Option<Vec<u32>> {
        if self.polled_at.is_some_and(|t| now.saturating_duration_since(t) < LOADOUT_POLL) && !self.due.is_some_and(|d| now >= d) {
            return None;
        }
        self.polled_at = Some(now);
        self.due = None;
        let h = vicelink_game::entity::get_script_handle(gt, ped_ctx.base, ped_ctx.rvas, ped)?;
        let mut now_carried = carried_weapons(gt, ped_ctx, h);
        if now_carried.len() > vicelink_mp_proto::MAX_LOADOUT_WEAPONS && now_carried.len() != self.over {
            // Weapons past the limit never reach the server, so their drops are refused there.
            crate::economy::note(format!("carrying {} weapons, only the first {} are sent", now_carried.len(), vicelink_mp_proto::MAX_LOADOUT_WEAPONS));
        }
        self.over = now_carried.len();
        // Past the limit the guns are kept first, then throwables and melee.
        now_carried.sort_by_key(|&w| crate::weapons::class_of(w).map_or(u8::MAX, |c| c as u8));
        if now_carried == self.sent && self.sent_at.is_some() {
            return None;
        }
        self.sent = now_carried.clone();
        Some(now_carried)
    }
}

/// Every weapon `h` carries, unsorted and uncapped. Tools and toys (binoculars, camera, balls,
/// fishing rod) stay with the game: only real weapons count toward the 16 the server keeps
/// (0.20.0 test: tools took the places).
fn carried_weapons(gt: &GameThread, ped_ctx: &PedContext<'_>, h: vicelink_game::entity::ScriptHandle) -> Vec<u32> {
    use vicelink_game::natives::{self, Arg, rva};
    let has = ped_ctx.rvas.get("native.has_ped_got_weapon").unwrap_or(rva::HAS_PED_GOT_WEAPON);
    crate::weapons::carriable_hashes()
        .filter(|&w| !matches!(crate::weapons::class_of(w), Some(crate::weapons::WeaponClass::Tool | crate::weapons::WeaponClass::Sports)))
        .filter(|&w| natives::call(gt, ped_ctx.base, has, &[Arg::Handle(h), Arg::U32(w), Arg::I32(0), Arg::Bool(false)]).is_some_and(natives::ret_bool))
        .collect()
}

/// A remote player's carried weapons and which of them their current copy was given.
#[derive(Default)]
struct RemoteLoadout {
    weapons: Vec<u32>,
    given_to: u64,
    given: Vec<u32>,
    /// Given to the copy but no longer carried by the player: taken off the copy.
    taken: Vec<u32>,
}

impl RemoteLoadout {
    /// Takes off the copy one weapon the player no longer carries, or gives it the next carried
    /// weapon it lacks (one per tick keeps the frame cheap).
    fn give_next(&mut self, log: Option<&LogHandle>, gt: &GameThread, ped_ctx: &PedContext<'_>, (player_id, name): (u16, &str), (ped, ent_id): (u64, u32)) {
        if self.given_to != ped {
            self.given_to = ped;
            self.given.clear();
            self.taken.clear();
        }
        if let Some(w) = self.taken.pop() {
            let ok = vicelink_game::entity::get_script_handle(gt, ped_ctx.base, ped_ctx.rvas, ped).is_some_and(|h| vicelink_game::weapon_mods::remove_weapon(gt, ped_ctx.base, h, w));
            log_line(log, format!("[weapons] copy of '{name}' (#{player_id}) no longer carries {}: {}", crate::weapons::display_name(w), if ok { "taken off" } else { "it had none" }));
            return;
        }
        // One melee weapon on the copy: a second one is swapped in its hand and dropped by the game.
        let next = |given: &[u32]| self.weapons.iter().copied().find(|w| !given.contains(w) && crate::weapons::melee_in_the_way(*w, given).is_none());
        let Some(w) = next(&self.given) else {
            return;
        };
        self.given.push(w);
        let r = vicelink_game::ped::give_ped_weapon(gt, ped_ctx, ped, ent_id, w, true);
        if r == vicelink_game::ped::ArmResult::Failed || next(&self.given).is_none() {
            log_line(log, format!("[weapons] copy of '{name}' (#{player_id}) carries {}/{} weapons{}", self.given.len(), self.weapons.len(), if r == vicelink_game::ped::ArmResult::Failed { format!(" (could not give {})", crate::weapons::display_name(w)) } else { String::new() }));
        }
    }
}

/// Puts the remote player's current weapon in their copy's hand (unarmed when `want` is 0).
#[allow(clippy::too_many_arguments)]
fn tick_copy_weapon(
    combat: &mut crate::sync::combat::CombatState,
    log: Option<&LogHandle>,
    gt: &GameThread,
    ped_ctx: &PedContext<'_>,
    (player_id, name): (u16, &str),
    (ped, ent_id): (u64, u32),
    want: u32,
    now: std::time::Instant,
) {
    use vicelink_game::natives::{self, Arg, rva};
    use vicelink_game::ped::{ArmResult, give_ped_weapon};
    let verify = combat.weapon_verify_due(player_id, now);
    let due = combat.weapon_due(player_id, ped, want, now);
    if !verify && !due {
        return;
    }
    let handle = vicelink_game::entity::get_script_handle(gt, ped_ctx.base, ped_ctx.rvas, ped);
    let n = |key: &str, fallback: u64, args: &[Arg]| natives::call(gt, ped_ctx.base, ped_ctx.rvas.get(key).unwrap_or(fallback), args);
    // The body's own "no weapon" hash (0xeba4bbde on MP bodies). 0.9.0 logs: it was read back as
    // a wrong weapon (453 misses on the host), so empty-handed copies were re-equipped every 0.5 s,
    // cutting punches and other animations short.
    let fists = handle
        .and_then(|h| n("native.get_default_unarmed_weapon_hash", rva::GET_DEFAULT_UNARMED_WEAPON_HASH, &[Arg::Handle(h)]))
        .map(natives::ret_u32)
        .filter(|&w| w != 0)
        .unwrap_or_else(|| ped_ctx.rvas.get("weapon_unarmed_human").unwrap_or(0x5595_784F) as u32);
    if verify {
        let raw = vicelink_game::ped::read_ped_weapon_hash(gt, ped_ctx, ent_id);
        let actual = if raw == fists { 0 } else { raw };
        if let Some(stale) = combat.weapon_verified(player_id, actual)
            && stale != u32::MAX
        {
            log_line(
                log,
                format!(
                    "[weapons] copy of '{name}' (#{player_id}) holds {actual:#x} but should hold {want:#x} (last equipped {stale:#x}); equipping again"
                ),
            );
        }
    }
    if !due {
        return;
    }
    // 0.9.0 logs: the inner equip call (args 1,0,1,1,0) was often ignored on gun swaps. Put the
    // weapon in hand through the SET_CURRENT_PED_WEAPON native with the local player's arguments.
    let set_in_hand = |hash: u32| {
        handle.is_some_and(|h| {
            n(
                "native.set_current_ped_weapon",
                rva::SET_CURRENT_PED_WEAPON,
                &[Arg::Handle(h), Arg::U32(hash), Arg::Bool(true), Arg::I32(0), Arg::Bool(false), Arg::Bool(false), Arg::I32(0)],
            )
            .is_some()
        })
    };
    let (ok, how) = if want == 0 {
        (set_in_hand(fists), "unarmed (native)")
    } else {
        match give_ped_weapon(gt, ped_ctx, ped, ent_id, want, true) {
            ArmResult::Failed => (false, "failed"),
            r => {
                // 0.25.1: a copy given a gun holds no rounds for it, so the game swapped heavy guns
                // (the LMG) out of its hand every 0.5-3.5 s and their shots used the stand-in gun's
                // muffled sound. The copy never fires on its own (its bullets are ours), so endless
                // rounds change nothing else.
                if let Some(h) = handle {
                    let _ = n("native.set_ped_infinite_ammo_all", rva::SET_PED_INFINITE_AMMO_ALL, &[Arg::Handle(h), Arg::Bool(true)]);
                }
                let native = set_in_hand(want);
                let how = match r {
                    ArmResult::Equipped => "already owned",
                    ArmResult::Granted { path: 1 } => "given (inventory)",
                    _ => "given (give_weapon_inner)",
                };
                (true, if native { how } else { "given, native equip unavailable" })
            }
        }
    };
    if let Some(w) = combat.take_weapon_give_up(player_id) {
        log_line(log, format!("[weapons] gave up on {w:#x} for the copy of player #{player_id} after {} tries: the game does not keep it in hand; tried again when they change weapon", crate::sync::combat::WEAPON_MAX_TRIES));
    }
    if combat.weapon_result(player_id, want, ok) {
        log_line(log, format!("[weapons] could not give {want:#x} to copy of '{name}' (#{player_id}); retrying"));
    } else if ok {
        combat.weapon_check_soon(player_id, now);
        log_line(log, format!("[weapons] copy of '{name}' (#{player_id}) now holds {want:#x} ({how})"));
    }
}

/// `PED::GET_PED_PARACHUTE_STATE` (`h -> i32`): 1 opening, 2 open (gliding).
const GET_PED_PARACHUTE_STATE: u64 = 0x04BC_D4C0;
/// `TASK::TASK_PARACHUTE(ped, give, instant)`: the copy opens a parachute of its own.
const TASK_PARACHUTE: u64 = 0x044C_7670;
/// `PED::FORCE_PED_TO_OPEN_PARACHUTE(ped)`.
const FORCE_PED_TO_OPEN_PARACHUTE: u64 = 0x04BC_A190;

/// Our player's parachute is open. New in 0.25.0: its first reads run under the crash guard
/// (read only in the air, so rarely), then it counts as proven for this run.
fn parachute_open(gt: &GameThread, ped_ctx: &PedContext<'_>, ped: u64) -> bool {
    use std::sync::atomic::{AtomicU32, Ordering};
    use vicelink_game::natives::{self, Arg};
    static READS: AtomicU32 = AtomicU32::new(0);
    let Some(h) = vicelink_game::entity::get_script_handle(gt, ped_ctx.base, ped_ctx.rvas, ped) else { return false };
    let read = || {
        natives::call(gt, ped_ctx.base, ped_ctx.rvas.get("native.get_ped_parachute_state").unwrap_or(GET_PED_PARACHUTE_STATE), &[Arg::Handle(h)])
            .map(natives::ret_i32)
            .is_some_and(|s| s == 1 || s == 2)
    };
    let n = READS.load(Ordering::Relaxed);
    if n >= 30 {
        return read();
    }
    let open = crate::crash_guard::run("parachute-read", read);
    if open.is_some() {
        READS.store(n + 1, Ordering::Relaxed);
    }
    open.unwrap_or(false)
}

/// The remote player opened a parachute: their copy opens one too (under the crash guard).
fn open_copy_parachute(gt: &GameThread, ped_ctx: &PedContext<'_>, ped: u64) -> Option<bool> {
    use vicelink_game::natives::{self, Arg};
    let h = vicelink_game::entity::get_script_handle(gt, ped_ctx.base, ped_ctx.rvas, ped)?;
    // As the game's own script does it: the task (give one, at once), then forced open.
    crate::crash_guard::run("remote-parachute", || {
        let task = natives::call(gt, ped_ctx.base, ped_ctx.rvas.get("native.task_parachute").unwrap_or(TASK_PARACHUTE), &[Arg::Handle(h), Arg::Bool(true), Arg::Bool(true)]).is_some();
        let open = natives::call(gt, ped_ctx.base, ped_ctx.rvas.get("native.force_ped_to_open_parachute").unwrap_or(FORCE_PED_TO_OPEN_PARACHUTE), &[Arg::Handle(h)]).is_some();
        task && open
    })
}

/// The copy's `GET_PED_PARACHUTE_STATE` (for the log).
fn copy_parachute_state(gt: &GameThread, ped_ctx: &PedContext<'_>, ped: u64) -> Option<i32> {
    use vicelink_game::natives::{self, Arg};
    let h = vicelink_game::entity::get_script_handle(gt, ped_ctx.base, ped_ctx.rvas, ped)?;
    crate::crash_guard::run("remote-parachute", || {
        natives::call(gt, ped_ctx.base, ped_ctx.rvas.get("native.get_ped_parachute_state").unwrap_or(GET_PED_PARACHUTE_STATE), &[Arg::Handle(h)]).map(natives::ret_i32)
    })
    .flatten()
}

/// Longest a remote shot waits for its gun to be in the copy's hand (a few equip frames).
const SHOT_HOLD: std::time::Duration = std::time::Duration::from_millis(400);

fn log_line(log: Option<&LogHandle>, msg: impl Into<String>) {
    if let Some(log) = log {
        log.info(msg);
    }
}

/// Reads `(current, max)` health of `ped` from its `CHealthComponent` (without creating one).
pub(crate) fn read_ped_health(base: u64, rvas: &RvaTable, ped: u64) -> Option<(f32, f32)> {
    let r_hc = ped_rvas::resolve_rva(
        rvas,
        "get_ped_health_comp",
        ped_rvas::RVA_GET_PED_HEALTH_COMP,
    );
    if base == 0
        || r_hc == 0
        || (ped as usize) < USER_MIN_ADDR
        || rvas.health_comp_cur_off == 0
        || rvas.health_comp_max_off == 0
    {
        return None;
    }
    // SAFETY: verified 2-arg `get_ped_health_comp(CPed*, u8 create=0) -> CHealthComponent*`.
    let get_hc: extern "system" fn(u64, u8) -> u64 =
        unsafe { core::mem::transmute((base + r_hc) as usize) };
    let hc = get_hc(ped, 0);
    if (hc as usize) < USER_MIN_ADDR {
        return None;
    }
    let cur = veh_read::<f32>((hc + rvas.health_comp_cur_off) as usize)?;
    let max = veh_read::<f32>((hc + rvas.health_comp_max_off) as usize)?;
    (cur.is_finite() && max.is_finite() && max > 0.0).then_some((cur, max))
}

// ---------------------------------------------------------------------------
// Friendly relationship & anti-hostile config flags for remote player copies
// ---------------------------------------------------------------------------

/// Verified `PED::SET_PED_RELATIONSHIP_GROUP_HASH(*const ScriptHandle, u32)` impl RVA
/// (`docs/research/vise/NOTES.md:67`, `config/rvas.json:637`).
const RVA_SET_PED_REL_GROUP_HASH: u64 = 0x0174_2A40;
/// Verified `get_ped_config_flags_comp(u32 ent_id) -> comp*` (`config/rvas.json:539`).
const RVA_GET_PED_CONFIG_FLAGS_COMP: u64 = 0x04EF_6280;
/// Verified `CPedConfigFlags` base and override table offsets (`config/rvas.json:270-271`).
const OFF_PED_CONFIG_FLAGS_BASE: u64 = 0x10;
const OFF_PED_CONFIG_FLAGS_OVERRIDE: u64 = 0x9C;
/// Verified `PLAYER` relationship group hash (`config/rvas.json:66`).
const DEFAULT_REL_GROUP_PLAYER: u32 = 0x6F07_83F5;

/// Resolves the friendly relationship group hash applied to every remote player copy
/// (matches Jason/Lucia's `PLAYER` group, falling back to `COMPANION` if `PLAYER` is unset).
#[inline]
pub fn resolve_friendly_rel_group(rvas: &RvaTable) -> u32 {
    if rvas.rel_group_player != 0 {
        rvas.rel_group_player
    } else if rvas.rel_group_companion != 0 {
        rvas.rel_group_companion
    } else {
        DEFAULT_REL_GROUP_PLAYER
    }
}

#[inline]
fn resolve_optional_override_rva(rvas: &RvaTable, key: &str, fallback: u64) -> u64 {
    if rvas.get_raw(key) == Some(0) {
        0
    } else {
        rvas.get(key).unwrap_or(fallback)
    }
}

/// Sets a single verified `ePedScriptConfigFlags` bit on a live ped copy.
fn set_copy_ped_config_flag(
    _gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    ent_id: u32,
    flag: u32,
    enable: bool,
) {
    if base == 0 || ent_id == 0 || flag >= 1120 {
        return;
    }
    let fn_comp = resolve_optional_override_rva(
        rvas,
        "get_ped_config_flags_comp",
        RVA_GET_PED_CONFIG_FLAGS_COMP,
    );
    if fn_comp == 0 {
        return;
    }
    // SAFETY: verified 1-arg `get_ped_config_flags_comp(u32 ent_id) -> comp*` (`src/hook.rs:14858`).
    let get_comp: extern "system" fn(u32) -> u64 =
        unsafe { core::mem::transmute((base + fn_comp) as usize) };
    let comp = get_comp(ent_id);
    if (comp as usize) < USER_MIN_ADDR {
        return;
    }
    let base_off = rvas
        .get("ped_config_flags_base")
        .unwrap_or(OFF_PED_CONFIG_FLAGS_BASE);
    let override_off = rvas
        .get("ped_config_flags_override")
        .unwrap_or(OFF_PED_CONFIG_FLAGS_OVERRIDE);
    let word_off = u64::from(flag >> 5) * 4;
    let bit = 1u32 << (flag & 31);
    for table_off in [base_off, override_off] {
        let addr = (comp + table_off + word_off) as usize;
        if let Some(cur) = veh_read::<u32>(addr) {
            let next = if enable { cur | bit } else { cur & !bit };
            if next != cur {
                let _ = veh_write::<u32>(addr, next);
            }
        }
    }
}

/// Marks a newly spawned or model-swapped remote player copy as friendly to the local player
/// (same `PLAYER` relationship group as Jason/Lucia + non-enemy ped config flags), so GTA VI's
/// native vehicle entry treats non-story driver copies as friendly companions instead of
/// neutral/hostile NPCs to carjack.
fn configure_friendly_copy_ped(
    gt: &GameThread,
    ctx: &PedContext<'_>,
    copy: &mut CopyHandle,
) -> Option<u32> {
    if ctx.base == 0 || !copy.is_valid() {
        return None;
    }

    // Clear hostile / enemy-to-player ped config flags on every remote copy model.
    // Verified `ePedScriptConfigFlags` (`src/hook.rs:18833-18835`):
    // 183 = PCF_PedIsEnemyToPlayer, 193 = PCF_DontAttackPlayerWithoutWantedLevel,
    // 464 = PCF_CanBeAttackedByFriendlyPed.
    if copy.entity_id != 0 {
        set_copy_ped_config_flag(gt, ctx.base, ctx.rvas, copy.entity_id, 183, false);
        set_copy_ped_config_flag(gt, ctx.base, ctx.rvas, copy.entity_id, 193, true);
        set_copy_ped_config_flag(gt, ctx.base, ctx.rvas, copy.entity_id, 464, false);
    }

    let grp = resolve_friendly_rel_group(ctx.rvas);
    let fn_set_rel = resolve_optional_override_rva(
        ctx.rvas,
        "set_ped_rel_group_hash",
        RVA_SET_PED_REL_GROUP_HASH,
    );
    if grp == 0 || fn_set_rel == 0 {
        return None;
    }
    let handle = copy.ensure_script_handle(gt, ctx)?;
    // SAFETY: verified `PED::SET_PED_RELATIONSHIP_GROUP_HASH(*const ScriptHandle, u32)` (`0x01742A40`).
    let set_rel: extern "system" fn(*const vicelink_game::entity::ScriptHandle, u32) =
        unsafe { core::mem::transmute((ctx.base + fn_set_rel) as usize) };
    set_rel(&handle, grp);
    Some(grp)
}

// ---------------------------------------------------------------------------
// Headless unit tests + in-process `mp-server` end-to-end test
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_copy_does_not_replay_the_whole_shot_count() {
        let target = RemotePedTarget { shot_count: 5, ..RemotePedTarget::default() };
        let prev = first_prev_target(&target);
        let batch = vicelink_game::ped::plan_peer_shots(prev.shot_count, target.shot_count, 0.0, true);
        assert_eq!((batch.spawn, batch.dropped), (0, 0), "no phantom shots, nothing counted as not played");
        let later = RemotePedTarget { shot_count: 6, ..target };
        assert_eq!(vicelink_game::ped::plan_peer_shots(target.shot_count, later.shot_count, 0.0, true).spawn, 1, "real shots still play");
    }

    #[test]
    fn player_copy_spawn_is_given_up_after_the_bound_and_tried_again_later() {
        let t0 = Instant::now();
        let mut a = Attempts::new();
        let loading = SpawnError::ModelLoading(0x1);
        assert_eq!(spawn_give_up_reason(&mut a, loading, t0), None);
        assert_eq!(spawn_give_up_reason(&mut a, loading, t0 + PLAYER_SPAWN_GIVE_UP / 2), None);
        let why = spawn_give_up_reason(&mut a, loading, t0 + PLAYER_SPAWN_GIVE_UP).expect("bound reached");
        assert!(why.starts_with("3 tries / 30.0 s"), "{why}");
        // A model the book gave up on (fallback too) cancels at once.
        let mut b = Attempts::new();
        let why = spawn_give_up_reason(&mut b, SpawnError::ModelGaveUp(0x1, "the game kept refusing the model request"), t0).unwrap();
        assert!(why.contains("refusing"));
        // Retry only after the cooldown or with a new model.
        assert!(!give_up_retry_due(t0, 0xA, 0xA, t0 + PLAYER_GIVE_UP_COOLDOWN / 2));
        assert!(!give_up_retry_due(t0, 0xA, 0, t0 + Duration::from_secs(1)), "no model sent is not a new model");
        assert!(give_up_retry_due(t0, 0xA, 0xB, t0 + Duration::from_secs(1)));
        assert!(give_up_retry_due(t0, 0xA, 0xA, t0 + PLAYER_GIVE_UP_COOLDOWN));
    }

    #[test]
    fn a_seat_that_will_not_hold_is_given_up_within_its_window() {
        let t0 = Instant::now();
        let mut a = Attempts::new();
        for i in 0..SEAT_LOOP_MAX - 1 {
            assert!(!note_in_window(&mut a, t0 + Duration::from_secs(u64::from(i)), SEAT_LOOP_MAX, SEAT_LOOP_WINDOW));
        }
        assert!(note_in_window(&mut a, t0 + Duration::from_secs(10), SEAT_LOOP_MAX, SEAT_LOOP_WINDOW));
    }

    #[test]
    fn a_copy_lost_again_and_again_is_not_remade_in_a_loop() {
        let t0 = Instant::now();
        let mut a = Attempts::new();
        for i in 0..RESPAWN_LOOP_MAX - 1 {
            assert!(!note_copy_lost(&mut a, t0 + Duration::from_secs(u64::from(i))));
        }
        assert!(note_copy_lost(&mut a, t0 + Duration::from_secs(10)));
        // Losses spread over more than the window never add up.
        let mut b = Attempts::new();
        for i in 0..20u64 {
            assert!(!note_copy_lost(&mut b, t0 + RESPAWN_LOOP_WINDOW * (i as u32) / 2), "loss {i}");
        }
    }
    use crate::driver::SessionDriver;
    use crate::net::{NetClient, NetConfig, NetQueues};
    use crate::session::{SessionSnapshot, SessionState, parse_join_target};
    use crate::sync::players::track::{
        MIN_INTERP_DELAY_MS, PlayerTrack, PushOutcome, SendCadence,
        build_outbound_player_state,
    };
    use crate::sync::world::{self, VehicleCopy};
    use crate::sync::{SyncRegistry, modules};
    use vicelink_game::budget::FrameBudget;
    use vicelink_game::ped::{LocalPedState, PedDiscreteState};
    use vicelink_mp_proto::{ByeReason, PlayerStateMsg};
    use vicelink_mp_server::{Config as ServerConfig, start as start_server};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU16, Ordering};
    use tempfile::tempdir;

    static E2E_PORT_OFFSET: AtomicU16 = AtomicU16::new(10);

    fn alloc_e2e_port() -> u16 {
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
        let offset = E2E_PORT_OFFSET.fetch_add(1, Ordering::Relaxed) % count;
        base + offset
    }

    fn test_start_info(local_id: u16) -> SessionStartInfo {
        SessionStartInfo {
            local_player_id: local_id,
            local_player_name: format!("Player{local_id}"),
            server_name: "Test Lobby".into(),
            host_name: "Host".into(),
            max_players: 8,
            player_tick_hz: 30,
            vehicle_tick_hz: 30,
            traffic_tick_hz: 20,
            negotiated_caps: vicelink_mp_proto::caps::ALL_V3,
            is_hosting: local_id == 1,
        }
    }

    fn make_on_foot_state(pos: [f32; 3], vel: [f32; 3], heading_deg: f32) -> PlayerState {
        PlayerState {
            pos,
            vel,
            heading_deg,
            move_blend_ratio: 1.5,
            model_hash: 0x6b13_b6b4_3f95_9856,
            weapon_hash: 0,
            flags: pflag::ON_FOOT,
            vehicle_net_id: 0,
            seat: 0,
            state_id: PlayerDiscreteState::Run,
            aim_target: None,
            shots: 0,
        }
    }

    // -----------------------------------------------------------------------
    // 1. Send-rate logic (30 Hz on change, >= 5 Hz idle) & vehicle flag mapping
    // -----------------------------------------------------------------------

    #[test]
    fn send_cadence_holds_30hz_on_any_frame_rate_moving_or_not() {
        let mut cadence = SendCadence::new(30);
        let t0 = Instant::now();
        let s0 = make_on_foot_state([10.0, 20.0, 5.0], [0.0; 3], 90.0);

        // First sample always sends immediately.
        assert!(cadence.should_send(t0, &s0));
        cadence.mark_sent(t0, s0);
        // Not before the period (no 120 Hz flooding), standing still or moving.
        assert!(!cadence.should_send(t0 + Duration::from_millis(16), &s0));
        // 0.25.0: at 40 frames a second (25 ms) it still sends 30 a second, standing still too
        // (before: every second frame, 20 a second, and 5 a second when idle).
        let mut sent = 1;
        for f in 1..=40u64 {
            let now = t0 + Duration::from_millis(25 * f);
            if cadence.should_send(now, &s0) {
                cadence.mark_sent(now, s0);
                sent += 1;
            }
        }
        assert!((30..=31).contains(&sent), "{sent} sends in one second");
        // A jump take-off goes at once, between two scheduled sends.
        let t1 = t0 + Duration::from_millis(1_000);
        let mut s_jump = s0;
        s_jump.state_id = PlayerDiscreteState::Jumping;
        s_jump.flags |= pflag::IN_AIR;
        assert!(cadence.should_send(t1 + Duration::from_millis(10), &s_jump));
    }

    #[test]
    fn outbound_player_state_populates_vehicle_net_id_and_unknown_vehicle_fallback() {
        let mut local = LocalPedState {
            pos: [100.0, 200.0, 10.0],
            heading_deg: 45.0,
            vel: [12.0, 0.0, 0.0],
            move_blend_ratio: 0.0,
            on_foot: true,
            vehicle_ptr: 0,
            seat: 0,
            flags: pflag::ON_FOOT,
            state_id: PedDiscreteState::Idle,
            model_hash: 0xABCD,
            ..LocalPedState::default()
        };

        // 1. On foot: ON_FOOT set, IN_VEHICLE clear, net_id=0, seat=0.
        let p_foot = build_outbound_player_state(&local, None);
        assert!(p_foot.has_flag(pflag::ON_FOOT));
        assert!(!p_foot.in_vehicle());
        assert_eq!(p_foot.vehicle_net_id, 0);
        assert_eq!(p_foot.seat, 0);

        // 2. Seated in a vehicle whose vehicle_net_id has been assigned by vehicles.rs.
        local.on_foot = false;
        local.vehicle_ptr = 0x2000_9000;
        local.seat = 2;
        let p_known = build_outbound_player_state(&local, Some((77, 1)));
        assert!(!p_known.has_flag(pflag::ON_FOOT));
        assert!(p_known.in_vehicle());
        assert_eq!(p_known.vehicle_net_id, 77);
        assert_eq!(p_known.seat, 1);
        assert_eq!(p_known.state_id, PlayerDiscreteState::InVehicle);
        assert!(p_known.is_valid());

        // 3. Seated in a vehicle BEFORE vehicles.rs assigns a net id -> on-foot-less "in vehicle, unknown".
        let p_unknown = build_outbound_player_state(&local, None);
        assert!(!p_unknown.has_flag(pflag::ON_FOOT));
        assert!(p_unknown.in_vehicle());
        assert_eq!(p_unknown.vehicle_net_id, 0);
        assert_eq!(p_unknown.seat, 2);
        assert_eq!(p_unknown.state_id, PlayerDiscreteState::InVehicle);
        assert!(p_unknown.is_valid());
    }

    // -----------------------------------------------------------------------
    // 2. Seq / timestamp ordering, drop-old, and ~100 ms Hermite interpolation
    // -----------------------------------------------------------------------

    #[test]
    fn track_orders_by_seq_and_timestamp_drops_old_and_interpolates_two_updates_behind() {
        let mut track = PlayerTrack::new();
        let t0 = Instant::now();

        // Push 5 states at 30 Hz (0, 33, 66, 100, 133 ms) moving +X at 10 m/s.
        let times = [0u32, 33, 66, 100, 133];
        for (idx, &ts) in times.iter().enumerate() {
            let x = (ts as f32) * 0.01; // 10 m/s
            let st = make_on_foot_state([x, 0.0, 5.0], [10.0, 0.0, 0.0], 270.0);
            let res = track.push(
                (idx as u16) + 10,
                1000 + ts,
                st,
                f64::from(ts),
                t0 + Duration::from_millis(u64::from(ts)),
            );
            assert_eq!(res, PushOutcome::Added);
        }

        // Duplicate seq dropped.
        let dup = make_on_foot_state([99.0, 0.0, 5.0], [0.0; 3], 0.0);
        assert_eq!(
            track.push(14, 1133, dup, 133.0, t0 + Duration::from_millis(133)),
            PushOutcome::DroppedOld
        );

        // Out-of-order older seq dropped.
        assert_eq!(
            track.push(12, 1150, dup, 150.0, t0 + Duration::from_millis(150)),
            PushOutcome::DroppedOld
        );

        // Newer seq with backward timestamp dropped.
        assert_eq!(
            track.push(15, 1100, dup, 150.0, t0 + Duration::from_millis(150)),
            PushOutcome::DroppedOld
        );
        assert_eq!(track.last_seq(), Some(14));

        // Two 33 ms updates behind (0.26.0; 100 ms before): sampled at 150 ms -> x ≈ 1.5 - 10 * d.
        let d = track.delay_ms();
        assert!((MIN_INTERP_DELAY_MS..=70.0).contains(&d), "delay {d}");
        let s = track.sample(150.0).expect("sampled");
        assert!(s.snapped, "first sample should mark snapped");
        assert!(!s.extrapolating);
        assert!((s.state.pos[0] - (1.5 - d as f32 / 100.0)).abs() < 0.05, "pos={:?}", s.state.pos);
        assert!((s.state.vel[0] - 10.0).abs() < 0.2, "vel={:?}", s.state.vel);

        // Second sample advances smoothly without snapping.
        let s2 = track.sample(166.0).expect("sampled2");
        assert!(!s2.snapped);
        assert!(s2.state.pos[0] > s.state.pos[0]);

        // Wrapping u16 sequence number (65535 -> 0 -> 1) accepted cleanly.
        let mut wrap_track = PlayerTrack::new();
        let st_a = make_on_foot_state([0.0, 0.0, 0.0], [0.0; 3], 0.0);
        assert_eq!(wrap_track.push(65535, 100, st_a, 0.0, t0), PushOutcome::Added);
        assert_eq!(wrap_track.push(0, 133, st_a, 33.0, t0), PushOutcome::Added);
        assert_eq!(wrap_track.push(65535, 150, st_a, 50.0, t0), PushOutcome::DroppedOld);
        assert_eq!(wrap_track.push(1, 166, st_a, 66.0, t0), PushOutcome::Added);

        // Huge teleport resets history and signals Jumped + snapped on next sample.
        let far = make_on_foot_state([500.0, 500.0, 20.0], [0.0; 3], 0.0);
        assert_eq!(
            track.push(16, 1166, far, 166.0, t0 + Duration::from_millis(166)),
            PushOutcome::Jumped
        );
        let jumped = track.sample(200.0).expect("jumped sample");
        assert!(jumped.snapped);
        assert_eq!(jumped.state.pos, [500.0, 500.0, 20.0]);

        // Bounded extrapolation (velocity fades out by 400 ms past the newest state, then holds) + jump edge capture.
        let mut jump_track = PlayerTrack::new();
        let run_st = make_on_foot_state([0.0, 0.0, 0.0], [4.0, 0.0, 0.0], 270.0);
        let mut jump_st = make_on_foot_state([0.4, 0.0, 0.0], [4.0, 0.0, 2.0], 270.0);
        jump_st.state_id = PlayerDiscreteState::Jumping;
        jump_st.flags |= pflag::IN_AIR;
        assert_eq!(jump_track.push(1, 100, run_st, 0.0, t0), PushOutcome::Added);
        assert_eq!(jump_track.push(2, 200, jump_st, 100.0, t0), PushOutcome::Added);
        let at_jump = jump_track.sample(200.0).expect("at jump");
        assert!(at_jump.takeoff.is_some(), "takeoff event should be captured");
        let held = jump_track.sample(800.0).expect("extrapolated past cap");
        assert!(held.extrapolating);
        assert_eq!(held.state.vel, [0.0, 0.0, 0.0]);
        // Full speed for 150 ms, then a linear fade over 250 ms: 0.15 + 0.125 s of travel.
        assert!((held.state.pos[0] - (0.4 + 4.0 * 0.275)).abs() < 1e-3);
    }

    // -----------------------------------------------------------------------
    // 3. Copy lifecycle: spawn once, timeout despawn (8s), leave despawn, session end
    // -----------------------------------------------------------------------

    #[test]
    fn copy_lifecycle_spawn_once_timeout_leave_and_session_end_clears_world() {
        world::clear();
        let dir = tempdir().expect("tempdir");
        let log_path = dir.path().join("mp.log");
        let prof_path = dir.path().join("profile.log");
        let log = LogHandle::start(log_path.clone(), prof_path.clone());

        let mut module = PlayerSyncModule::new(Some(log.clone()));
        module.on_session_start(&test_start_info(1));

        let queues = Arc::new(NetQueues::new());
        let outbound = queues.outbound_sender();
        let rvas = RvaTable::default();
        let snap = SessionSnapshot::default();
        let t0 = Instant::now();

        // Receive multiple states for player 2 -> registers ONCE in world.player_copies.
        for seq in 1..=5u16 {
            module.on_message(&InboundMsg::PlayerState {
                seq,
                timestamp_ms: u32::from(seq) * 33,
                msg: PlayerStateMsg {
                    player_id: 2,
                    state: make_on_foot_state([seq as f32, 0.0, 10.0], [1.0, 0.0, 0.0], 0.0),
                },
            });
        }
        // Own local_player_id (1) must be ignored.
        module.on_message(&InboundMsg::PlayerState {
            seq: 1,
            timestamp_ms: 33,
            msg: PlayerStateMsg {
                player_id: 1,
                state: make_on_foot_state([0.0; 3], [0.0; 3], 0.0),
            },
        });
        assert_eq!(module.remote_player_count(), 1);
        with_world(|w| {
            assert_eq!(w.player_copies.len(), 1);
            assert!(w.player_copies.contains_key(&2));
        });

        // Player 3 joins & sends state, then leaves via RosterChange::Left -> despawned immediately.
        module.on_message(&InboundMsg::PlayerState {
            seq: 1,
            timestamp_ms: 50,
            msg: PlayerStateMsg {
                player_id: 3,
                state: make_on_foot_state([20.0, 0.0, 10.0], [0.0; 3], 0.0),
            },
        });
        assert_eq!(module.remote_player_count(), 2);
        module.on_roster_change(
            &RosterChange::Left {
                player_id: 3,
                name: "Alex".into(),
                reason: ByeReason::Leaving,
            },
            &[],
        );
        assert_eq!(module.remote_player_count(), 1);
        with_world(|w| {
            assert!(!w.player_copies.contains_key(&3));
            assert!(w.player_copies.contains_key(&2));
        });

        // Tick at +4 s: player 2 is still alive (< 8 s timeout).
        let mut budget = FrameBudget::start_frame();
        let mut ctx = TickCtx {
            game: None,
            title_base: 0,
            rvas: &rvas,
            budget: &mut budget,
            outbound: &outbound,
            session: &snap,
            now: t0 + Duration::from_secs(4),
            dt_secs: 0.016,
            logger: Some(&log),
        };
        module.on_tick(&mut ctx);
        assert_eq!(module.remote_player_count(), 1);
        assert!(module.remote_sampled_target(2).is_some());

        // Tick at +9 s: player 2 times out (>= 8 s without states) and profiler flushes 5 s line.
        let mut budget2 = FrameBudget::start_frame();
        let mut ctx2 = TickCtx {
            game: None,
            title_base: 0,
            rvas: &rvas,
            budget: &mut budget2,
            outbound: &outbound,
            session: &snap,
            now: t0 + Duration::from_secs(9),
            dt_secs: 0.016,
            logger: Some(&log),
        };
        module.on_tick(&mut ctx2);
        assert_eq!(module.remote_player_count(), 0);
        with_world(|w| assert!(w.player_copies.is_empty()));

        // Player 4 arrives, then session ends -> clears world.player_copies cleanly.
        module.on_message(&InboundMsg::PlayerState {
            seq: 1,
            timestamp_ms: 100,
            msg: PlayerStateMsg {
                player_id: 4,
                state: make_on_foot_state([50.0, 50.0, 10.0], [0.0; 3], 180.0),
            },
        });
        assert_eq!(module.remote_player_count(), 1);
        with_world(|w| assert!(w.player_copies.contains_key(&4)));

        module.on_session_end("Disconnected");
        assert_eq!(module.remote_player_count(), 0);
        with_world(|w| assert!(w.player_copies.is_empty()));

        log.shutdown();
        let main_log = std::fs::read_to_string(&log_path).expect("read mp.log");
        assert!(main_log.contains("player left"), "{main_log}");
        assert!(main_log.contains("timeout (8s without states)"), "{main_log}");
        assert!(main_log.contains("session ended"), "{main_log}");

        let prof_log = std::fs::read_to_string(&prof_path).expect("read profile.log");
        assert!(prof_log.contains("sync_players(5s):"), "{prof_log}");
        assert!(prof_log.contains("states_in 6"), "{prof_log}");
    }

    // -----------------------------------------------------------------------
    // 4. Seat / vehicle decision table
    // -----------------------------------------------------------------------

    #[test]
    fn seat_vehicle_decision_table_covers_all_transitions() {
        let pos = [10.0, 20.0, 5.0];
        let base = SeatInput {
            remote_in_vehicle: false,
            vehicle_net_id: 0,
            seat: 0,
            resolved_vehicle_entity: None,
            vehicle_is_live: false,
            currently_seated_veh: 0,
            currently_seated_net_id: None,
            currently_seated_seat: None,
            currently_hidden: false,
            local_occupies_same_seat: false,
            seat_retry_due: true,
            target_pos: pos,
            seated_vehicle_live: false,
            seat_lost_grace: false,
            seat_exit_grace: false,
        };

        // 1. Plain on foot.
        assert_eq!(decide_vehicle_seat(&base), SeatDecision::OnFoot);
        assert!(decide_vehicle_seat(&base).run_on_foot_movement());

        // 2. Remote enters vehicle whose copy IS spawned -> WarpIntoSeat immediately.
        let enter_live = SeatInput {
            remote_in_vehicle: true,
            vehicle_net_id: 42,
            seat: 0,
            resolved_vehicle_entity: Some(0x2000_5000),
            vehicle_is_live: true,
            ..base
        };
        assert_eq!(
            decide_vehicle_seat(&enter_live),
            SeatDecision::WarpIntoSeat {
                veh_entity: 0x2000_5000,
                seat: 0,
                unhide_first: false,
            }
        );

        // 3. Already seated in same (veh, seat) -> KeepInSeat (skip on-foot walk).
        let keep = SeatInput {
            currently_seated_veh: 0x2000_5000,
            currently_seated_net_id: Some(42),
            currently_seated_seat: Some(0),
            ..enter_live
        };
        assert_eq!(
            decide_vehicle_seat(&keep),
            SeatDecision::KeepInSeat {
                veh_entity: 0x2000_5000,
                seat: 0,
            }
        );
        assert!(!decide_vehicle_seat(&keep).run_on_foot_movement());

        // 4. Switches seat inside same vehicle -> WarpIntoSeat to new seat.
        let switch_seat = SeatInput { seat: 1, ..keep };
        assert_eq!(
            decide_vehicle_seat(&switch_seat),
            SeatDecision::WarpIntoSeat {
                veh_entity: 0x2000_5000,
                seat: 1,
                unhide_first: false,
            }
        );

        // 5. Remote enters vehicle whose copy is NOT spawned yet -> HideNearPosition.
        let wait_car = SeatInput {
            remote_in_vehicle: true,
            vehicle_net_id: 99,
            seat: 0,
            resolved_vehicle_entity: None,
            vehicle_is_live: false,
            ..base
        };
        assert_eq!(
            decide_vehicle_seat(&wait_car),
            SeatDecision::HideNearPosition {
                pos,
                apply_hide_flags: true,
            }
        );
        // 5b. For the first moment (the car's copy being made) the copy stays in sight on foot.
        assert_eq!(decide_vehicle_seat(&SeatInput { seat_lost_grace: true, ..wait_car }), SeatDecision::OnFoot);
        assert_eq!(
            decide_vehicle_seat(&SeatInput { seat_lost_grace: true, currently_hidden: true, ..wait_car }),
            SeatDecision::HideNearPosition { pos, apply_hide_flags: false },
            "already hidden: stays hidden"
        );

        // 6. Vehicle copy spawns while ped was hidden -> WarpIntoSeat with unhide_first = true.
        let car_arrived = SeatInput {
            resolved_vehicle_entity: Some(0x2000_6000),
            vehicle_is_live: true,
            currently_hidden: true,
            ..wait_car
        };
        assert_eq!(
            decide_vehicle_seat(&car_arrived),
            SeatDecision::WarpIntoSeat {
                veh_entity: 0x2000_6000,
                seat: 0,
                unhide_first: true,
            }
        );

        // 6b. Failed warp cooling down while hidden must NOT flicker visible every frame.
        let cooling_hidden = SeatInput {
            seat_retry_due: false,
            ..car_arrived
        };
        assert_eq!(
            decide_vehicle_seat(&cooling_hidden),
            SeatDecision::HideNearPosition {
                pos,
                apply_hide_flags: false,
            }
        );

        // 7. Vehicle copy despawns while ped was seated -> DetachAndHide.
        let car_gone = SeatInput {
            resolved_vehicle_entity: None,
            vehicle_is_live: false,
            ..keep
        };
        assert_eq!(
            decide_vehicle_seat(&car_gone),
            SeatDecision::DetachAndHide { pos }
        );

        // 7b. Lookup gap for the SAME live vehicle (even past 2 s SEAT_LOST_GRACE) -> stay seated!
        //     Fixes Andy blinking out of 0x262d82240 when world.vehicle_entity(65537) misses while
        //     the seated car itself is still live.
        let lookup_gap = SeatInput {
            seated_vehicle_live: true,
            seat_lost_grace: true,
            ..car_gone
        };
        assert_eq!(
            decide_vehicle_seat(&lookup_gap),
            SeatDecision::KeepInSeat {
                veh_entity: 0x2000_5000,
                seat: 0,
            }
        );
        let gap_past_grace_same_veh = SeatInput {
            seat_lost_grace: false,
            ..lookup_gap
        };
        assert_eq!(
            decide_vehicle_seat(&gap_past_grace_same_veh),
            SeatDecision::KeepInSeat {
                veh_entity: 0x2000_5000,
                seat: 0,
            }
        );

        // 7c. Remote still reports in_vehicle with net_id == 0 (briefly missing net_id) while
        //     the seated car is live -> stay seated even past SEAT_LOST_GRACE.
        let missing_net_id = SeatInput {
            vehicle_net_id: 0,
            seat_lost_grace: false,
            ..lookup_gap
        };
        assert_eq!(
            decide_vehicle_seat(&missing_net_id),
            SeatDecision::KeepInSeat {
                veh_entity: 0x2000_5000,
                seat: 0,
            }
        );

        // 7d. Remote switched to a DIFFERENT unresolved vehicle net_id -> stay seated during
        //     SEAT_LOST_GRACE, then DetachAndHide once grace expires.
        let switched_other_veh = SeatInput {
            vehicle_net_id: 99,
            currently_seated_net_id: Some(42),
            seated_vehicle_live: true,
            seat_lost_grace: true,
            ..car_gone
        };
        assert_eq!(
            decide_vehicle_seat(&switched_other_veh),
            SeatDecision::KeepInSeat {
                veh_entity: 0x2000_5000,
                seat: 0,
            }
        );
        let switched_other_expired = SeatInput {
            seat_lost_grace: false,
            ..switched_other_veh
        };
        assert_eq!(
            decide_vehicle_seat(&switched_other_expired),
            SeatDecision::DetachAndHide { pos }
        );

        // 7e. Brief `!remote_in_vehicle` packet flicker while the seated car is live -> stay seated
        //     during SEAT_EXIT_GRACE, then DetachToOnFoot once the remote really left the car.
        let brief_exit_flicker = SeatInput {
            remote_in_vehicle: false,
            currently_seated_veh: 0x2000_5000,
            currently_seated_net_id: Some(42),
            currently_seated_seat: Some(0),
            seated_vehicle_live: true,
            seat_exit_grace: true,
            ..base
        };
        assert_eq!(
            decide_vehicle_seat(&brief_exit_flicker),
            SeatDecision::KeepInSeat {
                veh_entity: 0x2000_5000,
                seat: 0,
            }
        );
        let real_exit_after_grace = SeatInput {
            seat_exit_grace: false,
            ..brief_exit_flicker
        };
        assert_eq!(
            decide_vehicle_seat(&real_exit_after_grace),
            SeatDecision::DetachToOnFoot { unhide: false }
        );

        // 7f. Local player occupies same seat while seated in live car with lookup miss -> DetachAndHide.
        let seated_conflict = SeatInput {
            local_occupies_same_seat: true,
            ..gap_past_grace_same_veh
        };
        assert_eq!(
            decide_vehicle_seat(&seated_conflict),
            SeatDecision::DetachAndHide { pos }
        );

        // 8. Remote exits vehicle from seated (no exit grace) -> DetachToOnFoot.
        let exit_car = SeatInput {
            remote_in_vehicle: false,
            currently_seated_veh: 0x2000_5000,
            currently_seated_net_id: Some(42),
            currently_seated_seat: Some(0),
            ..base
        };
        assert_eq!(
            decide_vehicle_seat(&exit_car),
            SeatDecision::DetachToOnFoot { unhide: false }
        );
        assert!(decide_vehicle_seat(&exit_car).run_on_foot_movement());

        // 9. Remote exits vehicle while hidden waiting for car -> UnhideToOnFoot.
        let exit_hidden = SeatInput {
            remote_in_vehicle: false,
            currently_hidden: true,
            ..base
        };
        assert_eq!(
            decide_vehicle_seat(&exit_hidden),
            SeatDecision::UnhideToOnFoot
        );

        // 10. Local player occupies same (net_id, seat) -> hide instead of ejecting local player.
        let conflict = SeatInput {
            local_occupies_same_seat: true,
            ..enter_live
        };
        assert_eq!(
            decide_vehicle_seat(&conflict),
            SeatDecision::HideNearPosition {
                pos,
                apply_hide_flags: true,
            }
        );

        // Sanity check world.vehicle_entity integration with VehicleCopy.
        world::clear();
        with_world(|w| {
            w.vehicle_copies.insert(
                42,
                VehicleCopy {
                    entity: 0x2000_5000,
                    owner_id: 2,
                    model: 0x1234,
                },
            );
            assert_eq!(w.vehicle_entity(42), Some(0x2000_5000));
            assert_eq!(w.vehicle_entity(99), None);
        });
        world::clear();
    }

    // -----------------------------------------------------------------------
    // 6. E2E test through in-process `mp-server`: two headless clients
    // -----------------------------------------------------------------------

    #[test]
    fn e2e_in_process_server_player_sync_module_tracks_remote_player() {
        world::clear();
        // Verify default `modules()` registers `players`.
        assert!(modules().iter().any(|m| m.name() == "players"));

        let port = alloc_e2e_port();
        let server = start_server(ServerConfig {
            name: "PlayerSync E2E".into(),
            host_name: Some("Alice".into()),
            port,
            max_players: 8,
            ping_interval: Duration::from_millis(80),
            roster_interval: Duration::from_millis(120),
            ..ServerConfig::default()
        })
        .expect("start in-process mp-server");

        let addr = format!("127.0.0.1:{}", server.port());
        let cfg = NetConfig {
            ping_interval: Duration::from_millis(80),
            ..NetConfig::default()
        };

        // Shared probe inside a wrapper SyncModule so Bob's real `PlayerSyncModule` can be inspected.
        struct InspectablePlayers {
            inner: PlayerSyncModule,
            last_target: Arc<std::sync::Mutex<Option<SampledPlayerState>>>,
            remote_count: Arc<std::sync::Mutex<usize>>,
        }
        impl SyncModule for InspectablePlayers {
            fn name(&self) -> &'static str {
                self.inner.name()
            }
            fn on_session_start(&mut self, info: &SessionStartInfo) {
                self.inner.on_session_start(info);
            }
            fn on_session_end(&mut self, reason: &str) {
                self.inner.on_session_end(reason);
                *self.remote_count.lock().unwrap() = self.inner.remote_player_count();
            }
            fn on_message(&mut self, msg: &InboundMsg) {
                self.inner.on_message(msg);
            }
            fn on_roster_change(&mut self, change: &RosterChange, roster: &[RosterPlayer]) {
                self.inner.on_roster_change(change, roster);
            }
            fn on_tick(&mut self, ctx: &mut TickCtx<'_>) {
                self.inner.on_tick(ctx);
                *self.remote_count.lock().unwrap() = self.inner.remote_player_count();
                // Capture first remote player's sampled track target.
                if let Some((&id, _)) = self.inner.remotes.iter().next() {
                    *self.last_target.lock().unwrap() = self.inner.remote_sampled_target(id);
                }
            }
        }

        let target = parse_join_target(&addr).expect("parse addr");
        let alice_net = NetClient::connect(target.clone(), "Alice".into(), cfg.clone(), None, None)
            .expect("alice connect");
        let bob_net =
            NetClient::connect(target, "Bob".into(), cfg, None, None).expect("bob connect");

        let mut alice_driver = SessionDriver::new(SyncRegistry::with_defaults(None), None);
        alice_driver.attach_direct(Arc::clone(alice_net.queues()), &addr, "Alice", true);

        let bob_last_target = Arc::new(std::sync::Mutex::new(None));
        let bob_remote_count = Arc::new(std::sync::Mutex::new(0));
        let bob_reg = SyncRegistry::new(
            vec![Box::new(InspectablePlayers {
                inner: PlayerSyncModule::new(None),
                last_target: Arc::clone(&bob_last_target),
                remote_count: Arc::clone(&bob_remote_count),
            })],
            None,
        );
        let mut bob_driver = SessionDriver::new(bob_reg, None);
        bob_driver.attach_direct(Arc::clone(bob_net.queues()), &addr, "Bob", false);

        let rvas = RvaTable::default();

        // Wait for both clients to connect and see each other in the roster.
        let connect_deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < connect_deadline {
            let now = Instant::now();
            let mut b1 = FrameBudget::start_frame();
            alice_driver.tick(None, 0, &rvas, &mut b1, None, now);
            let mut b2 = FrameBudget::start_frame();
            bob_driver.tick(None, 0, &rvas, &mut b2, None, now);
            if alice_driver.session().is_connected()
                && bob_driver.session().is_connected()
                && bob_driver.session().roster.len() == 2
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(alice_driver.session().state, SessionState::Connected);
        assert_eq!(bob_driver.session().state, SessionState::Connected);

        // Alice sends a stream of PlayerStates along +X at 30 Hz.
        let alice_out = alice_driver.outbound().unwrap().clone();
        for step in 0..6u32 {
            let x = 200.0 + (step as f32) * 0.4;
            let st = make_on_foot_state([x, -150.0, 14.0], [12.0, 0.0, 0.0], 270.0);
            assert!(alice_out.send_player_state(st));
            let now = Instant::now();
            let mut b1 = FrameBudget::start_frame();
            alice_driver.tick(None, 0, &rvas, &mut b1, None, now);
            let mut b2 = FrameBudget::start_frame();
            bob_driver.tick(None, 0, &rvas, &mut b2, None, now);
            std::thread::sleep(Duration::from_millis(33));
        }

        // Wait briefly for Bob's PlayerSyncModule to receive and sample Alice's track.
        let track_deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < track_deadline {
            let now = Instant::now();
            let mut b1 = FrameBudget::start_frame();
            alice_driver.tick(None, 0, &rvas, &mut b1, None, now);
            let mut b2 = FrameBudget::start_frame();
            bob_driver.tick(None, 0, &rvas, &mut b2, None, now);
            if let Some(sampled) = *bob_last_target.lock().unwrap()
                && sampled.state.pos[0] >= 200.0
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        let sampled = bob_last_target
            .lock()
            .unwrap()
            .expect("Bob's PlayerSyncModule must see Alice's sampled target track");
        let alice_id = alice_driver.session().local_player_id;
        assert_eq!(*bob_remote_count.lock().unwrap(), 1);
        with_world(|w| assert!(w.player_copies.contains_key(&alice_id)));
        assert!(
            (200.0..=206.0).contains(&sampled.state.pos[0]),
            "unexpected sampled pos: {:?}",
            sampled.state.pos
        );
        assert!((sampled.state.pos[1] - (-150.0)).abs() < 0.1);
        assert!((sampled.state.pos[2] - 14.0).abs() < 0.1);

        // Alice leaves cleanly -> Bob's PlayerSyncModule drops her track and clears world.player_copies.
        alice_net.leave();
        // Detach only after Bob observes PlayerLeft so we specifically test Bob's leave despawn path.
        let leave_deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < leave_deadline {
            let mut b2 = FrameBudget::start_frame();
            bob_driver.tick(None, 0, &rvas, &mut b2, None, Instant::now());
            if *bob_remote_count.lock().unwrap() == 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(*bob_remote_count.lock().unwrap(), 0);
        with_world(|w| assert!(w.player_copies.is_empty()));

        alice_driver.detach_direct("Left");
        bob_net.leave();
        bob_driver.detach_direct("Left");
        server.stop().expect("stop server cleanly");
    }

    // -----------------------------------------------------------------------
    // 7. End-to-end recorded jump / climb / vault playback through PlayerTrack
    // -----------------------------------------------------------------------

    #[test]
    fn send_cadence_sends_takeoff_rising_edge_immediately_without_breaking_30hz_throttle() {
        let mut cadence = SendCadence::new(30);
        let t0 = Instant::now();
        let run = make_on_foot_state([10.0, 20.0, 5.0], [4.0, 0.0, 0.0], 270.0);
        assert!(cadence.should_send(t0, &run));
        cadence.mark_sent(t0, run);

        // Ordinary running motion inside 33 ms active interval is still throttled.
        let run2 = make_on_foot_state([10.1, 20.0, 5.0], [4.0, 0.0, 0.0], 270.0);
        assert!(!cadence.should_send(t0 + Duration::from_millis(16), &run2));

        // Jump rising edge inside 16 ms sends immediately to preserve exact take-off pose.
        let mut jump = run2;
        jump.state_id = PlayerDiscreteState::Jumping;
        jump.flags |= pflag::IN_AIR;
        assert!(cadence.should_send(t0 + Duration::from_millis(16), &jump));
        cadence.mark_sent(t0 + Duration::from_millis(16), jump);

        // Sustained Jumping on the very next frame (no longer a rising edge) respects 30 Hz.
        let mut jump2 = jump;
        jump2.pos[2] += 0.1;
        assert!(!cadence.should_send(t0 + Duration::from_millis(24), &jump2));

        // Climb / vault rising edge also sends immediately.
        let mut climb = jump2;
        climb.state_id = PlayerDiscreteState::Climbing;
        assert!(cadence.should_send(t0 + Duration::from_millis(24), &climb));
    }

    #[test]
    fn recorded_jump_and_climb_tracks_produce_one_task_and_zero_snaps() {
        use vicelink_game::ped::{
            AIR_TRIGGER_MAX_DIST_M, AirAction, AirInput, AirTracker, DEFAULT_DT_S, DiscreteEvent,
            LocoInput, LocoSettings, MovementDecision, PedOrderBudget, PedOrderTier,
            RemotePedTarget, WalkHold, Walker, detect_discrete_transitions, plan_copy_movement,
        };

        let t0 = Instant::now();

        // --- A. Recorded jump sequence: run -> take-off -> air -> land -> run ---
        let mut track = PlayerTrack::new();
        let mut seq = 1u16;
        // 30 Hz recorded packets across 0..=1200 ms:
        //   0..=264 ms  : running at 4.0 m/s
        // 297..=528 ms  : Jumping (take-off at 297 ms)
        // 561..=693 ms  : Falling (descending)
        // 726..=1200 ms : landed, running at 4.0 m/s
        for step in 0..=36u32 {
            let ts_ms = step * 33;
            let t_s = (ts_ms as f32) / 1000.0;
            let x = 4.0 * t_s;
            let (z, vz, state_id, flags) = if ts_ms < 297 {
                (10.0, 0.0, PlayerDiscreteState::Run, pflag::ON_FOOT)
            } else if ts_ms <= 528 {
                let at = ((ts_ms - 297) as f32) / 1000.0;
                (
                    10.0 + 4.0 * at - 4.9 * at * at,
                    4.0 - 9.8 * at,
                    PlayerDiscreteState::Jumping,
                    pflag::ON_FOOT | pflag::IN_AIR,
                )
            } else if ts_ms <= 693 {
                let at = ((ts_ms - 297) as f32) / 1000.0;
                (
                    (10.0 + 4.0 * at - 4.9 * at * at).max(10.0),
                    -2.5,
                    PlayerDiscreteState::Falling,
                    pflag::ON_FOOT | pflag::IN_AIR,
                )
            } else {
                (10.0, 0.0, PlayerDiscreteState::Run, pflag::ON_FOOT)
            };
            let st = PlayerState {
                pos: [x, 0.0, z],
                vel: [4.0, 0.0, vz],
                heading_deg: 270.0,
                move_blend_ratio: 2.0,
                model_hash: 0x6b13_b6b4_3f95_9856,
                weapon_hash: 0,
                flags,
                vehicle_net_id: 0,
                seat: 0,
                state_id,
                aim_target: None,
                shots: 0,
            };
            let outcome = track.push(
                seq,
                1000 + ts_ms,
                st,
                f64::from(ts_ms),
                t0 + Duration::from_millis(u64::from(ts_ms)),
            );
            assert_eq!(
                outcome,
                PushOutcome::Added,
                "recorded jump packet at {ts_ms} ms must never trigger PushOutcome::Jumped"
            );
            seq += 1;
        }

        // Play back at 60 Hz from local_now = 150 ms to 1250 ms (after initial spawn sample).
        let settings = LocoSettings::DEFAULT;
        let mut budget = PedOrderBudget::default();
        let mut walker = Walker::default();
        let mut air = AirTracker::default();
        let mut here = [0.2f32, 0.0, 10.0];
        let mut prev_target: Option<RemotePedTarget> = None;
        let mut jump_triggers = 0u32;
        let mut climb_triggers = 0u32;
        let mut snaps = 0u32;
        let mut jump_engaged_until_ms = 0.0f64;

        for frame in 1u64..=68 {
            let local_ms = 150.0 + (frame as f64) * (1000.0 / 60.0);
            let sampled = track.sample(local_ms).expect("sampled");
            let mut target = sampled.to_remote_target();
            if frame == 1 {
                // First spawn frame places the copy directly at target.pos.
                here = target.pos;
                target.snapped = false;
            }
            let prev = prev_target.unwrap_or_else(|| RemotePedTarget {
                takeoff: target.takeoff,
                state_id: target.state_id,
                discrete_flags: target.discrete_flags,
                ..RemotePedTarget::default()
            });

            let mut jump_edge = None;
            let mut climb_edge = None;
            for ev in detect_discrete_transitions(&prev, &target) {
                match ev {
                    DiscreteEvent::Jump {
                        pos, heading_deg, ..
                    } => jump_edge = Some((pos, heading_deg)),
                    DiscreteEvent::Climb {
                        kind,
                        pos,
                        heading_deg,
                        ..
                    } => climb_edge = Some((kind, pos, heading_deg)),
                    _ => {}
                }
            }

            let copy_air = jump_engaged_until_ms > 0.0 && target.timestamp_ms <= jump_engaged_until_ms;
            let air_plan = air.step(&AirInput {
                frame,
                now_ms: target.timestamp_ms,
                enabled: true,
                on_foot: true,
                blocked: false,
                jump_edge,
                climb_edge,
                remote_discrete: target.discrete_flags,
                here,
                copy_jumping: copy_air,
                copy_climbing_or_vaulting: false,
                copy_falling: false,
                copy_in_air: copy_air,
                has_task_jump: true,
                has_task_climb: true,
            });

            match air_plan.action {
                AirAction::TriggerJump { align_pos, .. } => {
                    jump_triggers += 1;
                    assert!(dist_3d(here, align_pos) <= AIR_TRIGGER_MAX_DIST_M);
                    here = align_pos;
                    jump_engaged_until_ms = target.timestamp_ms + 380.0;
                    walker.forget();
                }
                AirAction::TriggerClimb { .. } => {
                    climb_triggers += 1;
                }
                AirAction::Landed => {
                    walker.reset_handback();
                }
                AirAction::None | AirAction::TrackXyOnly | AirAction::FallbackXyz => {}
            }

            let walk_hold = if matches!(air_plan.action, AirAction::FallbackXyz) {
                WalkHold::AirFallbackXyz
            } else if air_plan.active() {
                WalkHold::AirXyOnly
            } else {
                WalkHold::Normal
            };

            match plan_copy_movement(
                walk_hold,
                &settings,
                &LocoInput {
                    frame,
                    dt_s: DEFAULT_DT_S,
                    pos: target.pos,
                    vel: target.vel,
                    heading_deg: target.heading_deg,
                    remote_mbr: Some(target.move_blend_ratio),
                    here,
                    here_heading_deg: 270.0,
                    snapped: target.snapped,
                    task_ended: false,
                    actual_speed_mps: Some(4.0),
                    actual_mbr: Some(2.0),
                },
                &mut walker,
                &mut budget,
                PedOrderTier::Friend,
            ) {
                MovementDecision::Hold(step) => {
                    if let Some((p, _)) = step.light_pos {
                        here = p;
                    } else {
                        here[0] += 4.0 * DEFAULT_DT_S;
                    }
                }
                MovementDecision::Walk(plan) => {
                    if plan.snap.is_some() {
                        snaps += 1;
                    }
                    here[0] += 4.0 * DEFAULT_DT_S;
                    here[2] = target.pos[2];
                }
            }
            prev_target = Some(target);
        }

        assert_eq!(jump_triggers, 1, "recorded jump track must fire TASK_JUMP exactly once");
        assert_eq!(climb_triggers, 0);
        assert_eq!(snaps, 0, "recorded jump track must produce zero snaps");

        // --- B. Recorded climb/vault sequence through PlayerTrack ---
        let mut climb_track = PlayerTrack::new();
        for step in 0..=30u32 {
            let ts_ms = step * 33;
            let (pos, vel, state_id, flags) = if ts_ms < 231 {
                let x = 2.0 * (ts_ms as f32) / 1000.0;
                ([x, 0.0, 5.0], [2.0, 0.0, 0.0], PlayerDiscreteState::Run, pflag::ON_FOOT)
            } else if ts_ms <= 594 {
                let frac = ((ts_ms - 231) as f32) / 363.0;
                (
                    [0.46 + frac * 1.1, 0.0, 5.0 + frac * 1.3],
                    [1.5, 0.0, 1.5],
                    PlayerDiscreteState::Vaulting,
                    pflag::ON_FOOT | pflag::IN_AIR,
                )
            } else if ts_ms == 627 {
                // Trailing Jumping packet at end of CTaskJump vault: must NOT emit a Jump!
                (
                    [1.6, 0.0, 6.3],
                    [2.0, 0.0, 0.0],
                    PlayerDiscreteState::Jumping,
                    pflag::ON_FOOT,
                )
            } else {
                let x = 1.6 + 2.0 * ((ts_ms - 627) as f32) / 1000.0;
                ([x, 0.0, 6.3], [2.0, 0.0, 0.0], PlayerDiscreteState::Run, pflag::ON_FOOT)
            };
            let st = PlayerState {
                pos,
                vel,
                heading_deg: 270.0,
                move_blend_ratio: 1.5,
                model_hash: 0x6b13_b6b4_3f95_9856,
                weapon_hash: 0,
                flags,
                vehicle_net_id: 0,
                seat: 0,
                state_id,
                aim_target: None,
                shots: 0,
            };
            assert_eq!(
                climb_track.push(
                    (step as u16) + 1,
                    2000 + ts_ms,
                    st,
                    f64::from(ts_ms),
                    t0 + Duration::from_millis(u64::from(ts_ms)),
                ),
                PushOutcome::Added
            );
        }

        let mut walker_c = Walker::default();
        let mut air_c = AirTracker::default();
        let mut here_c = [0.0f32, 0.0, 5.0];
        let mut prev_c: Option<RemotePedTarget> = None;
        let mut climb_count = 0u32;
        let mut jump_count = 0u32;
        let mut climb_snaps = 0u32;
        let mut climb_engaged_until_ms = 0.0f64;

        for frame in 1u64..=60 {
            let local_ms = 130.0 + (frame as f64) * (1000.0 / 60.0);
            let sampled = climb_track.sample(local_ms).expect("climb sampled");
            let mut target = sampled.to_remote_target();
            if frame == 1 {
                here_c = target.pos;
                target.snapped = false;
            }
            let prev = prev_c.unwrap_or_else(|| RemotePedTarget {
                takeoff: target.takeoff,
                state_id: target.state_id,
                discrete_flags: target.discrete_flags,
                ..RemotePedTarget::default()
            });

            let mut jump_edge = None;
            let mut climb_edge = None;
            for ev in detect_discrete_transitions(&prev, &target) {
                match ev {
                    DiscreteEvent::Jump {
                        pos, heading_deg, ..
                    } => jump_edge = Some((pos, heading_deg)),
                    DiscreteEvent::Climb {
                        kind,
                        pos,
                        heading_deg,
                        ..
                    } => climb_edge = Some((kind, pos, heading_deg)),
                    _ => {}
                }
            }

            let copy_climb =
                climb_engaged_until_ms > 0.0 && target.timestamp_ms <= climb_engaged_until_ms;
            let air_plan = air_c.step(&AirInput {
                frame,
                now_ms: target.timestamp_ms,
                enabled: true,
                on_foot: true,
                blocked: false,
                jump_edge,
                climb_edge,
                remote_discrete: target.discrete_flags,
                here: here_c,
                copy_jumping: false,
                copy_climbing_or_vaulting: copy_climb,
                copy_falling: false,
                copy_in_air: copy_climb,
                has_task_jump: true,
                has_task_climb: true,
            });

            match air_plan.action {
                AirAction::TriggerClimb { align_pos, .. } => {
                    climb_count += 1;
                    here_c = align_pos;
                    climb_engaged_until_ms = target.timestamp_ms + 340.0;
                    walker_c.forget();
                }
                AirAction::TriggerJump { .. } => {
                    jump_count += 1;
                }
                AirAction::Landed => {
                    here_c = target.pos;
                    walker_c.reset_handback();
                }
                AirAction::None | AirAction::TrackXyOnly | AirAction::FallbackXyz => {}
            }

            let walk_hold = if matches!(air_plan.action, AirAction::FallbackXyz) {
                WalkHold::AirFallbackXyz
            } else if air_plan.active() {
                WalkHold::AirXyOnly
            } else {
                WalkHold::Normal
            };

            match plan_copy_movement(
                walk_hold,
                &settings,
                &LocoInput {
                    frame,
                    dt_s: DEFAULT_DT_S,
                    pos: target.pos,
                    vel: target.vel,
                    heading_deg: target.heading_deg,
                    remote_mbr: Some(target.move_blend_ratio),
                    here: here_c,
                    here_heading_deg: 270.0,
                    snapped: target.snapped,
                    task_ended: false,
                    actual_speed_mps: Some(2.0),
                    actual_mbr: Some(1.5),
                },
                &mut walker_c,
                &mut budget,
                PedOrderTier::Friend,
            ) {
                MovementDecision::Hold(step) => {
                    if let Some((p, _)) = step.light_pos {
                        here_c = p;
                    }
                }
                MovementDecision::Walk(plan) => {
                    if plan.snap.is_some() {
                        climb_snaps += 1;
                    }
                    here_c[0] += 2.0 * DEFAULT_DT_S;
                    here_c[2] = target.pos[2];
                }
            }
            prev_c = Some(target);
        }

        assert_eq!(climb_count, 1, "recorded vault/climb track must fire TASK_CLIMB exactly once");
        assert_eq!(jump_count, 0, "trailing CTaskJump Jumping bit must not fire a second TASK_JUMP");
        assert_eq!(climb_snaps, 0, "recorded vault/climb track must produce zero snaps");
    }

    #[test]
    fn standing_jump_through_player_track_fires_task_jump_once_and_holds_walker() {
        use vicelink_game::ped::{
            AirAction, AirInput, AirTracker, DEFAULT_DT_S, DiscreteEvent, JumpEdgeStatus,
            LocoInput, LocoSettings, MovementDecision, PedOrderBudget, PedOrderTier,
            RemotePedTarget, WalkHold, Walker, detect_discrete_transitions, plan_copy_movement,
        };

        let t0 = Instant::now();

        // Test both native `Jumping` state and `IN_AIR + vz > 1.2` without `Jumping`
        // after 5 Hz idle heartbeats (the exact standing-still cadence before a standing jump).
        for inferred_only in [false, true] {
            let mut cadence = SendCadence::new(30);
            let mut track = PlayerTrack::new();
            let mut seq = 1u16;

            // 1. Stand still at speed 0 for 1.2 s (5 Hz idle heartbeats every 200 ms).
            for beat in 0..=6u32 {
                let ts_ms = beat * 200;
                let st = PlayerState {
                    pos: [10.0, 20.0, 5.0],
                    vel: [0.0, 0.0, 0.0],
                    heading_deg: 45.0,
                    move_blend_ratio: 0.0,
                    model_hash: 0x6b13_b6b4_3f95_9856,
                    weapon_hash: 0,
                    flags: pflag::ON_FOOT,
                    vehicle_net_id: 0,
                    seat: 0,
                    state_id: PlayerDiscreteState::Idle,
                    aim_target: None,
                    shots: 0,
                };
                let now = t0 + Duration::from_millis(u64::from(ts_ms));
                assert!(cadence.should_send(now, &st));
                cadence.mark_sent(now, st);
                assert_eq!(
                    track.push(seq, 5000 + ts_ms, st, f64::from(ts_ms), now),
                    PushOutcome::Added
                );
                seq += 1;
            }

            // 2. Standing jump take-off 16 ms after the last idle heartbeat (bypasses 30 Hz wait!).
            //    Total air time ~460 ms (1216..=1678 ms), then standing idle again.
            for step in 0..=26u32 {
                let ts_ms = 1216 + step * 33;
                let air_s = ((ts_ms - 1216) as f32) / 1000.0;
                let (z, vz, state_id, flags) = if ts_ms <= 1480 {
                    let z = 5.0 + 3.8 * air_s - 4.9 * air_s * air_s;
                    let vz = 3.8 - 9.8 * air_s;
                    let sid = if inferred_only {
                        PlayerDiscreteState::Idle
                    } else {
                        PlayerDiscreteState::Jumping
                    };
                    (z, vz, sid, pflag::ON_FOOT | pflag::IN_AIR)
                } else if ts_ms <= 1678 {
                    let z = (5.0 + 3.8 * air_s - 4.9 * air_s * air_s).max(5.0);
                    (
                        z,
                        -2.0,
                        PlayerDiscreteState::Falling,
                        pflag::ON_FOOT | pflag::IN_AIR,
                    )
                } else {
                    (5.0, 0.0, PlayerDiscreteState::Idle, pflag::ON_FOOT)
                };
                let st = PlayerState {
                    pos: [10.0, 20.0, z],
                    vel: [0.0, 0.0, vz],
                    heading_deg: 45.0,
                    move_blend_ratio: 0.0,
                    model_hash: 0x6b13_b6b4_3f95_9856,
                    weapon_hash: 0,
                    flags,
                    vehicle_net_id: 0,
                    seat: 0,
                    state_id,
                    aim_target: None,
                    shots: 0,
                };
                let now = t0 + Duration::from_millis(u64::from(ts_ms));
                if step == 0 {
                    assert!(
                        cadence.should_send(now, &st),
                        "standing jump rising edge (inferred_only={inferred_only}) must bypass 30 Hz wait"
                    );
                }
                cadence.mark_sent(now, st);
                assert_eq!(
                    track.push(seq, 5000 + ts_ms, st, f64::from(ts_ms), now),
                    PushOutcome::Added
                );
                seq += 1;
            }

            // 3. Play back at 60 Hz across the standing jump and landing.
            let settings = LocoSettings::DEFAULT;
            let mut budget = PedOrderBudget::default();
            let mut walker = Walker::default();
            let mut air = AirTracker::default();
            let here = [10.0f32, 20.0, 5.0];
            let mut prev_target: Option<RemotePedTarget> = None;
            let mut jump_triggers = 0u32;
            let mut retasked_mid_jump = 0u32;
            let mut landed = false;
            let mut jump_engaged_until_ms = 0.0f64;

            for frame in 1u64..=105 {
                let local_ms = 900.0 + (frame as f64) * (1000.0 / 60.0);
                let sampled = track.sample(local_ms).expect("sampled standing jump");
                let mut target = sampled.to_remote_target();
                if frame == 1 {
                    target.snapped = false;
                }
                let prev = prev_target.unwrap_or_else(|| RemotePedTarget {
                    takeoff: target.takeoff,
                    state_id: target.state_id,
                    discrete_flags: target.discrete_flags,
                    ..RemotePedTarget::default()
                });

                let mut jump_edge = None;
                for ev in detect_discrete_transitions(&prev, &target) {
                    if let DiscreteEvent::Jump {
                        pos, heading_deg, ..
                    } = ev
                    {
                        jump_edge = Some((pos, heading_deg));
                    }
                }

                let copy_air =
                    jump_engaged_until_ms > 0.0 && target.timestamp_ms <= jump_engaged_until_ms;
                let air_plan = air.step(&AirInput {
                    frame,
                    now_ms: target.timestamp_ms,
                    enabled: true,
                    on_foot: true,
                    blocked: false,
                    jump_edge,
                    climb_edge: None,
                    remote_discrete: target.discrete_flags,
                    here,
                    copy_jumping: copy_air,
                    copy_climbing_or_vaulting: false,
                    copy_falling: false,
                    copy_in_air: copy_air,
                    has_task_jump: true,
                    has_task_climb: true,
                });

                match air_plan.action {
                    AirAction::TriggerJump { .. } => {
                        jump_triggers += 1;
                        assert_eq!(air_plan.jump_edge_status, Some(JumpEdgeStatus::Triggered));
                        jump_engaged_until_ms = target.timestamp_ms + 360.0;
                        walker.forget();
                    }
                    AirAction::Landed => {
                        landed = true;
                        walker.reset_handback();
                    }
                    AirAction::TriggerClimb { .. } => panic!("unexpected climb"),
                    AirAction::None | AirAction::TrackXyOnly | AirAction::FallbackXyz => {}
                }

                let walk_hold = if matches!(air_plan.action, AirAction::FallbackXyz) {
                    WalkHold::AirFallbackXyz
                } else if air_plan.active() {
                    WalkHold::AirXyOnly
                } else {
                    WalkHold::Normal
                };

                let decision = plan_copy_movement(
                    walk_hold,
                    &settings,
                    &LocoInput {
                        frame,
                        dt_s: DEFAULT_DT_S,
                        pos: target.pos,
                        vel: target.vel,
                        heading_deg: target.heading_deg,
                        remote_mbr: Some(0.0),
                        here,
                        here_heading_deg: 0.0, // 45 deg heading diff to stress standing turn escalation
                        snapped: target.snapped,
                        task_ended: false,
                        actual_speed_mps: Some(0.0),
                        actual_mbr: Some(0.0),
                    },
                    &mut walker,
                    &mut budget,
                    PedOrderTier::Friend,
                );

                if air.is_active() {
                    if let MovementDecision::Walk(plan) = decision
                        && (plan.go.is_some()
                            || plan.turn.is_some()
                            || plan.snap.is_some()
                            || plan.speed == Some(0.0))
                    {
                        retasked_mid_jump += 1;
                    }
                }

                prev_target = Some(target);
            }

            assert_eq!(
                jump_triggers, 1,
                "standing jump (inferred_only={inferred_only}) must fire TASK_JUMP exactly once"
            );
            assert_eq!(
                retasked_mid_jump, 0,
                "standing walker must never re-task copy during jump (inferred_only={inferred_only})"
            );
            assert!(
                landed,
                "standing jump (inferred_only={inferred_only}) must land cleanly"
            );
        }
    }

    #[test]
    fn looks_received_before_player_state_attaches_and_survives_model_swap() {
        use vicelink_game::ped::ModelPoll;
        use vicelink_mp_proto::{PedLooksItem, PedLooksState, ReliableEvent};

        world::clear();
        let mut module = PlayerSyncModule::new(None);
        module.on_session_start(&test_start_info(1));

        let looks_v1 = PedLooksState {
            version: 1,
            outfit_hash: 0x2F68_63DD,
            items: vec![
                PedLooksItem {
                    item_hash: 0x1111_AAAA,
                    var_hash: 0x44E2_1C90,
                    category_hash: 0xABCD_0001,
                },
                PedLooksItem {
                    item_hash: 0x2222_BBBB,
                    var_hash: 0x5555_0002,
                    category_hash: 0xABCD_0002,
                },
            ],
        };

        // Late-joiner ordering: PedLooks arrives BEFORE PlayerState for player 2.
        module.on_message(&InboundMsg::ReliableEvent(ReliableEvent {
            event_seq: 0,
            sender_id: 2,
            payload: EventPayload::PedLooks(looks_v1.clone()),
        }));
        assert_eq!(module.remote_looks(2), Some(&looks_v1));
        assert_eq!(module.remote_player_count(), 0);

        // First PlayerState creates RemotePlayer #2 and attaches the cached PedLooks.
        let model_a = 0x6b13_b6b4_3f95_9856u64;
        let model_b = 0xfbf1_dae4_1545_b75du64;
        let mut st = make_on_foot_state([10.0, 20.0, 5.0], [0.0; 3], 90.0);
        st.model_hash = model_a;
        module.on_message(&InboundMsg::PlayerState {
            seq: 1,
            timestamp_ms: 100,
            msg: PlayerStateMsg {
                player_id: 2,
                state: st,
            },
        });
        assert_eq!(module.remote_player_count(), 1);
        assert_eq!(module.remote_looks(2), Some(&looks_v1));

        // Drive RemotePlayer #2 through initial dress on copy A, then mid-session model change to model_b.
        let t0 = Instant::now();
        let remote = module.remotes.get_mut(&2).expect("remote #2");
        let copy_a = 0x4000_0010u64;
        let copy_b = 0x4000_0020u64;
        assert_eq!(remote.looks.desired_outfit_hash(), looks_v1.outfit_hash);
        assert!(matches!(
            remote.looks.poll_action(copy_a, false, t0),
            RemoteLooksAction::ApplyOutfit {
                version: 1,
                outfit_hash: 0x2F68_63DD,
                item_count: 2
            }
        ));
        remote.looks.on_outfit_applied(true, t0);

        // Model changes from model_a -> model_b: pre-streams, swaps, and re-applies looks v1 onto copy_b.
        assert_eq!(
            remote.model_swap.evaluate(model_a, model_b, None, t0),
            ModelSwapAction::NeedPoll(model_b)
        );
        assert_eq!(
            remote.model_swap.evaluate(
                model_a,
                model_b,
                Some(ModelPoll::Ready(99)),
                t0 + Duration::from_millis(100)
            ),
            ModelSwapAction::SwapNow {
                from_model: model_a,
                to_model: model_b
            }
        );
        remote.looks.on_copy_replaced();
        assert!(matches!(
            remote.looks.poll_action(copy_b, false, t0 + Duration::from_millis(100)),
            RemoteLooksAction::ApplyOutfit {
                version: 1,
                outfit_hash: 0x2F68_63DD,
                item_count: 2
            }
        ));
        world::clear();
    }

    #[test]
    fn e2e_late_joiner_receives_current_looks_and_live_updates_over_server() {
        use vicelink_mp_proto::{PedLooksItem, PedLooksState};

        world::clear();
        let port = alloc_e2e_port();
        let server = start_server(ServerConfig {
            name: "Looks E2E".into(),
            host_name: Some("Alice".into()),
            port,
            max_players: 8,
            ping_interval: Duration::from_millis(80),
            roster_interval: Duration::from_millis(120),
            ..ServerConfig::default()
        })
        .expect("start in-process mp-server");

        let addr = format!("127.0.0.1:{}", server.port());
        let cfg = NetConfig {
            ping_interval: Duration::from_millis(80),
            ..NetConfig::default()
        };
        let target = parse_join_target(&addr).expect("parse addr");

        // 1. Alice joins first and sends her PedLooks v1.
        let alice_net = NetClient::connect(target.clone(), "Alice".into(), cfg.clone(), None, None)
            .expect("alice connect");
        let mut alice_driver = SessionDriver::new(SyncRegistry::with_defaults(None), None);
        alice_driver.attach_direct(Arc::clone(alice_net.queues()), &addr, "Alice", true);

        let rvas = RvaTable::default();
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            let mut b = FrameBudget::start_frame();
            alice_driver.tick(None, 0, &rvas, &mut b, None, Instant::now());
            if alice_driver.session().is_connected() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(alice_driver.session().is_connected());
        let alice_id = alice_driver.session().local_player_id;

        let looks_v1 = PedLooksState {
            version: 1,
            outfit_hash: 0x2F68_63DD,
            items: vec![PedLooksItem {
                item_hash: 0xAA01_0001,
                var_hash: 0x44E2_1C90,
                category_hash: 0xBB01_0001,
            }],
        };
        let alice_out = alice_driver.outbound().unwrap().clone();
        assert!(alice_out.send_reliable_event(EventPayload::PedLooks(looks_v1.clone())));
        // Give mp-net + server a moment to receive and cache Alice's looks before Bob joins.
        for _ in 0..10 {
            let mut b = FrameBudget::start_frame();
            alice_driver.tick(None, 0, &rvas, &mut b, None, Instant::now());
            std::thread::sleep(Duration::from_millis(15));
        }

        // 2. Late joiner Bob connects and probes PlayerSyncModule::remote_looks(alice_id).
        struct LooksProbe {
            inner: PlayerSyncModule,
            target_id: u16,
            seen_looks: Arc<std::sync::Mutex<Option<PedLooksState>>>,
        }
        impl SyncModule for LooksProbe {
            fn name(&self) -> &'static str {
                self.inner.name()
            }
            fn on_session_start(&mut self, info: &SessionStartInfo) {
                self.inner.on_session_start(info);
            }
            fn on_session_end(&mut self, reason: &str) {
                self.inner.on_session_end(reason);
            }
            fn on_message(&mut self, msg: &InboundMsg) {
                self.inner.on_message(msg);
                *self.seen_looks.lock().unwrap() = self.inner.remote_looks(self.target_id).cloned();
            }
            fn on_roster_change(&mut self, change: &RosterChange, roster: &[RosterPlayer]) {
                self.inner.on_roster_change(change, roster);
            }
            fn on_tick(&mut self, ctx: &mut TickCtx<'_>) {
                self.inner.on_tick(ctx);
                *self.seen_looks.lock().unwrap() = self.inner.remote_looks(self.target_id).cloned();
            }
        }

        let bob_seen = Arc::new(std::sync::Mutex::new(None));
        let bob_net = NetClient::connect(target, "Bob".into(), cfg, None, None).expect("bob connect");
        let bob_reg = SyncRegistry::new(
            vec![Box::new(LooksProbe {
                inner: PlayerSyncModule::new(None),
                target_id: alice_id,
                seen_looks: Arc::clone(&bob_seen),
            })],
            None,
        );
        let mut bob_driver = SessionDriver::new(bob_reg, None);
        bob_driver.attach_direct(Arc::clone(bob_net.queues()), &addr, "Bob", false);

        let late_deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < late_deadline {
            let now = Instant::now();
            let mut b1 = FrameBudget::start_frame();
            alice_driver.tick(None, 0, &rvas, &mut b1, None, now);
            let mut b2 = FrameBudget::start_frame();
            bob_driver.tick(None, 0, &rvas, &mut b2, None, now);
            if bob_seen.lock().unwrap().as_ref() == Some(&looks_v1) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            bob_seen.lock().unwrap().clone(),
            Some(looks_v1),
            "late joiner Bob must receive Alice's cached v1 PedLooks"
        );

        // 3. Alice changes clothes to v2 -> Bob receives v2 live!
        let looks_v2 = PedLooksState {
            version: 2,
            outfit_hash: 0x9999_8888,
            items: vec![
                PedLooksItem {
                    item_hash: 0xCC01_0001,
                    var_hash: 0xDD01_0001,
                    category_hash: 0xEE01_0001,
                },
                PedLooksItem {
                    item_hash: 0xCC02_0002,
                    var_hash: 0,
                    category_hash: 0xEE02_0002,
                },
            ],
        };
        assert!(alice_out.send_reliable_event(EventPayload::PedLooks(looks_v2.clone())));
        let update_deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < update_deadline {
            let now = Instant::now();
            let mut b1 = FrameBudget::start_frame();
            alice_driver.tick(None, 0, &rvas, &mut b1, None, now);
            let mut b2 = FrameBudget::start_frame();
            bob_driver.tick(None, 0, &rvas, &mut b2, None, now);
            if bob_seen.lock().unwrap().as_ref() == Some(&looks_v2) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            bob_seen.lock().unwrap().clone(),
            Some(looks_v2),
            "Bob must receive Alice's live v2 looks update"
        );

        alice_driver.detach_direct("test end");
        bob_driver.detach_direct("test end");
        alice_net.leave();
        bob_net.leave();
        let _ = server.stop();
        world::clear();
    }

    #[test]
    fn friendly_rel_group_and_non_story_passenger_copy_seating() {
        // 1. Relationship group resolution prefers `rel_group_player` (same as Jason/Lucia),
        //    falling back to `rel_group_companion`, then verified `0x6F07_83F5`.
        let mut rvas = RvaTable::default();
        assert_eq!(resolve_friendly_rel_group(&rvas), DEFAULT_REL_GROUP_PLAYER);
        rvas.rel_group_companion = 0x880E_50D5;
        assert_eq!(resolve_friendly_rel_group(&rvas), 0x880E_50D5);
        rvas.rel_group_player = 0x6F07_83F5;
        assert_eq!(resolve_friendly_rel_group(&rvas), 0x6F07_83F5);

        // 2. Non-story-model remote passenger (model 0x95460bfdb3907738) in our own car
        //    resolves cleanly to our vehicle entity and seats into seat=1.
        let mut w = world::SyncWorld::default();
        w.local_vehicle = Some((0x20001, 0));
        w.local_vehicle_entity = 0x262D_6E140;
        assert_eq!(resolve_seat_vehicle(&w, 0x20001), Some(0x262D_6E140));

        let decision = decide_vehicle_seat(&SeatInput {
            remote_in_vehicle: true,
            vehicle_net_id: 0x20001,
            seat: 1,
            resolved_vehicle_entity: Some(0x262D_6E140),
            vehicle_is_live: true,
            currently_seated_veh: 0,
            currently_seated_net_id: None,
            currently_seated_seat: None,
            currently_hidden: false,
            local_occupies_same_seat: false,
            seat_retry_due: true,
            target_pos: [10.0, 20.0, 5.0],
            seated_vehicle_live: false,
            seat_lost_grace: false,
            seat_exit_grace: false,
        });
        assert_eq!(
            decision,
            SeatDecision::WarpIntoSeat {
                veh_entity: 0x262D_6E140,
                seat: 1,
                unhide_first: false,
            }
        );
    }

    #[test]
    fn player_sync_pose_rx_drives_mode_transitions_in_vehicle_and_stale_timeout() {
        use vicelink_mp_proto::{BoneRotation, RootPoseData, pose_flag};

        crate::config::set_live_pose_sync(true);
        let mut module = PlayerSyncModule::new(None);
        let info = test_start_info(1);
        module.on_session_start(&info);

        let rvas = RvaTable::default();
        let queues = Arc::new(NetQueues::new());
        let outbound = queues.outbound_sender();
        let session = SessionSnapshot {
            state: SessionState::Connected,
            local_player_id: 1,
            local_player_name: "Player1".into(),
            ..SessionSnapshot::default()
        };

        let make_pose = |pose_seq: u16, ts_ms: u32, seated: bool| PlayerPoseMsg {
            player_id: 2,
            pose_seq,
            sender_timestamp_ms: ts_ms,
            model_hash: 0x6b13_b6b4_3f95_9856,
            bone_set_id: 0x1234_5678,
            flags: pose_flag::KEYFRAME
                | if seated { pose_flag::SEATED } else { 0 },
            root: RootPoseData {
                pelvis_bind_z_mm: 950,
                pelvis_delta_m: [0.0, 0.0, 0.25],
                root_quat: [0.0, 0.0, 0.0, 1.0],
            },
            bones: vec![
                BoneRotation::new(0, [0.0, 0.0, 0.0, 1.0]),
                BoneRotation::new(1, [0.0, 0.0, 0.1, 0.9949874]),
            ],
            positions: Vec::new(),
            clothing_parts: Vec::new(),
        };

        let t0 = Instant::now();
        // 1. Pose arrives even BEFORE first PlayerState -> buffered and attached on state arrival.
        module.on_message(&InboundMsg::PlayerPose {
            seq: 1,
            timestamp_ms: 1000,
            msg: make_pose(1, 1000, false),
        });
        assert_eq!(module.diag().poses_in, 0, "buffered until PlayerState creates remote");

        let on_foot = make_on_foot_state([10.0, 20.0, 5.0], [1.5, 0.0, 0.0], 90.0);
        module.on_message(&InboundMsg::PlayerState {
            seq: 1,
            timestamp_ms: 1000,
            msg: PlayerStateMsg {
                player_id: 2,
                state: on_foot,
            },
        });
        assert_eq!(module.diag().poses_in, 1, "buffered pose flushed into PoseTrack");

        // Tick 1 (dt = 75 ms): transitions TaskOnly -> PoseDriven at ~0.5 blend weight.
        let mut budget = FrameBudget::start_frame();
        let mut ctx = TickCtx {
            game: None,
            title_base: 0,
            rvas: &rvas,
            budget: &mut budget,
            outbound: &outbound,
            session: &session,
            logger: None,
            now: t0 + Duration::from_millis(75),
            dt_secs: 0.075,
        };
        module.on_tick(&mut ctx);
        assert_eq!(module.remote_pose_mode(2), Some(PoseMode::PoseDriven));
        let w1 = module.remote_pose_blend_weight(2).unwrap();
        assert!((w1 - 0.5).abs() < 0.02, "expected ~0.5 ramp after 75 ms, got {w1}");
        assert!(!module.pose_engine_attached(), "headless tick must install zero hooks");

        // Tick 2 (+75 ms with fresh pose): reaches full 1.0 blend weight.
        module.on_message(&InboundMsg::PlayerPose {
            seq: 2,
            timestamp_ms: 1150,
            msg: make_pose(2, 1150, false),
        });
        let mut budget = FrameBudget::start_frame();
        let mut ctx = TickCtx {
            game: None,
            title_base: 0,
            rvas: &rvas,
            budget: &mut budget,
            outbound: &outbound,
            session: &session,
            logger: None,
            now: t0 + Duration::from_millis(150),
            dt_secs: 0.075,
        };
        module.on_tick(&mut ctx);
        assert_eq!(module.remote_pose_mode(2), Some(PoseMode::PoseDriven));
        assert!((module.remote_pose_blend_weight(2).unwrap() - 1.0).abs() < 1e-4);

        // 2. Entering a vehicle keeps the pose (0.21.0: written where the skeleton is built).
        let mut entering_veh = on_foot;
        entering_veh.state_id = PlayerDiscreteState::EnteringVehicle;
        module.on_message(&InboundMsg::PlayerState {
            seq: 2,
            timestamp_ms: 1200,
            msg: PlayerStateMsg {
                player_id: 2,
                state: entering_veh,
            },
        });
        let mut budget = FrameBudget::start_frame();
        let mut ctx = TickCtx {
            game: None,
            title_base: 0,
            rvas: &rvas,
            budget: &mut budget,
            outbound: &outbound,
            session: &session,
            logger: None,
            now: t0 + Duration::from_millis(200),
            dt_secs: 0.050,
        };
        module.on_tick(&mut ctx);
        assert_eq!(module.remote_pose_mode(2), Some(PoseMode::PoseDriven));

        // 3. Back on foot with fresh poses -> ramps back to PoseDriven, then > 250 ms silence
        //    transitions to BlendingOut and finishes back at TaskOnly.
        module.on_message(&InboundMsg::PlayerState {
            seq: 3,
            timestamp_ms: 1300,
            msg: PlayerStateMsg {
                player_id: 2,
                state: on_foot,
            },
        });
        module.on_message(&InboundMsg::PlayerPose {
            seq: 3,
            timestamp_ms: 1300,
            msg: make_pose(3, 1300, false),
        });
        let t_resume = module.last_tick_now.unwrap().max(Instant::now()) + Duration::from_millis(160);
        let mut budget = FrameBudget::start_frame();
        let mut ctx = TickCtx {
            game: None,
            title_base: 0,
            rvas: &rvas,
            budget: &mut budget,
            outbound: &outbound,
            session: &session,
            logger: None,
            now: t_resume,
            dt_secs: 0.160,
        };
        module.on_tick(&mut ctx);
        assert_eq!(module.remote_pose_mode(2), Some(PoseMode::PoseDriven));

        // Wait 550 ms (> 500 ms stale timeout) with no new pose -> BlendingOut.
        let t_stale = t_resume + Duration::from_millis(550);
        let mut budget = FrameBudget::start_frame();
        let mut ctx = TickCtx {
            game: None,
            title_base: 0,
            rvas: &rvas,
            budget: &mut budget,
            outbound: &outbound,
            session: &session,
            logger: None,
            now: t_stale,
            dt_secs: 0.075,
        };
        module.on_tick(&mut ctx);
        assert_eq!(module.remote_pose_mode(2), Some(PoseMode::BlendingOut));
        assert!(module.remote_pose_blend_weight(2).unwrap() < 0.6);

        // Another 100 ms -> fade finishes at TaskOnly.
        let mut budget = FrameBudget::start_frame();
        let mut ctx = TickCtx {
            game: None,
            title_base: 0,
            rvas: &rvas,
            budget: &mut budget,
            outbound: &outbound,
            session: &session,
            logger: None,
            now: t_stale + Duration::from_millis(100),
            dt_secs: 0.100,
        };
        module.on_tick(&mut ctx);
        assert_eq!(module.remote_pose_mode(2), Some(PoseMode::TaskOnly));
        assert_eq!(module.remote_pose_blend_weight(2), Some(0.0));

        module.on_session_end("test done");
        world::clear();
    }

    #[test]
    fn player_sync_pose_disabled_installs_zero_hooks_and_ignores_pose_packets() {
        use vicelink_mp_proto::{BoneRotation, RootPoseData, pose_flag};

        crate::config::set_live_pose_sync(false);
        let mut module = PlayerSyncModule::new(None);
        let mut info = test_start_info(1);
        info.negotiated_caps &= !caps::PED_POSE;
        module.on_session_start(&info);

        module.on_message(&InboundMsg::PlayerState {
            seq: 1,
            timestamp_ms: 1000,
            msg: PlayerStateMsg {
                player_id: 2,
                state: make_on_foot_state([10.0, 20.0, 5.0], [0.0; 3], 0.0),
            },
        });
        module.on_message(&InboundMsg::PlayerPose {
            seq: 1,
            timestamp_ms: 1000,
            msg: PlayerPoseMsg {
                player_id: 2,
                pose_seq: 1,
                sender_timestamp_ms: 1000,
                model_hash: 0x6b13_b6b4_3f95_9856,
                bone_set_id: 7,
                flags: pose_flag::KEYFRAME,
                root: RootPoseData::default(),
                bones: vec![BoneRotation::new(0, [0.0, 0.0, 0.0, 1.0])],
                positions: Vec::new(),
                clothing_parts: Vec::new(),
            },
        });

        assert_eq!(module.diag().poses_in, 0);
        assert_eq!(module.remote_pose_mode(2), Some(PoseMode::TaskOnly));
        assert!(!module.pose_engine_attached());
        assert!(!crate::pose::has_installed_pose_hooks());

        crate::config::set_live_pose_sync(true);
        module.on_session_end("test done");
        world::clear();
    }
}

#[cfg(test)]
mod low_health_tests {
    use super::*;

    #[test]
    fn stuck_low_health_is_logged_once_and_its_end_too() {
        let t = Instant::now();
        let s = |ms: u64| t + Duration::from_millis(ms);
        assert_eq!(low_health_watch(5.0, 200.0, false, true, s(0)), None);
        assert_eq!(low_health_watch(5.0, 200.0, false, true, s(4_000)), None);
        let line = low_health_watch(4.0, 200.0, false, true, s(5_100)).expect("logged at 5 s");
        assert!(line.starts_with("[health] stuck low: 4.0 of 200") && line.contains("in a car"), "{line}");
        assert_eq!(low_health_watch(4.0, 200.0, false, true, s(9_000)), None, "once");
        let end = low_health_watch(0.0, 200.0, true, true, s(12_000)).expect("end logged");
        assert!(end.contains("died"), "{end}");
        // A short dip is never logged.
        assert_eq!(low_health_watch(8.0, 200.0, false, false, s(20_000)), None);
        assert_eq!(low_health_watch(150.0, 200.0, false, false, s(21_000)), None);
    }
}
