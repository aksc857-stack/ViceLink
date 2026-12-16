//! A player's side of SixM-style resources: the client scripts a server sends run here, one
//! [`Vm`] each, with SixM's client functions. Nothing here touches the game: the game gives a
//! [`ClientWorld`] each frame and carries out the [`ClientAction`]s, so the whole thing runs in
//! tests too.
//!
//! Server to player: lines `$VLMP:XR:<wire line>` (see [`crate::wire`]) carrying JSON messages
//! `{"t":"start","r":name,"s":[scripts],"f":{path:text}}`, `{"t":"stop","r":name}` and
//! `{"t":"ev","e":event,"a":[args]}`. Player to server: chat lines `$VLMP:XC:<wire line>`
//! carrying `{"e":event,"a":[args]}`.
//!
//! 0.24.0 (`caps::CONTENT`): `start` may name its files by SHA-256 instead
//! (`"h":{path:hex},"n":bytes,"title","v","by","needs"`). The host then asks the game for them
//! ([`ClientAction::Fetch`]); the game asks the player (consent), takes what its cache has, fetches
//! the rest, and hands them in with [`ClientHost::provide`], which checks every hash first.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::time::Instant;

use mlua::{Value, Variadic};
use serde_json::json;

use crate::stubs::{self, Used};
use crate::wire::{self, Joiner};
use crate::{Json, Limits, Vm, to_json};

/// What a server's line starts with.
pub const FROM_SERVER: &str = "$VLMP:XR:";
/// What a player's line to the server starts with.
pub const TO_SERVER: &str = "$VLMP:XC:";
/// The largest message a player takes from a server (a resource's whole client part).
pub const MAX_FROM_SERVER: usize = crate::manifest::MAX_CLIENT_BYTES + 64 * 1024;
/// The largest message a player sends (SixM: 1 MiB; small here, it goes in 200-byte lines).
pub const MAX_TO_SERVER: usize = 16 * 1024;
/// Error lines logged for one resource before the rest are only counted.
const MOST_ERROR_LINES: u32 = 20;

/// Another player as this game sees them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ClientPlayer {
    pub id: u32,
    pub name: String,
    pub pos: Option<[f32; 3]>,
}

/// What the game knows now, given before each call.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ClientWorld {
    /// Our own id and name on the server.
    pub me: Option<(u32, String)>,
    pub my_pos: Option<[f32; 3]>,
    /// Degrees, as `GetEntityHeading` gives it.
    pub my_heading: Option<f32>,
    pub players: Vec<ClientPlayer>,
    /// Round trip to the server, ms.
    pub latency_ms: Option<u32>,
    pub waypoint: Option<[f32; 3]>,
    pub teleport_busy: bool,
    /// The story (true) or free roam.
    pub story: bool,
}

/// Something a resource asked the game to do.
#[derive(Clone, Debug, PartialEq)]
pub enum ClientAction {
    /// `ui.notify`: text (first 300 characters), shown `ms` (500..=15000).
    Notify { text: String, ms: u32 },
    /// `teleport.to`; `ground`: find the ground from above.
    Teleport { pos: [f32; 3], ground: bool },
    /// A chat line to send to the server as it is (a `$VLMP:XC:` line).
    Send(String),
    /// A resource named its files by hash (0.24.0): get them (after the player's consent), then
    /// [`ClientHost::provide`] them, or [`ClientHost::refuse`] it.
    Fetch(FetchRequest),
}

/// What a resource needs before it can start (0.24.0).
#[derive(Clone, Debug, PartialEq)]
pub struct FetchRequest {
    pub resource: String,
    pub title: String,
    pub version: String,
    pub authors: Vec<String>,
    /// Its `[client]` needs (`natives`, `ui`, `audio`, ...), for the consent screen.
    pub needs: Json,
    /// Bytes of all its files (paths included).
    pub bytes: u64,
    /// Each file and its SHA-256.
    pub files: BTreeMap<String, [u8; 32]>,
}

/// A resource waiting for its files.
struct Waiting {
    scripts: Vec<String>,
    files: BTreeMap<String, [u8; 32]>,
}

#[derive(Default)]
struct Shared {
    world: ClientWorld,
    actions: Vec<ClientAction>,
    /// `net.emit` messages waiting to be cut into lines.
    out: Vec<Json>,
    /// Every running resource's commands: (resource, command).
    commands: Vec<(String, crate::CommandInfo)>,
}

