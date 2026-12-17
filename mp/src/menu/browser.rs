//! Server Browser (0.20.0): two panes. The list on the left (one scrolling list, every server)
//! with a compatibility badge and a real ping; on the right everything the list knows about the
//! selected server, or the news. Sort and Filters sit in a toolbar. Enter joins (a locked server
//! asks for its password first), Right copies the link or address. Server icons are not drawn:
//! the mod has no image decoder (`docs/CONTENT-PACKS.md`), so each card shows the name's initial.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use super::*;
use crate::master::{ListedServer, ServerEntry as ListEntry, ServerListing};
use crate::net::probe::{self, Answer, Ping};
use vicelink_mp_proto::{InfoResponse, PROTO_VERSION, ServerStatus, caps, listing};
use vicelink_mp_ui::ServerDetails;

/// How a server fits this game, worst first in [`Compat::level`] order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    #[default]
    Green,
    Yellow,
    Red,
}

/// The badge on a card and the reason on the server page.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Compat {
    pub level: Level,
    /// Short chip text on the card.
    pub badge: String,
    /// The whole reason (server page).
    pub reason: String,
    /// Join is offered (a locked or account server is red but can still be tried).
    pub can_join: bool,
}

/// Where a row came from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Origin {
    /// The server list.
    #[default]
    Listed,
    /// A favourite or recent server the list does not show: asked directly.
    Saved,
    /// Answered the broadcast on the local network and is not on the list.
    Lan,
}

/// One sanitized Server Browser row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrowserRow {
    pub name: String,
    pub host_name: String,
    pub players: u16,
    pub max_players: u16,
    pub mp_version: String,
    pub address: String,
    pub uses_tunnel: bool,
    pub region: String,
    pub is_full: bool,
    /// Red because of the version (the card's version chip turns red).
    pub version_mismatch: bool,
    pub label: String,
    /// The server's key as the list shows it (0.20.0); joining this row expects exactly this key.
    pub server_key: Option<[u8; 32]>,
    pub description: String,
    pub tags: Vec<String>,
    pub uptime_s: Option<u64>,
    pub mods_count: usize,
    pub website: String,
    pub password: bool,
    pub requires_account: bool,
    pub coop: bool,
    pub compat: Compat,
    /// `None` while it is being measured.
    pub ping: Option<Ping>,
    /// [`sanitize_server_address`] of `address`: what favourites and recent servers are kept as.
    pub key: String,
    /// What the row was built from, updated by the server's own answer.
    pub src: ListedServer,
    pub origin: Origin,
    /// Answered on the local network.
    pub lan: bool,
    /// Answered a query this game run (a saved row shows in All only then).
    pub answered: bool,
    /// The server's own status answer (names already cleaned).
    pub live: Option<ServerStatus>,
    /// Most players today, from the list.
    pub peak_today: Option<u16>,
    /// Starred, and among the recent servers (from `mp.ini`, set on each draw).
    pub favourite: bool,
    pub recent: bool,
}

/// Features a player notices, by capability bit. Bits a host turns on or off (shared people,
/// co-op, pose sync) are left out: missing, they say nothing about the server's version.
const FEATURES: [(u32, &str); 16] = [
    (caps::TRAFFIC_REGISTRY, "shared traffic"),
    (caps::AIRCRAFT_SYNC, "aircraft"),
    (caps::VEHICLE_RADIO, "car radio"),
    (caps::CHAT, "chat"),
    (caps::WORLD_SYNC, "shared time and weather"),
    (caps::PED_LOOKS, "outfits"),
    (caps::VEHICLE_LOOKS, "car looks"),
    (caps::PVP, "player damage"),
    (caps::HEALTH, "health bars"),
    (caps::FRIENDS, "friend codes"),
    (caps::SERVER_EXTRAS, "chat commands"),
    (caps::VOICE, "voice"),
    (caps::DUEL, "duels"),
    (caps::ECONOMY, "money and weapons"),
    (caps::ECONOMY_KEYS, "weapon attachments"),
    (caps::SERVER_GATE, "rules and accounts"),
];

/// `"0.19.1"` (or `"v1.2"`, `"0.20.0-beta"`) as numbers; `None` when it isn't one.
fn version(s: &str) -> Option<[u32; 3]> {
    let mut out = [0; 3];
    let mut parts = s.trim().trim_start_matches(['v', 'V']).split('.');
    for (i, slot) in out.iter_mut().enumerate() {
        let Some(p) = parts.next() else { return (i > 0).then_some(out) };
        let digits: String = p.chars().take_while(char::is_ascii_digit).collect();
        *slot = digits.parse().ok()?;
    }
    Some(out)
}

/// What works on this server for this game: version first, then what keeps a player out (ban
/// remembered this run, full, account, password), then what joins with limits.
pub fn compat(s: &ListedServer, banned: Option<&str>) -> Compat {
    let (e, l) = (&s.entry, &s.listing);
    let theirs = sanitize_display_text(&e.mp_version, 16);
    let (ours_v, theirs_v) = (version(MP_VERSION), version(&theirs));
    let red = |badge: &str, reason: String, can_join: bool| Compat { level: Level::Red, badge: badge.into(), reason, can_join };
    let yellow = |badge: &str, reason: String| Compat { level: Level::Yellow, badge: badge.into(), reason, can_join: true };

    // A server refuses another protocol, and another major version (`mp_version_compatible`).
    let other_major = matches!((ours_v, theirs_v), (Some(a), Some(b)) if a[0] != b[0]);
    if e.proto_version != u32::from(PROTO_VERSION) || other_major {
        let ours_older = if e.proto_version != u32::from(PROTO_VERSION) {
            u32::from(PROTO_VERSION) < e.proto_version
        } else {
            ours_v < theirs_v
        };
        let reason = if ours_older {
            format!("Your version is older (server has v{theirs}): update Vice Link")
        } else {
            format!("Your version is newer (server has v{theirs}): the server has to update")
        };
        return red("Other version", reason, false);
    }
    if let Some(b) = banned {
        return red("Banned", format!("{b} (what this server said when you tried)"), false);
    }
    if e.max_players == 0 || e.players >= e.max_players {
        return red("Full", format!("Server is full ({}/{})", e.players, e.max_players), false);
    }
    if l.requires_account || l.password {
        let mut needs = Vec::new();
        if l.requires_account {
            needs.push("an account on this server (some only take names their staff approved)");
        }
        if l.password {
            needs.push("the server's password");
        }
        let badge = if l.requires_account { "Account" } else { "Password" };
        return red(badge, format!("Needs {}", needs.join(" and ")), true);
    }

    let missing: Vec<&str> = l.caps.map_or_else(Vec::new, |c| FEATURES.iter().filter(|(bit, _)| c & bit == 0).map(|(_, n)| *n).collect());
    let list = match missing.len() {
        0..=3 => missing.join(", "),
        n => format!("{} and {} more", missing[..3].join(", "), n - 3),
    };
    let newer_or_older = match (ours_v, theirs_v) {
        (Some(a), Some(b)) => a.cmp(&b),
        _ if theirs == MP_VERSION || theirs.is_empty() => std::cmp::Ordering::Equal,
        // Not a version we can read: call it older (it can't be a release of ours).
        _ => std::cmp::Ordering::Greater,
    };
    match newer_or_older {
        std::cmp::Ordering::Greater if !missing.is_empty() => yellow("Older server", format!("Server is older (v{theirs}): {list} do not work")),
        std::cmp::Ordering::Greater if l.caps.is_none() => yellow("Older server", format!("Server is older (v{theirs}): newer features may not work")),
        std::cmp::Ordering::Less => yellow("Newer server", format!("Server is newer (v{theirs}): update Vice Link to get everything")),
        _ if !missing.is_empty() => yellow("Limited", format!("Not on this server: {list}")),
        _ => Compat { level: Level::Green, badge: "Compatible".into(), reason: "Compatible".into(), can_join: true },
    }
}

