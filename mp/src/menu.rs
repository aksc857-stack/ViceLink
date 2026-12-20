// SPDX-License-Identifier: GPL-3.0-or-later
//! Pure-Rust MP menu, live HUD, Host/Join/Leave pages, settings, and About page wiring on top of
//! `vicelink-mp-ui`.
//!
//! Zero Win32 or D3D12 dependencies so every interaction (F11 open/close, Host/Join/Leave,
//! Public+Tunnel privacy confirm dialog, Connected HUD, Preview HUD, Profiler toggle, About fields)
//! can be verified deterministically in unit tests.

use vicelink_mp_proto::MP_VERSION;

mod browser; // Server Browser filters, pages, ping and the server page (0.20.0)
mod console;
mod gate; // server rules and account prompt (0.20.0)
mod events; // Events: Races and 1v1 Duels (0.24.0)
mod home; // root, Online, Co-op Story, Me and "Who do you play?" (0.20.0)
#[cfg(test)]
mod previews; // the menus as built, drawn to PNG
mod saves; // Story Saves and Sessions (0.20.0)
mod tools;
mod phone; // the phone apps' side of the menu (0.25.0)

/// Release tag shown after the version in the HUD corner and About (change it with every release;
/// `tools/make_release.py` checks it against the release name).
pub const MP_PRERELEASE: &str = "";
use vicelink_mp_ui::{
    ConfirmDialog, Hud, InputEvent, InputState, Menu, MenuAnchor, MenuItem, MenuItemKind,
    MenuPage, PillState, PressTimer, StatusPill, ServerEntry as UiServerEntry, TextInputField, UiAction, UiState,
    handle_ui_input,
};

use crate::config::{
    MpConfig, PadCombo, sanitize_player_name, sanitize_server_address, set_live_empty_world,
    vk_display_name,
};
use crate::host::HostStatusSnapshot;
use crate::master::{MAX_DISPLAY_CHARS, sanitize_display_text};
use crate::session::{RosterPlayer, SessionSnapshot, SessionState, parse_join_target};

pub use browser::{BrowserRow, Compat, Level as CompatLevel, format_browser_row};

/// Confirm dialog ID shown when turning `Public` on while `Cloudflare Tunnel` is off.
pub const CONFIRM_PUBLIC_NO_TUNNEL_ID: &str = "confirm_public_no_tunnel";

/// Exact privacy warning text required when turning Public on without Cloudflare Tunnel.
pub const PUBLIC_NO_TUNNEL_MESSAGE: &str =
    "Your IP address will be visible to everyone in the server browser. Turn on Cloudflare Tunnel to hide it.";

/// Disconnect reason sent to a player kicked by the host and shown on their Join page / HUD notice.
pub const KICKED_BY_HOST_REASON: &str = "You were kicked by the host.";

/// Banner title of a server shutdown countdown: no "Restarting" and no rejoin after it.
const SHUTDOWN_TITLE: &str = "Server shutting down";

/// The banner title and reason for a server countdown (0.20.0 servers mark a restart and a
/// shutdown at the start of the reason; an update has no mark).
fn notice_title(reason: &str) -> (&'static str, &str) {
    use vicelink_mp_server::session_events::{RESTART_NOTICE, SHUTDOWN_NOTICE};
    if let Some(r) = reason.strip_prefix(RESTART_NOTICE) {
        ("Server restart", r)
    } else if let Some(r) = reason.strip_prefix(SHUTDOWN_NOTICE) {
        (SHUTDOWN_TITLE, r)
    } else {
        ("Server update", reason)
    }
}

const MAX_PLAYERS_CHOICES: &[u8] = &[2, 4, 8, 12, 16, 32];
/// Server Browser sizes in Settings > Screen (0.20.0).
const BROWSER_SIZE_CHOICES: &[u8] = &[60, 70, 80, 90, 100];


/// Live diagnostics shown on the About page.
#[derive(Clone, Debug, PartialEq)]
pub struct AboutSnapshot {
    pub load_path: String,
    pub our_menu_detected: bool,
    pub hookhub_owner: String,
    pub player_pos: Option<[f32; 3]>,
}

impl Default for AboutSnapshot {
    fn default() -> Self {
        Self {
            load_path: String::new(),
            our_menu_detected: false,
            hookhub_owner: "Pending".into(),
            player_pos: None,
        }
    }
}

/// High-level session action requested by the user through the MP menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MenuSessionAction {
    StartHosting,
    StopHosting,
    CopyHostLink(String),
    /// Address, and the key the server list shows for it (`None`: typed address, trust on first use).
    Join(String, Option<[u8; 32]>),
    Leave,
    KickPlayer {
        player_id: u16,
        player_name: String,
    },
    /// Send a chat message (already sanitized) to everyone in the session.
    SendChat(String),
    /// Make a private log report for the Vice Link team, with this note (0.20.0).
    SendLogs(String),
    /// Copy a listed server's address or tunnel link (Server Browser, 0.20.0).
    CopyAddress(String),
    /// "Who do you play?": 0 Jason, 1 Lucia, 2 your own character (0.20.0).
    PickStory(u8),
}

/// Side effects requested by [`MpMenuController`] after processing input events.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MenuSideEffects {
    /// Persist updated [`MpConfig`] to `mp.ini`.
    pub save_config: bool,
    /// Profiler toggle changed to `Some(enabled)`.
    pub profiler_changed: Option<bool>,
    /// Empty World toggle changed to `Some(enabled)`.
    pub empty_world_changed: Option<bool>,
    /// Menu closed on this step (caller should arm brief Esc/Backspace release latch).
    pub menu_closed: bool,
    /// Active text input finished/cancelled on this step (arm brief Enter/Esc release latch).
    pub text_edit_ended: bool,
    /// Session or hosting action requested by the user.
    pub session_action: Option<MenuSessionAction>,
    /// Menu key, chat key or controller combo changed (apply them to the input hooks).
    pub keybinds_changed: bool,
    /// Server Browser opened or Refresh pressed: fetch `/v1/servers` on a background thread.
    pub refresh_browser: bool,
    /// Fetch the news (`/news`) too: at most once a minute (0.20.0).
    pub refresh_news: bool,
    /// Account page: sign in, cancel or sign out (0.5.0).
    pub account_action: Option<AccountAction>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccountAction {
    SignIn,
    Cancel,
    SignOut,
}

/// Which key the Settings page is waiting for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BindTarget {
    MenuKey,
    ChatKey,
    /// 1v1: open the aimed player's page, accept / decline an invite (0.7.0).
    InteractKey,
    DuelAcceptKey,
    DuelDeclineKey,
    PhoneKey,
    /// Next seat in the car (0.26.0).
    SeatKey,
}

impl BindTarget {
    const ALL: [BindTarget; 7] = [Self::MenuKey, Self::ChatKey, Self::InteractKey, Self::DuelAcceptKey, Self::DuelDeclineKey, Self::PhoneKey, Self::SeatKey];

    /// Its row on the Settings page.
    fn row(self) -> &'static str {
        match self {
            Self::MenuKey => "settings_menu_key",
            Self::ChatKey => "settings_chat_key",
            Self::InteractKey => "settings_interact_key",
            Self::DuelAcceptKey => "settings_duel_accept_key",
            Self::DuelDeclineKey => "settings_duel_decline_key",
            Self::PhoneKey => "settings_phone_key",
            Self::SeatKey => "settings_seat_key",
        }
    }

    fn slot(self, c: &mut MpConfig) -> &mut u32 {
        match self {
            Self::MenuKey => &mut c.menu_key,
            Self::ChatKey => &mut c.chat_key,
            Self::InteractKey => &mut c.interact_key,
            Self::DuelAcceptKey => &mut c.duel_accept_key,
            Self::DuelDeclineKey => &mut c.duel_decline_key,
            Self::PhoneKey => &mut c.phone_key,
            Self::SeatKey => &mut c.seat_key,
        }
    }
}

/// Controller combos offered in Settings, in display order.
pub const PAD_COMBO_CHOICES: [(PadCombo, &str); 5] = [
    (PadCombo::RbDpadRight, "RB + D-pad Right"),
    (PadCombo::LbDpadRight, "LB + D-pad Right"),
    (PadCombo::RbDpadLeft, "RB + D-pad Left"),
    (PadCombo::LbDpadLeft, "LB + D-pad Left"),
    (PadCombo::None, "Off"),
];

const CONFIRM_DELETE_PROFILE_ID: &str = "confirm_delete_profile";
/// Picker "Try" at most this often (each Try makes a new body).
const TRY_EVERY: std::time::Duration = std::time::Duration::from_millis(2500);

const PRESS_A_KEY: &str = "Press a key (Esc cancels)";

/// Pure-Rust controller owning `UiState`, `PressTimer`, `MpConfig`, and MP menu/HUD rules.
pub struct MpMenuController {
    pub ui: UiState,
    pub timer: PressTimer,
    pub config: MpConfig,
    pub preview_hud: bool,
    about: AboutSnapshot,
    session: SessionSnapshot,
    host: HostStatusSnapshot,
    hud_notice: Option<String>,
    /// [`crate::sync::combat::board_revision`] last shown on the Scoreboard page.
    board_rev: u32,
    host_copy_feedback: Option<String>,
    selected_player_id: Option<u16>,
    /// The player the Player page was last built for: a refresh for the same player keeps the
    /// cursor where it is (the roster refreshes every second).
    player_action_for: Option<u16>,
    /// Chat box opened with the chat key: close the menu again once the message is sent or
    /// cancelled.
    quick_chat: bool,
    /// Log lines from the menu (0.22.1), written by the runtime.
    notes: Vec<String>,
    /// "Move menu" mode (0.9.0): arrows move the menu live; holds the offsets to restore on Esc.
    moving: Option<(i8, i8)>,
    /// Waiting for a key press to rebind the menu or chat key.
    binding: Option<BindTarget>,
    /// Server Browser: the list, its filters and page, pings (0.20.0).
    browser: browser::BrowserState,
    /// Character picker: category shown, character being tried, last Try (rate limit).
    pick_category: usize,
    /// Tools pages (0.19.0): weapon group and car type shown, free-tools state last drawn.
    weap_class: usize,
    car_cat: usize,
    tools_gen: u32,
    pick_trying: Option<crate::profile::Character>,
    last_try: Option<std::time::Instant>,
    /// What the Profile / picker pages last showed (redrawn when this changes).
    char_view: (crate::sync::character::CharacterStatus, (usize, usize)),
    /// The scoreboard key is held (0.5.0).
    scoreboard_held: bool,
    /// When this session connected (status pill clock, 0.14.0).
    connected_since: Option<std::time::Instant>,
    /// Clock second last drawn, so the HUD redraws once a second.
    clock_shown: Option<u32>,
    /// Server-update countdown banner (0.15.0), on the [`crate::input::monotonic_ms`] clock.
    server_notice: Option<vicelink_mp_ui::ServerNotice>,
    /// Last automatic rejoin attempt after an update restart (`monotonic_ms`).
    rejoin_tried_ms: Option<u64>,
    /// Console tabs (0.20.0).
    console: console::ConsoleState,
    /// What the home pages show now (0.20.0).
    home: home::HomeView,
    events: events::EventsView,
}

impl MpMenuController {
    pub fn new(config: MpConfig, about: AboutSnapshot) -> Self {
        config.apply_live_toggles();
        let host = HostStatusSnapshot::idle(config.use_tunnel);
        let mut ui = UiState::new();
        ui.menu = build_mp_menu(&config, false, &about, &host);
        ui.set_hud_visible(true);
        let mut ctrl = Self {
            ui,
            timer: PressTimer::new(),
            config,
            preview_hud: false,
            about,
            session: SessionSnapshot::default(),
            host,
            hud_notice: None,
            board_rev: 0,
            host_copy_feedback: None,
            selected_player_id: None,
            player_action_for: None,
            quick_chat: false,
            notes: Vec::new(),
            moving: None,
            binding: None,
            browser: Default::default(),
            pick_category: 0,
            weap_class: 0,
            car_cat: 0,
            tools_gen: 0,
            pick_trying: None,
            last_try: None,
            char_view: Default::default(),
            scoreboard_held: false,
            connected_since: None,
            clock_shown: None,
            server_notice: None,
            rejoin_tried_ms: None,
            console: console::ConsoleState::default(),
            home: Default::default(),
            events: Default::default(),
        };
        // This version's own news until the feed answers.
        ctrl.ui.menu.news = vicelink_mp_ui::NewsFeed { installed: MP_VERSION.into(), items: crate::news::builtin(), ..Default::default() };
        ctrl.sync_home_pages();
        ctrl.sync_console();
        ctrl.sync_character_pages();
        ctrl.sync_account_page();
        ctrl.refresh_hud();
        ctrl
    }

    /// Returns the formatted version badge (`"Vice Link 0.26.0"`).
    pub fn version_badge() -> String {
        format!("Vice Link {MP_VERSION}{MP_PRERELEASE}")
    }

    /// Returns the formatted Gate 1 Preview HUD top-left string:
    /// `— ms · 1/8 · Host: <player name>`.
    pub fn format_preview_top_left(player_name: &str) -> String {
        format!("\u{2014} ms \u{00B7} 1/8 \u{00B7} Host: {player_name}")
    }

    /// Formats the live connected HUD top-left string:
    /// `46 ms · 3/8 · Host: Tide` (with optional ` · <notice>` suffix while a presence notice is active).
    pub fn format_connected_top_left(
        rtt_ms: Option<u32>,
        players: usize,
        max_players: u8,
        host_name: &str,
        notice: Option<&str>,
    ) -> String {
        let players_u16 = players.min(usize::from(u16::MAX)) as u16;
        let max_u16 = u16::from(max_players.max(1));
        let mut line = match rtt_ms {
            Some(rtt) => Hud::format_status(rtt, players_u16, max_u16, host_name),
            None => format!("\u{2014} ms \u{00B7} {players_u16}/{max_u16} \u{00B7} Host: {host_name}"),
        };
        if let Some(n) = notice
            && !n.is_empty()
        {
            line.push_str(" \u{00B7} ");
            line.push_str(n);
        }
        line
    }

    /// Formats a local player position for the About page (`"pos x, y, z"`).
    pub fn format_player_pos(pos: Option<[f32; 3]>) -> String {
        match pos {
            Some([x, y, z]) => format!("pos {x:.1}, {y:.1}, {z:.1}"),
            None => "pos \u{2014} (waiting)".into(),
        }
    }

    /// Updates live session state, host server status, and optional HUD presence notice.
    pub fn sync_session(
        &mut self,
        session: &SessionSnapshot,
        host: &HostStatusSnapshot,
        hud_notice: Option<&str>,
    ) {
        let session_changed = self.session != *session;
        let host_changed = self.host != *host;
        let notice_changed = self.hud_notice.as_deref() != hud_notice;
        let board_rev = crate::sync::combat::board_revision();
        let board_changed = board_rev != self.board_rev;
        self.board_rev = board_rev;

        let view = (crate::sync::character::status(), crate::characters::check_progress());
        if view != self.char_view {
            self.char_view = view;
            self.sync_character_pages();
        }
        if crate::gate::take_changed() {
            self.sync_gate_page();
        }
        let tools_gen = crate::free_tools::generation();
        if tools_gen != self.tools_gen {
            self.tools_gen = tools_gen;
            self.sync_tools_pages();
        }
        let staff_gen = crate::staff::generation();
        if staff_gen != self.console.staff_gen {
            self.console.staff_gen = staff_gen;
            self.sync_console();
            self.refresh_hud(); // the staff badge
        }
        self.console_tick();
        self.sync_event_pages();

        if !session_changed && !host_changed && !notice_changed && !board_changed {
            self.sync_home_pages(); // co-op, story picks and free tools change on their own
            return;
        }

        let prev_connected = self.session.is_connected();
        let prev_state = self.session.state.clone();
        let players_changed = prev_connected != session.is_connected()
            || self.session.is_hosting != session.is_hosting
            || self.session.local_player_id != session.local_player_id
            || self.session.host_name != session.host_name
            || self.session.rtt_ms != session.rtt_ms
            || self.session.roster != session.roster
            || notice_changed // kill notices change the K/D shown on the Players page
            || board_changed;
        self.session = session.clone();
        if host_changed {
            self.host_copy_feedback = None;
            self.host = host.clone();
        }
        self.hud_notice = hud_notice.map(str::to_owned);

        let now_connected = self.session.is_connected();
        if prev_connected != now_connected {
            if !now_connected {
                self.selected_player_id = None;
            }
            if now_connected {
                self.land_after_connect();
                self.force_picker_if_needed();
            }
            self.sync_browser_page(); // "You are here" follows the session
        }
        // Root cards follow the session; Host Rules only while hosting or before joining anyone
        // (0.19.0), Tools where the server allows them.
        self.sync_home_pages();

        if players_changed {
            self.sync_players_page();
            self.sync_console();
        }

        if host_changed {
            self.sync_host_page();
        }

        if prev_state != self.session.state {
            let status_text = match &self.session.state {
                SessionState::Idle => "Ready".to_owned(),
                SessionState::Connecting { target } => format!("Connecting to {target}..."),
                SessionState::Connected => {
                    let srv = if self.session.server_name.is_empty() {
                        "server"
                    } else {
                        self.session.server_name.as_str()
                    };
                    format!("Connected to {srv}")
                }
                SessionState::Disconnected { reason } => reason.clone(),
            };
            if let SessionState::Disconnected { reason } = &self.session.state {
                let reason = reason.clone();
                self.note_refusal(&reason);
            }
            self.set_label_value("join", "join_status", &status_text);
        }

        self.refresh_hud();
    }

    /// Shows temporary feedback on the Host page after pressing "Copy Link".
    pub fn set_host_copy_feedback(&mut self, msg: impl Into<String>) {
        let text = msg.into();
        self.host_copy_feedback = Some(text.clone());
        self.set_label_value("host", "host_note", &text);
    }

    /// Shows a plain-text error on the Join page status line.
    pub fn set_join_status(&mut self, msg: &str) {
        self.set_label_value("join", "join_status", msg);
    }

    /// Steps held digital input (`PressTimer`) and applies all resulting actions.
    pub fn step_held(&mut self, input: InputState, now_ms: u64) -> MenuSideEffects {
        let was_open = self.ui.menu.is_open();
        let was_typing = self.ui.is_typing_text();
        // While the phone is out (menu shut) its keys are its own: arrows, select, back.
        let phone = crate::phone::apps::is_open() && !self.ui.menu.is_open();
        let events = self.timer.step(input, self.ui.menu.is_open() || phone, now_ms);
        let mut fx = MenuSideEffects::default();
        for ev in events {
            if crate::phone::apps::is_open() && !self.ui.menu.is_open() {
                let opened = matches!(ev, InputEvent::ToggleOpen);
                let pfx = self.handle_event(ev);
                if opened {
                    fx = pfx;
                }
                continue;
            }
            if self.console_key(&ev) {
                continue;
            }
            if let Some(act) = handle_ui_input(&mut self.ui, ev) {
                self.apply_action(act, &mut fx);
            }
        }
        self.finish_quick_chat_if_done(was_typing);
        if was_open && !self.ui.menu.is_open() {
            fx.menu_closed = true;
        }
        if was_typing && !self.ui.is_typing_text() {
            fx.text_edit_ended = true;
        }
        self.refresh_hud();
        fx
    }

    /// The mouse while the menu is open (0.20.0): the pointer moves, hovering picks an item,
    /// left click selects, right click goes back, the wheel scrolls the list or the news.
    /// `dx`/`dy` are raw counts, `downs` the raw-input down flags, `wheel` notches * 120.
    pub fn handle_mouse(&mut self, dx: i32, dy: i32, downs: u32, wheel: i32) -> MenuSideEffects {
        use vicelink_mp_ui::HitTarget;
        const LEFT_DOWN: u32 = 0x0001;
        const RIGHT_DOWN: u32 = 0x0004;
        if !self.ui.menu.is_open() || self.moving.is_some() {
            vicelink_mp_ui::pointer_hide();
            return MenuSideEffects::default();
        }
        let (hits, (mut vw, mut vh)) = vicelink_mp_ui::last_hits();
        if vw == 0 || vh == 0 {
            (vw, vh) = vicelink_mp_ui::last_viewport_size();
        }
        // The Present path moves the pointer each frame too; `moved` covers both.
        let (at, moved) = vicelink_mp_ui::pointer_step(dx, dy, vw, vh);
        let under = vicelink_mp_ui::hit_at(&hits, [at[0] as f32, at[1] as f32]);
        let typing = self.ui.is_typing_text();
        let point_at = |ui: &mut vicelink_mp_ui::UiState, t: HitTarget| match t {
            HitTarget::Item(i) | HitTarget::Option { item: i, .. } | HitTarget::Star(i) => ui.with_menu_mut(|m| {
                if m.confirm_dialog.is_none()
                    && let Some(page) = m.current_page_mut()
                    && page.items.get(i).is_some_and(|it| it.is_selectable())
                {
                    page.selected = i;
                    page.sync_scroll();
                }
            }),
            HitTarget::Confirm(yes) => ui.with_menu_mut(|m| {
                if let Some(d) = m.confirm_dialog.as_mut() {
                    d.selected_confirm = yes;
                }
            }),
            HitTarget::News => {}
        };
        if moved
            && !typing
            && let Some(t) = under
        {
            point_at(&mut self.ui, t);
        }
        if wheel != 0 {
            let notches = (wheel / 120).clamp(-10, 10);
            let notches = if notches == 0 { wheel.signum() } else { notches };
            if self.console_terminal_shown() {
                self.console_scroll(notches * 3);
            } else if under == Some(HitTarget::News) {
                self.ui.with_menu_mut(|m| {
                    let max = m.news.items.len().saturating_sub(1);
                    m.news_scroll = m.news_scroll.saturating_add_signed(-notches as isize).min(max);
                });
            } else if !typing {
                let ev = if notches > 0 { InputEvent::Up } else { InputEvent::Down };
                for _ in 0..notches.unsigned_abs() {
                    let _ = self.handle_event(ev.clone());
                }
            }
        }
        if downs & RIGHT_DOWN != 0 {
            return self.handle_event(InputEvent::Back);
        }
        if downs & LEFT_DOWN != 0
            && let Some(t) = under
            && t != HitTarget::News
        {
            if typing {
                // A click elsewhere ends typing first, as Enter would.
                return self.handle_event(InputEvent::Select);
            }
            match t {
                // A segment picks its option; a star stars, it does not join.
                HitTarget::Option { item, option } => return self.click_option(item, option),
                HitTarget::Star(item) => {
                    let mut fx = MenuSideEffects::default();
                    self.click_star(item, &mut fx);
                    return fx;
                }
                _ => {}
            }
            point_at(&mut self.ui, t);
            return self.handle_event(InputEvent::Select);
        }
        MenuSideEffects::default()
    }

    /// A click on one segment of a choice: that option, as Left/Right would pick it.
    fn click_option(&mut self, item: usize, option: usize) -> MenuSideEffects {
        let mut fx = MenuSideEffects::default();
        let action = self.ui.with_menu_mut(|m| {
            if m.confirm_dialog.is_some() {
                return None;
            }
            let page = m.current_page_mut()?;
            let it = page.items.get_mut(item).filter(|i| i.is_selectable())?;
            let id = it.id.clone();
            let MenuItemKind::Choice { options, selected } = &mut it.kind else { return None };
            let value = options.get(option)?.clone();
            *selected = option;
            page.selected = item;
            Some(UiAction::ChoiceChanged { id, index: option, value })
        });
        if let Some(a) = action {
            self.apply_action(a, &mut fx);
        }
        fx
    }

    /// Applies a single discrete [`InputEvent`] (typing, Ctrl+V paste, cursor keys, tests).
    pub fn handle_event(&mut self, event: InputEvent) -> MenuSideEffects {
        if self.moving.is_some() && self.ui.menu.is_open() {
            return self.move_menu_event(event);
        }
        if let Some((ox, oy)) = self.moving.take() {
            // Menu was closed mid-move: undo it.
            self.config.ui_offset_x = ox;
            self.config.ui_offset_y = oy;
            self.ui.set_menu_placement(self.config.menu_placement());
            self.set_item_label("settings", "settings_ui_move", "Move menu");
        }
        // The phone takes the keys while it is out; the menu key puts it away and opens the menu.
        if crate::phone::apps::is_open() && !self.ui.menu.is_open() {
            if matches!(event, InputEvent::ToggleOpen) {
                crate::phone::apps::close(std::time::Instant::now());
            } else {
                crate::phone::apps::input(&event);
                self.refresh_hud();
                return MenuSideEffects::default();
            }
        }
        if matches!(event, InputEvent::ToggleOpen) && !self.ui.menu.is_open() && self.driving_blocks_menu() {
            return MenuSideEffects::default();
        }
        let was_open = self.ui.menu.is_open();
        let was_typing = self.ui.is_typing_text();
        let is_paste = matches!(event, InputEvent::Paste(_));
        let mut fx = MenuSideEffects::default();
        let action = if self.console_key(&event) || self.browser_key(&event, &mut fx) { None } else { handle_ui_input(&mut self.ui, event) };

        if let Some(act) = action {
            self.apply_action(act, &mut fx);
        }
        if was_typing && self.ui.menu.current_page_id() == "browser" {
            self.live_browser_search();
        }
        self.finish_quick_chat_if_done(was_typing);

        // If the user pasted directly into the highlighted Join address field while not in edit
        // mode, persist `last_server` right away so Ctrl+V alone already updates `mp.ini`.
        if is_paste
            && !was_typing
            && self.ui.menu.is_open()
            && self.ui.menu.current_page_id() == "join"
            && let Some(val) = self.read_text_field("join", "join_address")
        {
            let clean = sanitize_server_address(&val);
            if self.config.last_server != clean {
                self.config.last_server = clean;
                fx.save_config = true;
                self.set_label_value("join", "join_status", "Ready (press Connect to join)");
            }
        }

        if was_open && !self.ui.menu.is_open() {
            fx.menu_closed = true;
        }
        if was_typing && !self.ui.is_typing_text() {
            fx.text_edit_ended = true;
        }
        self.refresh_hud();
        fx
    }

