// SPDX-License-Identifier: GPL-3.0-or-later
//! Money, saved weapons and dropped weapons (0.14.0, `caps::ECONOMY`).
//!
//! - Every player has money on the server (`cash` and `bank`), kept in `economy.txt` next to
//!   `server.ini` with the weapons they carry (and their attachments). The key is the Fluxer
//!   account the list service verified; a server that checks no accounts keys by player name.
//!   Unverified players on a server that checks accounts get money and weapons for this visit only.
//! - On join the saved weapons are put back on the character ([`SessionEvent::GiveWeapon`]). The
//!   player's own loadout reports then keep the file current; for [`RESTORE_GRACE`] after a join
//!   a report never removes a saved weapon (the restore is still arriving).
//! - Players: `/money`, `/pay`, `/deposit`, `/withdraw`. Admins: `/give`, `/take`, `/inv`.
//! - A dropped weapon (`/drop`, sent by the mod when a real weapon object fell near its player)
//!   lies on the server until someone near it sends `/pickup`: the first one gets it, everyone
//!   else sees it gone. Only a weapon the player carried (last report, the few seconds before,
//!   or the saved account) can be dropped. Owners picking their own back keep it; an owner whose
//!   `/pickup` comes after someone else took it gets [`SessionEvent::TakeWeapon`] for it.
//! - Weapons with more than [`MAX_LINE_KEYS`] attachments: the rest travel in `/dropkeys` lines
//!   before `/drop`, and in `$VLMP:EK` lines before `GiveWeapon` / `DropSpawn` to mods with
//!   `caps::ECONOMY_KEYS`.
//!
//! [`SessionEvent::GiveWeapon`]: crate::SessionEvent::GiveWeapon
//! [`SessionEvent::TakeWeapon`]: crate::SessionEvent::TakeWeapon
//! [`MAX_LINE_KEYS`]: crate::MAX_LINE_KEYS

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use vicelink_mp_proto::caps;
use vicelink_mp_proto::math::vec3_dist;

use super::weapon_names;
use super::{Datagram, Server};
use crate::session_events::{perm, 
    MORE_KEYS_PER_LINE, ammo_list, encode_balance, encode_drop_gone, encode_drop_spawn, encode_give_weapon, encode_more_keys,
    encode_saved_ammo, encode_take_weapon, parse_ammo_list, parse_hex_list,
};

/// After a join, loadout reports only add to the saved weapons for this long.
pub const RESTORE_GRACE: Duration = Duration::from_secs(20);
/// A dropped weapon nobody picks up disappears after this.
pub const DROP_TTL: Duration = Duration::from_secs(600);
/// Reach for `/pickup` (server side, from the player's last position).
pub const PICKUP_REACH_M: f32 = 5.0;
/// A drop must be this close to where the player stands.
pub const DROP_REACH_M: f32 = 10.0;
pub const MAX_DROPS_PER_PLAYER: usize = 20;
pub const MAX_DROPS: usize = 200;
/// A weapon that left the player's reported loadout this recently may still be dropped (the mod
/// sends `/drop` once it sees the weapon on the ground, which can be after the report).
pub const DROP_LATE: Duration = Duration::from_secs(15);
/// Picked-up drops are remembered this long, for an owner's late `/pickup`.
pub const TAKEN_MEMORY: Duration = Duration::from_secs(120);
/// Most money one account may hold in `cash` or `bank`.
pub const MAX_MONEY: i64 = 1_000_000_000_000;

/// One account's saved state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Account {
    pub cash: i64,
    pub bank: i64,
    /// Weapons carried with their attachment keys.
    pub weapons: Vec<(u32, Vec<u32>)>,
    /// Rounds the player last had for each saved weapon (0.25.0, `caps::AMMO`); a weapon not
    /// here comes back full.
    pub ammo: Vec<(u32, i32)>,
}

/// All accounts, kept in a tab-separated text file (`key  cash  bank  weapon=k,k;weapon=  weapon=rounds,…`).
/// The ammo column (0.25.0) is the last: older servers read the first four and skip it.
#[derive(Debug, Default)]
pub struct Ledger {
    accounts: BTreeMap<String, Account>,
    file: Option<PathBuf>,
    /// Why the last save failed (taken and logged by the server).
    save_error: Option<String>,
}

impl Ledger {
    pub fn load(file: Option<PathBuf>) -> Self {
        let mut l = Self { file, ..Self::default() };
        if let Some(text) = l.file.as_ref().and_then(|f| std::fs::read_to_string(f).ok()) {
            l.accounts = text.lines().filter(|s| !s.starts_with(';')).filter_map(parse_line).collect();
        }
        l
    }

    pub fn len(&self) -> usize {
        self.accounts.len()
    }

    pub fn get(&self, key: &str) -> Account {
        self.accounts.get(key).cloned().unwrap_or_default()
    }

    /// Changes `key`'s account and writes the file when something changed.
    pub fn update(&mut self, key: &str, f: impl FnOnce(&mut Account)) {
        let mut a = self.get(key);
        f(&mut a);
        a.cash = a.cash.clamp(0, MAX_MONEY);
        a.bank = a.bank.clamp(0, MAX_MONEY);
        if self.accounts.get(key) != Some(&a) {
            self.accounts.insert(key.to_owned(), a);
            self.save();
        }
    }

    /// Moves `from`'s account to `to` when `to` has none yet (and saves). True when moved.
    pub fn rename(&mut self, from: &str, to: &str) -> bool {
        if from == to || self.accounts.contains_key(to) {
            return false;
        }
        let Some(a) = self.accounts.remove(from) else { return false };
        self.accounts.insert(to.to_owned(), a);
        self.save();
        true
    }

    /// Why the last save failed, once.
    pub fn take_save_error(&mut self) -> Option<String> {
        self.save_error.take()
    }

