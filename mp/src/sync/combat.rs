// SPDX-License-Identifier: GPL-3.0-or-later
//! Player-vs-player combat: the host's PvP switch, shooter-side hit reports, victim-side damage,
//! death attribution and the per-player kill counter.
//!
//! Health stays victim-authoritative: a shooter only *reports* how much health its bullets took
//! from a remote copy (`PlayerHit`), the victim applies that to its own ped, and the victim alone
//! announces its death (`Death { killer_id }`). The server drops hits unless the host enabled PvP.
//!
//! This file is pure logic (no game memory); `players.rs` feeds it game readings.

use std::collections::HashMap;
use std::sync::Mutex;
#[cfg(not(test))]
use std::sync::atomic::AtomicU32;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use vicelink_mp_proto::MAX_HIT_DAMAGE;

/// Copy damage counts as ours only if we fired this recently.
/// A copy hurt while we punch is ours only when it is this close.
pub const MELEE_RANGE_M: f32 = 3.5;
pub const SHOT_ATTRIBUTION_WINDOW: Duration = Duration::from_millis(1_000);
/// Big drops (explosions, thrown weapons) count as ours this long after we attacked:
/// a grenade lands seconds after the throw.
pub const EXPLOSIVE_ATTRIBUTION_WINDOW: Duration = Duration::from_secs(5);
/// A health drop at least this big is treated as an explosion for attribution.
pub const EXPLOSIVE_MIN_DROP: f32 = 40.0;
/// A death credits the last attacker who hit us within this window.
pub const KILL_CREDIT_WINDOW: Duration = Duration::from_secs(10);
/// After the local player comes back from a death, hits are ignored this long.
pub const SPAWN_PROTECTION: Duration = Duration::from_secs(5);
/// How long the "you killed / killed by" notice stays on screen.
pub const NOTICE_DURATION: Duration = Duration::from_secs(4);
/// How often [`CombatState::summary_due`] writes a counters line to the log.
pub const SUMMARY_INTERVAL: Duration = Duration::from_secs(30);
/// How long a hit's health is checked against the plan ([`CombatState::health_fix`]).
pub const HIT_CHECK_WINDOW: Duration = Duration::from_millis(500);
/// Health drops smaller than this are float noise, not hits.
const MIN_REPORTED_DAMAGE: f32 = 1.0;

static HOST_PVP: AtomicBool = AtomicBool::new(false);
/// Until when another player's mirrored rocket may still blow up here (0.22.0).
static BLAST_UNTIL: Mutex<Option<Instant>> = Mutex::new(None);
/// How long after a mirrored rocket is fired its blast is not ours to report: the rocket's
/// flight plus the blast.
pub const MIRRORED_BLAST_WINDOW: Duration = Duration::from_secs(4);

/// Another player's rocket was fired here from their copy (a real rocket, so cars, people and
/// sound match). Its shooter's game reports whom it hit; until [`MIRRORED_BLAST_WINDOW`] ends,
/// damage it does here is not sent again and our own player ignores explosions.
pub fn note_mirrored_blast(now: Instant) {
    note_mirrored_blast_for(now, MIRRORED_BLAST_WINDOW);
}

/// A thrown grenade burns its fuse first (0.25.0): a longer window.
pub const MIRRORED_THROW_WINDOW: Duration = Duration::from_secs(7);

/// [`note_mirrored_blast`] for `window`; never shortens a window already running.
pub fn note_mirrored_blast_for(now: Instant, window: Duration) {
    let mut g = BLAST_UNTIL.lock().unwrap_or_else(|e| e.into_inner());
    let until = now + window;
    if g.is_none_or(|t| t < until) {
        *g = Some(until);
    }
}

/// The body we made ignore explosions (0 = none). Kept outside [`CombatState`] so a reset can
/// never leave a player proof for good.
pub static EXPLOSION_PROOF_BODY: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub fn mirrored_blast_active(now: Instant) -> bool {
    BLAST_UNTIL.lock().unwrap_or_else(|e| e.into_inner()).is_some_and(|t| now < t)
}
#[cfg(not(test))]
static SESSION_PVP: AtomicBool = AtomicBool::new(false);
// Tests run in parallel threads: each gets its own flag, so a world test turning PvP on never
// adds K / D to another test's Players page.
#[cfg(test)]
thread_local! {
    static SESSION_PVP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}
/// Per-player score shared with the UI thread (Players page).
#[cfg(not(test))]
static SCORES: Mutex<Option<HashMap<u16, Score>>> = Mutex::new(None);
#[cfg(test)]
thread_local! {
    static SCORES: std::cell::RefCell<Option<HashMap<u16, Score>>> = const { std::cell::RefCell::new(None) };
}

/// Host's own `[server] pvp` preference (from `mp.ini` / Settings).
pub fn set_host_pvp_setting(enabled: bool) {
    HOST_PVP.store(enabled, Ordering::Release);
}

pub fn host_pvp_setting() -> bool {
    HOST_PVP.load(Ordering::Acquire)
}

/// Whether PvP is active in the current session (host's flag, as last broadcast or received).
pub fn set_session_pvp(enabled: bool) {
    #[cfg(not(test))]
    SESSION_PVP.store(enabled, Ordering::Release);
    #[cfg(test)]
    SESSION_PVP.with(|c| c.set(enabled));
}

pub fn session_pvp() -> bool {
    #[cfg(not(test))]
    return SESSION_PVP.load(Ordering::Acquire);
    #[cfg(test)]
    SESSION_PVP.with(std::cell::Cell::get)
}

/// Whether hits between us and `player_id` count (0.7.0): in a duel only our opponent, and
/// nobody in someone else's duel; otherwise the host's PvP switch. The server applies the same rule.
pub fn pvp_with(player_id: u16) -> bool {
    // Team Deathmatch (0.25.0): only the other team, whatever PvP says.
    crate::tdm::pvp_with(player_id).unwrap_or_else(|| crate::duel::pvp_with(player_id, session_pvp()))
}

/// Whether anyone can hurt us right now (PvP on, or we are in a duel).
pub fn any_pvp() -> bool {
    crate::tdm::any_pvp() || crate::duel::any_pvp(session_pvp())
}

/// Kills and deaths between the local player and one other player.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Score {
    /// Times we killed this player.
    pub kills: u32,
    /// Times this player killed us.
    pub deaths: u32,
}

/// Score against `player_id` for the UI (zero when none yet).
pub fn score_for(player_id: u16) -> Score {
    let get = |m: &Option<HashMap<u16, Score>>| m.as_ref().and_then(|m| m.get(&player_id).copied()).unwrap_or_default();
    #[cfg(not(test))]
    return get(&SCORES.lock().unwrap_or_else(|e| e.into_inner()));
    #[cfg(test)]
    SCORES.with(|m| get(&m.borrow()))
}

/// Last `(hp, max, armour)` each remote player reported (`Health` events), for nameplates.
static REMOTE_HEALTH: Mutex<Option<HashMap<u16, (u16, u16, u16)>>> = Mutex::new(None);
/// Minimum gap between two of our own `Health` events.
pub const HEALTH_SEND_INTERVAL: Duration = Duration::from_millis(200);

pub fn set_remote_health(player_id: u16, hp: u16, max: u16, armor: u16) {
    REMOTE_HEALTH.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).insert(player_id, (hp, max, armor));
}

/// `player_id`'s armour for the nameplate bar, `0..=100` (a full vest is 100).
pub fn remote_armor_pct(player_id: u16) -> Option<u8> {
    let g = REMOTE_HEALTH.lock().unwrap_or_else(|e| e.into_inner());
    let &(_, _, armor) = g.as_ref()?.get(&player_id)?;
    Some(armor.min(100) as u8)
}

