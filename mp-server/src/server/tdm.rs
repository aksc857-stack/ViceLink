// SPDX-License-Identifier: GPL-3.0-or-later
//! Team Deathmatch (0.25.0). The server is the referee: who is in the match, on which team, the
//! score, the clock and the end. The mod draws it, gives the weapon sets, and picks where each
//! player comes back after a death from the map's points (see `mp/src/tdm.rs`).
//!
//! - **Opening**: `/tdm open [map] [kills N] [minutes N]`; one match at a time. Everyone whose mod
//!   knows matches is told (`TdmOpen`) and joins with `/tdm join`.
//! - **Teams**: a joining player goes to the smaller team. `/tdm team` asks for the other one: in
//!   the lobby it is at once, in the fight at the next death, and only when it keeps the teams
//!   even (never in the last [`SWITCH_LOCK`]). When a leave leaves one team two or more players
//!   bigger, its player with the fewest kills moves at their next death.
//! - **Start**: everyone ready, or `/tdm start` from the organizer, or [`LOBBY_MAX`]; two players at
//!   least. Everyone moves to the match's own dimension (no traffic, nobody else) and is sent the
//!   map; the mod travels to its team's side. Once all are there (or [`GATHER_MAX`]), a
//!   [`COUNTDOWN`] holds them still, then the fight starts.
//! - **Fight**: hits count only between the two teams, never inside one (the server drops them).
//!   A death by an enemy is a point for their team; a fall or a death by your own hand is a death
//!   for you and no point for anyone. A death sent twice within [`DEATH_GAP`] counts once.
//! - **End**: a team reaches the kill target, the time runs out (more kills wins, even is a draw),
//!   one team stays empty for [`EMPTY_GRACE`], fewer than two are left, or `/tdm end` (organizer or
//!   staff). Everyone gets the result and goes back to the shared world.
//! - **Late join**: allowed until [`LATE_CUTOFF`] before the end.
//! - **Maps** are kept in `tdm_maps.txt`; [`builtin_maps`] are always there. `/tdm map new <name>`,
//!   `/tdm map a` / `b` (a spawn point where you stand), `/tdm map undo`, `/tdm map radius N`,
//!   `/tdm map save`.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use vicelink_mp_proto::caps;

use super::dimension::WORLD;
use super::{Datagram, Server};
use crate::session_events::{
    encode_tdm_board, encode_tdm_countdown, encode_tdm_end, encode_tdm_left, encode_tdm_loadouts, encode_tdm_lobby, encode_tdm_open, encode_tdm_points,
    encode_tdm_score, encode_tdm_setup, encode_tdm_team, perm, tdm_team,
};

/// The lobby starts by itself after this, with whoever is in it.
pub const LOBBY_MAX: Duration = Duration::from_secs(120);
/// Everyone ready does not start it before this (so others can still join).
pub const LOBBY_MIN: Duration = Duration::from_secs(15);
/// Longest wait for everyone to reach their side before the count.
pub const GATHER_MAX: Duration = Duration::from_secs(30);
/// Close enough to the area's middle to count as there.
const THERE_SLACK_M: f32 = 40.0;
pub const COUNTDOWN: Duration = Duration::from_secs(5);
/// No joining in the last two minutes, no team switch either.
pub const LATE_CUTOFF: Duration = Duration::from_secs(120);
pub const SWITCH_LOCK: Duration = Duration::from_secs(120);
/// Two deaths of one player closer than this are one death sent twice.
pub const DEATH_GAP: Duration = Duration::from_secs(3);
/// A team empty this long loses.
pub const EMPTY_GRACE: Duration = Duration::from_secs(30);
/// The score and the clock go out this often (and at every kill).
const SCORE_EVERY: Duration = Duration::from_secs(10);
/// The lobby goes out this often while it waits.
const LOBBY_EVERY: Duration = Duration::from_secs(5);
const DIMENSION_BASE: u32 = 0x5444_0000;
pub const MAX_POINTS: usize = 32;
pub const MAX_MAPS: usize = 30;
/// The area is at least this wide around its middle, and at most.
pub const AREA_MIN_M: f32 = 120.0;
pub const AREA_MAX_M: f32 = 1500.0;
/// Room around the spawn points when the map gives no radius.
const AREA_PAD_M: f32 = 90.0;

/// A Team Deathmatch map: each team's spawn points and the play area.
#[derive(Clone, Debug, PartialEq)]
pub struct Map {
    pub name: String,
    /// Player key of whoever saved it (`builtin` for ours).
    pub author: String,
    pub points: [Vec<[f32; 3]>; 2],
    /// The area's radius around its middle; 0 = from the points.
    pub radius: f32,
}

impl Map {
    /// The middle of all spawn points.
    pub fn center(&self) -> [f32; 3] {
        let all: Vec<&[f32; 3]> = self.points.iter().flatten().collect();
        let n = all.len().max(1) as f32;
        let mut c = [0.0; 3];
        for p in &all {
            for k in 0..3 {
                c[k] += p[k] / n;
            }
        }
        c
    }

    pub fn area_radius(&self) -> f32 {
        if self.radius > 0.0 {
            return self.radius.clamp(AREA_MIN_M, AREA_MAX_M);
        }
        let c = self.center();
        let far = self.points.iter().flatten().map(|p| flat(*p, c)).fold(0.0, f32::max);
        (far + AREA_PAD_M).clamp(AREA_MIN_M, AREA_MAX_M)
    }
}

/// Why a map can't be used (`None`: fine).
pub fn map_problem(name: &str, points: &[Vec<[f32; 3]>; 2]) -> Option<String> {
    let n = name.trim();
    if n.is_empty() || n.chars().count() > 40 || n.contains(['\t', '\n', '|']) {
        return Some("a name of 1 to 40 letters".into());
    }
    if points.iter().any(Vec::is_empty) {
        return Some("each team needs a spawn point (/tdm map a, /tdm map b)".into());
    }
    if points.iter().any(|t| t.len() > MAX_POINTS) {
        return Some(format!("at most {MAX_POINTS} points a team"));
    }
    if points.iter().flatten().any(|p| !p.iter().all(|v| v.is_finite())) {
        return Some("a point is not a place".into());
    }
    None
}

/// Maps every server has. Street Trash III: the zombie city of the game's arcade game, built far
/// outside the map; its two points are where the game itself puts the player (the
/// `arcadegamesurvivor` script: the player's spot and the hero's start), 250 m apart, one side
/// each. The mod adds spots where players stood during the match (see `mp/src/tdm.rs`).
pub fn builtin_maps() -> Vec<Map> {
    vec![Map {
        name: "Street Trash III".into(),
        author: "builtin".into(),
        points: [vec![[2069.77, -6574.55, 151.48]], vec![[2317.853, -6543.387, 189.738]]],
        radius: 0.0,
    }]
}

pub fn flat(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)).sqrt()
}

#[derive(Default)]
pub struct MapBook {
    pub maps: BTreeMap<String, Map>,
    file: Option<PathBuf>,
    pub save_error: Option<String>,
}

fn points_text(pts: &[[f32; 3]]) -> String {
    pts.iter().map(|p| format!("{:.2},{:.2},{:.2}", p[0], p[1], p[2])).collect::<Vec<_>>().join(";")
}

fn parse_points(s: &str) -> Option<Vec<[f32; 3]>> {
    s.split(';')
        .filter(|x| !x.is_empty())
        .map(|p| {
            let v: Vec<f32> = p.split(',').filter_map(|x| x.trim().parse().ok()).collect();
            (v.len() == 3).then(|| [v[0], v[1], v[2]])
        })
        .collect()
}