    pub fn save(&mut self) {
        let Some(f) = &self.file else { return };
        let mut text = String::from("; Vice Link money and weapons per player: key, cash, bank, weapon=attachments;..., weapon=rounds,...\n");
        for (k, a) in &self.accounts {
            text.push_str(&format_line(k, a));
            text.push('\n');
        }
        // Write, flush to disk, then rename, so a crash or power cut mid-write never loses the file.
        let tmp = f.with_extension("txt.tmp");
        let written = std::fs::File::create(&tmp).and_then(|mut file| {
            std::io::Write::write_all(&mut file, text.as_bytes())?;
            file.sync_all()
        });
        if let Err(e) = written.and_then(|()| std::fs::rename(&tmp, f)) {
            self.save_error = Some(format!("could not save {}: {e}", f.display()));
        }
    }
}

fn format_line(key: &str, a: &Account) -> String {
    let weapons: Vec<String> = a
        .weapons
        .iter()
        .map(|(w, keys)| format!("{w:x}={}", keys.iter().map(|k| format!("{k:x}")).collect::<Vec<_>>().join(",")))
        .collect();
    format!("{}\t{}\t{}\t{}\t{}", key.replace(['\t', '\n', '\r'], " "), a.cash, a.bank, weapons.join(";"), ammo_list(&a.ammo))
}

fn parse_line(line: &str) -> Option<(String, Account)> {
    let mut f = line.split('\t');
    let key = f.next()?.trim().to_owned();
    let cash = f.next()?.trim().parse().ok()?;
    let bank = f.next()?.trim().parse().ok()?;
    let mut weapons = Vec::new();
    for item in f.next().unwrap_or("").split(';').filter(|s| !s.is_empty()) {
        let (w, keys) = item.split_once('=')?;
        let keys = keys.split(',').filter(|s| !s.is_empty()).map(|k| u32::from_str_radix(k, 16).ok()).collect::<Option<Vec<_>>>()?;
        weapons.push((u32::from_str_radix(w, 16).ok()?, keys));
    }
    // A broken ammo column costs only the ammo (the weapons come back full), never the account.
    let mut ammo: Vec<(u32, i32)> = f
        .next()
        .unwrap_or("")
        .split(',')
        .filter_map(|p| parse_ammo_list(p).and_then(|v| v.into_iter().next()))
        .filter(|(w, _)| weapons.iter().any(|(s, _)| s == w))
        .collect();
    ammo.dedup_by_key(|(w, _)| *w);
    (!key.is_empty()).then_some((key, Account { cash, bank, weapons, ammo }))
}

/// A weapon lying in the world.
#[derive(Clone, Debug)]
pub struct Drop {
    pub owner: u16,
    pub weapon: u32,
    pub keys: Vec<u32>,
    pub pos: [f32; 3],
    pub at: Instant,
}

/// Server-wide economy state.
#[derive(Debug, Default)]
pub struct Economy {
    pub ledger: Ledger,
    pub drops: BTreeMap<u32, Drop>,
    next_drop: u32,
    /// Drops someone picked up, kept [`TAKEN_MEMORY`]: id -> (drop, taker, when).
    taken: BTreeMap<u32, (Drop, u16, Instant)>,
}

impl Economy {
    pub fn new(file: Option<PathBuf>) -> Self {
        Self { ledger: Ledger::load(file), ..Self::default() }
    }
}

/// One connected player's economy state.
#[derive(Clone, Debug, Default)]
pub struct PlayerEcon {
    /// Ledger key (`fluxer:<name>` or `name:<name>`); `None` until known.
    pub key: Option<String>,
    /// Money for this visit when the player has no key.
    pub visit: Account,
    pub joined_at: Option<Instant>,
    /// Attachments the player last reported per weapon.
    pub mods: HashMap<u32, Vec<u32>>,
    /// The player's last reported carried weapons.
    pub loadout: Vec<u32>,
    /// Weapons that left the reported loadout, and when (kept [`DROP_LATE`]).
    pub left: Vec<(u32, Instant)>,
    /// Keys from `/dropkeys` waiting for the `/drop` that follows.
    pub more_keys: Vec<u32>,
}

fn parse_amount(s: &str) -> Option<i64> {
    let v: i64 = s.trim().trim_start_matches('$').replace([',', '_'], "").parse().ok()?;
    (1..=MAX_MONEY).contains(&v).then_some(v)
}

fn money(v: i64) -> String {
    let digits = v.abs().to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    format!("{}${out}", if v < 0 { "-" } else { "" })
}

impl Server {
    fn econ_on(&self, id: u16) -> bool {
        self.clients.iter().any(|c| c.id == id && c.caps & caps::ECONOMY != 0)
    }

    /// The player's account (saved or for this visit).
    pub(super) fn account_of(&self, id: u16) -> Account {
        let Some(c) = self.clients.iter().find(|c| c.id == id) else { return Account::default() };
        match &c.econ.key {
            Some(k) => self.economy.ledger.get(k),
            None => c.econ.visit.clone(),
        }
    }

    /// Changes a saved account; a failed save is logged.
    fn ledger_update(&mut self, key: &str, f: impl FnOnce(&mut Account)) {
        self.economy.ledger.update(key, f);
        if let Some(e) = self.economy.ledger.take_save_error() {
            self.cfg.logger.warn(format!("[economy] {e}"));
        }
    }

    pub(super) fn update_account(&mut self, id: u16, f: impl FnOnce(&mut Account)) {
        let Some(i) = self.clients.iter().position(|c| c.id == id) else { return };
        match self.clients[i].econ.key.clone() {
            Some(k) => self.ledger_update(&k, f),
            None => {
                let a = &mut self.clients[i].econ.visit;
                f(a);
                a.cash = a.cash.clamp(0, MAX_MONEY);
                a.bank = a.bank.clamp(0, MAX_MONEY);
            }
        }
    }

    pub(super) fn send_balance(&mut self, id: u16, now: Instant) -> Vec<Datagram> {
        if !self.econ_on(id) {
            return Vec::new();
        }
        let a = self.account_of(id);
        self.send_event(id, 0, encode_balance(a.cash, a.bank), now)
    }

    /// The key a player's money is saved under, once it is known.
    fn econ_key_for(&self, id: u16) -> Option<String> {
        let c = self.clients.iter().find(|c| c.id == id)?;
        if !self.cfg.keys_by_account() {
            Some(format!("name:{}", c.name.to_lowercase()))
        } else {
            c.account_id.clone()
        }
    }

