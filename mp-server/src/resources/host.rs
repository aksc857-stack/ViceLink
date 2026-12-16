// SPDX-License-Identifier: GPL-3.0-or-later
//! The server's SixM-style resources (docs/MODDING.md): every folder in `resources/` next to
//! `server.ini` with a `resource.toml` runs its server scripts here, in a Luau sandbox of its own
//! ([`vicelink_luau::Vm`]), and its client part goes to every player whose mod can run it.
//!
//! Like the Wasm scripts, the host never touches the server: it gets the players as a list
//! ([`ResPlayer`]) before each call and returns [`ResAction`]s, which `server/resource_hooks.rs`
//! carries out.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use vicelink_luau::client::{FROM_SERVER, MAX_TO_SERVER};
use vicelink_luau::mlua::{self, Function, IntoLuaMulti, MultiValue, Table, Value, Variadic};
use vicelink_luau::serde_json::{self, json};
use vicelink_luau::stubs::{self, Used};
use vicelink_luau::wire::{self, Joiner};
use vicelink_luau::{CommandInfo, Json, Limits, Vm, manifest, to_json, to_lua};

use super::areas::{self, Areas, Mode, Pose, Scope};
use super::db::{self, Answer, Cell, Db, Kind, Params};
use crate::Logger;

/// A player as resources see them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ResPlayer {
    pub id: u16,
    pub name: String,
    /// Private key the server knows them by (`fluxer:<id>` or `name:<name>`); empty until known.
    pub key: String,
    pub dimension: u32,
    pub pos: Option<[f32; 3]>,
    pub admin: bool,
    /// Their mod runs client scripts (`caps::RESOURCES`).
    pub runs_scripts: bool,
    /// Their mod fetches files by hash (`caps::CONTENT`, 0.24.0): `start` names files, not texts.
    pub fetches: bool,
    /// Their last state: when it came, its `pflag` bits and seat (0.24.0, for areas).
    pub seen: Option<(Instant, u16, u8)>,
}

/// Something a resource asked the server to do.
#[derive(Clone, Debug, PartialEq)]
pub enum ResAction {
    /// A server line to one player.
    Notice { to: u16, text: String },
    /// A resource line (already `$VLMP:XR:...`) to one player, or every player who runs scripts.
    Line { to: Option<u16>, text: String },
    Kick { id: u16, reason: String },
    /// A console line (`execute`), run as the console after the call.
    Console(String),
    /// `world.set_time` / `set_weather` / `freeze` (0.24.0): the server's clock and weather for
    /// everyone (weather `-1`: unchanged).
    World { hour: u8, minute: u8, weather: i32, frozen: bool },
    /// `set_zone(id, zone)` (0.24.0): the player to that dimension.
    Dimension { id: u16, dimension: u32 },
}

/// The server's clock and weather as scripts set them (0.24.0).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScriptWorld {
    pub hour: u8,
    pub minute: u8,
    pub weather: i32,
    pub frozen: bool,
}

/// Weather ids the game has (`world.set_weather`).
pub const WEATHER_IDS: std::ops::RangeInclusive<i32> = 17..=167;

/// How many completed messages a player may send at once, and one more every [`REFILL`].
const BURST: f64 = 60.0;
const REFILL: Duration = Duration::from_millis(50);
/// Error lines logged for one resource before the rest are only counted.
const MOST_ERROR_LINES: u32 = 50;
/// Rounds of database callbacks after one call (a callback may make more requests).
const MOST_CALLBACK_ROUNDS: usize = 16;
/// The most store.json may hold (SixM: 4 MiB).
const MOST_STORE: usize = 4 << 20;

#[derive(Default)]
struct Shared {
    players: Vec<ResPlayer>,
    actions: Vec<ResAction>,
    /// Every running resource's commands: (resource, command).
    commands: Vec<(String, CommandInfo)>,
    next_msg: u32,
    /// The clock and weather scripts set, as the server last told it (`set_world`).
    world: Option<ScriptWorld>,
}

impl Shared {
    fn player(&self, id: u32) -> Option<&ResPlayer> {
        self.players.iter().find(|p| u32::from(p.id) == id)
    }

    /// A JSON message to players, cut into lines.
    fn send(&mut self, to: Option<u16>, msg: &Json) {
        let text = msg.to_string();
        let id = self.next_msg;
        self.next_msg = self.next_msg.wrapping_add(1);
        for l in wire::split(id, &text) {
            self.actions.push(ResAction::Line { to, text: format!("{FROM_SERVER}{l}") });
        }
    }
}

/// A database answer waiting for its callback.
type Pending = Rc<RefCell<Vec<(Function, MultiValue)>>>;

struct Running {
    vm: Vm,
    res: manifest::Resource,
    used: Used,
    logged_used: BTreeSet<String>,
    errors: u32,
    pending: Pending,
    areas: Rc<RefCell<Areas>>,
    /// `world.watch("enter")` and `("exit")` handlers.
    watch: Rc<RefCell<[Option<Function>; 2]>>,
}

struct Store {
    path: PathBuf,
    map: serde_json::Map<String, Json>,
}

struct Bucket {
    tokens: f64,
    at: Instant,
}

