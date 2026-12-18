// SPDX-License-Identifier: GPL-3.0-or-later
//! Host-authoritative world time-of-day and weather [`SyncModule`] (`sync_world_env`).
//!
//! - **Host** (local player is the session host): reads in-game clock and weather via
//!   [`vicelink_game::env`] and sends reliable `EventPayload::World(WorldState)` updates
//!   on session join, whenever weather (or clock pause / manual time jump) changes, every
//!   15 seconds, and whenever another player joins.
//! - **Clients** (non-hosts): accept `EventPayload::World` only from the session host and
//!   apply updates using [`WorldSyncKeeper`] rules ported from `src/coop.rs` (set clock only on
//!   first received state or when local clock drifts by `> 3` game minutes, avoiding per-tick
//!   stutter; persist weather whenever it differs from the host's weather).
//! - **Session end**: clients that had forced weather applied call `release_weather` on the game
//!   thread so the natural weather cycle resumes cleanly.

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU16, Ordering};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use vicelink_game::entity::GameThread;
use vicelink_game::env as game_env;
use vicelink_game::mem::USER_MIN_ADDR;
use vicelink_game::rva::RvaTable;
use vicelink_mp_proto::{EventPayload, WorldState, wflag};

use crate::logger::LogHandle;
use crate::net::InboundMsg;
use crate::session::{RosterChange, RosterPlayer};
use crate::sync::{SessionStartInfo, SyncModule, TickCtx};

/// Periodic interval at which the session host broadcasts world time and weather.
pub const HOST_SYNC_INTERVAL: Duration = Duration::from_secs(15);

/// Maximum tolerated clock drift (in in-game minutes) before correcting a client's clock.
/// Setting the clock every tick makes the game stutter; only apply on first join or drift `> 3`.
pub const CLOCK_DRIFT_THRESHOLD_MIN: u32 = 3;

/// Per-frame host clock jump threshold (in in-game minutes) that triggers an immediate broadcast
/// (e.g., when the host changes time of day in a trainer).
const HOST_CLOCK_JUMP_THRESHOLD_MIN: u32 = 2;

// Host Settings requests from the menu thread, applied on the next host tick.
static HOST_TIME_REQ: AtomicU16 = AtomicU16::new(NO_TIME_REQ);
static HOST_WEATHER_STEP: AtomicBool = AtomicBool::new(false);
/// 0 = none, 1 = unfreeze, 2 = freeze.
static HOST_FREEZE_REQ: AtomicU8 = AtomicU8::new(0);
const NO_TIME_REQ: u16 = u16::MAX;
/// Real composite weathers in this build (`vicelink_game::env::read_weather`).
const WEATHER_FIRST: i32 = 17;
const WEATHER_LAST: i32 = 167;

/// Host: set the time of day for everyone.
pub fn request_host_time(hour: u8, minute: u8) {
    HOST_TIME_REQ.store(u16::from(hour) * 60 + u16::from(minute), Ordering::Release);
}

/// Host: switch everyone to the next weather type.
pub fn request_next_weather() {
    HOST_WEATHER_STEP.store(true, Ordering::Release);
}

/// Host: freeze or unfreeze the clock for everyone.
pub fn request_freeze_time(frozen: bool) {
    HOST_FREEZE_REQ.store(if frozen { 2 } else { 1 }, Ordering::Release);
}

/// Weather after `cur` in the real range, wrapping to the first.
fn next_weather_id(cur: Option<i32>) -> i32 {
    match cur {
        Some(c) if (WEATHER_FIRST..WEATHER_LAST).contains(&c) => c + 1,
        _ => WEATHER_FIRST,
    }
}

/// Maximum number of unresolved World events buffered while waiting for the host's player ID
/// to appear in the session roster.
const MAX_UNRESOLVED_WORLDS: usize = 16;

/// Shortest distance in minutes between two 24-hour `(hour, minute)` clock readings (`0..=720`).
#[inline]
pub fn clock_gap_minutes(a: (u8, u8), b: (u8, u8)) -> u32 {
    let am = u32::from(a.0) * 60 + u32::from(a.1);
    let bm = u32::from(b.0) * 60 + u32::from(b.1);
    let d = am.abs_diff(bm);
    d.min(1440 - d)
}

/// Concrete engine mutations decided by [`WorldSyncKeeper::decide`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WorldApplyPlan {
    /// Set game clock to `(hour, minute)` if `Some`.
    pub set_clock: Option<(u8, u8)>,
    /// Set and persist weather type ID if `Some`.
    pub set_weather: Option<i32>,
    /// Toggle clock pause flag if `Some`.
    pub set_clock_paused: Option<bool>,
}

/// Keeps a non-host client's clock and weather synced to the host without stuttering the game:
/// - Sets clock on the first received host time or when local clock drifts by `> 3` game minutes.
/// - Sets weather on first received host weather, whenever host weather changes, or when local
///   weather differs from the host's weather.
#[derive(Clone, Debug, Default)]
pub struct WorldSyncKeeper {
    has_applied_clock: bool,
    last_applied_weather: Option<i32>,
    clock_frozen: bool,
}

impl WorldSyncKeeper {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        self.has_applied_clock = false;
        self.last_applied_weather = None;
        self.clock_frozen = false;
    }

    /// Computes what clock/weather mutations (if any) to apply for an incoming host `WorldState`
    /// given the client's current local clock and weather readings.
    pub fn decide(
        &mut self,
        incoming: WorldState,
        local_clock: Option<(u8, u8)>,
        local_weather: Option<i32>,
    ) -> WorldApplyPlan {
        let mut plan = WorldApplyPlan::default();

        if (incoming.flags & wflag::APPLY_TIME) != 0
            && incoming.hour <= 23
            && incoming.minute <= 59
        {
            let host_clock = (incoming.hour, incoming.minute);
            let should_set_clock = if !self.has_applied_clock {
                true
            } else {
                local_clock
                    .is_some_and(|lc| clock_gap_minutes(lc, host_clock) > CLOCK_DRIFT_THRESHOLD_MIN)
            };
            if should_set_clock {
                plan.set_clock = Some(host_clock);
                self.has_applied_clock = true;
            }

            let want_frozen = (incoming.flags & wflag::FREEZE_TIME) != 0;
            if want_frozen != self.clock_frozen {
                plan.set_clock_paused = Some(want_frozen);
                self.clock_frozen = want_frozen;
            }
        }

        if (incoming.flags & wflag::APPLY_WEATHER) != 0 && incoming.weather >= 0 {
            let changed = self.last_applied_weather != Some(incoming.weather);
            let drifted = local_weather.is_some_and(|lw| lw != incoming.weather);
            if changed || drifted {
                plan.set_weather = Some(incoming.weather);
                self.last_applied_weather = Some(incoming.weather);
            }
        }

        plan
    }
}