    /// Joined (no accounts checked) or verified: load the saved account, send the balance and
    /// put the saved weapons back on the character, and every lying weapon.
    pub(super) fn econ_attach(&mut self, id: u16, now: Instant) -> Vec<Datagram> {
        let mut out = Vec::new();
        if !self.econ_on(id) {
            return out;
        }
        let key = self.econ_key_for(id);
        let Some(i) = self.clients.iter().position(|c| c.id == id) else { return out };
        if self.clients[i].econ.joined_at.is_none() {
            self.clients[i].econ.joined_at = Some(now);
            let drops: Vec<(u32, Drop)> = self.economy.drops.iter().map(|(k, d)| (*k, d.clone())).collect();
            for (did, d) in drops {
                out.extend(self.send_keyed(id, &d.keys, encode_drop_spawn(did, d.owner, d.weapon, d.pos, &d.keys), now));
            }
        }
        if let Some(key) = key
            && self.clients[i].econ.key.as_ref() != Some(&key)
        {
            // What the visit earned before the account was known goes into the account.
            let visit = std::mem::take(&mut self.clients[i].econ.visit);
            // Before 0.20.0 a verified account was saved under its Fluxer name: moved to the id once.
            if let Some(name) = self.clients[i].account.as_ref().filter(|_| key.starts_with("fluxer:")) {
                let old = format!("fluxer:{}", name.to_lowercase());
                if self.economy.ledger.rename(&old, &key) {
                    self.cfg.logger.info(format!("[economy] {old} moved to {key} (saved by account id now)"));
                }
            }
            self.clients[i].econ.key = Some(key.clone());
            self.clients[i].econ.joined_at = Some(now);
            self.ledger_update(&key, |a| {
                a.cash = a.cash.saturating_add(visit.cash);
                a.bank = a.bank.saturating_add(visit.bank);
            });
            let saved = self.economy.ledger.get(&key);
            self.cfg.logger.info(format!(
                "[economy] {} (id={id}) account {key}: cash {}, bank {}, {} saved weapons",
                self.name_of(id),
                saved.cash,
                saved.bank,
                saved.weapons.len()
            ));
            // The rounds first, so each weapon comes back with them (mods that read them).
            if !saved.ammo.is_empty() && self.clients.iter().any(|c| c.id == id && c.caps & caps::AMMO != 0) {
                for p in encode_saved_ammo(&saved.ammo) {
                    out.extend(self.send_event(id, 0, p, now));
                }
            }
            for (w, keys) in &saved.weapons {
                out.extend(self.send_keyed(id, keys, encode_give_weapon(*w, keys), now));
            }
        }
        out.extend(self.send_balance(id, now));
        out
    }

    /// The player's carried weapons changed (their own `Loadout` report).
    pub(super) fn econ_on_loadout(&mut self, id: u16, weapons: &[u32], now: Instant) {
        let Some(c) = self.clients.iter_mut().find(|c| c.id == id) else { return };
        let e = &mut c.econ;
        e.left.retain(|(w, t)| now.saturating_duration_since(*t) < DROP_LATE && !weapons.contains(w));
        e.left.extend(e.loadout.iter().filter(|w| !weapons.contains(w)).map(|w| (*w, now)));
        e.loadout = weapons.to_vec();
        let (mods, in_grace) = (e.mods.clone(), e.joined_at.is_none_or(|t| now.saturating_duration_since(t) < RESTORE_GRACE));
        self.update_account(id, |a| {
            let mut next: Vec<(u32, Vec<u32>)> = weapons
                .iter()
                .map(|w| (*w, mods.get(w).cloned().or_else(|| a.weapons.iter().find(|(s, _)| s == w).map(|(_, k)| k.clone())).unwrap_or_default()))
                .collect();
            if in_grace {
                next.extend(a.weapons.iter().filter(|(w, _)| !weapons.contains(w)).cloned());
            }
            a.weapons = next;
            let kept = &a.weapons;
            a.ammo.retain(|(w, _)| kept.iter().any(|(s, _)| s == w));
        });
    }

    /// `/ammo w=n,…` from the player's mod: the rounds of weapons they carry (0.25.0). Silent.
    /// Ignored for [`RESTORE_GRACE`] after a join (their weapons are still coming back with
    /// the saved rounds) and for weapons not in their account.
    pub(super) fn econ_on_ammo(&mut self, id: u16, list: &str, now: Instant) {
        let Some(pairs) = parse_ammo_list(list) else { return };
        let Some(c) = self.clients.iter().find(|c| c.id == id) else { return };
        if c.econ.joined_at.is_none_or(|t| now.saturating_duration_since(t) < RESTORE_GRACE) {
            return;
        }
        self.update_account(id, |a| {
            for (w, n) in pairs {
                if !a.weapons.iter().any(|(s, _)| *s == w) {
                    continue;
                }
                match a.ammo.iter_mut().find(|(s, _)| *s == w) {
                    Some(e) => e.1 = n,
                    None => a.ammo.push((w, n)),
                }
            }
        });
    }

    /// The player's attachments on `weapon` (their own `WeaponMods` report).
    /// `/spent <n>` (0.25.0, `caps::WALLET`): money left the game's own wallet (a shop). Taken
    /// from cash, then the bank, never below 0; silent. Only ever lowers the balance, so it needs
    /// no trust; the new balance goes back and sets the game's wallet.
    pub(super) fn econ_on_spent(&mut self, id: u16, n: Option<i64>, now: Instant) -> Vec<Datagram> {
        let Some(n) = n.filter(|&n| n > 0) else { return Vec::new() };
        if !self.econ_on(id) {
            return Vec::new();
        }
        self.update_account(id, |a| {
            let cash = n.min(a.cash);
            a.cash -= cash;
            a.bank -= (n - cash).min(a.bank);
        });
        let name = self.name_of(id);
        self.cfg.logger.info(format!("[economy] {name} spent {n} in the game"));
        self.send_balance(id, now)
    }

    pub(super) fn econ_on_mods(&mut self, id: u16, weapon: u32, keys: &[u32]) {
        if let Some(c) = self.clients.iter_mut().find(|c| c.id == id) {
            c.econ.mods.insert(weapon, keys.to_vec());
        }
        self.update_account(id, |a| {
            if let Some(e) = a.weapons.iter_mut().find(|(w, _)| *w == weapon) {
                e.1 = keys.to_vec();
            }
        });
    }

