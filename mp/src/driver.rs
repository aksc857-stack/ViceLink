// SPDX-License-Identifier: GPL-3.0-or-later
//! Single-owner game-thread (or headless) session driver and lock-minimal UI bridge.
//!
//! Design invariant (S5 §4):
//! - `SessionDriver` is owned exclusively by the ticking thread (`MainTick` in-game, or the test
//!   loop in headless tests).
//! - **Zero shared locks** are held while draining queues or calling `SyncModule::on_tick`.
//! - Reusable scratch buffers (`ev_scratch`, `state_scratch`) avoid per-frame allocations.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use vicelink_game::budget::FrameBudget;
use vicelink_game::entity::GameThread;
use vicelink_game::rva::RvaTable;

use crate::logger::LogHandle;
use crate::net::{InboundMsg, NetEvent, NetQueues, OutboundSender};
use crate::profiler::MpProfiler;
use crate::session::{Session, SessionSnapshot};
use crate::sync::{SessionStartInfo, SyncRegistry, TickCtx};

const MAX_EVENTS_PER_TICK: usize = 128;
const MAX_STATES_PER_TICK: usize = 128;
/// Duration a disconnect reason (e.g. kicked by host) remains visible on the corner HUD.
pub const DISCONNECT_NOTICE_DURATION: Duration = Duration::from_secs(6);

/// Connection descriptor published from the UI thread when starting Host or Join.
#[derive(Clone)]
pub struct ActiveConnection {
    pub generation: u64,
    pub queues: Arc<NetQueues>,
    pub target_display: String,
    pub player_name: String,
    pub is_hosting: bool,
}

/// Session + presence HUD notice snapshot read by the UI thread (~125 Hz, tiny lock).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UiSessionSnapshot {
    pub session: SessionSnapshot,
    pub hud_notice: Option<String>,
}

/// Lock-minimal bridge between the UI/input thread and the game-thread `SessionDriver`.
pub struct SharedSessionBridge {
    active_gen: AtomicU64,
    active_conn: Mutex<Option<ActiveConnection>>,
    ui_snap: Mutex<UiSessionSnapshot>,
    main_tick_active: AtomicBool,
}

impl SharedSessionBridge {
    pub fn new() -> Self {
        Self {
            active_gen: AtomicU64::new(0),
            active_conn: Mutex::new(None),
            ui_snap: Mutex::new(UiSessionSnapshot::default()),
            main_tick_active: AtomicBool::new(false),
        }
    }

    /// Marks whether HookHub `MainTick` has taken ownership of driving the session.
    pub fn set_main_tick_active(&self, active: bool) {
        self.main_tick_active.store(active, Ordering::Release);
    }

    #[inline]
    pub fn is_main_tick_active(&self) -> bool {
        self.main_tick_active.load(Ordering::Acquire)
    }

    /// Publishes a newly started `NetClient`'s queues for the driver to attach on its next tick.
    pub fn publish_connection(
        &self,
        queues: Arc<NetQueues>,
        target_display: String,
        player_name: String,
        is_hosting: bool,
    ) -> u64 {
        let mut guard = self.active_conn.lock().unwrap_or_else(|e| e.into_inner());
        let next_gen = self.active_gen.load(Ordering::Relaxed).wrapping_add(1).max(1);
        *guard = Some(ActiveConnection {
            generation: next_gen,
            queues,
            target_display: target_display.clone(),
            player_name: player_name.clone(),
            is_hosting,
        });
        self.active_gen.store(next_gen, Ordering::Release);
        drop(guard);

        // Immediately reflect Connecting state for responsive menu feedback.
        let mut ui = self.ui_snap.lock().unwrap_or_else(|e| e.into_inner());
        ui.session = SessionSnapshot {
            state: crate::session::SessionState::Connecting {
                target: target_display.clone(),
            },
            local_player_name: player_name,
            is_hosting,
            target_display,
            ..SessionSnapshot::default()
        };
        ui.hud_notice = None;
        next_gen
    }

    /// Clears the active connection (user Leave / Stop Hosting).
    pub fn clear_connection(&self) -> u64 {
        let mut guard = self.active_conn.lock().unwrap_or_else(|e| e.into_inner());
        let next_gen = self.active_gen.load(Ordering::Relaxed).wrapping_add(1).max(1);
        *guard = None;
        self.active_gen.store(next_gen, Ordering::Release);
        drop(guard);

        let mut ui = self.ui_snap.lock().unwrap_or_else(|e| e.into_inner());
        *ui = UiSessionSnapshot::default();
        next_gen
    }

