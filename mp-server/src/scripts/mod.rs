// SPDX-License-Identifier: GPL-3.0-or-later
//! Owner scripts (game modes) in a WebAssembly sandbox, run only on the server
//! (docs/SCRIPTING.md has the ABI).
//!
//! A script is `scripts/<name>.wasm` with `scripts/<name>.toml` (name, version, author,
//! permissions) next to `server.ini`, listed in `scripts = a, b`. It runs in [`wasmi`], an
//! interpreter: no JIT, no WASI, no imports but the `vicelink` API below, so it has no file,
//! network, clock or OS access. Every call has an instruction (fuel) limit and a wall-time
//! watchdog, memory has a cap, and outgoing actions are rate limited. A script that traps or
//! breaks a limit is turned off with the reason in the log and the console; it never stops or
//! retries.
//!
//! The engine never touches the server: an event gets a [`World`] snapshot and returns
//! [`Action`]s, which `server/script_hooks.rs` applies.

#[cfg(feature = "scripts")]
mod api;
#[cfg(feature = "scripts")]
mod engine;
#[cfg(feature = "scripts")]
mod kv;
#[cfg(all(test, feature = "scripts"))]
mod tests;

#[cfg(feature = "scripts")]
pub use engine::{Limits, ScriptHost};

/// What the server knows about one player when a script runs.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PlayerInfo {
    pub id: u16,
    /// Player number on this server (0 = not known yet: the account is still being checked).
    pub number: u32,
    pub name: String,
    pub pos: Option<[f32; 3]>,
    pub cash: i64,
    pub bank: i64,
    /// The player's mod understands server notices (teleport needs it).
    pub extras: bool,
}

/// The players as the server sees them, handed to a script for one event. Money changes a script
/// makes show here at once, so a second `money_take` in the same event sees the first.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct World {
    pub players: Vec<PlayerInfo>,
}

impl World {
    pub fn player(&self, id: u16) -> Option<&PlayerInfo> {
        self.players.iter().find(|p| p.id == id)
    }
}

/// Something a script asked the server to do (already permission-checked and rate limited).
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    /// A server line to one player.
    Tell { to: u16, text: String },
    /// A server line to everyone.
    Broadcast { text: String },
    /// Cash or bank changes by `delta` (negative = taken; already checked against the balance).
    Money { id: u16, delta: i64, bank: bool },
    Teleport { id: u16, pos: [f32; 3] },
    /// Applied at the next server tick (a kick changes the player list).
    Kick { id: u16, reason: String },
}

/// An event the server hands to every running script, in `scripts =` order.
#[derive(Clone, Copy, Debug)]
pub enum Event<'a> {
    Join { id: u16, number: u32, name: &'a str },
    Leave { id: u16 },
    /// Public chat (not commands); any script may block it.
    Chat { id: u16, text: &'a str },
    /// A `/command` the server does not know; `cmd` is lowercase without the slash.
    Command { id: u16, cmd: &'a str, args: &'a str },
    /// `victim` died; `killer` is a player the server vouches for, or 0.
    Death { victim: u16, killer: u16, weapon: u32 },
    /// A race moment (API 2): `what` is [`race_what`]; `a`/`b` depend on it. `track`: its name.
    Race { what: i32, race: u32, player: u16, a: i32, b: i32, track: &'a str, reason: &'a str },
}

/// [`Event::Race`] moments, as `on_race` gets them.
pub mod race_what {
    /// Opened: `player` organizes; `a` = 1 if open to everyone.
    pub const OPEN: i32 = 0;
    /// The count started: `a` = racers.
    pub const START: i32 = 1;
    /// `player` passed checkpoint `a` (from 0) of `b`.
    pub const CHECKPOINT: i32 = 2;
    /// `player` finished in place `a` after `b` ms.
    pub const FINISH: i32 = 3;
    /// Ended (or called off): `a` = how many finished. Reason: `event_str(1)`.
    pub const END: i32 = 4;
}

/// What an event came to.
#[derive(Debug, Default, PartialEq)]
pub struct Outcome {
    pub actions: Vec<Action>,
    /// Chat: a script blocked the line. Command: a script handled it.
    pub claimed: bool,
}

/// Without the `scripts` feature (in-process hosts): nothing runs, and a configured list says why.
#[cfg(not(feature = "scripts"))]
#[derive(Default)]
pub struct ScriptHost {
    configured: bool,
}

#[cfg(not(feature = "scripts"))]
impl ScriptHost {
    pub fn new(_dir: Option<std::path::PathBuf>, names: Vec<String>, logger: crate::Logger, _now: std::time::Instant) -> Self {
        if !names.is_empty() {
            logger.warn("[scripts] scripts are listed in server.ini, but this build has no script support");
        }
        Self { configured: !names.is_empty() }
    }
    pub fn is_active(&self) -> bool {
        false
    }
    pub fn dispatch(&mut self, _ev: Event<'_>, _world: &mut World, _now: std::time::Instant) -> Outcome {
        Outcome::default()
    }
    pub fn tick_due(&self, _now: std::time::Instant) -> bool {
        false
    }
    pub fn tick(&mut self, _world: &mut World, _now: std::time::Instant) -> Vec<Action> {
        Vec::new()
    }
    pub fn take_deferred(&mut self) -> Vec<Action> {
        Vec::new()
    }
    pub fn flush(&mut self) {}
    pub fn enable(&mut self, _id: &str, _now: std::time::Instant) -> Result<(), String> {
        Err("this build has no script support".to_owned())
    }
    pub fn disable(&mut self, _id: &str) -> bool {
        false
    }
    pub fn is_running(&self, _id: &str) -> bool {
        false
    }
    pub fn off_reason(&self, _id: &str) -> Option<&str> {
        None
    }
    pub fn console(&mut self, _args: &str, _now: std::time::Instant) -> Vec<String> {
        vec![if self.configured { "This build has no script support" } else { "No scripts" }.to_owned()]
    }
}
