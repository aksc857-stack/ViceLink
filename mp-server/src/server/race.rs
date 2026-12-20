// SPDX-License-Identifier: GPL-3.0-or-later
//! Races (0.21.0). The server owns every race: the track, who is in it, when it starts, which
//! checkpoints each racer passed, the standings and the finish order. A mod only draws it and
//! says "I reached checkpoint N"; the server checks that against the position it already has.
//!
//! - **Tracks** are saved in `races.txt` (`/race new`, `/race point`, `/race save`; the mod
//!   records them by driving). A sprint goes from point 0 to the last; a lap race goes round
//!   (point 1 .. last, then point 0) `laps` times.
//! - **Opening**: `/race open <track> [public] [laps N]`. The organizer invites players
//!   (`/race invite <who> ...`, many at once); a public race is also offered to everyone in
//!   the world, who join with `/race join <race>`. `/race quick <x> <y> <z>` is a race to a
//!   map point from where the racers stand, in the shared world.
//! - **Lobby**: invitations last [`INVITE_TTL`]; a racer who said yes has [`ARRIVE_TTL`] to be
//!   at their grid spot in a car (`/race ready`). The count starts by itself once everyone
//!   invited has answered and every racer is ready (a public race also waits out
//!   [`PUBLIC_WINDOW`]), at `/race start` from the organizer, or after [`LOBBY_MAX`] with the
//!   racers who are ready. Fewer than two: called off, with the reason.
//! - **Racing**: a race (not a quick one) has its own zone (see `zone.rs`): no one else, no
//!   street traffic. Nobody hurts a racer and racers hurt nobody. The server sends back a racer
//!   who moves faster than a car can (3 times: out) or stays out of a car for [`OUT_OF_CAR`].
//! - **End**: every racer finished, [`FINISH_GRACE`] after the winner, or [`RUN_LIMIT`].
//!   Results go to the racers and one line to everyone. Best times are kept per track.
//!
//! Studied from sixm's race resource (its numbers for radius, top speed and grid proved in the
//! same game); the invitations, lobby, quick races and zones' player list are ours.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use vicelink_mp_proto::caps;

use super::dimension::WORLD;
use super::{Datagram, Server};
use crate::scripts::race_what;
use crate::session_events::{
    encode_race_back, encode_race_countdown, encode_race_end, encode_race_finish, encode_race_grid, encode_race_invite, encode_race_lobby,
    encode_race_progress, encode_race_public, encode_race_standings, encode_race_track, perm, race_kind, race_status,
};

/// Races running at once (each has its own zone).
pub const MAX_RACES: usize = 4;
pub const MAX_RACERS: usize = 16;
pub const MAX_TRACKS: usize = 50;
pub const MAX_TRACKS_EACH: usize = 5;
pub const MAX_POINTS: usize = 64;
/// Least and most distance between two track points.
pub const MIN_GAP_M: f32 = 20.0;
pub const MAX_GAP_M: f32 = 2_000.0;
/// Checkpoint radius across the ground and up or down (sixm's, proved in this game).
pub const RADIUS_M: f32 = 12.0;
pub const HEIGHT_M: f32 = 15.0;
/// A quick race's finish is a map point: a wider circle.
pub const QUICK_RADIUS_M: f32 = 30.0;
/// How far the server's copy of a position may trail the car.
const SLACK_M: f32 = 60.0;
pub const INVITE_TTL: Duration = Duration::from_secs(30);
pub const ARRIVE_TTL: Duration = Duration::from_secs(45);
pub const LOBBY_MAX: Duration = Duration::from_secs(180);
pub const PUBLIC_WINDOW: Duration = Duration::from_secs(60);
/// A public race is offered again this long before its window closes.
const REMIND_BEFORE: Duration = Duration::from_secs(15);
pub const COUNTDOWN: Duration = Duration::from_secs(5);
pub const FINISH_GRACE: Duration = Duration::from_secs(90);
pub const RUN_LIMIT: Duration = Duration::from_secs(20 * 60);
/// No car is this fast (m/s); plus [`JUMP_SLACK_M`] for late or bunched positions.
const TOP_SPEED: f32 = 130.0;
const JUMP_SLACK_M: f32 = 40.0;
/// A reset lands within this of the grid or a passed checkpoint: not a jump.
const BACK_REACH_M: f32 = 30.0;
const OUT_OF_CAR: Duration = Duration::from_secs(3);
const BACK_QUIET: Duration = Duration::from_secs(3);
const MAX_JUMPS: u8 = 3;
/// Players invited to a quick race must be this close to the organizer.
pub const QUICK_NEAR_M: f32 = 300.0;
const QUICK_MIN_M: f32 = 100.0;
const QUICK_MAX_M: f32 = 10_000.0;
/// A racer at most this far from their grid spot counts as there.
const AT_GRID_M: f32 = 40.0;
/// The same player declining the same organizer this often: no more invitations from them for [`DECLINE_BLOCK`].
const DECLINES: u8 = 3;
const DECLINE_BLOCK: Duration = Duration::from_secs(600);
/// Least time between two invitations of the same player by the same organizer.
const REINVITE_GAP: Duration = Duration::from_secs(30);
/// A racer who drops out mid-race gets their place back on rejoining within this.
const REJOIN_TTL: Duration = Duration::from_secs(30);
/// Why an invitation ended when its time ran out (only these may be invited again).
const NO_ANSWER: &str = "no answer";
const WATCH_EVERY: Duration = Duration::from_millis(250);
const STANDINGS_EVERY: Duration = Duration::from_secs(1);
/// Race zones are this plus the race number.
const DIMENSION_BASE: u32 = 0x5243_0000;
/// Grid: first row this far behind the start line, rows this far apart, columns either side.
const GRID_BACK_M: f32 = 6.0;
const GRID_ROW_M: f32 = 8.0;
const GRID_SIDE_M: f32 = 2.5;

#[derive(Clone, Debug, PartialEq)]
pub struct Track {
    pub name: String,
    /// Who made it (their key: account or name), for the per-player limit and deleting.
    pub author: String,
    /// 0: a sprint; otherwise the laps a race runs unless the organizer says otherwise.
    pub laps: u8,
    pub points: Vec<[f32; 3]>,
}

impl Track {
    /// Checkpoints a race runs through after the start line.
    pub fn checkpoint_count(&self, laps: u8) -> usize {
        if laps == 0 { self.points.len().saturating_sub(1) } else { self.points.len() * usize::from(laps) }
    }

    /// Where checkpoint `k` (from 0) is.
    pub fn checkpoint(&self, laps: u8, k: usize) -> Option<[f32; 3]> {
        if k >= self.checkpoint_count(laps) {
            return None;
        }
        Some(if laps == 0 { self.points[k + 1] } else { self.points[(k + 1) % self.points.len()] })
    }

    /// Grid spot `slot` (two columns, rows going back) and its heading (degrees, the game's: 0 north, counter-clockwise).
    pub fn grid(&self, slot: usize) -> ([f32; 3], f32) {
        let (a, b) = (self.points[0], self.points.get(1).copied().unwrap_or(self.points[0]));
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        let len = (dx * dx + dy * dy).sqrt().max(0.001);
        let (fx, fy) = (dx / len, dy / len);
        let (rx, ry) = (fy, -fx);
        let back = GRID_BACK_M + GRID_ROW_M * (slot / 2) as f32;
        let side = if slot.is_multiple_of(2) { -GRID_SIDE_M } else { GRID_SIDE_M };
        let heading = (-dx).atan2(dy).to_degrees().rem_euclid(360.0);
        ([a[0] - fx * back + rx * side, a[1] - fy * back + ry * side, a[2]], heading)
    }
}

/// Why a track cannot be saved (or loaded).
pub fn track_problem(name: &str, points: &[[f32; 3]]) -> Option<String> {
    let n = name.chars().count();
    if !(3..=24).contains(&n) || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == ' ' || c == '_' || c == '-') {
        return Some("a name of 3-24 letters, digits, spaces, _ or -".into());
    }
    if points.len() < 2 || points.len() > MAX_POINTS {
        return Some(format!("2 to {MAX_POINTS} points (has {})", points.len()));
    }
    if let Some(p) = points.iter().find(|p| !p.iter().all(|f| f.is_finite()) || p[0].abs() > 20_000.0 || p[1].abs() > 20_000.0 || !(-500.0..=3_000.0).contains(&p[2])) {
        return Some(format!("a point outside the map ({:.0}, {:.0}, {:.0})", p[0], p[1], p[2]));
    }
    for (i, w) in points.windows(2).enumerate() {
        let d = dist(w[0], w[1]);
        if !(MIN_GAP_M..=MAX_GAP_M).contains(&d) {
            return Some(format!("points {} and {} are {d:.0} m apart ({MIN_GAP_M:.0}-{MAX_GAP_M:.0} m)", i + 1, i + 2));
        }
    }
    None
}

pub fn dist(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

fn flat(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)).sqrt()
}

/// `1:23.4`
pub fn clock(ms: u32) -> String {
    format!("{}:{:04.1}", ms / 60_000, f64::from(ms % 60_000) / 1000.0)
}

/// Saved tracks and best times (`races.txt`).
#[derive(Debug, Default)]
pub struct TrackBook {
    pub tracks: BTreeMap<String, Track>,
    /// Track name (lower case) -> (time ms, player name).
    pub best: BTreeMap<String, (u32, String)>,
    file: Option<PathBuf>,
    pub save_error: Option<String>,
}

impl TrackBook {
    pub fn load(file: Option<PathBuf>) -> Self {
        let mut book = Self { file, ..Self::default() };
        let Some(text) = book.file.as_ref().and_then(|f| std::fs::read_to_string(f).ok()) else { return book };
        for line in text.lines() {
            let f: Vec<&str> = line.split('\t').collect();
            match f[..] {
                ["track", name, author, laps, pts] => {
                    let points: Option<Vec<[f32; 3]>> = pts
                        .split(';')
                        .map(|p| {
                            let v: Vec<f32> = p.split(',').filter_map(|x| x.parse().ok()).collect();
                            (v.len() == 3).then(|| [v[0], v[1], v[2]])
                        })
                        .collect();
                    if let (Some(points), Ok(laps)) = (points, laps.parse::<u8>())
                        && track_problem(name, &points).is_none()
                        && book.tracks.len() < MAX_TRACKS
                    {
                        book.tracks.insert(name.to_lowercase(), Track { name: name.into(), author: author.into(), laps: laps.min(20), points });
                    }
                }
                ["best", name, ms, who] => {
                    if let Ok(ms) = ms.parse() {
                        book.best.insert(name.to_lowercase(), (ms, who.into()));
                    }
                }
                _ => {}
            }
        }
        book
    }

