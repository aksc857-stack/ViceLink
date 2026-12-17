// SPDX-License-Identifier: GPL-3.0-or-later
//! Pure-Rust retained UI model for the plain GotTwoApples MP HUD and menu.
//!
//! Zero D3D or OS dependencies: every state transition is deterministic and unit-testable.

/// Plain corner HUD strings shown while connected.
///
/// - `top_left`: e.g. `"46 ms · 3/8 · Host: Tide"`
/// - `bottom_right`: e.g. `"MP 1.0.0"`
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Hud {
    pub top_left: String,
    pub bottom_right: String,
    /// Recent chat lines (`"Name: message"`), oldest first, drawn on the left.
    pub chat: Vec<String>,
    /// Round trip to the host, drawn as signal bars before the top-left text.
    pub ping_ms: Option<u32>,
    /// Notifications stacked top-right, newest last (0.5.0).
    pub toasts: Vec<Toast>,
    /// Death screen while the local player is down (0.5.0).
    pub death: Option<DeathCard>,
    /// Scoreboard while its key is held (0.5.0).
    pub scoreboard: Option<Scoreboard>,
    /// 1v1 duel: invite card, score bar, countdown / end card (0.7.0).
    pub duel: Option<DuelHud>,
    /// Races (0.24.0): invitation, lobby, the race panel, the countdown and the results.
    pub race: Option<RaceHud>,
    /// Team Deathmatch (0.25.0): the match card, the team score, the kill feed, the board.
    pub tdm: Option<TdmHud>,
    /// Interact hint while aiming at a player: `"key\tlabel"`, drawn bottom right like the
    /// game's own button hints (0.13.0; was "[G]  Name" under the crosshair).
    pub prompt: Option<String>,
    /// Who is talking right now, drawn mid-right without a panel (0.9.0).
    pub voice: Vec<VoiceRow>,
    /// "Name joined" / "Name left" card, top centre (0.9.0).
    pub banner: Option<PlayerBanner>,
    /// Server status pill at the top centre (0.14.0). `None` draws `top_left` as plain text.
    pub status: Option<StatusPill>,
    /// Server-update countdown banner at the top centre (0.15.0); see [`ServerNotice::view`].
    pub notice: Option<NoticeView>,
    /// A staff announcement (`/announce`), a large card at the top centre (0.20.0).
    pub announcement: Option<Announcement>,
    /// The Vice Link phone (0.25.0), drawn bottom right while it is out.
    pub phone: Option<PhoneView>,
}

/// The phone as it looks now.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PhoneView {
    /// 0 = put away, 255 = all the way up (it slides).
    pub slide: u8,
    /// Status bar: the time ("21:40"), the server, the round trip.
    pub clock: String,
    pub server: String,
    pub ping_ms: Option<u32>,
    pub screen: PhoneScreen,
    /// A call ringing or going on: a strip on every screen.
    pub call: Option<PhoneCall>,
    /// The key hints under the phone ("Enter\tOpen", "Backspace\tBack").
    pub hints: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PhoneScreen {
    /// The app grid; `selected` is the lit tile.
    Home { apps: Vec<PhoneApp>, selected: usize },
    Page(PhonePage),
}

impl Default for PhoneScreen {
    fn default() -> Self {
        Self::Home { apps: Vec::new(), selected: 0 }
    }
}

/// The colour an app wears (design-system accents).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PhoneAccent {
    #[default]
    Pink,
    Cyan,
    Coral,
    Violet,
    Ocean,
    Success,
    Warning,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PhoneApp {
    pub label: String,
    /// A UI icon key (`icons::ui::*`).
    pub icon: u8,
    pub accent: PhoneAccent,
    /// Unread / waiting count on the tile (0 = none).
    pub badge: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PhonePage {
    pub title: String,
    pub sub: String,
    pub icon: u8,
    pub accent: PhoneAccent,
    /// A big card above the rows (the wallet's money).
    pub card: Option<PhoneCard>,
    pub rows: Vec<PhoneRow>,
    pub selected: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PhoneCard {
    Wallet { cash: i64, bank: i64 },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PhoneRowKind {
    /// Opens another page.
    #[default]
    Go,
    /// Does something now.
    Do,
    /// Only words (not selectable).
    Info,
    /// Leave, hang up, decline.
    Danger,
    Back,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PhoneRow {
    pub text: String,
    /// Small words on the right ("ID 1234", "away", "$500").
    pub detail: String,
    pub kind: PhoneRowKind,
    /// A player's picture (icon-atlas key), else their initial is drawn when `person`.
    pub avatar: Option<u32>,
    /// The row is a person (draw the picture or initial).
    pub person: bool,
    pub friend: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallState {
    /// Someone rings us.
    Incoming,
    /// We ring them.
    Calling,
    Talking,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PhoneCall {
    pub name: String,
    pub state: CallState,
    pub avatar: Option<u32>,
    /// Key hints for the strip ("Y\tAnswer", "X\tDecline").
    pub hints: Vec<String>,
}

/// An announcement as it looks now (`slide` 255 = still above its place).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Announcement {
    pub text: String,
    pub alpha: u8,
    pub slide: u8,
}

/// `$1,234,567` / `-$20`.
pub fn money_text(v: i64) -> String {
    let digits = v.unsigned_abs().to_string();
    let mut out = String::with_capacity(digits.len() + 4);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    format!("{}${out}", if v < 0 { "-" } else { "" })
}

/// Connection state shown by the status pill's dot.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PillState {
    #[default]
    Live,
    Connecting,
    /// Kicked, lost or closed: red, shows only `title`.
    Ended,
}

/// The server status pill (0.14.0): `● Server | 3/8 | bars 46 ms | HOST 12:04`, and one short
/// event line under it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StatusPill {
    pub state: PillState,
    /// Server name, or the whole message for `Connecting` / `Ended`.
    pub title: String,
    pub players: Option<(u16, u16)>,
    /// `Some(true)` hosting, `Some(false)` joined.
    pub hosting: Option<bool>,
    /// Time in the session, seconds.
    pub elapsed_s: Option<u32>,
    /// Short event under the pill (a presence notice).
    pub event: Option<String>,
}

/// `754` -> `"12:34"`, `4000` -> `"1:06:40"`.
pub fn format_elapsed(s: u32) -> String {
    let (h, m, s) = (s / 3600, s / 60 % 60, s % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m:02}:{s:02}") }
}

/// How long the notice says "Restarting…" after the countdown hits zero.
pub const NOTICE_RESTARTING_MS: u64 = 5_000;
/// How long it then says "Reconnecting…" before it dismisses itself (the mod can clear it
/// sooner, as soon as the session is back).
pub const NOTICE_RECONNECTING_MS: u64 = 120_000;
/// The banner slides down from above the screen over this long when it appears.
pub const NOTICE_SLIDE_MS: u64 = 250;

/// Stage of a server-update notice.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NoticePhase {
    /// Counting down to the restart.
    #[default]
    Countdown,
    /// The countdown hit zero: the server is restarting.
    Restarting,
    /// Waiting for the server to come back.
    Reconnecting,
}

/// A server-update countdown (0.15.0), e.g. "Server update" / "New weapons sync" in 2:00.
///
/// Times are milliseconds on any monotonic clock the caller keeps (the same one passed as
/// `now_ms` later). Turn a server's "restart in N seconds" into one with [`ServerNotice::starting`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ServerNotice {
    pub title: String,
    pub reason: String,
    /// When the notice arrived (the progress bar is full then).
    pub starts_at_ms: u64,
    /// When the restart happens (the bar is empty, the text turns to "Restarting…").
    pub ends_at_ms: u64,
}

/// What the banner draws at one moment; it only changes when something visible changes, so the
/// HUD is rebuilt at most once per frame while the bar moves.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NoticeView {
    pub title: String,
    pub reason: String,
    pub phase: NoticePhase,
    /// Whole seconds left, rounded up (`0` once restarting).
    pub secs_left: u32,
    /// Remaining time as a fraction of the whole countdown, `1000` = full bar.
    pub left_permille: u16,
    /// `255` = still above the screen, `0` = in place.
    pub slide: u8,
    /// Seconds since the countdown ended (animates the "…" while restarting / reconnecting).
    pub secs_after: u32,
}