    pub fn connected(&self) -> bool {
        self.session.is_connected()
    }

    /// The phone key: takes the phone out or puts it away (not over the menu, not while driving:
    /// it would take the car's controls away).
    pub fn toggle_phone(&mut self) {
        let now = std::time::Instant::now();
        if self.ui.menu.is_open() || self.ui.is_typing_text() {
            return;
        }
        if !crate::phone::apps::is_open() && crate::input::DRIVING.load(std::sync::atomic::Ordering::Relaxed) {
            crate::toasts::push(crate::toasts::ToastKind::Info, "Stop the car to use the phone", now);
            return;
        }
        if crate::phone::apps::toggle(now) {
            self.refresh_hud();
        }
    }

    /// The menu stays shut while we drive (0.24.0): it would take the car's controls away. Says
    /// why once per press.
    fn driving_blocks_menu(&mut self) -> bool {
        let driving = crate::input::DRIVING.load(std::sync::atomic::Ordering::Relaxed);
        if driving {
            crate::toasts::push(crate::toasts::ToastKind::Info, "Stop the car to open the menu", std::time::Instant::now());
        }
        driving
    }

    /// True while Settings waits for a key press to rebind a key.
    pub fn is_binding(&self) -> bool {
        self.binding.is_some()
    }

    /// True while connected to a session.
    pub fn session_connected(&self) -> bool {
        self.session.is_connected()
    }

    /// Ends a rebind: `Some(vk)` sets the key (swapping with the other key if it already has
    /// it), `None` cancels.
    pub fn finish_binding(&mut self, vk: Option<u32>) -> MenuSideEffects {
        let mut fx = MenuSideEffects::default();
        let Some(target) = self.binding.take() else {
            return fx;
        };
        if let Some(vk) = vk {
            // A key another row already uses: that row takes this one's old key (a swap).
            let old = *target.slot(&mut self.config);
            for t in BindTarget::ALL {
                if t != target && *t.slot(&mut self.config) == vk {
                    *t.slot(&mut self.config) = old;
                }
            }
            *target.slot(&mut self.config) = vk;
            fx.save_config = true;
            fx.keybinds_changed = true;
        }
        self.sync_key_rows();
        self.refresh_hud();
        fx
    }

    fn sync_key_rows(&mut self) {
        for t in BindTarget::ALL {
            let name = vk_display_name(*t.slot(&mut self.config));
            self.set_choice_text("settings", t.row(), &name);
        }
    }

    fn set_choice_text(&mut self, page_id: &str, item_id: &str, text: &str) {
        self.ui.with_menu_mut(|m| {
            if let Some(page) = m.page_mut(page_id)
                && let Some(item) = page.items.iter_mut().find(|i| i.id == item_id)
                && let MenuItemKind::Choice { options, selected } = &mut item.kind
            {
                *options = vec![text.to_owned()];
                *selected = 0;
            }
        });
    }

    /// Log lines the menu left since the last call.
    pub fn take_notes(&mut self) -> Vec<String> {
        std::mem::take(&mut self.notes)
    }

    /// Closes the menu after an action that leaves it (join, teleport, duel invite); the next open
    /// starts on the main menu, not on the page the action was on (0.22.1).
    fn close_to_root(&mut self, why: &str) {
        let from = self.ui.menu.page_stack.join(" > ");
        self.ui.with_menu_mut(|m| {
            m.close_menu();
            m.page_stack = vec!["root".to_owned()];
        });
        self.notes.push(format!("[menu] closed after {why} (was on {from}); next open: main menu"));
    }

    /// A connect went through (0.22.1, test: the menu stayed open on the connect page). Joining:
    /// the menu closes and opens next on the main menu. Hosting: it stays on Your Server (the
    /// link to copy). A missing character opens the picker right after this.
    fn land_after_connect(&mut self) {
        let from = self.ui.menu.page_stack.join(" > ");
        let was_open = self.ui.menu.is_open();
        if self.session.is_hosting {
            self.ui.with_menu_mut(|m| {
                m.page_stack = if m.page("host").is_some() && was_open { vec!["root".to_owned(), "host".to_owned()] } else { vec!["root".to_owned()] };
            });
            self.notes.push(format!("[menu] hosting: menu {} on {}, was on {from}", if was_open { "stays open" } else { "closed" }, self.ui.menu.page_stack.join(" > ")));
        } else {
            self.ui.with_menu_mut(|m| {
                m.close_menu();
                m.page_stack = vec!["root".to_owned()];
            });
            self.notes.push(format!("[menu] connected: menu {} (was on {from}); next open: main menu", if was_open { "closed" } else { "already closed" }));
        }
    }

    /// Opens the menu straight onto the Chat box, ready to type (the chat key). Only while
    /// connected and when the menu is closed; returns whether it opened.
    /// The aimed-at player's page (0.7.0, interact key): Players > that player, menu opened.
    pub fn open_player_page(&mut self, player_id: u16) -> bool {
        if self.ui.menu.is_open() || !self.can_open_player(player_id) {
            return false;
        }
        self.selected_player_id = Some(player_id);
        self.player_action_for = None;
        self.sync_player_action_page();
        self.ui.with_menu_mut(|m| {
            if m.page("players").is_none() || m.page("player_action").is_none() {
                return false;
            }
            m.page_stack = vec!["root".to_owned()];
            let ok = m.push_page("players") && m.push_page("player_action");
            if ok {
                m.open_menu();
            } else {
                m.page_stack = vec!["root".to_owned()];
            }
            ok
        })
    }

    /// The console key (backtick or F1, 0.20.0): the console drops from the top on its command
    /// line. While connected and with the menu closed; the same key closes it again.
    pub fn open_console(&mut self) -> bool {
        if !self.session.is_connected() || (!self.ui.menu.is_open() && self.driving_blocks_menu()) {
            return false;
        }
        if self.ui.menu.is_open() {
            if self.ui.menu.current_page_id() != "console" {
                return false;
            }
            self.ui.with_menu_mut(|m| m.close_menu());
            self.refresh_hud();
            return true;
        }
        self.console_home();
        let opened = self.ui.with_menu_mut(|m| {
            m.page_stack = vec!["root".to_owned()];
            if !m.push_page("console") {
                return false;
            }
            m.open_menu();
            if let Some(page) = m.page_mut("console")
                && let Some(idx) = page.items.iter().position(|i| i.id == "con_cmd")
            {
                page.selected = idx;
                if let MenuItemKind::TextInput(field) = &mut page.items[idx].kind {
                    field.clear();
                    field.begin_edit();
                }
            }
            true
        });
        self.refresh_hud();
        opened
    }

    pub fn open_chat(&mut self) -> bool {
        if !self.session.is_connected() || self.ui.menu.is_open() || self.driving_blocks_menu() {
            return false;
        }
        let opened = self.ui.with_menu_mut(|m| {
            if m.page("chat").is_none() {
                return false;
            }
            m.page_stack = vec!["root".to_owned()];
            if !m.push_page("chat") {
                return false;
            }
            m.open_menu();
            if let Some(page) = m.page_mut("chat")
                && let Some(idx) = page.items.iter().position(|i| i.id == "chat_input")
            {
                page.selected = idx;
                if let MenuItemKind::TextInput(field) = &mut page.items[idx].kind {
                    field.clear();
                    field.begin_edit();
                }
            }
            true
        });
        self.quick_chat = opened;
        self.refresh_hud();
        opened
    }

    /// One key in "Move menu" mode: arrows nudge 1 % per press (held keys repeat), Enter keeps the
    /// spot, Esc puts it back.
    fn move_menu_event(&mut self, event: InputEvent) -> MenuSideEffects {
        let mut fx = MenuSideEffects::default();
        let (dx, dy) = match event {
            InputEvent::Left => (-1, 0),
            InputEvent::Right => (1, 0),
            InputEvent::Up => (0, -1),
            InputEvent::Down => (0, 1),
            InputEvent::Select | InputEvent::Back | InputEvent::ToggleOpen => {
                let (ox, oy) = self.moving.take().unwrap_or_default();
                if matches!(event, InputEvent::Select) {
                    fx.save_config = true; // the saved mp.ini line is the record of where it went
                } else {
                    self.config.ui_offset_x = ox;
                    self.config.ui_offset_y = oy;
                    self.ui.set_menu_placement(self.config.menu_placement());
                }
                self.set_item_label("settings", "settings_ui_move", "Move menu");
                return fx;
            }
            _ => return fx,
        };
        let clamp = |v: i8, d: i8| v.saturating_add(d).clamp(vicelink_mp_ui::MIN_OFFSET_PCT, vicelink_mp_ui::MAX_OFFSET_PCT);
        self.config.ui_offset_x = clamp(self.config.ui_offset_x, dx);
        self.config.ui_offset_y = clamp(self.config.ui_offset_y, dy);
        self.ui.set_menu_placement(self.config.menu_placement());
        fx
    }

    /// After a quick-chat message is sent or cancelled, close the menu and go back to root.
    fn finish_quick_chat_if_done(&mut self, was_typing: bool) {
        if !self.quick_chat {
            return;
        }
        let still_in_chat = self.ui.menu.is_open()
            && self.ui.menu.current_page_id() == "chat"
            && (self.ui.is_typing_text() || !was_typing);
        if still_in_chat {
            return;
        }
        self.quick_chat = false;
        self.ui.with_menu_mut(|m| {
            m.close_menu();
            m.page_stack = vec!["root".to_owned()];
        });
    }

    /// Updates the About page fields only when values change (avoids unnecessary UI rebuilds).
    pub fn update_about(&mut self, snapshot: AboutSnapshot) {
        if self.about == snapshot {
            return;
        }
        self.about = snapshot;
        if self.ui.menu.is_open() {
            self.sync_about_labels();
        }
    }

    /// Recomputes corner HUD text:
    /// - While connected: always shows top-left `<rtt> ms · <n>/<max> · Host: <host>` (plus any
    ///   short presence notice) and bottom-right `MP 1.0.1`.
    /// - While disconnected: preserves Gate 1 rules (Preview HUD toggle, bottom-right version
    ///   while menu is open and `show_hud` is on, 0 quads when closed and Preview HUD is off).
    /// Shows the scoreboard while `held` (the key is down, the menu closed, connected).
    pub fn set_scoreboard_held(&mut self, held: bool) {
        if self.scoreboard_held != held {
            self.scoreboard_held = held;
            self.refresh_hud();
        }
    }

    /// Rows for the held scoreboard: everyone in the roster, most kills first.
    fn build_scoreboard(&self) -> vicelink_mp_ui::Scoreboard {
        let board = crate::sync::combat::board();
        let mut rows: Vec<vicelink_mp_ui::ScoreRow> = self
            .session
            .roster
            .iter()
            .map(|p| {
                let sc = board.get(&p.id).copied().unwrap_or_default();
                let is_local = p.id == self.session.local_player_id;
                vicelink_mp_ui::ScoreRow {
                    name: p.name.clone(),
                    kills: sc.kills,
                    deaths: sc.deaths,
                    ping_ms: if is_local { self.session.rtt_ms } else { (p.ping_ms > 0).then_some(u32::from(p.ping_ms)) },
                    is_local,
                    is_host: !self.session.host_name.is_empty() && p.name == self.session.host_name,
                }
            })
            .collect();
        rows.sort_by(|a, b| b.kills.cmp(&a.kills).then(a.deaths.cmp(&b.deaths)).then(a.name.cmp(&b.name)));
        let server = if self.session.server_name.is_empty() { "Players".to_owned() } else { self.session.server_name.clone() };
        vicelink_mp_ui::Scoreboard {
            title: format!("{server}   {}/{}", self.session.roster.len(), self.session.max_players),
            rows,
        }
    }

    /// Who talks right now (you first), for the mid-right voice list (0.9.0).
    fn voice_rows(&self, now: std::time::Instant) -> Vec<vicelink_mp_ui::VoiceRow> {
        use vicelink_mp_ui::VoiceRow;
        let mut v = Vec::new();
        if crate::voice::talking() {
            v.push(VoiceRow { name: self.session.local_player_name.clone(), me: true });
        }
        for id in crate::voice::speaking(now) {
            if let Some(p) = self.session.roster.iter().find(|p| p.id == id) {
                v.push(VoiceRow { name: p.name.clone(), me: false });
            }
        }
        v
    }

    /// Seconds in the current session (the status pill's clock).
    fn session_secs(&self) -> Option<u32> {
        self.connected_since.map(|t| t.elapsed().as_secs().min(u64::from(u32::MAX)) as u32)
    }

    /// Redraws the HUD when the status pill's clock moves to the next second, or when the
    /// server-update banner changes (bar, seconds, phase).
    pub fn hud_clock_tick(&mut self) {
        if let Some((secs, reason)) = crate::toasts::take_update_notice() {
            if secs == 0 {
                self.clear_server_notice();
            } else {
                let (title, reason) = notice_title(&reason);
                self.show_server_notice(title, reason, secs);
            }
        }
        // Back on the server after the restart (or a shutdown's count is over): the banner's job is done.
        let now = crate::input::monotonic_ms();
        if self.server_notice.as_ref().is_some_and(|n| {
            n.phase(now) != Some(vicelink_mp_ui::NoticePhase::Countdown) && (self.session.is_connected() || n.title == SHUTDOWN_TITLE)
        }) {
            self.rejoin_tried_ms = None;
            self.clear_server_notice();
        }
        if self.session.is_connected() && self.session_secs() != self.clock_shown {
            self.refresh_hud();
        } else if let Some(n) = &self.server_notice {
            let view = n.view(crate::input::monotonic_ms());
            if view.is_none() {
                self.server_notice = None;
            }
            if view != self.ui.hud.notice {
                self.refresh_hud();
            }
        }
    }

    /// Shows the server-update banner: `title`, `reason`, and a countdown of `secs` seconds,
    /// then "Restarting…", "Reconnecting…", and it goes away by itself. The server event that
    /// calls this is wired separately.
    pub fn show_server_notice(&mut self, title: &str, reason: &str, secs: u32) {
        let now = crate::input::monotonic_ms();
        let ends = now + u64::from(secs) * 1000;
        // Each server mark re-syncs the count; within 1.5 s keep the running banner (its bar).
        if let Some(n) = &self.server_notice
            && n.phase(now) == Some(vicelink_mp_ui::NoticePhase::Countdown)
            && n.reason == reason
            && n.ends_at_ms.abs_diff(ends) < 1500
        {
            return;
        }
        self.server_notice = Some(vicelink_mp_ui::ServerNotice::starting(title, reason, now, secs));
        self.refresh_hud();
    }

    /// After an update restart, while the banner says "Restarting…"/"Reconnecting…": the server
    /// to rejoin every 5 s (a joined player only; a host's own server is not restarting).
    pub fn take_rejoin(&mut self, hosting: bool) -> Option<String> {
        let now = crate::input::monotonic_ms();
        let waiting = self.server_notice.as_ref().and_then(|n| n.phase(now)).is_some_and(|p| p != vicelink_mp_ui::NoticePhase::Countdown);
        if hosting || !waiting || self.session.is_connected() || self.session.is_connecting() || self.config.last_server.is_empty() {
            return None;
        }
        if self.rejoin_tried_ms.is_some_and(|t| now.saturating_sub(t) < 5000) {
            return None;
        }
        self.rejoin_tried_ms = Some(now);
        Some(self.config.last_server.clone())
    }

    /// Removes the server-update banner (update cancelled, back online, or shut down).
    pub fn clear_server_notice(&mut self) {
        if self.server_notice.take().is_some() {
            self.refresh_hud();
        }
    }

    /// The status pill (0.14.0) for the current session state, if any.
    fn status_pill(&mut self) -> Option<StatusPill> {
        use crate::session::SessionState;
        if !self.session.is_connected() {
            self.connected_since = None;
            self.clock_shown = None;
        }
        match &self.session.state {
            SessionState::Connected => {
                let since = *self.connected_since.get_or_insert_with(std::time::Instant::now);
                let secs = since.elapsed().as_secs().min(u64::from(u32::MAX)) as u32;
                self.clock_shown = Some(secs);
                let title = if !self.session.server_name.is_empty() {
                    self.session.server_name.clone()
                } else if self.session.is_hosting || self.session.host_name.is_empty() {
                    format!("{}'s server", self.config.player_name)
                } else {
                    format!("{}'s server", self.session.host_name)
                };
                let players = self.session.player_count.min(usize::from(u16::MAX)) as u16;
                Some(StatusPill {
                    state: PillState::Live,
                    title,
                    players: Some((players, u16::from(self.session.max_players.max(1)))),
                    hosting: Some(self.session.is_hosting),
                    elapsed_s: Some(secs),
                    // The staff badge (Invisible, new reports) goes under the pill with any notice.
                    event: match (self.hud_notice.clone().filter(|n| !n.is_empty()), crate::staff::badge()) {
                        (Some(n), Some(b)) => Some(format!("{b} \u{00B7} {n}")),
                        (n, b) => b.or(n),
                    },
                })
            }
            SessionState::Connecting { target } => Some(StatusPill {
                state: PillState::Connecting,
                title: format!("Connecting to {target}\u{2026}"),
                ..StatusPill::default()
            }),
            _ => self.hud_notice.clone().filter(|s| !s.is_empty()).map(|title| StatusPill {
                state: PillState::Ended,
                title,
                ..StatusPill::default()
            }),
        }
    }

    pub fn refresh_hud(&mut self) {
        let status = self.status_pill();
        let notice_ms = crate::input::monotonic_ms();
        if self.server_notice.as_ref().is_some_and(|n| n.view(notice_ms).is_none()) {
            self.server_notice = None;
        }
        let notice = self.server_notice.clone();
        let notice = notice.as_ref();
        if self.session.is_connected() {
            let host_display = if self.session.host_name.is_empty() {
                self.config.player_name.as_str()
            } else {
                self.session.host_name.as_str()
            };
            let top_left = Self::format_connected_top_left(
                self.session.rtt_ms,
                self.session.player_count,
                self.session.max_players,
                host_display,
                self.hud_notice.as_deref(),
            );
            // Command replies show while the console (or a player page from it) is open.
            let chat_open = self.ui.menu.is_open() && matches!(self.ui.menu.current_page_id(), "chat" | "console" | "con_player");
            // The console's band shows every line itself, on every tab: no chat box under it.
            let chat = if self.console_band_shown() { Vec::new() } else { crate::chat::visible_lines(std::time::Instant::now(), chat_open) };
            let now = std::time::Instant::now();
            // In a Team Deathmatch the held key shows the team board instead (0.25.0).
            let board = (self.scoreboard_held && !crate::tdm::playing()).then(|| self.build_scoreboard());
            let (accept, decline) = (
                crate::config::vk_display_name(self.config.duel_accept_key),
                crate::config::vk_display_name(self.config.duel_decline_key),
            );
            let duel = crate::duel::hud(now, &self.session.local_player_name, (&accept, &decline));
            let race = crate::race::hud(now, (&accept, &decline), &|id| {
                self.session.roster.iter().find(|p| p.id == id).map_or_else(|| format!("Player {id}"), |p| p.name.clone())
            });
            let tdm = crate::tdm::hud(now, (&accept, &decline), self.scoreboard_held, &|id| {
                if id == self.session.local_player_id {
                    return self.session.local_player_name.clone();
                }
                self.session.roster.iter().find(|p| p.id == id).map_or_else(|| format!("Player {id}"), |p| p.name.clone())
            });
            // Countdowns, kills, the last minute, checkpoints, borders and results are heard (0.25.0).
            let big = tdm.as_ref().and_then(|h| h.common.big.as_ref()).or_else(|| race.as_ref().and_then(|h| h.big.as_ref())).or_else(|| duel.as_ref().and_then(|h| h.big.as_ref()));
            let callout = tdm.as_ref().and_then(|h| h.callout.as_ref());
            crate::sound::hud_changed(crate::sound::HudSounds {
                big: big.map(|b| b.text.clone()).unwrap_or_default(),
                callout: callout.map(|c| c.0.clone()).unwrap_or_default(),
                callout_phase: callout.map_or(0, |c| c.2),
                progress: race.as_ref().and_then(|h| h.panel.as_ref()).map(|p| p.progress.clone()).unwrap_or_default(),
                outside_s: tdm.as_ref().and_then(|h| h.outside_ms).map(|ms| ms / 1000),
            });
            // "[G]  Name" while the crosshair is on someone (not mid-duel, not in the menu).
            let prompt = (self.config.interact_key != 0 && !self.ui.menu.is_open() && !crate::phone::apps::is_open() && crate::duel::opponent().is_none())
                .then(crate::sync::markers::aimed_player)
                .flatten()
                .and_then(|id| self.session.roster.iter().find(|p| p.id == id))
                .map(|p| format!("{}\t{}", crate::config::vk_display_name(self.config.interact_key), p.name));
            let hud = Hud::new(top_left, Self::version_badge())
                .with_chat(chat)
                .with_ping(self.session.rtt_ms)
                .with_overlays(crate::toasts::visible(now), crate::toasts::card(now), board)
                .with_people(self.voice_rows(now), crate::toasts::player_banner(now))
                .with_duel(duel, prompt)
                .with_race(race)
                .with_tdm(tdm)
                .with_announcement(crate::toasts::announcement(now))
                .with_phone(crate::phone::apps::view(
                    now,
                    &crate::phone::apps::PhoneKeys { phone: crate::config::vk_display_name(self.config.phone_key), select: "Enter".into(), back: "Esc".into() },
                ));
            let hud = hud.with_server_notice(notice, notice_ms);
            self.ui.set_hud(match status {
                Some(s) => hud.with_status(s),
                None => hud,
            });
        } else if let Some(s) = status {
            let top = self.hud_notice.clone().unwrap_or_default();
            self.ui.set_hud(Hud::new(top, Self::version_badge()).with_status(s).with_server_notice(notice, notice_ms));
        } else if notice.is_some() {
            // Dropped by the restart: the banner keeps saying "Reconnecting…".
            self.ui.set_hud(Hud::new("", Self::version_badge()).with_server_notice(notice, notice_ms));
        } else if self.preview_hud {
            let hud = Hud::new(
                Self::format_preview_top_left(&self.config.player_name),
                Self::version_badge(),
            );
            self.ui.set_hud(hud);
        } else if self.ui.menu.is_open() && self.config.show_hud {
            let hud = Hud::new("", Self::version_badge());
            self.ui.set_hud(hud);
        } else {
            self.ui.clear_hud();
        }
    }