/// Last `(hp, max)` `player_id` reported.
pub fn remote_health(player_id: u16) -> Option<(u16, u16)> {
    REMOTE_HEALTH.lock().unwrap_or_else(|e| e.into_inner()).as_ref()?.get(&player_id).map(|&(hp, max, _)| (hp, max))
}

/// Kill-feed text: "A killed B [Girardi ES9]" (no tag when the weapon is unknown).
pub fn kill_line(killer: &str, victim: &str, weapon_hash: u32) -> String {
    if weapon_hash == 0 {
        return format!("{killer} killed {victim}");
    }
    format!(
        "{killer} killed {victim} [{}{}]",
        crate::weapons::icon_text(weapon_hash),
        crate::weapons::display_name(weapon_hash)
    )
}

/// 0.21.0: a PvP-shootable copy gets this much health, so our hits never kill it here. The
/// 0.20.0 log showed one W-22, knife or shotgun hit taking the whole 150 of a copy ("copy lost
/// 150 of 150"): the copy died and was deleted and made again in the same frame (seen as a
/// burst, a full fall, or the player vanishing), while the victim's game only took the capped
/// share. Only the victim's own death (their `Dead` state) kills the copy now.
pub const COPY_HEALTH_POOL: f32 = 2000.0;

/// Largest share of the victim's max health one hit may take. GTA takedowns and the copy dying at
/// once sent the whole bar (1.0.2 test: "hit for 130", "took 130 damage 127->0").
pub const MAX_HIT_SHARE: f32 = 0.4;

/// Share of our max health a fist or melee blow must take to knock us down (0.22.0).
pub const KNOCKDOWN_SHARE: f32 = 0.3;

/// Bare fists take half (0.22.0): the shooter measures a punch on a copy, which the game treats
/// as a person in the street (a 150-health body loses 30-40 a punch); three punches killed a
/// player in the 0.21.0 test. Other weapons are unchanged.
pub fn fist_damage(damage: u16, weapon_hash: u32) -> u16 {
    if weapon_hash != 0 && crate::weapons::class_of(weapon_hash) == Some(crate::weapons::WeaponClass::Unarmed) {
        damage.div_ceil(2).max(1)
    } else {
        damage
    }
}

/// Damage the shooter measured on the copy (whose max health is `copy_max`), as damage on the
/// victim's real bar (`victim_max`): copies of NPC models have other max health than the player.
pub fn scale_hit_damage(drop: u16, copy_max: f32, victim_max: Option<u16>) -> u16 {
    let Some(vmax) = victim_max.filter(|m| *m > 0) else { return drop };
    if !copy_max.is_finite() || copy_max < 1.0 {
        return drop;
    }
    let scaled = (f32::from(drop) * f32::from(vmax) / copy_max).round();
    (scaled as u16).clamp(1, MAX_HIT_DAMAGE)
}

/// A gun whose headshot the game makes critical (a kill): not fists, melee, thrown or tools.
pub fn is_critical_gun(weapon_hash: u32) -> bool {
    use crate::weapons::WeaponClass as C;
    matches!(
        crate::weapons::class_of(weapon_hash),
        Some(C::Pistol | C::Revolver | C::Smg | C::Rifle | C::Shotgun | C::Sniper | C::Heavy)
    )
}

/// Health percent of `player_id`, if they reported one.
pub fn remote_health_pct(player_id: u16) -> Option<u8> {
    let g = REMOTE_HEALTH.lock().unwrap_or_else(|e| e.into_inner());
    let &(hp, max, _) = g.as_ref()?.get(&player_id)?;
    Some(((u32::from(hp) * 100 + u32::from(max) / 2) / u32::from(max.max(1))).min(100) as u8)
}

pub fn forget_remote_health(player_id: Option<u16>) {
    let mut g = REMOTE_HEALTH.lock().unwrap_or_else(|e| e.into_inner());
    match (g.as_mut(), player_id) {
        (Some(m), Some(id)) => {
            m.remove(&id);
        }
        (Some(m), None) => m.clear(),
        _ => {}
    }
}

/// Session-wide PvP kills/deaths of every player (from `Death` events), for the Scoreboard.
#[cfg(not(test))]
static BOARD: Mutex<Option<HashMap<u16, Score>>> = Mutex::new(None);
/// Bumped on every board change so the menu knows to redraw.
#[cfg(not(test))]
static BOARD_REV: AtomicU32 = AtomicU32::new(0);
// Per test thread, like SCORES: one test's kills never redraw another test's menu.
#[cfg(test)]
thread_local! {
    static BOARD: std::cell::RefCell<(Option<HashMap<u16, Score>>, u32)> = const { std::cell::RefCell::new((None, 0)) };
}

/// Every player's PvP score this session.
pub fn board() -> HashMap<u16, Score> {
    #[cfg(not(test))]
    return BOARD.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_default();
    #[cfg(test)]
    BOARD.with(|b| b.borrow().0.clone().unwrap_or_default())
}

pub fn board_revision() -> u32 {
    #[cfg(not(test))]
    return BOARD_REV.load(Ordering::Acquire);
    #[cfg(test)]
    BOARD.with(|b| b.borrow().1)
}

fn publish_board(board: &HashMap<u16, Score>) {
    #[cfg(not(test))]
    {
        *BOARD.lock().unwrap_or_else(|e| e.into_inner()) = Some(board.clone());
        BOARD_REV.fetch_add(1, Ordering::AcqRel);
    }
    #[cfg(test)]
    BOARD.with(|b| {
        let mut b = b.borrow_mut();
        b.0 = Some(board.clone());
        b.1 = b.1.wrapping_add(1);
    });
}

fn publish_scores(scores: &HashMap<u16, Score>) {
    #[cfg(not(test))]
    {
        *SCORES.lock().unwrap_or_else(|e| e.into_inner()) = Some(scores.clone());
    }
    #[cfg(test)]
    SCORES.with(|m| *m.borrow_mut() = Some(scores.clone()));
}

/// Running totals written to the log so a shared log shows what PvP actually did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CombatCounters {
    pub hits_sent: u32,
    pub hits_received: u32,
    pub hits_ignored: u32,
    /// Why hits were ignored: PvP off, spawn protection, already dead.
    pub ignored_pvp_off: u32,
    pub ignored_spawn_protection: u32,
    pub ignored_dead: u32,
    pub damage_taken: u32,
    pub deaths: u32,
    pub kills: u32,
    pub bullets_mirrored: u32,
}