impl ServerNotice {
    /// A notice that ends `secs` seconds after `now_ms`.
    pub fn starting(title: impl Into<String>, reason: impl Into<String>, now_ms: u64, secs: u32) -> Self {
        Self { title: title.into(), reason: reason.into(), starts_at_ms: now_ms, ends_at_ms: now_ms + u64::from(secs) * 1000 }
    }

    /// Stage at `now_ms`; `None` once the notice has dismissed itself.
    pub fn phase(&self, now_ms: u64) -> Option<NoticePhase> {
        let Some(after) = now_ms.checked_sub(self.ends_at_ms) else { return Some(NoticePhase::Countdown) };
        if after < NOTICE_RESTARTING_MS {
            Some(NoticePhase::Restarting)
        } else if after < NOTICE_RESTARTING_MS + NOTICE_RECONNECTING_MS {
            Some(NoticePhase::Reconnecting)
        } else {
            None
        }
    }

    /// Whole seconds until the restart, rounded up (`0` at and after it).
    pub fn secs_left(&self, now_ms: u64) -> u32 {
        self.ends_at_ms.saturating_sub(now_ms).div_ceil(1000).min(u64::from(u32::MAX)) as u32
    }

    /// Remaining fraction of the countdown, `1.0` when it arrived, `0.0` at the restart.
    pub fn progress_left(&self, now_ms: u64) -> f32 {
        let total = self.ends_at_ms.saturating_sub(self.starts_at_ms);
        if total == 0 {
            return 0.0;
        }
        (self.ends_at_ms.saturating_sub(now_ms) as f64 / total as f64).clamp(0.0, 1.0) as f32
    }

    /// The banner at `now_ms`, or `None` when it is gone.
    pub fn view(&self, now_ms: u64) -> Option<NoticeView> {
        let phase = self.phase(now_ms)?;
        let age = now_ms.saturating_sub(self.starts_at_ms);
        let slide = if age >= NOTICE_SLIDE_MS { 0 } else { (255 - age * 255 / NOTICE_SLIDE_MS) as u8 };
        Some(NoticeView {
            title: self.title.clone(),
            reason: self.reason.clone(),
            phase,
            secs_left: self.secs_left(now_ms),
            left_permille: (self.progress_left(now_ms) * 1000.0).round() as u16,
            slide,
            secs_after: (now_ms.saturating_sub(self.ends_at_ms) / 1000).min(u64::from(u32::MAX)) as u32,
        })
    }
}

/// `125` -> `"2:05"`, `3725` -> `"1:02:05"` (the countdown's digits).
pub fn format_countdown(secs: u32) -> String {
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

/// One talker in the voice list.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VoiceRow {
    pub name: String,
    /// The local player (drawn in pink, others in cyan).
    pub me: bool,
}

/// A player came or went.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PlayerBanner {
    pub name: String,
    /// "joined the game", "left", "timed out", "was kicked".
    pub what: String,
    pub joined: bool,
    pub alpha: u8,
    /// 255 = still above its place, 0 = in place.
    pub slide: u8,
}

/// Colour of the big duel text.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DuelTone {
    #[default]
    Pink,
    Cyan,
    Good,
    Bad,
}

/// Big centre text: "3", "2", "1", "FIGHT", "VICTORY", "DEFEAT".
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DuelBig {
    pub text: String,
    /// Line under it (e.g. the final score); empty = none.
    pub sub: String,
    pub tone: DuelTone,
    /// How far into this text's moment we are, 0..=1000 (drives the pop and fade).
    pub phase_permille: u16,
}

/// "X challenges you" card with its answer keys and a shrinking bar.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DuelInviteCard {
    pub from: String,
    pub first_to: u8,
    /// Time limit in minutes (0 = none).
    pub minutes: u16,
    pub accept_key: String,
    pub decline_key: String,
    /// Time left, 1000 = all of it.
    pub left_permille: u16,
    pub seconds_left: u8,
    /// A teleport request (`from` wants to come to you), not a duel.
    pub teleport: bool,
}

/// Score bar at the top while a duel runs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DuelScoreBar {
    pub me: String,
    pub them: String,
    pub my_kills: u8,
    pub their_kills: u8,
    pub first_to: u8,
    /// Seconds of the time limit left (`None` = no limit).
    pub secs_left: Option<u32>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DuelHud {
    pub invite: Option<DuelInviteCard>,
    pub score: Option<DuelScoreBar>,
    pub big: Option<DuelBig>,
    /// Why the duel ended (under the end card).
    pub reason: String,
    /// Red line under the score bar (outside the arena).
    pub warning: Option<String>,
    /// A short call under the score bar: text, tone, how far through it is (0..1000; 0 = steady).
    pub callout: Option<(String, DuelTone, u16)>,
}

/// A race invitation or an open race anyone may join (0.24.0), top centre.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RaceInviteCard {
    /// "RACE INVITE" or "OPEN RACE".
    pub title: String,
    /// "Kai invites you to race".
    pub line: String,
    /// "Airport  ·  3 laps  ·  4 of 16 racers".
    pub sub: String,
    pub accept_key: String,
    pub decline_key: String,
    pub accept_label: String,
    pub left_permille: u16,
    pub seconds_left: u16,
}

/// One line of a race list: place (0 = none), name, what is on the right.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RaceRow {
    pub place: u8,
    pub name: String,
    pub detail: String,
    pub me: bool,
    /// 0 plain, 1 good (ready, finished), 2 waiting, 3 out; 4 your team, 5 the enemy
    /// (Team Deathmatch: the name in the team's colour, the number in gold).
    pub tone: u8,
}

/// The lobby before the start, or the results after it: a card on the right.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RaceCard {
    /// "LOBBY" / "RESULTS".
    pub title: String,
    /// The track and its kind.
    pub track: String,
    /// Seconds or reason on the right of the title.
    pub right: String,
    pub rows: Vec<RaceRow>,
    /// What to do now ("Drive to your grid spot: 120 m").
    pub hint: String,
    /// 0 plain, 1 good, 2 warning.
    pub hint_tone: u8,
}

/// The race panel while racing, on the right.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RacePanel {
    pub place: u8,
    pub racers: u8,
    /// "LAP 2/3" or "CHECKPOINT 4/9".
    pub progress: String,
    /// 0..1000 of the whole race.
    pub progress_permille: u16,
    /// "1:23.4".
    pub time: String,
    /// "NEXT  240 m".
    pub next: String,
    pub rows: Vec<RaceRow>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RaceHud {
    pub invite: Option<RaceInviteCard>,
    pub card: Option<RaceCard>,
    pub panel: Option<RacePanel>,
    /// 3, 2, 1, GO and the finish, drawn like the duel's big text.
    pub big: Option<DuelBig>,
    /// A red pill at the top centre ("BACK TO CHECKPOINT 3").
    pub warning: Option<String>,
}

/// Team Deathmatch score at the top centre: your team on the left in its colour.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TdmScoreBar {
    /// 0 = the pink team, 1 = the cyan team.
    pub my_team: u8,
    /// Kills of the pink and the cyan team.
    pub a: u16,
    pub b: u16,
    /// Kills to win.
    pub kills: u16,
    pub secs_left: u32,
    /// How far in it slid, 0..=1000 (it comes down and fades in once, at the start).
    pub enter: u16,
}

/// One kill in the feed (right edge): who killed whom, in their team colours.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TdmFeedRow {
    /// Empty: nobody (a fall, their own hand).
    pub killer: String,
    pub killer_team: u8,
    pub victim: String,
    pub victim_team: u8,
    /// You are in it (drawn brighter).
    pub me: bool,
    /// Since it came, in ms (it slides in, stays, then fades).
    pub age_ms: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TdmHud {
    /// The open match card, the lobby or results card, the 3-2-1 and the end, a warning: drawn
    /// as the race ones are.
    pub common: RaceHud,
    pub score: Option<TdmScoreBar>,
    pub feed: Vec<TdmFeedRow>,
    /// Under the score bar: text, tone, how far through (0..1000; 0 = steady).
    pub callout: Option<(String, DuelTone, u16)>,
    /// Both teams while the scoreboard key is held (replaces the lobby / results card).
    pub board: Option<RaceCard>,
    /// The border as posts of light standing on the ground, near ones first.
    pub fence: Vec<FencePost>,
    /// How long we have been outside the border (ms; `None` inside): the fence turns red and the
    /// screen's edges pulse red.
    pub outside_ms: Option<u32>,
}

