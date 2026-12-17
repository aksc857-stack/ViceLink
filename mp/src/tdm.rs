// SPDX-License-Identifier: GPL-3.0-or-later
//! Team Deathmatch, mod side (0.25.0). The server referees (see `mp-server/src/server/tdm.rs`);
//! this keeps what the player sees and what their game must do:
//! - the open match card (the 1v1 keys join or pass), the lobby card, then the trip to the map;
//! - a 3-2-1 held still, then GO; the chosen weapon set on every body, endless ammo;
//! - where you come back after a death ([`respawn_point`]): one of your team's spawn points (or a
//!   place you stood on your own side), scored by how far the enemies are, how many of them could
//!   see it, how many teammates are near, and never the last one twice;
//! - the score bar, the kill feed, callouts (lead changes, the last kills, the last minute), the
//!   held team board and the result with the best player;
//! - who may hurt whom ([`pvp_with`]): only the other team, never your own (the server drops
//!   those hits too); team colours on the map ([`blip_color`]), enemies hidden there unless the
//!   server shows them ([`blip_hidden`]).
//!
//! The state lives in one static: the network thread writes events, the game thread reads it.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use vicelink_mp_server::SessionEvent;
use vicelink_mp_server::session_events::{TdmSpot, inside_border, tdm_blips, tdm_point, tdm_team};

/// How long the open match card stays when the server gives no time.
const OPEN_CARD: Duration = Duration::from_secs(30);
/// "GO" shows this long after the 3-2-1.
pub const GO_FLASH: Duration = Duration::from_millis(900);
pub const END_CARD: Duration = Duration::from_secs(9);
pub const CALLOUT: Duration = Duration::from_millis(2200);
/// The score bar comes down over this.
const BAR_IN: Duration = Duration::from_millis(500);
/// Outside the area this long: back to a spawn point.
pub const LEAVE_GRACE: Duration = Duration::from_secs(8);
/// An enemy's map blip stays this long after they last fired (blips "shooting").
const SHOT_BLIP: Duration = Duration::from_secs(3);
const SPOT_EVERY: Duration = Duration::from_secs(1);
const SPOT_MIN_GAP_M: f32 = 4.0;
const MAX_SPOTS: usize = 48;
/// Spawn scoring: never this close to an enemy if any other choice exists.
const ENEMY_TOO_CLOSE_M: f32 = 20.0;
/// An enemy this close could see the point.
const ENEMY_SIGHT_M: f32 = 60.0;
const MATE_NEAR_M: f32 = 40.0;

#[derive(Clone, Debug, PartialEq)]
pub struct OpenMatch {
    pub id: u32,
    pub from: String,
    pub kills: u16,
    pub minutes: u16,
    pub players: u8,
    pub max: u8,
    pub map: String,
    pub at: Instant,
    pub ttl: Duration,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Lobby,
    /// On the way to the map.
    Gather,
    Countdown,
    Fight,
}

#[derive(Clone, Debug)]
pub struct Feed {
    pub killer: u16,
    pub victim: u16,
    pub at: Instant,
}

#[derive(Clone, Debug)]
struct Match {
    id: u32,
    stage: Stage,
    team: u8,
    map: String,
    center: [f32; 3],
    radius: f32,
    respawn: Duration,
    blips: u8,
    kills: u16,
    minutes: u16,
    /// Spawns by [`tdm_point`] kind: team A, team B, either team.
    points: [Vec<TdmSpot>; 3],
    /// Corners round the area (3 and more), or none: then the area is the circle.
    border: Vec<[f32; 3]>,
    /// The border's posts as the camera saw them last frame.
    fence: Vec<vicelink_mp_ui::FencePost>,
    score: [u16; 2],
    secs_left: u32,
    score_at: Instant,
    /// Everyone in the match and their team.
    teams: HashMap<u16, u8>,
    ready: HashMap<u16, bool>,
    /// `(player, team, kills, deaths)`, best first.
    board: Vec<(u16, u8, u16, u16)>,
    lobby_secs: u16,
    lobby_at: Instant,
    countdown_until: Option<Instant>,
    go_at: Option<Instant>,
    bar_at: Option<Instant>,
    /// Waiting for our team's points to travel to the map.
    travel_pending: bool,
    last_spawn: Option<[f32; 3]>,
    spots: Vec<[f32; 3]>,
    last_spot: Option<Instant>,
    outside_since: Option<Instant>,
    outside_secs: Option<u8>,
    sent_back: bool,
    feed: Vec<Feed>,
    callout: Option<(String, u8, Instant)>,
    said_last_minute: bool,
    said_close: bool,
    /// Enemies who fired lately (for the map blips).
    shots: HashMap<u16, Instant>,
}

#[derive(Clone, Debug)]
pub struct Ended {
    pub winner: u8,
    pub my_team: u8,
    pub a: u16,
    pub b: u16,
    pub mvp: u16,
    pub reason: String,
    pub board: Vec<(u16, u8, u16, u16)>,
    pub map: String,
    pub at: Instant,
}

#[derive(Default)]
struct State {
    local_id: u16,
    available: bool,
    open: Option<OpenMatch>,
    m: Option<Match>,
    ended: Option<Ended>,
    /// Weapon sets of the open match (they come before the lobby) and our pick.
    loadouts: Vec<(String, Vec<u32>)>,
    pick: usize,
    /// Parts being put together: lobby rows, board rows.
    lobby_parts: Vec<(u16, u8, bool)>,
    board_parts: Vec<(u16, u8, u16, u16)>,
    /// Where we stood before the trip to the map, and when to go back there after the match.
    home: Option<[f32; 3]>,
    go_home: Option<([f32; 3], Instant)>,
}

/// After the result, this long before the trip back to where we stood (the card shows first).
pub const HOME_AFTER: Duration = Duration::from_secs(3);

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(State::default))
}

/// Inside the border when the map has one, else inside the circle.
fn in_area(m: &Match, p: [f32; 3]) -> bool {
    if m.border.len() >= 3 {
        let poly: Vec<[f32; 2]> = m.border.iter().map(|c| [c[0], c[1]]).collect();
        inside_border(&poly, [p[0], p[1]])
    } else {
        dist2d(p, m.center) <= m.radius
    }
}

/// Posts every this many metres along the border; at most this many drawn.
const FENCE_STEP_M: f32 = 3.0;
const FENCE_MAX: usize = 240;
/// A post stands this high (from a little under the ground).
const FENCE_HIGH_M: f32 = 2.6;

