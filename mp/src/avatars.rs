// SPDX-License-Identifier: GPL-3.0-or-later
//! Players' account pictures (0.25.0): the server tells mods with the phone each signed-in
//! player's picture hash (`SessionEvent::PlayerAvatar`); the PNG comes from the list service
//! (`GET /v1/avatar/{hash}`), is checked against the hash, decoded off the game thread, cut
//! round and kept in a square of one sheet of the icon texture. Kept for this game run only.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

use vicelink_mp_ui::icons::{AVATAR_CELL, AVATAR_CELLS, AVATAR_KEY, AVATAR_SHEET_H, AVATAR_SHEET_W, avatar_cell_origin};

/// Largest picture downloaded (the list service keeps the same cap).
pub const MAX_BYTES: usize = 256 * 1024;
/// Pictures fetched at the same time (one thread each; the list's HTTP timeout bounds each).
const MAX_IN_FLIGHT: usize = 2;
const PX: usize = AVATAR_CELL as usize;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pic {
    Asked,
    Failed,
    /// In square `cell`; shown once the sheet of generation `generation` is drawn.
    Ready { cell: u32, generation: u32 },
}

struct State {
    by_player: HashMap<u16, String>,
    pics: HashMap<String, Pic>,
    queue: VecDeque<String>,
    in_flight: usize,
    next_cell: u32,
    sheet: Vec<u8>,
    generation: u32,
    uploaded: u32,
    dirty: bool,
    notes: Vec<String>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            by_player: HashMap::new(),
            pics: HashMap::new(),
            queue: VecDeque::new(),
            in_flight: 0,
            next_cell: 0,
            sheet: vec![0; (AVATAR_SHEET_W * AVATAR_SHEET_H * 4) as usize],
            generation: 0,
            uploaded: 0,
            dirty: false,
            notes: Vec::new(),
        }
    }
}

/// First 8 digits: enough to tell pictures apart in the log, never the whole hash.
fn short(hash: &str) -> &str {
    &hash[..8.min(hash.len())]
}

impl State {
    fn set(&mut self, player: u16, hash: &str) {
        if !vicelink_mp_server::session_events::valid_avatar_hash(hash) {
            return;
        }
        self.by_player.insert(player, hash.to_owned());
        // shortcut: at most 64 different pictures are ever asked for in one game run (one square each, failures included); a sheet that recycles unused squares would lift it.
        if !self.pics.contains_key(hash) && self.pics.len() < AVATAR_CELLS as usize {
            self.pics.insert(hash.to_owned(), Pic::Asked);
            self.queue.push_back(hash.to_owned());
        }
    }

    /// A fetched picture (`PX`² RGBA, already round) or why not. Failed hashes are not asked again.
    fn apply(&mut self, hash: &str, result: Result<Vec<u8>, String>) {
        if self.pics.get(hash) != Some(&Pic::Asked) {
            return;
        }
        let rgba = match result {
            Ok(px) if px.len() == PX * PX * 4 && self.next_cell < AVATAR_CELLS => px,
            other => {
                self.pics.insert(hash.to_owned(), Pic::Failed);
                let why = other.err().unwrap_or_else(|| "no room or wrong size".into());
                self.notes.push(format!("[avatars] picture {}: not shown ({why})", short(hash)));
                return;
            }
        };
        let cell = self.next_cell;
        let [cx, cy] = avatar_cell_origin(cell);
        for y in 0..PX {
            let d = ((cy as usize + y) * AVATAR_SHEET_W as usize + cx as usize) * 4;
            self.sheet[d..d + PX * 4].copy_from_slice(&rgba[y * PX * 4..][..PX * 4]);
        }
        self.next_cell += 1;
        self.generation = self.generation.wrapping_add(1).max(1);
        self.dirty = true;
        self.pics.insert(hash.to_owned(), Pic::Ready { cell, generation: self.generation });
        self.notes.push(format!("[avatars] picture {}: ready (square {cell})", short(hash)));
    }

    fn key_for(&self, player: u16) -> Option<u32> {
        match self.pics.get(self.by_player.get(&player)?)? {
            Pic::Ready { cell, generation } if self.uploaded >= *generation => Some(AVATAR_KEY + cell),
            _ => None,
        }
    }
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    let mut g = STATE.lock().unwrap_or_else(|p| p.into_inner());
    f(g.get_or_insert_with(State::default))
}

/// A new session (or none): who has which picture is forgotten; fetched pictures stay.
pub fn reset() {
    with(|s| s.by_player.clear());
}

pub fn forget(player: u16) {
    with(|s| {
        s.by_player.remove(&player);
    });
}

/// The server says `player`'s picture is `hash` (checked again here).
pub fn set(player: u16, hash: &str) {
    with(|s| s.set(player, hash));
}

/// Starts fetches (at most [`MAX_IN_FLIGHT`] at a time) and returns lines for the log.
pub fn pump(master_url: &str) -> Vec<String> {
    with(|s| {
        while s.in_flight < MAX_IN_FLIGHT {
            let Some(hash) = s.queue.pop_front() else { break };
            let (url, h) = (master_url.to_owned(), hash.clone());
            let spawned = std::thread::Builder::new()
                .name("mp-avatar".into())
                .spawn(move || {
                    let res = fetch(&url, &h);
                    with(|s| {
                        s.in_flight -= 1;
                        s.apply(&h, res);
                    });
                })
                .is_ok();
            if spawned {
                s.in_flight += 1;
            } else {
                s.apply(&hash, Err("no thread".into()));
            }
        }
        std::mem::take(&mut s.notes)
    })
}