    /// Lying weapons past [`DROP_TTL`] go away (called from `tick`).
    pub(super) fn econ_tick(&mut self, now: Instant) -> Vec<Datagram> {
        let expired: Vec<u32> = self.economy.drops.iter().filter(|(_, d)| now.saturating_duration_since(d.at) >= DROP_TTL).map(|(k, _)| *k).collect();
        let mut out = Vec::new();
        for id in expired {
            self.economy.drops.remove(&id);
            out.extend(self.econ_broadcast(encode_drop_gone(id, 0), now));
        }
        out
    }

    fn econ_broadcast(&mut self, ev: vicelink_mp_proto::EventPayload, now: Instant) -> Vec<Datagram> {
        self.econ_broadcast_keyed(&[], ev, now)
    }

    /// `ev` (a line made with `keys`) to every economy player, after the `$VLMP:EK` lines with
    /// the keys that did not fit, to those that read them.
    fn econ_broadcast_keyed(&mut self, keys: &[u32], ev: vicelink_mp_proto::EventPayload, now: Instant) -> Vec<Datagram> {
        let ids: Vec<u16> = self.clients.iter().filter(|c| c.caps & caps::ECONOMY != 0).map(|c| c.id).collect();
        let mut out = Vec::new();
        for id in ids {
            out.extend(self.send_keyed(id, keys, ev.clone(), now));
        }
        out
    }

    /// `ev` (a `GiveWeapon` / `DropSpawn` line made with `keys`) to `id`, after the `$VLMP:EK`
    /// lines with the keys past the first 15 when its mod reads them (`caps::ECONOMY_KEYS`).
    fn send_keyed(&mut self, id: u16, keys: &[u32], ev: vicelink_mp_proto::EventPayload, now: Instant) -> Vec<Datagram> {
        let long = self.clients.iter().any(|c| c.id == id && c.caps & caps::ECONOMY_KEYS != 0);
        let mut out = Vec::new();
        for more in if long { encode_more_keys(keys) } else { Vec::new() } {
            out.extend(self.send_event(id, 0, more, now));
        }
        out.extend(self.send_event(id, 0, ev, now));
        out
    }

    /// Economy chat commands; `None` when `cmd` is not one of them.
    /// `perms`: the sender's staff permissions (`/give` `/take` need economy, `/inv` see_inventory).
    pub(super) fn econ_command(&mut self, sender: u16, cmd: &str, rest: &str, perms: u32, now: Instant) -> Option<Vec<Datagram>> {
        let words: Vec<&str> = rest.split_whitespace().collect();
        Some(match cmd {
            "/money" | "/balance" | "/bank" => {
                let a = self.account_of(sender);
                let note = if self.clients.iter().any(|c| c.id == sender && c.econ.key.is_none()) { " (not saved: sign in to keep it)" } else { "" };
                let mut out = self.tell(sender, &format!("Cash {}, bank {}{note}", money(a.cash), money(a.bank)), now);
                out.extend(self.send_balance(sender, now));
                out
            }
            "/pay" => {
                let (who, amount) = super::commands::split_target_pub(rest);
                let (Some(to), Some(n)) = (self.find_player(&who), parse_amount(&amount)) else {
                    return Some(self.tell(sender, "Usage: /pay <player> <amount> (from your cash)", now));
                };
                if to == sender {
                    return Some(self.tell(sender, "That's you", now));
                }
                if self.account_of(sender).cash < n {
                    return Some(self.tell(sender, "You don't have that much cash", now));
                }
                self.update_account(sender, |a| a.cash -= n);
                self.update_account(to, |a| a.cash = a.cash.saturating_add(n));
                let (me, them) = (self.name_of(sender), self.name_of(to));
                self.cfg.logger.info(format!("[economy] {me} paid {them} {n}"));
                let mut out = self.tell(sender, &format!("You paid {them} {}", money(n)), now);
                out.extend(self.tell(to, &format!("{me} paid you {}", money(n)), now));
                out.extend(self.send_balance(sender, now));
                out.extend(self.send_balance(to, now));
                out
            }
            "/deposit" | "/withdraw" => {
                let Some(n) = words.first().and_then(|w| parse_amount(w)) else {
                    return Some(self.tell(sender, &format!("Usage: {cmd} <amount>"), now));
                };
                let a = self.account_of(sender);
                let deposit = cmd == "/deposit";
                if (deposit && a.cash < n) || (!deposit && a.bank < n) {
                    return Some(self.tell(sender, &format!("You don't have that much {}", if deposit { "cash" } else { "in the bank" }), now));
                }
                let d = if deposit { n } else { -n };
                self.update_account(sender, |a| {
                    a.cash -= d;
                    a.bank += d;
                });
                let mut out = self.tell(sender, &format!("{} {}", if deposit { "Deposited" } else { "Withdrew" }, money(n)), now);
                out.extend(self.send_balance(sender, now));
                out
            }
            "/give" | "/take" if perms & perm::ECONOMY != 0 => self.admin_give_take(sender, cmd == "/give", rest, now),
            "/inv" if perms & perm::SEE_INVENTORY != 0 => {
                let (who, _) = super::commands::split_target_pub(rest);
                let Some(id) = self.find_player(&who) else {
                    return Some(self.tell(sender, &format!("No player called '{who}' here"), now));
                };
                let a = self.account_of(id);
                let weapons: Vec<String> = a.weapons.iter().map(|(w, k)| if k.is_empty() { weapon_names::name(*w) } else { format!("{} (+{})", weapon_names::name(*w), k.len()) }).collect();
                let line = format!("{}: cash {}, bank {}, weapons: {}", self.name_of(id), money(a.cash), money(a.bank), if weapons.is_empty() { "none".into() } else { weapons.join(", ") });
                self.tell(sender, &line, now)
            }
            "/give" | "/take" => self.tell(sender, "You can't do that (needs the economy permission)", now),
            "/inv" => self.tell(sender, "You can't do that (needs the see_inventory permission)", now),
            "/dropkeys" => {
                // Keys for the `/drop` that follows (a weapon with more than 15 attachments).
                if let Some(c) = self.clients.iter_mut().find(|c| c.id == sender)
                    && let Some(keys) = words.first().and_then(|w| parse_hex_list(w, MORE_KEYS_PER_LINE))
                {
                    c.econ.more_keys.extend(keys);
                    c.econ.more_keys.truncate(vicelink_mp_proto::MAX_WEAPON_MODS + 1);
                }
                Vec::new()
            }
            "/ammo" => {
                self.econ_on_ammo(sender, words.first().copied().unwrap_or(""), now);
                Vec::new()
            }
            "/spent" => self.econ_on_spent(sender, words.first().and_then(|w| parse_amount(w)), now),
            "/drop" => self.on_drop(sender, &words, now),
            "/pickup" => self.on_pickup(sender, words.first().and_then(|w| w.parse().ok()), now),
            _ => return None,
        })
    }