/// One post of the border, as the camera sees it, in thousandths (whole numbers keep the HUD
/// comparable): `x_by_aspect` as the name tags, the top and the foot in NDC (+1000 top of the
/// screen), how far it is in millimetres.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FencePost {
    pub x_by_aspect: i32,
    pub top_ndc: i32,
    pub foot_ndc: i32,
    pub dist_mm: i32,
}

/// Meaning of a notification; one color each across the UI.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ToastTone {
    #[default]
    Neutral,
    /// Joined, a friend, good news.
    Good,
    /// Killed, kicked, danger.
    Bad,
    /// Left, timed out, a warning.
    Warn,
    /// A private message.
    Whisper,
}

/// One notification. `alpha` and `slide` (0 = in place, 255 = fully off to the right) come from
/// its age, so the fade and slide are drawn without the UI knowing time.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Toast {
    pub tone: ToastTone,
    /// May hold weapon icon characters (`icons::icon_char`).
    pub text: String,
    pub alpha: u8,
    pub slide: u8,
}

/// The death screen (redrawn in 0.25.0): a small line ("Killed by"), the big line (the killer's
/// name), the weapon, a smooth respawn bar and where you come back. Also the teleport card.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeathCard {
    /// The small line above the headline; empty = none.
    pub kicker: String,
    pub headline: String,
    /// Weapon line (may hold icon characters); empty = none.
    pub weapon: String,
    /// e.g. "Back as Street Vendor".
    pub footer: String,
    /// Countdown done, 0..=1000; `None` = no countdown (the game's own respawn).
    pub progress_permille: Option<u16>,
    pub seconds_left: u8,
    /// How far in the screen is, 0..=255, linear in time: rises while it comes in, falls while it
    /// goes (the drawer eases it and staggers the lines).
    pub alpha: u8,
    /// Not a death (teleport loading): blue accent instead of red.
    pub calm: bool,
}

/// One scoreboard row.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScoreRow {
    pub name: String,
    pub kills: u32,
    pub deaths: u32,
    pub ping_ms: Option<u32>,
    pub is_local: bool,
    pub is_host: bool,
}

/// The scoreboard shown while its key is held.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Scoreboard {
    pub title: String,
    pub rows: Vec<ScoreRow>,
}

/// Lit signal bars (1..=4) for a round trip: 4 under 60 ms, 3 under 120, 2 under 200, else 1.
pub fn ping_bars(ms: u32) -> u8 {
    match ms {
        0..60 => 4,
        60..120 => 3,
        120..200 => 2,
        _ => 1,
    }
}

impl Hud {
    pub fn new(top_left: impl Into<String>, bottom_right: impl Into<String>) -> Self {
        Self {
            top_left: top_left.into(),
            bottom_right: bottom_right.into(),
            chat: Vec::new(),
            ping_ms: None,
            ..Self::default()
        }
    }

    /// Same HUD with the phone out (0.25.0).
    pub fn with_phone(mut self, phone: Option<PhoneView>) -> Self {
        self.phone = phone;
        self
    }

    /// Same HUD with a staff announcement (0.20.0).
    pub fn with_announcement(mut self, a: Option<Announcement>) -> Self {
        self.announcement = a;
        self
    }

    /// Same HUD drawn with the status pill (0.14.0).
    pub fn with_status(mut self, status: StatusPill) -> Self {
        self.status = Some(status);
        self
    }

    /// Shows (or with `None` hides) the server-update banner as it looks at `now_ms`. Call it on
    /// every HUD refresh while a notice is up; it hides itself once [`ServerNotice::phase`] is over.
    pub fn set_server_notice(&mut self, notice: Option<&ServerNotice>, now_ms: u64) {
        self.notice = notice.and_then(|n| n.view(now_ms));
    }

    /// Same HUD with the server-update banner (see [`Self::set_server_notice`]).
    pub fn with_server_notice(mut self, notice: Option<&ServerNotice>, now_ms: u64) -> Self {
        self.set_server_notice(notice, now_ms);
        self
    }

    /// Same HUD with signal bars for `ping_ms`.
    pub fn with_ping(mut self, ping_ms: Option<u32>) -> Self {
        self.ping_ms = ping_ms;
        self
    }

    /// Same HUD with notifications, death screen and scoreboard (0.5.0).
    /// Same HUD with the voice list and the join / leave card.
    pub fn with_people(mut self, voice: Vec<VoiceRow>, banner: Option<PlayerBanner>) -> Self {
        self.voice = voice;
        self.banner = banner;
        self
    }

    pub fn with_overlays(mut self, toasts: Vec<Toast>, death: Option<DeathCard>, scoreboard: Option<Scoreboard>) -> Self {
        self.toasts = toasts;
        self.death = death;
        self.scoreboard = scoreboard;
        self
    }

    /// Same HUD with `chat` lines attached.
    pub fn with_chat(mut self, chat: Vec<String>) -> Self {
        self.chat = chat;
        self
    }

    /// Formats the canonical top-left status string: `46 ms · 3/8 · Host: Tide`.
    pub fn format_status(ping_ms: u32, players: u16, max_players: u16, host_name: &str) -> String {
        format!("{ping_ms} ms \u{00B7} {players}/{max_players} \u{00B7} Host: {host_name}")
    }

    /// Convenience constructor for an active connected session.
    pub fn connected(
        ping_ms: u32,
        players: u16,
        max_players: u16,
        host_name: &str,
        version: &str,
    ) -> Self {
        Self {
            top_left: Self::format_status(ping_ms, players, max_players, host_name),
            bottom_right: format!("MP {version}"),
            chat: Vec::new(),
            ping_ms: Some(ping_ms),
            ..Self::default()
        }
    }

    #[inline]
    /// Same HUD with the duel overlay and the aim hint (0.7.0).
    pub fn with_duel(mut self, duel: Option<DuelHud>, prompt: Option<String>) -> Self {
        self.duel = duel;
        self.prompt = prompt;
        self
    }

    /// Same HUD with the Team Deathmatch overlay (0.25.0).
    pub fn with_tdm(mut self, tdm: Option<TdmHud>) -> Self {
        self.tdm = tdm;
        self
    }

    /// Same HUD with the race overlay (0.24.0).
    pub fn with_race(mut self, race: Option<RaceHud>) -> Self {
        self.race = race;
        self
    }

    pub fn is_empty(&self) -> bool {
        self.race.is_none()
            && self.tdm.is_none()
            && self.status.is_none()
            && self.notice.is_none()
            && self.top_left.is_empty()
            && self.bottom_right.is_empty()
            && self.chat.is_empty()
            && self.toasts.is_empty()
            && self.death.is_none()
            && self.scoreboard.is_none()
            && self.duel.is_none()
            && self.prompt.is_none()
            && self.phone.is_none()
    }
}

/// Screen anchor preset for placing the F11 MP menu on-screen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MenuAnchor {
    #[default]
    TopLeft,
    TopCenter,
    TopRight,
    Left,
    Center,
    Right,
    BottomLeft,
    BottomCenter,
    BottomRight,
}

impl MenuAnchor {
    pub const ALL: [MenuAnchor; 9] = [
        Self::TopLeft,
        Self::TopCenter,
        Self::TopRight,
        Self::Left,
        Self::Center,
        Self::Right,
        Self::BottomLeft,
        Self::BottomCenter,
        Self::BottomRight,
    ];

    pub const fn as_ini_str(self) -> &'static str {
        match self {
            Self::TopLeft => "top-left",
            Self::TopCenter => "top-center",
            Self::TopRight => "top-right",
            Self::Left => "left",
            Self::Center => "center",
            Self::Right => "right",
            Self::BottomLeft => "bottom-left",
            Self::BottomCenter => "bottom-center",
            Self::BottomRight => "bottom-right",
        }
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::TopLeft => "Top-Left",
            Self::TopCenter => "Top-Center",
            Self::TopRight => "Top-Right",
            Self::Left => "Left",
            Self::Center => "Center",
            Self::Right => "Right",
            Self::BottomLeft => "Bottom-Left",
            Self::BottomCenter => "Bottom-Center",
            Self::BottomRight => "Bottom-Right",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        let norm: String = raw
            .trim()
            .to_ascii_lowercase()
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .collect();
        match norm.as_str() {
            "topleft" => Some(Self::TopLeft),
            "topcenter" | "topmiddle" | "top" => Some(Self::TopCenter),
            "topright" => Some(Self::TopRight),
            "left" | "centerleft" | "middleleft" => Some(Self::Left),
            "center" | "middle" => Some(Self::Center),
            "right" | "centerright" | "middleright" => Some(Self::Right),
            "bottomleft" => Some(Self::BottomLeft),
            "bottomcenter" | "bottommiddle" | "bottom" => Some(Self::BottomCenter),
            "bottomright" => Some(Self::BottomRight),
            _ => None,
        }
    }
}