/// Every resource of this server.
pub struct ResourceHost {
    dir: Option<PathBuf>,
    db_dir: Option<PathBuf>,
    logger: Logger,
    running: BTreeMap<String, Running>,
    shared: Rc<RefCell<Shared>>,
    joiners: HashMap<u16, Joiner>,
    buckets: HashMap<u16, Bucket>,
    dropped: HashMap<u16, u32>,
    /// Every running resource's client file by SHA-256: (resource, path).
    by_hash: HashMap<[u8; 32], (String, String)>,
}

impl ResourceHost {
    /// Resources in `dir` (none if `None`); databases in `db_dir`. Nothing starts until [`Self::start_all`].
    pub fn new(dir: Option<PathBuf>, db_dir: Option<PathBuf>, logger: Logger) -> ResourceHost {
        ResourceHost { dir, db_dir, logger, running: BTreeMap::new(), shared: Rc::default(), joiners: HashMap::new(), buckets: HashMap::new(), dropped: HashMap::new(), by_hash: HashMap::new() }
    }

    /// The bytes of a running resource's client file, by SHA-256 (the content channel, 0.24.0).
    pub fn file_by_hash(&self, hash: &[u8; 32]) -> Option<&[u8]> {
        let (res, path) = self.by_hash.get(hash)?;
        self.running.get(res)?.res.client_files.get(path).map(Vec::as_slice)
    }

    fn reindex(&mut self) {
        self.by_hash = self.running.values().flat_map(|r| r.res.client_hashes().into_iter().map(|(p, h)| (h, (r.res.name.clone(), p)))).collect();
    }

    /// `start` to every player who runs scripts, in the form their mod takes.
    fn send_start(&mut self, res: &manifest::Resource, only: Option<u16>) {
        let players: Vec<ResPlayer> = self.shared.borrow().players.iter().filter(|p| p.runs_scripts && only.is_none_or(|id| id == p.id)).cloned().collect();
        for p in players {
            if !p.fetches && !res.fits_chat_lines() {
                self.logger.info(format!(
                    "[res] {}: {} (id={}) has an older mod (no file fetching): it is {} KiB or has binary files, so they do not get it",
                    res.name,
                    p.name,
                    p.id,
                    res.client_bytes().div_ceil(1024)
                ));
                continue;
            }
            let msg = start_message(res, p.fetches);
            self.shared.borrow_mut().send(Some(p.id), &msg);
        }
    }

    pub fn is_active(&self) -> bool {
        !self.running.is_empty()
    }

    pub fn set_players(&mut self, players: Vec<ResPlayer>) {
        self.shared.borrow_mut().players = players;
    }

    /// The server's clock now (it moves on), for `world.get`.
    pub fn set_world(&mut self, world: Option<ScriptWorld>) {
        self.shared.borrow_mut().world = world;
    }

    /// What the resources asked for since the last call.
    pub fn take_actions(&mut self) -> Vec<ResAction> {
        std::mem::take(&mut self.shared.borrow_mut().actions)
    }

    /// The resource folders there are now (with or without a manifest), by name.
    pub fn folders(&self) -> Vec<String> {
        let Some(Ok(rd)) = self.dir.as_deref().map(std::fs::read_dir) else { return Vec::new() };
        let mut names: Vec<String> = rd.flatten().filter(|e| e.path().is_dir()).filter_map(|e| e.file_name().to_str().map(str::to_owned)).filter(|n| !n.starts_with('.')).collect();
        names.sort();
        names
    }

    /// Starts every resource whose manifest does not say `autostart = false`.
    pub fn start_all(&mut self) {
        let Some(dir) = self.dir.clone() else { return };
        if !dir.is_dir() {
            return;
        }
        let folders = self.folders();
        self.logger.info(format!("[res] {} resource folders in {}", folders.len(), dir.display()));
        for name in folders {
            match manifest::read(&dir.join(&name)) {
                Ok(r) if !r.manifest.autostart => self.logger.info(format!("[res] {name}: autostart = false; type 'start {name}' to run it")),
                Ok(r) => {
                    let _ = self.start_read(r);
                }
                Err(e) => self.logger.warn(format!("[res] {name} refused: {e}")),
            }
        }
    }

    /// Starts (or restarts) `name` from its folder. The error says why it did not start.
    pub fn start(&mut self, name: &str) -> Result<(), String> {
        let Some(dir) = self.dir.clone() else { return Err("this server has no resources folder".into()) };
        if !manifest::valid_name(name) {
            return Err(format!("'{name}' is not a resource name"));
        }
        let r = manifest::read(&dir.join(name)).inspect_err(|e| self.logger.warn(format!("[res] {name} refused: {e}")))?;
        self.start_read(r)
    }

