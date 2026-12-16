// SPDX-License-Identifier: GPL-3.0-or-later
//! 1v1 duels, mod side (0.7.0). The server referees (see `mp-server/src/server/duel.rs`);
//! this keeps what the player sees and what their game must do:
//! - the invite card (Y accept / X decline by default, 20 s) with a chime;
//! - a 3-2-1-FIGHT countdown while both are held still, then the same weapons for both
//!   (`wants_loadout`, applied by the character module on the game thread) with endless ammo;
//! - the score bar, the arena (10 s outside or in a vehicle = you lose), respawns inside the arena
//!   on ground someone stood on, and the end card.
//! - who is in a duel ([`pvp_with`]) so nobody outside can hurt a duelist and duelists hurt only
//!   each other, even with PvP off.
//!
//! The state lives in one static: the network thread writes events, the game thread reads it.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use vicelink_mp_server::SessionEvent;

/// 3, 2, 1, then "FIGHT" shows for [`FIGHT_FLASH`].
pub const COUNTDOWN: Duration = Duration::from_secs(3);
pub const FIGHT_FLASH: Duration = Duration::from_millis(900);
/// Outside the arena (or in a vehicle) this long and the duel is lost.
pub const LEAVE_GRACE: Duration = Duration::from_secs(10);
pub const END_CARD: Duration = Duration::from_secs(6);
/// "YOU SCORED" / "<them> SCORED" under the score bar after a point (0.24.0).
pub const CALLOUT: Duration = Duration::from_millis(2200);
/// Respawn at least this far from the opponent when a spot allows it.
const MIN_SPAWN_FROM_OPP_M: f32 = 15.0;
const SPOT_EVERY: Duration = Duration::from_secs(1);
const SPOT_MIN_GAP_M: f32 = 3.0;
const MAX_SPOTS: usize = 64;

