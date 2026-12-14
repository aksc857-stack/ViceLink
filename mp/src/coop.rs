// SPDX-License-Identifier: GPL-3.0-or-later
//! Co-op sessions (0.17.0, `caps::COOP`, host setting `coop`): while the server granted it, the
//! story world stays on whatever `mp.ini` says (no Empty World, police, random events and
//! trains on, no mission lock, no forced character picker), and `ViceLink-coop-*.log` records
//! the whole session.

#[cfg(not(test))]
static ACTIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(test)]
thread_local! {
    // Per test thread: parallel tests must not see each other's sessions.
    static ACTIVE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Counts sessions, so what we told the last server is told again to a new one at once.
static SESSION: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Which session this is (changes on every start).
pub fn session() -> u32 {
    SESSION.load(std::sync::atomic::Ordering::Acquire)
}

/// Called when a session starts (`granted`: the server gave `caps::COOP`) and ends (`false`).
pub fn set_active(granted: bool) {
    if granted {
        SESSION.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    }
    #[cfg(not(test))]
    ACTIVE.store(granted, std::sync::atomic::Ordering::Release);
    #[cfg(test)]
    ACTIVE.with(|a| a.set(granted));
}

#[cfg(not(test))]
static ON_MISSION: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
// Tests: per thread like `ACTIVE`, so other tests' sessions never flip it under one.
#[cfg(test)]
thread_local! {
    static ON_MISSION: std::sync::atomic::AtomicBool = const { std::sync::atomic::AtomicBool::new(false) };
}

/// Set by the mission watch: we are on a story mission (its people are shared too).
pub fn set_on_mission(on: bool) {
    #[cfg(not(test))]
    ON_MISSION.store(on, std::sync::atomic::Ordering::Release);
    #[cfg(test)]
    ON_MISSION.with(|m| m.store(on, std::sync::atomic::Ordering::Release));
}

fn on_mission() -> bool {
    #[cfg(not(test))]
    return ON_MISSION.load(std::sync::atomic::Ordering::Acquire);
    #[cfg(test)]
    return ON_MISSION.with(|m| m.load(std::sync::atomic::Ordering::Acquire));
}

/// Co-op and on a story mission: our zone shares the mission's people, not only passers-by.
pub fn sharing_mission() -> bool {
    active() && on_mission()
}

/// Whether this session is a co-op one.
#[inline]
pub fn active() -> bool {
    #[cfg(not(test))]
    return ACTIVE.load(std::sync::atomic::Ordering::Acquire);
    #[cfg(test)]
    ACTIVE.with(|a| a.get())
}

// ---- Story scenes, pause and votes (0.17.0 second part) -------------------------------------
//
// The game's main tick (where every module runs) stops while the game is paused (ESC, or our own
// hold at a cutscene). `pause_safe_tick` keeps running every frame on the same thread
// (`0xb0c990` calls the main tick only when not paused), so it carries what must go on then:
// the "still here" state, and letting go of a hold once the server says everyone is there.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use vicelink_mp_proto::player::PlayerState;

use crate::logger::LogHandle;
use crate::net::OutboundSender;

/// Our game sent a state without its main tick for this long: it is paused.
const PAUSED_AFTER_MS: u64 = 1000;
/// How often the paused game repeats its last state (the others drop a copy after 8 s).
const PAUSED_STATE_EVERY_MS: u64 = 1000;
/// Longest a cutscene hold waits for the others before the scene plays anyway.
pub const HOLD_MAX_MS: u64 = 60_000;
/// Frames the skip button is pressed for once everyone voted.
const SKIP_PRESS_FRAMES: u32 = 12;

static IN_SCENE: AtomicBool = AtomicBool::new(false);
/// The PauseSafeTick hook is registered: only it ends a hold (unpause, [`HOLD_MAX_MS`]), so no
/// hold may pause the game without it (0.20.0: the game stayed paused for good).
static PAUSE_TICK_READY: AtomicBool = AtomicBool::new(false);

pub fn set_pause_tick_ready(on: bool) {
    PAUSE_TICK_READY.store(on, Ordering::Release);
}

/// Whether a hold can pause the game (something will unpause it).
pub fn pause_tick_ready() -> bool {
    PAUSE_TICK_READY.load(Ordering::Acquire)
}
static MAIN_TICK_MS: AtomicU64 = AtomicU64::new(0);
static PAUSED_SENT_MS: AtomicU64 = AtomicU64::new(0);
static HOLD_SCENE: AtomicU32 = AtomicU32::new(0);
static HOLD_SINCE_MS: AtomicU64 = AtomicU64::new(0);
static RELEASED_SCENE: AtomicU32 = AtomicU32::new(0);
static SKIP_FRAMES: AtomicU32 = AtomicU32::new(0);
static LINK: Mutex<Option<Link>> = Mutex::new(None);
/// Lock-on choice: our vote (control hash) while held, since when, and the server's decision.
static CHOICE_MINE: AtomicU32 = AtomicU32::new(0);
static CHOICE_SINCE_MS: AtomicU64 = AtomicU64::new(0);
static CHOICE_DECIDED: AtomicU32 = AtomicU32::new(0);
static CHOICE_PRESS: AtomicU32 = AtomicU32::new(0);

struct Link {
    out: OutboundSender,
    log: Option<LogHandle>,
    last: Option<PlayerState>,
}

/// Milliseconds on one clock for the main tick and the pause tick.
pub fn now_ms() -> u64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64
}