/// The border's posts near the camera, for this frame's HUD (none without a border or before
/// the 3-2-1). Each post's foot is at its corners' height between them.
pub fn update_fence(cam: &vicelink_game::camera::CameraFrame) {
    with(|s| {
        let Some(m) = s.m.as_mut() else { return };
        m.fence.clear();
        if !matches!(m.stage, Stage::Countdown | Stage::Fight) || m.border.len() < 3 {
            return;
        }
        let seen = vicelink_mp_ui::tdm_fence_seen_m();
        let n = m.border.len();
        let mut posts = Vec::new();
        for i in 0..n {
            let (a, b) = (m.border[i], m.border[(i + 1) % n]);
            let len = dist2d(a, b);
            let steps = (len / FENCE_STEP_M).ceil().max(1.0) as usize;
            for k in 0..steps {
                let f = k as f32 / steps as f32;
                let q = [a[0] + (b[0] - a[0]) * f, a[1] + (b[1] - a[1]) * f, a[2] + (b[2] - a[2]) * f];
                if dist2d(q, cam.pos) > seen {
                    continue;
                }
                let (Some(foot), Some(top)) = (project_loose([q[0], q[1], q[2] - 0.4], cam), project_loose([q[0], q[1], q[2] + FENCE_HIGH_M], cam)) else { continue };
                let d = dist2d(q, cam.pos);
                posts.push((d, vicelink_mp_ui::FencePost { x_by_aspect: (foot.0 * 1000.0) as i32, top_ndc: (top.1 * 1000.0) as i32, foot_ndc: (foot.1 * 1000.0) as i32, dist_mm: (d * 1000.0) as i32 }));
            }
        }
        // Far ones first so near ones draw over them; the nearest are kept when there are many.
        posts.sort_by(|x, y| x.0.total_cmp(&y.0));
        posts.truncate(FENCE_MAX);
        m.fence = posts.into_iter().rev().map(|p| p.1).collect();
    });
}

/// Like the name tags' projection, without the screen's edges (a post may reach past them):
/// `(x_by_aspect, ndc_y)`, or `None` behind the camera.
fn project_loose(p: [f32; 3], cam: &vicelink_game::camera::CameraFrame) -> Option<(f32, f32)> {
    let d = [p[0] - cam.pos[0], p[1] - cam.pos[1], p[2] - cam.pos[2]];
    let dot = |v: [f32; 3]| d[0] * v[0] + d[1] * v[1] + d[2] * v[2];
    let depth = dot(cam.forward);
    if !depth.is_finite() || depth <= 0.3 {
        return None;
    }
    let t = (cam.vfov_deg.clamp(20.0, 120.0).to_radians() * 0.5).tan().max(0.05) * depth;
    let (x, y) = (dot(cam.right) / t, dot(cam.up) / t);
    (x.is_finite() && y.is_finite() && x.abs() < 20.0 && y.abs() < 20.0).then_some((x, y))
}

fn dist2d(a: [f32; 3], b: [f32; 3]) -> f32 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

fn team_name(t: u8) -> &'static str {
    if t == tdm_team::A { "pink" } else { "cyan" }
}

pub fn reset() {
    with(|s| *s = State::default());
}

/// A new session: our id, and whether its server runs matches (`caps::TDM` negotiated).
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

/// What the network side must do after a match event.
#[derive(Debug, PartialEq)]
pub enum Feedback {
    None,
    /// A match opened: the chime.
    Opened,
    /// The map is on its way: travel there (a spawn point of our team, the map's name).
    Travel([f32; 3], String),
    /// The 3-2-1 started.
    Countdown,
    /// The match ended for us: won, lost or level.
    Ended { won: bool, draw: bool },
    /// Out of the match: why.
    Left(String),
    /// A line for the log.
    Log(String),
}