/// Sanitizes untrusted server metadata from the list and formats one row. `banned`: what the
/// server said when it refused us this game run.
pub fn format_browser_row(s: &ListedServer, banned: Option<&str>) -> BrowserRow {
    let (entry, l) = (&s.entry, &s.listing);
    let mut name = sanitize_display_text(&entry.name, crate::master::MAX_SERVER_NAME_CHARS);
    if name.is_empty() {
        name = "Unnamed".to_owned();
    }
    let host_name = sanitize_display_text(&entry.host_name, MAX_DISPLAY_CHARS);
    let mp_version = sanitize_display_text(&entry.mp_version, MAX_DISPLAY_CHARS);
    let region = entry.region.as_deref().map(|r| sanitize_display_text(r, 16)).unwrap_or_default();
    let is_full = entry.max_players == 0 || entry.players >= entry.max_players;
    let compat = compat(s, banned);
    let version_mismatch = compat.badge == "Other version";

    let mut label = if host_name.is_empty() {
        format!("{name}   {}/{}", entry.players, entry.max_players)
    } else {
        format!("{name}   {}/{}   {host_name}", entry.players, entry.max_players)
    };
    if entry.coop {
        label.push_str("   Co-op");
    }
    if is_full {
        label.push_str(" (full)");
    }
    if !mp_version.is_empty() && mp_version != MP_VERSION {
        let ver = mp_version.trim_start_matches(['v', 'V']);
        label.push_str(&format!(" (v{ver})"));
    }

    // Only the list's own tags, at most five (anything else is not shown).
    let tags = l
        .tags
        .iter()
        .map(|t| t.trim().to_ascii_lowercase())
        .filter(|t| listing::TAGS.contains(&t.as_str()))
        .take(listing::MAX_TAGS)
        .collect();
    BrowserRow {
        name,
        host_name,
        players: entry.players,
        max_players: entry.max_players,
        mp_version,
        address: entry.address.clone(),
        uses_tunnel: entry.uses_tunnel,
        region,
        is_full,
        version_mismatch,
        label,
        server_key: entry.server_key.as_deref().and_then(vicelink_mp_proto::secure::from_hex32),
        description: l.description.as_deref().map(|d| sanitize_display_text(d, listing::MAX_DESCRIPTION_CHARS)).unwrap_or_default(),
        tags,
        uptime_s: l.uptime_s,
        mods_count: l.mods_count.min(listing::MAX_MODS),
        website: l.website.as_deref().map(|w| sanitize_display_text(w, listing::MAX_URL_LEN)).unwrap_or_default(),
        password: l.password,
        requires_account: l.requires_account,
        coop: entry.coop,
        compat,
        ping: None,
        key: sanitize_server_address(&entry.address),
        src: s.clone(),
        origin: Origin::Listed,
        lan: false,
        answered: false,
        live: None,
        peak_today: l.peak_today,
        favourite: false,
        recent: false,
    }
}

/// A server known only from its own answer (LAN, or a saved server the list doesn't show).
fn listed_from_answer(address: &str, r: &InfoResponse) -> ListedServer {
    let st = r.status.clone().unwrap_or_default();
    ListedServer {
        entry: ListEntry {
            name: r.server_name.clone(),
            host_name: r.host_name.clone(),
            players: u16::from(r.players),
            max_players: u16::from(r.max_players),
            mp_version: r.mp_version.clone(),
            // It decoded, so it speaks our wire version.
            proto_version: u32::from(PROTO_VERSION),
            address: address.to_owned(),
            uses_tunnel: address.contains("://"),
            coop: st.coop,
            ..Default::default()
        },
        listing: ServerListing {
            password: st.password,
            uptime_s: r.status.as_ref().map(|s| u64::from(s.uptime_s)),
            // Unknown: the answer says nothing about features.
            caps: None,
            ..Default::default()
        },
    }
}

/// A favourite or recent server the list does not show, before it answers.
fn saved_row(address: &str) -> BrowserRow {
    let src = ListedServer { entry: ListEntry { name: address.to_owned(), address: address.to_owned(), uses_tunnel: address.contains("://"), proto_version: u32::from(PROTO_VERSION), ..Default::default() }, ..Default::default() };
    let mut row = format_browser_row(&src, None);
    row.origin = Origin::Saved;
    row.is_full = false;
    row.label = row.name.clone();
    row.compat = no_answer();
    row
}

fn no_answer() -> Compat {
    Compat { level: Level::Red, badge: "No answer".into(), reason: "Not on the list and not answering (it may be off). Enter still tries to join.".into(), can_join: true }
}

/// The server's own answer, cleaned (names are untrusted text).
fn clean_status(st: &ServerStatus) -> ServerStatus {
    let player_names = st
        .player_names
        .iter()
        .map(|n| sanitize_display_text(n, vicelink_mp_proto::MAX_NAME_BYTES))
        .filter(|n| !n.is_empty())
        .take(vicelink_mp_proto::MAX_STATUS_NAMES)
        .collect();
    ServerStatus { player_names, ..st.clone() }
}

/// `"3 d 4 h"`, `"5 h 12 min"`, `"8 min"`.
pub fn uptime_text(s: u64) -> String {
    let (d, h, m) = (s / 86_400, s % 86_400 / 3600, s % 3600 / 60);
    if d > 0 {
        format!("{d} d {h} h")
    } else if h > 0 {
        format!("{h} h {m} min")
    } else {
        format!("{} min", m.max(1))
    }
}

pub fn ping_text(p: Option<&Ping>, tunnel: bool) -> String {
    match p {
        None => "measuring...".into(),
        Some(Ping::Ms(ms)) => format!("{ms} ms"),
        Some(Ping::NotAvailable(why)) if tunnel => format!("n/a (tunnel: {why})"),
        Some(Ping::NotAvailable(why)) => format!("n/a ({why})"),
    }
}

/// Toolbar sort; servers without a measured ping go last in either ping order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Sort {
    #[default]
    BestPing,
    WorstPing,
    MostPlayers,
    FewestPlayers,
}

const SORTS: [Sort; 4] = [Sort::BestPing, Sort::WorstPing, Sort::MostPlayers, Sort::FewestPlayers];
const SORT_NAMES: [&str; 4] = ["Best ping", "Worst ping", "Most players", "Fewest players"];

/// Which servers the list shows (the chips under the toolbar).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum View {
    #[default]
    All,
    Favourites,
    Recent,
    /// Answered on the local network (LAN or VPN).
    Lan,
}

const VIEWS: [View; 4] = [View::All, View::Favourites, View::Recent, View::Lan];
const VIEW_NAMES: [&str; 4] = ["All", "Favourites", "Recent", "On my network"];

/// The "Under 80 ms" chip.
pub const FAST_PING_MS: u32 = 80;
/// Quick Join never picks a server slower than this.
pub const QUICK_MAX_PING_MS: u32 = 150;
/// The list is fetched again this often while the browser is open.
pub const AUTO_REFRESH: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Filters {
    /// Part of a name, a player's name or a tag, any case; empty = all.
    pub search: String,
    pub sort: Sort,
    pub view: View,
    /// Quick chips (combinable).
    pub has_space: bool,
    pub my_version: bool,
    pub no_password: bool,
    pub fast: bool,
    pub hide_empty: bool,
    /// Hide red rows.
    pub compatible_only: bool,
    /// One of [`listing::TAGS`]; empty = any.
    pub tag: String,
}

/// The row belongs in `view` (before search and the other filters).
fn in_view(r: &BrowserRow, view: View) -> bool {
    match view {
        // A saved server that never answered shows only under Favourites / Recent.
        View::All => r.origin != Origin::Saved || r.answered,
        View::Favourites => r.favourite,
        View::Recent => r.recent,
        View::Lan => r.lan,
    }
}

fn ping_ms(r: &BrowserRow) -> Option<u32> {
    match r.ping {
        Some(Ping::Ms(ms)) => Some(ms),
        _ => None,
    }
}

fn same_version(r: &BrowserRow) -> bool {
    version(&r.mp_version).is_some() && version(&r.mp_version) == version(MP_VERSION)
}

/// Rows left by `f`, in its order (indices into `rows`). Rows without a ping sort last.
pub fn visible(rows: &[BrowserRow], f: &Filters) -> Vec<usize> {
    let q = f.search.trim().to_lowercase();
    let matches = |r: &BrowserRow| {
        q.is_empty()
            || r.name.to_lowercase().contains(&q)
            || r.tags.iter().any(|t| t.contains(&q))
            || r.live.as_ref().is_some_and(|st| st.player_names.iter().any(|n| n.to_lowercase().contains(&q)))
    };
    let mut v: Vec<usize> = (0..rows.len())
        .filter(|&i| {
            let r = &rows[i];
            in_view(r, f.view)
                && matches(r)
                && !(f.has_space && r.is_full)
                && !(f.my_version && !same_version(r))
                && !(f.no_password && (r.password || r.requires_account))
                && !(f.fast && !ping_ms(r).is_some_and(|ms| ms < FAST_PING_MS))
                && !(f.hide_empty && r.players == 0)
                && !(f.compatible_only && r.compat.level == Level::Red)
                && (f.tag.is_empty() || r.tags.contains(&f.tag))
        })
        .collect();
    let ms = |i: usize| ping_ms(&rows[i]);
    // Stable sorts: equal rows keep the list's order (friends first).
    match f.sort {
        Sort::BestPing => v.sort_by_key(|&i| (ms(i).is_none(), ms(i))),
        Sort::WorstPing => v.sort_by_key(|&i| (ms(i).is_none(), std::cmp::Reverse(ms(i)))),
        Sort::MostPlayers => v.sort_by_key(|&i| std::cmp::Reverse(rows[i].players)),
        Sort::FewestPlayers => v.sort_by_key(|&i| rows[i].players),
    }
    v
}

/// The best server to just join: our version, room, no password or account, a measured ping up
/// to [`QUICK_MAX_PING_MS`]; then the nearest in 25 ms bands, the fuller first within a band.
/// Returns its index and why (`"45 ms, 6 of 16, same version"`).
pub fn quick_join(rows: &[BrowserRow]) -> Option<(usize, String)> {
    let (i, ms) = rows
        .iter()
        .enumerate()
        .filter_map(|(i, r)| {
            let ms = ping_ms(r).filter(|&ms| ms <= QUICK_MAX_PING_MS)?;
            let ok = r.compat.can_join
                && r.compat.level != Level::Red
                && same_version(r)
                && !r.is_full
                && !r.password
                && !r.requires_account
                && (r.origin != Origin::Saved || r.answered);
            ok.then_some((i, ms))
        })
        .min_by_key(|&(i, ms)| (ms / 25, std::cmp::Reverse(rows[i].players), ms))?;
    let r = &rows[i];
    Some((i, format!("{ms} ms, {} of {}, same version", r.players, r.max_players)))
}