    fn start_read(&mut self, res: manifest::Resource) -> Result<(), String> {
        let name = res.name.clone();
        self.stop(&name);
        let logger = self.logger.clone();
        let vm = Vm::new(&name, Limits::SERVER, move |l| logger.info(l)).inspect_err(|e| self.logger.warn(format!("[res] {name} refused: {e}")))?;
        let used = Used::default();
        let pending = Pending::default();
        let folder = self.dir.as_deref().unwrap_or(Path::new(".")).join(&name);
        let store = Rc::new(RefCell::new(Store::load(folder.join("store.json")).inspect_err(|e| self.logger.warn(format!("[res] {name} refused: {e}")))?));
        let db_path = self.db_dir.as_ref().map(|d| d.join(format!("{name}.db")));
        let areas = Rc::new(RefCell::new(Areas::default()));
        let watch = Rc::new(RefCell::new([None, None]));
        if let Err(e) = self.api(&vm, &name, &used, &pending, &store, db_path).and_then(|()| self.areas_api(&vm, &areas, &watch)) {
            self.logger.warn(format!("[res] {name} refused: {e}"));
            return Err(e);
        }
        let mut r = Running { vm, res, used, logged_used: BTreeSet::new(), errors: 0, pending, areas, watch };
        for (path, source) in r.res.server.clone() {
            let loaded = r.vm.load(&path, &source);
            let errors = pump(&mut r);
            self.report(&mut r, errors);
            if let Err(e) = loaded {
                let why = format!("{path}: {e}");
                self.logger.warn(format!("[res] {name} refused: {why}"));
                return Err(why);
            }
        }
        let about = format!("{} {}", r.res.manifest.description, r.res.manifest.version);
        let about = if about.trim().is_empty() { String::new() } else { format!("{} ", about.trim()) };
        self.logger.info(format!(
            "[res] {name} started: {about}({} server scripts, {} client scripts, {} KiB for players)",
            r.res.server.len(),
            r.res.client_scripts.len(),
            r.res.client_bytes().div_ceil(1024)
        ));
        let mut errors = r.vm.fire("resource_started", &[json!(name)]);
        errors.extend(pump(&mut r));
        self.report(&mut r, errors);
        let res = r.res.clone();
        self.running.insert(name, r);
        self.reindex();
        if res.has_client() {
            self.send_start(&res, None);
        }
        self.list_commands();
        Ok(())
    }

    /// Stops `name`: it gets `resource_stopping`, players drop its client part. False if it was not running.
    pub fn stop(&mut self, name: &str) -> bool {
        let Some(mut r) = self.running.remove(name) else { return false };
        // Final saves go straight to the database; their callbacks do not run any more (as in SixM).
        let errors = r.vm.fire("resource_stopping", &[]);
        r.pending.borrow_mut().clear();
        self.report(&mut r, errors);
        if r.res.has_client() {
            self.shared.borrow_mut().send(None, &json!({ "t": "stop", "r": name }));
        }
        self.logger.info(format!("[res] {name} stopped"));
        self.reindex();
        self.list_commands();
        true
    }

    /// Stops everything (the server is stopping).
    pub fn stop_all(&mut self) {
        let names: Vec<String> = self.running.keys().cloned().collect();
        for n in names {
            self.stop(&n);
        }
    }

    /// One line per folder: running or not, and why.
    pub fn list(&self) -> Vec<String> {
        let mut out = Vec::new();
        let Some(dir) = self.dir.as_deref() else { return vec!["This server has no resources folder".into()] };
        for name in self.folders() {
            out.push(match self.running.get(&name) {
                Some(r) => format!("{name}: running {} ({} errors)", r.res.manifest.version, r.errors),
                None => match manifest::read(&dir.join(&name)) {
                    Ok(_) => format!("{name}: stopped"),
                    Err(e) => format!("{name}: cannot start: {e}"),
                },
            });
        }
        if out.is_empty() {
            out.push(format!("No resources in {}", dir.display()));
        }
        out
    }

    /// What a player joining gets: the client part of every running resource.
    pub fn on_join(&mut self, p: &ResPlayer) {
        if p.runs_scripts {
            let all: Vec<manifest::Resource> = self.running.values().filter(|r| r.res.has_client()).map(|r| r.res.clone()).collect();
            // The joiner may not be in the player list yet.
            let known = self.shared.borrow().players.iter().any(|q| q.id == p.id);
            if !known {
                self.shared.borrow_mut().players.push(p.clone());
            }
            for r in &all {
                self.send_start(r, Some(p.id));
            }
        } else if self.running.values().any(|r| r.res.has_client()) {
            self.logger.info(format!("[res] {} (id={}) has a mod without client scripts: they get no resource scripts", p.name, p.id));
        }
        self.fire("player_joined", &[player_json(p, false)]);
    }

    pub fn on_leave(&mut self, p: &ResPlayer) {
        self.joiners.remove(&p.id);
        self.buckets.remove(&p.id);
        if let Some(n) = self.dropped.remove(&p.id) {
            self.logger.info(format!("[res] {} (id={}) left; {n} of their resource events were dropped (too many or malformed)", p.name, p.id));
        }
        self.fire("player_left", &[player_json(p, false)]);
    }

    /// `victim` died, by `killer` (0: no player the server vouches for).
    pub fn on_death(&mut self, victim: u16, killer: u16, weapon: u32) {
        let Some(p) = self.shared.borrow().player(u32::from(victim)).cloned() else { return };
        let mut death = json!({ "weapon": weapon });
        if killer != 0 && self.shared.borrow().player(u32::from(killer)).is_some() {
            death["killer"] = json!(killer);
        }
        self.fire("player_died", &[player_json(&p, true), death]);
    }

    /// A local event for every resource.
    pub fn fire(&mut self, event: &str, args: &[Json]) {
        let names: Vec<String> = self.running.iter().filter(|(_, r)| r.vm.handles(event)).map(|(n, _)| n.clone()).collect();
        for n in names {
            let Some(mut r) = self.running.remove(&n) else { continue };
            let mut errors = r.vm.fire(event, args);
            errors.extend(pump(&mut r));
            self.report(&mut r, errors);
            self.running.insert(n, r);
        }
    }