/// Game-thread combat state owned by the player sync module.
#[derive(Debug, Default)]
pub struct CombatState {
    pub counters: CombatCounters,
    /// Frames on which the game was slowed (death, focus, crash) and we put it back to normal.
    pub slowmo_fixes: u32,
    logged_counters: CombatCounters,
    last_summary: Option<Instant>,
    /// Set once the startup capability line has been logged.
    pub reported_caps: bool,
    local_id: u16,
    last_local_shot: Option<(Instant, u32)>,
    /// Last punch / melee swing (credited only to copies within [`MELEE_RANGE_M`]).
    last_local_melee: Option<(Instant, u32)>,
    /// Last health read per player's copy, with the copy entity it was read from: a new copy
    /// (respawn or model swap) starts a new baseline instead of reading as damage.
    copy_health: HashMap<u16, (u64, f32)>,
    /// Max health a copy had before we raised it to [`COPY_HEALTH_POOL`] (0.21.0), per copy entity.
    copy_nominal_max: HashMap<u16, (u64, f32)>,
    /// Copy entity whose health pool we already tried to raise (one try per copy).
    copy_pool_tried: HashMap<u16, u64>,
    pending_damage: f32,
    /// Our own max health, from the last local read (caps incoming hits).
    local_max_health: f32,
    last_attacker: Option<(u16, Instant, u32)>,
    /// Bone of the last hit we took (0.21.0, `0` = unknown), for the game's own hit reaction.
    last_hit_bone: u32,
    /// The last hit given to the game's damage: `(health before, planned health, armour, when)`.
    hit_check: Option<(f32, f32, f32, Instant)>,
    local_dead: bool,
    /// When the local player last came back to life (spawn protection).
    revived_at: Option<Instant>,
    scores: HashMap<u16, Score>,
    /// Session-wide score of every player (see [`board`]).
    board: HashMap<u16, Score>,
    notice: Option<(String, Instant)>,
    /// Copy entity -> whether its damage proofs currently let bullets through (PvP).
    /// Proof mode applied per copy: `0` full, `1` bullets only (0.18.0 zone owner), `2` none (PvP).
    copy_armour: HashMap<u16, (u64, u8)>,
    copy_weapons: HashMap<u16, CopyWeapon>,
    /// Last weapon the local player held, for the `[weapons]` log line.
    pub last_local_weapon: u32,
    /// Whether the local player was firing last tick (rising edge goes to the log).
    pub local_firing: bool,
    /// Attack button (mouse / right trigger) held this frame.
    pub local_attack: bool,
    last_sent_health: Option<(u16, u16, u16)>,
    health_sent_at: Option<Instant>,
}

/// Weapon in the hand of one remote player's copy.
#[derive(Debug, Default)]
struct CopyWeapon {
    entity: u64,
    held: u32,
    tried_at: Option<Instant>,
    failed_logged: u32,
    verified_at: Option<Instant>,
    /// Equip attempts for `tries_for` not yet confirmed by a read-back (0.20.0 bound).
    tries: u8,
    tries_for: u32,
    /// Set when `tries` reached the cap; taken once for the log line.
    gave_up_note: bool,
}

/// 0.20.0: a weapon the game will not give the copy, or that never shows up in its hand, is
/// tried this many times, then left until the player picks another weapon or a new copy is made
/// (before: every 250 ms / 3 s forever).
pub const WEAPON_MAX_TRIES: u8 = 8;

/// Retry delay for a weapon the game refused to give.
pub const WEAPON_RETRY: Duration = Duration::from_millis(250);
/// How often a copy's real weapon is read back (0.3.0: copies seen holding a gun the player did not).
pub const WEAPON_VERIFY: Duration = Duration::from_secs(3);
/// After a give, the first read-back comes this soon (0.8.0 log: a copy showed the old weapon
/// for 1.7 s until the 3 s check noticed the equip had not taken).
pub const WEAPON_CHECK_AFTER_GIVE: Duration = Duration::from_millis(500);

impl CombatState {
    /// Clears everything for a new session (or `local_id = 0` when it ends).
    pub fn reset(&mut self, local_id: u16) {
        *self = Self { local_id, ..Self::default() };
        publish_scores(&self.scores);
        publish_board(&self.board);
    }

    /// The local player is firing (or throwing) `weapon_hash` right now.
    pub fn note_local_firing(&mut self, now: Instant, weapon_hash: u32) {
        self.last_local_shot = Some((now, weapon_hash));
    }

    /// The local player is punching / swinging a melee weapon right now.
    pub fn note_local_melee(&mut self, now: Instant, weapon_hash: u32) {
        self.last_local_melee = Some((now, weapon_hash));
    }

    /// Feeds the current health of `player_id`'s copy. Returns the damage to report in a
    /// `PlayerHit` (with our weapon) when the copy lost health right after we fired and PvP is on.
    pub fn copy_health_sample(
        &mut self,
        player_id: u16,
        entity: u64,
        cur: f32,
        now: Instant,
        pvp: bool,
        within_melee_range: bool,
        damaged_by_us: bool,
    ) -> Option<(u16, u32)> {
        if !cur.is_finite() {
            return None;
        }
        let prev = match self.copy_health.insert(player_id, (entity, cur))? {
            (e, h) if e == entity => h,
            _ => return None, // another copy entity (respawn, model swap): a new baseline
        };
        let drop = prev - cur.max(0.0);
        if !pvp || drop < MIN_REPORTED_DAMAGE {
            return None;
        }
        // The game's own "damaged by" record (0.10.0) is the proof; "we attacked recently" stays
        // as the fallback when that read is unavailable.
        if damaged_by_us {
            let weapon = self.last_local_melee.into_iter().chain(self.last_local_shot).max_by_key(|(at, _)| *at).map_or(0, |(_, w)| w);
            return Some(((drop.round() as u16).clamp(1, MAX_HIT_DAMAGE), weapon));
        }
        let window = if drop >= EXPLOSIVE_MIN_DROP { EXPLOSIVE_ATTRIBUTION_WINDOW } else { SHOT_ATTRIBUTION_WINDOW };
        let recent = |t: Option<(Instant, u32)>| t.filter(|(at, _)| now.saturating_duration_since(*at) <= window);
        let melee = if within_melee_range { recent(self.last_local_melee) } else { None };
        let (_, weapon) = recent(self.last_local_shot).or(melee)?;
        Some(((drop.round() as u16).clamp(1, MAX_HIT_DAMAGE), weapon))
    }

    /// Last health sampled for `entity`, the copy of `player_id` (`None` for another entity).
    pub fn last_copy_health(&self, player_id: u16, entity: u64) -> Option<f32> {
        self.copy_health.get(&player_id).filter(|(e, _)| *e == entity).map(|&(_, h)| h)
    }

    /// The copy `entity` of `player_id` was healed back to `health`.
    pub fn copy_health_reset(&mut self, player_id: u16, entity: u64, health: f32) {
        self.copy_health.insert(player_id, (entity, health));
    }

    /// The copy of `player_id` was (re)spawned: its next health read is a new baseline, not damage.
    pub fn copy_respawned(&mut self, player_id: u16) {
        self.copy_health.remove(&player_id);
    }

    /// Max health `entity` (copy of `player_id`) had before its pool was raised: the first max
    /// read for that entity. Damage is scaled against this, never against the pool.
    pub fn copy_nominal_max(&mut self, player_id: u16, entity: u64, max_read: f32) -> f32 {
        match self.copy_nominal_max.get(&player_id) {
            Some(&(e, m)) if e == entity => m,
            _ => {
                self.copy_nominal_max.insert(player_id, (entity, max_read));
                max_read
            }
        }
    }

    /// `true` once per copy entity: time to raise its health pool (bounded: one try per copy).
    pub fn copy_pool_try_due(&mut self, player_id: u16, entity: u64) -> bool {
        self.copy_pool_tried.insert(player_id, entity) != Some(entity)
    }

    /// Forgets a player who left.
    pub fn forget_player(&mut self, player_id: u16) {
        self.copy_health.remove(&player_id);
        self.copy_nominal_max.remove(&player_id);
        self.copy_pool_tried.remove(&player_id);
        self.copy_armour.remove(&player_id);
        self.copy_weapons.remove(&player_id);
    }

    /// A player joined: send our health again (it is only sent on change, so a newcomer would
    /// show no bar until we take damage).
    pub fn resend_health_for_newcomer(&mut self) {
        self.last_sent_health = None;
    }

