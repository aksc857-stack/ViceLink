// SPDX-License-Identifier: GPL-3.0-or-later
//! Co-op sessions (0.17.0, `caps::COOP`, host setting `coop`): while the server granted it, the
//! story world stays on whatever `mp.ini` says (no Empty World, random events and trains on,
//! police per `mp.ini` except on a story mission, no mission lock, no forced character picker), and `ViceLink-coop-*.log` records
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
/// 0.21.0: our game is paused (main tick stopped for [`PAUSED_AFTER_MS`]); when it came back.
static LOCAL_PAUSED_SINCE_MS: AtomicU64 = AtomicU64::new(0);
static RESUMED_MS: AtomicU64 = AtomicU64::new(0);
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
    if let Ok(mut p) = PICKS.lock() {
        *p = None;
    }
    if let Ok(mut p) = PICK_PENDING.lock() {
        *p = None;
    }
    PARTNER.store(PARTNER_UNKNOWN, Ordering::Release);
    // A Jason/Lucia body is for one co-op session only.
    crate::profile::end_story_body();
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
    let now = now_ms();
    MAIN_TICK_MS.store(now, Ordering::Release);
    let since = LOCAL_PAUSED_SINCE_MS.swap(0, Ordering::AcqRel);
    if since != 0 {
        RESUMED_MS.store(now, Ordering::Release);
        log(format!("[pause] our game is back after {:.1} s", now.saturating_sub(since) as f64 / 1000.0));
    }
    if let Some(s) = sent {
        pick_progress(s.model_hash);
    }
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
        E::CoopPicks { you, players } => {
            if let Ok(mut p) = PICKS.lock() {
                *p = Some((*you, players.clone()));
            }
        }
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

/// The state a paused game repeats: the last one, standing still. On foot, a walk, run or sprint
/// becomes standing (`Idle`, no gait): 0.20.0 repeated the last gait with zero speed, so the
/// others' copy kept a mid-stride run on the spot for the whole pause instead of the game's own
/// idle. Jumps, climbs, ragdolls, cover, aiming and seats stay as they are (the player really is
/// there); nothing is fired while paused.
pub fn paused_state(mut s: PlayerState) -> PlayerState {
    use vicelink_mp_proto::{PlayerDiscreteState as D, player::pflag};
    s.flags = (s.flags | pflag::PAUSED) & !pflag::SHOOTING;
    s.vel = [0.0; 3];
    if s.flags & pflag::ON_FOOT != 0 && s.flags & pflag::IN_AIR == 0 && matches!(s.state_id, D::Idle | D::Walk | D::Run | D::Sprint) {
        s.state_id = D::Idle;
        s.move_blend_ratio = 0.0;
        s.flags &= !pflag::SPRINTING;
    }
    s
}

/// Our game paused within the last `window_ms`, or is still paused/resuming right now (main tick
/// not seen for [`PAUSED_AFTER_MS`]). Order-free: true on the first resumed frame either side of
/// [`note_main_tick`].
pub fn resumed_within(window_ms: u64) -> bool {
    let now = now_ms();
    let main_at = MAIN_TICK_MS.load(Ordering::Acquire);
    let resumed = RESUMED_MS.load(Ordering::Acquire);
    (main_at != 0 && now.saturating_sub(main_at) >= PAUSED_AFTER_MS) || (resumed != 0 && now.saturating_sub(resumed) <= window_ms)
}

