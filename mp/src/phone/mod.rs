// SPDX-License-Identifier: GPL-3.0-or-later
//! The game's own phone (0.25.0): Vice Link's apps on its home screen, in its stock screens.
//!
//! The hooks, the home grid and the screens' words are SixM's (`mods/sixm/src/game_phone.rs`,
//! `game_home.rs`, `game_text.rs`, `game_picture.rs`, `entry_hook.rs`; GPL-3.0-or-later, used with
//! permission), which build on VISE's phone research (MIT). Vice Link's apps are in [`apps`].

pub mod entry_hook;
pub mod game_home;
pub mod game_phone;
pub mod game_picture;
pub mod game_text;
pub mod pool;
pub mod apps;
