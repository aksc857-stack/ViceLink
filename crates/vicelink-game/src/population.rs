// SPDX-License-Identifier: GPL-3.0-or-later
//! Game-thread population density controls and incremental ambient entity clearing
//! for GotTwoApples MP's built-in Empty World mode.
//!
//! - [`set_ped_density`] writes all six per-frame pedestrian density multipliers
//!   (`ped_density_mult_1..=6`) plus the persistent ambient cap
//!   (`max_ambient_ped_density`, clamped to `0.0..=1.0`).
//! - [`set_vehicle_density`] writes the per-frame random/on-roads/parked vehicle
//!   density multipliers (`veh_density_random_frame`, `veh_density_on_roads_frame`,
//!   `veh_density_parked_frame`) plus the persistent caps
//!   (`veh_density_cap_random`, `veh_density_cap_parked`). It deliberately never
//!   touches `veh_density_mult_1/2` (render-scale limit / calmed-wave scaler).
//! - [`AmbientClearer`] walks `vehicle_pool` and `ped_pool` incrementally (a few
//!   dozen slots per pool per frame via zero-syscall [`PoolSlab`] reads) and
//!   destroys ambient entities within a radius of the local player while skipping:
//!   - the local player ped,
//!   - the vehicle the local player is in and everyone seated in it,
//!   - every entity in the caller-provided `exclude` set (plus any occupants of
//!     excluded vehicles and any vehicle carrying an excluded ped),
//!   - any player ped (`is_ped_a_player_by_id`),
//!   - `POPTYPE_TOOL` (`8`) entities,
//!   - anything not live or failing delete-record double-free safety checks.
//!
//! All mutating helpers require `&`[`GameThread`] so off-thread workers cannot
//! touch RAGE world state or invoke engine functions off the main simulation
//! thread.

use crate::budget::FrameBudget;
use crate::entity::{GameThread, read_position_in_slab, read_position_veh, unpack_sector_pos};
use crate::mem::{PoolSlab, PoolSlabDiscovery, USER_MAX_ADDR, USER_MIN_ADDR, veh_read, veh_write};
use crate::ped::{is_ped_delete_record_safe, ped_id_names_slot, rvas as ped_rvas};
use crate::pools::SlotBitset;
use crate::rva::RvaTable;
use crate::vehicle::{read_vehicle_seats, veh_id_names_slot};

/// Default clear radius around the local player in meters. With [`ClearConfig::keep_in_view`]
/// the far ring is only cleared behind the camera, so it can reach well past what you see
/// (0.12.0: at 150 m, cars driving in from farther vanished in front of the player).
pub const DEFAULT_CLEAR_RADIUS_M: f32 = 400.0;

/// [`ClearConfig::keep_in_view`]: entities in front of the camera and nearer than this stay.
pub const VIEW_KEEP_M: f32 = 350.0;
/// Cosine of the widest angle from the camera's forward axis still kept (about 72 degrees, past
/// the half-width of any normal field of view, so a slight turn never shows a delete).
pub const VIEW_KEEP_COS: f32 = 0.3;

/// `true` when `p` may be on screen for a camera at `cam.0` looking along unit `cam.1`. A zero
/// direction means "unknown": everything nearer than [`VIEW_KEEP_M`] counts as visible. `None`
/// keeps everything.
pub fn may_be_in_view(cam: Option<([f32; 3], [f32; 3])>, p: [f32; 3]) -> bool {
    let Some((c, f)) = cam else {
        return true;
    };
    let d = [p[0] - c[0], p[1] - c[1], p[2] - c[2]];
    let len = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
    if !len.is_finite() || len > VIEW_KEEP_M {
        return false;
    }
    let unknown_dir = f[0] == 0.0 && f[1] == 0.0 && f[2] == 0.0;
    unknown_dir || len < 1e-3 || (d[0] * f[0] + d[1] * f[1] + d[2] * f[2]) / len >= VIEW_KEEP_COS
}

/// Train engines and carriages are never deleted: removing part of a train made the game send new
/// trains onto the remains (0.11.0 test: about 20 trains piled up). Same test as
/// `IS_THIS_MODEL_A_TRAIN` (`0x04A89A20` -> `0x0213BC50`): vehicle model info (`[+0x99] & 7 == 5`)
/// whose vehicle type `[+0x1DC]` is 12 or 13.
pub fn is_train_vehicle(slab: &PoolSlab, ent: usize, rvas: &RvaTable) -> bool {
    let Some(mi) = slab
        .read_field_in_entity::<u64>(ent, rvas.entity_model_info_off as usize)
        .filter(|&m| (USER_MIN_ADDR as u64..USER_MAX_ADDR as u64).contains(&m))
    else {
        return false;
    };
    is_train_model_info(veh_read::<u8>((mi + 0x99) as usize), veh_read::<u32>((mi + 0x1DC) as usize))
}

/// `GET_VEHICLE_CLASS` reads `[model info + 0x3DA] & 0x1F` (inner `0x04AAC1F0`). Class 18 is
/// emergency: the game's scripts use the same numbers as before for 13 (cycles), 14 (boats) and
/// 15/16 (helicopters/planes), and test the player's car against 18 next to them (0.14.0).
pub const EMERGENCY_CLASS: u8 = 18;

/// Vehicle class of `ent` (see [`EMERGENCY_CLASS`]).
pub fn vehicle_class(slab: &PoolSlab, ent: usize, rvas: &RvaTable) -> Option<u8> {
    let mi = slab
        .read_field_in_entity::<u64>(ent, rvas.entity_model_info_off as usize)
        .filter(|&m| (USER_MIN_ADDR as u64..USER_MAX_ADDR as u64).contains(&m))?;
    veh_read::<u8>((mi + 0x3DA) as usize).map(|c| c & 0x1F)
}

/// The model-info half of [`is_train_vehicle`] (`kind` = `[+0x99]`, `vtype` = `[+0x1DC]`).
pub fn is_train_model_info(kind: Option<u8>, vtype: Option<u32>) -> bool {
    kind.is_some_and(|k| k & 7 == 5) && vtype.is_some_and(|t| t & !1 == 12)
}

/// Crew seen in a train lately are kept by the ped pass too (it may run on a tick when the
/// train's own slot is not scanned).
const TRAIN_CREW_MEMORY: std::time::Duration = std::time::Duration::from_secs(10);

/// Default number of pool slots scanned per pool per frame (keeps scan well under 0.1 ms).
pub const DEFAULT_SLOTS_PER_POOL_PER_TICK: usize = 48;

/// Default maximum ambient entities queued for destruction per frame (stays well
/// below the engine delete ring capacity and inside the 0.1 ms target).
pub const DEFAULT_MAX_DESTROYS_PER_TICK: usize = 8;

/// `POPTYPE_TOOL` internal population type value (never treated as ambient traffic).
#[allow(dead_code)]
const POPTYPE_TOOL: u8 = 8;

/// Highest ambient population type (`POPTYPE_RANDOM_WANDER = 5`); `6+` are permanent,
/// mission, tool and engine-internal entities that Empty World must never delete.
const POPTYPE_MAX_AMBIENT: u8 = 5;

/// `true` for population types Empty World may delete (ambient traffic and pedestrians only).
#[inline]
pub const fn is_ambient_pop_type(pop_type: u8) -> bool {
    pop_type >= 1 && pop_type <= POPTYPE_MAX_AMBIENT
}

/// `veh_delete_record` flags offset (`+0x6A0`) and removing mask (`0xA`).
const VEH_REC_FLAGS_OFF: u64 = 0x6A0;
const VEH_REC_REMOVING_MASK: u32 = 0xA;
/// `veh_delete_record` queued bit offset (`+0x6A4`, bit 0).
const VEH_REC_QUEUED_OFF: u64 = 0x6A4;

#[inline]
fn lookup_rva(rvas: &RvaTable, key: &str, typed: u64) -> Option<u64> {
    if rvas.get_raw(key) == Some(0) {
        return None;
    }
    rvas.get(key).or_else(|| (typed != 0).then_some(typed))
}

#[inline]
fn resolve_addr(base: u64, rva: u64) -> Option<usize> {
    if base < USER_MIN_ADDR as u64 || rva == 0 {
        return None;
    }
    usize::try_from(base.checked_add(rva)?).ok()
}

/// Sets ambient pedestrian population density multipliers (`0.0..=3.0`) on the
/// main simulation thread via zero-syscall VEH-guarded writes.
///
/// Writes `ped_density_mult_1..=6` (matching `trainer::direct_set_ped_density`)
/// and clamps `max_ambient_ped_density` to `0.0..=1.0` so spawning stays
/// suppressed regardless of frame reset order and returns cleanly at `1.0`.
///
/// Returns `true` if at least one density global was written.
pub fn set_ped_density(_gt: &GameThread, base: u64, rvas: &RvaTable, mult: f32) -> bool {
    if base < USER_MIN_ADDR as u64 {
        return false;
    }
    let v = if mult.is_finite() {
        mult.clamp(0.0, 3.0)
    } else {
        1.0
    };
    let mut wrote = 0usize;
    for (key, typed) in [
        ("ped_density_mult_1", rvas.ped_density_mult_1),
        ("ped_density_mult_2", rvas.ped_density_mult_2),
        ("ped_density_mult_3", rvas.ped_density_mult_3),
        ("ped_density_mult_4", rvas.ped_density_mult_4),
        ("ped_density_mult_5", rvas.ped_density_mult_5),
        ("ped_density_mult_6", rvas.ped_density_mult_6),
    ] {
        if let Some(rva) = lookup_rva(rvas, key, typed)
            && let Some(addr) = resolve_addr(base, rva)
            && veh_write::<f32>(addr, v)
        {
            wrote += 1;
        }
    }
    if let Some(rva) = lookup_rva(rvas, "max_ambient_ped_density", rvas.max_ambient_ped_density)
        && let Some(addr) = resolve_addr(base, rva)
        && veh_write::<f32>(addr, v.clamp(0.0, 1.0))
    {
        wrote += 1;
    }
    wrote > 0
}

/// Sets ambient vehicle population density multipliers (`0.0..=3.0`) on the
/// main simulation thread via zero-syscall VEH-guarded writes.
///
/// Writes the per-frame globals (`veh_density_random_frame`,
/// `veh_density_on_roads_frame`, `veh_density_parked_frame`, matching
/// `trainer::direct_set_veh_density`) and the persistent caps
/// (`veh_density_cap_random`, `veh_density_cap_parked`). Never touches
/// `veh_density_mult_1/2`.
///
/// Returns `true` if at least one density global was written.
pub fn set_vehicle_density(_gt: &GameThread, base: u64, rvas: &RvaTable, mult: f32) -> bool {
    if base < USER_MIN_ADDR as u64 {
        return false;
    }
    let v = if mult.is_finite() {
        mult.clamp(0.0, 3.0)
    } else {
        1.0
    };
    let mut wrote = 0usize;
    for (key, typed) in [
        ("veh_density_random_frame", rvas.veh_density_random_frame),
        ("veh_density_on_roads_frame", rvas.veh_density_on_roads_frame),
        ("veh_density_parked_frame", rvas.veh_density_parked_frame),
        ("veh_density_cap_random", rvas.veh_density_cap_random),
        ("veh_density_cap_parked", rvas.veh_density_cap_parked),
    ] {
        if let Some(rva) = lookup_rva(rvas, key, typed)
            && let Some(addr) = resolve_addr(base, rva)
            && veh_write::<f32>(addr, v)
        {
            wrote += 1;
        }
    }
    wrote > 0
}