    fn apply_action(&mut self, action: UiAction, fx: &mut MenuSideEffects) {
        // The join gate first: while the server holds us nothing else takes the input.
        if self.gate_action(&action, fx)
            || self.tools_action(&action)
            || self.console_action(&action, fx)
            || self.browser_action(&action, fx)
            || self.events_action(&action, fx)
            || self.home_action(&action, fx)
            || self.saves_action(&action)
        {
            return;
        }
        match action {
            UiAction::Opened => {
                self.sync_about_labels();
                self.sync_host_page();
                if self.ui.menu.current_page_id() == "browser" {
                    self.begin_browser_refresh(fx);
                }
            }
            UiAction::Closed => {
                fx.menu_closed = true;
                // No character yet: the picker comes back (the player can still Leave from the menu).
                if self.session.is_connected() && crate::profile::is_loaded() && !crate::profile::has_character() {
                    self.force_picker_if_needed();
                    fx.menu_closed = false;
                } else if crate::profile::is_previewing() {
                    // 0.13.0: closing the menu keeps the character being tried (only Cancel undoes it).
                    self.keep_tried_character();
                }
            }
            UiAction::PageChanged(page_id) => {
                if page_id == "profile" || page_id == "character" {
                    if page_id == "profile" && crate::profile::is_previewing() {
                        self.keep_tried_character();
                    }
                    self.sync_character_pages();
                }
                if page_id == "about" {
                    self.sync_about_labels();
                } else if page_id == "console" {
                    self.sync_console();
                } else if page_id == "host" {
                    self.sync_host_page();
                } else if page_id == "friends" {
                    self.sync_friends_page();
                } else if page_id == "saves" {
                    self.sync_saves_page();
                } else if page_id == "sessions" {
                    self.sync_sessions_page();
                } else if page_id == "players" {
                    self.selected_player_id = None;
                } else if page_id == "player_action" {
                    let target_id = self
                        .ui
                        .menu
                        .page("players")
                        .and_then(MenuPage::selected_item)
                        .and_then(|item| parse_player_item_id(&item.id));
                    if let Some(pid) = target_id
                        && self.can_open_player(pid)
                    {
                        self.selected_player_id = Some(pid);
                        self.player_action_for = None;
                        self.sync_player_action_page();
                    } else {
                        self.selected_player_id = None;
                        self.ui.with_menu_mut(|m| {
                            if m.current_page_id() == "player_action" {
                                m.pop_page();
                            }
                        });
                    }
                }
            }
            UiAction::Triggered(id) if id == "settings_ui_move" => {
                self.moving = Some((self.config.ui_offset_x, self.config.ui_offset_y));
                self.set_item_label("settings", "settings_ui_move", "Moving: arrows, Enter keeps, Esc undoes");
            }
            UiAction::Triggered(id) if id == "chat_quick_send" => {
                let i = self
                    .ui
                    .menu
                    .page("chat")
                    .and_then(|p| p.items.iter().find(|i| i.id == "chat_quick"))
                    .and_then(|i| match &i.kind {
                        MenuItemKind::Choice { selected, .. } => Some(*selected),
                        _ => None,
                    })
                    .unwrap_or(0);
                if let Some(text) = QUICK_MESSAGES.get(i).and_then(|m| crate::chat::sanitize_message(m))
                    && self.session.is_connected()
                {
                    fx.session_action = Some(MenuSessionAction::SendChat(text));
                }
            }
            UiAction::Triggered(id) if id.starts_with("pick_m_") => {
                let cat = crate::characters::categories().get(self.pick_category).copied().unwrap_or("");
                let shown = crate::characters::shown_in(cat, false);
                if let Some(e) = id["pick_m_".len()..].parse::<usize>().ok().and_then(|i| shown.get(i)) {
                    let worn = crate::sync::character::status().body_model == e.key;
                    if worn && self.pick_trying.as_ref().is_some_and(|c| c.model == e.key) {
                        // Second Enter on the person you are wearing: keep them.
                        self.keep_tried_character();
                    } else {
                        self.try_character(crate::profile::Character { model: e.key, outfit: 0, name: crate::characters::pretty(e.name) });
                    }
                }
            }
            UiAction::Triggered(id) if id.starts_with("prof_slot_") => {
                let saved = crate::profile::current().saved;
                if let Some(c) = id["prof_slot_".len()..].parse::<usize>().ok().and_then(|i| saved.get(i)).cloned() {
                    let _ = crate::profile::choose(c);
                    self.sync_character_pages();
                }
            }
            UiAction::Triggered(id) if id == "pick_confirm" => self.keep_tried_character(),
            UiAction::Triggered(id) if id == "pick_cancel" => {
                crate::profile::cancel_preview();
                self.pick_trying = None;
                if crate::profile::has_character() || !self.session.is_connected() {
                    self.ui.with_menu_mut(|m| {
                        if m.current_page_id() == "character" {
                            m.pop_page();
                        }
                    });
                }
                self.sync_character_pages();
            }
            UiAction::Triggered(id) if id == "prof_choose" => {
                self.ui.with_menu_mut(|m| {
                    m.push_page("character");
                });
                self.sync_character_pages();
            }
            UiAction::Triggered(id) if id == "prof_story" => {
                let _ = crate::profile::play_story();
                self.pick_trying = None;
                self.sync_character_pages();
            }
            UiAction::Triggered(id) if id == "prof_delete" => {
                self.ui.with_menu_mut(|m| {
                    m.show_confirm(
                        ConfirmDialog::new(
                            CONFIRM_DELETE_PROFILE_ID,
                            "Delete My Profile",
                            "Your character, its look and saved characters are deleted from this PC. You choose again on the next connect.",
                        )
                        .with_labels("Delete", "Keep"),
                    );
                });
            }
            UiAction::ChoiceChanged { id, index, .. } if id == "pick_cat" => {
                self.pick_category = index;
                self.sync_character_pages();
            }
            UiAction::ChoiceChanged { id, index, .. } if id == "prof_look" => {
                let st = crate::sync::character::status();
                if let Some(mut c) = crate::profile::current().character {
                    let outfit = if index == 0 { 0 } else { st.looks.get(index - 1).copied().unwrap_or(0) };
                    if c.outfit != outfit {
                        c.outfit = outfit;
                        let _ = crate::profile::choose(c);
                    }
                }
            }
            UiAction::Triggered(id) if id.starts_with("friend_rm_") => {
                if let Ok(i) = id["friend_rm_".len()..].parse::<usize>()
                    && i < self.config.friends.len()
                {
                    self.config.friends.remove(i);
                    crate::friends::set_friends(self.config.friends.clone());
                    fx.save_config = true;
                    self.sync_friends_page();
                    self.sync_players_page();
                }
            }
            UiAction::Triggered(id) => match id.as_str() {
                "about_sendlogs" => fx.session_action = Some(MenuSessionAction::SendLogs(String::new())),
                "account_sign_in" => fx.account_action = Some(AccountAction::SignIn),
                "account_cancel" => fx.account_action = Some(AccountAction::Cancel),
                "account_sign_out" => fx.account_action = Some(AccountAction::SignOut),
                "browser_refresh" => {
                    self.begin_browser_refresh(fx);
                }
                "join_connect" => {
                    // Typed but not confirmed with Enter still counts.
                    if let Some(pw) = self.read_text_field("join", "join_password") {
                        let clean = crate::config::sanitize_password(&pw);
                        if clean != self.config.join_password {
                            self.config.join_password = clean;
                            fx.save_config = true;
                        }
                    }
                    let raw = self
                        .read_text_field("join", "join_address")
                        .unwrap_or_default();
                    let _ = self.request_join_address(&raw, None, fx);
                }
                "host_next_weather" => crate::sync::world_env::request_next_weather(),
                "host_start" => {
                    self.host_copy_feedback = None;
                    fx.session_action = Some(MenuSessionAction::StartHosting);
                }
                "host_stop" => {
                    self.host_copy_feedback = None;
                    fx.session_action = Some(MenuSessionAction::StopHosting);
                }
                "host_copy_link" => {
                    if let Some(link) = self.host.share_link.clone() {
                        fx.session_action = Some(MenuSessionAction::CopyHostLink(link));
                    } else {
                        self.set_host_copy_feedback("No share link ready yet");
                    }
                }
                "leave" => {
                    fx.session_action = Some(MenuSessionAction::Leave);
                }
                "player_friend" => {
                    if let Some(pid) = self.selected_player_id
                        && let Some(fid) = crate::friends::player_id_of(pid)
                        && let Some(player) = self.session.roster.iter().find(|p| p.id == pid)
                    {
                        let name = player.name.clone();
                        if let Some(i) = self.config.friends.iter().position(|f| f.id == Some(fid)) {
                            self.config.friends.remove(i);
                        } else {
                            crate::friends::upsert(
                                &mut self.config.friends,
                                crate::friends::Friend { name, tag: crate::friends::tag_of(fid), id: Some(fid) },
                            );
                        }
                        crate::friends::set_friends(self.config.friends.clone());
                        fx.save_config = true;
                        self.sync_players_page();
                        self.sync_friends_page();
                    }
                }
                "player_teleport" => {
                    if let Some(target_id) = self.selected_player_id
                        && self.can_open_player(target_id)
                    {
                        // The server answers (off / ask / on); the reply shows as a toast or chat line.
                        fx.session_action = Some(MenuSessionAction::SendChat(format!("/tp #{target_id}")));
                        self.close_to_root("a teleport request");
                        fx.menu_closed = true;
                    }
                }
                "player_duel" => {
                    if let Some(target_id) = self.selected_player_id
                        && self.can_open_player(target_id)
                    {
                        match crate::duel::challenge(target_id, crate::profile::has_character()) {
                            Ok(cmd) => {
                                // The server answers (invite sent / refused) as a chat line.
                                fx.session_action = Some(MenuSessionAction::SendChat(cmd));
                                self.close_to_root("a duel invite");
                                fx.menu_closed = true;
                            }
                            Err(why) => {
                                crate::toasts::push(crate::toasts::ToastKind::Warn, why, std::time::Instant::now());
                                self.refresh_hud();
                            }
                        }
                    }
                }
                "player_kick" => {
                    if let Some(target_id) = self.selected_player_id
                        && self.can_kick_player(target_id)
                        && let Some(player) =
                            self.session.roster.iter().find(|p| p.id == target_id)
                    {
                        fx.session_action = Some(MenuSessionAction::KickPlayer {
                            player_id: target_id,
                            player_name: player.name.clone(),
                        });
                        self.selected_player_id = None;
                        self.ui.with_menu_mut(|m| {
                            if m.current_page_id() == "player_action" {
                                m.pop_page();
                            }
                        });
                    }
                }
                _ => {}
            },
            UiAction::TextSubmitted { id, value } if id == "friends_add" => {
                let msg = match crate::friends::parse_code(&value) {
                    Some((name, tag)) => {
                        // A player here now with that code: save them with their id and real name.
                        let online = self.session.roster.iter().find_map(|p| {
                            let id = crate::friends::player_id_of(p.id)?;
                            (crate::friends::tag_of(id) == tag && p.name.eq_ignore_ascii_case(&name)).then(|| (p.name.clone(), id))
                        });
                        let code = match &online {
                            Some((n, id)) => crate::friends::code_of(n, *id),
                            None => format!("{name}#{tag:04}"),
                        };
                        let friend = match online {
                            Some((n, id)) => crate::friends::Friend { name: n, tag, id: Some(id) },
                            None => crate::friends::Friend { name, tag, id: None },
                        };
                        let known = friend.id.is_some();
                        let added = crate::friends::upsert(&mut self.config.friends, friend);
                        crate::friends::set_friends(self.config.friends.clone());
                        fx.save_config = true;
                        match (added, known) {
                            (false, _) => format!("{code} is already a friend"),
                            (true, true) => format!("Added {code} (online now)"),
                            (true, false) => format!("Saved {code}: confirmed when you meet them"),
                        }
                    }
                    None => "Use the form Name#1234".to_owned(),
                };
                self.sync_friends_page();
                self.set_text_field("friends", "friends_add", "");
                self.set_label_value("friends", "friends_status", &msg);
            }
            UiAction::TextSubmitted { id, value } => match id.as_str() {
                "settings_password" => {
                    let clean = crate::config::sanitize_password(&value);
                    self.set_text_field("host_settings", "settings_password", &clean);
                    self.config.server_password = clean;
                    fx.save_config = true;
                }
                "join_password" => {
                    let clean = crate::config::sanitize_password(&value);
                    self.set_text_field("join", "join_password", &clean);
                    self.config.join_password = clean;
                    fx.save_config = true;
                }
                "join_address" => {
                    let clean = sanitize_server_address(&value);
                    self.set_text_field("join", "join_address", &clean);
                    self.config.last_server = clean.clone();
                    fx.save_config = true;
                    let msg = if clean.is_empty() {
                        "Cleared saved address"
                    } else {
                        "Ready (press Connect to join)"
                    };
                    self.set_label_value("join", "join_status", msg);
                }
                "settings_name" => {
                    let clean = sanitize_player_name(&value);
                    self.set_text_field("settings", "settings_name", &clean);
                    if self.config.player_name != clean {
                        self.config.player_name = clean;
                        fx.save_config = true;
                    }
                }
                "chat_input" => {
                    match crate::chat::local_command(&value) {
                        Some(Ok(cmd)) => self.run_local_command(cmd, fx),
                        Some(Err(usage)) => crate::chat::push_line("Console", &usage, std::time::Instant::now()),
                        None => {
                            if let Some(text) = crate::chat::sanitize_message(&value)
                                && self.session.is_connected()
                            {
                                fx.session_action = Some(MenuSessionAction::SendChat(text));
                            }
                        }
                    }
                    self.set_text_field("chat", "chat_input", "");
                }
                "settings_port" => {
                    if let Ok(port) = value.trim().parse::<u16>()
                        && port != 0
                    {
                        if self.config.server_port != port {
                            self.config.server_port = port;
                            fx.save_config = true;
                        }
                        self.set_text_field("host_settings", "settings_port", &port.to_string());
                    } else {
                        // Revert invalid port input to current valid value.
                        let cur = self.config.server_port.to_string();
                        self.set_text_field("host_settings", "settings_port", &cur);
                    }
                }
                _ => {}
            },
            UiAction::ToggleChanged { id, value } => match id.as_str() {
                "settings_public" => {
                    if value && !self.config.use_tunnel {
                        // Revert toggle until the user explicitly confirms the privacy warning.
                        self.set_toggle_value("host_settings", "settings_public", false);
                        self.ui.with_menu_mut(|m| {
                            m.show_confirm(
                                ConfirmDialog::new(
                                    CONFIRM_PUBLIC_NO_TUNNEL_ID,
                                    "Public Server Warning",
                                    PUBLIC_NO_TUNNEL_MESSAGE,
                                )
                                .with_labels("Turn On Public", "Cancel"),
                            );
                        });
                    } else {
                        self.config.public = value;
                        fx.save_config = true;
                    }
                }
                "settings_tunnel" => {
                    self.config.use_tunnel = value;
                    fx.save_config = true;
                    if !self.host.active {
                        self.host = HostStatusSnapshot::idle(value);
                        self.sync_host_page();
                    }
                }
                "settings_preview_hud" => {
                    self.preview_hud = value;
                }
                "settings_profiler" => {
                    self.config.profile = value;
                    fx.save_config = true;
                    fx.profiler_changed = Some(value);
                }
                "settings_voice_toggle" => {
                    self.config.voice_toggle = value;
                    fx.save_config = true;
                }
                "settings_voice" => {
                    self.config.voice = value;
                    crate::voice::set_enabled(value);
                    fx.save_config = true;
                }
                "settings_light_world" => {
                    self.config.light_world = value;
                    crate::config::set_live_light_world(value);
                    fx.save_config = true;
                }
                "settings_empty_world" => {
                    self.config.empty_world = value;
                    set_live_empty_world(value);
                    fx.save_config = true;
                    fx.empty_world_changed = Some(value);
                }
                "host_freeze_time" => crate::sync::world_env::request_freeze_time(value),
                "host_coop" => {
                    self.config.coop = value;
                    fx.save_config = true;
                }
                "settings_pvp" => {
                    self.config.pvp = value;
                    crate::sync::combat::set_host_pvp_setting(value);
                    fx.save_config = true;
                }
                "settings_npc_sync" => {
                    self.config.npc_sync = value;
                    fx.save_config = true;
                }
                "settings_free_tools" => {
                    self.config.free_tools = value;
                    fx.save_config = true;
                }
                "settings_mod_sounds" => {
                    self.config.mod_sounds = value;
                    crate::sound::set_enabled(value);
                    if value {
                        let _ = crate::sound::play(crate::sound::Cue::Go);
                    }
                    fx.save_config = true;
                }
                "settings_nameplates" => {
                    self.config.nameplates = value;
                    crate::sync::markers::set_nameplates_enabled(value);
                    fx.save_config = true;
                }
                "settings_player_blips" => {
                    self.config.player_blips = value;
                    crate::sync::markers::set_player_blips_enabled(value);
                    fx.save_config = true;
                }
                _ => {}
            },
            UiAction::ChoiceChanged { id, .. } if BindTarget::ALL.iter().any(|t| t.row() == id) => {
                let target = BindTarget::ALL.into_iter().find(|t| t.row() == id).unwrap_or(BindTarget::MenuKey);
                self.binding = Some(target);
                self.set_choice_text("settings", target.row(), PRESS_A_KEY);
            }
            UiAction::ChoiceChanged { id, index, .. } if id == "host_time" => {
                if let Some(&(h, m)) = HOST_TIME_CHOICES.get(index).and_then(|c| c.as_ref()) {
                    crate::sync::world_env::request_host_time(h, m);
                }
            }
            UiAction::ChoiceChanged { id, index, .. } if matches!(id.as_str(), "duel_first_to" | "duel_minutes" | "duel_arena" | "duel_weapons") => {
                let c = &mut self.config;
                let changed = match id.as_str() {
                    "duel_first_to" => DUEL_KILL_CHOICES.get(index).is_some_and(|&k| std::mem::replace(&mut c.duel_first_to, k) != k),
                    "duel_minutes" => DUEL_MINUTE_CHOICES.get(index).is_some_and(|&m| std::mem::replace(&mut c.duel_minutes, m) != m),
                    "duel_weapons" => index <= 1 && std::mem::replace(&mut c.duel_own_weapons, index == 0) != (index == 0),
                    _ => DUEL_ARENA_CHOICES.get(index).is_some_and(|&a| std::mem::replace(&mut c.duel_arena_m, a) != a),
                };
                if changed {
                    fx.save_config = true;
                    // Hosting now: the server takes the new rules for the next duel.
                    if self.session.is_hosting && self.session_connected() {
                        let c = &self.config;
                        fx.session_action = Some(MenuSessionAction::SendChat(format!(
                            "/duelrules {} {} {} {}",
                            c.duel_first_to,
                            c.duel_minutes,
                            c.duel_arena_m,
                            if c.duel_own_weapons { "own" } else { "set" }
                        )));
                    }
                }
            }
            UiAction::ChoiceChanged { id, index, .. } if id == "settings_invite_sound" => {
                if let Ok(n) = u8::try_from(index)
                    && usize::from(n) <= crate::sound::GAME_SOUNDS.len()
                {
                    self.config.invite_sound = n;
                    crate::sound::set_invite_choice(n);
                    let _ = crate::sound::play_choice(n);
                    fx.save_config = true;
                }
            }
            UiAction::ChoiceChanged { id, index, .. } if id == "settings_language" => {
                let on = index == 1;
                if self.config.arabic != on {
                    self.config.arabic = on;
                    vicelink_mp_ui::i18n::set_arabic(on);
                    fx.save_config = true;
                }
            }
            UiAction::ChoiceChanged { id, index, .. } if id == "settings_pad_combo" => {
                if let Some(&(combo, _)) = PAD_COMBO_CHOICES.get(index)
                    && self.config.pad_combo != combo
                {
                    self.config.pad_combo = combo;
                    fx.save_config = true;
                    fx.keybinds_changed = true;
                }
            }
            UiAction::ChoiceChanged { id, index, .. } => {
                if id == "settings_ui_anchor"
                    && let Some(&anchor) = MenuAnchor::ALL.get(index)
                    && self.config.ui_anchor != anchor
                {
                    self.config.ui_anchor = anchor;
                    let placement = self.config.menu_placement();
                    self.ui.set_menu_placement(placement);
                    fx.save_config = true;
                } else if id == "settings_browser_anchor"
                    && let Some(&anchor) = MenuAnchor::ALL.get(index)
                    && self.config.browser_anchor != anchor
                {
                    self.config.browser_anchor = anchor;
                    self.ui.with_menu_mut(|m| m.browser_anchor = anchor);
                    fx.save_config = true;
                } else if id == "settings_browser_size"
                    && let Some(&n) = BROWSER_SIZE_CHOICES.get(index)
                    && self.config.browser_size != n
                {
                    self.config.browser_size = n;
                    self.ui.with_menu_mut(|m| m.browser_size_pct = n);
                    fx.save_config = true;
                } else if id == "settings_max_players"
                    && let Some(&n) = MAX_PLAYERS_CHOICES.get(index)
                    && self.config.max_players != n
                {
                    self.config.max_players = n;
                    fx.save_config = true;
                }
            }
            UiAction::Confirmed(id) if id == CONFIRM_DELETE_PROFILE_ID => {
                let _ = crate::profile::delete();
                self.pick_trying = None;
                self.sync_character_pages();
                self.force_picker_if_needed();
            }
            UiAction::Confirmed(id) => {
                if id == CONFIRM_PUBLIC_NO_TUNNEL_ID {
                    self.config.public = true;
                    self.set_toggle_value("host_settings", "settings_public", true);
                    fx.save_config = true;
                }
            }
            UiAction::Cancelled(id) => {
                if id == CONFIRM_PUBLIC_NO_TUNNEL_ID {
                    self.config.public = false;
                    self.set_toggle_value("host_settings", "settings_public", false);
                }
            }
            // Server rows open their page (`browser_action`).
            UiAction::ServerSelected(_) | UiAction::ServerCopy(_) => {}
        }
    }

    fn request_join_address(
        &mut self,
        raw: &str,
        listed_key: Option<[u8; 32]>,
        fx: &mut MenuSideEffects,
    ) -> Result<(), String> {
        let clean = sanitize_server_address(raw);
        match parse_join_target(&clean) {
            Ok(target) => {
                if self.config.last_server != clean {
                    self.config.last_server = clean.clone();
                    self.set_text_field("join", "join_address", &clean);
                    fx.save_config = true;
                }
                self.set_label_value(
                    "join",
                    "join_status",
                    &format!("Connecting to {}...", target.display()),
                );
                fx.session_action = Some(MenuSessionAction::Join(clean, listed_key));
                Ok(())
            }
            Err(err) => {
                self.set_label_value("join", "join_status", &err);
                Err(err)
            }
        }
    }


    /// Another player in the session (opens the Player page: friend actions, Kick for the host).
    fn can_open_player(&self, player_id: u16) -> bool {
        self.session.is_connected()
            && player_id != 0
            && player_id != self.session.local_player_id
            && self.session.roster.iter().any(|p| p.id == player_id)
    }

    fn can_kick_player(&self, player_id: u16) -> bool {
        self.session.is_connected()
            && self.session.is_hosting
            && player_id != 0
            && player_id != self.session.local_player_id
            && self.session.roster.iter().any(|p| p.id == player_id)
    }

    /// The phone apps came or went (0.25.0): the pages that leave things to them change.
    pub fn sync_phone_pages(&mut self) {
        self.sync_players_page();
        self.sync_home_pages();
        self.sync_tools_pages();
    }

    fn sync_players_page(&mut self) {
        let mut items: Vec<MenuItem> = if !self.session.is_connected() || self.session.roster.is_empty()
        {
            vec![MenuItem::label("players_empty", "No players in session", "")]
        } else {
            self.session
                .roster
                .iter()
                .map(|p| {
                    let is_self = p.id == self.session.local_player_id;
                    let is_host = is_host_player(&self.session, p);
                    let mut base_label = p.name.clone();
                    if crate::friends::is_friend_player(p.id) {
                        base_label.insert_str(0, "* ");
                    }
                    if !is_self {
                        base_label.push_str(&format_player_score(p.id));
                    }
                    let ping = format_player_ping(&self.session, p).unwrap_or_default();
                    let id = player_item_id(p.id);
                    // Everyone can open another player (friends); only the host sees Kick there.
                    let item = if is_self { MenuItem::label(id, base_label, ping) } else { MenuItem::submenu(id, base_label, "player_action").with_value(ping) };
                    // Tags beside the name (0.24.0), apart from the name a player chose.
                    match player_tag(is_self, is_host) {
                        Some((tag, level)) => item.with_chip(tag, level),
                        None => item,
                    }
                })
                .collect()
        };
        // While Vice Link's apps are in the game's phone (0.25.0) the others are there; the host
        // keeps them here for Kick.
        if crate::phone::apps::live() && !self.session.is_hosting {
            items.retain(|i| !(i.id.starts_with("player_") && i.is_selectable()));
            items.push(MenuItem::label("players_in_phone", "Everyone else", "In your phone: Players"));
        }
        // The console and the scoreboard live here since the 0.20.0 home cards: on top, so a
        // long player list never hides them (the cursor still starts on the first player).
        if self.session.is_connected() {
            use vicelink_mp_ui::icons::ui;
            items.splice(
                0..0,
                [
                    MenuItem::submenu("chat", format!("{}Chat", ic(ui::BRIEF)), "chat").with_detail("Chat with everyone"),
                    MenuItem::submenu("scoreboard", format!("{}Scoreboard", ic(ui::PROGRESS)), "scoreboard").with_detail("Kills and deaths"),
                    MenuItem::submenu("console", format!("{}Console", ic(ui::SETTINGS)), "console").with_detail("Commands, players, server"),
                ],
            );
        }

        self.ui.with_menu_mut(|m| {
            if let Some(page) = m.page_mut("players") {
                let prev_selected_id = page.selected_item().map(|i| i.id.clone());
                page.items = items;
                if reselect(page, prev_selected_id.as_deref()) {
                    // The same row stays selected.
                } else if let Some(idx) = page.items.iter().position(|i| i.id.starts_with("player_") && i.is_selectable()) {
                    page.selected = idx;
                } else {
                    page.select_first_selectable();
                }
                page.sync_scroll();
            }
        });

        self.sync_player_action_page();
        self.sync_scoreboard_page();
    }

    /// Rebuilds the Account page from [`crate::account::status`].
    pub fn sync_account_page(&mut self) {
        let st = crate::account::status();
        let mut items = vec![MenuItem::label(
            "account_status",
            "Fluxer",
            match (&st.name, st.busy) {
                (Some(n), _) => format!("Signed in as {n}"),
                (None, true) => "Signing in...".to_owned(),
                (None, false) => "Not signed in".to_owned(),
            },
        )];
        if !st.line.is_empty() {
            items.push(MenuItem::label("account_line", "", &st.line));
        }
        items.push(match (&st.name, st.busy) {
            (Some(_), _) => MenuItem::action("account_sign_out", "Sign Out"),
            (None, true) => MenuItem::action("account_cancel", "Cancel Sign-in"),
            (None, false) => MenuItem::action("account_sign_in", "Sign in with Fluxer"),
        });
        let (pvp, duels) = crate::stats::lines(&crate::stats::current());
        items.push(MenuItem::label("account_stats_pvp", "Your PvP", pvp));
        items.push(MenuItem::label("account_stats_duel", "Your 1v1s", duels));
        items.push(MenuItem::label("account_why", "You Get", "Verified name on servers · stats kept online"));
        items.push(MenuItem::label(
            "account_note",
            "",
            "Optional · opens your browser · your password stays with Fluxer",
        ));
        use vicelink_mp_ui::icons::ui;
        let items = sectioned(
            items,
            &[
                (
                    ui::SHIELD,
                    "Fluxer",
                    &[("account_status", if st.name.is_some() { ui::CHECK } else { ui::PERSON }), ("account_line", ui::ARROW), ("account_sign_in", ui::ARROW), ("account_cancel", ui::CROSS), ("account_sign_out", ui::QUIT)],
                ),
                (ui::PROGRESS, "Your Stats", &[("account_stats_pvp", ui::HEALTH), ("account_stats_duel", ui::RACING)]),
                (ui::HELP, "Why Sign In", &[("account_why", ui::STAR), ("account_note", ui::LOCK)]),
            ],
        );
        self.ui.with_menu_mut(|m| {
            if let Some(page) = m.page_mut("account") {
                page.items = items;
                page.selected = page.selected.min(page.items.len().saturating_sub(1));
                if !page.items.get(page.selected).is_some_and(MenuItem::is_selectable) {
                    page.select_first_selectable();
                }
                page.sync_scroll();
            }
        });
    }