/// Game-thread environment backend driven by [`WorldEnvModule`].
///
/// Implemented by [`LiveEnvBackend`] in production and replaceable in headless unit tests.
pub trait EnvBackend: Send {
    /// Returns `true` only for test backends that can execute without `&GameThread` / `title_base`.
    fn allows_headless(&self) -> bool {
        false
    }

    fn read_clock(
        &mut self,
        gt: Option<&GameThread>,
        title_base: u64,
        rvas: &RvaTable,
    ) -> Option<(u8, u8)>;

    fn set_clock(
        &mut self,
        gt: Option<&GameThread>,
        title_base: u64,
        rvas: &RvaTable,
        hour: u8,
        minute: u8,
    ) -> bool;

    fn read_weather(
        &mut self,
        gt: Option<&GameThread>,
        title_base: u64,
        rvas: &RvaTable,
    ) -> Option<i32>;

    fn set_weather_persist(
        &mut self,
        gt: Option<&GameThread>,
        title_base: u64,
        rvas: &RvaTable,
        weather_id: i32,
    ) -> bool;

    fn release_weather(&mut self, gt: Option<&GameThread>, title_base: u64, rvas: &RvaTable)
        -> bool;

    fn read_clock_paused(
        &mut self,
        gt: Option<&GameThread>,
        title_base: u64,
        rvas: &RvaTable,
    ) -> Option<bool>;

    fn set_clock_paused(
        &mut self,
        gt: Option<&GameThread>,
        title_base: u64,
        rvas: &RvaTable,
        paused: bool,
    ) -> bool;
}

/// Production [`EnvBackend`] delegating to [`vicelink_game::env`].
#[derive(Default)]
pub struct LiveEnvBackend;

impl EnvBackend for LiveEnvBackend {
    fn read_clock(
        &mut self,
        gt: Option<&GameThread>,
        title_base: u64,
        rvas: &RvaTable,
    ) -> Option<(u8, u8)> {
        let gt = gt?;
        game_env::read_clock(gt, title_base, rvas)
    }

    fn set_clock(
        &mut self,
        gt: Option<&GameThread>,
        title_base: u64,
        rvas: &RvaTable,
        hour: u8,
        minute: u8,
    ) -> bool {
        let Some(gt) = gt else {
            return false;
        };
        game_env::set_clock(gt, title_base, rvas, hour, minute, 0)
    }

    fn read_weather(
        &mut self,
        gt: Option<&GameThread>,
        title_base: u64,
        rvas: &RvaTable,
    ) -> Option<i32> {
        let gt = gt?;
        game_env::read_weather(gt, title_base, rvas)
    }

    fn set_weather_persist(
        &mut self,
        gt: Option<&GameThread>,
        title_base: u64,
        rvas: &RvaTable,
        weather_id: i32,
    ) -> bool {
        let Some(gt) = gt else {
            return false;
        };
        game_env::set_weather_persist(gt, title_base, rvas, weather_id)
    }

    fn release_weather(
        &mut self,
        gt: Option<&GameThread>,
        title_base: u64,
        rvas: &RvaTable,
    ) -> bool {
        let Some(gt) = gt else {
            return false;
        };
        game_env::release_weather(gt, title_base, rvas)
    }

    fn read_clock_paused(
        &mut self,
        gt: Option<&GameThread>,
        title_base: u64,
        rvas: &RvaTable,
    ) -> Option<bool> {
        let gt = gt?;
        game_env::read_clock_paused(gt, title_base, rvas)
    }

    fn set_clock_paused(
        &mut self,
        gt: Option<&GameThread>,
        title_base: u64,
        rvas: &RvaTable,
        paused: bool,
    ) -> bool {
        let Some(gt) = gt else {
            return false;
        };
        game_env::set_clock_paused(gt, title_base, rvas, paused)
    }
}

/// Built-in `world_env` [`SyncModule`].
pub struct WorldEnvModule {
    backend: Box<dyn EnvBackend>,
    logger: Option<LogHandle>,
    active: bool,
    local_player_id: u16,
    local_player_name: String,
    host_name: String,
    is_hosting: bool,
    host_player_id: Option<u16>,
    // Host transmit state
    send_pending: bool,
    last_sent_at: Option<Instant>,
    last_sent_weather: Option<i32>,
    last_sent_paused: Option<bool>,
    /// PvP flag carried by the last host broadcast (resend as soon as the setting flips).
    last_sent_pvp: Option<bool>,
    /// The named host was on the roster this session (so its absence means it left).
    host_seen: bool,
    last_observed_host_clock: Option<(u8, u8)>,
    // Client receive & apply state
    keeper: WorldSyncKeeper,
    pending_world: Option<WorldState>,
    /// The server itself owns the clock and weather (its scripts set them, 0.24.0): every game,
    /// the session host's too, follows the server's World events (sender 0).
    server_world: bool,
    /// PvP as the server decided it (0.25.0): wins over this game's own setting, even as host.
    server_pvp: Option<bool>,
    unresolved_worlds: Vec<(u16, WorldState)>,
    weather_forced: bool,
    /// Clock and weather seen on the last tick before a respawn switch (see [`Self::undo_death_restart`]).
    pre_respawn: Option<((u8, u8), Option<i32>)>,
    clock_frozen_by_sync: bool,
    release_pending: bool,
    // Game-thread context cached for synchronous cleanup on `on_session_end`
    game_thread_id: Option<ThreadId>,
    cached_title_base: u64,
    cached_rvas: Option<RvaTable>,
}

impl WorldEnvModule {
    /// Creates a production [`WorldEnvModule`] backed by [`LiveEnvBackend`].
    pub fn new(logger: Option<LogHandle>) -> Self {
        Self::with_backend(Box::new(LiveEnvBackend), logger)
    }

    /// Creates a [`WorldEnvModule`] with a custom [`EnvBackend`] (used by headless unit tests).
    pub fn with_backend(backend: Box<dyn EnvBackend>, logger: Option<LogHandle>) -> Self {
        Self {
            backend,
            logger,
            active: false,
            local_player_id: 0,
            local_player_name: String::new(),
            host_name: String::new(),
            is_hosting: false,
            host_player_id: None,
            send_pending: false,
            last_sent_at: None,
            last_sent_weather: None,
            last_sent_paused: None,
            last_sent_pvp: None,
            host_seen: false,
            last_observed_host_clock: None,
            keeper: WorldSyncKeeper::new(),
            pending_world: None,
            server_world: false,
            server_pvp: None,
            unresolved_worlds: Vec::new(),
            weather_forced: false,
            pre_respawn: None,
            clock_frozen_by_sync: false,
            release_pending: false,
            game_thread_id: None,
            cached_title_base: 0,
            cached_rvas: None,
        }
    }