/// Minimum allowed fine screen offset percentage for [`MenuPlacement`].
pub const MIN_OFFSET_PCT: i8 = -40;

/// Maximum allowed fine screen offset percentage for [`MenuPlacement`].
pub const MAX_OFFSET_PCT: i8 = 40;

/// On-screen anchor and percentage offset controlling where the menu panel sits.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MenuPlacement {
    pub anchor: MenuAnchor,
    pub offset_x_pct: i8,
    pub offset_y_pct: i8,
}

impl MenuPlacement {
    pub fn new(anchor: MenuAnchor, offset_x_pct: i8, offset_y_pct: i8) -> Self {
        Self {
            anchor,
            offset_x_pct: offset_x_pct.clamp(MIN_OFFSET_PCT, MAX_OFFSET_PCT),
            offset_y_pct: offset_y_pct.clamp(MIN_OFFSET_PCT, MAX_OFFSET_PCT),
        }
    }
}

/// One row in the scrolling Server Browser list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerEntry {
    pub name: String,
    pub address: String,
    pub players: u16,
    pub max_players: u16,
    pub ping_ms: u32,
    pub host_name: String,
    pub region: String,
    pub uses_tunnel: bool,
    pub mp_version: String,
    pub is_full: bool,
    pub version_mismatch: bool,
    /// Compatibility chip shown first on the second line (empty: none).
    pub badge: String,
    /// The chip's colour: 0 green (joins), 1 yellow (joins with limits), 2 red (can't join as is).
    pub badge_level: u8,
    /// Everything else the two-pane browser's detail panel shows (0.20.0).
    pub details: Box<ServerDetails>,
    /// The server's logo to draw now: an icon-atlas key (`icons::LOGO_KEY + square`; a moving
    /// logo's key changes with its frames). `None` shows the name's initial (0.24.0).
    pub logo: Option<u32>,
}

/// What the two-pane Server Browser shows about the selected server (0.20.0). Text is already
/// sanitized and formatted by the mod.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ServerDetails {
    /// A Co-op Story server (marked in the list, same list as everyone else).
    pub coop: bool,
    pub description: String,
    /// The listing's tags (`listing::TAGS`), lower case.
    pub tags: Vec<String>,
    /// The badge's whole reason ("Needs the server's password").
    pub reason: String,
    /// `"5 h 12 min"`; empty = unknown.
    pub uptime: String,
    /// Shown instead of the ping when `ping_ms` is 0 (`"measuring..."`, `"n/a (tunnel)"`).
    pub ping_note: String,
    pub mods_count: u16,
    pub website: String,
    pub password: bool,
    pub requires_account: bool,
    /// Join is not offered (other version, full, banned).
    pub cannot_join: bool,
    /// Starred by the player: a star on the row, counted in the Favourites chip.
    pub favourite: bool,
    /// Answered on the local network (LAN or VPN).
    pub lan: bool,
    /// Who is in the session, from the server's own status answer (empty: unknown or nobody).
    pub player_names: Vec<String>,
    /// Most players today, from the list (`None`: the list doesn't say).
    pub peak_today: Option<u16>,
    /// Players can hurt each other right now (`None`: the server didn't say).
    pub pvp: Option<bool>,
    /// `"Co-op Story"`, `"Shared people"`, `"Players only"`; empty = unknown.
    pub world: String,
    /// Lowest and highest ping seen this game run (`"38-60 ms seen"`); empty = one value or none.
    pub ping_range: String,
}

/// One entry of the browser's "What's new" panel.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NewsItem {
    /// `"2026-12-14"`, drawn as given.
    pub date: String,
    pub title: String,
    /// A few short lines, drawn as bullets (wrapped, cut when the panel is full).
    pub lines: Vec<String>,
    /// Picture over the item: an icon-atlas key, normally [`crate::icons::NEWS_IMAGE_KEY`]
    /// (raw 512x288 RGBA added with `IconAtlas::with_news_image`). Only the first item with a
    /// picture that the atlas holds draws it.
    pub image: Option<u32>,
}

/// The browser's right panel while no server is selected (0.20.0): the mod fills it from the
/// news feed (`GET /news` on the list's Worker), or with built-in text when that fails.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NewsFeed {
    /// This build's Vice Link version.
    pub installed: String,
    /// Newest release the feed knows (`version_latest`); empty = unknown.
    pub latest: String,
    pub items: Vec<NewsItem>,
    /// Non-empty when the fetch failed (`items` are then the built-in ones).
    pub error: String,
}

impl NewsFeed {
    /// `latest` is a higher dotted version than `installed` (`"0.21.0"` > `"0.20.3"`).
    pub fn update_available(&self) -> bool {
        let v = |s: &str| -> Option<Vec<u32>> { s.trim().trim_start_matches(['v', 'V']).split('.').map(|p| p.parse().ok()).collect() };
        matches!((v(&self.latest), v(&self.installed)), (Some(a), Some(b)) if a > b)
    }
}

impl ServerEntry {
    pub fn new(
        name: impl Into<String>,
        address: impl Into<String>,
        players: u16,
        max_players: u16,
        ping_ms: u32,
    ) -> Self {
        Self {
            name: name.into(),
            address: address.into(),
            players,
            max_players,
            ping_ms,
            host_name: String::new(),
            region: String::new(),
            uses_tunnel: false,
            mp_version: String::new(),
            is_full: false,
            version_mismatch: false,
            badge: String::new(),
            badge_level: 0,
            details: Box::default(),
            logo: None,
        }
    }

    pub fn with_logo(mut self, logo: Option<u32>) -> Self {
        self.logo = logo;
        self
    }

    pub fn with_details(mut self, details: ServerDetails) -> Self {
        self.details = Box::new(details);
        self
    }

    pub fn with_badge(mut self, badge: impl Into<String>, level: u8) -> Self {
        self.badge = badge.into();
        self.badge_level = level;
        self
    }

    pub fn with_host_name(mut self, host_name: impl Into<String>) -> Self {
        self.host_name = host_name.into();
        self
    }

    pub fn with_region(mut self, region: impl Into<String>) -> Self {
        self.region = region.into();
        self
    }

    pub fn with_uses_tunnel(mut self, uses_tunnel: bool) -> Self {
        self.uses_tunnel = uses_tunnel;
        self
    }

    pub fn with_mp_version(mut self, mp_version: impl Into<String>) -> Self {
        self.mp_version = mp_version.into();
        self
    }

    pub fn with_is_full(mut self, is_full: bool) -> Self {
        self.is_full = is_full;
        self
    }

    pub fn with_version_mismatch(mut self, version_mismatch: bool) -> Self {
        self.version_mismatch = version_mismatch;
        self
    }

    /// Plain right-aligned column text: `"3/8  46 ms"`.
    pub fn summary_right(&self) -> String {
        format!("{}/{}  {} ms", self.players, self.max_players, self.ping_ms)
    }
}

/// Inline single-line text input field (e.g. Join by Link or Address, Player Name).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextInputField {
    pub value: String,
    pub placeholder: String,
    /// Cursor position as a Unicode scalar (`char`) index in `0..=self.char_len()`.
    pub cursor: usize,
    /// Maximum allowed character count.
    pub max_len: usize,
    /// True while actively capturing typed characters and clipboard paste.
    pub editing: bool,
    /// Drawn as `*` (passwords, 0.20.0); the value is unchanged.
    pub masked: bool,
    /// Saved pre-edit copy so pressing `Esc`/`Back` can cancel cleanly.
    saved_before_edit: Option<String>,
}

impl TextInputField {
    pub fn new(placeholder: impl Into<String>, max_len: usize) -> Self {
        Self {
            value: String::new(),
            placeholder: placeholder.into(),
            cursor: 0,
            max_len: max_len.max(1),
            editing: false,
            masked: false,
            saved_before_edit: None,
        }
    }

