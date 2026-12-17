// SPDX-License-Identifier: GPL-3.0-or-later
//! Server-originated session notifications (`PlayerJoined`, `PlayerLeft`, and compact 1 Hz
//! `Roster` broadcasts) encoded over protocol v3 reliable `EventPayload::Chat` messages with
//! `sender_id == 0`.
//!
//! Because `crates/vicelink-mp-proto` v3 does not yet define dedicated join/leave/roster
//! event variants, `mp-server` reserves `sender_id == 0` with the `$VLMP:` prefix for structured
//! server session events. All client-originated chat events are stamped with the sender's non-zero
//! `player_id` (`>= 1`) before relay, so clients cannot spoof server session events.

use std::collections::BTreeMap;

use vicelink_mp_proto::{ByeReason, EventPayload, MAX_CHAT_BYTES, ReliableEvent};

const PREFIX: &str = "$VLMP:";

/// One entry in the periodic server roster broadcast (for the HUD player list & ping readout).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RosterEntry {
    pub player_id: u16,
    pub name: String,
    /// Measured round-trip time in milliseconds (`0` until the first sample arrives).
    pub ping_ms: u16,
}

/// Structured server-originated session event carried over the reliable ordered channel.
#[derive(Clone, Debug, PartialEq)]
pub enum SessionEvent {
    PlayerJoined {
        player_id: u16,
        name: String,
    },
    PlayerLeft {
        player_id: u16,
        name: String,
        reason: ByeReason,
    },
    RosterPart {
        generation: u32,
        part: u8,
        parts: u8,
        entries: Vec<RosterEntry>,
    },
    /// A private message. `outgoing`: the copy the sender gets back (`peer` = recipient).
    Whisper { peer: u16, outgoing: bool, text: String },
    /// `/me`: "* Name text".
    Emote { from: u16, text: String },
    /// `/l`: a line only players near `from` got.
    Nearby { from: u16, text: String },
    /// A line from the server itself (command replies, admin notices).
    Info { text: String },
    /// Co-op (0.17.0): `player` is on a story mission (`mission`, its `hash`) and/or in a cutscene.
    CoopStory { player: u16, mission: bool, cutscene: bool, hash: u32 },
    /// Co-op: everyone on the mission reached cutscene `scene`: let it play (players held at its
    /// first frame unpause now).
    CoopRelease { scene: u32 },
    /// Co-op: everyone in the cutscene voted to skip it: press skip now.
    CoopSkip { scene: u32 },
    /// Co-op: the players on the mission chose this lock-on option (a control hash): press it.
    CoopChoice { control: u32 },
    /// Co-op (0.17.1): your story character is taken; play your own character and help.
    CoopHelper { text: String },
    /// Co-op (0.20.0): who plays whom, sent to every co-op player whenever it changes. `you`: the
    /// receiver's own id; `players`: `(id, role, name)`, role [`coop_role`] (Jason, Lucia, own).
    CoopPicks { you: u16, players: Vec<(u16, u8, String)> },
    /// Where players come back after a death (position, heading in degrees).
    SpawnPoints(Vec<([f32; 3], f32)>),
    /// Teleport granted: go next to player `to`, who was at `pos` (0.5.0).
    Teleport { to: u16, pos: [f32; 3] },
    /// Player `from` asks to teleport to us (`/accept` or `/deny`).
    TeleportAsk { from: u16 },
    /// Player `from` challenges us to a 1v1, first to `first_to`, `minutes` long (0 = no limit);
    /// answer within `secs`.
    DuelInvite { from: u16, first_to: u8, secs: u8, minutes: u16 },
    /// Zones (0.21.0, `caps::RACE`): `player` went to another part of the world (a race): drop
    /// their copy, keep them in the player list.
    ZoneHidden { player: u16 },
    /// Zones: `player` is in our part of the world again.
    ZoneShown { player: u16 },
    /// Races (0.21.0, `caps::RACE`). `kind`: [`race_kind`]. An invitation from `from` to race
    /// `race` on `track`; answer within `secs` (`/race accept` or `/race deny [reason]`).
    RaceInvite { race: u32, from: u16, secs: u8, kind: u8, laps: u8, racers: u8, max: u8, track: String },
    /// A public race anyone may join (`/race join <race>`) for `secs` more; its start is `start`.
    RacePublic { race: u32, from: u16, racers: u8, max: u8, secs: u16, start: [f32; 3], track: String },
    /// The lobby: seconds until it closes and each player's state ([`race_status`]).
    RaceLobby { race: u32, secs: u16, players: Vec<(u16, u8)> },
    /// One part of the track: its points in order (point 0 is the start line). `laps`: 0 = a sprint.
    RaceTrack { race: u32, part: u8, parts: u8, laps: u8, points: Vec<[f32; 3]> },
    /// Your place on the grid and which way it faces (degrees), and the checkpoint radius (m).
    RaceGrid { race: u32, pos: [f32; 3], heading: f32, kind: u8, radius: f32 },
    /// GO in `ms` from when this arrives.
    RaceCountdown { race: u32, ms: u32 },
    /// Your next checkpoint (index into the race's checkpoints, from 0); `ok`: your claim was taken.
    RaceProgress { race: u32, next: u16, ok: bool },
    /// Go back to your last checkpoint (the server saw a jump or you out of the car); `next` stays.
    RaceBack { race: u32, next: u16 },
    /// Positions: `(player, place, next checkpoint)`, first place first; one part of `parts`.
    RaceStandings { race: u32, part: u8, parts: u8, rows: Vec<(u16, u8, u16)> },
    /// `player` finished in `place` after `ms`.
    RaceFinish { race: u32, player: u16, place: u8, ms: u32 },
    /// The race ended for you (finished, left, called off): why.
    RaceEnd { race: u32, reason: String },
    /// The server's tracks (0.24.0, an answer to `/race tracks`): track `part` of `parts`, one
    /// line each; `parts` 0 = no tracks. `best_ms` 0 = no best time yet.
    RaceTrackInfo { part: u8, parts: u8, track: Option<RaceTrackRow> },
    /// Team Deathmatch (0.25.0, `caps::TDM`): match `id` on `map` is open to join
    /// (`/tdm join <id>`) for `secs` more; first team to `kills`, `minutes` long.
    TdmOpen { id: u32, from: u16, secs: u16, kills: u16, minutes: u16, players: u8, max: u8, map: String },
    /// You are in match `id`, on `team` ([`tdm_team`]); its area (`center`, `radius` m), the
    /// wait before you come back after a death, which enemies show on the map ([`tdm_blips`]).
    TdmSetup { id: u32, team: u8, center: [f32; 3], radius: f32, respawn_ms: u32, blips: u8, kills: u16, minutes: u16, map: String },
    /// A weapon set to pick from (`part` of `parts`): its name and weapon hashes.
    TdmLoadout { id: u32, part: u8, parts: u8, name: String, weapons: Vec<u32> },
    /// The map's spawn points of `team`, `part` of `parts`.
    TdmPoints { id: u32, team: u8, part: u8, parts: u8, points: Vec<TdmSpot> },
    /// The lobby (`part` of `parts`): seconds until it starts by itself, `(player, team, ready)`.
    TdmLobby { id: u32, secs: u16, part: u8, parts: u8, players: Vec<(u16, u8, bool)> },
    /// Held still for `ms`, then the fight starts.
    TdmCountdown { id: u32, ms: u32 },
    /// Team kills and the seconds left.
    TdmScore { id: u32, a: u16, b: u16, secs_left: u32 },
    /// Every player (`part` of `parts`): `(player, team, kills, deaths)`.
    TdmBoard { id: u32, part: u8, parts: u8, rows: Vec<(u16, u8, u16, u16)> },
    /// `player` is on `team` now (a switch or a balance).
    TdmTeam { id: u32, player: u16, team: u8 },
    /// The match is over: `winner` ([`tdm_team`], or [`tdm_team::DRAW`] / [`tdm_team::NONE`]),
    /// the score, the best player (`mvp`, 0 = none) and why.
    TdmEnd { id: u32, winner: u8, a: u16, b: u16, mvp: u16, reason: String },
    /// You are out of match `id` (left, kicked, it was called off): why.
    TdmLeft { id: u32, reason: String },
    /// A duel between `a` and `b` starts (sent to every duel-capable player, so others know
    /// not to hit them). Arena: `center`, `radius` m; `loadout`: weapon hashes, same for both.
    /// `limit_secs`: time limit after the 3-2-1 (0 = none).
    DuelStart { a: u16, b: u16, center: [f32; 3], radius: f32, first_to: u8, loadout: Vec<u32>, limit_secs: u32 },
    /// Kills so far in the duel of `a` and `b`.
    DuelScore { a: u16, a_kills: u8, b: u16, b_kills: u8 },
    /// The duel is over. `winner` 0 = nobody (cancelled). `reason`: short text for the end card.
    DuelEnd { winner: u16, loser: u16, winner_kills: u8, loser_kills: u8, reason: String },
    /// The duel of `a` and `b` ended level at `kills` each (time up).
    DuelDraw { a: u16, b: u16, kills: u8, reason: String },
    /// Our money on this server (0.14.0, `caps::ECONOMY`).
    Balance { cash: i64, bank: i64 },
    /// Put `weapon` with these attachments on our character (a saved weapon, an admin gift,
    /// a dropped weapon we picked up).
    GiveWeapon { weapon: u32, keys: Vec<u32> },
    /// Take `weapon` off our character (`0`: every weapon).
    TakeWeapon { weapon: u32 },
    /// Weapon `id` lies at `pos`, dropped by player `owner`.
    DropSpawn { id: u32, owner: u16, weapon: u32, pos: [f32; 3], keys: Vec<u32> },
    /// Weapon `id` is gone: `taker` picked it up (`0`: it expired).
    DropGone { id: u32, taker: u16 },
    /// Attachment keys past the first [`MAX_LINE_KEYS`] of the `GiveWeapon` / `DropSpawn` line
    /// that follows (`caps::ECONOMY_KEYS`); the receiver appends them to that line's keys.
    MoreKeys { keys: Vec<u32> },
    /// Rounds saved for our weapons (0.25.0, `caps::AMMO`), sent before their `GiveWeapon`.
    SavedAmmo { ammo: Vec<(u32, i32)> },
    /// Player `player`'s Player ID on this server (0.25.0, to mods that sent `/phone`).
    PlayerNumber { player: u16, number: u32 },
    /// Player `player`'s account picture (0.25.0, to mods that sent `/phone`): the SHA-256 of
    /// the PNG the list service keeps at `/v1/avatar/{hash}`.
    PlayerAvatar { player: u16, hash: String },
    /// A phone call (0.25.0, to mods that sent `/phone`): its state ([`call_state`]) with `with`;
    /// `reason` says why it ended.
    Call { state: u8, with: u16, reason: String },
    /// Free tools (weapons, cars, waypoint teleport) are allowed on this server (0.19.0).
    FreeTools { on: bool },
    /// The server restarts for an update in `secs` seconds, for `reason` (`0`: cancelled).
    UpdateNotice { secs: u32, reason: String },
    /// Our staff role on this server ([`role`]) and permission bits ([`perm`]) (0.20.0).
    /// Only for showing buttons: the server checks every command itself.
    Role { role: u8, perms: u32 },
    /// One line of the server rules (0.20.0, `caps::SERVER_GATE`): line `part` of `parts` of the
    /// rules whose version is `version`. Once all arrived the client shows them with "I agree"
    /// and answers `/rules accept <version>`.
    RulesPart { version: String, part: u8, parts: u8, text: String },
    /// Sign in to (or make) this server's own account (0.20.0): show the account form with
    /// `note` (the last outcome, e.g. "Wrong name or password"). Answered with `/account`.
    AccountPrompt { note: String },
    /// One line of a SixM-style resource message (`caps::RESOURCES`, docs/MODDING.md): the text
    /// after `$VLMP:XR:`, put together by `vicelink_luau::client::ClientHost::on_line`.
    ResourceLine(String),
    /// Rules agreed and signed in: close the rules or account prompt, play.
    GateDone,
    /// What the server knows of player `id` (console Players tab, `/pinfo`). Ping and time come
    /// from the server; kills/deaths from the players' death reports; money (server ledger) and
    /// weapons (the player's own loadout reports) only for staff who may see inventories.
    PlayerInfo(PlayerInfo),
    /// Our staff tools state for the on-screen badge: hidden from other players, reports since we
    /// last read `/reports`.
    StaffState { invisible: bool, new_reports: u16 },
}