    #[inline]
    fn is_local_host(&self) -> bool {
        self.is_hosting
            || (self.local_player_id != 0 && self.host_player_id == Some(self.local_player_id))
    }

    #[inline]
    fn can_run_game_ops(&self, ctx: &TickCtx<'_>) -> bool {
        self.backend.allows_headless()
            || (ctx.game.is_some() && ctx.title_base >= USER_MIN_ADDR as u64)
    }

    #[inline]
    fn is_on_game_thread(&self) -> bool {
        self.game_thread_id == Some(std::thread::current().id())
    }

    fn log_info(&self, ctx_logger: Option<&LogHandle>, msg: impl Into<String>) {
        if let Some(log) = self.logger.as_ref().or(ctx_logger) {
            log.info(msg);
        }
    }

    fn refresh_host_id(&mut self, roster: &[RosterPlayer]) {
        if self.is_hosting {
            self.host_player_id = (self.local_player_id != 0).then_some(self.local_player_id);
        } else if !self.host_name.is_empty() {
            let remote_match = roster
                .iter()
                .find(|p| {
                    p.id != self.local_player_id && p.name.eq_ignore_ascii_case(&self.host_name)
                })
                .map(|p| p.id);
            let matched = remote_match.or_else(|| {
                roster
                    .iter()
                    .find(|p| p.name.eq_ignore_ascii_case(&self.host_name))
                    .map(|p| p.id)
            });
            if let Some(hid) = matched {
                self.host_player_id = Some(hid);
                self.host_seen = true;
            } else if self.host_seen
                && roster.iter().any(|p| p.id == self.local_player_id)
                && let Some(next) = roster.iter().min_by_key(|p| p.id)
            {
                // The host left: the server's next host is the one who joined first (the lowest
                // id). Without this nobody sent the world any more, and the server took PvP as off.
                self.log_info(None, format!("[world_env] the host '{}' left: '{}' (#{}) is the host now{}", self.host_name, next.name, next.id, if next.id == self.local_player_id { " (us)" } else { "" }));
                self.host_name = next.name.clone();
                self.host_player_id = Some(next.id);
                self.last_sent_at = None;
                self.last_sent_pvp = None;
            }
        }

        if let Some(hid) = self.host_player_id {
            if hid == self.local_player_id {
                self.unresolved_worlds.clear();
                if !self.server_world {
                    self.pending_world = None;
                }
            } else if !self.unresolved_worlds.is_empty() {
                if let Some((_, world)) = self
                    .unresolved_worlds
                    .iter()
                    .rev()
                    .find(|(sid, _)| *sid == hid)
                    .copied()
                {
                    self.pending_world = Some(world);
                }
                self.unresolved_worlds.clear();
            }
        }
    }

    fn perform_release(
        &mut self,
        gt: Option<&GameThread>,
        title_base: u64,
        rvas: &RvaTable,
        ctx_logger: Option<&LogHandle>,
        reason: &str,
    ) {
        if self.weather_forced {
            let released = self.backend.release_weather(gt, title_base, rvas);
            self.weather_forced = false;
            self.log_info(
                ctx_logger,
                format!("[world_env] released forced weather (ok={released}, reason={reason})"),
            );
        }
        if self.clock_frozen_by_sync {
            let _ = self.backend.set_clock_paused(gt, title_base, rvas, false);
            self.clock_frozen_by_sync = false;
        }
        self.release_pending = false;
    }

    fn tick_host(&mut self, ctx: &mut TickCtx<'_>) {
        if ctx.budget.overrun() {
            return;
        }
        self.apply_host_requests(ctx);

        let clock = self.backend.read_clock(ctx.game, ctx.title_base, ctx.rvas);
        let weather = self
            .backend
            .read_weather(ctx.game, ctx.title_base, ctx.rvas);
        let paused = self
            .backend
            .read_clock_paused(ctx.game, ctx.title_base, ctx.rvas);

        let clock_jumped = match (self.last_observed_host_clock, clock) {
            (Some(prev), Some(cur)) => {
                clock_gap_minutes(prev, cur) > HOST_CLOCK_JUMP_THRESHOLD_MIN
            }
            _ => false,
        };
        if let Some(c) = clock {
            self.last_observed_host_clock = Some(c);
        }

        let weather_changed = weather.is_some() && weather != self.last_sent_weather;
        let paused_changed = paused.is_some() && paused != self.last_sent_paused;
        let pvp = self.server_pvp.unwrap_or_else(crate::sync::combat::host_pvp_setting);
        crate::sync::combat::set_session_pvp(pvp);
        let pvp_changed = self.last_sent_pvp != Some(pvp);
        let interval_due = self
            .last_sent_at
            .is_none_or(|t| ctx.now.saturating_duration_since(t) >= HOST_SYNC_INTERVAL);

        if !(self.send_pending
            || weather_changed
            || paused_changed
            || pvp_changed
            || clock_jumped
            || interval_due)
        {
            return;
        }

        let mut flags = 0u8;
        let (hour, minute) = match clock {
            Some((h, m)) => {
                flags |= wflag::APPLY_TIME;
                (h, m)
            }
            None => (12, 0),
        };
        let weather_val = match weather {
            Some(w) if w >= 0 => {
                flags |= wflag::APPLY_WEATHER;
                w
            }
            _ => -1,
        };
        if paused == Some(true) {
            flags |= wflag::FREEZE_TIME;
        }

        // Wait until at least clock or weather is readable from the game.
        if flags == 0 {
            return;
        }
        if pvp {
            flags |= wflag::PVP;
        }

        let world = WorldState {
            hour,
            minute,
            weather: weather_val,
            flags,
        };
        if ctx.outbound.send_reliable_event(EventPayload::World(world)) {
            let first_send = self.last_sent_at.is_none();
            self.send_pending = false;
            self.last_sent_at = Some(ctx.now);
            self.last_sent_weather = weather;
            self.last_sent_paused = paused;
            self.last_sent_pvp = Some(pvp);
            if first_send || weather_changed || clock_jumped || pvp_changed {
                self.log_info(
                    ctx.logger,
                    format!(
                        "[world_env] host broadcast {:02}:{:02} weather={} flags=0x{:02x}",
                        world.hour, world.minute, world.weather, world.flags
                    ),
                );
            }
        }
    }

