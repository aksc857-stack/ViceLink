// SPDX-License-Identifier: GPL-3.0-or-later
//! Cutscene study probe (0.20.0): proves in game how mission cutscenes run, so we can tell
//! whether one can be mirrored to a second player. Evidence and the open questions are in
//! `docs/research/cutscenes/NOTES.md`.
//!
//! - **Passive, on by default, reads only.** Every 500 ms: the scene the local player is in
//!   (the engine lookup inside `_FIND_SCENE_FOR_ENTITY`, without the script object that native
//!   allocates), then its running / finished / time / phase / rate through the AnimScene method
//!   wrappers. `[cutscene]` lines: start, status, end.
//! - **Opt-in** (`/cutscene dump|rate|pause|off|on` in chat): a one-shot dump, a rate test and a
//!   pause test on the scene that is playing. Each has a hard time limit, restores what it
//!   changed and cancels with a logged reason; nothing retries.
//! - Any read that fails stops the probe for this session, with the reason.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use vicelink_game::natives::{self, Arg};

use crate::logger::LogHandle;
use crate::sync::coop_scene::{call, local_handle};
use crate::sync::{SessionStartInfo, SyncModule, TickCtx};

/// Engine lookup `(u64* out, const [u64; 2]* entity) -> void`: the scene handle the entity
/// plays in, 0 when none. `_FIND_SCENE_FOR_ENTITY` (`0x04BF3A70` -> `0x04C0BB50`) calls it and
/// only then wraps the result in a script object (GC allocation, not done here).
const FIND_SCENE_INNER: u64 = 0x0316_2EB0;
// AnimScene method wrappers: native-handler shaped; slot 0 = pointer to the script object, they
// read only the u64 handle at `+0x10` and check it through the engine's handle lookup.
const M_IS_RUNNING: u64 = 0x04BF_E6D0;
const M_IS_FINISHED: u64 = 0x04BF_E790;
const M_GET_TIME: u64 = 0x04BF_F270;
const M_GET_PHASE: u64 = 0x04BF_F1A0;
const M_GET_RATE: u64 = 0x04BF_F0D0;
/// Slot 1: f32 rate.
const M_SET_RATE: u64 = 0x04BF_F010;
/// Slot 1: bool.
const M_SET_PAUSED: u64 = 0x04BF_EF30;
const IS_CUTSCENE_PLAYING: u64 = 0x04BF_56C0;

const POLL: Duration = Duration::from_millis(500);
/// Status lines per scene (10 minutes at 500 ms); the end line still comes.
const MAX_STATUS_LINES: u32 = 1200;
/// How long the rate / pause test holds its change before it reads and restores.
const EXP_HOLD: Duration = Duration::from_secs(2);
/// Hard limit for a whole experiment; past it, it restores and cancels.
const EXP_LIMIT: Duration = Duration::from_secs(5);
const TEST_RATE: f32 = 1.1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Request {
    Dump,
    Rate,
    Pause,
    Off,
    On,
}

static REQUEST: Mutex<Option<Request>> = Mutex::new(None);

pub fn parse(arg: &str) -> Option<Request> {
    match arg.trim().to_ascii_lowercase().as_str() {
        "dump" => Some(Request::Dump),
        "rate" => Some(Request::Rate),
        "pause" => Some(Request::Pause),
        "off" => Some(Request::Off),
        "on" => Some(Request::On),
        _ => None,
    }
}

/// `/cutscene <arg>` from chat (any thread): queues it for the game thread; the chat note.
pub fn request(arg: &str) -> String {
    let Some(r) = parse(arg) else {
        return "Usage: /cutscene dump | rate | pause | off | on (results go to the log)".into();
    };
    *REQUEST.lock().unwrap_or_else(|e| e.into_inner()) = Some(r);
    format!("Cutscene probe: {r:?} queued, see the [cutscene] lines in the log")
}

/// The script object the method wrappers read: only the handle at `+0x10`.
#[repr(C)]
struct SceneObj {
    _head: [u64; 2],
    handle: u64,
}