    /// `/give <player> cash|bank <amount>`, `/give <player> weapon <name>`, and `/take` the same
    /// (`/take <player> weapon all` takes every weapon).
    fn admin_give_take(&mut self, sender: u16, give: bool, rest: &str, now: Instant) -> Vec<Datagram> {
        let cmd = if give { "/give" } else { "/take" };
        let usage = format!("Usage: {cmd} <player> cash|bank <amount>   {cmd} <player> weapon <name>{}", if give { "" } else { "|all" });
        let (who, after) = super::commands::split_target_pub(rest);
        let (what, arg) = after.split_once(char::is_whitespace).map_or((after.as_str(), ""), |(a, b)| (a, b.trim()));
        let Some(id) = self.find_player(&who) else {
            return self.tell(sender, &format!("No player called '{who}' here"), now);
        };
        let them = self.name_of(id);
        let me = self.name_of(sender);
        // Taking is acting on someone: only from a lower rank (giving is fine, also to yourself).
        if !give && id != sender && !super::staff::outranks(self.actor_rank(sender), self.role_of(id).0) {
            return self.tell(sender, &format!("{them} has the same rank as you or higher"), now);
        }
        let target = self.label_of(id);
        match what.to_lowercase().as_str() {
            "cash" | "money" | "bank" => {
                let Some(n) = parse_amount(arg) else { return self.tell(sender, &usage, now) };
                let bank = what.eq_ignore_ascii_case("bank");
                let d = if give { n } else { -n };
                self.update_account(id, |a| {
                    let v = if bank { &mut a.bank } else { &mut a.cash };
                    *v = v.saturating_add(d);
                });
                let place = if bank { "bank" } else { "cash" };
                self.cfg.logger.info(format!("[economy] admin {me} {cmd} {them} {place} {n}"));
                self.audit(sender, &cmd[1..], &target, &format!("{place} {n}"), None);
                let mut out = self.tell(sender, &format!("{} {them} {} {place}", if give { "Gave" } else { "Took from" }, money(n)), now);
                if id != sender {
                    out.extend(self.tell(id, &format!("An admin {} {} {place}", if give { "gave you" } else { "took" }, money(n)), now));
                }
                out.extend(self.send_balance(id, now));
                out
            }
            "weapon" | "gun" => {
                if !self.econ_on(id) {
                    return self.tell(sender, &format!("{them}'s mod is too old for that"), now);
                }
                if !give && arg.eq_ignore_ascii_case("all") {
                    self.update_account(id, |a| a.weapons.clear());
                    self.cfg.logger.info(format!("[economy] admin {me} took every weapon from {them}"));
                self.audit(sender, "take", &target, "every weapon", None);
                    let mut out = self.send_event(id, 0, encode_take_weapon(0), now);
                    out.extend(self.tell(sender, &format!("Took every weapon from {them}"), now));
                    return out;
                }
                let w = match weapon_names::find(arg) {
                    Ok(w) => w,
                    Err(e) => return self.tell(sender, &e, now),
                };
                let name = weapon_names::name(w);
                self.cfg.logger.info(format!("[economy] admin {me} {cmd} {them} weapon {name}"));
                self.audit(sender, &cmd[1..], &target, &format!("weapon {name}"), None);
                let mut out = if give {
                    self.update_account(id, |a| {
                        if !a.weapons.iter().any(|(s, _)| *s == w) {
                            a.weapons.push((w, Vec::new()));
                        }
                    });
                    self.send_event(id, 0, encode_give_weapon(w, &[]), now)
                } else {
                    self.update_account(id, |a| a.weapons.retain(|(s, _)| *s != w));
                    self.send_event(id, 0, encode_take_weapon(w), now)
                };
                out.extend(self.tell(sender, &format!("{} {them}: {name}", if give { "Gave" } else { "Took from" }), now));
                out
            }
            _ => self.tell(sender, &usage, now),
        }
    }

