// SPDX-License-Identifier: GPL-3.0-or-later
//! Persistent configuration (`mp.ini`) for GotTwoApples MP.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use vicelink_mp_proto::MAX_NAME_BYTES;
use vicelink_mp_server::{DEFAULT_MAX_PLAYERS, DEFAULT_PORT, config::MAX_PLAYERS_LIMIT};
use vicelink_mp_ui::{MAX_OFFSET_PCT, MIN_OFFSET_PCT, MenuAnchor, MenuPlacement};

/// Default menu toggle virtual-key code: `VK_F11` (`0x7A`), free in LarpCity v1.2.4 and Trainer.
pub const DEFAULT_MENU_KEY_VK: u32 = 0x7A;
/// Default chat key: `]` (`VK_OEM_6`; T opens the phone).
pub const DEFAULT_CHAT_KEY_VK: u32 = 0xDD;
/// Console key (0.20.0): the key left of 1 (` on US keyboards, ذ on Arabic ones). F1 opens it too.
pub const DEFAULT_CONSOLE_KEY_VK: u32 = 0xC0;
/// Hold to show the scoreboard (0.5.0): the key left of 1 (` on US keyboards, VK_OEM_3).
pub const DEFAULT_SCOREBOARD_KEY_VK: u32 = 0xC0;
/// Push-to-talk (0.5.0): `N`.
pub const DEFAULT_VOICE_KEY_VK: u32 = 0x4E;
/// Aim at a player and press (0.7.0): their page opens (Challenge to 1v1, Teleport, Friend): `G`.
pub const DEFAULT_INTERACT_KEY_VK: u32 = 0x47;
/// Answer a 1v1 invite (0.7.0): `Y` accepts, `X` declines (N is voice).
pub const DEFAULT_DUEL_ACCEPT_KEY_VK: u32 = 0x59;
pub const DEFAULT_DUEL_DECLINE_KEY_VK: u32 = 0x58;
/// Default key that takes the Vice Link phone out (`F2`, 0.25.0).
pub const DEFAULT_PHONE_KEY_VK: u32 = 0x71;
/// `U`: next seat in the car (0.26.0). Free in LarpCity's default controls.
pub const DEFAULT_SEAT_KEY_VK: u32 = 0x55;
/// Default debug key for re-running the Phase 0 skeleton diagnostic probe (`VK_HOME`, off LarpCity F5/F7-F10).
pub const DEFAULT_SKELETON_PROBE_KEY_VK: u32 = 0x24;
/// Default debug key for cycling the Phase 1 mirror ped model (`VK_DELETE`, off LarpCity F5/F7-F10).
pub const DEFAULT_MIRROR_MODEL_KEY_VK: u32 = 0x2E;
/// Default debug key for dumping the local player's full skeleton JSON (`VK_INSERT`, off LarpCity F5/F7-F10).
pub const DEFAULT_SKELETON_DUMP_KEY_VK: u32 = 0x2D;
/// Default player display name.
pub const DEFAULT_PLAYER_NAME: &str = "Player";
/// Default public server list (master) base URL.
/// Vice Link's own list and account service (Cloudflare Worker, `cloud/`).
pub const DEFAULT_MASTER_URL: &str = "https://vicelink.vicelink-mp.workers.dev";
/// Earlier default addresses: a saved copy of one moves to [`DEFAULT_MASTER_URL`].
const OLD_DEFAULT_MASTER_URLS: [&str; 2] = ["https://servers.hykits.club", "https://vicelink.vicelink-cloud.workers.dev"];

/// Process-wide live `empty_world` setting shared between `mp.ini` load / MP Settings menu and
/// [`crate::sync::empty_world::EmptyWorldModule`] so mid-session toggles take effect on the next
/// game tick with zero locks.
static EMPTY_WORLD_LIVE: AtomicBool = AtomicBool::new(true);

/// Process-wide live `[sync] pose_sync` setting (default `true`, on by default in MP).
static POSE_SYNC_LIVE: AtomicBool = AtomicBool::new(true);

/// Live `light_world`: with Empty World on, clear only traffic (0.5.0).
static LIGHT_WORLD_LIVE: AtomicBool = AtomicBool::new(true);

#[inline]
pub fn set_live_light_world(enabled: bool) {
    LIGHT_WORLD_LIVE.store(enabled, Ordering::Release);
}

/// `true`: Empty World keeps parked cars and people on foot (shops, gang spots) and stops only
/// traffic and wandering pedestrians.
#[inline]
pub fn live_light_world() -> bool {
    LIGHT_WORLD_LIVE.load(Ordering::Acquire)
}

/// Updates the live `empty_world` toggle read on the game thread.
#[inline]
pub fn set_live_empty_world(enabled: bool) {
    EMPTY_WORLD_LIVE.store(enabled, Ordering::Release);
}

/// Reads the live `empty_world` toggle (`true` by default). Always off in a co-op session.
#[inline]
pub fn live_empty_world() -> bool {
    EMPTY_WORLD_LIVE.load(Ordering::Acquire) && !crate::coop::active()
}

/// Updates the live `[sync] pose_sync` toggle read on the game thread.
#[inline]
pub fn set_live_pose_sync(enabled: bool) {
    POSE_SYNC_LIVE.store(enabled, Ordering::Release);
}

/// Reads the live `[sync] pose_sync` toggle (`true` by default).
#[inline]
pub fn live_pose_sync() -> bool {
    POSE_SYNC_LIVE.load(Ordering::Acquire)
}

// LarpCity GameInput shared-page button bits (`0x5A52_4F58_0000`, S2 §4.2).
pub const LARP_BTN_A: u32 = 0x0004;
pub const LARP_BTN_B: u32 = 0x0008;
pub const LARP_BTN_DPAD_UP: u32 = 0x0040;
pub const LARP_BTN_DPAD_DOWN: u32 = 0x0080;
pub const LARP_BTN_DPAD_LEFT: u32 = 0x0100;
pub const LARP_BTN_DPAD_RIGHT: u32 = 0x0200;
pub const LARP_BTN_LB: u32 = 0x0400;
pub const LARP_BTN_RB: u32 = 0x0800;

// XInput `wButtons` bits (fallback when LarpCity shared page is absent).
pub const XINPUT_BTN_DPAD_UP: u16 = 0x0001;
pub const XINPUT_BTN_DPAD_DOWN: u16 = 0x0002;
pub const XINPUT_BTN_DPAD_LEFT: u16 = 0x0004;
pub const XINPUT_BTN_DPAD_RIGHT: u16 = 0x0008;
pub const XINPUT_BTN_LB: u16 = 0x0100;
pub const XINPUT_BTN_RB: u16 = 0x0200;
pub const XINPUT_BTN_A: u16 = 0x1000;
pub const XINPUT_BTN_B: u16 = 0x2000;

/// Controller chord used to toggle the MP menu (all supported chords sit inside `LARP_HELD_BUTTONS = 0x0FCC`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PadCombo {
    /// Default: `RB + D-pad Right` (symmetric with Trainer's `RB + D-pad Left`).
    #[default]
    RbDpadRight,
    /// Alternate: `LB + D-pad Right` (avoids ViceHook `ViceMenu.asi`).
    LbDpadRight,
    /// `RB + D-pad Left`.
    RbDpadLeft,
    /// `LB + D-pad Left`.
    LbDpadLeft,
    /// Controller toggle disabled.
    None,
}

impl PadCombo {
    pub fn parse(raw: &str) -> Option<Self> {
        let norm: String = raw
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .map(|c| c.to_ascii_lowercase())
            .collect();
        match norm.as_str() {
            "rbdpadright" | "r1dpadright" | "rbright" | "default" => Some(Self::RbDpadRight),
            "lbdpadright" | "l1dpadright" | "lbright" => Some(Self::LbDpadRight),
            "rbdpadleft" | "r1dpadleft" | "rbleft" => Some(Self::RbDpadLeft),
            "lbdpadleft" | "l1dpadleft" | "lbleft" => Some(Self::LbDpadLeft),
            "none" | "off" | "disabled" | "0" => Some(Self::None),
            _ => None,
        }
    }