    /// Draw the value as `*` (a password field).
    pub fn masked(mut self) -> Self {
        self.masked = true;
        self
    }

    /// What is drawn: the value, or one `*` per character when masked.
    pub fn shown(&self) -> String {
        if self.masked { "*".repeat(self.char_len()) } else { self.value.clone() }
    }

    pub fn with_value(mut self, value: impl Into<String>) -> Self {
        let s: String = value.into().chars().take(self.max_len).collect();
        self.cursor = s.chars().count();
        self.value = s;
        self
    }

    #[inline]
    pub fn char_len(&self) -> usize {
        self.value.chars().count()
    }

    fn byte_index_at_char(&self, char_idx: usize) -> usize {
        self.value
            .char_indices()
            .nth(char_idx)
            .map(|(b, _)| b)
            .unwrap_or(self.value.len())
    }

    pub fn begin_edit(&mut self) {
        if !self.editing {
            self.saved_before_edit = Some(self.value.clone());
            self.cursor = self.char_len();
            self.editing = true;
        }
    }

    pub fn commit_edit(&mut self) -> String {
        self.editing = false;
        self.saved_before_edit = None;
        self.value.clone()
    }

    pub fn cancel_edit(&mut self) {
        if let Some(prev) = self.saved_before_edit.take() {
            self.value = prev;
        }
        self.cursor = self.char_len();
        self.editing = false;
    }

    /// Inserts a printable character at the cursor if below `max_len`.
    pub fn insert_char(&mut self, ch: char) -> bool {
        if ch.is_control() || self.char_len() >= self.max_len {
            return false;
        }
        let idx = self.byte_index_at_char(self.cursor);
        self.value.insert(idx, ch);
        self.cursor += 1;
        true
    }

    /// Pastes clipboard text at the cursor, stripping control chars/newlines and trimming
    /// surrounding whitespace so copied invite URLs / `ip:port` strings work cleanly.
    pub fn paste(&mut self, raw: &str) -> bool {
        let cleaned: String = raw
            .trim()
            .chars()
            .filter(|c| !c.is_control())
            .collect();
        if cleaned.is_empty() {
            return false;
        }
        let remaining = self.max_len.saturating_sub(self.char_len());
        if remaining == 0 {
            return false;
        }
        let to_insert: String = cleaned.chars().take(remaining).collect();
        let inserted_chars = to_insert.chars().count();
        let idx = self.byte_index_at_char(self.cursor);
        self.value.insert_str(idx, &to_insert);
        self.cursor += inserted_chars;
        inserted_chars > 0
    }

    pub fn backspace(&mut self) -> bool {
        if self.cursor == 0 {
            return false;
        }
        let start = self.byte_index_at_char(self.cursor - 1);
        let end = self.byte_index_at_char(self.cursor);
        self.value.replace_range(start..end, "");
        self.cursor -= 1;
        true
    }

    pub fn delete(&mut self) -> bool {
        let len = self.char_len();
        if self.cursor >= len {
            return false;
        }
        let start = self.byte_index_at_char(self.cursor);
        let end = self.byte_index_at_char(self.cursor + 1);
        self.value.replace_range(start..end, "");
        true
    }

    pub fn move_left(&mut self) -> bool {
        if self.cursor > 0 {
            self.cursor -= 1;
            true
        } else {
            false
        }
    }

    pub fn move_right(&mut self) -> bool {
        if self.cursor < self.char_len() {
            self.cursor += 1;
            true
        } else {
            false
        }
    }

    pub fn move_home(&mut self) -> bool {
        if self.cursor != 0 {
            self.cursor = 0;
            true
        } else {
            false
        }
    }

    pub fn move_end(&mut self) -> bool {
        let len = self.char_len();
        if self.cursor != len {
            self.cursor = len;
            true
        } else {
            false
        }
    }

    pub fn clear(&mut self) {
        self.value.clear();
        self.cursor = 0;
    }
}

/// Modal confirmation dialog (e.g., public IP visibility warning).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfirmDialog {
    pub id: String,
    pub title: String,
    pub message: String,
    pub confirm_label: String,
    pub cancel_label: String,
    /// `false` = Cancel selected (safe default), `true` = Confirm selected.
    pub selected_confirm: bool,
}

impl ConfirmDialog {
    pub fn new(
        id: impl Into<String>,
        title: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            message: message.into(),
            confirm_label: "Confirm".into(),
            cancel_label: "Cancel".into(),
            selected_confirm: false,
        }
    }

    /// Standard privacy warning shown before listing a hosted session publicly.
    pub fn public_server_warning() -> Self {
        Self::new(
            "confirm_public_host",
            "Public Server Browser",
            "Your IP address will be visible to everyone in the server browser.",
        )
    }

    pub fn with_labels(
        mut self,
        confirm_label: impl Into<String>,
        cancel_label: impl Into<String>,
    ) -> Self {
        self.confirm_label = confirm_label.into();
        self.cancel_label = cancel_label.into();
        self
    }
}

/// Behavior and visual right-hand display of a [`MenuItem`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MenuItemKind {
    /// Triggers a [`UiAction::Triggered`] event on `Select`.
    Action,
    /// Pushes another page onto the navigation stack on `Select`.
    /// `value` sits before the arrow (a player's ping); empty: the arrow alone.
    Submenu { target_page: String, value: String },
    /// Read-only non-selectable informational row.
    Label { value: String },
    /// Boolean toggle displaying `on_text` / `off_text` (e.g. `"On"` / `"Off"`).
    Toggle {
        value: bool,
        on_text: String,
        off_text: String,
    },
    /// Multi-option cycle item (e.g. `"F11"` / `"F3"`).
    Choice {
        options: Vec<String>,
        selected: usize,
    },
    /// Editable text-input row (supports typing + `Paste`).
    TextInput(TextInputField),
    /// One selectable server row in the scrolling Server Browser list.
    ServerRow(ServerEntry),
}

/// A single row on a [`MenuPage`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuItem {
    pub id: String,
    pub label: String,
    pub enabled: bool,
    /// Second line for tile pages (empty: none).
    pub detail: String,
    /// Small status chip on a card (text, colour: 0 green, 1 amber, 2 red, 3 rose, 4 blue).
    pub chip: Option<(String, u8)>,
    pub kind: MenuItemKind,
}

