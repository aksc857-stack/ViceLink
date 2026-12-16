// SPDX-License-Identifier: GPL-3.0-or-later
//! Server logos in the Server Browser (0.24.0): each listed server's PNG or GIF icon
//! (`GET /v1/icon/{id}`, checked against the list's `icon_hash`), decoded off the game thread
//! and kept in squares of one sheet of the icon texture. A GIF's frames take a square each and
//! play by their own delays. Kept for this game run only.

use std::collections::HashMap;

use vicelink_icons::logo::{Frame, LOGO_PX};
use vicelink_mp_ui::icons::{LOGO_CELLS, LOGO_KEY, LOGO_SHEET_H, LOGO_SHEET_W, logo_cell_origin};

/// Logos asked for in one round (one thread, one after another, each with the list's timeout).
pub const MAX_FETCH: usize = 24;

#[derive(Debug, Clone, PartialEq, Eq)]
enum State {
    Asked,
    Failed,
    /// Squares from `first`, one per frame; shown once the sheet of generation `generation` is drawn.
    Ready { first: u32, delays: Vec<u32>, total_ms: u32, generation: u32 },
}

pub struct ServerLogos {
    by_hash: HashMap<String, State>,
    next_cell: u32,
    sheet: Vec<u8>,
    generation: u32,
    dirty: bool,
}

impl Default for ServerLogos {
    fn default() -> Self {
        Self { by_hash: HashMap::new(), next_cell: 0, sheet: vec![0; (LOGO_SHEET_W * LOGO_SHEET_H * 4) as usize], generation: 0, dirty: false }
    }
}

/// A listed icon hash: SHA-256 as 64 hex digits (anything else is not asked for).
fn valid_hash(h: &str) -> bool {
    h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit())
}

impl ServerLogos {
    /// `(server_id, icon_hash)` of logos not asked for yet, at most [`MAX_FETCH`]; marks them asked.
    pub fn to_fetch<'a>(&mut self, listed: impl IntoIterator<Item = (&'a str, &'a str)>) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for (id, hash) in listed {
            let hash = hash.to_ascii_lowercase();
            if out.len() >= MAX_FETCH || !valid_hash(&hash) || self.by_hash.contains_key(&hash) {
                continue;
            }
            // shortcut: no room left means no more logos this game run (128 squares); a sheet that recycles unused squares would lift it.
            if self.next_cell >= LOGO_CELLS {
                break;
            }
            self.by_hash.insert(hash.clone(), State::Asked);
            out.push((id.to_owned(), hash));
        }
        out
    }

    /// A fetched and decoded logo (or why not). Returns a line for the log when it failed.
    pub fn apply(&mut self, hash: &str, result: Result<Vec<Frame>, String>) -> Option<String> {
        let hash = hash.to_ascii_lowercase();
        if self.by_hash.get(&hash) != Some(&State::Asked) {
            return None;
        }
        let frames = match result {
            Ok(f) if !f.is_empty() => f,
            other => {
                self.by_hash.insert(hash, State::Failed);
                return Some(other.err().unwrap_or_else(|| "no picture".into()));
            }
        };
        let n = frames.len() as u32;
        if self.next_cell + n > LOGO_CELLS {
            self.by_hash.insert(hash, State::Failed);
            return Some("no room left for more logos this game run".into());
        }
        let first = self.next_cell;
        for (i, f) in frames.iter().enumerate() {
            let [cx, cy] = logo_cell_origin(first + i as u32);
            for y in 0..LOGO_PX {
                let d = (((cy as usize + y) * LOGO_SHEET_W as usize) + cx as usize) * 4;
                self.sheet[d..d + LOGO_PX * 4].copy_from_slice(&f.rgba[y * LOGO_PX * 4..][..LOGO_PX * 4]);
            }
        }
        self.next_cell += n;
        self.generation = self.generation.wrapping_add(1).max(1);
        self.dirty = true;
        let delays: Vec<u32> = frames.iter().map(|f| f.delay_ms).collect();
        let total_ms = delays.iter().sum();
        self.by_hash.insert(hash, State::Ready { first, delays, total_ms, generation: self.generation });
        None
    }

    /// The whole sheet to hand to the renderer when a logo was added since the last call.
    pub fn take_sheet(&mut self) -> Option<(u32, Vec<u8>)> {
        std::mem::take(&mut self.dirty).then(|| (self.generation, self.sheet.clone()))
    }

    /// The square to draw for `hash` at `now_ms`, once the renderer has drawn sheet `uploaded`
    /// (or a later one); `None` shows the name's initial instead.
    pub fn key_at(&self, hash: &str, now_ms: u64, uploaded: u32) -> Option<u32> {
        let Some(State::Ready { first, delays, total_ms, generation }) = self.by_hash.get(&hash.to_ascii_lowercase()) else { return None };
        // Generations only grow (wrapping after 4 billion logos, never in one game run).
        if uploaded < *generation {
            return None;
        }
        if *total_ms == 0 || delays.len() < 2 {
            return Some(LOGO_KEY + first);
        }
        let mut t = (now_ms % u64::from(*total_ms)) as u32;
        for (i, d) in delays.iter().enumerate() {
            if t < *d {
                return Some(LOGO_KEY + first + i as u32);
            }
            t -= d;
        }
        Some(LOGO_KEY + first)
    }
}