    /// Queues a reliable event on the active connection from any thread (chat from the UI
    /// thread). Returns `false` when not connected or the queue is full.
    pub fn send_reliable_event(&self, payload: vicelink_mp_proto::EventPayload) -> bool {
        let queues = {
            let guard = self.active_conn.lock().unwrap_or_else(|e| e.into_inner());
            match guard.as_ref() {
                Some(c) => c.queues.clone(),
                None => return false,
            }
        };
        let ok = queues
            .outbound_events
            .try_push(crate::net::OutboundEvent::Reliable(payload))
            .is_ok();
        if ok {
            queues.wake_net();
        }
        ok
    }

    /// Reads the latest published session & HUD notice snapshot for the UI thread.
    pub fn read_ui_snapshot(&self) -> UiSessionSnapshot {
        self.ui_snap
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Fast lock-free generation check used on every game frame.
    #[inline]
    pub fn current_generation(&self) -> u64 {
        self.active_gen.load(Ordering::Acquire)
    }

    fn take_connection_snapshot(&self) -> (u64, Option<ActiveConnection>) {
        let guard = self.active_conn.lock().unwrap_or_else(|e| e.into_inner());
        let generation = self.active_gen.load(Ordering::Acquire);
        (generation, guard.clone())
    }

    fn write_ui_snapshot(&self, snap: UiSessionSnapshot) {
        if let Ok(mut guard) = self.ui_snap.try_lock() {
            *guard = snap;
        }
    }
}

impl Default for SharedSessionBridge {
    fn default() -> Self {
        Self::new()
    }
}

/// Exclusive owner of [`Session`] and [`SyncRegistry`] driven from `MainTick` (or headless tests).
pub struct SessionDriver {
    session: Session,
    registry: SyncRegistry,
    attached_gen: u64,
    queues: Option<Arc<NetQueues>>,
    outbound: Option<OutboundSender>,
    ev_scratch: Vec<NetEvent>,
    /// Co-op log: players in the last roster.
    coop_roster_count: usize,
    state_scratch: Vec<InboundMsg>,
    last_tick_at: Option<Instant>,
    last_published: UiSessionSnapshot,
    disconnect_notice: Option<(String, Instant)>,
    logger: Option<LogHandle>,
    /// Sender into queues nobody reads, for the after-session ticks (bounded, drop-oldest).
    idle_outbound: OutboundSender,
}

impl SessionDriver {
    pub fn new(registry: SyncRegistry, logger: Option<LogHandle>) -> Self {
        Self {
            session: Session::new(),
            registry,
            attached_gen: 0,
            queues: None,
            outbound: None,
            idle_outbound: Arc::new(NetQueues::new()).outbound_sender(),
            ev_scratch: Vec::with_capacity(MAX_EVENTS_PER_TICK),
            coop_roster_count: 0,
            state_scratch: Vec::with_capacity(MAX_STATES_PER_TICK),
            last_tick_at: None,
            last_published: UiSessionSnapshot::default(),
            disconnect_notice: None,
            logger,
        }
    }

    /// Registers all sync modules' `sync_<name>` profiler rings ahead of time.
    pub fn register_profiler_sections(&self, profiler: &MpProfiler) {
        self.registry.register_profiler_sections(profiler);
    }

    #[inline]
    pub fn session(&self) -> &Session {
        &self.session
    }

    #[inline]
    pub fn registry(&self) -> &SyncRegistry {
        &self.registry
    }

    #[inline]
    pub fn outbound(&self) -> Option<&OutboundSender> {
        self.outbound.as_ref()
    }

    /// Directly attaches `queues` without a [`SharedSessionBridge`] (ideal for headless tests).
    pub fn attach_direct(
        &mut self,
        queues: Arc<NetQueues>,
        target_display: impl Into<String>,
        player_name: impl Into<String>,
        is_hosting: bool,
    ) {
        if self.registry.is_session_active() {
            self.registry.on_session_end("Switching session");
        }
        let target = target_display.into();
        let name = player_name.into();
        self.session.start_connecting(target, name, is_hosting);
        self.disconnect_notice = None;
        self.outbound = Some(queues.outbound_sender());
        self.queues = Some(queues);
    }

    /// Detaches the active connection cleanly (invokes `SyncModule::on_session_end`).
    pub fn detach_direct(&mut self, reason: &str) {
        if self.registry.is_session_active() {
            self.registry.on_session_end(reason);
        }
        self.session.leave();
        self.disconnect_notice = None;
        self.queues = None;
        self.outbound = None;
    }

