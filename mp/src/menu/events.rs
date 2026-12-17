// SPDX-License-Identifier: GPL-3.0-or-later
//! Events (0.24.0): one place for what players do together. Events holds two big cards, Races and
//! 1v1 Duels; each opens its own page that shows only what can be done right now (answer an
//! invitation, open or join a race, invite players, get ready, start, leave, make a track;
//! challenge a player, answer, give up). The server decides everything; these pages send its
//! `/race` and `/duel` commands and show what it said.

use super::tools::replace_items;
use super::*;
use vicelink_mp_ui::icons::ui;

/// Laps offered when opening a race: `None` keeps the track's own.
const LAPS: [(&str, Option<u8>); 7] = [("Track's own", None), ("Sprint (A to B)", Some(0)), ("1 lap", Some(1)), ("2 laps", Some(2)), ("3 laps", Some(3)), ("5 laps", Some(5)), ("10 laps", Some(10))];
/// The track maker's kind: sprint or laps.
const MAKER_LAPS: [(&str, u8); 5] = [("Sprint (A to B)", 0), ("1 lap", 1), ("2 laps", 2), ("3 laps", 3), ("5 laps", 5)];

/// What the event pages show; they are rebuilt only when this changes.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct EventsView {
    connected: bool,
    race: crate::race::MenuView,
    tdm: crate::tdm::MenuView,
    duels: bool,
    duel_invite: Option<(String, u8, u16)>,
    opponent: Option<String>,
    hosting: bool,
    /// Players here but us: (id, name).
    others: Vec<(u16, String)>,
}

fn tile(id: &str, icon: u8, label: &str, target: &str, detail: &str) -> MenuItem {
    MenuItem::submenu(id, format!("{}{label}", ic(icon)), target).with_detail(detail)
}

impl EventsView {
    /// The chip on the root's Events card.
    pub(super) fn chip(&self) -> Option<(String, u8)> {
        if self.race.invite.is_some() || self.duel_invite.is_some() {
            Some(("Invited".into(), 3))
        } else if let Some(r) = &self.race.race {
            Some((r.stage.into(), 0))
        } else if self.opponent.is_some() {
            Some(("In a 1v1".into(), 0))
        } else if self.tdm.joined {
            Some(("In a match".into(), 0))
        } else if self.tdm.open.is_some() {
            Some(("Match open".into(), 4))
        } else if !self.race.offers.is_empty() {
            Some((format!("{} open", self.race.offers.len()), 4))
        } else {
            None
        }
    }

    /// Whether the root shows the Events card.
    pub(super) fn shown(&self) -> bool {
        self.connected && (self.race.available || self.duels || self.tdm.available)
    }

    fn events(&self) -> Vec<MenuItem> {
        let races = match (&self.race.race, &self.race.invite, self.race.offers.len()) {
            _ if !self.race.available => Some(("Off here".to_owned(), 2)),
            (Some(r), _, _) => Some((r.stage.to_owned(), 0)),
            (None, Some(_), _) => Some(("Invited".to_owned(), 3)),
            (None, None, n) if n > 0 => Some((format!("{n} open"), 4)),
            _ => None,
        };
        let duels = if !self.duels {
            Some(("Off here".to_owned(), 2))
        } else if self.duel_invite.is_some() {
            Some(("Invited".to_owned(), 3))
        } else {
            self.opponent.as_ref().map(|_| ("In a 1v1".to_owned(), 0))
        };
        let mut r = tile("ev_races", ui::RACING, "Races", "races", "Tracks, quick races to your waypoint, invitations");
        if let Some((t, l)) = races {
            r = r.with_chip(t, l);
        }
        let mut d = tile("ev_duels", ui::SHIELD, "1v1 Duels", "duels", "Challenge a player: first to the kill count wins");
        if let Some((t, l)) = duels {
            d = d.with_chip(t, l);
        }
        let mut m = tile("ev_tdm", ui::GANGS, "Team Deathmatch", "tdm", "Two teams, one map: first to the kill count wins");
        if !self.tdm.available {
            m = m.with_chip("Off here", 2);
        } else if self.tdm.joined {
            m = m.with_chip("In a match", 0);
        } else if self.tdm.open.is_some() {
            m = m.with_chip("Match open", 4);
        }
        vec![r, d, m]
    }