impl MapBook {
    /// The built-in maps, then the server's own from `file` (a saved map by a built-in name
    /// replaces it).
    pub fn load(file: Option<PathBuf>) -> Self {
        let mut book = Self { file, ..Self::default() };
        for m in builtin_maps() {
            book.maps.insert(m.name.to_lowercase(), m);
        }
        let Some(text) = book.file.as_ref().and_then(|f| std::fs::read_to_string(f).ok()) else { return book };
        for line in text.lines() {
            let f: Vec<&str> = line.split('\t').collect();
            if let ["map", name, author, radius, a, b] = f[..]
                && let (Some(a), Some(b), Ok(radius)) = (parse_points(a), parse_points(b), radius.parse::<f32>())
                && map_problem(name, &[a.clone(), b.clone()]).is_none()
                && book.maps.len() < MAX_MAPS
            {
                book.maps.insert(name.to_lowercase(), Map { name: name.into(), author: author.into(), points: [a, b], radius: if radius.is_finite() { radius.max(0.0) } else { 0.0 } });
            }
        }
        book
    }

    pub fn save(&mut self) {
        let Some(f) = self.file.clone() else { return };
        let mut text = String::from("; Vice Link Team Deathmatch maps: map, name, author, radius (0 = from the points), team A x,y,z;..., team B x,y,z;...\n");
        for m in self.maps.values().filter(|m| m.author != "builtin") {
            text.push_str(&format!("map\t{}\t{}\t{:.0}\t{}\t{}\n", m.name, m.author.replace(['\t', '\n'], " "), m.radius, points_text(&m.points[0]), points_text(&m.points[1])));
        }
        if let Err(e) = crate::fsutil::write_atomic(&f, text.as_bytes()) {
            self.save_error = Some(format!("could not save {}: {e}", f.display()));
        }
    }

    /// The map named `name` (case and leading part are enough), or the first one.
    pub fn find(&self, name: &str) -> Option<&Map> {
        let n = name.trim().to_lowercase();
        if n.is_empty() {
            return self.maps.values().next();
        }
        self.maps.get(&n).or_else(|| self.maps.values().find(|m| m.name.to_lowercase().starts_with(&n)))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Lobby,
    /// Everyone travels to their side.
    Gather,
    Countdown,
    Fight,
}

#[derive(Clone, Debug)]
pub struct Fighter {
    pub id: u16,
    pub team: u8,
    pub ready: bool,
    pub kills: u16,
    pub deaths: u16,
    pub joined: Instant,
    pub last_death: Option<Instant>,
    /// Changes team at the next death.
    pub switch_to: Option<u8>,
}

#[derive(Clone, Debug)]
pub struct Match {
    pub id: u32,
    pub dimension: u32,
    pub map: Map,
    pub organizer: u16,
    pub created: Instant,
    pub stage: Stage,
    pub stage_at: Instant,
    pub kills: u16,
    pub limit: Duration,
    pub fighters: Vec<Fighter>,
    pub score: [u16; 2],
    /// When the fight started (after the count).
    pub go: Option<Instant>,
    last_score: Option<Instant>,
    last_lobby: Option<Instant>,
    empty_since: [Option<Instant>; 2],
}

impl Match {
    pub fn fighter(&self, id: u16) -> Option<&Fighter> {
        self.fighters.iter().find(|f| f.id == id)
    }

    fn fighter_mut(&mut self, id: u16) -> Option<&mut Fighter> {
        self.fighters.iter_mut().find(|f| f.id == id)
    }

    pub fn count(&self, team: u8) -> usize {
        self.fighters.iter().filter(|f| f.team == team).count()
    }

    /// The team a newcomer goes to: the smaller one, else the one behind on kills, else A.
    pub fn smaller_team(&self) -> u8 {
        let (a, b) = (self.count(tdm_team::A), self.count(tdm_team::B));
        if a != b {
            return if a < b { tdm_team::A } else { tdm_team::B };
        }
        if self.score[1] < self.score[0] { tdm_team::B } else { tdm_team::A }
    }

    /// Time left in the fight (the whole limit before it starts).
    pub fn left(&self, now: Instant) -> Duration {
        match self.go {
            Some(go) => self.limit.saturating_sub(now.saturating_duration_since(go)),
            None => self.limit,
        }
    }

    pub fn fighting(&self) -> bool {
        self.stage == Stage::Fight
    }

    /// The best player: most kills, then fewest deaths, then who joined first.
    pub fn mvp(&self) -> Option<u16> {
        self.fighters.iter().filter(|f| f.kills > 0).max_by(|a, b| a.kills.cmp(&b.kills).then(b.deaths.cmp(&a.deaths)).then(b.joined.cmp(&a.joined))).map(|f| f.id)
    }

    fn board(&self) -> Vec<(u16, u8, u16, u16)> {
        let mut rows: Vec<(u16, u8, u16, u16)> = self.fighters.iter().map(|f| (f.id, f.team, f.kills, f.deaths)).collect();
        rows.sort_by(|a, b| b.2.cmp(&a.2).then(a.3.cmp(&b.3)));
        rows
    }
}

/// A map being made with `/tdm map`.
#[derive(Clone, Debug, Default)]
pub struct Draft {
    pub name: String,
    pub points: [Vec<[f32; 3]>; 2],
    pub radius: f32,
}

#[derive(Default)]
pub struct Tdm {
    pub book: MapBook,
    pub current: Option<Match>,
    next_id: u32,
    pub drafts: BTreeMap<u16, Draft>,
}

impl Tdm {
    pub fn new(file: Option<PathBuf>) -> Self {
        Self { book: MapBook::load(file), next_id: 1, ..Self::default() }
    }

    /// In the match (lobby included).
    pub fn of(&self, id: u16) -> Option<&Match> {
        self.current.as_ref().filter(|m| m.fighter(id).is_some())
    }

    /// Whether a hit from `a` on `b` may land, when either of them is in a match that has left the
    /// lobby: only between the two teams once it is fighting. `None`: not for this (other rules).
    pub fn hit_allowed(&self, a: u16, b: u16) -> Option<bool> {
        // The lobby waits in the shared world: the world's rules there.
        let m = self.current.as_ref().filter(|m| m.stage != Stage::Lobby)?;
        let (fa, fb) = (m.fighter(a), m.fighter(b));
        if fa.is_none() && fb.is_none() {
            return None;
        }
        Some(match (fa, fb) {
            (Some(x), Some(y)) => m.fighting() && x.team != y.team,
            _ => false,
        })
    }
}

fn team_name(t: u8) -> &'static str {
    if t == tdm_team::A { "Pink" } else { "Cyan" }
}

impl Server {
    fn tdm_capable(&self, id: u16) -> bool {
        self.clients.iter().any(|c| c.id == id && c.caps & caps::TDM != 0)
    }

    fn tdm_key(&self, id: u16) -> String {
        let c = self.clients.iter().find(|c| c.id == id);
        c.and_then(|c| c.number_key.clone()).unwrap_or_else(|| format!("name:{}", self.name_of(id).to_lowercase()))
    }

    /// Why `id` can't play a match now (`None`: free).
    fn tdm_busy(&self, id: u16) -> Option<String> {
        let name = self.name_of(id);
        if !self.tdm_capable(id) {
            return Some(format!("{name} can't play matches (older mod)"));
        }
        if self.tdm.of(id).is_some() {
            return Some(format!("{name} is in the match"));
        }
        if self.races.racing(id) {
            return Some(format!("{name} is in a race"));
        }
        if self.duels.of(id).is_some() {
            return Some(format!("{name} is in a duel"));
        }
        if self.clients.iter().any(|c| c.id == id && c.coop_story.0) {
            return Some(format!("{name} is on a story mission"));
        }
        None
    }