#[derive(Clone, Debug, PartialEq)]
pub struct Invite {
    pub from: u16,
    pub name: String,
    pub first_to: u8,
    /// Time limit in minutes (0 = none).
    pub minutes: u16,
    pub at: Instant,
    pub ttl: Duration,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Active {
    pub opp: u16,
    pub opp_name: String,
    pub center: [f32; 3],
    pub radius: f32,
    pub first_to: u8,
    pub my_kills: u8,
    pub their_kills: u8,
    pub loadout: Vec<u32>,
    pub started: Instant,
    /// Time limit after the 3-2-1 (`None` = until someone reaches `first_to`).
    pub limit: Option<Duration>,
    outside_since: Option<Instant>,
    /// Seconds left to get back, while outside (for the HUD), and whether a vehicle is why.
    outside_secs: Option<u8>,
    outside_in_vehicle: bool,
    left_sent: bool,
    /// Places someone stood during the duel: respawns go there (always ground).
    spots: Vec<[f32; 3]>,
    last_spot: Option<Instant>,
    /// The last point: ours (`true`) or theirs, and when.
    scored: Option<(bool, Instant)>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Ended {
    pub won: bool,
    /// Time ran out with the kills level.
    pub draw: bool,
    pub opp_name: String,
    pub my_kills: u8,
    pub their_kills: u8,
    pub reason: String,
    pub at: Instant,
}

#[derive(Default)]
struct State {
    local_id: u16,
    /// The server negotiated `caps::DUEL`.
    available: bool,
    invite: Option<Invite>,
    active: Option<Active>,
    ended: Option<Ended>,
    /// Every running duel on the server: duelist -> opponent.
    pairs: HashMap<u16, u16>,
    /// "X wants to teleport to you" (0.9.0): answered with the same keys, `/accept` / `/deny`.
    tp_ask: Option<(String, Instant)>,
}

/// How long a teleport request card stays up.
pub const TP_ASK_TTL: Duration = Duration::from_secs(20);

/// Someone asked to teleport to us: show the card (the newest ask replaces an older one).
pub fn teleport_asked(name: &str, now: Instant) {
    with(|s| s.tp_ask = Some((name.to_owned(), now)));
}

fn tp_ask(s: &mut State, now: Instant) -> Option<(String, Instant)> {
    if s.tp_ask.as_ref().is_some_and(|(_, at)| now.saturating_duration_since(*at) >= TP_ASK_TTL) {
        s.tp_ask = None;
    }
    s.tp_ask.clone()
}

/// Whether the answer keys mean something now (a duel invite or a teleport request).
pub fn pending_answer(now: Instant) -> bool {
    invite(now).is_some() || with(|s| tp_ask(s, now).is_some())
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(State::default))
}

fn dist2d(a: [f32; 3], b: [f32; 3]) -> f32 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

/// Session over: forget every duel.
pub fn reset() {
    with(|s| *s = State::default());
}

/// A new session: our player id, and whether its server runs duels.
pub fn on_connected(local_id: u16, available: bool) {
    with(|s| {
        *s = State::default();
        s.local_id = local_id;
        s.available = available;
    });
}

/// Whether this server runs duels (the Players menu shows "Challenge to 1v1").
pub fn available() -> bool {
    with(|s| s.available)
}

#[cfg(test)]
fn set_local_id(id: u16) {
    with(|s| s.local_id = id);
}

/// What the network side must do after a duel event.
#[derive(Debug, PartialEq, Eq)]
pub enum Feedback {
    None,
    /// An invite came in: play the chime.
    Invited,
    Started,
    Ended { won: bool },
    /// Our duel ended level (time up).
    Draw,
    /// A point in our duel: ours (`mine`) or theirs, and the score after it.
    Scored { mine: bool, my_kills: u8, their_kills: u8 },
    /// A score for our duel that changed nothing (sent twice, or out of order).
    ScoreSame,
}

/// A `$VLMP:D*` session event. `name_of` gives a player's name.
pub fn on_event(ev: &SessionEvent, name_of: &dyn Fn(u16) -> String, now: Instant) -> Feedback {
    with(|s| {
        let me = s.local_id;
        match ev {
            SessionEvent::DuelInvite { from, first_to, secs, minutes } => {
                if s.active.is_some() {
                    return Feedback::None;
                }
                s.invite = Some(Invite {
                    from: *from,
                    name: name_of(*from),
                    first_to: *first_to,
                    minutes: *minutes,
                    at: now,
                    ttl: Duration::from_secs(u64::from(*secs).clamp(5, 60)),
                });
                Feedback::Invited
            }
            SessionEvent::DuelStart { a, b, center, radius, first_to, loadout, limit_secs } => {
                s.pairs.insert(*a, *b);
                s.pairs.insert(*b, *a);
                if me == 0 || (me != *a && me != *b) {
                    return Feedback::None;
                }
                let opp = if me == *a { *b } else { *a };
                s.invite = None;
                s.ended = None;
                s.active = Some(Active {
                    opp,
                    opp_name: name_of(opp),
                    center: *center,
                    radius: *radius,
                    first_to: *first_to,
                    my_kills: 0,
                    their_kills: 0,
                    loadout: loadout.clone(),
                    started: now,
                    limit: (*limit_secs > 0).then(|| Duration::from_secs(u64::from(*limit_secs))),
                    outside_since: None,
                    outside_secs: None,
                    outside_in_vehicle: false,
                    left_sent: false,
                    spots: Vec::new(),
                    last_spot: None,
                    scored: None,
                });
                Feedback::Started
            }
            SessionEvent::DuelScore { a, a_kills, b, b_kills } => {
                let Some(d) = s.active.as_mut() else { return Feedback::None };
                let (my, their) = if me == *a && d.opp == *b {
                    (*a_kills, *b_kills)
                } else if me == *b && d.opp == *a {
                    (*b_kills, *a_kills)
                } else {
                    return Feedback::None;
                };
                let mine = my > d.my_kills;
                let changed = (my, their) != (d.my_kills, d.their_kills);
                (d.my_kills, d.their_kills) = (my, their);
                if !changed {
                    return Feedback::ScoreSame;
                }
                d.scored = Some((mine, now));
                Feedback::Scored { mine, my_kills: my, their_kills: their }
            }
            SessionEvent::DuelEnd { winner, loser, winner_kills, loser_kills, reason } => {
                s.pairs.remove(winner);
                s.pairs.remove(loser);
                if me == 0 || (me != *winner && me != *loser) {
                    return Feedback::None;
                }
                let won = me == *winner;
                let opp_name = s.active.take().map_or_else(|| name_of(if won { *loser } else { *winner }), |d| d.opp_name);
                let (my_kills, their_kills) = if won { (*winner_kills, *loser_kills) } else { (*loser_kills, *winner_kills) };
                s.ended = Some(Ended { won, draw: false, opp_name, my_kills, their_kills, reason: reason.clone(), at: now });
                Feedback::Ended { won }
            }
            SessionEvent::DuelDraw { a, b, kills, reason } => {
                s.pairs.remove(a);
                s.pairs.remove(b);
                if me == 0 || (me != *a && me != *b) {
                    return Feedback::None;
                }
                let opp_name = s.active.take().map_or_else(|| name_of(if me == *a { *b } else { *a }), |d| d.opp_name);
                s.ended = Some(Ended { won: false, draw: true, opp_name, my_kills: *kills, their_kills: *kills, reason: reason.clone(), at: now });
                Feedback::Draw
            }
            _ => Feedback::None,
        }
    })
}

/// The pending invite, if it has not timed out.
pub fn invite(now: Instant) -> Option<Invite> {
    with(|s| {
        if s.invite.as_ref().is_some_and(|i| now.saturating_duration_since(i.at) >= i.ttl) {
            s.invite = None;
        }
        s.invite.clone()
    })
}

/// Answers the pending invite: the chat command to send, or why not.
pub fn answer(accept: bool, has_character: bool, now: Instant) -> Result<&'static str, &'static str> {
    if invite(now).is_none() {
        // No duel invite: the keys answer a teleport request, if one is up.
        return match with(|s| tp_ask(s, now).is_some().then(|| s.tp_ask = None)) {
            Some(()) => Ok(if accept { "/accept" } else { "/deny" }),
            None => Err("Nobody is challenging you"),
        };
    }
    if accept && !has_character {
        // Without an MP character the game's own respawn (hospital) would end the duel.
        return Err("Choose a character (Profile) to duel");
    }
    with(|s| s.invite = None);
    Ok(if accept { "/duel accept" } else { "/duel deny" })
}

/// The command that challenges `id`, or why not.
pub fn challenge(id: u16, has_character: bool) -> Result<String, &'static str> {
    if !has_character {
        return Err("Choose a character (Profile) to duel");
    }
    if with(|s| s.active.is_some()) {
        return Err("Finish your duel first");
    }
    Ok(format!("/duel #{id}"))
}

