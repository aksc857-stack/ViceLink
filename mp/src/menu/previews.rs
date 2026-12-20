// SPDX-License-Identifier: GPL-3.0-or-later
//! The 0.20.0 menus as the mod builds them, drawn to PNG with made-up servers, news and players:
//! `VICELINK_PREVIEW_DIR=<folder> cargo test -p vicelink-mp --lib render_real_menus -- --ignored`
//! (`VICELINK_PREVIEW_ICONS=<icons.rgba>` adds the game's icons).

use super::*;
use crate::master::{ListedServer, ServerEntry as ListedEntry, ServerListing};
use crate::net::probe::Ping;
use vicelink_mp_ui::icons::{IconAtlas, NEWS_IMAGE_H, NEWS_IMAGE_W, set_icon_atlas};

#[allow(clippy::too_many_arguments)]
fn server(id: u8, name: &str, host: &str, players: u16, max: u16, ver: &str, addr: &str, f: impl FnOnce(&mut ListedServer)) -> ListedServer {
    let mut s = ListedServer {
        entry: ListedEntry {
            server_id: format!("{id:032x}"),
            name: name.into(),
            host_name: host.into(),
            players,
            max_players: max,
            mp_version: ver.into(),
            proto_version: u32::from(vicelink_mp_proto::PROTO_VERSION),
            address: addr.into(),
            uses_tunnel: addr.starts_with("https://"),
            ..Default::default()
        },
        listing: ServerListing { caps: Some(vicelink_mp_proto::caps::ALL_V3), ..Default::default() },
    };
    f(&mut s);
    s
}

fn servers() -> Vec<ListedServer> {
    let text = |s: &str| Some(s.to_owned());
    let tags = |t: &[&str]| t.iter().map(|t| (*t).to_owned()).collect::<Vec<_>>();
    vec![
        server(1, "Night Market Roleplay", "Lumi", 16, 16, MP_VERSION, "198.51.100.2:27460", |s| {
            s.listing.icon_hash = Some("1".repeat(64));
            s.listing.description = text("Serious roleplay downtown. Apply for an account first.");
            s.listing.tags = tags(&["roleplay"]);
            s.listing.uptime_s = Some(6 * 86_400 + 3600);
            s.listing.requires_account = true;
        }),
        server(2, "Sunset Drive Free Roam", "Nova", 12, 32, MP_VERSION, "https://sunset-drive.trycloudflare.com", |s| {
            s.listing.icon_hash = Some("2".repeat(64));
            s.entry.region = Some("EU-West".into());
            s.listing.description = text("Relaxed free roam on the coast. Races at the pier every evening, no griefing, friendly staff.");
            s.listing.tags = tags(&["freeroam", "chill", "racing"]);
            s.listing.uptime_s = Some(2 * 86_400 + 5 * 3600);
            s.listing.website = text("https://sunset-drive.example.org");
            s.listing.peak_today = Some(21);
        }),
        server(3, "Ocean Beach Racing", "Remy", 6, 8, MP_VERSION, "203.0.113.5:27460", |s| {
            s.listing.icon_hash = Some("3".repeat(64));
            s.entry.region = Some("US-East".into());
            s.listing.description = text("Street races and drift nights. Ask for the password on our page.");
            s.listing.tags = tags(&["racing", "drift"]);
            s.listing.uptime_s = Some(86_400 + 2 * 3600);
            s.listing.password = true;
            s.listing.mods_count = 2;
            s.listing.website = text("https://oceanbeach.example.net");
        }),
        server(4, "Kai's Story", "Kai", 3, 6, MP_VERSION, "https://kai-story.trycloudflare.com", |s| {
            s.entry.coop = true;
            s.listing.description = text("Chapter 1 with friends. We play most evenings.");
            s.listing.tags = tags(&["coop", "chill"]);
            s.listing.uptime_s = Some(5 * 3600 + 12 * 60);
        }),
        server(5, "Harbor Duels 1v1", "Ivo", 3, 10, "0.19.0", "https://harbor-duels.trycloudflare.com", |s| {
            s.listing.tags = tags(&["duel", "pvp"]);
            s.listing.uptime_s = Some(3 * 3600 + 40 * 60);
            s.listing.caps = Some(vicelink_mp_proto::caps::ALL_V3 & !vicelink_mp_proto::caps::VOICE);
        }),
        server(6, "Palm Grove Cruise", "Teo", 0, 8, MP_VERSION, "192.0.2.44:27460", |s| {
            s.entry.region = Some("ASIA".into());
            s.listing.description = text("Slow cruising and car meets.");
            s.listing.tags = tags(&["chill"]);
            s.listing.uptime_s = Some(40 * 60);
        }),
    ]
}

