// SPDX-License-Identifier: GPL-3.0-or-later
//! Home pages (0.20.0): the root (Online / Co-op Story / Me before joining; the session's own
//! cards inside one), the Online, Co-op Story and Me pages, and "Who do you play?". Chips come
//! from live data only: no chip when nothing is known.

use super::*;
use crate::coop::StoryPick;
use vicelink_mp_ui::icons::ui;

/// Everything the home pages show; they are rebuilt only when this changes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct HomeView {
    connected: bool,
    coop: bool,
    hosting: bool,
    tools: bool,
    title: String,
    servers: Option<(String, u8)>,
    friends_on: usize,
    here: usize,
    signed_in: bool,
    me: String,
    picks: Vec<StoryPick>,
    /// The Events card (free roam on a server with races or duels) and its chip.
    events: Option<Option<(String, u8)>>,
}

pub(super) const STORY_NAMES: [&str; 3] = ["Jason", "Lucia", "My Character"];

fn tile(id: &str, icon: u8, label: &str, target: &str, detail: &str) -> MenuItem {
    MenuItem::submenu(id, format!("{}{label}", ic(icon)), target).with_detail(detail)
}

fn action_tile(id: &str, icon: u8, label: &str, detail: &str) -> MenuItem {
    MenuItem::action(id, format!("{}{label}", ic(icon))).with_detail(detail)
}

fn chip(item: MenuItem, chip: Option<(String, u8)>) -> MenuItem {
    match chip {
        Some((text, level)) => item.with_chip(text, level),
        None => item,
    }
}

fn plural(n: usize, one: &str, many: &str) -> String {
    if n == 1 { format!("1 {one}") } else { format!("{n} {many}") }
}

/// Which character `me` plays in `picks`, if any.
fn my_pick<'a>(picks: &'a [StoryPick], me: &str) -> Option<&'a StoryPick> {
    picks.iter().find(|p| p.players.iter().any(|n| n == me))
}

impl HomeView {
    fn root(&self) -> (String, Vec<MenuItem>) {
        let here = (self.here > 0).then(|| (format!("{} here", self.here), 4));
        let friends = (self.friends_on > 0).then(|| (plural(self.friends_on, "friend on", "friends on"), 0));
        let me = chip(tile("me", ui::PERSON, "Me", "me", "Your character, friends and account"), friends);
        // In a session the list stays reachable: this server is marked, another one asks first.
        let browser = chip(tile("browser", ui::MAP, "Server Browser", "browser", "Every server, yours marked"), self.servers.clone());
        let mut items = Vec::new();
        if !self.connected {
            items.push(chip(tile("online", ui::MAP, "Online", "online", "Free roam with everyone on a server"), self.servers.clone()));
            items.push(tile("coop", ui::GANGS, "Co-op Story", "coop", "Play the story together, as Jason, Lucia or you"));
            items.push(me);
        } else if self.coop {
            let mine = my_pick(&self.picks, &self.me).and_then(|p| STORY_NAMES.get(usize::from(p.who)));
            items.push(chip(
                tile("story_char", ui::PERSON, "Story Character", "story_char", "Switch between Jason, Lucia and yours"),
                mine.map(|n| (format!("You: {n}"), 3)),
            ));
            items.push(chip(tile("players", ui::GANGS, "Players", "players", "Who plays whom in this story"), here));
            items.push(browser);
            items.push(action_tile("switch_online", ui::ARROW, "Switch to Online", "Leave and pick a free roam server"));
            if self.tools {
                items.push(tile("tools", ui::RACING, "Tools", "tools", "Weapons, cars, waypoint, teleport"));
            }
        } else {
            if self.tools {
                items.push(tile("tools", ui::RACING, "Tools", "tools", "Weapons, cars, waypoint, teleport"));
            }
            items.push(chip(tile("players", ui::GANGS, "Players", "players", "Who is here, chat, scores"), here));
            if let Some(c) = &self.events {
                items.push(chip(tile("events", ui::STAR, "Events", "events", "Races and 1v1 duels"), c.clone()));
            }
            items.push(me);
            items.push(browser);
            items.push(action_tile("switch_coop", ui::ARROW, "Switch to Co-op", "Leave and pick a story game"));
        }
        if self.connected && self.hosting {
            items.push(tile("host", ui::FLAG, "Your Server", "host", "Link, status, stop hosting"));
        }
        items.push(tile("settings", ui::SETTINGS, "Settings", "settings", "Keys, sound, voice"));
        if self.connected {
            items.push(action_tile("leave", ui::QUIT, "Leave", "Back to your own game"));
        } else {
            items.push(tile("about", ui::HELP, "About", "about", "Version and credits"));
        }
        let title = if self.connected { self.title.clone() } else { "Main Menu".to_owned() };
        (title, items)
    }

