// SPDX-License-Identifier: GPL-3.0-or-later
//! Races, mod side (0.24.0). The server referees (see `mp-server/src/server/race.rs`): the
//! track, who races, the start, every checkpoint, the standings and the finish. This keeps what
//! the player sees and what their game must do:
//! - the invitation card and the open-race card (answered with the 1v1 keys or from the menu);
//! - the lobby card: who is coming, who is ready, the way to the grid; "ready" is sent by itself
//!   once we sit in a car at our grid spot;
//! - the countdown (the car is held still), then the race panel: place, lap or checkpoint, time,
//!   distance to the next checkpoint, the standings; a pin on the next checkpoint;
//! - a claim for each checkpoint we reach (`/race cp`), which the server checks;
//! - "back to your last checkpoint" when the server says so, and the results.
//!
//! The state lives in one static: the network side writes events, the game thread and the menu
//! read it.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use vicelink_mp_server::{RaceTrackRow, SessionEvent, race_kind, race_status};

/// Up or down from a checkpoint still counts (the server's number).
const HEIGHT_M: f32 = 15.0;
/// A checkpoint claim the server has not answered is sent again after this.
const CLAIM_AGAIN: Duration = Duration::from_millis(700);
/// "Ready" is sent again after this while the lobby does not show us ready.
const READY_AGAIN: Duration = Duration::from_secs(2);
/// A racer this close to their grid spot is there (the server's number).
const AT_GRID_M: f32 = 40.0;
pub const GO_FLASH: Duration = Duration::from_millis(900);
const FINISH_CARD: Duration = Duration::from_secs(4);
const RESULTS_CARD: Duration = Duration::from_secs(12);
const BACK_WARN: Duration = Duration::from_secs(4);
/// Rows of the standings on the race panel.
const PANEL_ROWS: usize = 5;

#[derive(Clone, Debug, PartialEq)]
pub struct Invite {
    pub race: u32,
    pub from: String,
    pub kind: u8,
    pub laps: u8,
    pub racers: u8,
    pub max: u8,
    pub track: String,
    pub at: Instant,
    pub ttl: Duration,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Offer {
    pub race: u32,
    pub from: String,
    pub racers: u8,
    pub max: u8,
    pub start: [f32; 3],
    pub track: String,
    pub at: Instant,
    pub ttl: Duration,
}

#[derive(Clone, Debug, Default)]
struct Race {
    id: u32,
    track: String,
    kind: u8,
    laps: u8,
    parts: Vec<Option<Vec<[f32; 3]>>>,
    points: Vec<[f32; 3]>,
    grid: Option<[f32; 3]>,
    radius: f32,
    lobby: Vec<(u16, u8)>,
    lobby_until: Option<Instant>,
    go: Option<Instant>,
    next: u16,
    standing_parts: Vec<Option<Vec<(u16, u8, u16)>>>,
    standings: Vec<(u16, u8, u16)>,
    finishers: Vec<(u16, u8, u32)>,
    mine: Option<(u8, u32, Instant)>,
    claim: Option<(u16, Instant)>,
    ready_sent: Option<Instant>,
    back: Option<(u16, Instant)>,
    /// We opened it (`/race open` or `/race quick` went out): "Start now" and invitations.
    organizer: bool,
    /// Taken to the grid spot once we said yes (2026-12-18: nobody had to find the start).
    sent_to_grid: bool,
}

/// Once we are on the way and our spot is known: taken there (with the car we drive), once.
fn go_to_grid(r: &mut Race, me: u16) -> Option<String> {
    let on_way = r.lobby.iter().any(|&(id, st)| id == me && st == race_status::ON_WAY);
    let g = r.grid.filter(|_| on_way && !r.sent_to_grid)?;
    r.sent_to_grid = true;
    crate::sync::character::request_teleport(g, "your grid spot".to_owned());
    Some(format!("[race] race {}: taking us to our grid spot ({:.0}, {:.0}, {:.0})", r.id, g[0], g[1], g[2]))
}

impl Race {
    fn checkpoint_count(&self) -> usize {
        if self.points.is_empty() {
            0
        } else if self.laps == 0 {
            self.points.len() - 1
        } else {
            self.points.len() * usize::from(self.laps)
        }
    }

    fn checkpoint(&self, k: usize) -> Option<[f32; 3]> {
        if k >= self.checkpoint_count() {
            return None;
        }
        Some(if self.laps == 0 { self.points[k + 1] } else { self.points[(k + 1) % self.points.len()] })
    }

    fn kind_text(&self) -> String {
        kind_text(self.kind, self.laps)
    }
}

#[derive(Clone, Debug)]
struct Ended {
    track: String,
    reason: String,
    finishers: Vec<(u16, u8, u32)>,
    at: Instant,
}

#[derive(Default)]
struct State {
    local_id: u16,
    available: bool,
    invite: Option<Invite>,
    offers: Vec<Offer>,
    race: Option<Race>,
    ended: Option<Ended>,
    tracks: Option<Vec<RaceTrackRow>>,
    track_parts: Vec<Option<RaceTrackRow>>,
    /// We sent `/race open` or `/race quick` (when, the track's name): the next race we are put
    /// in is ours.
    opening: Option<(Instant, String)>,
    /// The race we said yes to and its track's name (the invitation is gone by the time it starts).
    joining: Option<(u32, String)>,
    /// Our position and whether we sit in a car, from the game thread.
    me: Option<([f32; 3], bool)>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(State::default))
}