/// Light World densities (0.5.0): no moving traffic and no wandering pedestrians, while parked
/// cars, scenario peds (shopkeepers, people sitting or working, gang hangouts) and the area
/// cap stay as the game has them. Addresses checked against the game's own setters:
/// `_SET_WANDERING_PED_DENSITY_MULTIPLIER_THIS_FRAME` (handler 0x04BDBD40 → 0x03B6D500) writes
/// 0x06DD5888 (`ped_density_mult_5`); `SET_SCENARIO_…` (0x04BDB5E0 → 0x03B6D520) writes
/// 0x06DD588C (`ped_density_mult_6`), left alone; random/on-roads traffic and its cap per
/// `docs/research/traffic/NOTES.md` §2.2. Persistent caps an Empty World tick may have zeroed
/// (parked cap, max ambient peds) are put back to 1.0 here every tick.
pub fn set_light_world_density(_gt: &GameThread, base: u64, rvas: &RvaTable) -> bool {
    if base < USER_MIN_ADDR as u64 {
        return false;
    }
    let mut wrote = 0usize;
    for (key, typed, v) in [
        ("veh_density_random_frame", rvas.veh_density_random_frame, 0.0f32),
        ("veh_density_on_roads_frame", rvas.veh_density_on_roads_frame, 0.0),
        ("veh_density_cap_random", rvas.veh_density_cap_random, 0.0),
        ("veh_density_cap_parked", rvas.veh_density_cap_parked, 1.0),
        ("ped_density_mult_5", rvas.ped_density_mult_5, 0.0),
        ("max_ambient_ped_density", rvas.max_ambient_ped_density, 1.0),
    ] {
        if let Some(rva) = lookup_rva(rvas, key, typed)
            && let Some(addr) = resolve_addr(base, rva)
            && veh_write::<f32>(addr, v)
        {
            wrote += 1;
        }
    }
    wrote > 0
}

/// `POPULATION::DISABLE_AMBIENT_ROAD_POPULATION(bool, bool)` handler (`0x577DA37A39233D5C`).
pub const DISABLE_AMBIENT_ROAD_POPULATION: u64 = 0x044F_E260;
/// `POPULATION::ENABLE_AMBIENT_ROAD_POPULATION()` handler (`0x1ADD715E436F420B`).
pub const ENABLE_AMBIENT_ROAD_POPULATION: u64 = 0x044F_E670;
/// The game's list of road-traffic blocks: `u32 capacity`, `u32 count`, then 8-byte entries
/// `{u32 script id, u8 arg1, u8 arg0}` (written by `0x031088C0`, 0.14.0).
pub const ROAD_BLOCK_LIST: u64 = 0x07F4_AC78;
/// Byte the game sets every frame from `0x00A204F0`: 1 while road traffic may be made, 0 once
/// an entry has `arg0` set (`0x00A20460` stores it; read by the 0.14.0 test log).
pub const ROAD_TRAFFIC_ALLOWED: u64 = 0x06C5_B04E;

/// Factors of the game's effective random-vehicle density, `0x0513F300` (1.0.2.1): the product
/// of these floats, then the minimum with the cap `0x0A4A7D1C`. `0x0A4A7D38` counts twice. Its
/// result <= 0 stops the spawner `0x0310A850` (via `0x00274720`) and `0x00D57360`.
const EFFECTIVE_VEH_DENSITY_FACTORS: [u64; 9] =
    [0x0A4A_7D14, 0x0A4A_7D2C, 0x0A4A_7D28, 0x0A4A_7D0C, 0x0A4A_7CF0, 0x0A4A_7CFC, 0x0A4A_7D08, 0x0A4A_7D38, 0x0A4A_7D38];
const VEH_DENSITY_CAP_RANDOM: u64 = 0x0A4A_7D1C;
/// `_SET_MAX_AMBIENT_PED_DENSITY_MULTIPLIER`'s value; the next bytes are the switches of
/// `_ENABLE_AMBIENT_POPULATION_TYPE` (`0x05F18500`: type 0 -> +4, 1 -> +5, 2 -> +7, 3 -> +6) and
/// `_SET_AMBIENT_POPULATION_SUBTYPES_ENABLED` (`0x0451B530`: bits 1/2/4 -> +8/+9/+10).
const MAX_AMBIENT_PED_DENSITY: u64 = 0x06D3_1B58;

/// What the game really holds for population this frame, read back for the log (0.14.0).
pub fn population_readback(title_base: u64) -> String {
    let f = |rva: u64| veh_read::<f32>((title_base + rva) as usize);
    let cap = f(VEH_DENSITY_CAP_RANDOM);
    let eff = EFFECTIVE_VEH_DENSITY_FACTORS
        .iter()
        .try_fold(1.0f32, |acc, &r| f(r).map(|v| acc * v))
        .zip(cap)
        .map(|(p, c)| p.min(c));
    let b = |o: u64| veh_read::<u8>((title_base + MAX_AMBIENT_PED_DENSITY + o) as usize).map_or(-1, i32::from);
    format!(
        "car density cap={cap:?} effective={eff:?}; max ambient ped density={:?}; population types on [0,1,2,3]=[{},{},{},{}] subtypes [1,2,4]=[{},{},{}]",
        f(MAX_AMBIENT_PED_DENSITY),
        b(4), b(5), b(7), b(6), b(8), b(9), b(10)
    )
}

/// The game's own "road traffic allowed this frame" byte ([`ROAD_TRAFFIC_ALLOWED`]).
pub fn road_traffic_allowed(title_base: u64) -> Option<bool> {
    veh_read::<u8>((title_base + ROAD_TRAFFIC_ALLOWED) as usize).map(|b| b != 0)
}

/// Stops (`off`) or restores the game's road traffic at its source (0.14.0).
///
/// Read from the exe: the handler passes (current script id, arg0, arg1) to `0x031088C0`, which
/// adds one entry per script id. Without a script thread the id is `0`, and ENABLE (`0x03108C00`)
/// removes the id-`0` entry again, so the pair works from the mod.
/// - `arg1` only stops one spawner, the budget loop `0x00A2ECF0` (`0x0310A8AA` -> `0x03108BB0`).
///   With `arg1` alone (0.14.0 first test) cars kept driving past the player.
/// - `arg0` is the main switch: `0x030F8620` checks it for `0x00A204F0`, whose result the game
///   stores each frame as [`ROAD_TRAFFIC_ALLOWED`]. Setting it also runs `0x030FCEC0` and sets
///   `0x07F563AE`; ENABLE undoes both flags when the last `arg0` entry goes.
pub fn road_population(gt: &GameThread, title_base: u64, rvas: &RvaTable, off: bool) -> Option<String> {
    use crate::natives::{self, Arg};
    let r = if off {
        natives::call(gt, title_base, rvas.get("native.disable_ambient_road_population").unwrap_or(DISABLE_AMBIENT_ROAD_POPULATION), &[Arg::Bool(true), Arg::Bool(true)])
    } else {
        natives::call(gt, title_base, rvas.get("native.enable_ambient_road_population").unwrap_or(ENABLE_AMBIENT_ROAD_POPULATION), &[])
    };
    let list = title_base + rvas.get("road_block_list").unwrap_or(ROAD_BLOCK_LIST);
    let count = veh_read::<u32>((list + 4) as usize).unwrap_or(u32::MAX);
    let mine = (0..count.min(16)).find_map(|i| {
        let e = list + 8 + u64::from(i) * 8;
        (veh_read::<u32>(e as usize)? == 0).then(|| Some((veh_read::<u8>((e + 5) as usize)?, veh_read::<u8>((e + 4) as usize)?)))?
    });
    Some(format!(
        "[empty_world] road traffic at the source: {} called={} (block list: {count} entries, ours (arg0, arg1)={mine:?})",
        if off { "DISABLE_AMBIENT_ROAD_POPULATION(true, true)" } else { "ENABLE_AMBIENT_ROAD_POPULATION()" },
        r.is_some()
    ))
}

/// Tuning parameters for [`AmbientClearer`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClearConfig {
    /// Maximum pool slots walked per pool per frame (default `48`).
    pub slots_per_pool_per_tick: usize,
    /// Maximum entities queued for destruction per frame (default `8`).
    pub max_destroys_per_tick: usize,
    /// Minimum time an entity must have been seen before it may be deleted
    /// (default [`NEW_ENTITY_GRACE`], 5 s).
    pub new_entity_grace: std::time::Duration,
    /// Light World: only cars with someone inside (moving traffic) and their occupants; parked
    /// cars stay, and people on foot too unless they are street walkers
    /// ([`AmbientClearer::set_street_walker_models`]).
    pub traffic_only: bool,
    /// NPC-sync follower (0.8.0): only people on foot; cars and everyone sitting in one stay.
    pub peds_only: bool,
    /// Delete only what the camera cannot show (behind it, or beyond [`VIEW_KEEP_M`]), so
    /// nothing vanishes in front of the player (0.12.0).
    pub keep_in_view: bool,
}

impl Default for ClearConfig {
    fn default() -> Self {
        Self {
            slots_per_pool_per_tick: DEFAULT_SLOTS_PER_POOL_PER_TICK,
            max_destroys_per_tick: DEFAULT_MAX_DESTROYS_PER_TICK,
            new_entity_grace: NEW_ENTITY_GRACE,
            traffic_only: false,
            peds_only: false,
            keep_in_view: true,
        }
    }
}

/// Reason an [`AmbientClearer::step`] invocation returned early before scanning pools.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ClearEarlyReturn {
    InvalidBase,
    InvalidRadius,
    BudgetOverrun,
    MissingDestroyEntityRva,
    BothPoolSlabsUnavailable,
    MissingLocalPedRva,
    LocalPedReadFailed,
    LocalPedNullOrLow,
    LocalPedPosUnreadable,
}

impl ClearEarlyReturn {
    /// Short stable name suitable for diagnostics logs.
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidBase => "invalid_title_base",
            Self::InvalidRadius => "invalid_radius",
            Self::BudgetOverrun => "budget_overrun",
            Self::MissingDestroyEntityRva => "missing_destroy_entity_rva",
            Self::BothPoolSlabsUnavailable => "both_pool_slabs_unavailable",
            Self::MissingLocalPedRva => "missing_local_ped_rva",
            Self::LocalPedReadFailed => "local_ped_read_failed",
            Self::LocalPedNullOrLow => "local_ped_null_or_low",
            Self::LocalPedPosUnreadable => "local_ped_pos_unreadable",
        }
    }

    /// Unique bit index for zero-allocation once-per-reason session logging.
    #[inline]
    pub const fn bit(self) -> u32 {
        match self {
            Self::InvalidBase => 1 << 0,
            Self::InvalidRadius => 1 << 1,
            Self::BudgetOverrun => 1 << 2,
            Self::MissingDestroyEntityRva => 1 << 3,
            Self::BothPoolSlabsUnavailable => 1 << 4,
            Self::MissingLocalPedRva => 1 << 5,
            Self::LocalPedReadFailed => 1 << 6,
            Self::LocalPedNullOrLow => 1 << 7,
            Self::LocalPedPosUnreadable => 1 << 8,
        }
    }
}

fn dist_sq(a: [f32; 3], b: [f32; 3]) -> f32 {
    (a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)
}

