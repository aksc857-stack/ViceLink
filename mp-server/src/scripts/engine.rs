// SPDX-License-Identifier: GPL-3.0-or-later
//! Loading, calling and turning off scripts.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use wasmi::{CompilationMode, Config, EnforcedLimits, Engine, Linker, Module, Store, StoreLimitsBuilder, TrapCode, TypedFunc, WasmParams, WasmResults};

use super::api::{self, HostState};
use super::kv::Kv;
use super::{Action, Event, Outcome, World};
use crate::Logger;

/// What one script may use. The defaults suit a 20 ms server tick on a small VPS.
#[derive(Clone, Debug)]
pub struct Limits {
    /// Instructions (wasmi fuel) for one event call.
    pub fuel_per_call: u64,
    /// Instructions for loading (start function and `on_load`).
    pub fuel_on_load: u64,
    /// Wall time of one call before the script is turned off (the watchdog).
    pub call_time: Duration,
    /// Wall time all calls of one script may use in a second.
    pub time_per_second: Duration,
    /// Linear memory cap.
    pub memory_bytes: usize,
    /// Largest `.wasm` file.
    pub wasm_bytes: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            fuel_per_call: 2_000_000,
            fuel_on_load: 20_000_000,
            call_time: Duration::from_millis(50),
            time_per_second: Duration::from_millis(200),
            memory_bytes: 16 << 20,
            wasm_bytes: 8 << 20,
        }
    }
}

/// The parsed `<name>.toml`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Manifest {
    pub name: String,
    pub version: String,
    pub author: String,
    pub perms: u8,
}

/// The scripting API this server offers. Raised only when something is added; nothing is ever
/// taken away, so a script written for any earlier API keeps running on every newer server.
pub const SCRIPT_API: u32 = 2;

/// Reads the manifest: `key = "text"` and `permissions = ["chat", ...]` lines, `#` comments.
pub fn parse_manifest(text: &str, fallback_name: &str) -> Result<Manifest, String> {
    // A script for a newer API may use keys and permissions this server does not know:
    // say "update the server" instead of the first unknown thing.
    let wanted = text.lines().find_map(|l| {
        let (k, v) = l.trim().split_once('=')?;
        (k.trim() == "api").then(|| v.trim().parse::<u32>().ok()).flatten()
    });
    if let Some(n) = wanted
        && n > SCRIPT_API
    {
        return Err(format!("this script needs scripting API {n}; this server has API {SCRIPT_API}: update the server to run it"));
    }
    let mut m = Manifest { name: fallback_name.to_owned(), version: String::new(), author: String::new(), perms: 0 };
    let mut has_perms = false;
    for (n, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let err = |what: &str| format!("manifest line {}: {what}", n + 1);
        let (k, v) = line.split_once('=').ok_or_else(|| err("expected key = value"))?;
        let v = v.trim();
        let string = |v: &str| -> Option<String> {
            let s = v.strip_prefix('"')?.strip_suffix('"')?;
            (!s.contains('"')).then(|| s.chars().filter(|c| !c.is_control()).take(64).collect())
        };
        match k.trim() {
            "name" => m.name = string(v).ok_or_else(|| err("name must be \"text\""))?,
            "version" => m.version = string(v).ok_or_else(|| err("version must be \"text\""))?,
            "author" => m.author = string(v).ok_or_else(|| err("author must be \"text\""))?,
            "api" => {
                v.parse::<u32>().ok().filter(|n| *n >= 1).ok_or_else(|| err("api must be a whole number from 1"))?;
            }
            "permissions" => {
                let inner = v.strip_prefix('[').and_then(|v| v.strip_suffix(']')).ok_or_else(|| err("permissions must be [\"chat\", ...]"))?;
                for p in inner.split(',').map(str::trim).filter(|p| !p.is_empty()) {
                    let p = string(p).ok_or_else(|| err("each permission must be \"text\""))?;
                    let bit = api::PERMISSIONS.iter().find(|(n, _)| *n == p).map(|(_, b)| *b).ok_or_else(|| {
                        err(&format!("unknown permission '{p}' (known: chat, economy, teleport, kick, timers)"))
                    })?;
                    m.perms |= bit;
                }
                has_perms = true;
            }
            other => return Err(err(&format!("unknown key '{other}'"))),
        }
    }
    if !has_perms {
        return Err("the manifest has no permissions line (use permissions = [] for none)".to_owned());
    }
    Ok(m)
}

