// SPDX-License-Identifier: GPL-3.0-or-later
//! Short error codes `VL-<AREA>-<NNN>` for failures and give-ups. They appear in log lines and
//! in the notices players see, so a player can report a code instead of describing the problem.
//! Every code is listed in `docs/LOG_CODES.md` (a test checks it). Never reuse a retired number.

use std::fmt;

/// One error code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Code {
    pub id: &'static str,
    /// What happened, in one line.
    pub what: &'static str,
}

impl fmt::Display for Code {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.id)
    }
}

macro_rules! codes {
    ($($name:ident = $id:literal: $what:literal;)*) => {
        $(pub const $name: Code = Code { id: $id, what: $what };)*
        /// Every code, in the order of `docs/LOG_CODES.md`.
        pub const ALL: &[Code] = &[$($name),*];
    };
}

codes! {
    // Connection: the server refused or removed a player.
    NET_VERSION = "VL-NET-001": "Refused: the mod or protocol version differs from the server's (or a required feature is missing)";
    NET_PASSWORD = "VL-NET-003": "Refused: wrong or missing join password";
    NET_BANNED = "VL-NET-004": "Refused: the player is banned";
    NET_FULL = "VL-NET-005": "Refused: the server is full";
    NET_REFUSED = "VL-NET-009": "Refused for another reason";
    NET_KICKED = "VL-NET-010": "Kicked by the owner, an admin or a server rule";
    NET_TIMEOUT = "VL-NET-020": "The server heard nothing from the player for the timeout and removed them";

    // Start-up of the game DLL.
    INIT_RVAS = "VL-INIT-001": "rvas.json not found: no game hooks this run";
    INIT_HOOKHUB = "VL-INIT-002": "HookHub could not attach: Vice Link stays off";
    INIT_MAIN_TICK = "VL-INIT-003": "The game's main tick could not be hooked: no sync this run";
    INIT_TITLE_BASE = "VL-INIT-004": "The game image was not found within 120 s";
    INIT_OLD_DLL = "VL-INIT-005": "The old DLL is also loaded: Vice Link stays off until the game restarts";

    // Hangs and slow work.
    HANG_STEP = "VL-HANG-001": "The game thread is stuck inside a Vice Link step";
    HANG_GAME = "VL-HANG-002": "The game thread has not reached Vice Link for a while (pause, loading, or stuck in game code)";
    HANG_SERVER = "VL-HANG-003": "The server loop is stuck";
    SLOW_SERVER_TICK = "VL-HANG-004": "One server loop pass took too long";

    // Spawning copies of other players, their cars and people.
    SPAWN_FAILED = "VL-SPAWN-001": "A spawn failed; it is tried again";
    SPAWN_GAVE_UP = "VL-SPAWN-002": "A spawn was given up after its retries";

    // The log itself.
    LOG_CAP = "VL-LOG-001": "The log reached its size cap: from there only warnings and errors are kept";
    LOG_DROPPED = "VL-LOG-002": "Log lines were dropped because the log queue was full";
}

/// The code a server refusal reason maps to.
pub fn for_refusal(reason: u8) -> Code {
    // Discriminants of `vicelink_mp_proto::RefuseReason` (this crate has no dependencies).
    match reason {
        1 => NET_FULL,
        2 => NET_BANNED,
        3 => NET_VERSION,
        6 => NET_KICKED,
        8 => NET_TIMEOUT,
        9 => NET_PASSWORD,
        _ => NET_REFUSED,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_are_well_formed_and_unique() {
        let mut seen = std::collections::HashSet::new();
        for c in ALL {
            let parts: Vec<_> = c.id.split('-').collect();
            assert_eq!(parts.len(), 3, "{}", c.id);
            assert_eq!(parts[0], "VL");
            assert!(parts[1].chars().all(|ch| ch.is_ascii_uppercase()), "{}", c.id);
            assert!(parts[2].len() == 3 && parts[2].chars().all(|ch| ch.is_ascii_digit()), "{}", c.id);
            assert!(seen.insert(c.id), "duplicate {}", c.id);
            assert!(!c.what.is_empty());
        }
    }

    #[test]
    fn every_code_is_documented() {
        let doc = include_str!("../../../docs/LOG_CODES.md");
        for c in ALL {
            assert!(doc.contains(&format!("`{}`", c.id)), "{} is missing from docs/LOG_CODES.md", c.id);
        }
    }
}
