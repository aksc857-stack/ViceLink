// SPDX-License-Identifier: GPL-3.0-or-later
//! The player's MP character (`sync_character`, 0.5.0).
//!
//! The game can't change the player's model in place (`SET_PLAYER_MODEL` only queues into a ring
//! nothing in free roam reads; checked in the exe, and Kerosene/sixm say the same). So, as those
//! mods do (studied: Kerosene `src/game.cpp`, MIT; sixm `mods/sixm/src/skin.rs`, GPL-3.0):
//!
//! 1. A ped of the profile's model is made where the player stands (our own direct create, the
//!    one copies use), in the chosen look, and shown.
//! 2. Control moves into it with `_CHANGE_PLAYER_TO_PED(player, ped, fresh=1, 0, 0)`.
//! 3. The story character (Jason/Lucia) is never deleted: it is kept invisible, without collision,
//!    frozen and invincible, 25 m under the body, so the story system never parks it away.
//! 4. What makes the player a fighter goes with control: side (relationship groups), brawling
//!    style, the player health config, health, weapons; four blocking ped flags are cleared.
//! 5. When the body dies, control goes back to the hidden story ped after [`DEATH_RETURN`] (the
//!    story's death flow expects a story ped: Kerosene does the same), the dead body is deleted,
//!    and a fresh body is made at once: an in-place respawn with no hospital. A spawn point, when
//!    one is set, is where the story ped is put first.
//! 6. When the session ends, the story character comes back where the body stands.
//!
//! Nothing here touches a body it didn't make: if another mod moves control elsewhere, this
//! module logs it and waits. Every step is logged (`[character]`) before it is taken.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use vicelink_game::entity::{GameThread, ScriptHandle, get_script_handle};
use vicelink_game::mem::{USER_MIN_ADDR, veh_read};
use vicelink_game::natives::{self, Arg, rva};
use vicelink_game::ped::{
    AiLockOptions, CopyHandle, CopySpawnOptions, InvincibilityMode, ModelRequestBook, PedContext, PedOrderTier,
    SpawnError, arm_ped_with_weapon, despawn_player_copy, read_ped_model_hash64, reap_model_requests, spawn_player_copy,
};
use vicelink_game::pools::WorldPools;

use crate::logger::LogHandle;
use crate::profile;
use crate::sync::{SessionStartInfo, SyncModule, TickCtx};

/// Body dead this long before control goes back to the story ped (Kerosene: 2.5 s).
pub const DEATH_RETURN: Duration = Duration::from_millis(2500);

/// How long a death waits before the respawn: the match's wait in a Team Deathmatch (0.25.0).
pub fn death_return() -> Duration {
    crate::tdm::respawn_wait().unwrap_or(DEATH_RETURN)
}
/// True while the player's character is wanted but not on yet: the sky camera waits at the top
/// for it (0.14.0).
pub static CHARACTER_PENDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The game must be settled (no fade, no switch, alive, on foot) this long before a change.
const SETTLE: Duration = Duration::from_millis(1200);
/// Control must reach the new body within this.
const SWITCH_TIMEOUT: Duration = Duration::from_millis(1500);
/// A model that won't stream in this long is given up on (then retried after [`BACKOFF`]).
const LOAD_TIMEOUT: Duration = Duration::from_secs(12);
const BACKOFF: Duration = Duration::from_secs(20);
/// 0.20.0: after this many failed rounds in a row (each followed by [`BACKOFF`]) the wish is
/// given up with its reason; picking a character again (a new wish) tries once more.
const MAX_FAILED_ROUNDS: u32 = 3;
/// 0.20.0: a body control just left is hidden and frozen, and deleted only this much later:
/// game scripts may still hold its handle in the tick control moves (a host crash was a script
/// reading a ped in teardown).
const BODY_DELETE_DELAY: Duration = Duration::from_secs(3);
/// 0.20.0: a respawn whose way back to the story ped fails is tried this often, at most
/// [`RESPAWN_MAX_TRIES`] times, then given up with the reason (before: every frame, forever).
const RESPAWN_RETRY: Duration = Duration::from_millis(500);
const RESPAWN_MAX_TRIES: u32 = 6;
const MODEL_CHECKS_PER_TICK: usize = 12;
const FOLLOW_EVERY: Duration = Duration::from_secs(1);
/// The hidden story ped stays this far under the body.
const HIDE_DEPTH_M: f32 = 25.0;
/// `joaat("health_sp_player")`, the protagonists' health config (Kerosene asplayer.cpp).
const PLAYER_HEALTH_CONFIG: u32 = 0xBACA_8EF9;
/// ePedScriptConfigFlags that stop a player fighting (1.0.2.1): DisableMelee,
/// DisableGrappleByPlayer, BlockWeaponSwitching, DisablePlayerLockon.
const BLOCKING_FLAGS: [i32; 4] = [25, 131, 197, 724];

// ---- shared state for the menu --------------------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CharacterStatus {
    /// Model of the body the player is in now (0: the story character).
    pub body_model: u64,
    /// Outfit the body was made in.
    pub body_outfit: u32,
    /// Looks the current body's model has (picker "next/previous look").
    pub looks: Vec<u32>,
    /// Short state for the menu ("Ready", "Loading model...", "Waiting: in a vehicle"...).
    pub state: String,
    /// The story character (Jason/Lucia model) last seen under the player (0: not seen yet);
    /// kept while a body is worn (co-op story picks).
    pub story_model: u64,
}

static STATUS: Mutex<Option<CharacterStatus>> = Mutex::new(None);
static SPAWN_POINTS: Mutex<Vec<([f32; 3], f32)>> = Mutex::new(Vec::new());

pub fn status() -> CharacterStatus {
    STATUS.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_default()
}

/// Set while the player is back on the story ped only to step into a new body (respawn or
/// character change). 0.8.0 logs: those 90-180 ms sent the story model, weapon 0 and health 0/0,
/// so every copy swapped model twice and lost its looks and weapon each time.
static BETWEEN_BODIES: Mutex<Option<std::time::Instant>> = Mutex::new(None);
/// When the respawn put us back on the story ped. The game's own death restart moves the clock
/// (+2 / +4 h) and changes the weather right after that switch (0.9.0 logs, both players);
/// `world_env` puts them back.
static RESPAWN_SWITCH_AT: Mutex<Option<std::time::Instant>> = Mutex::new(None);
/// How long after the switch the death restart's clock / weather change is undone.
pub const RESPAWN_RESTORE_WINDOW: std::time::Duration = std::time::Duration::from_millis(1500);

/// Records the respawn switch to the story ped.
pub fn mark_respawn_switch(now: std::time::Instant) {
    *RESPAWN_SWITCH_AT.lock().unwrap_or_else(|e| e.into_inner()) = Some(now);
}

/// Whether a respawn switch happened within [`RESPAWN_RESTORE_WINDOW`].
pub fn respawn_switch_recent(now: std::time::Instant) -> bool {
    RESPAWN_SWITCH_AT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .is_some_and(|t| now.saturating_duration_since(t) < RESPAWN_RESTORE_WINDOW)
}

/// Never hold our state longer than this (a body that fails to load must not freeze us).
pub const BETWEEN_BODIES_MAX: std::time::Duration = std::time::Duration::from_secs(2);

fn set_between_bodies(v: Option<std::time::Instant>) {
    *BETWEEN_BODIES.lock().unwrap_or_else(|e| e.into_inner()) = v;
}

/// Whether our player state should not be sent now (stepping between two bodies).
pub fn between_bodies(now: std::time::Instant) -> bool {
    BETWEEN_BODIES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .is_some_and(|t| now.saturating_duration_since(t) < BETWEEN_BODIES_MAX)
}

fn set_status(f: impl FnOnce(&mut CharacterStatus)) {
    let mut g = STATUS.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(CharacterStatus::default));
}

/// The server's spawn points (`spawn_points` in server.ini); empty = respawn where you died.
/// How long we stay frozen at a teleport target while the area streams in.
pub const TELEPORT_HOLD: Duration = Duration::from_secs(2);

enum Teleport {
    Wanted { pos: [f32; 3], to: String },
    /// `frozen`: what we hold still (our ped, or the vehicle we drive).
    Holding { until: Instant, frozen: ScriptHandle },
}

static TELEPORT: Mutex<Option<Teleport>> = Mutex::new(None);

/// Server granted a teleport next to `to`, last seen at `pos` (0.5.0).
pub fn request_teleport(pos: [f32; 3], to: String) {
    *TELEPORT.lock().unwrap_or_else(|e| e.into_inner()) = Some(Teleport::Wanted { pos, to });
}

/// A teleport is waiting or holding us still (the sky stays up meanwhile, 0.19.0).
pub fn teleport_busy() -> bool {
    TELEPORT.lock().unwrap_or_else(|e| e.into_inner()).is_some()
}

/// Where we land: beside them, a little above so we never start inside the ground.
pub fn teleport_landing(pos: [f32; 3]) -> [f32; 3] {
    [pos[0] + 1.2, pos[1] + 0.8, pos[2] + 0.4]
}

/// Same for a vehicle we drive: far enough that the car never lands on them.
pub fn teleport_landing_vehicle(pos: [f32; 3]) -> [f32; 3] {
    [pos[0] + 4.0, pos[1] + 3.0, pos[2] + 0.8]
}

/// What a teleport moves, from `world.local_vehicle` (seat 0 = driver) and the vehicle pointer.
#[derive(Debug, PartialEq, Eq)]
enum TeleportMover {
    OnFoot,
    Vehicle(u64),
    Passenger,
}

