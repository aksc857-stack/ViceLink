//! Server Browser (0.20.0): two panes. The list on the left (one scrolling list, every server)
//! with a compatibility badge and a real ping; on the right everything the list knows about the
//! selected server, or the news. Sort and Filters sit in a toolbar. Enter joins (a locked server
//! asks for its password first), Right copies the link or address. Server icons are not drawn:
//! the mod has no image decoder (`docs/CONTENT-PACKS.md`), so each card shows the name's initial.

use super::*;
use crate::master::ListedServer;
use crate::net::probe::{self, Ping};
use vicelink_mp_proto::{PROTO_VERSION, caps, listing};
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
    let mut name = sanitize_display_text(&entry.name, MAX_DISPLAY_CHARS);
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
    }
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

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Filters {
    /// Part of the name, any case; empty = all.
    pub search: String,
    pub sort: Sort,
    pub hide_full: bool,
    pub hide_empty: bool,
    /// Hide red rows.
    pub compatible_only: bool,
    /// One of [`listing::TAGS`]; empty = any.
    pub tag: String,
}

/// Rows left by `f`, in its order (indices into `rows`). Rows without a ping sort last.
pub fn visible(rows: &[BrowserRow], f: &Filters) -> Vec<usize> {
    let q = f.search.trim().to_lowercase();
    let mut v: Vec<usize> = (0..rows.len())
        .filter(|&i| {
            let r = &rows[i];
            (q.is_empty() || r.name.to_lowercase().contains(&q))
                && !(f.hide_full && r.is_full)
                && !(f.hide_empty && r.players == 0)
                && !(f.compatible_only && r.compat.level == Level::Red)
                && (f.tag.is_empty() || r.tags.contains(&f.tag))
        })
        .collect();
    let ms = |i: usize| match rows[i].ping {
        Some(Ping::Ms(ms)) => Some(ms),
        _ => None,
    };
    // Stable sorts: equal rows keep the list's order (friends first).
    match f.sort {
        Sort::BestPing => v.sort_by_key(|&i| (ms(i).is_none(), ms(i))),
        Sort::WorstPing => v.sort_by_key(|&i| (ms(i).is_none(), std::cmp::Reverse(ms(i)))),
        Sort::MostPlayers => v.sort_by_key(|&i| std::cmp::Reverse(rows[i].players)),
        Sort::FewestPlayers => v.sort_by_key(|&i| rows[i].players),
    }
    v
}

/// Everything the Server Browser pages keep.
#[derive(Default)]
pub(super) struct BrowserState {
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
    news_at: Option<std::time::Instant>,
    /// The news item whose picture is being fetched or uploaded, and the feed it belongs to.
    news_image_item: Option<(u32, usize)>,
    news_seq: u32,
}

/// The news is asked for at most this often (opening the list or Refresh).
pub const NEWS_EVERY: std::time::Duration = std::time::Duration::from_secs(60);

/// The Filters page and the password prompt of a locked server.
pub(super) fn browser_pages() -> Vec<MenuPage> {
    let tags = std::iter::once("Any".to_owned()).chain(listing::TAGS.iter().map(|t| (*t).to_owned())).collect();
    vec![
        MenuPage::new(
            "browser_filters",
            "Filters",
            vec![
                MenuItem::text_input("bf_search", "Search Name", TextInputField::new("Part of a server's name", 32)),
                MenuItem::choice("bf_tag", "Tag", tags, 0),
                MenuItem::toggle("bf_hide_full", "Hide Full", false),
                MenuItem::toggle("bf_hide_empty", "Hide Empty", false),
                MenuItem::toggle("bf_compatible", "Joinable Only", false).with_detail("Hides red servers"),
            ],
        )
        .with_wide(true),
        MenuPage::new("browser_server", "Password", vec![MenuItem::label("bs_none", "", "")]).with_wide(true),
    ]
}

impl MpMenuController {
    /// Delivers the result of a background `/v1/servers` fetch to the Server Browser page.
    pub fn apply_browser_result(&mut self, result: Result<Vec<ListedServer>, String>) {
        let b = &mut self.browser;
        b.loading = false;
        b.fetched = true;
        b.ping_round = b.ping_round.wrapping_add(1);
        b.ping_targets = None;
        match result {
            Ok(entries) => {
                b.error = None;
                b.rows = entries
                    .iter()
                    .map(|e| {
                        let ban = b.banned.iter().find(|(a, _)| *a == e.entry.address).map(|(_, r)| r.as_str());
                        format_browser_row(e, ban)
                    })
                    .collect();
                // Friends' servers first, marked with "*" (matched by host name: listings carry no ids).
                for row in &mut b.rows {
                    if crate::friends::is_friend_name(&row.host_name) {
                        row.label.insert_str(0, "* ");
                    }
                }
                b.rows.sort_by_key(|r| !crate::friends::is_friend_name(&r.host_name));
                for row in b.rows.iter_mut().skip(probe::MAX_TARGETS) {
                    row.ping = Some(Ping::NotAvailable(format!("only the first {} servers are pinged", probe::MAX_TARGETS)));
                }
                b.ping_targets = Some(b.rows.iter().take(probe::MAX_TARGETS).enumerate().map(|(i, r)| (i, r.address.clone())).collect());
            }
            Err(reason) => {
                b.rows.clear();
                b.error = Some(sanitize_display_text(&reason, 96));
            }
        }
        b.open = None;
        self.sync_browser_page();
        self.sync_home_pages(); // the server count chips
    }