    /// `/cmd args` from `source` (0: the console). `None` when no resource has it.
    pub fn command(&mut self, source: u16, cmd: &str, args: &str) -> Option<()> {
        let cmd = cmd.trim_start_matches('/').to_lowercase();
        let name = self.running.iter().find(|(_, r)| r.vm.command_info(&cmd).is_some()).map(|(n, _)| n.clone())?;
        let mut r = self.running.remove(&name)?;
        let info = r.vm.command_info(&cmd)?;
        let admin = source == 0 || self.shared.borrow().player(u32::from(source)).is_some_and(|p| p.admin);
        if info.restricted && !admin {
            self.logger.info(format!("[res] /{cmd} ({name}) refused for id={source}: admins only"));
            self.shared.borrow_mut().actions.push(ResAction::Notice { to: source, text: format!("/{cmd} is for admins only") });
        } else {
            let words: Vec<String> = args.split_whitespace().map(str::to_owned).collect();
            let raw = format!("{cmd} {args}").trim().to_owned();
            let mut errors = match r.vm.command(&cmd, u32::from(source), &words, &raw) {
                Some(Err(e)) => vec![format!("/{cmd}: {e}")],
                _ => Vec::new(),
            };
            errors.extend(pump(&mut r));
            self.report(&mut r, errors);
        }
        self.running.insert(name, r);
        Some(())
    }

    /// A player's resource line (after `$VLMP:XC:`).
    pub fn on_client_line(&mut self, sender: u16, line: &str, now: Instant) {
        if !self.shared.borrow().players.iter().any(|p| p.id == sender) {
            return; // a message from a connection that is no longer a player raises nothing
        }
        let j = self.joiners.entry(sender).or_insert_with(|| Joiner::new(MAX_TO_SERVER, 4));
        let text = match j.push(line, now) {
            Ok(Some(t)) => t,
            Ok(None) => return,
            Err(e) => return self.drop_from(sender, &e),
        };
        let b = self.buckets.entry(sender).or_insert(Bucket { tokens: BURST, at: now });
        b.tokens = (b.tokens + now.duration_since(b.at).as_secs_f64() / REFILL.as_secs_f64()).min(BURST);
        b.at = now;
        if b.tokens < 1.0 {
            return self.drop_from(sender, "more than 20 resource events a second");
        }
        b.tokens -= 1.0;
        let Ok(msg) = serde_json::from_str::<Json>(&text) else { return self.drop_from(sender, "an event that is not JSON") };
        let (Some(event), Some(args)) = (msg["e"].as_str(), msg["a"].as_array()) else { return self.drop_from(sender, "an event without a name") };
        let names: Vec<String> = self.running.iter().filter(|(_, r)| r.vm.listens(event)).map(|(n, _)| n.clone()).collect();
        for n in names {
            let Some(mut r) = self.running.remove(&n) else { continue };
            let mut errors = r.vm.fire_net(event, Some(u32::from(sender)), args);
            errors.extend(pump(&mut r));
            self.report(&mut r, errors);
            self.running.insert(n, r);
        }
    }

    fn drop_from(&mut self, sender: u16, why: &str) {
        let n = self.dropped.entry(sender).or_insert(0);
        *n += 1;
        if *n <= 3 {
            self.logger.warn(format!("[res] dropped from id={sender}: {why}"));
        }
    }

    /// Timers, database callbacks and unfinished messages that waited too long.
    pub fn tick(&mut self, now: Instant) {
        for j in self.joiners.values_mut() {
            for e in j.expire(now) {
                self.logger.warn(format!("[res] {e}"));
            }
        }
        let poses: Vec<(u16, Pose)> = self.shared.borrow().players.iter().filter_map(|p| pose_of(p, now)).collect();
        let names: Vec<String> = self.running.keys().cloned().collect();
        for n in names {
            let Some(mut r) = self.running.remove(&n) else { continue };
            let changes = r.areas.borrow_mut().sample(&poses, now);
            for (enter, h, id, why) in changes {
                let w = r.watch.borrow();
                if let Some(f) = &w[usize::from(!enter)] {
                    let args: MultiValue = if enter {
                        (h, u32::from(id)).into_lua_multi(r.vm.lua()).unwrap_or_default()
                    } else {
                        (h, u32::from(id), why).into_lua_multi(r.vm.lua()).unwrap_or_default()
                    };
                    r.pending.borrow_mut().push((f.clone(), args));
                }
            }
            let mut errors = r.vm.tick();
            errors.extend(pump(&mut r));
            self.report(&mut r, errors);
            self.running.insert(n, r);
        }
    }

    fn list_commands(&mut self) {
        let all = self.running.iter().flat_map(|(n, r)| r.vm.commands().into_iter().map(move |c| (n.clone(), c))).collect();
        self.shared.borrow_mut().commands = all;
    }

    fn report(&self, r: &mut Running, mut errors: Vec<String>) {
        errors.extend(r.vm.take_errors());
        let name = r.vm.name().to_owned();
        for e in errors {
            r.errors += 1;
            if r.errors <= MOST_ERROR_LINES {
                self.logger.warn(format!("[res] {name} error: {e}"));
            } else if r.errors == MOST_ERROR_LINES + 1 {
                self.logger.warn(format!("[res] {name}: more errors; counted in 'resources', not logged until it restarts"));
            }
        }
        let new: Vec<String> = r.used.borrow().iter().filter(|u| !r.logged_used.contains(*u)).cloned().collect();
        if !new.is_empty() {
            self.logger.info(format!("[res] {name} uses what Vice Link doesn't have yet: {}", new.join(", ")));
            r.logged_used.extend(new);
        }
    }

