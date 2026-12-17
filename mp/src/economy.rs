// SPDX-License-Identifier: GPL-3.0-or-later
//! The mod's side of the server economy (0.14.0, `caps::ECONOMY`, `mp-server/src/server/economy.rs`).
//!
//! The server owns the money, the saved weapons and the weapons lying on the ground; this
//! module only carries out what it says on our character and tells it what we did:
//! - `GiveWeapon` / `TakeWeapon` lines go into queues the game thread works off one per tick.
//! - Attachments are neither read nor put on since 0.16.0: the only way to the weapon object
//!   (`GET_WEAPON_OBJECT_FROM_PED`) drops the weapon from the hand. Keys already saved on the
//!   server stay (it changes them only on a `WeaponMods` report, which we no longer send).
//! - A drop (0.15.0) is a weapon that left our carried list while a NEW weapon object showed up on
//!   the ground next to us (the game's own Drop in the weapon wheel). The game also moves weapons
//!   out of a full slot into the trunk or locker, takes them in missions and on death: none of
//!   that leaves an object, so none of it is a drop. The server hears `/drop` with the object's
//!   own position; everyone else sees a label there and can take it with the pickup key.
//! - Our own drop: we remember its object. When the object is gone and the weapon is back with
//!   us, we took it back (`/pickup`). If someone else was faster, the weapon goes again.
//! - Death or a body change never costs weapons: what we carried before is given back after,
//!   and the server hears no carried list until then (so the saved account keeps them).

use std::collections::{BTreeMap, HashMap, VecDeque};
#[cfg(not(test))]
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use vicelink_mp_proto::MAX_WEAPON_MODS;
use vicelink_mp_server::{MAX_LINE_KEYS, MORE_KEYS_PER_LINE, SessionEvent};

/// Key that picks up a weapon lying near us: E (the game's own pickup key).
pub const PICKUP_VK: i32 = 0x45;
/// Closer than the server's 5 m, so a press it would refuse is never sent.
pub const PICKUP_REACH_M: f32 = 3.5;
/// Labels of weapons on the ground show up to this far away.
pub const LABEL_REACH_M: f32 = 30.0;
/// A label floats this high above the weapon.
const LABEL_RISE_M: f32 = 0.25;
/// A weapon object must show up this close to us to be our drop.
pub const DROP_SCAN_M: f32 = 3.0;
/// Our own drop is ours to take back while we stand this close to it (when its object is unknown).
const RECLAIM_REACH_M: f32 = 6.0;
/// A weapon the server gave or took is not a drop or pickup for this long.
const EXPECT_FOR: Duration = Duration::from_secs(10);
/// A weapon that left our carried list waits this long for its object on the ground.
const MISSING_FOR: Duration = Duration::from_secs(4);
/// A weapon object seen on the ground can match a weapon that left for this long (the carried
/// list is read every 3 s, so the object is often seen first).
const GROUND_FOR: Duration = Duration::from_secs(8);
/// After death or a body change, alive this long before the old weapons are given back (one
/// carried-list read happens first).
const RESTORE_AFTER: Duration = Duration::from_secs(4);

#[derive(Clone, Debug, PartialEq)]
pub struct DropInfo {
    pub owner: u16,
    pub weapon: u32,
    pub pos: [f32; 3],
    pub keys: Vec<u32>,
}

/// A drop of ours: the game's weapon object (an object-pool key, see `players.rs`) and the
/// server's id once its `DropSpawn` came back.
#[derive(Clone, Debug, PartialEq)]
struct OwnDrop {
    weapon: u32,
    object: u64,
    id: Option<u32>,
}

#[derive(Default)]
struct State {
    on: bool,
    me: u16,
    /// The server reads `/dropkeys` and sends `$VLMP:EK` lines (`caps::ECONOMY_KEYS`).
    long_keys: bool,
    balance: (i64, i64),
    /// The last balance change `(cash, bank)` and when it came, for the HUD.
    changed: Option<(i64, i64, Instant)>,
    /// When the money last had a reason to show (it changed, or the weapon in hand did).
    money_shown: Option<Instant>,
    /// The weapon in our hand last frame (`0` = none).
    held: Option<u32>,
    /// The money card was needed last frame.
    card_needed: bool,
    grants: VecDeque<(u32, Vec<u32>)>,
    takes: VecDeque<u32>,
    drops: BTreeMap<u32, DropInfo>,
    /// `$VLMP:EK` keys for the next `GiveWeapon` / `DropSpawn`.
    more_keys: Vec<u32>,
    /// Weapons of ours someone else picked up: if they turn up in our hands, they go.
    lost: Vec<u32>,
    /// Objects of our drops someone else took: hidden on our side (the game lets only their
    /// owner script delete them).
    hide: Vec<u64>,
    /// Weapons the server just gave (gain) or took (loss): not ours to report.
    expected: Vec<(u32, Instant)>,
    /// Weapons that left our carried list while alive, waiting for their object on the ground.
    missing: Vec<(u32, Instant)>,
    /// New weapon objects seen on the ground near us, not matched yet: (object, position, seen at).
    ground: Vec<(u64, [f32; 3], Instant)>,
    /// Objects already matched or turned down (never matched twice).
    used_objects: Vec<u64>,
    /// The weapon that last left our hand (picks between two that left at once).
    last_held: Option<(u32, Instant)>,
    mine: Vec<OwnDrop>,
    /// Our carried weapons when we died or started changing bodies, given back after.
    before_death: Option<Vec<u32>>,
    /// After the give-back, weapon objects near us are still the old body's until then.
    settle_until: Option<Instant>,
    alive_since: Option<Instant>,
    /// Where we stand (for the `[E]` hint).
    me_pos: [f32; 3],
    /// Lines for the log (`[economy]`), taken by the game thread.
    notes: Vec<String>,
    /// Remote players' attachments by weapon.
    remote_mods: HashMap<u16, HashMap<u32, Vec<u32>>>,
    /// What was last put on each copy: (ped, weapon, keys).
    copy_applied: HashMap<u16, (u64, u32, Vec<u32>, Instant)>,
    /// Our attachments as last sent, by weapon.
    sent_mods: HashMap<u32, Vec<u32>>,
    /// A grant with attachments waiting to be in hand: (weapon, keys, until).
    pending_mods: Option<(u32, Vec<u32>, Instant)>,
    mods_read_at: Option<Instant>,
    pickup_was_down: bool,
    /// The server saves our rounds (`caps::AMMO`, 0.25.0).
    ammo_sync: bool,
    /// Rounds the server saved for our weapons (`$VLMP:EA`), used when they come back.
    saved_ammo: HashMap<u32, i32>,
    /// Rounds as last reported, by weapon.
    ammo_sent: HashMap<u32, i32>,
    ammo_read_at: Option<Instant>,
    /// When the server last gave us a weapon (reports wait for the gives to settle).
    granted_at: Option<Instant>,
    /// Rounds put on a weapon just given, read back later: (weapon, wanted, when, tries).
    ammo_checks: Vec<(u32, i32, Instant, u8)>,
}