/// [`SessionEvent::PlayerInfo`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlayerInfo {
    pub id: u16,
    pub ping_ms: u16,
    /// Seconds since they joined.
    pub secs: u32,
    pub kills: u32,
    pub deaths: u32,
    /// `(cash, bank)`; `None` when we may not see it.
    pub money: Option<(i64, i64)>,
    /// How many weapons, and the first [`PLAYER_INFO_WEAPONS`] of them; `None` when we may not see it.
    pub weapons: Option<(u16, Vec<u32>)>,
}

/// Most weapon hashes one `$VLMP:PI` line carries (the line stays under 200 bytes).
pub const PLAYER_INFO_WEAPONS: usize = 10;

pub fn encode_player_info(p: &PlayerInfo) -> EventPayload {
    let (cash, bank) = p.money.map_or(("-".to_owned(), "-".to_owned()), |(c, b)| (c.to_string(), b.to_string()));
    let (total, list) = p.weapons.as_ref().map_or(("-".to_owned(), String::new()), |(n, w)| (n.to_string(), hex_list(&w[..w.len().min(PLAYER_INFO_WEAPONS)])));
    EventPayload::Chat { text: format!("{PREFIX}PI:{}:{}:{}:{}:{}:{cash}:{bank}:{total}:{list}", p.id, p.ping_ms, p.secs, p.kills, p.deaths) }
}

pub fn encode_staff_state(invisible: bool, new_reports: u16) -> EventPayload {
    EventPayload::Chat { text: format!("{PREFIX}SS:{}:{new_reports}", u8::from(invisible)) }
}

/// Staff roles in `$VLMP:ROLE` (higher outranks lower).
pub mod role {
    pub const PLAYER: u8 = 0;
    pub const HELPER: u8 = 1;
    pub const MODERATOR: u8 = 2;
    pub const ADMIN: u8 = 3;
    pub const OWNER: u8 = 4;
    /// Names by role number, as typed in commands and `staff.txt`.
    pub const NAMES: [&str; 5] = ["player", "helper", "moderator", "admin", "owner"];
}

/// Staff permission bits in `$VLMP:ROLE`.
pub mod perm {
    pub const KICK: u32 = 1 << 0;
    pub const BAN: u32 = 1 << 1;
    /// Permanent bans (and timed bans longer than 30 days).
    pub const BAN_PERM: u32 = 1 << 2;
    pub const UNBAN: u32 = 1 << 3;
    /// `/tp` without asking.
    pub const TP: u32 = 1 << 4;
    pub const BRING: u32 = 1 << 5;
    pub const INVISIBLE: u32 = 1 << 6;
    pub const NOCLIP: u32 = 1 << 7;
    pub const SPECTATE: u32 = 1 << 8;
    /// `/give`, `/take`.
    pub const ECONOMY: u32 = 1 << 9;
    /// `/inv`.
    pub const SEE_INVENTORY: u32 = 1 << 10;
    pub const ANNOUNCE: u32 = 1 << 11;
    /// Server rules (and `/duelrules`).
    pub const RULES: u32 = 1 << 12;
    /// `/staff add|remove|perms`.
    pub const STAFF: u32 = 1 << 13;
    /// `/audit`, `/reports`, report alerts.
    pub const LOGS: u32 = 1 << 14;
    /// `/update-notice`, `/update-cancel`.
    pub const UPDATE: u32 = 1 << 15;
    /// `/restart`, `/shutdown`, `/cancel`, `/mods` (Owner only until an owner grants it).
    pub const SERVER_CONTROL: u32 = 1 << 16;
    /// `/mute`, `/unmute` (0.20.0 console).
    pub const MUTE: u32 = 1 << 17;
    /// Server accounts (0.20.0): `/accounts approve|deny|allow|remove`.
    pub const ACCOUNTS: u32 = 1 << 18;
    pub const ALL: u32 = (1 << 19) - 1;
    /// Names in bit order, as typed in `/staff perms <player> +ban -kick`.
    pub const NAMES: [&str; 19] = [
        "kick", "ban", "ban_perm", "unban", "tp", "bring", "invisible", "noclip", "spectate", "economy", "see_inventory", "announce", "rules", "staff", "logs",
        "update", "server_control", "mute", "accounts",
    ];

    /// The bit called `name` (case ignored). `edit_rules` is another name for `rules`.
    pub fn by_name(name: &str) -> Option<u32> {
        if name.eq_ignore_ascii_case("edit_rules") {
            return Some(RULES);
        }
        NAMES.iter().position(|n| n.eq_ignore_ascii_case(name)).map(|i| 1 << i)
    }

    /// `kick, ban, ...` for the bits in `bits`.
    pub fn names(bits: u32) -> String {
        let v: Vec<&str> = NAMES.iter().enumerate().filter(|(i, _)| bits & (1 << i) != 0).map(|(_, n)| *n).collect();
        if v.is_empty() { "none".to_owned() } else { v.join(", ") }
    }
}

/// Most rules lines sent to a player (each one chat line, see [`encode_rules`]).
pub const MAX_RULES_PARTS: usize = 60;
/// Escaped bytes of rules text one `$VLMP:RL` line carries (the head takes at most 36 of 200).
const RULES_LINE_BYTES: usize = 160;

/// The rules as `$VLMP:RL:<version>:<i>/<n>:<line>` events: one per line of `text`, long lines
/// wrapped at a space; at most [`MAX_RULES_PARTS`] (the rest is cut, the server logs that).
pub fn encode_rules(version: &str, text: &str) -> Vec<EventPayload> {
    let mut lines = rules_lines(text);
    lines.truncate(MAX_RULES_PARTS);
    let n = lines.len();
    lines
        .iter()
        .enumerate()
        .map(|(i, l)| EventPayload::Chat { text: format!("{PREFIX}RL:{version}:{i}/{n}:{}", escape_field(l)) })
        .collect()
}

/// The lines [`encode_rules`] sends for `text` (long lines wrapped), not cut.
pub fn rules_lines(text: &str) -> Vec<String> {
    let mut lines = Vec::new();
    for line in text.lines() {
        let mut rest = line.trim_end();
        if rest.is_empty() {
            lines.push(String::new());
        }
        while !rest.is_empty() {
            // As many characters as fit once escaped (`%3A` is 3 bytes).
            let (mut end, mut used) = (0, 0);
            for (i, c) in rest.char_indices() {
                used += if matches!(c, '%' | ':' | ';' | '=') { 3 } else { c.len_utf8() };
                if used > RULES_LINE_BYTES {
                    break;
                }
                end = i + c.len_utf8();
            }
            if end < rest.len()
                && let Some(sp) = rest[..end].rfind(' ').filter(|&sp| sp > 0)
            {
                end = sp;
            }
            lines.push(rest[..end].to_owned());
            rest = rest[end..].trim_start();
        }
    }
    lines
}

/// `$VLMP:GA:<note>`: show the server account form.
pub fn encode_account_prompt(note: &str) -> EventPayload {
    text_event(format!("{PREFIX}GA:"), note)
}

/// `$VLMP:GD:`: the rules and account prompts are done.
pub fn encode_gate_done() -> EventPayload {
    EventPayload::Chat { text: format!("{PREFIX}GD:") }
}

/// `$VLMP:ROLE:<role>:<perms hex>`.
pub fn encode_role(role: u8, perms: u32) -> EventPayload {
    EventPayload::Chat { text: format!("{PREFIX}ROLE:{role}:{perms:x}") }
}

/// Most attachment keys one `$VLMP:EG` / `$VLMP:EDS` line (or a `/drop` command) carries
/// (9 bytes each of the 200). The rest go first in `$VLMP:EK` lines (`/dropkeys` the other way).
pub const MAX_LINE_KEYS: usize = 15;
/// Most keys one `$VLMP:EK:` line (or `/dropkeys` command) carries: 10 + 20 * 9 bytes.
pub const MORE_KEYS_PER_LINE: usize = 20;

/// Keys as `hex,hex,...`.
pub fn hex_list(keys: &[u32]) -> String {
    keys.iter().map(|k| format!("{k:x}")).collect::<Vec<_>>().join(",")
}

/// `hex,hex,...` with at most `max` keys.
pub fn parse_hex_list(s: &str, max: usize) -> Option<Vec<u32>> {
    if s.is_empty() {
        return Some(Vec::new());
    }
    let v = s.split(',').map(|h| u32::from_str_radix(h, 16).ok()).collect::<Option<Vec<_>>>()?;
    (v.len() <= max).then_some(v)
}

fn line_keys(keys: &[u32]) -> String {
    hex_list(&keys[..keys.len().min(MAX_LINE_KEYS)])
}

/// The `$VLMP:EK` lines that go right before a line made with `keys`: every key past the first
/// [`MAX_LINE_KEYS`] (none for a weapon with fewer).
pub fn encode_more_keys(keys: &[u32]) -> Vec<EventPayload> {
    keys.get(MAX_LINE_KEYS..)
        .unwrap_or_default()
        .chunks(MORE_KEYS_PER_LINE)
        .map(|c| EventPayload::Chat { text: format!("{PREFIX}EK:{}", hex_list(c)) })
        .collect()
}

pub fn encode_balance(cash: i64, bank: i64) -> EventPayload {
    EventPayload::Chat { text: format!("{PREFIX}EB:{cash}:{bank}") }
}

pub fn encode_give_weapon(weapon: u32, keys: &[u32]) -> EventPayload {
    EventPayload::Chat { text: format!("{PREFIX}EG:{weapon:x}:{}", line_keys(keys)) }
}

/// Most rounds saved for one weapon.
pub const MAX_AMMO: i32 = 9_999;
/// `weapon=rounds` pairs in one `$VLMP:EA:` or `/ammo` line (12 x 14 bytes fits a chat line).
pub const AMMO_PER_LINE: usize = 12;

/// `w=n,w=n` (weapon in hex, rounds in decimal).
pub fn ammo_list(pairs: &[(u32, i32)]) -> String {
    pairs.iter().map(|(w, n)| format!("{w:x}={n}")).collect::<Vec<_>>().join(",")
}

/// Reads [`ammo_list`]; rounds are clamped to `0..=MAX_AMMO`, at most [`AMMO_PER_LINE`] pairs.
pub fn parse_ammo_list(s: &str) -> Option<Vec<(u32, i32)>> {
    let pairs = s
        .split(',')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (w, n) = p.split_once('=')?;
            Some((u32::from_str_radix(w, 16).ok().filter(|&w| w != 0)?, n.parse::<i32>().ok()?.clamp(0, MAX_AMMO)))
        })
        .collect::<Option<Vec<_>>>()?;
    (pairs.len() <= AMMO_PER_LINE).then_some(pairs)
}

/// The saved rounds, [`AMMO_PER_LINE`] weapons per line.
pub fn encode_saved_ammo(pairs: &[(u32, i32)]) -> Vec<EventPayload> {
    pairs.chunks(AMMO_PER_LINE).map(|c| EventPayload::Chat { text: format!("{PREFIX}EA:{}", ammo_list(c)) }).collect()
}

pub fn encode_take_weapon(weapon: u32) -> EventPayload {
    EventPayload::Chat { text: format!("{PREFIX}ER:{weapon:x}") }
}

pub fn encode_drop_spawn(id: u32, owner: u16, weapon: u32, pos: [f32; 3], keys: &[u32]) -> EventPayload {
    EventPayload::Chat {
        text: format!("{PREFIX}EDS:{id}:{owner}:{weapon:x}:{:.2},{:.2},{:.2}:{}", pos[0], pos[1], pos[2], line_keys(keys)),
    }
}

pub fn encode_coop_story(player: u16, mission: bool, cutscene: bool, hash: u32) -> EventPayload {
    EventPayload::Chat { text: format!("{PREFIX}CS:{player}:{}:{}:{hash:x}", u8::from(mission), u8::from(cutscene)) }
}

pub fn encode_coop_release(scene: u32) -> EventPayload {
    EventPayload::Chat { text: format!("{PREFIX}CR:{scene}") }
}

pub fn encode_coop_choice(control: u32) -> EventPayload {
    EventPayload::Chat { text: format!("{PREFIX}CH:{control:x}") }
}

pub fn encode_coop_helper(text: &str) -> EventPayload {
    text_event(format!("{PREFIX}HL:"), text)
}

/// [`SessionEvent::CoopPicks`] roles.
pub mod coop_role {
    pub const JASON: u8 = 0;
    pub const LUCIA: u8 = 1;
    pub const OWN: u8 = 2;
}