/// A made-up 512 x 288 picture: a sunset gradient with a sea line.
fn picture() -> Vec<u8> {
    let (w, h) = (NEWS_IMAGE_W as usize, NEWS_IMAGE_H as usize);
    let mut px = vec![0u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            let t = y as f32 / h as f32;
            let sea = y > h * 2 / 3;
            let (r, g, b) = if sea { (20.0, 60.0 + 40.0 * t, 110.0 + 30.0 * t) } else { (255.0 - 60.0 * t, 120.0 + 60.0 * (1.0 - t), 90.0 + 120.0 * t) };
            let sun = ((x as f32 - 330.0).powi(2) + (y as f32 - 170.0).powi(2)).sqrt() < 46.0 && !sea;
            let i = (y * w + x) * 4;
            px[i..i + 4].copy_from_slice(&if sun { [255, 236, 170, 255] } else { [r as u8, g as u8, b as u8, 255] });
        }
    }
    px
}

/// A made-up server logo: a ring in two colours around a dot (frame `f` turns it).
fn logo(c1: [u8; 3], c2: [u8; 3], f: usize) -> vicelink_icons::logo::Frame {
    use vicelink_icons::logo::LOGO_PX;
    let mut rgba = vec![0u8; LOGO_PX * LOGO_PX * 4];
    let c = LOGO_PX as f32 / 2.0;
    for y in 0..LOGO_PX {
        for x in 0..LOGO_PX {
            let (dx, dy) = (x as f32 + 0.5 - c, y as f32 + 0.5 - c);
            let d = (dx * dx + dy * dy).sqrt();
            let t = ((dy.atan2(dx) / std::f32::consts::TAU + 0.5 + f as f32 * 0.25) % 1.0).clamp(0.0, 1.0);
            let col: [u8; 3] = std::array::from_fn(|k| (f32::from(c1[k]) * (1.0 - t) + f32::from(c2[k]) * t) as u8);
            if (18.0..28.0).contains(&d) || d < 9.0 {
                rgba[(y * LOGO_PX + x) * 4..][..4].copy_from_slice(&[col[0], col[1], col[2], 255]);
            }
        }
    }
    vicelink_icons::logo::Frame { rgba, delay_ms: if f > 0 || c1 == [56, 214, 245] { 160 } else { 0 } }
}

/// The made-up servers' logos (one moving), as if fetched; returns the logo sheet.
fn add_logos(c: &mut MpMenuController) -> Vec<u8> {
    for (_, hash) in c.take_logo_fetches() {
        let frames = match hash.as_bytes()[0] {
            b'1' => vec![logo([255, 79, 163], [255, 138, 92], 0)],
            b'2' => vec![logo([255, 195, 77], [255, 79, 163], 0)],
            _ => (0..4).map(|f| logo([56, 214, 245], [123, 92, 255], f)).collect(),
        };
        c.apply_logo(&hash, Ok(frames));
    }
    let (generation, sheet) = c.take_logo_sheet().expect("logos");
    c.set_logos_uploaded(generation);
    c.browser_tick(std::time::Instant::now(), &mut MenuSideEffects::default());
    sheet
}

/// Kai is a friend in the drawn screens (the friend list is global: never in the parallel tests).
static WITH_FRIEND: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn controller() -> MpMenuController {
    let mut cfg = MpConfig {
        player_name: "Tide".into(),
        favourite_servers: vec!["https://sunset-drive.trycloudflare.com".into()],
        recent_servers: vec!["https://sunset-drive.trycloudflare.com".into(), "203.0.113.5:27460".into()],
        ..Default::default()
    };
    if WITH_FRIEND.load(std::sync::atomic::Ordering::Relaxed) {
        cfg.friends = vec![crate::friends::Friend { name: "Kai".into(), tag: 1234, id: None }];
    }
    MpMenuController::new(cfg, AboutSnapshot::default())
}