/// A `$VLMP:M*` session event. `name_of` gives a player's name.
pub fn on_event(ev: &SessionEvent, name_of: &dyn Fn(u16) -> String, now: Instant) -> Feedback {
    with(|s| {
        let me = s.local_id;
        match ev {
            SessionEvent::TdmOpen { id, from, secs, kills, minutes, players, max, map } => {
                if s.m.is_some() || *from == me {
                    return Feedback::None;
                }
                s.open = Some(OpenMatch {
                    id: *id,
                    from: name_of(*from),
                    kills: *kills,
                    minutes: *minutes,
                    players: *players,
                    max: *max,
                    map: map.clone(),
                    at: now,
                    ttl: if *secs == 0 { OPEN_CARD } else { Duration::from_secs(u64::from(*secs).min(120)) },
                });
                Feedback::Opened
            }
            SessionEvent::TdmLoadout { part, name, weapons, .. } => {
                if *part == 0 {
                    s.loadouts.clear();
                }
                s.loadouts.push((name.clone(), weapons.clone()));
                if s.pick >= s.loadouts.len() {
                    s.pick = 0;
                }
                Feedback::None
            }
            SessionEvent::TdmLobby { id, secs, part, parts, players } => {
                if *part == 0 {
                    s.lobby_parts.clear();
                }
                s.lobby_parts.extend(players.iter().copied());
                if part + 1 < *parts {
                    return Feedback::None;
                }
                let rows = std::mem::take(&mut s.lobby_parts);
                let Some(&(_, team, _)) = rows.iter().find(|r| r.0 == me) else { return Feedback::None };
                s.open = None;
                s.ended = None;
                let m = s.m.get_or_insert_with(|| new_match(*id, team, now));
                if m.id != *id {
                    *m = new_match(*id, team, now);
                }
                m.team = team;
                m.teams = rows.iter().map(|r| (r.0, r.1)).collect();
                m.ready = rows.iter().map(|r| (r.0, r.2)).collect();
                m.lobby_secs = *secs;
                m.lobby_at = now;
                Feedback::None
            }
            SessionEvent::TdmSetup { id, team, center, radius, respawn_ms, blips, kills, minutes, map } => {
                s.open = None;
                s.ended = None;
                let m = s.m.get_or_insert_with(|| new_match(*id, *team, now));
                if m.id != *id {
                    *m = new_match(*id, *team, now);
                }
                m.team = *team;
                m.stage = Stage::Gather;
                m.center = *center;
                m.radius = *radius;
                m.respawn = Duration::from_millis(u64::from(*respawn_ms).clamp(2000, 20_000));
                m.blips = *blips;
                m.kills = *kills;
                m.minutes = *minutes;
                m.map = map.clone();
                m.points = [Vec::new(), Vec::new(), Vec::new()];
                m.border.clear();
                m.travel_pending = true;
                Feedback::Log(format!("[tdm] match {id} on {map}: we are on the {} team; respawn {respawn_ms} ms", team_name(*team)))
            }
            SessionEvent::TdmPoints { id, team, part, points, parts } => {
                let Some(m) = s.m.as_mut().filter(|m| m.id == *id) else { return Feedback::None };
                if *team == tdm_point::EDGE {
                    if *part == 0 {
                        m.border.clear();
                    }
                    m.border.extend(points.iter().map(|s| s.0));
                    return Feedback::None;
                }
                let t = usize::from((*team).min(tdm_point::FREE));
                if *part == 0 {
                    m.points[t].clear();
                }
                m.points[t].extend(points.iter().copied());
                if *team == m.team && part + 1 == *parts && m.travel_pending {
                    m.travel_pending = false;
                    let ours: Vec<[f32; 3]> = m.points[t].iter().map(|s| s.0).collect();
                    let pick = pick_point(&ours, &[], &[], None, now_pick(now));
                    if let Some(p) = pick {
                        m.last_spawn = Some(p);
                        return Feedback::Travel(p, m.map.clone());
                    }
                }
                Feedback::None
            }
            SessionEvent::TdmCountdown { id, ms } => {
                let Some(m) = s.m.as_mut().filter(|m| m.id == *id) else { return Feedback::None };
                m.stage = Stage::Countdown;
                m.countdown_until = Some(now + Duration::from_millis(u64::from(*ms).min(10_000)));
                m.bar_at.get_or_insert(now);
                Feedback::Countdown
            }
            SessionEvent::TdmScore { id, a, b, secs_left } => {
                let Some(m) = s.m.as_mut().filter(|m| m.id == *id) else { return Feedback::None };
                if m.stage != Stage::Fight && m.countdown_until.is_none_or(|t| now >= t) {
                    m.stage = Stage::Fight;
                    m.go_at = Some(now);
                    m.bar_at.get_or_insert(now);
                }
                let (mine, theirs) = (usize::from(m.team.min(1)), usize::from(1 - m.team.min(1)));
                let led = m.score[mine].cmp(&m.score[theirs]);
                let new = [*a, *b];
                let leads = new[mine].cmp(&new[theirs]);
                if new != m.score && m.stage == Stage::Fight {
                    use std::cmp::Ordering::{Greater, Less};
                    let close = m.kills.saturating_sub(new[0].max(new[1]));
                    if led != Greater && leads == Greater {
                        m.callout = Some(("YOUR TEAM TAKES THE LEAD".into(), 2, now));
                    } else if led != Less && leads == Less {
                        m.callout = Some(("THE ENEMY TAKES THE LEAD".into(), 3, now));
                    } else if close <= 5 && !m.said_close {
                        m.said_close = true;
                        m.callout = Some((format!("{close} KILLS TO WIN"), 0, now));
                    }
                }
                m.score = new;
                m.secs_left = *secs_left;
                m.score_at = now;
                Feedback::None
            }
            SessionEvent::TdmBoard { id, part, parts, rows } => {
                if *part == 0 {
                    s.board_parts.clear();
                }
                s.board_parts.extend(rows.iter().copied());
                if part + 1 < *parts {
                    return Feedback::None;
                }
                let rows = std::mem::take(&mut s.board_parts);
                if let Some(m) = s.m.as_mut().filter(|m| m.id == *id) {
                    for r in &rows {
                        m.teams.insert(r.0, r.1);
                    }
                    m.teams.retain(|p, _| rows.iter().any(|r| r.0 == *p));
                    if let Some(t) = m.teams.get(&me) {
                        m.team = *t;
                    }
                    m.board = rows;
                } else if let Some(e) = s.ended.as_mut() {
                    e.board = rows;
                }
                Feedback::None
            }
            SessionEvent::TdmTeam { id, player, team } => {
                let Some(m) = s.m.as_mut().filter(|m| m.id == *id) else { return Feedback::None };
                m.teams.insert(*player, *team);
                if *player == me && m.team != *team {
                    m.team = *team;
                    m.last_spawn = None;
                    if m.stage != Stage::Lobby {
                        m.callout = Some(("YOU SWITCHED TEAMS".into(), 0, now));
                    }
                    return Feedback::Log(format!("[tdm] we are on the {} team now", team_name(*team)));
                }
                Feedback::None
            }
            SessionEvent::TdmEnd { id, winner, a, b, mvp, reason } => {
                let Some(m) = s.m.take().filter(|m| m.id == *id) else { return Feedback::None };
                if m.stage != Stage::Lobby {
                    s.go_home = s.home.map(|h| (h, now + HOME_AFTER));
                }
                let my_team = m.team;
                let draw = *winner == tdm_team::DRAW;
                let won = *winner == my_team;
                s.ended = Some(Ended {
                    winner: *winner,
                    my_team,
                    a: *a,
                    b: *b,
                    mvp: *mvp,
                    reason: reason.clone(),
                    board: m.board,
                    map: m.map,
                    at: now,
                });
                if *winner == tdm_team::NONE {
                    return Feedback::Left(reason.clone());
                }
                Feedback::Ended { won, draw }
            }
            SessionEvent::TdmLeft { id, reason } => {
                if let Some(m) = s.m.take_if(|m| m.id == *id)
                    && m.stage != Stage::Lobby
                {
                    s.go_home = s.home.map(|h| (h, now));
                }
                s.open = None;
                Feedback::Left(reason.clone())
            }
            _ => Feedback::None,
        }
    })
}

fn new_match(id: u32, team: u8, now: Instant) -> Match {
    Match {
        id,
        stage: Stage::Lobby,
        team,
        map: String::new(),
        center: [0.0; 3],
        radius: 0.0,
        respawn: Duration::from_secs(5),
        blips: tdm_blips::SHOOTING,
        kills: 50,
        minutes: 10,
        points: [Vec::new(), Vec::new(), Vec::new()],
        border: Vec::new(),
        fence: Vec::new(),
        score: [0, 0],
        secs_left: 0,
        score_at: now,
        teams: HashMap::new(),
        ready: HashMap::new(),
        board: Vec::new(),
        lobby_secs: 0,
        lobby_at: now,
        countdown_until: None,
        go_at: None,
        bar_at: None,
        travel_pending: false,
        last_spawn: None,
        spots: Vec::new(),
        last_spot: None,
        outside_since: None,
        outside_secs: None,
        sent_back: false,
        feed: Vec::new(),
        callout: None,
        said_last_minute: false,
        said_close: false,
        shots: HashMap::new(),
    }
}

/// A number 0..1 from the clock, for picking among equally good points.
fn now_pick(now: Instant) -> f32 {
    use std::sync::OnceLock;
    static T0: OnceLock<Instant> = OnceLock::new();
    let t = now.saturating_duration_since(*T0.get_or_init(Instant::now)).as_millis();
    (t % 997) as f32 / 997.0
}

/// How good spawn point `p` is: far from enemies (never next to one), seen by few of them, near
/// teammates, not where we came back last time.
pub fn score_point(p: [f32; 3], enemies: &[[f32; 3]], mates: &[[f32; 3]], last: Option<[f32; 3]>) -> f32 {
    let nearest = enemies.iter().map(|e| dist2d(p, *e)).fold(f32::MAX, f32::min);
    let mut s = if enemies.is_empty() { 150.0 } else { nearest.min(150.0) };
    if nearest < ENEMY_TOO_CLOSE_M {
        s -= 1000.0;
    }
    s -= 25.0 * enemies.iter().filter(|e| dist2d(p, **e) < ENEMY_SIGHT_M).count() as f32;
    s += 20.0 * mates.iter().filter(|m| dist2d(p, **m) < MATE_NEAR_M).count().min(3) as f32;
    if last.is_some_and(|l| dist2d(p, l) < 5.0) {
        s -= 60.0;
    }
    s
}