impl AmbientClearer {
    /// For the gang/shop study (0.14.0): people on foot of an ambient population type within
    /// [`CENSUS_RADIUS_M`], nearest first, with model, type, relationship group, role-area type
    /// and scenario use, as the game reports them. Read only; nothing is changed.
    /// Every live car by population type (all 16, not only ambient), the moving ones near the
    /// player, and what removed cars were before (0.14.0 street car study). Remembers each car's
    /// type so a later removal can tell whether it changed.
    pub fn car_census(&mut self, rvas: &RvaTable) -> String {
        let Some(slab) = self.veh_slab else { return "no vehicle pool yet".into() };
        let center = self.last_center;
        let (off_pop, off_pos) = (rvas.entity_pop_flags_off as usize, rvas.ped_pos_packed as usize);
        let mut by_type = [0u16; 16];
        let mut near = [0u16; 16];
        let mut seen = std::collections::HashMap::with_capacity(self.veh_types.len());
        for slot in 0..slab.max_count {
            let Some(fl) = slab.read_slot_flags(slot) else { continue };
            if !slab.is_flags_live(fl) {
                continue;
            }
            let Some(ent) = slab.entity_ptr(slot) else { continue };
            let Some(w) = slab.read_field_in_entity::<u32>(ent, off_pop) else { continue };
            let t = ((w >> 18) & 0xF) as u8;
            by_type[t as usize] += 1;
            seen.insert(ent as u64, t);
            if let (Some(c), Some(raw)) = (center, slab.read_field_in_entity::<[u32; 4]>(ent, off_pos))
                && dist_sq(unpack_sector_pos(raw), c) <= CENSUS_RADIUS_M * CENSUS_RADIUS_M * 4.0
            {
                near[t as usize] += 1;
            }
        }
        self.veh_types = seen;
        let fmt = |a: &[u16; 16]| a.iter().enumerate().filter(|(_, n)| **n > 0).map(|(t, n)| format!("{t}:{n}")).collect::<Vec<_>>().join(" ");
        let samples = std::mem::take(&mut self.car_samples);
        format!(
            "live cars by type [{}], within {:.0} m [{}]; kept in view by type [{}]; removed cars: {}",
            fmt(&by_type),
            CENSUS_RADIUS_M * 2.0,
            fmt(&near),
            fmt(&std::mem::take(&mut self.cars_in_view)),
            if samples.is_empty() { "none".into() } else { samples.join(" | ") }
        )
    }

    pub fn walker_census(&self, gt: &GameThread, base: u64, rvas: &RvaTable, max: usize) -> String {
        use crate::natives::{self, Arg, rva as nrva};
        let (Some(slab), Some(center)) = (self.ped_slab, self.last_center) else {
            return "no ped pool yet".into();
        };
        let mut cursor = 0;
        let mut cands = Vec::new();
        scan_ambient_candidates(&slab, &mut cursor, slab.max_count, 256, center, CENSUS_RADIUS_M, rvas, |_, _| false, &mut cands);
        cands.sort_by(|a, b| dist_sq(a.pos, center).total_cmp(&dist_sq(b.pos, center)));
        let mut out = Vec::new();
        for c in cands {
            if out.len() >= max {
                break;
            }
            let Some(h) = crate::entity::get_script_handle(gt, base, rvas, c.entity) else { continue };
            let n = |r: u64| natives::call(gt, base, r, &[Arg::Handle(h)]);
            if natives::call(gt, base, nrva::IS_PED_IN_ANY_VEHICLE, &[Arg::Handle(h), Arg::Bool(false)]).is_some_and(natives::ret_bool) {
                continue;
            }
            out.push(format!(
                "model {:#010x} type {} rel {:#010x} role {} scenario {} at {:.0} m",
                n(nrva::GET_ENTITY_MODEL).map_or(0, natives::ret_u32),
                c.pop,
                n(nrva::GET_PED_RELATIONSHIP_GROUP_HASH).map_or(0, natives::ret_u32),
                n(nrva::GET_ROLE_AREA_AMBIENT_TYPE_OF_PED).map_or(-1, natives::ret_i32),
                n(nrva::IS_PED_USING_ANY_SCENARIO).is_some_and(natives::ret_bool),
                dist_sq(c.pos, center).sqrt(),
            ));
        }
        if out.is_empty() { "nobody on foot nearby".into() } else { out.join(" | ") }
    }
}

/// Summary of one incremental [`AmbientClearer::step`] invocation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClearStepReport {
    pub peds_removed: u32,
    pub vehicles_removed: u32,
    pub slots_scanned: u32,
    /// Old enough to go, but kept because the camera may show them.
    pub kept_in_view: u32,
    /// Train engines and carriages left alone.
    pub trains_kept: u32,
    /// Police cars, ambulances and fire trucks left alone, with their crew (0.14.0).
    pub emergency_kept: u32,
    /// Population type (bits 18..21) of a train seen this step, for the log (0.14.0).
    pub train_pop_type: Option<u8>,
    /// Set when `step()` returned early before scanning pools.
    pub early_return: Option<ClearEarlyReturn>,
    /// Removed vehicles / people on foot by population type (index 1..=5), for the log (0.14.0).
    pub vehs_by_pop: [u16; 8],
    pub walkers_by_pop: [u16; 8],
}

impl ClearStepReport {
    #[inline]
    pub const fn total_removed(self) -> u32 {
        self.peds_removed + self.vehicles_removed
    }

    #[inline]
    pub const fn early(reason: ClearEarlyReturn) -> Self {
        Self {
            peds_removed: 0,
            vehicles_removed: 0,
            slots_scanned: 0,
            kept_in_view: 0,
            trains_kept: 0,
            emergency_kept: 0,
            train_pop_type: None,
            early_return: Some(reason),
            vehs_by_pop: [0; 8],
            walkers_by_pop: [0; 8],
        }
    }
}

/// One candidate slot selected by [`scan_ambient_candidates`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AmbientCandidate {
    pub slot: usize,
    pub flags: u32,
    pub entity: u64,
    /// World position read by the scan.
    pub pos: [f32; 3],
    /// Population type (bits 18..21 of the pop word), always 1..=5 here.
    pub pop: u8,
}

/// Walks up to `max_slots` entries in `slab` starting at `*cursor` (wrapping
/// modulo `slab.max_count`), appending live ambient entities within `radius_m`
/// of `center` that are not rejected by `is_excluded`.
///
/// Checks performed per slot (zero syscalls):
/// 1. Pool slot liveness via `slab.read_slot_flags(slot)` + `slab.is_flags_live(flags)`.
/// 2. Caller exclusion predicate (`is_excluded(slot, entity_ptr)`).
/// 3. Valid user-space vtable pointer at `entity + 0x00`.
/// 4. Population type (`entity + entity_pop_flags_off`, bits `18..=21`) != `POPTYPE_TOOL` (`8`).
/// 5. Finite unpacked world position within `radius_m` of `center`.
///
/// Returns the number of pool slots scanned on this call.
#[allow(clippy::too_many_arguments)]
pub fn scan_ambient_candidates(
    slab: &PoolSlab,
    cursor: &mut usize,
    max_slots: usize,
    max_candidates: usize,
    center: [f32; 3],
    radius_m: f32,
    rvas: &RvaTable,
    is_excluded: impl Fn(usize, u64) -> bool,
    out: &mut Vec<AmbientCandidate>,
) -> usize {
    scan_candidates_of(slab, cursor, max_slots, max_candidates, center, radius_m, rvas, is_excluded, is_ambient_pop_type, out)
}

/// `MISSION` population type (7): people a story mission's script made (its enemies, its crew).
pub const POPTYPE_MISSION: u8 = 7;

/// [`scan_ambient_candidates`] with the population types `accept` allows (read only: never
/// pass this to anything that deletes).
#[allow(clippy::too_many_arguments)]
pub fn scan_candidates_of(
    slab: &PoolSlab,
    cursor: &mut usize,
    max_slots: usize,
    max_candidates: usize,
    center: [f32; 3],
    radius_m: f32,
    rvas: &RvaTable,
    is_excluded: impl Fn(usize, u64) -> bool,
    accept: impl Fn(u8) -> bool,
    out: &mut Vec<AmbientCandidate>,
) -> usize {
    out.clear();
    let max_count = slab.max_count;
    if max_count == 0
        || max_slots == 0
        || max_candidates == 0
        || !radius_m.is_finite()
        || radius_m <= 0.0
    {
        return 0;
    }
    if *cursor >= max_count {
        *cursor = 0;
    }

    let steps = max_slots.min(max_count);
    let radius_sq = radius_m * radius_m;
    let off_pos = rvas.ped_pos_packed as usize;
    let off_pop = rvas.entity_pop_flags_off as usize;
    let mut scanned = 0usize;

    for _ in 0..steps {
        if out.len() >= max_candidates {
            break;
        }
        let slot = *cursor;
        *cursor = if slot + 1 == max_count { 0 } else { slot + 1 };
        scanned += 1;

        let Some(fl) = slab.read_slot_flags(slot) else {
            continue;
        };
        if !slab.is_flags_live(fl) {
            continue;
        }

        let Some(ent_usize) = slab.entity_ptr(slot) else {
            continue;
        };
        let ent = ent_usize as u64;
        if is_excluded(slot, ent) {
            continue;
        }

        // Verify vtable pointer sanity (rejects half-built / zeroed slots).
        let Some(vt) = slab.read_field_in_entity::<u64>(ent_usize, 0) else {
            continue;
        };
        let vt_u = vt as usize;
        if !(USER_MIN_ADDR..USER_MAX_ADDR).contains(&vt_u) {
            continue;
        }

        // Only clear ambient population (`1..=5`: random permanent/parked/patrol/scenario/
        // wander). Never touch `PERMANENT` (6), `MISSION` (7), `TOOL` (8) or anything unknown or
        // unreadable: story and script-owned peds/vehicles live there, and deleting them breaks
        // the game's own scripts (weapon wheel, phone and radio stopped opening).
        let Some(pop_word) = slab.read_field_in_entity::<u32>(ent_usize, off_pop) else {
            continue;
        };
        let pop = ((pop_word >> 18) & 0xF) as u8;
        if !accept(pop) {
            continue;
        }

        let Some(raw_pos) = slab.read_field_in_entity::<[u32; 4]>(ent_usize, off_pos) else {
            continue;
        };
        let pos = unpack_sector_pos(raw_pos);
        if !pos.iter().all(|v| v.is_finite() && v.abs() < 100_000.0) {
            continue;
        }
        let dx = pos[0] - center[0];
        let dy = pos[1] - center[1];
        let dz = pos[2] - center[2];
        if dx * dx + dy * dy + dz * dz <= radius_sq {
            out.push(AmbientCandidate {
                slot,
                flags: fl,
                entity: ent,
                pos,
                pop,
            });
        }
    }

    scanned
}

/// Stateful incremental ambient vehicle & ped clearer.
///
/// Reuses cached [`PoolSlab`] handles, scan cursors, [`SlotBitset`] exclusion
/// masks, and scratch buffers so steady-state per-frame ticks perform zero heap
/// allocations and zero OS memory syscalls.
#[derive(Debug)]
pub struct AmbientClearer {
    config: ClearConfig,
    veh_slab: Option<PoolSlab>,
    ped_slab: Option<PoolSlab>,
    last_veh_slab_discovery: Option<PoolSlabDiscovery>,
    last_ped_slab_discovery: Option<PoolSlabDiscovery>,
    veh_cursor: usize,
    ped_cursor: usize,
    veh_excluded_bits: SlotBitset,
    ped_excluded_bits: SlotBitset,
    exclude_scratch: Vec<u64>,
    occupant_scratch: Vec<u64>,
    cand_scratch: Vec<AmbientCandidate>,
    /// When each candidate `(entity, slot flags)` was first seen; see [`NEW_ENTITY_GRACE`].
    first_seen: AgeTracker,
    /// Each car's population type at the last [`Self::car_census`].
    veh_types: std::collections::HashMap<u64, u8>,
    /// A few removed cars since the last census, for the log.
    car_samples: Vec<String>,
    /// Cars left because the camera may show them, by type.
    cars_in_view: [u16; 16],
    /// Player position of the last [`AmbientClearer::step`], for [`AmbientClearer::walker_census`].
    last_center: Option<[f32; 3]>,
    /// Light World also removes people on foot whose model is in this set (the `a_*` ambient
    /// models), unless they use a scenario or have a role area: see [`is_street_walker`].
    street_walker_models: Option<std::collections::HashSet<u64>>,
    /// Peds last seen sitting in a train or another kept car, and when (see [`TRAIN_CREW_MEMORY`]).
    train_crew: std::collections::HashMap<u64, std::time::Instant>,
}

