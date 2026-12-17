// SPDX-License-Identifier: GPL-3.0-or-later
//! Remote player map/radar blips and simple floating nameplates (`sync_markers`).
//!
//! Registered in [`crate::sync::modules`] AFTER `players` (so `SyncWorld.player_copies` and
//! `SyncWorld.player_positions` are fresh for the current frame) and BEFORE `mission_lock` (so
//! every live blip handle we create is recorded in `SyncWorld.marker_blips` before `mission_lock`
//! sweeps the blip pool).
//!
//! Design:
//! - **Nameplates:** super simple — just the player's name in small plain white text with a thin
//!   dark drop-shadow above their head (no boxes, pills, icons, health bars, or distance). Hidden
//!   when behind the camera, off screen, farther than ~150 m, or while paused. Computed once per
//!   frame on `MainTick` and published to `vicelink_mp_ui::nameplates` via a non-blocking
//!   buffer so `Present` never blocks and preserves the 0.000 ms idle path when no peers exist.
//! - **Player blips:** long-range map-wide blips on both the pause map and radar, labelled with
//!   the player's name and coloured deterministically per player. Prefers an entity-attached blip
//!   on the remote copy ped (follows automatically on foot and in vehicles); falls back to a
//!   coords blip moved via `SET_BLIP_COORDS` when a far player has no copy ped yet (or if entity
//!   blip creation fails). Every created blip is destroyed cleanly on player leave, toggle-off,
//!   or session end — never leaked.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::thread::ThreadId;

use vicelink_game::blips::{
    BlipCapabilities, OwnedBlip, create_coords_blip, create_entity_blip, destroy_blip,
    destroy_vanished_blip, ensure_blip_long_range, is_blip_live, peer_color_hash, set_blip_color,
    set_blip_coords, set_blip_scale, set_blip_text,
};
use vicelink_game::camera::{CameraFrame, project_point_aspect_independent, read_camera_frame};
use vicelink_game::entity::{
    GameThread, read_matrix_in_slab, read_matrix_veh, read_position_veh,
};
use vicelink_game::mem::{USER_MIN_ADDR, veh_read};
use vicelink_game::pools::WorldPools;
use vicelink_game::rva::RvaTable;
use vicelink_mp_ui::{
    MAX_NAMEPLATES, NameplateEntry, clear_nameplates, last_viewport_size, publish_nameplates,
    truncate_nameplate_label,
};

use crate::logger::LogHandle;
use crate::session::{RosterChange, RosterPlayer};
use crate::sync::world::{RemotePlayerPos, with_world};
use crate::sync::{SessionStartInfo, SyncModule, TickCtx};

/// Maximum distance (meters) at which a remote player's floating nameplate is shown.
pub const NAMEPLATE_MAX_DIST_M: f32 = 150.0;

/// The waypoint marker: drawn at most this far along the line to it (name tags end at
/// [`NAMEPLATE_MAX_DIST_M`]), with the real distance in its text; none when we are there.
pub const WAYPOINT_MARKER_M: f32 = 120.0;
/// Stands for the waypoint in the nameplate list (player ids never reach it).
pub const WAYPOINT_PLATE_ID: u16 = u16::MAX;

/// Text and place of the waypoint marker seen from `cam` (`None` within 15 m of it).
/// Our map waypoint as last read (twice a second while players are around), for the menu's
/// "quick race to my waypoint".
static LAST_WAYPOINT: std::sync::Mutex<Option<[f32; 3]>> = std::sync::Mutex::new(None);

pub fn last_waypoint() -> Option<[f32; 3]> {
    *LAST_WAYPOINT.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn waypoint_marker(cam: [f32; 3], wp: [f32; 3]) -> Option<(String, [f32; 3])> {
    // A map waypoint often has no height: treat it as level with us, a little above.
    let target = [wp[0], wp[1], if wp[2] == 0.0 { cam[2] } else { wp[2] + 2.0 }];
    let d = [target[0] - cam[0], target[1] - cam[1], target[2] - cam[2]];
    let flat = (d[0] * d[0] + d[1] * d[1]).sqrt();
    if !flat.is_finite() || flat < 15.0 {
        return None;
    }
    let len = (flat * flat + d[2] * d[2]).sqrt();
    let k = (WAYPOINT_MARKER_M / len).min(1.0);
    let text = if flat >= 1000.0 { format!("{:.1} km", flat / 1000.0) } else { format!("{flat:.0} m") };
    Some((text, [cam[0] + d[0] * k, cam[1] + d[1] * k, cam[2] + d[2] * k]))
}

/// Head anchor vertical offset (meters above ped origin) by posture.
pub const HEAD_OFFSET_STANDING_M: f32 = 1.05;
pub const HEAD_OFFSET_CROUCHED_M: f32 = 0.80;
pub const HEAD_OFFSET_VEHICLE_M: f32 = 1.00;
pub const HEAD_OFFSET_DEAD_M: f32 = 0.50;

/// Minimum distance (meters) before a far-player coords blip is moved via `SET_BLIP_COORDS`.
pub const COORDS_MOVE_THRESHOLD_M: f32 = 0.75;

/// Ticks to wait before retrying after coords-blip creation fails.
pub const BLIP_RETRY_COOLDOWN_TICKS: u64 = 60;

/// Periodic liveness check cadence (ticks, ~1.5 s at 60 fps) against `g_BlipManager`.
pub const BLIP_HEALTH_CHECK_INTERVAL_TICKS: u64 = 90;

static NAMEPLATES_ENABLED: AtomicBool = AtomicBool::new(true);
static PLAYER_BLIPS_ENABLED: AtomicBool = AtomicBool::new(true);

/// Enables or disables floating remote-player nameplates (default `true`).
///
/// Exposed for Settings integration without touching `runtime.rs` / `menu.rs` / `config.rs`.
pub fn set_nameplates_enabled(enabled: bool) {
    NAMEPLATES_ENABLED.store(enabled, Ordering::Release);
    if !enabled {
        clear_nameplates();
    }
}

/// Returns whether floating remote-player nameplates are currently enabled.
#[inline]
pub fn nameplates_enabled() -> bool {
    NAMEPLATES_ENABLED.load(Ordering::Acquire)
}

/// Latest position of each remote player as the network thread received it (0.24.0). The pause
/// map: the main tick (and so every copy and blip) stops while the game is paused, so the pause
/// tick moves the position blips from these.
static LIVE_POS: std::sync::Mutex<Option<HashMap<u16, [f32; 3]>>> = std::sync::Mutex::new(None);
/// The position blips the main tick keeps: (player, blip handle).
static PAUSE_BLIPS: std::sync::Mutex<Vec<(u16, u32)>> = std::sync::Mutex::new(Vec::new());

/// The network thread got `player`'s state at `pos`.
pub fn note_live_pos(player: u16, pos: [f32; 3]) {
    if pos.iter().all(|v| v.is_finite()) {
        LIVE_POS.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).insert(player, pos);
    }
}

/// `player`'s latest network position (client scripts' `player(id).pos`, 0.24.0).
pub fn live_pos(player: u16) -> Option<[f32; 3]> {
    LIVE_POS.lock().unwrap_or_else(|e| e.into_inner()).as_ref()?.get(&player).copied()
}

/// While the game is paused (from the pause-safe tick, game thread): moves each position blip
/// to the player's latest network position. Returns how many moved.
pub fn move_blips_while_paused(gt: &GameThread, base: u64, rvas: &RvaTable) -> usize {
    let blips = PAUSE_BLIPS.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if blips.is_empty() {
        return 0;
    }
    let pos: Vec<(u32, [f32; 3])> = {
        let g = LIVE_POS.lock().unwrap_or_else(|e| e.into_inner());
        let Some(map) = g.as_ref() else { return 0 };
        blips.iter().filter_map(|(id, h)| map.get(id).map(|p| (*h, *p))).collect()
    };
    pos.into_iter().filter(|(h, p)| is_blip_live(gt, base, rvas, *h) && set_blip_coords(gt, base, rvas, *h, *p)).count()
}