fn flat(a: [f32; 3], b: [f32; 3]) -> f32 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

pub fn kind_text(kind: u8, laps: u8) -> String {
    match (kind, laps) {
        (race_kind::QUICK, _) => "to a map point".to_owned(),
        (_, 0) => "sprint".to_owned(),
        (_, 1) => "1 lap".to_owned(),
        (_, n) => format!("{n} laps"),
    }
}

/// `83456` ms as "1:23.4".
pub fn clock(ms: u32) -> String {
    let tenths = ms / 100;
    format!("{}:{:02}.{}", tenths / 600, (tenths / 10) % 60, tenths % 10)
}

fn distance(m: f32) -> String {
    if m >= 1000.0 { format!("{:.1} km", m / 1000.0) } else { format!("{m:.0} m") }
}

fn ordinal(n: u8) -> String {
    let suffix = match (n % 10, n % 100) {
        (_, 11..=13) => "TH",
        (1, _) => "ST",
        (2, _) => "ND",
        (3, _) => "RD",
        _ => "TH",
    };
    format!("{n}{suffix}")
}

pub fn reset() {
    with(|s| *s = State::default());
}

/// A new session: our id, and whether its server runs races (`caps::RACE` negotiated).
pub fn on_connected(local_id: u16, available: bool) {
    with(|s| {
        *s = State::default();
        s.local_id = local_id;
        s.available = available;
    });
}

pub fn available() -> bool {
    with(|s| s.available)
}

/// We sent a command that opens a race of ours on `track`.
pub fn note_opening(track: &str, now: Instant) {
    with(|s| s.opening = Some((now, track.to_owned())));
}