/// Entities newer than this are never deleted: a car or ped another menu (or a script) just
/// spawned next to the player must survive long enough for its creator to finish with it.
/// Deleting a freshly spawned menu car crashed one such menu (it kept using the freed car).
pub const NEW_ENTITY_GRACE: std::time::Duration = std::time::Duration::from_secs(5);

/// Vehicles farther than this from the player skip [`NEW_ENTITY_GRACE`]: a menu spawns its car
/// next to the player, while the game creates traffic far away. With the grace, new traffic drove
/// 5 s into view before it could go (0.14.0 test); the pool scan sees it within ~0.25 s.
pub const NO_GRACE_BEYOND_M: f32 = 60.0;

/// Radius of [`AmbientClearer::walker_census`].
pub const CENSUS_RADIUS_M: f32 = 60.0;

/// First-seen times of clear candidates, keyed by entity pointer + pool slot flags (the flags
/// carry the slot generation, so a new entity reusing the same address starts a new age).
#[derive(Debug, Default)]
pub struct AgeTracker {
    seen: std::collections::HashMap<(u64, u32), (std::time::Instant, std::time::Instant)>,
    steps: u32,
}

impl AgeTracker {
    /// Records `key` as seen at `now`; returns `true` once it has been known for `grace`.
    pub fn old_enough(&mut self, key: (u64, u32), now: std::time::Instant, grace: std::time::Duration) -> bool {
        let e = self.seen.entry(key).or_insert((now, now));
        e.1 = now;
        now.saturating_duration_since(e.0) >= grace
    }

    /// Drops entries not seen for 30 s (cheap; runs every 256 steps).
    pub fn prune(&mut self, now: std::time::Instant) {
        self.steps = self.steps.wrapping_add(1);
        if self.steps % 256 != 0 && self.seen.len() < 4096 {
            return;
        }
        self.seen.retain(|_, (_, last)| now.saturating_duration_since(*last) < std::time::Duration::from_secs(30));
    }

    pub fn clear(&mut self) {
        self.seen.clear();
    }
}

impl Default for AmbientClearer {
    fn default() -> Self {
        Self::new(ClearConfig::default())
    }
}

impl AmbientClearer {
    pub fn new(config: ClearConfig) -> Self {
        Self {
            config,
            veh_slab: None,
            ped_slab: None,
            last_veh_slab_discovery: None,
            last_ped_slab_discovery: None,
            veh_cursor: 0,
            ped_cursor: 0,
            veh_excluded_bits: SlotBitset::default(),
            ped_excluded_bits: SlotBitset::default(),
            exclude_scratch: Vec::with_capacity(64),
            occupant_scratch: Vec::with_capacity(32),
            cand_scratch: Vec::with_capacity(16),
            first_seen: AgeTracker::default(),
            veh_types: std::collections::HashMap::new(),
            car_samples: Vec::new(),
            cars_in_view: [0; 16],
            last_center: None,
            street_walker_models: None,
            train_crew: std::collections::HashMap::new(),
        }
    }

    /// Resets cached slabs and cursors (e.g. on session leave).
    /// Switches between Empty World (everything ambient) and Light World (traffic only).
    pub fn set_traffic_only(&mut self, on: bool) {
        self.config.traffic_only = on;
    }

    /// Sky camera sweep (0.14.0): `false` clears what the camera could show too.
    pub fn set_keep_in_view(&mut self, on: bool) {
        self.config.keep_in_view = on;
    }

    /// Light World: models of street people to remove (`None`: people on foot all stay).
    pub fn set_street_walker_models(&mut self, models: Option<std::collections::HashSet<u64>>) {
        self.street_walker_models = models;
    }

    /// NPC-sync follower mode: clear only people on foot (see [`ClearConfig::peds_only`]).
    pub fn set_peds_only(&mut self, on: bool) {
        self.config.peds_only = on;
    }

    pub fn reset(&mut self) {
        self.veh_slab = None;
        self.ped_slab = None;
        self.last_veh_slab_discovery = None;
        self.last_ped_slab_discovery = None;
        self.first_seen.clear();
        self.veh_cursor = 0;
        self.ped_cursor = 0;
    }

    /// Returns the most recent `vehicle_pool` slab discovery outcome, if attempted.
    #[inline]
    pub const fn last_veh_slab_discovery(&self) -> Option<PoolSlabDiscovery> {
        self.last_veh_slab_discovery
    }

    /// Returns the most recent `ped_pool` slab discovery outcome, if attempted.
    #[inline]
    pub const fn last_ped_slab_discovery(&self) -> Option<PoolSlabDiscovery> {
        self.last_ped_slab_discovery
    }

    #[inline]
    pub const fn veh_cursor(&self) -> usize {
        self.veh_cursor
    }

    #[inline]
    pub const fn ped_cursor(&self) -> usize {
        self.ped_cursor
    }

    fn refresh_slab(
        slot: &mut Option<PoolSlab>,
        last_diag: &mut Option<PoolSlabDiscovery>,
        cursor: &mut usize,
        bits: &mut SlotBitset,
        base: u64,
        rvas: &RvaTable,
        pool_rva: u64,
    ) {
        let Some(pool_ptr_addr) = resolve_addr(base, pool_rva) else {
            *slot = None;
            *cursor = 0;
            *last_diag = Some(PoolSlabDiscovery::InvalidBase);
            return;
        };
        if let Some(existing) = *slot
            && existing.revalidate(pool_ptr_addr, rvas.pool_storage as usize)
        {
            *last_diag = Some(PoolSlabDiscovery::Loaded(existing));
            return;
        }
        match PoolSlab::load_diagnosed(
            pool_ptr_addr,
            rvas.pool_storage as usize,
            rvas.pool_elem_size as usize,
            rvas.pool_max_count as usize,
            rvas.pool_flags as usize,
        ) {
            Ok(new_slab) => {
                *cursor = 0;
                bits.resize_and_clear(new_slab.max_count);
                *slot = Some(new_slab);
                *last_diag = Some(PoolSlabDiscovery::Loaded(new_slab));
            }
            Err(err) => {
                *slot = None;
                *cursor = 0;
                *last_diag = Some(PoolSlabDiscovery::Failed(err));
            }
        }
    }

    #[inline]
    fn is_in_exclude_sorted(&self, ent: u64) -> bool {
        ent != 0 && self.exclude_scratch.binary_search(&ent).is_ok()
    }