    fn online(&self) -> Vec<MenuItem> {
        let mut items = vec![
            chip(tile("browser", ui::MAP, "Server Browser", "browser", "Every server in one list, sorted your way"), self.servers.clone()),
            tile("join", ui::LOCATION, "Join by Link", "join", "Paste a friend's link or an address"),
            action_tile("host_online", ui::FLAG, "Host a Free Roam Game", "Friends join you, your IP stays hidden"),
        ];
        // Host Rules change nothing on someone else's server (0.19.0).
        if !self.connected || self.hosting {
            items.push(tile("host_settings", ui::RACING, "Host Rules", "host_settings", "PvP, duels, world"));
        }
        items
    }

    fn coop_page(&self) -> Vec<MenuItem> {
        vec![
            tile("story_char", ui::PERSON, "Story Character", "story_char", "Jason, Lucia or your own character"),
            tile("browser", ui::MAP, "Server Browser", "browser", "The same list, Co-op servers are marked"),
            tile("join", ui::LOCATION, "Join by Link", "join", "Link or address"),
            action_tile("host_coop_game", ui::FLAG, "Host a Co-op Game", "Your story, friends join you"),
            tile("saves", ui::SHIELD, "Story Saves", "saves", "Your saves by mission, with backups"),
        ]
    }

    fn me_page(&self) -> Vec<MenuItem> {
        vec![
            tile("profile", ui::PERSON, "Character", "profile", "Who you play as online"),
            chip(tile("friends", ui::STAR, "Friends", "friends", "Codes and who is playing"), (self.friends_on > 0).then(|| (format!("{} on", self.friends_on), 0))),
            chip(tile("account", ui::SHIELD, "Account", "account", "Sign in with Fluxer"), self.signed_in.then(|| ("Signed in".to_owned(), 0))),
            tile("saves", ui::FLAG, "Story Saves", "saves", "Your saves by mission, with backups"),
            tile("sessions", ui::MAP, "Sessions", "sessions", "Where you played, how long, who you met"),
        ]
        .into_iter()
        // While Vice Link's apps are in the game's phone (0.25.0), Friends is there (its codes
        // page still opens from the phone's Friends app).
        .filter(|i| !(i.id == "friends" && crate::phone::apps::live()))
        .collect()
    }

    /// "Who do you play?": one card each; with nothing known every card is free.
    fn story(&self) -> Vec<MenuItem> {
        const DETAILS: [&str; 3] = [
            "Pick him and the story follows you.",
            "Pick her and the story follows you.",
            "Your own look, helping Jason and Lucia.",
        ];
        (0u8..3)
            .map(|who| {
                let pick = self.picks.iter().find(|p| p.who == who);
                let icon = if who == 2 { ui::STAR } else { ui::PERSON };
                let (detail, chip_, enabled) = match pick {
                    None => (DETAILS[usize::from(who)].to_owned(), ("Free".to_owned(), 0), true),
                    Some(p) => {
                        let note = if p.note.is_empty() { DETAILS[usize::from(who)].to_owned() } else { p.note.clone() };
                        let chip_ = if p.players.contains(&self.me) {
                            ("You".to_owned(), 3)
                        } else if let Some(first) = p.players.first() {
                            (format!("Taken by {first}"), 1)
                        } else {
                            ("Free".to_owned(), 0)
                        };
                        (note, chip_, p.can_pick)
                    }
                };
                action_tile(&format!("story_{who}"), icon, STORY_NAMES[usize::from(who)], &detail)
                    .with_chip(chip_.0, chip_.1)
                    .with_enabled(enabled)
            })
            .collect()
    }
}