/// A `$VLMP:R*` event. Returns a line for the log (never chat text).
pub fn on_event(ev: &SessionEvent, name_of: &dyn Fn(u16) -> String, now: Instant) -> Option<String> {
    with(|s| {
        match ev {
            SessionEvent::RaceInvite { race, from, secs, kind, laps, racers, max, track } => {
                let ttl = Duration::from_secs(u64::from(*secs).clamp(5, 120));
                s.invite = Some(Invite { race: *race, from: name_of(*from), kind: *kind, laps: *laps, racers: *racers, max: *max, track: track.clone(), at: now, ttl });
                Some(format!("[race] {} invites us to race {race} on '{track}' ({}, {racers}/{max} racers, {secs} s to answer)", name_of(*from), kind_text(*kind, *laps)))
            }
            SessionEvent::RacePublic { race, from, racers, max, secs, start, track } => {
                s.offers.retain(|o| o.race != *race);
                s.offers.push(Offer { race: *race, from: name_of(*from), racers: *racers, max: *max, start: *start, track: track.clone(), at: now, ttl: Duration::from_secs(u64::from(*secs)) });
                Some(format!("[race] open race {race} on '{track}' by {} ({racers}/{max} racers, {secs} s to join)", name_of(*from)))
            }
            SessionEvent::RaceTrack { race, part, parts, laps, points } => {
                let r = current(s, *race, now);
                r.laps = *laps;
                if r.parts.len() != usize::from(*parts) {
                    r.parts = vec![None; usize::from(*parts)];
                }
                if let Some(slot) = r.parts.get_mut(usize::from(*part)) {
                    *slot = Some(points.clone());
                }
                if r.parts.iter().all(Option::is_some) {
                    r.points = r.parts.iter().flatten().flatten().copied().collect();
                    return Some(format!("[race] race {race}: track has {} points, {} checkpoints ({})", r.points.len(), r.checkpoint_count(), r.kind_text()));
                }
                None
            }
            SessionEvent::RaceGrid { race, pos, kind, radius, .. } => {
                let r = current(s, *race, now);
                r.grid = Some(*pos);
                r.kind = *kind;
                r.radius = *radius;
                let me = s.local_id;
                let r = current(s, *race, now);
                let went = go_to_grid(r, me).map(|l| format!("; {l}")).unwrap_or_default();
                Some(format!("[race] race {race}: our grid spot ({:.0}, {:.0}, {:.0}), checkpoint radius {radius:.0} m{went}", pos[0], pos[1], pos[2]))
            }
            SessionEvent::RaceLobby { race, secs, players } => {
                let me = s.local_id;
                let r = current(s, *race, now);
                let was = r.lobby.iter().find(|(id, _)| *id == me).map(|(_, st)| *st);
                r.lobby = players.clone();
                r.lobby_until = Some(now + Duration::from_secs(u64::from(*secs)));
                let mine = r.lobby.iter().find(|(id, _)| *id == me).map(|(_, st)| *st);
                let went = go_to_grid(r, me).map(|l| format!("; {l}")).unwrap_or_default();
                (was != mine).then(|| format!("[race] race {race}: lobby {} players, we are {}{went}", players.len(), status_text(mine.unwrap_or(race_status::PENDING))))
            }
            SessionEvent::RaceCountdown { race, ms } => {
                let r = current(s, *race, now);
                r.go = Some(now + Duration::from_millis(u64::from(*ms)));
                Some(format!("[race] race {race}: GO in {ms} ms"))
            }
            SessionEvent::RaceProgress { race, next, ok } => {
                let r = current(s, *race, now);
                let before = r.next;
                r.next = *next;
                r.claim = None;
                let total = r.checkpoint_count();
                Some(if *ok {
                    format!("[race] race {race}: checkpoint {before} taken, next {next} of {total}")
                } else {
                    format!("[race] race {race}: the server refused our claim, our next is {next} of {total}")
                })
            }
            SessionEvent::RaceBack { race, next } => {
                let r = current(s, *race, now);
                r.next = *next;
                r.back = Some((*next, now));
                // Back to the last checkpoint we passed (or the grid before the first).
                let to = if *next == 0 { r.grid.or_else(|| r.points.first().copied()) } else { r.checkpoint(usize::from(*next) - 1) };
                if let Some(p) = to {
                    crate::sync::character::request_teleport(p, if *next == 0 { "the start".to_owned() } else { format!("checkpoint {next}") });
                }
                Some(format!("[race] race {race}: the server sends us back (next checkpoint {next}); teleport {}", if to.is_some() { "asked" } else { "impossible: no point known" }))
            }
            SessionEvent::RaceStandings { race, part, parts, rows } => {
                let r = current(s, *race, now);
                if r.standing_parts.len() != usize::from(*parts) {
                    r.standing_parts = vec![None; usize::from(*parts)];
                }
                if let Some(slot) = r.standing_parts.get_mut(usize::from(*part)) {
                    *slot = Some(rows.clone());
                }
                if r.standing_parts.iter().all(Option::is_some) {
                    r.standings = r.standing_parts.iter().flatten().flatten().copied().collect();
                    r.standing_parts.iter_mut().for_each(|p| *p = None);
                }
                None
            }
            SessionEvent::RaceFinish { race, player, place, ms } => {
                let me = s.local_id;
                let r = current(s, *race, now);
                r.finishers.retain(|(id, _, _)| id != player);
                r.finishers.push((*player, *place, *ms));
                r.finishers.sort_by_key(|(_, p, t)| (*p, *t));
                if *player == me {
                    r.mine = Some((*place, *ms, now));
                }
                Some(format!("[race] race {race}: {} finished {} in {}", name_of(*player), ordinal(*place), clock(*ms)))
            }
            SessionEvent::RaceEnd { race, reason } => {
                let finishers = s.race.as_ref().filter(|r| r.id == *race).map(|r| r.finishers.clone()).unwrap_or_default();
                let track = s.race.as_ref().filter(|r| r.id == *race).map(|r| r.track.clone()).unwrap_or_default();
                if s.race.as_ref().is_some_and(|r| r.id == *race) {
                    s.race = None;
                }
                if s.invite.as_ref().is_some_and(|i| i.race == *race) {
                    s.invite = None;
                }
                s.offers.retain(|o| o.race != *race);
                s.ended = Some(Ended { track, reason: reason.clone(), finishers, at: now });
                Some(format!("[race] race {race} over for us: {reason}"))
            }
            SessionEvent::RaceTrackInfo { part, parts, track } => {
                if *parts == 0 {
                    s.tracks = Some(Vec::new());
                    s.track_parts.clear();
                    return Some("[race] the server has no tracks yet".to_owned());
                }
                if s.track_parts.len() != usize::from(*parts) {
                    s.track_parts = vec![None; usize::from(*parts)];
                }
                if let Some(slot) = s.track_parts.get_mut(usize::from(*part)) {
                    *slot = track.clone();
                }
                if s.track_parts.iter().all(Option::is_some) {
                    s.tracks = Some(s.track_parts.drain(..).flatten().collect());
                    return Some(format!("[race] {} tracks on this server", s.tracks.as_ref().map_or(0, Vec::len)));
                }
                None
            }
            _ => None,
        }
    })
}

/// The race `id` we are in, made when its first event comes.
fn current(s: &mut State, id: u32, now: Instant) -> &mut Race {
    if s.race.as_ref().is_none_or(|r| r.id != id) {
        let opened = s.opening.take().filter(|(t, _)| now.saturating_duration_since(*t) < Duration::from_secs(10));
        let organizer = opened.is_some();
        // The invitation or the offer gives the track's name; the organizer named it.
        let track = opened
            .map(|(_, name)| name)
            .or_else(|| s.invite.as_ref().filter(|i| i.race == id).map(|i| i.track.clone()))
            .or_else(|| s.offers.iter().find(|o| o.race == id).map(|o| o.track.clone()))
            .or_else(|| s.joining.as_ref().filter(|(r, _)| *r == id).map(|(_, t)| t.clone()))
            .unwrap_or_default();
        s.race = Some(Race { id, track, radius: 12.0, organizer, ..Race::default() });
        s.ended = None;
        if s.invite.as_ref().is_some_and(|i| i.race == id) {
            s.invite = None;
        }
        s.offers.retain(|o| o.race != id);
    }
    s.race.as_mut().expect("just set")
}

