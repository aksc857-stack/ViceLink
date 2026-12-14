// SPDX-License-Identifier: GPL-3.0-or-later
//! Server keys remembered on the first visit (trust on first use, 0.20.0): `known_servers.txt`
//! in the data folder, one `address key` line per server. A server whose key changed is refused,
//! because that is what a fake server in the middle looks like.
//!
//! Joining from the server list ([`check_listed`]) also checks the key the list shows, so the first
//! visit is covered too. A key remembered here still wins over the list: the list is not signed by
//! the server, so it never replaces a key this PC saw itself.

use std::io::Write;
use std::net::IpAddr;
use std::path::Path;

use vicelink_mp_proto::secure::{fingerprint, from_hex32, to_hex};

use crate::session::JoinTarget;

pub const FILE_NAME: &str = "known_servers.txt";

/// The name a server is remembered under, or `None` for this PC (nobody can sit between us and
/// our own machine, and a host's own server or a local test server may change keys freely).
fn server_name(target: &JoinTarget) -> Option<String> {
    if let JoinTarget::Udp { host, .. } = target
        && (host.eq_ignore_ascii_case("localhost") || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback()))
    {
        return None;
    }
    Some(target.display().trim().to_ascii_lowercase())
}

/// Checks `key` against the one remembered for `target`, remembering it on the first visit.
/// `Ok(Some(line))` is worth logging; `Err(reason)` means: do not connect, tell the player.
pub fn check(file: Option<&Path>, target: &JoinTarget, key: &[u8; 32]) -> Result<Option<String>, String> {
    let (Some(file), Some(name)) = (file, server_name(target)) else { return Ok(None) };
    let text = std::fs::read_to_string(file).unwrap_or_default();
    let known = text.lines().filter(|l| !l.starts_with(';')).find_map(|l| {
        let (n, k) = l.trim().split_once(' ')?;
        (n == name).then(|| from_hex32(k))
    });
    match known {
        Some(Some(old)) if old == *key => Ok(None),
        Some(Some(old)) => Err(format!(
            "Not connected: the security key of {name} changed since your last visit (was {}, now {}). \
             Someone may be pretending to be this server, or the host made a new key. If the host confirms \
             the new key {}, delete the {name} line in {FILE_NAME} (Vice Link folder) and join again.",
            fingerprint(&old),
            fingerprint(key),
            fingerprint(key)
        )),
        Some(None) => Err(format!("Not connected: the line for {name} in {FILE_NAME} is damaged. Delete it and join again.")),
        None => {
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(file)
                .map_err(|e| format!("Not connected: cannot save the server key to {FILE_NAME}: {e}"))?;
            if text.is_empty() {
                let _ = f.write_all(b"; Vice Link: keys of servers you joined. A changed key is refused.\r\n");
            }
            f.write_all(format!("{name} {}\r\n", to_hex(key)).as_bytes())
                .map_err(|e| format!("Not connected: cannot save the server key to {FILE_NAME}: {e}"))?;
            Ok(Some(format!("First visit to {name}: remembered its key {}", fingerprint(key))))
        }
    }
}

/// [`check`] for a join from the server list: `listed` is the key the list shows for this server
/// (`None`: a direct join or an older server, plain trust on first use). A server whose key differs
/// from the list is refused before anything is remembered.
pub fn check_listed(
    file: Option<&Path>,
    target: &JoinTarget,
    listed: Option<&[u8; 32]>,
    key: &[u8; 32],
) -> Result<Option<String>, String> {
    if let Some(listed) = listed
        && listed != key
    {
        return Err(format!(
            "Not connected: the server's key does not match the server list: possible fake server \
             (list {}, server {}). Someone between you and the server may be pretending to be it.",
            fingerprint(listed),
            fingerprint(key)
        ));
    }
    check(file, target, key).map_err(|reason| match listed {
        Some(_) if reason.contains("changed") => format!(
            "{reason} The server list shows the new key too, so the host most likely made a new key, \
             but the list alone never replaces a key you saw yourself."
        ),
        _ => reason,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::parse_join_target;

    #[test]
    fn first_visit_remembers_same_key_passes_changed_key_is_refused() {
        let dir = std::env::temp_dir().join(format!("vl-known-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join(FILE_NAME);
        let _ = std::fs::remove_file(&file);
        let target = parse_join_target("Play.Example.org:27460").unwrap();
        let (a, b) = ([1u8; 32], [2u8; 32]);
        assert!(check(Some(&file), &target, &a).unwrap().unwrap().contains("First visit"));
        assert_eq!(check(Some(&file), &target, &a), Ok(None));
        let err = check(Some(&file), &target, &b).unwrap_err();
        assert!(err.contains("changed") && err.contains(&fingerprint(&a)) && err.contains(&fingerprint(&b)), "{err}");
        // Another server is remembered on its own.
        let other = parse_join_target("203.0.113.5:27460").unwrap();
        assert!(check(Some(&file), &other, &b).unwrap().is_some());
        assert_eq!(check(Some(&file), &target, &a), Ok(None));
        // This PC is never pinned; no file means no pinning.
        let local = parse_join_target("127.0.0.1:27460").unwrap();
        assert_eq!(check(Some(&file), &local, &a), Ok(None));
        assert_eq!(check(Some(&file), &local, &b), Ok(None));
        assert_eq!(check(None, &target, &b), Ok(None));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn listed_key_is_checked_on_the_first_visit_and_never_replaces_a_remembered_key() {
        let dir = std::env::temp_dir().join(format!("vl-listed-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join(FILE_NAME);
        let _ = std::fs::remove_file(&file);
        let target = parse_join_target("203.0.113.5:27460").unwrap();
        let (real, fake) = ([1u8; 32], [2u8; 32]);

        // Mismatch on the first visit: refused, and nothing is remembered.
        let err = check_listed(Some(&file), &target, Some(&real), &fake).unwrap_err();
        assert!(err.contains("does not match the server list: possible fake server"), "{err}");
        assert!(err.contains(&fingerprint(&real)) && err.contains(&fingerprint(&fake)), "{err}");
        assert!(!std::fs::read_to_string(&file).unwrap_or_default().contains("203.0.113.5"));
        // A local server is checked against the list too.
        let local = parse_join_target("127.0.0.1:27460").unwrap();
        assert!(check_listed(Some(&file), &local, Some(&real), &fake).is_err());

        // Match: remembered like a first visit, then passes.
        assert!(check_listed(Some(&file), &target, Some(&real), &real).unwrap().unwrap().contains("First visit"));
        assert_eq!(check_listed(Some(&file), &target, Some(&real), &real), Ok(None));

        // The list now shows another key and the server has it: the remembered key still wins.
        let err = check_listed(Some(&file), &target, Some(&fake), &fake).unwrap_err();
        assert!(err.contains("changed since your last visit") && err.contains("list alone never replaces"), "{err}");

        // An older server without a listed key, or a direct join: plain trust on first use.
        assert_eq!(check_listed(Some(&file), &target, None, &real), Ok(None));
        assert!(check_listed(Some(&file), &target, None, &fake).unwrap_err().contains("changed"));
        let other = parse_join_target("198.51.100.7:27460").unwrap();
        assert!(check_listed(Some(&file), &other, None, &fake).unwrap().unwrap().contains("First visit"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