    fn tdm_send(&mut self, id: u16, payload: vicelink_mp_proto::EventPayload, now: Instant) -> Vec<Datagram> {
        self.send_event(id, 0, payload, now)
    }

    /// `payloads` to everyone in the match.
    fn tdm_tell_all(&mut self, payloads: &[vicelink_mp_proto::EventPayload], now: Instant) -> Vec<Datagram> {
        let ids: Vec<u16> = self.tdm.current.as_ref().map_or_else(Vec::new, |m| m.fighters.iter().map(|f| f.id).collect());
        let mut out = Vec::new();
        for id in ids {
            for p in payloads {
                out.extend(self.tdm_send(id, p.clone(), now));
            }
        }
        out
    }

    /// One chat line to everyone in the match.
    fn tdm_say_all(&mut self, line: &str, now: Instant) -> Vec<Datagram> {
        let ids: Vec<u16> = self.tdm.current.as_ref().map_or_else(Vec::new, |m| m.fighters.iter().map(|f| f.id).collect());
        let mut out = Vec::new();
        for id in ids {
            out.extend(self.tell(id, line, now));
        }
        out
    }

    fn tdm_lobby_lines(&self, now: Instant) -> Vec<vicelink_mp_proto::EventPayload> {
        let Some(m) = self.tdm.current.as_ref() else { return Vec::new() };
        let secs = m.created.checked_add(LOBBY_MAX).map_or(0, |e| e.saturating_duration_since(now).as_secs()) as u16;
        let rows: Vec<(u16, u8, bool)> = m.fighters.iter().map(|f| (f.id, f.team, f.ready)).collect();
        encode_tdm_lobby(m.id, secs, &rows)
    }

    fn tdm_score_line(&self, now: Instant) -> Option<vicelink_mp_proto::EventPayload> {
        let m = self.tdm.current.as_ref()?;
        Some(encode_tdm_score(m.id, m.score[0], m.score[1], m.left(now).as_secs() as u32))
    }

    /// Everything a player in the fight needs: the setup, the points, the weapon sets, the
    /// board and the score.
    fn tdm_send_setup(&mut self, id: u16, now: Instant) -> Vec<Datagram> {
        let Some(m) = self.tdm.current.as_ref() else { return Vec::new() };
        let Some(f) = m.fighter(id) else { return Vec::new() };
        let respawn_ms = u32::from(self.cfg.tdm_respawn_s) * 1000;
        let mut evs = vec![encode_tdm_setup(
            m.id,
            f.team,
            m.map.center(),
            m.map.area_radius(),
            respawn_ms,
            self.cfg.tdm_enemy_blips,
            m.kills,
            (m.limit.as_secs() / 60) as u16,
            &m.map.name,
        )];
        evs.extend(encode_tdm_points(m.id, tdm_team::A, &m.map.points[0]));
        evs.extend(encode_tdm_points(m.id, tdm_team::B, &m.map.points[1]));
        evs.extend(encode_tdm_loadouts(m.id, &self.cfg.tdm_loadouts));
        evs.extend(encode_tdm_board(m.id, &m.board()));
        evs.push(encode_tdm_score(m.id, m.score[0], m.score[1], m.left(now).as_secs() as u32));
        let mut out = Vec::new();
        for e in evs {
            out.extend(self.tdm_send(id, e, now));
        }
        out
    }

    /// `/tdm ...` from `sender`.
    pub(super) fn tdm_command(&mut self, sender: u16, rest: &str, perms: u32, now: Instant) -> Vec<Datagram> {
        if !self.cfg.tdm {
            return self.refuse(sender, "Team Deathmatch is off on this server", now);
        }
        let mut words = rest.split_whitespace();
        let sub = words.next().unwrap_or("").to_ascii_lowercase();
        let args: Vec<&str> = words.collect();
        match sub.as_str() {
            "open" => self.tdm_open(sender, &args, now),
            "join" => self.tdm_join(sender, now),
            "leave" => self.tdm_leave(sender, now),
            "team" | "switch" => self.tdm_switch(sender, args.first().copied().unwrap_or(""), now),
            "ready" => self.tdm_ready(sender, now),
            "start" => self.tdm_start_cmd(sender, perms, now),
            "end" => self.tdm_end_cmd(sender, perms, now),
            "maps" => {
                let list: Vec<String> = self.tdm.book.maps.values().map(|m| format!("{} ({} + {} points)", m.name, m.points[0].len(), m.points[1].len())).collect();
                self.tell(sender, &format!("Maps: {}", list.join(", ")), now)
            }
            "map" => self.tdm_map_edit(sender, &args, perms, now),
            _ => self.tell(sender, "Team Deathmatch: /tdm open [map] [kills N] [minutes N], /tdm join, /tdm team, /tdm ready, /tdm start, /tdm leave, /tdm end, /tdm maps, /tdm map new <name>", now),
        }
    }

    fn tdm_open(&mut self, sender: u16, args: &[&str], now: Instant) -> Vec<Datagram> {
        if let Some(m) = &self.tdm.current {
            let line = if m.fighter(sender).is_some() { "You're in the match already".to_owned() } else { format!("A match on {} is on: /tdm join", m.map.name) };
            return self.refuse(sender, &line, now);
        }
        if let Some(why) = self.tdm_busy(sender) {
            return self.refuse(sender, &why, now);
        }
        // [map words...] [kills N] [minutes N]
        let (mut kills, mut minutes) = (self.cfg.tdm_kills, self.cfg.tdm_minutes);
        let mut name = Vec::new();
        let mut i = 0;
        while i < args.len() {
            let key = args[i].to_ascii_lowercase();
            let val = args.get(i + 1).and_then(|v| v.parse::<u16>().ok());
            match (key.as_str(), val) {
                ("kills", Some(v)) => {
                    kills = v.clamp(5, 500);
                    i += 2;
                }
                ("minutes", Some(v)) => {
                    minutes = v.clamp(2, 60);
                    i += 2;
                }
                _ => {
                    name.push(args[i]);
                    i += 1;
                }
            }
        }
        let Some(map) = self.tdm.book.find(&name.join(" ")).cloned() else { return self.refuse(sender, "No such map (/tdm maps)", now) };
        let id = self.tdm.next_id;
        self.tdm.next_id += 1;
        self.tdm.current = Some(Match {
            id,
            dimension: DIMENSION_BASE + (id & 0xffff),
            map: map.clone(),
            organizer: sender,
            created: now,
            stage: Stage::Lobby,
            stage_at: now,
            kills,
            limit: Duration::from_secs(u64::from(minutes) * 60),
            fighters: vec![Fighter { id: sender, team: tdm_team::A, ready: false, kills: 0, deaths: 0, joined: now, last_death: None, switch_to: None }],
            score: [0, 0],
            go: None,
            last_score: None,
            last_lobby: Some(now),
            empty_since: [None, None],
        });
        self.cfg.logger.info(format!("[tdm] match {id} on '{}' opened by {} (first to {kills}, {minutes} min)", map.name, self.name_of(sender)));
        let max = (self.cfg.tdm_team_max as u8).saturating_mul(2);
        let open = encode_tdm_open(id, sender, LOBBY_MAX.as_secs() as u16, kills, minutes, 1, max, &map.name);
        let ids: Vec<u16> = self.clients.iter().filter(|c| c.caps & caps::TDM != 0).map(|c| c.id).collect();
        let mut out = Vec::new();
        for to in ids {
            out.extend(self.tdm_send(to, open.clone(), now));
        }
        let mut lines = encode_tdm_loadouts(id, &self.cfg.tdm_loadouts);
        lines.extend(self.tdm_lobby_lines(now));
        for l in lines {
            out.extend(self.tdm_send(sender, l, now));
        }
        out.extend(self.tell(sender, &format!("Match on {} is open: others join with /tdm join; /tdm start when you're set", map.name), now));
        out
    }