fn teleport_mover(in_vehicle: bool, seat: Option<u8>, vehicle: u64) -> TeleportMover {
    match (in_vehicle, seat) {
        (false, _) => TeleportMover::OnFoot,
        (true, Some(0)) if vehicle != 0 => TeleportMover::Vehicle(vehicle),
        _ => TeleportMover::Passenger,
    }
}

pub fn set_spawn_points(points: Vec<([f32; 3], f32)>) {
    *SPAWN_POINTS.lock().unwrap_or_else(|e| e.into_inner()) = points;
}

/// The spawn point nearest to `died_at` (position, heading in degrees).
fn spawn_point_near(died_at: [f32; 3]) -> Option<([f32; 3], f32)> {
    nearest_point(&SPAWN_POINTS.lock().unwrap_or_else(|e| e.into_inner()), died_at)
}

fn nearest_point(points: &[([f32; 3], f32)], at: [f32; 3]) -> Option<([f32; 3], f32)> {
    let d2 = |p: [f32; 3]| (p[0] - at[0]).powi(2) + (p[1] - at[1]).powi(2) + (p[2] - at[2]).powi(2);
    points.iter().copied().min_by(|a, b| d2(a.0).total_cmp(&d2(b.0)))
}

// ---- what goes with control -----------------------------------------------------------------

#[derive(Clone, Debug, Default)]
struct Carry {
    group: u32,
    home: u32,
    brawl: u32,
    max_health: i32,
    health: i32,
    weapons: Vec<u32>,
}

enum Phase {
    /// Nothing worn (the player is the story character, or no character is wanted).
    Idle,
    /// Streaming the model in.
    Loading { model: u64, outfit: u32, wish: u32, since: Instant },
    /// Control was asked to move into `body`.
    Switching { body: Box<CopyHandle>, handle: ScriptHandle, outfit: u32, wish: u32, since: Instant, carry: Carry, from: u64 },
    /// The player is in `body`.
    Active { body: Box<CopyHandle>, handle: ScriptHandle, outfit: u32, wish: u32, dead_since: Option<Instant> },
}

/// Co-op: how a story companion that another player plays is shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CoopShow {
    /// Free roam: hidden, frozen, no collision.
    Hidden,
    /// On a story mission: invisible only.
    Invisible,
    /// In a story cutscene: shown (the players' copies are hidden instead).
    Shown,
}

pub struct CharacterModule {
    logger: Option<LogHandle>,
    in_session: bool,
    phase: Phase,
    /// The story ped (CPed*, handle) kept hidden while a body is worn.
    story: Option<(u64, ScriptHandle)>,
    models: ModelRequestBook,
    pools: WorldPools,
    settled_since: Option<Instant>,
    backoff_until: Option<Instant>,
    /// Failed rounds in a row for the current wish (0.20.0).
    failed_rounds: u32,
    /// The wish (`profile::desired` generation) given up on: not tried again.
    failed_wish: Option<u32>,
    /// Bodies control left, hidden and frozen until their delete time ([`BODY_DELETE_DELAY`]).
    retired: Vec<(CopyHandle, Instant)>,
    /// Retired bodies the game showed again (logged once each, 0.22.0).
    reshown: Vec<u64>,
    /// `(model, look)` the last body wore, for a new body when no look was chosen (0.22.0).
    kept_look: Option<(u64, u32)>,
    /// The weapons of the body we just left (a look change or a respawn), for the next body.
    /// The story ped keeps the set it had when the first body was made: 0.20.0 logs, the next
    /// body got its old Girardi ES9 and Baton (or a second Claw Hammer) instead of what we carried.
    left_weapons: Option<Vec<u32>>,
    /// Failed tries to return to the story ped for a respawn, and when the next may run.
    respawn_tries: vicelink_game::attempts::Attempts,
    respawn_next: Option<Instant>,
    respawn_gave_up: bool,
    last_follow: Option<Instant>,
    last_wait_note: String,
    /// A foreign body (another mod's) was noticed; logged once.
    foreign_noted: u64,
    models_calibrated: bool,
    /// 1v1 (0.7.0): the body the duel weapons went to, whether we hold it still for the
    /// countdown, endless ammo on, and when the weapon in hand was last checked.
    duel: DuelBody,
    /// Story companions (the other protagonist following us) hidden for the session: never
    /// deleted, shown again once the session ends.
    companions: Vec<(u64, ScriptHandle)>,
    last_companion_scan: Option<Instant>,
    /// Co-op: how the played companions are shown now (see [`CoopShow`]).
    coop_show: CoopShow,
    /// Co-op: companions shown because they stand in for a player (a mission seated them).
    stand_in_shown: Vec<u64>,
}

#[derive(Default)]
struct DuelBody {
    armed_body: u64,
    frozen: bool,
    infinite: bool,
    last_check: Option<Instant>,
    /// Weapons the body carried before the duel set was given (taken back after a set duel).
    carried_before: Vec<u32>,
    /// The duel gave a weapon set (0.19.0: it is taken back at the end).
    set_given: bool,
    /// Team Deathmatch spawn protection (0.25.0): no damage until then or our first shot.
    shield_until: Option<Instant>,
}

/// How long a Team Deathmatch respawn is safe from damage (ends at our first shot).
const SPAWN_SHIELD: Duration = Duration::from_secs(3);

impl CharacterModule {
    pub fn new(logger: Option<LogHandle>) -> Self {
        Self {
            logger,
            in_session: false,
            phase: Phase::Idle,
            story: None,
            models: ModelRequestBook::default(),
            pools: WorldPools::new(),
            settled_since: None,
            backoff_until: None,
            failed_rounds: 0,
            failed_wish: None,
            retired: Vec::new(),
            reshown: Vec::new(),
            kept_look: None,
            left_weapons: None,
            respawn_tries: vicelink_game::attempts::Attempts::new(),
            respawn_next: None,
            respawn_gave_up: false,
            last_follow: None,
            last_wait_note: String::new(),
            foreign_noted: 0,
            models_calibrated: false,
            duel: DuelBody::default(),
            companions: Vec::new(),
            last_companion_scan: None,
            coop_show: CoopShow::Hidden,
            stand_in_shown: Vec::new(),
        }
    }

    fn log(&self, ctx: &TickCtx<'_>, msg: String) {
        if let Some(l) = ctx.logger.or(self.logger.as_ref()) {
            l.info(msg);
        }
    }

    /// One failed round for `wish`: back off, or give the wish up after [`MAX_FAILED_ROUNDS`].
    fn round_failed(&mut self, ctx: &TickCtx<'_>, wish: u32, why: &str) {
        if !count_failed_round(&mut self.failed_rounds) {
            self.log(ctx, format!("[character] {why}; trying again in {BACKOFF:?}"));
            self.backoff_until = Some(ctx.now + BACKOFF);
            return;
        }
        self.failed_wish = Some(wish);
        set_between_bodies(None);
        self.log(ctx, format!("[character] gave up on this character after {MAX_FAILED_ROUNDS} tries: {why}; pick it again to retry"));
        set_status(|s| s.state = "Could not be made: pick it again to retry".into());
        crate::toasts::push(crate::toasts::ToastKind::Warn, "Your character could not be made; pick it again to retry", ctx.now);
    }

    fn wait_note(&mut self, ctx: &TickCtx<'_>, note: &str) {
        if self.last_wait_note != note {
            self.last_wait_note = note.to_string();
            self.log(ctx, format!("[character] waiting: {note}"));
            set_status(|s| s.state = format!("Waiting: {note}"));
        }
    }

    fn local_ptr(ctx: &TickCtx<'_>) -> Option<u64> {
        if ctx.rvas.local_player_ped == 0 {
            return None;
        }
        let p = veh_read::<u64>((ctx.title_base + ctx.rvas.local_player_ped) as usize)?;
        ((p as usize) >= USER_MIN_ADDR).then_some(p)
    }

    fn n(ctx: &TickCtx<'_>, gt: &GameThread, key: &str, fallback: u64, args: &[Arg]) -> Option<[u64; 2]> {
        let r = ctx.rvas.get(key).unwrap_or(fallback);
        natives::call(gt, ctx.title_base, r, args)
    }

    fn flag(ctx: &TickCtx<'_>, gt: &GameThread, key: &str, fallback: u64, args: &[Arg]) -> bool {
        Self::n(ctx, gt, key, fallback, args).is_some_and(natives::ret_bool)
    }

    fn coords(ctx: &TickCtx<'_>, gt: &GameThread, h: ScriptHandle) -> Option<([f32; 3], f32)> {
        let p = natives::ret_vec3(Self::n(ctx, gt, "native.get_entity_coords", rva::GET_ENTITY_COORDS, &[Arg::Handle(h), Arg::Bool(false)])?);
        let r = Self::n(ctx, gt, "native.get_entity_heading", rva::GET_ENTITY_HEADING, &[Arg::Handle(h)])?;
        let heading = f32::from_bits(r[0] as u32);
        (p.iter().all(|v| v.is_finite()) && heading.is_finite()).then_some((p, heading))
    }

    fn exists(ctx: &TickCtx<'_>, gt: &GameThread, h: ScriptHandle) -> bool {
        Self::flag(ctx, gt, "native.does_entity_exist", rva::DOES_ENTITY_EXIST, &[Arg::Handle(h)])
    }