/// The pages as first built (no session, nothing fetched yet).
pub(super) fn home_pages() -> Vec<MenuPage> {
    let v = HomeView::default();
    let (title, root) = v.root();
    let story = MenuPage::new("story_char", "Who do you play?", v.story()).with_hero();
    vec![
        MenuPage::new("root", title, root).with_hero(),
        MenuPage::new("online", "Online", v.online()).with_hero(),
        MenuPage::new("coop", "Co-op Story", v.coop_page()).with_hero(),
        MenuPage::new("me", "Me", v.me_page()).with_hero(),
        MenuPage { enter_hint: Some("Play as".into()), ..story },
    ]
}

/// Puts `items` on `page`, keeping the selected card when it is still there.
fn set_items(m: &mut Menu, page: &str, title: Option<String>, items: Vec<MenuItem>) {
    let Some(p) = m.page_mut(page) else { return };
    let prev = p.selected_item().map(|i| i.id.clone());
    if let Some(t) = title {
        p.title = t;
    }
    p.items = items;
    match prev.and_then(|id| p.items.iter().position(|i| i.id == id && i.is_selectable())) {
        Some(i) => p.selected = i,
        None => p.select_first_selectable(),
    }
    p.sync_scroll();
}

impl MpMenuController {
    fn home_view(&self) -> HomeView {
        let connected = self.session.is_connected();
        let friends_on = if connected {
            self.session.roster.iter().filter(|p| p.id != self.session.local_player_id && crate::friends::is_friend_player(p.id)).count()
        } else {
            // Friends hosting a listed server (matched by host name, as the list marks them).
            self.browser.rows.iter().filter(|r| crate::friends::is_friend_name(&r.host_name)).count()
        };
        HomeView {
            connected,
            coop: connected && crate::coop::active(),
            hosting: self.session.is_hosting,
            tools: connected && crate::free_tools::allowed(),
            title: if self.session.server_name.is_empty() { "Server".to_owned() } else { self.session.server_name.clone() },
            servers: self.server_count_chip(),
            friends_on,
            here: if connected { self.session.roster.len() } else { 0 },
            signed_in: crate::account::status().name.is_some(),
            me: self.config.player_name.clone(),
            picks: crate::coop::story_picks(),
            events: self.events.shown().then(|| self.events.chip()),
        }
    }

    /// Rebuilds the home pages when what they show changed.
    pub(super) fn sync_home_pages(&mut self) {
        let v = self.home_view();
        if v == self.home {
            return;
        }
        let (title, root) = v.root();
        let (online, coop, me, story) = (v.online(), v.coop_page(), v.me_page(), v.story());
        let tools = v.tools;
        let connected = v.connected;
        self.home = v;
        self.ui.with_menu_mut(|m| {
            set_items(m, "root", Some(title), root);
            set_items(m, "online", None, online);
            set_items(m, "coop", None, coop);
            set_items(m, "me", None, me);
            set_items(m, "story_char", None, story);
            // Pages that only exist inside a session close when it ends.
            if !connected {
                while m.page_stack.len() > 1 && matches!(m.current_page_id(), "players" | "player_action" | "chat" | "con_player" | "scoreboard") {
                    m.pop_page();
                }
            }
            if !tools {
                while m.page_stack.len() > 1 && matches!(m.current_page_id(), "tools" | "weapons" | "cars" | "saved_cars" | "tune") {
                    m.pop_page();
                }
            }
        });
    }