#[cfg(not(test))]
static STATE: LazyLock<Mutex<State>> = LazyLock::new(Mutex::default);

#[cfg(not(test))]
fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    f(&mut STATE.lock().unwrap_or_else(std::sync::PoisonError::into_inner))
}

// Tests run in parallel threads: each gets its own state, so a test here never shows money in
// another test's menu.
#[cfg(test)]
thread_local! {
    static STATE: std::cell::RefCell<State> = std::cell::RefCell::default();
}

#[cfg(test)]
fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    STATE.with(|s| f(&mut s.borrow_mut()))
}

fn name(w: u32) -> String {
    crate::weapons::display_name(w)
}

/// `long_keys`: the server negotiated `caps::ECONOMY_KEYS`; `ammo`: `caps::AMMO`.
pub fn on_connected(me: u16, long_keys: bool, ammo: bool) {
    with(|s| {
        *s = State::default();
        s.me = me;
        s.long_keys = long_keys;
        s.ammo_sync = ammo;
    });
}

/// Reports wait this long after the last weapon the server gave (its rounds are being set).
pub const AMMO_SETTLE: Duration = Duration::from_secs(5);
/// How often our rounds are read for the server.
pub const AMMO_REPORT_EVERY: Duration = Duration::from_secs(5);
/// A weapon just given is read back after this, to see its rounds took.
pub const AMMO_CHECK_AFTER: Duration = Duration::from_millis(1500);
/// Tries to set a weapon's rounds before giving up (with a log line saying why).
pub const AMMO_TRIES: u8 = 3;

/// The rounds to put on `weapon` as it comes back: the saved ones, `None` for full.
pub fn saved_rounds(weapon: u32) -> Option<i32> {
    with(|s| s.saved_ammo.get(&weapon).copied())
}

/// Rounds were put on a weapon just given: read them back after [`AMMO_CHECK_AFTER`].
pub fn check_rounds_later(weapon: u32, wanted: i32, tries: u8, now: Instant) {
    with(|s| {
        s.granted_at = Some(now);
        s.ammo_checks.retain(|c| c.0 != weapon);
        if tries < AMMO_TRIES {
            s.ammo_checks.push((weapon, wanted, now + AMMO_CHECK_AFTER, tries + 1));
        }
    });
}

/// A read-back that is due: (weapon, wanted rounds, try number).
pub fn due_rounds_check(now: Instant) -> Option<(u32, i32, u8)> {
    with(|s| {
        let i = s.ammo_checks.iter().position(|c| now >= c.2)?;
        let (w, n, _, t) = s.ammo_checks.remove(i);
        Some((w, n, t))
    })
}

/// Whether our rounds should be read for the server now: it saves them, nothing is being given
/// or checked, and the last read was [`AMMO_REPORT_EVERY`] ago.
pub fn ammo_report_due(now: Instant) -> bool {
    with(|s| {
        s.on && s.ammo_sync
            && s.grants.is_empty()
            && s.ammo_checks.is_empty()
            && s.granted_at.is_none_or(|t| now.saturating_duration_since(t) >= AMMO_SETTLE)
            && s.ammo_read_at.is_none_or(|t| now.saturating_duration_since(t) >= AMMO_REPORT_EVERY)
            && {
                s.ammo_read_at = Some(now);
                true
            }
    })
}

/// The `/ammo` lines for the rounds just read (only what changed since the last report).
pub fn ammo_lines(read: &[(u32, i32)]) -> Vec<String> {
    use vicelink_mp_server::session_events::{AMMO_PER_LINE, MAX_AMMO, ammo_list};
    with(|s| {
        let changed: Vec<(u32, i32)> = read
            .iter()
            .map(|&(w, n)| (w, n.clamp(0, MAX_AMMO)))
            .filter(|(w, n)| s.ammo_sent.get(w) != Some(n))
            .collect();
        for (w, n) in &changed {
            s.ammo_sent.insert(*w, *n);
            s.saved_ammo.insert(*w, *n);
        }
        changed.chunks(AMMO_PER_LINE).map(|c| format!("/ammo {}", ammo_list(c))).collect()
    })
}

pub fn reset() {
    with(|s| *s = State::default());
}

/// `(cash, bank)` once the server sent our balance.
pub fn balance() -> Option<(i64, i64)> {
    with(|s| s.on.then_some(s.balance))
}

/// How long the money shows after it or the weapon in hand changes, the last part fading.
const MONEY_SHOWN_MS: u128 = 6000;
const MONEY_FADE_MS: u128 = 1000;

/// The money's opacity `ms` after it had a reason to show (`0`: hidden).
fn money_alpha(ms: u128) -> u8 {
    let left = MONEY_SHOWN_MS.saturating_sub(ms);
    (left.min(MONEY_FADE_MS) * 255 / MONEY_FADE_MS) as u8
}

/// The weapon in our hand this frame: a different one shows the money for a while.
pub fn note_held_weapon(weapon: u32, now: Instant) {
    with(|s| {
        if s.held.is_some_and(|w| w != weapon) {
            s.money_shown = Some(now);
        }
        s.held = Some(weapon);
    });
}

/// How long the last change shows next to the money, the last part fading.
const CHANGE_SHOWN: std::time::Duration = std::time::Duration::from_millis(5000);
const CHANGE_FADE_MS: u128 = 1500;