    fn is_dead(ctx: &TickCtx<'_>, gt: &GameThread, h: ScriptHandle) -> bool {
        Self::flag(ctx, gt, "native.is_entity_dead", rva::IS_ENTITY_DEAD, &[Arg::Handle(h), Arg::Bool(false)])
    }

    /// Kerosene's `hide(p, h)`: invisible, no collision, frozen, invincible (and the reverse).
    fn hide(ctx: &TickCtx<'_>, gt: &GameThread, h: ScriptHandle, hidden: bool) {
        let _ = Self::n(ctx, gt, "native.set_entity_visible", rva::SET_ENTITY_VISIBLE, &[Arg::Handle(h), Arg::Bool(!hidden), Arg::Bool(false)]);
        let _ = Self::n(ctx, gt, "native.set_entity_collision", rva::SET_ENTITY_COLLISION, &[Arg::Handle(h), Arg::Bool(!hidden), Arg::Bool(!hidden), Arg::Bool(false)]);
        let _ = Self::n(ctx, gt, "native.freeze_entity_position", rva::FREEZE_ENTITY_POSITION, &[Arg::Handle(h), Arg::Bool(hidden)]);
        let _ = Self::n(ctx, gt, "native.set_entity_invincible", rva::SET_ENTITY_INVINCIBLE, &[Arg::Handle(h), Arg::Bool(hidden)]);
    }

    /// Co-op: a story companion another player plays, per [`CoopShow`].
    fn coop_apply(ctx: &TickCtx<'_>, gt: &GameThread, h: ScriptHandle, show: CoopShow) {
        Self::hide(ctx, gt, h, show == CoopShow::Hidden);
        if show == CoopShow::Invisible {
            // Not frozen and with collision (the mission walks or drives it); kept alive.
            let _ = Self::n(ctx, gt, "native.set_entity_visible", rva::SET_ENTITY_VISIBLE, &[Arg::Handle(h), Arg::Bool(false), Arg::Bool(false)]);
            let _ = Self::n(ctx, gt, "native.set_entity_invincible", rva::SET_ENTITY_INVINCIBLE, &[Arg::Handle(h), Arg::Bool(true)]);
        }
    }

    fn place(ctx: &TickCtx<'_>, gt: &GameThread, h: ScriptHandle, pos: [f32; 3], heading: f32) {
        let _ = Self::n(
            ctx,
            gt,
            "native.set_entity_coords_no_offset",
            rva::SET_ENTITY_COORDS_NO_OFFSET,
            &[Arg::Handle(h), Arg::Vec3(pos), Arg::Bool(true), Arg::Bool(true), Arg::Bool(false), Arg::F32(-1.0)],
        );
        let _ = Self::n(ctx, gt, "native.set_entity_heading", rva::SET_ENTITY_HEADING, &[Arg::Handle(h), Arg::F32(heading)]);
    }

    fn take_control(ctx: &TickCtx<'_>, gt: &GameThread, h: ScriptHandle) -> bool {
        let _s = crate::diag::step_n("character.change_player_to_ped", h.0[0]);
        // Never PLAYER_ID here: it allocates from the script thread's pool ([TLS+0x1470]), which is null on
        // our main-tick call, and the game crashed (read 0xC8) on every switch. The local player is index 0
        // in free roam, as IS_PLAYER_FREE_AIMING(0) already uses in game.
        let player = LOCAL_PLAYER_INDEX;
        Self::flag(
            ctx,
            gt,
            "native.change_player_to_ped",
            rva::CHANGE_PLAYER_TO_PED,
            &[Arg::U32(player), Arg::Handle(h), Arg::Bool(true), Arg::Bool(false), Arg::Bool(false)],
        )
    }

    fn i32_of(ctx: &TickCtx<'_>, gt: &GameThread, key: &str, fallback: u64, h: ScriptHandle) -> i32 {
        Self::n(ctx, gt, key, fallback, &[Arg::Handle(h), Arg::Bool(false)]).map_or(0, natives::ret_i32)
    }

    fn u32_of(ctx: &TickCtx<'_>, gt: &GameThread, key: &str, fallback: u64, h: ScriptHandle) -> u32 {
        Self::n(ctx, gt, key, fallback, &[Arg::Handle(h)]).map_or(0, natives::ret_u32)
    }

    /// Every carriable weapon the ped has.
    fn carried(ctx: &TickCtx<'_>, gt: &GameThread, h: ScriptHandle) -> Vec<u32> {
        crate::weapons::carriable_hashes()
            .filter(|&w| Self::flag(ctx, gt, "native.has_ped_got_weapon", rva::HAS_PED_GOT_WEAPON, &[Arg::Handle(h), Arg::U32(w), Arg::I32(0), Arg::Bool(false)]))
            .collect()
    }

    fn capture(ctx: &TickCtx<'_>, gt: &GameThread, h: ScriptHandle) -> Carry {
        let mut c = Carry {
            group: Self::u32_of(ctx, gt, "native.get_ped_relationship_group_hash", rva::GET_PED_RELATIONSHIP_GROUP_HASH, h),
            home: Self::u32_of(ctx, gt, "native.get_ped_relationship_group_default_hash", rva::GET_PED_RELATIONSHIP_GROUP_DEFAULT_HASH, h),
            brawl: Self::u32_of(ctx, gt, "native.get_ped_brawling_style", rva::GET_PED_BRAWLING_STYLE, h),
            max_health: Self::i32_of(ctx, gt, "native.get_entity_max_health", rva::GET_ENTITY_MAX_HEALTH, h),
            health: Self::i32_of(ctx, gt, "native.get_entity_health", rva::GET_ENTITY_HEALTH, h),
            weapons: Vec::new(),
        };
        c.weapons = Self::carried(ctx, gt, h);
        c
    }

    fn apply_carry(&self, ctx: &TickCtx<'_>, gt: &GameThread, ped_ctx: &PedContext<'_>, body: &CopyHandle, h: ScriptHandle, c: &Carry) {
        if c.group != 0 {
            let _ = Self::n(ctx, gt, "native.set_ped_relationship_group_hash", rva::SET_PED_RELATIONSHIP_GROUP_HASH, &[Arg::Handle(h), Arg::U32(c.group)]);
        }
        if c.home != 0 {
            let _ = Self::n(ctx, gt, "native.set_ped_relationship_group_default_hash", rva::SET_PED_RELATIONSHIP_GROUP_DEFAULT_HASH, &[Arg::Handle(h), Arg::U32(c.home)]);
        }
        if c.brawl != 0 {
            let _ = Self::n(ctx, gt, "native.set_ped_brawling_style", rva::SET_PED_BRAWLING_STYLE, &[Arg::Handle(h), Arg::U32(c.brawl)]);
        }
        let _ = Self::n(ctx, gt, "native.set_ped_health_config", rva::SET_PED_HEALTH_CONFIG, &[Arg::Handle(h), Arg::U32(PLAYER_HEALTH_CONFIG)]);
        let mut cleared = Vec::new();
        for f in BLOCKING_FLAGS {
            if Self::flag(ctx, gt, "native.get_ped_config_flag", rva::GET_PED_CONFIG_FLAG, &[Arg::Handle(h), Arg::I32(f), Arg::Bool(false)]) {
                let _ = Self::n(ctx, gt, "native.set_ped_config_flag", rva::SET_PED_CONFIG_FLAG, &[Arg::Handle(h), Arg::I32(f), Arg::Bool(false)]);
                cleared.push(f);
            }
        }
        let body_max = Self::i32_of(ctx, gt, "native.get_entity_max_health", rva::GET_ENTITY_MAX_HEALTH, h);
        let max = c.max_health.max(body_max);
        if c.max_health > body_max {
            let _ = Self::n(ctx, gt, "native.set_entity_max_health", rva::SET_ENTITY_MAX_HEALTH, &[Arg::Handle(h), Arg::I32(c.max_health)]);
        }
        // A fresh body is a fresh life: full health (a respawn), never less than the story ped had.
        let hp = max.max(c.health);
        if hp > 0 {
            let _ = Self::n(
                ctx,
                gt,
                "native.set_entity_health",
                rva::SET_ENTITY_HEALTH,
                &[Arg::Handle(h), Arg::I32(hp), Arg::NoEntity, Arg::Bool(false), Arg::Bool(false)],
            );
        }
        let mut given = 0;
        for &w in &c.weapons {
            if !matches!(arm_ped_with_weapon(gt, ped_ctx, body.entity, body.entity_id, w), vicelink_game::ped::ArmResult::Failed) {
                given += 1;
            }
        }
        let fists = Self::u32_of(ctx, gt, "native.get_default_unarmed_weapon_hash", rva::GET_DEFAULT_UNARMED_WEAPON_HASH, h);
        if fists != 0 {
            let _ = Self::n(
                ctx,
                gt,
                "native.set_current_ped_weapon",
                rva::SET_CURRENT_PED_WEAPON,
                &[Arg::Handle(h), Arg::U32(fists), Arg::Bool(true), Arg::I32(0), Arg::Bool(false), Arg::Bool(false), Arg::I32(0)],
            );
        }
        self.log(
            ctx,
            format!(
                "[character] carried over: side {:#010x}/{:#010x}, brawling {:#010x}, health {hp}/{max} (body max was {body_max}), blocking flags cleared {cleared:?}, {given}/{} weapons",
                c.group,
                c.home,
                c.brawl,
                c.weapons.len()
            ),
        );
    }