/// The best of `points` by [`score_point`]; among those within 15 of the best, `pick` (0..1) chooses.
pub fn pick_point(points: &[[f32; 3]], enemies: &[[f32; 3]], mates: &[[f32; 3]], last: Option<[f32; 3]>, pick: f32) -> Option<[f32; 3]> {
    let scored: Vec<([f32; 3], f32)> = points.iter().map(|p| (*p, score_point(*p, enemies, mates, last))).collect();
    let best = scored.iter().map(|s| s.1).fold(f32::MIN, f32::max);
    let good: Vec<[f32; 3]> = scored.iter().filter(|s| s.1 >= best - 15.0).map(|s| s.0).collect();
    (!good.is_empty()).then(|| good[((pick * good.len() as f32) as usize).min(good.len() - 1)])
}

/// Where to come back after a death in a match, and which way to face (degrees, towards the
/// middle of the area). `positions`: every other player's position we know.
pub fn respawn_point(positions: &HashMap<u16, [f32; 3]>, now: Instant) -> Option<([f32; 3], f32)> {
    with(|s| {
        let m = s.m.as_mut().filter(|m| m.stage != Stage::Lobby)?;
        let me = s.local_id;
        let mine = usize::from(m.team.min(1));
        let (mut enemies, mut mates) = (Vec::new(), Vec::new());
        for (id, p) in positions {
            match m.teams.get(id) {
                Some(t) if *id != me && *t == m.team => mates.push(*p),
                Some(_) if *id != me => enemies.push(*p),
                _ => {}
            }
        }
        // The team's spawns, the spawns for either team, and places we stood on our own half
        // (nearer our base than theirs).
        let set: Vec<TdmSpot> = m.points[mine].iter().chain(&m.points[usize::from(tdm_point::FREE)]).copied().collect();
        let mut candidates: Vec<[f32; 3]> = set.iter().map(|s| s.0).collect();
        let (ours, theirs) = (m.points[mine].first().map(|s| s.0), m.points[1 - mine].first().map(|s| s.0));
        if let (Some(o), Some(t)) = (ours, theirs) {
            candidates.extend(m.spots.iter().copied().filter(|p| dist2d(*p, o) < dist2d(*p, t)));
        }
        let p = pick_point(&candidates, &enemies, &mates, m.last_spawn, now_pick(now))?;
        m.last_spawn = Some(p);
        // The way its maker faced when saving it; else towards the middle.
        let saved = set.iter().find(|s| s.0 == p).map(|s| s.1).filter(|h| *h >= 0.0);
        let c = m.center;
        let face = saved.unwrap_or_else(|| (-(c[0] - p[0])).atan2(c[1] - p[1]).to_degrees());
        Some((p, face))
    })
}

/// How long the death screen waits before we come back, while in a match.
pub fn respawn_wait() -> Option<Duration> {
    with(|s| s.m.as_ref().filter(|m| m.stage != Stage::Lobby).map(|m| m.respawn))
}

/// In a match past the lobby (the character module, the sky camera and the menu ask).
pub fn playing() -> bool {
    with(|s| s.m.as_ref().is_some_and(|m| m.stage != Stage::Lobby))
}

/// In a match, lobby included.
pub fn joined() -> bool {
    with(|s| s.m.is_some())
}

/// Held still during the 3-2-1.
pub fn frozen(now: Instant) -> bool {
    with(|s| s.m.as_ref().is_some_and(|m| m.stage == Stage::Countdown && m.countdown_until.is_some_and(|t| now < t)))
}

/// The chosen weapon set while in a match past the lobby.
pub fn wants_loadout() -> Option<Vec<u32>> {
    with(|s| {
        s.m.as_ref().filter(|m| m.stage != Stage::Lobby)?;
        Some(s.loadouts.get(s.pick).map_or_else(Vec::new, |l| l.1.clone()))
    })
}

/// The weapon sets and which one is picked.
pub fn loadouts() -> (Vec<String>, usize) {
    with(|s| (s.loadouts.iter().map(|l| l.0.clone()).collect(), s.pick))
}

/// Picks set `i` (used from the next time we come back).
pub fn pick_loadout(i: usize) -> bool {
    with(|s| {
        let ok = i < s.loadouts.len();
        if ok {
            s.pick = i;
        }
        ok
    })
}

/// `None`: we are not fighting in a match (other rules). Else whether hits between us and
/// `player` count: only the other team, once the fight is on.
pub fn pvp_with(player: u16) -> Option<bool> {
    with(|s| {
        let m = s.m.as_ref().filter(|m| m.stage != Stage::Lobby)?;
        Some(m.stage == Stage::Fight && m.teams.get(&player).is_some_and(|t| *t != m.team))
    })
}

/// Whether anyone can hurt us now because of a match.
pub fn any_pvp() -> bool {
    with(|s| s.m.as_ref().is_some_and(|m| m.stage == Stage::Fight))
}

/// A teammate (drawn like a friend on the name tag).
pub fn is_mate(player: u16) -> bool {
    with(|s| s.m.as_ref().is_some_and(|m| m.stage != Stage::Lobby && m.teams.get(&player) == Some(&m.team)))
}

/// An enemy in our match.
pub fn is_enemy(player: u16) -> bool {
    with(|s| s.m.as_ref().is_some_and(|m| m.stage != Stage::Lobby && m.teams.get(&player).is_some_and(|t| *t != m.team)))
}

/// Map blip colour for `player` in a match: blue for a teammate, red for an enemy.
pub fn blip_color(player: u16) -> Option<u32> {
    with(|s| {
        let m = s.m.as_ref().filter(|m| m.stage != Stage::Lobby)?;
        let t = m.teams.get(&player)?;
        Some(if *t == m.team { 0x20D8_288E } else { 0x333F_C632 })
    })
}

/// Whether `player`'s map blip stays off (an enemy the server's rule does not show now).
pub fn blip_hidden(player: u16, now: Instant) -> bool {
    with(|s| {
        let Some(m) = s.m.as_ref().filter(|m| m.stage != Stage::Lobby) else { return false };
        if !m.teams.get(&player).is_some_and(|t| *t != m.team) {
            return false;
        }
        match m.blips {
            tdm_blips::ALWAYS => false,
            tdm_blips::SHOOTING => !m.shots.get(&player).is_some_and(|t| now.saturating_duration_since(*t) < SHOT_BLIP),
            _ => true,
        }
    })
}

/// An enemy fired (their state says shooting): their blip shows for a moment.
pub fn on_shot(player: u16, now: Instant) {
    with(|s| {
        if let Some(m) = s.m.as_mut()
            && m.teams.get(&player).is_some_and(|t| *t != m.team)
        {
            m.shots.insert(player, now);
        }
    });
}