    pub const fn as_ini_str(self) -> &'static str {
        match self {
            Self::RbDpadRight => "RB+DpadRight",
            Self::LbDpadRight => "LB+DpadRight",
            Self::RbDpadLeft => "RB+DpadLeft",
            Self::LbDpadLeft => "LB+DpadLeft",
            Self::None => "None",
        }
    }

    /// Button bitmask in LarpCity's unified GameInput layout (`page.buttons`).
    pub const fn larp_mask(self) -> u32 {
        match self {
            Self::RbDpadRight => LARP_BTN_RB | LARP_BTN_DPAD_RIGHT,
            Self::LbDpadRight => LARP_BTN_LB | LARP_BTN_DPAD_RIGHT,
            Self::RbDpadLeft => LARP_BTN_RB | LARP_BTN_DPAD_LEFT,
            Self::LbDpadLeft => LARP_BTN_LB | LARP_BTN_DPAD_LEFT,
            Self::None => 0,
        }
    }

    /// Button bitmask in XInput `wButtons` layout.
    pub const fn xinput_mask(self) -> u16 {
        match self {
            Self::RbDpadRight => XINPUT_BTN_RB | XINPUT_BTN_DPAD_RIGHT,
            Self::LbDpadRight => XINPUT_BTN_LB | XINPUT_BTN_DPAD_RIGHT,
            Self::RbDpadLeft => XINPUT_BTN_RB | XINPUT_BTN_DPAD_LEFT,
            Self::LbDpadLeft => XINPUT_BTN_LB | XINPUT_BTN_DPAD_LEFT,
            Self::None => 0,
        }
    }
}

/// Persisted settings stored in `<dll dir>\ViceLink\mp.ini`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MpConfig {
    pub player_name: String,
    /// Win32 virtual-key code for toggling the MP menu (default `0x7A` = `F11`).
    pub menu_key: u32,
    /// Controller toggle chord (default `RB+DpadRight`).
    pub pad_combo: PadCombo,
    /// Allow HUD rendering (default `true`).
    pub show_hud: bool,
    /// Enable 5-second `profile.log` telemetry (default `false`).
    pub profile: bool,
    /// Force Empty World (no ambient traffic or pedestrians) while in an MP session (default `true`).
    pub empty_world: bool,
    /// With `empty_world`: keep shops, gang spots and parked cars; stop only traffic (0.5.0).
    pub light_world: bool,
    /// Key that opens the chat box while in a session (default `]`).
    pub chat_key: u32,
    /// Key that drops the console while in a session (default the key left of 1; F1 always).
    pub console_key: u32,
    /// Held: the scoreboard shows (0 = off).
    pub scoreboard_key: u32,
    /// Proximity voice on (0.5.0).
    pub voice: bool,
    /// Held: your microphone is on (0 = never talk, only listen).
    pub voice_key: u32,
    /// `false`: hold the key to talk. `true`: a press turns the mic on, the next press off.
    pub voice_toggle: bool,
    /// Voice playback volume, percent (0..=200).
    pub voice_volume: u8,
    /// Aimed-at player's page (0 = off).
    pub interact_key: u32,
    /// Duel invite sound: 0 = Vice Link chime, n = game sound n (`sound::GAME_SOUNDS`).
    pub invite_sound: u8,
    /// Accept / decline a 1v1 invite while its card shows (0 = chat only: /accept, /deny).
    pub duel_accept_key: u32,
    pub duel_decline_key: u32,
    /// The mod's own sounds: countdowns, kills, results, messages (default `true`, 0.25.0).
    pub mod_sounds: bool,
    /// Takes the Vice Link phone out and puts it away (0.25.0).
    pub phone_key: u32,
    /// Moves our player to the next free seat of the car (0.26.0).
    pub seat_key: u32,
    /// Lets the game's own phone out on a server (default `false`: its Contacts app closes the
    /// game outside the story). For testing the game's phone only.
    pub game_phone_test: bool,
    /// The character holds the game's phone while the Vice Link phone is out, ours drawn over
    /// its screen (default `false` until proven in the game).
    pub phone_in_hand: bool,
    /// Show other players' names above their heads (default `true`).
    pub nameplates: bool,
    /// Show other players on the map and radar at any distance (default `true`).
    pub player_blips: bool,
    /// The menus and HUD in Arabic (`language = ar`); English by default.
    pub arabic: bool,
    /// On-screen anchor preset for the F11 MP menu (default `Left`).
    pub ui_anchor: MenuAnchor,
    /// Horizontal offset from anchor in percent of screen width (`-40..=40`, default `0`).
    pub ui_offset_x: i8,
    /// Vertical offset from anchor in percent of screen height (`-40..=40`, default `-25`).
    pub ui_offset_y: i8,
    /// Where the Server Browser sits (default `Center`, 0.20.0).
    pub browser_anchor: MenuAnchor,
    /// Server Browser size, percent of full (default 90, 0.20.0).
    pub browser_size: u8,
    /// List hosted session in public server browser.
    pub public: bool,
    /// Route hosted session through Cloudflare Tunnel to hide host IP (default `true`).
    pub use_tunnel: bool,
    /// UDP port used when hosting an in-process server (default `27460`).
    pub server_port: u16,
    /// Maximum simultaneous players when hosting (default `8`).
    pub max_players: u8,
    /// When hosting, let players damage and kill each other (default `false`).
    pub pvp: bool,
    /// When hosting, 1v1 rules: kills that win (default 10), time limit in minutes (0 = none,
    /// default 30) and arena radius in metres (default 60).
    pub duel_first_to: u8,
    pub duel_minutes: u16,
    pub duel_arena_m: u16,
    /// Duelists fight with the weapons they carry (true) or both get the server's duel set.
    pub duel_own_weapons: bool,
    /// When hosting, shared NPCs and zones (0.8.0; default `true` since 0.13.0).
    pub npc_sync: bool,
    /// Host a co-op server (0.17.0): story world on, Jason and Lucia one player each.
    pub coop: bool,
    /// When hosting (0.19.0): players may use the free tools (weapons, cars, waypoint teleport).
    pub free_tools: bool,
    /// Our random friend id (`friend_key`, hex); generated on first start.
    pub friend_key: u64,
    /// Saved friends (`friends = Name#1234=<id hex>, ...`).
    pub friends: Vec<crate::friends::Friend>,
    /// Password joiners must enter for the server we host (empty = open).
    pub server_password: String,
    /// When hosting a public session (0.20.0): one line for the server list (up to 200
    /// characters, empty = none).
    pub server_description: String,
    /// Password sent when joining someone else's server (empty = none).
    pub join_password: String,
    /// Last address/link entered in "Join by Link or Address".
    pub last_server: String,
    /// Server Browser stars (0.20.0): addresses, at most [`MAX_FAVOURITES`]. Never a password.
    pub favourite_servers: Vec<String>,
    /// The newest servers joined from the browser, newest first, at most [`MAX_RECENT`].
    pub recent_servers: Vec<String>,
    /// Base URL of the public server list service (no trailing slash).
    pub master_url: String,
    /// `[sync]` Enable networked 1:1 on-foot skeleton pose sync (default `true`).
    pub pose_sync: bool,
    /// `[sync]` Police and wanted levels while in a session (default `false`: no police).
    pub police: bool,
    /// `[sync]` Random street events (muggers, frisks ...) while in a session (default `false`).
    pub random_events: bool,
    /// `[sync]` Random trains while in a session (default `true`; `false` = no new trains).
    pub trains: bool,
    /// `[sync]` Copies play the real get-in animation near the car (default `true`).
    pub enter_vehicle_anim: bool,
    /// `[debug]` Phase 0 read-only `crSkeleton` diagnostic probe (default `false`).
    pub skeleton_probe: bool,
    /// `[debug]` Phase 1 local "mirror-bones" test ped (default `false`).
    pub mirror_ped: bool,
    /// `[debug]` Optional model override for the mirror ped (`""` / `"same"`, `"jason"`,
    /// `"lucia"`, `"other"`, or hex/decimal 64-bit model hash `0x...`).
    pub mirror_model: String,
    /// `[debug]` Virtual-key code to re-run Phase 0 skeleton checks on demand (default `Home` / `0x24`).
    pub skeleton_probe_key: u32,
    /// `[debug]` Virtual-key code to cycle the mirror ped's model live (default `Delete` / `0x2E`).
    pub mirror_model_key: u32,
    /// `[debug]` Virtual-key code to dump local player's full skeleton JSON (default `Insert` / `0x2D`).
    pub skeleton_dump_key: u32,
    /// `[debug]` Opt-in to legacy `DirectLocal` cross-model retargeting (default `false` = `RestNormalized`).
    pub pose_direct_local: bool,
}