    /// Teleport: jump, stay frozen behind the loading card for [`TELEPORT_HOLD`], let go.
    fn teleport_step(&self, ctx: &TickCtx<'_>, gt: &GameThread, local: ScriptHandle) {
        let mut slot = TELEPORT.lock().unwrap_or_else(|e| e.into_inner());
        match slot.take() {
            None => {}
            Some(Teleport::Wanted { pos, to }) => {
                let in_vehicle = Self::flag(ctx, gt, "native.is_ped_in_any_vehicle", rva::IS_PED_IN_ANY_VEHICLE, &[Arg::Handle(local), Arg::Bool(false)]);
                let (seat, vehicle) = crate::sync::world::with_world(|w| (w.local_vehicle.map(|(_, s)| s), w.local_vehicle_entity));
                let mover = teleport_mover(in_vehicle, seat, vehicle);
                // The vehicle module reports seat and pointer; without a script handle we can't move it.
                let vehicle_h = match mover {
                    TeleportMover::Vehicle(v) => get_script_handle(gt, ctx.title_base, ctx.rvas, v),
                    _ => None,
                };
                let refuse = if Self::is_dead(ctx, gt, local) {
                    Some("You can't teleport while down")
                } else if mover == TeleportMover::Passenger {
                    Some("You're a passenger: the driver can teleport the vehicle")
                } else if matches!(mover, TeleportMover::Vehicle(_)) && vehicle_h.is_none() {
                    Some("This vehicle can't be moved right now")
                } else {
                    None
                };
                if let Some(why) = refuse {
                    self.log(ctx, format!("[teleport] to {to} not done: {why} (seat {seat:?})"));
                    crate::toasts::push(crate::toasts::ToastKind::Warn, why, ctx.now);
                    return;
                }
                let (target, at) = match vehicle_h {
                    Some(vh) => (vh, teleport_landing_vehicle(pos)),
                    None => (local, teleport_landing(pos)),
                };
                let heading = Self::coords(ctx, gt, target).map_or(0.0, |(_, h)| h);
                let _ = Self::n(ctx, gt, "native.freeze_entity_position", rva::FREEZE_ENTITY_POSITION, &[Arg::Handle(target), Arg::Bool(true)]);
                Self::place(ctx, gt, target, at, heading);
                let what = if vehicle_h.is_some() { "with the vehicle" } else { "on foot" };
                self.log(ctx, format!("[teleport] to {to} {what} at ({:.1}, {:.1}, {:.1}); holding {TELEPORT_HOLD:?}", at[0], at[1], at[2]));
                crate::toasts::on_teleport(&to, TELEPORT_HOLD, ctx.now);
                *slot = Some(Teleport::Holding { until: ctx.now + TELEPORT_HOLD, frozen: target });
            }
            Some(Teleport::Holding { until, frozen }) if ctx.now < until => *slot = Some(Teleport::Holding { until, frozen }),
            Some(Teleport::Holding { frozen, .. }) => {
                let _ = Self::n(ctx, gt, "native.freeze_entity_position", rva::FREEZE_ENTITY_POSITION, &[Arg::Handle(frozen), Arg::Bool(false)]);
                self.log(ctx, "[teleport] released".into());
            }
        }
    }

    fn settled(&mut self, ctx: &TickCtx<'_>, gt: &GameThread, local: ScriptHandle) -> bool {
        let note = if Self::flag(ctx, gt, "native.is_screen_faded_out", rva::IS_SCREEN_FADED_OUT, &[]) {
            Some("screen faded out")
        } else if !crate::sync::sky_camera::SKY_AT_TOP.load(std::sync::atomic::Ordering::Acquire)
            && Self::flag(ctx, gt, "native.is_player_switch_in_progress", rva::IS_PLAYER_SWITCH_IN_PROGRESS, &[])
        {
            // Our own sky camera waiting at the top is the time to change: it waits for us.
            Some("player switch in progress")
        } else if Self::is_dead(ctx, gt, local) {
            Some("the player is down")
        } else if Self::flag(ctx, gt, "native.is_ped_in_any_vehicle", rva::IS_PED_IN_ANY_VEHICLE, &[Arg::Handle(local), Arg::Bool(false)]) {
            Some("in a vehicle (get out to change character)")
        } else {
            None
        };
        if let Some(n) = note {
            self.settled_since = None;
            self.wait_note(ctx, n);
            return false;
        }
        let since = *self.settled_since.get_or_insert(ctx.now);
        ctx.now.saturating_duration_since(since) >= SETTLE
    }

    fn delete_body(&self, ctx: &TickCtx<'_>, gt: &GameThread, ped_ctx: &PedContext<'_>, body: &mut CopyHandle, why: &str) {
        self.log(ctx, format!("[character] deleting body {:#x} (model {:#018x}): {why}", body.entity, body.model_hash));
        let _ = despawn_player_copy(gt, ped_ctx, body);
    }

    /// A body control just left: hidden and frozen now, deleted after [`BODY_DELETE_DELAY`].
    fn retire_body(&mut self, ctx: &TickCtx<'_>, gt: &GameThread, body: &mut CopyHandle, why: &str) {
        self.log(ctx, format!("[character] retiring body {:#x} (model {:#018x}): {why}; deleted in {BODY_DELETE_DELAY:?}", body.entity, body.model_hash));
        if let Some(h) = body.script_handle.or_else(|| get_script_handle(gt, ctx.title_base, ctx.rvas, body.entity)) {
            Self::hide(ctx, gt, h, true);
        }
        self.retired.push((body.clone(), ctx.now + BODY_DELETE_DELAY));
        // The handle now lives in `retired`; this one must not be used again.
        body.despawned = true;
    }

    /// Deletes retired bodies whose time came. One the player controls again (a late switch) is
    /// shown, unfrozen and left to the game: never deleted under the player, never waited on.
    fn retired_step(&mut self, ctx: &TickCtx<'_>, gt: &GameThread, ped_ctx: &PedContext<'_>, local: u64) {
        for (mut b, at) in std::mem::take(&mut self.retired) {
            if b.entity == local {
                self.log(ctx, format!("[character] gave up deleting body {:#x}: control came back into it; it is left to the game", b.entity));
                if let Some(h) = b.script_handle.or_else(|| get_script_handle(gt, ctx.title_base, ctx.rvas, b.entity)) {
                    Self::hide(ctx, gt, h, false);
                }
            } else if ctx.now >= at {
                self.delete_body(ctx, gt, ped_ctx, &mut b, "retired body's time came");
            } else {
                // 0.22.0: the game's own death restart shows the old body again (0.21.0 test:
                // "my old character stands next to me, alive, then vanishes"); hide it again.
                if let Some(h) = b.script_handle.or_else(|| get_script_handle(gt, ctx.title_base, ctx.rvas, b.entity))
                    && Self::flag(ctx, gt, "native.is_entity_visible", rva::IS_ENTITY_VISIBLE, &[Arg::Handle(h)])
                {
                    Self::hide(ctx, gt, h, true);
                    if !self.reshown.contains(&b.entity) {
                        if self.reshown.len() >= 16 {
                            self.reshown.remove(0);
                        }
                        self.reshown.push(b.entity);
                        self.log(ctx, format!("[character] retired body {:#x} was shown again by the game (death restart?): hidden again", b.entity));
                    }
                }
                self.retired.push((b, at));
            }
        }
    }

    /// Story ped back in control at `at` (or where it is), visible. True when control moved.
    fn return_to_story(&mut self, ctx: &TickCtx<'_>, gt: &GameThread, at: Option<([f32; 3], f32)>, why: &str) -> bool {
        let Some((_, sh)) = self.story else {
            self.log(ctx, format!("[character] {why}: no story ped remembered, nothing to return to"));
            return false;
        };
        if !Self::exists(ctx, gt, sh) {
            self.log(ctx, format!("[character] {why}: the hidden story ped is gone (the game rebuilt it); leaving control where it is"));
            self.story = None;
            return false;
        }
        self.log(ctx, format!("[character] {why}: control back to the story ped at {at:?}"));
        Self::hide(ctx, gt, sh, false);
        if let Some((pos, h)) = at {
            Self::place(ctx, gt, sh, pos, h);
        }
        let ok = Self::take_control(ctx, gt, sh);
        self.log(ctx, format!("[character] change player to story ped -> {ok}"));
        ok
    }