    fn tdm_page(&self) -> Vec<MenuItem> {
        let v = &self.tdm;
        if !v.available {
            return vec![MenuItem::label("tdm_off", "Team Deathmatch is off on this server", "")];
        }
        let mut items = Vec::new();
        if v.joined {
            if !v.loadouts.is_empty() {
                items.push(MenuItem::choice("tdm_weapons", "Weapons", v.loadouts.clone(), v.pick.min(v.loadouts.len() - 1)).with_detail("From your next spawn"));
            }
            items.push(MenuItem::action("tdm_team", "Switch Team"));
            if !v.playing {
                items.push(MenuItem::action("tdm_ready", "I'm Ready"));
                items.push(MenuItem::action("tdm_start", "Start Now (organizer)"));
            }
            items.push(MenuItem::action("tdm_leave", "Leave the Match"));
            items.push(MenuItem::action("tdm_end", "Call It Off (organizer or staff)"));
        } else {
            if let Some((from, map)) = &v.open {
                items.push(MenuItem::label("tdm_open_now", format!("{from} opened a match"), map.clone()));
                items.push(MenuItem::action("tdm_join", "Join the Match"));
            } else {
                items.push(MenuItem::action("tdm_open_zombie", "Open a Match in the Zombie City"));
                items.push(MenuItem::text_input("tdm_open_map", "Open a Match on Another Map", TextInputField::new("Map name", 40)));
            }
            items.push(MenuItem::action("tdm_maps", "List This Server's Maps"));
            items.push(MenuItem::submenu("tdm_make", "Make a Map", "tdm_maker"));
        }
        items.push(MenuItem::label("tdm_how", "How it works", "Two teams, 3-2-1, first to the kill count wins"));
        items
    }

    fn races(&self) -> Vec<MenuItem> {
        let v = &self.race;
        if !v.available {
            return vec![MenuItem::label("race_off", "Races are off on this server", "")];
        }
        let mut items = Vec::new();
        if let Some(r) = &v.race {
            let name = if r.track.is_empty() { "Race".to_owned() } else { r.track.clone() };
            items.push(MenuItem::label("race_now", name, format!("{}  ·  {}", r.kind, r.stage)));
            if r.stage == "Lobby" {
                let ready = r.lobby.iter().filter(|(_, st)| *st == vicelink_mp_server::race_status::READY).count();
                items.push(MenuItem::label("race_lobby", "Racers", format!("{ready} ready of {}", r.lobby.len())));
                if !r.quick {
                    items.push(MenuItem::action("race_grid", "Take Me to My Grid Spot"));
                }
                if !r.ready {
                    items.push(MenuItem::action("race_ready", "I'm Ready (in a car at my spot)"));
                }
                if r.organizer {
                    items.push(MenuItem::submenu("race_invite", "Invite Players", "race_invite"));
                    items.push(MenuItem::action("race_reinvite", "Ask Again Who Did Not Answer"));
                    items.push(MenuItem::action("race_start", "Start Now (2 or more ready)").with_enabled(ready >= 2));
                }
            }
            items.push(MenuItem::action("race_leave", "Leave the Race"));
            return items;
        }
        if let Some((_, from, what)) = &v.invite {
            items.push(MenuItem::label("race_inv", format!("{from} invites you"), what.clone()));
            items.push(MenuItem::action("race_accept", "Race"));
            items.push(MenuItem::action("race_deny", "Not This Time"));
        }
        for (id, from, what) in &v.offers {
            items.push(MenuItem::action(format!("race_join_{id}"), format!("Join {from}'s Race: {what}")));
        }
        items.push(MenuItem::submenu("race_open", "Open a Race on a Track", "race_tracks"));
        items.push(MenuItem::action("race_quick", "Quick Race to My Map Waypoint"));
        items.push(MenuItem::submenu("race_make", "Make a Track", "race_maker"));
        items.push(MenuItem::label("race_how", "How it works", "Invite, drive to your spot, 3-2-1, GO"));
        items
    }

