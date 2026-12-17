// SPDX-License-Identifier: GPL-3.0-or-later
//! Pluggable sync module registry (`SyncModule`) driven from the game's `MainTick`.
//!
//! Future sync tasks (player on-foot sync, vehicle sync, vehicle radio, mission lock) implement
//! [`SyncModule`] and register in [`modules`] so they receive session lifecycle hooks, decoded
//! inbound messages, roster updates, and budgeted game-thread ticks (`&mut TickCtx`) with access
//! to `&GameThread`, `&RvaTable`, and `&OutboundSender`, each timed under its own `sync_<name>`
//! profiler section.

pub mod character;
pub mod combat;
pub mod coop_scene;
pub mod cutscene_probe;
pub mod story_watch;
pub mod world_rules;
pub mod empty_world;
pub mod markers;
pub mod mem_watch;
pub mod mission_lock;
pub mod npcs;
pub mod players;
pub mod presence;
pub mod protect;
pub mod sky_camera;
pub mod vehicles;
pub mod world;
pub mod world_env;

use std::time::{Duration, Instant};

use vicelink_game::budget::FrameBudget;
use vicelink_game::entity::GameThread;
use vicelink_game::rva::RvaTable;

use crate::logger::LogHandle;
use crate::net::{InboundMsg, OutboundSender};
use crate::profiler::MpProfiler;
use crate::session::{RosterChange, RosterPlayer, SessionSnapshot, WelcomeInfo};
use crate::sync::presence::PresenceModule;

/// Session metadata passed to [`SyncModule::on_session_start`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionStartInfo {
    pub local_player_id: u16,
    pub local_player_name: String,
    pub server_name: String,
    pub host_name: String,
    pub max_players: u8,
    pub player_tick_hz: u8,
    pub vehicle_tick_hz: u8,
    pub traffic_tick_hz: u8,
    pub negotiated_caps: u32,
    pub is_hosting: bool,
}

impl SessionStartInfo {
    pub fn from_welcome(w: &WelcomeInfo, local_player_name: String, is_hosting: bool) -> Self {
        Self {
            local_player_id: w.player_id,
            local_player_name,
            server_name: w.server_name.clone(),
            host_name: w.host_name.clone(),
            max_players: w.max_players,
            player_tick_hz: w.player_tick_hz,
            vehicle_tick_hz: w.vehicle_tick_hz,
            traffic_tick_hz: w.traffic_tick_hz,
            negotiated_caps: w.negotiated_caps,
            is_hosting,
        }
    }
}

/// Per-frame game-thread context passed to [`SyncModule::on_tick`].
///
/// Always invoked on the main simulation thread when running in-game (`game: Some(&GameThread)`),
/// strictly within [`FrameBudget`], with **no locks held across game calls**.
pub struct TickCtx<'a> {
    /// Proof token for main-thread-only RAGE native/entity calls (`None` in headless tests).
    pub game: Option<&'a GameThread>,
    /// Resolved `game_scarlett_master.exe` image base (`0` in headless tests).
    pub title_base: u64,
    /// Loaded `rvas.json` offsets.
    pub rvas: &'a RvaTable,
    /// Current frame's three-tier time budget (S5 §5.1).
    pub budget: &'a mut FrameBudget,
    /// Non-blocking outbound sender to the `mp-net` worker thread.
    pub outbound: &'a OutboundSender,
    /// Read-only snapshot of the active session and roster.
    pub session: &'a SessionSnapshot,
    /// Current frame monotonic timestamp.
    pub now: Instant,
    /// Elapsed seconds since the previous tick (clamped to `[0.0, 0.25]`).
    pub dt_secs: f32,
    /// Optional off-thread logger handle.
    pub logger: Option<&'a LogHandle>,
}

/// Extension trait implemented by every multiplayer sync subsystem (presence, player, vehicle,
/// radio, mission lock, traffic).
pub trait SyncModule: Send {
    /// Short lowercase identifier; profiler records timing under `sync_<name>`.
    fn name(&self) -> &'static str;

    /// Optional hook receiving the DLL's off-thread [`LogHandle`] on registry initialization.
    fn attach_logger(&mut self, _logger: LogHandle) {}

    /// Called when the client enters `SessionState::Connected`.
    fn on_session_start(&mut self, _info: &SessionStartInfo) {}

    /// Called when leaving or disconnecting from a session (clean up any spawned entities/state).
    fn on_session_end(&mut self, _reason: &str) {}