    /// In a session, Jason or Lucia walking after the player (the story's companion) is hidden
    /// like the story ped we leave behind; after the session they come back. Checked once a second.
    fn companions_step(&mut self, ctx: &TickCtx<'_>, gt: &GameThread, ped_ctx: &PedContext<'_>, local: u64) {
        if !self.in_session {
            for (_, h) in std::mem::take(&mut self.companions) {
                if Self::exists(ctx, gt, h) {
                    Self::hide(ctx, gt, h, false);
                }
            }
            return;
        }
        // The player took one of them over (a trainer's swap): never leave the player invisible.
        if let Some(i) = self.companions.iter().position(|c| c.0 == local) {
            let (_, h) = self.companions.remove(i);
            Self::hide(ctx, gt, h, false);
            self.log(ctx, format!("[character] the player now controls hidden companion {local:#x}: shown again"));
        }
        let coop = crate::coop::active();
        let mission = crate::coop::sharing_mission();
        let show = match (crate::coop::in_cutscene(), mission) {
            (true, _) => CoopShow::Shown,
            (false, true) => CoopShow::Invisible,
            (false, false) => CoopShow::Hidden,
        };
        // A cutscene starting or ending is handled at once, not at the next 1 s scan.
        let changed = coop && show != self.coop_show;
        if !changed && self.last_companion_scan.is_some_and(|t| ctx.now.saturating_duration_since(t) < Duration::from_secs(1)) {
            return;
        }
        self.last_companion_scan = Some(ctx.now);
        let Some(slab) = ped_ctx.ped_slab else { return };
        let story = self.story.map(|s| s.0);
        let ours: Vec<u64> = crate::sync::world::with_world(|w| {
            w.player_copies.values().map(|c| c.entity).chain(w.local_character_peds.iter().copied()).collect()
        });
        // Co-op: the story's own Jason or Lucia stays unless another player plays that one. Then
        // (0.17.0 co-op test: two Lucias in cutscenes and missions) the player is the one seen:
        // - free roam: the companion is hidden as before (frozen, no collision);
        // - story mission: only invisible, so the mission still moves it and finds it;
        // - story cutscene: the companion plays its part and the players' copies are hidden.
        let copies: Vec<u64> =
            crate::sync::world::with_world(|w| w.player_copies.values().map(|c| c.entity).filter(|&e| e != 0).collect());
        if coop && (changed || show == CoopShow::Shown) {
            for &e in &copies {
                if let Some(h) = get_script_handle(gt, ctx.title_base, ctx.rvas, e) {
                    let _ = Self::n(ctx, gt, "native.set_entity_visible", rva::SET_ENTITY_VISIBLE, &[Arg::Handle(h), Arg::Bool(show != CoopShow::Shown), Arg::Bool(false)]);
                }
            }
        }
        // Stand-ins (the mission seated the story's own character where that player sits) are shown.
        let stand_ins = if coop { crate::coop::stand_ins() } else { Vec::new() };
        for &(ent, h) in &self.companions {
            let want = stand_ins.contains(&ent);
            if want != self.stand_in_shown.contains(&ent) && Self::exists(ctx, gt, h) {
                Self::coop_apply(ctx, gt, h, if want { CoopShow::Shown } else { show });
                if want {
                    self.stand_in_shown.push(ent);
                } else {
                    self.stand_in_shown.retain(|&e| e != ent);
                }
                self.log(ctx, format!("[coop] story companion {ent:#x} {}", if want { "stands in for a player: shown" } else { "no longer stands in" }));
            }
        }
        if changed {
            self.log(ctx, format!("[coop] story companions now {show:?} ({} player copies {})", copies.len(), if show == CoopShow::Shown { "hidden for the cutscene" } else { "shown" }));
            for &(ent, h) in &self.companions {
                if Self::exists(ctx, gt, h) && !self.stand_in_shown.contains(&ent) {
                    Self::coop_apply(ctx, gt, h, show);
                }
            }
            self.coop_show = show;
        }
        let mut played: Vec<u64> = if coop {
            copies.iter().map(|&e| read_ped_model_hash64(ped_ctx, e)).collect()
        } else {
            Vec::new()
        };
        // Our own Jason/Lucia body (co-op switch): the story's own one of that model stays hidden.
        let worn = status().body_model;
        if coop && profile::is_story_lead(worn) {
            played.push(worn);
        }
        if coop {
            let mut kept = Vec::new();
            for (ent, h) in std::mem::take(&mut self.companions) {
                if played.contains(&read_ped_model_hash64(ped_ctx, ent)) {
                    kept.push((ent, h));
                } else if Self::exists(ctx, gt, h) {
                    Self::hide(ctx, gt, h, false);
                    self.log(ctx, format!("[coop] story companion {ent:#x} shown again: no player plays that character"));
                }
            }
            self.companions = kept;
        }
        for slot in 0..slab.max_count {
            let Some(fl) = slab.read_slot_flags(slot) else { continue };
            if !slab.is_flags_live(fl) {
                continue;
            }
            let Some(ent) = slab.entity_ptr(slot).map(|e| e as u64) else { continue };
            if ent == local || Some(ent) == story || ours.contains(&ent) || self.companions.iter().any(|c| c.0 == ent) {
                continue;
            }
            let model = read_ped_model_hash64(ped_ctx, ent);
            if !profile::is_story_lead(model) || (coop && !played.contains(&model)) {
                continue;
            }
            let Some(h) = get_script_handle(gt, ctx.title_base, ctx.rvas, ent) else { continue };
            if coop {
                Self::coop_apply(ctx, gt, h, if stand_ins.contains(&ent) { CoopShow::Shown } else { self.coop_show });
                if stand_ins.contains(&ent) {
                    self.stand_in_shown.push(ent);
                }
            } else {
                Self::hide(ctx, gt, h, true);
            }
            self.companions.push((ent, h));
            self.log(ctx, format!("[character] story companion {ent:#x} near the player hidden for the session (not deleted)"));
        }
        self.companions.retain(|&(_, h)| Self::exists(ctx, gt, h));
    }

    /// Asks the game about a few picker models per frame (`IS_MODEL_A_PED`, full key), once the
    /// known-good protagonist key passes (a check made while loading can't reject everything).
    fn check_models(&mut self, ctx: &TickCtx<'_>, gt: &GameThread) {
        let is_ped = |k: u64| Self::flag(ctx, gt, "native.is_model_a_ped", rva::IS_MODEL_A_PED, &[Arg::U64(k)]);
        if !self.models_calibrated {
            if !is_ped(profile::LUCIA_MODEL) {
                return;
            }
            self.models_calibrated = true;
            self.log(ctx, format!("[character] checking {} picker models with the game", crate::characters::all().len()));
        }
        let batch = crate::characters::unchecked(MODEL_CHECKS_PER_TICK);
        if batch.is_empty() {
            return;
        }
        for k in batch {
            crate::characters::set_checked(k, is_ped(k));
        }
        let (asked, ok) = crate::characters::check_progress();
        if asked == crate::characters::all().len() {
            self.log(ctx, format!("[character] picker models checked: {ok} of {asked} exist in this game"));
        }
    }

    fn tick_game(&mut self, ctx: &mut TickCtx<'_>, gt: &GameThread) {
        let mut pools = std::mem::replace(&mut self.pools, WorldPools::new());
        pools.refresh_frame(ctx.title_base, ctx.rvas);
        {
            let ped_slab = pools.peds.as_ref().map(|p| &p.slab);
            let veh_slab = pools.vehicles.as_ref().map(|v| &v.slab);
            let ped_ctx = PedContext::new(ctx.title_base, ctx.rvas, ped_slab, veh_slab);
            self.tick_with(ctx, gt, &ped_ctx);
        }
        self.pools = pools;
    }