    /// `/drop <weapon hex> <x,y,z> [keys hex,...]` from the mod when its player dropped a weapon.
    fn on_drop(&mut self, sender: u16, words: &[&str], now: Instant) -> Vec<Datagram> {
        let parsed = (|| {
            let w = u32::from_str_radix(words.first()?, 16).ok().filter(|&w| w != 0)?;
            let p: Vec<f32> = words.get(1)?.split(',').map(|f| f.parse().ok()).collect::<Option<_>>()?;
            let pos: [f32; 3] = p.try_into().ok()?;
            let keys = words.get(2).map_or(Some(Vec::new()), |k| k.split(',').filter(|s| !s.is_empty()).map(|h| u32::from_str_radix(h, 16).ok()).collect::<Option<Vec<_>>>())?;
            (pos.iter().all(|v| v.is_finite()) && keys.len() <= vicelink_mp_proto::MAX_WEAPON_MODS).then_some((w, pos, keys))
        })();
        let more = self.clients.iter_mut().find(|c| c.id == sender).map(|c| std::mem::take(&mut c.econ.more_keys)).unwrap_or_default();
        let Some((weapon, pos, mut keys)) = parsed else { return Vec::new() };
        keys.extend(more);
        if keys.len() > vicelink_mp_proto::MAX_WEAPON_MODS {
            self.cfg.logger.warn(format!("[economy] drop from {} refused: {} attachments", self.name_of(sender), keys.len()));
            return Vec::new();
        }
        let Some(c) = self.clients.iter().find(|c| c.id == sender) else { return Vec::new() };
        let near = c.pos().is_some_and(|p| vec3_dist(p, pos) <= DROP_REACH_M);
        // Only a weapon the player really had: in the last report, just left it, or saved.
        let carried = c.econ.loadout.contains(&weapon)
            || c.econ.left.iter().any(|(w, t)| *w == weapon && now.saturating_duration_since(*t) < DROP_LATE)
            || self.account_of(sender).weapons.iter().any(|(w, _)| *w == weapon);
        let mine = self.economy.drops.values().filter(|d| d.owner == sender).count();
        if !carried {
            let names = |ws: &mut dyn Iterator<Item = u32>| ws.map(weapon_names::name).collect::<Vec<_>>().join(", ");
            self.cfg.logger.warn(format!(
                "[economy] drop of {} from {} refused: not one of their weapons (last carried list: {}; left lately: {})",
                weapon_names::name(weapon),
                self.name_of(sender),
                names(&mut c.econ.loadout.iter().copied()),
                names(&mut c.econ.left.iter().map(|(w, _)| *w)),
            ));
            return Vec::new();
        }
        if !near || mine >= MAX_DROPS_PER_PLAYER || self.economy.drops.len() >= MAX_DROPS {
            self.cfg.logger.warn(format!("[economy] drop from {} refused (near={near}, theirs={mine}, all={})", self.name_of(sender), self.economy.drops.len()));
            return self.tell(sender, "That weapon could not be shared (too far or too many on the ground)", now);
        }
        if let Some(c) = self.clients.iter_mut().find(|c| c.id == sender) {
            // One drop per weapon that left: a second `/drop` needs it carried again.
            c.econ.left.retain(|(w, _)| *w != weapon);
            c.econ.loadout.retain(|w| *w != weapon);
        }
        self.economy.next_drop = self.economy.next_drop.wrapping_add(1).max(1);
        let id = self.economy.next_drop;
        self.economy.drops.insert(id, Drop { owner: sender, weapon, keys: keys.clone(), pos, at: now });
        self.update_account(sender, |a| a.weapons.retain(|(w, _)| *w != weapon));
        self.cfg.logger.info(format!("[economy] {} dropped {} (drop {id})", self.name_of(sender), weapon_names::name(weapon)));
        self.econ_broadcast_keyed(&keys, encode_drop_spawn(id, sender, weapon, pos, &keys), now)
    }