    /// `"6 servers"` for the Online cards, from the last list fetched (none before one or after an error).
    pub(super) fn server_count_chip(&self) -> Option<(String, u8)> {
        let b = &self.browser;
        (b.fetched && b.error.is_none()).then(|| (if b.rows.len() == 1 { "1 server".to_owned() } else { format!("{} servers", b.rows.len()) }, 4))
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

    /// Servers to ping for the list just shown, with its round (once per list).
    pub fn take_ping_targets(&mut self) -> Option<(u32, Vec<(usize, String)>)> {
        let t = self.browser.ping_targets.take()?;
        Some((self.browser.ping_round, t))
    }

    /// One ping answer; an answer for an older list is dropped.
    pub fn apply_ping(&mut self, round: u32, row: usize, ping: Ping) {
        if round != self.browser.ping_round {
            return;
        }
        let Some(r) = self.browser.rows.get_mut(row) else { return };
        r.ping = Some(ping);
        self.sync_browser_page();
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
        if self.browser.news_at.is_none_or(|t| t.elapsed() >= NEWS_EVERY) {
            self.browser.news_at = Some(std::time::Instant::now());
            fx.refresh_news = true;
        }
        self.browser.loading = true;
        self.browser.error = None;
        self.sync_browser_page();
        fx.refresh_browser = true;
    }

    fn browser_status_text(&self, shown: usize) -> String {
        let b = &self.browser;
        let total = b.rows.len();
        if b.loading {
            "Loading".to_owned()
        } else if let Some(ref reason) = b.error {
            format!("Couldn't reach the server list: {reason}")
        } else if total == 0 {
            "No public servers right now".to_owned()
        } else if shown != total {
            format!("{shown} of {total} servers match the filters")
        } else if total == 1 {
            "1 server".to_owned()
        } else {
            format!("{total} servers")
        }
    }

    pub(super) fn sync_browser_page(&mut self) {
        use vicelink_mp_ui::icons::ui;
        let shown = visible(&self.browser.rows, &self.browser.filters);
        let sort = SORTS.iter().position(|&s| s == self.browser.filters.sort).unwrap_or(0);
        // The search box filters while typing (0.20.0 test); one being typed in is kept as is.
        let search = self
            .ui
            .menu
            .page("browser")
            .and_then(|p| p.items.iter().find(|i| i.id == "browser_search"))
            .filter(|i| matches!(&i.kind, vicelink_mp_ui::MenuItemKind::TextInput(f) if f.editing))
            .cloned()
            .unwrap_or_else(|| MenuItem::text_input("browser_search", format!("{}Search", ic(ui::MAP)), TextInputField::new("Type a name", 32).with_value(&self.browser.filters.search)));
        let mut items = vec![
            search,
            MenuItem::action("browser_refresh", format!("{}Refresh", ic(ui::PROGRESS))),
            MenuItem::choice("browser_sort", format!("{}Sort", ic(ui::ARROW)), SORT_NAMES.iter().map(|s| (*s).to_owned()).collect(), sort),
            MenuItem::submenu("browser_filters", format!("{}Filters", ic(ui::SETTINGS)), "browser_filters").with_detail(self.filter_summary()),
            MenuItem::label("browser_status", self.browser_status_text(shown.len()), ""),
        ];
        for &idx in &shown {
            let row = &self.browser.rows[idx];
            let ping_ms = match row.ping {
                Some(Ping::Ms(ms)) => ms,
                _ => 0,
            };
            let details = ServerDetails {
                coop: row.coop,
                description: row.description.clone(),
                tags: row.tags.clone(),
                reason: row.compat.reason.clone(),
                uptime: row.uptime_s.map(uptime_text).unwrap_or_default(),
                ping_note: if ping_ms == 0 { ping_text(row.ping.as_ref(), row.uses_tunnel) } else { String::new() },
                mods_count: u16::try_from(row.mods_count).unwrap_or(u16::MAX),
                website: row.website.clone(),
                password: row.password,
                requires_account: row.requires_account,
                cannot_join: !row.compat.can_join,
            };
            let ui_entry = UiServerEntry::new(&row.name, &row.address, row.players, row.max_players, ping_ms)
                .with_host_name(&row.host_name)
                .with_region(&row.region)
                .with_uses_tunnel(row.uses_tunnel)
                .with_mp_version(&row.mp_version)
                .with_is_full(row.is_full)
                .with_version_mismatch(row.version_mismatch)
                .with_badge(&row.compat.badge, row.compat.level as u8)
                .with_details(details);
            items.push(MenuItem::server_row_with_label(browser_server_item_id(idx), &row.label, ui_entry));
        }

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
        for (on, name) in [(f.hide_full, "Hide full"), (f.hide_empty, "Hide empty"), (f.compatible_only, "Joinable only")] {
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

    /// Enter on a list row: join it, or ask for a locked server's password first.
    fn enter_row(&mut self, idx: usize, fx: &mut MenuSideEffects) {
        let Some(row) = self.browser.rows.get(idx) else { return };
        if !row.compat.can_join {
            // The detail panel already says why; nothing to do.
            return;
        }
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
        if !row.compat.can_join {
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
                self.ui.with_menu_mut(Menu::close_menu);
                fx.menu_closed = true;
            }
            Err(err) => self.set_browser_note(&err),
        }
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
            UiAction::ToggleChanged { id, value } if id.starts_with("bf_") => {
                let f = &mut self.browser.filters;
                match id.as_str() {
                    "bf_hide_full" => f.hide_full = *value,
                    "bf_hide_empty" => f.hide_empty = *value,
                    "bf_compatible" => f.compatible_only = *value,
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
        assert_eq!(visible(&r, &Filters { hide_full: true, hide_empty: true, ..Default::default() }), vec![3, 0]);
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
}