/// Session start (any session, co-op or not: the paused state helps everyone) and end (`None`).
pub fn link(out: Option<(OutboundSender, Option<LogHandle>)>) {
    let ending = out.is_none();
    if let Ok(mut l) = LINK.lock() {
        *l = out.map(|(out, log)| Link { out, log, last: None });
    }
    IN_SCENE.store(false, Ordering::Release);
    SKIP_FRAMES.store(0, Ordering::Release);
    CHOICE_DECIDED.store(0, Ordering::Release);
    CHOICE_PRESS.store(0, Ordering::Release);
    if !ending {
        CHOICE_MINE.store(0, Ordering::Release);
    }
    for list in [&PAUSED_PLAYERS, &OTHERS_ON_MISSION] {
        if let Ok(mut v) = list.lock() {
            v.clear();
        }
    }
    if let Ok(mut v) = STAND_INS.lock() {
        v.clear();
    }
    if ending {
        // A hold still on (session gone) lets go at the next pause tick.
        RELEASED_SCENE.store(u32::MAX, Ordering::Release);
    } else {
        HOLD_SCENE.store(0, Ordering::Release);
        RELEASED_SCENE.store(0, Ordering::Release);
    }
}

/// Main tick: alive, and the state we just sent (repeated while paused).
pub fn note_main_tick(sent: Option<PlayerState>) {
    MAIN_TICK_MS.store(now_ms(), Ordering::Release);
    if let Some(s) = sent
        && let Ok(mut l) = LINK.lock()
        && let Some(l) = l.as_mut()
    {
        l.last = Some(s);
    }
}

fn log(msg: String) {
    if let Ok(l) = LINK.lock()
        && let Some(log) = l.as_ref().and_then(|l| l.log.as_ref())
    {
        log.info(msg);
    }
}

static PAUSED_PLAYERS: Mutex<Vec<u16>> = Mutex::new(Vec::new());
static OTHERS_ON_MISSION: Mutex<Vec<u16>> = Mutex::new(Vec::new());

fn set_listed(list: &Mutex<Vec<u16>>, player: u16, on: bool) {
    if let Ok(mut v) = list.lock() {
        let at = v.iter().position(|&p| p == player);
        match (on, at) {
            (true, None) => v.push(player),
            (false, Some(i)) => {
                v.swap_remove(i);
            }
            _ => {}
        }
    }
}

/// A remote player's game is paused (their state carries `pflag::PAUSED`).
pub fn set_player_paused(player: u16, paused: bool) {
    set_listed(&PAUSED_PLAYERS, player, paused);
}

static STAND_INS: Mutex<Vec<(u16, u64)>> = Mutex::new(Vec::new());

/// A story ped (the mission's own Jason/Lucia) sits where `player` sits: it is shown in their
/// place. Returns whether it changed.
pub fn set_stand_in(player: u16, ped: Option<u64>) -> bool {
    let Ok(mut v) = STAND_INS.lock() else { return false };
    let at = v.iter().position(|e| e.0 == player);
    match (ped, at) {
        (Some(p), Some(i)) if v[i].1 == p => false,
        (Some(p), Some(i)) => {
            v[i].1 = p;
            true
        }
        (Some(p), None) => {
            v.push((player, p));
            true
        }
        (None, Some(i)) => {
            v.swap_remove(i);
            true
        }
        (None, None) => false,
    }
}

/// Story peds now standing in for a player (kept visible).
pub fn stand_ins() -> Vec<u64> {
    STAND_INS.lock().map(|v| v.iter().map(|e| e.1).collect()).unwrap_or_default()
}