    /// SixM's server functions for one resource.
    fn api(&self, vm: &Vm, name: &str, used: &Used, pending: &Pending, store: &Rc<RefCell<Store>>, db_path: Option<PathBuf>) -> Result<(), String> {
        vm.set("SERVER", true)?;
        let s = self.shared.clone();
        vm.function("", "players", move |lua, ()| {
            let list = lua.create_table()?;
            for p in &s.borrow().players {
                list.raw_push(to_lua(lua, &player_json(p, true))?)?;
            }
            Ok(list)
        })?;
        let s = self.shared.clone();
        vm.function("", "player", move |lua, id: f64| match s.borrow().player(id as u32) {
            Some(p) => to_lua(lua, &player_json(p, true)),
            None => Ok(Value::Nil),
        })?;
        let s = self.shared.clone();
        vm.function("net", "emit", move |lua, (target, event, args): (f64, String, Variadic<Value>)| {
            let args = to_json(lua, args)?;
            let msg = json!({ "t": "ev", "e": event, "a": args });
            let mut s = s.borrow_mut();
            if target < 0.0 {
                s.send(None, &msg);
            } else if let Some(p) = s.player(target as u32) {
                let id = p.id;
                s.send(Some(id), &msg);
            }
            Ok(())
        })?;
        let s = self.shared.clone();
        vm.function("", "notice", move |_, (id, text): (f64, String)| {
            let text: String = text.chars().filter(|c| !c.is_control()).take(500).collect();
            let mut s = s.borrow_mut();
            if let Some(p) = s.player(id as u32) {
                let to = p.id;
                s.actions.push(ResAction::Notice { to, text });
            }
            Ok(())
        })?;
        let s = self.shared.clone();
        vm.function("", "kick", move |_, (id, reason): (f64, Option<String>)| {
            let mut s = s.borrow_mut();
            let Some(p) = s.player(id as u32) else { return Ok(false) };
            let id = p.id;
            let reason: String = reason.unwrap_or_else(|| "kicked".into()).chars().filter(|c| !c.is_control()).take(200).collect();
            s.actions.push(ResAction::Kick { id, reason });
            Ok(true)
        })?;
        let s = self.shared.clone();
        vm.function("", "is_admin", move |_, id: f64| Ok(id == 0.0 || s.borrow().player(id as u32).is_some_and(|p| p.admin)))?;
        let s = self.shared.clone();
        vm.function("", "commands", move |lua, ()| {
            let list = lua.create_table()?;
            for (res, c) in &s.borrow().commands {
                let t = lua.create_table()?;
                t.raw_set("name", c.name.as_str())?;
                t.raw_set("help", c.help.as_str())?;
                t.raw_set("restricted", c.restricted)?;
                t.raw_set("resource", res.as_str())?;
                t.raw_set("usage", c.usage.as_str())?;
                t.raw_set("details", lua.create_sequence_from(c.details.iter().map(String::as_str))?)?;
                let complete = lua.create_table()?;
                for words in &c.complete {
                    complete.raw_push(lua.create_sequence_from(words.iter().map(String::as_str))?)?;
                }
                t.raw_set("complete", complete)?;
                list.raw_push(t)?;
            }
            Ok(list)
        })?;
        let s = self.shared.clone();
        vm.function("", "execute", move |_, line: String| {
            s.borrow_mut().actions.push(ResAction::Console(line.chars().filter(|c| !c.is_control()).take(500).collect()));
            Ok(())
        })?;
        let st = store.clone();
        vm.function("store", "get", move |lua, key: String| st.borrow().map.get(&key).map_or(Ok(Value::Nil), |v| to_lua(lua, v)))?;
        let st = store.clone();
        vm.function("store", "set", move |lua, (key, value): (String, Value)| {
            let value: Json = if value.is_nil() { Json::Null } else { to_json(lua, Variadic::from_iter([value]))?.remove(0) };
            st.borrow_mut().set(key, value).map_err(mlua::Error::runtime)
        })?;
        // 0.24.0: the server owns the clock and weather once a script sets them (a dedicated server;
        // a game hosted from the menu keeps the host's own).
        let s = self.shared.clone();
        vm.function("world", "get", move |lua, ()| {
            let w = s.borrow().world;
            let weather = w.filter(|w| w.weather >= 0).map_or(json!("none"), |w| json!(w.weather));
            let (hour, minute, cycle) = w.map_or((12, 0, true), |w| (w.hour, w.minute, !w.frozen));
            to_lua(lua, &json!({ "hour": hour, "minute": minute, "minute_ms": 2000, "weather": weather, "cycle": cycle, "traffic": 1, "people": 1 }))
        })?;
        // SixM's set_zone: true when done or already there; false for an unknown player or zone.
        let s = self.shared.clone();
        vm.function("", "set_zone", move |_, (id, zone): (f64, f64)| {
            let mut sh = s.borrow_mut();
            if zone.fract() != 0.0 || !(0.0..=f64::from(super::SCRIPT_DIMENSION_MAX)).contains(&zone) {
                return Ok(false);
            }
            let zone = zone as u32;
            let Some(p) = sh.players.iter_mut().find(|p| f64::from(p.id) == id) else { return Ok(false) };
            if p.dimension != zone {
                p.dimension = zone;
                let id = p.id;
                sh.actions.push(ResAction::Dimension { id, dimension: zone });
            }
            Ok(true)
        })?;
        let s = self.shared.clone();
        vm.function("world", "set_time", move |_, (hour, minute): (i64, Option<i64>)| {
            let minute = minute.unwrap_or(0);
            if !(0..24).contains(&hour) || !(0..60).contains(&minute) {
                return Ok((false, Some("hour 0-23, minute 0-59".to_owned())));
            }
            let mut sh = s.borrow_mut();
            let w = sh.world.unwrap_or(ScriptWorld { hour: 12, minute: 0, weather: -1, frozen: false });
            let w = ScriptWorld { hour: hour as u8, minute: minute as u8, ..w };
            sh.world = Some(w);
            sh.actions.push(ResAction::World { hour: w.hour, minute: w.minute, weather: w.weather, frozen: w.frozen });
            Ok((true, None))
        })?;
        let s = self.shared.clone();
        vm.function("world", "set_weather", move |_, id: i64| {
            if !WEATHER_IDS.contains(&(id as i32)) {
                return Ok((false, Some(format!("a weather id {}-{}", WEATHER_IDS.start(), WEATHER_IDS.end()))));
            }
            let mut sh = s.borrow_mut();
            let w = sh.world.unwrap_or(ScriptWorld { hour: 12, minute: 0, weather: -1, frozen: false });
            let w = ScriptWorld { weather: id as i32, ..w };
            sh.world = Some(w);
            sh.actions.push(ResAction::World { hour: w.hour, minute: w.minute, weather: w.weather, frozen: w.frozen });
            Ok((true, None))
        })?;
        let s = self.shared.clone();
        vm.function("world", "freeze", move |_, frozen: bool| {
            let mut sh = s.borrow_mut();
            let w = sh.world.unwrap_or(ScriptWorld { hour: 12, minute: 0, weather: -1, frozen: false });
            let w = ScriptWorld { frozen, ..w };
            sh.world = Some(w);
            sh.actions.push(ResAction::World { hour: w.hour, minute: w.minute, weather: w.weather, frozen: w.frozen });
            Ok(true)
        })?;
        self.db_api(vm, name, pending, db_path)?;
        stubs::install(vm, stubs::SERVER, used)
    }