fn clear_pause_blips() {
    PAUSE_BLIPS.lock().unwrap_or_else(|e| e.into_inner()).clear();
    *LIVE_POS.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// Enables or disables map/radar player blips (default `true`).
///
/// Exposed for Settings integration without touching `runtime.rs` / `menu.rs` / `config.rs`.
pub fn set_player_blips_enabled(enabled: bool) {
    PLAYER_BLIPS_ENABLED.store(enabled, Ordering::Release);
}

/// Returns whether map/radar player blips are currently enabled.
#[inline]
pub fn player_blips_enabled() -> bool {
    PLAYER_BLIPS_ENABLED.load(Ordering::Acquire)
}

#[inline]
fn dist_3d(a: [f32; 3], b: [f32; 3]) -> f32 {
    let dx = a[0] - b[0];
    let dy = a[1] - b[1];
    let dz = a[2] - b[2];
    (dx * dx + dy * dy + dz * dz).sqrt()
}

/// The player under the crosshair (0.7.0), 0 = nobody. Written each game frame.
static AIMED: AtomicU16 = AtomicU16::new(0);
/// Aim reach from the camera (the third-person camera sits a few metres behind you).
pub const AIM_MAX_M: f32 = 20.0;
/// How far the line of sight may pass from a body and still count.
pub const AIM_MISS_M: f32 = 0.6;

/// Who the crosshair is on (for the interact key and its hint).
pub fn aimed_player() -> Option<u16> {
    Some(AIMED.load(Ordering::Acquire)).filter(|&id| id != 0)
}

/// The nearest player whose body (a vertical segment around `pos`, the pelvis) the camera's line
/// of sight passes within [`AIM_MISS_M`] of, up to [`AIM_MAX_M`] away. Walls are not checked.
pub fn pick_aimed(cam_pos: [f32; 3], forward: [f32; 3], peers: &[(u16, [f32; 3])]) -> Option<u16> {
    let mut best: Option<(f32, u16)> = None;
    for &(id, pos) in peers {
        if !is_valid_world_pos(pos) {
            continue;
        }
        // Feet to head, five points: close enough to the true ray-segment distance at 0.6 m.
        for k in 0..5 {
            let z = pos[2] - 0.95 + 1.7 * k as f32 / 4.0;
            let d = [pos[0] - cam_pos[0], pos[1] - cam_pos[1], z - cam_pos[2]];
            let along = d[0] * forward[0] + d[1] * forward[1] + d[2] * forward[2];
            if !(1.0..=AIM_MAX_M).contains(&along) {
                continue;
            }
            let miss = ((d[0] * d[0] + d[1] * d[1] + d[2] * d[2]) - along * along).max(0.0).sqrt();
            if miss <= AIM_MISS_M && best.is_none_or(|(b, _)| along < b) {
                best = Some((along, id));
            }
        }
    }
    best.map(|(_, id)| id)
}

/// `SHAPETEST::START_EXPENSIVE_SYNCHRONOUS_SHAPE_TEST_LOS_PROBE` handler, read for 0.13.0:
/// `(vec3 from, vec3 to, i32 flags +0x20, entity to ignore +0x28, i32 options +0x38) -> i32 id`.
const RVA_SYNC_LOS_PROBE_H: u64 = 0x0446_2E00;
/// `SHAPETEST::GET_SHAPE_TEST_RESULT(id, *hit, *end, *normal, *entity, bool) -> status`
/// (`0x1ABA1A0`): 2 = done; `*hit` is a dword; `*end` / `*normal` get 16 bytes with `vmovaps`
/// (16-byte aligned buffers); the entity goes through `0x2A6520` (the bool `false` keeps peds).
const RVA_SHAPE_TEST_RESULT_H: u64 = 0x0445_F390;
/// World, vehicles, peds and objects.
const RAY_FLAGS: i32 = 1 | 2 | 4 | 16;

/// Where the camera's line of sight first hits something within `max_m` of the camera, and the
/// entity hit (if any). Starts at the player's own depth, so the camera's few metres behind
/// never hit our own body; `ignore` (our ped or car) is skipped too.
#[allow(clippy::too_many_arguments)]
pub fn camera_ray_hit(
    gt: &GameThread,
    base: u64,
    rvas: &vicelink_game::rva::RvaTable,
    cam: [f32; 3],
    fwd: [f32; 3],
    me: [f32; 3],
    ignore: u64,
    max_m: f32,
) -> Option<([f32; 3], Option<vicelink_game::entity::ScriptHandle>)> {
    let _s = vicelink_diag::quiet("aim.ray");
    let ignore_h = vicelink_game::entity::get_script_handle(gt, base, rvas, ignore)?;
    let depth = ((me[0] - cam[0]) * fwd[0] + (me[1] - cam[1]) * fwd[1] + (me[2] - cam[2]) * fwd[2]).max(0.0) + 0.6;
    if depth >= max_m {
        return None;
    }
    let from: [f32; 3] = core::array::from_fn(|k| cam[k] + fwd[k] * depth);
    let to: [f32; 3] = core::array::from_fn(|k| cam[k] + fwd[k] * max_m);
    los_probe(gt, base, rvas, from, to, ignore_h)
}

/// First hit of the line `from` -> `to` (world, vehicles, peds, objects), skipping `ignore_h`.
pub fn los_probe(
    gt: &GameThread,
    base: u64,
    rvas: &vicelink_game::rva::RvaTable,
    from: [f32; 3],
    to: [f32; 3],
    ignore_h: vicelink_game::entity::ScriptHandle,
) -> Option<([f32; 3], Option<vicelink_game::entity::ScriptHandle>)> {
    use vicelink_game::natives::{self, Arg};
    #[repr(C, align(16))]
    struct Out([u32; 4]);
    let start = rvas.get("native.start_expensive_synchronous_shape_test_los_probe").unwrap_or(RVA_SYNC_LOS_PROBE_H);
    let id = natives::call(gt, base, start, &[Arg::Vec3(from), Arg::Vec3(to), Arg::I32(RAY_FLAGS), Arg::Handle(ignore_h), Arg::I32(7)])?[0] as i32;
    if id == 0 {
        return None;
    }
    let (mut hit, mut end, mut normal, mut ent) = (Out([0; 4]), Out([0; 4]), Out([0; 4]), Out([0; 4]));
    let res = rvas.get("native.get_shape_test_result").unwrap_or(RVA_SHAPE_TEST_RESULT_H);
    let ptr = |o: &mut Out| Arg::U64(o.0.as_mut_ptr() as u64);
    let status = natives::call(gt, base, res, &[Arg::I32(id), ptr(&mut hit), ptr(&mut end), ptr(&mut normal), ptr(&mut ent), Arg::Bool(false)])?[0] as u32;
    let p = [f32::from_bits(end.0[0]), f32::from_bits(end.0[1]), f32::from_bits(end.0[2])];
    if status != 2 || hit.0[0] == 0 || !p.iter().all(|v| v.is_finite()) || p == [0.0; 3] {
        return None;
    }
    let h = vicelink_game::entity::ScriptHandle([u64::from(ent.0[0]) | (u64::from(ent.0[1]) << 32), u64::from(ent.0[2]) | (u64::from(ent.0[3]) << 32)]);
    Some((p, h.is_valid().then_some(h)))
}

/// Whether a ray hit at `hit` (entity `hit_h`) is on the body of a player standing at `pelvis`
/// whose copy has handle `copy_h`: the same entity, or a point inside the body's column.
pub fn ray_hit_is_body(hit: [f32; 3], hit_h: Option<vicelink_game::entity::ScriptHandle>, pelvis: [f32; 3], copy_h: Option<vicelink_game::entity::ScriptHandle>) -> bool {
    if hit_h.is_some() && hit_h == copy_h {
        return true;
    }
    let dxy = ((hit[0] - pelvis[0]).powi(2) + (hit[1] - pelvis[1]).powi(2)).sqrt();
    dxy <= 0.45 && (-1.0..=0.9).contains(&(hit[2] - pelvis[2]))
}

/// Far point sent as the aim target when the line of sight hits no player.
pub const AIM_FAR_M: f32 = 50.0;

/// Where the local player aims (0.10.0): on the camera's line of sight, at the distance of the
/// player it passes (so copies point their gun and bullets at that player), otherwise
/// [`AIM_FAR_M`] ahead. Walls are not checked.
pub fn aim_point(cam_pos: [f32; 3], forward: [f32; 3], peers: &[(u16, [f32; 3])]) -> [f32; 3] {
    let along = pick_aimed(cam_pos, forward, peers)
        .and_then(|id| peers.iter().find(|p| p.0 == id))
        .map(|&(_, p)| {
            let d = [p[0] - cam_pos[0], p[1] - cam_pos[1], p[2] - cam_pos[2]];
            d[0] * forward[0] + d[1] * forward[1] + d[2] * forward[2]
        })
        .filter(|a| a.is_finite() && *a > 1.0)
        .unwrap_or(AIM_FAR_M);
    core::array::from_fn(|k| cam_pos[k] + forward[k] * along)
}

#[inline]
fn is_valid_world_pos(p: [f32; 3]) -> bool {
    p.iter().all(|v| v.is_finite() && v.abs() < 100_000.0)
}

/// Computes the 3D head-anchor position for a remote player's nameplate.
///
/// Uses `live_pos` (and `live_up` when seated in a tilted vehicle) if valid,
/// falling back to `fallback_pos` when no live copy ped transform is readable.
pub fn compute_head_anchor(
    live_pos: Option<[f32; 3]>,
    live_up: Option<[f32; 3]>,
    fallback_pos: [f32; 3],
    in_vehicle: bool,
    crouched: bool,
    dead: bool,
) -> Option<[f32; 3]> {
    let valid_live = live_pos.filter(|&p| {
        is_valid_world_pos(p)
            && !(p[0] == 0.0
                && p[1] == 0.0
                && p[2] == 0.0
                && (fallback_pos[0] != 0.0 || fallback_pos[1] != 0.0 || fallback_pos[2] != 0.0))
    });
    let base = valid_live.or_else(|| is_valid_world_pos(fallback_pos).then_some(fallback_pos))?;
    let height_m = if dead {
        HEAD_OFFSET_DEAD_M
    } else if crouched {
        HEAD_OFFSET_CROUCHED_M
    } else if in_vehicle {
        HEAD_OFFSET_VEHICLE_M
    } else {
        HEAD_OFFSET_STANDING_M
    };

    if in_vehicle
        && !dead
        && let Some(u) = live_up
        && u.iter().all(|v| v.is_finite())
    {
        let ulen = (u[0] * u[0] + u[1] * u[1] + u[2] * u[2]).sqrt();
        if (0.5..=1.5).contains(&ulen) && u[2] / ulen > 0.5 {
            return Some([
                base[0] + (u[0] / ulen) * height_m,
                base[1] + (u[1] / ulen) * height_m,
                base[2] + (u[2] / ulen) * height_m,
            ]);
        }
    }
    Some([base[0], base[1], base[2] + height_m])
}

/// Projects a batch of remote player nameplate candidates through `cam` for a
/// viewport of `(viewport_w, viewport_h)`, returning closest-first visible entries
/// capped at [`MAX_NAMEPLATES`].
pub fn build_visible_nameplates(
    cam: &CameraFrame,
    viewport_w: u32,
    viewport_h: u32,
    peers: &[(u16, &str, [f32; 3])],
) -> Vec<NameplateEntry> {
    // Co-op: a story cutscene shows the story's people only, without our labels.
    if peers.is_empty() || viewport_w == 0 || viewport_h == 0 || crate::coop::in_cutscene() {
        return Vec::new();
    }
    let aspect = (viewport_w as f32 / viewport_h as f32).max(0.1);
    let mut out = Vec::with_capacity(peers.len().min(MAX_NAMEPLATES));

    for &(_player_id, raw_name, head_world) in peers {
        // Team Deathmatch: no name tags on enemies (they would show through walls).
        if crate::tdm::is_enemy(_player_id) {
            continue;
        }
        let label = if crate::coop::player_paused(_player_id) {
            truncate_nameplate_label(&format!("{raw_name} (paused)"))
        } else {
            truncate_nameplate_label(raw_name)
        };
        if label.is_empty() {
            continue;
        }
        let Some(proj) = project_point_aspect_independent(head_world, cam, NAMEPLATE_MAX_DIST_M)
        else {
            continue;
        };
        let ndc_x = proj.x_by_aspect / aspect;
        if !ndc_x.is_finite() || ndc_x.abs() > 1.0 {
            continue;
        }
        let waypoint = _player_id == WAYPOINT_PLATE_ID;
        let player = _player_id != 0 && !waypoint;
        // Health and armour only mean something with PvP on (players' own Health events).
        let pvp = player && crate::sync::combat::pvp_with(_player_id);
        let health_pct = pvp.then(|| crate::sync::combat::remote_health_pct(_player_id)).flatten();
        let armor_pct = pvp.then(|| crate::sync::combat::remote_armor_pct(_player_id)).flatten();
        out.push(NameplateEntry {
            label,
            x_by_aspect: proj.x_by_aspect,
            ndc_y: proj.ndc_y,
            dist_m: proj.dist_m,
            health_pct,
            friend: player && crate::friends::is_friend_player(_player_id),
            armor_pct,
            player_id: if player { crate::player_ids::shown(_player_id) } else { 0 },
            waypoint,
            player,
            mate: player && crate::tdm::is_mate(_player_id),
            avatar_key: if player { crate::avatars::key_for(_player_id) } else { None },
        });
    }

    out.sort_by(|a, b| a.dist_m.total_cmp(&b.dist_m));
    out.truncate(MAX_NAMEPLATES);
    out
}

// ---------------------------------------------------------------------------
// Pure Blip Lifecycle Bookkeeping (entity-preferred with far-player coords fallback)
// ---------------------------------------------------------------------------

/// Current backing mode for one remote player's map/radar blip.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BlipKind {
    Entity(u64),
    Coords([f32; 3]),
}