struct Running {
    vm: Vm,
    files: Rc<BTreeMap<String, String>>,
    used: Used,
    logged_used: BTreeSet<String>,
    errors: u32,
}

/// Every resource a server gave this player.
pub struct ClientHost {
    running: BTreeMap<String, Running>,
    shared: Rc<RefCell<Shared>>,
    joiner: Joiner,
    next_msg: u32,
    log: Rc<dyn Fn(String)>,
    waiting: BTreeMap<String, Waiting>,
}

impl ClientHost {
    /// `log` gets one line per load, refusal, error and `print`.
    pub fn new(log: impl Fn(String) + 'static) -> ClientHost {
        ClientHost { running: BTreeMap::new(), shared: Rc::default(), joiner: Joiner::new(MAX_FROM_SERVER, 8), next_msg: 1, log: Rc::new(log), waiting: BTreeMap::new() }
    }

    pub fn set_world(&mut self, world: ClientWorld) {
        self.shared.borrow_mut().world = world;
    }

    /// Every running resource's command names (restricted ones too: they still run here).
    pub fn command_names(&self) -> BTreeSet<String> {
        self.running.values().flat_map(|r| r.vm.commands()).map(|c| c.name).collect()
    }

    /// The resources running now.
    pub fn names(&self) -> Vec<String> {
        self.running.keys().cloned().collect()
    }

    /// A server line (after [`FROM_SERVER`]). Whole messages are acted on at once.
    pub fn on_line(&mut self, line: &str, now: Instant) {
        match self.joiner.push(line, now) {
            Ok(Some(text)) => self.on_message(&text),
            Ok(None) => {}
            Err(e) => (self.log)(format!("[res] refused from the server: {e}")),
        }
    }