impl MenuItem {
    pub fn action(id: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            enabled: true,
            detail: String::new(),
            chip: None,
            kind: MenuItemKind::Action,
        }
    }

    pub fn submenu(
        id: impl Into<String>,
        label: impl Into<String>,
        target_page: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            enabled: true,
            detail: String::new(),
            chip: None,
            kind: MenuItemKind::Submenu {
                target_page: target_page.into(),
                value: String::new(),
            },
        }
    }

    pub fn label(id: impl Into<String>, label: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            enabled: false,
            detail: String::new(),
            chip: None,
            kind: MenuItemKind::Label {
                value: value.into(),
            },
        }
    }

    pub fn toggle(id: impl Into<String>, label: impl Into<String>, value: bool) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            enabled: true,
            detail: String::new(),
            chip: None,
            kind: MenuItemKind::Toggle {
                value,
                on_text: "On".into(),
                off_text: "Off".into(),
            },
        }
    }

    pub fn toggle_with_text(
        id: impl Into<String>,
        label: impl Into<String>,
        value: bool,
        on_text: impl Into<String>,
        off_text: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            enabled: true,
            detail: String::new(),
            chip: None,
            kind: MenuItemKind::Toggle {
                value,
                on_text: on_text.into(),
                off_text: off_text.into(),
            },
        }
    }

    pub fn choice(
        id: impl Into<String>,
        label: impl Into<String>,
        options: Vec<String>,
        selected: usize,
    ) -> Self {
        let clamped = if options.is_empty() {
            0
        } else {
            selected.min(options.len() - 1)
        };
        Self {
            id: id.into(),
            label: label.into(),
            enabled: true,
            detail: String::new(),
            chip: None,
            kind: MenuItemKind::Choice {
                options,
                selected: clamped,
            },
        }
    }

    pub fn text_input(
        id: impl Into<String>,
        label: impl Into<String>,
        field: TextInputField,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            enabled: true,
            detail: String::new(),
            chip: None,
            kind: MenuItemKind::TextInput(field),
        }
    }

    pub fn server_row(id: impl Into<String>, entry: ServerEntry) -> Self {
        let label = entry.name.clone();
        Self {
            id: id.into(),
            label,
            enabled: true,
            detail: String::new(),
            chip: None,
            kind: MenuItemKind::ServerRow(entry),
        }
    }

    /// Creates a `ServerRow` keeping an explicit formatted `label` (used for Classic compatibility)
    /// while attaching structured `ServerEntry` metadata for the Revamp Server Browser.
    pub fn server_row_with_label(
        id: impl Into<String>,
        label: impl Into<String>,
        entry: ServerEntry,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            enabled: true,
            detail: String::new(),
            chip: None,
            kind: MenuItemKind::ServerRow(entry),
        }
    }

    /// A short second line (shown under the label on tile pages).
    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = detail.into();
        self
    }

    pub fn with_enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    /// A status chip on the card (`"Free"`, `"Taken by Kai"`; see [`Self::chip`] for colours).
    /// The text at the right of a submenu or label row (a submenu keeps its arrow after it).
    pub fn with_value(mut self, text: impl Into<String>) -> Self {
        match &mut self.kind {
            MenuItemKind::Submenu { value, .. } | MenuItemKind::Label { value } => *value = text.into(),
            _ => {}
        }
        self
    }

    pub fn with_chip(mut self, text: impl Into<String>, level: u8) -> Self {
        self.chip = Some((text.into(), level));
        self
    }

    /// True if the cursor can land on this item.
    #[inline]
    pub fn is_selectable(&self) -> bool {
        !matches!(self.kind, MenuItemKind::Label { .. }) && self.enabled
    }

    /// Plain right-column text rendered for this item.
    pub fn right_text(&self) -> Option<String> {
        match &self.kind {
            MenuItemKind::Action => None,
            MenuItemKind::Submenu { value, .. } => Some(if value.is_empty() { ">".into() } else { format!("{value} >") }),
            MenuItemKind::Label { value } => {
                if value.is_empty() {
                    None
                } else {
                    Some(value.clone())
                }
            }
            MenuItemKind::Toggle {
                value,
                on_text,
                off_text,
            } => Some(if *value {
                on_text.clone()
            } else {
                off_text.clone()
            }),
            MenuItemKind::Choice { options, selected } => options.get(*selected).cloned(),
            MenuItemKind::TextInput(_) => None,
            MenuItemKind::ServerRow(entry) => {
                if self.label == entry.name {
                    Some(entry.summary_right())
                } else {
                    None
                }
            }
        }
    }
}

/// Cards per row on tile pages (the layout draws this many).
pub const TILE_COLS: usize = 3;

/// A single page inside [`Menu`] with selection and scrolling window state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuPage {
    pub id: String,
    pub title: String,
    pub items: Vec<MenuItem>,
    pub selected: usize,
    pub scroll_offset: usize,
    pub max_visible_rows: usize,
    /// Optional wider panel hint (e.g., Server Browser needs room for name + players + ping).
    pub wide: bool,
    /// Drops from the top of the screen, whatever the menu position (the console, 0.20.0).
    pub drop_down: bool,
    /// Draw the items as a grid of icon cards (the home page).
    pub tiles: bool,
    /// Tile page whose first row ([`TILE_COLS`] items) is big cards; the rest stay small (0.20.0).
    pub hero: bool,
    /// Server Browser in two panes: the list on the left, the selected server (or the news)
    /// on the right, sort and filters in a toolbar on top (0.20.0).
    pub split: bool,
    /// What Enter does on this page right now, for the key bar (`None`: from the selected item).
    pub enter_hint: Option<String>,
    /// Drawn as a terminal across the top of the screen (the console's command line, 0.20.0).
    pub terminal: Option<TerminalView>,
}

/// The console as a terminal: a full-width band across the top with the log and a `>` line.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TerminalView {
    pub title: String,
    /// Key hints, right of the title.
    pub hints: String,
    /// Oldest first.
    pub lines: Vec<String>,
    /// Lines scrolled up from the newest (0 = at the bottom).
    pub scroll: usize,
    /// The console's tabs and which one is shown (Left / Right on an empty line switches).
    pub tabs: Vec<String>,
    pub tab: usize,
    /// A list tab: the page's rows (but the tab row) are drawn in the band above the newest
    /// lines, and the `>` strip edits the selected text box (`false`: the command line).
    pub list: bool,
}

impl MenuPage {
    pub fn new(id: impl Into<String>, title: impl Into<String>, items: Vec<MenuItem>) -> Self {
        let mut page = Self {
            id: id.into(),
            title: title.into(),
            items,
            selected: 0,
            scroll_offset: 0,
            max_visible_rows: 10,
            wide: false,
            drop_down: false,
            tiles: false,
            hero: false,
            split: false,
            enter_hint: None,
            terminal: None,
        };
        page.select_first_selectable();
        page
    }

    pub fn with_max_visible_rows(mut self, rows: usize) -> Self {
        self.max_visible_rows = rows.max(1);
        self.sync_scroll();
        self
    }

    pub fn with_tiles(mut self) -> Self {
        self.tiles = true;
        self.wide = true;
        self.max_visible_rows = 64;
        self
    }

    /// Tiles with the first row as big cards.
    pub fn with_hero(self) -> Self {
        Self { hero: true, ..self.with_tiles() }
    }

    /// The two-pane Server Browser (see [`Self::split`]).
    pub fn with_split(mut self) -> Self {
        self.split = true;
        self.wide = true;
        self
    }

    pub fn with_wide(mut self, wide: bool) -> Self {
        self.wide = wide;
        self
    }

    pub fn with_drop_down(mut self, on: bool) -> Self {
        self.drop_down = on;
        self
    }

    pub fn select_first_selectable(&mut self) {
        if let Some(idx) = self.items.iter().position(MenuItem::is_selectable) {
            self.selected = idx;
        } else {
            self.selected = 0;
        }
        self.sync_scroll();
    }

    /// Moves selection up or down by one selectable item, wrapping around.
    /// Tile grid move: by `delta` cards, stopping at the first and last (no wrap), skipping
    /// cards that can't be picked in that direction.
    pub fn move_tile(&mut self, delta: isize) -> bool {
        let len = self.items.len() as isize;
        let mut idx = self.selected as isize;
        loop {
            let next = idx + delta;
            if delta == 0 || next < 0 || next >= len {
                // A step down from the last full row lands on the last card.
                if delta > 1 && idx + 1 < len && self.items[len as usize - 1].is_selectable() && idx == self.selected as isize {
                    idx = len - 1;
                    break;
                }
                return false;
            }
            idx = next;
            if self.items[idx as usize].is_selectable() {
                break;
            }
        }
        let changed = idx as usize != self.selected;
        self.selected = idx as usize;
        self.sync_scroll();
        changed
    }

    pub fn move_selection(&mut self, delta: isize) -> bool {
        let len = self.items.len();
        if len == 0 || !self.items.iter().any(MenuItem::is_selectable) {
            return false;
        }
        let start = self.selected.min(len - 1);
        let mut idx = start;
        for _ in 0..len {
            idx = if delta < 0 {
                if idx == 0 { len - 1 } else { idx - 1 }
            } else {
                (idx + 1) % len
            };
            if self.items[idx].is_selectable() {
                let changed = idx != self.selected;
                self.selected = idx;
                self.sync_scroll();
                return changed;
            }
        }
        false
    }

    /// Keeps `selected` inside `[scroll_offset, scroll_offset + max_visible_rows)`.
    pub fn sync_scroll(&mut self) {
        let len = self.items.len();
        if len == 0 {
            self.selected = 0;
            self.scroll_offset = 0;
            return;
        }
        if self.selected >= len {
            self.selected = len - 1;
        }
        let vis = self.max_visible_rows.max(1);
        if self.selected < self.scroll_offset {
            self.scroll_offset = self.selected;
        } else if self.selected >= self.scroll_offset + vis {
            self.scroll_offset = self.selected + 1 - vis;
        }
        let max_off = len.saturating_sub(vis);
        if self.scroll_offset > max_off {
            self.scroll_offset = max_off;
        }
    }

    /// Returns the slice range of items visible in the current scroll window.
    pub fn visible_range(&self) -> core::ops::Range<usize> {
        let start = self.scroll_offset.min(self.items.len());
        let end = (start + self.max_visible_rows.max(1)).min(self.items.len());
        start..end
    }

    #[inline]
    pub fn selected_item(&self) -> Option<&MenuItem> {
        self.items.get(self.selected)
    }