    fn sync_friends_page(&mut self) {
        let my_code = crate::friends::code_of(&self.config.player_name, self.config.friend_key);
        let mut items = vec![
            MenuItem::label("friends_my_code", "Your Code", my_code),
            MenuItem::text_input(
                "friends_add",
                "Add by Code",
                TextInputField::new("Name#1234, then Enter", 40),
            ),
            MenuItem::label("friends_status", "Status", ""),
        ];
        if self.config.friends.is_empty() {
            items.push(MenuItem::label("friends_empty", "No friends yet", ""));
        }
        for (i, f) in self.config.friends.iter().enumerate() {
            let seen = if f.id.is_some() { "" } else { " (not seen yet)" };
            items.push(MenuItem::action(format!("friend_rm_{i}"), format!("* {}{seen}  -  press to remove", f.code())));
        }
        self.ui.with_menu_mut(|m| {
            if let Some(page) = m.page_mut("friends") {
                let sel = page.selected;
                page.items = items;
                page.selected = sel.min(page.items.len().saturating_sub(1));
                if !page.items.get(page.selected).is_some_and(MenuItem::is_selectable) {
                    page.select_first_selectable();
                }
                page.sync_scroll();
            }
        });
    }

    fn sync_scoreboard_page(&mut self) {
        let board = crate::sync::combat::board();
        let mut rows: Vec<(String, crate::sync::combat::Score)> = self
            .session
            .roster
            .iter()
            .map(|p| {
                let you = p.id == self.session.local_player_id;
                let name = if you { format!("{} (you)", p.name) } else { p.name.clone() };
                (name, board.get(&p.id).copied().unwrap_or_default())
            })
            .collect();
        rows.sort_by(|a, b| b.1.kills.cmp(&a.1.kills).then(a.1.deaths.cmp(&b.1.deaths)).then(a.0.cmp(&b.0)));
        let items: Vec<MenuItem> = if rows.is_empty() {
            vec![MenuItem::label("scoreboard_empty", "No players in session", "")]
        } else {
            rows.into_iter()
                .enumerate()
                .map(|(i, (name, sc))| {
                    MenuItem::label(
                        format!("scoreboard_{i}"),
                        format!("{}. {name}", i + 1),
                        format!("K {}  D {}", sc.kills, sc.deaths),
                    )
                })
                .collect()
        };
        self.ui.with_menu_mut(|m| {
            if let Some(page) = m.page_mut("scoreboard") {
                page.items = items;
                page.sync_scroll();
            }
        });
    }

    fn sync_player_action_page(&mut self) {
        let target = self.selected_player_id.and_then(|pid| {
            if self.can_open_player(pid) {
                self.session.roster.iter().find(|p| p.id == pid).cloned()
            } else {
                None
            }
        });

        match target {
            Some(player) => {
                let title = player.name.clone();
                let same_player = self.player_action_for == Some(player.id);
                self.player_action_for = Some(player.id);
                let mut items = Vec::with_capacity(2);
                if let Some(ping) = format_player_ping(&self.session, &player) {
                    items.push(MenuItem::label("player_action_ping", "Ping", ping));
                }
                if crate::friends::player_id_of(player.id).is_some() {
                    let label = if crate::friends::is_friend_player(player.id) { "Remove Friend" } else { "Add Friend" };
                    items.push(MenuItem::action("player_friend", label));
                }
                if self.can_kick_player(player.id) {
                    items.push(MenuItem::action("player_kick", "Kick"));
                }
                if crate::chat::server_commands() {
                    items.push(MenuItem::action("player_teleport", "Teleport to Player"));
                }
                if crate::duel::available() {
                    let label = if crate::duel::opponent() == Some(player.id) { "In a 1v1 with you" } else { "Challenge to 1v1" };
                    items.push(MenuItem::action("player_duel", label));
                }
                self.ui.with_menu_mut(|m| {
                    if let Some(page) = m.page_mut("player_action") {
                        page.title = title;
                        // Same player: keep the cursor on its item (Teleport, 1v1 ...); 0.20.0
                        // put it back on the first row at every roster refresh.
                        let prev = same_player.then(|| page.selected_item().map(|i| i.id.clone())).flatten();
                        page.items = items;
                        if !reselect(page, prev.as_deref()) {
                            page.select_first_selectable();
                        }
                        page.sync_scroll();
                    }
                });
            }
            None => {
                self.selected_player_id = None;
                self.player_action_for = None;
                self.ui.with_menu_mut(|m| {
                    if m.current_page_id() == "player_action" {
                        m.pop_page();
                    }
                    if let Some(page) = m.page_mut("player_action") {
                        page.title = "Player".into();
                        page.items =
                            vec![MenuItem::label("player_action_empty", "No player selected", "")];
                        page.select_first_selectable();
                    }
                });
            }
        }
    }

    fn sync_host_page(&mut self) {
        let active = self.host.active;
        let can_copy = active && self.host.share_link.is_some();
        let status = self.host.status_line.clone();
        let note = self
            .host_copy_feedback
            .clone()
            .unwrap_or_else(|| self.host.note_line.clone());
        let browser_line = active.then(|| self.host.browser_line.clone()).flatten();

        self.ui.with_menu_mut(|m| {
            if let Some(page) = m.page_mut("host") {
                for item in &mut page.items {
                    match item.id.as_str() {
                        "host_start" | "host_coop" => item.enabled = !active,
                        "host_copy_link" => item.enabled = can_copy,
                        "host_stop" => item.enabled = active,
                        "host_status" => {
                            if let MenuItemKind::Label { value } = &mut item.kind {
                                *value = status.clone();
                            }
                        }
                        "host_note" => {
                            if let MenuItemKind::Label { value } = &mut item.kind {
                                *value = note.clone();
                            }
                        }
                        _ => {}
                    }
                }
                match browser_line {
                    Some(line) => {
                        if let Some(item) = page.items.iter_mut().find(|i| i.id == "host_browser") {
                            if let MenuItemKind::Label { value } = &mut item.kind {
                                *value = line;
                            }
                        } else {
                            page.items
                                .push(MenuItem::label("host_browser", "Browser", line));
                        }
                    }
                    None => {
                        page.items.retain(|i| i.id != "host_browser");
                    }
                }
                if !page
                    .items
                    .get(page.selected)
                    .is_some_and(MenuItem::is_selectable)
                {
                    page.select_first_selectable();
                }
            }
        });
    }

    fn sync_about_labels(&mut self) {
        self.set_label_value("about", "about_version", &Self::version_badge());
    }

    fn read_text_field(&self, page_id: &str, item_id: &str) -> Option<String> {
        let page = self.ui.menu.page(page_id)?;
        let item = page.items.iter().find(|i| i.id == item_id)?;
        match &item.kind {
            MenuItemKind::TextInput(f) => Some(f.value.clone()),
            _ => None,
        }
    }

    fn set_text_field(&mut self, page_id: &str, item_id: &str, val: &str) {
        self.ui.with_menu_mut(|m| {
            if let Some(page) = m.page_mut(page_id)
                && let Some(item) = page.items.iter_mut().find(|i| i.id == item_id)
                && let MenuItemKind::TextInput(f) = &mut item.kind
            {
                f.value = val.to_string();
                f.cursor = f.char_len();
            }
        });
    }

    fn set_toggle_value(&mut self, page_id: &str, item_id: &str, new_val: bool) {
        self.ui.with_menu_mut(|m| {
            if let Some(page) = m.page_mut(page_id)
                && let Some(item) = page.items.iter_mut().find(|i| i.id == item_id)
                && let MenuItemKind::Toggle { value, .. } = &mut item.kind
            {
                *value = new_val;
            }
        });
    }

    /// Connected without a character: open the menu on the picker (Jason/Lucia aren't allowed).
    fn force_picker_if_needed(&mut self) {
        // Co-op: Jason and Lucia may be played (the server gives each to one player).
        if !self.session.is_connected() || !crate::profile::is_loaded() || crate::profile::has_character() || crate::coop::active() {
            return;
        }
        self.ui.with_menu_mut(|m| {
            m.open_menu();
            if m.current_page_id() != "character" {
                m.push_page("character");
            }
        });
        self.sync_character_pages();
    }

    /// Keep the character being tried on, and leave the picker.
    fn keep_tried_character(&mut self) {
        if let Some(c) = self.pick_trying.take() {
            let _ = crate::profile::choose(c);
            self.ui.with_menu_mut(|m| {
                if m.current_page_id() == "character" {
                    m.pop_page();
                }
            });
            self.sync_character_pages();
        } else {
            // A preview with nothing to keep: back to the saved character, never stuck half-way.
            crate::profile::cancel_preview();
        }
    }

    /// Picker "Try": wear `c` for a moment (at most once per [`TRY_EVERY`]).
    fn try_character(&mut self, c: crate::profile::Character) {
        let now = std::time::Instant::now();
        if self.last_try.is_some_and(|t| now.duration_since(t) < TRY_EVERY) {
            self.set_label_value("character", "pick_info", "One moment...");
            return;
        }
        self.last_try = Some(now);
        crate::profile::preview(&c);
        self.pick_trying = Some(c);
        self.sync_character_pages();
    }

    fn sync_character_pages(&mut self) {
        let prof = crate::profile::current();
        let st = crate::sync::character::status();
        let connected = self.session.is_connected();
        let state = if st.state.is_empty() { "Not in a session".to_owned() } else { st.state.clone() };

        // Profile page.
        let mut items = vec![
            MenuItem::label(
                "prof_character",
                "Character",
                prof.character.as_ref().map_or_else(|| "None chosen yet".to_owned(), |c| c.name.clone()),
            ),
            MenuItem::label("prof_state", "Status", &state),
            MenuItem::action("prof_choose", "Choose Character..."),
        ];
        if let Some(c) = &prof.character {
            let wearing = st.body_model == c.model && !st.looks.is_empty();
            let mut opts = vec!["Default".to_owned()];
            if wearing {
                opts.extend((1..=st.looks.len()).map(|i| format!("Look {i} of {}", st.looks.len())));
            }
            let sel = if c.outfit == 0 { 0 } else { st.looks.iter().position(|&o| o == c.outfit).map_or(0, |i| i + 1) };
            items.push(MenuItem::choice("prof_look", "Look", opts, sel).with_enabled(wearing));
        }
        for (i, c) in prof.saved.iter().enumerate() {
            let now = prof.character.as_ref() == Some(c);
            items.push(MenuItem::action(format!("prof_slot_{i}"), format!("Saved: {}{}", c.name, if now { "  (current)" } else { "" })).with_enabled(!now));
        }
        if crate::coop::active() && prof.character.is_some() {
            items.push(MenuItem::action("prof_story", "Play My Story Character (Jason or Lucia)"));
        }
        items.push(MenuItem::action("prof_delete", "Delete My Profile"));

        // Picker page.
        let cats = crate::characters::categories();
        self.pick_category = self.pick_category.min(cats.len().saturating_sub(1));
        let cat = cats.get(self.pick_category).copied().unwrap_or("");
        let shown = crate::characters::shown_in(cat, false);
        let (asked, _) = crate::characters::check_progress();
        let info = match &self.pick_trying {
            Some(c) if st.body_model == c.model => format!("Wearing {}: press Enter again to keep", c.name),
            Some(c) => format!("Trying {}: {state}", c.name),
            None if !connected => "Join a session to try characters on".to_owned(),
            None if prof.character.is_none() => "Pick someone (Jason and Lucia stay in story mode)".to_owned(),
            None => "Pick someone to try them on".to_owned(),
        };
        let trying = self.pick_trying.as_ref().map(|c| (c.model, st.body_model == c.model));
        let mut pick = vec![
            MenuItem::choice("pick_cat", "Category", cats.iter().map(|c| (*c).to_owned()).collect(), self.pick_category),
            MenuItem::label("pick_info", "", info),
            MenuItem::action("pick_confirm", format!("{}Keep This Character", ic(vicelink_mp_ui::icons::ui::CHECK))).with_enabled(self.pick_trying.is_some()),
            MenuItem::action("pick_cancel", format!("{}{}", ic(vicelink_mp_ui::icons::ui::CROSS), if prof.character.is_none() && connected { "Stop Trying" } else { "Cancel" })),
        ];
        if shown.is_empty() {
            let why = if asked == 0 { "Checking models with the game..." } else { "None in this game" };
            pick.push(MenuItem::label("pick_none", why, ""));
        }
        for (i, e) in shown.iter().enumerate() {
            let mark = if self.pick_trying.as_ref().is_some_and(|c| c.model == e.key) { ic(vicelink_mp_ui::icons::ui::ARROW) } else { String::new() };
            pick.push(MenuItem::action(format!("pick_m_{i}"), format!("{mark}{}", crate::characters::pretty(e.name))).with_enabled(connected));
        }

        self.ui.with_menu_mut(|m| {
            if let Some(page) = m.page_mut("character") {
                page.enter_hint = Some(match &trying {
                    Some((model, true)) if *model != 0 => "Try on \u{00B7} again to keep".to_owned(),
                    _ => "Try on".to_owned(),
                });
            }
            for (id, new_items) in [("profile", items), ("character", pick)] {
                if let Some(page) = m.page_mut(id) {
                    let sel = page.selected;
                    page.items = new_items;
                    page.selected = sel.min(page.items.len().saturating_sub(1));
                    if !page.items.get(page.selected).is_some_and(MenuItem::is_selectable) {
                        page.select_first_selectable();
                    }
                    page.sync_scroll();
                }
            }
        });
    }

    fn set_item_label(&mut self, page_id: &str, item_id: &str, label: &str) {
        self.ui.with_menu_mut(|m| {
            if let Some(item) = m.page_mut(page_id).and_then(|p| p.items.iter_mut().find(|i| i.id == item_id)) {
                item.label = label.to_owned();
            }
        });
    }

    fn set_label_value(&mut self, page_id: &str, item_id: &str, new_val: &str) {
        self.ui.with_menu_mut(|m| {
            if let Some(page) = m.page_mut(page_id)
                && let Some(item) = page.items.iter_mut().find(|i| i.id == item_id)
                && let MenuItemKind::Label { value } = &mut item.kind
            {
                *value = new_val.to_string();
            }
        });
    }
}

fn browser_server_item_id(index: usize) -> String {
    format!("browser_server_{index}")
}

fn parse_browser_server_item_id(item_id: &str) -> Option<usize> {
    item_id.strip_prefix("browser_server_")?.parse::<usize>().ok()
}

/// After a page's items were rebuilt: selects the item `prev_id` again (when it is still there and
/// selectable). Returns whether it did.
fn reselect(page: &mut MenuPage, prev_id: Option<&str>) -> bool {
    let Some(idx) = prev_id.and_then(|id| page.items.iter().position(|i| i.id == id && i.is_selectable())) else {
        return false;
    };
    page.selected = idx;
    true
}

fn player_item_id(player_id: u16) -> String {
    format!("player_{player_id}")
}

fn parse_player_item_id(item_id: &str) -> Option<u16> {
    item_id.strip_prefix("player_")?.parse::<u16>().ok()
}

fn is_host_player(session: &SessionSnapshot, player: &RosterPlayer) -> bool {
    if session.is_hosting {
        player.id == session.local_player_id
    } else {
        !session.host_name.is_empty() && player.name.eq_ignore_ascii_case(&session.host_name)
    }
}

/// `" · K 2 / D 1"` while PvP is on or once there is any score with this player, else empty.
fn format_player_score(player_id: u16) -> String {
    let s = crate::sync::combat::score_for(player_id);
    if crate::sync::combat::session_pvp() || s.kills > 0 || s.deaths > 0 {
        format!(" \u{00B7} K {} / D {}", s.kills, s.deaths)
    } else {
        String::new()
    }
}

fn format_player_ping(session: &SessionSnapshot, player: &RosterPlayer) -> Option<String> {
    if player.id == session.local_player_id
        && let Some(rtt) = session.rtt_ms
    {
        return Some(format!("{rtt} ms"));
    }
    (player.ping_ms > 0).then(|| format!("{} ms", player.ping_ms))
}

/// The tag beside a player's name: "you" (rose), "host" (blue), both when it is us hosting.
fn player_tag(is_self: bool, is_host: bool) -> Option<(&'static str, u8)> {
    match (is_self, is_host) {
        (true, true) => Some(("you, host", 3)),
        (true, false) => Some(("you", 3)),
        (false, true) => Some(("host", 4)),
        (false, false) => None,
    }
}

/// 1v1 rules offered in "1v1 Duel Settings" (host).
const DUEL_KILL_CHOICES: [u8; 8] = [3, 5, 10, 15, 20, 25, 30, 50];
const DUEL_MINUTE_CHOICES: [u16; 10] = [0, 5, 10, 15, 20, 30, 45, 60, 90, 120];
const DUEL_ARENA_CHOICES: [u16; 6] = [40, 60, 80, 100, 150, 200];

/// Index of `v` in `list`, or of the closest value (a hand-edited mp.ini may hold any number).
/// Puts `items` into titled sections: a header row (icon + title) then each listed id, with its
/// icon in front of its label. Ids not listed keep their order at the end; unknown ids are skipped.
fn sectioned(mut items: Vec<MenuItem>, sections: &[(u8, &str, &[(&str, u8)])]) -> Vec<MenuItem> {
    let mut out = Vec::with_capacity(items.len() + sections.len());
    for (icon, title, rows) in sections {
        let start = out.len();
        for (id, row_icon) in *rows {
            if let Some(pos) = items.iter().position(|i| i.id == *id) {
                let mut item = items.remove(pos);
                item.label = format!("{}{}", ic(*row_icon), item.label.trim_start());
                out.push(item);
            }
        }
        if out.len() > start {
            out.insert(start, MenuItem::label(format!("sec_{}", title.to_lowercase().replace(' ', "_")), format!("{}{title}", ic(*icon)), ""));
        }
    }
    out.extend(items);
    out
}

/// The text character that draws UI icon `key` (see `vicelink_mp_ui::icons::ui`).
fn ic(key: u8) -> String {
    vicelink_mp_ui::icons::icon_char(key).to_string()
}

fn closest_index<T: Copy + Into<i32>>(list: &[T], v: T) -> usize {
    let v: i32 = v.into();
    (0..list.len()).min_by_key(|&i| (list[i].into() - v).abs()).unwrap_or(0)
}

fn duel_minutes_label(m: u16) -> String {
    if m == 0 { "No limit".to_owned() } else { format!("{m} min") }
}

fn max_players_choice_index(max_players: u8) -> usize {
    MAX_PLAYERS_CHOICES
        .iter()
        .position(|&v| v == max_players)
        .unwrap_or(2) // default index 2 => 8 players
}

/// One-press chat lines on the Chat page.
const QUICK_MESSAGES: [&str; 8] = [
    "Come here!",
    "Follow me",
    "Wait for me",
    "On my way",
    "Watch out!",
    "Need a ride",
    "Ready?",
    "GG",
];

/// Host Settings time presets (`None` = leave the clock alone).
const HOST_TIME_CHOICES: [Option<(u8, u8)>; 9] = [
    None,
    Some((6, 0)),
    Some((9, 0)),
    Some((12, 0)),
    Some((15, 0)),
    Some((18, 0)),
    Some((21, 0)),
    Some((0, 0)),
    Some((3, 0)),
];