/// Runs every frame from `pause_safe_tick`, paused or not. Returns `true` when the caller must
/// unpause the game now (a hold ended). `sources` names what paused the game (logged once).
pub fn on_pause_safe_tick(sources: impl FnOnce() -> String) -> bool {
    let now = now_ms();
    let main_at = MAIN_TICK_MS.load(Ordering::Acquire);
    if main_at != 0 && now.saturating_sub(main_at) >= PAUSED_AFTER_MS && LOCAL_PAUSED_SINCE_MS.load(Ordering::Acquire) == 0 {
        LOCAL_PAUSED_SINCE_MS.store(main_at, Ordering::Release);
        log(format!("[pause] our game is paused (no main tick for {} ms): {}", now - main_at, sources()));
    }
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
            && let Some(s) = l.last
        {
            let _ = l.out.send_player_state(paused_state(s));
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

// ---- Who plays whom (0.20.0) ---------------------------------------------------------------
//
// The server lists who plays Jason, Lucia or their own character (`CoopPicks`, read from the
// model each player's states show). A pick uses only what is proven: every change is a body
// through the profile wish (`sync::character`: a ped made where we stand, control moved into it
// with `_CHANGE_PLAYER_TO_PED` 0x044FCEA0, the story ped kept hidden for the way back). Jason <->
// Lucia (0.20.0) is a body of the other story character's model: the story itself still counts
// our save's character (`CHANGE_PLAYER_PED` 0x0445C5A0, which ReVIved-MP uses, only queues a
// request through 0x2de6450 and returns nothing: not called). On a story mission, or when it
// fails, the player is told to use the game's own character wheel.

/// The last `CoopPicks`: our id and `(id, role, name)`.
type Picks = (u16, Vec<(u16, u8, String)>);
static PICKS: Mutex<Option<Picks>> = Mutex::new(None);
/// A pick under way: (who, story model wanted (0: own character), given up after this ms).
static PICK_PENDING: Mutex<Option<(u8, u64, u64)>> = Mutex::new(None);
/// Longest a pick is watched before it is reported as not done.
pub const PICK_MAX_MS: u64 = 60_000;
const PARTNER_UNKNOWN: u64 = u64::MAX;
/// `_GET_PARTNER_PLAYER_CHARACTER_HASH` as the mission watch last read it (0: our save has one
/// story character only, e.g. chapter 1).
static PARTNER: AtomicU64 = AtomicU64::new(PARTNER_UNKNOWN);

/// Mission watch: the partner character our save can switch to (`None`: could not be read).
pub fn set_partner(partner: Option<u32>) {
    PARTNER.store(partner.map_or(PARTNER_UNKNOWN, u64::from), Ordering::Release);
}

fn partner() -> Option<u32> {
    u32::try_from(PARTNER.load(Ordering::Acquire)).ok()
}

const WHO: [&str; 3] = ["Jason", "Lucia", "your own character"];
const HIM: [&str; 3] = ["him", "her", "their own"];

fn story_model_of(who: u8) -> u64 {
    if who == 1 { crate::profile::LUCIA_MODEL } else { crate::profile::JASON_MODEL }
}

fn role_of_model(model: u64) -> Option<u8> {
    match model {
        0 => None,
        crate::profile::JASON_MODEL => Some(0),
        crate::profile::LUCIA_MODEL => Some(1),
        _ => Some(2),
    }
}

fn and_list(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// What we know of ourselves for a pick: our role now, the story character under us, the
/// partner our save can switch to, whether a character of our own is saved, and whether we are
/// on a story mission.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Me {
    pub role: Option<u8>,
    pub story_model: u64,
    pub partner: Option<u32>,
    pub has_own: bool,
    pub on_mission: bool,
}

/// What a pick does.
#[derive(Debug, PartialEq, Eq)]
pub enum Plan {
    /// Nothing to do, with why.
    Stay(String),
    PlayOwn,
    /// Back to the story character our save plays (any body worn goes).
    PlayStory,
    /// A body of the other story character (0 Jason, 1 Lucia) for this session.
    Body(u8),
    /// The mod does not switch now (a story mission, or the story character not seen yet): the
    /// player is told to use the game's character wheel.
    Wheel(u8),
}

/// `can_pick` and `note` for `who` (pure, for tests).
pub fn pick_state(who: u8, me: Me, others: &[String]) -> (bool, String) {
    let held = |none: &str| if others.is_empty() { none.to_owned() } else { format!("{} {} {}", and_list(others), if others.len() == 1 { "plays" } else { "play" }, HIM[usize::from(who)]) };
    if me.role == Some(who) {
        let with = if others.is_empty() { String::new() } else { format!(", with {}", and_list(others)) };
        return (false, format!("You play {}{with}", if who == 2 { "your own character" } else { HIM[usize::from(who)] }));
    }
    if who == 2 {
        return if me.has_own { (true, held("Always free")) } else { (false, "Save a character in Profile first".into()) };
    }
    let target = story_model_of(who);
    if me.story_model == target {
        return (true, held("Free"));
    }
    match (me.story_model, me.partner) {
        (0, _) | (_, None) => (true, format!("{}. Your story decides if you can", held("Free"))),
        (_, Some(0)) => (false, "Not in your story yet".into()),
        _ if me.on_mission => (true, format!("{}. On a mission: use the character wheel", held("Free"))),
        _ => (true, held("Free")),
    }
}

/// What picking `who` does (pure, for tests). Anything `pick_state` refuses is refused here too.
pub fn pick_plan(who: u8, me: Me) -> Plan {
    let (can, note) = pick_state(who, me, &[]);
    if !can {
        return Plan::Stay(note);
    }
    if who == 2 {
        return Plan::PlayOwn;
    }
    let target = story_model_of(who);
    if me.story_model == target || (me.story_model == 0 && me.role == Some(2)) {
        Plan::PlayStory
    } else if me.story_model == 0 || me.on_mission {
        Plan::Wheel(who)
    } else {
        Plan::Body(who)
    }
}

fn me_now() -> Me {
    let picks = PICKS.lock().ok().and_then(|p| p.clone());
    let sent = LINK.lock().ok().and_then(|l| l.as_ref().and_then(|l| l.last)).map_or(0, |s| s.model_hash);
    let listed = picks.and_then(|(you, list)| list.iter().find(|p| p.0 == you).map(|p| p.1));
    let p = crate::profile::current();
    Me {
        role: listed.or_else(|| role_of_model(sent)),
        story_model: crate::sync::character::status().story_model,
        partner: partner(),
        has_own: p.character.is_some() || !p.saved.is_empty(),
        on_mission: on_mission(),
    }
}

fn pick_say(warn: bool, text: String) {
    log(format!("[coop] pick: {text}"));
    let kind = if warn { crate::toasts::ToastKind::Warn } else { crate::toasts::ToastKind::Info };
    crate::toasts::push(kind, text, std::time::Instant::now());
}

/// Main tick: whether a pick under way is done (our state shows it) or ran out of time.
fn pick_progress(model: u64) {
    let Ok(mut slot) = PICK_PENDING.lock() else { return };
    let Some((who, target, until)) = *slot else { return };
    let done = if target == 0 { role_of_model(model) == Some(2) } else { model == target };
    if done && !crate::sync::character::between_bodies(std::time::Instant::now()) {
        *slot = None;
        drop(slot);
        pick_say(false, format!("You play {} now", WHO[usize::from(who)]));
    } else if now_ms() >= until {
        *slot = None;
        drop(slot);
        let state = crate::sync::character::status().state;
        let why = if state.is_empty() { "the game did not change the character".to_owned() } else { state };
        let wheel = if who < 2 { "; try the game's character wheel" } else { "" };
        pick_say(true, format!("Could not change to {} in {} s: {why}{wheel}", WHO[usize::from(who)], PICK_MAX_MS / 1000));
    }
}

#[cfg(test)]
mod pick_tests {
    use super::*;
    use crate::profile::{JASON_MODEL, LUCIA_MODEL};

    fn me(role: Option<u8>, story_model: u64, partner: Option<u32>, has_own: bool) -> Me {
        Me { role, story_model, partner, has_own, on_mission: false }
    }

    #[test]
    fn notes_and_what_can_be_picked() {
        let kai = ["Kai".to_owned()];
        // Chapter 1: Jason only. Two Jasons are fine; Lucia is not in our story.
        let j1 = me(Some(0), JASON_MODEL, Some(0), true);
        assert_eq!(pick_state(0, j1, &kai), (false, "You play him, with Kai".into()));
        assert_eq!(pick_state(1, j1, &[]), (false, "Not in your story yet".into()));
        assert_eq!(pick_state(2, j1, &[]), (true, "Always free".into()));
        // In our own body with Jason under it: Jason can be picked even if Kai plays him.
        let own = me(Some(2), JASON_MODEL, Some(7), true);
        assert_eq!(pick_state(0, own, &kai), (true, "Kai plays him".into()));
        assert_eq!(pick_state(1, own, &[]), (true, "Free".into()));
        assert_eq!(pick_state(2, own, &[]).0, false);
        // On a story mission the mod leaves Jason <-> Lucia to the wheel.
        let busy = Me { on_mission: true, ..me(Some(0), JASON_MODEL, Some(7), true) };
        assert_eq!(pick_state(1, busy, &[]), (true, "Free. On a mission: use the character wheel".into()));
        // Partner not read yet: allowed, with a note.
        assert!(pick_state(1, me(Some(0), JASON_MODEL, None, false), &[]).1.contains("Your story decides"));
        // No own character saved.
        assert_eq!(pick_state(2, me(Some(1), LUCIA_MODEL, Some(1), false), &[]), (false, "Save a character in Profile first".into()));
        assert_eq!(and_list(&["A".into(), "B".into(), "C".into()]), "A, B and C");
    }

    #[test]
    fn plans_use_only_the_proven_ways() {
        // Own body over Jason: Jason is the story ped back; Lucia is a body straight away.
        let own = me(Some(2), JASON_MODEL, Some(7), true);
        assert_eq!(pick_plan(0, own), Plan::PlayStory);
        assert_eq!(pick_plan(1, own), Plan::Body(1));
        // Jason (the story ped): Lucia is a body; own character as before.
        let jason = me(Some(0), JASON_MODEL, Some(7), true);
        assert_eq!(pick_plan(1, jason), Plan::Body(1));
        assert_eq!(pick_plan(2, jason), Plan::PlayOwn);
        assert!(matches!(pick_plan(0, jason), Plan::Stay(_)));
        // A Lucia body over Jason: Jason is the story ped back.
        let lucia_body = me(Some(1), JASON_MODEL, Some(7), true);
        assert_eq!(pick_plan(0, lucia_body), Plan::PlayStory);
        // Real Lucia (the save's character) wanting Jason: a Jason body.
        assert_eq!(pick_plan(0, me(Some(1), LUCIA_MODEL, Some(7), true)), Plan::Body(0));
        // On a mission, or the story character never seen: the wheel.
        assert_eq!(pick_plan(1, Me { on_mission: true, ..jason }), Plan::Wheel(1));
        assert_eq!(pick_plan(1, me(Some(0), 0, None, true)), Plan::Wheel(1));
        assert_eq!(pick_plan(0, me(Some(2), 0, None, true)), Plan::PlayStory);
        // Refusals.
        assert!(matches!(pick_plan(1, me(Some(0), JASON_MODEL, Some(0), true)), Plan::Stay(_)));
        assert!(matches!(pick_plan(2, me(Some(0), JASON_MODEL, Some(0), false)), Plan::Stay(_)));
    }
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

    #[test]
    fn a_paused_runner_is_sent_standing_and_a_jump_or_seat_as_it_is() {
        use vicelink_mp_proto::{PlayerDiscreteState as D, player::pflag};
        let run = PlayerState {
            pos: [1.0, 2.0, 3.0],
            vel: [5.0, 0.0, 0.0],
            heading_deg: 90.0,
            move_blend_ratio: 3.0,
            flags: pflag::ON_FOOT | pflag::SPRINTING | pflag::SHOOTING,
            state_id: D::Sprint,
            weapon_hash: 7,
            ..PlayerState::default()
        };
        let p = paused_state(run);
        assert_eq!((p.state_id, p.move_blend_ratio, p.vel), (D::Idle, 0.0, [0.0; 3]));
        assert_eq!(p.flags, pflag::ON_FOOT | pflag::PAUSED, "no sprint, no shooting");
        assert_eq!((p.pos, p.heading_deg, p.weapon_hash), (run.pos, run.heading_deg, run.weapon_hash));
        // Mid-jump and in a seat: kept (only speed and shooting go).
        let jump = PlayerState { flags: pflag::ON_FOOT | pflag::IN_AIR, state_id: D::Jumping, move_blend_ratio: 2.0, ..run };
        assert_eq!((paused_state(jump).state_id, paused_state(jump).move_blend_ratio), (D::Jumping, 2.0));
        let seat = PlayerState { flags: pflag::IN_VEHICLE, state_id: D::InVehicle, vehicle_net_id: 9, ..run };
        assert_eq!(paused_state(seat).state_id, D::InVehicle);
        assert_eq!(paused_state(seat).flags, pflag::IN_VEHICLE | pflag::PAUSED);
    }
}

/// Who plays Jason (0), Lucia (1) and their own character (2) in this co-op session, for the
/// story character menu.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StoryPick {
    pub who: u8,
    pub players: Vec<String>,
    pub can_pick: bool,
    pub note: String,
}

/// The three picks (empty outside co-op). `players` lists everyone on it ("You" for us);
/// `can_pick`: our save can play it now and we don't already; `note`: a short reason.
pub fn story_picks() -> Vec<StoryPick> {
    if !active() {
        return Vec::new();
    }
    let me = me_now();
    let (you, list) = PICKS.lock().ok().and_then(|p| p.clone()).unwrap_or_default();
    (0..3u8)
        .map(|who| {
            let on: Vec<&(u16, u8, String)> = list.iter().filter(|p| p.1 == who).collect();
            let others: Vec<String> = on.iter().filter(|p| p.0 != you).map(|p| p.2.clone()).collect();
            let (can_pick, note) = pick_state(who, me, &others);
            let players = on.iter().map(|p| if p.0 == you { "You".to_owned() } else { p.2.clone() }).collect();
            StoryPick { who, players, can_pick, note }
        })
        .collect()
}

/// Switches us to Jason (0), Lucia (1) or our own character (2) the proven way, a body through
/// the profile wish (see [`pick_plan`]); on a story mission Jason <-> Lucia is left to the game's
/// character wheel, which the player is told to use. Watched for [`PICK_MAX_MS`], then reported.
pub fn request_pick(who: u8) {
    if who > 2 {
        return;
    }
    if !active() {
        pick_say(true, "Story characters are picked on a Co-op server".into());
        return;
    }
    let me = me_now();
    let plan = pick_plan(who, me);
    log(format!("[coop] pick {}: {plan:?} (role {:?}, story {:#x}, partner {:?})", WHO[usize::from(who)], me.role, me.story_model, me.partner));
    let watch = |target: u64| {
        if let Ok(mut p) = PICK_PENDING.lock() {
            *p = Some((who, target, now_ms() + PICK_MAX_MS));
        }
    };
    match plan {
        Plan::Stay(why) => pick_say(true, why),
        Plan::PlayOwn => {
            if crate::profile::play_own() {
                watch(0);
                pick_say(false, "Changing to your own character...".into());
            } else {
                pick_say(true, "Save a character in Profile first".into());
            }
        }
        Plan::PlayStory => match crate::profile::play_story() {
            Ok(()) => {
                let back = if me.story_model != 0 { me.story_model } else { story_model_of(who) };
                let as_who = role_of_model(back).unwrap_or(who);
                if let Ok(mut p) = PICK_PENDING.lock() {
                    *p = Some((as_who, back, now_ms() + PICK_MAX_MS));
                }
                pick_say(false, format!("Changing to {}...", WHO[usize::from(as_who)]));
            }
            Err(e) => pick_say(true, format!("Could not save the profile: {}", e.kind())),
        },
        Plan::Body(t) => {
            let model = story_model_of(t);
            if crate::profile::wear_story_body(model) {
                watch(model);
                pick_say(false, format!("Changing to {}...", WHO[usize::from(t)]));
            } else {
                pick_say(true, format!("Switch to {} with the game's character wheel", WHO[usize::from(t)]));
            }
        }
        Plan::Wheel(t) => pick_say(false, format!("Switch to {} with the game's character wheel", WHO[usize::from(t)])),
    }
}