    fn tdm_join(&mut self, sender: u16, now: Instant) -> Vec<Datagram> {
        let Some(m) = &self.tdm.current else { return self.refuse(sender, "No match is open: /tdm open", now) };
        if m.fighter(sender).is_some() {
            return self.refuse(sender, "You're in the match already", now);
        }
        if let Some(why) = self.tdm_busy(sender) {
            return self.refuse(sender, &why, now);
        }
        if m.fighters.len() >= usize::from(self.cfg.tdm_team_max) * 2 {
            return self.refuse(sender, "The match is full", now);
        }
        if m.go.is_some() && m.left(now) < LATE_CUTOFF {
            return self.refuse(sender, "The match is almost over: wait for the next one", now);
        }
        let team = m.smaller_team();
        let stage = m.stage;
        let m = self.tdm.current.as_mut().expect("match");
        m.fighters.push(Fighter { id: sender, team, ready: false, kills: 0, deaths: 0, joined: now, last_death: None, switch_to: None });
        let (mid, dim) = (m.id, m.dimension);
        self.cfg.logger.info(format!("[tdm] match {mid}: {} joins team {}", self.name_of(sender), team_name(team)));
        let mut out = Vec::new();
        if stage == Stage::Lobby {
            let mut lines = encode_tdm_loadouts(mid, &self.cfg.tdm_loadouts);
            lines.extend(self.tdm_lobby_lines(now));
            for l in lines {
                out.extend(self.tdm_send(sender, l, now));
            }
            let lobby = self.tdm_lobby_lines(now);
            out.extend(self.tdm_tell_all(&lobby, now));
        } else {
            out.extend(self.set_dimension(sender, dim, now));
            out.extend(self.tdm_send_setup(sender, now));
            if stage == Stage::Countdown {
                let left = self.tdm.current.as_ref().map_or(0, |m| COUNTDOWN.saturating_sub(now.saturating_duration_since(m.stage_at)).as_millis() as u32);
                out.extend(self.tdm_send(sender, encode_tdm_countdown(mid, left), now));
            }
            let board = self.tdm.current.as_ref().map(|m| encode_tdm_board(m.id, &m.board())).unwrap_or_default();
            out.extend(self.tdm_tell_all(&board, now));
            out.extend(self.tdm_say_all(&format!("{} joins the {} team", self.name_of(sender), team_name(team)), now));
        }
        out
    }

    fn tdm_ready(&mut self, sender: u16, now: Instant) -> Vec<Datagram> {
        let Some(m) = self.tdm.current.as_mut() else { return self.refuse(sender, "No match is open", now) };
        if m.stage != Stage::Lobby {
            return self.refuse(sender, "The match has started", now);
        }
        let Some(f) = m.fighter_mut(sender) else { return self.refuse(sender, "You're not in the match: /tdm join", now) };
        f.ready = !f.ready;
        let lobby = self.tdm_lobby_lines(now);
        self.tdm_tell_all(&lobby, now)
    }

    fn tdm_switch(&mut self, sender: u16, want: &str, now: Instant) -> Vec<Datagram> {
        let Some(m) = self.tdm.current.as_ref() else { return self.refuse(sender, "No match is open", now) };
        let Some(f) = m.fighter(sender) else { return self.refuse(sender, "You're not in the match", now) };
        let to = match want.to_ascii_lowercase().as_str() {
            "a" | "pink" => tdm_team::A,
            "b" | "cyan" => tdm_team::B,
            _ => 1 - f.team,
        };
        if to == f.team {
            return self.refuse(sender, &format!("You're on the {} team", team_name(to)), now);
        }
        // Even after the move: the team you leave is not left two smaller.
        if m.count(to) + 1 > m.count(f.team) {
            return self.refuse(sender, "That would make the teams uneven", now);
        }
        if m.go.is_some() && m.left(now) < SWITCH_LOCK {
            return self.refuse(sender, "No team changes in the last two minutes", now);
        }
        let (mid, lobby) = (m.id, m.stage == Stage::Lobby);
        let m = self.tdm.current.as_mut().expect("match");
        let f = m.fighter_mut(sender).expect("fighter");
        if lobby {
            f.team = to;
            f.ready = false;
            let mut lines = vec![encode_tdm_team(mid, sender, to)];
            lines.extend(self.tdm_lobby_lines(now));
            return self.tdm_tell_all(&lines, now);
        }
        f.switch_to = Some(to);
        self.tell(sender, &format!("You join the {} team when you next come back", team_name(to)), now)
    }

    fn tdm_start_cmd(&mut self, sender: u16, perms: u32, now: Instant) -> Vec<Datagram> {
        let Some(m) = self.tdm.current.as_ref() else { return self.refuse(sender, "No match is open", now) };
        if m.organizer != sender && perms & perm::RULES == 0 {
            return self.refuse(sender, "Only the organizer starts the match", now);
        }
        if m.stage != Stage::Lobby {
            return self.refuse(sender, "The match has started", now);
        }
        if m.fighters.len() < 2 {
            return self.refuse(sender, "A match needs two players at least", now);
        }
        self.tdm_begin(now)
    }

    fn tdm_end_cmd(&mut self, sender: u16, perms: u32, now: Instant) -> Vec<Datagram> {
        let Some(m) = self.tdm.current.as_ref() else { return self.refuse(sender, "No match is open", now) };
        if m.organizer != sender && perms & perm::RULES == 0 {
            return self.refuse(sender, "Only the organizer or staff end the match", now);
        }
        let by = self.name_of(sender);
        self.tdm_finish(tdm_team::NONE, &format!("Called off by {by}"), now)
    }

    fn tdm_leave(&mut self, sender: u16, now: Instant) -> Vec<Datagram> {
        if self.tdm.of(sender).is_none() {
            return self.refuse(sender, "You're not in the match", now);
        }
        let mut out = self.tdm_remove(sender, now);
        let mid = self.tdm.current.as_ref().map_or(0, |m| m.id);
        out.extend(self.tdm_send(sender, encode_tdm_left(mid, "You left the match"), now));
        out.extend(self.set_dimension(sender, WORLD, now));
        out
    }

    /// Takes `id` out (left, disconnected) and keeps the match fair or ends it.
    fn tdm_remove(&mut self, id: u16, now: Instant) -> Vec<Datagram> {
        let Some(m) = self.tdm.current.as_mut() else { return Vec::new() };
        let Some(at) = m.fighters.iter().position(|f| f.id == id) else { return Vec::new() };
        let gone = m.fighters.remove(at);
        let mid = m.id;
        let new_organizer = if m.organizer == id { m.fighters.first().map(|f| f.id) } else { None };
        if let Some(next) = new_organizer {
            m.organizer = next;
        }
        let (left, stage) = (m.fighters.len(), m.stage);
        self.cfg.logger.info(format!("[tdm] match {mid}: {} left ({} kills, {} deaths)", self.name_of(id), gone.kills, gone.deaths));
        let mut out = Vec::new();
        if let Some(next) = new_organizer {
            out.extend(self.tell(next, "You organize the match now (/tdm start, /tdm end)", now));
        }
        if left == 0 {
            self.cfg.logger.info(format!("[tdm] match {mid}: nobody left"));
            self.tdm.current = None;
            return out;
        }
        if stage != Stage::Lobby && left < 2 {
            out.extend(self.tdm_finish(tdm_team::NONE, "Not enough players left", now));
            return out;
        }
        out.extend(self.tdm_balance(now));
        let lines = match stage {
            Stage::Lobby => self.tdm_lobby_lines(now),
            _ => self.tdm.current.as_ref().map(|m| encode_tdm_board(m.id, &m.board())).unwrap_or_default(),
        };
        out.extend(self.tdm_tell_all(&lines, now));
        out
    }

