// SPDX-License-Identifier: GPL-3.0-or-later
//! Player IDs (0.25.0): each player's lasting number on this server, as the server tells mods
//! that know them. Shown over heads, in the phone and the menus instead of the session number.

use std::collections::HashMap;
use std::sync::Mutex;

#[derive(Default)]
struct State {
    by_player: HashMap<u16, u32>,
    /// The server sends Player IDs (it is 0.25.0 or later).
    known: bool,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    let mut g = STATE.lock().unwrap_or_else(|p| p.into_inner());
    f(g.get_or_insert_with(State::default))
}

/// A new session; `server_sends` when the server tells Player IDs.
pub fn reset(server_sends: bool) {
    with(|s| *s = State { known: server_sends, ..State::default() });
}

pub fn set(player: u16, number: u32) {
    with(|s| {
        s.by_player.insert(player, number);
    });
}

pub fn forget(player: u16) {
    with(|s| {
        s.by_player.remove(&player);
    });
}

/// How many players' IDs the server told (for the log).
pub fn known() -> usize {
    with(|s| s.by_player.len())
}

/// The ID to show for `player`: the Player ID; on an older server the session number; `0` while
/// the server has not told it yet (nothing shown).
pub fn shown(player: u16) -> u32 {
    with(|s| if s.known { s.by_player.get(&player).copied().unwrap_or(0) } else { u32::from(player) })
}

#[cfg(test)]
#[test]
fn player_ids_or_the_session_number_on_old_servers() {
    reset(false);
    assert_eq!(shown(7), 7, "an older server: the session number");
    reset(true);
    assert_eq!(shown(7), 0, "not told yet: nothing");
    set(7, 1234);
    assert_eq!(shown(7), 1234);
    forget(7);
    assert_eq!(shown(7), 0);
    reset(false);
}
