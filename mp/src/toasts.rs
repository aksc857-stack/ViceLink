// SPDX-License-Identifier: GPL-3.0-or-later
//! Notifications and the death screen (0.5.0): process-wide state the game thread and the
//! network side write and the UI thread reads every poll, turning age into fade and slide.
//!
//! - A notification slides in from the right over [`FADE_IN`], stays [`SHOW`], fades over
//!   [`FADE_OUT`]; at most [`MAX_KEPT`] are kept, the UI shows the newest 4.
//! - The death card fades in over [`FADE_IN`] and stays until the player is alive again. With an
//!   MP character it counts down the respawn ([`crate::sync::character::DEATH_RETURN`]); with a
//!   story character the game's own death flow runs, so no countdown is shown.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use vicelink_mp_ui::{DeathCard, Toast, ToastTone};

pub const FADE_IN: Duration = Duration::from_millis(200);
pub const SHOW: Duration = Duration::from_millis(4500);
pub const FADE_OUT: Duration = Duration::from_millis(350);
const MAX_KEPT: usize = 8;

/// What a notification is about (its color).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToastKind {
    Join,
    Leave,
    Kill,
    Friend,
    Whisper,
    Info,
    Warn,
}

impl ToastKind {
    fn tone(self) -> ToastTone {
        match self {
            Self::Join | Self::Friend | Self::Kill => ToastTone::Good,
            Self::Leave | Self::Warn => ToastTone::Warn,
            Self::Whisper => ToastTone::Whisper,
            Self::Info => ToastTone::Neutral,
        }
    }
}

struct Entry {
    kind: ToastKind,
    text: String,
    at: Instant,
}

/// The newest join / leave, shown as its own card (0.9.0), not in the notification stack.
struct PlayerEvent {
    name: String,
    what: String,
    joined: bool,
    at: Instant,
}

static PLAYER_EVENT: Mutex<Option<PlayerEvent>> = Mutex::new(None);

/// A player came (`joined`) or went; `what` is the line under the name ("joined the game").
pub fn player_event(name: &str, what: &str, joined: bool, now: Instant) {
    let name: String = name.chars().filter(|c| !c.is_control()).collect();
    if name.trim().is_empty() {
        return;
    }
    // Tests run in parallel and share this global: record the line only, so the card never leaks
    // into the notification tests' animating() checks.
    if cfg!(test) {
        #[cfg(test)]
        HISTORY.lock().unwrap_or_else(|e| e.into_inner()).push(format!("{name} {what}"));
        return;
    }
    *PLAYER_EVENT.lock().unwrap_or_else(|e| e.into_inner()) = Some(PlayerEvent { name, what: what.to_owned(), joined, at: now });
}

/// Every join / leave line so far ("Bob joined the game"), for tests across threads.
#[cfg(test)]
static HISTORY: Mutex<Vec<String>> = Mutex::new(Vec::new());
#[cfg(test)]
pub fn player_event_seen(line: &str) -> bool {
    HISTORY.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|l| l == line)
}

/// How long a staff announcement stays (it is meant to be read).
const ANNOUNCE_SHOW: Duration = Duration::from_secs(9);
static ANNOUNCE: Mutex<Option<(String, Instant)>> = Mutex::new(None);

/// A staff announcement came (`/announce`): a large card replaces the one up now.
pub fn announce(text: &str, now: Instant) {
    let text: String = text.chars().filter(|c| !c.is_control()).collect();
    if !text.trim().is_empty() {
        *ANNOUNCE.lock().unwrap_or_else(|e| e.into_inner()) = Some((text.trim().to_owned(), now));
    }
}

/// The announcement card to draw now, if one is still up.
pub fn announcement(now: Instant) -> Option<vicelink_mp_ui::Announcement> {
    let mut g = ANNOUNCE.lock().unwrap_or_else(|e| e.into_inner());
    let age = now.saturating_duration_since(g.as_ref()?.1);
    if age >= FADE_IN + ANNOUNCE_SHOW + FADE_OUT {
        *g = None;
        return None;
    }
    let (alpha, slide) = if age < FADE_IN {
        let f = frac255(age, FADE_IN);
        (f, 255 - f)
    } else if age < FADE_IN + ANNOUNCE_SHOW {
        (255, 0)
    } else {
        (255 - frac255(age - FADE_IN - ANNOUNCE_SHOW, FADE_OUT), 0)
    };
    Some(vicelink_mp_ui::Announcement { text: g.as_ref()?.0.clone(), alpha, slide })
}