impl Default for MpConfig {
    fn default() -> Self {
        Self {
            player_name: DEFAULT_PLAYER_NAME.into(),
            menu_key: DEFAULT_MENU_KEY_VK,
            pad_combo: PadCombo::RbDpadRight,
            show_hud: true,
            profile: false,
            empty_world: true,
            light_world: true,
            chat_key: DEFAULT_CHAT_KEY_VK,
            console_key: DEFAULT_CONSOLE_KEY_VK,
            scoreboard_key: DEFAULT_SCOREBOARD_KEY_VK,
            voice: true,
            voice_key: DEFAULT_VOICE_KEY_VK,
            voice_toggle: false,
            voice_volume: 100,
            interact_key: DEFAULT_INTERACT_KEY_VK,
            invite_sound: 1,
            duel_accept_key: DEFAULT_DUEL_ACCEPT_KEY_VK,
            duel_decline_key: DEFAULT_DUEL_DECLINE_KEY_VK,
            mod_sounds: true,
            phone_key: DEFAULT_PHONE_KEY_VK,
            seat_key: DEFAULT_SEAT_KEY_VK,
            game_phone_test: false,
            phone_in_hand: false,
            nameplates: true,
            player_blips: true,
            arabic: false,
            ui_anchor: MenuAnchor::Left,
            ui_offset_x: 0,
            ui_offset_y: -25,
            browser_anchor: MenuAnchor::Center,
            browser_size: 90,
            public: false,
            use_tunnel: true,
            server_port: DEFAULT_PORT,
            max_players: DEFAULT_MAX_PLAYERS,
            duel_first_to: 10,
            duel_minutes: 30,
            duel_arena_m: 60,
            npc_sync: true,
            coop: false,
            free_tools: true,
            duel_own_weapons: true,
            pvp: true,
            server_password: String::new(),
            server_description: String::new(),
            join_password: String::new(),
            friend_key: 0,
            friends: Vec::new(),
            last_server: String::new(),
            favourite_servers: Vec::new(),
            recent_servers: Vec::new(),
            master_url: DEFAULT_MASTER_URL.into(),
            pose_sync: true,
            police: false,
            random_events: false,
            trains: true,
            enter_vehicle_anim: true,
            skeleton_probe: false,
            mirror_ped: false,
            mirror_model: String::new(),
            skeleton_probe_key: DEFAULT_SKELETON_PROBE_KEY_VK,
            mirror_model_key: DEFAULT_MIRROR_MODEL_KEY_VK,
            skeleton_dump_key: DEFAULT_SKELETON_DUMP_KEY_VK,
            pose_direct_local: false,
        }
    }
}

impl MpConfig {
    /// Returns `true` if either Phase 0 (`skeleton_probe`) or Phase 1 (`mirror_ped`) debug mode
    /// is enabled. When `false`, zero `skin_mtx_*` hooks or pose-tick callbacks are installed.
    #[inline]
    pub const fn any_pose_debug_enabled(&self) -> bool {
        self.skeleton_probe || self.mirror_ped
    }
    /// Returns the combined on-screen [`MenuPlacement`] configured by `ui_anchor` and offsets.
    #[inline]
    pub fn menu_placement(&self) -> MenuPlacement {
        MenuPlacement::new(self.ui_anchor, self.ui_offset_x, self.ui_offset_y)
    }