/// `$VLMP:CP:<you>:<id>=<role>=<name>;...`; names are cut so the line stays under
/// [`MAX_CHAT_BYTES`] (co-op has 6 players at most, about 25 bytes of name each).
pub fn encode_coop_picks(you: u16, players: &[(u16, u8, String)]) -> EventPayload {
    let head = format!("{PREFIX}CP:{you}:");
    let per = MAX_CHAT_BYTES.saturating_sub(head.len()) / players.len().max(1);
    let body: Vec<String> = players
        .iter()
        .map(|(id, role, name)| {
            let prefix = format!("{id}={role}=");
            let escaped = escape_field(name);
            // `per` includes the `;` between entries.
            format!("{prefix}{}", truncate_escaped(&escaped, per.saturating_sub(prefix.len() + 1)))
        })
        .collect();
    EventPayload::Chat { text: format!("{head}{}", body.join(";")) }
}

pub fn encode_coop_skip(scene: u32) -> EventPayload {
    EventPayload::Chat { text: format!("{PREFIX}CK:{scene}") }
}

pub fn encode_drop_gone(id: u32, taker: u16) -> EventPayload {
    EventPayload::Chat { text: format!("{PREFIX}EDG:{id}:{taker}") }
}

/// [`SessionEvent::RaceInvite`] kinds.
pub mod race_kind {
    pub const SPRINT: u8 = 0;
    pub const LAPS: u8 = 1;
    /// To a map point, from where the racers stand, in the shared world.
    pub const QUICK: u8 = 2;
}

/// [`SessionEvent::RaceLobby`] player states.
pub mod race_status {
    /// Invited, no answer yet.
    pub const PENDING: u8 = 0;
    /// Said yes, on the way to the start.
    pub const ON_WAY: u8 = 1;
    /// At the start, in a car.
    pub const READY: u8 = 2;
    /// Said no, could not come, or did not answer.
    pub const DECLINED: u8 = 3;
}

/// Team Deathmatch teams (0.25.0).
pub mod tdm_team {
    pub const A: u8 = 0;
    pub const B: u8 = 1;
    /// An even score at the end.
    pub const DRAW: u8 = 2;
    /// Called off: nobody won.
    pub const NONE: u8 = 3;
}

/// What a `$VLMP:MP:` line's points are (0.25.0): team A's or B's spawns, spawns for either
/// team, or the corners of the border (in order round it; no heading).
pub mod tdm_point {
    pub const A: u8 = 0;
    pub const B: u8 = 1;
    pub const FREE: u8 = 2;
    pub const EDGE: u8 = 3;
}

/// A spawn: where, and the way it faces in degrees (below 0: none, face the middle).
pub type TdmSpot = ([f32; 3], f32);

/// Whether `p` is inside the polygon `poly` (x, y; even-odd rule).
pub fn inside_border(poly: &[[f32; 2]], p: [f32; 2]) -> bool {
    let mut c = false;
    let mut j = poly.len().wrapping_sub(1);
    for i in 0..poly.len() {
        let (a, b) = (poly[i], poly[j]);
        if (a[1] > p[1]) != (b[1] > p[1]) && p[0] < (b[0] - a[0]) * (p[1] - a[1]) / (b[1] - a[1]) + a[0] {
            c = !c;
        }
        j = i;
    }
    c
}

/// Which enemies a Team Deathmatch shows on the map (teammates always show).
pub mod tdm_blips {
    pub const NEVER: u8 = 0;
    /// While they shoot, and a little after.
    pub const SHOOTING: u8 = 1;
    pub const ALWAYS: u8 = 2;
}

/// Most points one `$VLMP:MP:` line carries; most lobby and board rows one line carries.
pub const TDM_POINTS_PER_LINE: usize = 5;
pub const TDM_ROWS_PER_LINE: usize = 10;

#[allow(clippy::too_many_arguments)]
pub fn encode_tdm_open(id: u32, from: u16, secs: u16, kills: u16, minutes: u16, players: u8, max: u8, map: &str) -> EventPayload {
    text_event(format!("{PREFIX}MO:{id}:{from}:{secs}:{kills}:{minutes}:{players}:{max}:"), map)
}

#[allow(clippy::too_many_arguments)]
pub fn encode_tdm_setup(id: u32, team: u8, center: [f32; 3], radius: f32, respawn_ms: u32, blips: u8, kills: u16, minutes: u16, map: &str) -> EventPayload {
    text_event(format!("{PREFIX}MU:{id}:{team}:{}:{radius:.1}:{respawn_ms}:{blips}:{kills}:{minutes}:", point_text(center)), map)
}

/// One line per weapon set.
pub fn encode_tdm_loadouts(id: u32, sets: &[(String, Vec<u32>)]) -> Vec<EventPayload> {
    let parts = sets.len().min(u8::MAX as usize);
    sets.iter()
        .take(parts)
        .enumerate()
        .map(|(i, (name, weapons))| {
            let list: Vec<String> = weapons.iter().take(8).map(|w| format!("{w:08x}")).collect();
            text_event(format!("{PREFIX}MW:{id}:{i}/{parts}:{}:", list.join(",")), name)
        })
        .collect()
}

/// `team` is a [`tdm_point`] kind. An empty list still sends one line (it clears the kind).
pub fn encode_tdm_points(id: u32, team: u8, points: &[TdmSpot]) -> Vec<EventPayload> {
    let chunks: Vec<&[TdmSpot]> = points.chunks(TDM_POINTS_PER_LINE).collect();
    let parts = chunks.len().max(1);
    (0..parts)
        .map(|i| {
            let pts: Vec<String> = chunks.get(i).map_or_else(Vec::new, |c| c.iter().map(|(p, h)| format!("{},{:.0}", point_text(*p), if *h < 0.0 { -1.0 } else { *h })).collect());
            EventPayload::Chat { text: format!("{PREFIX}MP:{id}:{team}:{i}/{parts}:{}", pts.join(";")) }
        })
        .collect()
}

pub fn encode_tdm_lobby(id: u32, secs: u16, players: &[(u16, u8, bool)]) -> Vec<EventPayload> {
    let chunks: Vec<&[(u16, u8, bool)]> = players.chunks(TDM_ROWS_PER_LINE).collect();
    let parts = chunks.len().max(1);
    (0..parts)
        .map(|i| {
            let rows: Vec<String> = chunks.get(i).map_or_else(Vec::new, |c| c.iter().map(|(p, t, r)| format!("{p},{t},{}", u8::from(*r))).collect());
            EventPayload::Chat { text: format!("{PREFIX}ML:{id}:{secs}:{i}/{parts}:{}", rows.join(";")) }
        })
        .collect()
}

pub fn encode_tdm_countdown(id: u32, ms: u32) -> EventPayload {
    EventPayload::Chat { text: format!("{PREFIX}MC:{id}:{ms}") }
}

pub fn encode_tdm_score(id: u32, a: u16, b: u16, secs_left: u32) -> EventPayload {
    EventPayload::Chat { text: format!("{PREFIX}MS:{id}:{a}:{b}:{secs_left}") }
}

pub fn encode_tdm_board(id: u32, rows: &[(u16, u8, u16, u16)]) -> Vec<EventPayload> {
    let chunks: Vec<&[(u16, u8, u16, u16)]> = rows.chunks(TDM_ROWS_PER_LINE).collect();
    let parts = chunks.len().max(1);
    (0..parts)
        .map(|i| {
            let list: Vec<String> = chunks.get(i).map_or_else(Vec::new, |c| c.iter().map(|(p, t, k, d)| format!("{p},{t},{k},{d}")).collect());
            EventPayload::Chat { text: format!("{PREFIX}MB:{id}:{i}/{parts}:{}", list.join(";")) }
        })
        .collect()
}

pub fn encode_tdm_team(id: u32, player: u16, team: u8) -> EventPayload {
    EventPayload::Chat { text: format!("{PREFIX}MT:{id}:{player}:{team}") }
}

pub fn encode_tdm_end(id: u32, winner: u8, a: u16, b: u16, mvp: u16, reason: &str) -> EventPayload {
    text_event(format!("{PREFIX}ME:{id}:{winner}:{a}:{b}:{mvp}:"), reason)
}

/// [`SessionEvent::Call`] states.
pub mod call_state {
    pub const ENDED: u8 = 0;
    /// `with` calls us.
    pub const RINGING_IN: u8 = 1;
    /// We call `with`.
    pub const RINGING_OUT: u8 = 2;
    pub const TALKING: u8 = 3;
}

pub fn encode_player_number(player: u16, number: u32) -> EventPayload {
    EventPayload::Chat { text: format!("{PREFIX}PN:{player}:{number}") }
}

/// An account picture hash as the list service gives it: 64 lowercase hex digits.
pub fn valid_avatar_hash(h: &str) -> bool {
    h.len() == 64 && h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub fn encode_player_avatar(player: u16, hash: &str) -> EventPayload {
    EventPayload::Chat { text: format!("{PREFIX}PA:{player}:{hash}") }
}

pub fn encode_call(state: u8, with: u16, reason: &str) -> EventPayload {
    text_event(format!("{PREFIX}PC:{state}:{with}:"), reason)
}

pub fn encode_tdm_left(id: u32, reason: &str) -> EventPayload {
    text_event(format!("{PREFIX}MX:{id}:"), reason)
}

fn part_of(spec: &str) -> Option<(u8, u8)> {
    let (part, parts) = spec.split_once('/')?;
    let (part, parts) = (part.parse::<u8>().ok()?, parts.parse::<u8>().ok()?);
    (parts > 0 && part < parts).then_some((part, parts))
}

/// Most track points one `$VLMP:RT:` line carries.
pub const RACE_POINTS_PER_LINE: usize = 7;

fn point_text(p: [f32; 3]) -> String {
    format!("{:.1},{:.1},{:.1}", p[0], p[1], p[2])
}

fn parse_xyz(s: &str) -> Option<[f32; 3]> {
    let v: Vec<f32> = s.split(',').map(|f| f.trim().parse::<f32>().ok()).collect::<Option<_>>()?;
    let [x, y, z] = v[..] else { return None };
    [x, y, z].iter().all(|f| f.is_finite() && f.abs() < 100_000.0).then_some([x, y, z])
}

#[allow(clippy::too_many_arguments)]
pub fn encode_race_invite(race: u32, from: u16, secs: u8, kind: u8, laps: u8, racers: u8, max: u8, track: &str) -> EventPayload {
    text_event(format!("{PREFIX}RI:{race}:{from}:{secs}:{kind}:{laps}:{racers}:{max}:"), track)
}

pub fn encode_race_public(race: u32, from: u16, racers: u8, max: u8, secs: u16, start: [f32; 3], track: &str) -> EventPayload {
    text_event(format!("{PREFIX}RP:{race}:{from}:{racers}:{max}:{secs}:{}:", point_text(start)), track)
}

/// One line per call: at most 16 players fit (the race limit).
pub fn encode_race_lobby(race: u32, secs: u16, players: &[(u16, u8)]) -> EventPayload {
    let list: Vec<String> = players.iter().take(16).map(|(id, s)| format!("{id}={s}")).collect();
    EventPayload::Chat { text: format!("{PREFIX}RY:{race}:{secs}:{}", list.join(",")) }
}

/// The track in as many lines as it needs ([`RACE_POINTS_PER_LINE`] points each).
pub fn encode_race_track(race: u32, laps: u8, points: &[[f32; 3]]) -> Vec<EventPayload> {
    let chunks: Vec<&[[f32; 3]]> = points.chunks(RACE_POINTS_PER_LINE).collect();
    let parts = chunks.len().max(1);
    (0..parts)
        .map(|i| {
            let pts: Vec<String> = chunks.get(i).map_or_else(Vec::new, |c| c.iter().map(|p| point_text(*p)).collect());
            EventPayload::Chat { text: format!("{PREFIX}RT:{race}:{i}/{parts}:{laps}:{}", pts.join(";")) }
        })
        .collect()
}

pub fn encode_race_grid(race: u32, pos: [f32; 3], heading: f32, kind: u8, radius: f32) -> EventPayload {
    EventPayload::Chat { text: format!("{PREFIX}RG:{race}:{}:{heading:.1}:{kind}:{radius:.1}", point_text(pos)) }
}

pub fn encode_race_countdown(race: u32, ms: u32) -> EventPayload {
    EventPayload::Chat { text: format!("{PREFIX}RC:{race}:{ms}") }
}

pub fn encode_race_progress(race: u32, next: u16, ok: bool) -> EventPayload {
    EventPayload::Chat { text: format!("{PREFIX}RN:{race}:{next}:{}", u8::from(ok)) }
}

pub fn encode_race_back(race: u32, next: u16) -> EventPayload {
    EventPayload::Chat { text: format!("{PREFIX}RB:{race}:{next}") }
}

/// Most standings rows one line carries.
pub const RACE_ROWS_PER_LINE: usize = 8;

/// The standings in as many lines as they need ([`RACE_ROWS_PER_LINE`] rows each).
pub fn encode_race_standings(race: u32, rows: &[(u16, u8, u16)]) -> Vec<EventPayload> {
    let chunks: Vec<&[(u16, u8, u16)]> = rows.chunks(RACE_ROWS_PER_LINE).collect();
    let parts = chunks.len().max(1);
    (0..parts)
        .map(|i| {
            let list: Vec<String> = chunks.get(i).map_or_else(Vec::new, |c| c.iter().map(|(id, place, next)| format!("{id},{place},{next}")).collect());
            EventPayload::Chat { text: format!("{PREFIX}RS:{race}:{i}/{parts}:{}", list.join(";")) }
        })
        .collect()
}

pub fn encode_race_finish(race: u32, player: u16, place: u8, ms: u32) -> EventPayload {
    EventPayload::Chat { text: format!("{PREFIX}RF:{race}:{player}:{place}:{ms}") }
}

/// One saved track as the menu lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RaceTrackRow {
    pub name: String,
    /// 0 = a sprint.
    pub laps: u8,
    pub points: u16,
    pub best_ms: u32,
    pub best_by: String,
}