/// Names in `server.ini` become file names: keep them plain.
fn valid_name(n: &str) -> bool {
    (1..=32).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

struct Live {
    store: Store<HostState>,
    join: Option<TypedFunc<(i32, i32), ()>>,
    leave: Option<TypedFunc<i32, ()>>,
    chat: Option<TypedFunc<i32, i32>>,
    command: Option<TypedFunc<i32, i32>>,
    tick: Option<TypedFunc<(), ()>>,
    death: Option<TypedFunc<(i32, i32, i32), ()>>,
    race: Option<TypedFunc<(i32, i32, i32, i32, i32), ()>>,
    timer: Option<TypedFunc<i32, ()>>,
}

struct Script {
    id: String,
    manifest: Option<Manifest>,
    sha256: String,
    /// `None` = running.
    off: Option<String>,
    live: Option<Live>,
    next_tick: Instant,
    spent: Duration,
    spent_since: Instant,
}

impl Script {
    fn new(id: &str, now: Instant) -> Self {
        Self {
            id: id.to_owned(),
            manifest: None,
            sha256: String::new(),
            off: None,
            live: None,
            next_tick: now + Duration::from_secs(1),
            spent: Duration::ZERO,
            spent_since: now,
        }
    }

    fn turn_off(&mut self, why: String, logger: &Logger) {
        if let Some(live) = self.live.as_mut()
            && let Err(e) = live.store.data_mut().kv.flush()
        {
            logger.error(format!("[scripts] {}: {e}", self.id));
        }
        self.live = None;
        logger.error(format!("[scripts] {} turned off: {why}", self.id));
        self.off = Some(why);
    }

    /// Calls one export with `fuel`; a trap or a broken limit turns the script off. The actions of
    /// a call that failed are dropped (they are applied only for calls that finished).
    #[allow(clippy::too_many_arguments)]
    fn call<P: WasmParams, R: WasmResults>(
        &mut self,
        pick: impl Fn(&Live) -> Option<TypedFunc<P, R>>,
        args: P,
        strs: [String; 2],
        world: &mut World,
        now: Instant,
        limits: &Limits,
        logger: &Logger,
        out: &mut Vec<Action>,
    ) -> Option<R> {
        let live = self.live.as_mut()?;
        let f = pick(live)?;
        let st = live.store.data_mut();
        st.world = std::mem::take(world);
        st.strs = strs;
        st.now = now;
        if let Err(e) = live.store.set_fuel(limits.fuel_per_call) {
            self.turn_off(format!("cannot set its instruction limit: {e}"), logger);
            return None;
        }
        let started = Instant::now();
        let r = f.call(&mut live.store, args);
        let took = started.elapsed();
        let st = live.store.data_mut();
        *world = std::mem::take(&mut st.world);
        let actions = std::mem::take(&mut st.actions);
        if now.saturating_duration_since(self.spent_since) >= Duration::from_secs(1) {
            (self.spent, self.spent_since) = (Duration::ZERO, now);
        }
        self.spent += took;
        let why = match &r {
            Err(e) => Some(describe(e, limits)),
            Ok(_) if took > limits.call_time => Some(format!("one call took {} ms (limit {} ms)", took.as_millis(), limits.call_time.as_millis())),
            Ok(_) if self.spent > limits.time_per_second => {
                Some(format!("used {} ms of server time in one second (limit {} ms)", self.spent.as_millis(), limits.time_per_second.as_millis()))
            }
            Ok(_) => None,
        };
        if r.is_ok() {
            out.extend(actions);
        }
        if let Some(why) = why {
            self.turn_off(why, logger);
        }
        r.ok()
    }
}

fn describe(e: &wasmi::Error, limits: &Limits) -> String {
    match e.as_trap_code() {
        Some(TrapCode::OutOfFuel) => format!("ran more than {} instructions in one call (an endless loop?)", limits.fuel_per_call),
        Some(TrapCode::StackOverflow) => "recursed too deep (call stack exhausted)".to_owned(),
        Some(TrapCode::GrowthOperationLimited) => format!("asked for more than {} MiB of memory", limits.memory_bytes >> 20),
        Some(code) => format!("crashed: {code}"),
        None => format!("crashed: {e}"),
    }
}

/// Every running script of this server.
pub struct ScriptHost {
    dir: Option<PathBuf>,
    names: Vec<String>,
    logger: Logger,
    engine: Engine,
    linker: Option<Linker<HostState>>,
    scripts: Vec<Script>,
    deferred: Vec<Action>,
    limits: Limits,
}

impl ScriptHost {
    /// Loads `names` from `dir` (nothing when `names` is empty).
    pub fn new(dir: Option<PathBuf>, names: Vec<String>, logger: Logger, now: Instant) -> Self {
        Self::with_limits(dir, names, logger, now, Limits::default())
    }

    pub fn with_limits(dir: Option<PathBuf>, names: Vec<String>, logger: Logger, now: Instant, limits: Limits) -> Self {
        let mut config = Config::default();
        config.consume_fuel(true).compilation_mode(CompilationMode::Eager).enforced_limits(EnforcedLimits::strict());
        let engine = Engine::new(&config);
        let mut host = Self { dir, names, logger, engine, linker: None, scripts: Vec::new(), deferred: Vec::new(), limits };
        host.load_all(now);
        host
    }

    fn ensure_linker(&mut self) -> Result<(), String> {
        if self.linker.is_none() {
            let mut linker = Linker::new(&self.engine);
            api::define(&mut linker).map_err(|e| format!("the script API could not be set up ({e})"))?;
            self.linker = Some(linker);
        }
        Ok(())
    }

    fn load_all(&mut self, now: Instant) {
        if self.names.is_empty() {
            return;
        }
        if let Err(e) = self.ensure_linker() {
            self.logger.error(format!("[scripts] {e}; no scripts run"));
            return;
        }
        let mut seen = Vec::new();
        for id in self.names.clone() {
            if seen.contains(&id) {
                continue;
            }
            seen.push(id.clone());
            let mut script = Script::new(&id, now);
            if let Err(why) = self.load_one(&mut script, now) {
                self.logger.error(format!("[scripts] {id} not loaded: {why}"));
                script.off = Some(why);
                script.live = None;
            }
            self.scripts.push(script);
        }
    }

    fn load_one(&mut self, s: &mut Script, now: Instant) -> Result<(), String> {
        if !valid_name(&s.id) {
            return Err("script names use only a-z, 0-9, _ and - (up to 32)".to_owned());
        }
        let Some(dir) = self.dir.clone() else {
            return Err("this server has no scripts folder (only the dedicated server runs scripts)".to_owned());
        };
        let wasm_path = dir.join(format!("{}.wasm", s.id));
        let size = std::fs::metadata(&wasm_path).map_err(|e| format!("cannot read {}: {e}", wasm_path.display()))?.len();
        if size > self.limits.wasm_bytes {
            return Err(format!("{} is {size} bytes (limit {})", wasm_path.display(), self.limits.wasm_bytes));
        }
        let bytes = std::fs::read(&wasm_path).map_err(|e| format!("cannot read {}: {e}", wasm_path.display()))?;
        s.sha256 = Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect();
        let toml_path = dir.join(format!("{}.toml", s.id));
        let text = std::fs::read_to_string(&toml_path).map_err(|e| format!("cannot read its manifest {}: {e}", toml_path.display()))?;
        let manifest = parse_manifest(&text, &s.id)?;
        s.manifest = Some(manifest.clone());

        let module = Module::new(&self.engine, &bytes[..]).map_err(|e| format!("not a valid WebAssembly module: {e}"))?;
        for imp in module.imports() {
            if imp.module() != "vicelink" {
                return Err(format!(
                    "it imports {}.{}: scripts get no file, network or OS access, only the vicelink API (docs/SCRIPTING.md)",
                    imp.module(),
                    imp.name()
                ));
            }
        }
        let limits = StoreLimitsBuilder::new()
            .memory_size(self.limits.memory_bytes)
            .memories(1)
            .tables(4)
            .table_elements(10_000)
            .instances(1)
            .build();
        let kv = Kv::load(Some(dir.join(format!("{}.kv", s.id))));
        let mut store = Store::new(&self.engine, HostState::new(&s.id, self.logger.clone(), limits, manifest.perms, kv, now));
        store.limiter(|st| &mut st.limits);
        store.set_fuel(self.limits.fuel_on_load).map_err(|e| e.to_string())?;
        let linker = self.linker.as_ref().ok_or("no script API")?;
        let instance = linker.instantiate_and_start(&mut store, &module).map_err(|e| match e.as_trap_code() {
            Some(_) => format!("its start function {}", describe(&e, &self.limits)),
            None if e.to_string().contains("resource limiter") => format!("cannot start: it needs more than {} MiB of memory", self.limits.memory_bytes >> 20),
            None => format!("cannot start: {e} (docs/SCRIPTING.md lists the vicelink API)"),
        })?;
        fn get<P: WasmParams, R: WasmResults>(i: &wasmi::Instance, st: &Store<HostState>, name: &str) -> Result<Option<TypedFunc<P, R>>, String> {
            match i.get_func(st, name) {
                None => Ok(None),
                Some(f) => f.typed(st).map(Some).map_err(|_| format!("its export {name} has the wrong parameters (docs/SCRIPTING.md)")),
            }
        }
        let on_load: Option<TypedFunc<(), ()>> = get(&instance, &store, "on_load")?;
        s.live = Some(Live {
            join: get(&instance, &store, "on_player_join")?,
            leave: get(&instance, &store, "on_player_leave")?,
            chat: get(&instance, &store, "on_chat")?,
            command: get(&instance, &store, "on_command")?,
            tick: get(&instance, &store, "on_tick")?,
            death: get(&instance, &store, "on_death")?,
            race: get(&instance, &store, "on_race")?,
            timer: get(&instance, &store, "on_timer")?,
            store,
        });
        let m = &manifest;
        let perms = api::permission_names(m.perms);
        self.logger.info(format!(
            "[scripts] loaded {} ({}{}{}), sha256 {}, permissions: {}",
            s.id,
            m.name,
            if m.version.is_empty() { String::new() } else { format!(" {}", m.version) },
            if m.author.is_empty() { String::new() } else { format!(" by {}", m.author) },
            s.sha256,
            if perms.is_empty() { "none".to_owned() } else { perms.join(", ") }
        ));
        if let Some(f) = on_load {
            let load_limits = Limits { fuel_per_call: self.limits.fuel_on_load, ..self.limits.clone() };
            let mut world = World::default();
            s.call(|_| Some(f), (), Default::default(), &mut world, now, &load_limits, &self.logger, &mut self.deferred);
            if let Some(why) = &s.off {
                return Err(format!("on_load: {why}"));
            }
        }
        Ok(())
    }

    /// Some script is running.
    pub fn is_active(&self) -> bool {
        self.scripts.iter().any(|s| s.live.is_some())
    }

    /// Runs `ev` in every running script, in order. A blocked chat line or a handled command
    /// stops there.
    pub fn dispatch(&mut self, ev: Event<'_>, world: &mut World, now: Instant) -> Outcome {
        let mut out = Outcome::default();
        let (limits, logger) = (&self.limits, &self.logger);
        let id = |i: u16| i32::from(i);
        for s in &mut self.scripts {
            let claimed = match ev {
                Event::Join { id: p, number, name } => {
                    let n = i32::try_from(number).unwrap_or(i32::MAX);
                    s.call(|l| l.join, (id(p), n), [name.to_owned(), String::new()], world, now, limits, logger, &mut out.actions);
                    false
                }
                Event::Leave { id: p } => {
                    s.call(|l| l.leave, id(p), Default::default(), world, now, limits, logger, &mut out.actions);
                    false
                }
                Event::Chat { id: p, text } => {
                    s.call(|l| l.chat, id(p), [text.to_owned(), String::new()], world, now, limits, logger, &mut out.actions) == Some(1)
                }
                Event::Command { id: p, cmd, args } => {
                    s.call(|l| l.command, id(p), [cmd.to_owned(), args.to_owned()], world, now, limits, logger, &mut out.actions) == Some(1)
                }
                Event::Death { victim, killer, weapon } => {
                    s.call(|l| l.death, (id(victim), id(killer), weapon as i32), Default::default(), world, now, limits, logger, &mut out.actions);
                    false
                }
                Event::Race { what, race, player, a, b, track, reason } => {
                    let r = i32::try_from(race).unwrap_or(i32::MAX);
                    s.call(|l| l.race, (what, r, id(player), a, b), [track.to_owned(), reason.to_owned()], world, now, limits, logger, &mut out.actions);
                    false
                }
            };
            if claimed {
                out.claimed = true;
                break;
            }
        }
        self.defer_kicks(&mut out.actions);
        out
    }

    fn defer_kicks(&mut self, actions: &mut Vec<Action>) {
        let (kicks, rest): (Vec<_>, Vec<_>) = std::mem::take(actions).into_iter().partition(|a| matches!(a, Action::Kick { .. }));
        self.deferred.extend(kicks);
        *actions = rest;
    }

    /// `true` when [`Self::tick`] has something to run (so the server builds no world for nothing).
    pub fn tick_due(&self, now: Instant) -> bool {
        self.scripts.iter().any(|s| s.live.as_ref().is_some_and(|l| now >= s.next_tick || l.store.data().timers.iter().any(|(t, _)| now >= *t)))
    }

    /// `on_tick` once a second and due timers; saves changed stores once a second.
    pub fn tick(&mut self, world: &mut World, now: Instant) -> Vec<Action> {
        let mut out = Vec::new();
        let (limits, logger) = (&self.limits, &self.logger);
        for s in &mut self.scripts {
            let Some(live) = s.live.as_mut() else { continue };
            let mut due: Vec<(Instant, i32)> = Vec::new();
            live.store.data_mut().timers.retain(|&(t, tag)| {
                let fire = now >= t;
                if fire {
                    due.push((t, tag));
                }
                !fire
            });
            due.sort_by_key(|(t, _)| *t);
            for (_, tag) in due {
                s.call(|l| l.timer, tag, Default::default(), world, now, limits, logger, &mut out);
            }
            if now >= s.next_tick {
                s.next_tick = (s.next_tick + Duration::from_secs(1)).max(now);
                s.call(|l| l.tick, (), Default::default(), world, now, limits, logger, &mut out);
                if let Some(live) = s.live.as_mut()
                    && let Err(e) = live.store.data_mut().kv.flush()
                {
                    logger.error(format!("[scripts] {}: {e}", s.id));
                }
            }
        }
        self.defer_kicks(&mut out);
        out
    }

    /// Kicks asked for since the last call (applied at the server tick).
    pub fn take_deferred(&mut self) -> Vec<Action> {
        std::mem::take(&mut self.deferred)
    }

    /// Saves every changed store.
    pub fn flush(&mut self) {
        for s in &mut self.scripts {
            if let Some(live) = s.live.as_mut()
                && let Err(e) = live.store.data_mut().kv.flush()
            {
                self.logger.error(format!("[scripts] {}: {e}", s.id));
            }
        }
    }

    /// `scripts`, `scripts reload`, `scripts off <name>`.
    pub fn console(&mut self, args: &str, now: Instant) -> Vec<String> {
        let mut w = args.split_whitespace();
        match (w.next().map(str::to_ascii_lowercase).as_deref(), w.next()) {
            (None, _) => self.status_lines(),
            (Some("reload"), _) => {
                self.flush();
                self.scripts.clear();
                self.logger.info("[scripts] reloading from disk");
                self.load_all(now);
                let mut lines = vec!["Scripts reloaded (their timers start again)".to_owned()];
                lines.extend(self.status_lines());
                lines
            }
            (Some("off"), Some(name)) => match self.scripts.iter_mut().find(|s| s.id.eq_ignore_ascii_case(name)) {
                Some(s) if s.live.is_some() => {
                    s.turn_off("turned off from the console".to_owned(), &self.logger);
                    vec![format!("{} is off ('scripts reload' starts it again)", s.id)]
                }
                Some(s) => vec![format!("{} is not running", s.id)],
                None => vec![format!("No script called '{name}' (type 'scripts')")],
            },
            _ => vec!["Usage: scripts | scripts reload | scripts off <name>".to_owned()],
        }
    }

    fn status_lines(&self) -> Vec<String> {
        if self.scripts.is_empty() {
            let mut line = "No scripts: list them in server.ini (scripts = name1, name2) and put name.wasm and name.toml in the scripts folder".to_owned();
            if let Some(found) = self.dir.as_deref().map(wasm_files).filter(|f| !f.is_empty()) {
                line.push_str(&format!(". Found there: {}", found.join(", ")));
            }
            return vec![line];
        }
        let mut lines: Vec<String> = self
            .scripts
            .iter()
            .map(|s| {
                let state = match &s.off {
                    None => "running".to_owned(),
                    Some(why) => format!("OFF: {why}"),
                };
                let about = s.manifest.as_ref().map_or_else(String::new, |m| {
                    let perms = api::permission_names(m.perms);
                    format!(
                        " | {}{}{} | permissions: {}",
                        m.name,
                        if m.version.is_empty() { String::new() } else { format!(" {}", m.version) },
                        if m.author.is_empty() { String::new() } else { format!(" by {}", m.author) },
                        if perms.is_empty() { "none".to_owned() } else { perms.join(", ") }
                    )
                });
                let refused = s.live.as_ref().map_or(0, |l| l.store.data().rate_refused);
                format!(
                    "  {}: {state}{about}{}{}",
                    s.id,
                    if s.sha256.is_empty() { String::new() } else { format!(" | sha256 {}", &s.sha256[..16]) },
                    if refused > 0 { format!(" | {refused} actions refused (rate limit)") } else { String::new() }
                )
            })
            .collect();
        lines.insert(0, format!("Scripts ({} running of {}):", self.scripts.iter().filter(|s| s.live.is_some()).count(), self.scripts.len()));
        lines
    }

    /// Starts script `id` now and adds it to the list (`mods on`). On `Err` (why it can't start)
    /// nothing changed.
    pub fn enable(&mut self, id: &str, now: Instant) -> Result<(), String> {
        if self.is_running(id) {
            return Err(format!("{id} is already running"));
        }
        self.ensure_linker()?;
        let mut script = Script::new(id, now);
        self.load_one(&mut script, now)?;
        self.scripts.retain(|s| s.id != id);
        self.scripts.push(script);
        if !self.names.iter().any(|n| n == id) {
            self.names.push(id.to_owned());
        }
        Ok(())
    }

    /// Stops script `id` (its store saved) and takes it off the list (`mods off`); `false`
    /// when it was not listed.
    pub fn disable(&mut self, id: &str) -> bool {
        let listed = self.names.iter().any(|n| n == id);
        self.names.retain(|n| n != id);
        if let Some(i) = self.scripts.iter().position(|s| s.id == id) {
            let mut s = self.scripts.remove(i);
            if let Some(live) = s.live.as_mut()
                && let Err(e) = live.store.data_mut().kv.flush()
            {
                self.logger.error(format!("[scripts] {id}: {e}"));
            }
            self.logger.info(format!("[scripts] {id} stopped and taken off the list"));
            return true;
        }
        listed
    }

    /// Script `id` is loaded and running.
    pub fn is_running(&self, id: &str) -> bool {
        self.scripts.iter().any(|s| s.id == id && s.live.is_some())
    }

    /// `off` reason of script `id` (`None` while it runs), for tests and callers.
    pub fn off_reason(&self, id: &str) -> Option<&str> {
        self.scripts.iter().find(|s| s.id == id).and_then(|s| s.off.as_deref())
    }
}

impl Drop for ScriptHost {
    fn drop(&mut self) {
        self.flush();
    }
}

fn wasm_files(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(Result::ok)
                .filter_map(|e| e.file_name().to_str().and_then(|n| n.strip_suffix(".wasm")).map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}
