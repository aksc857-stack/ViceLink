//! The console (0.20.0): its own page dropping from the top (backtick or F1), apart from the chat
//! (the chat key opens only the chat box). A tab row switches between Console (a command line),
//! Players, Server, Report and, for staff, Moderation, Bans, Staff, Rules and Logs
//! ([`crate::staff::tabs`]). Every button sends a chat command: the server checks the permission
//! again and answers in the chat lines.

use super::*;
use crate::staff::{self, Tab};
use vicelink_mp_server::session_events::perm;

/// Console tab state.
#[derive(Clone, Debug, Default)]
pub(super) struct ConsoleState {
    tab: Option<Tab>,
    search: String,
    /// The player open on the detail page.
    player: Option<u16>,
    ban_len: usize,
    mute_len: usize,
    report_who: usize,
    /// [`crate::staff::generation`] last drawn.
    pub(super) staff_gen: u32,
    /// Commands run, oldest first, and where Up/Down is in them (`None` = the line being typed).
    history: Vec<String>,
    hist_pos: Option<usize>,
    /// What was being typed before Up went into the history.
    draft: String,
    /// Lines scrolled up from the newest (PgUp / PgDn, the wheel).
    scroll: usize,
    /// [`crate::chat::generation`] last drawn.
    chat_gen: u64,
}

const HISTORY_MAX: usize = 50;
const HINTS: &str = "Enter runs  ·  Up/Down history  ·  Left/Right tabs  ·  PgUp/PgDn scroll  ·  Tab completes  ·  Esc closes";
const LIST_HINTS: &str = "Up/Down picks  ·  Enter acts  ·  Left/Right changes (on the tabs: switches)  ·  Esc goes back";

/// Commands the console can complete (ours and the server's).
const COMMANDS: &[&str] = &[
    "help", "connect", "disconnect", "reconnect", "sendlogs", "moneyscan", "w", "me", "l", "tp", "duel", "duelrules", "forfeit", "accept",
    "deny", "rules", "accounts", "auth", "players", "whoami", "report", "mute", "unmute", "invisible", "spectate", "pinfo", "reports",
    "audit", "undo", "staff", "login", "password", "kick", "ban", "unban", "bans", "bring", "announce", "restart", "shutdown", "cancel",
    "mods", "status",
];

/// The longest start every command beginning with `typed` shares (`None`: no command starts so).
/// `typed` is the word after an optional `/`; the answer keeps the slash if it was typed.
fn complete(typed: &str) -> Option<String> {
    let (slash, word) = match typed.strip_prefix('/') {
        Some(w) => ("/", w),
        None => ("", typed),
    };
    if word.is_empty() || word.contains(' ') {
        return None;
    }
    let low = word.to_ascii_lowercase();
    let hits: Vec<&str> = COMMANDS.iter().copied().filter(|c| c.starts_with(&low)).collect();
    let first = *hits.first()?;
    let mut common = first.len();
    for h in &hits[1..] {
        common = common.min(first.bytes().zip(h.bytes()).take_while(|(a, b)| a == b).count());
    }
    let done = if hits.len() == 1 { format!("{first} ") } else { first[..common].to_owned() };
    Some(format!("{slash}{done}"))
}

const DETAIL: &str = "con_player";

/// Puts `items` on page `id`, keeping text boxes being typed in and the selected row.
fn replace_keeping_inputs(m: &mut Menu, id: &str, mut items: Vec<MenuItem>) {
    let Some(page) = m.page_mut(id) else { return };
    let prev = page.selected_item().map(|i| i.id.clone());
    for item in &mut items {
        if let MenuItemKind::TextInput(_) = item.kind
            && let Some(old) = page.items.iter().find(|o| o.id == item.id && matches!(o.kind, MenuItemKind::TextInput(_)))
        {
            item.kind = old.kind.clone();
        }
    }
    page.items = items;
    match prev.and_then(|p| page.items.iter().position(|i| i.id == p && i.is_selectable())) {
        Some(i) => page.selected = i,
        None => page.select_first_selectable(),
    }
    page.sync_scroll();
}