    /// SixM's logical areas (docs/modding/reference.md "Logical areas"): nil and a reason on failure.
    fn areas_api(&self, vm: &Vm, areas: &Rc<RefCell<Areas>>, watch: &Rc<RefCell<[Option<Function>; 2]>>) -> Result<(), String> {
        let (a, s) = (areas.clone(), self.shared.clone());
        vm.function("world", "area", move |_, (scope, pos, radius, mode): (Table, Table, f64, String)| {
            let fail = |why: &str| Ok((None::<String>, Some(why.to_owned())));
            let sh = s.borrow();
            let scope = if scope.raw_get::<bool>("all").unwrap_or(false) {
                Scope::All
            } else if let Ok(z) = scope.raw_get::<u32>("zone") {
                Scope::Zone(z)
            } else if let Ok(id) = scope.raw_get::<u32>("player") {
                let Some(p) = sh.player(id) else { return fail("missing") };
                Scope::Player(p.id, p.dimension)
            } else {
                return fail("invalid");
            };
            let (Some(pos), Some(mode)) = (read_pos(&pos), Mode::parse(&mode)) else { return fail("invalid") };
            match a.borrow_mut().add(scope, pos, radius as f32, mode) {
                Ok(h) => Ok((Some(h), None)),
                Err(why) => fail(why),
            }
        })?;
        let a = areas.clone();
        vm.function("world", "inside", move |_, (h, id): (String, u32)| {
            Ok(a.borrow().list.get(&h).is_some_and(|x| u16::try_from(id).is_ok_and(|id| x.inside.contains(&id))))
        })?;
        let a = areas.clone();
        vm.function("world", "inspect", move |lua, h: String| {
            let list = a.borrow();
            let Some(x) = list.list.get(&h) else { return Ok((Value::Nil, Some("missing".to_owned()))) };
            let scope = match x.scope {
                Scope::All => json!({ "all": true }),
                Scope::Zone(z) => json!({ "zone": z }),
                Scope::Player(id, _) => json!({ "player": id }),
            };
            let t = to_lua(lua, &json!({
                "kind": "sphere", "scope": scope, "pos": { "x": x.pos[0], "y": x.pos[1], "z": x.pos[2] },
                "radius": x.radius, "mode": x.mode.name(), "rev": x.rev, "status": "active"
            }))?;
            Ok((t, None))
        })?;
        let a = areas.clone();
        vm.function("world", "move", move |_, (h, pos): (String, Table)| {
            let Some(pos) = read_pos(&pos) else { return Ok((None, Some("invalid".to_owned()))) };
            Ok(match a.borrow_mut().moved(&h, pos) {
                Ok(()) => (Some(true), None),
                Err(why) => (None, Some(why.to_owned())),
            })
        })?;
        let a = areas.clone();
        vm.function("world", "remove", move |_, h: String| Ok(a.borrow_mut().remove(&h)))?;
        let w = watch.clone();
        vm.function("world", "watch", move |lua, (event, f): (String, Function)| {
            let slot = match event.as_str() {
                "enter" => 0,
                "exit" => 1,
                _ => return Ok((None, Some("invalid".to_owned()))),
            };
            w.borrow_mut()[slot] = Some(f);
            let w = w.clone();
            Ok((Some(lua.create_function(move |_, ()| {
                w.borrow_mut()[slot] = None;
                Ok(())
            })?), None))
        })?;
        Ok(())
    }