/// Opens the list with the made-up servers, pings and news (picture on the "GPU" already).
fn with_list(c: &mut MpMenuController) {
    c.handle_event(InputEvent::ToggleOpen);
    c.ui.with_menu_mut(|m| m.page_stack = vec!["root".into(), "online".into(), "browser".into()]);
    let mut fx = MenuSideEffects::default();
    c.begin_browser_refresh(&mut fx);
    c.apply_browser_result(Ok(servers()));
    let (round, _) = c.take_ping_targets().expect("pings");
    let names = ["Nova", "Lumi", "Remy", "Kai", "Ivo", "Teo", "Ava", "Bo", "Cy", "Dee", "Eli", "Fay"];
    for (name, ms, pvp, n) in [("Night Market Roleplay", 140, false, 16), ("Sunset Drive Free Roam", 38, false, 12), ("Ocean Beach Racing", 92, true, 6), ("Kai's Story", 54, false, 3), ("Palm Grove Cruise", 230, false, 0)] {
        let row = c.browser_rows().iter().position(|r| r.name == name).expect("row");
        let r = &c.browser_rows()[row];
        // The server's own answer: what the status query brings (names, PvP, uptime).
        let answer = vicelink_mp_proto::InfoResponse {
            server_name: r.name.clone(),
            players: u8::try_from(r.players).unwrap_or(u8::MAX),
            max_players: u8::try_from(r.max_players).unwrap_or(u8::MAX),
            mp_version: r.mp_version.clone(),
            status: Some(vicelink_mp_proto::ServerStatus {
                password: r.password,
                pvp,
                coop: r.coop,
                shared_people: true,
                uptime_s: r.uptime_s.unwrap_or(0) as u32,
                player_names: names.iter().cycle().take(n).map(|n| (*n).to_owned()).collect(),
            }),
            ..Default::default()
        };
        c.apply_ping(round, row, (Ping::Ms(ms), Some(answer)));
    }
    // A second ping for Sunset Drive: the range seen.
    let (round, _) = { c.apply_browser_result(Ok(servers())); c.take_ping_targets().expect("pings") };
    let row = c.browser_rows().iter().position(|r| r.name == "Sunset Drive Free Roam").expect("row");
    c.apply_ping(round, row, (Ping::Ms(52), None));
    // A server on the local network.
    let lan = vicelink_mp_proto::InfoResponse { server_name: "Garage PC".into(), players: 1, max_players: 4, mp_version: MP_VERSION.into(), ..Default::default() };
    c.apply_lan(Ok(vec![("192.168.1.20:27460".parse().expect("addr"), Ping::Ms(1), lan)]));
    let feed = crate::news::parse(
        200,
        br#"{"version_latest":"0.20.0","items":[
            {"date":"2026-12-14","title":"New menus are here","lines":["Online, Co-op Story and Me on the first page","One Server Browser for every server, Co-op ones marked","Everything about a server on the right before you join"],"image":"menus"},
            {"date":"2026-12-01","title":"Server owners","lines":["Descriptions, tags, websites and icons in the list","Bans and rules pages"]}]}"#,
    )
    .expect("feed");
    let (seq, _) = c.apply_news(Ok(feed)).expect("picture");
    c.news_image_ready(seq);
    add_logos(c);
}

fn select(c: &mut MpMenuController, id: &str) {
    c.ui.with_menu_mut(|m| {
        let p = m.current_page_mut().expect("page");
        p.selected = p.items.iter().position(|i| i.id == id).unwrap_or_else(|| panic!("{id}"));
        p.sync_scroll();
    });
}

fn select_server(c: &mut MpMenuController, name: &str) {
    let row = c.browser_rows().iter().position(|r| r.name == name).expect("row");
    select(c, &format!("browser_server_{row}"));
}

fn open(c: &mut MpMenuController, stack: &[&str]) {
    c.ui.with_menu_mut(|m| {
        m.page_stack = stack.iter().map(|s| (*s).to_owned()).collect();
        if !m.is_open() {
            m.open_menu();
        }
    });
}

