// SPDX-License-Identifier: GPL-3.0-or-later
//! Session world rules (`mp.ini` `[sync] police` / `random_events`, both off by default):
//!
//! - **No police:** max wanted level 0, random cops off, any wanted level cleared. All natives
//!   verified statically in `docs/research/police` (`set_max_wanted_level_h` `void(i32)`,
//!   `set_create_random_cops_h` `void(bool)`, `get/clear_player_wanted_level_h` `(CPed*)`).
//!   Restored (max 5, random cops on) when the session ends.
//! - **No random street events:** the engine launches each encounter as a short-lived script
//!   (seen in the 1.0.2 logs: `muggingplayerdrunkthief`, `coppatdown` ...). Those scripts, by name,
//!   get a graceful `_REQUEST_THREAD_EXIT(thread_id)` when they start (`docs/research/mp2/
//!   s3-missions-blips.md` §3.1F: safe for transient scripts, never for story controllers).
//!   Shops (`worldshops`, `gunnut`), banks and story scripts are never on the list.
//!
//! - **No random trains** (`trains = false`): `SET_RANDOM_TRAINS(false)` for the session (handler
//!   `0x04A90F80` -> `0x04AA0530`, a plain global switch), restored at the end. Trains already
//!   running stay; the ambient clearer never deletes trains either way.
//!
//! Every action is logged before it is made, so a crash points at its line.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use vicelink_game::mem::{USER_MIN_ADDR, veh_read};
use vicelink_game::ped::pose::joaat_lower_const as joaat;

use crate::logger::LogHandle;
use crate::sync::{SessionStartInfo, SyncModule, TickCtx};

static POLICE_LIVE: AtomicBool = AtomicBool::new(false);
static RANDOM_EVENTS_LIVE: AtomicBool = AtomicBool::new(false);
static TRAINS_LIVE: AtomicBool = AtomicBool::new(true);

pub fn set_live(police: bool, random_events: bool, trains: bool) {
    POLICE_LIVE.store(police, Ordering::Release);
    RANDOM_EVENTS_LIVE.store(random_events, Ordering::Release);
    TRAINS_LIVE.store(trains, Ordering::Release);
}

/// Random street encounters stopped when `random_events = false`. Names from the game's
/// `script_story000_master.rpf`; hashes match the `[story]` log lines.
const ENCOUNTER_SCRIPTS: &[&str] = &[
    "nieauthored",
    "nieemergent",
    "muggingplayerdrunkthief",
    "coppatdown",
    "touristphoto",
    "stuntinfluencer",
    "alleyambush",
    "atmmugging",
    "backseatholdup",
    "bangsonwindow",
    "beachbumpreacherrant",
    "blockingvehiclegang",
    "bridgejumpers",
    "brokendowncarracer",
    "bustedcheater",
    "carcrash",
    "carjackingadvancedai",
    "carjackingcat",
    "carjackingfightback",
    "carthieffail",
    "carthiefplayervehicletrunk",
    "drivebyplayer",
    "dumpsterped",
    "iecarcrashtrappedinfire",
    "playervehiclecarjacking",
    "nakedjohn",
    // 0.13.0: contacts that ring the player in a session (names from `script.rpf`; the 0.12.0
    // test log had `showroomcontact` and `cubancontact` start just before the call).
    "showroomcontact",
    "cubancontact",
    "dealercontact",
    "huntercontact",
    "mechaniccontact",
    "treasurehuntercontact",
    "moteldancerphonecall",
    "motelmanagerphonecall",
    "emergentsnipertarget_phonecall",
];

fn encounter_name(hash: u32) -> Option<&'static str> {
    ENCOUNTER_SCRIPTS.iter().copied().find(|n| joaat(n.as_bytes()) == hash)
}

/// Police in this session: `police` from `mp.ini`, and always during a co-op story mission (its
/// script sets the wanted levels it needs). Co-op free roam follows `mp.ini` too: police are not
/// shared yet, so one player's cops were invisible to the others (0.20.0 report).
fn police_wanted(police_setting: bool, coop_story_mission: bool) -> bool {
    police_setting || coop_story_mission
}