    /// Applies Host Settings time / weather / freeze requests to the host's own game; the
    /// normal broadcast below then carries them to everyone.
    fn apply_host_requests(&mut self, ctx: &mut TickCtx<'_>) {
        let t = HOST_TIME_REQ.swap(NO_TIME_REQ, Ordering::AcqRel);
        if t != NO_TIME_REQ {
            let (h, m) = ((t / 60) as u8, (t % 60) as u8);
            let ok = self.backend.set_clock(ctx.game, ctx.title_base, ctx.rvas, h, m);
            self.send_pending |= ok;
            self.log_info(ctx.logger, format!("[world_env] host set time {h:02}:{m:02} (ok={ok})"));
        }
        if HOST_WEATHER_STEP.swap(false, Ordering::AcqRel) {
            let cur = self.backend.read_weather(ctx.game, ctx.title_base, ctx.rvas);
            let mut id = next_weather_id(cur);
            let mut ok = self.backend.set_weather_persist(ctx.game, ctx.title_base, ctx.rvas, id);
            if !ok && id != WEATHER_FIRST {
                id = WEATHER_FIRST;
                ok = self.backend.set_weather_persist(ctx.game, ctx.title_base, ctx.rvas, id);
            }
            // The lock must be released when the session ends (it was left on before 0.10.0).
            self.weather_forced |= ok;
            self.send_pending |= ok;
            self.log_info(ctx.logger, format!("[world_env] host set weather {cur:?} -> {id} (ok={ok})"));
        }
        let f = HOST_FREEZE_REQ.swap(0, Ordering::AcqRel);
        if f != 0 {
            let ok = self.backend.set_clock_paused(ctx.game, ctx.title_base, ctx.rvas, f == 2);
            self.send_pending |= ok;
            self.log_info(ctx.logger, format!("[world_env] host {} time (ok={ok})", if f == 2 { "froze" } else { "unfroze" }));
        }
    }

    /// Every peer: the game's death restart moves the clock and changes the weather on the frame
    /// after our respawn switch. Put back what we saw just before, so the host never broadcasts
    /// the jump and nobody sees the sky change. Runs before `tick_host` reads the clock.
    fn undo_death_restart(&mut self, ctx: &mut TickCtx<'_>) {
        let clock = self.backend.read_clock(ctx.game, ctx.title_base, ctx.rvas);
        let weather = self.backend.read_weather(ctx.game, ctx.title_base, ctx.rvas);
        if !crate::sync::character::respawn_switch_recent(ctx.now) {
            if let Some(c) = clock {
                self.pre_respawn = Some((c, weather));
            }
            return;
        }
        let Some((c0, w0)) = self.pre_respawn else { return };
        if let Some(c) = clock
            && clock_gap_minutes(c, c0) > HOST_CLOCK_JUMP_THRESHOLD_MIN
        {
            let ok = self.backend.set_clock(ctx.game, ctx.title_base, ctx.rvas, c0.0, c0.1);
            self.log_info(
                ctx.logger,
                format!("[world_env] death restart moved the clock {:02}:{:02} -> restored {:02}:{:02} (ok={ok})", c.0, c.1, c0.0, c0.1),
            );
        }
        if let Some(w) = w0.filter(|w| weather != Some(*w)) {
            let ok = self.backend.set_weather_persist(ctx.game, ctx.title_base, ctx.rvas, w);
            self.weather_forced |= ok;
            self.log_info(ctx.logger, format!("[world_env] death restart changed the weather {weather:?} -> restored {w} (ok={ok})"));
        }
    }

    fn tick_client(&mut self, ctx: &mut TickCtx<'_>) {
        if ctx.budget.overrun() {
            return;
        }
        let Some(incoming) = self.pending_world.take() else {
            return;
        };
        let pvp = incoming.flags & wflag::PVP != 0;
        if pvp != crate::sync::combat::session_pvp() {
            self.log_info(ctx.logger, format!("[world_env] host turned PvP {}", if pvp { "ON" } else { "OFF" }));
        }
        crate::sync::combat::set_session_pvp(pvp);

        let local_clock = self.backend.read_clock(ctx.game, ctx.title_base, ctx.rvas);
        let local_weather = self
            .backend
            .read_weather(ctx.game, ctx.title_base, ctx.rvas);

        let prev_keeper = self.keeper.clone();
        let plan = self.keeper.decide(incoming, local_clock, local_weather);

        if let Some((h, m)) = plan.set_clock {
            if self
                .backend
                .set_clock(ctx.game, ctx.title_base, ctx.rvas, h, m)
            {
                let prev_str = local_clock
                    .map(|(lh, lm)| {
                        format!(
                            "{lh:02}:{lm:02}, drift={}m",
                            clock_gap_minutes((lh, lm), (h, m))
                        )
                    })
                    .unwrap_or_else(|| "unknown".into());
                self.log_info(
                    ctx.logger,
                    format!("[world_env] applied host clock {h:02}:{m:02} (was {prev_str})"),
                );
            } else {
                self.keeper.has_applied_clock = prev_keeper.has_applied_clock;
                self.log_info(
                    ctx.logger,
                    format!("[world_env] WARN could not set the clock to {h:02}:{m:02} (will retry)"),
                );
            }
        }

        if let Some(paused) = plan.set_clock_paused {
            if self
                .backend
                .set_clock_paused(ctx.game, ctx.title_base, ctx.rvas, paused)
            {
                self.clock_frozen_by_sync = paused;
                self.log_info(
                    ctx.logger,
                    format!("[world_env] clock {} by the server", if paused { "frozen" } else { "running" }),
                );
            } else {
                self.keeper.clock_frozen = prev_keeper.clock_frozen;
                self.log_info(
                    ctx.logger,
                    format!("[world_env] WARN could not {} the clock (will retry)", if paused { "freeze" } else { "unfreeze" }),
                );
            }
        }

        if let Some(wid) = plan.set_weather {
            if self
                .backend
                .set_weather_persist(ctx.game, ctx.title_base, ctx.rvas, wid)
            {
                self.weather_forced = true;
                let prev_str = local_weather
                    .map(|w| w.to_string())
                    .unwrap_or_else(|| "unknown".into());
                self.log_info(
                    ctx.logger,
                    format!("[world_env] applied host weather {wid} (was {prev_str})"),
                );
            } else {
                self.keeper.last_applied_weather = prev_keeper.last_applied_weather;
                self.log_info(
                    ctx.logger,
                    format!("[world_env] WARN could not set weather {wid} (will retry)"),
                );
            }
        }
    }
}