#[derive(Clone, Copy, Debug, Default)]
struct Reading {
    running: bool,
    finished: bool,
    time: f32,
    phase: f32,
    rate: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum ExpKind {
    Rate { orig: f32 },
    Pause,
}

#[derive(Clone, Copy, Debug)]
struct Experiment {
    kind: ExpKind,
    scene: u64,
    started: Instant,
    time0: f32,
    /// The change is undone (pause test: waiting one poll to see time move again).
    restored: bool,
}

#[derive(Default)]
pub struct CutsceneProbeModule {
    logger: Option<LogHandle>,
    /// Why the probe stopped for this session (`None`: running).
    stopped: Option<String>,
    off: bool,
    next_poll: Option<Instant>,
    scene: u64,
    scene_since: Option<Instant>,
    last: Option<Reading>,
    lines: u32,
    exp: Option<Experiment>,
}

impl CutsceneProbeModule {
    pub fn new(logger: Option<LogHandle>) -> Self {
        Self { logger, ..Self::default() }
    }

    fn log(&self, ctx: &TickCtx<'_>, msg: String) {
        if let Some(l) = self.logger.as_ref().or(ctx.logger) {
            l.important(format!("[cutscene] {msg}"));
        }
    }

    fn stop(&mut self, ctx: &TickCtx<'_>, why: String) {
        self.restore(ctx, "the probe stopped");
        self.log(ctx, format!("probe stopped for this session: {why}"));
        self.stopped = Some(why);
    }

    /// The scene handle the local player is in (0: none). `None`: could not look.
    fn find_scene(&self, ctx: &TickCtx<'_>) -> Option<u64> {
        ctx.game?;
        let h = local_handle(ctx)?;
        let ped = vicelink_game::mem::veh_read::<u64>((ctx.title_base + ctx.rvas.local_player_ped) as usize)?;
        let id = vicelink_game::mem::veh_read::<u32>((ped + ctx.rvas.ped_entity_id) as usize).unwrap_or(0);
        if vicelink_game::alive::check(ctx.title_base, ctx.rvas, id, false).is_err() {
            return Some(0);
        }
        // Ask the game's own native first; the internal lookup runs only while the player is in a
        // scene, so outside cutscenes the probe touches nothing new.
        let in_scene = call(ctx, "native.is_entity_playing_anim_scene", 0x03C0_E450, &[Arg::Handle(h), Arg::I32(0x1F), Arg::U64(0), Arg::U64(0)])
            .is_some_and(natives::ret_bool);
        if !in_scene {
            return Some(0);
        }
        let rva = ctx.rvas.get("cutscene.find_scene_inner").unwrap_or(FIND_SCENE_INNER);
        let mut out = 0u64;
        // SAFETY: lookup `(u64*, const [u64;2]*)` read in the exe (NOTES.md 3.1): it writes the
        // out qword on every path (0 when none); game thread; live, aligned local-player handle.
        let f: extern "system" fn(*mut u64, *const vicelink_game::entity::ScriptHandle) =
            unsafe { core::mem::transmute((ctx.title_base + rva) as usize) };
        f(&mut out, &h);
        Some(out)
    }

    fn method(ctx: &TickCtx<'_>, key: &str, rva: u64, scene: u64, arg: Option<Arg>) -> Option<[u64; 2]> {
        let obj = SceneObj { _head: [0; 2], handle: scene };
        let p = Arg::U64(&obj as *const SceneObj as u64);
        match arg {
            Some(a) => call(ctx, key, rva, &[p, a]),
            None => call(ctx, key, rva, &[p]),
        }
    }

    fn read(ctx: &TickCtx<'_>, scene: u64) -> Result<Reading, &'static str> {
        let f = |key: &str, rva: u64| -> Result<f32, &'static str> {
            let v = Self::method(ctx, key, rva, scene, None).map(|r| f32::from_bits(r[0] as u32)).ok_or("a method has no address")?;
            if v.is_finite() { Ok(v) } else { Err("a float read is not a number") }
        };
        let b = |key: &str, rva: u64| Self::method(ctx, key, rva, scene, None).map(natives::ret_bool).ok_or("a method has no address");
        Ok(Reading {
            running: b("cutscene.is_running", M_IS_RUNNING)?,
            finished: b("cutscene.is_finished", M_IS_FINISHED)?,
            time: f("cutscene.get_time", M_GET_TIME)?,
            phase: f("cutscene.get_phase", M_GET_PHASE)?,
            rate: f("cutscene.get_rate", M_GET_RATE)?,
        })
    }

    fn set_rate(ctx: &TickCtx<'_>, scene: u64, rate: f32) -> bool {
        Self::method(ctx, "cutscene.set_rate", M_SET_RATE, scene, Some(Arg::F32(rate))).is_some()
    }

    fn set_paused(ctx: &TickCtx<'_>, scene: u64, paused: bool) -> bool {
        Self::method(ctx, "cutscene.set_paused", M_SET_PAUSED, scene, Some(Arg::Bool(paused))).is_some()
    }