/// Someone in the match died (`killer` 0 = nobody): the feed, and a callout when it was us.
pub fn on_death(victim: u16, killer: u16, now: Instant) {
    with(|s| {
        let me = s.local_id;
        let Some(m) = s.m.as_mut().filter(|m| m.stage == Stage::Fight) else { return };
        if !m.teams.contains_key(&victim) {
            return;
        }
        // The same death heard twice (our own and the server's echo) counts once.
        if m.feed.iter().any(|f| f.victim == victim && now.saturating_duration_since(f.at) < Duration::from_secs(2)) {
            return;
        }
        let killer = if m.teams.get(&killer).is_some_and(|t| Some(t) != m.teams.get(&victim)) { killer } else { 0 };
        m.feed.insert(0, Feed { killer, victim, at: now });
        m.feed.truncate(8);
        if killer == me && me != 0 {
            m.callout = Some(("ENEMY DOWN".into(), 2, now));
        }
    });
}

/// We died (`killer` 0 = nobody).
pub fn on_local_death(killer: u16, now: Instant) {
    let me = with(|s| s.local_id);
    if me != 0 {
        on_death(me, killer, now);
    }
}

/// What the area check decided this frame.
#[derive(Debug, PartialEq)]
pub enum Area {
    Inside,
    /// Seconds left to get back.
    Outside(u8),
    /// Out too long: go back here (a spawn point of ours).
    SendBack([f32; 3]),
}

/// Our position this frame. Records places we stood on foot inside the area (later spawn
/// choices), and counts down while we are outside it.
/// Our position every frame outside a match: kept as the place to come back to; after a match,
/// that place once it is time to go back.
pub fn home_tick(pos: [f32; 3], now: Instant) -> Option<[f32; 3]> {
    with(|s| {
        if s.m.as_ref().is_some_and(|m| m.stage != Stage::Lobby) {
            return None;
        }
        if let Some((h, at)) = s.go_home {
            if now < at {
                return None;
            }
            s.go_home = None;
            return Some(h);
        }
        s.home = Some(pos);
        None
    })
}

pub fn tick_local(pos: [f32; 3], in_vehicle: bool, now: Instant) -> Option<Area> {
    with(|s| {
        let m = s.m.as_mut().filter(|m| matches!(m.stage, Stage::Countdown | Stage::Fight) && (m.radius > 0.0 || m.border.len() >= 3))?;
        let inside = in_area(m, pos);
        if inside
            && !in_vehicle
            && m.last_spot.is_none_or(|t| now.saturating_duration_since(t) >= SPOT_EVERY)
            && m.spots.iter().all(|p| dist2d(*p, pos) >= SPOT_MIN_GAP_M)
        {
            m.last_spot = Some(now);
            if m.spots.len() >= MAX_SPOTS {
                m.spots.remove(0);
            }
            m.spots.push(pos);
        }
        if inside {
            m.outside_since = None;
            m.outside_secs = None;
            m.sent_back = false;
            return Some(Area::Inside);
        }
        let since = *m.outside_since.get_or_insert(now);
        let gone = now.saturating_duration_since(since);
        if gone < LEAVE_GRACE {
            let n = (LEAVE_GRACE - gone).as_secs_f32().ceil() as u8;
            m.outside_secs = Some(n);
            return Some(Area::Outside(n));
        }
        if m.sent_back {
            return Some(Area::Outside(0));
        }
        m.sent_back = true;
        m.outside_secs = None;
        let back = m.points[usize::from(m.team.min(1))].first().map_or(m.center, |s| s.0);
        Some(Area::SendBack(back))
    })
}

/// Answers the open match card with the 1v1 keys: the command to send (join), or `None` (pass).
pub fn answer(accept: bool, has_character: bool, now: Instant) -> Result<Option<String>, &'static str> {
    with(|s| {
        if accept && !has_character {
            return Err("Choose a character (Profile) to play a match");
        }
        let o = live_open(s, now).ok_or("No match is open")?;
        s.open = None;
        Ok(accept.then(|| {
            let _ = o;
            "/tdm join".to_owned()
        }))
    })
}

fn live_open(s: &mut State, now: Instant) -> Option<OpenMatch> {
    if s.open.as_ref().is_some_and(|o| now.saturating_duration_since(o.at) >= o.ttl) {
        s.open = None;
    }
    s.open.clone()
}

pub fn pending_answer(now: Instant) -> bool {
    with(|s| live_open(s, now).is_some())
}

/// The open match (for the menu).
pub fn open_match(now: Instant) -> Option<OpenMatch> {
    with(|s| live_open(s, now))
}

/// Whether the HUD must keep redrawing.
pub fn animating(now: Instant) -> bool {
    with(|s| s.m.is_some() || live_open(s, now).is_some() || s.ended.as_ref().is_some_and(|e| now.saturating_duration_since(e.at) < END_CARD))
}

/// Per-frame callouts that come from the clock (the last minute).
fn clock_callouts(m: &mut Match, now: Instant) {
    let left = m.secs_left.saturating_sub(now.saturating_duration_since(m.score_at).as_secs() as u32);
    if m.stage == Stage::Fight && left <= 60 && left > 0 && !m.said_last_minute && m.minutes > 1 {
        m.said_last_minute = true;
        m.callout = Some(("ONE MINUTE LEFT".into(), 3, now));
    }
}

fn tone(n: u8) -> vicelink_mp_ui::DuelTone {
    use vicelink_mp_ui::DuelTone;
    match n {
        1 => DuelTone::Cyan,
        2 => DuelTone::Good,
        3 => DuelTone::Bad,
        _ => DuelTone::Pink,
    }
}

fn board_card(title: &str, map: &str, right: String, board: &[(u16, u8, u16, u16)], me: u16, mine: u8, name_of: &dyn Fn(u16) -> String) -> vicelink_mp_ui::RaceCard {
    use vicelink_mp_ui::{RaceCard, RaceRow};
    let mut rows = Vec::new();
    // Your team first, in blue; the enemy under it, in red.
    let theirs = if mine == tdm_team::A { tdm_team::B } else { tdm_team::A };
    for team in [mine, theirs] {
        for (i, r) in board.iter().filter(|r| r.1 == team).take(8).enumerate() {
            rows.push(RaceRow {
                place: (i + 1) as u8,
                name: name_of(r.0),
                detail: format!("{} / {}", r.2, r.3),
                me: r.0 == me,
                tone: if team == mine { 4 } else { 5 },
            });
        }
    }
    RaceCard { title: title.into(), track: map.into(), right, rows, hint: "Kills / deaths".into(), hint_tone: 0 }
}