    pub fn save(&mut self) {
        let Some(f) = self.file.clone() else { return };
        let mut text = String::from("; Vice Link race tracks: track, name, author, laps (0 = sprint), x,y,z;...; best, track, ms, player\n");
        for t in self.tracks.values() {
            let pts: Vec<String> = t.points.iter().map(|p| format!("{:.1},{:.1},{:.1}", p[0], p[1], p[2])).collect();
            text.push_str(&format!("track\t{}\t{}\t{}\t{}\n", t.name, t.author.replace(['\t', '\n'], " "), t.laps, pts.join(";")));
        }
        for (name, (ms, who)) in &self.best {
            text.push_str(&format!("best\t{name}\t{ms}\t{}\n", who.replace(['\t', '\n'], " ")));
        }
        if let Err(e) = crate::fsutil::write_atomic(&f, text.as_bytes()) {
            self.save_error = Some(format!("could not save {}: {e}", f.display()));
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Lobby,
    Countdown,
    Running,
}

#[derive(Clone, Debug)]
pub struct Racer {
    pub id: u16,
    pub ready: bool,
    pub arrive_by: Instant,
    pub slot: usize,
    pub next: usize,
    pub done: Option<(u8, u32)>,
    last: Option<([f32; 3], Instant)>,
    out_since: Option<Instant>,
    quiet_until: Option<Instant>,
    jumps: u8,
}

impl Racer {
    fn new(id: u16, slot: usize, arrive_by: Instant) -> Self {
        Self { id, ready: false, arrive_by, slot, next: 0, done: None, last: None, out_since: None, quiet_until: None, jumps: 0 }
    }
}

#[derive(Clone, Debug)]
pub struct Race {
    pub id: u32,
    pub dimension: u32,
    pub track: Track,
    pub laps: u8,
    pub kind: u8,
    pub public: bool,
    pub organizer: u16,
    pub created: Instant,
    pub stage: Stage,
    pub go: Option<Instant>,
    pub racers: Vec<Racer>,
    /// Invited player -> (when the invitation ends, declined with this reason).
    pub invites: BTreeMap<u16, (Instant, Option<String>)>,
    pub finished: u8,
    pub first_done: Option<Instant>,
    reminded: bool,
    /// `/race reinvite` was used (once per race).
    reinvited: bool,
    next_watch: Option<Instant>,
    next_standings: Option<Instant>,
}

impl Race {
    pub fn racer(&self, id: u16) -> Option<&Racer> {
        self.racers.iter().find(|r| r.id == id)
    }

    fn racer_mut(&mut self, id: u16) -> Option<&mut Racer> {
        self.racers.iter_mut().find(|r| r.id == id)
    }

    fn free_slot(&self) -> usize {
        (0..).find(|s| !self.racers.iter().any(|r| r.slot == *s)).unwrap_or(0)
    }

    fn radius(&self) -> f32 {
        if self.kind == race_kind::QUICK { QUICK_RADIUS_M } else { RADIUS_M }
    }

    fn pending(&self, now: Instant) -> usize {
        self.invites.values().filter(|(until, why)| why.is_none() && now < *until).count()
    }

    /// Every invitation answered (or ended) and every racer ready, with two or more racers.
    fn all_set(&self, now: Instant) -> bool {
        self.racers.len() >= 2 && self.pending(now) == 0 && self.racers.iter().all(|r| r.ready)
    }

    /// Standings: finished by place, then the most checkpoints, then nearest their next.
    fn standings(&self, pos: &dyn Fn(u16) -> Option<[f32; 3]>) -> Vec<(u16, u8, u16)> {
        let mut rows: Vec<(&Racer, f32)> = self
            .racers
            .iter()
            .map(|r| (r, self.track.checkpoint(self.laps, r.next).zip(pos(r.id)).map_or(f32::MAX, |(c, p)| dist(c, p))))
            .collect();
        rows.sort_by(|(a, da), (b, db)| match (a.done, b.done) {
            (Some((pa, _)), Some((pb, _))) => pa.cmp(&pb),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => b.next.cmp(&a.next).then(da.total_cmp(db)),
        });
        rows.iter().enumerate().map(|(i, (r, _))| (r.id, r.done.map_or(i as u8 + 1, |(p, _)| p), r.next as u16)).collect()
    }
}

/// Track being made by a player (`/race new`).
#[derive(Clone, Debug, Default)]
pub struct Draft {
    pub name: String,
    pub laps: u8,
    pub points: Vec<[f32; 3]>,
}

/// A racer who dropped out mid-race, kept [`REJOIN_TTL`] for their return (by key).
#[derive(Clone, Debug)]
struct Gone {
    race: u32,
    racer: Racer,
    at: Instant,
}

#[derive(Debug, Default)]
pub struct Races {
    pub book: TrackBook,
    pub running: Vec<Race>,
    next_id: u32,
    pub drafts: BTreeMap<u16, Draft>,
    /// (organizer key, invited id) -> declines in a row and when the last was.
    declines: BTreeMap<(u16, u16), (u8, Instant)>,
    /// (organizer, invited) -> when last invited.
    invited_at: BTreeMap<(u16, u16), Instant>,
    gone: BTreeMap<String, Gone>,
}

impl Races {
    pub fn new(file: Option<PathBuf>) -> Self {
        Self { book: TrackBook::load(file), next_id: 1, ..Self::default() }
    }

    pub fn of(&self, id: u16) -> Option<&Race> {
        self.running.iter().find(|r| r.racer(id).is_some())
    }

    fn index_of(&self, id: u16) -> Option<usize> {
        self.running.iter().position(|r| r.racer(id).is_some())
    }

    /// In a race (lobby included): nobody hurts them, they hurt nobody.
    pub fn racing(&self, id: u16) -> bool {
        self.of(id).is_some()
    }
}

impl Server {
    fn race_capable(&self, id: u16) -> bool {
        self.clients.iter().any(|c| c.id == id && c.caps & caps::RACE != 0)
    }

    fn pos_of(&self, id: u16) -> Option<[f32; 3]> {
        self.clients.iter().find(|c| c.id == id).and_then(|c| c.pos())
    }

    fn in_car(&self, id: u16) -> bool {
        self.clients.iter().find(|c| c.id == id).and_then(|c| c.last_state).is_some_and(|s| s.in_vehicle())
    }

    /// Account (or name) a player is known by, for track authors and rejoining.
    fn race_key(&self, id: u16) -> String {
        let c = self.clients.iter().find(|c| c.id == id);
        c.and_then(|c| c.number_key.clone()).unwrap_or_else(|| format!("name:{}", self.name_of(id).to_lowercase()))
    }

    /// Why `id` cannot race now (`None`: free).
    fn race_busy(&self, id: u16) -> Option<String> {
        let name = self.name_of(id);
        if !self.race_capable(id) {
            return Some(format!("{name} can't race (older mod)"));
        }
        if self.races.racing(id) {
            return Some(format!("{name} is in a race"));
        }
        if self.duels.of(id).is_some() {
            return Some(format!("{name} is in a duel"));
        }
        if self.tdm.of(id).is_some() {
            return Some(format!("{name} is in a team deathmatch"));
        }
        if self.clients.iter().any(|c| c.id == id && c.coop_story.0) {
            return Some(format!("{name} is on a story mission"));
        }
        None
    }

    fn send_race(&mut self, id: u16, payload: vicelink_mp_proto::EventPayload, now: Instant) -> Vec<Datagram> {
        self.send_event(id, 0, payload, now)
    }

    fn tell_race(&mut self, ri: usize, payload: &vicelink_mp_proto::EventPayload, now: Instant) -> Vec<Datagram> {
        let ids: Vec<u16> = self.races.running[ri].racers.iter().map(|r| r.id).collect();
        let mut out = Vec::new();
        for id in ids {
            out.extend(self.send_race(id, payload.clone(), now));
        }
        out
    }

    /// Lobby state to everyone in it and everyone invited.
    fn send_lobby(&mut self, ri: usize, now: Instant) -> Vec<Datagram> {
        let r = &self.races.running[ri];
        let secs = r.created.checked_add(LOBBY_MAX).map_or(0, |e| e.saturating_duration_since(now).as_secs()) as u16;
        let mut players: Vec<(u16, u8)> =
            r.racers.iter().map(|x| (x.id, if x.ready { race_status::READY } else { race_status::ON_WAY })).collect();
        for (&id, (until, why)) in &r.invites {
            if r.racer(id).is_none() {
                players.push((id, if why.is_some() || now >= *until { race_status::DECLINED } else { race_status::PENDING }));
            }
        }
        let ev = encode_race_lobby(r.id, secs, &players);
        let to: Vec<u16> = players.iter().filter(|(_, s)| *s != race_status::DECLINED).map(|(id, _)| *id).collect();
        let mut out = Vec::new();
        for id in to {
            out.extend(self.send_race(id, ev.clone(), now));
        }
        out
    }

    /// The track and their grid spot, to racer `id`.
    fn send_track(&mut self, ri: usize, id: u16, now: Instant) -> Vec<Datagram> {
        let r = &self.races.running[ri];
        let Some(me) = r.racer(id) else { return Vec::new() };
        let (pos, heading) = if r.kind == race_kind::QUICK {
            (self.pos_of(id).unwrap_or(r.track.points[0]), 0.0)
        } else {
            r.track.grid(me.slot)
        };
        let mut evs = encode_race_track(r.id, r.laps, &r.track.points);
        evs.push(encode_race_grid(r.id, pos, heading, r.kind, r.radius()));
        if r.stage != Stage::Lobby {
            evs.push(encode_race_progress(r.id, me.next as u16, true));
        }
        let mut out = Vec::new();
        for ev in evs {
            out.extend(self.send_race(id, ev, now));
        }
        out
    }

    /// `/race ...` from `sender`.
    pub(super) fn race_command(&mut self, sender: u16, rest: &str, perms: u32, now: Instant) -> Vec<Datagram> {
        if !self.cfg.races {
            return self.refuse(sender, "Races are off on this server", now);
        }
        let mut words = rest.split_whitespace();
        let sub = words.next().unwrap_or("").to_ascii_lowercase();
        let args: Vec<&str> = words.collect();
        match sub.as_str() {
            "open" => self.race_open(sender, &args, now),
            "quick" => self.race_quick(sender, &args, now),
            "invite" => self.race_invite(sender, &args, now),
            "reinvite" => self.race_reinvite(sender, now),
            "accept" | "yes" => self.race_answer(sender, true, &args.join(" "), now),
            "deny" | "no" => self.race_answer(sender, false, &args.join(" "), now),
            "join" => self.race_join(sender, args.first().and_then(|a| a.parse().ok()), now),
            "ready" => self.race_ready(sender, now),
            "start" => self.race_start(sender, now),
            "leave" => self.race_leave(sender, "You left the race", now),
            "cp" => self.race_claim(sender, &args, now),
            "list" => self.race_list(sender, now),
            "tracks" => self.race_tracks(sender, now),
            "new" | "point" | "undo" | "laps" | "save" | "cancel" | "delete" => self.race_track_edit(sender, &sub, &args, perms, now),
            _ => self.tell(
                sender,
                "Races: /race open <track> [public] [laps N], /race quick <x> <y> <z>, /race invite <who> ..., /race reinvite, /race join <race>, /race accept, /race deny, /race leave, /race list, /race tracks, /race new <name>",
                now,
            ),
        }
    }

    fn race_new(&mut self, sender: u16, track: Track, laps: u8, kind: u8, public: bool, now: Instant) -> Option<usize> {
        if self.races.running.len() >= MAX_RACES {
            return None;
        }
        let id = self.races.next_id;
        self.races.next_id = self.races.next_id.wrapping_add(1).max(1);
        let dimension = if kind == race_kind::QUICK { WORLD } else { DIMENSION_BASE + id };
        let arrive_by = now + ARRIVE_TTL;
        let mut me = Racer::new(sender, 0, arrive_by);
        me.ready = kind == race_kind::QUICK;
        self.races.running.push(Race {
            id,
            dimension,
            track,
            laps,
            kind,
            public,
            organizer: sender,
            created: now,
            stage: Stage::Lobby,
            go: None,
            racers: vec![me],
            invites: BTreeMap::new(),
            finished: 0,
            first_done: None,
            reminded: false,
            reinvited: false,
            next_watch: None,
            next_standings: None,
        });
        Some(self.races.running.len() - 1)
    }

    fn race_open(&mut self, sender: u16, args: &[&str], now: Instant) -> Vec<Datagram> {
        if let Some(why) = self.race_busy(sender) {
            return self.refuse(sender, &format!("You can't open a race: {}", why.replacen(&self.name_of(sender), "you", 1)), now);
        }
        let public = args.iter().any(|a| a.eq_ignore_ascii_case("public"));
        let laps_at = args.iter().position(|a| a.eq_ignore_ascii_case("laps"));
        let laps_arg = laps_at.and_then(|i| args.get(i + 1)).and_then(|n| n.parse::<u8>().ok());
        let name: Vec<&str> = args
            .iter()
            .enumerate()
            .filter(|(i, a)| !a.eq_ignore_ascii_case("public") && Some(*i) != laps_at && Some(*i) != laps_at.map(|l| l + 1))
            .map(|(_, a)| *a)
            .collect();
        let name = name.join(" ");
        let Some(track) = self.races.book.tracks.get(&name.to_lowercase()).cloned() else {
            return self.refuse(sender, &format!("No track called '{name}' (/race tracks lists them)"), now);
        };
        let laps = laps_arg.map_or(track.laps, |n| n.min(20));
        let kind = if laps == 0 { race_kind::SPRINT } else { race_kind::LAPS };
        let Some(ri) = self.race_new(sender, track, laps, kind, public, now) else {
            return self.refuse(sender, &format!("{MAX_RACES} races are on already; wait for one to end"), now);
        };
        let (rid, zone, tname) = (self.races.running[ri].id, self.races.running[ri].dimension, self.races.running[ri].track.name.clone());
        self.cfg.logger.info(format!("[race] {} opened race {rid} on '{tname}' ({}{})", self.name_of(sender), if laps == 0 { "sprint".into() } else { format!("{laps} laps") }, if public { ", public" } else { "" }));
        let mut out = self.set_dimension(sender, zone, now);
        out.extend(self.scripts_on_race(race_what::OPEN, rid, sender, i32::from(public), 0, &tname, "", now));
        out.extend(self.send_track(ri, sender, now));
        if public {
            out.extend(self.offer_public(ri, now));
        }
        out.extend(self.send_lobby(ri, now));
        out.extend(self.tell(sender, &format!("Race {rid} on '{tname}' is open: invite players (/race invite <who> ...){}", if public { "; everyone was told" } else { "" }), now));
        out
    }

    /// Offers a public race to everyone in the world who can race and is free.
    fn offer_public(&mut self, ri: usize, now: Instant) -> Vec<Datagram> {
        let r = &self.races.running[ri];
        let secs = r.created.checked_add(PUBLIC_WINDOW).map_or(0, |e| e.saturating_duration_since(now).as_secs()) as u16;
        let ev = encode_race_public(r.id, r.organizer, r.racers.len() as u8, MAX_RACERS as u8, secs, r.track.points[0], &r.track.name);
        let to: Vec<u16> = self.clients.iter().filter(|c| c.dimension == WORLD).map(|c| c.id).collect();
        let mut out = Vec::new();
        for id in to {
            if self.race_busy(id).is_none() {
                out.extend(self.send_race(id, ev.clone(), now));
            }
        }
        out
    }

    fn race_quick(&mut self, sender: u16, args: &[&str], now: Instant) -> Vec<Datagram> {
        if let Some(why) = self.race_busy(sender) {
            return self.refuse(sender, &format!("You can't start a race: {}", why.replacen(&self.name_of(sender), "you", 1)), now);
        }
        let xyz: Option<Vec<f32>> = args.iter().take(3).map(|a| a.parse::<f32>().ok().filter(|f| f.is_finite())).collect();
        let (Some(here), Some([x, y, z])) = (self.pos_of(sender), xyz.as_deref().and_then(|v| <[f32; 3]>::try_from(v).ok())) else {
            return self.refuse(sender, "Usage: /race quick <x> <y> <z> (the mod sends your map point)", now);
        };
        let d = flat(here, [x, y, z]);
        if !(QUICK_MIN_M..=QUICK_MAX_M).contains(&d) {
            return self.refuse(sender, &format!("The finish must be {QUICK_MIN_M:.0} m to {:.0} km away (it is {d:.0} m)", QUICK_MAX_M / 1000.0), now);
        }
        let track = Track { name: "Quick race".into(), author: String::new(), laps: 0, points: vec![here, [x, y, z]] };
        let Some(ri) = self.race_new(sender, track, 0, race_kind::QUICK, false, now) else {
            return self.refuse(sender, &format!("{MAX_RACES} races are on already; wait for one to end"), now);
        };
        let rid = self.races.running[ri].id;
        self.cfg.logger.info(format!("[race] {} opened quick race {rid}, {d:.0} m", self.name_of(sender)));
        let mut out = self.scripts_on_race(race_what::OPEN, rid, sender, 0, 0, "Quick race", "", now);
        out.extend(self.send_track(ri, sender, now));
        out.extend(self.send_lobby(ri, now));
        out.extend(self.tell(sender, &format!("Quick race to your map point ({d:.0} m): invite players near you (/race invite <who> ...)"), now));
        out
    }

    fn race_invite(&mut self, sender: u16, args: &[&str], now: Instant) -> Vec<Datagram> {
        let Some(ri) = self.races.running.iter().position(|r| r.organizer == sender) else {
            return self.refuse(sender, "Open a race first (/race open <track> or /race quick)", now);
        };
        if self.races.running[ri].stage != Stage::Lobby {
            return self.refuse(sender, "The race has started: no more invitations", now);
        }
        if args.is_empty() {
            return self.refuse(sender, "Usage: /race invite <name or #id> ... (several at once)", now);
        }
        let (rid, kind, laps, tname) = {
            let r = &self.races.running[ri];
            (r.id, r.kind, r.laps, r.track.name.clone())
        };
        let (mut sent, mut refused) = (Vec::new(), Vec::new());
        let mut out = Vec::new();
        for who in args.iter().take(MAX_RACERS) {
            let Some(to) = self.find_player(who) else {
                refused.push(format!("{who}: no such player"));
                continue;
            };
            let name = self.name_of(to);
            let r = &self.races.running[ri];
            let problem = if to == sender {
                Some("that's you".to_owned())
            } else if r.racer(to).is_some() {
                Some("already in".into())
            } else if r.racers.len() + r.pending(now) >= MAX_RACERS {
                Some(format!("the race is full ({MAX_RACERS})"))
            } else if let Some(why) = self.race_busy(to) {
                Some(why.replacen(&name, "", 1).trim().to_owned())
            } else if self.races.declines.get(&(sender, to)).is_some_and(|(n, at)| *n >= DECLINES && now.saturating_duration_since(*at) < DECLINE_BLOCK) {
                Some("said no too often; try again later".into())
            } else if self.races.invited_at.get(&(sender, to)).is_some_and(|at| now.saturating_duration_since(*at) < REINVITE_GAP) {
                Some("invited a moment ago".into())
            } else if self.muted_for(sender, now).is_some() {
                Some("you are muted".into())
            } else if kind == race_kind::QUICK
                && !self.pos_of(to).zip(self.pos_of(sender)).is_some_and(|(a, b)| dist(a, b) <= QUICK_NEAR_M)
            {
                Some(format!("not within {QUICK_NEAR_M:.0} m of you"))
            } else {
                None
            };
            if let Some(p) = problem {
                refused.push(format!("{name}: {p}"));
                continue;
            }
            self.races.invited_at.insert((sender, to), now);
            let racers = self.races.running[ri].racers.len() as u8;
            self.races.running[ri].invites.insert(to, (now + INVITE_TTL, None));
            out.extend(self.send_race(to, encode_race_invite(rid, sender, INVITE_TTL.as_secs() as u8, kind, laps, racers, MAX_RACERS as u8, &tname), now));
            sent.push(name);
        }
        let mut line = String::new();
        if !sent.is_empty() {
            line.push_str(&format!("Invited {}", sent.join(", ")));
        }
        if !refused.is_empty() {
            if !line.is_empty() {
                line.push_str(". ");
            }
            line.push_str(&format!("Not invited: {}", refused.join("; ")));
        }
        out.extend(self.tell(sender, &line, now));
        out.extend(self.send_lobby(ri, now));
        out
    }

    /// `/race reinvite`: once per race, the players who did not answer get the invitation again.
    fn race_reinvite(&mut self, sender: u16, now: Instant) -> Vec<Datagram> {
        let Some(ri) = self.races.running.iter().position(|r| r.organizer == sender && r.stage == Stage::Lobby) else {
            return self.refuse(sender, "You have no race waiting to start", now);
        };
        if self.races.running[ri].reinvited {
            return self.refuse(sender, "You can invite again only once per race", now);
        }
        let quiet: Vec<u16> = self.races.running[ri]
            .invites
            .iter()
            .filter(|(_, (_, why))| why.as_deref() == Some(NO_ANSWER))
            .map(|(id, _)| *id)
            .filter(|id| self.clients.iter().any(|c| c.id == *id) && self.race_busy(*id).is_none())
            .collect();
        if quiet.is_empty() {
            return self.refuse(sender, "Nobody to invite again (only those who did not answer, and are free)", now);
        }
        self.races.running[ri].reinvited = true;
        let (rid, kind, laps, tname, racers) = {
            let r = &self.races.running[ri];
            (r.id, r.kind, r.laps, r.track.name.clone(), r.racers.len() as u8)
        };
        let mut out = Vec::new();
        let mut names = Vec::new();
        for id in quiet {
            self.races.running[ri].invites.insert(id, (now + INVITE_TTL, None));
            self.races.invited_at.insert((sender, id), now);
            out.extend(self.send_race(id, encode_race_invite(rid, sender, INVITE_TTL.as_secs() as u8, kind, laps, racers, MAX_RACERS as u8, &tname), now));
            names.push(self.name_of(id));
        }
        out.extend(self.tell(sender, &format!("Invited again: {}", names.join(", ")), now));
        out.extend(self.send_lobby(ri, now));
        out
    }

    /// The race `id` was invited to and can still answer.
    fn invited_race(&self, id: u16, now: Instant) -> Option<usize> {
        self.races
            .running
            .iter()
            .position(|r| r.stage == Stage::Lobby && r.invites.get(&id).is_some_and(|(until, why)| why.is_none() && now < *until))
    }

    fn race_answer(&mut self, sender: u16, yes: bool, reason: &str, now: Instant) -> Vec<Datagram> {
        let Some(ri) = self.invited_race(sender, now) else {
            return self.refuse(sender, "No race invitation is waiting for you", now);
        };
        let org = self.races.running[ri].organizer;
        let me = self.name_of(sender);
        if !yes {
            let why = if reason.trim().is_empty() { "said no".to_owned() } else { reason.chars().take(60).collect() };
            self.races.running[ri].invites.insert(sender, (now, Some(why.clone())));
            let d = self.races.declines.entry((org, sender)).or_insert((0, now));
            *d = (d.0.saturating_add(1), now);
            let mut out = self.tell(org, &format!("{me}: {why}"), now);
            out.extend(self.send_lobby(ri, now));
            return out;
        }
        self.races.declines.remove(&(org, sender));
        self.race_add(ri, sender, now)
    }

    fn race_join(&mut self, sender: u16, race: Option<u32>, now: Instant) -> Vec<Datagram> {
        if let Some(ri) = self.invited_race(sender, now).filter(|&ri| race.is_none_or(|id| self.races.running[ri].id == id)) {
            return self.race_add(ri, sender, now);
        }
        let open: Vec<usize> = (0..self.races.running.len())
            .filter(|&i| {
                let r = &self.races.running[i];
                r.public && r.stage == Stage::Lobby && race.is_none_or(|id| r.id == id)
            })
            .collect();
        match open[..] {
            [ri] => self.race_add(ri, sender, now),
            [] => self.tell(sender, "No public race is taking racers (/race list)", now),
            _ => self.tell(sender, "Several races are open: /race join <race number> (/race list)", now),
        }
    }

    /// `sender` joins race `ri` (said yes, or joined a public one).
    fn race_add(&mut self, ri: usize, sender: u16, now: Instant) -> Vec<Datagram> {
        if let Some(why) = self.race_busy(sender) {
            return self.refuse(sender, &format!("You can't join: {}", why.replacen(&self.name_of(sender), "you", 1)), now);
        }
        let r = &self.races.running[ri];
        if r.racers.len() >= MAX_RACERS {
            return self.refuse(sender, &format!("The race is full ({MAX_RACERS})"), now);
        }
        if r.kind == race_kind::QUICK && !self.pos_of(sender).zip(self.pos_of(r.organizer)).is_some_and(|(a, b)| dist(a, b) <= QUICK_NEAR_M) {
            return self.refuse(sender, &format!("Be within {QUICK_NEAR_M:.0} m of the organizer to join a quick race"), now);
        }
        let quick = r.kind == race_kind::QUICK;
        let (slot, zone, rid, org) = (r.free_slot(), r.dimension, r.id, r.organizer);
        let mut racer = Racer::new(sender, slot, now + ARRIVE_TTL);
        racer.ready = quick;
        let race = &mut self.races.running[ri];
        race.racers.push(racer);
        race.invites.remove(&sender);
        let me = self.name_of(sender);
        self.cfg.logger.info(format!("[race] {me} joined race {rid}"));
        let mut out = self.set_dimension(sender, zone, now);
        out.extend(self.send_track(ri, sender, now));
        out.extend(self.tell(org, &format!("{me} joined the race"), now));
        out.extend(self.send_lobby(ri, now));
        out
    }

    /// `/race ready`: in a car at the grid spot.
    fn race_ready(&mut self, sender: u16, now: Instant) -> Vec<Datagram> {
        let Some(ri) = self.races.index_of(sender) else { return self.refuse(sender, "You're not in a race", now) };
        let r = &self.races.running[ri];
        if r.stage != Stage::Lobby {
            return Vec::new();
        }
        let slot = r.racer(sender).map_or(0, |x| x.slot);
        let (spot, _) = r.track.grid(slot);
        if r.kind != race_kind::QUICK && !self.pos_of(sender).is_some_and(|p| dist(p, spot) <= AT_GRID_M) {
            return self.refuse(sender, "Get to your place on the grid first", now);
        }
        if let Some(me) = self.races.running[ri].racer_mut(sender) {
            me.ready = true;
        }
        self.send_lobby(ri, now)
    }

    /// `/race start` from the organizer: the count starts with the racers who are ready.
    fn race_start(&mut self, sender: u16, now: Instant) -> Vec<Datagram> {
        let Some(ri) = self.races.running.iter().position(|r| r.organizer == sender && r.stage == Stage::Lobby) else {
            return self.refuse(sender, "You have no race waiting to start", now);
        };
        if self.races.running[ri].racers.iter().filter(|r| r.ready).count() < 2 {
            return self.refuse(sender, "At least two racers must be ready at the start", now);
        }
        self.begin_count(ri, now)
    }

    fn begin_count(&mut self, ri: usize, now: Instant) -> Vec<Datagram> {
        let mut out = Vec::new();
        let late: Vec<u16> = self.races.running[ri].racers.iter().filter(|r| !r.ready).map(|r| r.id).collect();
        for id in late {
            out.extend(self.race_drop(ri, id, "You weren't at the start in time", false, now));
        }
        let r = &mut self.races.running[ri];
        r.invites.clear();
        r.stage = Stage::Countdown;
        r.go = Some(now + COUNTDOWN);
        let (rid, n) = (r.id, r.racers.len());
        self.cfg.logger.info(format!("[race] race {rid}: count started with {n} racers"));
        out.extend(self.tell_race(ri, &encode_race_countdown(rid, COUNTDOWN.as_millis() as u32), now));
        let tname = self.races.running[ri].track.name.clone();
        out.extend(self.scripts_on_race(race_what::START, rid, 0, n as i32, 0, &tname, "", now));
        out
    }

    /// `/race cp <race> <n>`: racer `sender` says it reached checkpoint `n`.
    fn race_claim(&mut self, sender: u16, args: &[&str], now: Instant) -> Vec<Datagram> {
        let (Some(rid), Some(n)) = (args.first().and_then(|a| a.parse::<u32>().ok()), args.get(1).and_then(|a| a.parse::<usize>().ok())) else {
            return Vec::new();
        };
        let Some(ri) = self.races.index_of(sender).filter(|&i| self.races.running[i].id == rid) else { return Vec::new() };
        let pos = self.pos_of(sender);
        let r = &self.races.running[ri];
        let Some(me) = r.racer(sender) else { return Vec::new() };
        let started = r.stage == Stage::Running && r.go.is_some_and(|g| now >= g);
        let target = r.track.checkpoint(r.laps, me.next);
        let reach = r.radius() + SLACK_M;
        let ok = started
            && me.done.is_none()
            && n == me.next
            && target.zip(pos).is_some_and(|(c, p)| flat(c, p) <= reach && (c[2] - p[2]).abs() <= HEIGHT_M + SLACK_M);
        if !ok {
            let next = me.next as u16;
            if started && me.done.is_none() {
                // Diagnostics: a checkpoint the mod thought it reached but the server did not take.
                let off = target.zip(pos).map_or("no position".to_owned(), |(c, p)| format!("{:.0} m across, {:.0} m up/down", flat(c, p), (c[2] - p[2]).abs()));
                self.cfg.logger.info(format!("[race] race {rid}: {} claimed checkpoint {n}, next is {next}: refused ({off})", self.name_of(sender)));
            }
            return self.send_race(sender, encode_race_progress(rid, next, false), now);
        }
        let total = r.track.checkpoint_count(r.laps);
        let me = self.races.running[ri].racer_mut(sender).expect("racer");
        me.next += 1;
        let next = me.next;
        let mut out = self.send_race(sender, encode_race_progress(rid, next as u16, true), now);
        let tname = self.races.running[ri].track.name.clone();
        out.extend(self.scripts_on_race(race_what::CHECKPOINT, rid, sender, n as i32, total as i32, &tname, "", now));
        if next >= total {
            out.extend(self.race_finish(ri, sender, now));
        }
        out
    }

    fn race_finish(&mut self, ri: usize, id: u16, now: Instant) -> Vec<Datagram> {
        let r = &mut self.races.running[ri];
        let ms = r.go.map_or(0, |g| now.saturating_duration_since(g).as_millis().min(u128::from(u32::MAX)) as u32);
        // Same time to the millisecond as the one before: same place.
        let tied = r.racers.iter().filter_map(|x| x.done).find(|(_, t)| *t == ms).map(|(p, _)| p);
        r.finished += 1;
        let place = tied.unwrap_or(r.finished);
        if let Some(me) = r.racer_mut(id) {
            me.done = Some((place, ms));
        }
        r.first_done.get_or_insert(now);
        let (rid, tkey) = (r.id, r.track.name.to_lowercase());
        let quick = r.kind == race_kind::QUICK;
        let name = self.name_of(id);
        self.cfg.logger.info(format!("[race] race {rid}: {name} finished {place} in {}", clock(ms)));
        if !quick && self.races.book.best.get(&tkey).is_none_or(|(b, _)| ms < *b) && self.races.book.tracks.contains_key(&tkey) {
            self.races.book.best.insert(tkey, (ms, name));
            self.races.book.save();
        }
        let mut out = self.tell_race(ri, &encode_race_finish(rid, id, place, ms), now);
        let tname = self.races.running[ri].track.name.clone();
        out.extend(self.scripts_on_race(race_what::FINISH, rid, id, i32::from(place), ms.min(i32::MAX as u32) as i32, &tname, "", now));
        if self.races.running[ri].racers.iter().all(|x| x.done.is_some()) {
            out.extend(self.race_end(ri, "Everyone finished", now));
        }
        out
    }

    /// Takes `id` out of race `ri` (and back to the world). `keep`: they dropped out mid-race and may come back.
    fn race_drop(&mut self, ri: usize, id: u16, why: &str, keep: bool, now: Instant) -> Vec<Datagram> {
        let r = &mut self.races.running[ri];
        let Some(at) = r.racers.iter().position(|x| x.id == id) else { return Vec::new() };
        let racer = r.racers.remove(at);
        let (rid, org) = (r.id, r.organizer);
        if keep && r.stage == Stage::Running {
            let key = self.race_key(id);
            self.races.gone.insert(key, Gone { race: rid, racer, at: now });
        }
        let name = self.name_of(id);
        self.cfg.logger.info(format!("[race] race {rid}: {name} out ({why})"));
        let mut out = self.send_race(id, encode_race_end(rid, why), now);
        out.extend(self.set_dimension(id, WORLD, now));
        // The organizer leaving before the start: the longest-waiting racer takes over.
        if org == id
            && let Some(next) = self.races.running[ri].racers.first().map(|x| x.id)
        {
            self.races.running[ri].organizer = next;
            out.extend(self.tell(next, "You organize the race now (/race invite, /race start)", now));
        }
        out.extend(self.race_check_empty(ri, now));
        out
    }

    /// Ends race `ri` when too few are left in it. Call after anyone leaves.
    fn race_check_empty(&mut self, ri: usize, now: Instant) -> Vec<Datagram> {
        let Some(r) = self.races.running.get(ri) else { return Vec::new() };
        if r.racers.is_empty() {
            self.race_end(ri, "Nobody is left in the race", now)
        } else if r.stage != Stage::Lobby && r.racers.iter().all(|x| x.done.is_some()) {
            self.race_end(ri, "Everyone finished", now)
        } else {
            Vec::new()
        }
    }

    fn race_leave(&mut self, sender: u16, why: &str, now: Instant) -> Vec<Datagram> {
        if self.invited_race(sender, now).is_some() {
            return self.race_answer(sender, false, "said no", now);
        }
        let Some(ri) = self.races.index_of(sender) else { return self.refuse(sender, "You're not in a race", now) };
        self.race_drop(ri, sender, why, false, now)
    }

    /// Ends race `ri`: results to the racers and one line to everyone, everyone back to the world.
    fn race_end(&mut self, ri: usize, reason: &str, now: Instant) -> Vec<Datagram> {
        let r = self.races.running.remove(ri);
        let mut out = Vec::new();
        let mut done: Vec<(u8, u32, u16)> = r.racers.iter().filter_map(|x| x.done.map(|(p, ms)| (p, ms, x.id))).collect();
        done.sort();
        let results: Vec<String> = done.iter().take(3).map(|(p, ms, id)| format!("{p}. {} {}", self.name_of(*id), clock(*ms))).collect();
        self.cfg.logger.info(format!("[race] race {} on '{}' ended: {reason}; {}", r.id, r.track.name, if results.is_empty() { "nobody finished".into() } else { results.join(", ") }));
        for x in &r.racers {
            let line = match x.done {
                Some((p, ms)) => format!("{reason}. You finished {p} of {} in {}", r.racers.len(), clock(ms)),
                None => format!("{reason}. You did not finish"),
            };
            out.extend(self.send_race(x.id, encode_race_end(r.id, &line), now));
            out.extend(self.set_dimension(x.id, WORLD, now));
        }
        for (&id, (until, why)) in &r.invites {
            if why.is_none() && now < *until {
                out.extend(self.send_race(id, encode_race_end(r.id, reason), now));
            }
        }
        if !results.is_empty() && r.stage != Stage::Lobby {
            let line = format!("Race '{}': {}", r.track.name, results.join(", "));
            let ids: Vec<u16> = self.clients.iter().map(|c| c.id).collect();
            for id in ids {
                out.extend(self.tell(id, &line, now));
            }
        }
        self.races.gone.retain(|_, g| g.race != r.id);
        out.extend(self.scripts_on_race(race_what::END, r.id, 0, done.len() as i32, 0, &r.track.name, reason, now));
        out
    }

    /// Every tick: invitations and arrivals that ran out, starting, GO, watching racers, the end.
    pub(super) fn race_tick(&mut self, now: Instant) -> Vec<Datagram> {
        let mut out = Vec::new();
        self.races.gone.retain(|_, g| now.saturating_duration_since(g.at) < REJOIN_TTL);
        let mut ri = 0;
        while ri < self.races.running.len() {
            let before = self.races.running.len();
            out.extend(self.race_tick_one(ri, now));
            if self.races.running.len() == before {
                ri += 1;
            }
        }
        out
    }

    fn race_tick_one(&mut self, ri: usize, now: Instant) -> Vec<Datagram> {
        let mut out = Vec::new();
        match self.races.running[ri].stage {
            Stage::Lobby => {
                let r = &mut self.races.running[ri];
                let mut changed = false;
                let mut silent = Vec::new();
                for (id, (until, why)) in r.invites.iter_mut() {
                    if why.is_none() && now >= *until {
                        *why = Some(NO_ANSWER.into());
                        silent.push(*id);
                        changed = true;
                    }
                }
                let (org, can_again) = (r.organizer, !r.reinvited);
                if !silent.is_empty() {
                    let names: Vec<String> = silent.iter().map(|id| self.name_of(*id)).collect();
                    let hint = if can_again { " (/race reinvite asks them once more)" } else { "" };
                    out.extend(self.tell(org, &format!("No answer from {}{hint}", names.join(", ")), now));
                }
                let r = &mut self.races.running[ri];
                let late: Vec<u16> = r.racers.iter().filter(|x| !x.ready && now >= x.arrive_by).map(|x| x.id).collect();
                for id in late {
                    out.extend(self.race_drop(ri, id, &format!("You didn't reach the start within {} s", ARRIVE_TTL.as_secs()), false, now));
                    changed = true;
                }
                let Some(r) = self.races.running.get(ri) else { return out };
                if r.stage != Stage::Lobby {
                    return out;
                }
                let age = now.saturating_duration_since(r.created);
                if r.public && !r.reminded && age + REMIND_BEFORE >= PUBLIC_WINDOW && age < PUBLIC_WINDOW {
                    self.races.running[ri].reminded = true;
                    out.extend(self.offer_public(ri, now));
                }
                let r = &self.races.running[ri];
                let window_over = !r.public || age >= PUBLIC_WINDOW;
                if window_over && r.all_set(now) {
                    out.extend(self.begin_count(ri, now));
                } else if age >= LOBBY_MAX {
                    if r.racers.iter().filter(|x| x.ready).count() >= 2 {
                        out.extend(self.begin_count(ri, now));
                    } else {
                        out.extend(self.race_end(ri, &format!("Called off: fewer than two racers were ready within {} min", LOBBY_MAX.as_secs() / 60), now));
                        return out;
                    }
                } else if r.racers.len() == 1 && r.pending(now) == 0 && !r.invites.is_empty() && !r.public {
                    out.extend(self.race_end(ri, "Called off: nobody else is coming", now));
                    return out;
                } else if r.public && window_over && r.racers.len() < 2 && r.pending(now) == 0 {
                    out.extend(self.race_end(ri, "Called off: nobody joined", now));
                    return out;
                } else if changed {
                    out.extend(self.send_lobby(ri, now));
                }
            }
            Stage::Countdown => {
                if self.races.running[ri].go.is_some_and(|g| now >= g) {
                    self.races.running[ri].stage = Stage::Running;
                }
                out.extend(self.race_watch(ri, now));
            }
            Stage::Running => {
                let r = &self.races.running[ri];
                let run = r.go.map_or(Duration::ZERO, |g| now.saturating_duration_since(g));
                if run >= RUN_LIMIT {
                    return self.race_end(ri, &format!("Time is up ({} min)", RUN_LIMIT.as_secs() / 60), now);
                }
                if r.first_done.is_some_and(|t| now.saturating_duration_since(t) >= FINISH_GRACE) {
                    return self.race_end(ri, &format!("Time is up ({} s after the winner)", FINISH_GRACE.as_secs()), now);
                }
                out.extend(self.race_watch(ri, now));
            }
        }
        out
    }

    /// Jumps (faster than any car), out of a car, standings.
    fn race_watch(&mut self, ri: usize, now: Instant) -> Vec<Datagram> {
        let mut out = Vec::new();
        let r = &self.races.running[ri];
        if r.next_watch.is_some_and(|t| now < t) {
            return out;
        }
        let rid = r.id;
        let quick = r.kind == race_kind::QUICK;
        let running = r.stage == Stage::Running;
        let ids: Vec<u16> = r.racers.iter().filter(|x| x.done.is_none()).map(|x| x.id).collect();
        for id in ids {
            let (pos, car) = (self.pos_of(id), self.in_car(id));
            let Some(ri2) = self.races.running.iter().position(|x| x.id == rid) else { break };
            let r = &self.races.running[ri2];
            let Some(me) = r.racer(id) else { continue };
            // Where a reset may land: the grid, the start line, a passed checkpoint.
            let resets: Vec<[f32; 3]> = std::iter::once(r.track.grid(me.slot).0)
                .chain(std::iter::once(r.track.points[0]))
                .chain((0..me.next).filter_map(|k| r.track.checkpoint(r.laps, k)))
                .collect();
            let quiet = me.quiet_until.is_some_and(|t| now < t);
            let mut back = None;
            if let (Some(p), Some((lp, lt))) = (pos, me.last)
                && !quiet
                && !quick
            {
                let dt = now.saturating_duration_since(lt).as_secs_f32();
                if dist(p, lp) > TOP_SPEED * dt + JUMP_SLACK_M && !resets.iter().any(|q| dist(*q, p) <= BACK_REACH_M) {
                    back = Some("moved faster than a car can");
                }
            }
            if running && !car && !quiet && me.out_since.is_some_and(|t| now.saturating_duration_since(t) >= OUT_OF_CAR) {
                back = back.or(Some("out of the car"));
            }
            let next = me.next as u16;
            let me = self.races.running[ri2].racer_mut(id).expect("racer");
            me.last = pos.map(|p| (p, now));
            me.out_since = if car || !running { None } else { me.out_since.or(Some(now)) };
            if let Some(why) = back {
                me.quiet_until = Some(now + BACK_QUIET);
                me.out_since = None;
                let jump = why.starts_with("moved");
                if jump {
                    me.jumps += 1;
                }
                let jumps = me.jumps;
                let name = self.name_of(id);
                self.cfg.logger.info(format!("[race] race {rid}: {name} sent back ({why})"));
                if jump && jumps >= MAX_JUMPS {
                    out.extend(self.race_drop(ri2, id, &format!("Out: {why}, {MAX_JUMPS} times"), false, now));
                } else {
                    out.extend(self.send_race(id, encode_race_back(rid, next), now));
                }
            }
        }
        let Some(ri) = self.races.running.iter().position(|x| x.id == rid) else { return out };
        self.races.running[ri].next_watch = Some(now + WATCH_EVERY);
        if self.races.running[ri].next_standings.is_none_or(|t| now >= t) {
            self.races.running[ri].next_standings = Some(now + STANDINGS_EVERY);
            let rows = {
                let r = &self.races.running[ri];
                r.standings(&|id| self.pos_of(id))
            };
            for ev in encode_race_standings(rid, &rows) {
                out.extend(self.tell_race(ri, &ev, now));
            }
        }
        out
    }

    /// A player left the server: out of any race (their place kept [`REJOIN_TTL`] mid-race), invitations gone.
    pub(super) fn race_on_leave(&mut self, id: u16, key: String, now: Instant) -> Vec<Datagram> {
        self.races.drafts.remove(&id);
        for r in &mut self.races.running {
            r.invites.remove(&id);
        }
        let Some(ri) = self.races.index_of(id) else { return Vec::new() };
        let r = &mut self.races.running[ri];
        let at = r.racers.iter().position(|x| x.id == id).expect("racer");
        let racer = r.racers.remove(at);
        let (rid, running) = (r.id, r.stage == Stage::Running);
        if running {
            self.races.gone.insert(key, Gone { race: rid, racer, at: now });
        }
        let mut out = Vec::new();
        if self.races.running[ri].organizer == id
            && let Some(next) = self.races.running[ri].racers.first().map(|x| x.id)
        {
            self.races.running[ri].organizer = next;
            out.extend(self.tell(next, "You organize the race now (/race invite, /race start)", now));
        }
        out.extend(self.race_check_empty(ri, now));
        out
    }

    /// A player joined: back in the race they dropped out of, if it still runs.
    pub(super) fn race_on_join(&mut self, id: u16, now: Instant) -> Vec<Datagram> {
        let key = self.race_key(id);
        let Some(g) = self.races.gone.remove(&key) else { return Vec::new() };
        let Some(ri) = self.races.running.iter().position(|r| r.id == g.race && r.stage == Stage::Running) else { return Vec::new() };
        if !self.race_capable(id) || self.races.running[ri].racers.len() >= MAX_RACERS {
            return Vec::new();
        }
        let mut racer = g.racer;
        racer.id = id;
        racer.last = None;
        racer.out_since = None;
        racer.quiet_until = Some(now + BACK_QUIET);
        let next = racer.next as u16;
        let (rid, zone) = (self.races.running[ri].id, self.races.running[ri].dimension);
        self.races.running[ri].racers.push(racer);
        self.cfg.logger.info(format!("[race] race {rid}: {} is back", self.name_of(id)));
        let mut out = self.set_dimension(id, zone, now);
        out.extend(self.send_track(ri, id, now));
        out.extend(self.send_race(id, encode_race_back(rid, next), now));
        out
    }

    /// Hits are refused when either side is in a race.
    pub(super) fn race_blocks_hit(&self, a: u16, b: u16) -> bool {
        self.races.racing(a) || self.races.racing(b)
    }

    fn race_list(&mut self, sender: u16, now: Instant) -> Vec<Datagram> {
        let lines: Vec<String> = self
            .races
            .running
            .iter()
            .map(|r| {
                let state = match r.stage {
                    Stage::Lobby if r.public => "open to all",
                    Stage::Lobby => "invitations only",
                    Stage::Countdown => "starting",
                    Stage::Running => "running",
                };
                format!("#{} '{}' by {}: {} racers, {state}", r.id, r.track.name, self.name_of(r.organizer), r.racers.len())
            })
            .collect();
        let text = if lines.is_empty() { "No races right now (/race open <track>)".into() } else { lines.join("; ") };
        self.tell(sender, &text, now)
    }

    fn race_tracks(&mut self, sender: u16, now: Instant) -> Vec<Datagram> {
        // A race-capable mod gets the list as data for its menu (0.24.0).
        if self.race_capable(sender) {
            let rows: Vec<crate::session_events::RaceTrackRow> = self
                .races
                .book
                .tracks
                .values()
                .map(|t| {
                    let best = self.races.book.best.get(&t.name.to_lowercase());
                    crate::session_events::RaceTrackRow {
                        name: t.name.clone(),
                        laps: t.laps,
                        points: t.points.len() as u16,
                        best_ms: best.map_or(0, |(ms, _)| *ms),
                        best_by: best.map_or(String::new(), |(_, who)| who.clone()),
                    }
                })
                .collect();
            let mut out = Vec::new();
            for ev in crate::session_events::encode_race_tracks(&rows) {
                out.extend(self.send_race(sender, ev, now));
            }
            return out;
        }
        let lines: Vec<String> = self
            .races
            .book
            .tracks
            .values()
            .map(|t| {
                let kind = if t.laps == 0 { "sprint".to_owned() } else { format!("{} laps", t.laps) };
                let best = self.races.book.best.get(&t.name.to_lowercase()).map_or(String::new(), |(ms, who)| format!(", best {} by {who}", clock(*ms)));
                format!("'{}' ({}, {} points{best})", t.name, kind, t.points.len())
            })
            .collect();
        let text = if lines.is_empty() { "No tracks yet (/race new <name>)".into() } else { lines.join("; ") };
        self.tell(sender, &text, now)
    }

    /// May `sender` save tracks here (`race_makers`)?
    fn may_make_tracks(&self, sender: u16, perms: u32) -> bool {
        match self.cfg.race_makers.as_str() {
            "staff" => perms & perm::RULES != 0,
            "signed_in" => self.clients.iter().any(|c| c.id == sender && c.number_key.is_some()),
            _ => true,
        }
    }

    fn race_track_edit(&mut self, sender: u16, sub: &str, args: &[&str], perms: u32, now: Instant) -> Vec<Datagram> {
        if !self.may_make_tracks(sender, perms) {
            return self.refuse(sender, "You can't make tracks on this server", now);
        }
        let text = match sub {
            "new" => {
                let name = args.join(" ");
                if let Some(p) = track_problem(&name, &[[0.0; 3], [0.0, 100.0, 0.0]]) {
                    format!("Track name: {p}")
                } else {
                    self.races.drafts.insert(sender, Draft { name: name.clone(), laps: 0, points: Vec::new() });
                    format!("New track '{name}': drive it and add points (/race point); /race save when done")
                }
            }
            "cancel" => {
                if self.races.drafts.remove(&sender).is_some() { "Track dropped".into() } else { "You're not making a track".into() }
            }
            "point" | "undo" | "laps" | "save" => {
                let here = self.pos_of(sender);
                let Some(d) = self.races.drafts.get_mut(&sender) else {
                    return self.refuse(sender, "Start a track first: /race new <name>", now);
                };
                match sub {
                    "point" => {
                        let given: Option<Vec<f32>> = (args.len() == 3).then(|| args.iter().filter_map(|a| a.parse::<f32>().ok()).collect());
                        let p = match given.as_deref() {
                            Some([x, y, z]) => Some([*x, *y, *z]),
                            Some(_) => None,
                            None => here,
                        };
                        match p {
                            None => "No position: give x y z or wait for yours".into(),
                            Some(_) if d.points.len() >= MAX_POINTS => format!("A track has at most {MAX_POINTS} points"),
                            Some(p) if d.points.last().is_some_and(|l| dist(*l, p) < MIN_GAP_M) => format!("Too close to the last point (at least {MIN_GAP_M:.0} m)"),
                            Some(p) => {
                                d.points.push(p);
                                format!("Point {} added{}", d.points.len(), if d.points.len() == 1 { " (the start line)" } else { "" })
                            }
                        }
                    }
                    "undo" => {
                        if d.points.pop().is_some() { format!("{} points left", d.points.len()) } else { "No points yet".into() }
                    }
                    "laps" => {
                        let laps = args.first().and_then(|a| a.parse::<u8>().ok()).unwrap_or(0).min(20);
                        d.laps = laps;
                        if laps == 0 { "A sprint (start to finish)".into() } else { format!("{laps} laps round the points") }
                    }
                    _ => {
                        let d = d.clone();
                        let key = self.race_key(sender);
                        let lower = d.name.to_lowercase();
                        let mine = self.races.book.tracks.values().filter(|t| t.author == key).count();
                        let replacing = self.races.book.tracks.get(&lower);
                        if let Some(p) = track_problem(&d.name, &d.points) {
                            format!("Can't save: {p}")
                        } else if replacing.is_some_and(|t| t.author != key) {
                            "Someone else has a track by that name".into()
                        } else if replacing.is_none() && (mine >= MAX_TRACKS_EACH || self.races.book.tracks.len() >= MAX_TRACKS) {
                            format!("Track limit reached ({MAX_TRACKS_EACH} each, {MAX_TRACKS} on the server)")
                        } else {
                            let n = d.points.len();
                            self.races.book.tracks.insert(lower.clone(), Track { name: d.name.clone(), author: key, laps: d.laps, points: d.points });
                            self.races.book.best.remove(&lower);
                            self.races.book.save();
                            self.races.drafts.remove(&sender);
                            self.cfg.logger.info(format!("[race] {} saved track '{}' ({n} points)", self.name_of(sender), d.name));
                            match self.races.book.save_error.take() {
                                Some(e) => format!("Saved for now, but {e}"),
                                None => format!("Track '{}' saved ({n} points)", d.name),
                            }
                        }
                    }
                }
            }
            _ => {
                let name = args.join(" ").to_lowercase();
                let key = self.race_key(sender);
                match self.races.book.tracks.get(&name) {
                    None => "No such track".into(),
                    Some(t) if t.author != key && perms & perm::RULES == 0 => "Only its maker or staff can delete it".into(),
                    Some(_) if self.races.running.iter().any(|r| r.track.name.to_lowercase() == name) => "A race is on it right now".into(),
                    Some(_) => {
                        self.races.book.tracks.remove(&name);
                        self.races.book.best.remove(&name);
                        self.races.book.save();
                        "Track deleted".into()
                    }
                }
            }
        };
        self.tell(sender, &text, now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn straight(n: usize) -> Track {
        Track { name: "Test".into(), author: "a".into(), laps: 0, points: (0..n).map(|i| [0.0, 100.0 * i as f32, 10.0]).collect() }
    }

    #[test]
    fn sprint_and_lap_checkpoints() {
        let t = straight(3);
        assert_eq!(t.checkpoint_count(0), 2);
        assert_eq!(t.checkpoint(0, 1), Some([0.0, 200.0, 10.0]));
        assert_eq!(t.checkpoint(0, 2), None);
        assert_eq!(t.checkpoint_count(2), 6);
        assert_eq!(t.checkpoint(2, 2), Some([0.0, 0.0, 10.0]), "a lap ends on the start line");
        assert_eq!(t.checkpoint(2, 5), Some([0.0, 0.0, 10.0]), "and so does the race");
    }

    #[test]
    fn grid_is_behind_the_line_facing_the_first_checkpoint() {
        let t = straight(2); // the track goes north (+y)
        let (p0, h) = t.grid(0);
        let (p1, _) = t.grid(1);
        let (p2, _) = t.grid(2);
        assert!((h - 0.0).abs() < 0.01 || (h - 360.0).abs() < 0.01, "north is heading 0, got {h}");
        assert!((p0[1] + GRID_BACK_M).abs() < 0.01 && (p0[0] + p1[0]).abs() < 0.01 && (p0[0] - p1[0]).abs() > 4.0);
        assert!((p2[1] + GRID_BACK_M + GRID_ROW_M).abs() < 0.01, "second row further back");
        let east = Track { points: vec![[0.0, 0.0, 0.0], [100.0, 0.0, 0.0]], ..straight(2) };
        assert!((east.grid(0).1 - 270.0).abs() < 0.01, "east is 270 in the game's headings");
    }

    #[test]
    fn track_rules() {
        assert!(track_problem("ok track", &straight(3).points).is_none());
        assert!(track_problem("x", &straight(3).points).is_some());
        assert!(track_problem("bad:name", &straight(3).points).is_some());
        assert!(track_problem("ok", &straight(1).points).is_some());
        assert!(track_problem("ok", &[[0.0; 3], [0.0, 5.0, 0.0]]).is_some(), "too close");
        assert!(track_problem("ok", &[[0.0; 3], [f32::NAN, 50.0, 0.0]]).is_some());
    }

    #[test]
    fn book_saves_and_loads() {
        let dir = std::env::temp_dir().join(format!("vl_races_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let f = dir.join("races.txt");
        let _ = std::fs::remove_file(&f);
        let mut b = TrackBook::load(Some(f.clone()));
        b.tracks.insert("test".into(), straight(4));
        b.best.insert("test".into(), (83_456, "Ana".into()));
        b.save();
        let back = TrackBook::load(Some(f));
        assert_eq!(back.tracks.get("test"), Some(&straight(4)));
        assert_eq!(back.best.get("test"), Some(&(83_456, "Ana".into())));
    }

    mod sim {
        //! Races with simulated players over the server's real packet path.
        use super::super::*;
        use super::straight;
        use crate::config::Config;
        use crate::server::testkit::{self, join, session};
        use crate::session_events::SessionEvent;
        use vicelink_mp_proto::{ByeReason, EventPayload, PlayerState, pflag};

        /// Simulated players and their packet counters.
        pub struct Sim {
            pub srv: Server,
            pub t: Instant,
            state_seq: [u16; 16],
            ev_seq: [u16; 16],
        }

        impl Sim {
            pub fn new() -> Self {
                let t = Instant::now();
                let mut srv = Server::new(Config::default(), t);
                srv.races.book.tracks.insert("test".into(), straight(3));
                Self { srv, t, state_seq: [10; 16], ev_seq: [0; 16] }
            }

            pub fn join(&mut self, n: u8, name: &str) -> u16 {
                self.ev_seq[n as usize] = 0;
                self.state_seq[n as usize] = 10;
                join(&mut self.srv, n, name, caps::ALL_V3 | caps::RACE, self.t)
            }

            pub fn later(&mut self, ms: u64) {
                self.t += Duration::from_millis(ms);
            }

            /// Player `n` in a car at `pos`.
            pub fn drive(&mut self, n: u8, pos: [f32; 3]) -> Vec<Datagram> {
                let st = PlayerState { pos, flags: pflag::IN_VEHICLE, vehicle_net_id: 0x100 + u32::from(n), ..PlayerState::default() };
                self.state_seq[n as usize] += 1;
                testkit::at_state(&mut self.srv, n, st, self.state_seq[n as usize], self.t)
            }

            /// Player `n` on foot at `pos`.
            pub fn walk(&mut self, n: u8, pos: [f32; 3]) -> Vec<Datagram> {
                self.state_seq[n as usize] += 1;
                testkit::at(&mut self.srv, n, pos, self.state_seq[n as usize], self.t)
            }

            pub fn say(&mut self, n: u8, text: &str) -> Vec<Datagram> {
                let seq = self.ev_seq[n as usize];
                self.ev_seq[n as usize] += 1;
                testkit::say(&mut self.srv, n, seq, text, self.t)
            }

            pub fn tick(&mut self) -> Vec<Datagram> {
                self.srv.race_tick(self.t)
            }

            /// Drives player `n` to its grid spot in race `ri` and says ready.
            pub fn drive_to_grid(&mut self, n: u8, id: u16) -> Vec<Datagram> {
                let r = self.srv.races.of(id).expect("in a race");
                let (spot, _) = r.track.grid(r.racer(id).unwrap().slot);
                let mut out = self.drive(n, spot);
                out.extend(self.say(n, "/race ready"));
                out
            }

            pub fn race_id(&self, id: u16) -> u32 {
                self.srv.races.of(id).expect("in a race").id
            }
        }

        pub fn lines(out: &[Datagram], n: u8) -> Vec<String> {
            testkit::lines(out, n)
        }

        fn has_line(out: &[Datagram], n: u8, part: &str) -> bool {
            lines(out, n).iter().any(|l| l.contains(part))
        }

        /// The 3-player group race the user asked for: invite two at once, both say yes, grid,
        /// count, checkpoints in order, places, results to the world, everyone back.
        #[test]
        fn three_players_group_invite_race_to_the_finish() {
            let mut s = Sim::new();
            let (a, b, c) = (s.join(1, "Ana"), s.join(2, "Bo"), s.join(3, "Cy"));
            let d = s.join(4, "Di"); // not racing
            for n in 1..=4 {
                let _ = s.walk(n, [5.0 * f32::from(n), -50.0, 10.0]);
            }
            let out = s.say(1, "/race open Test");
            assert!(has_line(&out, 1, "is open"), "{:?}", lines(&out, 1));
            assert!(session(&out, 4).contains(&SessionEvent::ZoneHidden { player: a }), "the world stops seeing the organizer");
            assert!(session(&out, 1).iter().any(|e| matches!(e, SessionEvent::RaceTrack { points, .. } if points.len() == 3)));
            let rid = s.race_id(a);
            let out = s.say(1, "/race invite Bo Cy Di Ana nobody");
            for n in [2, 3, 4] {
                assert!(session(&out, n).iter().any(|e| matches!(e, SessionEvent::RaceInvite { race, from, .. } if *race == rid && *from == a)), "player {n} invited");
            }
            assert!(has_line(&out, 1, "Not invited: Ana: that's you; nobody: no such player"), "{:?}", lines(&out, 1));
            let out = s.say(4, "/race deny not now");
            assert!(has_line(&out, 1, "Di: not now"));
            let out = s.say(2, "/race accept");
            assert!(session(&out, 2).iter().any(|e| matches!(e, SessionEvent::RaceGrid { race, .. } if *race == rid)));
            assert!(session(&out, 1).iter().any(|e| matches!(e, SessionEvent::RaceLobby { players, .. } if players.contains(&(b, race_status::ON_WAY)) && players.contains(&(c, race_status::PENDING)))));
            let _ = s.say(3, "/race yes");
            assert_eq!(s.srv.dimension_of(b), s.srv.dimension_of(a));
            assert_eq!(s.srv.dimension_of(d), WORLD);
            // Not at the grid: not ready.
            let out = s.say(3, "/race ready");
            assert!(has_line(&out, 3, "grid first"));
            for (n, id) in [(1, a), (2, b), (3, c)] {
                let _ = s.drive_to_grid(n, id);
            }
            s.later(100);
            let out = s.tick();
            assert!(session(&out, 1).iter().any(|e| matches!(e, SessionEvent::RaceCountdown { ms: 5000, .. })), "all set: the count starts");
            // A claim before GO is refused.
            let out = s.say(2, &format!("/race cp {rid} 0"));
            assert!(session(&out, 2).contains(&SessionEvent::RaceProgress { race: rid, next: 0, ok: false }));
            s.later(5_000);
            let _ = s.tick();
            assert_eq!(s.srv.races.running[0].stage, Stage::Running);
            // Nobody hurts a racer, a racer hurts nobody.
            assert!(s.srv.race_blocks_hit(d, a) && s.srv.race_blocks_hit(a, d));
            let t = straight(3);
            // Bo: checkpoint 1 out of order, then far away, then right.
            let out = s.say(2, &format!("/race cp {rid} 1"));
            assert!(session(&out, 2).contains(&SessionEvent::RaceProgress { race: rid, next: 0, ok: false }), "in order only");
            let out = s.say(2, &format!("/race cp {rid} 0"));
            assert!(session(&out, 2).contains(&SessionEvent::RaceProgress { race: rid, next: 0, ok: false }), "still at the grid, 100 m off");
            let order = [(2u8, b), (1, a), (3, c)];
            for k in 0..2 {
                for (n, _) in order {
                    s.later(1_500);
                    let _ = s.drive(n, t.checkpoint(0, k).unwrap());
                    let _ = s.tick();
                    let out = s.say(n, &format!("/race cp {rid} {k}"));
                    assert!(session(&out, n).contains(&SessionEvent::RaceProgress { race: rid, next: k as u16 + 1, ok: true }), "player {n} cp {k}");
                    if k == 1 {
                        let place = order.iter().position(|(m, _)| *m == n).unwrap() as u8 + 1;
                        let id = order[place as usize - 1].1;
                        if place < 3 {
                            assert!(session(&out, 1).iter().any(|e| matches!(e, SessionEvent::RaceFinish { player, place: p, .. } if *player == id && *p == place)));
                        } else {
                            // The last one in ends the race: results and everyone back.
                            for (m, _) in order {
                                assert!(session(&out, m).iter().any(|e| matches!(e, SessionEvent::RaceEnd { reason, .. } if reason.starts_with("Everyone finished"))), "{m}");
                            }
                            assert!(lines(&out, 4).iter().any(|l| l.starts_with("Race 'Test': 1. Bo") && l.contains("2. Ana") && l.contains("3. Cy")), "{:?}", lines(&out, 4));
                            assert!(session(&out, 4).contains(&SessionEvent::ZoneShown { player: a }));
                        }
                    }
                }
            }
            assert!(s.srv.races.running.is_empty());
            assert!([a, b, c].iter().all(|id| s.srv.dimension_of(*id) == WORLD));
            assert_eq!(s.srv.races.book.best.get("test").map(|(_, who)| who.as_str()), Some("Bo"));
        }

        #[test]
        fn a_public_race_is_offered_to_the_world_and_waits_its_window() {
            let mut s = Sim::new();
            let (a, b) = (s.join(1, "Ana"), s.join(2, "Bo"));
            let _c = s.join(3, "Cy");
            for n in 1..=3 {
                let _ = s.walk(n, [5.0 * f32::from(n), -50.0, 10.0]);
            }
            let out = s.say(1, "/race open public Test laps 2");
            let rid = s.race_id(a);
            for n in [2, 3] {
                assert!(session(&out, n).iter().any(|e| matches!(e, SessionEvent::RacePublic { race, secs: 60, .. } if *race == rid)), "{n} offered");
            }
            assert_eq!(s.srv.races.running[0].laps, 2);
            let _ = s.say(2, "/race join");
            for (n, id) in [(1, a), (2, b)] {
                let _ = s.drive_to_grid(n, id);
            }
            s.later(1_000);
            let out = s.tick();
            assert!(!session(&out, 1).iter().any(|e| matches!(e, SessionEvent::RaceCountdown { .. })), "a public race waits for its window");
            s.later(45_000);
            for (n, id) in [(1, a), (2, b)] {
                let _ = s.drive_to_grid(n, id);
            }
            let out = s.tick();
            assert!(session(&out, 3).iter().any(|e| matches!(e, SessionEvent::RacePublic { secs, .. } if *secs <= 15)), "offered again near the end");
            s.later(15_000);
            for (n, id) in [(1, a), (2, b)] {
                let _ = s.drive_to_grid(n, id);
            }
            let out = s.tick();
            assert!(session(&out, 2).iter().any(|e| matches!(e, SessionEvent::RaceCountdown { .. })));
        }

        /// 0.25.0 test: opening a race on a server with people sync sent the organizer an event
        /// that never encodes; the grid and everything after it never came (no way to start).
        #[test]
        fn the_organizer_gets_the_grid_on_a_server_with_people_sync() {
            let mut s = Sim::new();
            s.srv.cfg.npc_sync = true;
            let all = caps::ALL_V3 | caps::RACE | caps::NPC_SYNC | caps::NPC_FULL;
            let a = join(&mut s.srv, 1, "Ana", all, s.t);
            let _b = join(&mut s.srv, 2, "Bo", all, s.t);
            let _ = s.walk(1, [0.0, -50.0, 10.0]);
            let out = s.say(1, "/race open Test public");
            assert!(session(&out, 1).iter().any(|e| matches!(e, SessionEvent::RaceGrid { .. })), "{:?}", session(&out, 1));
            let i = s.srv.clients.iter().position(|c| c.id == a).unwrap();
            assert!(s.srv.clients[i].reliable.take_refused().is_empty());
            let out = s.say(2, "/race join 1");
            assert!(session(&out, 2).iter().any(|e| matches!(e, SessionEvent::RaceGrid { .. })), "{:?}", session(&out, 2));
        }

        #[test]
        fn declines_call_it_off_with_the_reason_and_repeat_invites_are_held() {
            let mut s = Sim::new();
            let (a, _b) = (s.join(1, "Ana"), s.join(2, "Bo"));
            let _ = s.walk(1, [0.0, -50.0, 10.0]);
            let _ = s.walk(2, [5.0, -50.0, 10.0]);
            let _ = s.say(1, "/race open Test");
            let _ = s.say(1, "/race invite Bo");
            let out = s.say(1, "/race invite Bo");
            assert!(has_line(&out, 1, "Bo: invited a moment ago"));
            let _ = s.say(2, "/race no");
            let out = s.tick();
            assert!(session(&out, 1).iter().any(|e| matches!(e, SessionEvent::RaceEnd { reason, .. } if reason.contains("nobody else is coming"))), "{:?}", session(&out, 1));
            assert_eq!(s.srv.dimension_of(a), WORLD);
            // Third no from the same player: no more invitations from Ana for a while.
            for _ in 0..2 {
                s.later(31_000);
                let _ = s.say(1, "/race open Test");
                let _ = s.say(1, "/race invite Bo");
                let _ = s.say(2, "/race no");
                let _ = s.tick();
            }
            s.later(31_000);
            let _ = s.say(1, "/race open Test");
            let out = s.say(1, "/race invite Bo");
            assert!(has_line(&out, 1, "said no too often"), "{:?}", lines(&out, 1));
        }

        #[test]
        fn no_answer_and_no_show_end_in_time_with_a_reason() {
            let mut s = Sim::new();
            let (a, _b, c) = (s.join(1, "Ana"), s.join(2, "Bo"), s.join(3, "Cy"));
            for n in 1..=3 {
                let _ = s.walk(n, [5.0 * f32::from(n), -50.0, 10.0]);
            }
            let _ = s.say(1, "/race open Test");
            let _ = s.say(1, "/race invite Bo Cy");
            let _ = s.say(3, "/race accept");
            let _ = s.drive_to_grid(1, a);
            s.later(31_000);
            let out = s.tick();
            assert!(session(&out, 1).iter().any(|e| matches!(e, SessionEvent::RaceLobby { players, .. } if players.iter().any(|(_, st)| *st == race_status::DECLINED))), "Bo did not answer");
            assert!(has_line(&out, 1, "No answer from Bo (/race reinvite"), "{:?}", lines(&out, 1));
            let out = s.say(1, "/race reinvite");
            assert!(session(&out, 2).iter().any(|e| matches!(e, SessionEvent::RaceInvite { .. })), "Bo asked once more");
            let out = s.say(1, "/race reinvite");
            assert!(has_line(&out, 1, "only once"));
            let _ = s.say(2, "/race no");
            s.later(15_000);
            let out = s.tick();
            assert!(session(&out, 3).iter().any(|e| matches!(e, SessionEvent::RaceEnd { reason, .. } if reason.contains("didn't reach the start"))), "Cy never came");
            assert_eq!(s.srv.dimension_of(c), WORLD);
            assert!(session(&out, 1).iter().any(|e| matches!(e, SessionEvent::RaceEnd { reason, .. } if reason.contains("nobody else is coming"))), "Ana alone: called off");
            assert!(s.srv.races.running.is_empty());
            // A public race nobody joins ends when its window closes.
            let _ = s.say(1, "/race open Test public");
            let _ = s.drive_to_grid(1, a);
            s.later(PUBLIC_WINDOW.as_millis() as u64);
            let _ = s.drive_to_grid(1, a);
            let out = s.tick();
            assert!(session(&out, 1).iter().any(|e| matches!(e, SessionEvent::RaceEnd { reason, .. } if reason.contains("nobody joined"))), "{:?}", session(&out, 1));
        }

        #[test]
        fn a_jump_sends_a_racer_back_and_three_put_them_out() {
            let mut s = Sim::new();
            let (a, b) = (s.join(1, "Ana"), s.join(2, "Bo"));
            let _ = s.walk(1, [0.0, -50.0, 10.0]);
            let _ = s.walk(2, [5.0, -50.0, 10.0]);
            let _ = s.say(1, "/race open Test");
            let _ = s.say(1, "/race invite Bo");
            let _ = s.say(2, "/race accept");
            let _ = s.drive_to_grid(1, a);
            let _ = s.drive_to_grid(2, b);
            let _ = s.tick();
            s.later(5_000);
            let _ = s.tick();
            let rid = s.race_id(b);
            let grid = s.srv.races.of(b).unwrap().track.grid(1).0;
            for jump in 1..=3 {
                s.later(300);
                let _ = s.drive(2, grid); // where a reset puts them: not a jump
                let _ = s.tick();
                s.later(300);
                let _ = s.drive(2, [1_000.0 * jump as f32, 3_000.0, 10.0]);
                let out = s.tick();
                if jump < 3 {
                    assert!(session(&out, 2).contains(&SessionEvent::RaceBack { race: rid, next: 0 }), "jump {jump}");
                    s.later(3_100);
                } else {
                    assert!(session(&out, 2).iter().any(|e| matches!(e, SessionEvent::RaceEnd { reason, .. } if reason.contains("3 times"))));
                }
            }
            assert!(s.srv.races.of(b).is_none());
            // Ana was alone: the race ends... no, it keeps running for her; she may still finish.
            assert!(s.srv.races.of(a).is_some());
        }

        #[test]
        fn out_of_the_car_too_long_sends_back() {
            let mut s = Sim::new();
            let (a, b) = (s.join(1, "Ana"), s.join(2, "Bo"));
            let _ = s.walk(1, [0.0, -50.0, 10.0]);
            let _ = s.walk(2, [5.0, -50.0, 10.0]);
            let _ = s.say(1, "/race open Test");
            let _ = s.say(1, "/race invite Bo");
            let _ = s.say(2, "/race accept");
            let _ = s.drive_to_grid(1, a);
            let _ = s.drive_to_grid(2, b);
            let _ = s.tick();
            s.later(5_000);
            let _ = s.tick();
            let spot = s.srv.races.of(b).unwrap().track.grid(1).0;
            let _ = s.walk(2, spot);
            s.later(300);
            let _ = s.tick();
            s.later(3_100);
            let _ = s.walk(2, spot);
            let out = s.tick();
            assert!(session(&out, 2).iter().any(|e| matches!(e, SessionEvent::RaceBack { .. })));
        }

        #[test]
        fn a_racer_who_drops_out_comes_back_with_their_checkpoints() {
            let mut s = Sim::new();
            let (a, b) = (s.join(1, "Ana"), s.join(2, "Bo"));
            let _ = s.walk(1, [0.0, -50.0, 10.0]);
            let _ = s.walk(2, [5.0, -50.0, 10.0]);
            let _ = s.say(1, "/race open Test");
            let _ = s.say(1, "/race invite Bo");
            let _ = s.say(2, "/race accept");
            let _ = s.drive_to_grid(1, a);
            let _ = s.drive_to_grid(2, b);
            let _ = s.tick();
            s.later(5_000);
            let _ = s.tick();
            let rid = s.race_id(b);
            let cp0 = straight(3).checkpoint(0, 0).unwrap();
            s.later(2_000);
            let _ = s.drive(2, cp0);
            let _ = s.say(2, &format!("/race cp {rid} 0"));
            let idx = s.srv.clients.iter().position(|c| c.id == b).unwrap();
            let _ = s.srv.remove_client(idx, ByeReason::Timeout, s.t);
            assert!(s.srv.races.of(a).is_some(), "the race goes on");
            s.later(10_000);
            let b2 = s.join(5, "Bo");
            assert_eq!(s.srv.races.of(b2).and_then(|r| r.racer(b2)).map(|r| r.next), Some(1), "back with checkpoint 0 passed");
            assert_eq!(s.srv.dimension_of(b2), s.srv.dimension_of(a));
        }

        #[test]
        fn an_older_mod_is_never_invited_and_tracks_are_made_by_driving() {
            let mut s = Sim::new();
            let a = s.join(1, "Ana");
            let _old = join(&mut s.srv, 2, "Old", caps::ALL_V3, s.t);
            let _ = s.walk(1, [0.0, 0.0, 10.0]);
            let _ = s.say(1, "/race open Test");
            let out = s.say(1, "/race invite Old");
            assert!(has_line(&out, 1, "Old: can't race (older mod)"), "{:?}", lines(&out, 1));
            let _ = s.say(1, "/race leave");
            assert_eq!(s.srv.dimension_of(a), WORLD);
            let _ = s.say(1, "/race new Dock Run");
            let out = s.say(1, "/race point");
            assert!(has_line(&out, 1, "Point 1 added (the start line)"));
            let _ = s.walk(1, [0.0, 5.0, 10.0]);
            let out = s.say(1, "/race point");
            assert!(has_line(&out, 1, "Too close"));
            let _ = s.walk(1, [0.0, 150.0, 10.0]);
            let _ = s.say(1, "/race point");
            let out = s.say(1, "/race save");
            assert!(has_line(&out, 1, "Track 'Dock Run' saved (2 points)"), "{:?}", lines(&out, 1));
            assert!(s.srv.races.book.tracks.contains_key("dock run"));
            let _ = ByeReason::Leaving;
        }

        #[test]
        fn a_hit_on_a_racer_is_refused_and_logged_with_the_reason() {
            let mut s = Sim::new();
            let lines = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
            let l = lines.clone();
            s.srv.cfg.logger = crate::Logger::with_callback(move |_, m| l.lock().unwrap().push(m.to_owned()));
            let (a, _b) = (s.join(1, "Ana"), s.join(2, "Bo"));
            let _ = s.walk(1, [0.0, -50.0, 10.0]);
            let _ = s.walk(2, [5.0, -50.0, 10.0]);
            let _ = s.say(1, "/race open Test");
            let hit = EventPayload::PlayerHit { victim_id: a, damage: 20, weapon_hash: 1, bone: 0 };
            let seq = s.ev_seq[2];
            s.ev_seq[2] += 1;
            let out = testkit::send(&mut s.srv, 2, seq, hit, s.t);
            assert!(!testkit::events(&out, 1).iter().any(|e| matches!(e.payload, EventPayload::PlayerHit { .. })), "refused");
            s.later(61_000);
            let _ = s.srv.tick(s.t);
            let got = lines.lock().unwrap().clone();
            assert!(got.iter().any(|l| l.starts_with("[pvp] hits refused") && l.contains("Bo -> Ana: 1 (racing)")), "{got:?}");
        }

        #[test]
        fn races_off_refuses() {
            let mut s = Sim::new();
            s.srv.cfg.races = false;
            let _ = s.join(1, "Ana");
            let out = s.say(1, "/race open Test");
            assert!(has_line(&out, 1, "Races are off"));
            let _ = EventPayload::Chat { text: String::new() };
        }
    }

    #[test]
    fn clock_text() {
        assert_eq!(clock(83_456), "1:23.5");
        assert_eq!(clock(5_000), "0:05.0");
    }
}