/// Another co-op player is on a story mission too (our cutscenes wait for them).
pub fn others_on_mission() -> bool {
    OTHERS_ON_MISSION.lock().is_ok_and(|v| !v.is_empty())
}

/// For name labels: this player's game is paused.
pub fn player_paused(player: u16) -> bool {
    PAUSED_PLAYERS.lock().is_ok_and(|v| v.contains(&player))
}

/// Our local cutscene state (co-op only; set every frame by the scene watch).
pub fn set_in_cutscene(on: bool) {
    IN_SCENE.store(on, Ordering::Release);
}

/// A story cutscene plays here in a co-op session: player copies and name labels stay out of it.
pub fn in_cutscene() -> bool {
    active() && IN_SCENE.load(Ordering::Acquire)
}

/// Starts holding at cutscene `scene` (the caller paused the game).
pub fn start_hold(scene: u32) {
    HOLD_SINCE_MS.store(now_ms(), Ordering::Release);
    HOLD_SCENE.store(scene, Ordering::Release);
}

/// The scene we hold at (0: none).
pub fn holding() -> u32 {
    HOLD_SCENE.load(Ordering::Acquire)
}

/// Skip button presses still to send (counts down once per call).
pub fn take_skip_press() -> bool {
    SKIP_FRAMES.try_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_sub(1)).is_ok()
}

/// Net thread: server lines that must work while our game is paused.
pub fn on_net_event(ev: &vicelink_mp_server::SessionEvent) {
    use vicelink_mp_server::SessionEvent as E;
    match ev {
        E::CoopRelease { scene } => {
            RELEASED_SCENE.fetch_max(*scene, Ordering::AcqRel);
        }
        E::CoopSkip { .. } => SKIP_FRAMES.store(SKIP_PRESS_FRAMES, Ordering::Release),
        E::CoopChoice { control } => CHOICE_DECIDED.store(*control, Ordering::Release),
        E::CoopStory { player, mission, .. } => set_listed(&OTHERS_ON_MISSION, *player, *mission),
        E::PlayerLeft { player_id, .. } => {
            set_listed(&OTHERS_ON_MISSION, *player_id, false);
            set_stand_in(*player_id, None);
            set_player_paused(*player_id, false);
        }
        _ => {}
    }
}

/// We voted for lock-on option `control` (the caller paused the game until everyone chose).
pub fn start_choice_hold(control: u32) {
    CHOICE_DECIDED.store(0, Ordering::Release);
    CHOICE_SINCE_MS.store(now_ms(), Ordering::Release);
    CHOICE_MINE.store(control, Ordering::Release);
}

/// Waiting for the others' choices.
pub fn choosing() -> bool {
    CHOICE_MINE.load(Ordering::Acquire) != 0
}

/// The option to press now (the decision), with how many frames are left; `None` when none.
pub fn take_choice_press() -> Option<u32> {
    let c = CHOICE_PRESS.load(Ordering::Acquire);
    if c == 0 {
        return None;
    }
    CHOICE_PRESS_FRAMES.try_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_sub(1)).ok().map(|_| c).or_else(|| {
        CHOICE_PRESS.store(0, Ordering::Release);
        None
    })
}

/// Frames a chosen option is pressed for.
const CHOICE_PRESS_FRAMES_MAX: u32 = 8;
static CHOICE_PRESS_FRAMES: AtomicU32 = AtomicU32::new(0);

/// Pause tick: the choice wait ends with the server's decision or after 60 s (then ours).
fn choice_step(now: u64) -> Option<(u32, &'static str)> {
    let mine = CHOICE_MINE.load(Ordering::Acquire);
    if mine == 0 {
        // A decision for a player who did not vote (not locked on yet) is pressed too.
        let d = CHOICE_DECIDED.swap(0, Ordering::AcqRel);
        if d != 0 {
            CHOICE_PRESS_FRAMES.store(CHOICE_PRESS_FRAMES_MAX, Ordering::Release);
            CHOICE_PRESS.store(d, Ordering::Release);
        }
        return None;
    }
    let decided = CHOICE_DECIDED.swap(0, Ordering::AcqRel);
    let (control, why) = if decided != 0 {
        (decided, "everyone chose")
    } else if now.saturating_sub(CHOICE_SINCE_MS.load(Ordering::Acquire)) >= HOLD_MAX_MS {
        (mine, "waited 60 s, ours is played")
    } else {
        return None;
    };
    CHOICE_MINE.store(0, Ordering::Release);
    CHOICE_PRESS_FRAMES.store(CHOICE_PRESS_FRAMES_MAX, Ordering::Release);
    CHOICE_PRESS.store(control, Ordering::Release);
    Some((control, why))
}