    fn tick_with(&mut self, ctx: &mut TickCtx<'_>, gt: &GameThread, ped_ctx: &PedContext<'_>) {
        let now_ms = mono_ms();
        let _ = reap_model_requests(gt, ped_ctx, &mut self.models, now_ms);
        if !self.retired.is_empty() {
            let local = Self::local_ptr(ctx).unwrap_or(0);
            self.retired_step(ctx, gt, ped_ctx, local);
        }

        if self.in_session {
            self.check_models(ctx, gt);
        }
        let Some(local) = Self::local_ptr(ctx) else { return };
        let Some(local_h) = get_script_handle(gt, ctx.title_base, ctx.rvas, local) else { return };
        self.companions_step(ctx, gt, ped_ctx, local);
        self.teleport_step(ctx, gt, local_h);
        let (want_model, want_outfit, want_gen) = if self.in_session { profile::desired() } else { (0, 0, 0) };
        let local_model = read_ped_model_hash64(ped_ctx, local);

        match std::mem::replace(&mut self.phase, Phase::Idle) {
            Phase::Idle => {
                world_exclude(None, self.story.map(|s| s.0));
                set_status(|s| {
                    s.body_model = 0;
                    s.looks.clear();
                    if profile::is_story_lead(local_model) {
                        s.story_model = local_model;
                    }
                });
                if want_model == 0 {
                    if self.story.is_some() && !self.in_session {
                        self.story = None;
                    }
                    self.left_weapons = None;
                    set_status(|s| s.state = if self.in_session { "No character chosen".into() } else { "Not in a session".into() });
                    return;
                }
                if self.backoff_until.is_some_and(|t| ctx.now < t) || self.failed_wish == Some(want_gen) {
                    return;
                }
                if !profile::is_story_lead(local_model) {
                    if local_model == want_model {
                        set_status(|s| s.state = "Ready (another mod made this body)".into());
                    }
                    if self.foreign_noted != local_model {
                        self.foreign_noted = local_model;
                        self.log(
                            ctx,
                            format!("[character] the player is model {local_model:#018x}, not a story character and not our body: another mod made it; not touching it"),
                        );
                    }
                    self.settled_since = None;
                    return;
                }
                if !self.settled(ctx, gt, local_h) {
                    return;
                }
                // 0.22.0: no look chosen (0) lets the game pick clothes and hair at random for
                // each new body, so every respawn looked like someone else (0.21.0 test). The
                // look the game picked the first time is kept for this model.
                let want_outfit = match self.kept_look {
                    Some((m, o)) if want_outfit == 0 && m == want_model => {
                        self.log(ctx, format!("[character] no look chosen: keeping look {o:#010x} of the last body"));
                        o
                    }
                    _ => want_outfit,
                };
                self.log(ctx, format!("[character] wearing {want_model:#018x} look {want_outfit:#010x} (story ped {local:#x}, model {local_model:#018x})"));
                set_status(|s| s.state = "Loading model...".into());
                self.story = Some((local, local_h));
                // Do not send the story character while our own body loads (0.9.0: others saw
                // the story model and its clothes for ~1.7 s first).
                set_between_bodies(Some(ctx.now));
                self.phase = Phase::Loading { model: want_model, outfit: want_outfit, wish: want_gen, since: ctx.now };
            }
            Phase::Loading { model, outfit, wish, since } => {
                if want_gen != wish {
                    self.log(ctx, "[character] the wish changed while loading; starting again".into());
                    return;
                }
                let Some((_, story_h)) = self.story else { return };
                if local != self.story.map_or(0, |s| s.0) {
                    self.log(ctx, "[character] control moved while loading; starting again".into());
                    return;
                }
                if ctx.now.saturating_duration_since(since) > LOAD_TIMEOUT {
                    set_status(|s| s.state = "Model did not load".into());
                    self.round_failed(ctx, wish, &format!("model {model:#018x} did not stream in {LOAD_TIMEOUT:?}"));
                    return;
                }
                let Some((pos, heading)) = Self::coords(ctx, gt, story_h) else {
                    self.phase = Phase::Loading { model, outfit, wish, since };
                    return;
                };
                let opts = CopySpawnOptions {
                    tier: PedOrderTier::Friend,
                    ai_lock: AiLockOptions { mission_entity: true, block_non_temporary_events: false, keep_task: false, disable_ambient_anims_and_flee: false },
                    invincibility: InvincibilityMode::None,
                    fallback_model_hash: 0,
                    allow_fallback_while_loading: false,
                    initial_outfit_hash: outfit,
                };
                let spawn_at = [pos[0], pos[1], pos[2] + 0.5];
                let _s = crate::diag::step_n("character.body_spawn", model);
                match spawn_player_copy(gt, ped_ctx, &mut self.models, model, spawn_at, heading.to_degrees(), opts, now_ms) {
                    Ok(body) => {
                        let Some(h) = body.script_handle.or_else(|| get_script_handle(gt, ctx.title_base, ctx.rvas, body.entity)) else {
                            let mut body = body;
                            self.delete_body(ctx, gt, ped_ctx, &mut body, "no script handle");
                            self.round_failed(ctx, wish, "the new body had no script handle");
                            return;
                        };
                        let mut carry = Self::capture(ctx, gt, story_h);
                        if let Some(w) = self.left_weapons.take().filter(|w| !w.is_empty()) {
                            self.log(ctx, format!("[character] the new body gets the {} weapons of the body we left, not the story ped's {}", w.len(), carry.weapons.len()));
                            carry.weapons = w;
                        }
                        // One melee weapon: a second one is swapped in the hand and dropped by the game.
                        carry.weapons = crate::free_tools::one_melee(carry.weapons);
                        let _ = Self::n(ctx, gt, "native.set_entity_visible", rva::SET_ENTITY_VISIBLE, &[Arg::Handle(h), Arg::Bool(true), Arg::Bool(false)]);
                        let asked = Self::take_control(ctx, gt, h);
                        self.log(
                            ctx,
                            format!(
                                "[character] made body {:#x} ({model:#018x}); change player to it -> {asked}; carrying {} weapons",
                                body.entity,
                                carry.weapons.len()
                            ),
                        );
                        set_status(|s| s.state = "Switching...".into());
                        self.phase = Phase::Switching { body: Box::new(body), handle: h, outfit, wish, since: ctx.now, carry, from: local };
                    }
                    Err(SpawnError::ModelLoading(_) | SpawnError::ModelQueueFull(_)) => {
                        self.phase = Phase::Loading { model, outfit, wish, since };
                    }
                    Err(e) => {
                        set_status(|s| s.state = "This model can't be made".into());
                        self.round_failed(ctx, wish, &format!("can't make {model:#018x}: {e:?}"));
                    }
                }
            }
            Phase::Switching { mut body, handle, outfit, wish, since, carry, from } => {
                if local == body.entity {
                    // Control is in the body: hide the ped we came from, put the body where it was.
                    let at = Self::coords(ctx, gt, self.story.map_or(handle, |s| s.1));
                    let from_is_story = self.story.is_some_and(|s| s.0 == from);
                    if from_is_story && let Some((_, sh)) = self.story {
                        Self::hide(ctx, gt, sh, true);
                    }
                    if let Some((pos, h)) = at.filter(|_| from_is_story) {
                        Self::place(ctx, gt, handle, pos, h);
                    }
                    self.apply_carry(ctx, gt, ped_ctx, &body, handle, &carry);
                    let looks = vicelink_game::ped::looks::ped_metaped_key(ped_ctx, body.entity)
                        .map(|k| vicelink_game::ped::looks::list_metaped_outfits_for_key(ped_ctx, k))
                        .unwrap_or_default();
                    let worn = vicelink_game::ped::looks::read_ped_looks(gt, ped_ctx, body.entity).map_or(0, |l| l.outfit_hash);
                    if worn != 0 {
                        self.kept_look = Some((body.model_hash, worn));
                    }
                    self.log(
                        ctx,
                        format!("[character] now in body {:#x} model {:#018x}, wearing look {worn:#010x}, {} looks for this model; story ped kept hidden", body.entity, body.model_hash, looks.len()),
                    );
                    set_status(|s| {
                        s.body_model = body.model_hash;
                        s.body_outfit = outfit;
                        s.looks = looks;
                        s.state = "Ready".into();
                    });
                    world_exclude(Some(body.entity), self.story.map(|s| s.0));
                    set_between_bodies(None);
                    self.failed_rounds = 0;
                    self.respawn_tries.reset();
                    self.respawn_gave_up = false;
                    self.last_follow = None;
                    self.phase = Phase::Active { body, handle, outfit, wish, dead_since: None };
                } else if ctx.now.saturating_duration_since(since) > SWITCH_TIMEOUT {
                    let why = format!("control did not move into body {:#x} in {SWITCH_TIMEOUT:?}", body.entity);
                    self.retire_body(ctx, gt, &mut body, "control never moved");
                    set_status(|s| s.state = "The game refused the switch".into());
                    self.round_failed(ctx, wish, &why);
                } else {
                    self.phase = Phase::Switching { body, handle, outfit, wish, since, carry, from };
                }
            }
            Phase::Active { mut body, handle, outfit, wish, dead_since } => {
                // Session over or no character wanted: back to the story character. At Leave the
                // sky camera is rising: wait for the top, where nobody sees the swap.
                let rising = !self.in_session
                    && !crate::sync::sky_camera::SKY_AT_TOP.load(std::sync::atomic::Ordering::Acquire)
                    && Self::flag(ctx, gt, "native.is_player_switch_in_progress", rva::IS_PLAYER_SWITCH_IN_PROGRESS, &[]);
                if want_model == 0 && rising {
                    self.phase = Phase::Active { body, handle, outfit, wish, dead_since };
                    return;
                }
                if want_model == 0 {
                    let at = Self::coords(ctx, gt, handle);
                    if local == body.entity {
                        let _ = self.return_to_story(ctx, gt, at, if self.in_session { "character cleared" } else { "session over" });
                    }
                    self.retire_body(ctx, gt, &mut body, "back to the story character");
                    self.story = None;
                    world_exclude(None, None);
                    return;
                }
                if local != body.entity {
                    let story_ptr = self.story.map_or(0, |s| s.0);
                    if local == story_ptr {
                        self.log(ctx, "[character] the game moved control back to the story ped (a cutscene or its own switch); showing it, the body goes".into());
                        if let Some((_, sh)) = self.story {
                            Self::hide(ctx, gt, sh, false);
                        }
                    } else {
                        self.log(ctx, format!("[character] control moved to ped {local:#x} (not ours, model {local_model:#018x}): another mod or the game; our body goes"));
                    }
                    self.retire_body(ctx, gt, &mut body, "control left it");
                    // Don't fight whatever took control (a cutscene, another mod): wait a while.
                    self.backoff_until = Some(ctx.now + BACKOFF);
                    world_exclude(None, self.story.map(|s| s.0));
                    return;
                }
                // Death: back to the story ped, then a fresh body (respawn in place or at the spawn point).
                if Self::is_dead(ctx, gt, handle) {
                    let since = dead_since.unwrap_or(ctx.now);
                    if dead_since.is_none() {
                        self.log(ctx, format!("[character] body died; respawning in {:?}", death_return()));
                        set_status(|s| s.state = "Down".into());
                    }
                    if ctx.now.saturating_duration_since(since) < death_return() {
                        self.phase = Phase::Active { body, handle, outfit, wish, dead_since: Some(since) };
                        return;
                    }
                    let here = Self::coords(ctx, gt, handle);
                    // In a 1v1: back inside the arena, away from the opponent (0.7.0).
                    let duel_at = crate::duel::opponent().and_then(|opp| {
                        let opp_pos = crate::sync::world::with_world(|w| w.player_positions.get(&opp).map(|p| p.pos));
                        let p = crate::duel::respawn_point(opp_pos, (now_ms % 1000.0) as f32 / 1000.0)?;
                        // 0.19.0: come back facing the opponent (game heading: 0 = north, turning left).
                        let face = opp_pos.map_or(0.0, |o| (-(o[0] - p[0])).atan2(o[1] - p[1]).to_degrees());
                        Some((p, face))
                    });
                    if let Some((p, face)) = duel_at {
                        self.log(ctx, format!("[duel] respawn inside the arena at ({:.1}, {:.1}, {:.1}) facing {face:.0} deg", p[0], p[1], p[2]));
                    }
                    // Team Deathmatch (0.25.0): a spawn point of our side, away from the enemies.
                    let duel_at = duel_at.or_else(|| {
                        let positions = crate::sync::world::with_world(|w| w.player_positions.iter().map(|(id, p)| (*id, p.pos)).collect());
                        let at = crate::tdm::respawn_point(&positions, ctx.now)?;
                        self.log(ctx, format!("[tdm] respawn at ({:.1}, {:.1}, {:.1}) facing {:.0} deg", at.0[0], at.0[1], at.0[2], at.1));
                        Some(at)
                    });
                    let at = duel_at
                        .map(|(p, face)| ([p[0], p[1], p[2] + 0.3], face))
                        .or_else(|| here.and_then(|(p, _)| spawn_point_near(p)))
                        .map(|(p, h_deg)| (p, h_deg.to_radians()))
                        .or_else(|| here.map(|(p, h)| ([p[0], p[1], p[2] + 0.3], h)));
                    // 0.20.0: a way back that keeps failing is tried a few times, then given up.
                    if self.respawn_gave_up || self.respawn_next.is_some_and(|t| ctx.now < t) {
                        self.phase = Phase::Active { body, handle, outfit, wish, dead_since: Some(since) };
                        return;
                    }
                    mark_respawn_switch(ctx.now);
                    let left = Self::carried(ctx, gt, handle);
                    if self.return_to_story(ctx, gt, at, "respawn") {
                        self.left_weapons = Some(left);
                        self.retire_body(ctx, gt, &mut body, "died");
                        self.settled_since = Some(ctx.now - SETTLE); // straight into a new body
                        set_between_bodies(Some(ctx.now));
                        world_exclude(None, self.story.map(|s| s.0));
                        self.respawn_tries.reset();
                        self.respawn_next = None;
                    } else {
                        self.respawn_tries.fail(ctx.now);
                        self.respawn_next = Some(ctx.now + RESPAWN_RETRY);
                        if self.respawn_tries.exhausted(ctx.now, RESPAWN_MAX_TRIES, Duration::MAX) {
                            self.respawn_gave_up = true;
                            let why = if self.story.is_none() { "the story character is gone" } else { "the game refused to move control back" };
                            self.log(ctx, format!("[character] gave up on the respawn after {}: {why}; waiting for the game's own", self.respawn_tries.summary(ctx.now)));
                            set_status(|s| s.state = "Respawn failed: leave and join again".into());
                            crate::toasts::push(crate::toasts::ToastKind::Warn, "Respawn failed: leave and join the session again", ctx.now);
                        }
                        self.phase = Phase::Active { body, handle, outfit, wish, dead_since: Some(since) };
                    }
                    return;
                }
                // Another model or look wished (picker): back to the story ped, then the new body.
                if wish != want_gen && (want_model != body.model_hash || want_outfit != outfit) {
                    if !self.settled(ctx, gt, handle) {
                        self.phase = Phase::Active { body, handle, outfit, wish, dead_since: None };
                        return;
                    }
                    let at = Self::coords(ctx, gt, handle);
                    self.log(ctx, format!("[character] changing to {want_model:#018x} look {want_outfit:#010x}"));
                    let left = Self::carried(ctx, gt, handle);
                    if self.return_to_story(ctx, gt, at, "change of character") {
                        self.left_weapons = Some(left);
                        self.retire_body(ctx, gt, &mut body, "replaced");
                        self.settled_since = Some(ctx.now - SETTLE);
                        set_between_bodies(Some(ctx.now));
                    } else {
                        self.phase = Phase::Active { body, handle, outfit, wish: want_gen, dead_since: None };
                    }
                    return;
                }
                // Keep the story ped hidden under the body.
                if self.last_follow.is_none_or(|t| ctx.now.saturating_duration_since(t) >= FOLLOW_EVERY) {
                    self.last_follow = Some(ctx.now);
                    if let (Some((_, sh)), Some((p, h))) = (self.story, Self::coords(ctx, gt, handle)) {
                        if Self::exists(ctx, gt, sh) {
                            Self::place(ctx, gt, sh, [p[0], p[1], p[2] - HIDE_DEPTH_M], h);
                            if Self::flag(ctx, gt, "native.is_entity_visible", rva::IS_ENTITY_VISIBLE, &[Arg::Handle(sh)]) {
                                Self::hide(ctx, gt, sh, true);
                            }
                        } else {
                            self.log(ctx, "[character] the hidden story ped is gone; a respawn will wait for the game's own".into());
                            self.story = None;
                        }
                    }
                }
                self.duel_step(ctx, gt, ped_ctx, &body, handle);
                self.phase = Phase::Active { body, handle, outfit, wish, dead_since: None };
            }
        }
    }