fn build_mp_menu(
    config: &MpConfig,
    preview_hud: bool,
    about: &AboutSnapshot,
    host_status: &HostStatusSnapshot,
) -> Menu {
    use vicelink_mp_ui::icons::ui;
    // Rows are filled by `sync_browser_page` (toolbar first) once the page opens.
    let browser = MenuPage::new("browser", "Server Browser", vec![MenuItem::label("browser_status", "Loading", "")])
        .with_max_visible_rows(8)
        .with_split();

    let mut host_items = vec![
        MenuItem::action("host_start", "Start Hosting").with_enabled(!host_status.active),
        MenuItem::toggle("host_coop", "Co-op (story world, Jason and Lucia)", config.coop).with_enabled(!host_status.active),
        MenuItem::action("host_copy_link", "Copy Link")
            .with_enabled(host_status.active && host_status.share_link.is_some()),
        MenuItem::action("host_stop", "Stop Hosting").with_enabled(host_status.active),
        MenuItem::submenu("host_rules", "Host Rules", "host_settings").with_detail("PvP, duels, world"),
        MenuItem::label("host_status", "Status", &host_status.status_line),
        MenuItem::label("host_note", "Network", &host_status.note_line),
    ];
    if host_status.active
        && let Some(ref line) = host_status.browser_line
    {
        host_items.push(MenuItem::label("host_browser", "Browser", line));
    }
    let host = MenuPage::new("host", "Host", host_items).with_wide(true);

    let join = MenuPage::new(
        "join",
        "Join by Link or Address",
        vec![
            MenuItem::text_input(
                "join_address",
                "Link or Address",
                TextInputField::new("Paste link or IP:port (Ctrl+V)", 128)
                    .with_value(&config.last_server),
            ),
            MenuItem::text_input(
                "join_password",
                "Password",
                TextInputField::new("Only if the server has one", vicelink_mp_proto::MAX_PASSWORD_BYTES)
                    .with_value(&config.join_password),
            ),
            MenuItem::action("join_connect", "Connect"),
            MenuItem::label("join_status", "Status", "Ready"),
        ],
    )
    .with_wide(true);

    let players = MenuPage::new(
        "players",
        "Players",
        vec![MenuItem::label("players_empty", "No players in session", "")],
    )
    .with_max_visible_rows(12)
    .with_wide(true);

    let friends = MenuPage::new(
        "friends",
        "Friends",
        vec![MenuItem::label("friends_my_code", "Your Code", crate::friends::code_of(&config.player_name, config.friend_key))],
    )
    .with_max_visible_rows(12)
    .with_wide(true);

    let scoreboard = MenuPage::new(
        "scoreboard",
        "Scoreboard (PvP)",
        vec![MenuItem::label("scoreboard_empty", "No players in session", "")],
    )
    .with_max_visible_rows(12)
    .with_wide(true);

    let mut chat_items = vec![MenuItem::text_input(
        "chat_input",
        "Message",
        TextInputField::new("Type a message, Enter to send", crate::chat::MAX_CHAT_INPUT_CHARS),
    )];
    // 0.9.0: two rows instead of one per message — pick with Left/Right, send with Enter.
    chat_items.push(MenuItem::choice(
        "chat_quick",
        "Quick message",
        QUICK_MESSAGES.iter().map(|m| (*m).to_owned()).collect(),
        0,
    ));
    chat_items.push(MenuItem::action("chat_quick_send", "Send quick message"));
    // Chat only; the console is its own page from 0.20.0 (`console.rs` fills it).
    let chat = MenuPage::new("chat", "Chat", chat_items)
    .with_wide(true)
    .with_max_visible_rows(12);
    let console_page = MenuPage::new("console", "Console", vec![MenuItem::label("con_wait", "Loading", "")])
        .with_wide(true)
        .with_drop_down(true)
        .with_max_visible_rows(12);

    let player_action = MenuPage::new(
        "player_action",
        "Player",
        vec![MenuItem::label("player_action_empty", "No player selected", "")],
    )
    .with_wide(true);

    let max_player_labels: Vec<String> = MAX_PLAYERS_CHOICES.iter().map(u8::to_string).collect();
    let settings = MenuPage::new(
        "settings",
        "Settings",
        vec![
            MenuItem::text_input(
                "settings_name",
                "Player Name",
                TextInputField::new("Enter player name", 32).with_value(&config.player_name),
            ),
            MenuItem::toggle("settings_preview_hud", "Preview HUD", preview_hud),
            MenuItem::toggle("settings_profiler", "Profiler", config.profile),
            MenuItem::choice(
                "settings_ui_anchor",
                "Menu Position",
                MenuAnchor::ALL
                    .iter()
                    .map(|a| a.display_name().to_owned())
                    .collect(),
                MenuAnchor::ALL
                    .iter()
                    .position(|&a| a == config.ui_anchor)
                    .unwrap_or(4),
            ),
            MenuItem::action("settings_ui_move", "Move menu").with_detail("Arrows move it, Enter keeps, Esc undoes"),
            MenuItem::choice(
                "settings_browser_anchor",
                "Server Browser Position",
                MenuAnchor::ALL.iter().map(|a| a.display_name().to_owned()).collect(),
                MenuAnchor::ALL.iter().position(|&a| a == config.browser_anchor).unwrap_or(4),
            ),
            MenuItem::choice(
                "settings_browser_size",
                "Server Browser Size",
                BROWSER_SIZE_CHOICES.iter().map(|n| format!("{n}%")).collect(),
                BROWSER_SIZE_CHOICES.iter().position(|&n| n == config.browser_size).unwrap_or(3),
            ),
            MenuItem::toggle("settings_nameplates", "Nameplates", config.nameplates),
            MenuItem::toggle("settings_player_blips", "Player Blips", config.player_blips),
            // Each language names itself, so it is found in either.
            MenuItem::choice("settings_language", "Language", vec!["English".to_owned(), "\u{0627}\u{0644}\u{0639}\u{0631}\u{0628}\u{064A}\u{0629}".to_owned()], usize::from(config.arabic)),
            MenuItem::choice(
                "settings_menu_key",
                "Menu Key",
                vec![vk_display_name(config.menu_key)],
                0,
            ),
            MenuItem::choice(
                "settings_chat_key",
                "Chat Key",
                vec![vk_display_name(config.chat_key)],
                0,
            ),
            MenuItem::choice(
                "settings_interact_key",
                "Player Key (aim + press: their page)",
                vec![vk_display_name(config.interact_key)],
                0,
            ),
            MenuItem::choice(
                "settings_duel_accept_key",
                "Accept 1v1 Key",
                vec![vk_display_name(config.duel_accept_key)],
                0,
            ),
            MenuItem::choice(
                "settings_duel_decline_key",
                "Decline 1v1 Key",
                vec![vk_display_name(config.duel_decline_key)],
                0,
            ),
            MenuItem::choice("settings_invite_sound", "1v1 Invite Sound (plays when picked)", crate::sound::choice_labels(), usize::from(config.invite_sound)),
            MenuItem::toggle("settings_mod_sounds", "Vice Link Sounds", config.mod_sounds),
            MenuItem::choice("settings_phone_key", "Phone Key", vec![vk_display_name(config.phone_key)], 0),
            MenuItem::choice("settings_seat_key", "Next Seat Key", vec![vk_display_name(config.seat_key)], 0),
            MenuItem::choice(
                "settings_pad_combo",
                "Controller Menu Combo",
                PAD_COMBO_CHOICES.iter().map(|(_, l)| (*l).to_owned()).collect(),
                PAD_COMBO_CHOICES
                    .iter()
                    .position(|(c, _)| *c == config.pad_combo)
                    .unwrap_or(0),
            ),
        ],
    )
    .with_wide(true)
    .with_max_visible_rows(14);
    let settings = MenuPage::new(
        settings.id.clone(),
        settings.title.clone(),
        sectioned(
            settings.items,
            &[
                (ui::PERSON, "You", &[("settings_name", ui::PERSON), ("settings_nameplates", ui::BRIEF), ("settings_player_blips", ui::MAP)]),
                (
                    ui::GAMEPAD,
                    "Keys",
                    &[
                        ("settings_menu_key", ui::GAMEPAD),
                        ("settings_chat_key", ui::BRIEF),
                        ("settings_interact_key", ui::PERSON),
                        ("settings_duel_accept_key", ui::CHECK),
                        ("settings_duel_decline_key", ui::CROSS),
                        ("settings_phone_key", ui::BRIEF),
                        ("settings_seat_key", ui::GAMEPAD),
                        ("settings_pad_combo", ui::GAMEPAD),
                    ],
                ),
                (ui::HEADSET_ON, "Sound", &[("settings_invite_sound", ui::HEADSET_ON), ("settings_mod_sounds", ui::HEADSET_ON)]),
                (
                    ui::SETTINGS,
                    "Screen",
                    &[
                        ("settings_language", ui::FLAG),
                        ("settings_ui_anchor", ui::LOCATION),
                        ("settings_ui_move", ui::ARROW),
                        ("settings_browser_anchor", ui::LOCATION),
                        ("settings_browser_size", ui::ARROW),
                        ("settings_preview_hud", ui::STAR),
                        ("settings_profiler", ui::PROGRESS),
                    ],
                ),
            ],
        ),
    )
    .with_wide(true)
    .with_max_visible_rows(14);

    // Everything only the host decides, one step from the main menu.
    let host_settings = MenuPage::new(
        "host_settings",
        "Host Settings",
        vec![
            MenuItem::toggle("settings_pvp", "PvP (players can kill each other)", config.pvp),
            MenuItem::toggle("settings_npc_sync", "Shared NPCs (from your next host)", config.npc_sync),
            MenuItem::toggle("settings_free_tools", "Free Tools: weapons, cars, waypoint (next host)", config.free_tools),
            MenuItem::submenu("duel_settings", "1v1 Duel Settings", "duel_settings"),
            MenuItem::choice(
                "host_time",
                "Set Time (everyone)",
                HOST_TIME_CHOICES
                    .iter()
                    .map(|c| c.map_or_else(|| "Keep".to_owned(), |(h, m)| format!("{h:02}:{m:02}")))
                    .collect(),
                0,
            ),
            MenuItem::action("host_next_weather", "Next Weather (everyone)"),
            MenuItem::toggle("host_freeze_time", "Freeze Time (everyone)", false),
            MenuItem::text_input(
                "settings_password",
                "Server Password (next host)",
                TextInputField::new("Empty = anyone can join", vicelink_mp_proto::MAX_PASSWORD_BYTES)
                    .with_value(&config.server_password),
            ),
            MenuItem::toggle(
                "settings_empty_world",
                "Empty World (no traffic / NPCs)",
                config.empty_world,
            ),
            MenuItem::toggle(
                "settings_light_world",
                "  Keep Shops, Gangs & Parked Cars",
                config.light_world,
            ),
            MenuItem::toggle(
                "settings_voice",
                format!("Voice Chat (key {})", crate::config::vk_display_name(config.voice_key)),
                config.voice,
            ),
            MenuItem::toggle(
                "settings_voice_toggle",
                "  Open Mic (press on / press off; off = hold to talk)",
                config.voice_toggle,
            ),
            MenuItem::toggle("settings_public", "Public", config.public),
            MenuItem::toggle("settings_tunnel", "Cloudflare Tunnel", config.use_tunnel),
            MenuItem::choice(
                "settings_max_players",
                // The server holds co-op sessions to this many whatever is picked here.
                format!("Max Players (co-op: {} at most)", vicelink_mp_server::config::COOP_MAX_PLAYERS),
                max_player_labels,
                max_players_choice_index(config.max_players),
            ),
            MenuItem::text_input(
                "settings_port",
                "Host Port",
                TextInputField::new("27460", 5).with_value(config.server_port.to_string()),
            ),
        ],
    );
    let host_settings = MenuPage::new(
        host_settings.id.clone(),
        "Host Rules",
        sectioned(
            host_settings.items,
            &[
                (ui::RACING, "Fights", &[("settings_pvp", ui::HEALTH), ("duel_settings", ui::RACING), ("settings_free_tools", ui::STAR)]),
                (
                    ui::MAP,
                    "World",
                    &[
                        ("settings_npc_sync", ui::GANGS),
                        ("settings_empty_world", ui::MAP),
                        ("settings_light_world", ui::FLAG),
                        ("host_time", ui::STAR),
                        ("host_next_weather", ui::ARROW),
                        ("host_freeze_time", ui::LOCK),
                    ],
                ),
                (ui::HEADSET_ON, "Voice", &[("settings_voice", ui::HEADSET_ON), ("settings_voice_toggle", ui::HEADSET_OFF)]),
                (
                    ui::SHIELD,
                    "Your Server",
                    &[
                        ("settings_public", ui::MAP),
                        ("settings_password", ui::LOCK),
                        ("settings_tunnel", ui::SHIELD),
                        ("settings_max_players", ui::GANGS),
                        ("settings_port", ui::SETTINGS),
                    ],
                ),
            ],
        ),
    )
    .with_wide(true)
    .with_max_visible_rows(14);

    // 0.9.0: no technical rows (paths, hook owner, position); those stay in the log.
    let _ = about;
    let about_page = MenuPage::new(
        "about",
        "About",
        vec![
            MenuItem::label("about_version", "Version", MpMenuController::version_badge()),
            MenuItem::label("about_what", "Vice Link", "play GTA VI online with friends"),
            MenuItem::label("about_host", "Host", "share a link or address, friends join"),
            MenuItem::label("about_help", "Help", "your log: mods\\ViceLink\\ViceLink.log"),
            MenuItem::action("about_sendlogs", "Send Logs to the Vice Link Team")
                .with_detail("saves an encrypted report only the team can open (or /sendlogs <note> in chat)"),
            // Required credit (LICENSE-ATTRIBUTION.md, GPL-3.0 7(b)/(c)); Vice Link is a modified version.
            MenuItem::label("about_mod", "Vice Link", "modified version of GotTwoApples MP"),
            MenuItem::label("about_credit", "Based on", "GotTwoApples by TideOPL and contributors"),
            MenuItem::label("about_credit_url", "Source", "github.com/TideOPL/GotTwoApples"),
        ],
    )
    .with_wide(true);

    let profile = MenuPage::new("profile", "Profile", vec![MenuItem::label("prof_character", "Character", "")])
        .with_max_visible_rows(12)
        .with_wide(true);
    let character = MenuPage::new("character", "Choose Character", vec![MenuItem::label("pick_info", "", "")])
        .with_max_visible_rows(14)
        .with_wide(true);

    let account = MenuPage::new("account", "Account", vec![MenuItem::label("account_status", "Fluxer", "Not signed in")])
        .with_wide(true);

    let duel_settings = MenuPage::new(
        "duel_settings",
        "1v1 Duel Settings",
        vec![
            MenuItem::choice(
                "duel_first_to",
                "Kills to Win",
                DUEL_KILL_CHOICES.iter().map(|k| format!("First to {k}")).collect(),
                closest_index(&DUEL_KILL_CHOICES, config.duel_first_to),
            ),
            MenuItem::choice(
                "duel_minutes",
                "Time Limit",
                DUEL_MINUTE_CHOICES.iter().map(|&m| duel_minutes_label(m)).collect(),
                closest_index(&DUEL_MINUTE_CHOICES, config.duel_minutes),
            ),
            MenuItem::choice(
                "duel_arena",
                "Arena Size",
                DUEL_ARENA_CHOICES.iter().map(|a| format!("{a} m")).collect(),
                closest_index(&DUEL_ARENA_CHOICES, config.duel_arena_m),
            ),
            MenuItem::choice(
                "duel_weapons",
                "Weapons",
                vec!["Your Own".into(), "Duel Set (stays with you after)".into()],
                usize::from(!config.duel_own_weapons),
            ),
            MenuItem::label("duel_rules_note", "When Time Runs Out", "Most kills wins · equal = draw"),
        ],
    )
    .with_wide(true);

    let mut pages = home::home_pages();
    pages.extend([
        profile,
        account,
        character,
        browser,
        host,
        host_settings,
        duel_settings,
        join,
        players,
        scoreboard,
        friends,
        player_action,
        chat,
        console_page,
        settings,
        about_page,
    ]);
    pages.extend(tools::tools_pages());
    pages.extend(events::event_pages());
    pages.extend(saves::saves_pages());
    pages.extend(browser::browser_pages());
    pages.push(console::detail_page());
    pages.extend(gate::gate_pages());
    let mut menu = Menu::new(pages).with_placement(config.menu_placement());
    menu.browser_anchor = config.browser_anchor;
    menu.browser_size_pct = config.browser_size;
    menu
}

#[cfg(test)]
mod tests {