    /// Executes one budgeted incremental clear pass on the main simulation thread.
    ///
    /// Walks at most `config.slots_per_pool_per_tick` slots in `vehicle_pool` and
    /// `ped_pool`, destroying at most `config.max_destroys_per_tick` ambient
    /// entities within `radius_m` of the local player while respecting `budget`
    /// and every safety/exclusion rule.
    pub fn step(
        &mut self,
        gt: &GameThread,
        base: u64,
        rvas: &RvaTable,
        radius_m: f32,
        exclude: &[u64],
        budget: &mut FrameBudget,
    ) -> ClearStepReport {
        if base < USER_MIN_ADDR as u64 {
            return ClearStepReport::early(ClearEarlyReturn::InvalidBase);
        }
        if !radius_m.is_finite() || radius_m <= 0.0 {
            return ClearStepReport::early(ClearEarlyReturn::InvalidRadius);
        }
        if budget.overrun() {
            return ClearStepReport::early(ClearEarlyReturn::BudgetOverrun);
        }
        let Some(fn_destroy_rva) = lookup_rva(rvas, "destroy_entity", rvas.fn_destroy_entity) else {
            return ClearStepReport::early(ClearEarlyReturn::MissingDestroyEntityRva);
        };
        let Some(fn_destroy_addr) = resolve_addr(base, fn_destroy_rva) else {
            return ClearStepReport::early(ClearEarlyReturn::MissingDestroyEntityRva);
        };

        // 1. Re-validate or lazily load vehicle & ped pool slabs (~12 ns steady-state).
        if let Some(veh_rva) = lookup_rva(rvas, "vehicle_pool", rvas.vehicle_pool) {
            Self::refresh_slab(
                &mut self.veh_slab,
                &mut self.last_veh_slab_discovery,
                &mut self.veh_cursor,
                &mut self.veh_excluded_bits,
                base,
                rvas,
                veh_rva,
            );
        } else {
            self.veh_slab = None;
            self.veh_cursor = 0;
            self.last_veh_slab_discovery = Some(PoolSlabDiscovery::MissingRva);
        }
        if let Some(ped_rva) = lookup_rva(rvas, "ped_pool", rvas.ped_pool) {
            Self::refresh_slab(
                &mut self.ped_slab,
                &mut self.last_ped_slab_discovery,
                &mut self.ped_cursor,
                &mut self.ped_excluded_bits,
                base,
                rvas,
                ped_rva,
            );
        } else {
            self.ped_slab = None;
            self.ped_cursor = 0;
            self.last_ped_slab_discovery = Some(PoolSlabDiscovery::MissingRva);
        }

        if self.veh_slab.is_none() && self.ped_slab.is_none() {
            return ClearStepReport::early(ClearEarlyReturn::BothPoolSlabsUnavailable);
        }

        // 2. Locate local player ped & world position (never clear without a valid local ped).
        let Some(local_ped_rva) = lookup_rva(rvas, "local_player_ped", rvas.local_player_ped)
        else {
            return ClearStepReport::early(ClearEarlyReturn::MissingLocalPedRva);
        };
        let Some(local_ped_addr) = resolve_addr(base, local_ped_rva) else {
            return ClearStepReport::early(ClearEarlyReturn::MissingLocalPedRva);
        };
        let Some(local_ped) = veh_read::<u64>(local_ped_addr) else {
            return ClearStepReport::early(ClearEarlyReturn::LocalPedReadFailed);
        };
        if (local_ped as usize) < USER_MIN_ADDR {
            return ClearStepReport::early(ClearEarlyReturn::LocalPedNullOrLow);
        }
        let center = match self.ped_slab {
            Some(slab) => read_position_in_slab(&slab, local_ped as usize, rvas)
                .or_else(|| read_position_veh(local_ped as usize, rvas)),
            None => read_position_veh(local_ped as usize, rvas),
        };
        let Some(center) = center else {
            return ClearStepReport::early(ClearEarlyReturn::LocalPedPosUnreadable);
        };
        self.last_center = Some(center);

        // 3. Locate local player's current vehicle (if any).
        let local_vehicle = lookup_rva(rvas, "current_vehicle", rvas.current_vehicle)
            .and_then(|rva| resolve_addr(base, rva))
            .and_then(veh_read::<u64>)
            .filter(|&v| (v as usize) >= USER_MIN_ADDR)
            .unwrap_or(0);

        // 4. Build sorted exclusion list: local ped, local vehicle, caller exclusions,
        //    and all occupants seated in the local vehicle (or any other excluded vehicle).
        self.exclude_scratch.clear();
        self.exclude_scratch.push(local_ped);
        if local_vehicle != 0 {
            self.exclude_scratch.push(local_vehicle);
        }
        for &e in exclude {
            if (e as usize) >= USER_MIN_ADDR {
                self.exclude_scratch.push(e);
            }
        }
        self.exclude_scratch.sort_unstable();
        self.exclude_scratch.dedup();

        let has_seat_mgr = lookup_rva(rvas, "get_veh_seat_mgr", rvas.fn_get_veh_seat_mgr).is_some();
        if has_seat_mgr {
            self.occupant_scratch.clear();
            for &ent in &self.exclude_scratch {
                let is_tracked_veh = ent == local_vehicle
                    || self
                        .veh_slab
                        .is_some_and(|s| s.slot_if_live(ent as usize, None).is_some());
                if !is_tracked_veh {
                    continue;
                }
                let seats = read_vehicle_seats(
                    gt,
                    base,
                    rvas,
                    self.veh_slab.as_ref(),
                    self.ped_slab.as_ref(),
                    ent,
                );
                for occ in seats.occupants.into_iter().flatten() {
                    if (occ as usize) >= USER_MIN_ADDR {
                        self.occupant_scratch.push(occ);
                    }
                }
            }
            if !self.occupant_scratch.is_empty() {
                self.exclude_scratch.extend_from_slice(&self.occupant_scratch);
                self.exclude_scratch.sort_unstable();
                self.exclude_scratch.dedup();
            }
        }

        // Populate O(1) per-pool exclusion bitsets.
        self.veh_excluded_bits.clear();
        if let Some(slab) = self.veh_slab {
            for &e in &self.exclude_scratch {
                if let Some(idx) = slab.slot_of_ptr(e as usize) {
                    self.veh_excluded_bits.set(idx);
                }
            }
        }
        self.ped_excluded_bits.clear();
        if let Some(slab) = self.ped_slab {
            for &e in &self.exclude_scratch {
                if let Some(idx) = slab.slot_of_ptr(e as usize) {
                    self.ped_excluded_bits.set(idx);
                }
            }
        }

        let mut report = ClearStepReport::default();
        let max_destroys = self.config.max_destroys_per_tick;
        let slots_budget = self.config.slots_per_pool_per_tick;
        let mut destroyed_total = 0usize;
        let now = std::time::Instant::now();
        let grace = self.config.new_entity_grace;
        self.first_seen.prune(now);
        self.train_crew.retain(|_, t| now.saturating_duration_since(*t) < TRAIN_CREW_MEMORY);
        let cam = if self.config.keep_in_view {
            // No camera read: judge by distance from the player alone.
            Some(crate::camera::read_camera_frame(base, rvas).map_or((center, [0.0; 3]), |c| (c.pos, c.forward)))
        } else {
            None
        };
        let keep_in_view = self.config.keep_in_view;

        // 5. Incremental vehicle pool scan & destroy (ambient occupants first, then vehicle).
        if let Some(veh_slab) = self.veh_slab
            && !self.config.peds_only
            && destroyed_total < max_destroys
            && !budget.overrun()
        {
            let remaining = max_destroys - destroyed_total;
            let veh_bits = &self.veh_excluded_bits;
            let scanned = scan_ambient_candidates(
                &veh_slab,
                &mut self.veh_cursor,
                slots_budget,
                remaining,
                center,
                radius_m,
                rvas,
                |slot, _ent| veh_bits.test(slot),
                &mut self.cand_scratch,
            );
            report.slots_scanned += scanned as u32;

            // Iterate candidates by index so we can mutate `ped_excluded_bits` if needed.
            let cand_len = self.cand_scratch.len();
            for ci in 0..cand_len {
                if destroyed_total >= max_destroys || budget.overrun() {
                    break;
                }
                let cand = self.cand_scratch[ci];
                let veh_grace = if dist_sq(cand.pos, center) > NO_GRACE_BEYOND_M * NO_GRACE_BEYOND_M {
                    std::time::Duration::ZERO
                } else {
                    grace
                };
                if !self
                    .first_seen
                    .old_enough((cand.entity, cand.flags), now, veh_grace)
                {
                    continue;
                }
                let mut train = is_train_vehicle(&veh_slab, cand.entity as usize, rvas);
                if train {
                    report.trains_kept += 1;
                    report.train_pop_type = veh_slab
                        .read_field_in_entity::<u32>(cand.entity as usize, rvas.entity_pop_flags_off as usize)
                        .map(|w| ((w >> 18) & 0xF) as u8);
                } else if vehicle_class(&veh_slab, cand.entity as usize, rvas) == Some(EMERGENCY_CLASS) {
                    // Kept like a train: the car and everyone in it stay.
                    report.emergency_kept += 1;
                    train = true;
                } else if keep_in_view && may_be_in_view(cam, cand.pos) {
                    report.kept_in_view += 1;
                    self.cars_in_view[cand.pop as usize & 15] = self.cars_in_view[cand.pop as usize & 15].saturating_add(1);
                    continue;
                }

                // Inspect occupants if `get_veh_seat_mgr` is available.
                self.occupant_scratch.clear();
                let mut has_protected_occupant = train;
                if has_seat_mgr {
                    let seats = read_vehicle_seats(
                        gt,
                        base,
                        rvas,
                        Some(&veh_slab),
                        self.ped_slab.as_ref(),
                        cand.entity,
                    );
                    for occ in seats.occupants.into_iter().flatten() {
                        if (occ as usize) < USER_MIN_ADDR {
                            continue;
                        }
                        if self.is_in_exclude_sorted(occ)
                            || is_ped_a_player(gt, base, rvas, self.ped_slab.as_ref(), occ)
                        {
                            has_protected_occupant = true;
                        }
                        self.occupant_scratch.push(occ);
                    }
                }

                // Light World keeps parked cars; without a seat reader we can't tell, so keep all.
                if self.config.traffic_only && (!has_seat_mgr || self.occupant_scratch.is_empty()) {
                    continue;
                }

                if has_protected_occupant {
                    // 0.20.0: every kept car's people are remembered across steps (before: only a
                    // train's; the others were protected only in the step that scanned the car).
                    for &occ in &self.occupant_scratch {
                        self.train_crew.insert(occ, now);
                    }
                    // Protect everyone inside this vehicle from the ped pass too.
                    if let Some(ped_slab) = self.ped_slab {
                        for &occ in &self.occupant_scratch {
                            if let Some(idx) = ped_slab.slot_of_ptr(occ as usize) {
                                self.ped_excluded_bits.set(idx);
                            }
                        }
                    }
                    continue;
                }

                // Destroy ambient occupants first; only destroy the car if all occupants went cleanly.
                let mut all_occupants_ok = true;
                if !self.occupant_scratch.is_empty() {
                    if destroyed_total > 0
                        && destroyed_total + self.occupant_scratch.len() + 1 > max_destroys
                    {
                        continue;
                    }
                    for oi in 0..self.occupant_scratch.len() {
                        if destroyed_total >= max_destroys || budget.overrun() {
                            all_occupants_ok = false;
                            break;
                        }
                        let occ = self.occupant_scratch[oi];
                        let occ_slot = self
                            .ped_slab
                            .and_then(|s| s.slot_if_live(occ as usize, None));
                        if try_destroy_ped_checked(
                            gt,
                            base,
                            rvas,
                            self.ped_slab.as_ref(),
                            occ_slot,
                            occ,
                            fn_destroy_addr,
                        ) {
                            destroyed_total += 1;
                            report.peds_removed += 1;
                            if let Some((idx, _)) = occ_slot {
                                self.ped_excluded_bits.set(idx as usize);
                            }
                        } else {
                            all_occupants_ok = false;
                        }
                    }
                }

                if all_occupants_ok
                    && destroyed_total < max_destroys
                    && !budget.overrun()
                    && try_destroy_vehicle_checked(
                        gt,
                        base,
                        rvas,
                        &veh_slab,
                        cand.slot,
                        cand.flags,
                        cand.entity,
                        fn_destroy_addr,
                    )
                {
                    destroyed_total += 1;
                    report.vehicles_removed += 1;
                    report.vehs_by_pop[cand.pop as usize & 7] += 1;
                    if self.car_samples.len() < 8 {
                        let was = self.veh_types.get(&cand.entity).copied();
                        self.car_samples.push(format!(
                            "type {}{} at {:.0} m, {} inside",
                            cand.pop,
                            match was {
                                Some(t) if t != cand.pop => format!(" (was type {t})"),
                                Some(_) => String::new(),
                                None => " (new since the last census)".into(),
                            },
                            dist_sq(cand.pos, center).sqrt(),
                            self.occupant_scratch.len()
                        ));
                    }
                }
            }
        }

        // 6. Incremental ped pool scan & destroy (Light World: street walkers only).
        if let Some(ped_slab) = self.ped_slab
            && (!self.config.traffic_only || self.street_walker_models.is_some())
            && destroyed_total < max_destroys
            && !budget.overrun()
        {
            let remaining = max_destroys - destroyed_total;
            let ped_bits = &self.ped_excluded_bits;
            let scanned = scan_ambient_candidates(
                &ped_slab,
                &mut self.ped_cursor,
                slots_budget,
                remaining,
                center,
                radius_m,
                rvas,
                |slot, _ent| ped_bits.test(slot),
                &mut self.cand_scratch,
            );
            report.slots_scanned += scanned as u32;

            let cand_len = self.cand_scratch.len();
            for ci in 0..cand_len {
                if destroyed_total >= max_destroys || budget.overrun() {
                    break;
                }
                let cand = self.cand_scratch[ci];
                if !self
                    .first_seen
                    .old_enough((cand.entity, cand.flags), now, grace)
                {
                    continue;
                }
                if self.train_crew.contains_key(&cand.entity) {
                    continue;
                }
                if keep_in_view && may_be_in_view(cam, cand.pos) {
                    report.kept_in_view += 1;
                    continue;
                }
                if is_ped_a_player(gt, base, rvas, Some(&ped_slab), cand.entity) {
                    continue;
                }
                // Followers keep their own cars, so their drivers and passengers stay too.
                // 0.20.0: and nobody seated in a car is removed here in any mode: cars and their
                // people go together in the vehicle pass above (a seated ped deleted under a live
                // car is what a game script then reads in teardown and crashes on).
                let seated = ped_in_any_vehicle(gt, base, rvas, cand.entity);
                if seated == Some(true) || (self.config.peds_only && seated.is_none()) {
                    continue;
                }
                if self.config.traffic_only
                    && !self
                        .street_walker_models
                        .as_ref()
                        .is_some_and(|m| ped_is_street_walker(gt, base, rvas, cand.entity, m))
                {
                    continue;
                }
                if try_destroy_ped_checked(
                    gt,
                    base,
                    rvas,
                    Some(&ped_slab),
                    Some((cand.slot as u32, cand.flags)),
                    cand.entity,
                    fn_destroy_addr,
                ) {
                    destroyed_total += 1;
                    report.peds_removed += 1;
                    report.walkers_by_pop[cand.pop as usize & 7] += 1;
                }
            }
        }

        report
    }
}

/// A person walking the street: an ambient model, on foot, in no scenario (a shop customer,
/// a gang hangout pose) and in no role area (shop staff). Unknown answers keep the person.
pub fn is_street_walker(
    models: &std::collections::HashSet<u64>,
    model: Option<u64>,
    in_vehicle: Option<bool>,
    in_scenario: Option<bool>,
    role: Option<i32>,
) -> bool {
    model.is_some_and(|m| models.contains(&m)) && in_vehicle == Some(false) && in_scenario == Some(false) && role == Some(0)
}

