// SPDX-License-Identifier: GPL-3.0-or-later
//! The Vice Link phone (0.25.0): Players, Friends, Messages, Calls, Wallet, My Cars and Server,
//! drawn by the overlay (`vicelink_mp_ui::PhoneView`) and driven by the menu's keys while it is
//! out. What a choice does goes to the menu ([`take_requests`]), which already does it for its own
//! pages; what the phone shows comes from the menu ([`publish`]) and the driver ([`note_message`]).

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use vicelink_mp_ui::icons::ui;
use vicelink_mp_ui::input::InputEvent;
use vicelink_mp_ui::{CallState, PhoneAccent, PhoneApp, PhoneCall, PhoneCard, PhonePage, PhoneRow, PhoneRowKind, PhoneScreen, PhoneView};

const MOST_MESSAGES: usize = 30;
const AMOUNTS: [i64; 5] = [100, 500, 1_000, 5_000, 10_000];
/// Columns of the home grid.
pub const COLS: usize = 3;
/// How long the phone takes to come up or go down.
const SLIDE: Duration = Duration::from_millis(180);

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
    fn icon(self) -> u8 {
        match self {
            App::Players => ui::PERSON,
            App::Friends => ui::STAR,
            App::Messages => ui::BRIEF,
            App::Calls => ui::HEADSET_ON,
            App::Wallet => ui::CASH,
            App::Cars => ui::RACING,
            App::Server => ui::SETTINGS,
        }
    }
    fn accent(self) -> PhoneAccent {
        match self {
            App::Players => PhoneAccent::Pink,
            App::Friends => PhoneAccent::Warning,
            App::Messages => PhoneAccent::Cyan,
            App::Calls => PhoneAccent::Success,
            App::Wallet => PhoneAccent::Coral,
            App::Cars => PhoneAccent::Ocean,
            App::Server => PhoneAccent::Violet,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Peer {
    pub id: u16,
    pub name: String,
    pub friend: bool,
}

/// What the phone shows, from the menu.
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
    List(App),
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
    Do(Req),
    Nothing,
}

#[derive(Clone, Debug, PartialEq)]
struct Row {
    text: String,
    detail: String,
    act: Act,
    /// The row is this player.
    person: Option<u16>,
    friend: bool,
    danger: bool,
}

fn row(text: impl Into<String>, act: Act) -> Row {
    Row { text: text.into(), detail: String::new(), act, person: None, friend: false, danger: false }
}

impl Row {
    fn detail(mut self, d: impl Into<String>) -> Self {
        self.detail = d.into();
        self
    }
    fn danger(mut self) -> Self {
        self.danger = true;
        self
    }
    fn person(mut self, p: &Peer) -> Self {
        self.person = Some(p.id);
        self.friend = p.friend;
        let n = crate::player_ids::shown(p.id);
        if n > 0 && self.detail.is_empty() {
            self.detail = format!("ID {n}");
        }
        self
    }
    fn selectable(&self) -> bool {
        self.act != Act::Nothing
    }
}

#[derive(Default)]
struct State {
    snap: Snapshot,
    messages: VecDeque<Message>,
    /// Messages that came while the Messages app was not open.
    unread: usize,
    live: bool,
    open: bool,
    /// When it last came up or went down (it slides).
    moved: Option<Instant>,
    home: usize,
    /// The open app's pages, each with its lit row; empty on the home screen.
    stack: Vec<(Page, usize)>,
    requests: Vec<Req>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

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
        let reading = s.open && matches!(s.stack.first(), Some((Page::List(App::Messages), _)));
        if !outgoing && !reading {
            s.unread = (s.unread + 1).min(MOST_MESSAGES);
        }
        // Rows of an open message move down one with the new one on top.
        for (p, _) in &mut s.stack {
            if let Page::Message(i) = p {
                *i += 1;
            }
        }
    });
}

pub fn take_requests() -> Vec<Req> {
    with(|s| std::mem::take(&mut s.requests))
}

/// The phone is there: connected to a server (the menu then leaves out what moved to it).
pub fn set_live(on: bool) {
    with(|s| {
        if s.live != on {
            *s = State { live: on, ..State::default() };
        }
    });
}

pub fn live() -> bool {
    with(|s| s.live)
}

/// Out now (it takes the menu's keys).
pub fn is_open() -> bool {
    with(|s| s.open)
}