    #[inline]
    pub fn selected_item_mut(&mut self) -> Option<&mut MenuItem> {
        self.items.get_mut(self.selected)
    }
}

/// Semantic event returned by [`Menu::handle_input`] / [`UiState::handle_input`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UiAction {
    Opened,
    Closed,
    PageChanged(String),
    Triggered(String),
    ToggleChanged { id: String, value: bool },
    ChoiceChanged { id: String, index: usize, value: String },
    TextSubmitted { id: String, value: String },
    ServerSelected(ServerEntry),
    /// Right on a server row: copy its link or address (0.20.0 browser).
    ServerCopy(ServerEntry),
    Confirmed(String),
    Cancelled(String),
}

/// Retained multi-page MP menu with on-screen placement and modal confirm dialog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Menu {
    pub open: bool,
    pub placement: MenuPlacement,
    pub pages: Vec<MenuPage>,
    pub page_stack: Vec<String>,
    pub confirm_dialog: Option<ConfirmDialog>,
    /// "What's new" in the two-pane browser while no server is selected.
    pub news: NewsFeed,
    /// News items scrolled past (mouse wheel over the news, 0.20.0).
    pub news_scroll: usize,
    /// Where the Server Browser sits; centered unless the player moves it (0.20.0).
    pub browser_anchor: MenuAnchor,
    /// Server Browser width, percent of its full size (0.20.0).
    pub browser_size_pct: u8,
}

impl Default for Menu {
    fn default() -> Self {
        Self::mp_default(false)
    }
}

impl Menu {
    /// Builds a custom menu from pages; the first page is the root page.
    pub fn new(pages: Vec<MenuPage>) -> Self {
        let root = pages
            .first()
            .map(|p| p.id.clone())
            .unwrap_or_else(|| "root".into());
        Self {
            open: false,
            placement: MenuPlacement::default(),
            pages,
            page_stack: vec![root],
            confirm_dialog: None,
            news: NewsFeed::default(),
            news_scroll: 0,
            browser_anchor: MenuAnchor::Center,
            browser_size_pct: 90,
        }
    }

    pub fn with_placement(mut self, placement: MenuPlacement) -> Self {
        self.placement = placement;
        self
    }

    /// Builds the canonical plain GotTwoApples MP menu:
    /// `Server Browser`, `Host`, `Join by Link or Address`, `Settings`, `Leave`.
    pub fn mp_default(connected: bool) -> Self {
        let root = MenuPage::new(
            "root",
            "Multiplayer",
            vec![
                MenuItem::submenu("server_browser", "Server Browser", "browser"),
                MenuItem::submenu("host", "Host", "host"),
                MenuItem::submenu("join", "Join by Link or Address", "join"),
                MenuItem::submenu("settings", "Settings", "settings"),
                MenuItem::action("leave", "Leave").with_enabled(connected),
            ],
        );

        let browser = MenuPage::new(
            "browser",
            "Server Browser",
            vec![
                MenuItem::action("browser_refresh", "Refresh"),
                MenuItem::label("browser_empty", "No servers loaded", ""),
            ],
        )
        .with_max_visible_rows(8)
        .with_wide(true);

        let host = MenuPage::new(
            "host",
            "Host",
            vec![
                MenuItem::toggle("host_public", "List in Server Browser", false),
                MenuItem::action("host_start", "Start Hosting"),
                MenuItem::action("host_copy_link", "Copy Invite Link").with_enabled(false),
            ],
        );

        let join = MenuPage::new(
            "join",
            "Join by Link or Address",
            vec![
                MenuItem::text_input(
                    "join_address",
                    "Address",
                    TextInputField::new("Paste link or IP:port (Ctrl+V)", 128),
                ),
                MenuItem::action("join_connect", "Connect"),
            ],
        )
        .with_wide(true);

        let settings = MenuPage::new(
            "settings",
            "Settings",
            vec![
                MenuItem::text_input(
                    "settings_name",
                    "Player Name",
                    TextInputField::new("Enter name", 24).with_value("Player"),
                ),
                MenuItem::toggle("settings_show_hud", "Show HUD", true),
                MenuItem::choice(
                    "settings_toggle_key",
                    "Menu Key",
                    vec!["F11".into(), "F3".into()],
                    0,
                ),
                MenuItem::toggle("settings_join_toasts", "Join Toasts", true),
            ],
        );

        Self::new(vec![root, browser, host, join, settings])
    }

    #[inline]
    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn open_menu(&mut self) {
        self.open = true;
    }

    pub fn close_menu(&mut self) {
        self.open = false;
        self.confirm_dialog = None;
        self.cancel_active_text_edit();
    }

    pub fn toggle_open(&mut self) -> bool {
        if self.open {
            self.close_menu();
        } else {
            self.open_menu();
        }
        self.open
    }

    pub fn current_page_id(&self) -> &str {
        self.page_stack
            .last()
            .map(String::as_str)
            .or_else(|| self.pages.first().map(|p| p.id.as_str()))
            .unwrap_or("root")
    }

    pub fn current_page(&self) -> Option<&MenuPage> {
        let id = self.current_page_id();
        self.pages.iter().find(|p| p.id == id)
    }

    pub fn current_page_mut(&mut self) -> Option<&mut MenuPage> {
        let id = self.current_page_id().to_string();
        self.pages.iter_mut().find(|p| p.id == id)
    }

    pub fn page(&self, id: &str) -> Option<&MenuPage> {
        self.pages.iter().find(|p| p.id == id)
    }

    pub fn page_mut(&mut self, id: &str) -> Option<&mut MenuPage> {
        self.pages.iter_mut().find(|p| p.id == id)
    }

    /// Pushes `page_id` onto the navigation stack if it exists.
    pub fn push_page(&mut self, page_id: &str) -> bool {
        if self.pages.iter().any(|p| p.id == page_id) {
            self.cancel_active_text_edit();
            self.page_stack.push(page_id.to_string());
            if let Some(p) = self.current_page_mut() {
                p.sync_scroll();
            }
            true
        } else {
            false
        }
    }

    /// Pops one page from the navigation stack; returns `false` if already at root.
    pub fn pop_page(&mut self) -> bool {
        self.cancel_active_text_edit();
        if self.page_stack.len() > 1 {
            self.page_stack.pop();
            true
        } else {
            false
        }
    }

    /// Opens a modal confirmation dialog on top of the menu.
    pub fn show_confirm(&mut self, dialog: ConfirmDialog) {
        self.cancel_active_text_edit();
        self.open = true;
        self.confirm_dialog = Some(dialog);
    }

    /// Replaces the Server Browser page rows while preserving the top `Refresh` action.
    pub fn set_servers(&mut self, servers: Vec<ServerEntry>) {
        if let Some(page) = self.page_mut("browser") {
            let mut items = Vec::with_capacity(servers.len() + 2);
            items.push(MenuItem::action("browser_refresh", "Refresh"));
            if servers.is_empty() {
                items.push(MenuItem::label("browser_empty", "No servers found", ""));
            } else {
                for (i, s) in servers.into_iter().enumerate() {
                    items.push(MenuItem::server_row(format!("server_{i}"), s));
                }
            }
            page.items = items;
            if !page
                .items
                .get(page.selected)
                .is_some_and(MenuItem::is_selectable)
            {
                page.select_first_selectable();
            } else {
                page.sync_scroll();
            }
        }
    }

    /// Updates whether the `Leave` item on the root page is enabled.
    pub fn set_connected(&mut self, connected: bool) {
        if let Some(root) = self.page_mut("root") {
            if let Some(leave) = root.items.iter_mut().find(|i| i.id == "leave") {
                leave.enabled = connected;
            }
            if !root
                .items
                .get(root.selected)
                .is_some_and(MenuItem::is_selectable)
            {
                root.select_first_selectable();
            }
        }
    }

    /// True when a [`TextInputField`] on the active page is currently capturing keystrokes.
    pub fn is_editing_text(&self) -> bool {
        if !self.open || self.confirm_dialog.is_some() {
            return false;
        }
        self.current_page()
            .and_then(MenuPage::selected_item)
            .is_some_and(|item| matches!(&item.kind, MenuItemKind::TextInput(f) if f.editing))
    }