    /// Our health to broadcast now, if it changed and the last send is old enough.
    pub fn health_to_send(&mut self, hp: f32, max: f32, armor: f32, now: Instant) -> Option<(u16, u16, u16)> {
        if !hp.is_finite() || !max.is_finite() || max < 1.0 {
            return None;
        }
        self.local_max_health = max;
        let max_u = max.round().clamp(1.0, f32::from(u16::MAX)) as u16;
        let armor = if armor.is_finite() { armor.round().clamp(0.0, 1000.0) as u16 } else { 0 };
        let cur = (hp.round().clamp(0.0, f32::from(max_u)) as u16, max_u, armor);
        if self.last_sent_health == Some(cur)
            || self.health_sent_at.is_some_and(|t| now.saturating_duration_since(t) < HEALTH_SEND_INTERVAL)
        {
            return None;
        }
        self.last_sent_health = Some(cur);
        self.health_sent_at = Some(now);
        Some(cur)
    }

    /// Whether `entity` (copy of `player_id`) must switch damage proofs to `want_pvp`.
    /// A copy nobody touched yet has the spawn default: fully proofed.
    pub fn armour_change_needed(&self, player_id: u16, entity: u64, want: u8) -> bool {
        let cur = match self.copy_armour.get(&player_id) {
            Some(&(e, v)) if e == entity => v,
            _ => 0,
        };
        cur != want
    }

    pub fn armour_applied(&mut self, player_id: u16, entity: u64, mode: u8) {
        self.copy_armour.insert(player_id, (entity, mode));
    }

    /// Whether the copy's weapon should be (re)applied now: it differs from `want` and the
    /// last attempt is older than [`WEAPON_RETRY`]. A new copy entity starts unarmed.
    /// Every [`WEAPON_VERIFY`]: is it time to read what the copy of `player_id` really holds?
    pub fn weapon_verify_due(&mut self, player_id: u16, now: Instant) -> bool {
        let w = self.copy_weapons.entry(player_id).or_default();
        if w.verified_at.is_some_and(|t| now.saturating_duration_since(t) < WEAPON_VERIFY) {
            return false;
        }
        w.verified_at = Some(now);
        true
    }

    /// A weapon was just given: read back what the copy holds [`WEAPON_CHECK_AFTER_GIVE`] from now.
    pub fn weapon_check_soon(&mut self, player_id: u16, now: Instant) {
        let w = self.copy_weapons.entry(player_id).or_default();
        w.verified_at = now.checked_sub(WEAPON_VERIFY - WEAPON_CHECK_AFTER_GIVE);
    }

    /// The copy was read holding `actual` while we last equipped `held`: forget `held` so the next
    /// tick equips again. Returns the stale value when they differ.
    pub fn weapon_verified(&mut self, player_id: u16, actual: u32) -> Option<u32> {
        let w = self.copy_weapons.entry(player_id).or_default();
        if w.held == actual {
            // Read back as equipped: the count for this weapon starts over.
            if w.tries_for == actual {
                w.tries = 0;
            }
            return None;
        }
        let stale = w.held;
        w.held = u32::MAX;
        w.tried_at = None;
        Some(stale)
    }

    pub fn weapon_due(&mut self, player_id: u16, entity: u64, want: u32, now: Instant) -> bool {
        let w = self.copy_weapons.entry(player_id).or_default();
        if w.entity != entity {
            *w = CopyWeapon { entity, ..CopyWeapon::default() };
        }
        if w.tries_for != want {
            w.tries_for = want;
            w.tries = 0;
        }
        if w.held == want || w.tries >= WEAPON_MAX_TRIES || w.tried_at.is_some_and(|t| now.saturating_duration_since(t) < WEAPON_RETRY) {
            return false;
        }
        w.tried_at = Some(now);
        w.tries += 1;
        if w.tries >= WEAPON_MAX_TRIES {
            w.gave_up_note = true;
        }
        true
    }

    /// `Some(weapon)` once, when the copy of `player_id` was just given up on for that weapon.
    pub fn take_weapon_give_up(&mut self, player_id: u16) -> Option<u32> {
        let w = self.copy_weapons.get_mut(&player_id)?;
        std::mem::take(&mut w.gave_up_note).then_some(w.tries_for)
    }

    /// Records a weapon attempt. Returns `true` when a failure for `want` should be logged
    /// (once per weapon, so a refusing game cannot flood the log).
    pub fn weapon_result(&mut self, player_id: u16, want: u32, ok: bool) -> bool {
        let w = self.copy_weapons.entry(player_id).or_default();
        if ok {
            w.held = want;
            w.failed_logged = 0;
            return false;
        }
        let first = w.failed_logged != want;
        w.failed_logged = want;
        first
    }

    /// A relayed `PlayerHit` from `attacker`. Only hits aimed at us while PvP is on count.
    #[allow(clippy::too_many_arguments)]
    pub fn on_hit(
        &mut self,
        attacker: u16,
        victim: u16,
        damage: u16,
        weapon_hash: u32,
        bone: u32,
        now: Instant,
        pvp: bool,
    ) {
        if victim != self.local_id {
            return;
        }
        let protected = self.revived_at.is_some_and(|t| now.saturating_duration_since(t) < SPAWN_PROTECTION);
        if !pvp || self.local_id == 0 || attacker == self.local_id || self.local_dead || protected {
            self.counters.hits_ignored += 1;
            if !pvp {
                self.counters.ignored_pvp_off += 1;
            } else if self.local_dead {
                self.counters.ignored_dead += 1;
            } else if protected {
                self.counters.ignored_spawn_protection += 1;
            }
            return;
        }
        // Victim-side cap: also protects against older shooters that do not scale.
        let cap = if self.local_max_health >= 1.0 { (self.local_max_health * MAX_HIT_SHARE).round() as u16 } else { damage };
        let damage = fist_damage(damage.min(cap.max(1)), weapon_hash);
        self.counters.hits_received += 1;
        self.counters.damage_taken += u32::from(damage);
        self.pending_damage += f32::from(damage);
        // 0.24.0: a hit with no player behind it (a person in the zone owner's game, attacker 0)
        // no longer wipes a player's recent hit: the 0.22.0 test had deaths with killer=0 right
        // after a player's punches, so the kill went to nobody.
        let keep = attacker == 0 && self.last_attacker.is_some_and(|(a, at, _)| a != 0 && now.saturating_duration_since(at) <= KILL_CREDIT_WINDOW);
        if !keep {
            self.last_attacker = Some((attacker, now, weapon_hash));
        }
        self.last_hit_bone = bone;
    }

    /// A hit went through the game's damage: health `before` should become `planned`.
    pub fn note_damage_applied(&mut self, before: f32, planned: f32, armour: f32, now: Instant) {
        self.hit_check = Some((before, planned, armour, now));
    }

    /// Health to set now, if the game's damage (once it shows) missed the plan. More damage than
    /// planned is put back while alive; less is completed only without armour (which explains it).
    /// Waits at most [`HIT_CHECK_WINDOW`] for the health to change, then gives up.
    pub fn health_fix(&mut self, cur: f32, now: Instant) -> Option<f32> {
        let (before, planned, armour, at) = self.hit_check?;
        if !cur.is_finite() || now.saturating_duration_since(at) > HIT_CHECK_WINDOW {
            self.hit_check = None;
            return None;
        }
        if (cur - before).abs() < 0.5 {
            return None; // not applied yet (or all of it went to armour)
        }
        self.hit_check = None;
        let over = cur > 0.0 && cur < planned - 0.5;
        let under = armour < 1.0 && cur > planned + 0.5;
        (over || under).then_some(planned)
    }

    /// Bone of the last hit we took (`0` = unknown).
    pub fn last_hit_bone(&self) -> u32 {
        self.last_hit_bone
    }