    /// Teams two or more apart: in the lobby the newest of the bigger team moves at once; in the
    /// fight its player with the fewest kills moves at their next death.
    fn tdm_balance(&mut self, now: Instant) -> Vec<Datagram> {
        let Some(m) = self.tdm.current.as_mut() else { return Vec::new() };
        let (a, b) = (m.count(tdm_team::A), m.count(tdm_team::B));
        let pending = |m: &Match, t: u8| m.fighters.iter().filter(|f| f.team == t && f.switch_to.is_some()).count();
        let (big, small) = if a >= b + 2 { (tdm_team::A, tdm_team::B) } else if b >= a + 2 { (tdm_team::B, tdm_team::A) } else { return Vec::new() };
        if pending(m, big) > 0 {
            return Vec::new();
        }
        let mid = m.id;
        if m.stage == Stage::Lobby {
            let Some(f) = m.fighters.iter_mut().filter(|f| f.team == big).max_by_key(|f| f.joined) else { return Vec::new() };
            f.team = small;
            f.ready = false;
            let id = f.id;
            let mut lines = vec![encode_tdm_team(mid, id, small)];
            lines.extend(self.tdm_lobby_lines(now));
            let mut out = self.tdm_tell_all(&lines, now);
            out.extend(self.tell(id, &format!("Moved to the {} team to keep the teams even", team_name(small)), now));
            return out;
        }
        let Some(f) = m.fighters.iter_mut().filter(|f| f.team == big).min_by_key(|f| (f.kills, std::cmp::Reverse(f.joined))) else { return Vec::new() };
        f.switch_to = Some(small);
        let id = f.id;
        self.tell(id, &format!("To keep the teams even you join the {} team when you next come back", team_name(small)), now)
    }

    /// Lobby over: everyone to the match's dimension, the map out, off to their sides.
    fn tdm_begin(&mut self, now: Instant) -> Vec<Datagram> {
        let Some(m) = self.tdm.current.as_mut() else { return Vec::new() };
        m.stage = Stage::Gather;
        m.stage_at = now;
        let (mid, dim, name) = (m.id, m.dimension, m.map.name.clone());
        let ids: Vec<u16> = m.fighters.iter().map(|f| f.id).collect();
        self.cfg.logger.info(format!("[tdm] match {mid} on '{name}' starts with {} players ({} v {})", ids.len(), m.count(tdm_team::A), m.count(tdm_team::B)));
        let mut out = Vec::new();
        for id in ids {
            out.extend(self.set_dimension(id, dim, now));
            out.extend(self.tdm_send_setup(id, now));
        }
        out
    }

    /// Player `victim` died; `killer` as the server vouches for it (0 = nobody).
    pub(super) fn tdm_on_death(&mut self, victim: u16, killer: u16, now: Instant) -> Vec<Datagram> {
        let Some(m) = self.tdm.current.as_mut() else { return Vec::new() };
        if m.fighter(victim).is_none() || !m.fighting() {
            return Vec::new();
        }
        let vf = m.fighter_mut(victim).expect("fighter");
        if vf.last_death.is_some_and(|t| now.saturating_duration_since(t) < DEATH_GAP) {
            return Vec::new();
        }
        vf.last_death = Some(now);
        vf.deaths = vf.deaths.saturating_add(1);
        let vteam = vf.team;
        let mut out = Vec::new();
        // A switch waiting for this death.
        if let Some(to) = vf.switch_to.take() {
            vf.team = to;
            let mid = m.id;
            out.extend(self.tdm_tell_all(&[encode_tdm_team(mid, victim, to)], now));
        }
        let Some(m) = self.tdm.current.as_mut() else { return out };
        let scored = m.fighter(killer).filter(|k| k.id != victim && k.team != vteam).map(|k| k.team);
        if let Some(team) = scored {
            if let Some(k) = m.fighter_mut(killer) {
                k.kills = k.kills.saturating_add(1);
            }
            m.score[usize::from(team)] = m.score[usize::from(team)].saturating_add(1);
        }
        m.last_score = Some(now);
        let (mid, score, kills) = (m.id, m.score, m.kills);
        let mut lines = vec![encode_tdm_score(mid, score[0], score[1], m.left(now).as_secs() as u32)];
        lines.extend(encode_tdm_board(mid, &m.board()));
        out.extend(self.tdm_tell_all(&lines, now));
        if let Some(team) = scored
            && score[usize::from(team)] >= kills
        {
            out.extend(self.tdm_finish(team, &format!("The {} team reached {kills} kills", team_name(team)), now));
        }
        out
    }

    /// Ends the match: the result to everyone in it, one line to the server, all back to the world.
    fn tdm_finish(&mut self, winner: u8, reason: &str, now: Instant) -> Vec<Datagram> {
        let Some(m) = self.tdm.current.take() else { return Vec::new() };
        let mvp = m.mvp().unwrap_or(0);
        self.cfg.logger.info(format!(
            "[tdm] match {} on '{}' over: {reason}; Pink {} - {} Cyan; best {}",
            m.id,
            m.map.name,
            m.score[0],
            m.score[1],
            if mvp == 0 { "nobody".into() } else { self.name_of(mvp) }
        ));
        let end = encode_tdm_end(m.id, winner, m.score[0], m.score[1], mvp, reason);
        let board = encode_tdm_board(m.id, &m.board());
        let mut out = Vec::new();
        for f in &m.fighters {
            for l in &board {
                out.extend(self.tdm_send(f.id, l.clone(), now));
            }
            out.extend(self.tdm_send(f.id, end.clone(), now));
            out.extend(self.set_dimension(f.id, WORLD, now));
        }
        if m.go.is_some() && winner != tdm_team::NONE {
            let line = match winner {
                tdm_team::DRAW => format!("Team Deathmatch on {}: a draw, {} - {}", m.map.name, m.score[0], m.score[1]),
                t => format!("Team Deathmatch on {}: the {} team wins {} - {}", m.map.name, team_name(t), m.score[usize::from(t)], m.score[usize::from(1 - t)]),
            };
            let ids: Vec<u16> = self.clients.iter().map(|c| c.id).collect();
            for id in ids {
                out.extend(self.tell(id, &line, now));
            }
        }
        out
    }