pub fn status_text(st: u8) -> &'static str {
    match st {
        race_status::PENDING => "Invited",
        race_status::ON_WAY => "On the way",
        race_status::READY => "Ready",
        _ => "Not coming",
    }
}

fn live_invite(s: &mut State, now: Instant) -> Option<Invite> {
    if s.invite.as_ref().is_some_and(|i| now.saturating_duration_since(i.at) >= i.ttl) {
        s.invite = None;
    }
    s.invite.clone()
}

fn live_offer(s: &mut State, now: Instant) -> Option<Offer> {
    s.offers.retain(|o| now.saturating_duration_since(o.at) < o.ttl);
    if s.race.is_some() {
        return None;
    }
    s.offers.last().cloned()
}

/// Whether the answer keys mean something for races now (an invitation, or an open race).
pub fn pending_answer(now: Instant) -> bool {
    with(|s| live_invite(s, now).is_some() || live_offer(s, now).is_some())
}

/// Answers the invitation (or joins / passes the open race) with the 1v1 keys.
pub fn answer(accept: bool, now: Instant) -> Option<String> {
    with(|s| {
        if let Some(i) = live_invite(s, now) {
            s.invite = None;
            if accept {
                s.joining = Some((i.race, i.track));
            }
            return Some(if accept { "/race accept".to_owned() } else { "/race deny".to_owned() });
        }
        let o = live_offer(s, now)?;
        s.offers.retain(|x| x.race != o.race);
        accept.then(|| {
            s.joining = Some((o.race, o.track.clone()));
            format!("/race join {}", o.race)
        })
    })
}

/// Every frame from the game thread: our position and whether we sit in a car. Returns the
/// commands to send (checkpoint claims, "ready") and lines to log.
pub fn tick_local(pos: [f32; 3], in_car: bool, now: Instant) -> (Vec<String>, Vec<String>) {
    with(|s| {
        s.me = Some((pos, in_car));
        let me = s.local_id;
        let (mut cmds, mut logs) = (Vec::new(), Vec::new());
        let Some(r) = s.race.as_mut() else { return (cmds, logs) };
        match r.go {
            None => {
                // Lobby: "ready" once in a car at our spot (a quick race only needs the car).
                let ready = r.lobby.iter().any(|(id, st)| *id == me && *st == race_status::READY);
                let in_lobby = r.lobby.iter().any(|(id, st)| *id == me && *st != race_status::DECLINED);
                let at_spot = r.kind == race_kind::QUICK || r.grid.is_some_and(|g| flat(g, pos) <= AT_GRID_M);
                if in_lobby && !ready && in_car && at_spot && r.ready_sent.is_none_or(|t| now.saturating_duration_since(t) >= READY_AGAIN) {
                    r.ready_sent = Some(now);
                    cmds.push("/race ready".to_owned());
                    logs.push(format!("[race] race {}: in a car at our spot: ready sent", r.id));
                }
            }
            Some(go) if now >= go && r.mine.is_none() => {
                let n = usize::from(r.next);
                if let Some(cp) = r.checkpoint(n)
                    && flat(cp, pos) <= r.radius
                    && (cp[2] - pos[2]).abs() <= HEIGHT_M
                    && r.claim.is_none_or(|(k, t)| k != r.next || now.saturating_duration_since(t) >= CLAIM_AGAIN)
                {
                    r.claim = Some((r.next, now));
                    cmds.push(format!("/race cp {} {n}", r.id));
                    logs.push(format!("[race] race {}: reached checkpoint {n} ({:.0} m from its centre, {} car): claimed", r.id, flat(cp, pos), if in_car { "in a" } else { "NOT in a" }));
                }
            }
            Some(_) => {}
        }
        (cmds, logs)
    })
}

/// Hold the car still: the countdown runs.
pub fn hold_still(now: Instant) -> bool {
    with(|s| s.race.as_ref().and_then(|r| r.go).is_some_and(|go| now < go))
}

/// Keep us in our car: from the countdown until we finish (or the race ends for us).
pub fn keep_in_car() -> bool {
    with(|s| s.race.as_ref().is_some_and(|r| r.go.is_some() && r.mine.is_none()))
}

/// Where the next checkpoint is and what its pin says, while racing; the grid spot in the lobby.
pub fn marker() -> Option<([f32; 3], String)> {
    with(|s| {
        let r = s.race.as_ref()?;
        if r.mine.is_some() {
            return None;
        }
        match r.go {
            None => r.grid.filter(|_| r.kind != race_kind::QUICK).map(|g| (g, "START".to_owned())),
            Some(_) => {
                let n = usize::from(r.next);
                let total = r.checkpoint_count();
                let cp = r.checkpoint(n)?;
                let label = if n + 1 == total { "FINISH".to_owned() } else { format!("{}/{total}", n + 1) };
                Some((cp, label))
            }
        }
    })
}