/// [`is_street_walker`] with the answers read from the game.
fn ped_is_street_walker(gt: &GameThread, base: u64, rvas: &RvaTable, ped: u64, models: &std::collections::HashSet<u64>) -> bool {
    use crate::natives::{Arg, call, ret_bool, ret_i32, rva};
    let Some(h) = crate::entity::get_script_handle(gt, base, rvas, ped) else { return false };
    let one = |r: u64| call(gt, base, r, &[Arg::Handle(h)]);
    let model = one(rva::GET_ENTITY_MODEL).map(|r| r[0]);
    if !model.is_some_and(|m| models.contains(&m)) {
        return false;
    }
    is_street_walker(
        models,
        model,
        ped_in_any_vehicle(gt, base, rvas, ped),
        one(rva::IS_PED_USING_ANY_SCENARIO).map(ret_bool),
        one(rva::GET_ROLE_AREA_AMBIENT_TYPE_OF_PED).map(ret_i32),
    )
}

/// `IS_PED_IN_ANY_VEHICLE(ped, false)` through the script handler (`None`: no handle or no
/// address, so callers treat it as "maybe in a car").
pub fn ped_in_any_vehicle(gt: &GameThread, base: u64, rvas: &RvaTable, ped: u64) -> Option<bool> {
    use crate::natives::{Arg, call, ret_bool, rva};
    let h = crate::entity::get_script_handle(gt, base, rvas, ped)?;
    let r = rvas.get("native.is_ped_in_any_vehicle").unwrap_or(rva::IS_PED_IN_ANY_VEHICLE);
    call(gt, base, r, &[Arg::Handle(h), Arg::Bool(false)]).map(ret_bool)
}

/// The local player's ped pointer and position (`None` before the player exists).
pub fn local_player_ped_pos(base: u64, rvas: &RvaTable, ped_slab: Option<&PoolSlab>) -> Option<(u64, [f32; 3])> {
    let rva = lookup_rva(rvas, "local_player_ped", rvas.local_player_ped)?;
    let ped = veh_read::<u64>(resolve_addr(base, rva)?)?;
    if (ped as usize) < USER_MIN_ADDR {
        return None;
    }
    let pos = match ped_slab {
        Some(slab) => read_position_in_slab(slab, ped as usize, rvas).or_else(|| read_position_veh(ped as usize, rvas)),
        None => read_position_veh(ped as usize, rvas),
    }?;
    Some((ped, pos))
}

/// Checks `is_ped_a_player_by_id(entity_id)` when present in `rvas`.
pub fn is_ped_a_player(
    _gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    ped_slab: Option<&PoolSlab>,
    ped: u64,
) -> bool {
    let Some(fn_rva) = lookup_rva(rvas, "is_ped_a_player_by_id", rvas.fn_is_ped_a_player_by_id)
    else {
        return false;
    };
    let Some(fn_addr) = resolve_addr(base, fn_rva) else {
        return false;
    };
    let id = match ped_slab {
        Some(s) => s
            .read_field_in_entity::<u32>(ped as usize, rvas.ped_entity_id as usize)
            .or_else(|| {
                (ped as usize)
                    .checked_add(rvas.ped_entity_id as usize)
                    .and_then(veh_read::<u32>)
            }),
        None => (ped as usize)
            .checked_add(rvas.ped_entity_id as usize)
            .and_then(veh_read::<u32>),
    };
    let Some(id) = id.filter(|&i| i != 0) else {
        return false;
    };
    // SAFETY: verified leaf predicate `is_ped_a_player_by_id(u32 id) -> u8` on main thread.
    let f: extern "system" fn(u32) -> u8 = unsafe { core::mem::transmute(fn_addr) };
    f(id) != 0
}

/// Validates vehicle delete record (when present in `rvas`) and calls `destroy_entity(veh, 0)`.
#[allow(clippy::too_many_arguments)]
fn try_destroy_vehicle_checked(
    _gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    veh_slab: &PoolSlab,
    slot: usize,
    slot_flags: u32,
    veh: u64,
    fn_destroy_addr: usize,
) -> bool {
    if let Some(fn_rec_rva) = lookup_rva(rvas, "veh_delete_record", rvas.fn_veh_delete_record)
        && let Some(fn_rec_addr) = resolve_addr(base, fn_rec_rva)
    {
        let Some(id) =
            veh_slab.read_field_in_entity::<u32>(veh as usize, rvas.ped_entity_id as usize)
        else {
            return false;
        };
        if !veh_id_names_slot(id, slot as u32, slot_flags) {
            return false;
        }
        // SAFETY: verified leaf lookup `veh_delete_record(u32 id) -> record*` on main thread.
        let get_rec: extern "system" fn(u32) -> u64 = unsafe { core::mem::transmute(fn_rec_addr) };
        let rec = get_rec(id);
        if (rec as usize) < USER_MIN_ADDR {
            return false;
        }
        let Some(rec_flags) = veh_read::<u32>((rec + VEH_REC_FLAGS_OFF) as usize) else {
            return false;
        };
        let Some(rec_queued) = veh_read::<u32>((rec + VEH_REC_QUEUED_OFF) as usize) else {
            return false;
        };
        if (rec_flags & VEH_REC_REMOVING_MASK) != 0 || (rec_queued & 1) != 0 {
            return false;
        }
    }
    // SAFETY: verified deferred destruction `destroy_entity(CEntity*, 0)` on main thread.
    let id = veh_slab.read_field_in_entity::<u32>(veh as usize, rvas.ped_entity_id as usize).unwrap_or(0);
    crate::destroy_log::record(crate::destroy_log::Kind::Vehicle, veh, id, "ambient clear", 0);
    let destroy: extern "system" fn(u64, u8) = unsafe { core::mem::transmute(fn_destroy_addr) };
    destroy(veh, 0);
    true
}

