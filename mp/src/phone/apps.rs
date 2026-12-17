// SPDX-License-Identifier: GPL-3.0-or-later
//! Vice Link's apps in the game's phone (0.25.0): Players, Friends, Messages, Calls, Wallet,
//! My Cars and Server. Each borrows the stock Settings screen: a head (two lines), two rows and a
//! section row, and the list page row 1 opens (11 rows). Longer lists go on in pages ("More ›").
//!
//! The game thread runs [`tick`]: the tiles once, then each choice. What a choice does goes
//! to the menu ([`take_requests`], the UI thread), which already does it for its own pages;
//! what the apps show comes from the menu ([`publish`]) and the driver ([`note_message`]).
//! Nothing here changes the game unless the player turned the phone apps on (Settings).

use std::collections::VecDeque;
use std::sync::Mutex;

use super::{game_home as home, game_phone as phone};

pub const OWNER: &str = "vicelink";
const SETTINGS: u32 = 0xA4FE_B6F7;
/// The game's own Contacts: crashes the game in free roam (SixM), so it is hidden.
const CONTACTS: u32 = 0xDAAF_4950;
const WHATUP: u32 = 0xDE4C_1007;
const NEWS: u32 = 0x6EAF_6B7D;
const FITNESS: u32 = 0x0094_5AD8;
const SNAPMATIC: u32 = 0x590C_3B27;
const L_TITLE: u32 = 0x0C71_08C0;
const L_SUB: u32 = 0x8C61_189D;
const L_ROW0: u32 = 0xBF03_BCA5;
const L_ROW1: u32 = 0x2680_6143;
const L_SECTION: u32 = 0x4E69_2A09;
/// Rows on the list page.
pub const ROWS: usize = 11;
const MOST_MESSAGES: usize = 30;
const AMOUNTS: [i64; 5] = [100, 500, 1_000, 5_000, 10_000];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum App {
    Players,
    Friends,
    Messages,
    Calls,
    Wallet,
    Cars,
    Server,
}