/// Takes the phone out or puts it away; `false` when there is no phone (not connected).
pub fn toggle(now: Instant) -> bool {
    with(|s| {
        if !s.live {
            return false;
        }
        s.open = !s.open;
        s.moved = Some(now);
        if s.open {
            s.stack.clear();
            // A ringing call opens on Calls, with Answer lit.
            if s.snap.ringing.is_some() {
                open_app(s, App::Calls);
            }
        }
        true
    })
}

/// The game's phone is held shut on a server (its Contacts app closes the game outside the story),
/// unless `game_phone_test` lets it out.
pub static GAME_PHONE_TEST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
const INPUT_PHONE: u32 = vicelink_game::ped::pose::joaat_lower_const(b"input_phone");
static HOLD_REFUSED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Game thread, every frame: keeps the game's phone shut while on a server. A line for the log
/// the first time the game refuses the call.
pub(crate) fn hold_game_phone(ctx: &crate::sync::TickCtx<'_>) -> Option<&'static str> {
    use std::sync::atomic::Ordering;
    if !live() || ctx.game.is_none() || GAME_PHONE_TEST.load(Ordering::Relaxed) {
        return None;
    }
    use vicelink_game::natives::Arg;
    // Read before it is held shut this frame: the game's phone key takes ours out (and puts it away).
    let down = crate::sync::coop_scene::call(ctx, "native.is_control_pressed", 0x04BC_F600, &[Arg::I32(0), Arg::U32(INPUT_PHONE)]).is_some_and(vicelink_game::natives::ret_bool);
    let first = down && !GAME_KEY_WAS.swap(true, Ordering::Relaxed);
    if !down {
        GAME_KEY_WAS.store(false, Ordering::Relaxed);
    }
    if first {
        GAME_KEY_PRESSES.fetch_add(1, Ordering::Relaxed);
    }
    let held = crate::sync::coop_scene::call(ctx, "native.disable_control_action", 0x04BC_94F0, &[Arg::I32(0), Arg::U32(INPUT_PHONE), Arg::Bool(true)]);
    (held.is_none() && !HOLD_REFUSED.swap(true, Ordering::Relaxed)).then_some("[phone] the game refused to hold its phone shut: its Contacts app may close the game")
}

static GAME_KEY_WAS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static GAME_KEY_PRESSES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// A press of the game's own phone key since the last call (on a server, it works ours).
pub fn take_game_key() -> bool {
    GAME_KEY_PRESSES.swap(0, std::sync::atomic::Ordering::Relaxed) > 0
}

/// Up, or still sliding (redraw every frame).
pub fn animating(now: Instant) -> bool {
    with(|s| s.live && (s.open || s.moved.is_some_and(|m| now.saturating_duration_since(m) < SLIDE)))
}

pub fn close(now: Instant) {
    with(|s| {
        if s.open {
            s.open = false;
            s.moved = Some(now);
        }
    });
}

fn open_app(s: &mut State, app: App) {
    if app == App::Messages {
        s.unread = 0;
    }
    s.stack = vec![(Page::List(app), 0)];
    s.stack[0].1 = first_selectable(&rows(Page::List(app), &s.snap, &s.messages), 0, 1);
}

/// The first selectable row from `from` going `step` (±1), wrapping; `from` when none.
fn first_selectable(rows: &[Row], from: usize, step: isize) -> usize {
    let n = rows.len();
    (0..n).map(|k| (from as isize + step * k as isize).rem_euclid(n.max(1) as isize) as usize).find(|&i| rows[i].selectable()).unwrap_or(from)
}

/// A key while the phone is out; `true` when the phone took it.
pub fn input(ev: &InputEvent) -> bool {
    with(|s| {
        if !s.open {
            return false;
        }
        if s.stack.is_empty() {
            let n = App::ALL.len();
            match ev {
                InputEvent::Left => s.home = (s.home + n - 1) % n,
                InputEvent::Right => s.home = (s.home + 1) % n,
                InputEvent::Up => s.home = if s.home >= COLS { s.home - COLS } else { s.home },
                InputEvent::Down => s.home = (s.home + COLS).min(n - 1),
                InputEvent::Select => open_app(s, App::ALL[s.home]),
                InputEvent::Back => s.open = false,
                _ => return false,
            }
            return true;
        }
        let Some(&(page, sel)) = s.stack.last() else { return false };
        let shown = rows(page, &s.snap, &s.messages);
        let sel = sel.min(shown.len().saturating_sub(1));
        match ev {
            InputEvent::Up | InputEvent::Left => set_sel(s, first_selectable(&shown, (sel + shown.len().max(1) - 1) % shown.len().max(1), -1)),
            InputEvent::Down | InputEvent::Right => set_sel(s, first_selectable(&shown, (sel + 1) % shown.len().max(1), 1)),
            InputEvent::Back => {
                s.stack.pop();
            }
            InputEvent::Select => {
                if let Some(r) = shown.get(sel) {
                    match r.act.clone() {
                        Act::Go(p) => {
                            let lit = first_selectable(&rows(p, &s.snap, &s.messages), 0, 1);
                            s.stack.push((p, lit));
                        }
                        Act::Do(req) => {
                            // Words to type and menu pages need the phone away.
                            if matches!(req, Req::Compose(_) | Req::Page(_) | Req::Leave) {
                                s.open = false;
                            }
                            s.requests.push(req);
                        }
                        Act::Nothing => {}
                    }
                }
            }
            _ => return false,
        }
        true
    })
}

fn set_sel(s: &mut State, i: usize) {
    if let Some(top) = s.stack.last_mut() {
        top.1 = i;
    }
}

fn money(v: i64) -> String {
    vicelink_mp_ui::money_text(v)
}

fn short(text: &str, n: usize) -> String {
    if text.chars().count() <= n { text.to_owned() } else { format!("{}…", text.chars().take(n - 1).collect::<String>()) }
}

fn name_of(snap: &Snapshot, id: u16) -> String {
    snap.players.iter().find(|p| p.id == id).map_or_else(|| format!("Player {id}"), |p| p.name.clone())
}

/// The words under an app's title.
fn sub(app: App, snap: &Snapshot, msgs: &VecDeque<Message>) -> String {
    let n = snap.players.len();
    match app {
        App::Players => format!("{} here with you", n),
        App::Friends => format!("{} here, {} away", snap.players.iter().filter(|p| p.friend).count(), snap.friends_away.len()),
        App::Messages => format!("{} messages", msgs.len()),
        App::Calls => match (snap.ringing, snap.call) {
            (Some(from), _) => format!("{} is calling", name_of(snap, from)),
            (None, Some((with, true))) => format!("On a call with {}", name_of(snap, with)),
            (None, Some((with, false))) => format!("Calling {}…", name_of(snap, with)),
            (None, None) => "Hear each other from anywhere".into(),
        },
        App::Wallet => "Your money on this server".into(),
        App::Cars => format!("{} saved", snap.cars.len()),
        App::Server => format!("{} players · {}", n + 1, snap.ping_ms.map_or_else(|| "…".into(), |p| format!("{p} ms"))),
    }
}

fn rows(page: Page, snap: &Snapshot, msgs: &VecDeque<Message>) -> Vec<Row> {
    let mut v = match page {
        Page::List(app) => match app {
            App::Players => {
                let mut v = vec![row("Scoreboard", Act::Do(Req::Page("scoreboard")))];
                v.extend(snap.players.iter().map(|p| row(&p.name, Act::Go(Page::Player(p.id))).person(p)));
                v
            }
            App::Friends => {
                let mut v = vec![row("Add a friend by code", Act::Do(Req::Page("friends")))];
                v.extend(snap.players.iter().filter(|p| p.friend).map(|p| row(&p.name, Act::Go(Page::Player(p.id))).person(p)));
                v.extend(snap.friends_away.iter().map(|n| row(n, Act::Nothing).detail("away")));
                v
            }
            App::Messages => {
                let mut v = vec![row("Write a message", Act::Do(Req::Compose("/w ".into())))];
                v.extend(msgs.iter().enumerate().map(|(i, m)| row(format!("{} {}", if m.outgoing { "To" } else { "From" }, m.name), Act::Go(Page::Message(i))).detail(short(&m.text, 18))));
                v
            }
            App::Calls => {
                let mut v = Vec::new();
                if let Some(from) = snap.ringing {
                    v.push(row(format!("Answer {}", name_of(snap, from)), Act::Do(Req::Send("/answer".into()))));
                    v.push(row("Decline", Act::Do(Req::Send("/hangup".into()))).danger());
                }
                if let Some((with, talking)) = snap.call {
                    v.push(row(format!("Hang up ({}{})", name_of(snap, with), if talking { "" } else { ", ringing" }), Act::Do(Req::Send("/hangup".into()))).danger());
                }
                v.extend(snap.players.iter().map(|p| row(format!("Call {}", p.name), Act::Do(Req::Send(format!("/call #{}", p.id)))).person(p)));
                v
            }
            App::Wallet => {
                let mut v = vec![row("Deposit", Act::Go(Page::Bank(true))), row("Withdraw", Act::Go(Page::Bank(false)))];
                v.extend(snap.players.iter().map(|p| row(format!("Pay {}", p.name), Act::Go(Page::Pay(p.id))).person(p)));
                v
            }
            App::Cars => {
                if !snap.tools {
                    vec![row("This server does not allow the tools", Act::Nothing)]
                } else {
                    let mut v = vec![row("Repair this car", Act::Do(Req::RepairCar))];
                    if snap.cars.is_empty() {
                        v.push(row("No saved cars (Tools > Cars > Save this car)", Act::Nothing));
                    }
                    v.extend(snap.cars.iter().enumerate().map(|(i, c)| row(c, Act::Do(Req::SpawnCar(i))).detail("Spawn")));
                    v
                }
            }
            App::Server => vec![
                row(snap.server.clone(), Act::Nothing),
                row("Players", Act::Nothing).detail(format!("{}", snap.players.len() + 1)),
                row("Ping", Act::Nothing).detail(snap.ping_ms.map_or_else(|| "…".into(), |p| format!("{p} ms"))),
                row("Vice Link", Act::Nothing).detail(snap.version.clone()),
                row("Rules and help", Act::Do(Req::Send("/help".into()))),
                row("Leave the server", Act::Do(Req::Leave)).danger(),
            ],
        },
        Page::Player(id) => {
            let friend = snap.players.iter().any(|p| p.id == id && p.friend);
            let me = Peer { id, name: name_of(snap, id), friend };
            vec![
                row(me.name.clone(), Act::Nothing).person(&me),
                row(if friend { "Remove friend" } else { "Add friend" }, Act::Do(Req::Player(id, "player_friend"))),
                row("Message", Act::Do(Req::Compose(format!("/w #{id} ")))),
                row("Call", Act::Do(Req::Send(format!("/call #{id}")))),
                row("Pay", Act::Go(Page::Pay(id))),
                row("Challenge to 1v1", Act::Do(Req::Player(id, "player_duel"))),
                row("Teleport to them", Act::Do(Req::Player(id, "player_teleport"))),
            ]
        }
        Page::Message(i) => {
            let Some(m) = msgs.get(i) else { return vec![row("This message is gone", Act::Nothing)] };
            let mut v = vec![row(format!("{} {}", if m.outgoing { "To" } else { "From" }, m.name), Act::Nothing)];
            // The message in rows of up to 30 letters.
            let letters: Vec<char> = m.text.chars().collect();
            v.extend(letters.chunks(30).map(|c| row(c.iter().collect::<String>(), Act::Nothing)));
            v.push(row(format!("Reply to {}", m.name), Act::Do(Req::Compose(format!("/w #{} ", m.peer)))));
            v
        }
        Page::Pay(id) => {
            let mut v = vec![row(format!("Pay {} from your cash", name_of(snap, id)), Act::Nothing)];
            v.extend(AMOUNTS.into_iter().map(|n| row(money(n), Act::Do(Req::Send(format!("/pay #{id} {n}"))))));
            v
        }
        Page::Bank(deposit) => {
            let cmd = if deposit { "/deposit" } else { "/withdraw" };
            let mut v = vec![row(if deposit { "Put cash in the bank" } else { "Take cash out of the bank" }, Act::Nothing)];
            v.extend(AMOUNTS.into_iter().map(|n| row(money(n), Act::Do(Req::Send(format!("{cmd} {n}"))))));
            let all = snap.balance.map_or(0, |(c, b)| if deposit { c } else { b });
            if all > 0 {
                v.push(row("All", Act::Do(Req::Send(format!("{cmd} {all}")))).detail(money(all)));
            }
            v
        }
    };
    if v.is_empty() {
        v.push(row("Nobody here yet", Act::Nothing));
    }
    v
}

fn title(page: Page, snap: &Snapshot) -> (String, String) {
    match page {
        Page::List(app) => (app.words().into(), String::new()),
        Page::Player(id) => (name_of(snap, id), "Player".into()),
        Page::Message(_) => ("Message".into(), String::new()),
        Page::Pay(id) => ("Pay".into(), name_of(snap, id)),
        Page::Bank(true) => ("Deposit".into(), "Cash to bank".into()),
        Page::Bank(false) => ("Withdraw".into(), "Bank to cash".into()),
    }
}

/// The phone as the overlay draws it now; `None` once it is all the way down.
pub fn view(now: Instant, keys: &PhoneKeys) -> Option<PhoneView> {
    view_at(now, keys, false)
}

/// The phone as it shows all the way up, open or not (the picture for the game phone's glass).
pub fn glass_view(now: Instant) -> Option<PhoneView> {
    view_at(now, &PhoneKeys::default(), true)
}

fn view_at(now: Instant, keys: &PhoneKeys, all_up: bool) -> Option<PhoneView> {
    with(|s| {
        let t = s.moved.map_or(1.0, |m| (now.saturating_duration_since(m).as_secs_f32() / SLIDE.as_secs_f32()).min(1.0));
        let up = if all_up { 1.0 } else if s.open { t } else { 1.0 - t };
        if !s.live || up <= 0.0 {
            return None;
        }
        // Ease out.
        let slide = ((1.0 - (1.0 - up).powi(3)) * 255.0).round() as u8;
        let snap = &s.snap;
        let screen = match s.stack.last() {
            None => PhoneScreen::Home {
                apps: App::ALL
                    .iter()
                    .map(|&a| PhoneApp {
                        label: a.words().into(),
                        icon: a.icon(),
                        accent: a.accent(),
                        badge: match a {
                            App::Messages => s.unread as u32,
                            App::Calls => u32::from(snap.ringing.is_some()),
                            _ => 0,
                        },
                    })
                    .collect(),
                selected: s.home,
            },
            Some(&(page, sel)) => {
                let app = match s.stack.first() {
                    Some((Page::List(a), _)) => *a,
                    _ => App::Players,
                };
                let (mut title, mut sub_words) = title(page, snap);
                if let Page::List(a) = page {
                    title = a.words().into();
                    sub_words = sub(a, snap, &s.messages);
                }
                let shown = rows(page, snap, &s.messages);
                PhoneScreen::Page(PhonePage {
                    title,
                    sub: sub_words,
                    icon: app.icon(),
                    accent: app.accent(),
                    card: match (page, snap.balance) {
                        (Page::List(App::Wallet) | Page::Bank(_) | Page::Pay(_), Some((cash, bank))) => Some(PhoneCard::Wallet { cash, bank }),
                        _ => None,
                    },
                    selected: sel.min(shown.len().saturating_sub(1)),
                    rows: shown
                        .into_iter()
                        .map(|r| PhoneRow {
                            kind: match (&r.act, r.danger) {
                                (Act::Nothing, _) => PhoneRowKind::Info,
                                (_, true) => PhoneRowKind::Danger,
                                (Act::Go(_), _) => PhoneRowKind::Go,
                                (Act::Do(_), _) => PhoneRowKind::Do,
                            },
                            avatar: r.person.and_then(crate::avatars::key_for),
                            person: r.person.is_some(),
                            friend: r.friend,
                            text: r.text,
                            detail: r.detail,
                        })
                        .collect(),
                })
            }
        };
        let call = match (snap.ringing, snap.call) {
            (Some(from), _) => Some((from, CallState::Incoming)),
            (None, Some((with, talking))) => Some((with, if talking { CallState::Talking } else { CallState::Calling })),
            _ => None,
        }
        .map(|(who, state)| PhoneCall {
            name: name_of(snap, who),
            state,
            avatar: crate::avatars::key_for(who),
            hints: if state == CallState::Incoming && !s.open { vec![format!("{}\tAnswer", keys.phone)] } else { Vec::new() },
        });
        let hints = if s.stack.is_empty() {
            vec![format!("{}\tOpen", keys.select), format!("{}\tPut away", keys.phone)]
        } else {
            vec![format!("{}\tChoose", keys.select), format!("{}\tBack", keys.back)]
        };
        Some(PhoneView {
            slide,
            clock: crate::logger::format_local_hms().chars().take(5).collect(),
            server: snap.server.clone(),
            ping_ms: snap.ping_ms,
            screen,
            call,
            hints,
        })
    })
}

/// Names of the keys the hints show.
#[derive(Clone, Debug, Default)]
pub struct PhoneKeys {
    pub phone: String,
    pub select: String,
    pub back: String,
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) static LOCK: Mutex<()> = Mutex::new(());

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

    pub(crate) fn fresh(n: u16) -> Instant {
        set_live(false);
        set_live(true);
        publish(snap(n));
        let t = Instant::now();
        assert!(toggle(t));
        t
    }

    fn page() -> PhonePage {
        match view(Instant::now() + SLIDE, &PhoneKeys::default()).expect("out").screen {
            PhoneScreen::Page(p) => p,
            PhoneScreen::Home { .. } => panic!("on the home screen"),
        }
    }

    #[test]
    fn the_phone_walks_apps_pages_and_sends_real_choices() {
        let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let t = fresh(3);
        assert!(matches!(view(t + SLIDE, &PhoneKeys::default()).unwrap().screen, PhoneScreen::Home { selected: 0, .. }));
        assert!(input(&InputEvent::Select), "Players");
        let p = page();
        assert_eq!(p.title, "Players");
        assert_eq!(p.rows.len(), 4, "scoreboard and three players, no paging");
        assert!(p.rows[2].friend && p.rows[2].person);
        input(&InputEvent::Down);
        input(&InputEvent::Select);
        assert_eq!(page().title, "P1");
        // Add friend is lit first (the name row is words only).
        input(&InputEvent::Select);
        assert_eq!(take_requests(), vec![Req::Player(1, "player_friend")]);
        input(&InputEvent::Back);
        input(&InputEvent::Back);
        assert!(matches!(view(t + SLIDE, &PhoneKeys::default()).unwrap().screen, PhoneScreen::Home { .. }));
        input(&InputEvent::Back);
        assert!(!is_open(), "Back on the home screen puts it away");
        assert!(view(Instant::now() + SLIDE * 2, &PhoneKeys::default()).is_none());
        set_live(false);
    }

    #[test]
    fn wallet_has_its_card_and_amounts_and_leave_puts_the_phone_away() {
        let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        fresh(2);
        for _ in 0..4 {
            input(&InputEvent::Right);
        }
        input(&InputEvent::Select);
        let p = page();
        assert_eq!(p.card, Some(PhoneCard::Wallet { cash: 1500, bank: 20 }));
        input(&InputEvent::Select); // Deposit
        let last = page().rows.last().cloned().unwrap();
        assert_eq!((last.text.as_str(), last.detail.as_str()), ("All", "$1,500"));
        input(&InputEvent::Up); // wraps to All
        input(&InputEvent::Select);
        assert_eq!(take_requests(), vec![Req::Send("/deposit 1500".into())]);
        while is_open() && !matches!(view(Instant::now(), &PhoneKeys::default()).map(|v| v.screen), Some(PhoneScreen::Home { .. })) {
            input(&InputEvent::Back);
        }
        input(&InputEvent::Right);
        input(&InputEvent::Right); // Server
        input(&InputEvent::Select);
        input(&InputEvent::Up); // Leave (wraps past the words)
        input(&InputEvent::Select);
        assert_eq!(take_requests(), vec![Req::Leave]);
        assert!(!is_open());
        set_live(false);
    }

    #[test]
    fn a_ring_opens_on_answer_and_messages_count_unread() {
        let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        set_live(false);
        set_live(true);
        publish(Snapshot { ringing: Some(2), ..snap(2) });
        note_message(1, "P1", "hi", false);
        note_message(1, "P1", "there", false);
        toggle(Instant::now());
        let p = page();
        assert_eq!(p.title, "Calls");
        assert_eq!(p.rows[p.selected].text, "Answer P2");
        input(&InputEvent::Select);
        assert_eq!(take_requests(), vec![Req::Send("/answer".into())]);
        input(&InputEvent::Back);
        let PhoneScreen::Home { apps, .. } = view(Instant::now() + SLIDE, &PhoneKeys::default()).unwrap().screen else { panic!() };
        assert_eq!(apps[2].badge, 2);
        assert_eq!(apps[3].badge, 1);
        set_live(false);
        assert!(!toggle(Instant::now()), "no phone off a server");
    }

    #[test]
    fn empty_and_odd_cases_never_panic() {
        let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        fresh(0);
        for app in 0..App::ALL.len() {
            with(|s| s.home = app);
            input(&InputEvent::Select);
            for ev in [InputEvent::Up, InputEvent::Down, InputEvent::Select, InputEvent::Select, InputEvent::Back, InputEvent::Back, InputEvent::Back] {
                input(&ev);
            }
            if !is_open() {
                toggle(Instant::now());
            }
        }
        let r = rows(Page::Message(9), &snap(0), &VecDeque::new());
        assert_eq!(r[0].act, Act::Nothing);
        assert!(rows(Page::List(App::Cars), &Snapshot { tools: false, ..snap(1) }, &VecDeque::new())[0].text.contains("does not allow"));
        set_live(false);
    }
}