/// What the HUD shows (`keys`: accept / decline key names; `held`: the scoreboard key).
pub fn hud(now: Instant, keys: (&str, &str), held: bool, name_of: &dyn Fn(u16) -> String) -> Option<vicelink_mp_ui::TdmHud> {
    use vicelink_mp_ui::{DuelBig, DuelTone, RaceCard, RaceInviteCard, RaceRow, TdmFeedRow, TdmHud, TdmScoreBar};
    with(|s| {
        let me = s.local_id;
        let mut h = TdmHud::default();
        if let Some(o) = live_open(s, now) {
            let left = o.ttl.saturating_sub(now.saturating_duration_since(o.at));
            h.common.invite = Some(RaceInviteCard {
                title: "TEAM DEATHMATCH".into(),
                line: format!("{} opened a match", o.from),
                sub: format!("{}  ·  first to {} kills  ·  {} min", o.map, o.kills, o.minutes),
                accept_key: keys.0.to_owned(),
                decline_key: keys.1.to_owned(),
                accept_label: "Join".into(),
                left_permille: (left.as_secs_f32() / o.ttl.as_secs_f32() * 1000.0) as u16,
                seconds_left: left.as_secs_f32().ceil() as u16,
            });
        }
        let picked = s.loadouts.get(s.pick).map(|l| l.0.clone());
        if let Some(m) = s.m.as_mut() {
            clock_callouts(m, now);
            match m.stage {
                Stage::Lobby => {
                    let left = u64::from(m.lobby_secs).saturating_sub(now.saturating_duration_since(m.lobby_at).as_secs());
                    let mut rows = Vec::new();
                    let theirs = if m.team == tdm_team::A { tdm_team::B } else { tdm_team::A };
                    for team in [m.team, theirs] {
                        for (id, _) in m.teams.iter().filter(|(_, t)| **t == team) {
                            let ready = m.ready.get(id).copied().unwrap_or(false);
                            rows.push(RaceRow {
                                place: 0,
                                name: name_of(*id),
                                detail: if ready { "ready".into() } else { String::new() },
                                me: *id == me,
                                tone: if team == m.team { 4 } else { 5 },
                            });
                        }
                    }
                    h.common.card = Some(RaceCard {
                        title: "TEAM DEATHMATCH".into(),
                        track: "Your team in blue, the enemy in red".into(),
                        right: format!("{}:{:02}", left / 60, left % 60),
                        rows,
                        hint: picked.map_or_else(|| "Waiting for players".into(), |p| format!("Weapons: {p}")),
                        hint_tone: 0,
                    });
                }
                Stage::Gather => {
                    h.common.big = Some(DuelBig { text: "GET READY".into(), sub: String::new(), tone: tone(m.team), phase_permille: 0 });
                }
                Stage::Countdown | Stage::Fight => {
                    let left = m.secs_left.saturating_sub(now.saturating_duration_since(m.score_at).as_secs() as u32);
                    let enter = m.bar_at.map_or(0, |t| (now.saturating_duration_since(t).as_secs_f32() / BAR_IN.as_secs_f32() * 1000.0).min(1000.0) as u16);
                    h.score = Some(TdmScoreBar {
                        my_team: m.team,
                        a: m.score[0],
                        b: m.score[1],
                        kills: m.kills,
                        secs_left: if m.stage == Stage::Fight { left } else { u32::from(m.minutes) * 60 },
                        enter,
                    });
                    if let Some(until) = m.countdown_until.filter(|t| now < *t) {
                        let ms = until.saturating_duration_since(now).as_millis() as u64;
                        let n = ms.div_ceil(1000).max(1);
                        let phase = 1.0 - (ms % 1000) as f32 / 1000.0;
                        h.common.big = Some(DuelBig { text: n.to_string(), sub: String::new(), tone: DuelTone::Pink, phase_permille: (phase * 1000.0) as u16 });
                    } else if let Some(go) = m.go_at.filter(|t| now.saturating_duration_since(*t) < GO_FLASH) {
                        let p = now.saturating_duration_since(go).as_secs_f32() / GO_FLASH.as_secs_f32();
                        h.common.big = Some(DuelBig { text: "GO".into(), sub: String::new(), tone: DuelTone::Cyan, phase_permille: (p * 1000.0) as u16 });
                    }
                    h.fence = m.fence.clone();
                    h.outside_ms = m.outside_since.map(|t| now.saturating_duration_since(t).as_millis().min(u128::from(u32::MAX)) as u32);
                    if let Some(n) = m.outside_secs {
                        h.common.warning = Some(format!("BACK TO THE FIGHT  {n}"));
                    }
                    h.callout = match &m.callout {
                        Some((text, t, at)) if now.saturating_duration_since(*at) < CALLOUT => {
                            let p = (now.saturating_duration_since(*at).as_secs_f32() / CALLOUT.as_secs_f32() * 1000.0) as u16;
                            Some((text.clone(), tone(*t), p.max(1)))
                        }
                        _ => None,
                    };
                    h.feed = m
                        .feed
                        .iter()
                        .map(|f| TdmFeedRow {
                            killer: if f.killer == 0 { String::new() } else { name_of(f.killer) },
                            killer_team: m.teams.get(&f.killer).copied().unwrap_or(0),
                            victim: name_of(f.victim),
                            victim_team: m.teams.get(&f.victim).copied().unwrap_or(0),
                            me: f.killer == me || f.victim == me,
                            age_ms: now.saturating_duration_since(f.at).as_millis().min(u128::from(u32::MAX)) as u32,
                        })
                        .filter(|r| r.age_ms < 6000)
                        .collect();
                    if held {
                        let right = format!("{} - {}", m.score[0], m.score[1]);
                        h.board = Some(board_card("TEAM DEATHMATCH", &m.map, right, &m.board, me, m.team, name_of));
                    }
                }
            }
        } else if let Some(e) = s.ended.as_ref() {
            let t = now.saturating_duration_since(e.at);
            if t < END_CARD {
                let (text, tone) = match e.winner {
                    w if w == tdm_team::DRAW => ("DRAW", DuelTone::Cyan),
                    w if w == e.my_team => ("VICTORY", DuelTone::Good),
                    _ => ("DEFEAT", DuelTone::Bad),
                };
                let (mine, theirs) = if e.my_team == tdm_team::A { (e.a, e.b) } else { (e.b, e.a) };
                if e.winner != tdm_team::NONE {
                    h.common.big = Some(DuelBig {
                        text: text.into(),
                        sub: format!("Your team {mine} - {theirs} Enemy"),
                        tone,
                        phase_permille: (t.as_secs_f32() / END_CARD.as_secs_f32() * 1000.0) as u16,
                    });
                }
                let right = if e.mvp == 0 { String::new() } else { format!("Best: {}", name_of(e.mvp)) };
                h.common.card = Some(board_card("RESULTS", &e.map, right, &e.board, me, e.my_team, name_of));
            }
        }
        (h.common.invite.is_some() || h.common.card.is_some() || h.common.big.is_some() || h.score.is_some() || !h.feed.is_empty()).then_some(h)
    })
}

