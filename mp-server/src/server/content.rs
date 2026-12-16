// SPDX-License-Identifier: GPL-3.0-or-later
//! The content channel (0.24.0, the plan's C4.4 path 1, `caps::CONTENT`): a mod asks for a
//! running resource's files by SHA-256 (`ContentWant`) and gets them as `ContentChunk`s on the
//! reliable channel, in order, paced: at most [`WINDOW`] chunks waiting for a player and at most
//! [`RATE`] bytes a second each, so a download never crowds out the game's own events. A hash the
//! server does not have gets one empty chunk with `total = 0`, so the mod stops waiting at once.

use std::collections::VecDeque;
use std::time::Instant;

use vicelink_mp_proto::{EventPayload, MAX_CONTENT_CHUNK};

use super::{Datagram, Server};

/// Most chunks waiting (sent, not yet acknowledged) for one player.
pub const WINDOW: usize = 48;
/// Bytes a second for one player (the plan's default, 1 MiB/s).
pub const RATE: f64 = 1024.0 * 1024.0;
/// Most files one player may have asked for and not received yet.
pub const MOST_WANTED: usize = 8192;

/// One player's downloads.
#[derive(Clone, Debug, Default)]
pub struct Downloads {
    /// (file, next offset), in the order asked.
    queue: VecDeque<([u8; 32], u32)>,
    tokens: f64,
    at: Option<Instant>,
    /// Bytes sent this session (for the log).
    pub sent: u64,
}

impl Server {
    /// A player's `ContentWant`.
    pub(super) fn content_on_want(&mut self, idx: usize, hashes: &[[u8; 32]]) {
        let d = &mut self.clients[idx].downloads;
        let mut cut = 0usize;
        for h in hashes {
            if d.queue.len() >= MOST_WANTED {
                cut += 1;
                continue;
            }
            if !d.queue.iter().any(|(q, _)| q == h) {
                d.queue.push_back((*h, 0));
            }
        }
        let c = &self.clients[idx];
        let msg = format!("[content] {} (#{}) wants {} file(s), {} queued", c.name, c.id, hashes.len(), c.downloads.queue.len());
        if cut > 0 {
            self.cfg.logger.warn(format!("{msg}; {cut} over the limit of {MOST_WANTED} ignored"));
        } else {
            self.cfg.logger.info(msg);
        }
    }

    /// Every tick: the next chunks for each player who is downloading.
    pub(super) fn content_tick(&mut self, now: Instant) -> Vec<Datagram> {
        let mut out = Vec::new();
        for idx in 0..self.clients.len() {
            if self.clients[idx].downloads.queue.is_empty() {
                continue;
            }
            let mut queued = false;
            loop {
                let c = &mut self.clients[idx];
                let d = &mut c.downloads;
                let dt = d.at.map_or(0.05, |t| now.saturating_duration_since(t).as_secs_f64());
                d.at = Some(now);
                d.tokens = (d.tokens + dt * RATE).min(RATE / 4.0);
                if d.tokens < MAX_CONTENT_CHUNK as f64 || c.reliable.pending_count() >= WINDOW {
                    break;
                }
                let Some(&(hash, offset)) = d.queue.front() else { break };
                let (payload, done) = match self.resources.file_by_hash(&hash) {
                    Some(bytes) => {
                        let start = (offset as usize).min(bytes.len());
                        let end = (start + MAX_CONTENT_CHUNK).min(bytes.len());
                        let p = EventPayload::ContentChunk { hash, offset, total: bytes.len() as u32, data: bytes[start..end].to_vec() };
                        (p, end >= bytes.len())
                    }
                    None => {
                        self.cfg.logger.warn(format!("[content] {} (#{}) asked for a file this server does not have ({})", c.name, c.id, hex8(&hash)));
                        (EventPayload::ContentChunk { hash, offset: 0, total: 0, data: Vec::new() }, true)
                    }
                };
                let c = &mut self.clients[idx];
                let len = if let EventPayload::ContentChunk { data, .. } = &payload { data.len() } else { 0 };
                c.downloads.tokens -= len.max(64) as f64;
                c.downloads.sent += len as u64;
                c.reliable.enqueue(0, payload);
                queued = true;
                if done {
                    c.downloads.queue.pop_front();
                    if c.downloads.queue.is_empty() {
                        let (n, id, sent) = (c.name.clone(), c.id, c.downloads.sent);
                        self.cfg.logger.info(format!("[content] {n} (#{id}) has every file asked for ({sent} bytes sent this session)"));
                    }
                } else if let Some(front) = c.downloads.queue.front_mut() {
                    front.1 += len as u32;
                }
            }
            if queued {
                out.extend(self.flush_reliable_for(idx, now));
            }
        }
        out
    }
}