/// Validates ped delete record (when present in `rvas`) and calls `destroy_entity(ped, 0)`.
fn try_destroy_ped_checked(
    _gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    ped_slab: Option<&PoolSlab>,
    slot_and_flags: Option<(u32, u32)>,
    ped: u64,
    fn_destroy_addr: usize,
) -> bool {
    if let Some(fn_rec_rva) = lookup_rva(rvas, "ped_delete_record", rvas.fn_ped_delete_record)
        && let Some(fn_rec_addr) = resolve_addr(base, fn_rec_rva)
    {
        let id = match ped_slab {
            Some(s) => s.read_field_in_entity::<u32>(ped as usize, rvas.ped_entity_id as usize),
            None => (ped as usize)
                .checked_add(rvas.ped_entity_id as usize)
                .and_then(veh_read::<u32>),
        };
        let Some(id) = id.filter(|&i| i != 0) else {
            return false;
        };
        if let Some((slot_idx, slot_flags)) = slot_and_flags
            && !ped_id_names_slot(id, slot_idx, slot_flags)
        {
            return false;
        }
        // SAFETY: verified leaf lookup `ped_delete_record(u32 id) -> record*` on main thread.
        let get_rec: extern "system" fn(u32) -> u64 = unsafe { core::mem::transmute(fn_rec_addr) };
        let rec = get_rec(id);
        let safe = (rec as usize) >= USER_MIN_ADDR
            && veh_read::<u8>((rec + ped_rvas::OFF_PED_DEL_REC_FLAGS) as usize)
                .zip(veh_read::<u32>((rec + ped_rvas::OFF_PED_DEL_REC_QUEUED) as usize))
                .is_some_and(|(fl, q)| is_ped_delete_record_safe(fl, q));
        if !safe {
            return false;
        }
    }
    // SAFETY: verified deferred destruction `destroy_entity(CEntity*, 0)` on main thread.
    let id = (ped as usize).checked_add(rvas.ped_entity_id as usize).and_then(veh_read::<u32>).unwrap_or(0);
    crate::destroy_log::record(crate::destroy_log::Kind::Ped, ped, id, "ambient clear", 0);
    let destroy: extern "system" fn(u64, u8) = unsafe { core::mem::transmute(fn_destroy_addr) };
    destroy(ped, 0);
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entity::pack_sector_pos;
    use crate::mem::VehGuard;
    use crate::pools::pack_gen_bits;
    use std::sync::Mutex;

    static DESTROYED_LOG: Mutex<Vec<u64>> = Mutex::new(Vec::new());
    static FAKE_SEAT_MGRS: Mutex<Vec<(u32, u64)>> = Mutex::new(Vec::new());
    static FAKE_PED_DEL_RECS: Mutex<Vec<(u32, u64)>> = Mutex::new(Vec::new());

    /// The stubs above are process-wide: tests that use them run one at a time.
    static STUB_SERIAL: Mutex<()> = Mutex::new(());

    #[must_use]
    fn reset_test_stubs() -> std::sync::MutexGuard<'static, ()> {
        let guard = STUB_SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        DESTROYED_LOG.lock().unwrap().clear();
        FAKE_SEAT_MGRS.lock().unwrap().clear();
        FAKE_PED_DEL_RECS.lock().unwrap().clear();
        guard
    }

    extern "system" fn stub_destroy_entity(ent: u64, _flag: u8) {
        DESTROYED_LOG.lock().unwrap().push(ent);
    }

    extern "system" fn stub_get_veh_seat_mgr(ent_id: u32) -> u64 {
        FAKE_SEAT_MGRS
            .lock()
            .unwrap()
            .iter()
            .find(|(id, _)| *id == ent_id)
            .map(|(_, ptr)| *ptr)
            .unwrap_or(0)
    }

    extern "system" fn stub_ped_delete_record(ent_id: u32) -> u64 {
        FAKE_PED_DEL_RECS
            .lock()
            .unwrap()
            .iter()
            .find(|(id, _)| *id == ent_id)
            .map(|(_, ptr)| *ptr)
            .unwrap_or(0)
    }

    fn rvas_from_pairs(pairs: &[(&str, u64)]) -> RvaTable {
        let mut json = String::from("{");
        for (i, (k, v)) in pairs.iter().enumerate() {
            if i > 0 {
                json.push(',');
            }
            json.push_str(&format!("\"{k}\": \"0x{v:x}\""));
        }
        json.push('}');
        RvaTable::from_json_str(&json, "test")
    }

    struct FakePool {
        storage: Vec<u8>,
        flags: Vec<u32>,
        elem_size: usize,
        max_count: usize,
        valid_mask: u32,
        header: [u8; 0x40],
        dummy_vtable: [u64; 4],
    }

    impl FakePool {
        fn new(max_count: usize, elem_size: usize, valid_mask: u32) -> Box<Self> {
            let mut p = Box::new(Self {
                storage: vec![0u8; max_count * elem_size],
                flags: vec![0u32; max_count],
                elem_size,
                max_count,
                valid_mask,
                header: [0u8; 0x40],
                dummy_vtable: [0x1111_2222_3333_4444; 4],
            });
            let s_ptr = p.storage.as_mut_ptr() as u64;
            let f_ptr = p.flags.as_mut_ptr() as u64;
            p.header[0x00..0x08].copy_from_slice(&s_ptr.to_le_bytes());
            p.header[0x08..0x0C].copy_from_slice(&(elem_size as u32).to_le_bytes());
            p.header[0x0C..0x10].copy_from_slice(&(max_count as u32).to_le_bytes());
            p.header[0x28..0x30].copy_from_slice(&f_ptr.to_le_bytes());
            p.header[0x30..0x34].copy_from_slice(&valid_mask.to_le_bytes());
            p
        }

        fn header_ptr(&self) -> u64 {
            self.header.as_ptr() as u64
        }

        fn entity_ptr(&self, slot: usize) -> u64 {
            (self.storage.as_ptr() as usize + slot * self.elem_size) as u64
        }

        fn set_entity(
            &mut self,
            slot: usize,
            generation: u16,
            pos: [f32; 3],
            ent_id: u32,
            pop_type: u8,
        ) -> u64 {
            let base = slot * self.elem_size;
            let vt_ptr = self.dummy_vtable.as_ptr() as u64;
            self.storage[base..base + 8].copy_from_slice(&vt_ptr.to_le_bytes());
            let packed = pack_sector_pos(pos);
            for (k, w) in packed.iter().enumerate() {
                let off = base + 0x70 + k * 4;
                self.storage[off..off + 4].copy_from_slice(&w.to_le_bytes());
            }
            self.storage[base + 0x9C..base + 0xA0].copy_from_slice(&ent_id.to_le_bytes());
            let pop_word = u32::from(pop_type & 0xF) << 18;
            self.storage[base + 0xE8..base + 0xEC].copy_from_slice(&pop_word.to_le_bytes());
            self.flags[slot] = self.valid_mask | pack_gen_bits(generation);
            self.entity_ptr(slot)
        }

        fn set_dead(&mut self, slot: usize) {
            self.flags[slot] = 0;
        }

        fn slab(&self) -> PoolSlab {
            PoolSlab::from_raw(
                self.header.as_ptr() as usize,
                self.storage.as_ptr() as usize,
                self.elem_size,
                self.max_count,
                self.flags.as_ptr() as usize,
                self.valid_mask,
            )
            .expect("valid fake slab")
        }
    }

    /// Builds a fake seat manager buffer (`list = sm + 0x40`) with raw handles in `seats`.
    fn make_fake_seat_mgr(seat_handles: &[u32]) -> Vec<u8> {
        let mut buf = vec![0u8; 0x100];
        let list = 0x40usize;
        buf[list] = 0; // driver_seat_raw = 0
        buf[list + 2] = (seat_handles.len().saturating_sub(1)) as u8; // last seat index
        for (i, &h) in seat_handles.iter().enumerate() {
            let off = list + 0x44 + i * 4;
            buf[off..off + 4].copy_from_slice(&h.to_le_bytes());
        }
        buf
    }

    fn ped_seat_handle(slot: usize, generation: u16) -> u32 {
        (slot as u32 & 0x1_FFFF) | pack_gen_bits(generation)
    }

    fn ped_entity_id(slot: usize, generation: u16) -> u32 {
        (slot as u32 & 0x1_FFFF) | (3u32 << 17) | (u32::from(generation) << 22)
    }

    #[test]
    fn density_setters_write_expected_globals_and_clamp() {
        let _veh_lock = crate::mem::veh_test_lock();
        let _veh = VehGuard::install().expect("install VEH");
        let gt = unsafe { GameThread::assert_current_thread() };

        let mut ped_floats = [1.0f32; 7]; // 6 per-frame + max_ambient_ped_density
        let mut veh_floats = [1.0f32; 5]; // random, on_roads, parked, cap_random, cap_parked
        let untouched_render_scale = 0.75f32;
        let base = USER_MIN_ADDR as u64;

        let addr_rva_mut = |ptr: *mut f32| (ptr as u64) - base;
        let rvas = rvas_from_pairs(&[
            ("ped_density_mult_1", addr_rva_mut(&raw mut ped_floats[0])),
            ("ped_density_mult_2", addr_rva_mut(&raw mut ped_floats[1])),
            ("ped_density_mult_3", addr_rva_mut(&raw mut ped_floats[2])),
            ("ped_density_mult_4", addr_rva_mut(&raw mut ped_floats[3])),
            ("ped_density_mult_5", addr_rva_mut(&raw mut ped_floats[4])),
            ("ped_density_mult_6", addr_rva_mut(&raw mut ped_floats[5])),
            ("max_ambient_ped_density", addr_rva_mut(&raw mut ped_floats[6])),
            ("veh_density_random_frame", addr_rva_mut(&raw mut veh_floats[0])),
            ("veh_density_on_roads_frame", addr_rva_mut(&raw mut veh_floats[1])),
            ("veh_density_parked_frame", addr_rva_mut(&raw mut veh_floats[2])),
            ("veh_density_cap_random", addr_rva_mut(&raw mut veh_floats[3])),
            ("veh_density_cap_parked", addr_rva_mut(&raw mut veh_floats[4])),
            (
                "veh_density_mult_1",
                ((&raw const untouched_render_scale) as u64) - base,
            ),
        ]);

        assert!(set_ped_density(&gt, base, &rvas, 0.0));
        assert!(set_vehicle_density(&gt, base, &rvas, 0.0));
        assert_eq!(ped_floats, [0.0; 7]);
        assert_eq!(veh_floats, [0.0; 5]);
        assert_eq!(
            untouched_render_scale, 0.75,
            "veh_density_mult_1 (render scale limit) must never be modified"
        );

        // Restore to 1.0.
        assert!(set_ped_density(&gt, base, &rvas, 1.0));
        assert!(set_vehicle_density(&gt, base, &rvas, 1.0));
        assert_eq!(ped_floats, [1.0; 7]);
        assert_eq!(veh_floats, [1.0; 5]);

        // Clamping: > 3.0 clamps to 3.0 (and max_ambient_ped_density clamps to 1.0); NaN -> 1.0.
        assert!(set_ped_density(&gt, base, &rvas, 9.0));
        assert_eq!(&ped_floats[..6], &[3.0; 6]);
        assert_eq!(ped_floats[6], 1.0);
        assert!(set_vehicle_density(&gt, base, &rvas, f32::NAN));
        assert_eq!(veh_floats, [1.0; 5]);
    }

    #[test]
    fn clear_skips_local_ped_local_vehicle_occupants_excluded_dead_tool_and_out_of_range() {
        let _veh_lock = crate::mem::veh_test_lock();
        let _veh = VehGuard::install().expect("install VEH");
        let gt = unsafe { GameThread::assert_current_thread() };
        let _serial = reset_test_stubs();

        let mut ped_pool = FakePool::new(32, 0x100, 0x8000_0000);
        let mut veh_pool = FakePool::new(32, 0x100, 0x8000_0000);

        let origin = [100.0, 200.0, 10.0];

        // Peds:
        let local_ped = ped_pool.set_entity(0, 1, origin, ped_entity_id(0, 1), 5);
        let local_car_passenger =
            ped_pool.set_entity(1, 2, [101.0, 200.0, 10.0], ped_entity_id(1, 2), 5);
        let remote_copy_ped =
            ped_pool.set_entity(2, 3, [110.0, 200.0, 10.0], ped_entity_id(2, 3), 6);
        let ambient_ped_near =
            ped_pool.set_entity(3, 4, [120.0, 200.0, 10.0], ped_entity_id(3, 4), 5);
        let _ambient_ped_far =
            ped_pool.set_entity(4, 5, [400.0, 200.0, 10.0], ped_entity_id(4, 5), 5);
        let _tool_ped =
            ped_pool.set_entity(5, 6, [105.0, 200.0, 10.0], ped_entity_id(5, 6), POPTYPE_TOOL);
        let dead_ped = ped_pool.set_entity(6, 7, [105.0, 200.0, 10.0], ped_entity_id(6, 7), 5);
        ped_pool.set_dead(6);
        let ambient_driver =
            ped_pool.set_entity(7, 8, [130.0, 200.0, 10.0], ped_entity_id(7, 8), 5);
        let friend_in_ambient_car =
            ped_pool.set_entity(8, 9, [135.0, 200.0, 10.0], ped_entity_id(8, 9), 5);

        // Vehicles:
        let local_veh = veh_pool.set_entity(0, 1, origin, 0x40000 | 0, 5);
        let remote_copy_veh = veh_pool.set_entity(1, 2, [112.0, 200.0, 10.0], 0x40000 | 1, 6);
        let ambient_veh_with_npc = veh_pool.set_entity(2, 3, [130.0, 200.0, 10.0], 0x40000 | 2, 5);
        let ambient_veh_with_excluded_occ =
            veh_pool.set_entity(3, 4, [135.0, 200.0, 10.0], 0x40000 | 3, 5);
        let _ambient_veh_far = veh_pool.set_entity(4, 5, [500.0, 200.0, 10.0], 0x40000 | 4, 5);
        let dead_veh = veh_pool.set_entity(5, 6, [108.0, 200.0, 10.0], 0x40000 | 5, 5);
        veh_pool.set_dead(5);

        // Seat managers:
        // - local_veh holds local_ped (slot 0, gen 1) + local_car_passenger (slot 1, gen 2).
        let sm_local = make_fake_seat_mgr(&[ped_seat_handle(0, 1), ped_seat_handle(1, 2)]);
        // - ambient_veh_with_npc holds ambient_driver (slot 7, gen 8).
        let sm_ambient = make_fake_seat_mgr(&[ped_seat_handle(7, 8)]);
        // - ambient_veh_with_excluded_occ holds remote_copy_ped (slot 2, gen 3) + slot 8.
        let sm_protected = make_fake_seat_mgr(&[ped_seat_handle(2, 3), ped_seat_handle(8, 9)]);

        {
            let mut tbl = FAKE_SEAT_MGRS.lock().unwrap();
            tbl.push((0x40000 | 0, sm_local.as_ptr() as u64));
            tbl.push((0x40000 | 2, sm_ambient.as_ptr() as u64));
            tbl.push((0x40000 | 3, sm_protected.as_ptr() as u64));
        }

        let mut local_ped_global: u64 = local_ped;
        let mut current_veh_global: u64 = local_veh;
        let mut ped_pool_global: u64 = ped_pool.header_ptr();
        let mut veh_pool_global: u64 = veh_pool.header_ptr();

        let base = USER_MIN_ADDR as u64;
        let rvas = rvas_from_pairs(&[
            ("local_player_ped", (&raw mut local_ped_global as u64) - base),
            ("current_vehicle", (&raw mut current_veh_global as u64) - base),
            ("ped_pool", (&raw mut ped_pool_global as u64) - base),
            ("vehicle_pool", (&raw mut veh_pool_global as u64) - base),
            ("destroy_entity", (stub_destroy_entity as *const () as usize as u64) - base),
            ("get_veh_seat_mgr", (stub_get_veh_seat_mgr as *const () as usize as u64) - base),
        ]);

        let mut clearer = AmbientClearer::new(ClearConfig {
            new_entity_grace: std::time::Duration::ZERO,
            slots_per_pool_per_tick: 32,
            max_destroys_per_tick: 16,
            traffic_only: false,
            peds_only: false,
            keep_in_view: false,
        });
        let mut budget = FrameBudget::start_frame();
        let exclude = [remote_copy_ped, remote_copy_veh];

        let report = clearer.step(&gt, base, &rvas, 150.0, &exclude, &mut budget);
        let destroyed = DESTROYED_LOG.lock().unwrap().clone();

        // Must destroy: ambient_driver BEFORE ambient_veh_with_npc, plus ambient_ped_near.
        assert_eq!(report.vehicles_removed, 1);
        assert_eq!(report.peds_removed, 2);
        assert_eq!(destroyed, vec![ambient_driver, ambient_veh_with_npc, ambient_ped_near]);
        // 0.20.0: a kept car's people stay protected in later steps too, not only this one.
        assert!(clearer.train_crew.contains_key(&friend_in_ambient_car));
        assert!(clearer.train_crew.contains_key(&remote_copy_ped));

        // Never destroy any protected, dead, tool, or out-of-range entity.
        for must_keep in [
            local_ped,
            local_car_passenger,
            remote_copy_ped,
            dead_ped,
            local_veh,
            remote_copy_veh,
            ambient_veh_with_excluded_occ,
            dead_veh,
        ] {
            assert!(
                !destroyed.contains(&must_keep),
                "protected/invalid entity 0x{must_keep:x} must never be destroyed"
            );
        }

        // Light World: the same street plus an empty parked car. Only the moving car and its
        // driver go; the parked car and the person on foot stay.
        let parked = veh_pool.set_entity(6, 7, [125.0, 200.0, 10.0], 0x40000 | 6, 5);
        DESTROYED_LOG.lock().unwrap().clear();
        let mut light = AmbientClearer::new(ClearConfig {
            new_entity_grace: std::time::Duration::ZERO,
            slots_per_pool_per_tick: 32,
            max_destroys_per_tick: 16,
            traffic_only: true,
            peds_only: false,
            keep_in_view: false,
        });
        let r = light.step(&gt, base, &rvas, 150.0, &exclude, &mut FrameBudget::start_frame());
        let destroyed = DESTROYED_LOG.lock().unwrap().clone();
        assert_eq!(destroyed, vec![ambient_driver, ambient_veh_with_npc]);
        assert_eq!((r.vehicles_removed, r.peds_removed), (1, 1));
        assert!(!destroyed.contains(&parked) && !destroyed.contains(&ambient_ped_near));

        // A long grace still protects a new car 30 m away (it may be a menu spawn), but a new car
        // farther than NO_GRACE_BEYOND_M is game traffic and goes on first sight.
        DESTROYED_LOG.lock().unwrap().clear();
        let cfg = ClearConfig {
            new_entity_grace: std::time::Duration::from_secs(3600),
            slots_per_pool_per_tick: 32,
            max_destroys_per_tick: 16,
            traffic_only: true,
            peds_only: false,
            keep_in_view: false,
        };
        let mut graced = AmbientClearer::new(cfg);
        graced.step(&gt, base, &rvas, 150.0, &exclude, &mut FrameBudget::start_frame());
        assert!(DESTROYED_LOG.lock().unwrap().is_empty(), "a new car 30 m away keeps its grace");
        let moved = veh_pool.set_entity(2, 3, [100.0 + NO_GRACE_BEYOND_M + 30.0, 200.0, 10.0], 0x40000 | 2, 5);
        let mut graced = AmbientClearer::new(cfg);
        graced.step(&gt, base, &rvas, 150.0, &exclude, &mut FrameBudget::start_frame());
        assert!(DESTROYED_LOG.lock().unwrap().contains(&moved), "a new car far away goes at once");
    }

    #[test]
    fn only_free_walking_ambient_people_are_street_walkers() {
        let models: std::collections::HashSet<u64> = [0xA].into();
        let walk = |m, v, s, r| is_street_walker(&models, m, v, s, r);
        assert!(walk(Some(0xA), Some(false), Some(false), Some(0)));
        assert!(!walk(Some(0xB), Some(false), Some(false), Some(0)), "gang, shop staff, police: not in the set");
        assert!(!walk(Some(0xA), Some(true), Some(false), Some(0)), "in a car");
        assert!(!walk(Some(0xA), Some(false), Some(true), Some(0)), "scenario: customer or hangout");
        assert!(!walk(Some(0xA), Some(false), Some(false), Some(3)), "role area");
        assert!(!walk(None, Some(false), Some(false), Some(0)) && !walk(Some(0xA), None, Some(false), Some(0)));
        assert!(!walk(Some(0xA), Some(false), None, Some(0)) && !walk(Some(0xA), Some(false), Some(false), None));
    }

    #[test]
    fn incremental_cursor_walks_bounded_slice_and_respects_ped_delete_record_guard() {
        let _veh_lock = crate::mem::veh_test_lock();
        let _veh = VehGuard::install().expect("install VEH");
        let gt = unsafe { GameThread::assert_current_thread() };
        let _serial = reset_test_stubs();

        let mut ped_pool = FakePool::new(16, 0x100, 0x8000_0000);
        let origin = [0.0, 0.0, 0.0];
        let local_ped = ped_pool.set_entity(0, 1, origin, ped_entity_id(0, 1), 5);
        // Slot 2: unsafe delete record (removing flag set -> must skip!)
        let unsafe_id = ped_entity_id(2, 1);
        let unsafe_ped = ped_pool.set_entity(2, 1, [10.0, 0.0, 0.0], unsafe_id, 5);
        // Slot 10: safe delete record -> reached only on second slice (slots_per_pool = 8).
        let safe_id = ped_entity_id(10, 2);
        let safe_ped = ped_pool.set_entity(10, 2, [15.0, 0.0, 0.0], safe_id, 5);

        let mut rec_unsafe = [0u8; 0x20];
        rec_unsafe[ped_rvas::OFF_PED_DEL_REC_FLAGS as usize] = 0x02; // already removing
        let rec_safe = [0u8; 0x20]; // flags=0, queued=0 -> safe

        {
            let mut tbl = FAKE_PED_DEL_RECS.lock().unwrap();
            tbl.push((unsafe_id, rec_unsafe.as_ptr() as u64));
            tbl.push((safe_id, rec_safe.as_ptr() as u64));
        }

        let mut local_ped_global: u64 = local_ped;
        let mut ped_pool_global: u64 = ped_pool.header_ptr();
        let base = USER_MIN_ADDR as u64;
        let rvas = rvas_from_pairs(&[
            ("local_player_ped", (&raw mut local_ped_global as u64) - base),
            ("ped_pool", (&raw mut ped_pool_global as u64) - base),
            ("destroy_entity", (stub_destroy_entity as *const () as usize as u64) - base),
            ("ped_delete_record", (stub_ped_delete_record as *const () as usize as u64) - base),
        ]);

        let mut clearer = AmbientClearer::new(ClearConfig {
            new_entity_grace: std::time::Duration::ZERO,
            slots_per_pool_per_tick: 8,
            max_destroys_per_tick: 8,
            traffic_only: false,
            peds_only: false,
            keep_in_view: false,
        });
        let mut budget = FrameBudget::start_frame();

        // Slice 1 (slots 0..8): skips local_ped (0), skips unsafe_ped (2); slot 10 not visited yet.
        let r1 = clearer.step(&gt, base, &rvas, 150.0, &[], &mut budget);
        assert_eq!(clearer.ped_cursor(), 8);
        assert_eq!(r1.peds_removed, 0);
        assert!(DESTROYED_LOG.lock().unwrap().is_empty());

        // Slice 2 (slots 8..16): reaches safe_ped (10) and destroys it, wrapping cursor to 0.
        let r2 = clearer.step(&gt, base, &rvas, 150.0, &[], &mut budget);
        assert_eq!(clearer.ped_cursor(), 0);
        assert_eq!(r2.peds_removed, 1);
        let destroyed = DESTROYED_LOG.lock().unwrap().clone();
        assert_eq!(destroyed, vec![safe_ped]);
        assert!(!destroyed.contains(&unsafe_ped));
    }

    #[test]
    fn new_entities_get_a_grace_period_and_reused_slots_start_over() {
        use std::time::{Duration, Instant};
        let mut t = super::AgeTracker::default();
        let t0 = Instant::now();
        let g = super::NEW_ENTITY_GRACE;
        assert!(!t.old_enough((0x1000, 7), t0, g), "brand new");
        assert!(!t.old_enough((0x1000, 7), t0 + g - Duration::from_millis(1), g));
        assert!(t.old_enough((0x1000, 7), t0 + g, g), "after grace");
        assert!(!t.old_enough((0x1000, 8), t0 + g, g), "same address, new generation");
    }

    #[test]
    fn only_what_the_camera_cannot_show_is_deleted() {
        use super::{VIEW_KEEP_M, may_be_in_view};
        let cam = Some(([0.0, 0.0, 0.0], [0.0, 1.0, 0.0]));
        assert!(may_be_in_view(cam, [0.0, 50.0, 0.0]), "ahead");
        assert!(may_be_in_view(cam, [40.0, 30.0, 0.0]), "ahead to the side (53 degrees)");
        assert!(!may_be_in_view(cam, [0.0, -30.0, 0.0]), "behind");
        assert!(!may_be_in_view(cam, [30.0, -1.0, 0.0]), "beside, past the edge");
        assert!(!may_be_in_view(cam, [0.0, VIEW_KEEP_M + 1.0, 0.0]), "ahead but too far");
        let no_dir = Some(([0.0, 0.0, 0.0], [0.0; 3]));
        assert!(may_be_in_view(no_dir, [0.0, -30.0, 0.0]), "direction unknown: keep everything near");
        assert!(!may_be_in_view(no_dir, [0.0, VIEW_KEEP_M + 1.0, 0.0]));
        assert!(may_be_in_view(None, [0.0, VIEW_KEEP_M + 1.0, 0.0]), "None keeps everything");
    }

    #[test]
    fn trains_are_told_apart_by_their_model_info() {
        use super::is_train_model_info as t;
        assert!(t(Some(5), Some(12)) && t(Some(0x85), Some(13)), "vehicle model, type 12/13");
        assert!(!t(Some(5), Some(0)), "car");
        assert!(!t(Some(5), Some(5)), "heli");
        assert!(!t(Some(5), Some(14)));
        assert!(!t(Some(3), Some(12)), "not a vehicle model");
        assert!(!t(None, Some(12)) && !t(Some(5), None), "unreadable");
    }

    #[test]
    fn only_ambient_pop_types_are_clearable() {
        for t in 1u8..=5 {
            assert!(super::is_ambient_pop_type(t), "ambient type {t}");
        }
        for t in [0u8, 6, 7, 8, 9, 10, 15] {
            assert!(!super::is_ambient_pop_type(t), "protected type {t}");
        }
    }

    #[test]
    fn scan_ambient_candidates_skip_rules_on_fake_slab() {
        let mut pool = FakePool::new(8, 0x100, 0x8000_0000);
        let rvas = RvaTable::default();
        let center = [10.0, 20.0, 5.0];

        let e_local = pool.set_entity(0, 1, center, 1, 5);
        let e_excluded = pool.set_entity(1, 1, [12.0, 20.0, 5.0], 2, 5);
        let e_ambient = pool.set_entity(2, 1, [30.0, 20.0, 5.0], 3, 5);
        let _e_dead = pool.set_entity(3, 1, [15.0, 20.0, 5.0], 4, 5);
        pool.set_dead(3);
        let _e_far = pool.set_entity(4, 1, [500.0, 20.0, 5.0], 5, 5);

        let slab = pool.slab();
        let mut cursor = 0usize;
        let mut out = Vec::new();
        let scanned = scan_ambient_candidates(
            &slab,
            &mut cursor,
            8,
            8,
            center,
            150.0,
            &rvas,
            |_slot, ent| ent == e_local || ent == e_excluded,
            &mut out,
        );
        assert_eq!(scanned, 8);
        assert_eq!(cursor, 0);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].entity, e_ambient);
    }

    #[test]
    fn config_rvas_json_exposes_all_population_keys() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("config")
            .join("rvas.json");
        let rvas = RvaTable::load_from_file(&path).expect("load config/rvas.json");
        for key in [
            "local_player_ped",
            "current_vehicle",
            "ped_pool",
            "vehicle_pool",
            "ped_density_mult_1",
            "ped_density_mult_2",
            "ped_density_mult_3",
            "ped_density_mult_4",
            "ped_density_mult_5",
            "ped_density_mult_6",
            "max_ambient_ped_density",
            "veh_density_random_frame",
            "veh_density_on_roads_frame",
            "veh_density_parked_frame",
            "veh_density_cap_random",
            "veh_density_cap_parked",
            "destroy_entity",
            "ped_delete_record",
            "veh_delete_record",
            "get_veh_seat_mgr",
            "is_ped_a_player_by_id",
        ] {
            assert!(
                rvas.get(key).is_some(),
                "expected non-zero RVA for '{key}' in config/rvas.json"
            );
        }
    }
}