/// Our opponent while we duel.
pub fn opponent() -> Option<u16> {
    with(|s| s.active.as_ref().map(|d| d.opp))
}

/// Whether hits between us and `player` count. `session_pvp`: the host's PvP switch.
pub fn pvp_with(player: u16, session_pvp: bool) -> bool {
    with(|s| match s.active.as_ref() {
        Some(d) => d.opp == player,
        None => session_pvp && !s.pairs.contains_key(&player),
    })
}

/// Whether we can be hurt at all right now (duel or PvP).
pub fn any_pvp(session_pvp: bool) -> bool {
    session_pvp || with(|s| s.active.is_some())
}

/// Whether `player` is in some duel (for the name tag).
pub fn is_dueling(player: u16) -> bool {
    with(|s| s.pairs.contains_key(&player))
}

/// Held still during the countdown.
pub fn frozen(now: Instant) -> bool {
    with(|s| s.active.as_ref().is_some_and(|d| now.saturating_duration_since(d.started) < COUNTDOWN))
}

/// The duel weapons while a duel runs (the character module arms each new body once).
pub fn wants_loadout() -> Option<Vec<u32>> {
    with(|s| s.active.as_ref().map(|d| d.loadout.clone()))
}

/// What the arena check decided this frame.
#[derive(Debug, PartialEq)]
pub enum Arena {
    Inside,
    /// Seconds left to get back.
    Outside(u8),
    /// Out too long: send this command once.
    Lost(&'static str),
}

/// Our position this frame (`alive`, `in_vehicle` from the game). Records respawn spots: only
/// places we stood on foot inside the arena, so a respawn there is always on the ground.
pub fn tick_local(pos: [f32; 3], alive: bool, in_vehicle: bool, now: Instant) -> Option<Arena> {
    with(|s| {
        let d = s.active.as_mut()?;
        let inside = dist2d(pos, d.center) <= d.radius;
        if alive
            && inside
            && !in_vehicle
            && d.last_spot.is_none_or(|t| now.saturating_duration_since(t) >= SPOT_EVERY)
            && d.spots.iter().all(|p| dist2d(*p, pos) >= SPOT_MIN_GAP_M)
        {
            d.last_spot = Some(now);
            if d.spots.len() >= MAX_SPOTS {
                d.spots.remove(0);
            }
            d.spots.push(pos);
        }
        let arena = if (inside && !in_vehicle) || !alive || now.saturating_duration_since(d.started) < COUNTDOWN {
            d.outside_since = None;
            Arena::Inside
        } else {
            let since = *d.outside_since.get_or_insert(now);
            let gone = now.saturating_duration_since(since);
            if gone < LEAVE_GRACE {
                Arena::Outside((LEAVE_GRACE - gone).as_secs_f32().ceil() as u8)
            } else if d.left_sent {
                Arena::Outside(0)
            } else {
                d.left_sent = true;
                Arena::Lost("/duel left")
            }
        };
        d.outside_in_vehicle = in_vehicle && inside;
        d.outside_secs = match arena {
            Arena::Outside(n) => Some(n),
            Arena::Lost(_) => Some(0),
            Arena::Inside => None,
        };
        Some(arena)
    })
}

/// Where to come back after a death in a duel: a recorded spot at least 15 m from the opponent
/// (`opp_pos`), picked by `pick` (0..1); else the one farthest from them.
pub fn respawn_point(opp_pos: Option<[f32; 3]>, pick: f32) -> Option<[f32; 3]> {
    with(|s| {
        let d = s.active.as_ref()?;
        if d.spots.is_empty() {
            return None;
        }
        let Some(opp) = opp_pos else { return d.spots.get(((pick * d.spots.len() as f32) as usize).min(d.spots.len() - 1)).copied() };
        let far: Vec<[f32; 3]> = d.spots.iter().copied().filter(|p| dist2d(*p, opp) >= MIN_SPAWN_FROM_OPP_M).collect();
        if far.is_empty() {
            return d.spots.iter().copied().max_by(|a, b| dist2d(*a, opp).total_cmp(&dist2d(*b, opp)));
        }
        Some(far[((pick * far.len() as f32) as usize).min(far.len() - 1)])
    })
}

/// What the HUD shows for the duel (`keys`: accept / decline key names).
pub fn hud(now: Instant, my_name: &str, keys: (&str, &str)) -> Option<vicelink_mp_ui::DuelHud> {
    use vicelink_mp_ui::{DuelBig, DuelHud, DuelInviteCard, DuelScoreBar, DuelTone};
    let invite = invite(now);
    with(|s| {
        let mut h = DuelHud::default();
        if let Some(i) = invite {
            let left = i.ttl.saturating_sub(now.saturating_duration_since(i.at));
            h.invite = Some(DuelInviteCard {
                from: i.name.clone(),
                first_to: i.first_to,
                minutes: i.minutes,
                accept_key: keys.0.to_owned(),
                decline_key: keys.1.to_owned(),
                left_permille: (left.as_secs_f32() / i.ttl.as_secs_f32() * 1000.0) as u16,
                seconds_left: left.as_secs_f32().ceil() as u8,
                teleport: false,
            });
        } else if let Some((name, at)) = tp_ask(s, now) {
            let left = TP_ASK_TTL.saturating_sub(now.saturating_duration_since(at));
            h.invite = Some(DuelInviteCard {
                from: name,
                accept_key: keys.0.to_owned(),
                decline_key: keys.1.to_owned(),
                left_permille: (left.as_secs_f32() / TP_ASK_TTL.as_secs_f32() * 1000.0) as u16,
                seconds_left: left.as_secs_f32().ceil() as u8,
                teleport: true,
                ..DuelInviteCard::default()
            });
        }
        if let Some(d) = s.active.as_ref() {
            h.score = Some(DuelScoreBar {
                me: my_name.to_owned(),
                them: d.opp_name.clone(),
                my_kills: d.my_kills,
                their_kills: d.their_kills,
                first_to: d.first_to,
                secs_left: d.limit.map(|l| {
                    let fought = now.saturating_duration_since(d.started).saturating_sub(COUNTDOWN);
                    l.saturating_sub(fought).as_secs_f32().ceil() as u32
                }),
            });
            let t = now.saturating_duration_since(d.started);
            if t < COUNTDOWN + FIGHT_FLASH {
                let (text, tone, phase) = if t < COUNTDOWN {
                    let n = 3 - t.as_secs() as u8;
                    (n.to_string(), DuelTone::Pink, t.as_secs_f32().fract())
                } else {
                    ("FIGHT".to_owned(), DuelTone::Cyan, (t - COUNTDOWN).as_secs_f32() / FIGHT_FLASH.as_secs_f32())
                };
                h.big = Some(DuelBig { text, sub: String::new(), tone, phase_permille: (phase * 1000.0) as u16 });
            }
            if let Some(n) = d.outside_secs {
                h.warning = Some(if d.outside_in_vehicle { format!("NO VEHICLES IN A DUEL  {n}") } else { format!("RETURN TO THE ARENA  {n}") });
            }
            // The last point for a moment, else match point while someone needs one more.
            h.callout = match d.scored {
                Some((mine, at)) if now.saturating_duration_since(at) < CALLOUT => {
                    let p = (now.saturating_duration_since(at).as_secs_f32() / CALLOUT.as_secs_f32() * 1000.0) as u16;
                    Some(if mine {
                        ("YOU SCORED".to_owned(), DuelTone::Good, p)
                    } else {
                        (format!("{} SCORED", d.opp_name.to_uppercase()), DuelTone::Bad, p)
                    })
                }
                _ if d.first_to > 1 && d.my_kills.max(d.their_kills) + 1 == d.first_to => Some(("MATCH POINT".to_owned(), DuelTone::Pink, 0)),
                _ => None,
            };
        } else if let Some(e) = s.ended.as_ref() {
            let t = now.saturating_duration_since(e.at);
            if t < END_CARD {
                h.big = Some(DuelBig {
                    text: if e.draw { "DRAW".into() } else if e.won { "VICTORY".into() } else { "DEFEAT".into() },
                    sub: format!("{}  {} - {}  {}", my_name, e.my_kills, e.their_kills, e.opp_name),
                    tone: if e.draw { DuelTone::Cyan } else if e.won { DuelTone::Good } else { DuelTone::Bad },
                    phase_permille: (t.as_secs_f32() / END_CARD.as_secs_f32() * 1000.0) as u16,
                });
                h.reason = e.reason.clone();
            }
        }
        (h.invite.is_some() || h.score.is_some() || h.big.is_some()).then_some(h)
    })
}

/// Whether the HUD must keep redrawing (countdowns, bars, end card).
pub fn animating(now: Instant) -> bool {
    pending_answer(now)
        || with(|s| s.active.is_some() || s.ended.as_ref().is_some_and(|e| now.saturating_duration_since(e.at) < END_CARD))
}

#[cfg(test)]
pub(crate) fn test_lock() -> std::sync::MutexGuard<'static, ()> {
    static L: Mutex<()> = Mutex::new(());
    L.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(id: u16) -> String {
        format!("P{id}")
    }