const EVENT_SCAN_INTERVAL: Duration = Duration::from_millis(500);
/// 0.21.0: a script the game starts again this many times within [`RELAUNCH_WINDOW`] of our stops
/// is left alone for the rest of the session. Its controller relaunches it every 1.5 s for as
/// long as we stop it (0.20.0 log: `cubancontact` stopped 399 times in 10 minutes); left alone it
/// ends by itself in about 4 s (same log, 01:21:41 -> 01:21:45).
const RELAUNCH_LIMIT: usize = 5;
const RELAUNCH_WINDOW: Duration = Duration::from_secs(30);

/// Per script: our recent stops, and the scripts we stopped fighting this session.
#[derive(Default)]
struct RelaunchGuard {
    recent: HashMap<u32, Vec<Instant>>,
    given_up: HashSet<u32>,
}

enum StopVerdict {
    Stop,
    /// Stopped too often: leave it alone from now on (log once).
    GiveUp,
    Skip,
}

impl RelaunchGuard {
    fn check(&mut self, hash: u32, now: Instant) -> StopVerdict {
        if self.given_up.contains(&hash) {
            return StopVerdict::Skip;
        }
        let stops = self.recent.entry(hash).or_default();
        stops.retain(|t| now.saturating_duration_since(*t) < RELAUNCH_WINDOW);
        if stops.len() >= RELAUNCH_LIMIT {
            self.recent.remove(&hash);
            self.given_up.insert(hash);
            return StopVerdict::GiveUp;
        }
        stops.push(now);
        StopVerdict::Stop
    }
}
const POLICE_INTERVAL: Duration = Duration::from_secs(1);
/// The max wanted level is re-applied this often (missions set it back to 3 or 5).
const POLICE_REAPPLY: Duration = Duration::from_secs(10);

const RVA_SET_MAX_WANTED_LEVEL_H: u64 = 0x03E9_60C0;
const RVA_SET_CREATE_RANDOM_COPS_H: u64 = 0x04BE_37F0;
const RVA_GET_PLAYER_WANTED_LEVEL_H: u64 = 0x0053_C100;
const RVA_CLEAR_PLAYER_WANTED_LEVEL_H: u64 = 0x03EB_8530;
const RVA_REQUEST_THREAD_EXIT: u64 = 0x0448_15E0;
const RVA_SET_RANDOM_TRAINS: u64 = 0x04A9_0F80;

#[derive(Default)]
pub struct WorldRulesModule {
    logger: Option<LogHandle>,
    in_session: bool,
    last_event_scan: Option<Instant>,
    last_police: Option<Instant>,
    last_police_apply: Option<Instant>,
    /// Police rules applied this session (restore on end).
    police_applied: bool,
    /// Random trains switched off this session (restore on end).
    trains_off: bool,
    stopped: HashSet<u32>,
    stopped_total: u32,
    relaunch: RelaunchGuard,
}

impl WorldRulesModule {
    pub fn new(logger: Option<LogHandle>) -> Self {
        Self { logger, ..Self::default() }
    }

    fn log(&self, ctx_logger: Option<&LogHandle>, msg: String) {
        if let Some(l) = ctx_logger.or(self.logger.as_ref()) {
            l.info(msg);
        }
    }

    fn rva(ctx: &TickCtx<'_>, key: &str, fallback: u64) -> Option<u64> {
        let r = ctx.rvas.get(key).unwrap_or(fallback);
        (ctx.title_base != 0 && r != 0).then(|| ctx.title_base + r)
    }

    fn local_ped(ctx: &TickCtx<'_>) -> Option<u64> {
        if ctx.rvas.local_player_ped == 0 {
            return None;
        }
        let ped = veh_read::<u64>((ctx.title_base + ctx.rvas.local_player_ped) as usize)?;
        ((ped as usize) >= USER_MIN_ADDR).then_some(ped)
    }

    fn set_police_globals(&mut self, ctx: &TickCtx<'_>, police_on: bool) {
        let max = if police_on { 5 } else { 0 };
        if let Some(f) = Self::rva(ctx, "set_max_wanted_level_h", RVA_SET_MAX_WANTED_LEVEL_H) {
            // SAFETY: verified `void(i32 level)` (clamps to 6), docs/research/police Q3.
            let f: extern "system" fn(i32) = unsafe { core::mem::transmute(f as usize) };
            f(max);
        }
        if let Some(f) = Self::rva(ctx, "set_create_random_cops_h", RVA_SET_CREATE_RANDOM_COPS_H) {
            // SAFETY: verified `void(bool on)` writing two global bytes.
            let f: extern "system" fn(u8) = unsafe { core::mem::transmute(f as usize) };
            f(u8::from(police_on));
        }
    }