/// The HUD's money card: the balance and the last change while it shows; only while the game's
/// own wallet can't show it (`wallet.rs`).
pub fn money_view(now: Instant) -> Option<vicelink_mp_ui::MoneyView> {
    let needed = crate::wallet::needs_own_card(now);
    with(|s| {
        if needed && !s.card_needed {
            s.money_shown = Some(now); // shown at once when the card takes over
        }
        s.card_needed = needed;
    });
    card_view(now).filter(|_| needed)
}

fn card_view(now: Instant) -> Option<vicelink_mp_ui::MoneyView> {
    with(|s| {
        let alpha = s.money_shown.map_or(0, |at| money_alpha(now.saturating_duration_since(at).as_millis()));
        (s.on && alpha > 0).then(|| vicelink_mp_ui::MoneyView {
            cash: s.balance.0,
            bank: s.balance.1,
            alpha,
            change: s.changed.and_then(|(dc, db, at)| {
                let left = CHANGE_SHOWN.checked_sub(now.saturating_duration_since(at))?.as_millis();
                Some((dc, db, (left.min(CHANGE_FADE_MS) * 255 / CHANGE_FADE_MS) as u8))
            }),
        })
    })
}

#[cfg(test)]
#[test]
fn money_shows_for_a_while_then_fades() {
    assert_eq!(money_alpha(0), 255);
    assert_eq!(money_alpha(4999), 255);
    assert!(money_alpha(5500) > 0 && money_alpha(5500) < 255, "fading in the last second");
    assert_eq!(money_alpha(6000), 0);
    assert_eq!(money_alpha(60_000), 0);
}

/// A line for the economy log from outside this module.
pub fn note(line: String) {
    with(|s| s.notes.push(line));
}

/// What the economy did since the last call, for the log.
pub fn take_notes() -> Vec<String> {
    with(|s| std::mem::take(&mut s.notes))
}

/// A line's keys plus the `$VLMP:EK` keys that came before it.
fn with_more_keys(s: &mut State, keys: &[u32]) -> Vec<u32> {
    let mut all = keys.to_vec();
    all.append(&mut s.more_keys);
    all.truncate(MAX_WEAPON_MODS);
    all
}

/// Takes an economy notice from the server; `false` when it is not one.
pub fn on_notice(ev: &SessionEvent) -> bool {
    with(|s| {
        match ev {
            SessionEvent::Balance { cash, bank } => {
                // Money lives on the server, not in the story wallet: the HUD shows it and the change.
                if s.on && s.balance != (*cash, *bank) {
                    s.changed = Some((cash.saturating_sub(s.balance.0), bank.saturating_sub(s.balance.1), Instant::now()));
                }
                if !s.on || s.balance != (*cash, *bank) {
                    s.money_shown = Some(Instant::now()); // shown on joining and on every change
                }
                s.on = true;
                s.balance = (*cash, *bank);
            }
            SessionEvent::MoreKeys { keys } => {
                s.more_keys.extend(keys);
                s.more_keys.truncate(MAX_WEAPON_MODS);
            }
            SessionEvent::GiveWeapon { weapon, keys } => {
                let keys = with_more_keys(s, keys);
                s.grants.push_back((*weapon, keys));
            }
            SessionEvent::TakeWeapon { weapon } => s.takes.push_back(*weapon),
            SessionEvent::SavedAmmo { ammo } => {
                for &(w, n) in ammo {
                    s.saved_ammo.insert(w, n);
                    s.ammo_sent.insert(w, n);
                }
            }
            SessionEvent::DropSpawn { id, owner, weapon, pos, keys } => {
                let keys = with_more_keys(s, keys);
                if *owner == s.me
                    && let Some(m) = s.mine.iter_mut().find(|m| m.weapon == *weapon && m.id.is_none())
                {
                    m.id = Some(*id);
                }
                s.drops.insert(*id, DropInfo { owner: *owner, weapon: *weapon, pos: *pos, keys });
            }
            SessionEvent::DropGone { id, taker } => {
                let own = s.mine.iter().position(|m| m.id == Some(*id));
                let own = own.map(|i| s.mine.remove(i));
                if let Some(d) = s.drops.remove(id)
                    && d.owner == s.me
                    && *taker != s.me
                    // 0: the server let it expire; nobody took it.
                    && *taker != 0
                {
                    s.lost.push(d.weapon);
                    if let Some(o) = &own {
                        s.hide.push(o.object);
                    }
                    let left = if own.is_some() { "; hiding its object here (the game lets only its owner script delete it)" } else { "" };
                    s.notes.push(format!("our {} (drop {id}) was picked up by player {taker}: it goes if we carry it{left}", name(d.weapon)));
                }
            }
            _ => return false,
        }
        true
    })
}

/// A remote player's attachments for `weapon`.
pub fn on_remote_mods(player: u16, weapon: u32, keys: Vec<u32>) {
    with(|s| {
        s.remote_mods.entry(player).or_default().insert(weapon, keys);
    });
}

pub fn on_remote_left(player: u16) {
    with(|s| {
        s.remote_mods.remove(&player);
        s.copy_applied.remove(&player);
    });
}

/// Attachments to put on `player`'s copy `ped` now holding `weapon`, once per weapon change
/// (and again after a second when it did not take).
pub fn copy_mods_due(player: u16, ped: u64, weapon: u32, now: Instant) -> Option<Vec<u32>> {
    with(|s| {
        let keys = s.remote_mods.get(&player)?.get(&weapon)?.clone();
        if keys.is_empty() {
            return None;
        }
        if let Some((p, w, k, at)) = s.copy_applied.get(&player)
            && *p == ped
            && *w == weapon
            && (*k == keys || now.saturating_duration_since(*at) < Duration::from_secs(1))
        {
            return None;
        }
        s.copy_applied.insert(player, (ped, weapon, Vec::new(), now));
        Some(keys)
    })
}

pub fn copy_mods_applied(player: u16, ped: u64, weapon: u32, keys: Vec<u32>, now: Instant) {
    with(|s| {
        s.copy_applied.insert(player, (ped, weapon, keys, now));
    });
}

/// Next weapon the server gave us (with attachments).
pub fn next_grant(now: Instant) -> Option<(u32, Vec<u32>)> {
    with(|s| {
        let g = s.grants.pop_front()?;
        s.expected.push((g.0, now));
        if !g.1.is_empty() {
            s.pending_mods = Some((g.0, g.1.clone(), now + Duration::from_secs(5)));
        }
        Some(g)
    })
}