    /// Called once per game frame while connected, within `ctx.budget`. Modules whose
    /// [`Self::ticks_after_session`] is true also get it for [`WIND_DOWN`] after the session ends.
    fn on_tick(&mut self, _ctx: &mut TickCtx<'_>) {}

    /// Opt in to the after-session ticks: for modules that finish their `on_session_end` work
    /// "on the next game tick" and do nothing else while out of a session.
    fn ticks_after_session(&self) -> bool {
        false
    }

    /// Keeps the after-session ticks going past [`WIND_DOWN`] (e.g. the sky camera still up).
    fn holds_wind_down(&self) -> bool {
        false
    }

    /// Called on the game thread for each decoded inbound gameplay message from `mp-net`.
    fn on_message(&mut self, _msg: &InboundMsg) {}

    /// Called when a player joins, leaves, or the authoritative roster updates.
    fn on_roster_change(&mut self, _change: &RosterChange, _roster: &[RosterPlayer]) {}

    /// Optional short plain-text HUD notice line (e.g., `"Alex joined"`).
    fn hud_notice(&self, _now: Instant) -> Option<&str> {
        None
    }
}

/// Returns the ordered list of built-in [`SyncModule`]s driven from the main tick.
///
/// Plug player, vehicle, radio, and mission-lock sync modules in here.
pub fn modules() -> Vec<Box<dyn SyncModule>> {
    vec![
        Box::new(PresenceModule::new(None)),
        Box::new(vehicles::VehiclesModule::new(None)),
        Box::new(players::PlayerSyncModule::new(None)),
        Box::new(protect::ProtectCopiesModule::new(None)),
        Box::new(markers::MarkersModule::new(None)),
        Box::new(mission_lock::MissionLockModule::new(None)),
        Box::new(world_env::WorldEnvModule::new(None)),
        // Before Empty World: it reads the sky sweep flag this module sets.
        Box::new(sky_camera::SkyCameraModule::new(None)),
        Box::new(empty_world::EmptyWorldModule::new(None)),
        // After Empty World: a follower's ped density write must come after its own.
        Box::new(npcs::NpcModule::new(None)),
        Box::new(story_watch::StoryWatchModule::new(None)),
        Box::new(coop_scene::CoopSceneModule::new(None)),
        Box::new(cutscene_probe::CutsceneProbeModule::new(None)),
        Box::new(world_rules::WorldRulesModule::new(None)),
        Box::new(character::CharacterModule::new(None)),
        Box::new(mem_watch::MemWatchModule::new(None)),
    ]
}

/// Owns all registered [`SyncModule`]s and dispatches lifecycle, message, roster, and budgeted
/// per-frame ticks while recording per-module `sync_<name>` profiler timings.
/// After a session ends, modules keep ticking this long to put the story world back.
/// Before 0.14.0 nothing ticked after Leave, so that cleanup only ran at the next Join.
pub const WIND_DOWN: Duration = Duration::from_secs(15);

pub struct SyncRegistry {
    modules: Vec<Box<dyn SyncModule>>,
    session_active: bool,
    wind_down_until: Option<Instant>,
}

impl SyncRegistry {
    /// Constructs a registry from [`modules()`] and optionally attaches `logger`.
    pub fn with_defaults(logger: Option<LogHandle>) -> Self {
        Self::new(modules(), logger)
    }

    /// Constructs a registry from an explicit list of modules (useful for unit tests).
    pub fn new(mut modules: Vec<Box<dyn SyncModule>>, logger: Option<LogHandle>) -> Self {
        if let Some(ref log) = logger {
            for m in &mut modules {
                m.attach_logger(log.clone());
            }
        }
        Self {
            modules,
            session_active: false,
            wind_down_until: None,
        }
    }