    fn tick_police(&mut self, ctx: &TickCtx<'_>) {
        let police_on = police_wanted(POLICE_LIVE.load(Ordering::Acquire), crate::coop::sharing_mission());
        if police_on {
            if self.police_applied {
                self.log(ctx.logger, "[world] police enabled again: max wanted level 5, random cops on".into());
                self.set_police_globals(ctx, true);
                self.police_applied = false;
            }
            return;
        }
        if !self.police_applied || self.last_police_apply.is_none_or(|t| ctx.now.saturating_duration_since(t) >= POLICE_REAPPLY) {
            if !self.police_applied {
                self.log(ctx.logger, "[world] police off: setting max wanted level 0 and random cops off".into());
            }
            self.set_police_globals(ctx, false);
            self.police_applied = true;
            self.last_police_apply = Some(ctx.now);
        }
        let (Some(ped), Some(get), Some(clear)) = (
            Self::local_ped(ctx),
            Self::rva(ctx, "get_player_wanted_level_h", RVA_GET_PLAYER_WANTED_LEVEL_H),
            Self::rva(ctx, "clear_player_wanted_level_h", RVA_CLEAR_PLAYER_WANTED_LEVEL_H),
        ) else {
            return;
        };
        // SAFETY: verified `i32(CPed*)` / `void(CPed*)` on the local player ped.
        let get: extern "system" fn(u64) -> i32 = unsafe { core::mem::transmute(get as usize) };
        let level = get(ped);
        if level > 0 {
            self.log(ctx.logger, format!("[world] clearing wanted level {level} (police off)"));
            let clear: extern "system" fn(u64) = unsafe { core::mem::transmute(clear as usize) };
            clear(ped);
        }
    }

    fn set_random_trains(&mut self, ctx: &TickCtx<'_>, on: bool) {
        let Some(gt) = ctx.game else { return };
        let r = ctx.rvas.get("native.set_random_trains").unwrap_or(RVA_SET_RANDOM_TRAINS);
        let _ = vicelink_game::natives::call(gt, ctx.title_base, r, &[vicelink_game::natives::Arg::Bool(on)]);
        self.trains_off = !on;
    }

    fn tick_trains(&mut self, ctx: &TickCtx<'_>) {
        let want_off = !TRAINS_LIVE.load(Ordering::Acquire) && !crate::coop::active();
        if want_off == self.trains_off {
            return;
        }
        self.log(ctx.logger, format!("[world] random trains {}", if want_off { "off (trains = false)" } else { "on again" }));
        self.set_random_trains(ctx, !want_off);
    }

    fn tick_events(&mut self, ctx: &TickCtx<'_>) {
        if RANDOM_EVENTS_LIVE.load(Ordering::Acquire) || crate::coop::active() {
            return;
        }
        let Some(exit) = Self::rva(ctx, "terminate_script_thread", RVA_REQUEST_THREAD_EXIT) else { return };
        let threads = crate::sync::story_watch::scan(ctx.title_base, ctx.rvas);
        let live: HashSet<u32> = threads.iter().map(|t| t.thread_id).collect();
        self.stopped.retain(|id| live.contains(id));
        for t in threads {
            // Thread 0 is a slot whose script already ended (`state 7` in the `[story]` lines).
            if t.thread_id == 0 || self.stopped.contains(&t.thread_id) {
                continue;
            }
            let Some(name) = encounter_name(t.script_hash) else { continue };
            match self.relaunch.check(t.script_hash, ctx.now) {
                StopVerdict::Stop => {}
                StopVerdict::Skip => continue,
                StopVerdict::GiveUp => {
                    self.log(ctx.logger, format!(
                        "[world] '{name}' started again {RELAUNCH_LIMIT} times in {} s after our stops: left alone for this session (it ends by itself; stopping it only makes the game start it again)",
                        RELAUNCH_WINDOW.as_secs()
                    ));
                    continue;
                }
            }
            self.log(ctx.logger, format!("[world] stopping random event '{name}' (thread {}, random_events = false)", t.thread_id));
            // SAFETY: verified `_REQUEST_THREAD_EXIT` inner `void(u32 thread_id)`: graceful exit
            // request (thread+0x3A8 = 3), no scrThread context needed.
            let f: extern "system" fn(u32) = unsafe { core::mem::transmute(exit as usize) };
            f(t.thread_id);
            self.stopped.insert(t.thread_id);
            self.stopped_total = self.stopped_total.saturating_add(1);
        }
    }
}