    /// Undoes a running experiment's change (best effort) and ends it with `why`.
    fn restore(&mut self, ctx: &TickCtx<'_>, why: &str) {
        let Some(e) = self.exp.take() else { return };
        let undone = match (e.kind, e.restored) {
            (_, true) => "nothing left to undo".to_owned(),
            (ExpKind::Rate { orig }, false) => format!("rate set back to {orig:.3}: {}", Self::set_rate(ctx, e.scene, orig)),
            (ExpKind::Pause, false) => format!("unpaused: {}", Self::set_paused(ctx, e.scene, false)),
        };
        self.log(ctx, format!("experiment {:?} cancelled: {why} ({undone})", e.kind));
    }

    fn start_experiment(&mut self, ctx: &TickCtx<'_>, r: Request) {
        if self.exp.is_some() {
            return self.log(ctx, format!("{r:?} refused: another experiment is running"));
        }
        if crate::coop::holding() != 0 || crate::coop::choosing() {
            return self.log(ctx, format!("{r:?} refused: the co-op hold has the game paused"));
        }
        let Some(cur) = self.last.filter(|_| self.scene != 0) else {
            return self.log(ctx, format!("{r:?} refused: no scene is playing on the local player"));
        };
        if !cur.running {
            return self.log(ctx, format!("{r:?} refused: the scene is not running"));
        }
        let (kind, ok) = match r {
            Request::Rate => {
                if cur.rate <= 0.0 {
                    return self.log(ctx, format!("rate refused: the rate reads {:.3}, nothing to restore to", cur.rate));
                }
                (ExpKind::Rate { orig: cur.rate }, Self::set_rate(ctx, self.scene, TEST_RATE))
            }
            _ => (ExpKind::Pause, Self::set_paused(ctx, self.scene, true)),
        };
        if !ok {
            return self.log(ctx, format!("{r:?} cancelled: the set method has no address"));
        }
        self.exp = Some(Experiment { kind, scene: self.scene, started: ctx.now, time0: cur.time, restored: false });
        self.log(ctx, format!("experiment {kind:?} started on scene {:#x} at time {:.3} (holds {}s)", self.scene, cur.time, EXP_HOLD.as_secs()));
    }

    /// One experiment step per poll, after the scene was read as `now`.
    fn step_experiment(&mut self, ctx: &TickCtx<'_>, now: Reading) {
        let Some(mut e) = self.exp else { return };
        let held = ctx.now.saturating_duration_since(e.started);
        if held > EXP_LIMIT {
            return self.restore(ctx, "time limit reached");
        }
        if held < EXP_HOLD {
            return;
        }
        let moved = now.time - e.time0;
        let secs = held.as_secs_f32();
        match (e.kind, e.restored) {
            (ExpKind::Rate { orig }, _) => {
                let back = Self::set_rate(ctx, e.scene, orig);
                let reads = Self::read(ctx, e.scene).map(|r| r.rate).unwrap_or(f32::NAN);
                self.exp = None;
                self.log(ctx, format!(
                    "rate result: rate read {:.3} while set to {TEST_RATE}; time moved {moved:.3} in {secs:.2}s wall (x{orig:.3} would be {:.3}, x{TEST_RATE} {:.3}); restored to {orig:.3}: {back}, reads {reads:.3}",
                    now.rate, secs * orig, secs * TEST_RATE
                ));
            }
            (ExpKind::Pause, false) => {
                let back = Self::set_paused(ctx, e.scene, false);
                self.log(ctx, format!(
                    "pause result: time moved {moved:.3} in {secs:.2}s while paused (running {}), unpaused: {back}",
                    now.running
                ));
                (e.restored, e.time0, e.started) = (true, now.time, ctx.now);
                self.exp = Some(e);
            }
            (ExpKind::Pause, true) => {
                self.exp = None;
                self.log(ctx, format!("pause result: after unpausing, time moved {moved:.3} in {secs:.2}s (running {})", now.running));
            }
        }
    }