    /// Parses `mp.ini` contents, applying defaults for any missing or malformed keys.
    pub fn parse_ini(text: &str) -> Self {
        let mut cfg = Self::default();
        for raw_line in text.lines() {
            let line = raw_line.trim();
            if line.is_empty()
                || line.starts_with('#')
                || line.starts_with(';')
                || (line.starts_with('[') && line.ends_with(']'))
            {
                continue;
            }
            let Some((raw_k, raw_v)) = line.split_once('=') else {
                continue;
            };
            let key = raw_k.trim().to_ascii_lowercase();
            let val = strip_inline_comment(raw_v).trim();
            match key.as_str() {
                "player_name" | "name" => {
                    cfg.player_name = sanitize_player_name(val);
                }
                "menu_key" | "open_key" => {
                    if let Some(vk) = parse_vk(val) {
                        cfg.menu_key = vk;
                    }
                }
                "pad_combo" | "controller_combo" => {
                    if let Some(combo) = PadCombo::parse(val) {
                        cfg.pad_combo = combo;
                    }
                }
                "show_hud" => {
                    if let Some(b) = parse_bool(val) {
                        cfg.show_hud = b;
                    }
                }
                "profile" | "profiler" => {
                    if let Some(b) = parse_bool(val) {
                        cfg.profile = b;
                    }
                }
                "empty_world" => {
                    if let Some(b) = parse_bool(val) {
                        cfg.empty_world = b;
                    }
                }
                "light_world" => {
                    if let Some(b) = parse_bool(val) {
                        cfg.light_world = b;
                    }
                }
                "chat_key" => {
                    if let Some(vk) = parse_vk(val) {
                        cfg.chat_key = vk;
                    }
                }
                "console_key" => {
                    if let Some(vk) = parse_vk(val) {
                        cfg.console_key = vk;
                    }
                }
                "scoreboard_key" => {
                    if let Some(vk) = parse_vk(val) {
                        cfg.scoreboard_key = vk;
                    }
                }
                "voice" => {
                    if let Some(b) = parse_bool(val) {
                        cfg.voice = b;
                    }
                }
                "voice_mode" => match val.trim().to_ascii_lowercase().as_str() {
                    "toggle" | "open" => cfg.voice_toggle = true,
                    "hold" | "ptt" => cfg.voice_toggle = false,
                    _ => {}
                },
                "voice_key" => {
                    if let Some(vk) = parse_vk(val) {
                        cfg.voice_key = vk;
                    }
                }
                "interact_key" => {
                    if let Some(vk) = parse_vk(val) {
                        cfg.interact_key = vk;
                    }
                }
                "invite_sound" => {
                    if let Ok(n) = val.parse::<u8>() {
                        cfg.invite_sound = n.min(crate::sound::GAME_SOUNDS.len() as u8);
                    }
                }
                "duel_accept_key" => {
                    if let Some(vk) = parse_vk(val) {
                        cfg.duel_accept_key = vk;
                    }
                }
                "duel_decline_key" => {
                    if let Some(vk) = parse_vk(val) {
                        cfg.duel_decline_key = vk;
                    }
                }
                "voice_volume" => {
                    if let Ok(v) = val.trim().parse::<u16>() {
                        cfg.voice_volume = v.min(200) as u8;
                    }
                }
                "nameplates" => {
                    if let Some(b) = parse_bool(val) {
                        cfg.nameplates = b;
                    }
                }
                "mod_sounds" => {
                    if let Some(b) = parse_bool(val) {
                        cfg.mod_sounds = b;
                    }
                }
                "phone_key" => {
                    if let Some(vk) = parse_vk(val) {
                        cfg.phone_key = vk;
                    }
                }
                "seat_key" => {
                    if let Some(vk) = parse_vk(val) {
                        cfg.seat_key = vk;
                    }
                }
                "phone_in_hand" => {
                    if let Some(b) = parse_bool(val) {
                        cfg.phone_in_hand = b;
                    }
                }
                "game_phone_test" => {
                    if let Some(b) = parse_bool(val) {
                        cfg.game_phone_test = b;
                    }
                }
                "player_blips" => {
                    if let Some(b) = parse_bool(val) {
                        cfg.player_blips = b;
                    }
                }
                "language" => match val.trim().to_ascii_lowercase().as_str() {
                    "ar" | "arabic" => cfg.arabic = true,
                    "en" | "english" => cfg.arabic = false,
                    _ => {}
                },
                "ui_anchor" | "menu_anchor" | "menu_position" => {
                    if let Some(anchor) = MenuAnchor::parse(val) {
                        cfg.ui_anchor = anchor;
                    }
                }
                "browser_anchor" => {
                    if let Some(anchor) = MenuAnchor::parse(val) {
                        cfg.browser_anchor = anchor;
                    }
                }
                "browser_size" => {
                    if let Ok(n) = val.trim().parse::<u8>() {
                        cfg.browser_size = n.clamp(60, 100);
                    }
                }
                "ui_offset_x" | "menu_offset_x" => {
                    if let Some(pct) = parse_offset_pct(val) {
                        cfg.ui_offset_x = pct;
                    }
                }
                "ui_offset_y" | "menu_offset_y" => {
                    if let Some(pct) = parse_offset_pct(val) {
                        cfg.ui_offset_y = pct;
                    }
                }
                "public" | "public_server" => {
                    if let Some(b) = parse_bool(val) {
                        cfg.public = b;
                    }
                }
                "use_tunnel" | "cloudflare_tunnel" => {
                    if let Some(b) = parse_bool(val) {
                        cfg.use_tunnel = b;
                    }
                }
                "port" | "server_port" => {
                    if let Ok(p) = val.parse::<u16>()
                        && p != 0
                    {
                        cfg.server_port = p;
                    }
                }
                // 0.13.0: players hurt each other by default; the old `pvp` key (saved `false` by
                // every older version) is no longer read so everyone starts with it on once.
                "players_hurt_each_other" => {
                    if let Some(b) = parse_bool(val) {
                        cfg.pvp = b;
                    }
                }
                "duel_first_to" => {
                    if let Ok(n) = val.parse::<u8>() {
                        cfg.duel_first_to = n.clamp(1, 50);
                    }
                }
                "duel_minutes" => {
                    if let Ok(n) = val.parse::<u16>() {
                        cfg.duel_minutes = n.min(120);
                    }
                }
                "duel_arena_m" => {
                    if let Ok(n) = val.parse::<u16>() {
                        cfg.duel_arena_m = n.clamp(20, 300);
                    }
                }
                "duel_weapons" => cfg.duel_own_weapons = !val.eq_ignore_ascii_case("set"),
                // 0.9.0: renamed so every saved `npc_sync = true` (the 0.8.0 default) turns off;
                // the old key is read and ignored.
                // 0.13.0: on by default; renamed again so every saved `shared_npcs = false` (the
                // 0.9.0 to 0.12.0 default) starts on once. Both old keys are read and ignored.
                "npc_sync" | "shared_npcs" => {}
                "coop" => {
                    if let Some(b) = parse_bool(val) {
                        cfg.coop = b;
                    }
                }
                "free_tools" => {
                    if let Some(b) = parse_bool(val) {
                        cfg.free_tools = b;
                    }
                }
                "shared_people" => {
                    if let Some(b) = parse_bool(val) {
                        cfg.npc_sync = b;
                    }
                }
                "max_players" => {
                    if let Ok(n) = val.parse::<u8>()
                        && n >= 1
                    {
                        cfg.max_players = n.clamp(1, MAX_PLAYERS_LIMIT);
                    }
                }
                "last_server" => {
                    cfg.last_server = sanitize_server_address(val);
                }
                "password" | "server_password" => cfg.server_password = sanitize_password(val),
                "server_description" => {
                    cfg.server_description =
                        crate::master::sanitize_display_text(val, vicelink_mp_proto::listing::MAX_DESCRIPTION_CHARS);
                }
                "join_password" => cfg.join_password = sanitize_password(val),
                "favourite_servers" => cfg.favourite_servers = parse_server_list(val, MAX_FAVOURITES),
                "recent_servers" => cfg.recent_servers = parse_server_list(val, MAX_RECENT),
                "friend_key" => cfg.friend_key = u64::from_str_radix(val.trim(), 16).unwrap_or(0),
                "friends" => cfg.friends = crate::friends::parse_list(val),
                "master_url" => {
                    cfg.master_url = sanitize_master_url(val);
                }
                "pose_sync" => {
                    if let Some(b) = parse_bool(val) {
                        cfg.pose_sync = b;
                    }
                }
                "police" => {
                    if let Some(b) = parse_bool(val) {
                        cfg.police = b;
                    }
                }
                "enter_vehicle_anim" => {
                    if let Some(b) = parse_bool(val) {
                        cfg.enter_vehicle_anim = b;
                    }
                }
                "random_events" => {
                    if let Some(b) = parse_bool(val) {
                        cfg.random_events = b;
                    }
                }
                "trains" => {
                    if let Some(b) = parse_bool(val) {
                        cfg.trains = b;
                    }
                }
                "skeleton_probe" | "debug_skeleton_probe" => {
                    if let Some(b) = parse_bool(val) {
                        cfg.skeleton_probe = b;
                    }
                }
                "mirror_ped" | "debug_mirror_ped" => {
                    if let Some(b) = parse_bool(val) {
                        cfg.mirror_ped = b;
                    }
                }
                "mirror_model" | "debug_mirror_model" => {
                    cfg.mirror_model = sanitize_mirror_model(val);
                }
                "skeleton_probe_key" => {
                    if let Some(vk) = parse_vk(val) {
                        cfg.skeleton_probe_key = vk;
                    }
                }
                "mirror_model_key" | "mirror_cycle_key" => {
                    if let Some(vk) = parse_vk(val) {
                        cfg.mirror_model_key = vk;
                    }
                }
                "skeleton_dump_key" | "pose_dump_key" => {
                    if let Some(vk) = parse_vk(val) {
                        cfg.skeleton_dump_key = vk;
                    }
                }
                "pose_direct_local" | "mirror_direct_local" => {
                    if let Some(b) = parse_bool(val) {
                        cfg.pose_direct_local = b;
                    }
                }
                _ => {}
            }
        }
        cfg
    }