    /// Registers every module's `sync_<name>` slot with `profiler` ahead of time so steady-state
    /// tick recording performs zero allocations.
    pub fn register_profiler_sections(&self, profiler: &MpProfiler) {
        for m in &self.modules {
            profiler.register_sync_module(m.name());
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.modules.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.modules.is_empty()
    }

    #[inline]
    pub fn is_session_active(&self) -> bool {
        self.session_active
    }

    pub fn on_session_start(&mut self, info: &SessionStartInfo) {
        self.session_active = true;
        self.wind_down_until = None;
        crate::diag::session_start(&info.server_name, &info.local_player_name);
        let _s = crate::diag::step("sync.session_start");
        for m in &mut self.modules {
            let n = m.name();
            crate::safety::guard(n, || m.on_session_start(info));
        }
    }

    pub fn on_session_end(&mut self, reason: &str) {
        if !self.session_active {
            return;
        }
        self.session_active = false;
        self.wind_down_until = Some(Instant::now() + WIND_DOWN);
        let _s = crate::diag::step("sync.session_end");
        for m in &mut self.modules {
            let n = m.name();
            crate::safety::guard(n, || m.on_session_end(reason));
        }
        crate::diag::session_end(reason);
        // Modules have released their copies; drop any leftover cross-module lookups.
        world::clear();
    }

    pub fn on_message(&mut self, msg: &InboundMsg) {
        if !self.session_active {
            return;
        }
        let _s = crate::diag::quiet("sync.on_message");
        for m in &mut self.modules {
            let n = m.name();
            crate::safety::guard(n, || m.on_message(msg));
        }
    }

    pub fn on_roster_change(&mut self, change: &RosterChange, roster: &[RosterPlayer]) {
        if !self.session_active {
            return;
        }
        crate::diag::roster_seen(roster);
        let _s = crate::diag::step("sync.roster_change");
        for m in &mut self.modules {
            let n = m.name();
            crate::safety::guard(n, || m.on_roster_change(change, roster));
        }
    }

    /// Drives every module's `on_tick(&mut TickCtx)` within `ctx.budget`, recording each module's
    /// duration under `sync_<name>` in `profiler`.
    pub fn on_tick(&mut self, ctx: &mut TickCtx<'_>, profiler: Option<&MpProfiler>) {
        if !self.session_active {
            return;
        }
        self.tick_modules(ctx, profiler, false);
    }

    /// Ticks modules after the session ended, for [`WIND_DOWN`] or while one holds it.
    pub fn on_wind_down_tick(&mut self, ctx: &mut TickCtx<'_>, profiler: Option<&MpProfiler>) {
        let Some(until) = self.wind_down_until else { return };
        if self.session_active {
            return;
        }
        if ctx.now >= until && !self.modules.iter().any(|m| m.holds_wind_down()) {
            self.wind_down_until = None;
            return;
        }
        self.tick_modules(ctx, profiler, true);
    }

    /// `true` while after-session ticks are still due.
    pub fn is_winding_down(&self) -> bool {
        self.wind_down_until.is_some()
    }

    fn tick_modules(&mut self, ctx: &mut TickCtx<'_>, profiler: Option<&MpProfiler>, after_session: bool) {
        let prof_on = profiler.is_some_and(MpProfiler::is_enabled);
        for m in &mut self.modules {
            if after_session && !m.ticks_after_session() {
                continue;
            }
            if ctx.budget.overrun() {
                ctx.budget.record_deferred();
                break;
            }
            let t0 = prof_on.then(Instant::now);
            let _s = crate::diag::quiet(m.name());
            let n = m.name();
            crate::safety::guard(n, || m.on_tick(ctx));
            if let (Some(prof), Some(start)) = (profiler, t0) {
                let us = start.elapsed().as_micros().min(u128::from(u32::MAX)) as u32;
                prof.record_sync_section(m.name(), us);
            }
        }
    }

    /// Returns the first currently active plain-text HUD notice line from any registered module.
    pub fn active_hud_notice(&self, now: Instant) -> Option<String> {
        for m in &self.modules {
            if let Some(text) = m.hud_notice(now)
                && !text.is_empty()
            {
                return Some(text.to_owned());
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::NetQueues;
    use vicelink_mp_proto::{PlayerState, PlayerStateMsg};
    use std::sync::{Arc, Mutex};

    struct SpyModule {
        log: Arc<Mutex<Vec<String>>>,
    }

    impl SyncModule for SpyModule {
        fn name(&self) -> &'static str {
            "spy"
        }
        fn on_session_start(&mut self, info: &SessionStartInfo) {
            self.log
                .lock()
                .unwrap()
                .push(format!("start:{}", info.local_player_id));
        }
        fn on_session_end(&mut self, reason: &str) {
            self.log.lock().unwrap().push(format!("end:{reason}"));
        }
        fn on_tick(&mut self, ctx: &mut TickCtx<'_>) {
            self.log.lock().unwrap().push("tick".into());
            ctx.outbound.send_player_state(PlayerState::default());
        }
        fn on_message(&mut self, msg: &InboundMsg) {
            if let InboundMsg::PlayerState { msg, .. } = msg {
                self.log
                    .lock()
                    .unwrap()
                    .push(format!("msg:p{}", msg.player_id));
            }
        }
        fn on_roster_change(&mut self, change: &RosterChange, _roster: &[RosterPlayer]) {
            if let RosterChange::Joined { name, .. } = change {
                self.log.lock().unwrap().push(format!("join:{name}"));
            }
        }
    }

    #[test]
    fn registry_drives_lifecycle_messages_roster_and_ticks_with_profiler() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let mut reg = SyncRegistry::new(
            vec![Box::new(SpyModule {
                log: Arc::clone(&events),
            })],
            None,
        );
        let prof = MpProfiler::new(true);
        reg.register_profiler_sections(&prof);

        let info = SessionStartInfo {
            local_player_id: 7,
            local_player_name: "Tide".into(),
            server_name: "Test".into(),
            host_name: "Tide".into(),
            max_players: 8,
            player_tick_hz: 30,
            vehicle_tick_hz: 30,
            traffic_tick_hz: 20,
            negotiated_caps: vicelink_mp_proto::caps::ALL_V3,
            is_hosting: false,
        };
        reg.on_session_start(&info);
        reg.on_roster_change(
            &RosterChange::Joined {
                player_id: 8,
                name: "Lucia".into(),
            },
            &[],
        );
        reg.on_message(&InboundMsg::PlayerState {
            seq: 1,
            timestamp_ms: 100,
            msg: PlayerStateMsg {
                player_id: 8,
                state: PlayerState::default(),
            },
        });

        let queues = Arc::new(NetQueues::new());
        let outbound = queues.outbound_sender();
        let rvas = RvaTable::default();
        let mut budget = FrameBudget::start_frame();
        let snap = SessionSnapshot::default();
        let mut ctx = TickCtx {
            game: None,
            title_base: 0,
            rvas: &rvas,
            budget: &mut budget,
            outbound: &outbound,
            session: &snap,
            now: Instant::now(),
            dt_secs: 0.016,
            logger: None,
        };
        reg.on_tick(&mut ctx, Some(&prof));
        assert_eq!(queues.outbound_states.len(), 1);

        reg.on_session_end("Done");

        let log = events.lock().unwrap().clone();
        assert_eq!(log, vec!["start:7", "join:Lucia", "msg:p8", "tick", "end:Done"]);

        // Default `modules()` contains `presence`.
        let defaults = modules();
        assert!(defaults.iter().any(|m| m.name() == "presence"));
    }

    struct AfterModule(Arc<Mutex<Vec<String>>>);
    impl SyncModule for AfterModule {
        fn name(&self) -> &'static str {
            "after"
        }
        fn on_tick(&mut self, _ctx: &mut TickCtx<'_>) {
            self.0.lock().unwrap().push("after".into());
        }
        fn ticks_after_session(&self) -> bool {
            true
        }
    }

    #[test]
    fn after_leave_only_opted_in_modules_tick_and_only_for_the_wind_down() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut reg = SyncRegistry::new(
            vec![Box::new(SpyModule { log: Arc::clone(&log) }), Box::new(AfterModule(Arc::clone(&log)))],
            None,
        );
        let queues = Arc::new(NetQueues::new());
        let outbound = queues.outbound_sender();
        let rvas = RvaTable::default();
        let snap = SessionSnapshot::default();
        let tick = |reg: &mut SyncRegistry, now: Instant| {
            let mut budget = FrameBudget::start_frame();
            let mut ctx = TickCtx {
                game: None,
                title_base: 0,
                rvas: &rvas,
                budget: &mut budget,
                outbound: &outbound,
                session: &snap,
                now,
                dt_secs: 0.016,
                logger: None,
            };
            reg.on_wind_down_tick(&mut ctx, None);
        };
        tick(&mut reg, Instant::now());
        assert!(log.lock().unwrap().is_empty(), "no session yet: nothing to wind down");
        reg.session_active = true;
        reg.on_session_end("Left");
        log.lock().unwrap().clear();
        tick(&mut reg, Instant::now());
        assert_eq!(*log.lock().unwrap(), vec!["after"]);
        tick(&mut reg, Instant::now() + WIND_DOWN + Duration::from_secs(1));
        assert_eq!(log.lock().unwrap().len(), 1, "stopped after WIND_DOWN");
        assert!(!reg.is_winding_down());
    }
}