/// Next weapon the server took (`0`: all of them).
pub fn next_take(now: Instant) -> Option<u32> {
    with(|s| {
        let w = s.takes.pop_front()?;
        s.expected.push((w, now));
        if let Some(b) = &mut s.before_death {
            b.retain(|&x| w != 0 && x != w);
        }
        Some(w)
    })
}

/// Objects to hide now: our drops someone else picked up.
pub fn take_hidden_objects() -> Vec<u64> {
    with(|s| std::mem::take(&mut s.hide))
}

/// Our weapons someone else picked up that we carry now: they go at once (and their loss is
/// not a drop).
pub fn lost_carried(carried: &[u32], now: Instant) -> Vec<u32> {
    with(|s| {
        let found: Vec<u32> = s.lost.iter().copied().filter(|w| carried.contains(w)).collect();
        s.lost.retain(|w| !found.contains(w));
        s.expected.extend(found.iter().map(|&w| (w, now)));
        found
    })
}

/// Attachments still to put on a granted weapon once it is in hand.
pub fn pending_mods(now: Instant) -> Option<(u32, Vec<u32>)> {
    with(|s| {
        if s.pending_mods.as_ref().is_some_and(|p| now >= p.2) {
            s.pending_mods = None;
        }
        s.pending_mods.as_ref().map(|p| (p.0, p.1.clone()))
    })
}

pub fn pending_mods_done() {
    with(|s| s.pending_mods = None);
}

/// Whether our attachments are due to be read again (every 2 s while on).
pub fn mods_read_due(now: Instant) -> bool {
    with(|s| {
        if !s.on || s.mods_read_at.is_some_and(|t| now.saturating_duration_since(t) < Duration::from_secs(2)) {
            return false;
        }
        s.mods_read_at = Some(now);
        true
    })
}

/// `true` when `keys` on `weapon` differ from what was last sent (and remembers them).
pub fn mods_changed(weapon: u32, keys: &[u32]) -> bool {
    with(|s| {
        if s.sent_mods.get(&weapon).is_some_and(|k| k == keys) {
            return false;
        }
        s.sent_mods.insert(weapon, keys.to_vec());
        true
    })
}

/// `weapon` just left our hand (for telling two weapons that left at once apart).
pub fn on_held_change(weapon: u32, now: Instant) {
    with(|s| s.last_held = Some((weapon, now)));
}

/// Our own drops' objects, to check which still exist.
pub fn own_objects() -> Vec<u64> {
    with(|s| s.mine.iter().map(|m| m.object).collect())
}

/// Whether weapon objects near us should be looked at now: a weapon left and waits for one, or
/// one just left our hand (its object may come before the carried list shows it gone).
pub fn wants_ground_at(now: Instant) -> bool {
    with(|s| s.missing.iter().any(|m| now.saturating_duration_since(m.1) < MISSING_FOR) || s.last_held.is_some_and(|(_, t)| now.saturating_duration_since(t) < MISSING_FOR))
}

#[cfg(test)]
fn wants_ground() -> bool {
    with(|s| !s.missing.is_empty())
}

/// Whether `object` was already matched or turned down.
pub fn object_known(object: u64) -> bool {
    with(|s| s.used_objects.contains(&object) || s.ground.iter().any(|g| g.0 == object))
}

/// From death or a body change until [`GROUND_FOR`] after the give-back. 0.20.0 log: the body we
/// leave lets go of its weapons as pickups next to us and the new body starts with another set,
/// so weapons "left" and objects "appeared" at once and 25 sports items went out as `/drop`.
fn settling(s: &State, now: Instant) -> bool {
    s.before_death.is_some() || s.settle_until.is_some_and(|t| now < t)
}

/// A new weapon object lies on the ground next to us (checked: a valid weapon pickup, attached
/// to nobody). Returns `/drop` commands when it matches a weapon that left us.
pub fn on_ground_weapon(object: u64, pos: [f32; 3], now: Instant) -> Vec<String> {
    with(|s| {
        if settling(s, now) {
            if !s.used_objects.contains(&object) {
                s.used_objects.push(object);
                s.notes.push(format!("weapon object {object:#x} next to us during a body change or respawn: the old body's, not a drop"));
            }
            return Vec::new();
        }
        if !s.used_objects.contains(&object) && !s.ground.iter().any(|g| g.0 == object) {
            s.ground.push((object, pos, now));
        }
        match_drops(s, now)
    })
}

/// What changed in our carried weapons means: commands for the server, and weapons to take
/// off again (ours that someone else picked up). `alive` is false while dead, changing bodies
/// or in a duel. `object_live` says whether one of [`own_objects`] still exists.
pub fn on_local_loadout(before: &[u32], after: &[u32], pos: [f32; 3], alive: bool, now: Instant, object_live: &dyn Fn(u64) -> bool) -> (Vec<String>, Vec<u32>) {
    with(|s| {
        s.expected.retain(|(_, t)| now.saturating_duration_since(*t) < EXPECT_FOR);
        let mut cmds = Vec::new();
        let mut remove = Vec::new();
        if !s.on || before.is_empty() {
            return (cmds, remove);
        }
        let expected = |s: &State, w: u32| s.expected.iter().any(|&(e, _)| e == w || e == 0);
        for &w in after.iter().filter(|w| !before.contains(w)) {
            if expected(s, w) {
                continue;
            }
            if let Some(i) = s.lost.iter().position(|&l| l == w) {
                s.lost.remove(i);
                remove.push(w);
                continue;
            }
            s.missing.retain(|(m, _)| *m != w);
            if !alive {
                continue;
            }
            // Ours, back with us: its object is gone (we took it), or it is not known (then
            // only when we stand by it).
            if let Some(i) = s.mine.iter().position(|m| m.weapon == w && m.id.is_some() && !object_live(m.object)) {
                let m = s.mine.remove(i);
                let id = m.id.unwrap_or_default();
                s.notes.push(format!("took our {} back from the ground (drop {id})", name(w)));
                cmds.push(format!("/pickup {id}"));
                continue;
            }
            let own = s
                .drops
                .iter()
                .find(|(id, d)| d.owner == s.me && d.weapon == w && dist(d.pos, pos) <= RECLAIM_REACH_M && !s.mine.iter().any(|m| m.id == Some(**id)))
                .map(|(id, _)| *id);
            if let Some(id) = own {
                s.notes.push(format!("took our {} back from the ground (drop {id}, object unknown)", name(w)));
                cmds.push(format!("/pickup {id}"));
            }
        }
        if alive && !settling(s, now) {
            for &w in before.iter().filter(|w| !after.contains(w)) {
                // Thrown weapons run out when used; that is not a drop.
                if expected(s, w) || crate::weapons::class_of(w) == Some(crate::weapons::WeaponClass::Thrown) {
                    continue;
                }
                s.notes.push(format!("{} left our weapons; a drop only if it shows up on the ground", name(w)));
                s.missing.retain(|(m, _)| *m != w);
                s.missing.push((w, now));
            }
        }
        cmds.extend(match_drops(s, now));
        (cmds, remove)
    })
}