/// `"just now"`, `"12 s ago"`, `"3 min ago"`.
pub fn ago_text(d: Duration) -> String {
    match d.as_secs() {
        0..=4 => "just now".into(),
        s @ 5..=59 => format!("{s} s ago"),
        s => format!("{} min ago", s / 60),
    }
}

/// `"Co-op Story"`, `"Shared people"`, `"Players only"`, or empty when nothing says.
fn world_text(r: &BrowserRow) -> &'static str {
    match (&r.live, r.src.listing.caps) {
        _ if r.coop => "Co-op Story",
        (Some(st), _) if st.shared_people => "Shared people",
        (Some(_), _) => "Players only",
        (None, Some(c)) if c & caps::NPC_SYNC != 0 => "Shared people",
        (None, Some(_)) => "Players only",
        (None, None) => "",
    }
}

/// Everything the Server Browser pages keep.
#[derive(Default)]
pub(super) struct BrowserState {
    /// Listed rows first, then saved ones, then LAN-only ones (ping rounds index the first two).
    pub(super) rows: Vec<BrowserRow>,
    pub(super) loading: bool,
    /// A list came back at least once.
    fetched: bool,
    pub(super) error: Option<String>,
    filters: Filters,
    /// Row being joined (or whose password is being asked for).
    open: Option<usize>,
    /// A page above the list is open: coming back must not fetch the list again.
    sub_page: bool,
    /// Ping round of the current list; answers for an older list are dropped.
    ping_round: u32,
    ping_targets: Option<Vec<(usize, String)>>,
    /// "Banned ..." refusals this game run, by address (never saved).
    banned: Vec<(String, String)>,
    /// Last address joined from the list.
    joined: Option<String>,
    /// Password typed on the server page for this address (memory only, never saved).
    password: Option<(String, String)>,
    /// When the news was last asked for (at most once a minute).
    news_at: Option<Instant>,
    /// The news item whose picture is being fetched or uploaded, and the feed it belongs to.
    news_image_item: Option<(u32, usize)>,
    news_seq: u32,
    /// When a list last came back, and when one was last asked for (auto refresh).
    updated_at: Option<Instant>,
    asked_at: Option<Instant>,
    /// The status line as last drawn ("updated 5 s ago" is redrawn when it changes), and whether
    /// a note (Copied, why a join didn't start) replaced it until the next redraw.
    status_drawn: String,
    noted: bool,
    /// Lowest and highest ping seen per server this game run.
    ping_seen: HashMap<String, (u32, u32)>,
    /// The last broadcast's answers, merged into every list.
    lan: Vec<(String, Ping, InfoResponse)>,
    /// A broadcast is wanted (once per refresh).
    lan_wanted: bool,
    /// The server Quick Join offered (its key), waiting for the confirm.
    quick: Option<String>,
    /// In a session: the server picked to switch to (its key), waiting for the confirm.
    switch: Option<String>,
    /// Server logos fetched this game run (0.24.0), the logo sheet the renderer has drawn, and
    /// the clock moving logos play by.
    logos: crate::server_logos::ServerLogos,
    logos_uploaded: u32,
    logo_epoch: Option<Instant>,
}

/// The news is asked for at most this often (opening the list or Refresh).
pub const NEWS_EVERY: Duration = Duration::from_secs(60);

/// The Quick Join confirm dialog.
const QUICK_JOIN_ID: &str = "browser_quick_join";

/// In a session: "Leave this server and join that one?".
const SWITCH_ID: &str = "browser_switch";

/// The Filters page and the password prompt of a locked server.
pub(super) fn browser_pages() -> Vec<MenuPage> {
    let tags = std::iter::once("Any".to_owned()).chain(listing::TAGS.iter().map(|t| (*t).to_owned())).collect();
    vec![
        MenuPage::new(
            "browser_filters",
            "Filters",
            vec![
                MenuItem::text_input("bf_search", "Search", TextInputField::new("A server, a player or a tag", 32)),
                MenuItem::choice("bf_tag", "Tag", tags, 0),
                MenuItem::toggle("bf_hide_empty", "Hide Empty", false),
                MenuItem::toggle("bf_compatible", "Joinable Only", false).with_detail("Hides red servers"),
            ],
        )
        .with_wide(true),
        MenuPage::new("browser_server", "Password", vec![MenuItem::label("bs_none", "", "")]).with_wide(true),
    ]
}

/// Friends' servers are marked with "*" (matched by host name: listings carry no ids).
fn mark_friend(row: &mut BrowserRow) {
    if crate::friends::is_friend_name(&row.host_name) && !row.label.starts_with("* ") {
        row.label.insert_str(0, "* ");
    }
}

impl BrowserState {
    /// Re-forms row `i` from its source (after the server's own answer), keeping what was measured.
    fn reform(&mut self, i: usize) {
        let Some(old) = self.rows.get(i) else { return };
        let ban = self.banned.iter().find(|(a, _)| *a == old.address).map(|(_, r)| r.as_str());
        let mut row = format_browser_row(&old.src, ban);
        (row.ping, row.origin, row.lan, row.answered, row.live, row.favourite, row.recent) =
            (old.ping.clone(), old.origin, old.lan, old.answered, old.live.clone(), old.favourite, old.recent);
        if row.origin != Origin::Listed && !row.answered {
            row = BrowserRow { ping: row.ping, origin: row.origin, lan: row.lan, favourite: row.favourite, recent: row.recent, ..saved_row(&row.address) };
        }
        mark_friend(&mut row);
        self.rows[i] = row;
    }

    /// The server's own answer for row `i`: fresher players, rules and names.
    fn apply_answer(&mut self, i: usize, r: &InfoResponse) {
        let Some(row) = self.rows.get_mut(i) else { return };
        row.answered = true;
        if row.origin == Origin::Listed {
            let src = &mut row.src;
            src.entry.players = u16::from(r.players);
            src.entry.max_players = u16::from(r.max_players);
            if let Some(st) = &r.status {
                src.listing.password = st.password;
                src.listing.uptime_s = Some(u64::from(st.uptime_s));
                src.entry.coop = st.coop;
            }
        } else {
            row.src = listed_from_answer(&row.address, r);
        }
        if let Some(st) = &r.status {
            row.live = Some(clean_status(st));
        }
        self.reform(i);
    }

    fn note_ping(&mut self, i: usize, ping: &Ping) {
        let (Some(row), Ping::Ms(ms)) = (self.rows.get(i), ping) else { return };
        let e = self.ping_seen.entry(row.key.clone()).or_insert((*ms, *ms));
        *e = (e.0.min(*ms), e.1.max(*ms));
    }

    /// The last broadcast's answers: listed or saved rows that answered get the LAN mark, the
    /// others are added at the end (after the ping targets, so a ping round stays valid).
    fn merge_lan(&mut self) {
        self.rows.retain(|r| r.origin != Origin::Lan);
        for r in &mut self.rows {
            r.lan = false;
        }
        for (key, ping, answer) in self.lan.clone() {
            let i = match self.rows.iter().position(|r| r.key == key) {
                Some(i) => i,
                None => {
                    let mut row = format_browser_row(&listed_from_answer(&key, &answer), None);
                    row.origin = Origin::Lan;
                    self.rows.push(row);
                    self.rows.len() - 1
                }
            };
            self.rows[i].lan = true;
            if self.rows[i].ping.is_none() || self.rows[i].origin == Origin::Lan {
                self.rows[i].ping = Some(ping.clone());
            }
            self.note_ping(i, &ping);
            self.apply_answer(i, &answer);
        }
    }

    /// Servers that answer or are listed, and the players on them: `(servers, players)`.
    fn totals(&self) -> (usize, usize) {
        self.rows.iter().filter(|r| in_view(r, View::All)).fold((0, 0), |(n, p), r| (n + 1, p + usize::from(r.players)))
    }
}

impl MpMenuController {
    /// The key of the server this session is on (`None` outside one): the address joined, or our
    /// own link while hosting (the tunnel link, or the address the list saw).
    pub(super) fn here_key(&self) -> Option<String> {
        if !self.session.is_connected() {
            return None;
        }
        let addr = if self.session.is_hosting { self.host.share_link.as_deref()? } else { self.config.last_server.as_str() };
        Some(sanitize_server_address(addr)).filter(|k| !k.is_empty())
    }

    /// What switching to `name` costs, for the confirm: the server we leave, and ours stopping.
    fn switch_text(&self, name: &str) -> String {
        let here = if self.session.server_name.is_empty() { "this server" } else { self.session.server_name.as_str() };
        let mut text = format!("Leave {here} and join {name}?");
        if self.session.is_hosting {
            text.push_str(" You are the host: your server stops and everyone on it is disconnected.");
        }
        text
    }