    fn poll(&mut self, ctx: &TickCtx<'_>) {
        let Some(found) = self.find_scene(ctx) else { return };
        if found != self.scene {
            if self.scene != 0 {
                let secs = self.scene_since.map_or(0.0, |t| ctx.now.saturating_duration_since(t).as_secs_f32());
                let how = match self.last {
                    Some(r) if r.finished => "finished",
                    Some(_) => "stopped before the end (abort, skip or replaced)",
                    None => "never read",
                };
                let l = self.last.unwrap_or_default();
                self.log(ctx, format!("end scene {:#x} after {secs:.1}s: {how} (last time {:.3}, phase {:.3})", self.scene, l.time, l.phase));
                if self.exp.is_some_and(|e| e.scene == self.scene) {
                    self.exp = None;
                    self.log(ctx, "experiment cancelled: the scene ended (nothing left to undo)".into());
                }
            }
            (self.scene, self.scene_since, self.last, self.lines) = (found, Some(ctx.now), None, 0);
            if found != 0 {
                let cut = call(ctx, "native.is_cutscene_playing", IS_CUTSCENE_PLAYING, &[]).is_some_and(natives::ret_bool);
                self.log(ctx, format!("start scene {found:#x} on the local player (cutscene playing {cut}; name: not read, no proven getter)"));
            }
        }
        if self.scene == 0 {
            return;
        }
        let r = match Self::read(ctx, self.scene) {
            Ok(r) => r,
            Err(why) => return self.stop(ctx, format!("scene {:#x} not read: {why}", self.scene)),
        };
        self.lines += 1;
        if self.lines <= MAX_STATUS_LINES {
            self.log(ctx, format!(
                "scene {:#x} t {:.3} phase {:.3} rate {:.3} running {} finished {}",
                self.scene, r.time, r.phase, r.rate, r.running, r.finished
            ));
        } else if self.lines == MAX_STATUS_LINES + 1 {
            self.log(ctx, format!("scene {:#x}: further status lines left out (the end line still comes)", self.scene));
        }
        self.last = Some(r);
        self.step_experiment(ctx, r);
    }
}

impl SyncModule for CutsceneProbeModule {
    fn name(&self) -> &'static str {
        "cutscene_probe"
    }

    fn attach_logger(&mut self, logger: LogHandle) {
        self.logger = Some(logger);
    }

    fn on_session_start(&mut self, _info: &SessionStartInfo) {
        let logger = self.logger.take();
        *self = Self { logger, ..Self::default() };
    }

    /// A change still applied must be undone on a later tick.
    fn ticks_after_session(&self) -> bool {
        self.exp.is_some()
    }

    fn on_tick(&mut self, ctx: &mut TickCtx<'_>) {
        if ctx.game.is_none() {
            return;
        }
        let ctx = &*ctx;
        let req = REQUEST.lock().unwrap_or_else(|e| e.into_inner()).take();
        match req {
            Some(Request::Off) => {
                self.restore(ctx, "turned off");
                self.off = true;
                self.log(ctx, "probe off (/cutscene on turns it back on)".into());
            }
            Some(Request::On) => {
                self.off = false;
                self.log(ctx, format!("probe on{}", self.stopped.as_ref().map_or(String::new(), |w| format!(" (still stopped for this session: {w})"))));
            }
            Some(r) if self.off || self.stopped.is_some() => self.log(ctx, format!("{r:?} refused: the probe is off or stopped")),
            Some(Request::Dump) => {
                let cut = call(ctx, "native.is_cutscene_playing", IS_CUTSCENE_PLAYING, &[]).is_some_and(natives::ret_bool);
                let found = self.find_scene(ctx);
                let read = found.filter(|&s| s != 0).map(|s| Self::read(ctx, s));
                self.log(ctx, format!("dump: cutscene playing {cut}; scene {found:#x?}; {read:?}; experiment {:?}", self.exp.map(|e| e.kind)));
            }
            Some(r) => self.start_experiment(ctx, r),
            None => {}
        }
        if self.off || self.stopped.is_some() {
            return;
        }
        if self.next_poll.is_some_and(|t| ctx.now < t) {
            return;
        }
        self.next_poll = Some(ctx.now + POLL);
        self.poll(ctx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_commands() {
        assert_eq!(parse(" Dump "), Some(Request::Dump));
        assert_eq!(parse("rate"), Some(Request::Rate));
        assert_eq!(parse("PAUSE"), Some(Request::Pause));
        assert_eq!(parse("off"), Some(Request::Off));
        assert_eq!(parse("on"), Some(Request::On));
        assert_eq!(parse(""), None);
        assert_eq!(parse("create"), None, "creating a scene is not offered (unproven)");
    }

    #[test]
    fn handle_sits_where_the_wrappers_read_it() {
        let o = SceneObj { _head: [0; 2], handle: 0xABCD };
        assert_eq!(core::mem::offset_of!(SceneObj, handle), 0x10);
        assert_eq!(o.handle, 0xABCD);
    }
}