    fn invite_list(&self) -> Vec<MenuItem> {
        let in_race: Vec<u16> = self.race.race.as_ref().map(|r| r.lobby.iter().map(|(id, _)| *id).collect()).unwrap_or_default();
        let free: Vec<&(u16, String)> = self.others.iter().filter(|(id, _)| !in_race.contains(id)).collect();
        if free.is_empty() {
            return vec![MenuItem::label("race_inv_none", "Everyone here is in the race", "")];
        }
        let mut items = vec![MenuItem::action("race_inv_all", format!("Invite Everyone Here ({})", free.len()))];
        items.extend(free.iter().map(|(id, name)| MenuItem::action(format!("race_inv_{id}"), name.clone())));
        items
    }

    fn duels_page(&self) -> Vec<MenuItem> {
        if !self.duels {
            return vec![MenuItem::label("duel_off", "1v1 duels are off on this server", "")];
        }
        let mut items = Vec::new();
        if let Some((from, first_to, minutes)) = &self.duel_invite {
            let rule = if *minutes > 0 { format!("first to {first_to}, {minutes} min") } else { format!("first to {first_to}") };
            items.push(MenuItem::label("duel_inv", format!("{from} challenges you"), rule));
            items.push(MenuItem::action("duel_accept", "Fight"));
            items.push(MenuItem::action("duel_deny", "Not This Time"));
        }
        if let Some(name) = &self.opponent {
            items.push(MenuItem::label("duel_now", "In a 1v1 with", name.clone()));
            items.push(MenuItem::action("duel_forfeit", "Give Up This Duel"));
        } else if self.duel_invite.is_none() {
            items.push(MenuItem::submenu("duel_pick", "Challenge a Player", "duel_pick"));
        }
        if self.hosting {
            items.push(MenuItem::submenu("duel_rules", "Duel Rules (your server)", "duel_settings"));
        }
        items.push(MenuItem::label("duel_how", "How it works", "3-2-1, then each kill is a point"));
        items
    }

    fn duel_pick(&self) -> Vec<MenuItem> {
        if self.others.is_empty() {
            return vec![MenuItem::label("duel_pick_none", "Nobody else is here yet", "")];
        }
        self.others.iter().map(|(id, name)| MenuItem::action(format!("duel_vs_{id}"), name.clone())).collect()
    }

    fn tracks(&self, public: bool, laps: usize) -> Vec<MenuItem> {
        let mut items = vec![
            MenuItem::toggle_with_text("race_public", "Who Can Join", public, "Anyone (told to all)", "Only who I invite"),
            MenuItem::choice("race_laps", "Laps", LAPS.iter().map(|l| l.0.to_owned()).collect(), laps),
        ];
        match &self.race.tracks {
            None => items.push(MenuItem::label("race_tracks_wait", "Asking the server for its tracks", "")),
            Some(t) if t.is_empty() => items.push(MenuItem::label("race_tracks_none", "No tracks here yet", "Make one: Races > Make a Track")),
            Some(t) => {
                for (i, row) in t.iter().enumerate() {
                    let kind = crate::race::kind_text(if row.laps == 0 { vicelink_mp_server::race_kind::SPRINT } else { vicelink_mp_server::race_kind::LAPS }, row.laps);
                    let best = if row.best_ms > 0 { format!("  ·  best {} by {}", crate::race::clock(row.best_ms), row.best_by) } else { String::new() };
                    items.push(MenuItem::action(format!("race_track_{i}"), format!("{}  ·  {kind}{best}", row.name)));
                }
            }
        }
        items
    }
}

