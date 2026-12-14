// SPDX-License-Identifier: GPL-3.0-or-later
//! The server's long-term encryption key (`server.key`, next to `server.ini`, 0.20.0).
//!
//! Players' games remember it on their first visit and refuse to join if it changes, so a fake
//! server in the middle is caught. Separate from `server.id` (the server-list identity); the
//! secret is never logged, only its public fingerprint.

use std::path::{Path, PathBuf};

use vicelink_mp_proto::secure::{ServerKey, from_hex32};

use crate::Config;

pub const KEY_FILE_NAME: &str = "server.key";

/// Where this server keeps its key: next to `server.ini`, else in the data folder (in-game
/// host); `None` when it has neither (tests), and then a new key is made each start.
pub fn key_path(cfg: &Config) -> Option<PathBuf> {
    cfg.ini_file
        .as_deref()
        .and_then(Path::parent)
        .map(|d| if d.as_os_str().is_empty() { Path::new(".") } else { d })
        .or(cfg.data_dir.as_deref())
        .map(|d| d.join(KEY_FILE_NAME))
}

/// Loads the key, or makes and saves a new one (`true` = new).
pub fn load_or_create(path: &Path) -> Result<(ServerKey, bool), String> {
    match std::fs::read_to_string(path) {
        Ok(text) => text
            .lines()
            .filter_map(|l| l.trim().strip_prefix("secret"))
            .find_map(|rest| from_hex32(rest.trim_start().strip_prefix('=')?))
            .map(|s| (ServerKey::from_secret(s), false))
            .ok_or_else(|| format!("{} is damaged (restore it from a backup, or delete it to make a new key)", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let key = ServerKey::generate().map_err(|e| format!("cannot make a server key: {e}"))?;
            let text = format!(
                "; Vice Link server key (0.20.0+). Players' games use it to check they reach this server.\n\
                 ; Keep it private and back it up: with a new key, returning players are warned and refused.\n\
                 secret = {}\n",
                key.secret_hex()
            );
            crate::fsutil::write_atomic(path, text.as_bytes()).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
            Ok((key, true))
        }
        Err(e) => Err(format!("cannot read {}: {e}", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_is_made_once_then_loaded_and_damage_is_reported() {
        let dir = std::env::temp_dir().join(format!("vl-key-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(KEY_FILE_NAME);
        let _ = std::fs::remove_file(&path);
        let (k1, new1) = load_or_create(&path).unwrap();
        let (k2, new2) = load_or_create(&path).unwrap();
        assert!(new1 && !new2);
        assert_eq!(k1.public(), k2.public());
        std::fs::write(&path, "secret = nothex\n").unwrap();
        assert!(load_or_create(&path).unwrap_err().contains("damaged"));
        let _ = std::fs::remove_dir_all(&dir);

        let cfg = Config { ini_file: Some(PathBuf::from("srv/server.ini")), ..Config::default() };
        assert_eq!(key_path(&cfg), Some(PathBuf::from("srv").join(KEY_FILE_NAME)));
        let cfg = Config { ini_file: Some(PathBuf::from("server.ini")), ..Config::default() };
        assert_eq!(key_path(&cfg), Some(PathBuf::from(".").join(KEY_FILE_NAME)));
        assert_eq!(key_path(&Config::default()), None);
    }
}