    fn db_api(&self, vm: &Vm, name: &str, pending: &Pending, db_path: Option<PathBuf>) -> Result<(), String> {
        let lua = vm.lua();
        let null = lua.create_table().map_err(|e| e.to_string())?;
        null.set_readonly(true);
        vm.api("db").raw_set("NULL", null.clone()).map_err(|e| e.to_string())?;
        let lowercase = name.bytes().all(|b| !b.is_ascii_uppercase());
        let db: Rc<RefCell<Option<Db>>> = Rc::new(RefCell::new(db_path.filter(|_| lowercase).map(Db::new)));
        let why_none = if lowercase { "this server keeps no databases" } else { "a resource with a database needs a lowercase name" };
        for (fname, kind) in [("run", Kind::Run), ("all", Kind::All), ("one", Kind::One), ("scalar", Kind::Scalar), ("insert", Kind::Insert)] {
            let (db, pending, null) = (db.clone(), pending.clone(), null.clone());
            vm.function("db", fname, move |lua, (sql, a, b): (String, Value, Value)| {
                let (params, cb) = match (a, b) {
                    (Value::Function(f), _) => (Params::None, Some(f)),
                    (p, Value::Function(f)) => (params_of(&p)?, Some(f)),
                    (p, _) => (params_of(&p)?, None),
                };
                let result = match db.borrow_mut().as_mut() {
                    Some(d) => d.exec(kind, &sql, &params),
                    None => Err(why_none.to_owned()),
                };
                let mut out = MultiValue::new();
                match result {
                    Ok(answer) => out.push_back(answer_to_lua(lua, answer, &null)?),
                    Err(e) => {
                        out.push_back(Value::Nil);
                        out.push_back(Value::String(lua.create_string(&e)?));
                    }
                }
                match cb {
                    Some(f) => pending.borrow_mut().push((f, out)),
                    None => {
                        if out.len() > 1 {
                            // SixM reports an unanswered failure: here it becomes the call's error.
                            return Err(mlua::Error::runtime(format!("db.{fname}: {}", out[1].to_string().unwrap_or_default())));
                        }
                    }
                }
                Ok(())
            })?;
        }
        let pending = pending.clone();
        vm.function("db", "transaction", move |lua, (list, cb): (Table, Option<Function>)| {
            let mut queries = Vec::new();
            for v in list.sequence_values::<Value>() {
                match v? {
                    Value::String(s) => queries.push((s.to_str()?.to_string(), Params::None)),
                    Value::Table(t) => queries.push((t.raw_get::<String>("query")?, params_of(&t.raw_get::<Value>("values")?)?)),
                    _ => return Err(mlua::Error::runtime("db.transaction takes SQL texts or {query=..., values=...}")),
                }
            }
            let result = match db.borrow_mut().as_mut() {
                Some(d) => d.transaction(&queries),
                None => Err(why_none.to_owned()),
            };
            let mut out = MultiValue::new();
            out.push_back(Value::Boolean(result.is_ok()));
            if let Err(e) = result {
                out.push_back(Value::String(lua.create_string(&e)?));
            }
            if let Some(f) = cb {
                pending.borrow_mut().push((f, out));
            }
            Ok(())
        })?;
        Ok(())
    }
}

/// Database callbacks waiting after a call, each within the resource's time limit. Their errors.
/// Where a player is for areas, if the server has seen them.
fn pose_of(p: &ResPlayer, now: Instant) -> Option<(u16, Pose)> {
    use vicelink_mp_proto::pflag;
    let (at, flags, seat) = p.seen?;
    let pos = p.pos?;
    Some((
        p.id,
        Pose {
            pos,
            dimension: p.dimension,
            fresh: now.saturating_duration_since(at) <= areas::STALE,
            alive: flags & pflag::DEAD == 0,
            on_foot: flags & pflag::IN_VEHICLE == 0,
            driving: flags & pflag::IN_VEHICLE != 0 && seat == 0,
        },
    ))
}

fn read_pos(t: &Table) -> Option<[f32; 3]> {
    Some([t.raw_get::<f64>("x").ok()? as f32, t.raw_get::<f64>("y").ok()? as f32, t.raw_get::<f64>("z").ok()? as f32])
}

fn pump(r: &mut Running) -> Vec<String> {
    let mut errors = Vec::new();
    for _ in 0..MOST_CALLBACK_ROUNDS {
        let due = std::mem::take(&mut *r.pending.borrow_mut());
        if due.is_empty() {
            return errors;
        }
        for (f, args) in due {
            if let Err(e) = r.vm.guarded(|| f.call::<()>(args)) {
                errors.push(format!("db callback: {e}"));
            }
        }
    }
    let left = std::mem::take(&mut *r.pending.borrow_mut()).len();
    errors.push(format!("{left} database callbacks still waiting after {MOST_CALLBACK_ROUNDS} rounds; dropped"));
    errors
}

impl Store {
    fn load(path: PathBuf) -> Result<Store, String> {
        let map = match std::fs::read(&path) {
            Ok(b) => serde_json::from_slice(&b).map_err(|e| format!("store.json: {e}"))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => serde_json::Map::new(),
            Err(e) => return Err(format!("store.json: {e}")),
        };
        Ok(Store { path, map })
    }