    fn start(now: Instant) {
        reset();
        set_local_id(1);
        let ev = SessionEvent::DuelStart { a: 1, b: 2, center: [0.0; 3], radius: 50.0, first_to: 10, loadout: vec![7, 8], limit_secs: 1800 };
        assert_eq!(on_event(&ev, &name, now), Feedback::Started);
    }

    #[test]
    fn the_default_duel_weapons_are_real_named_guns() {
        for (h, want) in vicelink_mp_server::config::DEFAULT_DUEL_LOADOUT.iter().zip(["Girardi ES9", "Wortham W-10", "Duke 556", "Girardi AZ1200"]) {
            assert_eq!(crate::weapons::display_name(*h), want, "{h:#010x}");
        }
    }

    #[test]
    fn teleport_request_is_answered_with_the_same_keys_and_expires() {
        let _l = test_lock();
        reset();
        let t = Instant::now();
        assert!(!pending_answer(t));
        teleport_asked("Sam", t);
        assert!(pending_answer(t));
        let card = hud(t, "Me", ("Y", "X")).and_then(|h| h.invite).expect("card");
        assert!(card.teleport && card.from == "Sam");
        assert_eq!(answer(true, false, t), Ok("/accept"), "no character needed to let someone come");
        assert!(!pending_answer(t), "answered once");
        teleport_asked("Sam", t);
        assert!(!pending_answer(t + TP_ASK_TTL));
    }