    /// Delivers the result of a background `/v1/servers` fetch to the Server Browser page. A
    /// failed fetch keeps the rows already shown (an auto refresh must not empty the list).
    pub fn apply_browser_result(&mut self, result: Result<Vec<ListedServer>, String>) {
        let keep = self.selected_browser_key();
        let saved: Vec<String> = self.config.favourite_servers.iter().chain(&self.config.recent_servers).cloned().collect();
        let b = &mut self.browser;
        b.loading = false;
        b.ping_targets = None;
        match result {
            Ok(entries) => {
                b.fetched = true;
                b.error = None;
                b.updated_at = Some(Instant::now());
                b.ping_round = b.ping_round.wrapping_add(1);
                let old: HashMap<String, BrowserRow> = b.rows.drain(..).map(|r| (r.key.clone(), r)).collect();
                let mut rows: Vec<BrowserRow> = entries
                    .iter()
                    .map(|e| {
                        let ban = b.banned.iter().find(|(a, _)| *a == e.entry.address).map(|(_, r)| r.as_str());
                        let mut row = format_browser_row(e, ban);
                        mark_friend(&mut row);
                        row
                    })
                    .collect();
                rows.sort_by_key(|r| !crate::friends::is_friend_name(&r.host_name));
                for row in rows.iter_mut().skip(probe::MAX_TARGETS) {
                    row.ping = Some(Ping::NotAvailable(format!("only the first {} servers are pinged", probe::MAX_TARGETS)));
                }
                // Favourites and recent servers the list doesn't show: asked directly.
                let listed = rows.len();
                for a in saved {
                    if !rows.iter().any(|r| r.key == a) {
                        rows.push(match old.get(&a) {
                            Some(o) if o.origin == Origin::Saved => o.clone(),
                            _ => saved_row(&a),
                        });
                    }
                }
                // What was measured stays until the new answers (no flicker on an auto refresh).
                for r in &mut rows {
                    if let Some(o) = old.get(&r.key) {
                        if r.ping.is_none() {
                            r.ping = o.ping.clone();
                        }
                        if r.origin == Origin::Listed {
                            r.live = o.live.clone();
                            r.answered = o.answered;
                        }
                    }
                }
                let targets = rows.iter().enumerate().filter(|(i, _)| *i < listed.min(probe::MAX_TARGETS) || *i >= listed);
                b.ping_targets = Some(targets.map(|(i, r)| (i, r.address.clone())).collect());
                b.rows = rows;
                b.merge_lan();
            }
            Err(reason) => {
                b.error = Some(sanitize_display_text(&reason, 96));
            }
        }
        b.open = None;
        self.sync_browser_page();
        self.select_browser_key(keep.as_deref());
        self.sync_home_pages(); // the server count chips
    }

    /// The broadcast's answers; `Err` (it could not be sent) drops the rows from the last one.
    pub fn apply_lan(&mut self, found: Result<Vec<(std::net::SocketAddr, Ping, InfoResponse)>, String>) {
        let keep = self.selected_browser_key();
        // Our own hosted server answers the broadcast too: that is the "You are here" row.
        let own = self.session.is_hosting.then(|| self.here_key()).flatten().filter(|k| self.browser.rows.iter().any(|r| r.key == *k));
        let port = self.config.server_port;
        self.browser.lan = found
            .unwrap_or_default()
            .into_iter()
            .map(|(a, p, r)| match &own {
                Some(k) if a.port() == port && probe::is_this_pc(a.ip()) => (k.clone(), p, r),
                _ => (sanitize_server_address(&a.to_string()), p, r),
            })
            .collect();
        let mut seen = std::collections::HashSet::new();
        self.browser.lan.retain(|x| seen.insert(x.0.clone()));
        self.browser.merge_lan();
        self.sync_browser_page();
        self.select_browser_key(keep.as_deref());
    }

    /// A broadcast on the local network is wanted (once per refresh).
    pub fn take_lan_scan(&mut self) -> bool {
        std::mem::take(&mut self.browser.lan_wanted)
    }

    /// `"6 servers"` for the Online cards, from the last list fetched (none before one or after an error).
    pub(super) fn server_count_chip(&self) -> Option<(String, u8)> {
        let b = &self.browser;
        let n = b.rows.iter().filter(|r| r.origin == Origin::Listed).count();
        (b.fetched && b.error.is_none()).then(|| (if n == 1 { "1 server".to_owned() } else { format!("{n} servers") }, 4))
    }

    /// The news panel: the fetched feed, or this version's built-in text with why the fetch
    /// failed. Returns the feed's number and the picture to fetch (first item that has one).
    pub fn apply_news(&mut self, result: Result<crate::news::Feed, String>) -> Option<(u32, String)> {
        self.browser.news_seq = self.browser.news_seq.wrapping_add(1);
        let seq = self.browser.news_seq;
        self.browser.news_image_item = None;
        let mut want = None;
        let feed = match result {
            Ok(feed) if !feed.items.is_empty() => {
                if let Some((i, id)) = feed.items.iter().enumerate().find_map(|(i, (_, id))| id.clone().map(|id| (i, id))) {
                    self.browser.news_image_item = Some((seq, i));
                    want = Some((seq, id));
                }
                vicelink_mp_ui::NewsFeed { installed: MP_VERSION.into(), latest: feed.latest, items: feed.items.into_iter().map(|(item, _)| item).collect(), error: String::new() }
            }
            Ok(feed) => vicelink_mp_ui::NewsFeed { installed: MP_VERSION.into(), latest: feed.latest, items: crate::news::builtin(), error: String::new() },
            Err(why) => vicelink_mp_ui::NewsFeed { installed: MP_VERSION.into(), latest: String::new(), items: crate::news::builtin(), error: sanitize_display_text(&why, 96) },
        };
        self.ui.with_menu_mut(|m| m.news = feed);
        want
    }

    /// The picture of feed `seq` is on the GPU: its item shows it.
    pub fn news_image_ready(&mut self, seq: u32) {
        let Some((s, i)) = self.browser.news_image_item else { return };
        if s != seq {
            return;
        }
        self.ui.with_menu_mut(|m| {
            if let Some(item) = m.news.items.get_mut(i) {
                item.image = Some(vicelink_mp_ui::icons::NEWS_IMAGE_KEY);
            }
        });
    }

    #[cfg(test)]
    pub(super) fn browser_news_asked_long_ago(&mut self) {
        self.browser.news_at = None;
    }

    #[cfg(test)]
    pub(super) fn browser_asked_long_ago(&mut self) {
        self.browser.asked_at = Instant::now().checked_sub(AUTO_REFRESH);
        self.browser.updated_at = Instant::now().checked_sub(Duration::from_secs(12));
    }

    /// Servers to ping for the list just shown, with its round (once per list).
    pub fn take_ping_targets(&mut self) -> Option<(u32, Vec<(usize, String)>)> {
        let t = self.browser.ping_targets.take()?;
        Some((self.browser.ping_round, t))
    }

    /// One probe's answer; an answer for an older list is dropped.
    pub fn apply_ping(&mut self, round: u32, row: usize, (ping, answer): Answer) {
        if round != self.browser.ping_round || row >= self.browser.rows.len() {
            return;
        }
        let keep = self.selected_browser_key();
        self.browser.note_ping(row, &ping);
        self.browser.rows[row].ping = Some(ping);
        if let Some(r) = answer {
            self.browser.apply_answer(row, &r);
        }
        self.sync_browser_page();
        self.select_browser_key(keep.as_deref());
    }

    /// Logos to fetch for the list on screen, `(server_id, icon_hash)` (marked asked).
    pub fn take_logo_fetches(&mut self) -> Vec<(String, String)> {
        if !self.ui.menu.is_open() || self.ui.menu.current_page_id() != "browser" {
            return Vec::new();
        }
        let listed = self.browser.rows.iter().filter_map(|r| Some((r.src.entry.server_id.as_str(), r.src.listing.icon_hash.as_deref()?)));
        self.browser.logos.to_fetch(listed)
    }

    /// A fetched logo, or why not (returned for the log).
    pub fn apply_logo(&mut self, hash: &str, result: Result<Vec<vicelink_icons::logo::Frame>, String>) -> Option<String> {
        self.browser.logos.apply(hash, result)
    }

    /// The logo sheet to hand to the renderer, when a logo was added.
    pub fn take_logo_sheet(&mut self) -> Option<(u32, Vec<u8>)> {
        self.browser.logos.take_sheet()
    }

    /// The logo sheet generation the renderer has drawn (logos show from then on).
    pub fn set_logos_uploaded(&mut self, generation: u32) {
        self.browser.logos_uploaded = generation;
    }

    /// The key to draw for `row`'s logo now.
    fn logo_key(&self, row: &BrowserRow, now: Instant) -> Option<u32> {
        let hash = row.src.listing.icon_hash.as_deref()?;
        let ms = self.browser.logo_epoch.map_or(0, |e| now.saturating_duration_since(e).as_millis() as u64);
        self.browser.logos.key_at(hash, ms, self.browser.logos_uploaded)
    }