    /// [`Self::to_ini_string`] for the log, which players send to others: the friend key, the
    /// friends list, the join and host passwords and the last server's address are hidden.
    pub fn to_log_string(&self) -> String {
        self.to_ini_string()
            .lines()
            .map(|l| match l.split_once('=') {
                Some((k, _)) if ["friend_key", "friends", "join_password", "password", "last_server", "favourite_servers", "recent_servers"].contains(&k.trim()) => format!("{}= <hidden>", k),
                _ => l.to_owned(),
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Formats this config as a clean, human-editable `mp.ini` file.
    pub fn to_ini_string(&self) -> String {
        let mut out = String::with_capacity(512);
        out.push_str("# Vice Link (multiplayer) configuration\r\n");
        out.push_str("[mp]\r\n");
        out.push_str(&format!("player_name = {}\r\n", self.player_name));
        out.push_str(&format!(
            "menu_key = 0x{:02X} ; {}\r\n",
            self.menu_key,
            vk_display_name(self.menu_key)
        ));
        out.push_str(&format!("pad_combo = {}\r\n", self.pad_combo.as_ini_str()));
        out.push_str(&format!("show_hud = {}\r\n", self.show_hud));
        out.push_str(&format!("profile = {}\r\n", self.profile));
        out.push_str(&format!("empty_world = {}\r\n", self.empty_world));
        out.push_str(&format!("light_world = {} ; true: only traffic goes, shops/gangs/parked cars stay\r\n", self.light_world));
        out.push_str(&format!(
            "chat_key = 0x{:02X} ; {}\r\n",
            self.chat_key,
            vk_display_name(self.chat_key)
        ));
        out.push_str(&format!("console_key = 0x{:02X} ; {} (F1 opens the console too)\r\n", self.console_key, vk_display_name(self.console_key)));
        out.push_str(&format!(
            "scoreboard_key = 0x{:02X} ; {} (hold)\r\n",
            self.scoreboard_key,
            vk_display_name(self.scoreboard_key)
        ));
        out.push_str(&format!("voice = {}\r\n", self.voice));
        out.push_str(&format!("voice_key = 0x{:02X} ; {} (hold to talk)\r\n", self.voice_key, vk_display_name(self.voice_key)));
        out.push_str(&format!("voice_volume = {} ; percent, 0-200\r\n", self.voice_volume));
        out.push_str(&format!("interact_key = 0x{:02X} ; {} (aim at a player: their page)\r\n", self.interact_key, vk_display_name(self.interact_key)));
        out.push_str(&format!("invite_sound = {} ; 1v1 invite sound: 0 = Vice Link chime, 1-{} = game sounds (pick by ear in Settings)\r\n", self.invite_sound, crate::sound::GAME_SOUNDS.len()));
        out.push_str(&format!("duel_accept_key = 0x{:02X} ; {} (accept a 1v1)\r\n", self.duel_accept_key, vk_display_name(self.duel_accept_key)));
        out.push_str(&format!("duel_decline_key = 0x{:02X} ; {} (decline a 1v1)\r\n", self.duel_decline_key, vk_display_name(self.duel_decline_key)));
        out.push_str(&format!(
            "voice_mode = {} ; hold: talk while the key is held, toggle: press on / press off\r\n",
            if self.voice_toggle { "toggle" } else { "hold" }
        ));
        out.push_str(&format!("mod_sounds = {} ; Vice Link's own sounds (countdowns, kills, results, messages)\r\n", self.mod_sounds));
        out.push_str(&format!("phone_key = 0x{:02X} ; {} (the Vice Link phone)\r\n", self.phone_key, vk_display_name(self.phone_key)));
        out.push_str(&format!("seat_key = 0x{:02X} ; {} (next seat in the car)\r\n", self.seat_key, vk_display_name(self.seat_key)));
        if self.phone_in_hand {
            out.push_str("phone_in_hand = true ; the character holds the game's phone while the Vice Link phone is out\r\n");
        }
        if self.game_phone_test {
            out.push_str("game_phone_test = true ; the game's own phone comes out on a server (testing only: its Contacts app closes the game)\r\n");
        }
        out.push_str(&format!("nameplates = {}\r\n", self.nameplates));
        out.push_str(&format!("player_blips = {}\r\n", self.player_blips));
        out.push_str(&format!("language = {} ; en or ar: the menus and HUD\r\n", if self.arabic { "ar" } else { "en" }));
        out.push_str(&format!(
            "ui_anchor = {} ; top-left, top-center, top-right, left, center, right, bottom-left, bottom-center, bottom-right\r\n",
            self.ui_anchor.as_ini_str()
        ));
        out.push_str(&format!(
            "ui_offset_x = {} ; -40..40 percent of screen width\r\n",
            self.ui_offset_x.clamp(MIN_OFFSET_PCT, MAX_OFFSET_PCT)
        ));
        out.push_str(&format!(
            "ui_offset_y = {} ; -40..40 percent of screen height\r\n",
            self.ui_offset_y.clamp(MIN_OFFSET_PCT, MAX_OFFSET_PCT)
        ));
        out.push_str(&format!("browser_anchor = {} ; where the Server Browser sits (same names as ui_anchor)\r\n", self.browser_anchor.as_ini_str()));
        out.push_str(&format!("browser_size = {} ; Server Browser size, 60..100 percent\r\n", self.browser_size.clamp(60, 100)));
        out.push_str(&format!("last_server = {}\r\n", self.last_server));
        out.push_str(&format!("join_password = {}\r\n", self.join_password));
        out.push_str(&format!("favourite_servers = {} ; Server Browser stars (addresses, space between)\r\n", self.favourite_servers.join(" ")));
        out.push_str(&format!("recent_servers = {} ; newest servers joined from the browser\r\n", self.recent_servers.join(" ")));
        out.push_str(&format!("friend_key = {:016x} ; your friend code: {} (keep this line to keep your code)\r\n", self.friend_key, crate::friends::code_of(&self.player_name, self.friend_key)));
        out.push_str(&format!("friends = {}\r\n", crate::friends::format_list(&self.friends)));
        out.push_str(&format!(
            "master_url = {}\r\n",
            self.master_url.trim_end_matches('/')
        ));
        out.push_str("\r\n[server]\r\n");
        out.push_str(&format!("public = {}\r\n", self.public));
        out.push_str(&format!("use_tunnel = {}\r\n", self.use_tunnel));
        out.push_str(&format!("port = {}\r\n", self.server_port));
        out.push_str(&format!("max_players = {}\r\n", self.max_players));
        out.push_str(&format!("players_hurt_each_other = {} ; when hosting: players can hurt and kill each other\r\n", self.pvp));
        out.push_str(&format!("duel_first_to = {} ; kills that win a 1v1\r\n", self.duel_first_to));
        out.push_str(&format!("duel_minutes = {} ; 1v1 time limit, 0 = none\r\n", self.duel_minutes));
        out.push_str(&format!("duel_arena_m = {} ; 1v1 arena radius in metres\r\n", self.duel_arena_m));
        out.push_str(&format!("shared_people = {} ; when hosting: players near each other see the same people\r\n", self.npc_sync));
        out.push_str(&format!("free_tools = {} ; when hosting: players may give themselves weapons, spawn cars and teleport to their waypoint\r\n", self.free_tools));
        out.push_str(&format!("coop = {} ; when hosting: co-op server (story world stays on, Jason and Lucia one player each)\r\n", self.coop));
        out.push_str(&format!("duel_weapons = {} ; own = each fights with what they carry, set = both get the server's duel weapons\r\n", if self.duel_own_weapons { "own" } else { "set" }));
        out.push_str(&format!("password = {} ; empty = anyone can join\r\n", self.server_password));
        out.push_str(&format!("server_description = {} ; when public: one line for the server list, up to 200 characters\r\n", self.server_description));
        out.push_str("\r\n[sync]\r\n");
        out.push_str(&format!("pose_sync = {}\r\n", self.pose_sync));
        out.push_str(&format!("police = {} ; false = no wanted level and no police in a session\r\n", self.police));
        out.push_str(&format!("random_events = {} ; false = no random street events (shops stay open)\r\n", self.random_events));
        out.push_str(&format!("trains = {} ; false = no random trains in a session\r\n", self.trains));
        out.push_str(&format!("enter_vehicle_anim = {} ; false = copies warp into cars\r\n", self.enter_vehicle_anim));
        out.push_str("\r\n[debug]\r\n");
        out.push_str(&format!("skeleton_probe = {}\r\n", self.skeleton_probe));
        out.push_str(&format!("mirror_ped = {}\r\n", self.mirror_ped));
        out.push_str(&format!("mirror_model = {}\r\n", self.mirror_model));
        out.push_str(&format!(
            "skeleton_probe_key = 0x{:02X} ; {}\r\n",
            self.skeleton_probe_key,
            vk_display_name(self.skeleton_probe_key)
        ));
        out.push_str(&format!(
            "mirror_model_key = 0x{:02X} ; {}\r\n",
            self.mirror_model_key,
            vk_display_name(self.mirror_model_key)
        ));
        out.push_str(&format!(
            "skeleton_dump_key = 0x{:02X} ; {}\r\n",
            self.skeleton_dump_key,
            vk_display_name(self.skeleton_dump_key)
        ));
        out.push_str(&format!(
            "pose_direct_local = {}\r\n",
            self.pose_direct_local
        ));
        out
    }

    /// Pushes the live (game-thread) toggles: Empty World, pose sync, nameplates, player blips.
    pub fn apply_live_toggles(&self) {
        set_live_empty_world(self.empty_world);
        set_live_light_world(self.light_world);
        crate::voice::set_enabled(self.voice);
        crate::voice::set_volume(self.voice_volume);
        crate::sync::combat::set_host_pvp_setting(self.pvp);
        set_live_pose_sync(self.pose_sync);
        crate::sync::world_rules::set_live(self.police, self.random_events, self.trains);
        crate::sync::players::seat::set_enter_anim_enabled(self.enter_vehicle_anim);
        crate::sync::markers::set_nameplates_enabled(self.nameplates);
        crate::sync::markers::set_player_blips_enabled(self.player_blips);
        crate::sound::set_enabled(self.mod_sounds);
        vicelink_mp_ui::i18n::set_arabic(self.arabic);
        crate::friends::set_my_id(self.friend_key);
        crate::friends::set_friends(self.friends.clone());
    }

    /// Loads `mp.ini` from `path`, creating it with defaults if missing.
    /// Returns `(config, created_default)`.
    pub fn load_or_create(path: &Path) -> (Self, bool) {
        if let Ok(text) = std::fs::read_to_string(path) {
            let mut cfg = Self::parse_ini(&text);
            if cfg.friend_key == 0 {
                cfg.friend_key = crate::friends::new_friend_id();
                let _ = cfg.save(path);
            }
            cfg.apply_live_toggles();
            return (cfg, false);
        }
        let mut cfg = Self::default();
        cfg.friend_key = crate::friends::new_friend_id();
        cfg.apply_live_toggles();
        let _ = cfg.save(path);
        (cfg, true)
    }

    /// Persists this config to `path`, creating parent directories as needed.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, self.to_ini_string())
    }
}

/// Sanitizes a player name: strips control characters, trims, clamps to `MAX_NAME_BYTES` UTF-8
/// bytes, and falls back to `"Player"` when empty.
pub fn sanitize_player_name(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .collect();
    if cleaned.is_empty() {
        return DEFAULT_PLAYER_NAME.into();
    }
    truncate_utf8_bytes(&cleaned, MAX_NAME_BYTES)
}

/// Sanitizes a saved server link/address (single line, no control chars, max 128 chars).
pub fn sanitize_server_address(raw: &str) -> String {
    let clean: String = raw
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(128)
        .collect();
    normalize_tunnel_link(&clean).unwrap_or(clean)
}

/// Sanitizes the master server base URL: strips control characters, trims whitespace and any
/// trailing `/`, falling back to [`DEFAULT_MASTER_URL`] when empty or the old GotTwoApples default.
pub fn sanitize_master_url(raw: &str) -> String {
    let clean: String = raw
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(256)
        .collect();
    let trimmed = clean.trim().trim_end_matches('/');
    if trimmed.is_empty() || OLD_DEFAULT_MASTER_URLS.iter().any(|o| trimmed.eq_ignore_ascii_case(o)) {
        DEFAULT_MASTER_URL.into()
    } else {
        trimmed.to_owned()
    }
}

/// Sanitizes `[debug] mirror_model` (single-line model name or 64-bit hex hash, max 64 chars).
pub fn sanitize_mirror_model(raw: &str) -> String {
    raw.trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(64)
        .collect()
}

/// Repairs a mistyped Cloudflare quick-tunnel link into `https://<name>.trycloudflare.com`:
/// missing scheme, missing/garbled `.com` (`name.trycloudflare`, `name.trycloudflare.co`),
/// a stray `:port` or path. Returns `None` for anything that isn't a trycloudflare link.
pub fn normalize_tunnel_link(raw: &str) -> Option<String> {
    let lower = raw.trim().to_ascii_lowercase();
    if !lower.contains("trycloudflare") {
        return None;
    }
    let rest = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"))
        .or_else(|| lower.strip_prefix("wss://"))
        .or_else(|| lower.strip_prefix("ws://"))
        .unwrap_or(&lower);
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = host.split(':').next().unwrap_or("");
    let name = host.split(".trycloudflare").next().unwrap_or("").trim_matches('.');
    let valid = !name.is_empty()
        && !name.contains('.')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    valid.then(|| format!("https://{name}.trycloudflare.com"))
}

fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> String {
    let mut end = 0usize;
    for (idx, ch) in s.char_indices() {
        let next = idx + ch.len_utf8();
        if next > max_bytes {
            break;
        }
        end = next;
    }
    s[..end].to_string()
}

/// Most Server Browser stars kept.
pub const MAX_FAVOURITES: usize = 32;
/// Servers the Recent chip remembers.
pub const MAX_RECENT: usize = 8;

/// Space-separated addresses, each cleaned like `last_server`; empty, duplicate and comment-like
/// ones dropped, at most `max`.
pub fn parse_server_list(raw: &str, max: usize) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for a in raw.split_whitespace().map(sanitize_server_address) {
        if !a.is_empty() && !a.starts_with([';', '#']) && !a.contains(char::is_whitespace) && !out.contains(&a) && out.len() < max {
            out.push(a);
        }
    }
    out
}

impl MpConfig {
    /// Stars or unstars `address`; returns whether it is a favourite now. A full list stars nothing more.
    pub fn toggle_favourite(&mut self, address: &str) -> bool {
        let a = sanitize_server_address(address);
        if let Some(i) = self.favourite_servers.iter().position(|f| *f == a) {
            self.favourite_servers.remove(i);
            return false;
        }
        if a.is_empty() || a.contains(char::is_whitespace) || self.favourite_servers.len() >= MAX_FAVOURITES {
            return false;
        }
        self.favourite_servers.push(a);
        true
    }