    #[test]
    fn invite_answer_needs_a_character_and_expires() {
        let _g = test_lock();
        let t = Instant::now();
        reset();
        set_local_id(1);
        assert_eq!(on_event(&SessionEvent::DuelInvite { from: 2, first_to: 10, secs: 20, minutes: 30 }, &name, t), Feedback::Invited);
        assert_eq!(answer(true, false, t), Err("Choose a character (Profile) to duel"));
        assert!(invite(t).is_some(), "still waiting after the refusal");
        assert_eq!(answer(true, true, t), Ok("/duel accept"));
        assert!(invite(t).is_none());
        let _ = on_event(&SessionEvent::DuelInvite { from: 2, first_to: 10, secs: 20, minutes: 30 }, &name, t);
        assert!(invite(t + Duration::from_secs(21)).is_none(), "expired");
        assert_eq!(answer(false, true, t), Err("Nobody is challenging you"));
    }

    #[test]
    fn timer_counts_after_the_countdown_and_a_draw_shows() {
        let _g = test_lock();
        let t = Instant::now();
        start(t);
        let left = |at| hud(at, "Me", ("Y", "X")).unwrap().score.unwrap().secs_left;
        assert_eq!(left(t + Duration::from_secs(2)), Some(1800), "full during 3-2-1");
        assert_eq!(left(t + COUNTDOWN + Duration::from_secs(60)), Some(1740));
        let ev = SessionEvent::DuelDraw { a: 1, b: 2, kills: 4, reason: "time up".into() };
        assert_eq!(on_event(&ev, &name, t), Feedback::Draw);
        assert!(opponent().is_none() && !is_dueling(1));
        let big = hud(t, "Me", ("Y", "X")).unwrap().big.unwrap();
        assert_eq!((big.text.as_str(), big.sub.as_str(), big.tone), ("DRAW", "Me  4 - 4  P2", vicelink_mp_ui::DuelTone::Cyan));
    }