    /// Sets (null: removes) and writes the whole file at once.
    fn set(&mut self, key: String, value: Json) -> Result<(), String> {
        if value.is_null() {
            self.map.remove(&key);
        } else {
            self.map.insert(key, value);
        }
        let text = serde_json::to_vec(&self.map).map_err(|e| e.to_string())?;
        if text.len() > MOST_STORE {
            return Err(format!("store.json would be larger than {} MiB", MOST_STORE >> 20));
        }
        crate::fsutil::write_atomic(&self.path, &text).map_err(|e| format!("store.json not saved: {e}"))
    }
}

/// `start` for one player: the files themselves for an older mod (chat lines, text only), or for a
/// mod that fetches (0.24.0) each file's SHA-256 with the size, title and needs for the consent
/// screen.
fn start_message(res: &manifest::Resource, fetches: bool) -> Json {
    if !fetches {
        return json!({ "t": "start", "r": res.name, "s": res.client_scripts, "f": res.client_texts() });
    }
    let hashes: serde_json::Map<String, Json> = res.client_hashes().into_iter().map(|(p, h)| (p, json!(manifest::hex(&h)))).collect();
    json!({
        "t": "start",
        "r": res.name,
        "s": res.client_scripts,
        "h": hashes,
        "n": res.client_bytes(),
        "title": res.title,
        "v": res.manifest.version,
        "by": res.authors,
        "needs": res.needs,
    })
}

/// A server player record; `full` adds the position (not in `player_joined` / `player_left`).
fn player_json(p: &ResPlayer, full: bool) -> Json {
    // `zone` is the older name of `dimension` (kept: scripts written for 0.24.0 betas read it).
    let mut j = json!({ "id": p.id, "name": p.name, "key": p.key, "dimension": p.dimension, "zone": p.dimension });
    if full {
        if let Some([x, y, z]) = p.pos {
            j["pos"] = json!({ "x": x, "y": y, "z": z });
        }
        j["car"] = json!(false); // shortcut: which shared car a player is in is not tracked for scripts yet; upgrade with the car sync's seat reports.
    }
    j
}

fn cell_of(v: &Value) -> mlua::Result<Cell> {
    Ok(match v {
        Value::Nil => Cell::Null,
        Value::Boolean(b) => Cell::Int(i64::from(*b)),
        Value::Integer(i) => Cell::Int(*i),
        Value::Number(n) if n.fract() == 0.0 && n.abs() < 9.0e15 => Cell::Int(*n as i64),
        Value::Number(n) => Cell::Real(*n),
        Value::String(s) => Cell::Text(s.to_str()?.to_string()),
        Value::Table(t) if t.is_readonly() => Cell::Null, // db.NULL
        _ => return Err(mlua::Error::runtime("a database value is nil, a boolean, a number or text")),
    })
}

fn params_of(v: &Value) -> mlua::Result<Params> {
    let Value::Table(t) = v else {
        return if v.is_nil() { Ok(Params::None) } else { Ok(Params::List(vec![cell_of(v)?])) };
    };
    if t.raw_len() > 0 {
        let mut list = Vec::new();
        for i in 1..=t.raw_len() {
            list.push(cell_of(&t.raw_get::<Value>(i)?)?);
            if list.len() > db::MOST_VALUES {
                return Err(mlua::Error::runtime(format!("more than {} values", db::MOST_VALUES)));
            }
        }
        return Ok(Params::List(list));
    }
    let mut named = Vec::new();
    for pair in t.pairs::<String, Value>() {
        let (k, v) = pair?;
        named.push((k, cell_of(&v)?));
        if named.len() > db::MOST_VALUES {
            return Err(mlua::Error::runtime(format!("more than {} values", db::MOST_VALUES)));
        }
    }
    Ok(Params::Named(named))
}

fn cell_to_lua(lua: &mlua::Lua, c: Cell, null: &Table) -> mlua::Result<Value> {
    Ok(match c {
        Cell::Null => Value::Table(null.clone()),
        // Past what a Luau number holds exactly: decimal text, as SixM gives it.
        Cell::Int(i) if i.unsigned_abs() > (1 << 53) => Value::String(lua.create_string(i.to_string())?),
        Cell::Int(i) => Value::Number(i as f64),
        Cell::Real(r) => Value::Number(r),
        Cell::Text(t) => Value::String(lua.create_string(t)?),
    })
}

fn row_to_lua(lua: &mlua::Lua, row: db::Row, null: &Table) -> mlua::Result<Table> {
    let t = lua.create_table()?;
    for (k, c) in row {
        t.raw_set(k, cell_to_lua(lua, c, null)?)?;
    }
    Ok(t)
}

fn answer_to_lua(lua: &mlua::Lua, a: Answer, null: &Table) -> mlua::Result<Value> {
    Ok(match a {
        Answer::Count(n) => Value::Number(n as f64),
        Answer::Insert(id) => Value::Number(id as f64),
        Answer::Scalar(c) => cell_to_lua(lua, c, null)?,
        Answer::One(None) => Value::Nil,
        Answer::One(Some(r)) => Value::Table(row_to_lua(lua, r, null)?),
        Answer::Rows(rows) => {
            let t = lua.create_table()?;
            for r in rows {
                t.raw_push(row_to_lua(lua, r, null)?)?;
            }
            Value::Table(t)
        }
    })
}