/// Where the grid spot is (the menu's "take me there").
pub fn grid() -> Option<[f32; 3]> {
    with(|s| s.race.as_ref().and_then(|r| r.grid))
}

/// Whether the HUD must keep redrawing (countdowns, timers, cards).
pub fn animating(now: Instant) -> bool {
    with(|s| {
        s.race.is_some()
            || live_invite(s, now).is_some()
            || live_offer(s, now).is_some()
            || s.ended.as_ref().is_some_and(|e| now.saturating_duration_since(e.at) < RESULTS_CARD)
    })
}

/// What the menu shows for races.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MenuView {
    pub available: bool,
    /// (race, track, kind text, stage text, organizer, ready, lobby lines).
    pub race: Option<RaceView>,
    pub invite: Option<(u32, String, String)>,
    pub offers: Vec<(u32, String, String)>,
    pub tracks: Option<Vec<RaceTrackRow>>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RaceView {
    pub id: u32,
    pub track: String,
    pub kind: String,
    pub quick: bool,
    pub stage: &'static str,
    pub organizer: bool,
    pub ready: bool,
    pub lobby: Vec<(u16, u8)>,
}

pub fn menu_view(now: Instant) -> MenuView {
    with(|s| {
        let me = s.local_id;
        let invite = live_invite(s, now).map(|i| (i.race, i.from.clone(), format!("{} ({})", i.track, kind_text(i.kind, i.laps))));
        let offers = {
            s.offers.retain(|o| now.saturating_duration_since(o.at) < o.ttl);
            s.offers.iter().map(|o| (o.race, o.from.clone(), format!("{} ({}/{} racers)", o.track, o.racers, o.max))).collect()
        };
        let race = s.race.as_ref().map(|r| RaceView {
            id: r.id,
            track: r.track.clone(),
            kind: r.kind_text(),
            quick: r.kind == race_kind::QUICK,
            stage: match r.go {
                None => "Lobby",
                Some(go) if now < go => "Starting",
                Some(_) if r.mine.is_some() => "Finished",
                Some(_) => "Racing",
            },
            organizer: r.organizer,
            ready: r.lobby.iter().any(|(id, st)| *id == me && *st == race_status::READY),
            lobby: r.lobby.clone(),
        });
        MenuView { available: s.available, race, invite, offers, tracks: s.tracks.clone() }
    })
}

/// Forget the track list so the menu asks again.
pub fn forget_tracks() {
    with(|s| {
        s.tracks = None;
        s.track_parts.clear();
    });
}