    #[test]
    fn pvp_rules_follow_the_duels() {
        let _g = test_lock();
        let t = Instant::now();
        start(t);
        assert!(pvp_with(2, false), "opponent, PvP off");
        assert!(!pvp_with(3, true), "nobody else while we duel");
        assert!(any_pvp(false));
        // Two others duel; we're done with ours.
        let _ = on_event(&SessionEvent::DuelStart { a: 5, b: 6, center: [0.0; 3], radius: 50.0, first_to: 10, loadout: vec![], limit_secs: 0 }, &name, t);
        let _ = on_event(&SessionEvent::DuelEnd { winner: 2, loser: 1, winner_kills: 10, loser_kills: 4, reason: "x".into() }, &name, t);
        assert!(!pvp_with(5, true), "can't hit someone in their duel");
        assert!(pvp_with(3, true) && !pvp_with(3, false));
        assert!(is_dueling(6) && !is_dueling(1));
        let h = hud(t, "Me", ("Y", "X")).unwrap();
        let big = h.big.unwrap();
        assert_eq!((big.text.as_str(), big.sub.as_str()), ("DEFEAT", "Me  4 - 10  P2"));
    }

    #[test]
    fn countdown_score_arena_and_respawn() {
        let _g = test_lock();
        let t = Instant::now();
        start(t);
        assert!(frozen(t + Duration::from_secs(2)) && !frozen(t + COUNTDOWN));
        assert_eq!(hud(t + Duration::from_millis(1500), "Me", ("Y", "X")).unwrap().big.unwrap().text, "2");
        assert_eq!(hud(t + Duration::from_millis(3200), "Me", ("Y", "X")).unwrap().big.unwrap().text, "FIGHT");
        assert_eq!(on_event(&SessionEvent::DuelScore { a: 1, a_kills: 3, b: 2, b_kills: 1 }, &name, t), Feedback::Scored { mine: true, my_kills: 3, their_kills: 1 });
        assert_eq!(on_event(&SessionEvent::DuelScore { a: 1, a_kills: 3, b: 2, b_kills: 1 }, &name, t), Feedback::ScoreSame);
        let h = hud(t, "Me", ("Y", "X")).unwrap();
        let s = h.score.unwrap();
        assert_eq!((s.my_kills, s.their_kills, s.them.as_str()), (3, 1, "P2"));
        assert_eq!(h.callout.map(|c| c.0), Some("YOU SCORED".to_owned()));
        assert_eq!(on_event(&SessionEvent::DuelScore { a: 1, a_kills: 3, b: 2, b_kills: 9 }, &name, t), Feedback::Scored { mine: false, my_kills: 3, their_kills: 9 });
        assert_eq!(hud(t, "Me", ("Y", "X")).unwrap().callout.map(|c| c.0), Some("P2 SCORED".to_owned()));
        assert_eq!(hud(t + CALLOUT, "Me", ("Y", "X")).unwrap().callout.map(|c| c.0), Some("MATCH POINT".to_owned()), "9 of 10");
        // A score for another pair changes nothing here.
        assert_eq!(on_event(&SessionEvent::DuelScore { a: 5, a_kills: 1, b: 6, b_kills: 0 }, &name, t), Feedback::None);
        // Spots: walk around inside, then leave.
        let f = t + COUNTDOWN;
        for i in 0..5u64 {
            assert_eq!(tick_local([i as f32 * 10.0, 0.0, 1.0], true, false, f + Duration::from_secs(i)), Some(Arena::Inside));
        }
        let out = f + Duration::from_secs(10);
        assert_eq!(tick_local([80.0, 0.0, 0.0], true, false, out), Some(Arena::Outside(10)));
        assert_eq!(tick_local([80.0, 0.0, 0.0], true, false, out + Duration::from_secs(4)), Some(Arena::Outside(6)));
        assert_eq!(tick_local([0.0, 0.0, 0.0], true, true, out + Duration::from_secs(5)), Some(Arena::Outside(5)), "a vehicle counts as out");
        assert_eq!(tick_local([80.0, 0.0, 0.0], true, false, out + LEAVE_GRACE), Some(Arena::Lost("/duel left")));
        assert_eq!(tick_local([80.0, 0.0, 0.0], true, false, out + LEAVE_GRACE), Some(Arena::Outside(0)), "sent once");
        // Respawn: never next to the opponent standing at x=40.
        for k in 0..10 {
            let p = respawn_point(Some([40.0, 0.0, 0.0]), k as f32 / 10.0).unwrap();
            assert!(dist2d(p, [40.0, 0.0, 0.0]) >= 15.0, "{p:?}");
        }
        reset();
        assert_eq!(respawn_point(None, 0.5), None);
        assert_eq!(tick_local([0.0; 3], true, false, t), None);
    }
}
