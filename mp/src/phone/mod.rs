// SPDX-License-Identifier: GPL-3.0-or-later
//! The game's own phone (0.25.0): Vice Link's apps on its home screen, in its stock screens.
//!
//! The hooks, the home grid and the screens' words are in `game_phone`, `game_home`, `game_text`,
//! `game_picture` and `entry_hook`. Vice Link's apps are in [`apps`].

pub mod entry_hook;
pub mod game_home;
pub mod game_phone;
pub mod game_picture;
pub mod game_text;
pub mod pool;
pub mod apps;
pub mod in_hand;
pub mod glass_watch;
pub mod glass_draw;