    /// Checks [`SharedSessionBridge`] with a single atomic load; only locks when the user starts
    /// or stops a session.
    pub fn sync_from_bridge(
        &mut self,
        bridge: &SharedSessionBridge,
        profiler: Option<&MpProfiler>,
    ) {
        let generation = bridge.current_generation();
        if generation == self.attached_gen {
            return;
        }
        let (latest_gen, conn) = bridge.take_connection_snapshot();
        self.attached_gen = latest_gen;

        if self.registry.is_session_active() {
            self.registry.on_session_end("Left session");
        }

        self.disconnect_notice = None;
        match conn {
            Some(c) => {
                if let Some(prof) = profiler {
                    prof.set_net_queues(Some(Arc::clone(&c.queues)));
                    prof.set_scene_meta(if c.is_hosting { "host" } else { "client" }, 0);
                }
                self.session
                    .start_connecting(c.target_display, c.player_name, c.is_hosting);
                self.outbound = Some(c.queues.outbound_sender());
                self.queues = Some(c.queues);
            }
            None => {
                if let Some(prof) = profiler {
                    prof.set_net_queues(None);
                    prof.set_scene_meta("idle", 0);
                }
                self.session.leave();
                self.queues = None;
                self.outbound = None;
            }
        }
    }

    /// Executes one game-thread (or headless) tick:
    /// 1. Drains bounded inbound queues from `mp-net` into reusable scratch Vecs (zero allocations).
    /// 2. Advances [`Session`] state & roster and dispatches lifecycle/roster/gameplay messages to
    ///    all registered [`SyncModule`]s.
    /// 3. Drives `SyncModule::on_tick(&mut TickCtx)` within `budget`, recording each `sync_<name>`
    ///    profiler section, with **zero shared locks held**.
    pub fn tick(
        &mut self,
        game: Option<&GameThread>,
        title_base: u64,
        rvas: &RvaTable,
        budget: &mut FrameBudget,
        profiler: Option<&MpProfiler>,
        now: Instant,
    ) {
        let dt_secs = self
            .last_tick_at
            .map(|prev| now.saturating_duration_since(prev).as_secs_f32().clamp(0.0, 0.25))
            .unwrap_or(0.0);
        self.last_tick_at = Some(now);
        if let Some(gt) = game {
            // The server's money in the game's wallet, or the story's back (0.25.0).
            crate::wallet::tick(gt, title_base, now);
        }

        let Some(queues) = self.queues.as_ref() else {
            // After Leave there is no connection: the wind-down ticks still have to run.
            crate::resources::stop_all();
            crate::content::on_leave();
            self.wind_down_tick(game, title_base, rvas, budget, profiler, now, dt_secs);
            return;
        };

        // 1. Drain inbound events & states into reusable scratch buffers (time `net_xfer`).
        let prof_on = profiler.is_some_and(MpProfiler::is_enabled);
        let t_xfer = prof_on.then(Instant::now);

        self.ev_scratch.clear();
        self.state_scratch.clear();
        let ev_count = queues
            .inbound_events
            .drain_into(&mut self.ev_scratch, MAX_EVENTS_PER_TICK);
        let st_count = queues
            .inbound_states
            .drain_into(&mut self.state_scratch, MAX_STATES_PER_TICK);

        if let (Some(prof), Some(t0)) = (profiler, t_xfer)
            && (ev_count > 0 || st_count > 0)
        {
            let us = t0.elapsed().as_micros().min(u128::from(u32::MAX)) as u32;
            prof.record_net_xfer_us(us);
        }

        // 2. Apply drained session events & dispatch to SyncRegistry.
        let mut disconnected_now = false;
        for ev in self.ev_scratch.drain(..) {
            match ev {
                NetEvent::Connected(welcome) => {
                    if self.session.on_connected(&welcome) {
                        self.disconnect_notice = None;
                        crate::chat::clear();
                        crate::staff::reset();
                        crate::toasts::clear_death();
                        crate::chat::set_server_commands(
                            welcome.negotiated_caps & vicelink_mp_proto::caps::SERVER_EXTRAS != 0,
                        );
                        crate::sync::character::set_spawn_points(Vec::new());
                        let coop = welcome.negotiated_caps & vicelink_mp_proto::caps::COOP != 0;
                        crate::coop::set_active(coop);
                        crate::coop::link(self.outbound.clone().map(|o| (o, self.logger.clone())));
                        if coop && let Some(l) = self.logger.as_ref() {
                            l.coop_log(true);
                            l.important(format!(
                                "[coop] co-op session: player id {}, {}, caps {:#x}, version {}; every line from now also goes to ViceLink-coop-*.log",
                                welcome.player_id,
                                if self.session.is_hosting { "hosting" } else { "joined" },
                                welcome.negotiated_caps,
                                vicelink_mp_proto::MP_VERSION
                            ));
                        }
                        crate::economy::on_connected(
                            welcome.player_id,
                            welcome.negotiated_caps & vicelink_mp_proto::caps::ECONOMY_KEYS != 0,
                            welcome.negotiated_caps & vicelink_mp_proto::caps::AMMO != 0,
                        );
                        crate::wallet::on_connected(welcome.negotiated_caps & vicelink_mp_proto::caps::WALLET != 0);
                        crate::calls::on_connected(welcome.negotiated_caps & vicelink_mp_proto::caps::WALLET != 0);
                        crate::player_ids::reset(welcome.negotiated_caps & vicelink_mp_proto::caps::WALLET != 0);
                        crate::avatars::reset();
                        crate::duel::on_connected(
                            welcome.player_id,
                            welcome.negotiated_caps & vicelink_mp_proto::caps::DUEL != 0,
                        );
                        let races = welcome.negotiated_caps & vicelink_mp_proto::caps::RACE != 0;
                        crate::race::on_connected(welcome.player_id, races);
                        let tdm = welcome.negotiated_caps & vicelink_mp_proto::caps::TDM != 0;
                        crate::tdm::on_connected(welcome.player_id, tdm);
                        if let Some(l) = self.logger.as_ref() {
                            l.info(format!("[race] races on this server: {}", if races { "yes" } else { "no (an older server or races off)" }));
                        }
                        let start_info = SessionStartInfo::from_welcome(
                            &welcome,
                            self.session.local_player_name.clone(),
                            self.session.is_hosting,
                        );
                        self.registry.on_session_start(&start_info);
                        if let Some(prof) = profiler {
                            let role = if self.session.is_hosting {
                                "host"
                            } else {
                                "client"
                            };
                            prof.set_scene_meta(role, self.session.player_count().saturating_sub(1));
                        }
                    }
                }
                NetEvent::Disconnected(reason) => {
                    if self.session.on_disconnected(reason.clone()) {
                        crate::chat::set_server_commands(false);
                        crate::free_tools::set_allowed(false);
                        crate::sync::character::set_spawn_points(Vec::new());
                        crate::duel::reset();
                        crate::race::reset();
                        crate::tdm::reset();
                        crate::economy::reset();
                        crate::calls::reset();
                        crate::player_ids::reset(false);
                        crate::avatars::reset();
                        crate::staff::reset();
                        crate::gate::reset();
                        let was_coop = crate::coop::active();
                        crate::coop::link(None);
                        crate::coop::set_active(false);
                        crate::toasts::clear_death();
                        self.registry.on_session_end(&reason);
                        if was_coop && let Some(l) = self.logger.as_ref() {
                            l.important(format!("[coop] co-op session over: {reason}"));
                            l.coop_log(false);
                        }
                        if !reason.is_empty() {
                            self.disconnect_notice =
                                Some((reason, now + DISCONNECT_NOTICE_DURATION));
                        }
                        if let Some(prof) = profiler {
                            prof.set_scene_meta("idle", 0);
                        }
                        disconnected_now = true;
                    }
                }
                NetEvent::RttUpdated {
                    rtt_ms,
                    clock_offset_ms,
                } => {
                    self.session.on_rtt_sample(rtt_ms, clock_offset_ms);
                }
                NetEvent::PlayerJoined { player_id, name } => {
                    crate::resources::on_player(true, player_id, &name);
                    if let Some(change) = self.session.on_player_joined(player_id, name) {
                        self.registry.on_roster_change(&change, &self.session.roster);
                        if let Some(prof) = profiler {
                            let role = if self.session.is_hosting {
                                "host"
                            } else {
                                "client"
                            };
                            prof.set_scene_meta(role, self.session.player_count().saturating_sub(1));
                        }
                    }
                }
                NetEvent::PlayerLeft {
                    player_id,
                    name,
                    reason,
                } => {
                    crate::player_ids::forget(player_id);
                    crate::avatars::forget(player_id);
                    crate::resources::on_player(false, player_id, &name);
                    if let Some(change) = self.session.on_player_left(player_id, name, reason) {
                        self.registry.on_roster_change(&change, &self.session.roster);
                        if let Some(prof) = profiler {
                            let role = if self.session.is_hosting {
                                "host"
                            } else {
                                "client"
                            };
                            prof.set_scene_meta(role, self.session.player_count().saturating_sub(1));
                        }
                    }
                }
                NetEvent::RosterUpdated(entries) => {
                    let count = entries.len();
                    // Only a join or a leave (pings change the roster every second).
                    if crate::coop::active() && std::mem::replace(&mut self.coop_roster_count, count) != count
                        && let Some(l) = self.logger.as_ref()
                    {
                        l.coop(format!("[coop] roster now {count} players"));
                    }
                    if let Some(change) = self.session.on_roster(entries) {
                        self.registry.on_roster_change(&change, &self.session.roster);
                        if let Some(prof) = profiler {
                            let role = if self.session.is_hosting {
                                "host"
                            } else {
                                "client"
                            };
                            prof.set_scene_meta(role, self.session.player_count().saturating_sub(1));
                        }
                    }
                }
                NetEvent::ServerNotice(notice) => {
                    let name = |id: u16| {
                        self.session
                            .roster
                            .iter()
                            .find(|p| p.id == id)
                            .map_or_else(|| format!("Player {id}"), |p| p.name.clone())
                    };
                    use vicelink_mp_server::SessionEvent as Sev;
                    if crate::coop::active() && let Some(l) = self.logger.as_ref() {
                        // Chat text is private: only its kind goes to a log players send us.
                        let what = match &notice {
                            Sev::Whisper { .. } | Sev::Emote { .. } | Sev::Nearby { .. } => "a chat line (text not logged)".to_owned(),
                            other => format!("{other:?}"),
                        };
                        l.coop(format!("[coop] server event: {what}"));
                    }
                    // Race zones (0.24.0): a player went to another part of the world, or came back.
                    match notice {
                        Sev::ZoneHidden { player } if player != self.session.local_player_id => {
                            self.registry.on_roster_change(&crate::session::RosterChange::Hidden { player_id: player }, &self.session.roster);
                            continue;
                        }
                        Sev::ZoneShown { player } if player != self.session.local_player_id => {
                            let change = crate::session::RosterChange::Shown { player_id: player, name: name(player) };
                            self.registry.on_roster_change(&change, &self.session.roster);
                            continue;
                        }
                        Sev::ZoneHidden { .. } | Sev::ZoneShown { .. } => continue,
                        _ => {}
                    }
                    // SixM-style resources (docs/MODDING.md): their lines, and server notices for them.
                    if crate::resources::on_notice(&notice, self.logger.as_ref(), now) {
                        continue;
                    }
                    // Join gate (0.20.0): the rules or the account form; never logs what is typed.
                    if crate::gate::on_notice(&notice) {
                        if let Some(l) = self.logger.as_ref() {
                            l.info(match crate::gate::view() {
                                crate::gate::View::Rules { version, lines } => format!("[gate] server rules shown ({} lines, version {version})", lines.len()),
                                crate::gate::View::Account { .. } => "[gate] the server asks to sign in to its own account".to_owned(),
                                crate::gate::View::None if matches!(notice, Sev::GateDone) => "[gate] rules agreed and signed in: playing".to_owned(),
                                crate::gate::View::Content { .. } => "[gate] rules agreed and signed in; the server's content is asked about next".to_owned(),
                                crate::gate::View::None => continue,
                            });
                        }
                        continue;
                    }
                    if crate::staff::on_notice(&notice) {
                        if let (Sev::Role { role, perms }, Some(l)) = (&notice, self.logger.as_ref()) {
                            l.info(format!("[staff] our role here: {} ({})", crate::staff::role_name(*role), vicelink_mp_server::perm::names(*perms)));
                        }
                        continue;
                    }
                    if let vicelink_mp_server::SessionEvent::PlayerNumber { player, number } = notice {
                        crate::player_ids::set(player, number);
                        continue;
                    }
                    if let vicelink_mp_server::SessionEvent::PlayerAvatar { player, hash } = &notice {
                        crate::avatars::set(*player, hash);
                        continue;
                    }
                    if crate::calls::on_notice(&notice, &name, now) {
                        continue;
                    }
                    if crate::economy::on_notice(&notice) {
                        if let (Sev::DropGone { taker, .. }, Some(l)) = (&notice, self.logger.as_ref())
                            && *taker != 0
                        {
                            l.info(format!("[economy] a weapon on the ground was picked up by {}", name(*taker)));
                        }
                        continue;
                    }
                    match notice {
                        Sev::Whisper { peer, outgoing: false, text } => {
                            crate::chat::note_whisper_from(peer);
                            crate::chat::push_line(&format!("From {}", name(peer)), &text, now);
                            crate::phone::apps::note_message(peer, &name(peer), &text, false);
                            crate::toasts::push(crate::toasts::ToastKind::Whisper, format!("Whisper from {} (reply: /r)", name(peer)), now);
                            let _ = crate::sound::play(crate::sound::Cue::Message);
                        }
                        Sev::Whisper { peer, outgoing: true, text } => {
                            crate::chat::push_line(&format!("To {}", name(peer)), &text, now);
                            crate::phone::apps::note_message(peer, &name(peer), &text, true);
                        }
                        Sev::Emote { from, text } => {
                            crate::chat::push_line("*", &format!("{} {text}", name(from)), now);
                        }
                        Sev::Nearby { from, text } => {
                            crate::chat::push_line(&format!("{} (nearby)", name(from)), &text, now);
                        }
                        Sev::Info { text } => {
                            // `/announce` lines (`[Server] ...`) are also a large card with a chime.
                            if let Some(a) = text.strip_prefix("[Server] ") {
                                crate::toasts::announce(a, now);
                                let _ = crate::sound::chime();
                            }
                            crate::chat::push_line("Server", &text, now);
                        }
                        Sev::CoopStory { player, mission, cutscene, hash } => {
                            let who = name(player);
                            if let Some(l) = self.logger.as_ref() {
                                l.info(format!("[coop] {who}: on a mission {mission} ({hash:#x}), cutscene {cutscene}"));
                            }
                            let line = match (mission, cutscene) {
                                (_, true) => format!("{who} is watching a cutscene"),
                                (true, false) => format!("{who} is on a story mission: stay close to see its enemies"),
                                (false, false) => format!("{who} is back in free roam"),
                            };
                            crate::toasts::push(crate::toasts::ToastKind::Info, line, now);
                        }
                        Sev::CoopHelper { text } => {
                            let switched = crate::profile::play_own();
                            if let Some(l) = self.logger.as_ref() {
                                l.important(format!("[coop] the server says: {text} Own character: {}", if switched { "put on" } else { "none saved, asked to pick one" }));
                            }
                            crate::chat::push_line("Server", &text, now);
                            let line = if switched { "You play your own character: help the story player".to_string() } else { "Pick your own character in Profile to help the story player".to_string() };
                            crate::toasts::push(crate::toasts::ToastKind::Info, line, now);
                        }
                        Sev::UpdateNotice { secs, reason } => {
                            if let Some(l) = self.logger.as_ref() {
                                if secs == 0 {
                                    l.important("[server] update countdown cancelled");
                                } else {
                                    l.important(format!("[server] update in {secs} s: {reason}"));
                                }
                            }
                            crate::toasts::set_update_notice(secs, reason);
                        }
                        Sev::FreeTools { on } => {
                            if let Some(l) = self.logger.as_ref() {
                                l.info(format!("[free_tools] server allows weapons, cars and waypoint teleport: {on}"));
                            }
                            crate::free_tools::set_allowed(on);
                        }
                        Sev::SpawnPoints(points) => {
                            if let Some(l) = self.logger.as_ref() {
                                l.info(format!("[character] server spawn points: {}", points.len()));
                            }
                            crate::sync::character::set_spawn_points(points);
                        }
                        Sev::Teleport { to, pos } => {
                            if let Some(l) = self.logger.as_ref() {
                                l.info(format!("[teleport] granted: to {} (id={to})", name(to)));
                            }
                            // 0.19.0: a far jump goes through the sky so the new place loads.
                            crate::sync::sky_camera::request_travel(pos, name(to), false);
                        }
                        Sev::TeleportAsk { from } => {
                            let who = name(from);
                            crate::chat::push_line("Server", &format!("{who} wants to teleport to you: /accept or /deny"), now);
                            crate::duel::teleport_asked(&who, now);
                            if let Some(l) = self.logger.as_ref() {
                                l.info(format!("[teleport] {who} asks to teleport to us (the 1v1 answer keys accept or deny)"));
                            }
                            let _ = crate::sound::invite();
                        }
                        ev @ (Sev::RaceInvite { .. }
                        | Sev::RacePublic { .. }
                        | Sev::RaceLobby { .. }
                        | Sev::RaceTrack { .. }
                        | Sev::RaceGrid { .. }
                        | Sev::RaceCountdown { .. }
                        | Sev::RaceProgress { .. }
                        | Sev::RaceBack { .. }
                        | Sev::RaceStandings { .. }
                        | Sev::RaceFinish { .. }
                        | Sev::RaceEnd { .. }
                        | Sev::RaceTrackInfo { .. }) => {
                            if matches!(ev, Sev::RaceInvite { .. }) && !crate::sound::invite()
                                && let Some(l) = self.logger.as_ref()
                            {
                                l.info("[race] invite chime could not play (no sound device or Windows refused it)");
                            }
                            if let Sev::RaceEnd { ref reason, .. } = ev {
                                crate::chat::push_line("Race", reason, now);
                            }
                            if let (Some(line), Some(l)) = (crate::race::on_event(&ev, &name, now), self.logger.as_ref()) {
                                l.info(line);
                            }
                        }
                        ev @ (Sev::TdmOpen { .. }
                        | Sev::TdmSetup { .. }
                        | Sev::TdmLoadout { .. }
                        | Sev::TdmPoints { .. }
                        | Sev::TdmLobby { .. }
                        | Sev::TdmCountdown { .. }
                        | Sev::TdmScore { .. }
                        | Sev::TdmBoard { .. }
                        | Sev::TdmTeam { .. }
                        | Sev::TdmEnd { .. }
                        | Sev::TdmLeft { .. }) => {
                            let log = |m: String| {
                                if let Some(l) = self.logger.as_ref() {
                                    l.info(m);
                                }
                            };
                            match crate::tdm::on_event(&ev, &name, now) {
                                crate::tdm::Feedback::Opened => {
                                    if let Sev::TdmOpen { id, from, ref map, .. } = ev {
                                        log(format!("[tdm] {} (id={from}) opened match {id} on {map}", name(from)));
                                    }
                                    let _ = crate::sound::invite();
                                }
                                crate::tdm::Feedback::Travel(pos, map) => {
                                    log(format!("[tdm] travelling to {map} at ({:.1}, {:.1}, {:.1})", pos[0], pos[1], pos[2]));
                                    crate::sync::sky_camera::request_place(pos, map);
                                }
                                crate::tdm::Feedback::Countdown => log("[tdm] 3-2-1".into()),
                                crate::tdm::Feedback::Ended { won, draw } => {
                                    if let Sev::TdmEnd { a, b, ref reason, .. } = ev {
                                        log(format!("[tdm] over: {} ({a} - {b}; {reason})", if draw { "a draw" } else if won { "we won" } else { "we lost" }));
                                    }
                                    // The result's sound plays with its card (`sound::hud_changed`).
                                }
                                crate::tdm::Feedback::Left(why) => {
                                    log(format!("[tdm] out of the match: {why}"));
                                    crate::chat::push_line("Team Deathmatch", &why, now);
                                }
                                crate::tdm::Feedback::Log(line) => log(line),
                                crate::tdm::Feedback::None => {}
                            }
                        }
                        ev @ (Sev::DuelInvite { .. } | Sev::DuelStart { .. } | Sev::DuelScore { .. } | Sev::DuelEnd { .. } | Sev::DuelDraw { .. }) => {
                            let fb = crate::duel::on_event(&ev, &name, now);
                            let log = |m: String| {
                                if let Some(l) = self.logger.as_ref() {
                                    l.info(m);
                                }
                            };
                            match fb {
                                crate::duel::Feedback::Invited => {
                                    if let Sev::DuelInvite { from, first_to, .. } = ev {
                                        log(format!("[duel] {} (id={from}) challenges us, first to {first_to}", name(from)));
                                    }
                                    if !crate::sound::invite() {
                                        log("[duel] invite chime could not play (no sound device or Windows refused it)".into());
                                    }
                                }
                                crate::duel::Feedback::Started => {
                                    if let Sev::DuelStart { a, b, radius, ref loadout, .. } = ev {
                                        log(format!(
                                            "[duel] started: {} vs {} (arena {radius:.0} m, {})",
                                            name(a),
                                            name(b),
                                            if loadout.is_empty() { "own weapons".to_owned() } else { format!("{} duel weapons", loadout.len()) }
                                        ));
                                    }
                                }
                                crate::duel::Feedback::Ended { won } => {
                                    crate::stats::on_duel(Some(won));
                                    if let Sev::DuelEnd { winner_kills, loser_kills, ref reason, .. } = ev {
                                        log(format!("[duel] over: we {} {winner_kills}-{loser_kills} ({reason})", if won { "won" } else { "lost" }));
                                    }
                                }
                                crate::duel::Feedback::Scored { mine, my_kills, their_kills } => {
                                    log(format!("[duel] score now {my_kills}-{their_kills} (us first): {}", if mine { "we scored" } else { "they scored" }));
                                }
                                crate::duel::Feedback::ScoreSame => {
                                    if let Sev::DuelScore { a_kills, b_kills, .. } = ev {
                                        log(format!("[duel] score {a_kills}-{b_kills} came again: nothing changed"));
                                    }
                                }
                                crate::duel::Feedback::Draw => {
                                    crate::stats::on_duel(None);
                                    if let Sev::DuelDraw { kills, ref reason, .. } = ev {
                                        log(format!("[duel] over: a draw {kills}-{kills} ({reason})"));
                                    }
                                }
                                crate::duel::Feedback::None => match ev {
                                    Sev::DuelEnd { winner, loser, winner_kills, loser_kills, .. } => {
                                        crate::chat::push_line("Server", &format!("{} won a 1v1 against {} ({winner_kills}-{loser_kills})", name(winner), name(loser)), now);
                                    }
                                    Sev::DuelDraw { a, b, kills, .. } => {
                                        crate::chat::push_line("Server", &format!("{} and {} drew a 1v1 ({kills}-{kills})", name(a), name(b)), now);
                                    }
                                    _ => {}
                                },
                            }
                        }
                        _ => {}
                    }
                }
                NetEvent::Message(msg) => {
                    if let InboundMsg::ReliableEvent(ev) = &msg
                        && let vicelink_mp_proto::EventPayload::Chat { text } = &ev.payload
                        && ev.sender_id != 0
                        && ev.sender_id != self.session.local_player_id
                    {
                        let name = self
                            .session
                            .roster
                            .iter()
                            .find(|p| p.id == ev.sender_id)
                            .map_or_else(|| format!("Player {}", ev.sender_id), |p| p.name.clone());
                        crate::chat::push_line(&name, text, now);
                    }
                    self.registry.on_message(&msg);
                }
            }
        }

        if disconnected_now {
            self.state_scratch.clear();
            return;
        }

        // Resource client scripts: typed commands, `tick`, timers.
        crate::resources::tick(
            (self.session.local_player_id != 0).then(|| (self.session.local_player_id, self.session.local_player_name.clone())),
            self.session.roster.iter().filter(|p| p.id != self.session.local_player_id).map(|p| (p.id, p.name.clone())).collect(),
            self.session.rtt_ms,
            now,
        );

        // 3. Dispatch unreliable decoded state messages to SyncRegistry.
        if self.session.is_connected() {
            for msg in self.state_scratch.drain(..) {
                self.registry.on_message(&msg);
            }

            // 4. Drive SyncModule::on_tick within FrameBudget (no shared locks held!).
            if let Some(ref outbound) = self.outbound {
                let snap = self.session.snapshot();
                let mut ctx = TickCtx {
                    game,
                    title_base,
                    rvas,
                    budget,
                    outbound,
                    session: &snap,
                    now,
                    dt_secs,
                    logger: self.logger.as_ref(),
                };
                self.registry.on_tick(&mut ctx, profiler);
            }
        } else {
            self.state_scratch.clear();
            self.wind_down_tick(game, title_base, rvas, budget, profiler, now, dt_secs);
        }
    }