impl App {
    pub const ALL: [App; 7] = [App::Players, App::Friends, App::Messages, App::Calls, App::Wallet, App::Cars, App::Server];
    fn key(self) -> &'static str {
        match self {
            App::Players => "players",
            App::Friends => "friends",
            App::Messages => "messages",
            App::Calls => "calls",
            App::Wallet => "wallet",
            App::Cars => "cars",
            App::Server => "server",
        }
    }
    pub fn words(self) -> &'static str {
        match self {
            App::Players => "Players",
            App::Friends => "Friends",
            App::Messages => "Messages",
            App::Calls => "Calls",
            App::Wallet => "Wallet",
            App::Cars => "My Cars",
            App::Server => "Server",
        }
    }
    /// The stock app whose icon the tile shows.
    fn icon(self) -> u32 {
        match self {
            App::Players | App::Friends | App::Calls => CONTACTS,
            App::Messages => WHATUP,
            App::Wallet => FITNESS,
            App::Cars => SNAPMATIC,
            App::Server => NEWS,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Peer {
    pub id: u16,
    pub name: String,
    pub friend: bool,
}

/// What the apps show, from the menu.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Snapshot {
    pub connected: bool,
    pub server: String,
    pub ping_ms: Option<u32>,
    pub version: String,
    /// Everyone else here.
    pub players: Vec<Peer>,
    /// Friends not here (by name).
    pub friends_away: Vec<String>,
    pub balance: Option<(i64, i64)>,
    pub cars: Vec<String>,
    pub tools: bool,
    /// The call: (who, talking) — `talking` false while it rings.
    pub call: Option<(u16, bool)>,
    /// Someone rings us.
    pub ringing: Option<u16>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    pub peer: u16,
    pub name: String,
    pub text: String,
    pub outgoing: bool,
}

/// What a choice asks the menu (UI thread) to do.
#[derive(Clone, Debug, PartialEq)]
pub enum Req {
    /// A player action of the menu's player page (`player_friend`, `player_duel`, `player_teleport`).
    Player(u16, &'static str),
    /// A chat line to the server (a command).
    Send(String),
    /// Open the chat box with this text typed.
    Compose(String),
    /// Leave the server.
    Leave,
    /// Open a menu page (`scoreboard`, `friends`).
    Page(&'static str),
    /// Spawn the saved car with this index (the tools).
    SpawnCar(usize),
    /// Repair the car we sit in (the tools).
    RepairCar,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Page {
    List(App, usize),
    Player(u16),
    Message(usize),
    /// Pay this player: the amounts.
    Pay(u16),
    /// Deposit (true) or withdraw.
    Bank(bool),
}

#[derive(Clone, Debug, PartialEq)]
enum Act {
    Go(Page),
    Back,
    Do(Req),
    Nothing,
}

type Row = (String, Act);

#[derive(Default)]
struct State {
    snap: Snapshot,
    messages: VecDeque<Message>,
    ids: Vec<(App, u32)>,
    added: bool,
    /// The open app's pages (the list page shows the top).
    stack: Vec<Page>,
    open: Option<App>,
    shown: Vec<Row>,
    texts_sent: Vec<(App, Vec<(u32, String)>)>,
    list_sent: Vec<String>,
    requests: Vec<Req>,
    failed: bool,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
static ENABLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The player's choice (Settings > Phone Apps).
pub fn set_enabled(on: bool) {
    ENABLED.store(on, std::sync::atomic::Ordering::Release);
}

pub fn enabled() -> bool {
    ENABLED.load(std::sync::atomic::Ordering::Acquire)
}

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    let mut g = STATE.lock().unwrap_or_else(|p| p.into_inner());
    f(g.get_or_insert_with(State::default))
}

pub fn publish(snap: Snapshot) {
    with(|s| s.snap = snap);
}

pub fn note_message(peer: u16, name: &str, text: &str, outgoing: bool) {
    with(|s| {
        s.messages.push_front(Message { peer, name: name.to_owned(), text: text.to_owned(), outgoing });
        s.messages.truncate(MOST_MESSAGES);
    });
}

pub fn take_requests() -> Vec<Req> {
    with(|s| std::mem::take(&mut s.requests))
}

/// The apps are in the phone (the menu then leaves out what moved there).
pub fn live() -> bool {
    with(|s| s.added && !s.failed)
}

fn money(v: i64) -> String {
    let d = v.abs().to_string();
    let mut out = String::new();
    for (i, c) in d.chars().enumerate() {
        if i > 0 && (d.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    format!("{}${out}", if v < 0 { "-" } else { "" })
}

fn short(text: &str, n: usize) -> String {
    if text.chars().count() <= n { text.to_owned() } else { format!("{}…", text.chars().take(n - 1).collect::<String>()) }
}

fn name_of(snap: &Snapshot, id: u16) -> String {
    snap.players.iter().find(|p| p.id == id).map_or_else(|| format!("Player {id}"), |p| p.name.clone())
}

/// `items` from `off` on one page, with "‹ Back" first when `back`, and "More ›" when more
/// follow (from the top again after the last page).
fn paged(items: Vec<Row>, off: usize, back: bool, app: App) -> Vec<Row> {
    let mut rows: Vec<Row> = if back { vec![("‹ Back".into(), Act::Back)] } else { Vec::new() };
    let room = ROWS - rows.len();
    if items.len() <= room {
        rows.extend(items);
        return rows;
    }
    let per = room - 1;
    let off = if off >= items.len() { 0 } else { off };
    let next = off + per;
    let more = if next >= items.len() { ("From the top ›".into(), Act::Go(Page::List(app, 0))) } else { (format!("More › ({} left)", items.len() - next), Act::Go(Page::List(app, next))) };
    rows.extend(items.into_iter().skip(off).take(per));
    rows.push(more);
    rows
}

fn rows(page: Page, snap: &Snapshot, msgs: &VecDeque<Message>, back: bool) -> Vec<Row> {
    let peer_row = |p: &Peer| (format!("{}{}", if p.friend { "★ " } else { "" }, p.name), Act::Go(Page::Player(p.id)));
    match page {
        Page::List(app, off) => {
            let items: Vec<Row> = match app {
                App::Players => snap.players.iter().map(peer_row).collect(),
                App::Friends => snap
                    .players
                    .iter()
                    .filter(|p| p.friend)
                    .map(|p| (format!("{} · here", p.name), Act::Go(Page::Player(p.id))))
                    .chain(snap.friends_away.iter().map(|n| (format!("{n} · away"), Act::Nothing)))
                    .collect(),
                App::Messages => msgs
                    .iter()
                    .enumerate()
                    .map(|(i, m)| (format!("{} {}: {}", if m.outgoing { "To" } else { "From" }, m.name, short(&m.text, 28)), Act::Go(Page::Message(i))))
                    .collect(),
                App::Calls => {
                    let mut v = Vec::new();
                    if let Some(from) = snap.ringing {
                        v.push((format!("Answer {}", name_of(snap, from)), Act::Do(Req::Send("/answer".into()))));
                        v.push(("Decline".into(), Act::Do(Req::Send("/hangup".into()))));
                    }
                    if let Some((with, talking)) = snap.call {
                        v.push((format!("Hang up ({}{})", name_of(snap, with), if talking { "" } else { ", ringing" }), Act::Do(Req::Send("/hangup".into()))));
                    }
                    v.extend(snap.players.iter().map(|p| (format!("Call {}", p.name), Act::Do(Req::Send(format!("/call #{}", p.id))))));
                    v
                }
                App::Wallet => {
                    let mut v = vec![("Deposit ›".to_owned(), Act::Go(Page::Bank(true))), ("Withdraw ›".to_owned(), Act::Go(Page::Bank(false)))];
                    v.extend(snap.players.iter().map(|p| (format!("Pay {} ›", p.name), Act::Go(Page::Pay(p.id)))));
                    v
                }
                App::Cars => {
                    if !snap.tools {
                        vec![("This server does not allow the tools".into(), Act::Nothing)]
                    } else if snap.cars.is_empty() {
                        vec![("No saved cars (Tools > Cars > Save this car)".into(), Act::Nothing)]
                    } else {
                        snap.cars.iter().enumerate().map(|(i, c)| (c.clone(), Act::Do(Req::SpawnCar(i)))).collect()
                    }
                }
                App::Server => vec![
                    (snap.server.clone(), Act::Nothing),
                    (format!("{} players", snap.players.len() + 1), Act::Nothing),
                    (snap.ping_ms.map_or_else(|| "Ping: …".into(), |p| format!("Ping: {p} ms")), Act::Nothing),
                    (format!("Vice Link {}", snap.version), Act::Nothing),
                    ("Leave the server".into(), Act::Do(Req::Leave)),
                ],
            };
            let items = if items.is_empty() { vec![("Nobody here yet".into(), Act::Nothing)] } else { items };
            paged(items, off, back, app)
        }
        Page::Player(id) => {
            let friend = snap.players.iter().any(|p| p.id == id && p.friend);
            vec![
                ("‹ Back".into(), Act::Back),
                (name_of(snap, id), Act::Nothing),
                (if friend { "Remove friend" } else { "Add friend" }.into(), Act::Do(Req::Player(id, "player_friend"))),
                ("Message".into(), Act::Do(Req::Compose(format!("/w #{id} ")))),
                ("Call".into(), Act::Do(Req::Send(format!("/call #{id}")))),
                ("Challenge to 1v1".into(), Act::Do(Req::Player(id, "player_duel"))),
                ("Teleport to them".into(), Act::Do(Req::Player(id, "player_teleport"))),
            ]
        }
        Page::Message(i) => {
            let Some(m) = msgs.get(i) else { return vec![("‹ Back".into(), Act::Back)] };
            let mut v = vec![("‹ Back".into(), Act::Back), (format!("{} {}", if m.outgoing { "To" } else { "From" }, m.name), Act::Nothing)];
            // The message in rows of up to 34 letters.
            let words: Vec<char> = m.text.chars().collect();
            v.extend(words.chunks(34).take(ROWS - 3).map(|c| (c.iter().collect::<String>(), Act::Nothing)));
            v.push((format!("Reply to {}", m.name), Act::Do(Req::Compose(format!("/w #{} ", m.peer)))));
            v
        }
        Page::Pay(id) => {
            let mut v = vec![("‹ Back".into(), Act::Back), (format!("Pay {} from your cash", name_of(snap, id)), Act::Nothing)];
            v.extend(amount_rows(|n| Req::Send(format!("/pay #{id} {n}"))));
            v
        }
        Page::Bank(deposit) => {
            let mut v = vec![("‹ Back".into(), Act::Back)];
            let cmd = if deposit { "/deposit" } else { "/withdraw" };
            v.extend(amount_rows(|n| Req::Send(format!("{cmd} {n}"))));
            let all = snap.balance.map_or(0, |(c, b)| if deposit { c } else { b });
            if all > 0 {
                v.push((format!("All ({})", money(all)), Act::Do(Req::Send(format!("{cmd} {all}")))));
            }
            v
        }
    }
}

fn amount_rows(req: impl Fn(i64) -> Req) -> impl Iterator<Item = Row> {
    AMOUNTS.into_iter().map(move |n| (money(n), Act::Do(req(n))))
}

/// The main screen's words and what its row 0 does.
fn main_texts(app: App, snap: &Snapshot, msgs: &VecDeque<Message>) -> (Vec<(u32, String)>, Act) {
    let n = snap.players.len();
    let (sub, row0, act0, row1) = match app {
        App::Players => (format!("{} here with you", n), "Scoreboard".to_owned(), Act::Do(Req::Page("scoreboard")), "Everyone here ›"),
        App::Friends => (
            format!("{} here, {} away", snap.players.iter().filter(|p| p.friend).count(), snap.friends_away.len()),
            "Add a friend by code".to_owned(),
            Act::Do(Req::Page("friends")),
            "Your friends ›",
        ),
        App::Messages => (format!("{} messages", msgs.len()), "Write a message".to_owned(), Act::Do(Req::Compose("/w ".into())), "Messages ›"),
        App::Calls => match (snap.ringing, snap.call) {
            (Some(from), _) => (format!("{} is calling", name_of(snap, from)), "Answer".into(), Act::Do(Req::Send("/answer".into())), "Calls ›"),
            (None, Some((with, true))) => (format!("On a call with {}", name_of(snap, with)), "Hang up".into(), Act::Do(Req::Send("/hangup".into())), "Calls ›"),
            (None, Some((with, false))) => (format!("Calling {}…", name_of(snap, with)), "Hang up".into(), Act::Do(Req::Send("/hangup".into())), "Calls ›"),
            (None, None) => ("No call".into(), "Hear each other from anywhere".into(), Act::Nothing, "Call someone ›"),
        },
        App::Wallet => {
            let (c, b) = snap.balance.unwrap_or((0, 0));
            (format!("Cash {} · Bank {}", money(c), money(b)), "Your money on this server".into(), Act::Nothing, "Bank and pay ›")
        }
        App::Cars => (format!("{} saved", snap.cars.len()), "Repair this car".into(), Act::Do(Req::RepairCar), "Your cars ›"),
        App::Server => (format!("{} players · {}", n + 1, snap.ping_ms.map_or_else(|| "…".into(), |p| format!("{p} ms"))), "Rules and help".into(), Act::Do(Req::Send("/help".into())), "About this server ›"),
    };
    (
        vec![(L_TITLE, app.words().into()), (L_SUB, sub), (L_ROW0, row0), (L_ROW1, row1.into()), (L_SECTION, "Vice Link".into())],
        act0,
    )
}

/// On the game thread, while the phone apps are on and connected.
pub fn tick(on: bool) {
    let m = super::pool::Mod;
    if !on {
        let had = with(|s| std::mem::take(&mut s.added));
        if had {
            home::release(OWNER);
            phone::release(OWNER);
            super::game_text::release(OWNER);
            m.log("apps taken out of the phone");
        }
        return;
    }
    phone::tick(&m);
    home::tick(&m);
    super::game_text::tick();
    super::game_picture::tick();
    if !phone::available() || !home::available() {
        return;
    }
    let added = with(|s| s.added || s.failed);
    if !added {
        add_apps(&m);
    }
    for e in phone::events_for(OWNER) {
        on_event(e);
    }
    refresh();
}

fn add_apps(m: &super::pool::Mod) {
    let mut ids = Vec::new();
    for app in App::ALL {
        match home::app_add(OWNER, app.key(), app.words(), app.icon(), false, SETTINGS).and_then(|id| phone::capture(OWNER, id, true).map(|_| id)) {
            Ok(id) => ids.push((app, id)),
            Err(e) => {
                m.log(&format!("apps: {} not added: {e}; the menu keeps everything", app.words()));
                home::release(OWNER);
                phone::release(OWNER);
                with(|s| s.failed = true);
                return;
            }
        }
    }
    if let Err(e) = home::hide(OWNER, CONTACTS, true) {
        m.log(&format!("apps: the game's Contacts stays (it crashes free roam): {e}"));
    }
    m.log(&format!("apps: {} apps in the phone", ids.len()));
    with(|s| {
        s.ids = ids;
        s.added = true;
    });
}

fn on_event(e: phone::Event) {
    with(|s| {
        let Some(app) = s.ids.iter().find(|(_, id)| *id == e.app).map(|(a, _)| *a) else { return };
        match e.kind {
            phone::Kind::Launch | phone::Kind::Taken => {
                s.open = Some(app);
                s.stack = vec![Page::List(app, 0)];
                s.list_sent.clear();
            }
            phone::Kind::Back if e.list => s.stack.truncate(1),
            phone::Kind::Exit => s.open = None,
            phone::Kind::Select if e.list => {
                let act = s.shown.get(e.raw[1] as usize).map(|r| r.1.clone());
                apply(s, act);
            }
            phone::Kind::Select if e.raw[1] == 0 => {
                let act = main_texts(app, &s.snap, &s.messages).1;
                apply(s, Some(act));
            }
            _ => {}
        }
    });
}

fn apply(s: &mut State, act: Option<Act>) {
    match act {
        Some(Act::Go(p)) => {
            // "More ›" stays on the same level; anything else goes one deeper.
            if matches!((s.stack.last(), p), (Some(Page::List(a, _)), Page::List(b, _)) if *a == b) {
                s.stack.pop();
            }
            s.stack.push(p);
        }
        Some(Act::Back) => {
            if s.stack.len() > 1 {
                s.stack.pop();
            }
        }
        Some(Act::Do(r)) => s.requests.push(r),
        Some(Act::Nothing) | None => {}
    }
}

/// The open app's list page and every app's main words, sent when they change.
fn refresh() {
    let (texts, list) = with(|s| {
        let texts: Vec<(App, Vec<(u32, String)>)> = s.ids.iter().map(|(a, _)| (*a, main_texts(*a, &s.snap, &s.messages).0)).collect();
        let texts: Vec<_> = texts.into_iter().filter(|t| !s.texts_sent.contains(t)).collect();
        let list = s.open.and_then(|app| {
            let page = *s.stack.last()?;
            s.shown = rows(page, &s.snap, &s.messages, s.stack.len() > 1 && matches!(page, Page::List(..)));
            let words: Vec<String> = s.shown.iter().map(|r| r.0.clone()).collect();
            (words != s.list_sent).then(|| (app, words))
        });
        (texts, list)
    });
    for (app, t) in texts {
        if home::screen_texts(OWNER, app.key(), t.clone()).is_ok() {
            with(|s| {
                s.texts_sent.retain(|(a, _)| *a != app);
                s.texts_sent.push((app, t));
            });
        }
    }
    if let Some((app, words)) = list
        && home::screen_list(OWNER, app.key(), words.clone()).is_ok()
    {
        with(|s| s.list_sent = words);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snap(n: u16) -> Snapshot {
        Snapshot {
            connected: true,
            server: "Sunset".into(),
            players: (1..=n).map(|i| Peer { id: i, name: format!("P{i}"), friend: i % 2 == 0 }).collect(),
            balance: Some((1500, 20)),
            tools: true,
            ..Snapshot::default()
        }
    }

    #[test]
    fn long_lists_go_on_in_pages_and_come_round() {
        let s = snap(25);
        let m = VecDeque::new();
        let p1 = rows(Page::List(App::Players, 0), &s, &m, false);
        assert_eq!(p1.len(), ROWS);
        assert_eq!(p1[0].0, "P1");
        assert_eq!(p1[10], ("More › (15 left)".into(), Act::Go(Page::List(App::Players, 10))));
        let p3 = rows(Page::List(App::Players, 20), &s, &m, false);
        assert_eq!(p3.len(), 6, "the last 5 and no More");
        let s = snap(30);
        let last = rows(Page::List(App::Players, 20), &s, &m, false);
        assert_eq!(last.last().unwrap().1, Act::Go(Page::List(App::Players, 0)), "round to the top");
        assert!(rows(Page::List(App::Players, 0), &snap(11), &m, false).iter().all(|r| !r.0.starts_with("More")), "11 fit");
        assert_eq!(rows(Page::List(App::Players, 0), &snap(0), &m, false)[0].0, "Nobody here yet");
    }

    #[test]
    fn choices_go_to_the_menu_and_pages_stack() {
        let mut st = State { snap: snap(3), stack: vec![Page::List(App::Players, 0)], ..State::default() };
        apply(&mut st, Some(Act::Go(Page::Player(2))));
        let r = rows(Page::Player(2), &st.snap, &st.messages, true);
        assert_eq!(r[2].0, "Remove friend", "P2 is a friend");
        apply(&mut st, Some(r[2].1.clone()));
        assert_eq!(st.requests, vec![Req::Player(2, "player_friend")]);
        apply(&mut st, Some(Act::Back));
        assert_eq!(st.stack, vec![Page::List(App::Players, 0)]);
        apply(&mut st, Some(Act::Back));
        assert_eq!(st.stack.len(), 1, "never below the app's first page");
        apply(&mut st, Some(Act::Go(Page::List(App::Players, 10))));
        assert_eq!(st.stack, vec![Page::List(App::Players, 10)], "More stays on the same level");
    }

    #[test]
    fn wallet_messages_calls_and_server_rows() {
        let s = snap(2);
        let mut m = VecDeque::new();
        m.push_front(Message { peer: 1, name: "P1".into(), text: "a".repeat(80), outgoing: false });
        let r = rows(Page::Message(0), &s, &m, true);
        assert_eq!(r.last().unwrap().1, Act::Do(Req::Compose("/w #1 ".into())));
        assert_eq!(r.iter().filter(|x| x.0.chars().all(|c| c == 'a')).count(), 3, "80 letters in rows of 34");
        let bank = rows(Page::Bank(true), &s, &m, true);
        assert_eq!(bank.last().unwrap(), &("All ($1,500)".to_owned(), Act::Do(Req::Send("/deposit 1500".into()))));
        let pay = rows(Page::Pay(2), &s, &m, true);
        assert!(pay.contains(&("$1,000".to_owned(), Act::Do(Req::Send("/pay #2 1000".into())))));
        let ring = Snapshot { ringing: Some(1), ..snap(2) };
        assert_eq!(rows(Page::List(App::Calls, 0), &ring, &m, false)[0].1, Act::Do(Req::Send("/answer".into())));
        assert_eq!(main_texts(App::Calls, &ring, &m).1, Act::Do(Req::Send("/answer".into())));
        let srv = rows(Page::List(App::Server, 0), &s, &m, false);
        assert_eq!(srv.last().unwrap().1, Act::Do(Req::Leave));
        assert_eq!(money(1_234_567), "$1,234,567");
        assert!(rows(Page::List(App::Cars, 0), &Snapshot { tools: false, ..snap(1) }, &m, false)[0].0.contains("does not allow"));
    }
}