/// What the menu shows.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MenuView {
    pub available: bool,
    pub joined: bool,
    pub playing: bool,
    pub open: Option<(String, String)>,
    pub loadouts: Vec<String>,
    pub pick: usize,
}

pub fn menu_view(now: Instant) -> MenuView {
    with(|s| MenuView {
        available: s.available,
        joined: s.m.is_some(),
        playing: s.m.as_ref().is_some_and(|m| m.stage != Stage::Lobby),
        open: live_open(s, now).map(|o| (o.from, o.map)),
        loadouts: s.loadouts.iter().map(|l| l.0.clone()).collect(),
        pick: s.pick,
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

    #[test]
    fn spawn_avoids_enemies_prefers_teammates_and_never_repeats() {
        let base = [[0.0, 0.0, 0.0], [100.0, 0.0, 0.0], [0.0, 100.0, 0.0]];
        // An enemy at the first point: never there.
        let p = pick_point(&base, &[[2.0, 0.0, 0.0]], &[], None, 0.0).unwrap();
        assert_ne!(p, base[0]);
        // Enemies far; a teammate next to the third: the third.
        let p = pick_point(&base, &[[50.0, -400.0, 0.0]], &[[0.0, 105.0, 0.0], [3.0, 100.0, 0.0]], None, 0.0).unwrap();
        assert_eq!(p, base[2]);
        // Not where we came back last time when others are as good.
        for pick in [0.0, 0.5, 0.99] {
            let p = pick_point(&base, &[], &[], Some(base[0]), pick).unwrap();
            assert_ne!(p, base[0]);
        }
        // Only one point and an enemy on it: still somewhere (the only choice).
        assert_eq!(pick_point(&base[..1], &[[1.0, 0.0, 0.0]], &[], None, 0.3), Some(base[0]));
        assert_eq!(pick_point(&[], &[], &[], None, 0.3), None);
        // Seen by many enemies is worse than seen by one, at the same nearest distance.
        let a = score_point([0.0, 0.0, 0.0], &[[30.0, 0.0, 0.0], [0.0, 30.0, 0.0], [-30.0, 0.0, 0.0]], &[], None);
        let b = score_point([0.0, 0.0, 0.0], &[[30.0, 0.0, 0.0]], &[], None);
        assert!(b > a);
    }

    #[test]
    fn a_match_from_the_card_to_the_result() {
        let _g = test_lock();
        let t = Instant::now();
        on_connected(1, true);
        assert_eq!(on_event(&SessionEvent::TdmOpen { id: 4, from: 2, secs: 60, kills: 10, minutes: 5, players: 1, max: 16, map: "Yard".into() }, &name, t), Feedback::Opened);
        assert!(pending_answer(t));
        assert_eq!(answer(true, false, t), Err("Choose a character (Profile) to play a match"));
        assert_eq!(answer(true, true, t), Ok(Some("/tdm join".into())));
        assert!(!pending_answer(t));
        let _ = on_event(&SessionEvent::TdmLoadout { id: 4, part: 0, parts: 2, name: "Rifle".into(), weapons: vec![1, 2] }, &name, t);
        let _ = on_event(&SessionEvent::TdmLoadout { id: 4, part: 1, parts: 2, name: "SMG".into(), weapons: vec![3] }, &name, t);
        let _ = on_event(&SessionEvent::TdmLobby { id: 4, secs: 100, part: 0, parts: 1, players: vec![(2, 0, true), (1, 1, false), (3, 1, false)] }, &name, t);
        assert!(joined() && !playing());
        assert_eq!(wants_loadout(), None, "no weapons in the lobby");
        assert!(pick_loadout(1));
        assert!(!pick_loadout(5));
        assert_eq!(pvp_with(2), None, "the lobby keeps the world's rules");
        let _ = on_event(&SessionEvent::TdmSetup { id: 4, team: 1, center: [0.0; 3], radius: 200.0, respawn_ms: 5000, blips: tdm_blips::SHOOTING, kills: 10, minutes: 5, map: "Yard".into() }, &name, t);
        let _ = on_event(&SessionEvent::TdmPoints { id: 4, team: 0, part: 0, parts: 1, points: vec![([-50.0, 0.0, 1.0], -1.0)] }, &name, t);
        let fb = on_event(&SessionEvent::TdmPoints { id: 4, team: 1, part: 0, parts: 1, points: vec![([50.0, 0.0, 1.0], -1.0)] }, &name, t);
        assert_eq!(fb, Feedback::Travel([50.0, 0.0, 1.0], "Yard".into()));
        assert_eq!(wants_loadout(), Some(vec![3]), "the picked set");
        assert_eq!(respawn_wait(), Some(Duration::from_secs(5)));
        let _ = on_event(&SessionEvent::TdmCountdown { id: 4, ms: 5000 }, &name, t);
        assert!(frozen(t + Duration::from_secs(1)));
        assert_eq!(pvp_with(2), Some(false), "not before GO");
        let t2 = t + Duration::from_secs(5);
        assert!(!frozen(t2));
        let _ = on_event(&SessionEvent::TdmScore { id: 4, a: 0, b: 0, secs_left: 300 }, &name, t2);
        assert_eq!(pvp_with(2), Some(true), "the other team");
        assert_eq!(pvp_with(3), Some(false), "no friendly fire");
        assert_eq!(pvp_with(9), Some(false), "nobody outside the match");
        assert!(is_mate(3) && is_enemy(2));
        assert_eq!(blip_color(3), Some(0x20D8_288E));
        assert!(blip_hidden(2, t2), "an enemy who has not fired");
        on_shot(2, t2);
        assert!(!blip_hidden(2, t2 + Duration::from_secs(1)));
        assert!(blip_hidden(2, t2 + Duration::from_secs(5)));
        // A kill: the feed; heard twice, once.
        on_death(2, 1, t2);
        on_death(2, 1, t2 + Duration::from_millis(300));
        let h = hud(t2 + Duration::from_millis(400), ("Y", "X"), false, &name).unwrap();
        assert_eq!(h.feed.len(), 1);
        assert_eq!(h.feed[0].killer, "P1");
        assert_eq!(h.callout.as_ref().map(|c| c.0.as_str()), Some("ENEMY DOWN"));
        // A teammate kill gives no killer in the feed.
        on_death(3, 1, t2 + Duration::from_secs(3));
        let h = hud(t2 + Duration::from_secs(3), ("Y", "X"), true, &name).unwrap();
        assert!(h.feed[0].killer.is_empty());
        assert!(h.board.is_some(), "the held board");
        // We take the lead.
        let _ = on_event(&SessionEvent::TdmScore { id: 4, a: 0, b: 1, secs_left: 290 }, &name, t2 + Duration::from_secs(4));
        let h = hud(t2 + Duration::from_secs(4), ("Y", "X"), false, &name).unwrap();
        assert_eq!(h.callout.as_ref().map(|c| c.0.as_str()), Some("YOUR TEAM TAKES THE LEAD"));
        // Out of the area: a countdown, then back to our side.
        assert_eq!(tick_local([500.0, 0.0, 0.0], false, t2), Some(Area::Outside(8)));
        assert_eq!(tick_local([500.0, 0.0, 0.0], false, t2 + LEAVE_GRACE), Some(Area::SendBack([50.0, 0.0, 1.0])));
        assert_eq!(tick_local([500.0, 0.0, 0.0], false, t2 + LEAVE_GRACE * 2), Some(Area::Outside(0)), "sent back once");
        assert_eq!(tick_local([10.0, 0.0, 0.0], false, t2 + LEAVE_GRACE * 2), Some(Area::Inside));
        // The end: we won.
        let fb = on_event(&SessionEvent::TdmEnd { id: 4, winner: 1, a: 3, b: 10, mvp: 1, reason: "The cyan team reached 10 kills".into() }, &name, t2 + Duration::from_secs(60));
        assert_eq!(fb, Feedback::Ended { won: true, draw: false });
        assert!(!joined());
        assert_eq!(pvp_with(2), None);
        let h = hud(t2 + Duration::from_secs(61), ("Y", "X"), false, &name).unwrap();
        assert_eq!(h.common.big.as_ref().map(|b| b.text.as_str()), Some("VICTORY"));
        assert!(h.common.card.as_ref().is_some_and(|c| c.right == "Best: P1"));
        assert!(hud(t2 + Duration::from_secs(60) + END_CARD, ("Y", "X"), false, &name).is_none());
    }

    #[test]
    fn respawn_point_uses_our_side_and_faces_the_middle() {
        let _g = test_lock();
        let t = Instant::now();
        on_connected(1, true);
        let _ = on_event(&SessionEvent::TdmLobby { id: 5, secs: 100, part: 0, parts: 1, players: vec![(1, 0, false), (2, 1, false), (3, 0, false)] }, &name, t);
        let _ = on_event(&SessionEvent::TdmSetup { id: 5, team: 0, center: [0.0; 3], radius: 300.0, respawn_ms: 4000, blips: 0, kills: 10, minutes: 5, map: "M".into() }, &name, t);
        let _ = on_event(&SessionEvent::TdmPoints { id: 5, team: 0, part: 0, parts: 1, points: vec![([-100.0, 0.0, 0.0], -1.0), ([-100.0, 60.0, 0.0], 135.0)] }, &name, t);
        let _ = on_event(&SessionEvent::TdmPoints { id: 5, team: 1, part: 0, parts: 1, points: vec![([100.0, 0.0, 0.0], -1.0)] }, &name, t);
        let mut pos = HashMap::new();
        pos.insert(2u16, [-98.0, 2.0, 0.0]); // an enemy camping our first point
        let (p, face) = respawn_point(&pos, t).unwrap();
        assert_eq!(p, [-100.0, 60.0, 0.0]);
        assert_eq!(face, 135.0, "the way its maker faced");
        // A spawn for either team, far from the enemy, is used too; with no heading, face the middle.
        let _ = on_event(&SessionEvent::TdmPoints { id: 5, team: 2, part: 0, parts: 1, points: vec![([0.0, -140.0, 0.0], -1.0)] }, &name, t);
        pos.insert(3u16, [-100.0, 58.0, 0.0]);
        pos.insert(2u16, [-100.0, 58.0, 0.0]);
        let (p, face) = respawn_point(&pos, t).unwrap();
        assert_eq!(p, [0.0, -140.0, 0.0]);
        assert!((face - 0.0).abs() < 0.01, "north, to the middle: {face}");
        // A border: inside it is inside, whatever the circle says.
        let _ = on_event(&SessionEvent::TdmPoints { id: 5, team: 3, part: 0, parts: 1, points: vec![([-200.0, -200.0, 0.0], -1.0), ([0.0, -200.0, 0.0], -1.0), ([0.0, 200.0, 0.0], -1.0), ([-200.0, 200.0, 0.0], -1.0)] }, &name, t);
        let _ = on_event(&SessionEvent::TdmCountdown { id: 5, ms: 0 }, &name, t);
        assert_eq!(tick_local([-150.0, 0.0, 0.0], false, t), Some(Area::Inside));
        assert!(matches!(tick_local([50.0, 0.0, 0.0], false, t), Some(Area::Outside(_))), "in the circle, out of the border");
        // The fence: posts near a camera standing at the border, facing along it.
        let cam = vicelink_game::camera::CameraFrame { pos: [-5.0, 0.0, 1.7], right: [1.0, 0.0, 0.0], forward: [0.0, 1.0, 0.0], up: [0.0, 0.0, 1.0], vfov_deg: 60.0 };
        update_fence(&cam);
        let hud = hud(t, ("Y", "N"), false, &name).unwrap();
        assert!(hud.outside_ms.is_some());
        assert!(!hud.fence.is_empty() && hud.fence.iter().all(|p| p.top_ndc > p.foot_ndc && p.dist_mm <= 70_000));
    }
    #[test]
    fn after_a_match_we_go_back_where_we_stood() {
        let _g = test_lock();
        reset();
        let t = Instant::now();
        on_connected(1, true);
        let street = [10.0, 20.0, 30.0];
        assert_eq!(home_tick(street, t), None, "outside a match: only kept");
        let _ = on_event(&SessionEvent::TdmLobby { id: 6, secs: 100, part: 0, parts: 1, players: vec![(1, 0, false), (2, 1, false)] }, &name, t);
        assert_eq!(home_tick(street, t), None, "the lobby is still where we stand");
        let _ = on_event(&SessionEvent::TdmSetup { id: 6, team: 0, center: [0.0; 3], radius: 300.0, respawn_ms: 4000, blips: 0, kills: 10, minutes: 5, map: "M".into() }, &name, t);
        assert_eq!(home_tick([0.0; 3], t), None, "the map is not home");
        let _ = on_event(&SessionEvent::TdmEnd { id: 6, winner: 0, a: 10, b: 2, mvp: 1, reason: "done".into() }, &name, t);
        assert_eq!(home_tick([0.0; 3], t), None, "the result card first");
        assert_eq!(home_tick([0.0; 3], t + HOME_AFTER), Some(street));
        assert_eq!(home_tick([0.0; 3], t + HOME_AFTER), None, "once");
        // Called off in the lobby: no trip.
        let _ = on_event(&SessionEvent::TdmLobby { id: 7, secs: 100, part: 0, parts: 1, players: vec![(1, 0, false)] }, &name, t);
        let _ = on_event(&SessionEvent::TdmEnd { id: 7, winner: tdm_team::NONE, a: 0, b: 0, mvp: 0, reason: "called off".into() }, &name, t);
        assert_eq!(home_tick(street, t + HOME_AFTER * 2), None);
        reset();
    }
}
