// SPDX-License-Identifier: GPL-3.0-or-later
//! SixM-style resources (docs/MODDING.md): Luau scripts in `resources/<name>/`, run by the server
//! and sent to players. The Luau sandbox is SixM's (`crates/vicelink-luau`).

/// The highest dimension scripts may use (`set_zone`); races use their own, far above.
pub const SCRIPT_DIMENSION_MAX: u32 = 0xFFFF;

#[cfg(feature = "scripts")]
mod areas;
#[cfg(feature = "scripts")]
mod db;
#[cfg(feature = "scripts")]
mod host;
#[cfg(all(test, feature = "scripts"))]
mod tests;

#[cfg(feature = "scripts")]
pub use host::{ResAction, ResPlayer, ResourceHost, ScriptWorld};

/// Without the `scripts` feature (in-process hosts): no resources run.
#[cfg(not(feature = "scripts"))]
mod off {
    use std::path::PathBuf;
    use std::time::Instant;

    #[derive(Clone, Debug, Default, PartialEq)]
    pub struct ResPlayer {
        pub id: u16,
        pub name: String,
        pub key: String,
        pub dimension: u32,
        pub pos: Option<[f32; 3]>,
        pub admin: bool,
        pub runs_scripts: bool,
        pub fetches: bool,
        pub seen: Option<(Instant, u16, u8)>,
    }

    #[derive(Clone, Debug, PartialEq)]
    pub enum ResAction {
        Notice { to: u16, text: String },
        Line { to: Option<u16>, text: String },
        Kick { id: u16, reason: String },
        Console(String),
        World { hour: u8, minute: u8, weather: i32, frozen: bool },
        Dimension { id: u16, dimension: u32 },
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    pub struct ScriptWorld {
        pub hour: u8,
        pub minute: u8,
        pub weather: i32,
        pub frozen: bool,
    }

    pub struct ResourceHost;

    impl ResourceHost {
        pub fn new(_dir: Option<PathBuf>, _db_dir: Option<PathBuf>, _logger: crate::Logger) -> Self {
            Self
        }
        pub fn is_active(&self) -> bool {
            false
        }
        pub fn set_players(&mut self, _p: Vec<ResPlayer>) {}
        pub fn set_world(&mut self, _w: Option<ScriptWorld>) {}
        pub fn take_actions(&mut self) -> Vec<ResAction> {
            Vec::new()
        }
        pub fn start_all(&mut self) {}
        pub fn start(&mut self, _name: &str) -> Result<(), String> {
            Err("this build has no script support".into())
        }
        pub fn stop(&mut self, _name: &str) -> bool {
            false
        }
        pub fn stop_all(&mut self) {}
        pub fn folders(&self) -> Vec<String> {
            Vec::new()
        }
        pub fn list(&self) -> Vec<String> {
            vec!["This build has no script support".into()]
        }
        pub fn on_join(&mut self, _p: &ResPlayer) {}
        pub fn on_leave(&mut self, _p: &ResPlayer) {}
        pub fn on_death(&mut self, _victim: u16, _killer: u16, _weapon: u32) {}
        pub fn command(&mut self, _source: u16, _cmd: &str, _args: &str) -> Option<()> {
            None
        }
        pub fn on_client_line(&mut self, _sender: u16, _line: &str, _now: Instant) {}
        pub fn tick(&mut self, _now: Instant) {}
        pub fn file_by_hash(&self, _hash: &[u8; 32]) -> Option<&[u8]> {
            None
        }
    }
}
#[cfg(not(feature = "scripts"))]
pub use off::{ResAction, ResPlayer, ResourceHost, ScriptWorld};