/// What the pause tick decided (pure, for tests): send the paused state, let go of the hold.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct PauseStep {
    pub send_paused_state: bool,
    pub release: Option<&'static str>,
}

pub fn pause_step(now: u64, main_at: u64, paused_sent_at: u64, hold: u32, hold_since: u64, released: u32) -> PauseStep {
    let paused = main_at != 0 && now.saturating_sub(main_at) >= PAUSED_AFTER_MS;
    PauseStep {
        send_paused_state: paused && now.saturating_sub(paused_sent_at) >= PAUSED_STATE_EVERY_MS,
        release: if hold == 0 {
            None
        } else if released >= hold {
            Some("everyone reached the cutscene")
        } else if now.saturating_sub(hold_since) >= HOLD_MAX_MS {
            Some("waited 60 s, going on anyway")
        } else {
            None
        },
    }
}

/// Runs every frame from `pause_safe_tick`, paused or not. Returns `true` when the caller must
/// unpause the game now (a hold ended).
pub fn on_pause_safe_tick() -> bool {
    let now = now_ms();
    let step = pause_step(
        now,
        MAIN_TICK_MS.load(Ordering::Acquire),
        PAUSED_SENT_MS.load(Ordering::Acquire),
        HOLD_SCENE.load(Ordering::Acquire),
        HOLD_SINCE_MS.load(Ordering::Acquire),
        RELEASED_SCENE.load(Ordering::Acquire),
    );
    if step.send_paused_state {
        PAUSED_SENT_MS.store(now, Ordering::Release);
        if let Ok(l) = LINK.lock()
            && let Some(l) = l.as_ref()
            && let Some(mut s) = l.last
        {
            s.flags |= vicelink_mp_proto::player::pflag::PAUSED;
            s.vel = [0.0; 3];
            let _ = l.out.send_player_state(s);
        }
    }
    let choice = choice_step(now);
    if let Some((control, why)) = choice {
        log(format!("[coop] lock-on option {control:#010x} is played ({why})"));
    }
    let Some(why) = step.release else {
        // Unpause for a choice only when no scene hold is still waiting.
        return choice.is_some() && HOLD_SCENE.load(Ordering::Acquire) == 0;
    };
    let scene = HOLD_SCENE.swap(0, Ordering::AcqRel);
    log(format!("[coop] step {scene}: letting it play ({why})"));
    !choosing()
}

#[cfg(test)]
mod pause_tests {
    use super::*;

    #[test]
    fn paused_state_every_second_and_hold_release() {
        // Main tick alive: nothing.
        assert_eq!(pause_step(5_000, 4_900, 0, 0, 0, 0), PauseStep::default());
        // Paused 1.2 s: send, then not again within a second.
        assert!(pause_step(6_100, 4_900, 0, 0, 0, 0).send_paused_state);
        assert!(!pause_step(6_500, 4_900, 6_100, 0, 0, 0).send_paused_state);
        // Holding scene 2: released only by scene 2 or later, or after 60 s.
        assert_eq!(pause_step(10_000, 9_990, 0, 2, 9_000, 1).release, None);
        assert!(pause_step(10_000, 9_990, 0, 2, 9_000, 2).release.is_some());
        assert!(pause_step(9_000 + HOLD_MAX_MS, 9_990, 0, 2, 9_000, 0).release.is_some());
    }
}

// ---- Story character picks (0.20.0 menu "Who do you play?") ---------------------------------

/// One story character on the "Who do you play?" page: `who` 0 Jason, 1 Lucia, 2 your own.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StoryPick { pub who: u8, pub players: Vec<String>, pub can_pick: bool, pub note: String }

/// Who plays whom in this story (empty: nobody known, every card is free).
pub fn story_picks() -> Vec<StoryPick> { Vec::new() } // filled by the co-op backend

/// The player picked `who` on the "Who do you play?" page.
pub fn request_pick(who: u8) {
    // Filled by the co-op backend; for now the pick is only noted.
    if let Some(log) = crate::runtime::try_logger() {
        log.info(format!("[coop] story character picked: {}", ["Jason", "Lucia", "own character"].get(usize::from(who)).copied().unwrap_or("unknown")));
    }
}