    /// Whether a hit of `damage` from `weapon_hash` should knock us down: a hard fist or melee
    /// blow, at least [`KNOCKDOWN_SHARE`] of our health. Guns never do. 0.21.0 also knocked down
    /// any blow that left under a third: in the test every punch knocked the player down and
    /// they could never hit back ("the fist fight never shows, I only die from it").
    pub fn knocks_down(&self, damage: f32, weapon_hash: u32, hp_after: f32) -> bool {
        matches!(crate::weapons::class_of(weapon_hash), Some(crate::weapons::WeaponClass::Unarmed | crate::weapons::WeaponClass::Melee))
            && hp_after > 0.0
            && self.local_max_health >= 1.0
            && damage >= self.local_max_health * KNOCKDOWN_SHARE
    }

    /// Whether our own recent shot or punch explains a health drop of `drop` on a copy (the same
    /// rule [`Self::copy_health_sample`] uses when the game's "damaged by" record is missing).
    /// The zone-owner path leaves such drops to the PvP path: 0.21.0 sent one punch both ways.
    pub fn our_recent_attack(&self, now: Instant, within_melee_range: bool, drop: f32) -> bool {
        let window = if drop >= EXPLOSIVE_MIN_DROP { EXPLOSIVE_ATTRIBUTION_WINDOW } else { SHOT_ATTRIBUTION_WINDOW };
        let recent = |t: Option<(Instant, u32)>| t.is_some_and(|(at, _)| now.saturating_duration_since(at) <= window);
        recent(self.last_local_shot) || (within_melee_range && recent(self.last_local_melee))
    }

    /// Player id of the last hit we took.
    pub fn last_hit_attacker(&self) -> Option<u16> {
        self.last_attacker.map(|(a, _, _)| a)
    }

    /// Weapon of the last hit we took.
    pub fn last_hit_weapon(&self) -> Option<u32> {
        self.last_attacker.map(|(_, _, w)| w)
    }

    /// Damage received since the last call, to subtract from the local ped's health.
    pub fn take_pending_damage(&mut self) -> f32 {
        std::mem::take(&mut self.pending_damage)
    }

    /// We attacked: our spawn protection is over (0.25.0).
    pub fn end_spawn_protection(&mut self) {
        self.revived_at = None;
    }

    /// Feeds whether the local player is dead. On the frame they die, returns the
    /// `(killer_id, weapon_hash)` to announce (`killer_id = 0` when nobody gets credit).
    pub fn on_local_state(&mut self, dead: bool, now: Instant, killer_name: impl Fn(u16) -> String) -> Option<(u16, u32)> {
        if !dead {
            if self.local_dead {
                self.last_attacker = None;
                self.revived_at = Some(now);
            }
            self.local_dead = false;
            return None;
        }
        if self.local_dead {
            return None;
        }
        self.local_dead = true;
        self.pending_damage = 0.0;
        self.counters.deaths += 1;
        let (killer, weapon) = match self.last_attacker.take() {
            Some((id, at, w)) if now.saturating_duration_since(at) <= KILL_CREDIT_WINDOW => (id, w),
            _ => (0, 0),
        };
        if killer != 0 {
            self.count_kill(killer, self.local_id);
            let s = self.scores.entry(killer).or_default();
            s.deaths += 1;
            let text = format!("Killed by {}   {} - {}", killer_name(killer), s.kills, s.deaths);
            self.notice = Some((text, now));
            publish_scores(&self.scores);
        }
        Some((killer, weapon))
    }

    /// A relayed `Death` of another player. Returns the kill-feed line ("A killed B [weapon]",
    /// or "B died" with no killer).
    pub fn on_remote_death(
        &mut self,
        victim: u16,
        killer: u16,
        weapon_hash: u32,
        now: Instant,
        name: impl Fn(u16) -> String,
    ) -> Option<String> {
        if victim == 0 || victim == self.local_id {
            return None;
        }
        if killer == 0 || killer == victim {
            return Some(format!("{} died", name(victim)));
        }
        self.count_kill(killer, victim);
        if killer == self.local_id {
            let s = self.scores.entry(victim).or_default();
            s.kills += 1;
            self.counters.kills += 1;
            self.notice = Some((format!("You killed {}   {} - {}", name(victim), s.kills, s.deaths), now));
            publish_scores(&self.scores);
        }
        Some(kill_line(&name(killer), &name(victim), weapon_hash))
    }

    fn count_kill(&mut self, killer: u16, victim: u16) {
        self.board.entry(killer).or_default().kills += 1;
        self.board.entry(victim).or_default().deaths += 1;
        publish_board(&self.board);
    }

    /// Returns a counters line every [`SUMMARY_INTERVAL`] when anything changed.
    pub fn summary_due(&mut self, now: Instant, pvp: bool) -> Option<String> {
        let start = *self.last_summary.get_or_insert(now);
        if now.saturating_duration_since(start) < SUMMARY_INTERVAL || self.counters == self.logged_counters {
            return None;
        }
        self.last_summary = Some(now);
        self.logged_counters = self.counters;
        let c = self.counters;
        Some(format!(
            "[combat] totals: pvp={pvp} bullets_mirrored={} hits_sent={} hits_received={} hits_ignored={} (pvp off {}, spawn protection {}, dead {}) damage_taken={} kills={} deaths={}",
            c.bullets_mirrored, c.hits_sent, c.hits_received, c.hits_ignored, c.ignored_pvp_off, c.ignored_spawn_protection, c.ignored_dead, c.damage_taken, c.kills, c.deaths
        ))
    }

    pub fn score(&self, player_id: u16) -> Score {
        self.scores.get(&player_id).copied().unwrap_or_default()
    }

    /// Kill notice to show on the HUD, if still fresh.
    pub fn notice(&self, now: Instant) -> Option<&str> {
        self.notice
            .as_ref()
            .filter(|(_, at)| now.saturating_duration_since(*at) < NOTICE_DURATION)
            .map(|(t, _)| t.as_str())
    }
}

/// Body part of a bone (lowercase JOAAT of its `SKEL_*` name, as `GET_PED_LAST_DAMAGE_BONE` gives it).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BodyPart {
    Head,
    Torso,
    LeftArm,
    RightArm,
    LeftLeg,
    RightLeg,
}

const fn j(name: &[u8]) -> u32 {
    vicelink_game::ped::pose::joaat_lower_const(name)
}

const BONE_PARTS: [(u32, BodyPart); 33] = {
    use BodyPart::*;
    [
        (j(b"SKEL_Head"), Head), (j(b"SKEL_Neck0"), Head), (j(b"SKEL_Neck1"), Head),
        (j(b"SKEL_Pelvis"), Torso), (j(b"SKEL_Spine_Root"), Torso), (j(b"SKEL_Spine0"), Torso),
        (j(b"SKEL_Spine1"), Torso), (j(b"SKEL_Spine2"), Torso), (j(b"SKEL_Spine3"), Torso),
        (j(b"SKEL_Spine4"), Torso), (j(b"SKEL_Spine5"), Torso), (j(b"SKEL_Spine6"), Torso),
        (j(b"SKEL_L_Clavicle"), LeftArm), (j(b"SKEL_L_UpperArm"), LeftArm), (j(b"SKEL_L_Forearm"), LeftArm),
        (j(b"SKEL_L_Hand"), LeftArm), (j(b"PH_L_Hand"), LeftArm),
        (j(b"SKEL_R_Clavicle"), RightArm), (j(b"SKEL_R_UpperArm"), RightArm), (j(b"SKEL_R_Forearm"), RightArm),
        (j(b"SKEL_R_Hand"), RightArm), (j(b"PH_R_Hand"), RightArm),
        (j(b"SKEL_L_Thigh"), LeftLeg), (j(b"SKEL_L_Calf"), LeftLeg), (j(b"SKEL_L_Foot"), LeftLeg),
        (j(b"SKEL_L_Toe0"), LeftLeg),
        (j(b"SKEL_R_Thigh"), RightLeg), (j(b"SKEL_R_Calf"), RightLeg), (j(b"SKEL_R_Foot"), RightLeg),
        (j(b"SKEL_R_Toe0"), RightLeg),
        (j(b"SKEL_ROOT"), Torso), (j(b"SKEL_L_Finger00"), LeftArm), (j(b"SKEL_R_Finger00"), RightArm),
    ]
};