    /// Moves the logos on the list to what they show now (a new frame, or newly drawn).
    fn refresh_logo_keys(&mut self, now: Instant) {
        self.browser.logo_epoch.get_or_insert(now);
        let Some(page) = self.ui.menu.page("browser") else { return };
        let changes: Vec<(usize, Option<u32>)> = page
            .items
            .iter()
            .enumerate()
            .filter_map(|(i, item)| {
                let vicelink_mp_ui::MenuItemKind::ServerRow(e) = &item.kind else { return None };
                let row = self.browser.rows.get(parse_browser_server_item_id(&item.id)?)?;
                let key = self.logo_key(row, now);
                (key != e.logo).then_some((i, key))
            })
            .collect();
        if changes.is_empty() {
            return;
        }
        self.ui.with_menu_mut(|m| {
            if let Some(page) = m.page_mut("browser") {
                for (i, key) in changes {
                    if let Some(vicelink_mp_ui::MenuItemKind::ServerRow(e)) = page.items.get_mut(i).map(|it| &mut it.kind) {
                        e.logo = key;
                    }
                }
            }
        });
    }

    /// Current formatted rows (all of them, in fetch order).
    pub fn browser_rows(&self) -> &[BrowserRow] {
        &self.browser.rows
    }

    /// The password for joining `address`: the one typed on its server page, else the Join page's.
    pub fn join_password_for(&self, address: &str) -> String {
        match &self.browser.password {
            Some((a, pw)) if a == address => pw.clone(),
            _ => self.config.join_password.clone(),
        }
    }

    /// A short note (Copy result, why a join did not start): in the toolbar and on the password page.
    pub fn set_browser_note(&mut self, msg: &str) {
        self.set_label_value("browser_server", "bs_note", msg);
        self.set_item_label("browser", "browser_status", msg);
        self.browser.noted = true;
    }

    /// Remembers a "Banned ..." refusal from a server joined from the list (this game run only).
    pub(super) fn note_refusal(&mut self, reason: &str) {
        if !reason.to_ascii_lowercase().contains("banned") {
            return;
        }
        // Only when the last join was that list row (a typed address changes `last_server`).
        let Some(addr) = self.browser.joined.clone().filter(|a| sanitize_server_address(a) == self.config.last_server) else { return };
        let reason = sanitize_display_text(reason, 96);
        self.browser.banned.retain(|(a, _)| *a != addr);
        self.browser.banned.push((addr.clone(), reason.clone()));
        if let Some(r) = self.browser.rows.iter_mut().find(|r| r.address == addr) {
            r.compat = Compat { level: Level::Red, badge: "Banned".into(), reason: format!("{reason} (what this server said when you tried)"), can_join: false };
        }
    }

    pub(super) fn begin_browser_refresh(&mut self, fx: &mut MenuSideEffects) {
        let now = Instant::now();
        if self.browser.news_at.is_none_or(|t| now.saturating_duration_since(t) >= NEWS_EVERY) {
            self.browser.news_at = Some(now);
            fx.refresh_news = true;
        }
        self.browser.loading = true;
        self.browser.asked_at = Some(now);
        self.browser.lan_wanted = true;
        self.browser.error = None;
        self.sync_browser_page();
        fx.refresh_browser = true;
    }

    /// Every frame: while the list is on screen, fetch it again every [`AUTO_REFRESH`] (never
    /// while one is on its way, a box is typed in or a dialog is open), and keep "updated ... ago"
    /// current.
    pub fn browser_tick(&mut self, now: Instant, fx: &mut MenuSideEffects) {
        if !self.ui.menu.is_open() || self.ui.menu.current_page_id() != "browser" || self.ui.menu.confirm_dialog.is_some() {
            return;
        }
        let b = &self.browser;
        if !b.loading && !self.ui.is_typing_text() && b.asked_at.is_some_and(|t| now.saturating_duration_since(t) >= AUTO_REFRESH) {
            self.begin_browser_refresh(fx);
            return;
        }
        // A note (Copied, why a join didn't start) stays until the next redraw for another reason.
        self.refresh_logo_keys(now);
        let shown = visible(&self.browser.rows, &self.browser.filters).len();
        let text = self.browser_status_text(shown, now);
        if text != self.browser.status_drawn && !self.browser.noted {
            self.set_item_label("browser", "browser_status", &text);
            self.browser.status_drawn = text;
        }
    }

    fn browser_status_text(&self, shown: usize, now: Instant) -> String {
        let b = &self.browser;
        let (servers, players) = b.totals();
        let s = |n: usize, one: &str, many: &str| if n == 1 { format!("1 {one}") } else { format!("{n} {many}") };
        let stats = format!("{} up \u{00B7} {} online", s(servers, "server", "servers"), s(players, "player", "players"));
        let when = b.updated_at.map(|t| ago_text(now.saturating_duration_since(t))).unwrap_or_default();
        if b.loading && !b.fetched {
            "Loading".to_owned()
        } else if let Some(ref reason) = b.error {
            format!("Couldn't reach the server list: {reason}")
        } else if b.loading {
            format!("{stats} \u{00B7} updating")
        } else if b.rows.is_empty() {
            format!("No public servers right now \u{00B7} updated {when}")
        } else if shown != b.rows.iter().filter(|r| in_view(r, View::All)).count() {
            format!("{shown} shown \u{00B7} {stats} \u{00B7} {when}")
        } else {
            format!("{stats} \u{00B7} updated {when}")
        }
    }

    /// The selected server's key, to keep it selected when the rows change under it.
    fn selected_browser_key(&self) -> Option<String> {
        let idx = self.ui.menu.page("browser").and_then(|p| p.selected_item()).and_then(|i| parse_browser_server_item_id(&i.id))?;
        self.browser.rows.get(idx).map(|r| r.key.clone())
    }

    fn select_browser_key(&mut self, key: Option<&str>) {
        let Some(idx) = key.and_then(|k| self.browser.rows.iter().position(|r| r.key == k)) else { return };
        let id = browser_server_item_id(idx);
        self.ui.with_menu_mut(|m| {
            if let Some(page) = m.page_mut("browser")
                && let Some(i) = page.items.iter().position(|it| it.id == id)
            {
                page.selected = i;
                page.sync_scroll();
            }
        });
    }

    pub(super) fn sync_browser_page(&mut self) {
        use vicelink_mp_ui::icons::ui;
        let (favs, recent) = (&self.config.favourite_servers, &self.config.recent_servers);
        for r in &mut self.browser.rows {
            r.favourite = favs.contains(&r.key);
            r.recent = recent.contains(&r.key);
        }
        let now = Instant::now();
        let f = &self.browser.filters;
        let shown = visible(&self.browser.rows, f);
        let sort = SORTS.iter().position(|&s| s == f.sort).unwrap_or(0);
        let view = VIEWS.iter().position(|&v| v == f.view).unwrap_or(0);
        let counts: Vec<String> = VIEWS
            .iter()
            .zip(VIEW_NAMES)
            .map(|(&v, name)| format!("{name} {}", self.browser.rows.iter().filter(|r| in_view(r, v)).count()))
            .collect();
        // The search box filters while typing (0.20.0 test); one being typed in is kept as is.
        let search = self
            .ui
            .menu
            .page("browser")
            .and_then(|p| p.items.iter().find(|i| i.id == "browser_search"))
            .filter(|i| matches!(&i.kind, vicelink_mp_ui::MenuItemKind::TextInput(f) if f.editing))
            .cloned()
            .unwrap_or_else(|| MenuItem::text_input("browser_search", format!("{}Search", ic(ui::MAP)), TextInputField::new("Server, player or tag", 32).with_value(&f.search)));
        let status = self.browser_status_text(shown.len(), now);
        let here = self.here_key();
        let mut items = vec![
            search,
            MenuItem::action("browser_refresh", format!("{}Refresh", ic(ui::PROGRESS))),
            MenuItem::choice("browser_sort", format!("{}Sort", ic(ui::ARROW)), SORT_NAMES.iter().map(|s| (*s).to_owned()).collect(), sort),
            MenuItem::submenu("browser_filters", format!("{}Filters", ic(ui::SETTINGS)), "browser_filters").with_detail(self.filter_summary()),
            MenuItem::action("browser_quick", format!("{}Quick Join", ic(ui::RACING))),
            MenuItem::choice("browser_view", "Show", counts, view),
            MenuItem::toggle("bq_space", "Has space", f.has_space),
            MenuItem::toggle("bq_version", "My version", f.my_version),
            MenuItem::toggle("bq_password", "No password", f.no_password),
            MenuItem::toggle("bq_ping", format!("Under {FAST_PING_MS} ms"), f.fast),
            MenuItem::label("browser_status", status.clone(), ""),
        ];
        for &idx in &shown {
            let row = &self.browser.rows[idx];
            let ping_ms = ping_ms(row).unwrap_or(0);
            let is_here = here.as_deref() == Some(row.key.as_str());
            let range = self.browser.ping_seen.get(&row.key).filter(|(lo, hi)| lo != hi).map(|(lo, hi)| format!("{lo}-{hi} ms seen")).unwrap_or_default();
            let details = ServerDetails {
                coop: row.coop,
                description: row.description.clone(),
                tags: row.tags.clone(),
                reason: if is_here { "You are playing on this server now".to_owned() } else { row.compat.reason.clone() },
                uptime: row.uptime_s.map(uptime_text).unwrap_or_default(),
                ping_note: if ping_ms == 0 { ping_text(row.ping.as_ref(), row.uses_tunnel) } else { String::new() },
                mods_count: u16::try_from(row.mods_count).unwrap_or(u16::MAX),
                website: row.website.clone(),
                password: row.password,
                requires_account: row.requires_account,
                cannot_join: !row.compat.can_join,
                favourite: row.favourite,
                lan: row.lan,
                player_names: row.live.as_ref().map(|st| st.player_names.clone()).unwrap_or_default(),
                peak_today: row.peak_today.map(|p| p.max(row.players)),
                pvp: row.live.as_ref().map(|st| st.pvp),
                world: world_text(row).to_owned(),
                ping_range: range,
            };
            let ui_entry = UiServerEntry::new(&row.name, &row.address, row.players, row.max_players, ping_ms)
                .with_host_name(&row.host_name)
                .with_region(&row.region)
                .with_uses_tunnel(row.uses_tunnel)
                .with_mp_version(&row.mp_version)
                .with_is_full(row.is_full)
                .with_version_mismatch(row.version_mismatch)
                .with_badge(if is_here { "You are here" } else { &row.compat.badge }, if is_here { Level::Green as u8 } else { row.compat.level as u8 })
                .with_details(details)
                .with_logo(self.logo_key(row, Instant::now()));
            items.push(MenuItem::server_row_with_label(browser_server_item_id(idx), &row.label, ui_entry));
        }
        self.browser.status_drawn = status;
        self.browser.noted = false;

        self.ui.with_menu_mut(|m| {
            if let Some(page) = m.page_mut("browser") {
                let prev_selected_id = page.selected_item().map(|i| i.id.clone());
                page.items = items;
                if let Some(prev_id) = prev_selected_id
                    && let Some(idx) = page.items.iter().position(|i| i.id == prev_id && i.is_selectable())
                {
                    page.selected = idx;
                } else {
                    page.select_first_selectable();
                }
                page.sync_scroll();
            }
        });
    }

