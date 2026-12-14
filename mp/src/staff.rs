// SPDX-License-Identifier: GPL-3.0-or-later
//! Our staff role on this server and the staff tools state (0.20.0 console tabs), from the
//! server's `$VLMP:ROLE`, `$VLMP:SS` and `$VLMP:PI` events. Only for choosing which tabs and
//! buttons to show: the server checks every action itself.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};

use vicelink_mp_server::SessionEvent;
use vicelink_mp_server::session_events::{PlayerInfo, perm, role};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct State {
    role: u8,
    perms: u32,
    invisible: bool,
    new_reports: u16,
    /// The last player info the server sent (Players tab).
    info: Option<PlayerInfo>,
}

#[cfg_attr(test, allow(dead_code))]
static STATE: Mutex<State> = Mutex::new(State { role: 0, perms: 0, invisible: false, new_reports: 0, info: None });
/// Tests that change the shared state take this first.
#[cfg(test)]
pub static TEST_LOCK: Mutex<()> = Mutex::new(());
/// Changes on every update, so the menu redraws only then.
static GEN: AtomicU32 = AtomicU32::new(1);

#[cfg(not(test))]
fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    f(&mut STATE.lock().unwrap_or_else(|e| e.into_inner()))
}

// Tests run sessions on other threads at the same time (their connect and leave reset this
// state); each test thread gets its own copy so they cannot change one another's.
#[cfg(test)]
fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    thread_local! {
        static LOCAL: std::cell::RefCell<State> =
            const { std::cell::RefCell::new(State { role: 0, perms: 0, invisible: false, new_reports: 0, info: None }) };
    }
    LOCAL.with(|s| f(&mut s.borrow_mut()))
}

pub fn generation() -> u32 {
    GEN.load(Ordering::Acquire)
}

/// Takes the staff events; `true` when `ev` was one of them.
pub fn on_notice(ev: &SessionEvent) -> bool {
    let changed = with(|s| {
        let before = s.clone();
        match ev {
            SessionEvent::Role { role, perms } => (s.role, s.perms) = (*role, *perms),
            SessionEvent::StaffState { invisible, new_reports } => (s.invisible, s.new_reports) = (*invisible, *new_reports),
            SessionEvent::PlayerInfo(p) => s.info = Some(p.clone()),
            _ => return None,
        }
        Some(*s != before)
    });
    match changed {
        Some(c) => {
            if c {
                GEN.fetch_add(1, Ordering::AcqRel);
            }
            true
        }
        None => false,
    }
}

/// A new session: a player with no tools until the server says otherwise.
pub fn reset() {
    with(|s| *s = State::default());
    GEN.fetch_add(1, Ordering::AcqRel);
}

/// `(role, permission bits)`.
pub fn role() -> (u8, u32) {
    with(|s| (s.role, s.perms))
}

pub fn role_name(r: u8) -> &'static str {
    match r {
        role::OWNER => "Owner",
        role::ADMIN => "Admin",
        role::MODERATOR => "Moderator",
        role::HELPER => "Helper",
        _ => "Player",
    }
}

/// What the server last said about player `id`.
pub fn info_for(id: u16) -> Option<PlayerInfo> {
    with(|s| s.info.clone().filter(|p| p.id == id))
}

/// The small on-screen badge: `Invisible`, `2 new reports` (`None`: nothing to show).
pub fn badge() -> Option<String> {
    let (inv, n) = with(|s| (s.invisible, s.new_reports));
    let mut parts = Vec::new();
    if inv {
        parts.push("Invisible".to_owned());
    }
    match n {
        0 => {}
        1 => parts.push("1 new report".to_owned()),
        n => parts.push(format!("{n} new reports")),
    }
    (!parts.is_empty()).then(|| parts.join(" \u{00B7} "))
}

/// The console tabs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    Console,
    Players,
    Server,
    Report,
    Moderation,
    Bans,
    Staff,
    Rules,
    Logs,
}

impl Tab {
    pub fn name(self) -> &'static str {
        match self {
            Self::Console => "Console",
            Self::Players => "Players",
            Self::Server => "Server",
            Self::Report => "Report",
            Self::Moderation => "Moderation",
            Self::Bans => "Bans",
            Self::Staff => "Staff",
            Self::Rules => "Rules",
            Self::Logs => "Logs",
        }
    }
}