/// Fetches and decodes one logo (on a worker thread).
pub fn fetch(master_url: &str, server_id: &str, hash: &str) -> Result<Vec<Frame>, String> {
    let (_, bytes) = crate::master::fetch_icon(master_url, server_id, Some(hash))?;
    vicelink_icons::logo::decode(&bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(v: u8, delay_ms: u32) -> Frame {
        Frame { rgba: vec![v; LOGO_PX * LOGO_PX * 4], delay_ms }
    }

    fn h(c: char) -> String {
        c.to_string().repeat(64)
    }

    #[test]
    fn asks_once_per_hash_and_skips_bad_ones() {
        let mut l = ServerLogos::default();
        let (a, b) = (h('a'), h('b'));
        let got = l.to_fetch([("s1", a.as_str()), ("s2", "not-a-hash"), ("s3", a.as_str()), ("s4", b.as_str())]);
        assert_eq!(got, vec![("s1".to_owned(), a.clone()), ("s4".to_owned(), b.clone())]);
        assert!(l.to_fetch([("s1", a.as_str())]).is_empty(), "asked already");
        let many: Vec<String> = (0..40).map(|i| format!("{i:064x}")).collect();
        assert_eq!(l.to_fetch(many.iter().map(|s| ("x", s.as_str()))).len(), MAX_FETCH);
    }

    #[test]
    fn still_and_moving_logos_take_squares_and_show_after_upload() {
        let mut l = ServerLogos::default();
        let (a, b) = (h('a'), h('B'));
        l.to_fetch([("s1", a.as_str()), ("s2", b.as_str())]);
        assert_eq!(l.apply(&a, Ok(vec![frame(9, 0)])), None);
        assert_eq!(l.apply(&b, Ok(vec![frame(1, 100), frame(2, 300)])), None);
        let (generation, sheet) = l.take_sheet().expect("new sheet");
        assert!(l.take_sheet().is_none(), "once");
        assert_eq!(sheet[0], 9, "first square");
        assert_eq!(sheet[(vicelink_mp_ui::icons::LOGO_CELL * 4) as usize], 1, "second square");
        assert_eq!(l.key_at(&a, 0, 0), None, "not drawn yet");
        assert_eq!(l.key_at(&a, 0, generation), Some(LOGO_KEY));
        assert_eq!(l.key_at(&b, 50, generation), Some(LOGO_KEY + 1));
        assert_eq!(l.key_at(&b, 150, generation), Some(LOGO_KEY + 2));
        assert_eq!(l.key_at(&b, 450, generation), Some(LOGO_KEY + 1), "loops");
        assert_eq!(l.key_at(&h('c'), 0, generation), None);
    }

    #[test]
    fn failures_and_a_full_sheet_fall_back_to_the_initial() {
        let mut l = ServerLogos::default();
        let hashes: Vec<String> = (0..6).map(|i| format!("{i:064x}")).collect();
        let n = vicelink_icons::logo::MAX_FRAMES as u8;
        l.to_fetch(hashes.iter().map(|s| ("x", s.as_str())));
        assert!(l.apply(&hashes[0], Err("404".into())).is_some());
        assert_eq!(l.key_at(&hashes[0], 0, u32::MAX), None);
        let long = || Ok((0..n).map(|i| frame(i, 50)).collect());
        for hsh in &hashes[1..4] {
            assert_eq!(l.apply(hsh, long()), None);
        }
        // 4 x 36 squares do not fit 128: the fourth is refused, a still logo still fits.
        assert!(l.apply(&hashes[4], long()).is_some(), "no room for a fourth");
        assert_eq!(l.apply(&hashes[5], Ok(vec![frame(1, 0)])), None);
        let more: Vec<String> = (10..100).map(|i| format!("{i:064x}")).collect();
        l.to_fetch(more.iter().map(|s| ("x", s.as_str())));
        for hsh in &more[..19] {
            assert_eq!(l.apply(hsh, Ok(vec![frame(1, 0)])), None);
        }
        assert!(l.apply(&more[19], Ok(vec![frame(1, 0)])).is_some(), "128 squares used");
        assert!(l.to_fetch([("y", h('e').as_str())]).is_empty(), "nothing more asked");
        assert_eq!(l.apply(&h('f'), Ok(vec![frame(1, 0)])), None, "never asked: ignored");
        assert!(l.apply(&hashes[1], Ok(vec![])).is_none(), "answered twice: ignored");
    }
}