    /// 1v1 on the worn body (0.7.0): held still for 3-2-1, the duel weapons (given once per
    /// body, endless ammo, nothing else in hand), and the arena check. Undone when the duel ends.
    fn duel_step(&mut self, ctx: &TickCtx<'_>, gt: &GameThread, ped_ctx: &PedContext<'_>, body: &CopyHandle, h: ScriptHandle) {
        // Team Deathmatch: where we stand outside a match, and the trip back there after one.
        if let Some((p, _)) = Self::coords(ctx, gt, h)
            && let Some(home) = crate::tdm::home_tick(p, ctx.now)
        {
            self.log(ctx, format!("[tdm] match over: back to where we stood at ({:.1}, {:.1}, {:.1})", home[0], home[1], home[2]));
            crate::sync::sky_camera::request_place(home, "where you were".into());
        }
        let Some(loadout) = crate::duel::wants_loadout().or_else(crate::tdm::wants_loadout) else {
            if self.duel.shield_until.is_some() {
                let _ = Self::n(ctx, gt, "native.set_entity_invincible", rva::SET_ENTITY_INVINCIBLE, &[Arg::Handle(h), Arg::Bool(false)]);
            }
            if self.duel.frozen {
                let _ = Self::n(ctx, gt, "native.freeze_entity_position", rva::FREEZE_ENTITY_POSITION, &[Arg::Handle(h), Arg::Bool(false)]);
            }
            if self.duel.infinite {
                let _ = Self::n(ctx, gt, "native.set_ped_infinite_ammo_all", rva::SET_PED_INFINITE_AMMO_ALL, &[Arg::Handle(h), Arg::Bool(false)]);
                // What the duel left behind: the data a future "take the duel set back" needs.
                let now = Self::carried(ctx, gt, h);
                let added: Vec<u32> = now.iter().copied().filter(|w| !self.duel.carried_before.contains(w)).collect();
                // 0.19.0: the duel set goes back; you leave with what you brought.
                let taken = if self.duel.set_given {
                    added.iter().filter(|&&w| vicelink_game::weapon_mods::remove_weapon(gt, ctx.title_base, h, w)).count()
                } else {
                    0
                };
                self.log(ctx, format!(
                    "[duel] over: endless ammo off, body free; carries {} weapons (was {}), added by the duel: {}, taken back: {taken}",
                    now.len(),
                    self.duel.carried_before.len(),
                    added.len()
                ));
            }
            self.duel = DuelBody::default();
            return;
        };
        let freeze = crate::duel::frozen(ctx.now) || crate::tdm::frozen(ctx.now);
        // While frozen, every frame: a teleport letting go during the 3-2-1 must not free us.
        if freeze || freeze != self.duel.frozen {
            let released = self.duel.frozen && !freeze;
            self.duel.frozen = freeze;
            let _ = Self::n(ctx, gt, "native.freeze_entity_position", rva::FREEZE_ENTITY_POSITION, &[Arg::Handle(h), Arg::Bool(freeze)]);
            // The match's first spawn is safe for a moment too, from GO.
            if released && crate::tdm::playing() && Self::n(ctx, gt, "native.set_entity_invincible", rva::SET_ENTITY_INVINCIBLE, &[Arg::Handle(h), Arg::Bool(true)]).is_some() {
                self.duel.shield_until = Some(ctx.now + SPAWN_SHIELD);
            }
        }
        if self.duel.armed_body != body.entity {
            self.duel.armed_body = body.entity;
            if self.duel.carried_before.is_empty() {
                self.duel.carried_before = Self::carried(ctx, gt, h);
            }
            // Every round starts at full health (start and each respawn).
            let max = Self::n(ctx, gt, "native.get_entity_max_health", rva::GET_ENTITY_MAX_HEALTH, &[Arg::Handle(h), Arg::Bool(false)]).map(natives::ret_i32);
            if let Some(max) = max.filter(|&m| m > 0) {
                let _ = Self::n(ctx, gt, "native.set_entity_health", rva::SET_ENTITY_HEALTH, &[Arg::Handle(h), Arg::I32(max), Arg::NoEntity, Arg::Bool(false), Arg::Bool(false)]);
            }
            self.duel.set_given |= !loadout.is_empty();
            let mut given = 0;
            for &w in &loadout {
                if !matches!(arm_ped_with_weapon(gt, ped_ctx, body.entity, body.entity_id, w), vicelink_game::ped::ArmResult::Failed) {
                    given += 1;
                }
            }
            self.duel.infinite = Self::n(ctx, gt, "native.set_ped_infinite_ammo_all", rva::SET_PED_INFINITE_AMMO_ALL, &[Arg::Handle(h), Arg::Bool(true)]).is_some();
            self.duel.last_check = None;
            // A Team Deathmatch respawn is safe for a moment (the first body gets it at GO, above).
            if crate::tdm::playing() && !freeze && Self::n(ctx, gt, "native.set_entity_invincible", rva::SET_ENTITY_INVINCIBLE, &[Arg::Handle(h), Arg::Bool(true)]).is_some() {
                self.duel.shield_until = Some(ctx.now + SPAWN_SHIELD);
            }
            if loadout.is_empty() {
                self.log(ctx, format!("[duel] body {:#x}: own weapons ({} carried), endless ammo {}", body.entity, self.duel.carried_before.len(), self.duel.infinite));
            } else {
                self.log(ctx, format!("[duel] body {:#x} armed: {given}/{} duel weapons, endless ammo {}", body.entity, loadout.len(), self.duel.infinite));
            }
        }
        if self.duel.shield_until.is_some_and(|t| ctx.now >= t || crate::input::attack_input_down()) {
            self.duel.shield_until = None;
            let _ = Self::n(ctx, gt, "native.set_entity_invincible", rva::SET_ENTITY_INVINCIBLE, &[Arg::Handle(h), Arg::Bool(false)]);
        }
        // Only duel weapons in hand (fists count as not one): checked twice a second.
        if !loadout.is_empty() && self.duel.last_check.is_none_or(|t| ctx.now.saturating_duration_since(t) >= Duration::from_millis(500)) {
            self.duel.last_check = Some(ctx.now);
            let held = Self::u32_of(ctx, gt, "native.get_selected_ped_weapon", rva::GET_SELECTED_PED_WEAPON, h);
            if held != 0 && !loadout.contains(&held) {
                let _ = Self::n(
                    ctx,
                    gt,
                    "native.set_current_ped_weapon",
                    rva::SET_CURRENT_PED_WEAPON,
                    &[Arg::Handle(h), Arg::U32(loadout[0]), Arg::Bool(true), Arg::I32(0), Arg::Bool(false), Arg::Bool(false), Arg::I32(0)],
                );
            }
        }
        // Arena: outside it (or in a vehicle) for 10 s loses the duel.
        let pos = Self::coords(ctx, gt, h).map(|(p, _)| p);
        let in_vehicle = Self::flag(ctx, gt, "native.is_ped_in_any_vehicle", rva::IS_PED_IN_ANY_VEHICLE, &[Arg::Handle(h), Arg::Bool(false)]);
        if let Some(p) = pos
            && let Some(crate::duel::Arena::Lost(cmd)) = crate::duel::tick_local(p, true, in_vehicle, ctx.now)
        {
            self.log(ctx, "[duel] out of the arena too long: forfeiting".into());
            let _ = ctx.outbound.send_reliable_event(vicelink_mp_proto::EventPayload::Chat { text: cmd.to_owned() });
        }
        // Team Deathmatch: out of the area too long, back to our side.
        if let Some(p) = pos
            && let Some(crate::tdm::Area::SendBack(back)) = crate::tdm::tick_local(p, in_vehicle, ctx.now)
        {
            self.log(ctx, format!("[tdm] out of the area too long: back to our side at ({:.1}, {:.1}, {:.1})", back[0], back[1], back[2]));
            request_teleport([back[0], back[1], back[2] + 0.3], "your side".into());
        }
        // The border's posts as the camera sees them (drawn by the TDM HUD).
        if crate::tdm::playing()
            && let Some(cam) = vicelink_game::camera::read_camera_frame(ctx.title_base, ctx.rvas)
        {
            crate::tdm::update_fence(&cam);
        }
    }
}