/// The join / leave card to draw now, if one is still up.
pub fn player_banner(now: Instant) -> Option<vicelink_mp_ui::PlayerBanner> {
    let mut g = PLAYER_EVENT.lock().unwrap_or_else(|e| e.into_inner());
    let age = now.saturating_duration_since(g.as_ref()?.at);
    if age >= life() {
        *g = None;
        return None;
    }
    let e = g.as_ref()?;
    let (alpha, slide) = if age < FADE_IN {
        let f = frac255(age, FADE_IN);
        (f, 255 - f)
    } else if age < FADE_IN + SHOW {
        (255, 0)
    } else {
        (255 - frac255(age - FADE_IN - SHOW, FADE_OUT), 0)
    };
    Some(vicelink_mp_ui::PlayerBanner { name: e.name.clone(), what: e.what.clone(), joined: e.joined, alpha, slide })
}

#[derive(Clone, Debug)]
struct Death {
    killer: Option<String>,
    weapon_hash: u32,
    since: Instant,
    respawn_in: Option<Duration>,
    back_as: String,
    /// When we came back: the screen then goes the way it came, over [`DEATH_OUT`].
    gone: Option<Instant>,
}

/// The death screen comes in over this (its lines one after another, 0.25.0)...
pub const DEATH_IN: Duration = Duration::from_millis(650);
/// ...and goes over this once you are back.
pub const DEATH_OUT: Duration = Duration::from_millis(420);

/// The server's update countdown, from the network side to the menu thread: (seconds, reason),
/// `0` seconds = cancelled. The newest wins; the menu takes it.
static UPDATE_NOTICE: Mutex<Option<(u32, String)>> = Mutex::new(None);

pub fn set_update_notice(secs: u32, reason: String) {
    *UPDATE_NOTICE.lock().unwrap_or_else(|e| e.into_inner()) = Some((secs, reason));
}

pub fn take_update_notice() -> Option<(u32, String)> {
    UPDATE_NOTICE.lock().unwrap_or_else(|e| e.into_inner()).take()
}

static QUEUE: Mutex<VecDeque<Entry>> = Mutex::new(VecDeque::new());
static DEATH: Mutex<Option<Death>> = Mutex::new(None);
static DEAD: AtomicBool = AtomicBool::new(false);

pub fn push(kind: ToastKind, text: impl Into<String>, now: Instant) {
    let text: String = text.into().chars().filter(|c| !c.is_control()).collect();
    if text.trim().is_empty() {
        return;
    }
    let mut q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    q.push_back(Entry { kind, text, at: now });
    while q.len() > MAX_KEPT {
        q.pop_front();
    }
}

fn life() -> Duration {
    FADE_IN + SHOW + FADE_OUT
}

/// 0..=255 by how far `t` is through `span`.
fn frac255(t: Duration, span: Duration) -> u8 {
    if span.is_zero() {
        return 255;
    }
    ((t.as_secs_f32() / span.as_secs_f32()).clamp(0.0, 1.0) * 255.0).round() as u8
}

/// Notifications to draw now, oldest first (expired ones are dropped).
pub fn visible(now: Instant) -> Vec<Toast> {
    let mut q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    q.retain(|e| now.saturating_duration_since(e.at) < life());
    q.iter()
        .map(|e| {
            let age = now.saturating_duration_since(e.at);
            let (alpha, slide) = if age < FADE_IN {
                let f = frac255(age, FADE_IN);
                // Ease out: fast at first, settling into place.
                let eased = 255 - ((u32::from(255 - f) * u32::from(255 - f)) / 255) as u8;
                (f, 255 - eased)
            } else if age < FADE_IN + SHOW {
                (255, 0)
            } else {
                (255 - frac255(age - FADE_IN - SHOW, FADE_OUT), 0)
            };
            Toast { tone: e.kind.tone(), text: e.text.clone(), alpha, slide }
        })
        .collect()
}

/// The local player just died (`killer`: the player who gets the kill).
pub fn on_local_death(killer: Option<String>, weapon_hash: u32, now: Instant) {
    let status = crate::sync::character::status();
    let wearing = status.body_model != 0;
    let back_as = if wearing {
        crate::profile::current().character.map(|c| format!("Back as {}", c.name)).unwrap_or_default()
    } else {
        String::new()
    };
    DEAD.store(true, Ordering::Release);
    *DEATH.lock().unwrap_or_else(|e| e.into_inner()) = Some(Death {
        killer,
        weapon_hash,
        since: now,
        respawn_in: wearing.then_some(crate::sync::character::death_return()),
        back_as,
        gone: None,
    });
}