    #[test]
    fn sections_put_a_header_then_their_rows_and_keep_the_rest_in_order() {
        let items = vec![MenuItem::action("a", "A"), MenuItem::action("b", "  B"), MenuItem::action("c", "C")];
        let out = sectioned(items, &[(1, "First Part", &[("b", 2), ("missing", 3)]), (4, "Empty", &[("nope", 5)])]);
        let ids: Vec<&str> = out.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, ["sec_first_part", "b", "a", "c"], "no header for a section with no rows");
        assert_eq!(out[1].label, format!("{}B", ic(2)), "icon in front, old indent dropped");
        assert!(!out[0].is_selectable());
    }

    /// Puts the cursor on row `id` of the open page (pages are grouped now, so no Down counting).
    fn select_row(ctrl: &mut MpMenuController, id: &str) {
        let page = ctrl.ui.menu.current_page_mut().expect("a page is open");
        page.selected = page.items.iter().position(|i| i.id == id).expect("row on this page");
    }

    use super::*;
    use crate::host::DIRECT_HOST_NOTE;
    use crate::master::{ListedServer, ServerEntry as MasterServerEntry};
    use vicelink_mp_ui::{FontAtlas, build_layout};

    /// A new controller sets the live toggles (`apply_live_toggles`); a test that flips one holds
    /// this so no other test's controller resets it in between.
    static LIVE_TOGGLES: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn test_controller_with_tunnel(use_tunnel: bool) -> MpMenuController {
        let _g = LIVE_TOGGLES.lock().unwrap_or_else(|e| e.into_inner());
        let mut cfg = MpConfig::default();
        cfg.player_name = "Tide".into();
        cfg.use_tunnel = use_tunnel;
        let about = AboutSnapshot {
            load_path: r"G:\GTA 6 Xbox\LarpCity\mods\GotTwoApplesMP.dll".into(),
            our_menu_detected: true,
            hookhub_owner: "dxgi.dll (Menu)".into(),
            player_pos: Some([120.5, -340.2, 18.0]),
        };
        MpMenuController::new(cfg, about)
    }

    #[test]
    fn keybinds_rebind_swap_cancel_and_controller_combo() {
        let mut ctrl = test_controller();
        ctrl.handle_event(InputEvent::ToggleOpen);
        assert!(ctrl.ui.menu.push_page("settings"));
        let select_row = |ctrl: &mut MpMenuController, id: &str| {
            ctrl.ui.with_menu_mut(|m| {
                let page = m.page_mut("settings").unwrap();
                page.selected = page.items.iter().position(|i| i.id == id).unwrap();
            });
        };
        let row_text = |ctrl: &MpMenuController, id: &str| {
            ctrl.ui
                .menu
                .page("settings")
                .unwrap()
                .items
                .iter()
                .find(|i| i.id == id)
                .unwrap()
                .right_text()
                .unwrap_or_default()
        };
        assert_eq!(row_text(&ctrl, "settings_menu_key"), "F11");
        assert_eq!(row_text(&ctrl, "settings_chat_key"), "]");

        // Menu key -> F3.
        select_row(&mut ctrl, "settings_menu_key");
        ctrl.handle_event(InputEvent::Select);
        assert!(ctrl.is_binding());
        assert_eq!(row_text(&ctrl, "settings_menu_key"), PRESS_A_KEY);
        let fx = ctrl.finish_binding(Some(0x72));
        assert!(fx.save_config && fx.keybinds_changed);
        assert!(!ctrl.is_binding());
        assert_eq!(ctrl.config.menu_key, 0x72);
        assert_eq!(row_text(&ctrl, "settings_menu_key"), "F3");

        // Chat key -> F3 swaps: chat F3, menu gets the old chat key.
        select_row(&mut ctrl, "settings_chat_key");
        ctrl.handle_event(InputEvent::Select);
        ctrl.finish_binding(Some(0x72));
        assert_eq!((ctrl.config.chat_key, ctrl.config.menu_key), (0x72, 0xDD));

        // The 1v1 keys bind the same way, and swap with any other row.
        select_row(&mut ctrl, "settings_duel_accept_key");
        ctrl.handle_event(InputEvent::Select);
        assert_eq!(row_text(&ctrl, "settings_duel_accept_key"), PRESS_A_KEY);
        ctrl.finish_binding(Some(0x72));
        assert_eq!((ctrl.config.duel_accept_key, ctrl.config.chat_key), (0x72, 0x59), "chat took Y");
        assert_eq!(row_text(&ctrl, "settings_chat_key"), "Y");
        select_row(&mut ctrl, "settings_chat_key");
        ctrl.handle_event(InputEvent::Select);
        ctrl.finish_binding(Some(0x72));
        assert_eq!((ctrl.config.chat_key, ctrl.config.duel_accept_key), (0x72, 0x59));

        // Cancel keeps it.
        ctrl.handle_event(InputEvent::Select);
        let fx = ctrl.finish_binding(None);
        assert!(!fx.save_config);
        assert_eq!(ctrl.config.chat_key, 0x72);
        assert_eq!(row_text(&ctrl, "settings_chat_key"), "F3");

        // Controller combo cycles to LB + D-pad Right.
        select_row(&mut ctrl, "settings_pad_combo");
        let fx = ctrl.handle_event(InputEvent::Select);
        assert!(fx.keybinds_changed && fx.save_config);
        assert_eq!(ctrl.config.pad_combo, PadCombo::LbDpadRight);

        assert!(!crate::input::is_bindable_vk(0x1B) && !crate::input::is_bindable_vk(0x0D));
        assert!(crate::input::is_bindable_vk(0xDD) && crate::input::is_bindable_vk(0x54));
    }

    #[test]
    fn chat_key_opens_box_enter_sends_and_closes_esc_cancels() {
        let mut ctrl = test_controller();
        assert!(!ctrl.open_chat(), "no chat box outside a session");

        let connected = SessionSnapshot {
            state: SessionState::Connected,
            local_player_id: 1,
            local_player_name: "Tide".into(),
            host_name: "Tide".into(),
            max_players: 8,
            player_count: 1,
            ..SessionSnapshot::default()
        };
        ctrl.sync_session(&connected, &HostStatusSnapshot::idle(true), None);
        assert!(ctrl.ui.menu.page("players").unwrap().items.iter().any(|i| i.id == "chat"), "the console is on the Players page");

        assert!(ctrl.open_chat());
        assert!(ctrl.ui.menu.is_open());
        assert_eq!(ctrl.ui.menu.current_page_id(), "chat");
        assert!(ctrl.ui.is_typing_text());

        for ch in "hi all".chars() {
            ctrl.handle_event(InputEvent::Char(ch));
        }
        let fx = ctrl.handle_event(InputEvent::Select);
        assert_eq!(fx.session_action, Some(MenuSessionAction::SendChat("hi all".into())));
        assert!(!ctrl.ui.menu.is_open(), "quick chat closes after sending");
        assert_eq!(ctrl.ui.menu.current_page_id(), "root");

        // Esc cancels without sending and closes too; the box is empty next time.
        assert!(ctrl.open_chat());
        ctrl.handle_event(InputEvent::Char('x'));
        let fx = ctrl.handle_event(InputEvent::Back);
        assert_eq!(fx.session_action, None);
        assert!(!ctrl.ui.menu.is_open());
        assert!(ctrl.open_chat());
        assert_eq!(ctrl.read_text_field("chat", "chat_input").as_deref(), Some(""));
        let fx = ctrl.handle_event(InputEvent::Select);
        assert_eq!(fx.session_action, None, "empty message is not sent");

        // Quick message: pick the second one with Right, then Send (menu opened normally).
        ctrl.handle_event(InputEvent::ToggleOpen);
        assert!(ctrl.ui.menu.push_page("chat"));
        assert_eq!(ctrl.ui.menu.page("chat").unwrap().items.len(), 3, "chat only: the box and 2 quick rows (the console is its own page)");
        select_row(&mut ctrl, "chat_quick");
        ctrl.handle_event(InputEvent::Right);
        select_row(&mut ctrl, "chat_quick_send");
        let fx = ctrl.handle_event(InputEvent::Select);
        assert_eq!(fx.session_action, Some(MenuSessionAction::SendChat(QUICK_MESSAGES[1].into())));
    }

    #[test]
    fn console_tabs_follow_the_role_and_buttons_send_checked_commands() {
        use vicelink_mp_server::SessionEvent;
        use vicelink_mp_server::session_events::{PlayerInfo, perm, role};
        let _g = crate::staff::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::staff::reset();
        let mut ctrl = test_controller();
        let connected = SessionSnapshot {
            state: SessionState::Connected,
            local_player_id: 1,
            local_player_name: "Tide".into(),
            host_name: "Host".into(),
            max_players: 8,
            player_count: 3,
            roster: vec![
                RosterPlayer { id: 1, name: "Tide".into(), ping_ms: 20 },
                RosterPlayer { id: 2, name: "Bob".into(), ping_ms: 40 },
                RosterPlayer { id: 3, name: "Cid".into(), ping_ms: 60 },
            ],
            ..SessionSnapshot::default()
        };
        ctrl.sync_session(&connected, &HostStatusSnapshot::idle(true), None);
        let tabs = |ctrl: &MpMenuController| match &ctrl.ui.menu.page("console").unwrap().items[0].kind {
            MenuItemKind::Choice { options, .. } => options.clone(),
            _ => panic!("the tab row comes first"),
        };
        let ids = |ctrl: &MpMenuController, page: &str| ctrl.ui.menu.page(page).unwrap().items.iter().map(|i| i.id.clone()).collect::<Vec<_>>();
        assert_eq!(tabs(&ctrl), ["Console", "Players", "Server", "Report"], "a player sees no staff tabs");

        // The console key opens on the command line, drawn as a terminal.
        assert!(ctrl.open_console());
        assert_eq!(ctrl.ui.menu.current_page_id(), "console");
        assert!(ctrl.ui.menu.current_page().unwrap().drop_down, "drops from the top");
        assert!(ctrl.console_terminal_shown());
        // Commands go in the history; Up brings them back, Down returns to what was typed.
        for c in "bans".chars() {
            ctrl.handle_event(InputEvent::Char(c));
        }
        ctrl.handle_event(InputEvent::Select);
        assert!(ctrl.ui.is_typing_text(), "still on the command line after a command");
        assert!(crate::chat::all_lines().iter().any(|l| l == "> /bans"), "the command is echoed");
        ctrl.handle_event(InputEvent::Char('x'));
        ctrl.handle_event(InputEvent::Up);
        assert_eq!(ctrl.read_text_field("console", "con_cmd").as_deref(), Some("/bans"));
        ctrl.handle_event(InputEvent::Down);
        assert_eq!(ctrl.read_text_field("console", "con_cmd").as_deref(), Some("x"), "what was typed comes back");
        // Right moves the cursor while there is text; on an empty line it switches tabs.
        ctrl.handle_event(InputEvent::Right);
        assert_eq!(ctrl.console_tab_name(), "Console");
        ctrl.handle_event(InputEvent::Backspace);
        ctrl.handle_event(InputEvent::Right);
        assert_eq!(ctrl.console_tab_name(), "Players");
        assert!(!ctrl.console_terminal_shown(), "no command line on the other tabs");
        assert!(ctrl.console_band_shown(), "but the same band, its rows inside");
        assert!(ids(&ctrl, "console").contains(&"con_p_2".to_owned()) && !ids(&ctrl, "console").contains(&"con_p_1".to_owned()), "Players lists the others");

        // Search narrows the list.
        select_row(&mut ctrl, "con_search");
        ctrl.handle_event(InputEvent::Select);
        ctrl.handle_event(InputEvent::Char('c'));
        ctrl.handle_event(InputEvent::Select);
        assert!(ids(&ctrl, "console").contains(&"con_p_3".to_owned()) && !ids(&ctrl, "console").contains(&"con_p_2".to_owned()));

        // A player opens Cid: a query goes out, and only Ask to go to shows.
        select_row(&mut ctrl, "con_p_3");
        let fx = ctrl.handle_event(InputEvent::Select);
        assert_eq!(fx.session_action, Some(MenuSessionAction::SendChat("/pinfo #3".into())));
        assert_eq!(ctrl.ui.menu.current_page_id(), "con_player");
        let detail = ids(&ctrl, "con_player");
        assert!(detail.contains(&"con_goto".to_owned()) && !detail.iter().any(|i| ["con_kick", "con_ban_reason", "con_mute", "con_bring", "con_spectate"].contains(&i.as_str())));

        // The server makes us a moderator: staff tabs and buttons appear, info fills in.
        let modp = perm::KICK | perm::BAN | perm::MUTE | perm::SPECTATE | perm::SEE_INVENTORY | perm::LOGS;
        crate::staff::on_notice(&SessionEvent::Role { role: role::MODERATOR, perms: modp });
        crate::staff::on_notice(&SessionEvent::PlayerInfo(PlayerInfo { id: 3, ping_ms: 60, secs: 125, kills: 2, deaths: 1, money: Some((5, 10)), weapons: Some((0, vec![])) }));
        crate::staff::on_notice(&SessionEvent::StaffState { invisible: false, new_reports: 2 });
        ctrl.sync_session(&connected, &HostStatusSnapshot::idle(true), None);
        assert_eq!(tabs(&ctrl), ["Console", "Players", "Server", "Report", "Moderation", "Bans", "Staff", "Logs"]);
        let detail = ids(&ctrl, "con_player");
        for want in ["con_d_kd", "con_d_money", "con_d_weapons", "con_kick", "con_mute", "con_spectate", "con_ban_reason"] {
            assert!(detail.contains(&want.to_owned()), "{want} missing: {detail:?}");
        }
        assert!(!detail.contains(&"con_bring".to_owned()), "no bring permission");
        select_row(&mut ctrl, "con_kick");
        assert_eq!(ctrl.handle_event(InputEvent::Select).session_action, Some(MenuSessionAction::SendChat("/kick #3".into())));
        select_row(&mut ctrl, "con_mute_len");
        ctrl.handle_event(InputEvent::Right);
        select_row(&mut ctrl, "con_mute");
        assert_eq!(ctrl.handle_event(InputEvent::Select).session_action, Some(MenuSessionAction::SendChat("/mute #3 1h".into())));
        select_row(&mut ctrl, "con_ban_reason");
        ctrl.handle_event(InputEvent::Select);
        for ch in "griefing".chars() {
            ctrl.handle_event(InputEvent::Char(ch));
        }
        assert_eq!(ctrl.handle_event(InputEvent::Select).session_action, Some(MenuSessionAction::SendChat("/ban #3 30m griefing".into())));
        // The badge sits under the status pill.
        assert!(matches!(ctrl.status_pill(), Some(StatusPill { event: Some(e), .. }) if e == "2 new reports"));

        // Local console commands never reach the server.
        ctrl.config.last_server = "1.2.3.4:7788".into();
        ctrl.ui.with_menu_mut(|m| {
            m.page_stack = vec!["root".to_owned()];
            m.close_menu();
        });
        assert!(ctrl.open_chat());
        for ch in "/reconnect".chars() {
            ctrl.handle_event(InputEvent::Char(ch));
        }
        assert_eq!(ctrl.handle_event(InputEvent::Select).session_action, Some(MenuSessionAction::Join("1.2.3.4:7788".into(), None)));
        assert!(ctrl.open_chat());
        for ch in "/disconnect".chars() {
            ctrl.handle_event(InputEvent::Char(ch));
        }
        assert_eq!(ctrl.handle_event(InputEvent::Select).session_action, Some(MenuSessionAction::Leave));
        crate::staff::reset();
    }

    #[test]
    fn every_visible_button_on_every_page_is_a_mouse_target() {
        use vicelink_mp_ui::HitTarget;
        let atlas = vicelink_mp_ui::FontAtlas::builtin();
        let mut ctrl = test_controller();
        ctrl.ui.menu.open = true;
        let ids: Vec<String> = ctrl.ui.menu.pages.iter().map(|p| p.id.clone()).collect();
        for id in ids {
            ctrl.ui.menu.page_stack = vec!["root".to_owned()];
            if id != "root" {
                assert!(ctrl.ui.menu.push_page(&id), "{id}");
            }
            let page = ctrl.ui.menu.current_page().unwrap().clone();
            let out = build_layout(&ctrl.ui, &atlas, 1920, 1080);
            let hit: Vec<usize> = out.hits.iter().filter_map(|h| match h.target {
                HitTarget::Item(i) => Some(i),
                _ => None,
            }).collect();
            let shown: Vec<usize> = if page.tiles || page.split { (0..page.items.len()).collect() } else { page.visible_range().collect() };
            for i in shown {
                // A split browser shows only the rows that fit; the rest scroll in.
                if page.items[i].is_selectable() && !(page.split && i >= 5 + 6) {
                    assert!(hit.contains(&i), "page {id}: '{}' has no mouse target", page.items[i].id);
                }
            }
            for h in &out.hits {
                assert!(h.rect.x >= 0.0 && h.rect.y >= 0.0 && h.rect.right() <= 1920.0 && h.rect.bottom() <= 1080.0, "page {id}: target off screen {h:?}");
            }
        }
    }

    fn test_controller() -> MpMenuController {
        test_controller_with_tunnel(MpConfig::default().use_tunnel)
    }

    #[test]
    fn held_keys_drive_the_open_phone() {
        use crate::phone::apps;
        let _g = apps::tests::LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let mut c = test_controller();
        let t = apps::tests::fresh(3);
        let key = |s: InputState| s;
        let still = view_home(t);
        c.step_held(key(InputState { right: true, ..Default::default() }), 1_000);
        c.step_held(InputState::default(), 1_050);
        assert_eq!(view_home(t), still + 1, "the right arrow moves in the phone");
        c.step_held(key(InputState { select: true, ..Default::default() }), 1_100);
        c.step_held(InputState::default(), 1_150);
        assert!(matches!(apps::view(t + std::time::Duration::from_secs(1), &Default::default()).unwrap().screen, vicelink_mp_ui::PhoneScreen::Page(_)), "select opens the app");
        assert!(!c.ui.menu.is_open(), "the menu stays shut");
        apps::close(t);
        apps::set_live(false);
    }

    fn view_home(t: std::time::Instant) -> usize {
        match crate::phone::apps::view(t + std::time::Duration::from_secs(1), &Default::default()).unwrap().screen {
            vicelink_mp_ui::PhoneScreen::Home { selected, .. } => selected,
            _ => panic!("not on the home screen"),
        }
    }

    #[test]
    fn hud_is_invisible_when_closed_and_shows_version_or_preview_correctly() {
        let mut ctrl = test_controller();

        // Initially closed and Preview HUD off -> strictly invisible (0 quads).
        assert!(!ctrl.ui.is_visible());
        assert!(ctrl.ui.hud.is_empty());

        // Open menu -> bottom-right shows "Vice Link 0.26.0", top-left stays empty.
        ctrl.handle_event(InputEvent::ToggleOpen);
        assert!(ctrl.ui.menu.is_open());
        assert_eq!(ctrl.ui.hud.top_left, "");
        assert_eq!(ctrl.ui.hud.bottom_right, "Vice Link 0.26.0");

        // Navigate to Settings (first small card, under Online) -> Preview HUD -> turn On.
        ctrl.handle_event(InputEvent::Down);
        assert_eq!(ctrl.ui.menu.current_page().unwrap().selected_item().unwrap().id, "settings");
        ctrl.handle_event(InputEvent::Select);
        assert_eq!(ctrl.ui.menu.current_page_id(), "settings");

        select_row(&mut ctrl, "settings_preview_hud");
        ctrl.handle_event(InputEvent::Select);
        assert!(ctrl.preview_hud);
        assert_eq!(ctrl.ui.hud.top_left, "— ms · 1/8 · Host: Tide");
        assert_eq!(ctrl.ui.hud.bottom_right, "Vice Link 0.26.0");

        // Close menu -> Preview HUD stays visible with both corners.
        let fx = ctrl.handle_event(InputEvent::ToggleOpen);
        assert!(fx.menu_closed);
        assert!(!ctrl.ui.menu.is_open());
        assert!(ctrl.ui.is_visible());
        assert_eq!(ctrl.ui.hud.top_left, "— ms · 1/8 · Host: Tide");
        assert_eq!(ctrl.ui.hud.bottom_right, "Vice Link 0.26.0");

        // Verify layout renders the em-dash and middle dot without falling back to '?'; with the
        // menu closed the only shapes are the status pill's shadow, fill and outline (0.15.0).
        let atlas = FontAtlas::builtin();
        assert!(atlas
            .glyph_in_tier(vicelink_mp_ui::FontTier::Small, '—')
            .is_some());
        let layout = build_layout(&ctrl.ui, &atlas, 1920, 1080);
        assert!(!layout.quads.is_empty());
        assert_eq!(layout.quads.iter().filter(|q| !q.is_shadowed_text()).count(), 3);
    }

    #[test]
    fn duel_settings_default_save_and_reach_the_server_while_hosting() {
        let mut ctrl = test_controller();
        let page = ctrl.ui.menu.page("duel_settings").expect("duel settings page");
        let shown = |id: &str| match &page.items.iter().find(|i| i.id == id).unwrap().kind {
            MenuItemKind::Choice { options, selected } => options[*selected].clone(),
            _ => unreachable!(),
        };
        assert_eq!((shown("duel_first_to").as_str(), shown("duel_minutes").as_str(), shown("duel_arena").as_str()), ("First to 10", "30 min", "60 m"));
        assert_eq!(closest_index(&DUEL_KILL_CHOICES, 12u8), 2, "a hand-edited 12 shows as 10");
        // Not hosting: saved for next time, nothing sent.
        let mut fx = MenuSideEffects::default();
        ctrl.apply_action(UiAction::ChoiceChanged { id: "duel_minutes".into(), index: 0, value: String::new() }, &mut fx);
        assert!(fx.save_config && fx.session_action.is_none());
        assert_eq!(ctrl.config.duel_minutes, 0);
        // Hosting: the server hears the new rules.
        ctrl.session.is_hosting = true;
        ctrl.session.state = SessionState::Connected;
        let mut fx = MenuSideEffects::default();
        ctrl.apply_action(UiAction::ChoiceChanged { id: "duel_first_to".into(), index: 1, value: String::new() }, &mut fx);
        assert!(matches!(fx.session_action, Some(MenuSessionAction::SendChat(ref t)) if t == "/duelrules 5 0 60 own"));
        let mut fx = MenuSideEffects::default();
        ctrl.apply_action(UiAction::ChoiceChanged { id: "duel_weapons".into(), index: 1, value: String::new() }, &mut fx);
        assert!(!ctrl.config.duel_own_weapons);
        assert!(matches!(fx.session_action, Some(MenuSessionAction::SendChat(ref t)) if t == "/duelrules 5 0 60 set"));
    }

    #[test]
    fn update_notice_shows_cancels_and_rejoins_only_after_the_restart() {
        let mut ctrl = test_controller();
        ctrl.config.last_server = "203.0.113.5:27460".into();
        crate::toasts::set_update_notice(60, "New version".into());
        ctrl.hud_clock_tick();
        assert_eq!(ctrl.server_notice.as_ref().map(|n| n.reason.as_str()), Some("New version"));
        assert_eq!(ctrl.take_rejoin(false), None, "no rejoin while counting down");
        crate::toasts::set_update_notice(0, String::new());
        ctrl.hud_clock_tick();
        assert!(ctrl.server_notice.is_none(), "cancel clears the banner");
        // The count is over: rejoin the last server, at most every 5 s, never as the host.
        ctrl.server_notice = Some(vicelink_mp_ui::ServerNotice { title: "Server update".into(), reason: "x".into(), starts_at_ms: 0, ends_at_ms: 0 });
        assert_eq!(ctrl.take_rejoin(true), None);
        assert_eq!(ctrl.take_rejoin(false).as_deref(), Some("203.0.113.5:27460"));
        assert_eq!(ctrl.take_rejoin(false), None);

        // 0.20.0: a restart is titled as one; a shutdown's banner goes once the count is over, with no rejoin.
        crate::toasts::set_update_notice(30, "Restarting: New map".into());
        ctrl.hud_clock_tick();
        let n = ctrl.server_notice.as_ref().unwrap();
        assert_eq!((n.title.as_str(), n.reason.as_str()), ("Server restart", "New map"));
        ctrl.server_notice = Some(vicelink_mp_ui::ServerNotice { title: SHUTDOWN_TITLE.into(), reason: "Bye".into(), starts_at_ms: 0, ends_at_ms: 0 });
        ctrl.hud_clock_tick();
        assert!(ctrl.server_notice.is_none());
        ctrl.rejoin_tried_ms = None;
        assert_eq!(ctrl.take_rejoin(false), None, "no rejoin after a shutdown");
        assert_eq!(notice_title("Shutting down: Bye"), (SHUTDOWN_TITLE, "Bye"));
    }

    #[test]
    fn connected_hud_shows_live_rtt_players_host_notice_and_leave_item() {
        let mut ctrl = test_controller();
        assert!(!ctrl.ui.is_visible());

        // Not connected -> no Leave item on root page.
        assert!(
            !ctrl
                .ui
                .menu
                .page("root")
                .unwrap()
                .items
                .iter()
                .any(|i| i.id == "leave")
        );

        let connected_snap = SessionSnapshot {
            state: SessionState::Connected,
            local_player_id: 1,
            local_player_name: "Tide".into(),
            server_name: "Tide's game".into(),
            host_name: "Tide".into(),
            max_players: 8,
            player_count: 3,
            rtt_ms: Some(46),
            clock_offset_ms: 0,
            is_hosting: true,
            target_display: "127.0.0.1:27460".into(),
            roster: vec![],
        };
        let host_snap = HostStatusSnapshot {
            active: true,
            use_tunnel: true,
            port: 27460,
            status_line: "Hosting · share link: https://vice-demo.trycloudflare.com".into(),
            note_line: "Public IP hidden via Cloudflare Tunnel".into(),
            share_link: Some("https://vice-demo.trycloudflare.com".into()),
            browser_line: None,
        };

        ctrl.sync_session(&connected_snap, &host_snap, None);
        // Live HUD is always shown while connected, even when menu is closed.
        assert!(ctrl.ui.is_visible());
        assert_eq!(ctrl.ui.hud.top_left, "46 ms · 3/8 · Host: Tide");
        assert_eq!(ctrl.ui.hud.bottom_right, "Vice Link 0.26.0");

        // With presence notice active.
        ctrl.sync_session(&connected_snap, &host_snap, Some("Alex joined"));
        assert_eq!(ctrl.ui.hud.top_left, "46 ms · 3/8 · Host: Tide · Alex joined");

        // Leave item is visible on root page while connected.
        assert!(
            ctrl.ui
                .menu
                .page("root")
                .unwrap()
                .items
                .iter()
                .any(|i| i.id == "leave")
        );

        // Open menu -> trigger Leave -> emits MenuSessionAction::Leave.
        ctrl.handle_event(InputEvent::ToggleOpen);
        let leave_idx = ctrl
            .ui
            .menu
            .page("root")
            .unwrap()
            .items
            .iter()
            .position(|i| i.id == "leave")
            .expect("leave item on root page while connected");
        ctrl.ui.menu.page_mut("root").unwrap().selected = leave_idx;
        let fx = ctrl.handle_event(InputEvent::Select);
        assert_eq!(fx.session_action, Some(MenuSessionAction::Leave));

        // Disconnect returns to Gate 1 behavior (empty HUD when menu closed and preview off).
        ctrl.handle_event(InputEvent::ToggleOpen); // close menu
        ctrl.sync_session(
            &SessionSnapshot::default(),
            &HostStatusSnapshot::idle(false),
            None,
        );
        assert!(!ctrl.ui.is_visible());
        assert!(
            !ctrl
                .ui
                .menu
                .page("root")
                .unwrap()
                .items
                .iter()
                .any(|i| i.id == "leave")
        );
    }

    #[test]
    fn public_toggle_without_tunnel_shows_exact_confirm_dialog() {
        let mut ctrl = test_controller_with_tunnel(false);
        assert!(!ctrl.config.public);
        assert!(!ctrl.config.use_tunnel);

        ctrl.handle_event(InputEvent::ToggleOpen);
        assert!(ctrl.ui.menu.push_page("host_settings"));

        // Move to "Public" row and turn it on while Tunnel is off.
        select_row(&mut ctrl, "settings_public");
        assert_eq!(
            ctrl.ui
                .menu
                .current_page()
                .unwrap()
                .selected_item()
                .unwrap()
                .id,
            "settings_public"
        );
        let fx = ctrl.handle_event(InputEvent::Select);
        assert!(!fx.save_config);
        assert!(!ctrl.config.public, "must stay false until confirmed");

        let dlg = ctrl
            .ui
            .menu
            .confirm_dialog
            .as_ref()
            .expect("confirm dialog must appear");
        assert_eq!(dlg.id, CONFIRM_PUBLIC_NO_TUNNEL_ID);
        assert_eq!(dlg.message, PUBLIC_NO_TUNNEL_MESSAGE);
        assert!(!dlg.selected_confirm, "defaults safely to Cancel");

        // Cancelling keeps Public off.
        let fx_cancel = ctrl.handle_event(InputEvent::Select);
        assert!(!fx_cancel.save_config);
        assert!(ctrl.ui.menu.confirm_dialog.is_none());
        assert!(!ctrl.config.public);

        // Try again and confirm -> Public turns on and saves config.
        ctrl.handle_event(InputEvent::Select);
        assert!(ctrl.ui.menu.confirm_dialog.is_some());
        ctrl.handle_event(InputEvent::Right); // select confirm button
        let fx_ok = ctrl.handle_event(InputEvent::Select);
        assert!(fx_ok.save_config);
        assert!(ctrl.config.public);
        assert_eq!(
            ctrl.ui
                .menu
                .current_page()
                .unwrap()
                .selected_item()
                .unwrap()
                .right_text()
                .as_deref(),
            Some("On")
        );

        // Turn Public off, enable Cloudflare Tunnel, then turn Public on -> NO dialog shown.
        ctrl.handle_event(InputEvent::Select); // Public -> Off
        assert!(!ctrl.config.public);
        select_row(&mut ctrl, "settings_tunnel");
        ctrl.handle_event(InputEvent::Select); // Tunnel -> On
        assert!(ctrl.config.use_tunnel);
        select_row(&mut ctrl, "settings_public");
        let fx_direct = ctrl.handle_event(InputEvent::Select);
        assert!(fx_direct.save_config);
        assert!(ctrl.config.public);
        assert!(ctrl.ui.menu.confirm_dialog.is_none());
    }

    #[test]
    fn join_paste_submit_connect_and_profiler_toggle_work() {
        let mut ctrl = test_controller();
        ctrl.handle_event(InputEvent::ToggleOpen);
        assert!(ctrl.ui.menu.push_page("join"));

        // Direct Ctrl+V paste while join_address is highlighted saves `last_server`.
        let fx_paste = ctrl.handle_event(InputEvent::Paste(
            "  https://vice-demo.trycloudflare.com\r\n".into(),
        ));
        assert!(fx_paste.save_config);
        assert_eq!(ctrl.config.last_server, "https://vice-demo.trycloudflare.com");

        // Move past Password to Connect and trigger -> emits Join action.
        ctrl.handle_event(InputEvent::Down);
        ctrl.handle_event(InputEvent::Down);
        let fx_conn = ctrl.handle_event(InputEvent::Select);
        assert_eq!(
            fx_conn.session_action,
            Some(MenuSessionAction::Join(
                "https://vice-demo.trycloudflare.com".into(),
                None
            ))
        );

        // Toggle Profiler in Settings -> emits profiler_changed = Some(true) + save_config.
        ctrl.handle_event(InputEvent::Back); // back to root
        assert!(ctrl.ui.menu.push_page("settings"));
        select_row(&mut ctrl, "settings_profiler");
        let fx_prof = ctrl.handle_event(InputEvent::Select);
        assert!(fx_prof.save_config);
        assert_eq!(fx_prof.profiler_changed, Some(true));
        assert!(ctrl.config.profile);
    }

    #[test]
    fn about_page_displays_version_path_menu_status_owner_and_player_pos() {
        let mut ctrl = test_controller();
        ctrl.handle_event(InputEvent::ToggleOpen);
        assert!(ctrl.ui.menu.push_page("about"));

        ctrl.update_about(AboutSnapshot {
            load_path: r"C:\LarpCity\mods\GotTwoApplesMP.dll".into(),
            our_menu_detected: false,
            hookhub_owner: "GotTwoApplesMP (Standalone)".into(),
            player_pos: Some([10.25, 20.5, 30.75]),
        });

        let page = ctrl.ui.menu.page("about").expect("about page");
        let val = |id: &str| {
            page.items
                .iter()
                .find(|i| i.id == id)
                .and_then(MenuItem::right_text)
        };
        assert_eq!(val("about_version").as_deref(), Some("Vice Link 0.26.0"));
        // Technical rows (load path, hook owner, position) are not shown to players any more.
        for gone in ["about_load_path", "about_menu_detected", "about_hub_owner", "about_player_pos"] {
            assert!(val(gone).is_none(), "{gone} still on the About page");
        }
        assert!(val("about_credit").is_some(), "the required credit line must stay");
    }

    #[test]
    fn host_page_actions_direct_note_and_player_name_live_hud_update() {
        let mut ctrl = test_controller_with_tunnel(false);
        ctrl.handle_event(InputEvent::ToggleOpen);

        // Online -> Host a Free Roam Game: the host page with Co-op off.
        assert_eq!(ctrl.ui.menu.current_page().unwrap().selected_item().unwrap().id, "online");
        ctrl.handle_event(InputEvent::Select);
        assert_eq!(ctrl.ui.menu.current_page_id(), "online");
        select_row(&mut ctrl, "host_online");
        ctrl.config.coop = true;
        let fx = ctrl.handle_event(InputEvent::Select);
        assert!(fx.save_config && !ctrl.config.coop, "a free roam game");
        assert_eq!(ctrl.ui.menu.current_page_id(), "host");
        assert_eq!(ctrl.ui.menu.current_page().unwrap().title, "Host a Free Roam Game");
        let host_page = ctrl.ui.menu.current_page().unwrap();
        assert_eq!(host_page.items[0].id, "host_start");
        assert_eq!(
            host_page
                .items
                .iter()
                .find(|i| i.id == "host_note")
                .and_then(MenuItem::right_text)
                .as_deref(),
            Some(DIRECT_HOST_NOTE)
        );
        let fx_host = ctrl.handle_event(InputEvent::Select);
        assert_eq!(fx_host.session_action, Some(MenuSessionAction::StartHosting));
        ctrl.handle_event(InputEvent::Back);

        // Settings -> enable Preview HUD, then edit Player Name -> HUD updates immediately.
        assert!(ctrl.ui.menu.push_page("settings"));
        ctrl.preview_hud = true;
        ctrl.refresh_hud();
        assert_eq!(ctrl.ui.hud.top_left, "— ms · 1/8 · Host: Tide");

        // Selected item 0 is settings_name.
        ctrl.handle_event(InputEvent::Select); // begin edit
        assert!(ctrl.ui.is_typing_text());
        for _ in 0..4 {
            ctrl.handle_event(InputEvent::Backspace);
        }
        for ch in "Lucia".chars() {
            ctrl.handle_event(InputEvent::Char(ch));
        }
        let fx = ctrl.handle_event(InputEvent::Select);
        assert!(fx.save_config);
        assert_eq!(ctrl.config.player_name, "Lucia");
        assert_eq!(ctrl.ui.hud.top_left, "— ms · 1/8 · Host: Lucia");
    }

    #[test]
    fn empty_world_toggle_defaults_on_saves_and_updates_live_flag() {
        let mut ctrl = test_controller();
        let _g = LIVE_TOGGLES.lock().unwrap_or_else(|e| e.into_inner());
        assert!(ctrl.config.empty_world);
        assert!(crate::config::live_empty_world());

        ctrl.handle_event(InputEvent::ToggleOpen);
        assert!(ctrl.ui.menu.push_page("host_settings"));

        let page = ctrl.ui.menu.page("host_settings").expect("host settings page");
        let idx = page
            .items
            .iter()
            .position(|i| i.id == "settings_empty_world")
            .expect("settings_empty_world item");
        assert!(page.items[idx].label.ends_with("Empty World (no traffic / NPCs)"), "icon in front, same words");
        assert_eq!(page.items[idx].right_text().as_deref(), Some("On"));
        select_row(&mut ctrl, "settings_empty_world");

        // Toggle Off -> updates config, requests save, and flips live flag immediately.
        let fx_off = ctrl.handle_event(InputEvent::Select);
        assert!(fx_off.save_config);
        assert_eq!(fx_off.empty_world_changed, Some(false));
        assert!(!ctrl.config.empty_world);
        assert!(!crate::config::live_empty_world());

        // Toggle On -> restores config and live flag.
        let fx_on = ctrl.handle_event(InputEvent::Select);
        assert!(fx_on.save_config);
        assert_eq!(fx_on.empty_world_changed, Some(true));
        assert!(ctrl.config.empty_world);
        assert!(crate::config::live_empty_world());
    }

    #[test]
    fn players_page_shows_between_join_and_settings_only_while_connected_and_pops_on_kick() {
        let mut ctrl = test_controller();
        let root_ids = |c: &MpMenuController| -> Vec<String> {
            c.ui.menu
                .page("root")
                .unwrap()
                .items
                .iter()
                .map(|i| i.id.clone())
                .collect()
        };

        // Idle -> Players hidden.
        assert_eq!(root_ids(&ctrl), vec!["online", "coop", "me", "settings", "about"]);

        // Connecting -> Players still hidden.
        let connecting = SessionSnapshot {
            state: SessionState::Connecting {
                target: "127.0.0.1:27460".into(),
            },
            ..SessionSnapshot::default()
        };
        ctrl.sync_session(&connecting, &HostStatusSnapshot::idle(true), None);
        assert!(!root_ids(&ctrl).iter().any(|id| id == "players"));

        // Connected -> Players visible strictly between Join and Settings.
        let connected = SessionSnapshot {
            state: SessionState::Connected,
            local_player_id: 2,
            local_player_name: "Alex".into(),
            server_name: "Tide's game".into(),
            host_name: "Tide".into(),
            max_players: 8,
            player_count: 2,
            rtt_ms: Some(38),
            clock_offset_ms: 0,
            is_hosting: false,
            target_display: "127.0.0.1:27460".into(),
            roster: vec![
                RosterPlayer {
                    id: 1,
                    name: "Tide".into(),
                    ping_ms: 12,
                },
                RosterPlayer {
                    id: 2,
                    name: "Alex".into(),
                    ping_ms: 38,
                },
            ],
        };
        ctrl.sync_session(&connected, &HostStatusSnapshot::idle(true), None);
        // An Online session's own cards; the console and scoreboard are on the Players page.
        assert_eq!(root_ids(&ctrl), vec!["players", "me", "browser", "switch_coop", "settings", "leave"]);
        assert_eq!(ctrl.ui.menu.page("root").unwrap().title, "Tide's game");
        let players: Vec<String> = ctrl.ui.menu.page("players").unwrap().items.iter().map(|i| i.id.clone()).collect();
        assert_eq!(&players[..2], ["chat", "scoreboard"], "on top, before the players");
        // A guest: Host Rules is hidden (it changes nothing on someone else's server, 0.19.0).
        assert!(!ctrl.ui.menu.page("online").unwrap().items.iter().any(|i| i.id == "host_settings"));

        // Navigate into Players page, then simulate getting kicked by the host.
        ctrl.handle_event(InputEvent::ToggleOpen);
        assert!(ctrl.ui.menu.push_page("players"));
        assert_eq!(ctrl.ui.menu.current_page_id(), "players");

        let kicked = SessionSnapshot {
            state: SessionState::Disconnected {
                reason: KICKED_BY_HOST_REASON.into(),
            },
            ..SessionSnapshot::default()
        };
        ctrl.sync_session(
            &kicked,
            &HostStatusSnapshot::idle(true),
            Some(KICKED_BY_HOST_REASON),
        );

        // Players and Leave removed; menu popped out of Players back to root.
        assert_eq!(root_ids(&ctrl), vec!["online", "coop", "me", "settings", "about"]);
        assert!(ctrl.ui.menu.page("online").unwrap().items.iter().any(|i| i.id == "host_settings"));
        assert_eq!(ctrl.ui.menu.current_page_id(), "root");

        // Join status and HUD notice both show the exact kick reason.
        let join_status = ctrl
            .ui
            .menu
            .page("join")
            .unwrap()
            .items
            .iter()
            .find(|i| i.id == "join_status")
            .and_then(MenuItem::right_text);
        assert_eq!(join_status.as_deref(), Some(KICKED_BY_HOST_REASON));
        assert_eq!(ctrl.ui.hud.top_left, KICKED_BY_HOST_REASON);

        // Closing menu while HUD notice is still active keeps the kick notice visible on HUD.
        ctrl.handle_event(InputEvent::ToggleOpen);
        assert!(ctrl.ui.is_visible());
        assert_eq!(ctrl.ui.hud.top_left, KICKED_BY_HOST_REASON);

        // Once the HUD notice expires, HUD clears cleanly back to invisible (0 quads).
        ctrl.sync_session(&kicked, &HostStatusSnapshot::idle(true), None);
        assert!(!ctrl.ui.is_visible());
    }

    #[test]
    fn players_page_host_can_kick_others_not_self_and_non_host_is_read_only() {
        let _g = crate::phone::apps::tests::LOCK.lock().unwrap_or_else(|p| p.into_inner());
        // The staff badge is global: another test changing it would redraw this one's menu.
        let _g = crate::staff::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // 1. Host view: self marked (you) (host) & non-selectable, others offer Kick.
        let mut host_ctrl = test_controller();
        let host_snap = HostStatusSnapshot {
            active: true,
            use_tunnel: false,
            port: 27460,
            status_line: "Hosting on 127.0.0.1:27460".into(),
            note_line: DIRECT_HOST_NOTE.into(),
            share_link: Some("127.0.0.1:27460".into()),
            browser_line: None,
        };
        let mut host_session = SessionSnapshot {
            state: SessionState::Connected,
            local_player_id: 1,
            local_player_name: "Tide".into(),
            server_name: "Tide's game".into(),
            host_name: "Tide".into(),
            max_players: 8,
            player_count: 3,
            rtt_ms: Some(1),
            clock_offset_ms: 0,
            is_hosting: true,
            target_display: "127.0.0.1:27460".into(),
            roster: vec![
                RosterPlayer {
                    id: 1,
                    name: "Tide".into(),
                    ping_ms: 1,
                },
                RosterPlayer {
                    id: 2,
                    name: "Alex".into(),
                    ping_ms: 46,
                },
                RosterPlayer {
                    id: 3,
                    name: "Bob".into(),
                    ping_ms: 0,
                },
            ],
        };
        host_ctrl.sync_session(&host_session, &host_snap, None);

        // Open menu: Players is the first card of an Online session (no Tools here).
        host_ctrl.handle_event(InputEvent::ToggleOpen);
        let root: Vec<&str> = host_ctrl.ui.menu.page("root").unwrap().items.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(root, ["players", "me", "browser", "switch_coop", "host", "settings", "leave"], "hosting: Your Server too");
        host_ctrl.handle_event(InputEvent::Select);
        assert_eq!(host_ctrl.ui.menu.current_page_id(), "players");

        let players_page = host_ctrl.ui.menu.page("players").unwrap();
        assert_eq!(players_page.items.len(), 3 + 3, "chat, scoreboard and console, then 3 players");
        assert_eq!((players_page.items[0].id.as_str(), players_page.items[1].id.as_str(), players_page.items[2].id.as_str()), ("chat", "scoreboard", "console"));
        let rows = &players_page.items[3..];
        assert_eq!((rows[0].label.as_str(), rows[0].chip.clone(), rows[0].right_text().as_deref()), ("Tide", Some(("you, host".to_owned(), 3)), Some("1 ms")));
        assert!(
            !rows[0].is_selectable(),
            "host must not be able to select/kick themselves"
        );
        assert_eq!((rows[1].label.as_str(), rows[1].right_text().as_deref()), ("Alex", Some("46 ms >")));
        assert!(rows[1].is_selectable());
        assert_eq!(rows[2].label, "Bob");
        assert!(rows[2].is_selectable());
        // Initial cursor skips the console rows and non-selectable self and lands on Alex.
        assert_eq!(players_page.selected, 3 + 1);

        // Move to Bob and ensure a ping-only roster refresh preserves selection on Bob.
        host_ctrl.handle_event(InputEvent::Down);
        assert_eq!(host_ctrl.ui.menu.page("players").unwrap().selected, 3 + 2);
        host_session.roster[2].ping_ms = 64;
        host_ctrl.sync_session(&host_session, &host_snap, None);
        assert_eq!(host_ctrl.ui.menu.page("players").unwrap().selected, 3 + 2);
        assert_eq!(host_ctrl.ui.menu.page("players").unwrap().items[3 + 2].right_text().as_deref(), Some("64 ms >"));

        // Identical snapshot does not rebuild UI or bump generation.
        let gen_before = host_ctrl.ui.generation();
        host_ctrl.sync_session(&host_session, &host_snap, None);
        assert_eq!(host_ctrl.ui.generation(), gen_before);

        // Select Bob -> opens player_action page titled "Bob" offering "Kick".
        host_ctrl.handle_event(InputEvent::Select);
        assert_eq!(host_ctrl.ui.menu.current_page_id(), "player_action");
        let action_page = host_ctrl.ui.menu.page("player_action").unwrap();
        assert_eq!(action_page.title, "Bob");
        assert_eq!(action_page.selected_item().unwrap().id, "player_kick");
        assert_eq!(action_page.selected_item().unwrap().label, "Kick");

        // Trigger Kick -> emits KickPlayer(3, "Bob") and returns to Players page.
        let fx_kick = host_ctrl.handle_event(InputEvent::Select);
        assert_eq!(
            fx_kick.session_action,
            Some(MenuSessionAction::KickPlayer {
                player_id: 3,
                player_name: "Bob".into(),
            })
        );
        assert_eq!(host_ctrl.ui.menu.current_page_id(), "players");

        // Solo host (only self in roster) cannot open player_action or kick self.
        host_session.roster.retain(|p| p.id == 1);
        host_session.player_count = 1;
        host_ctrl.sync_session(&host_session, &host_snap, None);
        let page = host_ctrl.ui.menu.page("players").unwrap();
        assert_eq!(page.selected_item().unwrap().id, "chat", "no one else: the cursor goes to the chat, never self");
        assert!(!page.items[3].is_selectable());
        assert_eq!(host_ctrl.ui.menu.current_page_id(), "players");

        // 2. Non-host view: read-only list with (host), (you), and ping; Select does nothing.
        let mut guest_ctrl = test_controller();
        let guest_session = SessionSnapshot {
            state: SessionState::Connected,
            local_player_id: 2,
            local_player_name: "Alex".into(),
            server_name: "Tide's game".into(),
            host_name: "Tide".into(),
            max_players: 8,
            player_count: 3,
            rtt_ms: Some(42),
            clock_offset_ms: 0,
            is_hosting: false,
            target_display: "127.0.0.1:27460".into(),
            roster: vec![
                RosterPlayer {
                    id: 1,
                    name: "Tide".into(),
                    ping_ms: 12,
                },
                RosterPlayer {
                    id: 2,
                    name: "Alex".into(),
                    ping_ms: 42,
                },
                RosterPlayer {
                    id: 3,
                    name: "Bob".into(),
                    ping_ms: 0,
                },
            ],
        };
        guest_ctrl.sync_session(&guest_session, &HostStatusSnapshot::idle(false), None);
        guest_ctrl.handle_event(InputEvent::ToggleOpen);
        assert!(guest_ctrl.ui.menu.push_page("players"));

        let gpage = guest_ctrl.ui.menu.page("players").unwrap();
        assert_eq!(gpage.items.len(), 3 + 3, "chat, scoreboard and console, then 3 players");
        // Others open a Player page (friend actions) for guests too; the guest's own row stays a label.
        let rows = &gpage.items[3..];
        assert_eq!((rows[0].label.as_str(), rows[0].chip.clone(), rows[0].right_text().as_deref()), ("Tide", Some(("host".to_owned(), 4)), Some("12 ms >")));
        assert_eq!((rows[1].label.as_str(), rows[1].chip.clone()), ("Alex", Some(("you".to_owned(), 3))));
        assert_eq!(rows[1].right_text().as_deref(), Some("42 ms"));
        assert!(!rows[1].is_selectable());
        assert_eq!(rows[2].label, "Bob");

        // Opening another player as a guest never offers Kick.
        let fx_guest = guest_ctrl.handle_event(InputEvent::Select);
        assert_eq!(fx_guest.session_action, None);
        assert_eq!(guest_ctrl.ui.menu.current_page_id(), "player_action");
        let apage = guest_ctrl.ui.menu.page("player_action").unwrap();
        assert!(apage.items.iter().all(|i| i.id != "player_kick"), "guest must not see Kick");
    }

    #[test]
    fn a_rebuilt_player_page_keeps_the_cursor_on_the_same_item() {
        let mut page = MenuPage::new("player_action", "Bob", vec![
            MenuItem::label("player_action_ping", "Ping", "40 ms"),
            MenuItem::action("player_friend", "Add Friend"),
            MenuItem::action("player_teleport", "Teleport to Player"),
            MenuItem::action("player_duel", "Challenge to 1v1"),
        ]);
        page.selected = 3;
        let prev = page.selected_item().map(|i| i.id.clone());
        // The roster refresh (new ping) rebuilds the items: the cursor stays on 1v1.
        page.items = vec![
            MenuItem::label("player_action_ping", "Ping", "42 ms"),
            MenuItem::action("player_friend", "Add Friend"),
            MenuItem::action("player_teleport", "Teleport to Player"),
            MenuItem::action("player_duel", "In a 1v1 with you"),
        ];
        assert!(reselect(&mut page, prev.as_deref()));
        assert_eq!(page.selected_item().unwrap().id, "player_duel");
        // An item that went away (or a label) is not selected: the caller picks the first row.
        assert!(!reselect(&mut page, Some("player_kick")));
        assert!(!reselect(&mut page, Some("player_action_ping")));
        assert!(!reselect(&mut page, None));
    }

    #[test]
    fn home_switch_host_and_story_cards() {
        let mut ctrl = test_controller();
        ctrl.handle_event(InputEvent::ToggleOpen);

        // Co-op Story -> Host a Co-op Game: the host page with Co-op on.
        select_row(&mut ctrl, "coop");
        ctrl.handle_event(InputEvent::Select);
        assert_eq!(ctrl.ui.menu.current_page_id(), "coop");
        let ids: Vec<&str> = ctrl.ui.menu.current_page().unwrap().items.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, ["story_char", "browser", "join", "host_coop_game", "saves"]);
        select_row(&mut ctrl, "host_coop_game");
        ctrl.config.coop = false;
        let fx = ctrl.handle_event(InputEvent::Select);
        assert!(fx.save_config && ctrl.config.coop);
        assert_eq!(ctrl.ui.menu.current_page_id(), "host");
        let toggle = ctrl.ui.menu.page("host").unwrap().items.iter().find(|i| i.id == "host_coop").unwrap().kind.clone();
        assert!(matches!(toggle, MenuItemKind::Toggle { value: true, .. }));
        assert!(ctrl.ui.menu.page("host").unwrap().items.iter().any(|i| i.id == "host_rules"));
        ctrl.handle_event(InputEvent::Back);

        // Story Character: every card free and pickable while nothing is known.
        select_row(&mut ctrl, "story_char");
        ctrl.handle_event(InputEvent::Select);
        assert_eq!(ctrl.ui.menu.current_page_id(), "story_char");
        assert_eq!(ctrl.ui.menu.current_page().unwrap().enter_hint.as_deref(), Some("Play as"));
        ctrl.handle_event(InputEvent::Right);
        assert_eq!(ctrl.handle_event(InputEvent::Select).session_action, Some(MenuSessionAction::PickStory(1)));

        // In an Online session, Switch to Co-op leaves first and lands on the Co-op page.
        let connected = SessionSnapshot {
            state: SessionState::Connected,
            local_player_id: 1,
            local_player_name: "Tide".into(),
            server_name: "Sunset".into(),
            roster: vec![RosterPlayer { id: 1, name: "Tide".into(), ping_ms: 1 }],
            ..SessionSnapshot::default()
        };
        ctrl.ui.with_menu_mut(|m| {
            m.open_menu();
            m.page_stack = vec!["root".into(), "online".into(), "browser".into()];
        });
        ctrl.sync_session(&connected, &HostStatusSnapshot::idle(true), None);
        assert!(!ctrl.ui.menu.is_open(), "a join that works closes the menu");
        assert_eq!(ctrl.ui.menu.page_stack, ["root"], "and it opens next on the main menu");
        assert!(ctrl.take_notes().iter().any(|n| n.starts_with("[menu] connected: menu closed")));
        assert_eq!(item(&ctrl, "root", "players").chip, Some(("1 here".into(), 4)));
        ctrl.ui.with_menu_mut(|m| {
            m.page_stack = vec!["root".into()];
            m.open_menu();
        });
        select_row(&mut ctrl, "switch_coop");
        let fx = ctrl.handle_event(InputEvent::Select);
        assert_eq!(fx.session_action, Some(MenuSessionAction::Leave));
        assert_eq!(ctrl.ui.menu.page_stack, ["root", "coop"]);
        ctrl.sync_session(&SessionSnapshot::default(), &HostStatusSnapshot::idle(true), None);
        assert_eq!(ctrl.ui.menu.current_page_id(), "coop", "still there once the session ended");
    }

    #[test]
    fn news_panel_feed_fallback_picture_and_once_a_minute() {
        let mut ctrl = test_controller();
        assert!(!ctrl.ui.menu.news.items.is_empty(), "this version's notes before any fetch");
        assert_eq!(ctrl.ui.menu.news.installed, MP_VERSION);

        // Opening the list asks for the news; Refresh within a minute does not.
        assert!(open_browser(&mut ctrl).refresh_news);
        select_row(&mut ctrl, "browser_refresh");
        let fx = ctrl.handle_event(InputEvent::Select);
        assert!(fx.refresh_browser && !fx.refresh_news);
        ctrl.browser_news_asked_long_ago();
        assert!(ctrl.handle_event(InputEvent::Select).refresh_news);

        // A feed with a picture: the text shows now, the picture only once it is on the GPU.
        let feed = crate::news::parse(200, br#"{"version_latest":"0.27.0","items":[{"date":"2026-12-14","title":"New menus","lines":["Online, Co-op Story, Me"],"image":"menus"},{"date":"2026-12-01","title":"Older","lines":[]}]}"#).unwrap();
        let (seq, id) = ctrl.apply_news(Ok(feed)).expect("a picture to fetch");
        assert_eq!(id, "menus");
        let news = &ctrl.ui.menu.news;
        assert_eq!((news.latest.as_str(), news.items.len(), news.error.as_str()), ("0.27.0", 2, ""));
        assert!(news.update_available());
        assert_eq!(news.items[0].image, None);
        ctrl.news_image_ready(seq.wrapping_add(1));
        assert_eq!(ctrl.ui.menu.news.items[0].image, None, "an older feed's picture is not used");
        ctrl.news_image_ready(seq);
        assert_eq!(ctrl.ui.menu.news.items[0].image, Some(vicelink_mp_ui::icons::NEWS_IMAGE_KEY));

        // Failed: this version's notes, and why.
        assert_eq!(ctrl.apply_news(Err("timed out".into())), None);
        let news = &ctrl.ui.menu.news;
        assert_eq!(news.error, "timed out");
        assert_eq!(news.items, crate::news::builtin());
        ctrl.news_image_ready(seq);
        assert!(ctrl.ui.menu.news.items.iter().all(|i| i.image.is_none()));
    }

    #[test]
    fn coop_servers_say_so_in_the_list() {
        let mut e: ListedServer = serde_json::from_str(
            r#"{"server_id":"a","name":"Story","host_name":"H","players":1,"max_players":4,"mp_version":"x","proto_version":3,"address":"1.2.3.4:1","uses_tunnel":false}"#,
        )
        .unwrap();
        assert!(!format_browser_row(&e, None).label.contains("Co-op"));
        e.entry.coop = true;
        assert!(format_browser_row(&e, None).label.contains("Co-op"));
    }

    fn make_entry(id: &str, name: &str, host: &str, players: u16, max: u16, ver: &str, addr: &str) -> ListedServer {
        ListedServer {
            entry: MasterServerEntry {
                server_id: id.into(),
                name: name.into(),
                host_name: host.into(),
                players,
                max_players: max,
                mp_version: ver.into(),
                proto_version: u32::from(vicelink_mp_proto::PROTO_VERSION),
                address: addr.into(),
                uses_tunnel: addr.starts_with("https://"),
                coop: false,
                region: None,
                last_seen: 1_700_000_000,
                server_key: None,
            },
            listing: Default::default(),
        }
    }

    fn browser_entry(ctrl: &MpMenuController, idx: usize) -> UiServerEntry {
        let page = ctrl.ui.menu.page("browser").unwrap();
        match &page.items.iter().find(|i| i.id == format!("browser_server_{idx}")).expect("row shown").kind {
            MenuItemKind::ServerRow(e) => e.clone(),
            other => panic!("not a server row: {other:?}"),
        }
    }

    /// Home -> Online -> Server Browser.
    fn open_browser(ctrl: &mut MpMenuController) -> MenuSideEffects {
        ctrl.handle_event(InputEvent::ToggleOpen);
        select_row(ctrl, "online");
        ctrl.handle_event(InputEvent::Select);
        select_row(ctrl, "browser");
        ctrl.handle_event(InputEvent::Select)
    }

    fn item<'a>(ctrl: &'a MpMenuController, page: &str, id: &str) -> &'a MenuItem {
        ctrl.ui.menu.page(page).unwrap().items.iter().find(|i| i.id == id).unwrap_or_else(|| panic!("{id} on {page}"))
    }

    fn status(ctrl: &MpMenuController) -> String {
        item(ctrl, "browser", "browser_status").label.clone()
    }

    impl MpMenuController {
        fn click_star_fx(&mut self, item: usize) -> MenuSideEffects {
            let mut fx = MenuSideEffects::default();
            self.click_star(item, &mut fx);
            fx
        }
    }

    /// The browser's toolbar, its quick chips and the status line, before the server rows.
    const BROWSER_HEAD_IDS: [&str; 11] =
        ["browser_search", "browser_refresh", "browser_sort", "browser_filters", "browser_quick", "browser_view", "bq_space", "bq_version", "bq_password", "bq_ping", "browser_status"];
    const HEAD: usize = BROWSER_HEAD_IDS.len();

    #[test]
    fn browser_rows_status_details_copy_and_join() {
        let mut ctrl = test_controller();
        // Open Server Browser -> triggers refresh_browser & shows Loading.
        let fx_open = open_browser(&mut ctrl);
        assert!(fx_open.refresh_browser);
        assert_eq!(ctrl.ui.menu.current_page_id(), "browser");
        let page = ctrl.ui.menu.page("browser").unwrap();
        assert!(page.split);
        let ids: Vec<&str> = page.items.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, BROWSER_HEAD_IDS, "toolbar, the quick chips, then the status");
        assert_eq!(status(&ctrl), "Loading");
        assert!(item(&ctrl, "root", "online").chip.is_none(), "no count before a list");

        ctrl.apply_browser_result(Ok(vec![]));
        assert_eq!(status(&ctrl), "No public servers right now \u{00B7} updated just now");
        assert!(ctrl.take_ping_targets().unwrap().1.is_empty());
        ctrl.apply_browser_result(Err("timed out".into()));
        assert_eq!(status(&ctrl), "Couldn't reach the server list: timed out");
        assert!(ctrl.take_ping_targets().is_none(), "nothing to ping after an error");
        assert!(item(&ctrl, "online", "browser").chip.is_none(), "no count after an error");

        // Pressing Refresh triggers another fetch.
        select_row(&mut ctrl, "browser_refresh");
        let fx_ref = ctrl.handle_event(InputEvent::Select);
        assert!(fx_ref.refresh_browser);
        assert_eq!(status(&ctrl), "0 servers up \u{00B7} 0 players online \u{00B7} updating", "a list came before: no Loading");

        let older = "0.1.0"; // same major as ours: it joins, with a reason
        let mut servers = vec![
            make_entry("01", "Full Lobby", "Alice", 8, 8, MP_VERSION, "https://full-room.trycloudflare.com"),
            make_entry("02", "Tide's\n\x00 session", "Tide\u{202E}", 3, 8, MP_VERSION, "https://tide-room.trycloudflare.com"),
            make_entry("03", "Older Build", "Bob", 2, 8, older, "203.0.113.5:27460"),
        ];
        servers[1].entry.server_key = Some("ab".repeat(32));
        servers[1].listing.description = Some("Chill drives".into());
        servers[1].listing.uptime_s = Some(2 * 3600 + 300);
        ctrl.apply_browser_result(Ok(servers));
        assert_eq!(item(&ctrl, "root", "online").chip, Some(("3 servers".into(), 4)), "home card counts the list");
        assert_eq!(item(&ctrl, "online", "browser").chip, Some(("3 servers".into(), 4)));

        let page = ctrl.ui.menu.page("browser").unwrap();
        assert_eq!(status(&ctrl), "3 servers up \u{00B7} 13 players online \u{00B7} updated just now");
        assert_eq!(item(&ctrl, "browser", "browser_filters").detail, "", "no filters on");
        let rows: Vec<&str> = page.items[HEAD..].iter().map(|i| i.label.as_str()).collect();
        // Best ping first; nothing is measured yet, so the list's order stays.
        assert_eq!(rows, ["Full Lobby   8/8   Alice (full)", "Tide's session   3/8   Tide", &format!("Older Build   2/8   Bob (v{older})")]);
        assert!(page.items[HEAD..].iter().all(MenuItem::is_selectable), "every server shows its details, a full one too");
        let full = browser_entry(&ctrl, 0);
        assert_eq!((full.badge.as_str(), full.badge_level), ("Full", 2));
        assert!(full.details.cannot_join);
        assert_eq!(full.details.reason, "Server is full (8/8)");
        assert_eq!((browser_entry(&ctrl, 2).badge.as_str(), browser_entry(&ctrl, 2).badge_level), ("Older server", 1));
        let tide = browser_entry(&ctrl, 1);
        assert_eq!(tide.ping_ms, 0, "not measured yet");
        assert_eq!(tide.details.ping_note, "measuring...");
        assert_eq!((tide.details.description.as_str(), tide.details.uptime.as_str()), ("Chill drives", "2 h 5 min"));

        // Every listed server is pinged once per list.
        let (round, targets) = ctrl.take_ping_targets().expect("ping round");
        assert_eq!(targets.iter().map(|(i, _)| *i).collect::<Vec<_>>(), vec![0, 1, 2]);
        assert!(ctrl.take_ping_targets().is_none());
        ctrl.apply_ping(round, 1, (crate::net::probe::Ping::Ms(42), None));
        ctrl.apply_ping(round.wrapping_sub(1), 2, (crate::net::probe::Ping::Ms(9), None));
        assert_eq!(browser_entry(&ctrl, 1).ping_ms, 42);
        assert_eq!(browser_entry(&ctrl, 1).details.ping_note, "", "the panel shows the number");
        assert_eq!(ctrl.browser_rows()[2].ping, None, "an older round's answer is dropped");
        assert_eq!(ctrl.ui.menu.page("browser").unwrap().items[HEAD].id, "browser_server_1", "measured first");

        // Right on a row copies its link (the tunnel link here), Enter joins with the listed key.
        select_row(&mut ctrl, "browser_server_1");
        let fx_copy = ctrl.handle_event(InputEvent::Right);
        assert_eq!(fx_copy.session_action, Some(MenuSessionAction::CopyAddress("https://tide-room.trycloudflare.com".into())));
        ctrl.set_browser_note("Copied");
        assert_eq!(status(&ctrl), "Copied");
        let fx_join = ctrl.handle_event(InputEvent::Select);
        assert_eq!(
            fx_join.session_action,
            Some(MenuSessionAction::Join("https://tide-room.trycloudflare.com".into(), Some([0xab; 32])))
        );
        assert!(fx_join.save_config && fx_join.menu_closed && !ctrl.ui.menu.is_open());
        assert_eq!(ctrl.config.last_server, "https://tide-room.trycloudflare.com");

        // Reopened on the list: fetched again, the rows (and pings) stay until the answer.
        let fx_back = ctrl.handle_event(InputEvent::ToggleOpen);
        assert_eq!(ctrl.ui.menu.current_page_id(), "browser");
        assert!(fx_back.refresh_browser);
        assert_eq!(browser_entry(&ctrl, 1).ping_ms, 42);

        // A full server: Enter does nothing (the panel says why); Copy still works.
        select_row(&mut ctrl, "browser_server_0");
        assert_eq!(ctrl.handle_event(InputEvent::Select).session_action, None);
        assert_eq!(ctrl.ui.menu.current_page_id(), "browser");
        let fx_copy = ctrl.handle_event(InputEvent::Right);
        assert_eq!(fx_copy.session_action, Some(MenuSessionAction::CopyAddress("https://full-room.trycloudflare.com".into())));

        // The older direct server joins without a listed key (trust on first use); Copy gives
        // the address its owner published.
        select_row(&mut ctrl, "browser_server_2");
        assert_eq!(ctrl.handle_event(InputEvent::Right).session_action, Some(MenuSessionAction::CopyAddress("203.0.113.5:27460".into())));
        let fx_direct = ctrl.handle_event(InputEvent::Select);
        assert_eq!(fx_direct.session_action, Some(MenuSessionAction::Join("203.0.113.5:27460".into(), None)));

        // Leaving the list another way: the next visit fetches it again.
        ctrl.handle_event(InputEvent::ToggleOpen);
        ctrl.handle_event(InputEvent::Back);
        assert_eq!(ctrl.ui.menu.current_page_id(), "online");
        select_row(&mut ctrl, "browser");
        assert!(ctrl.handle_event(InputEvent::Select).refresh_browser);
    }

    #[test]
    fn browser_in_a_session_marks_this_server_and_asks_before_switching() {
        let mut ctrl = test_controller();
        ctrl.config.last_server = "https://tide-room.trycloudflare.com".into();
        let mut session = SessionSnapshot {
            state: SessionState::Connected,
            local_player_id: 2,
            server_name: "Tide's game".into(),
            roster: vec![RosterPlayer { id: 2, name: "Alex".into(), ping_ms: 30 }],
            ..SessionSnapshot::default()
        };
        ctrl.sync_session(&session, &HostStatusSnapshot::idle(true), None);

        // Home -> Server Browser, straight from the session's own cards.
        ctrl.handle_event(InputEvent::ToggleOpen);
        select_row(&mut ctrl, "browser");
        assert!(ctrl.handle_event(InputEvent::Select).refresh_browser);
        assert_eq!(ctrl.ui.menu.current_page_id(), "browser");
        ctrl.apply_browser_result(Ok(vec![
            make_entry("01", "Tide's game", "Tide", 2, 8, MP_VERSION, "https://tide-room.trycloudflare.com"),
            make_entry("02", "Sunset", "Kai", 1, 8, MP_VERSION, "203.0.113.5:27460"),
        ]));
        let here = browser_entry(&ctrl, 0);
        assert_eq!((here.badge.as_str(), here.details.reason.as_str()), ("You are here", "You are playing on this server now"));
        assert_ne!(browser_entry(&ctrl, 1).badge, "You are here");

        // Enter on this server: nothing but a note.
        select_row(&mut ctrl, "browser_server_0");
        let fx = ctrl.handle_event(InputEvent::Select);
        assert_eq!(fx.session_action, None);
        assert!(ctrl.ui.menu.confirm_dialog.is_none());
        assert_eq!(status(&ctrl), "You are already on this server");

        // Another server asks first (Cancel by default); Cancel stays here.
        select_row(&mut ctrl, "browser_server_1");
        assert_eq!(ctrl.handle_event(InputEvent::Select).session_action, None);
        let dlg = ctrl.ui.menu.confirm_dialog.as_ref().expect("asks first");
        assert_eq!(dlg.message, "Leave Tide's game and join Sunset?");
        assert!(!dlg.selected_confirm);
        assert_eq!(ctrl.handle_event(InputEvent::Select).session_action, None);
        assert!(ctrl.ui.menu.is_open());

        // Confirmed: one Join (the runtime leaves this session first), menu closed.
        ctrl.handle_event(InputEvent::Select);
        ctrl.handle_event(InputEvent::Right);
        let fx = ctrl.handle_event(InputEvent::Select);
        assert_eq!(fx.session_action, Some(MenuSessionAction::Join("203.0.113.5:27460".into(), None)));
        assert!(fx.menu_closed && !ctrl.ui.menu.is_open());

        // Hosting: our own row is marked by our link, and the confirm says the server stops.
        session.is_hosting = true;
        let host = HostStatusSnapshot { active: true, share_link: Some("https://tide-room.trycloudflare.com".into()), ..HostStatusSnapshot::idle(true) };
        ctrl.config.last_server = "203.0.113.5:27460".into();
        ctrl.sync_session(&session, &host, None);
        ctrl.handle_event(InputEvent::ToggleOpen);
        ctrl.ui.with_menu_mut(|m| m.page_stack = vec!["root".into(), "browser".into()]);
        ctrl.apply_browser_result(Ok(vec![
            make_entry("01", "Tide's game", "Tide", 2, 8, MP_VERSION, "https://tide-room.trycloudflare.com"),
            make_entry("02", "Sunset", "Kai", 1, 8, MP_VERSION, "203.0.113.5:27460"),
        ]));
        assert_eq!(browser_entry(&ctrl, 0).badge, "You are here");
        // Our own server answers the LAN broadcast on two of this PC's addresses: no new rows,
        // the "You are here" row gets the LAN mark.
        let rows_before = ctrl.browser_rows().len();
        let own = |ip: &str| (format!("{ip}:{}", ctrl.config.server_port).parse::<std::net::SocketAddr>().unwrap(), crate::net::probe::Ping::Ms(1), vicelink_mp_proto::InfoResponse { server_name: "Tide's game".into(), max_players: 8, mp_version: MP_VERSION.into(), ..Default::default() });
        let found = vec![own("127.0.0.1"), own("127.0.0.1")];
        ctrl.apply_lan(Ok(found));
        assert_eq!(ctrl.browser_rows().len(), rows_before, "our own server is not listed again");
        assert!(ctrl.browser_rows()[0].lan, "the row we host is marked LAN");
        select_row(&mut ctrl, "browser_server_1");
        ctrl.handle_event(InputEvent::Select);
        let dlg = ctrl.ui.menu.confirm_dialog.as_ref().expect("asks first");
        assert!(dlg.message.contains("your server stops and everyone on it is disconnected"), "{}", dlg.message);
        ctrl.handle_event(InputEvent::Right);
        assert_eq!(ctrl.handle_event(InputEvent::Select).session_action, Some(MenuSessionAction::Join("203.0.113.5:27460".into(), None)));

        // Out of the session: no mark, Enter joins straight away.
        ctrl.sync_session(&SessionSnapshot::default(), &HostStatusSnapshot::idle(true), None);
        assert_ne!(browser_entry(&ctrl, 0).badge, "You are here");
    }

    #[test]
    fn browser_one_list_sort_and_filters() {
        let mut ctrl = test_controller();
        open_browser(&mut ctrl);
        let many: Vec<ListedServer> = (0..45)
            .map(|i| make_entry(&format!("{i:032x}"), &format!("Room #{i:02}"), "Host", (i % 5) as u16, 8, MP_VERSION, "203.0.113.10:27460"))
            .collect();
        ctrl.apply_browser_result(Ok(many));
        assert_eq!(ctrl.browser_rows().len(), 45, "no cap");
        let ids = |ctrl: &MpMenuController| ctrl.ui.menu.page("browser").unwrap().items.iter().map(|i| i.id.clone()).collect::<Vec<_>>();
        let page = ctrl.ui.menu.page("browser").unwrap();
        assert_eq!(page.items.len(), HEAD + 45, "one scrolling list, no pages");
        assert!(page.items[HEAD].label.starts_with("Room #00"));

        // Pinged: only the first MAX_TARGETS; the rest say why.
        let (round, targets) = ctrl.take_ping_targets().unwrap();
        assert_eq!(targets.len(), 45.min(crate::net::probe::MAX_TARGETS));
        ctrl.apply_ping(round, 4, (crate::net::probe::Ping::Ms(15), None));
        ctrl.apply_ping(round, 9, (crate::net::probe::Ping::Ms(30), None));
        assert_eq!(&ids(&ctrl)[HEAD..HEAD + 2], ["browser_server_4", "browser_server_9"], "best ping is the default sort");

        // The toolbar's Sort: Left/Right on it.
        select_row(&mut ctrl, "browser_sort");
        ctrl.handle_event(InputEvent::Right);
        assert_eq!(&ids(&ctrl)[HEAD..HEAD + 2], ["browser_server_9", "browser_server_4"], "worst ping; unmeasured still last");
        ctrl.handle_event(InputEvent::Right);
        assert!(ctrl.browser_rows()[usize::from(ids(&ctrl)[HEAD]["browser_server_".len()..].parse::<u8>().unwrap())].players == 4, "most players");
        let mut fx = MenuSideEffects::default();
        ctrl.apply_action(UiAction::ChoiceChanged { id: "browser_sort".into(), index: 0, value: "Best ping".into() }, &mut fx);

        // Filters page: search, hide, joinable only, tag; summed up next to Filters.
        ctrl.apply_action(UiAction::TextSubmitted { id: "bf_search".into(), value: "room #4".into() }, &mut fx);
        assert_eq!(status(&ctrl), "5 shown \u{00B7} 45 servers up \u{00B7} 90 players online \u{00B7} just now");
        assert_eq!(item(&ctrl, "browser", "browser_filters").detail, "\"room #4\"");
        ctrl.apply_action(UiAction::TextSubmitted { id: "bf_search".into(), value: String::new() }, &mut fx);
        ctrl.apply_action(UiAction::ToggleChanged { id: "bf_hide_empty".into(), value: true }, &mut fx);
        assert_eq!(status(&ctrl), "36 shown \u{00B7} 45 servers up \u{00B7} 90 players online \u{00B7} just now");
        ctrl.apply_action(UiAction::ChoiceChanged { id: "bf_tag".into(), index: 1, value: "roleplay".into() }, &mut fx);
        assert_eq!(status(&ctrl), "0 shown \u{00B7} 45 servers up \u{00B7} 90 players online \u{00B7} just now");
        assert_eq!(item(&ctrl, "browser", "browser_filters").detail, "roleplay, Hide empty");
        assert!(!ctrl.ui.menu.page("browser_filters").unwrap().items.iter().any(|i| i.id == "bf_sort"), "sort lives in the toolbar");
        assert!(fx.session_action.is_none() && !fx.refresh_browser);
    }

    #[test]
    fn browser_favourites_recent_quick_join_lan_and_auto_refresh() {
        use crate::net::probe::Ping;
        use vicelink_mp_proto::{InfoResponse, ServerStatus};
        let mut ctrl = test_controller();
        ctrl.config.favourite_servers.clear();
        ctrl.config.recent_servers = vec!["198.51.100.9:27460".into()];
        open_browser(&mut ctrl);
        let list = vec![
            make_entry("01", "Quiet", "Ann", 1, 8, MP_VERSION, "203.0.113.1:27460"),
            make_entry("02", "Busy", "Bob", 5, 8, MP_VERSION, "203.0.113.2:27460"),
        ];
        ctrl.apply_browser_result(Ok(list.clone()));
        // The recent server the list doesn't show is asked directly (row 2), not shown under All yet.
        let (round, targets) = ctrl.take_ping_targets().unwrap();
        assert_eq!(targets.iter().map(|(i, a)| (*i, a.as_str())).collect::<Vec<_>>(), [(0, "203.0.113.1:27460"), (1, "203.0.113.2:27460"), (2, "198.51.100.9:27460")]);
        assert_eq!(item(&ctrl, "browser", "browser_view").right_text().as_deref(), Some("All 2"));
        let MenuItemKind::Choice { options, .. } = &item(&ctrl, "browser", "browser_view").kind else { panic!() };
        assert_eq!(options, &["All 2", "Favourites 0", "Recent 1", "On my network 0"]);
        assert_eq!(status(&ctrl), "2 servers up \u{00B7} 6 players online \u{00B7} updated just now");

        // Answers: ping and the server's own status (names for the panel and the search).
        let answer = |players: u8, names: &[&str]| InfoResponse {
            server_name: "Saved One".into(),
            players,
            max_players: 8,
            mp_version: MP_VERSION.into(),
            status: Some(ServerStatus { pvp: true, player_names: names.iter().map(|n| (*n).to_owned()).collect(), ..Default::default() }),
            ..Default::default()
        };
        ctrl.apply_ping(round, 0, (Ping::Ms(70), Some(answer(1, &["Ann"]))));
        ctrl.apply_ping(round, 1, (Ping::Ms(60), Some(answer(6, &["Bob", "Cy", "Di", "Ed", "Flo", "Gus"]))));
        ctrl.apply_ping(round, 2, (Ping::Ms(20), Some(answer(2, &["Hal", "Ivy"]))));
        let busy = browser_entry(&ctrl, 1);
        assert_eq!((busy.players, busy.details.pvp, busy.details.player_names.len()), (6, Some(true), 6), "live count and names");
        assert_eq!(ctrl.browser_rows()[2].name, "Saved One", "a saved server names itself once it answers");
        assert_eq!(status(&ctrl), "3 servers up \u{00B7} 9 players online \u{00B7} updated just now");
        let mut fx = MenuSideEffects::default();
        ctrl.apply_action(UiAction::TextSubmitted { id: "browser_search".into(), value: "ivy".into() }, &mut fx);
        assert_eq!(&ctrl.ui.menu.page("browser").unwrap().items[HEAD].id, "browser_server_2", "found by a player's name");
        ctrl.apply_action(UiAction::TextSubmitted { id: "browser_search".into(), value: String::new() }, &mut fx);

        // Left on a row stars it (saved), again unstars; the Favourites chip shows only starred.
        select_row(&mut ctrl, "browser_server_1");
        let fx_star = ctrl.handle_event(InputEvent::Left);
        assert!(fx_star.save_config);
        assert_eq!(ctrl.config.favourite_servers, vec!["203.0.113.2:27460".to_owned()]);
        assert!(browser_entry(&ctrl, 1).details.favourite);
        assert_eq!(ctrl.ui.menu.current_page().unwrap().selected_item().unwrap().id, "browser_server_1", "the selection stays");
        ctrl.apply_action(UiAction::ChoiceChanged { id: "browser_view".into(), index: 1, value: String::new() }, &mut fx);
        let shown: Vec<String> = ctrl.ui.menu.page("browser").unwrap().items[HEAD..].iter().map(|i| i.id.clone()).collect();
        assert_eq!(shown, ["browser_server_1"]);
        // A click on a segment picks it (here: Recent), as Left/Right would.
        let view_at = BROWSER_HEAD_IDS.iter().position(|i| *i == "browser_view").unwrap();
        ctrl.click_option(view_at, 2);
        let shown: Vec<String> = ctrl.ui.menu.page("browser").unwrap().items[HEAD..].iter().map(|i| i.id.clone()).collect();
        assert_eq!(shown, ["browser_server_2"]);
        // A click on a row's star stars it (no join).
        let star_at = HEAD;
        assert_eq!(ctrl.click_star_fx(star_at).session_action, None);
        assert!(ctrl.config.favourite_servers.contains(&"198.51.100.9:27460".to_owned()));
        ctrl.click_star_fx(star_at);
        ctrl.apply_action(UiAction::ChoiceChanged { id: "browser_view".into(), index: 0, value: String::new() }, &mut fx);
        // The quick chips combine (Has space + Under 80 ms).
        ctrl.apply_action(UiAction::ToggleChanged { id: "bq_ping".into(), value: true }, &mut fx);
        assert_eq!(ctrl.ui.menu.page("browser").unwrap().items.len(), HEAD + 3);
        ctrl.apply_action(UiAction::ToggleChanged { id: "bq_ping".into(), value: false }, &mut fx);

        // Quick Join: asks with the reason, Enter on Join joins and the server becomes recent.
        select_row(&mut ctrl, "browser_quick");
        assert_eq!(ctrl.handle_event(InputEvent::Select).session_action, None);
        let dlg = ctrl.ui.menu.confirm_dialog.as_ref().expect("asks first");
        assert_eq!(dlg.message, "Saved One: 20 ms, 2 of 8, same version");
        assert!(dlg.selected_confirm, "Join is the default button");
        let fx_join = ctrl.handle_event(InputEvent::Select);
        assert_eq!(fx_join.session_action, Some(MenuSessionAction::Join("198.51.100.9:27460".into(), None)));
        assert!(fx_join.save_config);
        assert_eq!(ctrl.config.recent_servers[0], "198.51.100.9:27460");

        // Back on the list: the Ping range seen is kept; a failed fetch keeps the rows.
        ctrl.handle_event(InputEvent::ToggleOpen);
        ctrl.apply_browser_result(Ok(list));
        let (round, _) = ctrl.take_ping_targets().unwrap();
        assert_eq!(browser_entry(&ctrl, 1).ping_ms, 60, "the last ping shows until the new one");
        ctrl.apply_ping(round, 1, (Ping::Ms(90), None));
        assert_eq!(browser_entry(&ctrl, 1).details.ping_range, "60-90 ms seen");
        ctrl.apply_browser_result(Err("timed out".into()));
        assert_eq!(ctrl.browser_rows().len(), 3);
        assert_eq!(status(&ctrl), "Couldn't reach the server list: timed out");

        // On my network: a server off the list joins it at the end, marked LAN.
        assert!(ctrl.take_lan_scan(), "every refresh asks for one broadcast");
        assert!(!ctrl.take_lan_scan());
        let lan: std::net::SocketAddr = "192.168.1.20:27460".parse().unwrap();
        ctrl.apply_lan(Ok(vec![(lan, Ping::Ms(1), InfoResponse { server_name: "Garage PC".into(), players: 0, max_players: 4, mp_version: MP_VERSION.into(), ..Default::default() })]));
        let r = ctrl.browser_rows().last().unwrap();
        assert_eq!((r.name.as_str(), r.lan, r.origin), ("Garage PC", true, crate::menu::browser::Origin::Lan));
        let MenuItemKind::Choice { options, .. } = &item(&ctrl, "browser", "browser_view").kind else { panic!() };
        assert_eq!(options[3], "On my network 1");

        // Auto refresh: nothing before 30 s; then one fetch, never a second while it runs.
        let mut fx = MenuSideEffects::default();
        ctrl.browser_tick(std::time::Instant::now(), &mut fx);
        assert!(!fx.refresh_browser);
        ctrl.browser_asked_long_ago();
        ctrl.browser_tick(std::time::Instant::now(), &mut fx);
        assert!(fx.refresh_browser);
        let mut fx = MenuSideEffects::default();
        ctrl.browser_asked_long_ago();
        ctrl.browser.loading = true;
        ctrl.browser_tick(std::time::Instant::now(), &mut fx);
        assert!(!fx.refresh_browser, "one at a time");
    }

    #[test]
    fn locked_server_asks_for_the_password_and_a_ban_is_remembered() {
        let mut ctrl = test_controller();
        open_browser(&mut ctrl);
        let mut locked = make_entry("01", "Locked", "Kim", 1, 8, MP_VERSION, "203.0.113.7:27460");
        locked.listing.password = true;
        ctrl.apply_browser_result(Ok(vec![locked.clone()]));
        assert_eq!(browser_entry(&ctrl, 0).badge, "Password");
        assert!(browser_entry(&ctrl, 0).details.password);

        // Enter on a locked server opens the small password page.
        select_row(&mut ctrl, "browser_server_0");
        assert_eq!(ctrl.handle_event(InputEvent::Select).session_action, None);
        assert_eq!(ctrl.ui.menu.current_page_id(), "browser_server");
        let sp = ctrl.ui.menu.page("browser_server").unwrap();
        assert_eq!(sp.title, "Locked");
        assert_eq!(sp.selected_item().unwrap().id, "bs_pw", "lands on the password field");
        assert!(matches!(&sp.selected_item().unwrap().kind, MenuItemKind::TextInput(f) if f.masked));

        // Join with no password: told to type it, nothing sent.
        select_row(&mut ctrl, "bs_join");
        let fx = ctrl.handle_event(InputEvent::Select);
        assert_eq!(fx.session_action, None);
        let note = |ctrl: &MpMenuController| match &item(ctrl, "browser_server", "bs_note").kind {
            MenuItemKind::Label { value } => value.clone(),
            _ => unreachable!(),
        };
        assert_eq!(note(&ctrl), "Type the server's password first");

        // Typed, then Enter in the field: joins with it; mp.ini's join password is untouched.
        ctrl.set_text_field("browser_server", "bs_pw", "hunter22");
        let mut fx = MenuSideEffects::default();
        ctrl.apply_action(UiAction::TextSubmitted { id: "bs_pw".into(), value: "hunter22".into() }, &mut fx);
        assert_eq!(fx.session_action, Some(MenuSessionAction::Join("203.0.113.7:27460".into(), None)));
        assert_eq!(ctrl.join_password_for("203.0.113.7:27460"), "hunter22");
        assert_eq!(ctrl.join_password_for("198.51.100.1:27460"), ctrl.config.join_password);
        assert!(ctrl.config.join_password.is_empty(), "never saved");
        assert_eq!(ctrl.read_text_field("browser_server", "bs_pw").as_deref(), Some(""), "field cleared");

        // Back from the password page keeps the list.
        ctrl.handle_event(InputEvent::ToggleOpen);
        let fx_back = ctrl.handle_event(InputEvent::Back);
        assert_eq!(ctrl.ui.menu.current_page_id(), "browser");
        assert!(!fx_back.refresh_browser);

        // The server refuses with a ban: the row turns red with what it said, this run only.
        let host = HostStatusSnapshot::idle(false);
        let reason = "Banned until 2026-12-21 14:00 UTC - cheating".to_owned();
        ctrl.sync_session(&SessionSnapshot { state: SessionState::Disconnected { reason }, ..Default::default() }, &host, None);
        ctrl.apply_browser_result(Ok(vec![locked]));
        let row = &ctrl.browser_rows()[0];
        assert_eq!((row.compat.badge.as_str(), row.compat.can_join), ("Banned", false));
        assert!(row.compat.reason.starts_with("Banned until 2026-12-21 14:00 UTC - cheating"));
        assert!(browser_entry(&ctrl, 0).details.cannot_join);
    }

    #[test]
    fn host_page_shows_browser_listing_line_only_when_present() {
        let mut ctrl = test_controller();
        let mut snap = HostStatusSnapshot {
            active: true,
            use_tunnel: true,
            port: 27460,
            status_line: "Hosting".into(),
            note_line: "Tunnel".into(),
            share_link: Some("https://abc.trycloudflare.com".into()),
            browser_line: None,
        };
        ctrl.sync_session(&SessionSnapshot::default(), &snap, None);
        assert!(
            !ctrl
                .ui
                .menu
                .page("host")
                .unwrap()
                .items
                .iter()
                .any(|i| i.id == "host_browser")
        );

        snap.browser_line = Some("Listed in server browser".into());
        ctrl.sync_session(&SessionSnapshot::default(), &snap, None);
        let val = ctrl
            .ui
            .menu
            .page("host")
            .unwrap()
            .items
            .iter()
            .find(|i| i.id == "host_browser")
            .and_then(MenuItem::right_text);
        assert_eq!(val.as_deref(), Some("Listed in server browser"));

        snap.browser_line = Some("Listing failed: timed out".into());
        ctrl.sync_session(&SessionSnapshot::default(), &snap, None);
        let val = ctrl
            .ui
            .menu
            .page("host")
            .unwrap()
            .items
            .iter()
            .find(|i| i.id == "host_browser")
            .and_then(MenuItem::right_text);
        assert_eq!(val.as_deref(), Some("Listing failed: timed out"));

        snap.browser_line = None;
        ctrl.sync_session(&SessionSnapshot::default(), &snap, None);
        assert!(
            !ctrl
                .ui
                .menu
                .page("host")
                .unwrap()
                .items
                .iter()
                .any(|i| i.id == "host_browser")
        );
    }

    #[test]
    fn ui_position_settings_apply_live_and_shift_layout() {
        let mut ctrl = test_controller();
        assert_eq!(ctrl.config.ui_anchor, MenuAnchor::Left);
        assert_eq!(ctrl.ui.menu.placement.anchor, MenuAnchor::Left);
        assert_eq!(ctrl.config.ui_offset_y, -25);
        assert_eq!(ctrl.ui.menu.placement.offset_y_pct, -25);

        ctrl.handle_event(InputEvent::ToggleOpen);
        assert!(ctrl.ui.menu.push_page("settings"));

        let atlas = FontAtlas::builtin();
        let left_rect = build_layout(&ctrl.ui, &atlas, 1920, 1080)
            .menu_panel
            .expect("left panel");

        // Jump to Menu Position and switch Left -> Center.
        let anchor_idx = ctrl
            .ui
            .menu
            .page("settings")
            .unwrap()
            .items
            .iter()
            .position(|i| i.id == "settings_ui_anchor")
            .unwrap();
        ctrl.ui.menu.page_mut("settings").unwrap().selected = anchor_idx;

        let g_before = ctrl.ui.generation();
        let fx_anchor = ctrl.handle_event(InputEvent::Right);
        assert!(fx_anchor.save_config);
        assert_eq!(ctrl.config.ui_anchor, MenuAnchor::Center);
        assert_eq!(ctrl.ui.menu.placement.anchor, MenuAnchor::Center);
        assert!(ctrl.ui.generation() > g_before);

        let center_rect = build_layout(&ctrl.ui, &atlas, 1920, 1080)
            .menu_panel
            .expect("center panel");
        assert!(
            center_rect.x > left_rect.x,
            "Center anchor ({}) should sit right of Left ({})",
            center_rect.x,
            left_rect.x
        );

        // Move menu: arrows move it live (1 % a press), Esc puts it back, Enter keeps it.
        select_row(&mut ctrl, "settings_ui_move");
        ctrl.handle_event(InputEvent::Select);
        ctrl.handle_event(InputEvent::Right);
        ctrl.handle_event(InputEvent::Down);
        assert_eq!((ctrl.config.ui_offset_x, ctrl.config.ui_offset_y), (1, -24));
        let fx_cancel = ctrl.handle_event(InputEvent::Back);
        assert!(!fx_cancel.save_config);
        assert_eq!((ctrl.config.ui_offset_x, ctrl.config.ui_offset_y), (0, -25), "Esc undoes the move");
        assert!(ctrl.ui.menu.is_open(), "Esc leaves move mode, not the menu");

        ctrl.handle_event(InputEvent::Select);
        for _ in 0..5 {
            ctrl.handle_event(InputEvent::Right);
            ctrl.handle_event(InputEvent::Down);
        }
        let fx_keep = ctrl.handle_event(InputEvent::Select);
        assert!(fx_keep.save_config);
        assert_eq!((ctrl.config.ui_offset_x, ctrl.config.ui_offset_y), (5, -20));
        assert_eq!(ctrl.ui.menu.placement.offset_y_pct, -20);

        let shifted_rect = build_layout(&ctrl.ui, &atlas, 1920, 1080)
            .menu_panel
            .expect("offset panel");
        // 0.15.0 rows are roomier, so the tall Settings page at -25 % already sits at the top
        // safe margin (12 px); then the move can only push it down or keep it there.
        assert!(shifted_rect.y > center_rect.y || (center_rect.y == 12.0 && shifted_rect.y >= center_rect.y));
    }

    #[test]
    fn revamp_server_browser_renders_structured_rows_within_quad_cap() {
        let mut ctrl = test_controller();
        open_browser(&mut ctrl);
        assert_eq!(ctrl.ui.menu.current_page_id(), "browser");

        let mut rp = make_entry("01", "Vice City RP", "Tide", 14, 32, MP_VERSION, "https://vice-rp.trycloudflare.com");
        rp.entry.region = Some("NA".into());
        rp.listing.password = true;
        let mut eu = make_entry("02", "Free Roam EU", "Alex", 8, 8, MP_VERSION, "203.0.113.9:27460");
        eu.entry.coop = true;
        eu.entry.region = Some("EU".into());
        let many = (0..20).map(|i| make_entry("03", &format!("Room {i}"), "Kim", 1, 8, MP_VERSION, "203.0.113.10:27460"));
        ctrl.apply_browser_result(Ok([rp, eu].into_iter().chain(many).collect()));

        let atlas = FontAtlas::builtin();
        let out = build_layout(&ctrl.ui, &atlas, 1920, 1080);
        let panel = out.menu_panel.expect("browser panel");
        assert!(panel.w >= 700.0);
        assert!(out.quads.len() <= vicelink_mp_ui::MAX_QUADS);
        // The password page (Enter on the locked server) and the Filters page draw too.
        select_row(&mut ctrl, "browser_server_0");
        ctrl.handle_event(InputEvent::Select);
        assert_eq!(ctrl.ui.menu.current_page_id(), "browser_server");
        assert!(build_layout(&ctrl.ui, &atlas, 1280, 720).quads.len() <= vicelink_mp_ui::MAX_QUADS);
        ctrl.handle_event(InputEvent::Back);
        select_row(&mut ctrl, "browser_filters");
        ctrl.handle_event(InputEvent::Select);
        assert_eq!(ctrl.ui.menu.current_page_id(), "browser_filters");
        assert!(build_layout(&ctrl.ui, &atlas, 1280, 720).menu_panel.is_some());
    }
}