impl SyncModule for WorldEnvModule {
    fn name(&self) -> &'static str {
        "world_env"
    }

    fn ticks_after_session(&self) -> bool {
        true
    }

    fn attach_logger(&mut self, logger: LogHandle) {
        self.logger = Some(logger);
    }

    fn on_session_start(&mut self, info: &SessionStartInfo) {
        self.active = true;
        self.local_player_id = info.local_player_id;
        self.local_player_name = info.local_player_name.clone();
        self.host_name = info.host_name.clone();
        self.host_seen = false;
        self.is_hosting = info.is_hosting;
        self.host_player_id = if info.is_hosting
            || (!info.host_name.is_empty()
                && info.host_name.eq_ignore_ascii_case(&info.local_player_name))
        {
            (info.local_player_id != 0).then_some(info.local_player_id)
        } else {
            None
        };

        self.send_pending = self.is_local_host();
        self.last_sent_at = None;
        self.last_sent_weather = None;
        self.last_sent_paused = None;
        self.last_sent_pvp = None;
        self.last_observed_host_clock = None;
        self.keeper.reset();
        self.pending_world = None;
        self.server_world = false;
        self.server_pvp = None;
        self.unresolved_worlds.clear();
    }

    fn on_session_end(&mut self, reason: &str) {
        if self.weather_forced || self.clock_frozen_by_sync {
            let can_release_now = self.backend.allows_headless()
                || (self.is_on_game_thread() && self.cached_title_base >= USER_MIN_ADDR as u64);
            if can_release_now {
                let rvas = self.cached_rvas.clone().unwrap_or_default();
                let base = self.cached_title_base;
                if self.backend.allows_headless() {
                    self.perform_release(None, base, &rvas, None, reason);
                } else {
                    // SAFETY: `self.game_thread_id` was recorded inside `on_tick` while holding
                    // `ctx.game: Some(&GameThread)`, and we just verified we are still on that
                    // exact game thread.
                    let gt = unsafe { GameThread::assert_current_thread() };
                    self.perform_release(Some(&gt), base, &rvas, None, reason);
                }
            } else {
                self.release_pending = true;
                self.log_info(
                    None,
                    format!(
                        "[world_env] on_session_end ({reason}) called off game thread; deferring weather release"
                    ),
                );
            }
        }

        self.active = false;
        self.local_player_id = 0;
        self.local_player_name.clear();
        self.host_name.clear();
        self.is_hosting = false;
        self.host_player_id = None;
        self.send_pending = false;
        self.last_sent_at = None;
        self.last_sent_weather = None;
        self.last_sent_paused = None;
        self.last_sent_pvp = None;
        self.last_observed_host_clock = None;
        self.keeper.reset();
        self.pending_world = None;
        self.server_world = false;
        self.server_pvp = None;
        self.unresolved_worlds.clear();
    }

    fn on_roster_change(&mut self, change: &RosterChange, roster: &[RosterPlayer]) {
        if !self.active {
            return;
        }
        let was_host = self.is_local_host();
        self.refresh_host_id(roster);

        if self.is_local_host() {
            if !was_host {
                self.send_pending = true;
            }
            if let RosterChange::Joined { player_id, .. } = change
                && *player_id != self.local_player_id
            {
                self.send_pending = true;
            }
        }
    }

    fn on_message(&mut self, msg: &InboundMsg) {
        if !self.active {
            return;
        }
        let InboundMsg::ReliableEvent(ev) = msg else {
            return;
        };
        let EventPayload::World(world) = ev.payload else {
            return;
        };
        // 0.24.0: the server's own clock and weather (its scripts set them). Only the server sends
        // with sender 0; from then on it wins over the session host's (the server stops relaying
        // the host's), and the host's game follows it too.
        if ev.sender_id == 0 {
            self.server_world = true;
            self.server_pvp = Some(world.flags & wflag::PVP != 0);
            self.pending_world = Some(world);
            return;
        }
        if self.is_local_host() {
            return;
        }

        match self.host_player_id {
            Some(hid) => {
                if ev.sender_id == hid {
                    self.pending_world = Some(world);
                }
                // Non-host World events are silently ignored.
            }
            None => {
                // Host ID not resolved yet (e.g. World arrived before PlayerJoined); stash by
                // sender_id and promote only once the host's player_id is known.
                if let Some(slot) = self
                    .unresolved_worlds
                    .iter_mut()
                    .find(|(sid, _)| *sid == ev.sender_id)
                {
                    slot.1 = world;
                } else if self.unresolved_worlds.len() < MAX_UNRESOLVED_WORLDS {
                    self.unresolved_worlds.push((ev.sender_id, world));
                }
            }
        }
    }

    fn on_tick(&mut self, ctx: &mut TickCtx<'_>) {
        if !self.can_run_game_ops(ctx) {
            return;
        }
        if ctx.game.is_some() {
            self.game_thread_id = Some(std::thread::current().id());
        }
        if self.cached_rvas.is_none() || self.cached_title_base != ctx.title_base {
            self.cached_title_base = ctx.title_base;
            self.cached_rvas = Some(ctx.rvas.clone());
        }

        if self.release_pending {
            if ctx.budget.overrun() {
                return;
            }
            self.perform_release(ctx.game, ctx.title_base, ctx.rvas, ctx.logger, "deferred");
        }

        if !self.active {
            return;
        }

        self.refresh_host_id(&ctx.session.roster);
        self.undo_death_restart(ctx);

        if self.is_local_host() {
            if self.server_world {
                self.tick_client(ctx);
            }
            self.tick_host(ctx);
        } else {
            self.tick_client(ctx);
        }
    }
}