fn connected(server: &str, players: u16, hosting: bool) -> SessionSnapshot {
    let names = ["Tide", "Kai", "Lumi", "Nova", "Remy", "Ivo", "Teo", "Ava", "Bo", "Cy", "Dee", "Eli"];
    SessionSnapshot {
        state: SessionState::Connected,
        local_player_id: 1,
        local_player_name: "Tide".into(),
        server_name: server.into(),
        host_name: "Kai".into(),
        max_players: 32,
        player_count: usize::from(players),
        rtt_ms: Some(38),
        is_hosting: hosting,
        roster: (0..players).map(|i| RosterPlayer { id: i + 1, name: names[usize::from(i) % names.len()].into(), ping_ms: 20 + i * 7 }).collect(),
        ..SessionSnapshot::default()
    }
}

/// Each screen: name, and the controller in that state.
fn screens() -> Vec<(&'static str, MpMenuController)> {
    let mut v = Vec::new();
    let mut c = controller();
    with_list(&mut c);
    open(&mut c, &["root"]);
    v.push(("v01-home", c));
    for (name, page, sel) in [("v02-online", "online", "browser"), ("v03-coop", "coop", "story_char"), ("v04-who-do-you-play", "story_char", "story_0"), ("v05-me", "me", "friends")] {
        let mut c = controller();
        with_list(&mut c);
        open(&mut c, &["root", page]);
        select(&mut c, sel);
        v.push((name, c));
    }
    let mut c = controller();
    with_list(&mut c);
    select(&mut c, "browser_refresh");
    v.push(("v06-browser-news", c));
    let mut c = controller();
    with_list(&mut c);
    c.apply_news(Err("no answer from the news server".into()));
    select(&mut c, "browser_refresh");
    v.push(("v07-browser-news-fallback", c));
    let mut c = controller();
    with_list(&mut c);
    select_server(&mut c, "Kai's Story");
    v.push(("v08-browser-coop-selected", c));
    let mut c = controller();
    with_list(&mut c);
    let mut fx = MenuSideEffects::default();
    c.apply_action(UiAction::ToggleChanged { id: "bf_hide_empty".into(), value: true }, &mut fx);
    select_server(&mut c, "Ocean Beach Racing");
    v.push(("v09-browser-locked-selected", c));
    let mut c = controller();
    with_list(&mut c);
    c.apply_action(UiAction::ChoiceChanged { id: "browser_sort".into(), index: 2, value: String::new() }, &mut fx);
    select_server(&mut c, "Sunset Drive Free Roam");
    v.push(("v10-browser-sorted-by-players", c));

    let mut c = controller();
    crate::free_tools::set_allowed(true);
    c.sync_session(&connected("Sunset Drive Free Roam", 12, false), &HostStatusSnapshot::idle(true), None);
    crate::free_tools::set_allowed(false);
    open(&mut c, &["root"]);
    v.push(("v11-in-online-game", c));
    let mut c = controller();
    crate::coop::set_active(true);
    c.sync_session(&connected("Kai's Story", 3, false), &HostStatusSnapshot::idle(true), None);
    crate::coop::set_active(false);
    open(&mut c, &["root"]);
    v.push(("v12-in-coop-game", c));

    // Beyond the proposal: the password page, and Host a Co-op Game.
    let mut c = controller();
    with_list(&mut c);
    select_server(&mut c, "Ocean Beach Racing");
    c.handle_event(InputEvent::Select);
    v.push(("v13-password-prompt", c));
    let mut c = controller();
    open(&mut c, &["root", "coop"]);
    select(&mut c, "host_coop_game");
    c.handle_event(InputEvent::Select);
    v.push(("v14-host-coop-game", c));
    let mut c = controller();
    c.sync_session(&connected("Sunset Drive Free Roam", 12, false), &HostStatusSnapshot::idle(true), None);
    open(&mut c, &["root", "players"]);
    v.push(("v15-players-console-scoreboard", c));
    let mut c = controller();
    c.sync_session(&connected("Sunset Drive Free Roam", 12, false), &HostStatusSnapshot::idle(true), None);
    for (who, l) in [("Nova", "anyone up for the pier race?"), ("Server", "Welcome to Sunset Drive Free Roam. /rules to read the rules.")] {
        crate::chat::push_line(who, l, std::time::Instant::now());
    }
    crate::chat::push_echo("/players");
    crate::chat::push_line("Console", "12 players: Nova, Lumi, Remy, Kai, Ivo, Teo, ...", std::time::Instant::now());
    c.open_console();
    for ch in "/ba".chars() {
        c.handle_event(InputEvent::Char(ch));
    }
    v.push(("v16-console-terminal", c));
    // Every console tab keeps the terminal band: Right on the empty command line steps the tabs.
    let console_tab = |right: usize| {
        let mut c = controller();
        c.sync_session(&connected("Sunset Drive Free Roam", 12, false), &HostStatusSnapshot::idle(true), None);
        c.open_console();
        for _ in 0..right {
            c.handle_event(InputEvent::Right);
        }
        c
    };
    let mut c = console_tab(1);
    select(&mut c, "con_p_10");
    v.push(("v20-console-players", c));
    v.push(("v20-console-server", console_tab(2)));
    let mut c = console_tab(3);
    select(&mut c, "con_rep_text");
    v.push(("v20-console-report", c));
    {
        use vicelink_mp_server::SessionEvent;
        use vicelink_mp_server::session_events::{PlayerInfo, perm, role};
        let all = perm::KICK | perm::BAN | perm::UNBAN | perm::MUTE | perm::SPECTATE | perm::BRING | perm::TP | perm::INVISIBLE | perm::ANNOUNCE | perm::RULES | perm::LOGS | perm::STAFF | perm::SEE_INVENTORY;
        crate::staff::on_notice(&SessionEvent::Role { role: role::ADMIN, perms: all });
        crate::staff::on_notice(&SessionEvent::PlayerInfo(PlayerInfo { id: 4, ping_ms: 41, secs: 3725, kills: 7, deaths: 3, money: Some((1250, 48000)), weapons: Some((5, vec![])) }));
        for (right, name) in [(4, "v20-console-moderation"), (5, "v20-console-bans"), (6, "v20-console-staff"), (7, "v20-console-rules"), (8, "v20-console-logs")] {
            v.push((name, console_tab(right)));
        }
        let mut c = console_tab(1);
        select(&mut c, "con_p_4");
        c.handle_event(InputEvent::Select);
        select(&mut c, "con_mute_len");
        v.push(("v20-console-player-detail", c));
        crate::staff::reset();
    }

    // Story Saves and Sessions (made-up saves and sessions; the real ones are read on the PC).
    let now = 1_797_280_000;
    let save = |container: &str, name: &str, mission: &str, autosave: bool, at: u64| crate::story_saves::Save {
        container: container.into(),
        name: name.into(),
        mission: mission.into(),
        autosave,
        saved_at: at,
        version: 3,
        dir: Default::default(),
    };
    let list = [
        save("SARC0015~a", "SARC0015", "Dubious Provenance", true, now - 40 * 60),
        save("SARC0000~b", "SARC0000", "Moses", false, now - 13 * 86_400),
        save("SARC0002~c", "SARC0002", "Slam Dunk", false, now - 13 * 86_400),
        save("SARC0008~d", "SARC0008", "Welcome to Vice City", false, now - 12 * 86_400),
        save("SARC0013~e", "SARC0013", "Mami Knows Best", false, now - 5 * 86_400),
    ];
    let backups = [("20261214-213012-SARC0013".to_owned(), list[4].clone())];
    let mut c = controller();
    open(&mut c, &["root", "me", "saves"]);
    c.ui.with_menu_mut(|m| super::tools::replace_items(m, "saves", super::saves::saves_items(Some(&list), &backups, now)));
    select(&mut c, "save_bk_SARC0013~e");
    v.push(("v17-story-saves", c));
    let sessions = [
        crate::history::Entry { start: now - 3 * 3600, secs: 80 * 60, met: 3, server: "Kai's Story".into() },
        crate::history::Entry { start: now - 86_400 - 600, secs: 45 * 60, met: 11, server: "Sunset Drive Free Roam".into() },
        crate::history::Entry { start: now - 4 * 86_400, secs: 20, met: 0, server: "Harbor Duels 1v1".into() },
    ];
    let mut c = controller();
    open(&mut c, &["root", "me", "sessions"]);
    c.ui.with_menu_mut(|m| super::tools::replace_items(m, "sessions", super::saves::sessions_items(&sessions, now)));
    v.push(("v18-sessions", c));
    // 0.20.0 Tune: the slots of the test car (Itali RSX), named ones first, Stock on each row.
    {
        use crate::free_tools::{Tune, TuneSlot};
        use vicelink_game::vehicle as veh;
        let slot = |slot: u32, n: u32, current: Option<usize>| TuneSlot { slot, items: (1..=n).collect(), current };
        let tune = Tune {
            slots: vec![
                slot(0x2A1B_3FE0, 4, Some(1)),
                slot(veh::SLOT_LIVERY, 12, Some(3)),
                slot(veh::SLOT_PAINT_PRIMARY, 400, Some(57)),
                slot(0x1FD5_96CB, 6, Some(0)),
                slot(0xE2A9_482F, 400, None),
                slot(0x39D5_E253, 5, Some(2)),
                slot(0x8C57_0222, 1, Some(0)),
                slot(0xFDE3_4AD2, 6, None),
                slot(0x1B58_79F1, 9, Some(4)),
                slot(0x25A8_7527, 3, None),
            ],
            presets: vec![0x0100_0001, 0x0100_0002, 0x0100_0003, 0x0100_0004],
            preset: Some(1),
        };
        let mut c = controller();
        open(&mut c, &["root", "tools", "tune"]);
        c.ui.with_menu_mut(|m| super::tools::replace_items(m, "tune", super::tools::tune_items(&tune)));
        select(&mut c, &format!("tune_{:08x}", veh::SLOT_LIVERY));
        v.push(("v30-tune", c));
    }
    // 0.20.0 browser v3: quick chips, favourites, Quick Join.
    let mut c = controller();
    with_list(&mut c);
    for id in ["bq_space", "bq_ping"] {
        c.apply_action(UiAction::ToggleChanged { id: id.into(), value: true }, &mut fx);
    }
    select_server(&mut c, "Sunset Drive Free Roam");
    v.push(("v19-browser-quick-chips", c));
    let mut c = controller();
    with_list(&mut c);
    c.apply_action(UiAction::ChoiceChanged { id: "browser_view".into(), index: 1, value: String::new() }, &mut fx);
    v.push(("v20-browser-favourites", c));
    let mut c = controller();
    with_list(&mut c);
    select(&mut c, "browser_quick");
    c.handle_event(InputEvent::Select);
    v.push(("v21-browser-quick-join", c));
    let mut c = controller();
    with_list(&mut c);
    select_server(&mut c, "Garage PC");
    v.push(("v22-browser-lan-selected", c));
    // In a session: this server marked, and the confirm before switching to another one.
    let in_session = || {
        let mut c = controller();
        c.config.last_server = "https://sunset-drive.trycloudflare.com".into();
        c.sync_session(&connected("Sunset Drive Free Roam", 12, false), &HostStatusSnapshot::idle(true), None);
        with_list(&mut c);
        c
    };
    // Events (0.24.0): the root card, the two big cards, and each page in a live state.
    let events = |race: crate::race::MenuView, stack: &[&str], sel: &str| {
        super::events::PREVIEW.with(|p| *p.borrow_mut() = Some((race, true)));
        let mut c = controller();
        c.sync_session(&connected("Sunset Drive Free Roam", 6, true), &HostStatusSnapshot::idle(true), None);
        c.sync_event_pages();
        open(&mut c, stack);
        select(&mut c, sel);
        super::events::PREVIEW.with(|p| *p.borrow_mut() = None);
        c
    };
    let base = crate::race::MenuView { available: true, offers: vec![(3, "Kai".into(), "Harbor Loop (2/16 racers)".into())], ..Default::default() };
    v.push(("v25-root-events", events(base.clone(), &["root"], "events")));
    v.push(("v26-events", events(base.clone(), &["root", "events"], "ev_races")));
    v.push(("v27-races", events(base.clone(), &["root", "events", "races"], "race_open")));
    let tracks = crate::race::MenuView {
        tracks: Some(vec![
            vicelink_mp_server::RaceTrackRow { name: "Harbor Loop".into(), laps: 2, points: 9, best_ms: 83_456, best_by: "Kai".into() },
            vicelink_mp_server::RaceTrackRow { name: "Ocean Sprint".into(), laps: 0, points: 14, best_ms: 0, best_by: String::new() },
        ]),
        ..base.clone()
    };
    v.push(("v28-race-tracks", events(tracks, &["root", "events", "races", "race_tracks"], "race_track_0")));
    let lobby = crate::race::MenuView {
        race: Some(crate::race::RaceView { id: 3, track: "Harbor Loop".into(), kind: "2 laps".into(), stage: "Lobby", organizer: true, lobby: vec![(1, 1), (2, 2), (3, 0)], ..Default::default() }),
        ..crate::race::MenuView { available: true, ..Default::default() }
    };
    v.push(("v29-race-lobby", events(lobby, &["root", "events", "races"], "race_invite")));
    v.push(("v30-duels", events(base, &["root", "events", "duels"], "duel_pick")));
    let mut c = in_session();
    select_server(&mut c, "Sunset Drive Free Roam");
    v.push(("v23-browser-in-session-here", c));
    let mut c = in_session();
    select_server(&mut c, "Palm Grove Cruise");
    c.handle_event(InputEvent::Select);
    assert!(c.ui.menu.confirm_dialog.is_some(), "switching asks first");
    v.push(("v24-browser-switch-server", c));
    v
}

