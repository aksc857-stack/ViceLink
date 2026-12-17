// SPDX-License-Identifier: GPL-3.0-or-later
//! Player numbers (0.20.0): every player gets a number on this server the first time they
//! come (1, 2, 3, ...) and keeps it for good, under the same key their money uses: the account
//! id when the server checks accounts, otherwise the name. Kept in `players.txt` next to
//! `server.ini`: `number  key  last name  first seen  last seen  rules` (unix seconds; `rules`
//! is the version of the server rules the player agreed to, empty for none).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Instant;

use super::{Datagram, Server};

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub number: u32,
    pub name: String,
    pub first_seen: u64,
    pub last_seen: u64,
    /// Rules version agreed to ([`super::gate`]); empty = none.
    pub rules: String,
}

#[derive(Default)]
pub struct PlayerBook {
    by_key: BTreeMap<String, Entry>,
    next: u32,
    file: Option<PathBuf>,
    pub save_error: Option<String>,
}

fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn clean(s: &str) -> String {
    s.replace(['\t', '\n', '\r'], " ")
}

impl PlayerBook {
    pub fn load(file: Option<PathBuf>) -> Self {
        let mut b = Self { file, next: 1, ..Self::default() };
        if let Some(text) = b.file.as_ref().and_then(|f| std::fs::read_to_string(f).ok()) {
            for line in text.lines().filter(|l| !l.starts_with(';')) {
                let f: Vec<&str> = line.split('\t').collect();
                // A sixth column (0.20.0): the rules version agreed to.
                let (n, key, name, first, last, rules) = match f[..] {
                    [n, key, name, first, last] => (n, key, name, first, last, ""),
                    [n, key, name, first, last, rules] => (n, key, name, first, last, rules),
                    _ => continue,
                };
                let (Ok(number), Ok(first_seen), Ok(last_seen)) = (n.parse::<u32>(), first.parse(), last.parse()) else { continue };
                if number == 0 || key.is_empty() {
                    continue;
                }
                b.next = b.next.max(number.saturating_add(1));
                let rules = if rules.bytes().all(|c| c.is_ascii_hexdigit()) { rules.to_owned() } else { String::new() };
                b.by_key.insert(key.to_owned(), Entry { number, name: name.to_owned(), first_seen, last_seen, rules });
            }
        }
        b
    }

    pub fn len(&self) -> usize {
        self.by_key.len()
    }

    /// The number for `key` (a new one the first time), with `name` and the time noted. Saves.
    pub fn see(&mut self, key: &str, name: &str) -> u32 {
        let now = unix_now();
        let next = &mut self.next;
        let e = self.by_key.entry(key.to_owned()).or_insert_with(|| {
            let number = *next;
            *next = next.saturating_add(1);
            Entry { number, name: String::new(), first_seen: now, last_seen: now, rules: String::new() }
        });
        e.name = clean(name);
        e.last_seen = now;
        let n = e.number;
        self.save();
        n
    }

    /// Moves `from`'s number to `to` when `to` has none (the name key before account ids).
    pub fn rename(&mut self, from: &str, to: &str) -> bool {
        if from == to || self.by_key.contains_key(to) {
            return false;
        }
        let Some(e) = self.by_key.remove(from) else { return false };
        self.by_key.insert(to.to_owned(), e);
        self.save();
        true
    }

    /// The key and entry holding `number`.
    pub fn find(&self, number: u32) -> Option<(&str, &Entry)> {
        self.by_key.iter().find(|(_, e)| e.number == number).map(|(k, e)| (k.as_str(), e))
    }

    pub fn number_of(&self, key: &str) -> Option<u32> {
        self.by_key.get(key).map(|e| e.number)
    }

    /// The rules version the player saved under `key` agreed to.
    pub fn rules_of(&self, key: &str) -> Option<&str> {
        self.by_key.get(key).map(|e| e.rules.as_str()).filter(|r| !r.is_empty())
    }

    /// Notes that `key` agreed to rules `version` (only for a key that has a number). Saves.
    pub fn set_rules(&mut self, key: &str, version: &str) {
        if let Some(e) = self.by_key.get_mut(key) {
            e.rules = version.to_owned();
            self.save();
        }
    }