fn input(id: &str, label: &str, hint: &str) -> MenuItem {
    MenuItem::text_input(id, label, TextInputField::new(hint, crate::chat::MAX_CHAT_INPUT_CHARS))
}

#[cfg(test)]
#[test]
fn tab_completes_the_command_name() {
    assert_eq!(complete("/ba").as_deref(), Some("/ban"), "ban and bans share 'ban'");
    assert_eq!(complete("unb").as_deref(), Some("unban "), "one match gets a space");
    assert_eq!(complete("/zz"), None);
    assert_eq!(complete("/ban bob"), None, "only the command name");
    assert_eq!(complete(""), None);
}

pub(super) fn detail_page() -> MenuPage {
    MenuPage::new(DETAIL, "Player", vec![MenuItem::label("con_none", "No player selected", "")]).with_wide(true).with_max_visible_rows(14)
}

impl MpMenuController {
    fn console_tabs(&self) -> Vec<Tab> {
        let (r, p) = staff::role();
        staff::tabs(r, p)
    }

    fn console_tab(&self) -> Tab {
        let tabs = self.console_tabs();
        self.console.tab.filter(|t| tabs.contains(t)).unwrap_or(Tab::Console)
    }

    /// Back on the Console tab (the chat key opens there).
    pub(super) fn console_home(&mut self) {
        self.console.tab = Some(Tab::Console);
        self.sync_console();
    }

    /// The console as a terminal: title, tabs, key hints and every chat and answer line. `list`:
    /// a tab of rows (every tab but Console, and the player page) drawn in the same band.
    fn terminal_view(&self, title: &str, tabs: Vec<String>, tab: usize, list: bool) -> vicelink_mp_ui::TerminalView {
        vicelink_mp_ui::TerminalView {
            title: title.to_owned(),
            hints: if list { LIST_HINTS } else { HINTS }.to_owned(),
            lines: crate::chat::all_lines(),
            scroll: if list { 0 } else { self.console.scroll },
            tabs,
            tab,
            list,
        }
    }