    fn cancel_active_text_edit(&mut self) {
        for page in &mut self.pages {
            for item in &mut page.items {
                if let MenuItemKind::TextInput(field) = &mut item.kind
                    && field.editing
                {
                    field.cancel_edit();
                }
            }
        }
    }
}

/// Top-level retained UI state (HUD + Menu + change generation counter).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UiState {
    pub hud: Hud,
    pub hud_visible: bool,
    pub menu: Menu,
    generation: u64,
}

impl Default for UiState {
    fn default() -> Self {
        Self::new()
    }
}

impl UiState {
    pub fn new() -> Self {
        Self {
            hud: Hud::default(),
            hud_visible: true,
            menu: Menu::mp_default(false),
            generation: 1,
        }
    }

    /// Monotonic generation bumped whenever visible UI content changes.
    #[inline]
    pub fn generation(&self) -> u64 {
        self.generation
    }

    #[inline]
    pub fn mark_dirty(&mut self) {
        self.generation = self.generation.wrapping_add(1).max(1);
    }

    /// True if anything at all (HUD text or open menu) should be drawn this frame.
    #[inline]
    pub fn is_visible(&self) -> bool {
        (self.hud_visible && !self.hud.is_empty()) || self.menu.is_open()
    }

    /// True when full keyboard capture is needed (active text-input field).
    #[inline]
    pub fn is_typing_text(&self) -> bool {
        self.menu.is_editing_text()
    }

    /// Replaces HUD strings and bumps generation only if the text actually changed.
    pub fn set_hud(&mut self, hud: Hud) -> bool {
        if self.hud != hud {
            self.hud = hud;
            self.mark_dirty();
            true
        } else {
            false
        }
    }

    /// Shows or hides the corner HUD, bumping generation only on change.
    pub fn set_hud_visible(&mut self, visible: bool) -> bool {
        if self.hud_visible != visible {
            self.hud_visible = visible;
            self.mark_dirty();
            true
        } else {
            false
        }
    }

    /// Clears HUD text (e.g. on disconnect).
    pub fn clear_hud(&mut self) -> bool {
        self.set_hud(Hud::default())
    }

    /// Updates menu on-screen placement, bumping generation on change.
    pub fn set_menu_placement(&mut self, placement: MenuPlacement) -> bool {
        if self.menu.placement != placement {
            self.menu.placement = placement;
            self.mark_dirty();
            true
        } else {
            false
        }
    }

    /// Mutates the menu and bumps generation if anything changed.
    pub fn with_menu_mut<R>(&mut self, f: impl FnOnce(&mut Menu) -> R) -> R {
        let before = self.menu.clone();
        let out = f(&mut self.menu);
        if self.menu != before {
            self.mark_dirty();
        }
        out
    }
}

#[cfg(test)]
mod ping_tests {
    #[test]
    fn ping_maps_to_bars() {
        assert_eq!(super::ping_bars(20), 4);
        assert_eq!(super::ping_bars(90), 3);
        assert_eq!(super::ping_bars(150), 2);
        assert_eq!(super::ping_bars(900), 1);
    }

    #[test]
    fn chat_names_keep_their_color() {
        use crate::layout::chat_name_color;
        assert_eq!(chat_name_color("Sam"), chat_name_color("Sam"));
        assert_ne!(chat_name_color("PvP"), chat_name_color("Sam"));
    }
}

#[cfg(test)]
mod tile_tests {
    use super::*;

    #[test]
    fn tile_grid_moves_by_card_and_by_row_without_wrapping() {
        let items = (0..8).map(|i| MenuItem::action(format!("t{i}"), "x")).collect();
        let mut p = MenuPage::new("root", "Home", items).with_tiles();
        assert!(p.move_tile(1) && p.selected == 1);
        assert!(p.move_tile(TILE_COLS as isize) && p.selected == 1 + TILE_COLS);
        assert!(p.move_tile(TILE_COLS as isize) && p.selected == 7, "a short last row: down lands on the last card");
        assert!(!p.move_tile(TILE_COLS as isize) && p.selected == 7);
        assert!(!p.move_tile(1), "no wrap past the end");
        p.selected = 0;
        assert!(!p.move_tile(-1) && !p.move_tile(-(TILE_COLS as isize)));
    }
}

#[cfg(test)]
mod notice_tests {
    use super::*;

    fn notice() -> ServerNotice {
        ServerNotice::starting("Server update", "New build", 10_000, 120)
    }

    #[test]
    fn phases_follow_the_clock_and_the_notice_dismisses_itself() {
        let n = notice();
        assert_eq!(n.ends_at_ms, 130_000);
        assert_eq!(n.phase(10_000), Some(NoticePhase::Countdown));
        assert_eq!(n.phase(129_999), Some(NoticePhase::Countdown));
        assert_eq!(n.phase(130_000), Some(NoticePhase::Restarting));
        assert_eq!(n.phase(130_000 + NOTICE_RESTARTING_MS - 1), Some(NoticePhase::Restarting));
        assert_eq!(n.phase(130_000 + NOTICE_RESTARTING_MS), Some(NoticePhase::Reconnecting));
        let gone = 130_000 + NOTICE_RESTARTING_MS + NOTICE_RECONNECTING_MS;
        assert_eq!(n.phase(gone - 1), Some(NoticePhase::Reconnecting));
        assert_eq!(n.phase(gone), None);
        assert!(n.view(gone).is_none());
        // A clock earlier than the start (another clock base) still counts down.
        assert_eq!(n.phase(0), Some(NoticePhase::Countdown));
    }

    #[test]
    fn seconds_round_up_and_the_bar_drains() {
        let n = notice();
        assert_eq!(n.secs_left(10_000), 120);
        assert_eq!(n.secs_left(10_001), 120, "119.999 s shows as 2:00");
        assert_eq!(n.secs_left(70_000), 60);
        assert_eq!(n.secs_left(129_001), 1);
        assert_eq!(n.secs_left(130_000), 0);
        assert_eq!(n.secs_left(999_999), 0);
        assert!((n.progress_left(10_000) - 1.0).abs() < 1e-6);
        assert!((n.progress_left(70_000) - 0.5).abs() < 1e-6);
        assert_eq!(n.progress_left(130_000), 0.0);
        assert_eq!(n.progress_left(0), 1.0, "clamped before the start");
        let zero = ServerNotice::starting("t", "r", 5, 0);
        assert_eq!(zero.progress_left(5), 0.0);
        assert_eq!(zero.phase(5), Some(NoticePhase::Restarting));
    }

    #[test]
    fn view_carries_slide_permille_and_time_after() {
        let n = notice();
        let v = n.view(10_000).unwrap();
        assert_eq!((v.slide, v.left_permille, v.secs_left), (255, 1000, 120));
        assert!(n.view(10_000 + NOTICE_SLIDE_MS / 2).unwrap().slide < 255);
        let v = n.view(70_000).unwrap();
        assert_eq!((v.slide, v.left_permille, v.phase), (0, 500, NoticePhase::Countdown));
        let v = n.view(137_500).unwrap();
        assert_eq!((v.phase, v.secs_after, v.secs_left, v.left_permille), (NoticePhase::Reconnecting, 7, 0, 0));
        assert_eq!(v.title, "Server update");
    }

    #[test]
    fn hud_takes_and_clears_the_notice() {
        let n = notice();
        let mut hud = Hud::new("", "");
        assert!(hud.is_empty());
        hud.set_server_notice(Some(&n), 20_000);
        assert!(!hud.is_empty() && hud.notice.is_some());
        hud.set_server_notice(Some(&n), 999_999);
        assert!(hud.notice.is_none(), "dismissed once reconnecting is over");
        assert!(Hud::new("", "").with_server_notice(None, 0).notice.is_none());
    }

    #[test]
    fn countdown_digits() {
        assert_eq!(format_countdown(0), "0:00");
        assert_eq!(format_countdown(9), "0:09");
        assert_eq!(format_countdown(125), "2:05");
        assert_eq!(format_countdown(3725), "1:02:05");
    }
}

#[cfg(test)]
mod money_tests {
    #[test]
    fn money_has_thousands_commas_and_a_sign() {
        assert_eq!(super::money_text(0), "$0");
        assert_eq!(super::money_text(999), "$999");
        assert_eq!(super::money_text(1234567), "$1,234,567");
        assert_eq!(super::money_text(-20), "-$20");
        assert_eq!(super::money_text(i64::MIN), "-$9,223,372,036,854,775,808");
    }
}