#[cfg(test)]
mod tests {
    /// The host requests are process-wide statics: tests that tick the module run one at a time.
    static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Menu tests press the host time/weather/freeze buttons, which leave requests behind.
    fn reset_host_requests() {
        super::HOST_TIME_REQ.store(super::NO_TIME_REQ, Ordering::Release);
        super::HOST_WEATHER_STEP.store(false, Ordering::Release);
        super::HOST_FREEZE_REQ.store(0, Ordering::Release);
    }
    #[test]
    fn next_weather_steps_through_real_weathers_and_wraps() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        reset_host_requests();
        assert_eq!(super::next_weather_id(None), super::WEATHER_FIRST);
        assert_eq!(super::next_weather_id(Some(3)), super::WEATHER_FIRST);
        assert_eq!(super::next_weather_id(Some(68)), 69);
        assert_eq!(super::next_weather_id(Some(super::WEATHER_LAST)), super::WEATHER_FIRST);
    }

    use super::*;
    use crate::net::{NetQueues, OutboundEvent};
    use crate::session::SessionSnapshot;
    use vicelink_game::budget::FrameBudget;
    use vicelink_mp_proto::ReliableEvent;
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Debug, Default)]
    struct FakeEnvState {
        clock: Option<(u8, u8)>,
        weather: Option<i32>,
        clock_paused: Option<bool>,
        clock_sets: Vec<(u8, u8)>,
        weather_sets: Vec<i32>,
        pause_sets: Vec<bool>,
        releases: u32,
    }

    struct FakeEnvBackend {
        state: Arc<Mutex<FakeEnvState>>,
    }

    impl FakeEnvBackend {
        fn new(clock: (u8, u8), weather: i32) -> (Self, Arc<Mutex<FakeEnvState>>) {
            let state = Arc::new(Mutex::new(FakeEnvState {
                clock: Some(clock),
                weather: Some(weather),
                clock_paused: Some(false),
                ..FakeEnvState::default()
            }));
            (
                Self {
                    state: Arc::clone(&state),
                },
                state,
            )
        }
    }

    impl EnvBackend for FakeEnvBackend {
        fn allows_headless(&self) -> bool {
            true
        }

        fn read_clock(
            &mut self,
            _gt: Option<&GameThread>,
            _title_base: u64,
            _rvas: &RvaTable,
        ) -> Option<(u8, u8)> {
            self.state.lock().unwrap().clock
        }

        fn set_clock(
            &mut self,
            _gt: Option<&GameThread>,
            _title_base: u64,
            _rvas: &RvaTable,
            hour: u8,
            minute: u8,
        ) -> bool {
            let mut s = self.state.lock().unwrap();
            s.clock = Some((hour, minute));
            s.clock_sets.push((hour, minute));
            true
        }

        fn read_weather(
            &mut self,
            _gt: Option<&GameThread>,
            _title_base: u64,
            _rvas: &RvaTable,
        ) -> Option<i32> {
            self.state.lock().unwrap().weather
        }

        fn set_weather_persist(
            &mut self,
            _gt: Option<&GameThread>,
            _title_base: u64,
            _rvas: &RvaTable,
            weather_id: i32,
        ) -> bool {
            let mut s = self.state.lock().unwrap();
            s.weather = Some(weather_id);
            s.weather_sets.push(weather_id);
            true
        }

        fn release_weather(
            &mut self,
            _gt: Option<&GameThread>,
            _title_base: u64,
            _rvas: &RvaTable,
        ) -> bool {
            self.state.lock().unwrap().releases += 1;
            true
        }

        fn read_clock_paused(
            &mut self,
            _gt: Option<&GameThread>,
            _title_base: u64,
            _rvas: &RvaTable,
        ) -> Option<bool> {
            self.state.lock().unwrap().clock_paused
        }

        fn set_clock_paused(
            &mut self,
            _gt: Option<&GameThread>,
            _title_base: u64,
            _rvas: &RvaTable,
            paused: bool,
        ) -> bool {
            let mut s = self.state.lock().unwrap();
            s.clock_paused = Some(paused);
            s.pause_sets.push(paused);
            true
        }
    }

    fn make_start_info(
        local_id: u16,
        local_name: &str,
        host_name: &str,
        is_hosting: bool,
    ) -> SessionStartInfo {
        SessionStartInfo {
            local_player_id: local_id,
            local_player_name: local_name.into(),
            server_name: "Test Server".into(),
            host_name: host_name.into(),
            max_players: 8,
            player_tick_hz: 30,
            vehicle_tick_hz: 30,
            traffic_tick_hz: 20,
            negotiated_caps: vicelink_mp_proto::caps::ALL_V3,
            is_hosting,
        }
    }

    fn world_msg(sender_id: u16, hour: u8, minute: u8, weather: i32) -> InboundMsg {
        InboundMsg::ReliableEvent(ReliableEvent {
            event_seq: 0,
            sender_id,
            payload: EventPayload::World(WorldState {
                hour,
                minute,
                weather,
                flags: wflag::APPLY_TIME | wflag::APPLY_WEATHER,
            }),
        })
    }

    fn drain_worlds(queues: &NetQueues) -> Vec<WorldState> {
        let mut out = Vec::new();
        queues.outbound_events.drain_into(&mut out, 64);
        out.into_iter()
            .filter_map(|e| match e {
                OutboundEvent::Reliable(EventPayload::World(w)) => Some(w),
                _ => None,
            })
            .collect()
    }

    fn tick_module(
        module: &mut WorldEnvModule,
        queues: &Arc<NetQueues>,
        roster: &[RosterPlayer],
        now: Instant,
    ) {
        let outbound = queues.outbound_sender();
        let rvas = RvaTable::default();
        let mut budget = FrameBudget::start_frame();
        let snap = SessionSnapshot {
            roster: roster.to_vec(),
            ..SessionSnapshot::default()
        };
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
        module.on_tick(&mut ctx);
    }

    #[test]
    fn keeper_first_join_drift_threshold_wraparound_and_weather_change() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        reset_host_requests();
        let mut keeper = WorldSyncKeeper::new();
        let ws = |h: u8, m: u8, w: i32| WorldState {
            hour: h,
            minute: m,
            weather: w,
            flags: wflag::APPLY_TIME | wflag::APPLY_WEATHER,
        };

        // First join: applies both clock and weather even if close to local state.
        let p1 = keeper.decide(ws(12, 0, 44), Some((12, 1)), Some(17));
        assert_eq!(p1.set_clock, Some((12, 0)));
        assert_eq!(p1.set_weather, Some(44));

        // Subsequent heartbeat with drift == 0, 1, 2, 3 game minutes -> clock NOT touched.
        for drift in 0u8..=3 {
            let p = keeper.decide(ws(12, 10, 44), Some((12, 10 - drift)), Some(44));
            assert_eq!(p.set_clock, None, "drift={drift} must not trigger set_clock");
            assert_eq!(p.set_weather, None);
        }

        // Midnight wraparound within <= 3 minutes (23:59 vs 00:02 is 3 min) -> NOT touched.
        let p_wrap_ok = keeper.decide(ws(0, 2, 44), Some((23, 59)), Some(44));
        assert_eq!(p_wrap_ok.set_clock, None);

        // Midnight wraparound > 3 minutes (23:58 vs 00:02 is 4 min) -> applied!
        let p_wrap_drift = keeper.decide(ws(0, 2, 44), Some((23, 58)), Some(44));
        assert_eq!(p_wrap_drift.set_clock, Some((0, 2)));

        // Drift of 4 minutes -> applied!
        let p_drift = keeper.decide(ws(14, 20, 44), Some((14, 16)), Some(44));
        assert_eq!(p_drift.set_clock, Some((14, 20)));
        assert_eq!(p_drift.set_weather, None);

        // Weather change -> applied immediately without touching clock (drift <= 3).
        let p_weather = keeper.decide(ws(14, 21, 148), Some((14, 20)), Some(44));
        assert_eq!(p_weather.set_clock, None);
        assert_eq!(p_weather.set_weather, Some(148));

        // Local weather drifted away from host's weather -> re-persisted.
        let p_wdrift = keeper.decide(ws(14, 22, 148), Some((14, 22)), Some(25));
        assert_eq!(p_wdrift.set_clock, None);
        assert_eq!(p_wdrift.set_weather, Some(148));
    }

    #[test]
    fn host_sends_on_join_weather_change_15s_interval_and_player_join() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        reset_host_requests();
        let (backend, state) = FakeEnvBackend::new((15, 30), 44);
        let mut module = WorldEnvModule::with_backend(Box::new(backend), None);
        let queues = Arc::new(NetQueues::new());
        let t0 = Instant::now();

        let roster = vec![RosterPlayer {
            id: 1,
            name: "Host".into(),
            ping_ms: 0,
        }];
        module.on_session_start(&make_start_info(1, "Host", "Host", true));

        // 1. Initial join tick broadcasts immediately.
        tick_module(&mut module, &queues, &roster, t0);
        let sent = drain_worlds(&queues);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].hour, 15);
        assert_eq!(sent[0].minute, 30);
        assert_eq!(sent[0].weather, 44);
        assert_eq!(sent[0].flags & !wflag::PVP, wflag::APPLY_TIME | wflag::APPLY_WEATHER);

        // 2. Normal ticking 10s later with same weather -> no send yet.
        state.lock().unwrap().clock = Some((15, 31));
        tick_module(&mut module, &queues, &roster, t0 + Duration::from_secs(10));
        assert!(drain_worlds(&queues).is_empty());

        // 3. Weather changes at t+11s -> sends immediately.
        state.lock().unwrap().weather = Some(148);
        tick_module(&mut module, &queues, &roster, t0 + Duration::from_secs(11));
        let sent = drain_worlds(&queues);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].weather, 148);

        // 4. 15 seconds after last send -> periodic broadcast.
        tick_module(&mut module, &queues, &roster, t0 + Duration::from_secs(25));
        assert!(drain_worlds(&queues).is_empty());
        tick_module(&mut module, &queues, &roster, t0 + Duration::from_secs(26));
        assert_eq!(drain_worlds(&queues).len(), 1);

        // 5. Another player joins -> sends immediately on next tick.
        let roster2 = vec![
            RosterPlayer {
                id: 1,
                name: "Host".into(),
                ping_ms: 0,
            },
            RosterPlayer {
                id: 2,
                name: "Guest".into(),
                ping_ms: 20,
            },
        ];
        module.on_roster_change(
            &RosterChange::Joined {
                player_id: 2,
                name: "Guest".into(),
            },
            &roster2,
        );
        tick_module(&mut module, &queues, &roster2, t0 + Duration::from_secs(27));
        assert_eq!(drain_worlds(&queues).len(), 1);

        // 6. Session end on host does NOT call release_weather (host never forced its own weather).
        module.on_session_end("Left");
        assert_eq!(state.lock().unwrap().releases, 0);
    }

    #[test]
    fn death_restart_clock_and_weather_jump_is_undone_and_not_broadcast() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        reset_host_requests();
        let (backend, state) = FakeEnvBackend::new((17, 30), 66);
        let mut module = WorldEnvModule::with_backend(Box::new(backend), None);
        let queues = Arc::new(NetQueues::new());
        let roster = vec![RosterPlayer { id: 1, name: "Host".into(), ping_ms: 1 }];
        module.on_session_start(&make_start_info(1, "Host", "Host", true));
        module.on_roster_change(&RosterChange::Synced, &roster);
        let t0 = Instant::now() + std::time::Duration::from_secs(10);
        tick_module(&mut module, &queues, &roster, t0);
        let _ = drain_worlds(&queues);

        // The game's death restart: +4 h and another weather right after our switch.
        {
            let mut g = state.lock().unwrap();
            g.clock = Some((21, 30));
            g.weather = Some(68);
        }
        crate::sync::character::mark_respawn_switch(t0);
        tick_module(&mut module, &queues, &roster, t0 + std::time::Duration::from_millis(30));
        {
            let g = state.lock().unwrap();
            assert_eq!(g.clock_sets.last(), Some(&(17, 30)), "clock put back");
            assert_eq!(g.weather_sets.last(), Some(&66), "weather put back");
        }
        assert!(
            drain_worlds(&queues).iter().all(|w| (w.hour, w.weather) != (21, 68)),
            "the jumped clock / weather is never broadcast"
        );
    }

    #[test]
    fn client_accepts_only_host_world_and_releases_weather_on_session_end() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        reset_host_requests();
        let (backend, state) = FakeEnvBackend::new((9, 0), 17);
        let mut module = WorldEnvModule::with_backend(Box::new(backend), None);
        let queues = Arc::new(NetQueues::new());
        let t0 = Instant::now();

        let roster = vec![
            RosterPlayer {
                id: 1,
                name: "Host".into(),
                ping_ms: 10,
            },
            RosterPlayer {
                id: 2,
                name: "Guest".into(),
                ping_ms: 15,
            },
            RosterPlayer {
                id: 3,
                name: "Troll".into(),
                ping_ms: 20,
            },
        ];

        module.on_session_start(&make_start_info(2, "Guest", "Host", false));
        module.on_roster_change(&RosterChange::Synced, &roster);

        // Non-host World event from player 3 is ignored.
        module.on_message(&world_msg(3, 3, 33, 99));
        tick_module(&mut module, &queues, &roster, t0);
        {
            let s = state.lock().unwrap();
            assert!(s.clock_sets.is_empty());
            assert!(s.weather_sets.is_empty());
        }

        // Host World event from player 1 is accepted and applied (first join).
        module.on_message(&world_msg(1, 20, 15, 44));
        tick_module(&mut module, &queues, &roster, t0 + Duration::from_secs(1));
        {
            let s = state.lock().unwrap();
            assert_eq!(s.clock_sets, vec![(20, 15)]);
            assert_eq!(s.weather_sets, vec![44]);
        }

        // Host heartbeat with 2-minute drift and same weather -> no game writes.
        state.lock().unwrap().clock = Some((20, 20));
        module.on_message(&world_msg(1, 20, 22, 44));
        tick_module(&mut module, &queues, &roster, t0 + Duration::from_secs(16));
        {
            let s = state.lock().unwrap();
            assert_eq!(s.clock_sets, vec![(20, 15)]);
            assert_eq!(s.weather_sets, vec![44]);
        }

        // Another non-host World event from player 3 -> still ignored.
        module.on_message(&world_msg(3, 5, 0, 161));
        tick_module(&mut module, &queues, &roster, t0 + Duration::from_secs(17));
        {
            let s = state.lock().unwrap();
            assert_eq!(s.clock_sets, vec![(20, 15)]);
            assert_eq!(s.weather_sets, vec![44]);
        }

        // Host changes weather and clock drifts by 5 minutes -> both applied.
        module.on_message(&world_msg(1, 20, 25, 148));
        tick_module(&mut module, &queues, &roster, t0 + Duration::from_secs(31));
        {
            let s = state.lock().unwrap();
            assert_eq!(s.clock_sets, vec![(20, 15), (20, 25)]);
            assert_eq!(s.weather_sets, vec![44, 148]);
        }

        // Client never sends outbound World events.
        assert!(drain_worlds(&queues).is_empty());

        // Session end releases forced weather so the normal cycle resumes.
        module.on_session_end("Disconnected");
        assert_eq!(state.lock().unwrap().releases, 1);
    }

    /// 0.25.0: PvP is the server's: a host whose own setting is on takes the server's "off",
    /// sends it on, and nobody's clock moves for a PvP-only World.
    #[test]
    fn the_servers_pvp_wins_over_the_hosts_setting() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        reset_host_requests();
        crate::sync::combat::set_host_pvp_setting(true);
        let (backend, state) = FakeEnvBackend::new((9, 0), 17);
        let mut module = WorldEnvModule::with_backend(Box::new(backend), None);
        let queues = Arc::new(NetQueues::new());
        let roster = vec![RosterPlayer { id: 1, name: "Host".into(), ping_ms: 1 }];
        module.on_session_start(&make_start_info(1, "Host", "Host", true));
        module.on_roster_change(&RosterChange::Synced, &roster);
        let t0 = Instant::now() + Duration::from_secs(10);
        module.on_message(&InboundMsg::ReliableEvent(ReliableEvent {
            event_seq: 0,
            sender_id: 0,
            payload: EventPayload::World(WorldState { hour: 0, minute: 0, weather: -1, flags: 0 }),
        }));
        tick_module(&mut module, &queues, &roster, t0);
        assert!(!crate::sync::combat::session_pvp(), "the server said off");
        assert!(drain_worlds(&queues).iter().all(|w| w.flags & wflag::PVP == 0), "sent on as off");
        let s = state.lock().unwrap();
        assert!(s.clock_sets.is_empty() && s.weather_sets.is_empty(), "no clock or weather in it");
    }

    /// 0.24.0: the server's own World (sender 0, its scripts) is applied by every game, the
    /// session host's too.
    #[test]
    fn the_servers_world_wins_even_on_the_hosts_game() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        reset_host_requests();
        let (backend, state) = FakeEnvBackend::new((9, 0), 17);
        let mut module = WorldEnvModule::with_backend(Box::new(backend), None);
        let queues = Arc::new(NetQueues::new());
        let roster = vec![RosterPlayer { id: 1, name: "Host".into(), ping_ms: 1 }];
        module.on_session_start(&make_start_info(1, "Host", "Host", true));
        module.on_roster_change(&RosterChange::Synced, &roster);
        let t0 = Instant::now() + Duration::from_secs(10);
        tick_module(&mut module, &queues, &roster, t0);
        assert!(state.lock().unwrap().clock_sets.is_empty(), "a host keeps its own clock");
        module.on_message(&world_msg(0, 22, 30, 40));
        tick_module(&mut module, &queues, &roster, t0 + Duration::from_secs(1));
        let s = state.lock().unwrap();
        assert_eq!(s.clock_sets, vec![(22, 30)]);
        assert_eq!(s.weather_sets, vec![40]);
    }

    #[test]
    fn client_resolves_world_event_arriving_before_roster_and_drops_non_host_stashed() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        reset_host_requests();
        let (backend, state) = FakeEnvBackend::new((8, 0), 17);
        let mut module = WorldEnvModule::with_backend(Box::new(backend), None);
        let queues = Arc::new(NetQueues::new());
        let t0 = Instant::now();

        module.on_session_start(&make_start_info(2, "Guest", "Host", false));

        // Both non-host (3) and host (1) send World before roster resolves host_player_id.
        module.on_message(&world_msg(3, 1, 0, 161));
        module.on_message(&world_msg(1, 18, 45, 44));

        // Before roster arrives, nothing is applied.
        tick_module(&mut module, &queues, &[], t0);
        assert!(state.lock().unwrap().clock_sets.is_empty());
        assert!(state.lock().unwrap().weather_sets.is_empty());

        // Roster arrives identifying player 1 as "Host" -> only player 1's World is applied.
        let roster = vec![
            RosterPlayer {
                id: 1,
                name: "Host".into(),
                ping_ms: 10,
            },
            RosterPlayer {
                id: 2,
                name: "Guest".into(),
                ping_ms: 15,
            },
        ];
        module.on_roster_change(
            &RosterChange::Joined {
                player_id: 1,
                name: "Host".into(),
            },
            &roster,
        );
        tick_module(&mut module, &queues, &roster, t0 + Duration::from_millis(16));
        {
            let s = state.lock().unwrap();
            assert_eq!(s.clock_sets, vec![(18, 45)]);
            assert_eq!(s.weather_sets, vec![44]);
        }
    }

    /// 0.25.0: the host left and nobody sent the world any more (the server took PvP as off).
    #[test]
    fn the_first_joiner_takes_over_when_the_host_leaves() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        reset_host_requests();
        let (backend, _state) = FakeEnvBackend::new((8, 0), 17);
        let mut module = WorldEnvModule::with_backend(Box::new(backend), None);
        let queues = Arc::new(NetQueues::new());
        let t0 = Instant::now();
        module.on_session_start(&make_start_info(2, "Guest", "Host", false));
        let p = |id: u16, name: &str| RosterPlayer { id, name: name.into(), ping_ms: 10 };
        // Not yet seen on the roster: no take-over (the roster may still be filling).
        tick_module(&mut module, &queues, &[p(2, "Guest"), p(5, "Late")], t0);
        assert!(drain_worlds(&queues).is_empty());
        tick_module(&mut module, &queues, &[p(1, "Host"), p(2, "Guest"), p(5, "Late")], t0 + Duration::from_millis(16));
        assert!(drain_worlds(&queues).is_empty(), "the host sends, not us");
        // The host leaves: the lowest id left (us) is the host now and sends the world.
        tick_module(&mut module, &queues, &[p(2, "Guest"), p(5, "Late")], t0 + Duration::from_millis(32));
        tick_module(&mut module, &queues, &[p(2, "Guest"), p(5, "Late")], t0 + Duration::from_millis(48));
        assert!(!drain_worlds(&queues).is_empty(), "we took over");
    }

    #[test]
    fn modules_registry_includes_world_env() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        reset_host_requests();
        assert!(
            crate::sync::modules()
                .iter()
                .any(|m| m.name() == "world_env"),
            "sync::modules() must register world_env"
        );
    }
}