#[test]
fn real_menus_fit_the_quad_budget() {
    let _g = crate::phone::apps::tests::LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let atlas = vicelink_mp_ui::FontAtlas::builtin();
    for (name, c) in screens() {
        let out = vicelink_mp_ui::build_layout(&c.ui, &atlas, 1920, 1080);
        assert!(out.quads.len() <= vicelink_mp_ui::MAX_QUADS, "{name}: {} quads", out.quads.len());
        assert!(out.menu_panel.is_some(), "{name}: menu drawn");
    }
}

#[test]
#[ignore = "writes PNG previews; run with --ignored"]
fn render_real_menus() {
    let dir = std::path::PathBuf::from(std::env::var("VICELINK_PREVIEW_DIR").unwrap_or_else(|_| "target/ui-previews".into()));
    std::fs::create_dir_all(&dir).expect("preview dir");
    let icons = std::env::var("VICELINK_PREVIEW_ICONS").ok().and_then(|p| std::fs::read(p).ok()).and_then(|b| IconAtlas::parse(&b));
    // VICELINK_PREVIEW_MENU_ART=<menuart.rgba> adds the menu header pictures (0.24.0).
    let art = std::env::var("VICELINK_PREVIEW_MENU_ART").ok().and_then(|p| std::fs::read(p).ok()).unwrap_or_default();
    let logos = {
        let mut c = controller();
        c.handle_event(InputEvent::ToggleOpen);
        c.ui.with_menu_mut(|m| m.page_stack = vec!["root".into(), "online".into(), "browser".into()]);
        c.apply_browser_result(Ok(servers()));
        add_logos(&mut c)
    };
    set_icon_atlas(IconAtlas::with_banner(icons).with_menu_art(&art).with_logo_sheet(&logos).expect("logo sheet size").with_news_image(&picture()).expect("picture size"));
    WITH_FRIEND.store(true, std::sync::atomic::Ordering::Relaxed);
    // VICELINK_PREVIEW_LANG=ar draws them in Arabic (0.24.0).
    let arabic = std::env::var("VICELINK_PREVIEW_LANG").is_ok_and(|l| l == "ar");
    for (name, c) in screens() {
        // After building: each controller applies its own config (English) when made.
        vicelink_mp_ui::i18n::set_arabic(arabic);
        std::fs::write(dir.join(format!("{name}.png")), vicelink_mp_ui::preview::render_png(&c.ui, 1920, 1080)).expect("write png");
        println!("{name}");
    }
    vicelink_mp_ui::i18n::set_arabic(false);
}