/// Pairs weapons that left us with weapon objects that appeared next to us.
fn match_drops(s: &mut State, now: Instant) -> Vec<String> {
    let mut cmds = Vec::new();
    // Expire old waits first: a weapon that left minutes ago must not take the next object
    // (0.16.0 test: Duke 1922 waited 6 min and was paired with another player's drop).
    let gone: Vec<u32> = s.missing.iter().filter(|m| now.saturating_duration_since(m.1) >= MISSING_FOR).map(|m| m.0).collect();
    for w in gone {
        s.notes.push(format!("{} left our weapons with nothing new on the ground: not a drop (slot swap, mission or game)", name(w)));
    }
    s.missing.retain(|m| now.saturating_duration_since(m.1) < MISSING_FOR);
    s.ground.retain(|g| now.saturating_duration_since(g.2) < GROUND_FOR);
    while !s.missing.is_empty() && !s.ground.is_empty() {
        let (object, pos, _) = s.ground.remove(0);
        s.used_objects.push(object);
        let held = s.last_held.filter(|(_, t)| now.saturating_duration_since(*t) < GROUND_FOR).map(|h| h.0);
        let i = if s.missing.len() == 1 { 0 } else { s.missing.iter().position(|m| Some(m.0) == held).unwrap_or(0) };
        let (w, _) = s.missing.remove(i);
        if !s.missing.is_empty() {
            let others: Vec<String> = s.missing.iter().map(|m| name(m.0)).collect();
            s.notes.push(format!("one weapon on the ground but {} left at once: sending {} ({}), still waiting for {}", s.missing.len() + 1, name(w), if Some(w) == held { "it was in hand" } else { "a guess" }, others.join(", ")));
        }
        let keys = s.sent_mods.get(&w).cloned().unwrap_or_default();
        cmds.extend(drop_commands(w, pos, &keys, s.long_keys));
        s.mine.push(OwnDrop { weapon: w, object, id: None });
        if let Some(b) = &mut s.before_death {
            b.retain(|&x| x != w);
        }
    }
    if s.used_objects.len() > 64 {
        s.used_objects.drain(..32);
    }
    cmds
}

/// `/drop <weapon> <x,y,z> [keys]`, after `/dropkeys` lines with the keys past the first
/// [`MAX_LINE_KEYS`] when the server reads them.
fn drop_commands(weapon: u32, pos: [f32; 3], keys: &[u32], long_keys: bool) -> Vec<String> {
    let hex = |k: &[u32]| k.iter().map(|k| format!("{k:x}")).collect::<Vec<_>>().join(",");
    let keys = &keys[..keys.len().min(MAX_WEAPON_MODS)];
    let (line, more) = keys.split_at(keys.len().min(MAX_LINE_KEYS));
    let mut out: Vec<String> = if long_keys { more.chunks(MORE_KEYS_PER_LINE).map(|c| format!("/dropkeys {}", hex(c))).collect() } else { Vec::new() };
    out.push(format!("/drop {weapon:x} {:.2},{:.2},{:.2} {}", pos[0], pos[1], pos[2], hex(line)).trim_end().to_owned());
    out
}

/// Death and body changes (`ok`: alive in our own body, not in a duel). Returns whether our
/// carried list must not go to the server now: from death or the change until the weapons we
/// had are back (given back once alive for [`RESTORE_AFTER`]).
pub fn tick_life(ok: bool, in_duel: bool, carried: &[u32], now: Instant) -> bool {
    with(|s| {
        if !s.on || in_duel {
            // The duel gives and takes its own weapons.
            s.before_death = None;
            return false;
        }
        if !ok {
            s.alive_since = None;
            if s.before_death.is_none() {
                s.notes.push(format!("dead or changing bodies: keeping our {} weapons ({})", carried.len(), carried.iter().map(|&w| name(w)).collect::<Vec<_>>().join(", ")));
                s.before_death = Some(carried.to_vec());
                s.missing.clear();
            }
            return true;
        }
        let Some(before) = &s.before_death else {
            // After a give-back: held until its grants are worked off (one per tick).
            if s.grants.is_empty() {
                s.alive_since = None;
            }
            return s.alive_since.is_some();
        };
        let since = *s.alive_since.get_or_insert(now);
        if now.saturating_duration_since(since) < RESTORE_AFTER {
            return true;
        }
        let back: Vec<u32> = before.iter().copied().filter(|w| !carried.contains(w)).collect();
        s.notes.push(format!("alive again: giving back {} weapons{}", back.len(), if back.is_empty() { String::new() } else { format!(" ({})", back.iter().map(|&w| name(w)).collect::<Vec<_>>().join(", ")) }));
        for w in back {
            let keys = s.sent_mods.get(&w).cloned().unwrap_or_default();
            s.grants.push_back((w, keys));
        }
        s.before_death = None;
        s.settle_until = Some(now + GROUND_FOR);
        s.ground.clear();
        true
    })
}

/// `/pickup <id>` for the nearest weapon of someone else within reach, on a fresh press of the
/// pickup key (never while the menu or chat is open, or while dead).
pub fn poll_pickup(pos: [f32; 3], key_down: bool, blocked: bool) -> Option<String> {
    with(|s| {
        s.me_pos = pos;
        let pressed = key_down && !s.pickup_was_down;
        s.pickup_was_down = key_down;
        if !s.on || !pressed || blocked {
            return None;
        }
        s.drops
            .iter()
            .filter(|(_, d)| d.owner != s.me)
            .map(|(id, d)| (*id, dist(d.pos, pos)))
            .filter(|&(_, m)| m <= PICKUP_REACH_M)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(id, _)| format!("/pickup {id}"))
    })
}