/// The track list, one line per track (at most [`u8::MAX`]); one `0/0` line when there is none.
pub fn encode_race_tracks(rows: &[RaceTrackRow]) -> Vec<EventPayload> {
    if rows.is_empty() {
        return vec![EventPayload::Chat { text: format!("{PREFIX}RK:0/0") }];
    }
    let n = rows.len().min(usize::from(u8::MAX));
    rows.iter()
        .take(n)
        .enumerate()
        .map(|(i, r)| {
            // The name goes last: truncated there if a line is ever too long.
            text_event(format!("{PREFIX}RK:{i}/{n}:{}:{}:{}:{}:", r.laps, r.points, r.best_ms, escape_field(&r.best_by)), &r.name)
        })
        .collect()
}

pub fn encode_race_end(race: u32, reason: &str) -> EventPayload {
    text_event(format!("{PREFIX}RE:{race}:"), reason)
}

pub fn encode_zone_hidden(player: u16) -> EventPayload {
    EventPayload::Chat { text: format!("{PREFIX}ZH:{player}") }
}

pub fn encode_zone_shown(player: u16) -> EventPayload {
    EventPayload::Chat { text: format!("{PREFIX}ZS:{player}") }
}

pub fn encode_duel_invite(from: u16, first_to: u8, secs: u8, minutes: u16) -> EventPayload {
    EventPayload::Chat { text: format!("{PREFIX}DI:{from}:{first_to}:{secs}:{minutes}") }
}

/// At most 8 loadout weapons (each 8 hex digits) fit easily in one line.
pub fn encode_duel_start(a: u16, b: u16, center: [f32; 3], radius: f32, first_to: u8, loadout: &[u32], limit_secs: u32) -> EventPayload {
    let weapons: Vec<String> = loadout.iter().take(8).map(|w| format!("{w:08x}")).collect();
    EventPayload::Chat {
        text: format!(
            "{PREFIX}DS:{a}:{b}:{:.1},{:.1},{:.1}:{radius:.0}:{first_to}:{}:{limit_secs}",
            center[0],
            center[1],
            center[2],
            weapons.join(",")
        ),
    }
}

pub fn encode_duel_score(a: u16, a_kills: u8, b: u16, b_kills: u8) -> EventPayload {
    EventPayload::Chat { text: format!("{PREFIX}DC:{a}:{a_kills}:{b}:{b_kills}") }
}

pub fn encode_duel_end(winner: u16, loser: u16, winner_kills: u8, loser_kills: u8, reason: &str) -> EventPayload {
    text_event(format!("{PREFIX}DE:{winner}:{loser}:{winner_kills}:{loser_kills}:"), reason)
}

pub fn encode_duel_draw(a: u16, b: u16, kills: u8, reason: &str) -> EventPayload {
    text_event(format!("{PREFIX}DD:{a}:{b}:{kills}:"), reason)
}

/// Most spawn points one `$VLMP:S:` line carries (each takes about 26 bytes of 200).
pub const MAX_SPAWN_POINTS: usize = 7;

fn text_event(head: String, text: &str) -> EventPayload {
    let escaped = escape_field(text);
    let body = truncate_escaped(&escaped, MAX_CHAT_BYTES.saturating_sub(head.len()));
    EventPayload::Chat { text: format!("{head}{body}") }
}

pub fn encode_whisper(peer: u16, outgoing: bool, text: &str) -> EventPayload {
    text_event(format!("{PREFIX}W:{peer}:{}:", u8::from(outgoing)), text)
}

pub fn encode_emote(from: u16, text: &str) -> EventPayload {
    text_event(format!("{PREFIX}M:{from}:"), text)
}

pub fn encode_nearby(from: u16, text: &str) -> EventPayload {
    text_event(format!("{PREFIX}N:{from}:"), text)
}

pub fn encode_info(text: &str) -> EventPayload {
    text_event(format!("{PREFIX}I:"), text)
}

/// Start of a [`encode_update_notice`] reason for a restart (0.20.0); an update has no mark.
pub const RESTART_NOTICE: &str = "Restarting: ";
/// Start of a [`encode_update_notice`] reason for a shutdown: the server will not come back.
pub const SHUTDOWN_NOTICE: &str = "Shutting down: ";

/// The update countdown: restart in `secs` s (`0` = cancelled), reason shown on the banner.
pub fn encode_update_notice(secs: u32, reason: &str) -> EventPayload {
    text_event(format!("{PREFIX}U:{secs}:"), reason)
}

pub fn encode_teleport(to: u16, pos: [f32; 3]) -> EventPayload {
    EventPayload::Chat { text: format!("{PREFIX}T:{to}:{:.2},{:.2},{:.2}", pos[0], pos[1], pos[2]) }
}

pub fn encode_teleport_ask(from: u16) -> EventPayload {
    EventPayload::Chat { text: format!("{PREFIX}Q:{from}") }
}

/// At most [`MAX_SPAWN_POINTS`] points, 0.1 m / 1 degree precision.
pub fn encode_free_tools(on: bool) -> EventPayload {
    EventPayload::Chat { text: format!("{PREFIX}FT:{}", u8::from(on)) }
}

pub fn encode_spawn_points(points: &[([f32; 3], f32)]) -> EventPayload {
    let body: Vec<String> = points
        .iter()
        .take(MAX_SPAWN_POINTS)
        .map(|(p, h)| format!("{:.1},{:.1},{:.1},{:.0}", p[0], p[1], p[2], h))
        .collect();
    EventPayload::Chat { text: format!("{PREFIX}S:{}", body.join(";")) }
}

fn parse_point(item: &str) -> Option<([f32; 3], f32)> {
    let v: Vec<f32> = item.split(',').map(|f| f.trim().parse::<f32>().ok()).collect::<Option<_>>()?;
    let [x, y, z, h] = v[..] else { return None };
    [x, y, z, h].iter().all(|f| f.is_finite() && f.abs() < 100_000.0).then_some(([x, y, z], h))
}

/// Parses `x,y,z,heading; x,y,z,heading` (server.ini `spawn_points`); bad entries are skipped.
pub fn parse_spawn_points(raw: &str) -> Vec<([f32; 3], f32)> {
    raw.split(';').filter(|s| !s.trim().is_empty()).filter_map(parse_point).take(MAX_SPAWN_POINTS).collect()
}

/// Percent-escapes delimiters (`%`, `:`, `;`, `=`) so arbitrary UTF-8 player names round-trip cleanly.
fn escape_field(s: &str) -> String {
    let mut utf8 = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '%' => utf8.push_str("%25"),
            ':' => utf8.push_str("%3A"),
            ';' => utf8.push_str("%3B"),
            '=' => utf8.push_str("%3D"),
            _ => utf8.push(ch),
        }
    }
    utf8
}