pub(super) fn event_pages() -> Vec<MenuPage> {
    let v = EventsView::default();
    let maker = vec![
        MenuItem::text_input("race_new_name", "1. Name It", TextInputField::new("Track name", 32)),
        MenuItem::choice("race_mk_laps", "2. Kind", MAKER_LAPS.iter().map(|l| l.0.to_owned()).collect(), 0),
        MenuItem::action("race_point", "3. Add a Point Where I Am"),
        MenuItem::action("race_undo", "Remove the Last Point"),
        MenuItem::action("race_save", "4. Save the Track"),
        MenuItem::action("race_cancel", "Drop It"),
        MenuItem::label("race_mk_tip", "Tip", "The first point is the start line"),
    ];
    vec![
        MenuPage::new("events", "Events", v.events()).with_hero(),
        MenuPage::new("races", "Races", v.races()).with_wide(true),
        MenuPage::new("race_tracks", "Open a Race", v.tracks(false, 0)).with_wide(true),
        MenuPage::new("race_invite", "Invite Players", v.invite_list()).with_wide(true),
        MenuPage::new("race_maker", "Make a Track", maker).with_wide(true),
        MenuPage::new("duels", "1v1 Duels", v.duels_page()).with_wide(true),
        MenuPage::new("tdm", "Team Deathmatch", v.tdm_page()).with_wide(true),
        MenuPage::new(
            "tdm_maker",
            "Make a Map",
            vec![
                MenuItem::action("tdm_go_zombie", "Go to Street Trash III").with_detail("The zombie city, outside the map"),
                MenuItem::text_input("tdm_new_name", "1. Name It", TextInputField::new("Map name", 40)),
                MenuItem::action("tdm_map_a", "2. Team 1 Spawn Here").with_detail("Where you stand, facing your way"),
                MenuItem::action("tdm_map_b", "3. Team 2 Spawn Here").with_detail("On the other side"),
                MenuItem::action("tdm_map_free", "Spawn for Either Team Here").with_detail("Used by whoever is safest there"),
                MenuItem::action("tdm_map_edge", "Border Corner Here").with_detail("Walk round the edge: 3 corners or more"),
                MenuItem::action("tdm_map_undo", "Remove the Last Point"),
                MenuItem::action("tdm_map_save", "4. Save the Map"),
                MenuItem::action("tdm_map_cancel", "Drop It"),
                MenuItem::label("tdm_mk_tip", "Tip", "Each point keeps where you stand and the way you face"),
            ],
        )
        .with_wide(true),
        MenuPage::new("duel_pick", "Challenge a Player", v.duel_pick()).with_wide(true),
    ]
}

fn toggle_value(m: &vicelink_mp_ui::Menu, page: &str, id: &str) -> Option<bool> {
    m.page(page)?.items.iter().find(|i| i.id == id).and_then(|i| match i.kind {
        MenuItemKind::Toggle { value, .. } => Some(value),
        _ => None,
    })
}

fn choice_value(m: &vicelink_mp_ui::Menu, page: &str, id: &str) -> Option<usize> {
    m.page(page)?.items.iter().find(|i| i.id == id).and_then(|i| match i.kind {
        MenuItemKind::Choice { selected, .. } => Some(selected),
        _ => None,
    })
}

#[cfg(test)]
thread_local! {
    /// Menu previews: the race view and "duels on" for this test thread only.
    pub(super) static PREVIEW: std::cell::RefCell<Option<(crate::race::MenuView, bool)>> = const { std::cell::RefCell::new(None) };
}

impl MpMenuController {
    pub(super) fn events_view(&self) -> EventsView {
        let now = std::time::Instant::now();
        #[cfg(test)]
        let preview = PREVIEW.with(|p| p.borrow().clone());
        #[cfg(not(test))]
        let preview: Option<(crate::race::MenuView, bool)> = None;
        let me = self.session.local_player_id;
        let name_of = |id: u16| self.session.roster.iter().find(|p| p.id == id).map_or_else(|| format!("Player {id}"), |p| p.name.clone());
        EventsView {
            connected: self.session.is_connected() && !crate::coop::active(),
            race: preview.as_ref().map_or_else(|| crate::race::menu_view(now), |p| p.0.clone()),
            tdm: crate::tdm::menu_view(now),
            duels: preview.as_ref().map_or_else(crate::duel::available, |p| p.1),
            duel_invite: crate::duel::invite(now).map(|i| (i.name, i.first_to, i.minutes)),
            opponent: crate::duel::opponent().map(name_of),
            hosting: self.session.is_hosting,
            others: self.session.roster.iter().filter(|p| p.id != 0 && p.id != me).map(|p| (p.id, p.name.clone())).collect(),
        }
    }