    /// `address` was just joined from the browser: first in Recent, the oldest beyond [`MAX_RECENT`] dropped.
    pub fn note_recent(&mut self, address: &str) {
        let a = sanitize_server_address(address);
        if a.is_empty() || a.contains(char::is_whitespace) {
            return;
        }
        self.recent_servers.retain(|r| *r != a);
        self.recent_servers.insert(0, a);
        self.recent_servers.truncate(MAX_RECENT);
    }
}

fn strip_inline_comment(raw: &str) -> &str {
    // Only treat `;` or `#` preceded by whitespace (or at start) as inline comments so URLs
    // containing `#` or `;` inside `last_server` are preserved intact.
    let bytes = raw.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if (b == b';' || b == b'#') && (i == 0 || bytes[i - 1].is_ascii_whitespace()) {
            return &raw[..i];
        }
    }
    raw
}

/// Server passwords: printable ASCII without spaces or ini comment characters, at most
/// [`vicelink_mp_proto::MAX_PASSWORD_BYTES`] bytes.
pub fn sanitize_password(raw: &str) -> String {
    raw.trim()
        .chars()
        .filter(|c| c.is_ascii_graphic() && !matches!(c, ';' | '#'))
        .take(vicelink_mp_proto::MAX_PASSWORD_BYTES)
        .collect()
}

pub fn parse_bool(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

fn parse_offset_pct(raw: &str) -> Option<i8> {
    let trimmed = raw.trim().trim_end_matches('%').trim();
    let v = trimmed.parse::<i16>().ok()?;
    Some(v.clamp(i16::from(MIN_OFFSET_PCT), i16::from(MAX_OFFSET_PCT)) as i8)
}

/// Parses a Win32 virtual-key code from hex (`0x7A`), decimal (`122`), or key name (`F11`, `F3`).
pub fn parse_vk(raw: &str) -> Option<u32> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    // A single letter or digit is that key (`T`, `y`, `7`).
    if s.len() == 1 && s.as_bytes()[0].is_ascii_alphanumeric() {
        return Some(u32::from(s.as_bytes()[0].to_ascii_uppercase()));
    }
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        let v = u32::from_str_radix(hex, 16).ok()?;
        return (1..=0xFE).contains(&v).then_some(v);
    }
    if let Ok(v) = s.parse::<u32>() {
        return (1..=0xFE).contains(&v).then_some(v);
    }
    let upper = s.to_ascii_uppercase();
    if let Some(fnum) = upper.strip_prefix('F')
        && let Ok(n) = fnum.parse::<u32>()
        && (1..=24).contains(&n)
    {
        return Some(0x70 + (n - 1));
    }
    match upper.as_str() {
        "INSERT" | "INS" => Some(0x2D),
        "DELETE" | "DEL" => Some(0x2E),
        "HOME" => Some(0x24),
        "END" => Some(0x23),
        "PAGEUP" | "PGUP" => Some(0x21),
        "PAGEDOWN" | "PGDN" => Some(0x22),
        _ => None,
    }
}