/// Labels for weapons on the ground near the camera at `cam` (not our own: we see the real one),
/// just above each weapon; `[E]` only when we stand close enough to take it.
pub fn drop_labels(cam: [f32; 3]) -> Vec<(String, [f32; 3])> {
    with(|s| {
        s.drops
            .values()
            .filter(|d| d.owner != s.me && dist(d.pos, cam) <= LABEL_REACH_M)
            .map(|d| {
                let hint = if dist(d.pos, s.me_pos) <= PICKUP_REACH_M { " [E]" } else { "" };
                (format!("{}{hint}", name(d.weapon)), [d.pos[0], d.pos[1], d.pos[2] + LABEL_RISE_M])
            })
            .collect()
    })
}

fn dist(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    const PISTOL: u32 = 0x1B06_D571;

    #[test]
    fn the_hud_shows_the_balance_and_the_last_change_then_fades_it() {
        reset();
        assert!(card_view(Instant::now()).is_none(), "nothing before the server's balance");
        on_notice(&SessionEvent::Balance { cash: 100, bank: 50 });
        let v = card_view(Instant::now()).unwrap();
        assert_eq!((v.cash, v.bank, v.change), (100, 50, None), "the first balance is not a change");
        on_notice(&SessionEvent::Balance { cash: 600, bank: 30 });
        let now = Instant::now();
        assert_eq!(card_view(now).unwrap().change, Some((500, -20, 255)));
        assert!(card_view(now + Duration::from_millis(4500)).unwrap().change.unwrap().2 < 255, "fading");
        assert!(card_view(now + Duration::from_secs(6)).is_none(), "hidden again once nothing changed for 6 s");
        // A different weapon in hand shows it again; the same one does not.
        let later = now + Duration::from_secs(10);
        note_held_weapon(PISTOL, later);
        assert!(card_view(later).is_none(), "the first weapon seen is no change");
        note_held_weapon(PISTOL, later);
        assert!(card_view(later).is_none());
        note_held_weapon(0, later);
        assert_eq!(card_view(later).map(|v| v.alpha), Some(255), "putting it away shows the money");
        reset();
    }
    const KNIFE: u32 = 0x1111_0001;
    const BAT: u32 = 0x1111_0002;
    const LIVE: &dyn Fn(u64) -> bool = &|_| true;
    const GONE: &dyn Fn(u64) -> bool = &|_| false;

    fn start(t: Instant) {
        on_connected(1, true, true);
        assert!(on_notice(&SessionEvent::Balance { cash: 50, bank: 7 }));
        let _ = tick_life(true, false, &[], t);
    }

    #[test]
    fn saved_rounds_come_back_and_only_changes_are_reported() {
        let t = Instant::now();
        start(t);
        assert!(on_notice(&SessionEvent::SavedAmmo { ammo: vec![(PISTOL, 45)] }));
        assert!(on_notice(&SessionEvent::GiveWeapon { weapon: PISTOL, keys: vec![] }));
        assert!(!ammo_report_due(t), "a give is waiting");
        assert_eq!(next_grant(t), Some((PISTOL, vec![])));
        assert_eq!((saved_rounds(PISTOL), saved_rounds(BAT)), (Some(45), None), "none saved: full");
        // Set, then read back: a short count is set again, at most AMMO_TRIES times.
        check_rounds_later(PISTOL, 45, 0, t);
        assert_eq!(due_rounds_check(t), None);
        let back = t + AMMO_CHECK_AFTER;
        assert_eq!(due_rounds_check(back), Some((PISTOL, 45, 1)));
        check_rounds_later(PISTOL, 45, 1, back);
        check_rounds_later(PISTOL, 45, AMMO_TRIES, back);
        assert_eq!(due_rounds_check(back + AMMO_CHECK_AFTER), None, "the last try is not checked again");
        // Reports wait for the gives to settle, then say only what changed.
        assert!(!ammo_report_due(back));
        let later = back + AMMO_SETTLE;
        assert!(ammo_report_due(later));
        assert!(!ammo_report_due(later), "once per AMMO_REPORT_EVERY");
        assert_eq!(ammo_lines(&[(PISTOL, 45)]), Vec::<String>::new(), "the saved count is not news");
        assert_eq!(ammo_lines(&[(PISTOL, 30), (BAT, 99_999)]), vec![format!("/ammo {PISTOL:x}=30,{BAT:x}=9999")]);
        assert_eq!(ammo_lines(&[(PISTOL, 30), (BAT, 9_999)]), Vec::<String>::new());
        assert_eq!(saved_rounds(PISTOL), Some(30), "a weapon given back later gets the last count");
        assert!(ammo_report_due(later + AMMO_REPORT_EVERY));
        // A server without the ammo cap hears nothing.
        on_connected(1, true, false);
        assert!(on_notice(&SessionEvent::Balance { cash: 1, bank: 1 }));
        assert!(!ammo_report_due(later + AMMO_REPORT_EVERY * 2));
    }

    #[test]
    fn a_weapon_that_leaves_without_an_object_is_no_drop() {
        let t = Instant::now();
        start(t);
        // Server gives a weapon: it arrives in our hands, which is not a pickup or a drop.
        assert!(on_notice(&SessionEvent::GiveWeapon { weapon: PISTOL, keys: vec![] }));
        assert_eq!(next_grant(t), Some((PISTOL, vec![])));
        assert_eq!(on_local_loadout(&[5], &[5, PISTOL], [0.0; 3], true, t, LIVE), (vec![], vec![]));
        // A new knife pushes the old one out of its slot (to the trunk): nothing on the ground.
        let later = t + Duration::from_secs(30);
        assert!(on_local_loadout(&[KNIFE, PISTOL], &[BAT, PISTOL], [0.0; 3], true, later, LIVE).0.is_empty());
        assert!(wants_ground());
        let (cmds, _) = on_local_loadout(&[BAT, PISTOL], &[BAT, PISTOL], [0.0; 3], true, later + MISSING_FOR, LIVE);
        assert!(cmds.is_empty());
        assert!(!wants_ground());
        assert!(take_notes().iter().any(|n| n.contains("not a drop")));
        // Dead: losing weapons is not dropping them either.
        assert!(on_local_loadout(&[BAT], &[], [0.0; 3], false, later, LIVE).0.is_empty());
        assert!(!wants_ground());
    }

    #[test]
    fn a_weapon_object_next_to_us_makes_a_drop_at_its_place() {
        let t = Instant::now();
        start(t);
        assert!(mods_changed(PISTOL, &[0xab, 0xcd]));
        assert!(!mods_changed(PISTOL, &[0xab, 0xcd]));
        // Loss first, object a moment later.
        assert!(on_local_loadout(&[5, PISTOL], &[5], [1.0, 2.0, 3.0], true, t, LIVE).0.is_empty());
        let at = [1.5, 2.25, 2.0];
        assert_eq!(on_ground_weapon(77, at, t + Duration::from_millis(500)), vec![format!("/drop {PISTOL:x} 1.50,2.25,2.00 ab,cd")]);
        assert!(object_known(77));
        assert!(on_ground_weapon(78, at, t).is_empty(), "nothing else left us");
        // Object first (seen before the carried list was read), loss after.
        let t2 = t + Duration::from_secs(20);
        assert!(on_ground_weapon(79, [0.0; 3], t2).is_empty());
        let (cmds, _) = on_local_loadout(&[5, KNIFE], &[5], [0.0; 3], true, t2 + Duration::from_secs(2), LIVE);
        assert_eq!(cmds, vec![format!("/drop {KNIFE:x} 0.00,0.00,0.00")]);
    }

    #[test]
    fn an_old_wait_never_takes_a_later_object() {
        let t = Instant::now();
        start(t);
        // Duke left, nothing appeared, and the carried list did not change for minutes.
        assert!(on_local_loadout(&[5, PISTOL], &[5], [0.0; 3], true, t, LIVE).0.is_empty());
        let later = t + Duration::from_secs(360);
        assert!(!wants_ground_at(later), "a stale wait does not keep the ground scan on");
        assert!(on_ground_weapon(90, [0.0; 3], later).is_empty(), "someone else's weapon is not our drop");
        assert!(take_notes().iter().any(|n| n.contains("not a drop")));
    }

    #[test]
    fn two_weapons_gone_one_object_sends_the_one_in_hand() {
        let t = Instant::now();
        start(t);
        assert!(!wants_ground_at(t));
        on_held_change(BAT, t);
        assert!(wants_ground_at(t), "a weapon just left our hand: look at the ground");
        assert!(!wants_ground_at(t + MISSING_FOR));
        assert!(on_local_loadout(&[KNIFE, BAT, 5], &[5], [0.0; 3], true, t, LIVE).0.is_empty());
        assert_eq!(on_ground_weapon(5, [0.0; 3], t), vec![format!("/drop {BAT:x} 0.00,0.00,0.00")]);
        assert!(take_notes().iter().any(|n| n.contains("2 left at once") && n.contains("in hand")));
        assert!(wants_ground(), "the knife still waits");
    }

    #[test]
    fn a_body_change_drops_nothing() {
        let t = Instant::now();
        start(t);
        // Changing bodies: the old body lets go of its weapons next to us, the new one lacks some.
        assert!(tick_life(false, false, &[5, PISTOL, BAT], t));
        on_held_change(BAT, t);
        assert!(on_local_loadout(&[5, PISTOL, BAT], &[5], [0.0; 3], true, t, LIVE).0.is_empty());
        assert!(!wants_ground(), "nothing waits for an object");
        assert!(on_ground_weapon(60, [0.0; 3], t).is_empty(), "the old body's object");
        assert!(object_known(60), "turned down for good");
        // Alive in the new body: the missing ones come back as grants, not drops.
        assert!(tick_life(true, false, &[5], t));
        let back = t + RESTORE_AFTER;
        assert!(tick_life(true, false, &[5], back));
        assert_eq!(with(|s| s.grants.len()), 2);
        // Right after the give-back, a grant's slot swap and a late object are still no drop.
        assert!(on_local_loadout(&[5, PISTOL], &[5], [0.0; 3], true, back, LIVE).0.is_empty());
        assert!(on_ground_weapon(61, [0.0; 3], back + Duration::from_secs(1)).is_empty());
        // Once settled, a real drop is one again.
        let later = back + GROUND_FOR;
        assert!(on_local_loadout(&[5, PISTOL], &[5], [0.0; 3], true, later, LIVE).0.is_empty());
        assert_eq!(on_ground_weapon(62, [0.0; 3], later), vec![format!("/drop {PISTOL:x} 0.00,0.00,0.00")]);
    }

    #[test]
    fn forty_attachments_split_over_lines_both_ways() {
        let keys: Vec<u32> = (0..40).map(|i| 0xa000_0000 + i).collect();
        let cmds = drop_commands(PISTOL, [-12345.678, 9999.99, -100.0], &keys, true);
        assert_eq!(cmds.len(), 3);
        assert!(cmds.iter().all(|c| c.len() <= vicelink_mp_proto::MAX_CHAT_BYTES), "{cmds:?}");
        let parse = |c: &str| c.rsplit(' ').next().unwrap().split(',').map(|h| u32::from_str_radix(h, 16).unwrap()).collect::<Vec<_>>();
        let mut back = parse(&cmds[2]);
        back.extend(parse(&cmds[0]));
        back.extend(parse(&cmds[1]));
        assert!(cmds[0].starts_with("/dropkeys ") && cmds[2].starts_with("/drop "));
        assert_eq!(back, keys);
        // A server without /dropkeys gets the first 15 only.
        assert_eq!(drop_commands(PISTOL, [0.0; 3], &keys, false).len(), 1);

        // From the server: EK lines then the line itself make the 40 again.
        let t = Instant::now();
        start(t);
        assert!(on_notice(&SessionEvent::MoreKeys { keys: keys[15..35].to_vec() }));
        assert!(on_notice(&SessionEvent::MoreKeys { keys: keys[35..].to_vec() }));
        assert!(on_notice(&SessionEvent::GiveWeapon { weapon: PISTOL, keys: keys[..15].to_vec() }));
        assert_eq!(next_grant(t), Some((PISTOL, keys.clone())));
        assert!(on_notice(&SessionEvent::DropSpawn { id: 3, owner: 2, weapon: PISTOL, pos: [0.0; 3], keys: keys[..15].to_vec() }));
        assert_eq!(with(|s| s.drops[&3].keys.len()), 15, "no EK lines before it: its own keys only");
    }

    #[test]
    fn own_drops_come_back_only_when_their_object_is_gone() {
        let t = Instant::now();
        start(t);
        let _ = on_local_loadout(&[5, PISTOL], &[5], [0.0; 3], true, t, LIVE);
        let _ = on_ground_weapon(42, [1.0, 0.0, 0.0], t);
        assert_eq!(own_objects(), vec![42]);
        on_notice(&SessionEvent::DropSpawn { id: 9, owner: 1, weapon: PISTOL, pos: [1.0, 0.0, 0.0], keys: vec![] });
        // Another pistol from somewhere while ours still lies there: not ours back.
        assert!(on_local_loadout(&[5], &[5, PISTOL], [1.0, 0.0, 0.0], true, t, LIVE).0.is_empty());
        // Ours is gone from the ground and a pistol is back: we took it.
        assert_eq!(on_local_loadout(&[5], &[5, PISTOL], [1.0, 0.0, 0.0], true, t, GONE).0, vec!["/pickup 9".to_string()]);
        assert!(own_objects().is_empty());
    }

    #[test]
    fn a_drop_someone_else_took_leaves_us_at_once() {
        let t = Instant::now();
        start(t);
        let _ = on_local_loadout(&[5, PISTOL], &[5], [0.0; 3], true, t, LIVE);
        let _ = on_ground_weapon(42, [1.0, 0.0, 0.0], t);
        on_notice(&SessionEvent::DropSpawn { id: 9, owner: 1, weapon: PISTOL, pos: [1.0, 0.0, 0.0], keys: vec![] });
        on_notice(&SessionEvent::DropGone { id: 9, taker: 2 });
        assert!(take_notes().iter().any(|n| n.contains("picked up by player 2")));
        assert_eq!(take_hidden_objects(), vec![42], "our object on the ground gets hidden");
        assert!(take_hidden_objects().is_empty());
        assert!(lost_carried(&[5], t).is_empty(), "not with us: nothing to take");
        assert_eq!(lost_carried(&[5, PISTOL], t), vec![PISTOL]);
        // Its loss now is the take, not a drop.
        assert!(on_local_loadout(&[5, PISTOL], &[5], [0.0; 3], true, t, LIVE).0.is_empty());
        assert!(!wants_ground());
        // Expired on the server (taker 0): nobody took it, so nothing is hidden or taken off.
        let _ = on_local_loadout(&[5, BAT], &[5], [0.0; 3], true, t, LIVE);
        let _ = on_ground_weapon(43, [0.0; 3], t);
        on_notice(&SessionEvent::DropSpawn { id: 11, owner: 1, weapon: BAT, pos: [0.0; 3], keys: vec![] });
        on_notice(&SessionEvent::DropGone { id: 11, taker: 0 });
        assert!(take_hidden_objects().is_empty());
        assert!(lost_carried(&[5, BAT], t).is_empty());
        // Taken from the ground in our game before the news came: it goes when it shows up.
        on_notice(&SessionEvent::DropSpawn { id: 10, owner: 1, weapon: BAT, pos: [0.0; 3], keys: vec![] });
        on_notice(&SessionEvent::DropGone { id: 10, taker: 2 });
        assert_eq!(on_local_loadout(&[5], &[5, BAT], [0.0; 3], true, t, LIVE).1, vec![BAT]);
    }

    #[test]
    fn labels_sit_on_the_weapon_and_offer_e_only_in_reach() {
        let t = Instant::now();
        start(t);
        on_notice(&SessionEvent::DropSpawn { id: 9, owner: 1, weapon: PISTOL, pos: [1.0, 2.0, 3.0], keys: vec![] });
        on_notice(&SessionEvent::DropSpawn { id: 10, owner: 2, weapon: PISTOL, pos: [10.0, 0.0, 0.0], keys: vec![] });
        assert_eq!(poll_pickup([0.0; 3], false, false), None);
        let labels = drop_labels([0.0; 3]);
        assert_eq!(labels.len(), 1, "not our own");
        assert!(!labels[0].0.ends_with("[E]"), "10 m away: name only");
        assert_eq!(labels[0].1, [10.0, 0.0, 0.25]);
        assert_eq!(poll_pickup([9.0, 0.0, 0.0], true, false), Some("/pickup 10".into()));
        assert_eq!(poll_pickup([9.0, 0.0, 0.0], true, false), None, "held key is one press");
        assert!(drop_labels([0.0; 3])[0].0.ends_with(" [E]"));
        assert_eq!(poll_pickup([9.0, 0.0, 0.0], false, true), None);
        assert_eq!(poll_pickup([9.0, 0.0, 0.0], true, true), None, "dead or menu open");
        reset();
        assert_eq!(balance(), None);
    }

    #[test]
    fn death_keeps_our_weapons_and_gives_them_back() {
        let t = Instant::now();
        start(t);
        assert!(mods_changed(PISTOL, &[7]));
        assert!(!tick_life(true, false, &[PISTOL, KNIFE, BAT], t), "alive: reports go out");
        assert!(tick_life(false, false, &[PISTOL, KNIFE, BAT], t), "dead: held");
        // The server takes the bat meanwhile: it is not given back.
        on_notice(&SessionEvent::TakeWeapon { weapon: BAT });
        assert_eq!(next_take(t), Some(BAT));
        // Alive again with only the knife: held a while, then the pistol comes back.
        assert!(tick_life(true, false, &[KNIFE], t + Duration::from_secs(1)));
        assert!(tick_life(true, false, &[KNIFE], t + Duration::from_secs(4)));
        assert!(tick_life(true, false, &[KNIFE], t + Duration::from_secs(5)));
        assert_eq!(next_grant(t), Some((PISTOL, vec![7])));
        assert_eq!(next_grant(t), None);
        assert!(!tick_life(true, false, &[KNIFE, PISTOL], t + Duration::from_secs(6)), "all back: reports go out");
        // A duel handles its own weapons.
        assert!(!tick_life(false, true, &[KNIFE], t));
    }
}