    /// Rebuilds the event pages when what they show changed (called every menu tick).
    pub(super) fn sync_event_pages(&mut self) {
        let v = self.events_view();
        if v == self.events {
            return;
        }
        let (public, laps) = (
            toggle_value(&self.ui.menu, "race_tracks", "race_public").unwrap_or(false),
            choice_value(&self.ui.menu, "race_tracks", "race_laps").unwrap_or(0),
        );
        let (events, races, tracks, invite, duels, pick) = (v.events(), v.races(), v.tracks(public, laps), v.invite_list(), v.duels_page(), v.duel_pick());
        let tdm = v.tdm_page();
        let shown = v.shown();
        let organizer_lobby = v.race.race.as_ref().is_some_and(|r| r.organizer && r.stage == "Lobby");
        let racing = v.race.race.is_some();
        self.events = v;
        self.ui.with_menu_mut(|m| {
            replace_items(m, "events", events);
            replace_items(m, "races", races);
            replace_items(m, "race_tracks", tracks);
            replace_items(m, "race_invite", invite);
            replace_items(m, "duels", duels);
            replace_items(m, "duel_pick", pick);
            replace_items(m, "tdm", tdm);
            // Pages that no longer apply close (the session ended, the lobby started, ...).
            let gone = |id: &str| match id {
                "events" | "races" | "duels" | "duel_pick" | "race_maker" | "tdm" | "tdm_maker" => !shown,
                "race_invite" => !shown || !organizer_lobby,
                "race_tracks" => !shown || racing,
                _ => false,
            };
            while m.page_stack.len() > 1 && gone(m.current_page_id()) {
                m.pop_page();
            }
        });
        self.sync_home_pages();
    }