    /// Every tick: the lobby, the gathering, the count, the clock, empty teams.
    pub(super) fn tdm_tick(&mut self, now: Instant) -> Vec<Datagram> {
        let Some(m) = self.tdm.current.as_ref() else { return Vec::new() };
        let since = now.saturating_duration_since(m.stage_at);
        match m.stage {
            Stage::Lobby => {
                let all_ready = m.fighters.len() >= 2 && m.fighters.iter().all(|f| f.ready) && since >= LOBBY_MIN;
                if all_ready || since >= LOBBY_MAX {
                    if m.fighters.len() < 2 {
                        return self.tdm_finish(tdm_team::NONE, "Nobody else joined", now);
                    }
                    return self.tdm_begin(now);
                }
                if m.last_lobby.is_none_or(|t| now.saturating_duration_since(t) >= LOBBY_EVERY) {
                    self.tdm.current.as_mut().expect("match").last_lobby = Some(now);
                    let lines = self.tdm_lobby_lines(now);
                    return self.tdm_tell_all(&lines, now);
                }
                Vec::new()
            }
            Stage::Gather => {
                let (c, r) = (m.map.center(), m.map.area_radius() + THERE_SLACK_M);
                let all_there = m.fighters.iter().all(|f| self.clients.iter().find(|c| c.id == f.id).and_then(|c| c.pos()).is_some_and(|p| flat(p, c) <= r));
                if all_there || since >= GATHER_MAX {
                    let m = self.tdm.current.as_mut().expect("match");
                    m.stage = Stage::Countdown;
                    m.stage_at = now;
                    let mid = m.id;
                    self.cfg.logger.info(format!("[tdm] match {mid}: {} -> 3-2-1", if all_there { "everyone is there" } else { "gathering took too long" }));
                    return self.tdm_tell_all(&[encode_tdm_countdown(mid, COUNTDOWN.as_millis() as u32)], now);
                }
                Vec::new()
            }
            Stage::Countdown => {
                if since < COUNTDOWN {
                    return Vec::new();
                }
                let m = self.tdm.current.as_mut().expect("match");
                m.stage = Stage::Fight;
                m.stage_at = now;
                m.go = Some(now);
                m.last_score = Some(now);
                let line = self.tdm_score_line(now).expect("match");
                self.tdm_tell_all(&[line], now)
            }
            Stage::Fight => {
                if m.left(now).is_zero() {
                    let (a, b) = (m.score[0], m.score[1]);
                    let (w, why) = match a.cmp(&b) {
                        std::cmp::Ordering::Greater => (tdm_team::A, "Time is up".to_owned()),
                        std::cmp::Ordering::Less => (tdm_team::B, "Time is up".to_owned()),
                        std::cmp::Ordering::Equal => (tdm_team::DRAW, "Time is up: a draw".to_owned()),
                    };
                    return self.tdm_finish(w, &why, now);
                }
                let mut empty = [None, None];
                for t in [tdm_team::A, tdm_team::B] {
                    if m.count(t) == 0 {
                        empty[usize::from(t)] = Some(m.empty_since[usize::from(t)].unwrap_or(now));
                    }
                }
                if let Some(t) = [tdm_team::A, tdm_team::B].into_iter().find(|t| empty[usize::from(*t)].is_some_and(|s| now.saturating_duration_since(s) >= EMPTY_GRACE)) {
                    return self.tdm_finish(1 - t, &format!("The {} team stayed empty", team_name(t)), now);
                }
                let due = m.last_score.is_none_or(|t| now.saturating_duration_since(t) >= SCORE_EVERY);
                let m = self.tdm.current.as_mut().expect("match");
                m.empty_since = empty;
                if due {
                    m.last_score = Some(now);
                    let line = self.tdm_score_line(now).expect("match");
                    return self.tdm_tell_all(&[line], now);
                }
                Vec::new()
            }
        }
    }

    /// A player left the server.
    pub(super) fn tdm_on_leave(&mut self, id: u16, now: Instant) -> Vec<Datagram> {
        self.tdm.drafts.remove(&id);
        self.tdm_remove(id, now)
    }

    fn may_make_maps(&self, sender: u16, perms: u32) -> bool {
        match self.cfg.race_makers.as_str() {
            "staff" => perms & perm::RULES != 0,
            "signed_in" => self.clients.iter().any(|c| c.id == sender && c.number_key.is_some()),
            _ => true,
        }
    }