    fn on_message(&mut self, text: &str) {
        let msg: Json = match serde_json::from_str(text) {
            Ok(m) => m,
            Err(e) => return (self.log)(format!("[res] refused from the server: not JSON ({e})")),
        };
        let name = msg["r"].as_str().unwrap_or_default().to_owned();
        match msg["t"].as_str() {
            Some("start") if msg["h"].is_object() => self.on_start_by_hash(&name, &msg),
            Some("start") => {
                let scripts: Vec<String> = msg["s"].as_array().into_iter().flatten().filter_map(|s| s.as_str().map(str::to_owned)).collect();
                let files: BTreeMap<String, String> = msg["f"].as_object().into_iter().flatten().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned()))).collect();
                self.start(&name, &scripts, files);
            }
            Some("stop") => {
                self.waiting.remove(&name);
                self.stop(&name);
            }
            Some("ev") => {
                let event = msg["e"].as_str().unwrap_or_default();
                let args = msg["a"].as_array().cloned().unwrap_or_default();
                for r in self.running.values_mut() {
                    if r.vm.listens(event) {
                        let errors = r.vm.fire_net(event, None, &args);
                        report(&self.log, r, errors);
                    }
                }
            }
            other => (self.log)(format!("[res] refused from the server: unknown message {other:?}")),
        }
    }

    fn on_start_by_hash(&mut self, name: &str, msg: &Json) {
        if !crate::manifest::valid_name(name) {
            return (self.log)(format!("[res] refused from the server: a resource named {name:?}"));
        }
        let scripts: Vec<String> = msg["s"].as_array().into_iter().flatten().filter_map(|s| s.as_str().map(str::to_owned)).collect();
        let mut files = BTreeMap::new();
        for (path, h) in msg["h"].as_object().into_iter().flatten() {
            let Some(hash) = h.as_str().and_then(crate::manifest::from_hex) else {
                return (self.log)(format!("[res] {name} refused: {path} has no proper hash"));
            };
            if !crate::manifest::valid_path(path) || !crate::manifest::client_type_ok(path) {
                return (self.log)(format!("[res] {name} refused: {path:?} is not a file a server may send"));
            }
            files.insert(path.clone(), hash);
        }
        if files.len() > crate::manifest::MAX_PACKAGE_FILES {
            return (self.log)(format!("[res] {name} refused: more than {} files", crate::manifest::MAX_PACKAGE_FILES));
        }
        if let Some(s) = scripts.iter().find(|s| !files.contains_key(*s)) {
            return (self.log)(format!("[res] {name} refused: its script {s} is not among its files"));
        }
        let bytes = msg["n"].as_u64().unwrap_or(0);
        if bytes > crate::manifest::MAX_PACKAGE_BYTES as u64 {
            return (self.log)(format!("[res] {name} refused: {} MiB is over the {} MiB a package may be", bytes >> 20, crate::manifest::MAX_PACKAGE_BYTES >> 20));
        }
        let text = |k: &str| msg[k].as_str().unwrap_or_default().chars().take(80).collect::<String>();
        let req = FetchRequest {
            resource: name.to_owned(),
            title: if text("title").is_empty() { name.to_owned() } else { text("title") },
            version: text("v"),
            authors: msg["by"].as_array().into_iter().flatten().filter_map(|a| a.as_str().map(|s| s.chars().take(120).collect())).take(8).collect(),
            needs: msg["needs"].clone(),
            bytes,
            files: files.clone(),
        };
        (self.log)(format!("[res] {name}: {} files, {} KiB to check against the cache", files.len(), bytes.div_ceil(1024)));
        self.waiting.insert(name.to_owned(), Waiting { scripts, files });
        self.shared.borrow_mut().actions.push(ClientAction::Fetch(req));
    }

    /// The files of a resource that asked for them ([`ClientAction::Fetch`]). Every file must be
    /// there with its hash; then it starts. The error says what was wrong (it does not start).
    pub fn provide(&mut self, name: &str, files: BTreeMap<String, Vec<u8>>) -> Result<(), String> {
        let Some(w) = self.waiting.remove(name) else { return Err(format!("{name} is not waiting for files")) };
        let mut texts = BTreeMap::new();
        for (path, want) in &w.files {
            let Some(bytes) = files.get(path) else { return Err(format!("{name}: {path} is missing")) };
            if crate::manifest::sha256(bytes) != *want {
                return Err(format!("{name}: {path} is not the file the server named (hash differs)"));
            }
            // Binary files (images, sounds, fonts) are checked and kept by the game; scripts read text ones.
            if let Ok(t) = std::str::from_utf8(bytes) {
                texts.insert(path.clone(), t.to_owned());
            }
        }
        self.start(name, &w.scripts, texts);
        Ok(())
    }

    /// Whether a resource waits for its files.
    pub fn has_waiting(&self) -> bool {
        !self.waiting.is_empty()
    }

    /// The player said no (or the files could not be had): it never starts.
    pub fn refuse(&mut self, name: &str, why: &str) {
        if self.waiting.remove(name).is_some() {
            (self.log)(format!("[res] {name} not started: {why}"));
        }
    }

    fn start(&mut self, name: &str, scripts: &[String], files: BTreeMap<String, String>) {
        if !crate::manifest::valid_name(name) {
            return (self.log)(format!("[res] refused from the server: a resource named {name:?}"));
        }
        self.stop(name);
        let log = self.log.clone();
        let vm = match Vm::new(name, Limits::CLIENT, move |l| log(l)) {
            Ok(vm) => vm,
            Err(e) => return (self.log)(format!("[res] {name} refused: {e}")),
        };
        let files = Rc::new(files);
        let used = Used::default();
        if let Err(e) = self.api(&vm, &files, &used) {
            return (self.log)(format!("[res] {name} refused: {e}"));
        }
        for path in scripts {
            let Some(source) = files.get(path) else {
                return (self.log)(format!("[res] {name} refused: {path} was not sent"));
            };
            if let Err(e) = vm.load(path, source) {
                return (self.log)(format!("[res] {name} refused: {path}: {e}"));
            }
        }
        let mut r = Running { vm, files, used, logged_used: BTreeSet::new(), errors: 0 };
        (self.log)(format!("[res] {name} started ({} scripts, {} files)", scripts.len(), r.files.len()));
        let errors = r.vm.fire("resource_started", &[json!(name)]);
        report(&self.log, &mut r, errors);
        self.running.insert(name.to_owned(), r);
        self.list_commands();
    }

    fn list_commands(&mut self) {
        let all = self.running.iter().flat_map(|(n, r)| r.vm.commands().into_iter().filter(|c| !c.restricted).map(move |c| (n.clone(), c))).collect();
        self.shared.borrow_mut().commands = all;
    }

    /// Stops one resource (it gets `resource_stopping` first).
    pub fn stop(&mut self, name: &str) {
        if let Some(mut r) = self.running.remove(name) {
            let errors = r.vm.fire("resource_stopping", &[]);
            report(&self.log, &mut r, errors);
            (self.log)(format!("[res] {name} stopped"));
            self.list_commands();
        }
    }

    /// Stops everything (left the server).
    pub fn stop_all(&mut self) {
        self.waiting.clear();
        for name in self.names() {
            self.stop(&name);
        }
    }

    /// Once a frame: `tick` and due timers.
    pub fn tick(&mut self, now: Instant) {
        for e in self.joiner.expire(now) {
            (self.log)(format!("[res] {e}"));
        }
        for r in self.running.values_mut() {
            let mut errors = if r.vm.handles("tick") { r.vm.fire("tick", &[]) } else { Vec::new() };
            errors.extend(r.vm.tick());
            report(&self.log, r, errors);
        }
    }

    /// A local event for every resource (`player_joined`, `server_notice`, ...).
    pub fn fire(&mut self, event: &str, args: &[Json]) {
        for r in self.running.values_mut() {
            if r.vm.handles(event) {
                let errors = r.vm.fire(event, args);
                report(&self.log, r, errors);
            }
        }
    }

    /// `/name args` typed by this player: run by the first resource that registered it.
    /// False when none has it (it goes to the server then).
    pub fn command(&mut self, line: &str) -> bool {
        let raw = line.trim().trim_start_matches('/').trim();
        let mut words = raw.split_whitespace();
        let Some(name) = words.next() else { return false };
        let args: Vec<String> = words.map(str::to_owned).collect();
        let me = self.shared.borrow().world.me.as_ref().map_or(0, |m| m.0);
        for r in self.running.values_mut() {
            if let Some(result) = r.vm.command(name, me, &args, raw) {
                if let Err(e) = result {
                    report(&self.log, r, vec![format!("/{name}: {e}")]);
                }
                return true;
            }
        }
        false
    }

    /// What the resources asked for since the last call; `net.emit`s come as [`ClientAction::Send`] lines.
    pub fn take_actions(&mut self) -> Vec<ClientAction> {
        let mut s = self.shared.borrow_mut();
        let out = std::mem::take(&mut s.out);
        let mut actions = std::mem::take(&mut s.actions);
        drop(s);
        for msg in out {
            let text = msg.to_string();
            if text.len() > MAX_TO_SERVER {
                (self.log)(format!("[res] an event to the server of {} KiB not sent (most {} KiB)", text.len() / 1024, MAX_TO_SERVER / 1024));
                continue;
            }
            let id = self.next_msg;
            self.next_msg = self.next_msg.wrapping_add(1);
            actions.extend(wire::split(id, &text).into_iter().map(|l| ClientAction::Send(format!("{TO_SERVER}{l}"))));
        }
        actions
    }

    fn api(&self, vm: &Vm, files: &Rc<BTreeMap<String, String>>, used: &Used) -> Result<(), String> {
        vm.set("CLIENT", true)?;
        let s = self.shared.clone();
        vm.function("", "me", move |lua, ()| match &s.borrow().world.me {
            Some((id, name)) => {
                let t = lua.create_table()?;
                t.raw_set("id", *id)?;
                t.raw_set("name", name.as_str())?;
                Ok(Value::Table(t))
            }
            None => Ok(Value::Nil),
        })?;
        let s = self.shared.clone();
        vm.function("", "players", move |lua, ()| {
            let w = &s.borrow().world;
            let list = lua.create_table()?;
            for (id, name) in w.me.iter().map(|m| (m.0, m.1.as_str())).chain(w.players.iter().map(|p| (p.id, p.name.as_str()))) {
                let t = lua.create_table()?;
                t.raw_set("id", id)?;
                t.raw_set("name", name)?;
                list.raw_push(t)?;
            }
            Ok(list)
        })?;
        let s = self.shared.clone();
        vm.function("", "player", move |lua, id: u32| {
            let w = &s.borrow().world;
            let found = match &w.me {
                Some((me, name)) if *me == id => Some((name.clone(), w.my_pos, w.my_heading)),
                _ => w.players.iter().find(|p| p.id == id).map(|p| (p.name.clone(), p.pos, None)),
            };
            let Some((name, pos, heading)) = found else { return Ok(Value::Nil) };
            let t = lua.create_table()?;
            t.raw_set("id", id)?;
            t.raw_set("name", name)?;
            if let Some([x, y, z]) = pos {
                let p = lua.create_table()?;
                p.raw_set("x", x)?;
                p.raw_set("y", y)?;
                p.raw_set("z", z)?;
                t.raw_set("pos", p)?;
            }
            if let Some(h) = heading {
                t.raw_set("heading", h)?;
            }
            Ok(Value::Table(t))
        })?;
        let s = self.shared.clone();
        vm.function("", "roster_session", move |lua, ()| {
            let w = &s.borrow().world;
            let t = lua.create_table()?;
            t.raw_set("mode", if w.story { "story" } else { "free" })?;
            if let Some(ms) = w.latency_ms {
                t.raw_set("latency", ms.min(99_999))?;
            }
            Ok(t)
        })?;
        let s = self.shared.clone();
        vm.function("net", "emit", move |lua, (event, args): (String, Variadic<Value>)| {
            let args = to_json(lua, args)?;
            s.borrow_mut().out.push(json!({ "e": event, "a": args }));
            Ok(())
        })?;
        let f = files.clone();
        vm.function("files", "read", move |_, path: String| Ok(f.get(&path).cloned()))?;
        let s = self.shared.clone();
        vm.function("ui", "notify", move |_, (text, ms): (String, Option<f64>)| {
            let text: String = text.chars().take(300).collect();
            let ms = ms.unwrap_or(4000.0).clamp(500.0, 15_000.0) as u32;
            s.borrow_mut().actions.push(ClientAction::Notify { text, ms });
            Ok(())
        })?;
        let s = self.shared.clone();
        vm.function("teleport", "to", move |_, (x, y, z, ground): (f64, f64, f64, Option<bool>)| {
            if [x, y, z].iter().any(|v| !v.is_finite() || v.abs() >= 100_000.0) {
                return Err(mlua::Error::runtime("teleport.to: each number finite and within 100000"));
            }
            s.borrow_mut().actions.push(ClientAction::Teleport { pos: [x as f32, y as f32, z as f32], ground: ground == Some(true) });
            Ok(())
        })?;
        let s = self.shared.clone();
        vm.function("teleport", "busy", move |_, ()| Ok(s.borrow().world.teleport_busy))?;
        let s = self.shared.clone();
        vm.function("", "waypoint", move |_, ()| {
            let mut out = mlua::MultiValue::new();
            if let Some(p) = s.borrow().world.waypoint {
                out.extend(p.map(|v| Value::Number(f64::from(v))));
            }
            Ok(out)
        })?;
        // Every running resource's commands, restricted ones left out (as SixM does).
        let s = self.shared.clone();
        vm.function("", "commands", move |lua, ()| {
            let list = lua.create_table()?;
            for (res, c) in &s.borrow().commands {
                let t = lua.create_table()?;
                t.raw_set("name", c.name.as_str())?;
                t.raw_set("help", c.help.as_str())?;
                t.raw_set("usage", c.usage.as_str())?;
                t.raw_set("details", lua.create_sequence_from(c.details.iter().map(String::as_str))?)?;
                let complete = lua.create_table()?;
                for words in &c.complete {
                    complete.raw_push(lua.create_sequence_from(words.iter().map(String::as_str))?)?;
                }
                t.raw_set("complete", complete)?;
                t.raw_set("resource", res.as_str())?;
                list.raw_push(t)?;
            }
            Ok(list)
        })?;
        stubs::install(vm, stubs::CLIENT, used)?;
        Ok(())
    }
}

/// Logs a resource's errors and new stubs it used, within [`MOST_ERROR_LINES`].
fn report(log: &Rc<dyn Fn(String)>, r: &mut Running, errors: Vec<String>) {
    let name = r.vm.name().to_owned();
    for e in errors {
        r.errors += 1;
        if r.errors <= MOST_ERROR_LINES {
            log(format!("[res] {name} error: {e}"));
        } else if r.errors == MOST_ERROR_LINES + 1 {
            log(format!("[res] {name}: more errors; not logged until it restarts"));
        }
    }
    let used = r.used.borrow();
    let new: Vec<&String> = used.iter().filter(|u| !r.logged_used.contains(*u)).collect();
    if !new.is_empty() {
        log(format!("[res] {name} uses what Vice Link doesn't have yet: {}", new.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")));
        let new: Vec<String> = new.into_iter().cloned().collect();
        drop(used);
        r.logged_used.extend(new);
    }
}