/// Bits that open the Moderation tab.
pub const MODERATION_PERMS: u32 = perm::KICK | perm::MUTE | perm::TP | perm::BRING | perm::SPECTATE | perm::INVISIBLE | perm::ANNOUNCE;

/// The tabs someone with this role and these permissions sees, in order.
pub fn tabs(r: u8, p: u32) -> Vec<Tab> {
    let mut v = vec![Tab::Console, Tab::Players, Tab::Server, Tab::Report];
    let staff_tabs = [
        (Tab::Moderation, p & MODERATION_PERMS != 0),
        (Tab::Bans, p & (perm::BAN | perm::UNBAN) != 0),
        (Tab::Staff, r != role::PLAYER),
        (Tab::Rules, p & perm::RULES != 0),
        (Tab::Logs, p & perm::LOGS != 0),
    ];
    v.extend(staff_tabs.iter().filter(|t| t.1).map(|t| t.0));
    v
}

/// Ban lengths offered in the Players tab (`/ban` words); `perm` only with `ban_perm`.
pub fn ban_lengths(p: u32) -> Vec<&'static str> {
    let mut v = vec!["30m", "2h", "1d", "7d", "30d"];
    if p & perm::BAN_PERM != 0 {
        v.push("perm");
    }
    v
}

/// Mute lengths offered in the Players tab (`/mute` words).
pub const MUTE_LENGTHS: [&str; 4] = ["10m", "1h", "1d", "7d"];

/// `3725` -> `1 h 2 min`.
pub fn played_text(secs: u32) -> String {
    let (h, m) = (secs / 3600, (secs % 3600) / 60);
    match (h, m) {
        (0, 0) => format!("{secs} s"),
        (0, m) => format!("{m} min"),
        (h, m) => format!("{h} h {m} min"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tabs_follow_role_and_permissions() {
        let base = [Tab::Console, Tab::Players, Tab::Server, Tab::Report];
        assert_eq!(tabs(role::PLAYER, 0), base);
        // A player with a stray bit still gets only what that bit opens (the server sends both).
        assert_eq!(tabs(role::PLAYER, perm::LOGS), [&base[..], &[Tab::Logs]].concat());
        let helper = perm::KICK | perm::TP | perm::SPECTATE | perm::LOGS | perm::MUTE;
        assert_eq!(tabs(role::HELPER, helper), [&base[..], &[Tab::Moderation, Tab::Staff, Tab::Logs]].concat());
        assert_eq!(tabs(role::OWNER, perm::ALL), [&base[..], &[Tab::Moderation, Tab::Bans, Tab::Staff, Tab::Rules, Tab::Logs]].concat());
        // A moderator whose kick and everything else was taken keeps only the Staff list.
        assert_eq!(tabs(role::MODERATOR, 0), [&base[..], &[Tab::Staff]].concat());
        assert_eq!(ban_lengths(perm::BAN).last(), Some(&"30d"));
        assert_eq!(ban_lengths(perm::BAN | perm::BAN_PERM).last(), Some(&"perm"));
    }

    #[test]
    fn events_update_state_badge_and_reset() {
        let _g = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset();
        let g = generation();
        assert!(on_notice(&SessionEvent::Role { role: role::ADMIN, perms: perm::LOGS }));
        assert_eq!(role(), (role::ADMIN, perm::LOGS));
        assert!(generation() > g);
        assert_eq!(badge(), None);
        assert!(on_notice(&SessionEvent::StaffState { invisible: true, new_reports: 2 }));
        assert_eq!(badge().as_deref(), Some("Invisible \u{00B7} 2 new reports"));
        let info = PlayerInfo { id: 7, ping_ms: 40, secs: 65, kills: 1, deaths: 2, money: None, weapons: None };
        assert!(on_notice(&SessionEvent::PlayerInfo(info.clone())));
        assert_eq!(info_for(7), Some(info));
        assert_eq!(info_for(8), None);
        assert!(!on_notice(&SessionEvent::Info { text: "x".into() }));
        reset();
        assert_eq!((role(), badge()), ((role::PLAYER, 0), None));
        assert_eq!(played_text(59), "59 s");
        assert_eq!(played_text(3725), "1 h 2 min");
    }
}