    /// `/pickup <id>`: the first player near it gets the weapon.
    fn on_pickup(&mut self, sender: u16, id: Option<u32>, now: Instant) -> Vec<Datagram> {
        let Some(id) = id else { return Vec::new() };
        let Some(d) = self.economy.drops.get(&id).cloned() else {
            // Too late. An owner who picked their own back in the game must give it up again.
            self.economy.taken.retain(|_, (_, _, t)| now.saturating_duration_since(*t) < TAKEN_MEMORY);
            return match self.economy.taken.get(&id) {
                Some((d, taker, _)) if d.owner == sender && *taker != sender => {
                    let weapon = d.weapon;
                    self.cfg.logger.info(format!(
                        "[economy] {} picked their {} back after {} took it (drop {id}): taken off again",
                        self.name_of(sender),
                        weapon_names::name(weapon),
                        self.name_of(*taker)
                    ));
                    self.update_account(sender, |a| a.weapons.retain(|(w, _)| *w != weapon));
                    self.send_event(sender, 0, encode_take_weapon(weapon), now)
                }
                _ => Vec::new(),
            };
        };
        let at = self.clients.iter().find(|c| c.id == sender).and_then(|c| c.pos());
        if !at.is_some_and(|p| vec3_dist(p, d.pos) <= PICKUP_REACH_M) {
            return self.tell(sender, "Too far away to pick that up", now);
        }
        self.economy.drops.remove(&id);
        self.economy.taken.retain(|_, (_, _, t)| now.saturating_duration_since(*t) < TAKEN_MEMORY);
        self.economy.taken.insert(id, (d.clone(), sender, now));
        self.cfg.logger.info(format!("[economy] {} picked up {} (drop {id}, dropped by {})", self.name_of(sender), weapon_names::name(d.weapon), self.name_of(d.owner)));
        let mut out = self.econ_broadcast(encode_drop_gone(id, sender), now);
        if sender != d.owner {
            out.extend(self.send_keyed(sender, &d.keys, encode_give_weapon(d.weapon, &d.keys), now));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ledger_lines_roundtrip() {
        let a = Account { cash: 12, bank: 3_000, weapons: vec![(0x362c_337e, vec![1, 0xabc]), (7, vec![])], ammo: vec![(0x362c_337e, 140)] };
        let line = format_line("fluxer:bob", &a);
        assert_eq!(parse_line(&line), Some(("fluxer:bob".into(), a)));
        assert_eq!(parse_line("x\t1\t2\t"), Some(("x".into(), Account { cash: 1, bank: 2, weapons: vec![], ammo: vec![] })));
        // A line from before 0.25.0 (no ammo column), and a broken ammo column, keep the account.
        assert_eq!(parse_line("x\t1\t2\t7=").map(|(_, a)| (a.weapons.len(), a.ammo.len())), Some((1, 0)));
        assert_eq!(parse_line("x\t1\t2\t7=\t7=oops,9=4,7=12").map(|(_, a)| a.ammo), Some(vec![(7, 12)]), "only saved weapons, bad pairs skipped");
        assert_eq!(parse_line("x\tnope\t2\t"), None);
    }

    #[test]
    fn ledger_saves_and_clamps() {
        let dir = std::env::temp_dir().join(format!("g2mp_econ_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let f = dir.join("economy.txt");
        let _ = std::fs::remove_file(&f);
        let mut l = Ledger::load(Some(f.clone()));
        l.update("k", |a| {
            a.cash = -5;
            a.bank = MAX_MONEY + 1;
            a.weapons.push((9, vec![2]));
        });
        let back = Ledger::load(Some(f));
        assert_eq!(back.get("k"), Account { cash: 0, bank: MAX_MONEY, weapons: vec![(9, vec![2])], ammo: vec![] });
    }

    #[test]
    fn ledger_rename_moves_once_and_never_overwrites() {
        let mut l = Ledger::load(None);
        l.update("fluxer:tide", |a| a.cash = 50);
        assert!(l.rename("fluxer:tide", "fluxer:123"));
        assert_eq!(l.get("fluxer:123").cash, 50);
        assert!(!l.rename("fluxer:tide", "fluxer:123"), "nothing left to move");
        l.update("fluxer:bob", |a| a.cash = 7);
        assert!(!l.rename("fluxer:bob", "fluxer:123"), "an id that has money keeps it");
        assert_eq!((l.get("fluxer:123").cash, l.get("fluxer:bob").cash), (50, 7));
    }

    mod server {
        use super::super::*;
        use crate::config::Config;
        use crate::session_events::{MAX_LINE_KEYS, SessionEvent, decode_session_event};
        use std::net::SocketAddr;
        use vicelink_mp_proto::{Hello, MP_VERSION, Packet, Payload, PlayerState, PlayerStateMsg, ReliableEventsMsg};

        fn addr(n: u8) -> SocketAddr {
            SocketAddr::from(([127, 0, 0, 1], 32_000 + u16::from(n)))
        }

        /// A server with players "Ana" (1) and "Ben" (2) standing at the origin.
        fn two_players(ben_caps: u32, t0: Instant) -> (Server, u16, u16) {
            let mut srv = Server::new(Config::default(), t0);
            for (n, name, c) in [(1u8, "Ana", caps::ALL_V3), (2, "Ben", ben_caps)] {
                let h = Hello { nonce: u32::from(n), mp_version: MP_VERSION.into(), player_name: name.into(), caps: c, password: String::new(), host_key: None };
                let _ = srv.on_datagram(addr(n), &Packet::new(1, 0, 0, 10, Payload::Hello(h)).encode().unwrap(), t0);
            }
            let ids: Vec<u16> = srv.clients.iter().map(|c| c.id).collect();
            for (n, id) in [(1u8, ids[0]), (2, ids[1])] {
                let st = PlayerStateMsg { player_id: id, state: PlayerState { pos: [0.0, 0.0, 10.0], ..PlayerState::default() } };
                let _ = srv.on_datagram(addr(n), &Packet::new(2, 0, 0, 10, Payload::PlayerState(st)).encode().unwrap(), t0);
            }
            (srv, ids[0], ids[1])
        }

        /// Economy notices `n` got, each once.
        fn notices(out: &[Datagram], n: u8) -> Vec<SessionEvent> {
            let mut seen = std::collections::BTreeSet::new();
            out.iter()
                .filter(|(a, _)| *a == addr(n))
                .filter_map(|(_, b)| Packet::decode(b).ok())
                .filter_map(|p| if let Payload::ReliableEvents(ReliableEventsMsg { events }) = p.payload { Some(events) } else { None })
                .flatten()
                .filter(|e| seen.insert(e.event_seq))
                .filter_map(|e| decode_session_event(&e))
                .filter(|e| matches!(e, SessionEvent::GiveWeapon { .. } | SessionEvent::TakeWeapon { .. } | SessionEvent::DropSpawn { .. } | SessionEvent::DropGone { .. } | SessionEvent::MoreKeys { .. } | SessionEvent::SavedAmmo { .. }))
                .collect()
        }

        #[test]
        fn drops_need_the_weapon_and_carry_all_40_attachments() {
            let t0 = Instant::now();
            let (mut srv, ana, _) = two_players(caps::ALL_V3, t0);
            let (rifle, pistol) = (0x1111_0001u32, 0x1111_0002u32);
            srv.econ_on_loadout(ana, &[pistol], t0);
            // Not one of hers: refused, nothing lies anywhere.
            let out = srv.run_command(ana, &format!("/drop {rifle:x} 1.0,0.0,10.0"), t0);
            assert!(notices(&out, 2).is_empty());
            assert!(srv.economy.drops.is_empty());

            // Her pistol with 40 attachments, reported gone before the `/drop` (the mod sends it
            // once it saw the weapon on the ground): 15 keys on the line, 25 in two `/dropkeys`.
            let keys: Vec<u32> = (0..40).map(|i| 0xa000_0000 + i).collect();
            let t1 = t0 + Duration::from_secs(3);
            srv.econ_on_loadout(ana, &[], t1);
            let hex = |k: &[u32]| k.iter().map(|k| format!("{k:x}")).collect::<Vec<_>>().join(",");
            let _ = srv.run_command(ana, &format!("/dropkeys {}", hex(&keys[15..35])), t1);
            let _ = srv.run_command(ana, &format!("/dropkeys {}", hex(&keys[35..])), t1);
            let line = format!("/drop {pistol:x} 1.0,0.0,10.0 {}", hex(&keys[..15]));
            assert!(line.len() <= vicelink_mp_proto::MAX_CHAT_BYTES);
            let out = srv.run_command(ana, &line, t1);
            let got = notices(&out, 2);
            let mut all = Vec::new();
            for e in &got {
                match e {
                    SessionEvent::MoreKeys { keys } => all.extend(keys.iter().copied()),
                    SessionEvent::DropSpawn { weapon, keys, .. } => {
                        assert_eq!(*weapon, pistol);
                        assert_eq!(keys.len(), MAX_LINE_KEYS);
                        let mut k = keys.clone();
                        k.extend(all.iter().copied());
                        all = k;
                    }
                    _ => {}
                }
            }
            assert_eq!(all, keys, "Ben's mod puts all 40 back together");
            assert_eq!(srv.economy.drops.values().next().map(|d| d.keys.len()), Some(40));
            // The same weapon can't be dropped twice.
            let _ = srv.run_command(ana, &format!("/drop {pistol:x} 1.0,0.0,10.0"), t1);
            assert_eq!(srv.economy.drops.len(), 1);
        }

        #[test]
        fn old_mods_get_no_extra_key_lines() {
            let t0 = Instant::now();
            let (mut srv, ana, _) = two_players(caps::ALL_V3 & !caps::ECONOMY_KEYS, t0);
            let pistol = 0x1111_0002u32;
            srv.econ_on_loadout(ana, &[pistol], t0);
            let keys: Vec<String> = (0..15).map(|i| format!("{:x}", 0xa000_0000u32 + i)).collect();
            let _ = srv.run_command(ana, &format!("/dropkeys {:x}", 0xb000_0000u32), t0);
            let out = srv.run_command(ana, &format!("/drop {pistol:x} 1.0,0.0,10.0 {}", keys.join(",")), t0);
            let got = notices(&out, 2);
            assert_eq!(got.len(), 1);
            assert!(matches!(&got[0], SessionEvent::DropSpawn { keys, .. } if keys.len() == 15));
            assert_eq!(srv.economy.drops.values().next().map(|d| d.keys.len()), Some(16));
        }

        #[test]
        fn an_owner_late_for_their_own_drop_gives_it_up() {
            let t0 = Instant::now();
            let (mut srv, ana, ben) = two_players(caps::ALL_V3, t0);
            let pistol = 0x1111_0002u32;
            srv.econ_on_loadout(ana, &[pistol], t0);
            let _ = srv.run_command(ana, &format!("/drop {pistol:x} 1.0,0.0,10.0"), t0);
            let id = *srv.economy.drops.keys().next().unwrap();
            let out = srv.run_command(ben, &format!("/pickup {id}"), t0);
            assert!(notices(&out, 2).iter().any(|e| matches!(e, SessionEvent::GiveWeapon { weapon, .. } if *weapon == pistol)));
            // Ana took hers from the ground in her game too, but Ben was first.
            let out = srv.run_command(ana, &format!("/pickup {id}"), t0);
            assert_eq!(notices(&out, 1), vec![SessionEvent::TakeWeapon { weapon: pistol }]);
            // Ben asking again gets nothing.
            assert!(notices(&srv.run_command(ben, &format!("/pickup {id}"), t0), 2).is_empty());
        }

        #[test]
        fn ammo_is_saved_and_comes_back_before_its_weapon() {
            let t0 = Instant::now();
            let (mut srv, _ana, ben) = two_players(caps::ALL_V3 | caps::AMMO, t0);
            let (pistol, rifle) = (0x1111_0002u32, 0x1111_0003u32);
            srv.econ_on_loadout(ben, &[pistol, rifle], t0);
            // Inside the restore grace a report is ignored (the saved rounds are still arriving).
            let _ = srv.run_command(ben, &format!("/ammo {pistol:x}=3"), t0);
            assert!(srv.account_of(ben).ammo.is_empty());
            let later = t0 + RESTORE_GRACE;
            let _ = srv.run_command(ben, &format!("/ammo {pistol:x}=45,{rifle:x}=120,zz=7"), later);
            assert!(srv.account_of(ben).ammo.is_empty(), "a broken line changes nothing");
            let out = srv.run_command(ben, &format!("/ammo {pistol:x}=45,{rifle:x}=120,99=7"), later);
            assert!(notices(&out, 2).is_empty(), "silent");
            assert_eq!(srv.account_of(ben).ammo, vec![(pistol, 45), (rifle, 120)], "not a weapon they have: skipped");
            // The rifle is gone: its rounds go with it.
            srv.econ_on_loadout(ben, &[pistol], later);
            assert_eq!(srv.account_of(ben).ammo, vec![(pistol, 45)]);
            // Next visit: the rounds, then the weapon.
            let i = srv.clients.iter().position(|c| c.id == ben).unwrap();
            srv.clients[i].econ.key = None;
            let out = srv.econ_attach(ben, later);
            assert_eq!(notices(&out, 2), vec![SessionEvent::SavedAmmo { ammo: vec![(pistol, 45)] }, SessionEvent::GiveWeapon { weapon: pistol, keys: vec![] }]);
            // A mod without the ammo cap gets only the weapon.
            let (mut srv, ana, _) = two_players(caps::ALL_V3, t0);
            srv.update_account(ana, |a| {
                a.weapons = vec![(pistol, vec![])];
                a.ammo = vec![(pistol, 9)];
            });
            let i = srv.clients.iter().position(|c| c.id == ana).unwrap();
            srv.clients[i].econ.key = None;
            assert!(notices(&srv.econ_attach(ana, later), 1).iter().all(|e| !matches!(e, SessionEvent::SavedAmmo { .. })));
        }

        #[test]
        fn money_spent_in_the_game_comes_off_cash_then_bank() {
            let t0 = Instant::now();
            let (mut srv, _ana, ben) = two_players(caps::ALL_V3 | caps::WALLET, t0);
            srv.update_account(ben, |a| {
                a.cash = 100;
                a.bank = 50;
            });
            let out = srv.run_command(ben, "/spent 30", t0);
            let got: Vec<SessionEvent> = out
                .iter()
                .filter_map(|(_, b)| Packet::decode(b).ok())
                .filter_map(|p| if let Payload::ReliableEvents(ReliableEventsMsg { events }) = p.payload { Some(events) } else { None })
                .flatten()
                .filter_map(|e| decode_session_event(&e))
                .collect();
            assert_eq!(got, vec![SessionEvent::Balance { cash: 70, bank: 50 }], "only the new balance, no chat");
            let _ = srv.run_command(ben, "/spent 100", t0);
            assert_eq!((srv.account_of(ben).cash, srv.account_of(ben).bank), (0, 20));
            let _ = srv.run_command(ben, "/spent 999", t0);
            assert_eq!((srv.account_of(ben).cash, srv.account_of(ben).bank), (0, 0), "never below 0");
            for bad in ["/spent -5", "/spent 0", "/spent abc", "/spent"] {
                srv.update_account(ben, |a| a.cash = 10);
                let _ = srv.run_command(ben, bad, t0);
                assert_eq!(srv.account_of(ben).cash, 10, "{bad}");
            }
        }
    }

    #[test]
    fn amounts_parse_and_print() {
        assert_eq!(parse_amount("$1,500"), Some(1500));
        assert_eq!(parse_amount("0"), None);
        assert_eq!(parse_amount("-4"), None);
        assert_eq!(money(1_234_567), "$1,234,567");
        assert_eq!(money(5), "$5");
    }
}