    /// What the Filters button shows next to its name (empty: none).
    fn filter_summary(&self) -> String {
        let f = &self.browser.filters;
        let mut parts: Vec<String> = Vec::new();
        if !f.search.is_empty() {
            parts.push(format!("\"{}\"", f.search));
        }
        if !f.tag.is_empty() {
            parts.push(f.tag.clone());
        }
        for (on, name) in [(f.hide_empty, "Hide empty"), (f.compatible_only, "Joinable only")] {
            if on {
                parts.push(name.to_owned());
            }
        }
        parts.join(", ")
    }

    /// The password prompt for the open row.
    fn sync_password_page(&mut self) {
        let Some(row) = self.browser.open.and_then(|i| self.browser.rows.get(i)).cloned() else { return };
        let mut join = MenuItem::action("bs_join", "Join");
        if row.requires_account {
            join = join.with_detail("The server asks you to sign in after you join");
        }
        let items = vec![
            MenuItem::text_input("bs_pw", "Password", TextInputField::new("This server is locked", 64).masked()),
            join,
            MenuItem::label("bs_note", "", ""),
        ];
        self.ui.with_menu_mut(|m| {
            if let Some(page) = m.page_mut("browser_server") {
                page.title = row.name;
                page.items = items;
                page.selected = 0;
                page.sync_scroll();
            }
        });
    }

    /// Enter on a list row: join it, or ask for a locked server's password first. In a session
    /// the server we are on does nothing, and another one asks before leaving this one.
    fn enter_row(&mut self, idx: usize, fx: &mut MenuSideEffects) {
        let Some(row) = self.browser.rows.get(idx) else { return };
        if !row.compat.can_join {
            // The detail panel already says why; nothing to do.
            return;
        }
        if self.here_key().as_deref() == Some(row.key.as_str()) {
            self.set_browser_note("You are already on this server");
            return;
        }
        if self.session.is_connected() {
            let (key, text) = (row.key.clone(), self.switch_text(&row.name));
            self.browser.switch = Some(key);
            let dlg = ConfirmDialog::new(SWITCH_ID, "Switch Server", text).with_labels("Leave and Join", "Cancel");
            self.ui.with_menu_mut(|m| m.show_confirm(dlg));
            return;
        }
        self.open_row(idx, fx);
    }

    /// Joins row `idx`, or opens the password page of a locked one.
    fn open_row(&mut self, idx: usize, fx: &mut MenuSideEffects) {
        let Some(row) = self.browser.rows.get(idx) else { return };
        self.browser.open = Some(idx);
        if row.password {
            self.browser.sub_page = true;
            self.sync_password_page();
            self.ui.with_menu_mut(|m| {
                m.push_page("browser_server");
            });
        } else {
            self.join_open_row(fx);
        }
    }

    fn join_open_row(&mut self, fx: &mut MenuSideEffects) {
        let Some(row) = self.browser.open.and_then(|i| self.browser.rows.get(i)).cloned() else { return };
        if !row.compat.can_join || self.here_key().as_deref() == Some(row.key.as_str()) {
            return;
        }
        if row.password {
            let pw = crate::config::sanitize_password(&self.read_text_field("browser_server", "bs_pw").unwrap_or_default());
            if pw.is_empty() {
                self.set_browser_note("Type the server's password first");
                return;
            }
            // Under the address the Join action carries, so a rejoin after a restart finds it too.
            self.browser.password = Some((sanitize_server_address(&row.address), pw));
            self.set_text_field("browser_server", "bs_pw", "");
        }
        self.browser.joined = Some(row.address.clone());
        match self.request_join_address(&row.address, row.server_key, fx) {
            Ok(()) => {
                // Recent: the address only, never the password.
                self.config.note_recent(&row.address);
                fx.save_config = true;
                // Only closed: a join that fails opens again on this list, where the row says
                // why; a join that works lands on the main menu (`land_after_connect`).
                self.ui.with_menu_mut(Menu::close_menu);
                fx.menu_closed = true;
            }
            Err(err) => self.set_browser_note(&err),
        }
    }

    /// Stars or unstars the selected server (Left on a row, or a click on its star); saved in `mp.ini`.
    fn toggle_selected_favourite(&mut self, fx: &mut MenuSideEffects) {
        let Some(key) = self.selected_browser_key() else { return };
        let was = self.config.favourite_servers.contains(&key);
        if !self.config.toggle_favourite(&key) && !was {
            self.set_browser_note(&format!("At most {} favourites: unstar one first", crate::config::MAX_FAVOURITES));
            return;
        }
        fx.save_config = true;
        self.sync_browser_page();
        self.select_browser_key(Some(&key));
    }

    /// Left on a server row of the browser stars it (Left does nothing else there).
    pub(super) fn browser_key(&mut self, ev: &InputEvent, fx: &mut MenuSideEffects) -> bool {
        if !matches!(ev, InputEvent::Left)
            || !self.ui.menu.is_open()
            || self.ui.menu.current_page_id() != "browser"
            || self.ui.is_typing_text()
            || self.ui.menu.confirm_dialog.is_some()
            || self.selected_browser_key().is_none()
        {
            return false;
        }
        self.toggle_selected_favourite(fx);
        true
    }

    /// A click on a row's star (the mouse).
    pub(super) fn click_star(&mut self, item: usize, fx: &mut MenuSideEffects) {
        let ok = self.ui.with_menu_mut(|m| {
            let Some(page) = m.current_page_mut().filter(|p| p.id == "browser") else { return false };
            if !page.items.get(item).is_some_and(|i| i.is_selectable()) {
                return false;
            }
            page.selected = item;
            page.sync_scroll();
            true
        });
        if ok {
            self.toggle_selected_favourite(fx);
        }
    }

    /// Quick Join: select the best server and ask, with why it was picked.
    fn offer_quick_join(&mut self) {
        let b = &self.browser;
        let Some((idx, why)) = quick_join(&b.rows) else {
            let msg = if b.rows.is_empty() {
                "Quick Join: no servers yet".to_owned()
            } else {
                format!("Quick Join: none fits (your version, room, no password, under {QUICK_MAX_PING_MS} ms)")
            };
            self.set_browser_note(&msg);
            return;
        };
        let (key, name) = (b.rows[idx].key.clone(), b.rows[idx].name.clone());
        if self.here_key().as_deref() == Some(key.as_str()) {
            self.set_browser_note("Quick Join: you are already on the best server");
            return;
        }
        self.browser.quick = Some(key.clone());
        self.select_browser_key(Some(&key));
        // In a session it says what is left behind, and Cancel is the default button.
        let connected = self.session.is_connected();
        let text = if connected { format!("{name}: {why}. {}", self.switch_text(&name)) } else { format!("{name}: {why}") };
        let mut dlg = ConfirmDialog::new(QUICK_JOIN_ID, "Quick Join", text).with_labels(if connected { "Leave and Join" } else { "Join" }, "Cancel");
        dlg.selected_confirm = !connected;
        self.ui.with_menu_mut(|m| m.show_confirm(dlg));
    }