/// The race HUD. `keys`: accept / decline key names.
pub fn hud(now: Instant, keys: (&str, &str), name_of: &dyn Fn(u16) -> String) -> Option<vicelink_mp_ui::RaceHud> {
    use vicelink_mp_ui::{DuelBig, DuelTone, RaceCard, RaceHud, RaceInviteCard, RacePanel, RaceRow};
    with(|s| {
        let me = s.local_id;
        let mut h = RaceHud::default();
        if let Some(i) = live_invite(s, now) {
            let left = i.ttl.saturating_sub(now.saturating_duration_since(i.at));
            h.invite = Some(RaceInviteCard {
                title: "RACE INVITE".into(),
                line: format!("{} invites you to race", i.from),
                sub: format!("{}  ·  {}  ·  {} of {} racers", i.track, kind_text(i.kind, i.laps), i.racers, i.max),
                accept_key: keys.0.to_owned(),
                decline_key: keys.1.to_owned(),
                accept_label: "Race".into(),
                left_permille: (left.as_secs_f32() / i.ttl.as_secs_f32() * 1000.0) as u16,
                seconds_left: left.as_secs_f32().ceil() as u16,
            });
        } else if let Some(o) = live_offer(s, now) {
            let left = o.ttl.saturating_sub(now.saturating_duration_since(o.at));
            let away = s.me.map(|(p, _)| format!("  ·  start {} away", distance(flat(p, o.start)))).unwrap_or_default();
            h.invite = Some(RaceInviteCard {
                title: "OPEN RACE".into(),
                line: format!("{} opened a race anyone can join", o.from),
                sub: format!("{}  ·  {} of {} racers{away}", o.track, o.racers, o.max),
                accept_key: keys.0.to_owned(),
                decline_key: keys.1.to_owned(),
                accept_label: "Join".into(),
                left_permille: (left.as_secs_f32() / o.ttl.as_secs_f32().max(1.0) * 1000.0) as u16,
                seconds_left: left.as_secs_f32().ceil() as u16,
            });
        }
        let me_pos = s.me;
        if let Some(r) = s.race.as_ref() {
            let track = if r.track.is_empty() { "Race".to_owned() } else { r.track.clone() };
            match r.go {
                None => {
                    let rows = r
                        .lobby
                        .iter()
                        .map(|(id, st)| RaceRow {
                            place: 0,
                            name: name_of(*id),
                            detail: status_text(*st).to_owned(),
                            me: *id == me,
                            tone: match *st {
                                race_status::READY => 1,
                                race_status::DECLINED => 3,
                                _ => 2,
                            },
                        })
                        .collect();
                    let ready = r.lobby.iter().any(|(id, st)| *id == me && *st == race_status::READY);
                    let (hint, tone) = match me_pos {
                        _ if ready => ("Ready: the start comes when everyone is".to_owned(), 1),
                        Some((_, false)) => ("Get in a car to race".to_owned(), 2),
                        Some((p, true)) if r.kind != race_kind::QUICK => match r.grid {
                            Some(g) if flat(g, p) > AT_GRID_M => (format!("Drive to your grid spot: {}", distance(flat(g, p))), 2),
                            _ => ("At your spot: getting ready".to_owned(), 0),
                        },
                        _ => ("Waiting for the others".to_owned(), 0),
                    };
                    let secs = r.lobby_until.map(|u| u.saturating_duration_since(now).as_secs()).unwrap_or(0);
                    h.card = Some(RaceCard {
                        title: "LOBBY".into(),
                        track: format!("{track}  ·  {}", r.kind_text()),
                        right: format!("{secs}s"),
                        rows,
                        hint,
                        hint_tone: tone,
                    });
                }
                Some(go) => {
                    let total = r.checkpoint_count().max(1);
                    let n = usize::from(r.next).min(total);
                    let progress = if r.laps > 0 && !r.points.is_empty() {
                        let per = r.points.len();
                        format!("LAP {}/{}", (n / per + 1).min(usize::from(r.laps)), r.laps)
                    } else {
                        format!("CHECKPOINT {}/{total}", (n + 1).min(total))
                    };
                    let elapsed = now.saturating_duration_since(go);
                    let time_ms = r.mine.map_or(elapsed.as_millis() as u32, |(_, ms, _)| ms);
                    let next = match (r.mine, r.checkpoint(n), me_pos) {
                        (Some((place, _, _)), _, _) => format!("FINISHED  ·  {}", ordinal(place)),
                        (None, Some(cp), Some((p, _))) => format!("{}  {}", if n + 1 == total { "FINISH" } else { "NEXT" }, distance(flat(cp, p))),
                        _ => String::new(),
                    };
                    let place = r.mine.map(|(p, _, _)| p).or_else(|| r.standings.iter().find(|(id, _, _)| *id == me).map(|(_, p, _)| *p)).unwrap_or(0);
                    let racers = r.lobby.iter().filter(|(_, st)| *st == race_status::READY).count().max(r.standings.len()) as u8;
                    let mut rows: Vec<RaceRow> = r
                        .standings
                        .iter()
                        .map(|(id, p, nx)| {
                            let done = r.finishers.iter().find(|(f, _, _)| f == id);
                            RaceRow {
                                place: *p,
                                name: name_of(*id),
                                detail: done.map_or_else(|| format!("{}/{total}", (*nx as usize).min(total)), |(_, _, ms)| clock(*ms)),
                                me: *id == me,
                                tone: u8::from(done.is_some()),
                            }
                        })
                        .collect();
                    // The leaders, and us when we are further back.
                    if rows.len() > PANEL_ROWS {
                        let mine = rows.iter().position(|x| x.me);
                        let keep = if mine.is_some_and(|i| i >= PANEL_ROWS) { PANEL_ROWS - 1 } else { PANEL_ROWS };
                        let tail = mine.filter(|&i| i >= PANEL_ROWS).map(|i| rows[i].clone());
                        rows.truncate(keep);
                        rows.extend(tail);
                    }
                    h.panel = Some(RacePanel {
                        place,
                        racers,
                        progress,
                        progress_permille: ((n as f32 / total as f32) * 1000.0) as u16,
                        time: if now < go { "0:00.0".to_owned() } else { clock(time_ms) },
                        next,
                        rows,
                    });
                    if now < go {
                        let left = go.saturating_duration_since(now);
                        let secs = left.as_secs_f32().ceil() as u8;
                        h.big = Some(DuelBig { text: secs.max(1).to_string(), sub: String::new(), tone: DuelTone::Pink, phase_permille: ((1.0 - left.as_secs_f32().fract()) * 1000.0) as u16 % 1000 });
                    } else if elapsed < GO_FLASH {
                        h.big = Some(DuelBig { text: "GO".into(), sub: String::new(), tone: DuelTone::Cyan, phase_permille: (elapsed.as_secs_f32() / GO_FLASH.as_secs_f32() * 1000.0) as u16 });
                    } else if let Some((p, ms, at)) = r.mine
                        && now.saturating_duration_since(at) < FINISH_CARD
                    {
                        h.big = Some(DuelBig {
                            text: ordinal(p),
                            sub: format!("{track}  ·  {}", clock(ms)),
                            tone: if p == 1 { DuelTone::Good } else { DuelTone::Cyan },
                            phase_permille: (now.saturating_duration_since(at).as_secs_f32() / FINISH_CARD.as_secs_f32() * 1000.0) as u16,
                        });
                    }
                    if let Some((nx, at)) = r.back
                        && now.saturating_duration_since(at) < BACK_WARN
                    {
                        h.warning = Some(if nx == 0 { "BACK TO THE START".to_owned() } else { format!("BACK TO CHECKPOINT {nx}") });
                    }
                }
            }
        } else if let Some(e) = s.ended.as_ref().filter(|e| now.saturating_duration_since(e.at) < RESULTS_CARD) {
            let rows = e
                .finishers
                .iter()
                .take(8)
                .map(|(id, p, ms)| RaceRow { place: *p, name: name_of(*id), detail: clock(*ms), me: *id == me, tone: u8::from(*p == 1) })
                .collect();
            h.card = Some(RaceCard {
                title: "RESULTS".into(),
                track: if e.track.is_empty() { "Race".into() } else { e.track.clone() },
                right: String::new(),
                rows,
                hint: e.reason.clone(),
                hint_tone: 0,
            });
        }
        (h.invite.is_some() || h.card.is_some() || h.panel.is_some() || h.big.is_some()).then_some(h)
    })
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

    fn ev(e: SessionEvent, t: Instant) -> Option<String> {
        on_event(&e, &name, t)
    }

    #[test]
    fn invite_lobby_ready_countdown_checkpoints_finish() {
        let _l = test_lock();
        let t = Instant::now();
        on_connected(1, false); // `available` is read by menu tests running alongside
        let _ = ev(SessionEvent::RaceInvite { race: 7, from: 2, secs: 30, kind: race_kind::LAPS, laps: 2, racers: 2, max: 16, track: "Dock".into() }, t);
        assert!(pending_answer(t));
        let card = hud(t, ("Y", "X"), &name).and_then(|h| h.invite).expect("card");
        assert_eq!((card.title.as_str(), card.line.as_str()), ("RACE INVITE", "P2 invites you to race"));
        assert_eq!(answer(true, t).as_deref(), Some("/race accept"));
        assert!(!pending_answer(t), "answered once");
        // A square track of 4 points, 2 laps: 8 checkpoints, the 4th point ... then point 0.
        let pts = vec![[0.0, 0.0, 0.0], [100.0, 0.0, 0.0], [100.0, 100.0, 0.0], [0.0, 100.0, 0.0]];
        let _ = ev(SessionEvent::RaceTrack { race: 7, part: 0, parts: 1, laps: 2, points: pts.clone() }, t);
        let _ = ev(SessionEvent::RaceGrid { race: 7, pos: [-10.0, 0.0, 0.0], heading: 90.0, kind: race_kind::LAPS, radius: 12.0 }, t);
        assert!(!with(|s| s.race.as_ref().is_some_and(|r| r.sent_to_grid)), "not yet on the way: not taken");
        let _ = ev(SessionEvent::RaceLobby { race: 7, secs: 40, players: vec![(1, race_status::ON_WAY), (2, race_status::READY)] }, t);
        assert!(with(|s| s.race.as_ref().is_some_and(|r| r.sent_to_grid)), "said yes and the spot is known: taken there");
        let _ = ev(SessionEvent::RaceGrid { race: 7, pos: [-10.0, 0.0, 0.0], heading: 90.0, kind: race_kind::LAPS, radius: 12.0 }, t);
        assert!(!ev(SessionEvent::RaceGrid { race: 7, pos: [-10.0, 0.0, 0.0], heading: 90.0, kind: race_kind::LAPS, radius: 12.0 }, t).is_some_and(|l| l.contains("taking us")), "once");
        assert_eq!(menu_view(t).race.map(|r| (r.track, r.stage)), Some(("Dock".into(), "Lobby")));
        // Far from the grid: nothing; at it but on foot: nothing; in a car there: ready.
        assert!(tick_local([500.0, 0.0, 0.0], true, t).0.is_empty());
        assert!(tick_local([-10.0, 5.0, 0.0], false, t).0.is_empty());
        assert_eq!(tick_local([-10.0, 5.0, 0.0], true, t).0, ["/race ready"]);
        assert!(tick_local([-10.0, 5.0, 0.0], true, t + Duration::from_millis(500)).0.is_empty(), "not again at once");
        let _ = ev(SessionEvent::RaceCountdown { race: 7, ms: 5000 }, t);
        assert!(hold_still(t + Duration::from_secs(4)) && !hold_still(t + Duration::from_secs(5)));
        let h = hud(t + Duration::from_millis(1200), ("Y", "X"), &name).unwrap();
        assert_eq!(h.big.unwrap().text, "4");
        // Before GO nothing is claimed, even at the checkpoint.
        assert!(tick_local([100.0, 0.0, 0.0], true, t + Duration::from_secs(4)).0.is_empty());
        let go = t + Duration::from_secs(5);
        assert_eq!(hud(go, ("Y", "X"), &name).unwrap().big.unwrap().text, "GO");
        assert_eq!(tick_local([105.0, 3.0, 2.0], true, go).0, ["/race cp 7 0"]);
        assert!(tick_local([105.0, 3.0, 2.0], true, go).0.is_empty(), "one claim until it is answered or old");
        assert!(tick_local([100.0, 0.0, 40.0], true, go + CLAIM_AGAIN).0.is_empty(), "too high above it");
        let _ = ev(SessionEvent::RaceProgress { race: 7, next: 1, ok: true }, go);
        assert_eq!(marker().map(|m| m.1), Some("2/8".into()));
        let _ = ev(SessionEvent::RaceStandings { race: 7, part: 0, parts: 1, rows: vec![(2, 1, 3), (1, 2, 1)] }, go);
        let p = hud(go + Duration::from_secs(2), ("Y", "X"), &name).unwrap().panel.unwrap();
        assert_eq!((p.place, p.progress.as_str(), p.rows.len()), (2, "LAP 1/2", 2));
        // Lap 2 starts after the 4th checkpoint.
        let _ = ev(SessionEvent::RaceProgress { race: 7, next: 4, ok: true }, go);
        assert_eq!(hud(go, ("Y", "X"), &name).unwrap().panel.unwrap().progress, "LAP 2/2");
        assert_eq!(marker().map(|m| m.0), Some(pts[1]), "lap 2 goes round again");
        let _ = ev(SessionEvent::RaceProgress { race: 7, next: 7, ok: true }, go);
        assert_eq!(marker().map(|m| m.1), Some("FINISH".into()));
        let _ = ev(SessionEvent::RaceFinish { race: 7, player: 1, place: 1, ms: 83_456 }, go + Duration::from_secs(84));
        let big = hud(go + Duration::from_secs(85), ("Y", "X"), &name).unwrap().big.unwrap();
        assert_eq!((big.text.as_str(), big.sub.as_str()), ("1ST", "Dock  ·  1:23.4"));
        assert!(marker().is_none(), "no pin after our finish");
        let _ = ev(SessionEvent::RaceEnd { race: 7, reason: "Everyone finished".into() }, go + Duration::from_secs(90));
        let card = hud(go + Duration::from_secs(91), ("Y", "X"), &name).unwrap().card.unwrap();
        assert_eq!((card.title.as_str(), card.rows.len(), card.hint.as_str()), ("RESULTS", 1, "Everyone finished"));
        assert!(menu_view(go).race.is_none());
        reset();
    }

    #[test]
    fn sprint_checkpoints_open_races_and_tracks() {
        let _l = test_lock();
        let t = Instant::now();
        on_connected(1, false); // `available` is read by menu tests running alongside
        // An open race is answered with the same keys; "not now" only drops it.
        let _ = ev(SessionEvent::RacePublic { race: 3, from: 2, racers: 1, max: 16, secs: 60, start: [0.0; 3], track: "Hill".into() }, t);
        assert!(pending_answer(t));
        assert_eq!(answer(false, t), None);
        assert!(!pending_answer(t));
        let _ = ev(SessionEvent::RacePublic { race: 3, from: 2, racers: 1, max: 16, secs: 60, start: [0.0; 3], track: "Hill".into() }, t);
        assert_eq!(answer(true, t).as_deref(), Some("/race join 3"));
        assert!(!pending_answer(t + Duration::from_secs(61)));
        // A sprint of 3 points: 2 checkpoints, the last is the finish.
        note_opening("Sprint", t);
        let _ = ev(SessionEvent::RaceTrack { race: 4, part: 1, parts: 2, laps: 0, points: vec![[200.0, 0.0, 0.0]] }, t);
        assert!(marker().is_none(), "half a track");
        let _ = ev(SessionEvent::RaceTrack { race: 4, part: 0, parts: 2, laps: 0, points: vec![[0.0; 3], [100.0, 0.0, 0.0]] }, t);
        assert!(menu_view(t).race.unwrap().organizer, "we opened it");
        let _ = ev(SessionEvent::RaceCountdown { race: 4, ms: 0 }, t);
        assert_eq!(marker().map(|m| m.1), Some("1/2".into()));
        let _ = ev(SessionEvent::RaceProgress { race: 4, next: 1, ok: true }, t);
        assert_eq!(marker(), Some(([200.0, 0.0, 0.0], "FINISH".into())));
        // Sent back: the teleport is asked for the last checkpoint passed.
        assert!(ev(SessionEvent::RaceBack { race: 4, next: 1 }, t).unwrap().contains("teleport asked"));
        assert_eq!(hud(t, ("Y", "X"), &name).unwrap().warning.as_deref(), Some("BACK TO CHECKPOINT 1"));
        // The track list in parts.
        let row = |n: &str| RaceTrackRow { name: n.into(), laps: 0, points: 3, best_ms: 0, best_by: String::new() };
        let _ = ev(SessionEvent::RaceTrackInfo { part: 1, parts: 2, track: Some(row("B")) }, t);
        assert!(menu_view(t).tracks.is_none());
        let _ = ev(SessionEvent::RaceTrackInfo { part: 0, parts: 2, track: Some(row("A")) }, t);
        assert_eq!(menu_view(t).tracks.map(|v| v.len()), Some(2));
        let _ = ev(SessionEvent::RaceTrackInfo { part: 0, parts: 0, track: None }, t);
        assert_eq!(menu_view(t).tracks, Some(Vec::new()));
        assert_eq!((clock(83_456), clock(600_000), ordinal(2), ordinal(11), ordinal(23)), ("1:23.4".into(), "10:00.0".into(), "2ND".into(), "11TH".into(), "23RD".into()));
        reset();
    }
}