/// Monotonic ms for the model book (same clock for every call).
/// The local player's index for PLAYER natives (see `take_control`).
const LOCAL_PLAYER_INDEX: u32 = 0;

fn mono_ms() -> f64 {
    use std::sync::OnceLock;
    static T0: OnceLock<Instant> = OnceLock::new();
    T0.get_or_init(Instant::now).elapsed().as_secs_f64() * 1000.0
}

/// Tells Empty World never to touch our body or the hidden story ped.
fn world_exclude(body: Option<u64>, story: Option<u64>) {
    crate::sync::world::with_world(|w| {
        w.local_character_peds.clear();
        w.local_character_peds.extend(body.into_iter().chain(story).filter(|&p| p != 0));
    });
}

impl SyncModule for CharacterModule {
    fn name(&self) -> &'static str {
        "character"
    }

    fn ticks_after_session(&self) -> bool {
        true
    }

    fn holds_wind_down(&self) -> bool {
        !matches!(self.phase, Phase::Idle) || !self.retired.is_empty()
    }

    fn attach_logger(&mut self, logger: LogHandle) {
        self.logger = Some(logger);
    }

    fn on_session_start(&mut self, _info: &SessionStartInfo) {
        self.in_session = true;
        self.backoff_until = None;
        self.failed_rounds = 0;
        self.failed_wish = None;
        self.respawn_tries.reset();
        self.respawn_next = None;
        self.respawn_gave_up = false;
        self.settled_since = None;
        self.last_wait_note.clear();
        self.foreign_noted = 0;
    }

    fn on_session_end(&mut self, _reason: &str) {
        self.in_session = false;
        CHARACTER_PENDING.store(false, std::sync::atomic::Ordering::Release);
        profile::cancel_preview();
    }

    fn on_tick(&mut self, ctx: &mut TickCtx<'_>) {
        let Some(gt) = ctx.game else { return };
        if ctx.title_base == 0 || !ctx.rvas.loaded {
            return;
        }
        // Invite sounds the player picked from the game (queued from any thread, played here).
        if let Some(line) = crate::sound::service(ctx, gt) {
            self.log(ctx, line);
        }
        // After the session only an active body needs work (the way back).
        if !self.in_session && matches!(self.phase, Phase::Idle) && self.retired.is_empty() {
            CHARACTER_PENDING.store(false, std::sync::atomic::Ordering::Release);
            return;
        }
        // SAFETY: TickCtx.game is the main-thread proof token; copied out to end the borrow.
        let gt: &GameThread = unsafe { &*(gt as *const GameThread) };
        self.tick_game(ctx, gt);
        let (want, _, _) = if self.in_session { profile::desired() } else { (0, 0, 0) };
        let on = matches!(&self.phase, Phase::Active { body, .. } if body.model_hash == want);
        let given_up = self.backoff_until.is_some_and(|t| ctx.now < t)
            || self.foreign_noted != 0
            || self.failed_wish.is_some_and(|w| w == profile::desired().2);
        // After the session: busy until the player is back in the story character (Leave sky).
        let returning = !self.in_session && !matches!(self.phase, Phase::Idle);
        CHARACTER_PENDING.store((want != 0 && !on && !given_up) || returning, std::sync::atomic::Ordering::Release);
    }
}

/// Counts a failed round; `true` (and the count starts over) when it is the last allowed.
fn count_failed_round(rounds: &mut u32) -> bool {
    *rounds += 1;
    if *rounds < MAX_FAILED_ROUNDS {
        return false;
    }
    *rounds = 0;
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_character_that_keeps_failing_is_given_up_after_three_rounds() {
        let mut r = 0;
        assert!(!count_failed_round(&mut r));
        assert!(!count_failed_round(&mut r));
        assert!(count_failed_round(&mut r), "third failed round gives up");
        assert_eq!(r, 0, "a new wish starts from zero");
    }

    #[test]
    fn state_is_held_between_bodies_but_never_longer_than_the_cap() {
        let t0 = std::time::Instant::now();
        set_between_bodies(Some(t0));
        assert!(between_bodies(t0 + std::time::Duration::from_millis(150)));
        assert!(!between_bodies(t0 + BETWEEN_BODIES_MAX), "a stuck switch must not freeze us");
        set_between_bodies(None);
        assert!(!between_bodies(t0));
    }

    #[test]
    fn teleport_moves_the_driver_with_the_car_and_never_a_passenger() {
        assert_eq!(teleport_mover(false, None, 0), TeleportMover::OnFoot);
        assert_eq!(teleport_mover(true, Some(0), 0x7000_0000), TeleportMover::Vehicle(0x7000_0000));
        assert_eq!(teleport_mover(true, Some(2), 0x7000_0000), TeleportMover::Passenger);
        // In a vehicle the vehicle module hasn't seen yet: don't guess.
        assert_eq!(teleport_mover(true, None, 0), TeleportMover::Passenger);
        assert_eq!(teleport_mover(true, Some(0), 0), TeleportMover::Passenger);
        let (p, v) = (teleport_landing([0.0; 3]), teleport_landing_vehicle([0.0; 3]));
        assert!(v[0].hypot(v[1]) > p[0].hypot(p[1]) + 2.0, "a car lands further out");
    }

    #[test]
    fn idle_module_does_nothing_headless() {
        let mut m = CharacterModule::new(None);
        m.in_session = true;
        m.on_session_end("test");
        assert!(!m.in_session);
        assert!(matches!(m.phase, Phase::Idle));
    }

    #[test]
    fn nearest_spawn_point_wins() {
        let pts = [([0.0, 0.0, 0.0], 0.0), ([100.0, 0.0, 0.0], 90.0), ([40.0, 40.0, 0.0], 180.0)];
        assert_eq!(nearest_point(&pts, [90.0, 5.0, 0.0]).unwrap().1, 90.0);
        assert_eq!(nearest_point(&pts, [35.0, 30.0, 2.0]).unwrap().1, 180.0);
        assert_eq!(nearest_point(&[], [0.0; 3]), None);
    }

    #[test]
    fn blocking_flags_and_config_are_the_studied_ones() {
        assert_eq!(BLOCKING_FLAGS, [25, 131, 197, 724]);
        assert_eq!(PLAYER_HEALTH_CONFIG, vicelink_game::ped::pose::joaat_lower_const(b"health_sp_player"));
    }
}