    /// Ticks the modules that finish work after the session ([`SyncRegistry::on_wind_down_tick`]).
    #[allow(clippy::too_many_arguments)]
    fn wind_down_tick(
        &mut self,
        game: Option<&GameThread>,
        title_base: u64,
        rvas: &RvaTable,
        budget: &mut FrameBudget,
        profiler: Option<&MpProfiler>,
        now: Instant,
        dt_secs: f32,
    ) {
        if !self.registry.is_winding_down() {
            return;
        }
        let snap = self.session.snapshot();
        let mut ctx = TickCtx {
            game,
            title_base,
            rvas,
            budget,
            outbound: &self.idle_outbound,
            session: &snap,
            now,
            dt_secs,
            logger: self.logger.as_ref(),
        };
        self.registry.on_wind_down_tick(&mut ctx, profiler);
    }

    /// Publishes an updated [`UiSessionSnapshot`] to `bridge` only if anything changed.
    pub fn publish_if_changed(&mut self, bridge: &SharedSessionBridge, now: Instant) {
        if let Some((_, expires_at)) = &self.disconnect_notice
            && now >= *expires_at
        {
            self.disconnect_notice = None;
        }
        let hud_notice = self
            .registry
            .active_hud_notice(now)
            .or_else(|| self.disconnect_notice.as_ref().map(|(text, _)| text.clone()));
        let current = UiSessionSnapshot {
            session: self.session.snapshot(),
            hud_notice,
        };
        if current != self.last_published {
            self.last_published = current.clone();
            bridge.write_ui_snapshot(current);
        }
    }
}

impl Drop for SessionDriver {
    fn drop(&mut self) {
        if self.registry.is_session_active() {
            self.registry.on_session_end("Driver stopped");
        }
    }
}

#[cfg(test)]
mod wind_down_tests {
    use super::*;
    use crate::sync::SyncModule;