    #[cfg(test)]
    pub(super) fn console_tab_name(&self) -> &'static str {
        self.console_tab().name()
    }

    /// `true` while the console's command line and log (its Console tab) are on screen.
    pub fn console_terminal_shown(&self) -> bool {
        self.ui.menu.is_open() && self.ui.menu.current_page_id() == "console" && self.ui.menu.page("console").is_some_and(|p| p.terminal.as_ref().is_some_and(|t| !t.list))
    }

    /// `true` while any console tab (or its player page) is on screen: the band shows the lines.
    pub fn console_band_shown(&self) -> bool {
        self.ui.menu.is_open() && self.ui.menu.current_page().is_some_and(|p| matches!(p.id.as_str(), "console" | DETAIL) && p.terminal.is_some())
    }

    /// New chat lines or answers since the terminal was drawn: draw them (the scroll stays put).
    pub(super) fn console_tick(&mut self) {
        let generation = crate::chat::generation();
        if generation == self.console.chat_gen {
            return;
        }
        self.console.chat_gen = generation;
        if self.ui.menu.page("console").is_some_and(|p| p.terminal.is_some()) {
            let lines = crate::chat::all_lines();
            self.ui.with_menu_mut(|m| {
                for id in ["console", DETAIL] {
                    if let Some(t) = m.page_mut(id).and_then(|p| p.terminal.as_mut()) {
                        t.lines = lines.clone();
                    }
                }
            });
        }
    }

    /// PgUp (`delta` > 0) / PgDn and the wheel: scrolls the terminal by `delta` lines.
    pub fn console_scroll(&mut self, delta: i32) {
        let total = crate::chat::all_lines().len() as i64;
        let next = (self.console.scroll as i64 + i64::from(delta)).clamp(0, total) as usize;
        self.console.scroll = next;
        self.ui.with_menu_mut(|m| {
            if let Some(t) = m.page_mut("console").and_then(|p| p.terminal.as_mut()) {
                t.scroll = next;
            }
        });
    }

    /// Tab: completes the command name being typed.
    pub fn console_complete(&mut self) {
        let Some(typed) = self.read_text_field("console", "con_cmd") else { return };
        if let Some(done) = complete(&typed) {
            self.set_text_field("console", "con_cmd", &done);
        }
    }

    /// Puts the cursor back on the command line, typing.
    fn console_edit_line(&mut self) {
        self.ui.with_menu_mut(|m| {
            let Some(page) = m.page_mut("console") else { return };
            let Some(idx) = page.items.iter().position(|i| i.id == "con_cmd") else { return };
            page.selected = idx;
            if let MenuItemKind::TextInput(f) = &mut page.items[idx].kind
                && !f.editing
            {
                f.begin_edit();
            }
        });
    }

    /// Keys on the console's command line while typing: Up/Down walk the history, Left/Right on
    /// an empty line switch tabs, Esc closes the console. `true` when `ev` was used.
    pub(super) fn console_key(&mut self, ev: &InputEvent) -> bool {
        if !matches!(ev, InputEvent::Up | InputEvent::Down | InputEvent::Left | InputEvent::Right | InputEvent::Back)
            || !self.ui.menu.is_open()
            || self.ui.menu.current_page_id() != "console"
            || !self.ui.is_typing_text()
            || self.ui.menu.page("console").and_then(|p| p.selected_item()).map(|i| i.id.as_str()) != Some("con_cmd")
        {
            return false;
        }
        let typed = self.read_text_field("console", "con_cmd").unwrap_or_default();
        match ev {
            InputEvent::Up | InputEvent::Down => {
                let len = self.console.history.len();
                if len == 0 {
                    return true;
                }
                let next = match (ev, self.console.hist_pos) {
                    (InputEvent::Up, None) => {
                        self.console.draft = typed;
                        Some(len - 1)
                    }
                    (InputEvent::Up, Some(i)) => Some(i.saturating_sub(1)),
                    (_, Some(i)) if i + 1 < len => Some(i + 1),
                    _ => None,
                };
                let text = next.map_or_else(|| self.console.draft.clone(), |i| self.console.history[i].clone());
                self.console.hist_pos = next;
                self.set_text_field("console", "con_cmd", &text);
                true
            }
            InputEvent::Left | InputEvent::Right if typed.is_empty() => {
                let tabs = self.console_tabs();
                let n = tabs.len().max(1);
                let at = tabs.iter().position(|t| *t == self.console_tab()).unwrap_or(0);
                let to = if matches!(ev, InputEvent::Left) { (at + n - 1) % n } else { (at + 1) % n };
                self.console.tab = tabs.get(to).copied();
                self.sync_console();
                true
            }
            InputEvent::Back => {
                self.ui.with_menu_mut(|m| {
                    if let Some(MenuItemKind::TextInput(f)) = m.page_mut("console").and_then(|p| p.selected_item_mut()).map(|i| &mut i.kind) {
                        f.cancel_edit();
                    }
                    m.close_menu();
                    m.page_stack = vec!["root".to_owned()];
                });
                true
            }
            _ => false,
        }
    }

    /// Rebuilds the Chat page for the current tab, and the player detail page.
    pub(super) fn sync_console(&mut self) {
        let tabs = self.console_tabs();
        let tab = self.console_tab();
        let (r, p) = staff::role();
        let names: Vec<String> = tabs.iter().map(|t| t.name().to_owned()).collect();
        let at = tabs.iter().position(|t| *t == tab).unwrap_or(0);
        let mut items = vec![MenuItem::choice("con_tab", "Tab", names.clone(), at).with_detail("Left / Right")];
        let others: Vec<&RosterPlayer> = self.session.roster.iter().filter(|q| q.id != self.session.local_player_id).collect();
        match tab {
            Tab::Console => {
                items.push(input("con_cmd", "Command", "A /command, Enter runs it (the answer shows below)"));
            }
            Tab::Players => {
                items.push(input("con_search", "Search", "Part of a name, Enter").with_detail(if self.console.search.is_empty() { String::new() } else { format!("Showing: {}", self.console.search) }));
                let low = self.console.search.to_lowercase();
                let shown: Vec<&&RosterPlayer> = others.iter().filter(|q| low.is_empty() || q.name.to_lowercase().contains(&low)).collect();
                if shown.is_empty() {
                    items.push(MenuItem::label("con_p_none", if others.is_empty() { "Nobody else is here" } else { "No name matches" }, ""));
                }
                for q in shown {
                    items.push(MenuItem::action(format!("con_p_{}", q.id), q.name.clone()).with_detail(format!("{} ms", q.ping_ms)));
                }
            }
            Tab::Server => {
                let s = &self.session;
                items.push(MenuItem::label("con_srv_name", "Server", if s.server_name.is_empty() { "-".to_owned() } else { s.server_name.clone() }));
                items.push(MenuItem::label("con_srv_players", "Players", format!("{} / {}", s.player_count, s.max_players)));
                items.push(MenuItem::label("con_srv_ping", "Your ping", s.rtt_ms.map_or("-".to_owned(), |ms| format!("{ms} ms"))));
                items.push(MenuItem::label("con_srv_role", "Your role", staff::role_name(r)));
                if p != 0 {
                    items.push(MenuItem::label("con_srv_perms", "You can", perm::names(p)));
                }
                items.push(MenuItem::action("con_rules", "Show the rules"));
                if !s.is_hosting {
                    items.push(MenuItem::action("con_reconnect", "Reconnect"));
                }
                items.push(MenuItem::action("con_disconnect", "Disconnect").with_detail("Back to story mode"));
            }
            Tab::Report => {
                if others.is_empty() {
                    items.push(MenuItem::label("con_rep_none", "Nobody else is here to report", ""));
                } else {
                    let who: Vec<String> = others.iter().map(|q| q.name.clone()).collect();
                    let sel = self.console.report_who.min(who.len() - 1);
                    items.push(MenuItem::choice("con_rep_who", "Player", who, sel));
                    items.push(input("con_rep_text", "What happened", "Enter sends the report to the staff"));
                }
            }
            Tab::Moderation => {
                if p & perm::INVISIBLE != 0 {
                    items.push(MenuItem::toggle("con_invisible", "Invisible", staff::badge().is_some_and(|b| b.contains("Invisible"))).with_detail("Other players stop getting your position"));
                }
                if p & perm::SPECTATE != 0 {
                    items.push(MenuItem::action("con_spec_off", "Stop spectating"));
                }
                if p & perm::ANNOUNCE != 0 {
                    items.push(input("con_announce", "Announce", "A line for everyone, Enter sends"));
                }
                items.push(MenuItem::label("con_mod_hint", "", "Kick, ban, mute, bring, spectate: pick a player in Players"));
            }
            Tab::Bans => {
                items.push(MenuItem::action("con_bans", "List the bans"));
                if p & perm::UNBAN != 0 {
                    items.push(input("con_unban", "Unban", "Name, number or #ban id, Enter"));
                }
            }
            Tab::Staff => {
                items.push(MenuItem::action("con_staff", "List the staff"));
                if p & perm::STAFF != 0 {
                    items.push(input("con_staff_cmd", "Change", "add <player> helper | remove <player> | perms <player> +ban"));
                }
            }
            Tab::Rules => {
                items.push(MenuItem::action("con_rules", "Show the rules").with_detail("With line numbers"));
                items.push(input("con_rules_add", "Add a rule", "The new last line, Enter"));
                items.push(input("con_rules_remove", "Remove a rule", "Line number, Enter"));
                items.push(MenuItem::action("con_rules_reload", "Read rules.txt again").with_detail("After editing the file"));
                items.push(MenuItem::label("con_rules_where", "Rules text", "Every player agrees again after a change"));
                items.push(input("con_duelrules", "1v1 rules", "<kills> <minutes> <arena m> [own|set], Enter"));
            }
            Tab::Logs => {
                items.push(MenuItem::action("con_reports", "Recent reports").with_detail("Clears the report count"));
                items.push(MenuItem::action("con_audit", "Staff log"));
            }
        }
        let detail = self.detail_items(p);
        let term = self.terminal_view("Console", names, at, tab != Tab::Console);
        let detail_term = detail.as_ref().map(|(name, _)| self.terminal_view(&format!("Console  ·  {name}"), Vec::new(), 0, true));
        self.ui.with_menu_mut(|m| {
            replace_keeping_inputs(m, "console", items);
            if let Some(page) = m.page_mut("console") {
                page.terminal = Some(term);
            }
            if let Some((title, items)) = detail {
                if let Some(page) = m.page_mut(DETAIL) {
                    page.title = title;
                    page.terminal = detail_term;
                }
                replace_keeping_inputs(m, DETAIL, items);
            } else if m.current_page_id() == DETAIL {
                m.pop_page();
            }
        });
    }

    /// The player detail page: what the server knows, and the buttons our permissions allow.
    fn detail_items(&mut self, p: u32) -> Option<(String, Vec<MenuItem>)> {
        let id = self.console.player?;
        let Some(q) = self.session.roster.iter().find(|q| q.id == id) else {
            self.console.player = None;
            return None;
        };
        let mut items = Vec::new();
        match staff::info_for(id) {
            None => items.push(MenuItem::label("con_d_wait", "Asking the server...", "")),
            Some(i) => {
                items.push(MenuItem::label("con_d_ping", "Ping", format!("{} ms (server)", i.ping_ms)));
                items.push(MenuItem::label("con_d_time", "Time here", format!("{} (server)", staff::played_text(i.secs))));
                items.push(MenuItem::label("con_d_kd", "Kills / deaths", format!("{} / {} (said by the players)", i.kills, i.deaths)));
                if let Some((cash, bank)) = i.money {
                    items.push(MenuItem::label("con_d_money", "Money", format!("${cash} cash, ${bank} bank (server)")));
                }
                if let Some((n, list)) = i.weapons {
                    let mut names: Vec<String> = list.iter().map(|&w| crate::weapons::display_name(w)).collect();
                    if usize::from(n) > list.len() {
                        names.push(format!("{} more", usize::from(n) - list.len()));
                    }
                    let text = if names.is_empty() { "none".to_owned() } else { names.join(", ") };
                    items.push(MenuItem::label("con_d_weapons", "Weapons (said by the player)", text));
                }
            }
        }
        items.push(MenuItem::action("con_d_refresh", "Ask again"));
        items.push(MenuItem::action("con_goto", if p & perm::TP != 0 { "Go to" } else { "Ask to go to" }));
        for (bit, id, label) in [(perm::BRING, "con_bring", "Bring here"), (perm::SPECTATE, "con_spectate", "Spectate (go there hidden)"), (perm::KICK, "con_kick", "Kick")] {
            if p & bit != 0 {
                items.push(MenuItem::action(id, label));
            }
        }
        if p & perm::MUTE != 0 {
            items.push(MenuItem::choice("con_mute_len", "Mute for", staff::MUTE_LENGTHS.iter().map(|s| (*s).to_owned()).collect(), self.console.mute_len.min(staff::MUTE_LENGTHS.len() - 1)));
            items.push(MenuItem::action("con_mute", "Mute"));
            items.push(MenuItem::action("con_unmute", "Unmute"));
        }
        if p & perm::BAN != 0 {
            let lens = staff::ban_lengths(p);
            let sel = self.console.ban_len.min(lens.len() - 1);
            items.push(MenuItem::choice("con_ban_len", "Ban for", lens.iter().map(|s| (*s).to_owned()).collect(), sel));
            items.push(input("con_ban_reason", "Ban reason", "Why, then Enter bans"));
        }
        Some((q.name.clone(), items))
    }

    /// Console actions; `true` when `action` was one of them.
    pub(super) fn console_action(&mut self, action: &UiAction, fx: &mut MenuSideEffects) -> bool {
        let send = |fx: &mut MenuSideEffects, cmd: String| {
            if let Some(c) = crate::chat::sanitize_message(&cmd) {
                fx.session_action = Some(MenuSessionAction::SendChat(c));
            }
        };
        let target = self.console.player.map(|id| format!("#{id}"));
        match action {
            UiAction::ChoiceChanged { id, index, .. } => match id.as_str() {
                "con_tab" => {
                    self.console.tab = self.console_tabs().get(*index).copied();
                    self.sync_console();
                    if self.console_tab() == Tab::Console {
                        self.console_edit_line();
                    }
                }
                "con_rep_who" => self.console.report_who = *index,
                "con_mute_len" => self.console.mute_len = *index,
                "con_ban_len" => self.console.ban_len = *index,
                _ => return false,
            },
            UiAction::ToggleChanged { id, value } if id == "con_invisible" => {
                send(fx, format!("/invisible {}", if *value { "on" } else { "off" }));
                // Shows the state the server last confirmed until its answer comes.
                self.sync_console();
            }
            UiAction::TextSubmitted { id, value } => {
                let v = value.trim().to_owned();
                match id.as_str() {
                    "con_cmd" => {
                        self.set_text_field("console", "con_cmd", "");
                        self.console.hist_pos = None;
                        self.console.draft.clear();
                        self.console_scroll(-(self.console.scroll as i32));
                        if v.is_empty() {
                            self.console_edit_line();
                            return true;
                        }
                        // The console runs commands: a missing slash is added.
                        let cmd = if v.starts_with('/') { v } else { format!("/{v}") };
                        if self.console.history.last() != Some(&cmd) {
                            self.console.history.push(cmd.clone());
                            if self.console.history.len() > HISTORY_MAX {
                                self.console.history.remove(0);
                            }
                        }
                        crate::chat::push_echo(&cmd);
                        let now = std::time::Instant::now();
                        if cmd.eq_ignore_ascii_case("/help") || cmd == "/?" {
                            for l in [
                                "Keys: Enter runs, Up/Down history, Left/Right on an empty line switch tabs, PgUp/PgDn scroll, Tab completes, Esc closes.",
                                "Here: /connect <address>, /disconnect, /reconnect, /sendlogs [what happened], /moneyscan <story money>.",
                            ] {
                                crate::chat::push_line("Console", l, now);
                            }
                            if crate::chat::server_commands() {
                                send(fx, cmd); // the server lists what you may use
                            }
                        } else {
                            match crate::chat::local_command(&cmd) {
                                Some(Ok(c)) => self.run_local_command(c, fx),
                                Some(Err(usage)) => crate::chat::push_line("Console", &usage, now),
                                None => send(fx, cmd),
                            }
                        }
                        if self.ui.menu.is_open() && self.ui.menu.current_page_id() == "console" {
                            self.console_edit_line();
                        }
                    }
                    "con_search" => {
                        self.console.search = v;
                        self.set_text_field("console", "con_search", "");
                        self.sync_console();
                    }
                    "con_rep_text" if !v.is_empty() => {
                        let others: Vec<u16> = self.session.roster.iter().filter(|q| q.id != self.session.local_player_id).map(|q| q.id).collect();
                        if let Some(who) = others.get(self.console.report_who.min(others.len().saturating_sub(1))) {
                            send(fx, format!("/report #{who} {v}"));
                        }
                        self.set_text_field("console", "con_rep_text", "");
                    }
                    "con_announce" if !v.is_empty() => {
                        send(fx, format!("/announce {v}"));
                        self.set_text_field("console", "con_announce", "");
                    }
                    "con_unban" if !v.is_empty() => {
                        send(fx, format!("/unban {v}"));
                        self.set_text_field("console", "con_unban", "");
                    }
                    "con_staff_cmd" if !v.is_empty() => {
                        send(fx, format!("/staff {v}"));
                        self.set_text_field("console", "con_staff_cmd", "");
                    }
                    "con_rules_add" if !v.is_empty() => {
                        send(fx, format!("/rules add {v}"));
                        self.set_text_field("console", "con_rules_add", "");
                    }
                    "con_rules_remove" if !v.is_empty() => {
                        send(fx, format!("/rules remove {v}"));
                        self.set_text_field("console", "con_rules_remove", "");
                    }
                    "con_duelrules" if !v.is_empty() => {
                        send(fx, format!("/duelrules {v}"));
                        self.set_text_field("console", "con_duelrules", "");
                    }
                    "con_ban_reason" => {
                        let (_, p) = staff::role();
                        let lens = staff::ban_lengths(p);
                        if let Some(t) = target {
                            send(fx, format!("/ban {t} {} {v}", lens[self.console.ban_len.min(lens.len() - 1)]));
                        }
                        self.set_text_field(DETAIL, "con_ban_reason", "");
                    }
                    "con_rep_text" | "con_announce" | "con_unban" | "con_staff_cmd" | "con_duelrules" | "con_rules_add" | "con_rules_remove" => {} // empty: nothing to send
                    _ => return false,
                }
            }
            UiAction::Triggered(id) => {
                if let Some(pid) = id.strip_prefix("con_p_").and_then(|n| n.parse::<u16>().ok()) {
                    self.console.player = Some(pid);
                    send(fx, format!("/pinfo #{pid}"));
                    self.sync_console();
                    self.ui.with_menu_mut(|m| {
                        m.push_page(DETAIL);
                    });
                    return true;
                }
                let t = target.unwrap_or_default();
                let cmd = match id.as_str() {
                    "con_rules" => "/rules".to_owned(),
                    "con_rules_reload" => "/rules reload".to_owned(),
                    "con_bans" => "/bans".to_owned(),
                    "con_staff" => "/staff".to_owned(),
                    "con_reports" => "/reports".to_owned(),
                    "con_audit" => "/audit".to_owned(),
                    "con_spec_off" => "/spectate off".to_owned(),
                    "con_d_refresh" => format!("/pinfo {t}"),
                    "con_goto" => format!("/tp {t}"),
                    "con_bring" => format!("/bring {t}"),
                    "con_spectate" => format!("/spectate {t}"),
                    "con_kick" => format!("/kick {t}"),
                    "con_mute" => format!("/mute {t} {}", staff::MUTE_LENGTHS[self.console.mute_len.min(staff::MUTE_LENGTHS.len() - 1)]),
                    "con_unmute" => format!("/unmute {t}"),
                    "con_reconnect" => {
                        self.run_local_command(crate::chat::LocalCommand::Reconnect, fx);
                        return true;
                    }
                    "con_disconnect" => {
                        self.run_local_command(crate::chat::LocalCommand::Disconnect, fx);
                        return true;
                    }
                    _ => return false,
                };
                send(fx, cmd);
            }
            _ => return false,
        }
        true
    }

    /// `/connect <address>`, `/disconnect`, `/reconnect` (never sent to the server).
    pub(super) fn run_local_command(&mut self, cmd: crate::chat::LocalCommand, fx: &mut MenuSideEffects) {
        use crate::chat::LocalCommand as L;
        let note = |text: &str| crate::chat::push_line("Console", text, std::time::Instant::now());
        match cmd {
            L::Connect(addr) => {
                if let Err(e) = self.request_join_address(&addr, None, fx) {
                    note(&e);
                }
            }
            L::Disconnect => fx.session_action = Some(MenuSessionAction::Leave),
            L::MoneyScan(amount) => crate::money_probe::run(amount, |line| {
                if let Some(l) = crate::diag::log() {
                    l.important(line.clone());
                }
                crate::chat::push_line("Console", line.trim_start_matches("[moneyscan] "), std::time::Instant::now());
            }),
            L::Reconnect => {
                if self.session.is_hosting {
                    note("You are hosting this server: there is nothing to reconnect to");
                } else if self.config.last_server.is_empty() {
                    note("No server to reconnect to yet: /connect <address>");
                } else {
                    let addr = self.config.last_server.clone();
                    if let Err(e) = self.request_join_address(&addr, None, fx) {
                        note(&e);
                    }
                }
            }
        }
        self.refresh_hud();
    }
}