    /// Event actions; `true` when `action` was one of them.
    pub(super) fn events_action(&mut self, action: &UiAction, fx: &mut MenuSideEffects) -> bool {
        let now = std::time::Instant::now();
        let send = |fx: &mut MenuSideEffects, cmd: String| fx.session_action = Some(MenuSessionAction::SendChat(cmd));
        match action {
            // Opening the track list asks the server for it (the answer fills the page).
            UiAction::PageChanged(p) if p == "race_tracks" => {
                crate::race::forget_tracks();
                send(fx, "/race tracks".into());
                self.sync_event_pages();
                false
            }
            UiAction::ChoiceChanged { id, index, .. } if id == "race_mk_laps" => {
                let laps = MAKER_LAPS.get(*index).map_or(0, |l| l.1);
                send(fx, format!("/race laps {laps}"));
                true
            }
            UiAction::ChoiceChanged { id, .. } | UiAction::ToggleChanged { id, .. } if id == "race_laps" || id == "race_public" => true,
            UiAction::ChoiceChanged { id, index, .. } if id == "tdm_weapons" => {
                crate::tdm::pick_loadout(*index);
                true
            }
            UiAction::TextSubmitted { id, value } if id == "tdm_open_map" || id == "tdm_new_name" => {
                let name = value.trim();
                if !name.is_empty() {
                    if id == "tdm_open_map" && !crate::profile::has_character() {
                        crate::toasts::push(crate::toasts::ToastKind::Warn, "Choose a character (Profile) to play a match", now);
                        self.refresh_hud();
                    } else {
                        send(fx, format!("{} {name}", if id == "tdm_open_map" { "/tdm open" } else { "/tdm map new" }));
                    }
                }
                true
            }
            UiAction::TextSubmitted { id, value } if id == "race_new_name" => {
                let name = value.trim();
                if !name.is_empty() {
                    send(fx, format!("/race new {name}"));
                    // A new track starts as a sprint: the Kind row says so.
                    let kind = choice_value(&self.ui.menu, "race_maker", "race_mk_laps").unwrap_or(0);
                    if kind != 0 {
                        self.ui.with_menu_mut(|m| {
                            if let Some(p) = m.page_mut("race_maker") {
                                for it in &mut p.items {
                                    if let (true, MenuItemKind::Choice { selected, .. }) = (it.id == "race_mk_laps", &mut it.kind) {
                                        *selected = 0;
                                    }
                                }
                            }
                        });
                    }
                }
                true
            }
            UiAction::Triggered(id) => {
                let close = |c: &mut Self, fx: &mut MenuSideEffects, why: &str| {
                    c.close_to_root(why);
                    fx.menu_closed = true;
                };
                match id.as_str() {
                    "race_accept" | "race_deny" => {
                        if let Some(cmd) = crate::race::answer(id == "race_accept", now) {
                            send(fx, cmd);
                        }
                        close(self, fx, "a race invite answer");
                    }
                    s if s.starts_with("race_join_") => {
                        if let Ok(race) = s["race_join_".len()..].parse::<u32>() {
                            send(fx, format!("/race join {race}"));
                            close(self, fx, "joining a race");
                        }
                    }
                    s if s.starts_with("race_track_") => {
                        let row = s["race_track_".len()..].parse::<usize>().ok().and_then(|i| self.events.race.tracks.as_ref()?.get(i).cloned());
                        if let Some(row) = row {
                            let public = toggle_value(&self.ui.menu, "race_tracks", "race_public").unwrap_or(false);
                            let laps = choice_value(&self.ui.menu, "race_tracks", "race_laps").and_then(|i| LAPS.get(i)).and_then(|l| l.1);
                            let mut cmd = format!("/race open {}", row.name);
                            if public {
                                cmd.push_str(" public");
                            }
                            if let Some(n) = laps {
                                cmd.push_str(&format!(" laps {n}"));
                            }
                            crate::race::note_opening(&row.name, now);
                            send(fx, cmd);
                            // The lobby shows on the Races page: invite from there.
                            self.ui.with_menu_mut(|m| {
                                if m.current_page_id() == "race_tracks" {
                                    m.pop_page();
                                }
                            });
                        }
                    }
                    "race_quick" => match crate::sync::markers::last_waypoint() {
                        Some(w) => {
                            crate::race::note_opening("Quick race", now);
                            send(fx, format!("/race quick {:.1} {:.1} {:.1}", w[0], w[1], w[2]));
                        }
                        None => {
                            crate::toasts::push(crate::toasts::ToastKind::Warn, "Set a waypoint on the map first: it is the finish", now);
                            self.refresh_hud();
                        }
                    },
                    "race_grid" => match crate::race::grid() {
                        Some(g) => {
                            crate::sync::character::request_teleport(g, "your grid spot".to_owned());
                            close(self, fx, "going to the race grid");
                        }
                        None => {
                            crate::toasts::push(crate::toasts::ToastKind::Warn, "Your grid spot is not known yet", now);
                            self.refresh_hud();
                        }
                    },
                    "race_ready" => send(fx, "/race ready".into()),
                    "race_reinvite" => send(fx, "/race reinvite".into()),
                    "race_start" => {
                        send(fx, "/race start".into());
                        close(self, fx, "starting the race");
                    }
                    "race_leave" => send(fx, "/race leave".into()),
                    "race_inv_all" => {
                        let ids: Vec<String> = self.events.others.iter().map(|(id, _)| format!("#{id}")).collect();
                        if !ids.is_empty() {
                            send(fx, format!("/race invite {}", ids.join(" ")));
                        }
                    }
                    s if s.starts_with("race_inv_") => {
                        if let Ok(pid) = s["race_inv_".len()..].parse::<u16>() {
                            send(fx, format!("/race invite #{pid}"));
                        }
                    }
                    "race_point" => send(fx, "/race point".into()),
                    "race_undo" => send(fx, "/race undo".into()),
                    "race_save" => send(fx, "/race save".into()),
                    "race_cancel" => send(fx, "/race cancel".into()),
                    "duel_accept" | "duel_deny" => {
                        match crate::duel::answer(id == "duel_accept", crate::profile::has_character(), now) {
                            Ok(cmd) => {
                                send(fx, cmd.to_owned());
                                close(self, fx, "a duel answer");
                            }
                            Err(why) => {
                                crate::toasts::push(crate::toasts::ToastKind::Warn, why, now);
                                self.refresh_hud();
                            }
                        }
                    }
                    "tdm_open_zombie" | "tdm_join" => {
                        if crate::profile::has_character() {
                            send(fx, if id == "tdm_join" { "/tdm join".into() } else { "/tdm open Street Trash III".into() });
                        } else {
                            crate::toasts::push(crate::toasts::ToastKind::Warn, "Choose a character (Profile) to play a match", now);
                            self.refresh_hud();
                        }
                    }
                    "tdm_team" => send(fx, "/tdm team".into()),
                    "tdm_ready" => send(fx, "/tdm ready".into()),
                    "tdm_start" => {
                        send(fx, "/tdm start".into());
                        close(self, fx, "starting the match");
                    }
                    "tdm_leave" => send(fx, "/tdm leave".into()),
                    "tdm_end" => send(fx, "/tdm end".into()),
                    "tdm_maps" => send(fx, "/tdm maps".into()),
                    "tdm_map_a" => send(fx, "/tdm map a".into()),
                    "tdm_map_b" => send(fx, "/tdm map b".into()),
                    "tdm_map_free" => send(fx, "/tdm map free".into()),
                    "tdm_map_edge" => send(fx, "/tdm map edge".into()),
                    "tdm_go_zombie" => {
                        if crate::free_tools::request_place(0) {
                            close(self, fx, "travelling to Street Trash III");
                        } else {
                            crate::toasts::push(crate::toasts::ToastKind::Warn, crate::free_tools::blocked().unwrap_or("This server does not allow the tools"), std::time::Instant::now());
                        }
                    }
                    "tdm_map_undo" => send(fx, "/tdm map undo".into()),
                    "tdm_map_save" => send(fx, "/tdm map save".into()),
                    "tdm_map_cancel" => send(fx, "/tdm map cancel".into()),
                    "duel_forfeit" => {
                        send(fx, "/forfeit".into());
                        close(self, fx, "giving up the duel");
                    }
                    s if s.starts_with("duel_vs_") => {
                        if let Ok(pid) = s["duel_vs_".len()..].parse::<u16>() {
                            match crate::duel::challenge(pid, crate::profile::has_character()) {
                                Ok(cmd) => {
                                    send(fx, cmd);
                                    close(self, fx, "a duel invite");
                                }
                                Err(why) => {
                                    crate::toasts::push(crate::toasts::ToastKind::Warn, why, now);
                                    self.refresh_hud();
                                }
                            }
                        }
                    }
                    _ => return false,
                }
                true
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(items: &[MenuItem]) -> Vec<&str> {
        items.iter().map(|i| i.id.as_str()).collect()
    }

    #[test]
    fn pages_show_only_what_can_be_done_now() {
        let mut v = EventsView { connected: true, duels: true, ..Default::default() };
        assert!(v.shown(), "duels alone show Events");
        assert_eq!(ids(&v.races()), ["race_off"]);
        v.race.available = true;
        assert_eq!(ids(&v.races()), ["race_open", "race_quick", "race_make", "race_how"]);
        v.race.invite = Some((4, "Kai".into(), "Dock (2 laps)".into()));
        v.race.offers = vec![(5, "Mo".into(), "Hill (1/16 racers)".into())];
        assert_eq!(ids(&v.races())[..4], ["race_inv", "race_accept", "race_deny", "race_join_5"]);
        assert_eq!(v.chip().map(|c| c.0), Some("Invited".into()));
        v.race.invite = None;
        v.race.offers.clear();
        v.race.race = Some(crate::race::RaceView { id: 4, track: "Dock".into(), kind: "2 laps".into(), stage: "Lobby", organizer: true, lobby: vec![(1, 2), (2, 1)], ..Default::default() });
        let r = v.races();
        assert_eq!(ids(&r), ["race_now", "race_lobby", "race_grid", "race_ready", "race_invite", "race_reinvite", "race_start", "race_leave"]);
        assert!(!r[6].enabled, "one ready: no start yet");
        v.others = vec![(2, "Kai".into()), (3, "Mo".into())];
        assert_eq!(ids(&v.invite_list()), ["race_inv_all", "race_inv_3"], "Kai is in the lobby already");
        assert_eq!(v.chip().map(|c| c.0), Some("Lobby".into()));
        // Duels: challenge, then the fight.
        assert_eq!(ids(&v.duels_page()), ["duel_pick", "duel_how"]);
        assert_eq!(ids(&v.duel_pick()), ["duel_vs_2", "duel_vs_3"]);
        v.opponent = Some("Kai".into());
        v.hosting = true;
        assert_eq!(ids(&v.duels_page()), ["duel_now", "duel_forfeit", "duel_rules", "duel_how"]);
        v.race.tracks = Some(vec![vicelink_mp_server::RaceTrackRow { name: "Dock".into(), laps: 2, points: 8, best_ms: 83_456, best_by: "Kai".into() }]);
        let t = v.tracks(true, 0);
        assert_eq!(t[2].label, "Dock  ·  2 laps  ·  best 1:23.4 by Kai");
        v.connected = false;
        assert!(!v.shown());
    }
}