    struct After(Arc<Mutex<u32>>);
    impl SyncModule for After {
        fn name(&self) -> &'static str {
            "after"
        }
        fn on_tick(&mut self, _ctx: &mut TickCtx<'_>) {
            *self.0.lock().unwrap() += 1;
        }
        fn ticks_after_session(&self) -> bool {
            true
        }
    }

    /// 0.14.0 test: after Leave there are no queues, and the tick returned before the wind-down.
    #[test]
    fn modules_tick_after_leave_with_no_connection() {
        let n = Arc::new(Mutex::new(0));
        let mut driver = SessionDriver::new(SyncRegistry::new(vec![Box::new(After(Arc::clone(&n)))], None), None);
        let info = SessionStartInfo {
            local_player_id: 1,
            local_player_name: "A".into(),
            server_name: "S".into(),
            host_name: "A".into(),
            max_players: 8,
            player_tick_hz: 30,
            vehicle_tick_hz: 30,
            traffic_tick_hz: 20,
            negotiated_caps: vicelink_mp_proto::caps::ALL_V3,
            is_hosting: true,
        };
        driver.registry.on_session_start(&info);
        driver.detach_direct("Left session");
        assert!(driver.queues.is_none());
        let rvas = RvaTable::default();
        // A 10 s budget: the frame one (a few ms) can run out on a busy test machine before
        // the module is reached, which made this test fail at random.
        let mut budget = FrameBudget::with_cutoffs(10_000_000, 10_000_000, 10_000_000);
        driver.tick(None, 0, &rvas, &mut budget, None, Instant::now());
        assert_eq!(*n.lock().unwrap(), 1);
    }
}