impl SyncModule for WorldRulesModule {
    fn name(&self) -> &'static str {
        "world_rules"
    }

    fn ticks_after_session(&self) -> bool {
        true
    }

    fn attach_logger(&mut self, logger: LogHandle) {
        self.logger = Some(logger);
    }

    fn on_session_start(&mut self, _info: &SessionStartInfo) {
        self.in_session = true;
        self.police_applied = false;
        self.stopped.clear();
        self.stopped_total = 0;
        self.relaunch = RelaunchGuard::default();
    }

    fn on_session_end(&mut self, _reason: &str) {
        self.in_session = false;
        if self.stopped_total > 0 {
            self.log(None, format!("[world] {} random events stopped this session", self.stopped_total));
        }
    }

    fn on_tick(&mut self, ctx: &mut TickCtx<'_>) {
        if ctx.game.is_none() || ctx.title_base == 0 {
            return;
        }
        if !self.in_session {
            // Restore once after the session: police back to normal.
            if self.police_applied {
                self.log(ctx.logger, "[world] session over: police back to normal (max wanted level 5)".into());
                self.set_police_globals(ctx, true);
                self.police_applied = false;
            }
            if self.trains_off {
                self.log(ctx.logger, "[world] session over: random trains on again".into());
                self.set_random_trains(ctx, true);
            }
            return;
        }
        if self.last_police.is_none_or(|t| ctx.now.saturating_duration_since(t) >= POLICE_INTERVAL) {
            self.last_police = Some(ctx.now);
            self.tick_police(ctx);
            self.tick_trains(ctx);
        }
        if self.last_event_scan.is_none_or(|t| ctx.now.saturating_duration_since(t) >= EVENT_SCAN_INTERVAL) {
            self.last_event_scan = Some(ctx.now);
            self.tick_events(ctx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encounter_names_match_the_logged_hashes() {
        // Hashes from the 1.0.2 test logs (`[story] script started 0x...`).
        assert_eq!(encounter_name(0xF387_589A), Some("muggingplayerdrunkthief"));
        assert_eq!(encounter_name(0x71BD_9CF7), Some("nieauthored"));
        assert_eq!(encounter_name(0x354022B2), Some("coppatdown"));
        assert_eq!(encounter_name(0x13EA_F9D3), Some("cubancontact"));
        assert_eq!(encounter_name(0x7915_DFDF), Some("showroomcontact"));
        assert_eq!(encounter_name(0x781A_4398), Some("nakedjohn"));
        // Shops, banks and the story controller are never stopped.
        for keep in [0x9866_AF61u32 /* worldshops */, 0x77ED_AB43 /* gunnut */, 0xF226_8CED /* bank */, 0x5B5E_EFFE /* story000 */, 0x52C3_C328 /* bankfleecatequesta */] {
            assert_eq!(encounter_name(keep), None);
        }
    }

    #[test]
    fn a_script_started_again_and_again_is_left_alone_after_the_limit() {
        let mut g = RelaunchGuard::default();
        let t0 = Instant::now();
        let step = Duration::from_millis(1500);
        for i in 0..RELAUNCH_LIMIT as u32 {
            assert!(matches!(g.check(1, t0 + step * i), StopVerdict::Stop), "stop {i}");
        }
        assert!(matches!(g.check(1, t0 + step * RELAUNCH_LIMIT as u32), StopVerdict::GiveUp));
        assert!(matches!(g.check(1, t0 + Duration::from_secs(600)), StopVerdict::Skip), "never again this session");
        // Other scripts, and stops far apart, are not affected.
        assert!(matches!(g.check(2, t0), StopVerdict::Stop));
        for i in 0..10u32 {
            assert!(matches!(g.check(3, t0 + RELAUNCH_WINDOW * i), StopVerdict::Stop), "one stop per window is fine");
        }
    }

    #[test]
    fn police_follow_mp_ini_except_on_a_coop_story_mission() {
        assert!(!police_wanted(false, false), "police = false: off, co-op free roam included");
        assert!(police_wanted(false, true), "co-op story mission: on");
        assert!(police_wanted(true, false));
    }
}
