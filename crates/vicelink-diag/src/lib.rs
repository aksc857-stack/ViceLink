// SPDX-License-Identifier: GPL-3.0-or-later
//! Log diagnostics shared by the Vice Link DLL, `vicelink-game` and the server.
//!
//! - [`step`] / [`step_n`] / [`quiet`]: one-line guards that mark what the game thread is doing
//!   (`let _s = vicelink_diag::step("ped.destroy");`). The hang watcher ([`watch`]) reads them
//!   when the game thread stops, and a crash handler can dump them ([`GAME`]`.write_crumbs`).
//! - [`codes`]: the `VL-<AREA>-<NNN>` error codes (table in `docs/LOG_CODES.md`).
//! - [`text`]: IP masking, repeat folding and the size cap every log writer applies.
//! - [`tally`]: the session summary; [`sysinfo`]: OS, CPU and RAM for the start header.

pub mod codes;
pub mod sysinfo;
pub mod tally;
pub mod text;
pub mod track;
pub mod watch;

pub use codes::Code;
pub use text::mask_ips;
pub use track::{StepGuard, Track};

/// The git commit this was built from (`unknown` without git).
pub const BUILD: &str = env!("VL_BUILD");

/// The game thread. An outermost step (one whole Vice Link tick) over 8 ms is a slow frame.
pub static GAME: Track = Track::new(8_000);

/// The dedicated server's loop. A pass over 50 ms is a slow tick.
pub static SERVER: Track = Track::new(50_000);

/// Marks a rare, risky game-thread call with breadcrumbs (model request, spawn, destroy,
/// teleport, sky switch). Game thread only.
#[inline]
pub fn step(name: &'static str) -> StepGuard<'static> {
    GAME.step(name)
}

/// [`step`] with a number shown next to it (model hash, entity handle, net id).
#[inline]
pub fn step_n(name: &'static str, arg: u64) -> StepGuard<'static> {
    GAME.step_n(name, arg)
}

/// Marks every-frame game-thread work (a module's tick) without filling the breadcrumbs.
#[inline]
pub fn quiet(name: &'static str) -> StepGuard<'static> {
    GAME.quiet(name)
}

/// [`quiet`] with a number (a game call's handler address).
#[inline]
pub fn quiet_n(name: &'static str, arg: u64) -> StepGuard<'static> {
    GAME.quiet_n(name, arg)
}