fn hex8(h: &[u8; 32]) -> String {
    h[..4].iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use vicelink_mp_proto::{EventPayload, Packet, Payload, caps};

    use super::super::testkit::{addr, join, send};
    use super::super::{Config, Server};

    /// The whole path: the server names the files, the player's script host asks for them, they
    /// come in chunks, every hash is checked, and the script runs and talks to the server.
    #[test]
    fn a_package_with_a_binary_file_reaches_a_player_and_runs() {
        use std::collections::BTreeMap;
        use vicelink_luau::client::{ClientAction, ClientHost, ClientWorld};
        use crate::session_events::{SessionEvent, decode_session_event};

        let dir = std::env::temp_dir().join(format!("vl_content_e2e_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let res = dir.join("shop");
        std::fs::create_dir_all(res.join("assets")).unwrap();
        std::fs::write(res.join("package.toml"), "name = \"shop\"\ntitle = \"Corner Shop\"\nclient_scripts = [\"c.luau\"]\nfiles = [\"assets/*\"]\n[client]\nui = [\"hud\"]\n").unwrap();
        std::fs::write(res.join("c.luau"), "ui.notify(\"shop open\")").unwrap();
        let png: Vec<u8> = (0..3_000u32).map(|i| (i % 256) as u8).collect();
        std::fs::write(res.join("assets/logo.png"), &png).unwrap();
        let t0 = Instant::now();
        let mut srv = Server::new(Config { resources_dir: Some(dir.clone()), ..Config::default() }, t0);
        let out = super::super::testkit::join_out(&mut srv, 1, "Ana", caps::ALL_V3, t0);
        let lines: Vec<String> = super::super::testkit::events(&out, 1)
            .iter()
            .filter_map(decode_session_event)
            .filter_map(|e| if let SessionEvent::ResourceLine(l) = e { Some(l) } else { None })
            .collect();
        assert!(!lines.is_empty(), "the start line came");
        let mut host = ClientHost::new(|_| {});
        host.set_world(ClientWorld { me: Some((1, "Ana".into())), ..Default::default() });
        for l in &lines {
            host.on_line(l, t0);
        }
        let mut actions = host.take_actions();
        let Some(ClientAction::Fetch(req)) = actions.pop() else { panic!("a fetch request: {actions:?}") };
        assert_eq!(req.title, "Corner Shop");
        assert_eq!(req.needs["ui"][0], "hud");
        assert!(host.names().is_empty(), "nothing runs before its files are here");
        let hashes: Vec<[u8; 32]> = req.files.values().copied().collect();
        let _ = send(&mut srv, 1, 0, EventPayload::ContentWant { hashes }, t0);
        let mut got: BTreeMap<[u8; 32], Vec<u8>> = BTreeMap::new();
        let mut t = t0;
        for _ in 0..200 {
            t += Duration::from_millis(16);
            for (a, b) in srv.tick(t) {
                let Ok(p) = Packet::decode(&b) else { continue };
                let Payload::ReliableEvents(m) = p.payload else { continue };
                for e in m.events {
                    if let (true, EventPayload::ContentChunk { hash, data, .. }) = (a == addr(1), e.payload) {
                        got.entry(hash).or_default().extend(data);
                    }
                }
            }
            srv.clients[0].reliable = Default::default();
        }
        let files: BTreeMap<String, Vec<u8>> = req.files.iter().map(|(p, h)| (p.clone(), got.get(h).cloned().unwrap_or_default())).collect();
        assert_eq!(files["assets/logo.png"], png);
        let mut tampered = files.clone();
        tampered.insert("c.luau".into(), b"ui.notify('evil')".to_vec());
        for l in &lines {
            host.on_line(l, t0);
        }
        let _ = host.take_actions();
        assert!(host.provide("shop", tampered).unwrap_err().contains("hash differs"), "a changed file never runs");
        for l in &lines {
            host.on_line(l, t0);
        }
        let _ = host.take_actions();
        host.provide("shop", files).unwrap();
        assert_eq!(host.names(), ["shop"]);
        assert_eq!(host.take_actions(), [ClientAction::Notify { text: "shop open".into(), ms: 4000 }]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn files_go_out_in_order_paced_and_whole_and_unknown_ones_end_at_once() {
        let dir = std::env::temp_dir().join(format!("vl_content_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let res = dir.join("big");
        std::fs::create_dir_all(&res).unwrap();
        let blob: Vec<u8> = (0..200_000u32).map(|i| (i * 7 % 251) as u8).collect();
        std::fs::write(res.join("package.toml"), "name = \"big\"\nclient_scripts = [\"c.luau\"]\nfiles = [\"*.ogg\"]\n").unwrap();
        std::fs::write(res.join("c.luau"), "print(1)").unwrap();
        std::fs::write(res.join("song.ogg"), &blob).unwrap();
        let t0 = Instant::now();
        let mut srv = Server::new(Config { resources_dir: Some(dir.clone()), ..Config::default() }, t0);
        join(&mut srv, 1, "Ana", caps::ALL_V3, t0);
        join(&mut srv, 2, "Ben", caps::ALL_V3, t0);
        let want = vicelink_luau::manifest::sha256(&blob);
        let out = send(&mut srv, 1, 0, EventPayload::ContentWant { hashes: vec![want, [9; 32]] }, t0);
        assert!(out.iter().all(|(a, _)| *a != addr(2)), "a want is never relayed");
        let mut got = Vec::new();
        let mut unknown_done = false;
        let mut t = t0;
        let mut ticks = 0;
        assert_eq!(srv.clients[0].downloads.queue.len(), 2, "both asked for");
        assert!(srv.resources.file_by_hash(&want).is_some(), "the server has the file");
        while (got.len() < blob.len() || !unknown_done) && ticks < 400 {
            ticks += 1;
            t += Duration::from_millis(16);
            for (a, b) in srv.tick(t) {
                if a != addr(1) {
                    continue;
                }
                let Ok(p) = Packet::decode(&b) else { continue };
                let Payload::ReliableEvents(m) = p.payload else { continue };
                for e in m.events {
                    match e.payload {
                        EventPayload::ContentChunk { hash, offset, total, data } if hash == want => {
                            assert_eq!(offset as usize, got.len(), "in order, no gaps");
                            assert_eq!(total as usize, blob.len());
                            got.extend(data);
                        }
                        EventPayload::ContentChunk { hash, total: 0, .. } if hash == [9; 32] => unknown_done = true,
                        _ => {}
                    }
                }
            }
            // The player's mod acknowledges everything at once.
            srv.clients[0].reliable = Default::default();
        }
        assert_eq!(got, blob, "the whole file, byte for byte");
        assert!(unknown_done, "an unknown file ends with total 0");
        let secs = t.duration_since(t0).as_secs_f64();
        assert!(secs > 0.15, "paced: 200 KB took {secs:.2} s at 1 MiB/s");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