pub fn vk_display_name(vk: u32) -> String {
    if (0x70..=0x87).contains(&vk) {
        return format!("F{}", vk - 0x70 + 1);
    }
    if (0x30..=0x39).contains(&vk) || (0x41..=0x5A).contains(&vk) {
        return char::from(vk as u8).to_string();
    }
    if (0x60..=0x69).contains(&vk) {
        return format!("Num{}", vk - 0x60);
    }
    match vk {
        0x09 => "Tab".into(),
        0x13 => "Pause".into(),
        0x20 => "Space".into(),
        0x2C => "PrintScreen".into(),
        0x6A => "Num*".into(),
        0x6B => "Num+".into(),
        0x6D => "Num-".into(),
        0x6E => "Num.".into(),
        0x6F => "Num/".into(),
        0x91 => "ScrollLock".into(),
        0xBA => ";".into(),
        0xBB => "=".into(),
        0xBC => ",".into(),
        0xBD => "-".into(),
        0xBE => ".".into(),
        0xBF => "/".into(),
        0xC0 => "`".into(),
        0xDB => "[".into(),
        0xDC => "\\".into(),
        0xDD => "]".into(),
        0xDE => "'".into(),
        0x2D => "Insert".into(),
        0x2E => "Delete".into(),
        0x24 => "Home".into(),
        0x23 => "End".into(),
        0x21 => "PageUp".into(),
        0x22 => "PageDown".into(),
        _ => format!("0x{vk:02X}"),
    }
}