fn unescape_field(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = hex_val(bytes[i + 1])?;
            let lo = hex_val(bytes[i + 2])?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Encodes a `PlayerJoined` notification as an [`EventPayload::Chat`] guaranteed `<= MAX_CHAT_BYTES`.
pub fn encode_player_joined(player_id: u16, name: &str) -> EventPayload {
    let head = format!("{PREFIX}J:{player_id}:");
    let escaped = escape_field(name);
    let max_body = MAX_CHAT_BYTES.saturating_sub(head.len());
    let body = truncate_escaped(&escaped, max_body);
    EventPayload::Chat { text: format!("{head}{body}") }
}

/// Encodes a `PlayerLeft` notification as an [`EventPayload::Chat`] guaranteed `<= MAX_CHAT_BYTES`.
pub fn encode_player_left(player_id: u16, name: &str, reason: ByeReason) -> EventPayload {
    let head = format!("{PREFIX}L:{player_id}:{}:", reason as u8);
    let escaped = escape_field(name);
    let max_body = MAX_CHAT_BYTES.saturating_sub(head.len());
    let body = truncate_escaped(&escaped, max_body);
    EventPayload::Chat { text: format!("{head}{body}") }
}

/// Encodes a full roster snapshot into one or more [`EventPayload::Chat`] messages, each guaranteed
/// to fit within [`MAX_CHAT_BYTES`] (200 bytes) even with long UTF-8 player names.
pub fn encode_roster_events(generation: u32, entries: &[RosterEntry]) -> Vec<EventPayload> {
    // Reserve room for "$VLMP:R:<u32>:255/255:" (worst-case header = 27 bytes).
    const WORST_HEADER_BYTES: usize = 28;
    let max_body = MAX_CHAT_BYTES.saturating_sub(WORST_HEADER_BYTES);

    let encoded_entries: Vec<String> = entries
        .iter()
        .map(|e| {
            let prefix = format!("{}={}=", e.player_id, e.ping_ms);
            let escaped = escape_field(&e.name);
            let avail = max_body.saturating_sub(prefix.len());
            let name_part = truncate_escaped(&escaped, avail);
            format!("{prefix}{name_part}")
        })
        .collect();

    if encoded_entries.is_empty() {
        return vec![EventPayload::Chat {
            text: format!("{PREFIX}R:{generation}:0/1:"),
        }];
    }

    let mut chunks: Vec<String> = Vec::new();
    let mut current = String::new();
    for item in encoded_entries {
        let sep = usize::from(!current.is_empty());
        if !current.is_empty() && current.len() + sep + item.len() > max_body {
            chunks.push(std::mem::take(&mut current));
        }
        if !current.is_empty() {
            current.push(';');
        }
        current.push_str(&item);
    }
    if !current.is_empty() {
        chunks.push(current);
    }

    let parts = chunks.len().min(u8::MAX as usize) as u8;
    chunks
        .into_iter()
        .take(usize::from(parts))
        .enumerate()
        .map(|(i, body)| EventPayload::Chat {
            text: format!("{PREFIX}R:{generation}:{i}/{parts}:{body}"),
        })
        .collect()
}

/// Truncates an already-escaped string to at most `max_bytes` UTF-8 bytes without cutting a
/// multi-byte UTF-8 sequence or a `%XX` escape sequence in half.
fn truncate_escaped(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = 0usize;
    for (idx, ch) in s.char_indices() {
        let next = idx + ch.len_utf8();
        if next > max_bytes {
            break;
        }
        end = next;
    }
    let mut slice = &s[..end];
    // Avoid trailing incomplete `%` or `%X`.
    if let Some(last_pct) = slice.rfind('%')
        && slice.len() - last_pct < 3
    {
        slice = &slice[..last_pct];
    }
    slice
}

/// Attempts to decode a server-originated (`sender_id == 0`) [`ReliableEvent`] into a [`SessionEvent`].
///
/// Returns `None` for normal player chat or any other gameplay event.
pub fn decode_session_event(ev: &ReliableEvent) -> Option<SessionEvent> {
    if ev.sender_id != 0 {
        return None;
    }
    let EventPayload::Chat { text } = &ev.payload else {
        return None;
    };
    let rest = text.strip_prefix(PREFIX)?;
    let (kind, body) = rest.split_once(':')?;
    match kind {
        "XR" => Some(SessionEvent::ResourceLine(body.to_owned())),
        "J" => {
            let (id_s, name_s) = body.split_once(':')?;
            let player_id = id_s.parse::<u16>().ok()?;
            let name = unescape_field(name_s)?;
            Some(SessionEvent::PlayerJoined { player_id, name })
        }
        "L" => {
            let (id_s, after_id) = body.split_once(':')?;
            let (reason_s, name_s) = after_id.split_once(':')?;
            let player_id = id_s.parse::<u16>().ok()?;
            let reason = ByeReason::from_u8(reason_s.parse::<u8>().ok()?)?;
            let name = unescape_field(name_s)?;
            Some(SessionEvent::PlayerLeft { player_id, name, reason })
        }
        "R" => {
            let (gen_s, after_gen) = body.split_once(':')?;
            let (part_spec, entries_s) = after_gen.split_once(':')?;
            let (part_s, parts_s) = part_spec.split_once('/')?;
            let generation = gen_s.parse::<u32>().ok()?;
            let part = part_s.parse::<u8>().ok()?;
            let parts = parts_s.parse::<u8>().ok()?;
            if parts == 0 || part >= parts {
                return None;
            }
            let mut entries = Vec::new();
            if !entries_s.is_empty() {
                for item in entries_s.split(';') {
                    let mut fields = item.splitn(3, '=');
                    let player_id = fields.next()?.parse::<u16>().ok()?;
                    let ping_ms = fields.next()?.parse::<u16>().ok()?;
                    let name = unescape_field(fields.next()?)?;
                    entries.push(RosterEntry { player_id, name, ping_ms });
                }
            }
            Some(SessionEvent::RosterPart { generation, part, parts, entries })
        }
        "W" => {
            let (peer_s, rest) = body.split_once(':')?;
            let (out_s, text_s) = rest.split_once(':')?;
            Some(SessionEvent::Whisper {
                peer: peer_s.parse().ok()?,
                outgoing: out_s == "1",
                text: unescape_field(text_s)?,
            })
        }
        "M" | "N" => {
            let (from_s, text_s) = body.split_once(':')?;
            let (from, text) = (from_s.parse().ok()?, unescape_field(text_s)?);
            Some(if kind == "M" { SessionEvent::Emote { from, text } } else { SessionEvent::Nearby { from, text } })
        }
        "I" => Some(SessionEvent::Info { text: unescape_field(body)? }),
        "T" => {
            let (to_s, pos_s) = body.split_once(':')?;
            let (pos, _) = parse_point(&format!("{pos_s},0"))?;
            Some(SessionEvent::Teleport { to: to_s.parse().ok()?, pos })
        }
        "Q" => Some(SessionEvent::TeleportAsk { from: body.parse().ok()? }),
        "ZH" => Some(SessionEvent::ZoneHidden { player: body.parse().ok()? }),
        "RI" => {
            let f: Vec<&str> = body.splitn(8, ':').collect();
            let [race, from, secs, kind, laps, racers, max, track] = f[..] else { return None };
            Some(SessionEvent::RaceInvite {
                race: race.parse().ok()?,
                from: from.parse().ok()?,
                secs: secs.parse().ok()?,
                kind: kind.parse().ok()?,
                laps: laps.parse().ok()?,
                racers: racers.parse().ok()?,
                max: max.parse().ok()?,
                track: unescape_field(track)?,
            })
        }
        "RP" => {
            let f: Vec<&str> = body.splitn(7, ':').collect();
            let [race, from, racers, max, secs, start, track] = f[..] else { return None };
            Some(SessionEvent::RacePublic {
                race: race.parse().ok()?,
                from: from.parse().ok()?,
                racers: racers.parse().ok()?,
                max: max.parse().ok()?,
                secs: secs.parse().ok()?,
                start: parse_xyz(start)?,
                track: unescape_field(track)?,
            })
        }
        "RY" => {
            let f: Vec<&str> = body.splitn(3, ':').collect();
            let [race, secs, list] = f[..] else { return None };
            let mut players = Vec::new();
            for item in list.split(',').filter(|s| !s.is_empty()) {
                let (id, s) = item.split_once('=')?;
                players.push((id.parse().ok()?, s.parse().ok()?));
            }
            Some(SessionEvent::RaceLobby { race: race.parse().ok()?, secs: secs.parse().ok()?, players })
        }
        "RT" => {
            let f: Vec<&str> = body.splitn(4, ':').collect();
            let [race, part_spec, laps, list] = f[..] else { return None };
            let (part, parts) = part_spec.split_once('/')?;
            let (part, parts) = (part.parse::<u8>().ok()?, parts.parse::<u8>().ok()?);
            if parts == 0 || part >= parts {
                return None;
            }
            let points = list.split(';').filter(|s| !s.is_empty()).map(parse_xyz).collect::<Option<Vec<_>>>()?;
            Some(SessionEvent::RaceTrack { race: race.parse().ok()?, part, parts, laps: laps.parse().ok()?, points })
        }
        "RG" => {
            let f: Vec<&str> = body.split(':').collect();
            let [race, pos, heading, kind, radius] = f[..] else { return None };
            let (heading, radius) = (heading.parse::<f32>().ok()?, radius.parse::<f32>().ok()?);
            (heading.is_finite() && radius.is_finite()).then_some(())?;
            Some(SessionEvent::RaceGrid { race: race.parse().ok()?, pos: parse_xyz(pos)?, heading, kind: kind.parse().ok()?, radius })
        }
        "RC" => {
            let (race, ms) = body.split_once(':')?;
            Some(SessionEvent::RaceCountdown { race: race.parse().ok()?, ms: ms.parse().ok()? })
        }
        "RN" => {
            let f: Vec<&str> = body.split(':').collect();
            let [race, next, ok] = f[..] else { return None };
            Some(SessionEvent::RaceProgress { race: race.parse().ok()?, next: next.parse().ok()?, ok: ok == "1" })
        }
        "RB" => {
            let (race, next) = body.split_once(':')?;
            Some(SessionEvent::RaceBack { race: race.parse().ok()?, next: next.parse().ok()? })
        }
        "RS" => {
            let f: Vec<&str> = body.splitn(3, ':').collect();
            let [race, part_spec, list] = f[..] else { return None };
            let (part, parts) = part_spec.split_once('/')?;
            let (part, parts) = (part.parse::<u8>().ok()?, parts.parse::<u8>().ok()?);
            if parts == 0 || part >= parts {
                return None;
            }
            let mut rows = Vec::new();
            for item in list.split(';').filter(|s| !s.is_empty()) {
                let v: Vec<&str> = item.split(',').collect();
                let [id, place, next] = v[..] else { return None };
                rows.push((id.parse().ok()?, place.parse().ok()?, next.parse().ok()?));
            }
            Some(SessionEvent::RaceStandings { race: race.parse().ok()?, part, parts, rows })
        }
        "RF" => {
            let f: Vec<&str> = body.split(':').collect();
            let [race, player, place, ms] = f[..] else { return None };
            Some(SessionEvent::RaceFinish { race: race.parse().ok()?, player: player.parse().ok()?, place: place.parse().ok()?, ms: ms.parse().ok()? })
        }
        "RK" => {
            if body == "0/0" {
                return Some(SessionEvent::RaceTrackInfo { part: 0, parts: 0, track: None });
            }
            let f: Vec<&str> = body.splitn(6, ':').collect();
            let [spec, laps, points, best_ms, best_by, name] = f[..] else { return None };
            let (part, parts) = spec.split_once('/')?;
            let (part, parts) = (part.parse::<u8>().ok()?, parts.parse::<u8>().ok()?);
            if parts == 0 || part >= parts {
                return None;
            }
            let track = RaceTrackRow {
                name: unescape_field(name)?,
                laps: laps.parse().ok()?,
                points: points.parse().ok()?,
                best_ms: best_ms.parse().ok()?,
                best_by: unescape_field(best_by)?,
            };
            Some(SessionEvent::RaceTrackInfo { part, parts, track: Some(track) })
        }
        "RE" => {
            let (race, reason) = body.split_once(':')?;
            Some(SessionEvent::RaceEnd { race: race.parse().ok()?, reason: unescape_field(reason)? })
        }
        "ZS" => Some(SessionEvent::ZoneShown { player: body.parse().ok()? }),
        "MO" => {
            let f: Vec<&str> = body.splitn(8, ':').collect();
            let [id, from, secs, kills, minutes, players, max, map] = f[..] else { return None };
            Some(SessionEvent::TdmOpen {
                id: id.parse().ok()?,
                from: from.parse().ok()?,
                secs: secs.parse().ok()?,
                kills: kills.parse().ok()?,
                minutes: minutes.parse().ok()?,
                players: players.parse().ok()?,
                max: max.parse().ok()?,
                map: unescape_field(map)?,
            })
        }
        "MU" => {
            let f: Vec<&str> = body.splitn(9, ':').collect();
            let [id, team, center, radius, respawn_ms, blips, kills, minutes, map] = f[..] else { return None };
            let radius = radius.parse::<f32>().ok().filter(|r| r.is_finite() && *r > 0.0)?;
            Some(SessionEvent::TdmSetup {
                id: id.parse().ok()?,
                team: team.parse().ok().filter(|t| *t <= tdm_team::B)?,
                center: parse_xyz(center)?,
                radius,
                respawn_ms: respawn_ms.parse().ok()?,
                blips: blips.parse().ok()?,
                kills: kills.parse().ok()?,
                minutes: minutes.parse().ok()?,
                map: unescape_field(map)?,
            })
        }
        "MW" => {
            let f: Vec<&str> = body.splitn(4, ':').collect();
            let [id, spec, list, name] = f[..] else { return None };
            let (part, parts) = part_of(spec)?;
            let weapons = list.split(',').filter(|s| !s.is_empty()).map(|h| u32::from_str_radix(h, 16).ok()).collect::<Option<Vec<_>>>()?;
            Some(SessionEvent::TdmLoadout { id: id.parse().ok()?, part, parts, name: unescape_field(name)?, weapons })
        }
        "MP" => {
            let f: Vec<&str> = body.splitn(4, ':').collect();
            let [id, team, spec, list] = f[..] else { return None };
            let (part, parts) = part_of(spec)?;
            let points = list.split(';').filter(|s| !s.is_empty()).map(parse_point).collect::<Option<Vec<_>>>()?;
            Some(SessionEvent::TdmPoints { id: id.parse().ok()?, team: team.parse().ok().filter(|t| *t <= tdm_point::EDGE)?, part, parts, points })
        }
        "ML" => {
            let f: Vec<&str> = body.splitn(4, ':').collect();
            let [id, secs, spec, list] = f[..] else { return None };
            let (part, parts) = part_of(spec)?;
            let mut players = Vec::new();
            for item in list.split(';').filter(|s| !s.is_empty()) {
                let v: Vec<&str> = item.split(',').collect();
                let [p, t, r] = v[..] else { return None };
                players.push((p.parse().ok()?, t.parse().ok()?, r == "1"));
            }
            Some(SessionEvent::TdmLobby { id: id.parse().ok()?, secs: secs.parse().ok()?, part, parts, players })
        }
        "MC" => {
            let (id, ms) = body.split_once(':')?;
            Some(SessionEvent::TdmCountdown { id: id.parse().ok()?, ms: ms.parse().ok()? })
        }
        "MS" => {
            let f: Vec<&str> = body.split(':').collect();
            let [id, a, b, secs] = f[..] else { return None };
            Some(SessionEvent::TdmScore { id: id.parse().ok()?, a: a.parse().ok()?, b: b.parse().ok()?, secs_left: secs.parse().ok()? })
        }
        "MB" => {
            let f: Vec<&str> = body.splitn(3, ':').collect();
            let [id, spec, list] = f[..] else { return None };
            let (part, parts) = part_of(spec)?;
            let mut rows = Vec::new();
            for item in list.split(';').filter(|s| !s.is_empty()) {
                let v: Vec<&str> = item.split(',').collect();
                let [p, t, k, d] = v[..] else { return None };
                rows.push((p.parse().ok()?, t.parse().ok()?, k.parse().ok()?, d.parse().ok()?));
            }
            Some(SessionEvent::TdmBoard { id: id.parse().ok()?, part, parts, rows })
        }
        "MT" => {
            let f: Vec<&str> = body.split(':').collect();
            let [id, player, team] = f[..] else { return None };
            Some(SessionEvent::TdmTeam { id: id.parse().ok()?, player: player.parse().ok()?, team: team.parse().ok().filter(|t| *t <= tdm_team::B)? })
        }
        "ME" => {
            let f: Vec<&str> = body.splitn(6, ':').collect();
            let [id, winner, a, b, mvp, reason] = f[..] else { return None };
            Some(SessionEvent::TdmEnd {
                id: id.parse().ok()?,
                winner: winner.parse().ok().filter(|w| *w <= tdm_team::NONE)?,
                a: a.parse().ok()?,
                b: b.parse().ok()?,
                mvp: mvp.parse().ok()?,
                reason: unescape_field(reason)?,
            })
        }
        "PN" => {
            let (p, n) = body.split_once(':')?;
            Some(SessionEvent::PlayerNumber { player: p.parse().ok()?, number: n.parse().ok().filter(|&n| n > 0)? })
        }
        "PA" => {
            let (p, h) = body.split_once(':')?;
            Some(SessionEvent::PlayerAvatar { player: p.parse().ok()?, hash: h.to_owned() }).filter(|_| valid_avatar_hash(h))
        }
        "PC" => {
            let mut f = body.splitn(3, ':');
            let state = f.next()?.parse().ok().filter(|s| *s <= call_state::TALKING)?;
            let with = f.next()?.parse().ok()?;
            Some(SessionEvent::Call { state, with, reason: unescape_field(f.next()?)? })
        }
        "MX" => {
            let (id, reason) = body.split_once(':')?;
            Some(SessionEvent::TdmLeft { id: id.parse().ok()?, reason: unescape_field(reason)? })
        }
        "DI" => {
            let mut f = body.split(':');
            let (from, first_to, secs) = (f.next()?.parse().ok()?, f.next()?.parse().ok()?, f.next()?.parse().ok()?);
            let minutes = f.next()?.parse().ok()?;
            f.next().is_none().then_some(SessionEvent::DuelInvite { from, first_to, secs, minutes })
        }
        "DS" => {
            let mut f = body.split(':');
            let (a, b) = (f.next()?.parse().ok()?, f.next()?.parse().ok()?);
            let (center, _) = parse_point(&format!("{},0", f.next()?))?;
            let radius: f32 = f.next()?.parse().ok()?;
            let first_to = f.next()?.parse().ok()?;
            let loadout = match f.next()? {
                "" => Vec::new(),
                w => w.split(',').map(|h| u32::from_str_radix(h, 16).ok()).collect::<Option<Vec<_>>>()?,
            };
            let limit_secs = f.next()?.parse().ok()?;
            (radius.is_finite() && radius > 0.0 && f.next().is_none())
                .then_some(SessionEvent::DuelStart { a, b, center, radius, first_to, loadout, limit_secs })
        }
        "DC" => {
            let mut f = body.split(':');
            let ev = SessionEvent::DuelScore {
                a: f.next()?.parse().ok()?,
                a_kills: f.next()?.parse().ok()?,
                b: f.next()?.parse().ok()?,
                b_kills: f.next()?.parse().ok()?,
            };
            f.next().is_none().then_some(ev)
        }
        "DE" => {
            let mut f = body.splitn(5, ':');
            Some(SessionEvent::DuelEnd {
                winner: f.next()?.parse().ok()?,
                loser: f.next()?.parse().ok()?,
                winner_kills: f.next()?.parse().ok()?,
                loser_kills: f.next()?.parse().ok()?,
                reason: unescape_field(f.next()?)?,
            })
        }
        "DD" => {
            let mut f = body.splitn(4, ':');
            Some(SessionEvent::DuelDraw {
                a: f.next()?.parse().ok()?,
                b: f.next()?.parse().ok()?,
                kills: f.next()?.parse().ok()?,
                reason: unescape_field(f.next()?)?,
            })
        }
        "EB" => {
            let (cash, bank) = body.split_once(':')?;
            Some(SessionEvent::Balance { cash: cash.parse().ok()?, bank: bank.parse().ok()? })
        }
        "EG" => {
            let (w, keys) = body.split_once(':')?;
            let weapon = u32::from_str_radix(w, 16).ok().filter(|&w| w != 0)?;
            Some(SessionEvent::GiveWeapon { weapon, keys: parse_hex_list(keys, MAX_LINE_KEYS)? })
        }
        "ER" => Some(SessionEvent::TakeWeapon { weapon: u32::from_str_radix(body, 16).ok()? }),
        "EDS" => {
            let mut f = body.split(':');
            let id = f.next()?.parse().ok()?;
            let owner = f.next()?.parse().ok()?;
            let weapon = u32::from_str_radix(f.next()?, 16).ok().filter(|&w| w != 0)?;
            let (pos, _) = parse_point(&format!("{},0", f.next()?))?;
            let keys = parse_hex_list(f.next()?, MAX_LINE_KEYS)?;
            f.next().is_none().then_some(SessionEvent::DropSpawn { id, owner, weapon, pos, keys })
        }
        "EK" => Some(SessionEvent::MoreKeys { keys: parse_hex_list(body, MORE_KEYS_PER_LINE)? }),
        "EA" => Some(SessionEvent::SavedAmmo { ammo: parse_ammo_list(body)? }),
        "EDG" => {
            let (id, taker) = body.split_once(':')?;
            Some(SessionEvent::DropGone { id: id.parse().ok()?, taker: taker.parse().ok()? })
        }
        "FT" => Some(SessionEvent::FreeTools { on: body == "1" }),
        "CR" => Some(SessionEvent::CoopRelease { scene: body.parse().ok()? }),
        "CK" => Some(SessionEvent::CoopSkip { scene: body.parse().ok()? }),
        "CH" => Some(SessionEvent::CoopChoice { control: u32::from_str_radix(body, 16).ok()? }),
        "HL" => Some(SessionEvent::CoopHelper { text: unescape_field(body)? }),
        "CP" => {
            let (you, list) = body.split_once(':')?;
            let mut players = Vec::new();
            for item in list.split(';').filter(|s| !s.is_empty()) {
                let mut f = item.splitn(3, '=');
                let id = f.next()?.parse().ok()?;
                let role = f.next()?.parse::<u8>().ok().filter(|&r| r <= coop_role::OWN)?;
                players.push((id, role, unescape_field(f.next()?)?));
            }
            Some(SessionEvent::CoopPicks { you: you.parse().ok()?, players })
        }
        "CS" => {
            let mut f = body.split(':');
            let player = f.next()?.parse().ok()?;
            let mission = f.next()? == "1";
            let cutscene = f.next()? == "1";
            let hash = u32::from_str_radix(f.next()?, 16).ok()?;
            f.next().is_none().then_some(SessionEvent::CoopStory { player, mission, cutscene, hash })
        }
        "U" => {
            let (secs, reason) = body.split_once(':')?;
            Some(SessionEvent::UpdateNotice { secs: secs.parse().ok()?, reason: unescape_field(reason)? })
        }
        "ROLE" => {
            let (r, p) = body.split_once(':')?;
            let role = r.parse::<u8>().ok().filter(|&r| r <= role::OWNER)?;
            Some(SessionEvent::Role { role, perms: u32::from_str_radix(p, 16).ok()? })
        }
        "PI" => {
            let f: Vec<&str> = body.split(':').collect();
            let [id, ping, secs, kills, deaths, cash, bank, total, list] = f[..] else { return None };
            let money = match (cash, bank) {
                ("-", "-") => None,
                (c, b) => Some((c.parse().ok()?, b.parse().ok()?)),
            };
            let weapons = match total {
                "-" => None,
                n => Some((n.parse().ok()?, parse_hex_list(list, PLAYER_INFO_WEAPONS)?)),
            };
            Some(SessionEvent::PlayerInfo(PlayerInfo {
                id: id.parse().ok()?,
                ping_ms: ping.parse().ok()?,
                secs: secs.parse().ok()?,
                kills: kills.parse().ok()?,
                deaths: deaths.parse().ok()?,
                money,
                weapons,
            }))
        }
        "SS" => {
            let (inv, n) = body.split_once(':')?;
            Some(SessionEvent::StaffState { invisible: inv == "1", new_reports: n.parse().ok()? })
        }
        "RL" => {
            let (version, rest) = body.split_once(':')?;
            let (spec, text) = rest.split_once(':')?;
            let (part, parts) = spec.split_once('/')?;
            let (part, parts) = (part.parse::<u8>().ok()?, parts.parse::<u8>().ok()?);
            let ok = !version.is_empty() && version.len() <= 32 && version.bytes().all(|b| b.is_ascii_hexdigit()) && part < parts;
            ok.then_some(())?;
            Some(SessionEvent::RulesPart { version: version.to_owned(), part, parts, text: unescape_field(text)? })
        }
        "GA" => Some(SessionEvent::AccountPrompt { note: unescape_field(body)? }),
        "GD" => Some(SessionEvent::GateDone),
        "S" => Some(SessionEvent::SpawnPoints(
            body.split(';').filter(|s| !s.is_empty()).map(parse_point).collect::<Option<Vec<_>>>()?,
        )),
        _ => None,
    }
}

/// Reassembles multi-part [`SessionEvent::RosterPart`] messages into complete rosters.
#[derive(Clone, Debug, Default)]
pub struct RosterAssembler {
    current_gen: Option<u32>,
    expected_parts: u8,
    received: BTreeMap<u8, Vec<RosterEntry>>,
}

impl RosterAssembler {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds one `RosterPart`; returns `Some(all_entries)` once every part for that generation arrives.
    pub fn push(&mut self, generation: u32, part: u8, parts: u8, entries: Vec<RosterEntry>) -> Option<Vec<RosterEntry>> {
        if parts == 0 || part >= parts {
            return None;
        }
        if self.current_gen != Some(generation) {
            self.current_gen = Some(generation);
            self.expected_parts = parts;
            self.received.clear();
        }
        self.received.insert(part, entries);
        if self.received.len() == usize::from(self.expected_parts) {
            let mut out = Vec::new();
            for chunk in std::mem::take(&mut self.received).into_values() {
                out.extend(chunk);
            }
            self.current_gen = None;
            self.expected_parts = 0;
            Some(out)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server_ev(payload: EventPayload) -> ReliableEvent {
        ReliableEvent { event_seq: 0, sender_id: 0, payload }
    }

    #[test]
    fn player_avatar_round_trips_and_bad_hashes_are_dropped() {
        let d = |p| decode_session_event(&server_ev(p));
        let h = "0123456789abcdef".repeat(4);
        assert_eq!(d(encode_player_avatar(7, &h)), Some(SessionEvent::PlayerAvatar { player: 7, hash: h.clone() }));
        for bad in [h.to_uppercase(), h[..63].to_owned(), format!("{h}0"), format!("{}g", &h[..63]), "../x".into()] {
            assert_eq!(d(encode_player_avatar(7, &bad)), None, "{bad}");
        }
        assert_eq!(d(EventPayload::Chat { text: format!("$VLMP:PA:x:{h}") }), None);
    }

    #[test]
    fn free_tools_flag_round_trips() {
        for on in [true, false] {
            assert_eq!(decode_session_event(&server_ev(encode_free_tools(on))), Some(SessionEvent::FreeTools { on }));
        }
    }

    #[test]
    fn rules_lines_wrap_escape_fit_and_round_trip() {
        let d = |p| decode_session_event(&server_ev(p));
        // A long line with every escaped character, Arabic, and a blank line between rules.
        let long = format!("1. Respect: {} no = ; % here", "word ".repeat(60));
        let text = format!("{long}\n\n٢. احترم الجميع: لا غش");
        let evs = encode_rules("0123456789abcdef", &text);
        assert!(evs.len() > 3);
        let mut back = Vec::new();
        for (i, ev) in evs.iter().enumerate() {
            let EventPayload::Chat { text } = ev else { panic!() };
            assert!(text.len() <= MAX_CHAT_BYTES, "line {i} is {} bytes", text.len());
            match d(ev.clone()) {
                Some(SessionEvent::RulesPart { version, part, parts, text }) => {
                    assert_eq!((version.as_str(), usize::from(part), usize::from(parts)), ("0123456789abcdef", i, evs.len()));
                    back.push(text);
                }
                other => panic!("{other:?}"),
            }
        }
        assert_eq!(back.join(" ").split_whitespace().collect::<Vec<_>>(), text.split_whitespace().collect::<Vec<_>>(), "nothing lost");
        assert!(back.contains(&String::new()), "the blank line stays");
        // At most MAX_RULES_PARTS lines go out.
        assert_eq!(encode_rules("ab", &"x\n".repeat(100)).len(), MAX_RULES_PARTS);
        // Bad versions or parts are not rules.
        for bad in ["$VLMP:RL::0/1:x", "$VLMP:RL:zz:0/1:x", "$VLMP:RL:ab:1/1:x", "$VLMP:RL:ab:0/0:x", "$VLMP:RL:ab:x"] {
            assert_eq!(d(EventPayload::Chat { text: bad.into() }), None, "{bad}");
        }
        assert_eq!(d(encode_account_prompt("Wrong: name")), Some(SessionEvent::AccountPrompt { note: "Wrong: name".into() }));
        assert_eq!(d(encode_gate_done()), Some(SessionEvent::GateDone));
    }

    #[test]
    fn role_roundtrips_and_perm_names_parse() {
        let d = |p| decode_session_event(&server_ev(p));
        assert_eq!(d(encode_role(role::OWNER, perm::ALL)), Some(SessionEvent::Role { role: 4, perms: 0x7ffff }));
        assert_eq!(d(encode_role(role::PLAYER, 0)), Some(SessionEvent::Role { role: 0, perms: 0 }));
        assert_eq!(d(EventPayload::Chat { text: "$VLMP:ROLE:9:1".into() }), None, "no such role");
        assert_eq!(d(EventPayload::Chat { text: "$VLMP:ROLE:1:zz".into() }), None);
        assert_eq!(perm::by_name("BAN_PERM"), Some(perm::BAN_PERM));
        assert_eq!(perm::by_name("update"), Some(perm::UPDATE));
        assert_eq!(perm::by_name("server_control"), Some(perm::SERVER_CONTROL));
        assert_eq!(perm::by_name("fly"), None);
        assert_eq!(perm::by_name("edit_rules"), Some(perm::RULES), "the task's name for the rules bit");
        assert_eq!(perm::by_name("accounts"), Some(perm::ACCOUNTS));
        assert_eq!(perm::names(perm::KICK | perm::LOGS), "kick, logs");
        assert_eq!(perm::NAMES.len(), perm::ALL.count_ones() as usize);
        assert_eq!(perm::by_name("mute"), Some(perm::MUTE));
    }

    #[test]
    fn player_info_and_staff_state_roundtrip_and_fit() {
        let d = |p| decode_session_event(&server_ev(p));
        let full = PlayerInfo {
            id: 65535,
            ping_ms: 65535,
            secs: u32::MAX,
            kills: u32::MAX,
            deaths: u32::MAX,
            money: Some((-1_000_000_000_000, 1_000_000_000_000)),
            weapons: Some((40, (0..PLAYER_INFO_WEAPONS as u32).map(|i| 0xFFFF_FF00 | i).collect())),
        };
        let EventPayload::Chat { text } = encode_player_info(&full) else { panic!() };
        assert!(text.len() <= MAX_CHAT_BYTES, "{} bytes", text.len());
        assert_eq!(d(encode_player_info(&full)), Some(SessionEvent::PlayerInfo(full.clone())));
        // More weapons than fit: the count stays, the list is cut.
        let many = PlayerInfo { weapons: Some((30, (0..30).collect())), ..full.clone() };
        let Some(SessionEvent::PlayerInfo(back)) = d(encode_player_info(&many)) else { panic!() };
        assert_eq!(back.weapons.map(|(n, w)| (n, w.len())), Some((30, PLAYER_INFO_WEAPONS)));
        let hidden = PlayerInfo { money: None, weapons: None, ..full };
        assert_eq!(d(encode_player_info(&hidden)), Some(SessionEvent::PlayerInfo(hidden)));
        assert_eq!(d(EventPayload::Chat { text: "$VLMP:PI:1:2:3:4:5:x:-:-:".into() }), None, "bad money");
        assert_eq!(d(EventPayload::Chat { text: "$VLMP:PI:1:2:3".into() }), None);
        assert_eq!(d(encode_staff_state(true, 3)), Some(SessionEvent::StaffState { invisible: true, new_reports: 3 }));
        assert_eq!(d(encode_staff_state(false, 0)), Some(SessionEvent::StaffState { invisible: false, new_reports: 0 }));
    }

    #[test]
    fn extras_roundtrip_and_fit() {
        let w = server_ev(encode_whisper(4, true, "hi: you; 100%"));
        assert_eq!(decode_session_event(&w), Some(SessionEvent::Whisper { peer: 4, outgoing: true, text: "hi: you; 100%".into() }));
        assert_eq!(decode_session_event(&server_ev(encode_emote(2, "waves"))), Some(SessionEvent::Emote { from: 2, text: "waves".into() }));
        assert_eq!(decode_session_event(&server_ev(encode_nearby(3, "psst"))), Some(SessionEvent::Nearby { from: 3, text: "psst".into() }));
        assert_eq!(decode_session_event(&server_ev(encode_info("Unknown command"))), Some(SessionEvent::Info { text: "Unknown command".into() }));
        let long = "x".repeat(400);
        let EventPayload::Chat { text } = encode_whisper(65535, false, &long) else { panic!() };
        assert!(text.len() <= MAX_CHAT_BYTES);
        // A player can't fake a server notice.
        let mut fake = server_ev(encode_info("you are admin"));
        fake.sender_id = 5;
        assert_eq!(decode_session_event(&fake), None);
    }

    #[test]
    fn economy_events_roundtrip_and_fit() {
        let d = |p| decode_session_event(&server_ev(p));
        assert_eq!(d(encode_balance(-5, 1_000_000_000_000)), Some(SessionEvent::Balance { cash: -5, bank: 1_000_000_000_000 }));
        assert_eq!(d(encode_give_weapon(0x362c_337e, &[1, 0xffff_ffff])), Some(SessionEvent::GiveWeapon { weapon: 0x362c_337e, keys: vec![1, 0xffff_ffff] }));
        assert_eq!(d(encode_give_weapon(7, &[])), Some(SessionEvent::GiveWeapon { weapon: 7, keys: vec![] }));
        let many: Vec<(u32, i32)> = (1..=16).map(|i| (0xffff_ff00 + i, 9_999)).collect();
        let lines = encode_saved_ammo(&many);
        assert_eq!(lines.len(), 2);
        let back: Vec<(u32, i32)> = lines.into_iter().flat_map(|p| {
            let EventPayload::Chat { ref text } = p else { panic!() };
            assert!(text.len() <= MAX_CHAT_BYTES, "{}", text.len());
            let Some(SessionEvent::SavedAmmo { ammo }) = d(p) else { panic!() };
            ammo
        }).collect();
        assert_eq!(back, many);
        assert_eq!(parse_ammo_list("1f=-5,2=123456"), Some(vec![(0x1f, 0), (2, MAX_AMMO)]), "clamped");
        assert_eq!(parse_ammo_list("0=5"), None, "no weapon 0");
        assert_eq!(parse_ammo_list("zz=5"), None);
        assert_eq!(d(encode_take_weapon(0)), Some(SessionEvent::TakeWeapon { weapon: 0 }));
        assert_eq!(d(encode_drop_gone(9, 0)), Some(SessionEvent::DropGone { id: 9, taker: 0 }));
        assert_eq!(d(encode_coop_release(3)), Some(SessionEvent::CoopRelease { scene: 3 }));
        assert_eq!(d(encode_coop_helper("A plays Jason: help")), Some(SessionEvent::CoopHelper { text: "A plays Jason: help".into() }));
        assert_eq!(d(encode_coop_skip(2)), Some(SessionEvent::CoopSkip { scene: 2 }));
        let picks = vec![(1, coop_role::JASON, "Kai".to_owned()), (2, coop_role::JASON, "A;b=c:d%".to_owned()), (3, coop_role::OWN, "Ana".to_owned())];
        assert_eq!(d(encode_coop_picks(2, &picks)), Some(SessionEvent::CoopPicks { you: 2, players: picks }));
        assert_eq!(d(encode_coop_picks(9, &[])), Some(SessionEvent::CoopPicks { you: 9, players: vec![] }));
        // Six long names still fit (cut), and still decode.
        let long: Vec<(u16, u8, String)> = (0..6).map(|i| (60_000 + i, coop_role::LUCIA, "%:;=".repeat(20))).collect();
        let EventPayload::Chat { text } = encode_coop_picks(65_535, &long) else { panic!() };
        assert!(text.len() <= MAX_CHAT_BYTES, "{} bytes", text.len());
        let Some(SessionEvent::CoopPicks { players, .. }) = d(EventPayload::Chat { text }) else { panic!() };
        assert_eq!(players.len(), 6);
        assert!(players.iter().all(|p| !p.2.is_empty() && p.2.len() < 80));
        // A role this version does not know is refused, not guessed.
        assert_eq!(d(EventPayload::Chat { text: "$VLMP:CP:1:2=7=x".into() }), None);
        assert_eq!(d(encode_coop_choice(0x26a1_8f47)), Some(SessionEvent::CoopChoice { control: 0x26a1_8f47 }));
        assert_eq!(
            d(encode_coop_story(4, true, false, 0xabc)),
            Some(SessionEvent::CoopStory { player: 4, mission: true, cutscene: false, hash: 0xabc })
        );
        assert_eq!(d(encode_update_notice(60, "New version: a:b")), Some(SessionEvent::UpdateNotice { secs: 60, reason: "New version: a:b".into() }));
        assert_eq!(d(encode_update_notice(0, "")), Some(SessionEvent::UpdateNotice { secs: 0, reason: String::new() }));
        let many: Vec<u32> = (0..40).map(|i| 0xf000_0000 + i).collect();
        let spawn = encode_drop_spawn(u32::MAX, 65535, 0xffff_ffff, [-12345.678, 9999.99, -100.0], &many);
        let EventPayload::Chat { text } = &spawn else { panic!() };
        assert!(text.len() <= MAX_CHAT_BYTES, "{} bytes", text.len());
        assert_eq!(
            d(spawn),
            Some(SessionEvent::DropSpawn { id: u32::MAX, owner: 65535, weapon: 0xffff_ffff, pos: [-12345.68, 9999.99, -100.0], keys: many[..MAX_LINE_KEYS].to_vec() })
        );
        let EventPayload::Chat { text } = encode_give_weapon(0xffff_ffff, &many) else { panic!() };
        assert!(text.len() <= MAX_CHAT_BYTES);
        // The other 25 keys of a fully fitted weapon travel in EK lines that fit too.
        let more = encode_more_keys(&many);
        assert_eq!(more.len(), 2);
        let mut back = Vec::new();
        for p in more {
            let EventPayload::Chat { text } = &p else { panic!() };
            assert!(text.len() <= MAX_CHAT_BYTES, "{} bytes", text.len());
            let Some(SessionEvent::MoreKeys { keys }) = d(p) else { panic!() };
            back.extend(keys);
        }
        assert_eq!(back, many[MAX_LINE_KEYS..].to_vec());
        assert!(encode_more_keys(&many[..MAX_LINE_KEYS]).is_empty());
        assert_eq!(d(EventPayload::Chat { text: "$VLMP:EG:0:".into() }), None, "no weapon 0");
    }

    #[test]
    fn race_events_roundtrip_and_fit() {
        let d = |p: EventPayload| decode_session_event(&server_ev(p));
        assert_eq!(
            d(encode_race_invite(3, 7, 30, race_kind::LAPS, 2, 4, 16, "Airport: night")),
            Some(SessionEvent::RaceInvite { race: 3, from: 7, secs: 30, kind: 1, laps: 2, racers: 4, max: 16, track: "Airport: night".into() })
        );
        assert_eq!(
            d(encode_race_public(3, 7, 2, 16, 60, [1.0, -2.5, 30.0], "dock")),
            Some(SessionEvent::RacePublic { race: 3, from: 7, racers: 2, max: 16, secs: 60, start: [1.0, -2.5, 30.0], track: "dock".into() })
        );
        let lobby: Vec<(u16, u8)> = (1..=16).map(|i| (1000 + i, (i % 4) as u8)).collect();
        let p = encode_race_lobby(3, 170, &lobby);
        let EventPayload::Chat { text } = &p else { panic!() };
        assert!(text.len() <= MAX_CHAT_BYTES, "{}", text.len());
        assert_eq!(d(p), Some(SessionEvent::RaceLobby { race: 3, secs: 170, players: lobby }));
        let pts: Vec<[f32; 3]> = (0..64).map(|i| [-12_345.6 + i as f32, 9_876.5, -123.4]).collect();
        let lines = encode_race_track(3, 0, &pts);
        assert_eq!(lines.len(), 64usize.div_ceil(RACE_POINTS_PER_LINE));
        let mut back = Vec::new();
        for l in lines {
            let EventPayload::Chat { text } = &l else { panic!() };
            assert!(text.len() <= MAX_CHAT_BYTES, "{} bytes", text.len());
            let Some(SessionEvent::RaceTrack { points, .. }) = d(l) else { panic!() };
            back.extend(points);
        }
        assert_eq!(back, pts);
        assert_eq!(d(encode_race_grid(3, [1.0, 2.0, 3.0], 90.0, 0, 12.0)), Some(SessionEvent::RaceGrid { race: 3, pos: [1.0, 2.0, 3.0], heading: 90.0, kind: 0, radius: 12.0 }));
        assert_eq!(d(encode_race_countdown(3, 5000)), Some(SessionEvent::RaceCountdown { race: 3, ms: 5000 }));
        assert_eq!(d(encode_race_progress(3, 4, true)), Some(SessionEvent::RaceProgress { race: 3, next: 4, ok: true }));
        assert_eq!(d(encode_race_back(3, 4)), Some(SessionEvent::RaceBack { race: 3, next: 4 }));
        let rows: Vec<(u16, u8, u16)> = (1..=16).map(|i| (60_000 + i, i as u8, 120)).collect();
        let mut back = Vec::new();
        for p in encode_race_standings(3, &rows) {
            let EventPayload::Chat { text } = &p else { panic!() };
            assert!(text.len() <= MAX_CHAT_BYTES, "{}", text.len());
            let Some(SessionEvent::RaceStandings { rows, parts: 2, .. }) = d(p) else { panic!() };
            back.extend(rows);
        }
        assert_eq!(back, rows);
        assert_eq!(d(encode_race_finish(3, 7, 1, 83_456)), Some(SessionEvent::RaceFinish { race: 3, player: 7, place: 1, ms: 83_456 }));
        assert_eq!(d(encode_race_end(3, "Time is up: 20 min")), Some(SessionEvent::RaceEnd { race: 3, reason: "Time is up: 20 min".into() }));
        assert_eq!(encode_race_tracks(&[]).iter().map(|l| d(l.clone())).collect::<Vec<_>>(), [Some(SessionEvent::RaceTrackInfo { part: 0, parts: 0, track: None })]);
        let rows = [
            RaceTrackRow { name: "Airport: night;1".into(), laps: 2, points: 9, best_ms: 83_456, best_by: "Kai:1".into() },
            RaceTrackRow { name: "dock".into(), laps: 0, points: 4, best_ms: 0, best_by: String::new() },
        ];
        let got: Vec<_> = encode_race_tracks(&rows).into_iter().map(d).collect();
        assert_eq!(got, [
            Some(SessionEvent::RaceTrackInfo { part: 0, parts: 2, track: Some(rows[0].clone()) }),
            Some(SessionEvent::RaceTrackInfo { part: 1, parts: 2, track: Some(rows[1].clone()) }),
        ]);
    }

    #[test]
    fn teleport_events_roundtrip() {
        let ev = server_ev(encode_teleport(7, [-1234.567, 88.25, 30.0]));
        assert_eq!(decode_session_event(&ev), Some(SessionEvent::Teleport { to: 7, pos: [-1234.57, 88.25, 30.0] }));
        assert_eq!(decode_session_event(&server_ev(encode_teleport_ask(3))), Some(SessionEvent::TeleportAsk { from: 3 }));
    }

    #[test]
    fn duel_events_roundtrip() {
        assert_eq!(
            decode_session_event(&server_ev(encode_duel_invite(4, 10, 20, 30))),
            Some(SessionEvent::DuelInvite { from: 4, first_to: 10, secs: 20, minutes: 30 })
        );
        let start = encode_duel_start(4, 9, [-1234.56, 88.25, 30.0], 60.0, 10, &[0x362c337e, 0x241c85a2], 1800);
        assert_eq!(
            decode_session_event(&server_ev(start)),
            Some(SessionEvent::DuelStart { a: 4, b: 9, center: [-1234.6, 88.2, 30.0], radius: 60.0, first_to: 10, loadout: vec![0x362c337e, 0x241c85a2], limit_secs: 1800 })
        );
        assert_eq!(
            decode_session_event(&server_ev(encode_duel_score(4, 3, 9, 7))),
            Some(SessionEvent::DuelScore { a: 4, a_kills: 3, b: 9, b_kills: 7 })
        );
        assert_eq!(
            decode_session_event(&server_ev(encode_duel_end(9, 4, 10, 3, "first to 10: done"))),
            Some(SessionEvent::DuelEnd { winner: 9, loser: 4, winner_kills: 10, loser_kills: 3, reason: "first to 10: done".into() })
        );
        assert_eq!(
            decode_session_event(&server_ev(encode_duel_draw(4, 9, 3, "time up"))),
            Some(SessionEvent::DuelDraw { a: 4, b: 9, kills: 3, reason: "time up".into() })
        );
        // A start with no loadout still parses; a broken one does not.
        assert!(matches!(decode_session_event(&server_ev(encode_duel_start(1, 2, [0.0; 3], 50.0, 5, &[], 0))), Some(SessionEvent::DuelStart { .. })));
        assert_eq!(decode_session_event(&server_ev(EventPayload::Chat { text: "$VLMP:DS:1:2:0,0,0:0:5:".into() })), None);
        assert_eq!(decode_session_event(&server_ev(EventPayload::Chat { text: "$VLMP:T:1:nan,0,0".into() })), None);
    }

    #[test]
    fn spawn_points_parse_encode_decode() {
        let pts = parse_spawn_points(" 100.5,-200.25,30,90 ; bad ; 1,2,3 ; -9999.9,-9999.9,-50.5,359.4;");
        assert_eq!(pts.len(), 2);
        let ev = server_ev(encode_spawn_points(&pts));
        let Some(SessionEvent::SpawnPoints(back)) = decode_session_event(&ev) else { panic!() };
        assert_eq!(back[0], ([100.5, -200.2, 30.0], 90.0));
        assert_eq!(back[1].1, 359.0);
        let many: Vec<_> = (0..20).map(|i| ([-9999.9, -9999.9, -999.9], i as f32 * 17.0)).collect();
        let EventPayload::Chat { text } = encode_spawn_points(&many) else { panic!() };
        assert!(text.len() <= MAX_CHAT_BYTES, "{}", text.len());
        assert!(matches!(decode_session_event(&server_ev(encode_spawn_points(&[]))), Some(SessionEvent::SpawnPoints(v)) if v.is_empty()));
    }

    #[test]
    fn join_and_leave_roundtrip_with_special_chars() {
        let joined = ReliableEvent {
            event_seq: 0,
            sender_id: 0,
            payload: encode_player_joined(7, "A:B;C=D%E"),
        };
        assert_eq!(
            decode_session_event(&joined),
            Some(SessionEvent::PlayerJoined { player_id: 7, name: "A:B;C=D%E".into() })
        );

        let left = ReliableEvent {
            event_seq: 1,
            sender_id: 0,
            payload: encode_player_left(7, "A:B;C=D%E", ByeReason::Kicked),
        };
        assert_eq!(
            decode_session_event(&left),
            Some(SessionEvent::PlayerLeft {
                player_id: 7,
                name: "A:B;C=D%E".into(),
                reason: ByeReason::Kicked,
            })
        );
    }

    #[test]
    fn non_zero_sender_cannot_spoof_session_events() {
        let spoof = ReliableEvent {
            event_seq: 0,
            sender_id: 3,
            payload: encode_player_joined(99, "Spoofer"),
        };
        assert_eq!(decode_session_event(&spoof), None);
    }

    #[test]
    fn large_roster_splits_under_max_chat_bytes_and_reassembles() {
        let entries: Vec<RosterEntry> = (1..=12)
            .map(|i| RosterEntry {
                player_id: i,
                name: format!("LongPlayerName_{i:02}_WithChars"),
                ping_ms: i * 11,
            })
            .collect();
        let payloads = encode_roster_events(42, &entries);
        assert!(payloads.len() >= 2, "12 long names should span multiple parts");

        let mut asm = RosterAssembler::new();
        let mut final_roster = None;
        for (idx, payload) in payloads.into_iter().enumerate() {
            if let EventPayload::Chat { ref text } = payload {
                assert!(text.len() <= MAX_CHAT_BYTES, "part too long: {}", text.len());
            }
            let ev = ReliableEvent { event_seq: idx as u16, sender_id: 0, payload };
            match decode_session_event(&ev).expect("valid roster part") {
                SessionEvent::RosterPart { generation, part, parts, entries } => {
                    assert_eq!(generation, 42);
                    if let Some(done) = asm.push(generation, part, parts, entries) {
                        final_roster = Some(done);
                    }
                }
                other => panic!("unexpected {other:?}"),
            }
        }
        assert_eq!(final_roster, Some(entries));
    }
    #[test]
    fn tdm_events_round_trip() {
        let back = |p: EventPayload| decode_session_event(&server_ev(p));
        assert_eq!(
            back(encode_tdm_open(3, 7, 60, 50, 10, 4, 32, "Street Trash III: Dezombifier")),
            Some(SessionEvent::TdmOpen { id: 3, from: 7, secs: 60, kills: 50, minutes: 10, players: 4, max: 32, map: "Street Trash III: Dezombifier".into() })
        );
        assert_eq!(
            back(encode_tdm_setup(3, tdm_team::B, [1.0, -2.5, 3.0], 180.0, 5000, tdm_blips::SHOOTING, 50, 10, "A:B")),
            Some(SessionEvent::TdmSetup { id: 3, team: 1, center: [1.0, -2.5, 3.0], radius: 180.0, respawn_ms: 5000, blips: 1, kills: 50, minutes: 10, map: "A:B".into() })
        );
        let sets = vec![("Assault".to_owned(), vec![0x298d_4e30, 0x362c_337e]), ("Close".to_owned(), vec![0x2e40_179c])];
        let lines = encode_tdm_loadouts(3, &sets);
        assert_eq!(lines.len(), 2);
        assert_eq!(back(lines[0].clone()), Some(SessionEvent::TdmLoadout { id: 3, part: 0, parts: 2, name: "Assault".into(), weapons: vec![0x298d_4e30, 0x362c_337e] }));
        let pts: Vec<TdmSpot> = (0..7).map(|i| ([i as f32, 2.0, 3.0], 90.0)).collect();
        let lines = encode_tdm_points(3, tdm_point::FREE, &pts);
        assert_eq!(lines.len(), 2);
        let Some(SessionEvent::TdmPoints { team: 2, part: 1, parts: 2, points, .. }) = back(lines[1].clone()) else { panic!() };
        assert_eq!(points, vec![([5.0, 2.0, 3.0], 90.0), ([6.0, 2.0, 3.0], 90.0)]);
        // The longest a line can be: five far corners with headings still fit.
        let far: Vec<TdmSpot> = (0..5).map(|_| ([-12345.6, -12345.6, -1234.5], 359.0)).collect();
        for l in encode_tdm_points(u32::MAX, tdm_point::EDGE, &far) {
            let EventPayload::Chat { text } = l else { panic!() };
            assert!(text.len() <= vicelink_mp_proto::MAX_CHAT_BYTES, "{}", text.len());
        }
        let players: Vec<(u16, u8, bool)> = (1..=25).map(|i| (i, (i % 2) as u8, i % 3 == 0)).collect();
        let lines = encode_tdm_lobby(3, 40, &players);
        assert_eq!(lines.len(), 3);
        for l in &lines {
            let EventPayload::Chat { text } = l else { panic!() };
            assert!(text.len() <= vicelink_mp_proto::MAX_CHAT_BYTES, "{}", text.len());
        }
        let Some(SessionEvent::TdmLobby { players: p0, parts: 3, .. }) = back(lines[0].clone()) else { panic!() };
        assert_eq!(p0[2], (3, 1, true));
        let rows: Vec<(u16, u8, u16, u16)> = (1..=32).map(|i| (i, 1, 999, 999)).collect();
        for l in encode_tdm_board(3, &rows) {
            let EventPayload::Chat { text } = &l else { panic!() };
            assert!(text.len() <= vicelink_mp_proto::MAX_CHAT_BYTES);
            assert!(matches!(back(l), Some(SessionEvent::TdmBoard { .. })));
        }
        assert_eq!(back(encode_tdm_countdown(3, 5000)), Some(SessionEvent::TdmCountdown { id: 3, ms: 5000 }));
        assert_eq!(back(encode_tdm_score(3, 12, 9, 300)), Some(SessionEvent::TdmScore { id: 3, a: 12, b: 9, secs_left: 300 }));
        assert_eq!(back(encode_tdm_team(3, 5, 1)), Some(SessionEvent::TdmTeam { id: 3, player: 5, team: 1 }));
        assert_eq!(back(encode_tdm_team(3, 5, 9)), None, "no third team");
        assert_eq!(
            back(encode_tdm_end(3, tdm_team::DRAW, 20, 20, 4, "Time is up: a draw")),
            Some(SessionEvent::TdmEnd { id: 3, winner: 2, a: 20, b: 20, mvp: 4, reason: "Time is up: a draw".into() })
        );
        assert_eq!(back(encode_tdm_left(3, "You left")), Some(SessionEvent::TdmLeft { id: 3, reason: "You left".into() }));
    }

}