    /// Server Browser actions; `true` when `action` was one of them.
    pub(super) fn browser_action(&mut self, action: &UiAction, fx: &mut MenuSideEffects) -> bool {
        match action {
            UiAction::PageChanged(p) if p == "browser" => {
                // Back from Filters or a server: the list stays (its pings too).
                if std::mem::take(&mut self.browser.sub_page) {
                    self.browser.open = None;
                    self.sync_browser_page();
                } else {
                    self.begin_browser_refresh(fx);
                }
                true
            }
            UiAction::PageChanged(p) if p == "browser_filters" => {
                self.browser.sub_page = true;
                true
            }
            // Left the list some other way: the next visit fetches it again.
            UiAction::PageChanged(p) if !p.starts_with("browser") => {
                self.browser.sub_page = false;
                false
            }
            UiAction::ServerSelected(_) | UiAction::ServerCopy(_) if self.ui.menu.current_page_id() == "browser" => {
                let idx = self.ui.menu.page("browser").and_then(|p| p.selected_item()).and_then(|i| parse_browser_server_item_id(&i.id));
                let Some(idx) = idx.filter(|&i| i < self.browser.rows.len()) else { return true };
                if matches!(action, UiAction::ServerCopy(_)) {
                    // The tunnel link or the address the owner published; never logged.
                    fx.session_action = Some(MenuSessionAction::CopyAddress(self.browser.rows[idx].address.clone()));
                } else {
                    self.enter_row(idx, fx);
                }
                true
            }
            UiAction::ChoiceChanged { id, index, .. } if id == "browser_sort" => {
                self.browser.filters.sort = SORTS[(*index).min(SORTS.len() - 1)];
                self.sync_browser_page();
                true
            }
            UiAction::ChoiceChanged { id, index, .. } if id == "browser_view" => {
                self.browser.filters.view = VIEWS[(*index).min(VIEWS.len() - 1)];
                self.sync_browser_page();
                true
            }
            UiAction::Triggered(id) if id == "browser_quick" => {
                self.offer_quick_join();
                true
            }
            UiAction::Confirmed(id) if id == QUICK_JOIN_ID => {
                let key = self.browser.quick.take();
                match key.and_then(|k| self.browser.rows.iter().position(|r| r.key == k)) {
                    Some(idx) => {
                        self.browser.open = Some(idx);
                        self.join_open_row(fx);
                    }
                    None => self.set_browser_note("Quick Join: that server left the list"),
                }
                true
            }
            UiAction::Cancelled(id) if id == QUICK_JOIN_ID => {
                self.browser.quick = None;
                true
            }
            UiAction::Confirmed(id) if id == SWITCH_ID => {
                let key = self.browser.switch.take();
                match key.and_then(|k| self.browser.rows.iter().position(|r| r.key == k)) {
                    Some(idx) => self.open_row(idx, fx),
                    None => self.set_browser_note("That server left the list"),
                }
                true
            }
            UiAction::Cancelled(id) if id == SWITCH_ID => {
                self.browser.switch = None;
                true
            }
            UiAction::Triggered(id) if id == "bs_join" => {
                self.join_open_row(fx);
                true
            }
            // Enter in the password field joins.
            UiAction::TextSubmitted { id, .. } if id == "bs_pw" => {
                self.join_open_row(fx);
                true
            }
            UiAction::TextSubmitted { id, value } if id == "bf_search" || id == "browser_search" => {
                self.browser.filters.search = sanitize_display_text(value, 32);
                self.filters_changed();
                true
            }
            UiAction::ChoiceChanged { id, index, value } if id == "bf_tag" => {
                self.browser.filters.tag = if *index == 0 { String::new() } else { value.clone() };
                self.filters_changed();
                true
            }
            UiAction::ToggleChanged { id, value } if id.starts_with("bf_") || id.starts_with("bq_") => {
                let f = &mut self.browser.filters;
                match id.as_str() {
                    "bf_hide_empty" => f.hide_empty = *value,
                    "bf_compatible" => f.compatible_only = *value,
                    "bq_space" => f.has_space = *value,
                    "bq_version" => f.my_version = *value,
                    "bq_password" => f.no_password = *value,
                    "bq_ping" => f.fast = *value,
                    _ => return false,
                }
                self.filters_changed();
                true
            }
            _ => false,
        }
    }

    fn filters_changed(&mut self) {
        self.sync_browser_page();
    }