/// The whole sheet to hand to the renderer when a picture was added since the last call.
pub fn take_sheet() -> Option<(u32, Vec<u8>)> {
    with(|s| std::mem::take(&mut s.dirty).then(|| (s.generation, s.sheet.clone())))
}

/// Generation of the sheet the renderer has drawn.
pub fn set_uploaded(generation: u32) {
    with(|s| s.uploaded = generation);
}

/// Players here whose picture is drawn now (for the log).
pub fn shown_count() -> usize {
    with(|s| s.by_player.keys().filter(|&&p| s.key_for(p).is_some()).count())
}

/// Icon key of `player`'s picture, once it is on the GPU; `None` draws no picture.
pub fn key_for(player: u16) -> Option<u32> {
    with(|s| s.key_for(player))
}

/// Downloads one picture and makes it ready for the sheet (on a worker thread).
fn fetch(master_url: &str, hash: &str) -> Result<Vec<u8>, String> {
    let (status, body) = crate::master::get_capped(master_url, &format!("/v1/avatar/{hash}"), "image/png", MAX_BYTES)?;
    check(hash, status, &body)
}

/// The picture behind `hash`, decoded to a round `PX`² square; refuses anything else.
fn check(hash: &str, status: u32, body: &[u8]) -> Result<Vec<u8>, String> {
    if status != 200 {
        return Err(format!("HTTP {status}"));
    }
    if body.len() > MAX_BYTES || vicelink_mp_proto::listing::sha256_hex(body) != hash {
        return Err("does not match its hash".into());
    }
    let mut px = vicelink_icons::logo::decode_picture(body, PX)?;
    round(&mut px);
    Ok(px)
}

/// Clears the corners: a circle filling the square, with a soft 1 px edge.
fn round(px: &mut [u8]) {
    let r = PX as f32 / 2.0;
    for y in 0..PX {
        for x in 0..PX {
            let (dx, dy) = (x as f32 + 0.5 - r, y as f32 + 0.5 - r);
            let cover = (r - (dx * dx + dy * dy).sqrt()).clamp(0.0, 1.0);
            let a = &mut px[(y * PX + x) * 4 + 3];
            *a = (f32::from(*a) * cover).round() as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(i: u32) -> String {
        format!("{i:064x}")
    }

    fn solid(v: u8) -> Vec<u8> {
        vec![v; PX * PX * 4]
    }

    #[test]
    fn pictures_take_a_square_and_show_after_upload() {
        let mut s = State::default();
        s.set(1, &h(1));
        s.set(2, &h(2));
        s.set(3, &h(1));
        s.set(4, "NOT-A-HASH");
        assert_eq!(s.queue.len(), 2, "one fetch per picture, bad hashes dropped");
        assert!(!s.by_player.contains_key(&4));
        s.apply(&h(2), Ok(solid(9)));
        s.apply(&h(1), Ok(solid(7)));
        let [x, y] = avatar_cell_origin(1);
        assert_eq!(s.sheet[0], 9);
        assert_eq!(s.sheet[((y * AVATAR_SHEET_W + x) * 4) as usize], 7, "second square");
        assert_eq!(s.key_for(1), None, "not on the GPU yet");
        s.uploaded = s.generation;
        assert_eq!((s.key_for(1), s.key_for(2), s.key_for(3)), (Some(AVATAR_KEY + 1), Some(AVATAR_KEY), Some(AVATAR_KEY + 1)));
        s.by_player.clear();
        assert_eq!(s.key_for(1), None, "after a reset nobody has a picture");
        s.set(1, &h(1));
        assert!(s.queue.len() == 2 && s.key_for(1) == Some(AVATAR_KEY + 1), "kept for the game run, not fetched again");
    }

    #[test]
    fn failures_are_not_retried_and_asking_stops_at_the_cap() {
        let mut s = State::default();
        s.set(1, &h(1));
        s.apply(&h(1), Err("404".into()));
        assert_eq!(s.notes, vec!["[avatars] picture 00000000: not shown (404)".to_owned()], "only 8 digits logged");
        s.set(2, &h(1));
        assert_eq!(s.queue.len(), 1, "not asked again");
        s.apply(&h(9), Ok(solid(1)));
        assert_eq!(s.next_cell, 0, "never asked: ignored");
        for i in 2..200 {
            s.set(i as u16, &h(i));
        }
        assert_eq!(s.pics.len(), AVATAR_CELLS as usize, "at most one square's worth of hashes per game run");
    }

    #[test]
    fn a_body_that_does_not_match_its_hash_is_refused() {
        let body = b"\x89PNG\r\n\x1a\nnot really";
        let right = vicelink_mp_proto::listing::sha256_hex(body);
        assert_eq!(check(&h(1), 200, body).unwrap_err(), "does not match its hash");
        assert!(check(&right, 404, body).is_err());
        assert!(check(&right, 200, body).is_err(), "matches but is no picture");
    }

    #[test]
    fn the_mask_is_round_with_a_soft_edge() {
        let mut px = solid(255);
        round(&mut px);
        let a = |x: usize, y: usize| px[(y * PX + x) * 4 + 3];
        assert_eq!((a(0, 0), a(PX - 1, PX - 1)), (0, 0), "corners clear");
        assert_eq!(a(PX / 2, PX / 2), 255, "middle solid");
        assert!((1..255).contains(&a(0, PX / 2)), "the edge pixel is half covered");
    }
}