/// The local player is alive (called every frame; cheap when nothing is shown): the death
/// screen starts going.
pub fn on_local_alive(now: Instant) {
    if DEAD.swap(false, Ordering::AcqRel)
        && let Some(d) = DEATH.lock().unwrap_or_else(|e| e.into_inner()).as_mut()
    {
        d.gone = Some(now);
    }
}

/// A session starts or ends: no death screen, at once.
pub fn clear_death() {
    DEAD.store(false, Ordering::Release);
    *DEATH.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// Session over: nothing left on screen, at once.
pub fn clear() {
    QUEUE.lock().unwrap_or_else(|e| e.into_inner()).clear();
    clear_death();
}

/// How far in the death screen is (0..=255): up over [`DEATH_IN`], then down over [`DEATH_OUT`]
/// from wherever it was when you came back.
fn death_level(age: Duration, out: Option<Duration>) -> u8 {
    let inn = frac255(age, DEATH_IN);
    match out {
        None => inn,
        Some(o) => ((u32::from(inn) * u32::from(255 - frac255(o, DEATH_OUT))) / 255) as u8,
    }
}

pub fn death_card(now: Instant) -> Option<DeathCard> {
    let d = {
        let mut g = DEATH.lock().unwrap_or_else(|e| e.into_inner());
        if g.as_ref()?.gone.is_some_and(|t| now.saturating_duration_since(t) >= DEATH_OUT) {
            *g = None;
            return None;
        }
        g.clone()?
    };
    let age = now.saturating_duration_since(d.since);
    let out = d.gone.map(|t| now.saturating_duration_since(t));
    let (kicker, headline) = match &d.killer {
        Some(k) => ("Killed by".to_owned(), k.clone()),
        None => (String::new(), "You died".to_owned()),
    };
    let weapon = if d.weapon_hash != 0 && d.killer.is_some() {
        format!("{}{}", crate::weapons::icon_text(d.weapon_hash), crate::weapons::display_name(d.weapon_hash))
    } else {
        String::new()
    };
    let (progress_permille, seconds_left, footer) = match d.respawn_in {
        Some(total) => {
            let left = total.saturating_sub(age);
            let done = (age.as_secs_f32() / total.as_secs_f32()).clamp(0.0, 1.0);
            let footer = if left.is_zero() { "Coming back...".to_owned() } else { d.back_as.clone() };
            (Some((done * 1000.0).round() as u16), left.as_secs_f32().ceil() as u8, footer)
        }
        None => (None, 0, String::new()),
    };
    Some(DeathCard { kicker, headline, weapon, footer, progress_permille, seconds_left, alpha: death_level(age, out), calm: false })
}

/// Teleport loading card: shown from the jump until the area had time to load.
struct Travel {
    to: String,
    since: Instant,
    hold: Duration,
}

static TRAVEL: Mutex<Option<Travel>> = Mutex::new(None);

pub fn on_teleport(to: &str, hold: Duration, now: Instant) {
    *TRAVEL.lock().unwrap_or_else(|e| e.into_inner()) = Some(Travel { to: to.to_owned(), since: now, hold });
}

pub fn end_teleport() {
    *TRAVEL.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// The card on screen: a death wins over a teleport.
pub fn card(now: Instant) -> Option<DeathCard> {
    death_card(now).or_else(|| {
        let mut g = TRAVEL.lock().unwrap_or_else(|e| e.into_inner());
        let t = g.as_ref()?;
        let age = now.saturating_duration_since(t.since);
        // Fade out over FADE_OUT once the hold is over, then drop it.
        if age >= t.hold + FADE_OUT {
            *g = None;
            return None;
        }
        let alpha = if age >= t.hold { 255 - frac255(age - t.hold, FADE_OUT) } else { frac255(age, FADE_IN) };
        let done = (age.as_secs_f32() / t.hold.as_secs_f32()).clamp(0.0, 1.0);
        Some(DeathCard {
            kicker: "Teleporting to".to_owned(),
            headline: t.to.clone(),
            weapon: String::new(),
            footer: if age >= t.hold { "Here".to_owned() } else { "Loading the area...".to_owned() },
            progress_permille: Some((done * 1000.0).round() as u16),
            seconds_left: t.hold.saturating_sub(age).as_secs_f32().ceil() as u8,
            alpha,
            calm: true,
        })
    })
}

/// Anything on screen that changes with time (the UI then redraws every poll).
pub fn animating() -> bool {
    DEATH.lock().unwrap_or_else(|e| e.into_inner()).is_some()
        || TRAVEL.lock().unwrap_or_else(|e| e.into_inner()).is_some()
        || !QUEUE.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
        || PLAYER_EVENT.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|e| e.at.elapsed() < life())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_announcement_slides_in_stays_then_fades_out() {
        let t0 = Instant::now();
        announce("  Event at the pier in 5 minutes\n", t0);
        let first = announcement(t0).unwrap();
        assert_eq!((first.text.as_str(), first.alpha, first.slide), ("Event at the pier in 5 minutes", 0, 255));
        assert_eq!(announcement(t0 + Duration::from_secs(3)).map(|a| (a.alpha, a.slide)), Some((255, 0)));
        assert!(announcement(t0 + FADE_IN + ANNOUNCE_SHOW + FADE_OUT / 2).unwrap().alpha < 255);
        assert!(announcement(t0 + FADE_IN + ANNOUNCE_SHOW + FADE_OUT).is_none());
    }

    /// The toast state is global: these tests take turns.
    static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());
    fn serial() -> std::sync::MutexGuard<'static, ()> {
        SERIAL.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[test]
    fn teleport_card_runs_then_goes() {
        let _turn = serial();
        let t0 = Instant::now();
        on_teleport("Bob", Duration::from_secs(2), t0);
        let c = card(t0 + Duration::from_millis(500)).unwrap();
        assert!(c.calm && c.kicker == "Teleporting to" && c.headline == "Bob" && c.seconds_left == 2);
        assert_eq!(card(t0 + Duration::from_secs(2) + FADE_OUT / 2).unwrap().footer, "Here");
        assert!(card(t0 + Duration::from_secs(3)).is_none());
        assert!(card(t0).is_none(), "dropped once over");
    }

    #[test]
    fn toasts_fade_in_hold_fade_out_and_expire() {
        let _turn = serial();
        clear();
        let t0 = Instant::now();
        push(ToastKind::Join, "Alex joined", t0);
        push(ToastKind::Join, "\n", t0); // nothing left after cleaning: ignored
        let start = visible(t0);
        assert_eq!(start.len(), 1);
        assert_eq!((start[0].alpha, start[0].slide), (0, 255));
        let held = visible(t0 + FADE_IN + Duration::from_secs(1));
        assert_eq!((held[0].alpha, held[0].slide, held[0].tone), (255, 0, ToastTone::Good));
        let fading = visible(t0 + FADE_IN + SHOW + FADE_OUT / 2);
        assert!(fading[0].alpha > 60 && fading[0].alpha < 200);
        assert!(visible(t0 + life()).is_empty());
        assert!(!animating());
        for i in 0..20 {
            push(ToastKind::Info, format!("n{i}"), t0);
        }
        assert_eq!(visible(t0).len(), MAX_KEPT);
        clear();
    }

    #[test]
    fn death_card_story_character_has_no_countdown_and_clears_when_alive() {
        let _turn = serial();
        clear();
        let t0 = Instant::now();
        on_local_death(None, 0, t0);
        assert_eq!(death_card(t0).unwrap().alpha, 0, "comes in from nothing");
        assert!(death_card(t0 + DEATH_IN / 2).unwrap().alpha > 60);
        let c = death_card(t0 + Duration::from_secs(1)).unwrap();
        assert_eq!((c.kicker.as_str(), c.headline.as_str()), ("", "You died"));
        assert_eq!(c.progress_permille, None);
        assert_eq!(c.alpha, 255);
        assert!(animating());
        // Back: it goes the way it came, never all at once.
        let back = t0 + Duration::from_secs(2);
        on_local_alive(back);
        let going = death_card(back + DEATH_OUT / 2).unwrap();
        assert!(going.alpha > 60 && going.alpha < 200, "{}", going.alpha);
        assert!(animating());
        assert!(death_card(back + DEATH_OUT).is_none());
        assert!(!animating());
        // Back before it was fully in: it leaves from where it was.
        on_local_death(None, 0, t0);
        on_local_alive(t0 + DEATH_IN / 4);
        assert!(death_card(t0 + DEATH_IN / 4).unwrap().alpha < 128);
        clear();

        // With an MP character: a countdown and where you come back.
        *DEATH.lock().unwrap() = Some(Death {
            killer: Some("Alex".into()),
            weapon_hash: 0,
            since: t0,
            respawn_in: Some(Duration::from_millis(2500)),
            back_as: "Back as Street Vendor".into(),
            gone: None,
        });
        DEAD.store(true, Ordering::Release);
        let c = death_card(t0 + Duration::from_millis(1000)).unwrap();
        assert_eq!((c.kicker.as_str(), c.headline.as_str(), c.progress_permille, c.seconds_left), ("Killed by", "Alex", Some(400), 2));
        assert_eq!(c.footer, "Back as Street Vendor");
        assert_eq!(death_card(t0 + Duration::from_secs(3)).unwrap().footer, "Coming back...");
        clear();
    }
}