    /// While the browser's search box is typed in, the list follows each key.
    pub(super) fn live_browser_search(&mut self) {
        let Some(value) = self
            .ui
            .menu
            .page("browser")
            .and_then(|p| p.items.iter().find(|i| i.id == "browser_search"))
            .and_then(|i| match &i.kind {
                vicelink_mp_ui::MenuItemKind::TextInput(f) => Some(sanitize_display_text(&f.value, 32)),
                _ => None,
            })
        else {
            return;
        };
        if value != self.browser.filters.search {
            self.browser.filters.search = value;
            self.filters_changed();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::master::{ServerEntry, ServerListing};

    pub(crate) fn listed(name: &str, players: u16, max: u16, ver: &str) -> ListedServer {
        ListedServer {
            entry: ServerEntry {
                server_id: "0123456789abcdef0123456789abcdef".into(),
                name: name.into(),
                host_name: "Host".into(),
                players,
                max_players: max,
                mp_version: ver.into(),
                proto_version: u32::from(PROTO_VERSION),
                address: format!("203.0.113.{}:27460", players % 250),
                ..Default::default()
            },
            listing: ServerListing { caps: Some(caps::ALL_V3), ..Default::default() },
        }
    }

    fn bump(v: [u32; 3], i: usize, up: bool) -> String {
        let mut v = v;
        if up { v[i] += 1 } else { v[i] = v[i].saturating_sub(1) }
        format!("{}.{}.{}", v[0], v[1], v[2])
    }

    #[test]
    fn versions_read_with_prefix_suffix_and_short_forms() {
        assert_eq!(version("0.19.1"), Some([0, 19, 1]));
        assert_eq!(version("v1.2"), Some([1, 2, 0]));
        assert_eq!(version("0.20.0-beta.3"), Some([0, 20, 0]));
        assert_eq!(version("x"), None);
        assert_eq!(version(""), None);
    }

    #[test]
    fn badges_say_why_green_yellow_red() {
        let ours = version(MP_VERSION).unwrap();
        let ok = listed("A", 1, 8, MP_VERSION);
        assert_eq!(compat(&ok, None), Compat { level: Level::Green, badge: "Compatible".into(), reason: "Compatible".into(), can_join: true });

        // Version: another major or protocol is refused by the server.
        let c = compat(&listed("A", 1, 8, &bump(ours, 0, true)), None);
        assert_eq!((c.level, c.can_join), (Level::Red, false));
        assert!(c.reason.starts_with("Your version is older"), "{}", c.reason);
        let mut other_proto = listed("A", 1, 8, MP_VERSION);
        other_proto.entry.proto_version = u32::from(PROTO_VERSION) - 1;
        assert!(compat(&other_proto, None).reason.starts_with("Your version is newer"));
        assert!(format_browser_row(&other_proto, None).version_mismatch);

        // Same major, older: what does not work, from the server's caps.
        let mut older = listed("A", 1, 8, &bump(ours, 1, false));
        older.listing.caps = Some(caps::ALL_V3 & !caps::VOICE & !caps::DUEL);
        let c = compat(&older, None);
        assert_eq!((c.level, c.badge.as_str()), (Level::Yellow, "Older server"));
        assert!(c.reason.ends_with(": voice, duels do not work"), "{}", c.reason);
        older.listing.caps = None;
        assert!(compat(&older, None).reason.ends_with("newer features may not work"));
        // Host choices (co-op, shared people, pose) say nothing about the version.
        let mut plain = listed("A", 1, 8, MP_VERSION);
        plain.listing.caps = Some(caps::ALL_V3 & !caps::COOP & !caps::NPC_SYNC & !caps::NPC_FULL & !caps::PED_POSE);
        assert_eq!(compat(&plain, None).level, Level::Green);
        plain.listing.caps = Some(0);
        assert!(compat(&plain, None).reason.starts_with("Not on this server: shared traffic, aircraft, car radio and 13 more"));
        let c = compat(&listed("A", 1, 8, &bump(ours, 2, true)), None);
        assert_eq!((c.level, c.badge.as_str()), (Level::Yellow, "Newer server"));

        // What keeps a player out, worst first.
        let full = listed("A", 8, 8, MP_VERSION);
        assert_eq!((compat(&full, None).badge.as_str(), compat(&full, None).can_join), ("Full", false));
        let c = compat(&full, Some("Banned until 2026-12-21 14:00 UTC - cheating"));
        assert_eq!((c.badge.as_str(), c.can_join), ("Banned", false));
        assert!(c.reason.starts_with("Banned until 2026-12-21"));
        let mut locked = listed("A", 1, 8, MP_VERSION);
        locked.listing.password = true;
        let c = compat(&locked, None);
        assert_eq!((c.level, c.badge.as_str(), c.can_join), (Level::Red, "Password", true));
        locked.listing.requires_account = true;
        let c = compat(&locked, None);
        assert_eq!(c.badge, "Account");
        assert!(c.reason.contains("account") && c.reason.contains("password"), "{}", c.reason);
    }

    fn rows() -> Vec<BrowserRow> {
        let mut v: Vec<BrowserRow> = [("Alpha RP", 5, 8), ("beta drift", 0, 8), ("Full House", 8, 8), ("Gamma", 2, 8)]
            .iter()
            .map(|(n, p, m)| format_browser_row(&listed(n, *p, *m, MP_VERSION), None))
            .collect();
        v[0].tags = vec!["roleplay".into()];
        v[0].ping = Some(Ping::Ms(80));
        v[1].ping = Some(Ping::NotAvailable("no answer".into()));
        v[3].ping = Some(Ping::Ms(20));
        v
    }

    #[test]
    fn filters_search_hide_tag_and_sort() {
        let r = rows();
        let list = Filters { sort: Sort::MostPlayers, ..Default::default() };
        assert_eq!(visible(&r, &list), vec![2, 0, 3, 1]);
        assert_eq!(visible(&r, &Filters { search: " BETA ".into(), ..Default::default() }), vec![1]);
        assert_eq!(visible(&r, &Filters { has_space: true, hide_empty: true, ..Default::default() }), vec![3, 0]);
        assert_eq!(visible(&r, &Filters { compatible_only: true, ..Default::default() }), vec![3, 0, 1], "full is red");
        assert_eq!(visible(&r, &Filters { tag: "roleplay".into(), ..Default::default() }), vec![0]);
        assert_eq!(visible(&r, &Filters::default()), vec![3, 0, 1, 2], "best ping first; no ping last, list order kept");
        assert_eq!(visible(&r, &Filters { sort: Sort::WorstPing, ..Default::default() }), vec![0, 3, 1, 2], "no ping still last");
        assert_eq!(visible(&r, &Filters { sort: Sort::MostPlayers, ..Default::default() }), vec![2, 0, 3, 1]);
        assert_eq!(visible(&r, &Filters { sort: Sort::FewestPlayers, ..Default::default() }), vec![1, 3, 0, 2]);
    }

    #[test]
    fn uptime_and_ping_text() {
        assert_eq!(uptime_text(30), "1 min");
        assert_eq!(uptime_text(2 * 3600 + 5 * 60), "2 h 5 min");
        assert_eq!(uptime_text(3 * 86_400 + 4 * 3600), "3 d 4 h");
        assert_eq!(ping_text(None, false), "measuring...");
        assert_eq!(ping_text(Some(&Ping::NotAvailable("tunnel did not open".into())), true), "n/a (tunnel: tunnel did not open)");
    }

    #[test]
    fn untrusted_listing_text_is_cleaned_and_tags_limited_to_the_known_set() {
        let mut s = listed("Bad\u{202E}\nName", 1, 8, MP_VERSION);
        s.listing.description = Some("Jobs\u{0007} and cars".into());
        s.listing.tags = vec!["RolePlay".into(), "<script>".into(), "pvp".into()];
        s.listing.website = Some("https://example.org\u{200B}".into());
        let r = format_browser_row(&s, None);
        assert_eq!((r.name.as_str(), r.description.as_str(), r.website.as_str()), ("BadName", "Jobs and cars", "https://example.org"));
        assert_eq!(r.tags, vec!["roleplay".to_owned(), "pvp".to_owned()]);
    }

    fn row(name: &str, players: u16, max: u16, ver: &str, ms: Option<u32>) -> BrowserRow {
        let mut r = format_browser_row(&listed(name, players, max, ver), None);
        r.ping = ms.map(Ping::Ms);
        r
    }

    #[test]
    fn quick_join_takes_the_nearest_band_then_the_fuller_server() {
        let ours = version(MP_VERSION).unwrap();
        let mut locked = row("Locked", 3, 8, MP_VERSION, Some(20));
        locked.password = true;
        let mut rows = vec![
            row("Quiet", 2, 8, MP_VERSION, Some(60)),
            row("Busy", 6, 8, MP_VERSION, Some(55)),
            locked,
            row("Full", 8, 8, MP_VERSION, Some(10)),
            row("Other build", 4, 8, &bump(ours, 2, true), Some(30)),
            row("Far", 7, 8, MP_VERSION, Some(QUICK_MAX_PING_MS + 1)),
            row("Silent", 5, 8, MP_VERSION, None),
        ];
        // 55 and 60 ms share the 50-74 band: the fuller one wins.
        assert_eq!(quick_join(&rows), Some((1, "55 ms, 6 of 8, same version".into())));
        // A nearer band beats more players.
        rows.push(row("Near", 1, 8, MP_VERSION, Some(45)));
        assert_eq!(quick_join(&rows).map(|(i, _)| i), Some(7));
        // Nothing fits: none offered.
        assert_eq!(quick_join(&rows[2..7]), None);
        // A saved server that never answered is never picked.
        let mut saved = saved_row("198.51.100.4:27460");
        saved.ping = Some(Ping::Ms(5));
        assert_eq!(quick_join(&[saved]), None);
    }

    #[test]
    fn quick_chips_views_and_search_by_player_name() {
        let ours = version(MP_VERSION).unwrap();
        let mut locked = row("Locked", 3, 8, MP_VERSION, Some(20));
        locked.password = true;
        let mut rows = vec![row("Near", 2, 8, MP_VERSION, Some(40)), row("Full", 8, 8, MP_VERSION, Some(30)), locked, row("Old", 1, 8, &bump(ours, 1, false), Some(90)), row("Silent", 0, 8, MP_VERSION, None)];
        rows[0].live = Some(ServerStatus { player_names: vec!["Kai".into()], ..Default::default() });
        fn sorted(rows: &[BrowserRow], f: Filters) -> Vec<usize> {
            let mut v = visible(rows, &f);
            v.sort_unstable();
            v
        }
        macro_rules! all {
            ($f:expr) => {
                sorted(&rows, $f)
            };
        }
        assert_eq!(all!(Filters { has_space: true, ..Default::default() }), vec![0, 2, 3, 4]);
        assert_eq!(all!(Filters { my_version: true, ..Default::default() }), vec![0, 1, 2, 4]);
        assert_eq!(all!(Filters { no_password: true, ..Default::default() }), vec![0, 1, 3, 4]);
        assert_eq!(all!(Filters { fast: true, ..Default::default() }), vec![0, 1, 2], "under 80 ms; unmeasured left out");
        assert_eq!(all!(Filters { has_space: true, my_version: true, no_password: true, fast: true, ..Default::default() }), vec![0], "they combine");
        assert_eq!(all!(Filters { search: "kAI".into(), ..Default::default() }), vec![0], "a player's name finds the server");

        // Views: a saved server shows under All only once it answered.
        let mut saved = saved_row("198.51.100.4:27460");
        saved.favourite = true;
        rows.push(saved);
        rows[1].recent = true;
        rows[2].lan = true;
        assert!(!all!(Filters::default()).contains(&5));
        assert_eq!(all!(Filters { view: View::Favourites, ..Default::default() }), vec![5]);
        assert_eq!(all!(Filters { view: View::Recent, ..Default::default() }), vec![1]);
        assert_eq!(all!(Filters { view: View::Lan, ..Default::default() }), vec![2]);
        rows[5].answered = true;
        assert!(all!(Filters::default()).contains(&5));
    }

    #[test]
    fn a_server_answer_fills_the_row_and_its_names_are_cleaned() {
        let mut b = BrowserState { rows: vec![row("Listed", 1, 8, MP_VERSION, None), saved_row("198.51.100.4:27460")], ..Default::default() };
        assert_eq!((b.rows[1].compat.badge.as_str(), b.rows[1].compat.can_join, b.rows[1].is_full), ("No answer", true, false));
        let answer = |players: u8, names: Vec<String>| InfoResponse {
            server_name: "Night\u{202E} Market".into(),
            host_name: "Kim".into(),
            players,
            max_players: 16,
            mp_version: MP_VERSION.into(),
            public: true,
            uses_tunnel: false,
            nonce: 0,
            status: Some(ServerStatus { password: true, pvp: true, uptime_s: 90, player_names: names, ..Default::default() }),
        };
        b.apply_answer(0, &answer(4, vec!["Ann\u{0007}".into(), "  ".into()]));
        let r = &b.rows[0];
        assert_eq!((r.players, r.password, r.uptime_s, r.name.as_str()), (4, true, Some(90), "Listed"), "live players and rules; the listed name stays");
        assert_eq!(r.live.as_ref().unwrap().player_names, vec!["Ann".to_owned()], "control characters and blanks go");
        assert_eq!(r.compat.badge, "Password");

        b.apply_answer(1, &answer(2, vec![]));
        let r = &b.rows[1];
        assert_eq!((r.name.as_str(), r.players, r.max_players, r.answered, r.origin), ("Night Market", 2, 16, true, Origin::Saved));
        assert_ne!(r.compat.badge, "No answer");

        // The lowest and highest ping seen are kept per server.
        for ms in [40, 25, 60] {
            b.note_ping(0, &Ping::Ms(ms));
        }
        assert_eq!(b.ping_seen[&b.rows[0].key], (25, 60));
        assert_eq!(world_text(&b.rows[0]), "Players only");
    }

    #[test]
    fn ago_text_reads_plainly() {
        assert_eq!(ago_text(Duration::from_secs(2)), "just now");
        assert_eq!(ago_text(Duration::from_secs(12)), "12 s ago");
        assert_eq!(ago_text(Duration::from_secs(185)), "3 min ago");
    }
}