/// `SKEL_ROOT`: what `GET_PED_LAST_DAMAGE_BONE` writes when it has no record (exe `0x4BDD7A6`).
pub const BONE_ROOT: u32 = j(b"SKEL_ROOT");

pub fn body_part(bone: u32) -> Option<BodyPart> {
    BONE_PARTS.iter().find(|(h, _)| *h == bone).map(|&(_, p)| p)
}

/// Bone to send in a `PlayerHit` for what the copy's game recorded: `0` when it recorded
/// nothing (the `SKEL_ROOT` default) or a bone we do not know.
pub fn bone_to_send(recorded: Option<u32>) -> u32 {
    recorded.filter(|&b| b != BONE_ROOT && body_part(b).is_some()).unwrap_or(0)
}

/// `APPLY_DAMAGE_TO_PED` slot 3 for a hit on `bone`. The slot is a bone hash (exe `0x4BE1680`:
/// `-1` = none, else `skel_bone_id_to_idx`; `0x14FDAF0` falls back to `SKEL_Pelvis` for a bone
/// the ped lacks), so the game's damage event gets the hit body part and plays its reaction
/// there. Before 0.21.0 this slot held `1` (not a bone: the pelvis fallback), kept for unknown
/// hits. A head or neck hit goes to the upper chest: the shooter's number already holds any
/// headshot bonus, and the game would add its own (`_SET_PED_HEADSHOT_DAMAGE_MULTIPLIER`).
pub fn damage_bone_arg(bone: u32) -> u32 {
    match body_part(bone) {
        None => 1,
        Some(BodyPart::Head) => j(b"SKEL_Spine6"),
        Some(_) => bone,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_games_damage_is_brought_to_the_plan() {
        let t0 = Instant::now();
        let mut c = CombatState::default();
        // 0.20.0 log: planned 69 -> 23, the game left 32.
        c.note_damage_applied(69.0, 23.0, 0.0, t0);
        assert_eq!(c.health_fix(69.0, t0), None, "not applied yet");
        assert_eq!(c.health_fix(32.0, t0 + Duration::from_millis(100)), Some(23.0));
        assert_eq!(c.health_fix(32.0, t0 + Duration::from_millis(150)), None, "once");
        // Planned 0 (a kill) but the game left 4: the kill happens.
        c.note_damage_applied(32.0, 0.0, 0.0, t0);
        assert_eq!(c.health_fix(4.0, t0), Some(0.0));
        // With armour the health may stay higher: left alone; more than planned is put back.
        c.note_damage_applied(100.0, 60.0, 50.0, t0);
        assert_eq!(c.health_fix(80.0, t0), None);
        c.note_damage_applied(100.0, 60.0, 50.0, t0);
        assert_eq!(c.health_fix(40.0, t0), Some(60.0));
        // Dead from it: nothing to undo. Never changed: given up after the window.
        c.note_damage_applied(100.0, 60.0, 0.0, t0);
        assert_eq!(c.health_fix(0.0, t0), None);
        c.note_damage_applied(100.0, 60.0, 0.0, t0);
        assert_eq!(c.health_fix(100.0, t0 + HIT_CHECK_WINDOW + Duration::from_millis(1)), None);
        assert_eq!(c.health_fix(70.0, t0 + HIT_CHECK_WINDOW), None, "given up");
    }

    #[test]
    fn hit_bones_map_to_body_parts_and_safe_damage_bones() {
        assert_eq!(BONE_ROOT, 0x6686_685C, "the exe's default bone is SKEL_ROOT");
        assert_eq!(j(b"SKEL_Pelvis"), 0x8133_DE19, "the exe's pelvis fallback");
        let thigh = j(b"SKEL_L_Thigh");
        assert_eq!(body_part(thigh), Some(BodyPart::LeftLeg));
        assert_eq!(body_part(j(b"SKEL_R_Calf")), Some(BodyPart::RightLeg));
        assert_eq!(body_part(j(b"SKEL_Head")), Some(BodyPart::Head));
        assert_eq!(body_part(12345), None);
        assert_eq!(bone_to_send(Some(thigh)), thigh);
        assert_eq!(bone_to_send(Some(BONE_ROOT)), 0, "no record");
        assert_eq!(bone_to_send(Some(12345)), 0, "unknown bone");
        assert_eq!(bone_to_send(None), 0);
        assert_eq!(damage_bone_arg(thigh), thigh, "a leg hit lands on the leg");
        assert_eq!(damage_bone_arg(j(b"SKEL_Head")), j(b"SKEL_Spine6"), "no second headshot bonus");
        assert_eq!(damage_bone_arg(0), 1, "unknown: the 0.20.0 argument");
        let mut c = CombatState::default();
        c.reset(1);
        c.on_hit(2, 1, 10, 0, thigh, Instant::now(), true);
        assert_eq!(c.last_hit_bone(), thigh);
    }

    #[test]
    fn weapon_is_read_back_soon_after_a_give() {
        let mut c = CombatState::default();
        let t0 = Instant::now();
        assert!(c.weapon_verify_due(4, t0));
        c.weapon_check_soon(4, t0);
        assert!(!c.weapon_verify_due(4, t0 + WEAPON_CHECK_AFTER_GIVE / 2));
        assert!(c.weapon_verify_due(4, t0 + WEAPON_CHECK_AFTER_GIVE));
        assert!(!c.weapon_verify_due(4, t0 + WEAPON_CHECK_AFTER_GIVE * 2), "then back to every 3 s");
    }

    #[test]
    fn health_is_sent_on_change_and_rate_limited() {
        let mut c = CombatState::default();
        let t0 = Instant::now();
        assert_eq!(c.health_to_send(150.0, 200.0, 0.0, t0), Some((150, 200, 0)));
        assert_eq!(c.health_to_send(150.2, 200.0, 0.0, t0 + HEALTH_SEND_INTERVAL), None, "unchanged");
        assert_eq!(c.health_to_send(100.0, 200.0, 0.0, t0 + Duration::from_millis(50)), None, "too soon");
        assert_eq!(c.health_to_send(100.0, 200.0, 0.0, t0 + HEALTH_SEND_INTERVAL), Some((100, 200, 0)));
        assert_eq!(c.health_to_send(-5.0, 200.0, 0.0, t0 + HEALTH_SEND_INTERVAL * 2), Some((0, 200, 0)));
        assert_eq!(c.health_to_send(5.0, 0.0, 0.0, t0 + HEALTH_SEND_INTERVAL * 3), None);
        // A newcomer gets our unchanged health again.
        assert_eq!(c.health_to_send(0.0, 200.0, 0.0, t0 + HEALTH_SEND_INTERVAL * 4), None, "unchanged");
        c.resend_health_for_newcomer();
        assert_eq!(c.health_to_send(0.0, 200.0, 0.0, t0 + HEALTH_SEND_INTERVAL * 5), Some((0, 200, 0)));
        assert_eq!(c.health_to_send(0.0, 200.0, 40.0, t0 + HEALTH_SEND_INTERVAL * 6), Some((0, 200, 40)), "armour is a change too");
        set_remote_health(9, 100, 200, 140);
        assert_eq!(remote_armor_pct(9), Some(100), "capped at a full vest");
        assert_eq!(remote_health_pct(9), Some(50));
        forget_remote_health(Some(9));
        assert_eq!(remote_health_pct(9), None);
    }

    #[test]
    fn board_counts_every_pvp_kill_in_the_session() {
        let mut c = CombatState::default();
        c.reset(1);
        let t0 = Instant::now();
        let name = |id: u16| format!("P{id}");
        let rev = board_revision();
        c.on_remote_death(3, 2, 0, t0, name); // 2 killed 3
        c.on_remote_death(2, 1, 0, t0, name); // we killed 2
        c.on_remote_death(4, 0, 0, t0, name); // no killer: no score
        c.on_hit(3, 1, 50, 0, 0, t0, true);
        c.on_local_state(true, t0, name); // 3 killed us
        let b = c.board.clone();
        assert_eq!(b[&2], Score { kills: 1, deaths: 1 });
        assert_eq!(b[&1], Score { kills: 1, deaths: 1 });
        assert_eq!(b[&3], Score { kills: 1, deaths: 1 });
        assert!(!b.contains_key(&4));
        assert!(board_revision() > rev);
    }

    #[test]
    fn fists_take_half_and_knock_down_only_hard_blows() {
        const FISTS: u32 = 0x5595_784f;
        const ES9: u32 = 0x362c_337e;
        assert_eq!(fist_damage(31, FISTS), 16);
        assert_eq!(fist_damage(1, FISTS), 1);
        assert_eq!(fist_damage(31, ES9), 31, "guns unchanged");
        assert_eq!(fist_damage(31, 0), 31, "unknown weapon unchanged");
        let mut c = CombatState::default();
        c.local_max_health = 115.0;
        assert!(!c.knocks_down(16.0, FISTS, 20.0), "a normal punch at low health no longer knocks down");
        assert!(c.knocks_down(40.0, FISTS, 50.0));
        assert!(!c.knocks_down(40.0, ES9, 50.0));
        let t0 = Instant::now();
        c.note_local_melee(t0, FISTS);
        assert!(c.our_recent_attack(t0 + Duration::from_millis(500), true, 30.0));
        assert!(!c.our_recent_attack(t0 + Duration::from_millis(500), false, 30.0), "too far for a punch");
        assert!(!c.our_recent_attack(t0 + Duration::from_secs(2), true, 30.0));
    }

    #[test]
    fn spawn_protection_ignores_hits_right_after_revive() {
        let mut c = CombatState::default();
        c.reset(1);
        let t0 = Instant::now();
        let name = |id: u16| format!("P{id}");
        assert!(c.on_local_state(true, t0, name).is_some());
        assert!(c.on_local_state(false, t0, name).is_none());
        c.on_hit(2, 1, 10, 0, 0, t0 + Duration::from_secs(1), true);
        assert_eq!(c.take_pending_damage(), 0.0, "protected after revive");
        c.on_hit(2, 1, 10, 0, 0, t0 + SPAWN_PROTECTION, true);
        assert_eq!(c.take_pending_damage(), 10.0, "protection ends");
    }

    #[test]
    fn copy_armour_and_weapon_bookkeeping() {
        let mut c = CombatState::default();
        let t0 = Instant::now();
        // New copy: proofed by default, so only PvP needs a change.
        assert!(!c.armour_change_needed(2, 0xA, 0));
        assert!(c.armour_change_needed(2, 0xA, 2));
        c.armour_applied(2, 0xA, 2);
        assert!(!c.armour_change_needed(2, 0xA, 2));
        assert!(c.armour_change_needed(2, 0xA, 1), "bullets-only is its own mode");
        // Respawned copy (new entity) is proofed again.
        assert!(c.armour_change_needed(2, 0xB, 2));

        assert!(c.weapon_due(2, 0xA, 0x55, t0));
        assert!(!c.weapon_due(2, 0xA, 0x55, t0), "retry is throttled");
        assert!(c.weapon_result(2, 0x55, false), "first failure is logged");
        assert!(c.weapon_due(2, 0xA, 0x55, t0 + WEAPON_RETRY));
        assert!(!c.weapon_result(2, 0x55, false), "repeat failure is not");
        assert!(c.weapon_due(2, 0xA, 0x55, t0 + WEAPON_RETRY * 2));
        assert!(!c.weapon_result(2, 0x55, true));
        assert!(!c.weapon_due(2, 0xA, 0x55, t0 + WEAPON_RETRY * 3), "already held");
        assert!(c.weapon_due(2, 0xB, 0x55, t0 + WEAPON_RETRY * 3), "new copy starts unarmed");
        assert!(!c.weapon_due(2, 0xB, 0, t0 + WEAPON_RETRY * 5), "unarmed new copy needs nothing");
    }

    #[test]
    fn a_weapon_that_never_takes_is_given_up_until_the_want_changes() {
        let mut c = CombatState::default();
        let t0 = Instant::now();
        let mut t = t0;
        for _ in 0..WEAPON_MAX_TRIES {
            assert!(c.weapon_due(3, 0xA, 0x77, t));
            c.weapon_result(3, 0x77, false);
            t += WEAPON_RETRY;
        }
        assert!(!c.weapon_due(3, 0xA, 0x77, t + WEAPON_VERIFY), "capped");
        assert_eq!(c.take_weapon_give_up(3), Some(0x77));
        assert_eq!(c.take_weapon_give_up(3), None, "said once");
        assert!(c.weapon_due(3, 0xA, 0x88, t), "a new weapon is tried again");
        assert!(c.weapon_due(3, 0xB, 0x77, t), "a new copy is tried again");
    }

    fn name(id: u16) -> String {
        format!("P{id}")
    }

    #[test]
    fn copy_damage_is_reported_only_after_our_shot_and_with_pvp() {
        let t0 = Instant::now();
        let mut c = CombatState::default();
        c.reset(1);
        assert_eq!(c.copy_health_sample(2, 0xA, 200.0, t0, true, false, false), None, "first sample is a baseline");
        // Health dropped but we never fired: not ours (car, fall, NPC).
        assert_eq!(c.copy_health_sample(2, 0xA, 180.0, t0, true, false, false), None);
        c.note_local_firing(t0, 0xAB);
        assert_eq!(c.copy_health_sample(2, 0xA, 150.0, t0, true, false, false), Some((30, 0xAB)));
        // PvP off: nothing reported even right after a shot.
        assert_eq!(c.copy_health_sample(2, 0xA, 120.0, t0, false, false, false), None);
        // Healing back is not a hit; a shot too long ago is not ours.
        assert_eq!(c.copy_health_sample(2, 0xA, 200.0, t0, true, false, false), None);
        let late = t0 + SHOT_ATTRIBUTION_WINDOW + Duration::from_millis(1);
        assert_eq!(c.copy_health_sample(2, 0xA, 190.0, late, true, false, false), None, "small late drop: not ours");
        // A big drop (explosion) still counts a few seconds after we attacked, then not.
        assert_eq!(c.copy_health_sample(2, 0xA, 100.0, late, true, false, false), Some((90, 0xAB)));
        let too_late = t0 + EXPLOSIVE_ATTRIBUTION_WINDOW + Duration::from_millis(1);
        assert_eq!(c.copy_health_sample(2, 0xA, 10.0, too_late, true, false, false), None);
        // A punch counts only for a copy within melee range.
        c.copy_health_reset(2, 0xA, 200.0);
        c.note_local_melee(late, 0xA2);
        assert_eq!(c.copy_health_sample(2, 0xA, 190.0, late, true, false, false), None, "far away: not our punch");
        assert_eq!(c.copy_health_sample(2, 0xA, 180.0, late, true, true, false), Some((10, 0xA2)));
        // Overkill clamps to 0 health and the cap.
        c.copy_health_reset(2, 0xA, 5_000.0);
        c.note_local_firing(late, 1);
        assert_eq!(c.copy_health_sample(2, 0xA, -50.0, late, true, false, false), Some((MAX_HIT_DAMAGE, 1)));
        // The game says we did it: counted even long after our last attack, with our last weapon.
        c.copy_health_reset(2, 0xA, 200.0);
        assert_eq!(c.copy_health_sample(2, 0xA, 150.0, too_late, true, false, true), Some((50, 1)));
        assert_eq!(c.copy_health_sample(2, 0xA, 100.0, too_late, false, false, true), None, "never without PvP");
    }

    #[test]
    fn hits_apply_to_us_and_credit_the_killer_once() {
        let t0 = Instant::now();
        let mut c = CombatState::default();
        c.reset(1);
        c.on_hit(3, 2, 50, 9, 0, t0, true); // aimed at someone else
        c.on_hit(1, 1, 50, 9, 0, t0, true); // from ourselves
        c.on_hit(3, 1, 50, 9, 0, t0, false); // PvP off
        assert_eq!(c.take_pending_damage(), 0.0);
        c.on_hit(3, 1, 40, 9, 0, t0, true);
        c.on_hit(3, 1, 25, 9, 0, t0, true);
        assert_eq!(c.take_pending_damage(), 65.0);
        assert_eq!(c.take_pending_damage(), 0.0);

        assert_eq!(c.on_local_state(false, t0, name), None);
        assert_eq!(c.on_local_state(true, t0, name), Some((3, 9)));
        assert_eq!(c.on_local_state(true, t0, name), None, "one death per life");
        assert_eq!(c.score(3), Score { kills: 0, deaths: 1 });
        assert_eq!(c.notice(t0), Some("Killed by P3   0 - 1"));
        assert_eq!(c.notice(t0 + NOTICE_DURATION), None);

        // A hit from a person in the zone owner's game keeps the player's credit.
        assert_eq!(c.on_local_state(false, t0, name), None);
        let t1 = t0 + SPAWN_PROTECTION + Duration::from_secs(1);
        c.on_hit(3, 1, 10, 9, 0, t1, true);
        c.on_hit(0, 1, 10, 4, 0, t1, true);
        assert_eq!(c.on_local_state(true, t1, name), Some((3, 9)), "the player who hit last gets the kill");
        assert_eq!(c.score(3).deaths, 2);

        // Respawn, then die with no recent attacker: no credit.
        assert_eq!(c.on_local_state(false, t0, name), None);
        c.on_hit(3, 1, 10, 9, 0, t0, true);
        let later = t0 + KILL_CREDIT_WINDOW + Duration::from_secs(1);
        assert_eq!(c.on_local_state(true, later, name), Some((0, 0)));
        assert_eq!(c.score(3).deaths, 2);
    }

    #[test]
    fn remote_deaths_count_our_kills_and_feed_the_chat() {
        let t0 = Instant::now();
        let mut c = CombatState::default();
        c.reset(1);
        assert_eq!(c.on_remote_death(2, 1, 0, t0, name).as_deref(), Some("P1 killed P2"));
        assert_eq!(c.on_remote_death(2, 1, 0, t0, name).as_deref(), Some("P1 killed P2"));
        assert_eq!(c.score(2), Score { kills: 2, deaths: 0 });
        assert_eq!(c.notice(t0), Some("You killed P2   2 - 0"));
        // Someone else's kill: feed line, no score for us.
        assert_eq!(c.on_remote_death(3, 2, 0, t0, name).as_deref(), Some("P2 killed P3"));
        assert_eq!(c.on_remote_death(3, 2, 0x362c_337e, t0, name).as_deref(), Some(format!("P2 killed P3 [{}Girardi ES9]", crate::weapons::icon_text(0x362c_337e)).as_str()));
        assert_eq!(c.on_remote_death(3, 0, 0, t0, name).as_deref(), Some("P3 died"));
        assert_eq!(c.score(3), Score::default());
        // No killer, suicide, or our own death relayed back: ignored.
        assert_eq!(c.on_remote_death(3, 0, 0, t0, name).as_deref(), Some("P3 died"), "no killer");
        assert_eq!(c.on_remote_death(3, 3, 0, t0, name).as_deref(), Some("P3 died"), "suicide");
        assert_eq!(c.on_remote_death(1, 2, 0, t0, name), None);
    }

    #[test]
    fn hits_scale_to_the_victim_bar_and_are_capped() {
        // NPC copy with 130 max, victim really has 200: a 65 drop is half a bar = 100.
        assert_eq!(scale_hit_damage(65, 130.0, Some(200)), 100);
        assert_eq!(scale_hit_damage(30, 130.0, None), 30, "unknown victim max: unscaled");
        let t0 = Instant::now();
        let mut c = CombatState::default();
        c.reset(1);
        let _ = c.health_to_send(200.0, 200.0, 0.0, t0);
        c.on_hit(3, 1, 130, 9, 0, t0, true); // takedown
        assert_eq!(c.take_pending_damage(), 80.0, "capped at 40% of 200");
    }

    #[test]
    fn respawned_copy_health_is_a_baseline() {
        let t0 = Instant::now();
        let mut c = CombatState::default();
        c.note_local_firing(t0, 0xAB);
        let _ = c.copy_health_sample(2, 0xA, 130.0, t0, true, false, false);
        c.copy_respawned(2);
        assert_eq!(c.copy_health_sample(2, 0xA, 0.0, t0, true, false, false), None, "no 130 drop after respawn");
    }

    #[test]
    fn a_new_copy_entity_is_a_baseline_not_a_hit() {
        // 0.20.0 log, 01:19:12: a model swap made a new 130-health copy where the old one had 150;
        // the old baseline sent "hit player 2 for 20 (weapon Flashlight)" though nobody was hit.
        let t0 = Instant::now();
        let mut c = CombatState::default();
        c.note_local_melee(t0, 0xF1);
        assert_eq!(c.copy_health_sample(2, 0xA, 150.0, t0, true, true, false), None, "baseline");
        assert_eq!(c.copy_health_sample(2, 0xB, 130.0, t0, true, true, false), None, "swapped copy: new baseline");
        assert_eq!(c.copy_health_sample(2, 0xB, 120.0, t0, true, true, false), Some((10, 0xF1)), "then real hits count");
        assert_eq!(c.last_copy_health(2, 0xA), None);
        assert_eq!(c.last_copy_health(2, 0xB), Some(120.0));
    }

    #[test]
    fn copy_pool_keeps_the_nominal_max_and_is_tried_once_per_copy() {
        let mut c = CombatState::default();
        assert_eq!(c.copy_nominal_max(2, 0xA, 150.0), 150.0);
        assert_eq!(c.copy_nominal_max(2, 0xA, COPY_HEALTH_POOL), 150.0, "the raised pool is not the bar");
        assert_eq!(c.copy_nominal_max(2, 0xB, 130.0), 130.0, "a new copy is read again");
        assert!(c.copy_pool_try_due(2, 0xA));
        assert!(!c.copy_pool_try_due(2, 0xA), "one try per copy");
        assert!(c.copy_pool_try_due(2, 0xB));
        c.forget_player(2);
        assert!(c.copy_pool_try_due(2, 0xB));
    }
}