    /// Home actions; `true` when `action` was one of them.
    pub(super) fn home_action(&mut self, action: &UiAction, fx: &mut MenuSideEffects) -> bool {
        let UiAction::Triggered(id) = action else { return false };
        match id.as_str() {
            "switch_coop" | "switch_online" => {
                // Leave cleanly first, then land on the other kind of game.
                fx.session_action = Some(MenuSessionAction::Leave);
                let target = if id == "switch_coop" { "coop" } else { "online" };
                self.ui.with_menu_mut(|m| {
                    m.page_stack = vec!["root".into(), target.into()];
                    if let Some(p) = m.page_mut(target) {
                        p.select_first_selectable();
                    }
                });
                true
            }
            "host_online" | "host_coop_game" => {
                let coop = id == "host_coop_game";
                // Hosting already: the page shows that game as it is.
                if !self.host.active && self.config.coop != coop {
                    self.config.coop = coop;
                    fx.save_config = true;
                }
                let title = if coop { "Host a Co-op Game" } else { "Host a Free Roam Game" };
                let on = self.config.coop;
                self.ui.with_menu_mut(|m| {
                    if let Some(p) = m.page_mut("host") {
                        p.title = title.into();
                        for item in &mut p.items {
                            if let (true, MenuItemKind::Toggle { value, .. }) = (item.id == "host_coop", &mut item.kind) {
                                *value = on;
                            }
                        }
                        p.select_first_selectable();
                    }
                    m.push_page("host");
                });
                self.sync_host_page();
                true
            }
            s if s.starts_with("story_") => {
                if let Ok(who) = s["story_".len()..].parse::<u8>()
                    && who < 3
                {
                    fx.session_action = Some(MenuSessionAction::PickStory(who));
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
    fn root_cards_for_each_kind_of_game() {
        let mut v = HomeView::default();
        assert_eq!(ids(&v.root().1), ["online", "coop", "me", "settings", "about"]);
        assert!(v.root().1[0].chip.is_none(), "no list fetched yet: no count");
        v.servers = Some(("6 servers".into(), 4));
        assert_eq!(v.root().1[0].chip.as_ref().map(|c| c.0.as_str()), Some("6 servers"));

        v.connected = true;
        v.title = "Sunset Drive".into();
        v.tools = true;
        assert_eq!(v.root().0, "Sunset Drive");
        assert_eq!(ids(&v.root().1), ["tools", "players", "me", "browser", "switch_coop", "settings", "leave"]);
        v.hosting = true;
        assert_eq!(ids(&v.root().1), ["tools", "players", "me", "browser", "switch_coop", "host", "settings", "leave"]);
        v.events = Some(Some(("Invited".into(), 3)));
        assert_eq!(ids(&v.root().1), ["tools", "players", "events", "me", "browser", "switch_coop", "host", "settings", "leave"]);
        v.events = None;

        v.coop = true;
        v.hosting = false;
        v.tools = false;
        assert_eq!(ids(&v.root().1), ["story_char", "players", "browser", "switch_online", "settings", "leave"]);
        assert!(v.root().1[0].chip.is_none(), "who you play is not known");
        v.me = "Nova".into();
        v.picks = vec![StoryPick { who: 1, players: vec!["Nova".into()], can_pick: true, note: String::new() }];
        assert_eq!(v.root().1[0].chip.as_ref().map(|c| c.0.as_str()), Some("You: Lucia"));
    }

    #[test]
    fn story_cards_are_free_until_the_backend_says_otherwise() {
        let mut v = HomeView { me: "Nova".into(), ..Default::default() };
        let cards = v.story();
        assert_eq!(ids(&cards), ["story_0", "story_1", "story_2"]);
        assert!(cards.iter().all(|c| c.enabled && c.chip.as_ref().is_some_and(|c| c.0 == "Free")));
        v.picks = vec![
            StoryPick { who: 0, players: vec!["Kai".into()], can_pick: false, note: "Kai plays him in this story.".into() },
            StoryPick { who: 2, players: vec!["Nova".into()], can_pick: true, note: String::new() },
        ];
        let cards = v.story();
        assert_eq!(cards[0].chip.as_ref().map(|c| c.0.as_str()), Some("Taken by Kai"));
        assert!(!cards[0].enabled);
        assert_eq!(cards[0].detail, "Kai plays him in this story.");
        assert_eq!(cards[2].chip.as_ref().map(|c| c.0.as_str()), Some("You"));
        assert!(cards[1].enabled, "no pick known for Lucia: free");
    }
}