    /// `/tdm map new <name> | a | b | undo | radius N | save | cancel | delete <name>`.
    fn tdm_map_edit(&mut self, sender: u16, args: &[&str], perms: u32, now: Instant) -> Vec<Datagram> {
        if !self.may_make_maps(sender, perms) {
            return self.refuse(sender, "You can't make maps on this server", now);
        }
        let sub = args.first().map(|s| s.to_ascii_lowercase()).unwrap_or_default();
        let rest = args.get(1..).unwrap_or(&[]).join(" ");
        let here = self.clients.iter().find(|c| c.id == sender).and_then(|c| c.pos());
        let text = match sub.as_str() {
            "new" => match map_problem(&rest, &[vec![[0.0; 3]], vec![[0.0; 3]]]) {
                Some(p) => format!("Map name: {p}"),
                None => {
                    self.tdm.drafts.insert(sender, Draft { name: rest.clone(), ..Draft::default() });
                    format!("New map '{rest}': stand where a team comes back and add it (/tdm map a, /tdm map b); /tdm map save when done")
                }
            },
            "cancel" => {
                if self.tdm.drafts.remove(&sender).is_some() { "Map dropped".into() } else { "You're not making a map".into() }
            }
            "a" | "b" | "undo" | "radius" | "save" => {
                let key = self.tdm_key(sender);
                let Some(d) = self.tdm.drafts.get_mut(&sender) else { return self.refuse(sender, "Start a map first: /tdm map new <name>", now) };
                match sub.as_str() {
                    "a" | "b" => {
                        let t = usize::from(sub == "b");
                        match here {
                            None => "No position yet: wait a moment".into(),
                            Some(_) if d.points[t].len() >= MAX_POINTS => format!("At most {MAX_POINTS} points a team"),
                            Some(p) => {
                                d.points[t].push(p);
                                format!("{} team point {} added", team_name(t as u8), d.points[t].len())
                            }
                        }
                    }
                    "undo" => {
                        let t = if d.points[1].is_empty() { 0 } else { 1 };
                        if d.points[t].pop().is_some() { format!("{} + {} points", d.points[0].len(), d.points[1].len()) } else { "No points yet".into() }
                    }
                    "radius" => {
                        let r = args.get(1).and_then(|a| a.parse::<f32>().ok()).filter(|r| r.is_finite()).unwrap_or(0.0);
                        d.radius = if r <= 0.0 { 0.0 } else { r.clamp(AREA_MIN_M, AREA_MAX_M) };
                        if d.radius == 0.0 { "The area fits the points".into() } else { format!("The area: {:.0} m round its middle", d.radius) }
                    }
                    _ => {
                        let d = d.clone();
                        let lower = d.name.to_lowercase();
                        let replacing = self.tdm.book.maps.get(&lower);
                        let mine = self.tdm.book.maps.values().filter(|m| m.author == key).count();
                        if let Some(p) = map_problem(&d.name, &d.points) {
                            format!("Can't save: {p}")
                        } else if replacing.is_some_and(|m| m.author != key && perms & perm::RULES == 0) {
                            "Someone else has a map by that name".into()
                        } else if replacing.is_none() && (mine >= 5 || self.tdm.book.maps.len() >= MAX_MAPS) {
                            format!("Map limit reached (5 each, {MAX_MAPS} on the server)")
                        } else if self.tdm.current.as_ref().is_some_and(|m| m.map.name.to_lowercase() == lower) {
                            "A match is on that map right now".into()
                        } else {
                            let n = (d.points[0].len(), d.points[1].len());
                            self.tdm.book.maps.insert(lower, Map { name: d.name.clone(), author: key, points: d.points, radius: d.radius });
                            self.tdm.book.save();
                            self.tdm.drafts.remove(&sender);
                            self.cfg.logger.info(format!("[tdm] {} saved map '{}' ({} + {} points)", self.name_of(sender), d.name, n.0, n.1));
                            match self.tdm.book.save_error.take() {
                                Some(e) => format!("Saved for now, but {e}"),
                                None => format!("Map '{}' saved ({} + {} points)", d.name, n.0, n.1),
                            }
                        }
                    }
                }
            }
            "delete" => {
                let key = self.tdm_key(sender);
                let lower = rest.to_lowercase();
                match self.tdm.book.maps.get(&lower) {
                    None => "No such map".into(),
                    Some(m) if m.author == "builtin" => "Built-in maps stay".into(),
                    Some(m) if m.author != key && perms & perm::RULES == 0 => "Only its maker or staff can delete it".into(),
                    Some(_) if self.tdm.current.as_ref().is_some_and(|m| m.map.name.to_lowercase() == lower) => "A match is on it right now".into(),
                    Some(_) => {
                        self.tdm.book.maps.remove(&lower);
                        self.tdm.book.save();
                        "Map deleted".into()
                    }
                }
            }
            _ => "Maps: /tdm map new <name>, /tdm map a, /tdm map b, /tdm map undo, /tdm map radius N, /tdm map save, /tdm map cancel, /tdm map delete <name>".into(),
        };
        self.tell(sender, &text, now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::server::testkit::{self, join, lines, session};
    use crate::session_events::SessionEvent;
    use vicelink_mp_proto::EventPayload;

    struct Sim {
        srv: Server,
        t: Instant,
        seq: [u16; 16],
        ev: [u16; 16],
    }

    impl Sim {
        fn new() -> Self {
            let t = Instant::now();
            Self { srv: Server::new(Config::default(), t), t, seq: [10; 16], ev: [0; 16] }
        }
        fn join(&mut self, n: u8, name: &str) -> u16 {
            join(&mut self.srv, n, name, caps::ALL_V3 | caps::RACE | caps::TDM, self.t)
        }
        fn say(&mut self, n: u8, text: &str) -> Vec<Datagram> {
            let s = self.ev[n as usize];
            self.ev[n as usize] += 1;
            testkit::say(&mut self.srv, n, s, text, self.t)
        }
        fn send(&mut self, n: u8, p: EventPayload) -> Vec<Datagram> {
            let s = self.ev[n as usize];
            self.ev[n as usize] += 1;
            testkit::send(&mut self.srv, n, s, p, self.t)
        }
        fn walk(&mut self, n: u8, pos: [f32; 3]) -> Vec<Datagram> {
            self.seq[n as usize] += 1;
            testkit::at(&mut self.srv, n, pos, self.seq[n as usize], self.t)
        }
        fn later(&mut self, d: Duration) -> Vec<Datagram> {
            self.t += d;
            self.srv.tdm_tick(self.t)
        }
        fn death(&mut self, n: u8, killer: u16) -> Vec<Datagram> {
            self.send(n, EventPayload::Death { pos: [0.0; 3], killer_id: killer, weapon_hash: 1 })
        }
        fn team(&self, id: u16) -> u8 {
            self.srv.tdm.current.as_ref().and_then(|m| m.fighter(id)).map(|f| f.team).expect("in the match")
        }
        fn middle(&self) -> [f32; 3] {
            self.srv.tdm.current.as_ref().expect("match").map.center()
        }
    }

    fn has(out: &[Datagram], n: u8, part: &str) -> bool {
        lines(out, n).iter().any(|l| l.contains(part))
    }

    /// Four players: open, join, balanced teams, start, gather, count, kills (no friendly fire,
    /// a fall scores nothing, a double death counts once), the win, everyone back.
    #[test]
    fn four_players_play_a_match_to_the_kill_target() {
        let mut s = Sim::new();
        let (a, b, c, d) = (s.join(1, "Ana"), s.join(2, "Bo"), s.join(3, "Cy"), s.join(4, "Di"));
        let old = join(&mut s.srv, 5, "Old", caps::ALL_V3 | caps::RACE, s.t);
        let out = s.say(1, "/tdm open street kills 5 minutes 5");
        assert!(session(&out, 2).iter().any(|e| matches!(e, SessionEvent::TdmOpen { kills: 5, minutes: 5, map, .. } if map == "Street Trash III")));
        assert!(session(&out, 5).is_empty() || !session(&out, 5).iter().any(|e| matches!(e, SessionEvent::TdmOpen { .. })), "an older mod is not asked");
        assert!(session(&out, 1).iter().any(|e| matches!(e, SessionEvent::TdmLoadout { .. })));
        for n in 2..=4 {
            let _ = s.say(n, "/tdm join");
        }
        let out = s.say(5, "/tdm join");
        assert!(has(&out, 5, "older mod"), "{:?}", lines(&out, 5));
        let _ = old;
        assert_eq!(s.srv.tdm.current.as_ref().unwrap().count(tdm_team::A), 2);
        assert_eq!(s.srv.tdm.current.as_ref().unwrap().count(tdm_team::B), 2);
        // A switch that would make it 1 v 3 is refused.
        let out = s.say(2, "/tdm team");
        assert!(has(&out, 2, "uneven"), "{:?}", lines(&out, 2));
        // Ready is not enough before LOBBY_MIN; the organizer can start any time.
        let out = s.say(3, "/tdm start");
        assert!(has(&out, 3, "Only the organizer"));
        let out = s.say(1, "/tdm start");
        assert!(session(&out, 2).iter().any(|e| matches!(e, SessionEvent::TdmSetup { map, .. } if map == "Street Trash III")));
        assert!(session(&out, 2).iter().any(|e| matches!(e, SessionEvent::TdmPoints { team: 1, .. })));
        assert_ne!(s.srv.dimension_of(a), WORLD);
        assert_eq!(s.srv.dimension_of(a), s.srv.dimension_of(d));
        // Hits wait for the fight.
        assert_eq!(s.srv.tdm.hit_allowed(a, s.srv.tdm.current.as_ref().unwrap().fighters.iter().find(|f| f.team != s.team(a)).unwrap().id), Some(false));
        // Everyone reaches the area: the count.
        let mid = s.middle();
        for n in 1..=4 {
            let _ = s.walk(n, mid);
        }
        let out = s.later(Duration::from_millis(100));
        assert!(session(&out, 1).iter().any(|e| matches!(e, SessionEvent::TdmCountdown { ms: 5000, .. })));
        let _ = s.later(COUNTDOWN);
        assert!(s.srv.tdm.current.as_ref().unwrap().fighting());
        let (ta, tb) = (s.team(a), s.team(b));
        let enemy_of_a = [b, c, d].into_iter().find(|&x| s.team(x) != ta).unwrap();
        let mate_of_a = [b, c, d].into_iter().find(|&x| s.team(x) == ta).unwrap();
        assert_eq!(s.srv.tdm.hit_allowed(a, enemy_of_a), Some(true));
        assert_eq!(s.srv.tdm.hit_allowed(a, mate_of_a), Some(false), "no friendly fire");
        assert_eq!(s.srv.tdm.hit_allowed(a, old), Some(false), "nobody outside");
        assert_eq!(s.srv.tdm.hit_allowed(old, 99), None);
        let _ = tb;
        // A fall: a death, no point.
        let n_enemy = [(2u8, b), (3, c), (4, d)].into_iter().find(|(_, id)| *id == enemy_of_a).unwrap().0;
        let _ = s.death(n_enemy, 0);
        assert_eq!(s.srv.tdm.current.as_ref().unwrap().score, [0, 0]);
        // Kills by Ana; the same death twice counts once.
        s.t += DEATH_GAP;
        let _ = s.death(n_enemy, a);
        let _ = s.death(n_enemy, a);
        let sa = usize::from(ta);
        assert_eq!(s.srv.tdm.current.as_ref().unwrap().score[sa], 1);
        for _ in 0..4 {
            assert!(s.srv.tdm.current.is_some());
            s.t += DEATH_GAP;
            let _ = s.death(n_enemy, a);
        }
        // Five kills: the match is over, everyone back in the world.
        assert!(s.srv.tdm.current.is_none());
        assert_eq!(s.srv.dimension_of(a), WORLD);
        assert_eq!(s.srv.dimension_of(enemy_of_a), WORLD);
    }

    #[test]
    fn friendly_fire_is_dropped_and_a_teammate_kill_scores_nothing() {
        let mut s = Sim::new();
        let ids: Vec<u16> = (1..=4).map(|n| s.join(n, &format!("P{n}"))).collect();
        let _ = s.say(1, "/tdm open");
        for n in 2..=4 {
            let _ = s.say(n, "/tdm join");
        }
        let _ = s.say(1, "/tdm start");
        let _ = s.later(GATHER_MAX);
        let _ = s.later(COUNTDOWN);
        let a = ids[0];
        let (mn, mate) = (2..=4).map(|n| (n, ids[n as usize - 1])).find(|(_, id)| s.team(*id) == s.team(a)).unwrap();
        // The teammate's death names Ana as killer: no point, the killer is cleared.
        let _ = s.death(mn, a);
        assert_eq!(s.srv.tdm.current.as_ref().unwrap().score, [0, 0]);
        assert_eq!(s.srv.tdm.current.as_ref().unwrap().fighter(mate).unwrap().deaths, 1);
        // A hit between them is dropped by the server.
        let out = s.send(1, EventPayload::PlayerHit { victim_id: mate, damage: 10, weapon_hash: 1, bone: 0 });
        assert!(testkit::events(&out, mn).iter().all(|e| !matches!(e.payload, EventPayload::PlayerHit { .. })));
    }

    #[test]
    fn time_up_draw_late_join_cutoff_and_leaves_keep_it_fair() {
        let mut s = Sim::new();
        let ids: Vec<u16> = (1..=5).map(|n| s.join(n, &format!("P{n}"))).collect();
        let _ = s.say(1, "/tdm open minutes 3");
        for n in 2..=5 {
            let _ = s.say(n, "/tdm join");
        }
        let _ = s.say(1, "/tdm start");
        let _ = s.later(GATHER_MAX);
        let _ = s.later(COUNTDOWN);
        // 3 v 2; two of the bigger team leave: the match goes on, one moves at its next death.
        let m = s.srv.tdm.current.as_ref().unwrap();
        let big = if m.count(tdm_team::A) > m.count(tdm_team::B) { tdm_team::A } else { tdm_team::B };
        let leavers: Vec<u8> = (1..=5).filter(|n| s.team(ids[*n as usize - 1]) == big).take(1).collect();
        for n in &leavers {
            let _ = s.say(*n, "/tdm leave");
        }
        let small = 1 - big;
        // Now 2 v 2: nothing moves. One more from `big`... it is 1 v 2 then: still within one.
        assert!(s.srv.tdm.current.as_ref().unwrap().fighters.iter().all(|f| f.switch_to.is_none()));
        let leaver2 = (1..=5u8).find(|n| !leavers.contains(n) && s.srv.tdm.of(ids[*n as usize - 1]).is_some() && s.team(ids[*n as usize - 1]) == small).unwrap();
        let _ = s.say(leaver2, "/tdm leave");
        // Late join near the end is refused.
        let _ = s.later(Duration::from_secs(70));
        let out = s.say(leaver2, "/tdm join");
        assert!(has(&out, leaver2, "almost over"), "{:?}", lines(&out, leaver2));
        // Time up, 0 - 0: a draw.
        let out = s.later(Duration::from_secs(200));
        let stayed = (1..=5u8).find(|n| !leavers.contains(n) && *n != leaver2).unwrap();
        assert!(session(&out, stayed).iter().any(|e| matches!(e, SessionEvent::TdmEnd { winner: tdm_team::DRAW, .. })), "{:?}", session(&out, stayed));
        assert!(s.srv.tdm.current.is_none());
    }

    #[test]
    fn a_lone_lobby_is_called_off_and_two_players_can_play() {
        let mut s = Sim::new();
        let a = s.join(1, "Ana");
        let _ = s.say(1, "/tdm open");
        let out = s.say(1, "/tdm start");
        assert!(has(&out, 1, "two players"));
        let out = s.later(LOBBY_MAX);
        assert!(session(&out, 1).iter().any(|e| matches!(e, SessionEvent::TdmEnd { winner: tdm_team::NONE, .. })));
        assert!(s.srv.tdm.current.is_none());
        assert_eq!(s.srv.dimension_of(a), WORLD);
        // Leaving a fight down to one player ends it.
        let b = s.join(2, "Bo");
        let _ = s.say(1, "/tdm open");
        let _ = s.say(2, "/tdm join");
        let _ = s.say(1, "/tdm ready");
        let _ = s.say(2, "/tdm ready");
        let _ = s.later(LOBBY_MIN);
        assert_eq!(s.srv.tdm.current.as_ref().unwrap().stage, Stage::Gather, "both ready after the window: it starts");
        let out = s.say(2, "/tdm leave");
        assert!(session(&out, 1).iter().any(|e| matches!(e, SessionEvent::TdmEnd { .. })));
        assert_eq!(s.srv.dimension_of(b), WORLD);
    }

    #[test]
    fn maps_are_made_saved_and_loaded_and_the_builtin_stays() {
        let dir = std::env::temp_dir().join(format!("vl-tdm-maps-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let f = dir.join("tdm_maps.txt");
        let _ = std::fs::remove_file(&f);
        let mut book = MapBook::load(Some(f.clone()));
        assert!(book.find("street").is_some());
        book.maps.insert("yard".into(), Map { name: "Yard".into(), author: "me".into(), points: [vec![[1.0, 2.0, 3.0]], vec![[50.0, 2.0, 3.0]]], radius: 200.0 });
        book.save();
        let back = MapBook::load(Some(f));
        assert_eq!(back.maps.get("yard").map(|m| m.points[1][0]), Some([50.0, 2.0, 3.0]));
        assert!(back.find("Street Trash III").is_some(), "built-in is never written, always there");
        let m = &back.maps["yard"];
        assert_eq!(m.center(), [25.5, 2.0, 3.0]);
        assert_eq!(m.area_radius(), 200.0);
        assert!(builtin_maps()[0].area_radius() >= AREA_MIN_M);
        assert!(map_problem("", &[vec![[0.0; 3]], vec![[0.0; 3]]]).is_some());
        assert!(map_problem("x", &[vec![], vec![[0.0; 3]]]).is_some());

        // Making one in the game.
        let mut s = Sim::new();
        let _ = s.join(1, "Ana");
        let _ = s.say(1, "/tdm map new Docks");
        let out = s.say(1, "/tdm map a");
        assert!(has(&out, 1, "No position"));
        let _ = s.walk(1, [10.0, 10.0, 5.0]);
        let _ = s.say(1, "/tdm map a");
        let out = s.say(1, "/tdm map save");
        assert!(has(&out, 1, "each team needs"), "{:?}", lines(&out, 1));
        let _ = s.walk(1, [200.0, 10.0, 5.0]);
        let _ = s.say(1, "/tdm map b");
        let out = s.say(1, "/tdm map save");
        assert!(has(&out, 1, "saved"), "{:?}", lines(&out, 1));
        assert!(s.srv.tdm.book.find("docks").is_some());
    }
}