/// Snapshot of one remote player's marker inputs on the current tick.
#[derive(Clone, Copy, Debug)]
pub struct BlipTarget<'a> {
    pub player_id: u16,
    pub name: &'a str,
    /// Live copy ped pointer (`0` when far / not yet spawned).
    pub live_ped: u64,
    /// Best known world position (live ped position if readable, else `PlayerState.pos`).
    pub pos: [f32; 3],
}

/// Minimal engine operation planned by [`BlipBook::plan`].
#[derive(Clone, Debug, PartialEq)]
pub enum BlipOp {
    Remove {
        player_id: u16,
        reason: &'static str,
    },
    CreateEntity {
        player_id: u16,
        ped: u64,
        name: String,
    },
    CreateCoords {
        player_id: u16,
        pos: [f32; 3],
        name: String,
    },
    MoveCoords {
        player_id: u16,
        pos: [f32; 3],
    },
    SetName {
        player_id: u16,
        name: String,
    },
}

#[derive(Clone, Debug)]
struct BlipBookEntry {
    player_id: u16,
    kind: Option<BlipKind>,
    name: String,
    failed_entity_ped: u64,
    retry_after_tick: u64,
}

/// Pure, unit-testable state machine tracking one map/radar blip per remote player.
///
/// Prefers an entity-attached blip on the player's live copy ped; falls back to
/// a coords blip at their last known position when no copy exists (far players
/// or entity-blip failure), upgrades back to an entity blip once the copy spawns,
/// moves coords blips beyond [`COORDS_MOVE_THRESHOLD_M`], and removes blips when
/// players leave or blips are disabled.
#[derive(Clone, Debug, Default)]
pub struct BlipBook {
    entries: Vec<BlipBookEntry>,
}

impl BlipBook {
    pub const fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    pub fn active_count(&self) -> usize {
        self.entries.iter().filter(|e| e.kind.is_some()).count()
    }