    pub fn name_of_key(&self, key: &str) -> Option<&str> {
        self.by_key.get(key).map(|e| e.name.as_str())
    }

    fn save(&mut self) {
        let Some(f) = &self.file else { return };
        let mut rows: Vec<(&String, &Entry)> = self.by_key.iter().collect();
        rows.sort_by_key(|(_, e)| e.number);
        let mut text = String::from("; Vice Link player numbers: number, key, last name, first seen, last seen (unix seconds), rules version agreed to\n");
        for (k, e) in rows {
            text.push_str(&format!("{}\t{}\t{}\t{}\t{}\t{}\n", e.number, clean(k), e.name, e.first_seen, e.last_seen, e.rules));
        }
        if let Err(e) = crate::fsutil::write_atomic(f, text.as_bytes()) {
            self.save_error = Some(format!("could not save {}: {e}", f.display()));
        }
    }
}

impl Server {
    /// Joined (no accounts checked) or verified: the player's number on this server.
    pub(super) fn number_attach(&mut self, id: u16, now: Instant) -> Vec<Datagram> {
        let Some(i) = self.clients.iter().position(|c| c.id == id) else { return Vec::new() };
        let c = &self.clients[i];
        let key = if !self.cfg.keys_by_account() {
            format!("name:{}", c.name.to_lowercase())
        } else {
            match &c.account_id {
                Some(a) => a.clone(),
                None => return Vec::new(),
            }
        };
        if c.number.is_some() && c.number_key.as_deref() == Some(key.as_str()) {
            return Vec::new();
        }
        let name = c.name.clone();
        // Verified now: a number given before to the name (no accounts then) moves to the id.
        if key.starts_with("fluxer:") {
            let _ = self.players.rename(&format!("name:{}", name.to_lowercase()), &key);
        }
        let n = self.players.see(&key, &name);
        if let Some(e) = self.players.save_error.take() {
            self.cfg.logger.warn(format!("[players] {e}"));
        }
        let c = &mut self.clients[i];
        c.number = Some(n);
        c.number_key = Some(key);
        self.cfg.logger.info(format!("[players] {name} (id={id}) has Player ID {n} on this server"));
        let mut out = self.tell(id, &format!("Your Player ID: {n}"), now);
        out.extend(self.tell_player_number(id, n, now));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::PlayerBook;

    #[test]
    fn numbers_are_given_once_kept_and_saved() {
        let dir = std::env::temp_dir().join(format!("g2mp_players_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let f = dir.join("players.txt");
        let _ = std::fs::remove_file(&f);
        let mut b = PlayerBook::load(Some(f.clone()));
        assert_eq!(b.see("fluxer:1", "Tide"), 1);
        assert_eq!(b.see("name:bob", "Bob\tX"), 2);
        assert_eq!(b.see("fluxer:1", "Tide Renamed"), 1, "same player, same number");
        assert!(b.rename("name:bob", "fluxer:2"));
        let mut back = PlayerBook::load(Some(f));
        assert_eq!(back.len(), 2);
        assert_eq!(back.find(1).map(|(k, e)| (k.to_owned(), e.name.clone())), Some(("fluxer:1".into(), "Tide Renamed".into())));
        assert_eq!(back.find(2).map(|(k, _)| k.to_owned()), Some("fluxer:2".into()));
        assert_eq!(back.see("fluxer:3", "New"), 3, "numbers go on after a restart");
        // The rules version is kept per key; 5-column lines (before 0.20.0) still load.
        back.set_rules("fluxer:1", "00ff00ff00ff00ff");
        back.set_rules("nobody", "aa");
        let f = dir.join("players.txt");
        let again = PlayerBook::load(Some(f.clone()));
        assert_eq!((again.rules_of("fluxer:1"), again.rules_of("fluxer:2"), again.rules_of("nobody")), (Some("00ff00ff00ff00ff"), None, None));
        std::fs::write(&f, "4\tname:old\tOld\t1\t2\n5\tname:bad\tBad\t1\t2\tnot hex!\n").unwrap();
        let old = PlayerBook::load(Some(f));
        assert_eq!((old.len(), old.rules_of("name:old"), old.rules_of("name:bad")), (2, None, None));
    }
}