#[cfg(test)]
mod log_snapshot_tests {
    #[test]
    fn log_snapshot_hides_private_values() {
        let cfg = super::MpConfig { join_password: "pw123".into(), server_password: "hostpw9".into(), last_server: "203.0.113.9:27460".into(), friend_key: 0xabcdef, ..Default::default() };
        let s = cfg.to_log_string();
        for secret in ["pw123", "hostpw9", "203.0.113.9", "abcdef"] {
            assert!(!s.contains(secret), "{secret} leaked:\n{s}");
        }
        assert!(s.contains("friend_key = <hidden>") && s.contains("player_name"));
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn mistyped_tunnel_links_are_repaired() {
        let want = "https://example-words-for-a-tunnel.trycloudflare.com";
        for raw in [
            "example-words-for-a-tunnel.trycloudflare:27460",
            "example-words-for-a-tunnel.trycloudflare",
            "example-words-for-a-tunnel.trycloudflare.co",
            "https://example-words-for-a-tunnel.trycloudflare.com/",
            "  Example-Words-For-A-Tunnel.trycloudflare.com  ",
            "http://example-words-for-a-tunnel.trycloudflare.com:443/x",
        ] {
            assert_eq!(super::sanitize_server_address(raw), want, "{raw}");
        }
        assert_eq!(super::sanitize_server_address("203.0.113.5:27460"), "203.0.113.5:27460");
        assert_eq!(super::normalize_tunnel_link("trycloudflare.com"), None);
    }

    use super::*;
    use tempfile::tempdir;

    #[test]
    fn load_or_create_writes_defaults_and_roundtrips() {
        let dir = tempdir().expect("tempdir");
        let ini_path = dir.path().join("GotTwoApplesMP").join("mp.ini");
        assert!(!ini_path.exists());

        let (cfg, created) = MpConfig::load_or_create(&ini_path);
        assert!(created);
        assert!(ini_path.exists());
        assert_ne!(cfg.friend_key, 0, "a new install gets a random friend id");
        assert_eq!(MpConfig { friend_key: 0, ..cfg.clone() }, MpConfig::default());
        assert!(cfg.empty_world, "empty_world must default to true");
        assert_eq!(cfg.menu_key, 0x7A);
        assert_eq!(cfg.pad_combo, PadCombo::RbDpadRight);
        assert_eq!(cfg.pad_combo.larp_mask(), LARP_BTN_RB | LARP_BTN_DPAD_RIGHT);

        // Mutate every field, save, and reload.
        let edited = MpConfig {
            player_name: "Tide".into(),
            menu_key: 0x72, // F3
            pad_combo: PadCombo::LbDpadRight,
            show_hud: false,
            profile: true,
            empty_world: false,
            light_world: false,
            chat_key: 0x59,
            console_key: 0x71,
            scoreboard_key: 0x09,
            voice: false,
            voice_key: 0x56,
            voice_toggle: true,
            voice_volume: 150,
            interact_key: 0x45,
            duel_accept_key: 0x4A,
            duel_decline_key: 0x4B,
            mod_sounds: false,
            phone_key: 0x50,
            seat_key: 0x4F,
            game_phone_test: true,
            phone_in_hand: true,
            nameplates: false,
            player_blips: false,
            // Stays English: loading applies it to the whole overlay (and every test in this run).
            arabic: false,
            ui_anchor: MenuAnchor::TopRight,
            ui_offset_x: -10,
            ui_offset_y: 15,
            browser_anchor: MenuAnchor::TopCenter,
            browser_size: 70,
            public: true,
            use_tunnel: true,
            server_port: 27477,
            max_players: 16,
            pvp: true,
            duel_first_to: 5,
            duel_minutes: 0,
            duel_arena_m: 150,
            duel_own_weapons: false,
            invite_sound: 3,
            npc_sync: true,
            coop: false,
            free_tools: true,
            server_password: "hunter2".into(),
            server_description: "Story missions with friends, be nice".into(),
            join_password: "abc".into(),
            friend_key: 0x1234_5678_9abc_def0,
            friends: crate::friends::parse_list("sam#4821=00000002dfdc0c45, Kim#0007"),
            last_server: "https://demo-123.trycloudflare.com".into(),
            master_url: "https://custom.master.example".into(),
            pose_sync: false,
            police: true,
            random_events: true,
            trains: false,
            enter_vehicle_anim: false,
            skeleton_probe: true,
            mirror_ped: true,
            mirror_model: "0x6b13b6b43f959856".into(),
            skeleton_probe_key: 0x21, // PageUp
            mirror_model_key: 0x22,   // PageDown
            skeleton_dump_key: 0x23,  // End
            pose_direct_local: true,
            favourite_servers: vec!["1.2.3.4:7777".into(), "wss://a.example".into()],
            recent_servers: vec!["5.6.7.8:7777".into()],
        };
        edited.save(&ini_path).expect("save mp.ini");

        let (reloaded, created_again) = MpConfig::load_or_create(&ini_path);
        assert!(!created_again);
        assert_eq!(reloaded, edited);
        assert!(!reloaded.empty_world);
        assert!(!reloaded.nameplates && !reloaded.player_blips && !reloaded.mod_sounds);
        assert_eq!(reloaded.phone_key, 0x50, "phone_key round-trips");
        assert_eq!(reloaded.seat_key, 0x4F, "seat_key round-trips");
        assert!(reloaded.game_phone_test, "game_phone_test round-trips");
        assert!(reloaded.phone_in_hand, "phone_in_hand round-trips");
        assert_eq!(reloaded.chat_key, 0x59, "chat_key = Y round-trips");
        assert_eq!(reloaded.scoreboard_key, 0x09, "scoreboard_key round-trips");
        assert_eq!(super::parse_vk("t"), Some(0x54));
        assert_eq!(super::vk_display_name(0x54), "T");
        assert!(!live_empty_world());
        assert!(!live_pose_sync());
        set_live_empty_world(true);
        set_live_pose_sync(true);
    }

    #[test]
    fn shared_people_start_on_and_old_saved_keys_are_ignored() {
        assert!(MpConfig::default().npc_sync);
        assert!(MpConfig::parse_ini("shared_npcs = false\n").npc_sync, "0.12.0 saved default is ignored");
        assert!(MpConfig::parse_ini("npc_sync = false\n").npc_sync, "0.8.0 key is ignored");
        let off = MpConfig::parse_ini("shared_people = false\n");
        assert!(!off.npc_sync);
        assert!(!MpConfig::parse_ini(&off.to_ini_string()).npc_sync, "saved under the new key");
        let on = MpConfig::parse_ini("shared_people = true\n");
        assert!(on.npc_sync);
        assert!(MpConfig::parse_ini(&on.to_ini_string()).npc_sync, "saved under the new key");
    }

    #[test]
    fn parse_ini_accepts_key_names_comments_and_handles_bad_values() {
        let raw = r#"
            # User edited file
            [mp]
            player_name =   ViceDriver   ; trailing comment
            menu_key = F3
            pad_combo = RB + D-pad Right
            show_hud = yes
            profile = 1
            empty_world = false
            last_server = 192.168.1.50:7777
            master_url = https://servers.hykits.club///  ; trailing slashes trimmed
            [server]
            public = on
            use_tunnel = false
        "#;
        let cfg = MpConfig::parse_ini(raw);
        assert_eq!(cfg.player_name, "ViceDriver");
        assert_eq!(cfg.menu_key, 0x72);
        assert_eq!(cfg.pad_combo, PadCombo::RbDpadRight);
        assert!(cfg.show_hud);
        assert!(cfg.profile);
        assert!(!cfg.empty_world);
        assert!(cfg.public);
        assert!(!cfg.use_tunnel);
        assert_eq!(cfg.last_server, "192.168.1.50:7777");
        assert_eq!(cfg.master_url, DEFAULT_MASTER_URL, "the old default moves to Vice Link's own");
        assert_eq!(sanitize_master_url("https://vicelink.vicelink-cloud.workers.dev/"), DEFAULT_MASTER_URL, "the first Worker address moves too");
        assert_eq!(sanitize_master_url("https://my.own.list"), "https://my.own.list", "a custom address is kept");

        // Garbage values fall back cleanly to defaults without panicking.
        let broken = "menu_key = not_a_key\npad_combo = bogus\nshow_hud = maybe\nempty_world = bogus\nplayer_name =   \nmaster_url =   ///  \n";
        let fallback = MpConfig::parse_ini(broken);
        assert_eq!(fallback, MpConfig::default());
        assert!(fallback.empty_world);
        assert_eq!(fallback.master_url, DEFAULT_MASTER_URL);
    }

    #[test]
    fn player_name_clamps_to_proto_max_utf8_bytes() {
        let long = "A".repeat(80);
        let sanitized = sanitize_player_name(&long);
        assert_eq!(sanitized.len(), MAX_NAME_BYTES);

        // Multi-byte UTF-8 characters must not split mid-codepoint.
        let unicode = "é".repeat(40); // 2 bytes each
        let u_sanitized = sanitize_player_name(&unicode);
        assert!(u_sanitized.len() <= MAX_NAME_BYTES);
        assert_eq!(u_sanitized.len(), 32);
    }

    #[test]
    fn ui_placement_defaults_parse_clamping_and_roundtrip() {
        let def = MpConfig::default();
        assert_eq!(def.ui_anchor, MenuAnchor::Left);
        assert_eq!(def.ui_offset_x, 0);
        assert_eq!(def.ui_offset_y, -25);

        let raw = r#"
            [mp]
            ui_anchor = bottom-right
            ui_offset_x = +75%
            ui_offset_y = -99%
        "#;
        let parsed = MpConfig::parse_ini(raw);
        assert_eq!(parsed.ui_anchor, MenuAnchor::BottomRight);
        assert_eq!(parsed.ui_offset_x, MAX_OFFSET_PCT);
        assert_eq!(parsed.ui_offset_y, MIN_OFFSET_PCT);

        let serialized = parsed.to_ini_string();
        let reparsed = MpConfig::parse_ini(&serialized);
        assert_eq!(reparsed.ui_anchor, MenuAnchor::BottomRight);
        assert_eq!(reparsed.ui_offset_x, MAX_OFFSET_PCT);
        assert_eq!(reparsed.ui_offset_y, MIN_OFFSET_PCT);

        let garbage = "ui_anchor = nowhere\nui_offset_x = abc\nui_offset_y = xyz\n";
        let fb = MpConfig::parse_ini(garbage);
        assert_eq!(fb.ui_anchor, MenuAnchor::Left);
        assert_eq!(fb.ui_offset_x, 0);
        assert_eq!(fb.ui_offset_y, -25);
    }

    #[test]
    fn debug_pose_flags_default_off_and_roundtrip() {
        let def = MpConfig::default();
        assert!(!def.skeleton_probe);
        assert!(!def.mirror_ped);
        assert!(!def.any_pose_debug_enabled());
        assert!(def.mirror_model.is_empty());
        assert_eq!(def.skeleton_probe_key, 0x24); // Home
        assert_eq!(def.mirror_model_key, 0x2E); // Delete
        assert_eq!(def.skeleton_dump_key, 0x2D); // Insert
        assert_eq!(def.skeleton_probe_key, DEFAULT_SKELETON_PROBE_KEY_VK);
        assert_eq!(def.mirror_model_key, DEFAULT_MIRROR_MODEL_KEY_VK);
        assert_eq!(def.skeleton_dump_key, DEFAULT_SKELETON_DUMP_KEY_VK);
        assert!(!def.pose_direct_local);

        let raw = r#"
            [debug]
            skeleton_probe = true
            mirror_ped = on
            mirror_model = lucia ; switch to Lucia
            skeleton_probe_key = Home
            mirror_model_key = Delete
            skeleton_dump_key = Insert
            pose_direct_local = true
        "#;
        let parsed = MpConfig::parse_ini(raw);
        assert!(parsed.skeleton_probe);
        assert!(parsed.mirror_ped);
        assert!(parsed.any_pose_debug_enabled());
        assert_eq!(parsed.mirror_model, "lucia");
        assert_eq!(parsed.skeleton_probe_key, 0x24);
        assert_eq!(parsed.mirror_model_key, 0x2E);
        assert_eq!(parsed.skeleton_dump_key, 0x2D);
        assert!(parsed.pose_direct_local);

        let reparsed = MpConfig::parse_ini(&parsed.to_ini_string());
        assert_eq!(reparsed, parsed);
    }

    #[test]
    fn favourites_and_recent_round_trip_capped_and_stay_out_of_the_log() {
        let mut c = MpConfig::default();
        assert!(c.toggle_favourite("203.0.113.5:27460"));
        assert!(c.toggle_favourite(" https://Demo-1.trycloudflare.com/ "));
        assert!(!c.toggle_favourite("203.0.113.5:27460"), "a second press unstars");
        assert!(!c.toggle_favourite("has space:1"));
        for i in 0..MAX_FAVOURITES + 3 {
            c.toggle_favourite(&format!("10.0.0.{i}:1"));
        }
        assert_eq!(c.favourite_servers.len(), MAX_FAVOURITES);
        for i in 0..12 {
            c.note_recent(&format!("198.51.100.{i}:27460"));
        }
        c.note_recent("198.51.100.5:27460");
        assert_eq!(c.recent_servers.len(), MAX_RECENT);
        assert_eq!(c.recent_servers[0], "198.51.100.5:27460", "newest first, no duplicate");
        assert_eq!(c.recent_servers.iter().filter(|r| *r == "198.51.100.5:27460").count(), 1);
        let back = MpConfig::parse_ini(&c.to_ini_string());
        assert_eq!((back.favourite_servers, back.recent_servers), (c.favourite_servers.clone(), c.recent_servers.clone()));
        let log = c.to_log_string();
        assert!(!log.contains("198.51.100") && !log.contains("10.0.0."), "addresses are hidden in the log");
        assert_eq!(parse_server_list("a:1 a:1 ;x b:2", 8), vec!["a:1".to_owned(), "b:2".to_owned()]);
    }

    #[test]
    fn language_round_trips_through_the_ini_text() {
        let ar = MpConfig { arabic: true, ..MpConfig::default() };
        let text = ar.to_ini_string();
        assert!(text.contains("language = ar"), "{text}");
        assert!(MpConfig::parse_ini(&text).arabic);
        assert!(!MpConfig::parse_ini(&MpConfig::default().to_ini_string()).arabic);
        assert!(MpConfig::parse_ini("language = Arabic").arabic);
        assert!(!MpConfig::parse_ini("language = klingon").arabic, "unknown: English");
    }
}