    pub fn tracked_kind(&self, player_id: u16) -> Option<BlipKind> {
        self.entries
            .iter()
            .find(|e| e.player_id == player_id)
            .and_then(|e| e.kind)
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Computes the minimal list of blip operations to reconcile `targets` on `tick`.
    pub fn plan(
        &mut self,
        enabled: bool,
        caps: BlipCapabilities,
        tick: u64,
        targets: &[BlipTarget<'_>],
    ) -> Vec<BlipOp> {
        let mut ops = Vec::new();
        if !enabled || !caps.any_create() {
            let reason = if !enabled {
                "blips disabled"
            } else {
                "blip RVAs unavailable"
            };
            for e in &self.entries {
                if e.kind.is_some() {
                    ops.push(BlipOp::Remove {
                        player_id: e.player_id,
                        reason,
                    });
                }
            }
            return ops;
        }

        // 1. Remove blips for players who left or timed out.
        let mut gone_ids = Vec::new();
        for e in &self.entries {
            if !targets.iter().any(|t| t.player_id == e.player_id) {
                if e.kind.is_some() {
                    ops.push(BlipOp::Remove {
                        player_id: e.player_id,
                        reason: "player left",
                    });
                }
                gone_ids.push(e.player_id);
            }
        }
        if !gone_ids.is_empty() {
            self.entries.retain(|e| !gone_ids.contains(&e.player_id));
        }

        // 2. Reconcile each active remote player.
        for t in targets {
            let idx = match self.entries.iter().position(|e| e.player_id == t.player_id) {
                Some(i) => i,
                None => {
                    self.entries.push(BlipBookEntry {
                        player_id: t.player_id,
                        kind: None,
                        name: String::new(),
                        failed_entity_ped: 0,
                        retry_after_tick: 0,
                    });
                    self.entries.len() - 1
                }
            };
            let e = &mut self.entries[idx];
            let ped_valid = (t.live_ped as usize) >= USER_MIN_ADDR;
            let can_try_entity = caps.can_entity && ped_valid && e.failed_entity_ped != t.live_ped;
            let pos_valid = is_valid_world_pos(t.pos);

            match e.kind {
                Some(BlipKind::Entity(old_ped)) => {
                    if ped_valid && old_ped == t.live_ped {
                        if caps.can_text && e.name != t.name {
                            ops.push(BlipOp::SetName {
                                player_id: t.player_id,
                                name: t.name.to_owned(),
                            });
                        }
                    } else {
                        ops.push(BlipOp::Remove {
                            player_id: t.player_id,
                            reason: if ped_valid {
                                "copy ped replaced"
                            } else {
                                "copy ped despawned"
                            },
                        });
                        if can_try_entity {
                            ops.push(BlipOp::CreateEntity {
                                player_id: t.player_id,
                                ped: t.live_ped,
                                name: t.name.to_owned(),
                            });
                        } else if caps.can_coords && pos_valid {
                            ops.push(BlipOp::CreateCoords {
                                player_id: t.player_id,
                                pos: t.pos,
                                name: t.name.to_owned(),
                            });
                        }
                    }
                }
                Some(BlipKind::Coords(last_pos)) => {
                    if can_try_entity {
                        ops.push(BlipOp::Remove {
                            player_id: t.player_id,
                            reason: "upgrading to entity blip",
                        });
                        ops.push(BlipOp::CreateEntity {
                            player_id: t.player_id,
                            ped: t.live_ped,
                            name: t.name.to_owned(),
                        });
                    } else {
                        if caps.can_move
                            && pos_valid
                            && dist_3d(last_pos, t.pos) >= COORDS_MOVE_THRESHOLD_M
                        {
                            ops.push(BlipOp::MoveCoords {
                                player_id: t.player_id,
                                pos: t.pos,
                            });
                        }
                        if caps.can_text && e.name != t.name {
                            ops.push(BlipOp::SetName {
                                player_id: t.player_id,
                                name: t.name.to_owned(),
                            });
                        }
                    }
                }
                None => {
                    if tick < e.retry_after_tick {
                        continue;
                    }
                    if can_try_entity {
                        ops.push(BlipOp::CreateEntity {
                            player_id: t.player_id,
                            ped: t.live_ped,
                            name: t.name.to_owned(),
                        });
                    } else if caps.can_coords && pos_valid {
                        ops.push(BlipOp::CreateCoords {
                            player_id: t.player_id,
                            pos: t.pos,
                            name: t.name.to_owned(),
                        });
                    }
                }
            }
        }

        ops
    }

    pub fn note_created_entity(&mut self, player_id: u16, ped: u64, name: &str) {
        if let Some(e) = self.entries.iter_mut().find(|e| e.player_id == player_id) {
            e.kind = Some(BlipKind::Entity(ped));
            e.name.clear();
            e.name.push_str(name);
            e.failed_entity_ped = 0;
            e.retry_after_tick = 0;
        }
    }

    pub fn note_created_coords(&mut self, player_id: u16, pos: [f32; 3], name: &str) {
        if let Some(e) = self.entries.iter_mut().find(|e| e.player_id == player_id) {
            e.kind = Some(BlipKind::Coords(pos));
            e.name.clear();
            e.name.push_str(name);
            e.retry_after_tick = 0;
        }
    }

    pub fn note_entity_failed(&mut self, player_id: u16, ped: u64, tick: u64) {
        if let Some(e) = self.entries.iter_mut().find(|e| e.player_id == player_id) {
            e.kind = None;
            e.failed_entity_ped = ped;
            // Allow immediate coords fallback on the next tick.
            e.retry_after_tick = tick;
        }
    }

    pub fn note_coords_failed(&mut self, player_id: u16, tick: u64) {
        if let Some(e) = self.entries.iter_mut().find(|e| e.player_id == player_id) {
            e.kind = None;
            e.retry_after_tick = tick.saturating_add(BLIP_RETRY_COOLDOWN_TICKS);
        }
    }

    pub fn note_moved_coords(&mut self, player_id: u16, pos: [f32; 3]) {
        if let Some(e) = self.entries.iter_mut().find(|e| e.player_id == player_id)
            && matches!(e.kind, Some(BlipKind::Coords(_)))
        {
            e.kind = Some(BlipKind::Coords(pos));
        }
    }

    pub fn note_named(&mut self, player_id: u16, name: &str) {
        if let Some(e) = self.entries.iter_mut().find(|e| e.player_id == player_id) {
            e.name.clear();
            e.name.push_str(name);
        }
    }

    pub fn note_removed(&mut self, player_id: u16) {
        if let Some(e) = self.entries.iter_mut().find(|e| e.player_id == player_id) {
            e.kind = None;
            e.name.clear();
        }
    }

    pub fn note_vanished(&mut self, player_id: u16, tick: u64) {
        if let Some(e) = self.entries.iter_mut().find(|e| e.player_id == player_id) {
            e.kind = None;
            e.name.clear();
            e.retry_after_tick = tick;
        }
    }
}

// ---------------------------------------------------------------------------
// Live Game-Thread MarkersModule
// ---------------------------------------------------------------------------

struct LiveMarkerBlip {
    player_id: u16,
    name: String,
    blip: OwnedBlip,
    /// Drawn with the friend style; recreated when the player's friend status changes.
    friend: bool,
    /// The colour it was made with; recreated when it should change (a Team Deathmatch team).
    color: u32,
}

/// The colour `player`'s blip should have: their team's in a Team Deathmatch, else their own.
fn blip_color_for(player: u16) -> u32 {
    crate::tdm::blip_color(player).unwrap_or_else(|| peer_color_hash(player))
}

/// Map style for friends: the game's own companion marker, so friends stand out from other players.
fn friend_blip_style() -> u32 {
    vicelink_game::ped::pose::joaat_lower_const(b"blip_style_companion")
}
/// Friends' markers are drawn this much larger.
const FRIEND_BLIP_SCALE: f32 = 1.25;

/// Built-in `markers` [`SyncModule`] managing map-wide player blips and simple nameplates.
pub struct MarkersModule {
    /// Our map waypoint (0.19.0, a floating marker with its distance) and when it was read.
    waypoint: Option<[f32; 3]>,
    waypoint_read: Option<std::time::Instant>,
    logger: Option<LogHandle>,
    session_active: bool,
    local_player_id: u16,
    frame: u64,
    roster_names: HashMap<u16, String>,
    pools: WorldPools,

    book: BlipBook,
    live_blips: Vec<LiveMarkerBlip>,
    deferred_destroys: Vec<OwnedBlip>,
    primary_style_failed: bool,
    published_any_nameplates: bool,

    // Per-session once-only logging guards.
    logged_blip_created: HashSet<u16>,
    logged_blip_failed: HashSet<u16>,
    logged_missing_blip_rvas: bool,
    logged_missing_text_rvas: bool,
    logged_cam_fail: bool,

    // Cached game-thread identity so `on_session_end` can destroy blips immediately on MainTick.
    game_thread_id: Option<ThreadId>,
    cached_title_base: u64,
    cached_rvas: Option<RvaTable>,

    /// Line of sight to the aimed player: (player, when checked, clear). Rechecked 5 times a second.
    aim_los: Option<(u16, std::time::Instant, bool)>,
    /// Last logged line-of-sight result (logged only on a change, for in-game checks).
    aim_los_logged: Option<(u16, bool)>,
    /// Races (0.24.0): the map marker on the next checkpoint (or our grid spot) and where it is.
    race_blip: Option<(OwnedBlip, [f32; 3])>,
    race_blip_failed: bool,
}

impl MarkersModule {
    pub fn new(logger: Option<LogHandle>) -> Self {
        Self {
            logger,
            session_active: false,
            local_player_id: 0,
            frame: 0,
            roster_names: HashMap::new(),
            pools: WorldPools::new(),
            book: BlipBook::new(),
            live_blips: Vec::new(),
            deferred_destroys: Vec::new(),
            primary_style_failed: false,
            published_any_nameplates: false,
            waypoint: None,
            waypoint_read: None,
            race_blip: None,
            race_blip_failed: false,
            logged_blip_created: HashSet::new(),
            logged_blip_failed: HashSet::new(),
            logged_missing_blip_rvas: false,
            logged_missing_text_rvas: false,
            logged_cam_fail: false,
            game_thread_id: None,
            cached_title_base: 0,
            cached_rvas: None,
            aim_los: None,
            aim_los_logged: None,
        }
    }

    #[inline]
    pub fn live_blip_count(&self) -> usize {
        self.live_blips.len()
    }

    fn log_info(&self, ctx_logger: Option<&LogHandle>, msg: impl Into<String>) {
        if let Some(log) = ctx_logger.or(self.logger.as_ref()) {
            log.info(msg);
        }
    }

    fn log_warn(&self, ctx_logger: Option<&LogHandle>, msg: impl Into<String>) {
        if let Some(log) = ctx_logger.or(self.logger.as_ref()) {
            log.warn(msg);
        }
    }

    fn resolve_player_name(&self, player_id: u16, session_roster: &[RosterPlayer]) -> String {
        if let Some(n) = self.roster_names.get(&player_id)
            && !n.trim().is_empty()
        {
            return n.clone();
        }
        if let Some(p) = session_roster.iter().find(|p| p.id == player_id)
            && !p.name.trim().is_empty()
        {
            return p.name.clone();
        }
        format!("Player #{player_id}")
    }

    fn drain_deferred_destroys(&mut self, gt: &GameThread, base: u64, rvas: &RvaTable) {
        if self.deferred_destroys.is_empty() {
            return;
        }
        let items = std::mem::take(&mut self.deferred_destroys);
        for b in items {
            destroy_blip(gt, base, rvas, b);
        }
    }

    fn remove_live_blip(
        &mut self,
        gt: &GameThread,
        base: u64,
        rvas: &RvaTable,
        player_id: u16,
    ) {
        if let Some(idx) = self.live_blips.iter().position(|b| b.player_id == player_id) {
            let entry = self.live_blips.remove(idx);
            let handle = entry.blip.handle();
            with_world(|w| {
                w.marker_blips.remove(&handle);
            });
            destroy_blip(gt, base, rvas, entry.blip);
        }
        self.book.note_removed(player_id);
    }

    /// The position blips for the pause tick (entity blips follow a copy, which stands still
    /// while paused anyway).
    fn publish_pause_blips(&self) {
        let list: Vec<(u16, u32)> = self.live_blips.iter().filter(|b| !b.blip.is_entity()).map(|b| (b.player_id, b.blip.handle())).collect();
        let mut g = PAUSE_BLIPS.lock().unwrap_or_else(|e| e.into_inner());
        if *g != list {
            *g = list;
        }
    }

    /// One map marker on the next race checkpoint: made once, moved as the race goes on, gone
    /// when we finish or leave. One failed creation is logged and not tried again this session.
    fn step_race_blip(&mut self, gt: &GameThread, base: u64, rvas: &RvaTable) {
        let want = crate::race::marker();
        match (&self.race_blip, want) {
            (Some((b, at)), Some((pos, _))) if *at != pos => {
                let handle = b.handle();
                let moved = set_blip_coords(gt, base, rvas, handle, pos);
                if let Some((_, at)) = self.race_blip.as_mut() {
                    *at = pos;
                }
                if !moved {
                    self.log_info(None, format!("[markers] race checkpoint marker could not move to ({:.0}, {:.0})", pos[0], pos[1]));
                }
            }
            (Some(_), None) => {
                if let Some((b, _)) = self.race_blip.take() {
                    with_world(|w| {
                        w.marker_blips.remove(&b.handle());
                    });
                    destroy_blip(gt, base, rvas, b);
                    self.log_info(None, "[markers] race checkpoint marker removed");
                }
            }
            (None, Some((pos, label))) if !self.race_blip_failed => {
                let style = if rvas.blip_style_coop_player != 0 { rvas.blip_style_coop_player as u32 } else { rvas.blip_style_coop_fallback as u32 };
                match create_coords_blip(gt, base, rvas, pos, style) {
                    Some(b) => {
                        let handle = b.handle();
                        with_world(|w| {
                            w.marker_blips.insert(handle);
                        });
                        let _ = set_blip_text(gt, base, rvas, handle, "Race checkpoint");
                        let _ = set_blip_color(gt, base, rvas, &b, vicelink_game::blips::PEER_BLIP_COLOR_HASHES[2]);
                        self.log_info(None, format!("[markers] race checkpoint marker made at ({:.0}, {:.0}) for '{label}'", pos[0], pos[1]));
                        self.race_blip = Some((b, pos));
                    }
                    None => {
                        self.race_blip_failed = true;
                        self.log_info(None, "[markers] race checkpoint marker could not be made: the on-screen pin still shows the way");
                    }
                }
            }
            _ => {}
        }
    }

    fn destroy_all_blips_on_game_thread(&mut self, gt: &GameThread, base: u64, rvas: &RvaTable) {
        self.drain_deferred_destroys(gt, base, rvas);
        let live = std::mem::take(&mut self.live_blips);
        if let Some((b, _)) = self.race_blip.take() {
            destroy_blip(gt, base, rvas, b);
        }
        PAUSE_BLIPS.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.book.clear();
        with_world(|w| w.marker_blips.clear());
        for entry in live {
            destroy_blip(gt, base, rvas, entry.blip);
        }
    }

    fn step_blips(
        &mut self,
        gt: &GameThread,
        base: u64,
        rvas: &RvaTable,
        targets: &[BlipTarget<'_>],
        ctx_logger: Option<&LogHandle>,
    ) {
        let enabled = player_blips_enabled();
        let caps = BlipCapabilities::from_rvas(rvas);

        if enabled && !caps.any_create() {
            if !self.logged_missing_blip_rvas {
                self.logged_missing_blip_rvas = true;
                let reason =
                    BlipCapabilities::missing_core_reason(rvas).unwrap_or("missing blip RVAs");
                self.log_warn(
                    ctx_logger,
                    format!("[markers] player blips unavailable: {reason}"),
                );
            }
        } else if enabled && !caps.can_text && !self.logged_missing_text_rvas {
            self.logged_missing_text_rvas = true;
            self.log_info(
                ctx_logger,
                "[markers] blip_text_* RVAs missing: player blips will render without name labels",
            );
        }

        // Periodic health check against `g_BlipManager`: recreate if the engine deleted a blip.
        if enabled && caps.any_create() && self.frame % BLIP_HEALTH_CHECK_INTERVAL_TICKS == 0 {
            let mut vanished = Vec::new();
            let mut i = 0;
            while i < self.live_blips.len() {
                let h = self.live_blips[i].blip.handle();
                let friend_changed = self.live_blips[i].friend != crate::friends::is_friend_player(self.live_blips[i].player_id)
                    || self.live_blips[i].color != blip_color_for(self.live_blips[i].player_id);
                if friend_changed || !is_blip_live(gt, base, rvas, h) {
                    vanished.push(self.live_blips.remove(i));
                } else {
                    i += 1;
                }
            }
            for entry in vanished {
                let h = entry.blip.handle();
                with_world(|w| {
                    w.marker_blips.remove(&h);
                });
                destroy_vanished_blip(gt, base, rvas, entry.blip);
                self.book.note_vanished(entry.player_id, self.frame);
            }
        }

        let ops = self.book.plan(enabled, caps, self.frame, targets);
        if ops.is_empty() {
            return;
        }

        let primary_style = rvas.blip_style_coop_player as u32;
        let fallback_style = rvas.blip_style_coop_fallback as u32;
        let pick_styles = |primary_failed: bool, friend: bool| -> (u32, u32) {
            let normal = if !primary_failed && primary_style != 0 { primary_style } else { fallback_style };
            if friend {
                (friend_blip_style(), normal)
            } else if !primary_failed && primary_style != 0 {
                (primary_style, fallback_style)
            } else {
                (fallback_style, 0)
            }
        };

        for op in ops {
            match op {
                BlipOp::Remove { player_id, .. } => {
                    self.remove_live_blip(gt, base, rvas, player_id);
                }
                BlipOp::CreateEntity {
                    player_id,
                    ped,
                    name,
                } => {
                    let friend = crate::friends::is_friend_player(player_id);
                    let (first, second) = pick_styles(self.primary_style_failed, friend);
                    let mut used_style = first;
                    let mut created = create_entity_blip(gt, base, rvas, ped, first);
                    if created.is_none() && second != 0 && second != first {
                        self.primary_style_failed |= !friend;
                        used_style = second;
                        created = create_entity_blip(gt, base, rvas, ped, second);
                    }
                    if let Some(blip) = created {
                        let handle = blip.handle();
                        if caps.can_text {
                            set_blip_text(gt, base, rvas, handle, &name);
                        }
                        let color = blip_color_for(player_id);
                        let colored = if caps.can_color {
                            set_blip_color(gt, base, rvas, &blip, color)
                        } else {
                            false
                        };
                        let _ = ensure_blip_long_range(gt, base, rvas, handle);
                        with_world(|w| {
                            w.marker_blips.insert(handle);
                        });
                        if friend && used_style == first {
                            let _ = set_blip_scale(gt, base, rvas, handle, FRIEND_BLIP_SCALE);
                        }
                        self.live_blips.push(LiveMarkerBlip {
                            player_id,
                            name: name.clone(),
                            blip,
                            friend,
                            color,
                        });
                        self.book.note_created_entity(player_id, ped, &name);
                        if self.logged_blip_created.insert(player_id) {
                            self.log_info(
                                ctx_logger,
                                format!(
                                    "[markers] created entity blip {handle:#x} (style={used_style:#x}, friend={friend}, color={:#x}) for '{name}' (#{player_id})",
                                    if colored { color } else { 0 }
                                ),
                            );
                        }
                    } else {
                        self.book.note_entity_failed(player_id, ped, self.frame);
                        if self.logged_blip_failed.insert(player_id) {
                            self.log_warn(
                                ctx_logger,
                                format!(
                                    "[markers] entity blip create failed for '{name}' (#{player_id}, style={used_style:#x}); falling back to coords blip"
                                ),
                            );
                        }
                    }
                }
                BlipOp::CreateCoords {
                    player_id,
                    pos,
                    name,
                } => {
                    let friend = crate::friends::is_friend_player(player_id);
                    let (first, second) = pick_styles(self.primary_style_failed, friend);
                    let mut used_style = first;
                    let mut created = create_coords_blip(gt, base, rvas, pos, first);
                    if created.is_none() && second != 0 && second != first {
                        self.primary_style_failed |= !friend;
                        used_style = second;
                        created = create_coords_blip(gt, base, rvas, pos, second);
                    }
                    if let Some(blip) = created {
                        let handle = blip.handle();
                        if caps.can_text {
                            set_blip_text(gt, base, rvas, handle, &name);
                        }
                        let color = blip_color_for(player_id);
                        let colored = if caps.can_color {
                            set_blip_color(gt, base, rvas, &blip, color)
                        } else {
                            false
                        };
                        let _ = ensure_blip_long_range(gt, base, rvas, handle);
                        with_world(|w| {
                            w.marker_blips.insert(handle);
                        });
                        if friend && used_style == first {
                            let _ = set_blip_scale(gt, base, rvas, handle, FRIEND_BLIP_SCALE);
                        }
                        self.live_blips.push(LiveMarkerBlip {
                            player_id,
                            name: name.clone(),
                            blip,
                            friend,
                            color,
                        });
                        self.book.note_created_coords(player_id, pos, &name);
                        if self.logged_blip_created.insert(player_id) {
                            self.log_info(
                                ctx_logger,
                                format!(
                                    "[markers] created coords blip {handle:#x} (style={used_style:#x}, friend={friend}, color={:#x}) for '{name}' (#{player_id})",
                                    if colored { color } else { 0 }
                                ),
                            );
                        }
                    } else {
                        self.book.note_coords_failed(player_id, self.frame);
                        if self.logged_blip_failed.insert(player_id) {
                            self.log_warn(
                                ctx_logger,
                                format!(
                                    "[markers] coords blip create failed for '{name}' (#{player_id}, style={used_style:#x})"
                                ),
                            );
                        }
                    }
                }
                BlipOp::MoveCoords { player_id, pos } => {
                    if let Some(entry) = self
                        .live_blips
                        .iter()
                        .find(|b| b.player_id == player_id && !b.blip.is_entity())
                    {
                        let _ = set_blip_coords(gt, base, rvas, entry.blip.handle(), pos);
                        self.book.note_moved_coords(player_id, pos);
                    }
                }
                BlipOp::SetName { player_id, name } => {
                    if let Some(entry) = self
                        .live_blips
                        .iter_mut()
                        .find(|b| b.player_id == player_id)
                    {
                        set_blip_text(gt, base, rvas, entry.blip.handle(), &name);
                        entry.name = name.clone();
                        self.book.note_named(player_id, &name);
                    }
                }
            }
        }
    }
}

impl MarkersModule {
    /// Whether nothing solid stands between our ped and player `id`'s copy. When it can't be
    /// checked (no handle yet, call failed) it says yes, so the hint never vanishes for no reason.
    fn clear_line_to(&mut self, gt: &GameThread, ctx: &TickCtx<'_>, id: u16) -> bool {
        use vicelink_game::natives::{self, Arg, rva};
        let now = std::time::Instant::now();
        if let Some((cid, at, clear)) = self.aim_los
            && cid == id
            && now.saturating_duration_since(at) < std::time::Duration::from_millis(200)
        {
            return clear;
        }
        let theirs = with_world(|w| {
            let e = w.player_copies.get(&id)?.entity;
            w.player_copy_handles.get(&id).filter(|(pe, _)| *pe == e && e != 0).map(|(_, h)| *h)
        });
        let mine = (ctx.rvas.local_player_ped != 0)
            .then(|| veh_read::<u64>((ctx.title_base + ctx.rvas.local_player_ped) as usize))
            .flatten()
            .filter(|&p| (p as usize) >= USER_MIN_ADDR)
            .and_then(|p| vicelink_game::entity::get_script_handle(gt, ctx.title_base, ctx.rvas, p));
        let checked = match (mine, theirs) {
            (Some(me), Some(them)) => {
                let r = ctx.rvas.get("native.has_entity_clear_los_to_entity").unwrap_or(rva::HAS_ENTITY_CLEAR_LOS_TO_ENTITY);
                natives::call(gt, ctx.title_base, r, &[Arg::Handle(me), Arg::Handle(them), Arg::Bool(false), Arg::Bool(false)]).map(natives::ret_bool)
            }
            _ => None,
        };
        let clear = checked.unwrap_or(true);
        if self.aim_los_logged != Some((id, clear)) {
            self.aim_los_logged = Some((id, clear));
            if let Some(l) = ctx.logger {
                let how = if checked.is_some() { "game check" } else { "not checkable, allowed" };
                l.info(format!("[aim] line of sight to player id={id}: {} ({how})", if clear { "clear" } else { "blocked" }));
            }
        }
        self.aim_los = Some((id, now, clear));
        clear
    }
}

impl Drop for MarkersModule {
    fn drop(&mut self) {
        if self.published_any_nameplates {
            clear_nameplates();
            self.published_any_nameplates = false;
        }
    }
}

fn is_game_paused(base: u64, rvas: &RvaTable) -> bool {
    if (base as usize) < USER_MIN_ADDR || rvas.g_is_game_paused == 0 {
        return false;
    }
    let Some(addr) = base.checked_add(rvas.g_is_game_paused) else {
        return false;
    };
    veh_read::<u8>(addr as usize).is_some_and(|v| v != 0)
}

impl SyncModule for MarkersModule {
    fn name(&self) -> &'static str {
        "markers"
    }

    fn attach_logger(&mut self, logger: LogHandle) {
        self.logger = Some(logger);
    }

    fn on_session_start(&mut self, info: &SessionStartInfo) {
        self.session_active = true;
        self.local_player_id = info.local_player_id;
        self.frame = 0;
        self.roster_names.clear();
        self.primary_style_failed = false;
        self.logged_blip_created.clear();
        self.logged_blip_failed.clear();
        self.logged_missing_blip_rvas = false;
        self.logged_missing_text_rvas = false;
        self.logged_cam_fail = false;
        if self.published_any_nameplates {
            clear_nameplates();
            self.published_any_nameplates = false;
        }
        with_world(|w| w.marker_blips.clear());
    }

    fn on_session_end(&mut self, _reason: &str) {
        clear_pause_blips();
        self.session_active = false;
        self.local_player_id = 0;
        self.roster_names.clear();

        if self.published_any_nameplates {
            clear_nameplates();
            self.published_any_nameplates = false;
        }
        AIMED.store(0, Ordering::Release);

        let on_game_thread = self.game_thread_id == Some(std::thread::current().id())
            && self.cached_title_base != 0;
        if on_game_thread
            && let Some(rvas) = self.cached_rvas.clone()
        {
            let base = self.cached_title_base;
            // SAFETY: `self.game_thread_id` was recorded inside `on_tick` while holding
            // `ctx.game: Some(&GameThread)` and matches the current thread.
            let gt = unsafe { GameThread::assert_current_thread() };
            self.destroy_all_blips_on_game_thread(&gt, base, &rvas);
        } else {
            // Never call game natives off-thread: defer any live blip teardown to the next game tick.
            let live = std::mem::take(&mut self.live_blips);
            self.deferred_destroys
                .extend(live.into_iter().map(|e| e.blip));
            self.deferred_destroys.extend(self.race_blip.take().map(|(b, _)| b));
            self.book.clear();
            with_world(|w| w.marker_blips.clear());
        }
    }

    fn on_roster_change(&mut self, change: &RosterChange, roster: &[RosterPlayer]) {
        for p in roster {
            if p.id != 0 {
                self.roster_names.insert(p.id, p.name.clone());
            }
        }
        match change {
            RosterChange::Joined { player_id, name } => {
                if *player_id != 0 {
                    self.roster_names.insert(*player_id, name.clone());
                }
            }
            RosterChange::Left { player_id, .. } => {
                self.roster_names.remove(player_id);
            }
            // The blip goes with the position (the players module drops it) and comes back with it.
            RosterChange::Hidden { .. } | RosterChange::Shown { .. } => {}
            RosterChange::Synced => {}
        }
    }

    fn on_tick(&mut self, ctx: &mut TickCtx<'_>) {
        if !self.session_active {
            return;
        }
        self.frame = self.frame.saturating_add(1);

        if ctx.game.is_some() && ctx.title_base != 0 {
            self.game_thread_id = Some(std::thread::current().id());
            if self.cached_title_base != ctx.title_base || self.cached_rvas.is_none() {
                self.cached_title_base = ctx.title_base;
                self.cached_rvas = Some(ctx.rvas.clone());
            }
        }

        if let Some(gt) = ctx.game
            && ctx.title_base != 0
        {
            self.drain_deferred_destroys(gt, ctx.title_base, ctx.rvas);
            self.step_race_blip(gt, ctx.title_base, ctx.rvas);
        }

        // Snapshot remote players from `SyncWorld` (written by `players` earlier this frame).
        let local_id = self.local_player_id;
        let remotes: Vec<(u16, u64, Option<RemotePlayerPos>)> = with_world(|w| {
            let mut ids: Vec<u16> = w
                .player_copies
                .keys()
                .chain(w.player_positions.keys())
                .copied()
                .filter(|&id| id != 0 && id != local_id)
                .collect();
            ids.sort_unstable();
            ids.dedup();
            ids.into_iter()
                .map(|id| {
                    let ent = w.player_copies.get(&id).map_or(0, |c| c.entity);
                    let pos = w.player_positions.get(&id).copied();
                    (id, ent, pos)
                })
                .collect()
        });

        // Fast ~0-cost path when no remote players are present.
        if remotes.is_empty() {
            AIMED.store(0, Ordering::Release);
            if !self.live_blips.is_empty()
                && let Some(gt) = ctx.game
                && ctx.title_base != 0
            {
                self.step_blips(gt, ctx.title_base, ctx.rvas, &[], ctx.logger);
            }
            self.publish_pause_blips();
            if self.published_any_nameplates {
                clear_nameplates();
                self.published_any_nameplates = false;
            }
            return;
        }

        let Some(gt) = ctx.game else {
            return;
        };
        if ctx.title_base == 0 {
            return;
        }

        self.pools.refresh_frame(ctx.title_base, ctx.rvas);
        let ped_slab = self.pools.peds.as_ref().map(|p| &p.slab);

        struct ResolvedPeer {
            player_id: u16,
            name: String,
            live_ped: u64,
            blip_pos: [f32; 3],
            head_pos: Option<[f32; 3]>,
        }

        let mut resolved = Vec::with_capacity(remotes.len());
        for (player_id, copy_ent, state_pos) in remotes {
            let name = self.resolve_player_name(player_id, &ctx.session.roster);
            let live_ped = if (copy_ent as usize) >= USER_MIN_ADDR {
                copy_ent
            } else {
                0
            };

            let live_xf = if live_ped != 0 {
                match ped_slab {
                    Some(slab) => read_matrix_in_slab(slab, live_ped as usize, ctx.rvas)
                        .or_else(|| read_matrix_veh(live_ped as usize, ctx.rvas)),
                    None => read_matrix_veh(live_ped as usize, ctx.rvas),
                }
            } else {
                None
            };
            let live_pos = live_xf.map(|t| t.pos).or_else(|| {
                (live_ped != 0)
                    .then(|| read_position_veh(live_ped as usize, ctx.rvas))
                    .flatten()
            });
            let live_up = live_xf.map(|t| t.up);

            let (fallback_pos, in_vehicle, crouched, dead) = match state_pos {
                Some(p) => (p.pos, p.in_vehicle, p.crouched, p.dead),
                None => ([f32::NAN; 3], false, false, false),
            };
            let blip_pos = live_pos
                .filter(|&p| is_valid_world_pos(p))
                .unwrap_or(fallback_pos);
            let head_pos =
                compute_head_anchor(live_pos, live_up, fallback_pos, in_vehicle, crouched, dead);

            resolved.push(ResolvedPeer {
                player_id,
                name,
                live_ped,
                blip_pos,
                head_pos,
            });
        }

        // 1. Reconcile long-range player blips (entity-attached preferred, coords fallback for far peers).
        // Team Deathmatch: an enemy the server's rule hides gets no blip (0.25.0).
        let blip_now = std::time::Instant::now();
        let blip_targets: Vec<BlipTarget<'_>> = resolved
            .iter()
            .filter(|p| !crate::tdm::blip_hidden(p.player_id, blip_now))
            .map(|p| BlipTarget {
                player_id: p.player_id,
                name: p.name.as_str(),
                live_ped: p.live_ped,
                pos: p.blip_pos,
            })
            .collect();
        self.step_blips(gt, ctx.title_base, ctx.rvas, &blip_targets, ctx.logger);
        self.publish_pause_blips();

        // Who the crosshair is on (interact key), whatever the nameplate setting.
        let paused = is_game_paused(ctx.title_base, ctx.rvas);
        let cam = read_camera_frame(ctx.title_base, ctx.rvas);
        let aimed = match (&cam, paused) {
            (Some(c), false) => {
                let bodies: Vec<(u16, [f32; 3])> = resolved.iter().map(|p| (p.player_id, p.blip_pos)).collect();
                // 0.13.0: the near-the-line guess only picks a candidate; the game's own ray must
                // land on that body (0.12.0 showed the prompt whenever someone stood close by).
                pick_aimed(c.pos, c.forward, &bodies).filter(|&id| {
                    let Some(p) = resolved.iter().find(|p| p.player_id == id) else { return false };
                    let mine = (ctx.rvas.local_player_ped != 0)
                        .then(|| veh_read::<u64>((ctx.title_base + ctx.rvas.local_player_ped) as usize))
                        .flatten()
                        .filter(|&e| (e as usize) >= USER_MIN_ADDR);
                    let own_car = with_world(|w| w.local_vehicle_entity);
                    let Some(me) = mine else { return false };
                    let copy_h = with_world(|w| w.player_copy_handles.get(&id).filter(|(pe, _)| *pe == p.live_ped && pe != &0).map(|(_, h)| *h));
                    camera_ray_hit(gt, ctx.title_base, ctx.rvas, c.pos, c.forward, c.pos, if own_car != 0 { own_car } else { me }, AIM_MAX_M + 4.0)
                        .is_some_and(|(hit, hh)| ray_hit_is_body(hit, hh, p.blip_pos, copy_h))
                })
            }
            _ => None,
        };
        // Stereo voice: where each player is, left or right of the camera.
        if let Some(c) = &cam {
            crate::voice::set_pans(resolved.iter().map(|p| (p.player_id, crate::voice::pan_for(c.pos, c.forward, p.blip_pos))).collect());
        }
        // Not through walls: the game's own line-of-sight check from our ped to theirs.
        let aimed = aimed.filter(|&id| self.clear_line_to(gt, ctx, id));
        AIMED.store(aimed.unwrap_or(0), Ordering::Release);

        // 2. Project and publish simple floating nameplates once per frame.
        if !nameplates_enabled() || paused {
            if self.published_any_nameplates {
                clear_nameplates();
                self.published_any_nameplates = false;
            }
            return;
        }

        let Some(cam) = cam else {
            if !self.logged_cam_fail {
                self.logged_cam_fail = true;
                self.log_warn(
                    ctx.logger,
                    "[markers] nameplate projection skipped: unable to read valid camera matrix (cam_mat_base)",
                );
            }
            if self.published_any_nameplates {
                clear_nameplates();
                self.published_any_nameplates = false;
            }
            return;
        };

        let (vw, vh) = last_viewport_size();
        // Health shows as a bar under the name (see build_visible_nameplates).
        // Weapons lying on the ground (0.14.0) show like a name, with player id 0 (no bar).
        let drops = crate::economy::drop_labels(cam.pos);
        // Our waypoint (0.19.0): a marker in its direction with the real distance, read twice a second.
        if self.waypoint_read.is_none_or(|t| ctx.now.saturating_duration_since(t) >= std::time::Duration::from_millis(500)) {
            self.waypoint_read = Some(ctx.now);
            self.waypoint = crate::sync::sky_camera::read_waypoint(ctx, gt);
            *LAST_WAYPOINT.lock().unwrap_or_else(|e| e.into_inner()) = self.waypoint;
        }
        // A race (0.24.0): the next checkpoint (or our grid spot) takes the waypoint's place.
        let wp = match crate::race::marker() {
            Some((at, label)) => waypoint_marker(cam.pos, at).map(|(d, p)| (format!("{label}  ·  {d}"), p)),
            None => self.waypoint.and_then(|w| waypoint_marker(cam.pos, w)),
        };
        let candidates: Vec<(u16, &str, [f32; 3])> = resolved
            .iter()
            .filter_map(|p| p.head_pos.map(|h| (p.player_id, p.name.as_str(), h)))
            .chain(drops.iter().map(|(l, p)| (0, l.as_str(), *p)))
            .chain(wp.iter().map(|(l, p)| (WAYPOINT_PLATE_ID, l.as_str(), *p)))
            .collect();
        let visible = build_visible_nameplates(&cam, vw, vh, &candidates);
        if visible.is_empty() {
            if self.published_any_nameplates {
                clear_nameplates();
                self.published_any_nameplates = false;
            }
        } else {
            publish_nameplates(&visible);
            self.published_any_nameplates = true;
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn waypoint_marker_points_the_right_way_with_the_real_distance() {
        let (text, at) = super::waypoint_marker([0.0, 0.0, 10.0], [3000.0, 0.0, 0.0]).unwrap();
        assert_eq!(text, "3.0 km");
        assert!((at[0] - super::WAYPOINT_MARKER_M).abs() < 0.01 && at[1] == 0.0 && at[2] == 10.0, "{at:?}: level with us, in its direction");
        let (text, _) = super::waypoint_marker([0.0, 0.0, 0.0], [0.0, 50.0, 5.0]).unwrap();
        assert_eq!(text, "50 m");
        assert!(super::waypoint_marker([0.0; 3], [5.0, 5.0, 0.0]).is_none(), "we are there");
    }

    #[test]
    fn aim_point_is_on_the_player_looked_at_or_far_ahead() {
        let cam = [0.0, 0.0, 1.0];
        let fwd = [1.0, 0.0, 0.0];
        let p = super::aim_point(cam, fwd, &[(2, [12.0, 0.0, 1.0])]);
        assert!((p[0] - 12.0).abs() < 1e-3 && p[1].abs() < 1e-3, "{p:?}");
        let far = super::aim_point(cam, fwd, &[(2, [12.0, 9.0, 1.0])]);
        assert!((far[0] - super::AIM_FAR_M).abs() < 1e-3, "{far:?}");
    }

    use super::*;
    use crate::sync::modules;

    #[test]
    fn aim_picks_the_player_on_the_line_of_sight_not_the_closest() {
        let cam = [0.0, 0.0, 1.6];
        let fwd = [1.0, 0.0, 0.0];
        // 2 stands right next to us but off to the side; 3 is in the crosshair; 4 is behind 3.
        let peers = [(2, [1.5, 1.2, 1.0]), (3, [8.0, 0.2, 1.0]), (4, [12.0, 0.0, 1.0])];
        assert_eq!(pick_aimed(cam, fwd, &peers), Some(3));
        assert_eq!(pick_aimed(cam, fwd, &[(4, [12.0, 0.0, 1.0])]), Some(4));
        assert_eq!(pick_aimed(cam, fwd, &[(5, [30.0, 0.0, 1.0])]), None, "too far");
        assert_eq!(pick_aimed(cam, fwd, &[(6, [-5.0, 0.0, 1.0])]), None, "behind the camera");
        assert_eq!(pick_aimed(cam, fwd, &[(7, [8.0, 1.0, 1.0])]), None, "a metre off");
        assert_eq!(pick_aimed(cam, fwd, &[(8, [f32::NAN, 0.0, 1.0])]), None);
    }

    fn full_blip_caps() -> BlipCapabilities {
        BlipCapabilities {
            can_entity: true,
            can_coords: true,
            can_move: true,
            can_text: true,
            can_text_by_hash: true,
            can_color: true,
            can_sprite: true,
            can_scale: true,
        }
    }

    fn test_cam() -> CameraFrame {
        CameraFrame {
            pos: [0.0, 0.0, 0.0],
            right: [1.0, 0.0, 0.0],
            forward: [0.0, 1.0, 0.0],
            up: [0.0, 0.0, 1.0],
            vfov_deg: 60.0,
        }
    }

    #[test]
    fn markers_module_is_registered_after_players_and_before_mission_lock() {
        let mods = modules();
        let names: Vec<&str> = mods.iter().map(|m| m.name()).collect();
        let idx_players = names
            .iter()
            .position(|&n| n == "players")
            .expect("players registered");
        let idx_markers = names
            .iter()
            .position(|&n| n == "markers")
            .expect("markers registered");
        let idx_lock = names
            .iter()
            .position(|&n| n == "mission_lock")
            .expect("mission_lock registered");
        assert!(
            idx_players < idx_markers && idx_markers < idx_lock,
            "expected players < markers < mission_lock, got {names:?}"
        );
    }

    #[test]
    fn blip_book_handles_far_coords_upgrade_to_entity_move_rename_replace_and_leave() {
        let mut book = BlipBook::new();
        let caps = full_blip_caps();

        // 1. Far player without a live copy ped yet -> creates a coords blip immediately.
        let ops = book.plan(
            true,
            caps,
            1,
            &[BlipTarget {
                player_id: 2,
                name: "Lucia",
                live_ped: 0,
                pos: [500.0, 600.0, 10.0],
            }],
        );
        assert_eq!(
            ops,
            vec![BlipOp::CreateCoords {
                player_id: 2,
                pos: [500.0, 600.0, 10.0],
                name: "Lucia".into(),
            }]
        );
        book.note_created_coords(2, [500.0, 600.0, 10.0], "Lucia");
        assert_eq!(book.tracked_kind(2), Some(BlipKind::Coords([500.0, 600.0, 10.0])));

        // 2. Tiny jitter (< COORDS_MOVE_THRESHOLD_M) does NOT spam SET_BLIP_COORDS.
        let ops = book.plan(
            true,
            caps,
            2,
            &[BlipTarget {
                player_id: 2,
                name: "Lucia",
                live_ped: 0,
                pos: [500.2, 600.1, 10.0],
            }],
        );
        assert!(ops.is_empty());

        // 3. Far player moves 5 m -> MoveCoords emitted.
        let ops = book.plan(
            true,
            caps,
            3,
            &[BlipTarget {
                player_id: 2,
                name: "Lucia",
                live_ped: 0,
                pos: [505.0, 600.0, 10.0],
            }],
        );
        assert_eq!(
            ops,
            vec![BlipOp::MoveCoords {
                player_id: 2,
                pos: [505.0, 600.0, 10.0],
            }]
        );
        book.note_moved_coords(2, [505.0, 600.0, 10.0]);

        // 4. Copy ped streams in -> upgrades coords blip to entity-attached blip.
        let ops = book.plan(
            true,
            caps,
            4,
            &[BlipTarget {
                player_id: 2,
                name: "Lucia",
                live_ped: 0x2000_1111,
                pos: [505.0, 600.0, 10.0],
            }],
        );
        assert_eq!(
            ops,
            vec![
                BlipOp::Remove {
                    player_id: 2,
                    reason: "upgrading to entity blip",
                },
                BlipOp::CreateEntity {
                    player_id: 2,
                    ped: 0x2000_1111,
                    name: "Lucia".into(),
                },
            ]
        );
        book.note_created_entity(2, 0x2000_1111, "Lucia");
        assert_eq!(book.tracked_kind(2), Some(BlipKind::Entity(0x2000_1111)));

        // 5. Roster rename updates label in-place without recreating blip.
        let ops = book.plan(
            true,
            caps,
            5,
            &[BlipTarget {
                player_id: 2,
                name: "Lucia Caminos",
                live_ped: 0x2000_1111,
                pos: [505.0, 600.0, 10.0],
            }],
        );
        assert_eq!(
            ops,
            vec![BlipOp::SetName {
                player_id: 2,
                name: "Lucia Caminos".into(),
            }]
        );
        book.note_named(2, "Lucia Caminos");

        // 6. Copy ped despawns while player moves far away -> falls back cleanly to coords blip.
        let ops = book.plan(
            true,
            caps,
            6,
            &[BlipTarget {
                player_id: 2,
                name: "Lucia Caminos",
                live_ped: 0,
                pos: [900.0, 900.0, 12.0],
            }],
        );
        assert_eq!(
            ops,
            vec![
                BlipOp::Remove {
                    player_id: 2,
                    reason: "copy ped despawned",
                },
                BlipOp::CreateCoords {
                    player_id: 2,
                    pos: [900.0, 900.0, 12.0],
                    name: "Lucia Caminos".into(),
                },
            ]
        );
        book.note_created_coords(2, [900.0, 900.0, 12.0], "Lucia Caminos");

        // 7. Toggling blips off removes active blips cleanly.
        let ops = book.plan(
            false,
            caps,
            7,
            &[BlipTarget {
                player_id: 2,
                name: "Lucia Caminos",
                live_ped: 0,
                pos: [900.0, 900.0, 12.0],
            }],
        );
        assert_eq!(
            ops,
            vec![BlipOp::Remove {
                player_id: 2,
                reason: "blips disabled",
            }]
        );
        book.note_removed(2);
        assert_eq!(book.active_count(), 0);

        // 8. Re-enabling and then player leaving removes cleanly without leak.
        let ops = book.plan(
            true,
            caps,
            8,
            &[BlipTarget {
                player_id: 2,
                name: "Lucia Caminos",
                live_ped: 0x2000_2222,
                pos: [10.0, 20.0, 5.0],
            }],
        );
        assert_eq!(ops.len(), 1);
        book.note_created_entity(2, 0x2000_2222, "Lucia Caminos");
        let ops = book.plan(true, caps, 9, &[]);
        assert_eq!(
            ops,
            vec![BlipOp::Remove {
                player_id: 2,
                reason: "player left",
            }]
        );
        book.note_removed(2);
        assert_eq!(book.active_count(), 0);
    }

    #[test]
    fn blip_book_falls_back_to_coords_when_entity_create_fails_and_recovers_on_vanish() {
        let mut book = BlipBook::new();
        let caps = full_blip_caps();

        let target = [BlipTarget {
            player_id: 5,
            name: "Jason",
            live_ped: 0x2000_5555,
            pos: [100.0, 200.0, 15.0],
        }];
        let ops = book.plan(true, caps, 10, &target);
        assert!(matches!(ops.as_slice(), [BlipOp::CreateEntity { .. }]));

        // Entity blip failed for this ped -> immediate coords fallback on the next tick.
        book.note_entity_failed(5, 0x2000_5555, 10);
        let ops = book.plan(true, caps, 11, &target);
        assert_eq!(
            ops,
            vec![BlipOp::CreateCoords {
                player_id: 5,
                pos: [100.0, 200.0, 15.0],
                name: "Jason".into(),
            }]
        );
        book.note_created_coords(5, [100.0, 200.0, 15.0], "Jason");

        // Vanish triggers immediate recreation on next tick.
        book.note_vanished(5, 20);
        let ops = book.plan(true, caps, 20, &target);
        assert!(matches!(ops.as_slice(), [BlipOp::CreateCoords { .. }]));

        // Coords create failure respects retry cooldown.
        book.note_coords_failed(5, 20);
        assert!(book.plan(true, caps, 20 + BLIP_RETRY_COOLDOWN_TICKS - 1, &target).is_empty());
        assert!(!book.plan(true, caps, 20 + BLIP_RETRY_COOLDOWN_TICKS, &target).is_empty());
    }

    #[test]
    fn head_anchor_and_visible_nameplates_filter_distance_frustum_and_sort_closest_first() {
        // Posture-aware head anchor prefers live_pos over fallback.
        let h_stand = compute_head_anchor(
            Some([1.0, 10.0, 2.0]),
            None,
            [99.0, 99.0, 99.0],
            false,
            false,
            false,
        )
        .expect("standing head");
        assert!((h_stand[2] - (2.0 + HEAD_OFFSET_STANDING_M)).abs() < 1e-4);

        let h_crouch = compute_head_anchor(None, None, [1.0, 10.0, 2.0], false, true, false)
            .expect("crouch fallback");
        assert!((h_crouch[2] - (2.0 + HEAD_OFFSET_CROUCHED_M)).abs() < 1e-4);

        let cam = test_cam();
        let peers = [
            (2u16, "FartherPeer", [0.0, 80.0, 0.0]),
            (3u16, "CloserPeer", [0.0, 15.0, 0.0]),
            (4u16, "BehindPeer", [0.0, -10.0, 0.0]),
            (5u16, "TooFarPeer", [0.0, 160.0, 0.0]),
            (6u16, "OffscreenPeer", [200.0, 10.0, 0.0]),
            (
                7u16,
                "PlayerWithAVeryLongNameThatExceedsTwentyFourCharacters",
                [1.0, 30.0, 0.0],
            ),
        ];

        let visible = build_visible_nameplates(&cam, 1920, 1080, &peers);
        assert_eq!(visible.len(), 3, "expected only 3 visible peers: {visible:?}");
        assert_eq!(visible[0].label, "CloserPeer");
        assert!(visible[1].label.ends_with("..."));
        assert!(visible[1].label.chars().count() <= 24);
        assert_eq!(visible[2].label, "FartherPeer");
    }

    #[test]
    fn toggle_setters_default_true_and_round_trip() {
        assert!(nameplates_enabled());
        assert!(player_blips_enabled());

        set_nameplates_enabled(false);
        set_player_blips_enabled(false);
        assert!(!nameplates_enabled());
        assert!(!player_blips_enabled());

        set_nameplates_enabled(true);
        set_player_blips_enabled(true);
        assert!(nameplates_enabled());
        assert!(player_blips_enabled());
    }
}
