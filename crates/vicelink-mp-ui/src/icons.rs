// SPDX-License-Identifier: GPL-3.0-or-later
//! Optional color icon atlas (`icons.rgba` next to the DLL), drawn with quad flag
//! [`crate::quad::FLAG_ICON`] from a second RGBA texture.
//!
//! The icons are not part of this source: the mod builds them at first run from the player's
//! own game files (crate `vicelink-icons`; nothing is shipped). Without the file the renderer
//! binds a 1x1 transparent texture and text shows no icons.
//!
//! File: `b"G2AI"`, `u32 width`, `u32 cell_h`, `u32 count`, `count x u32 key`, then RGBA8 pixels
//! (straight alpha). Cells are [`CELL_W`] wide (the whole width if narrower), left to right,
//! then top to bottom.
//!
//! In text, `icon_char(key)` (a private-use character) stands for the icon with that key.

use std::sync::{Arc, Mutex};

pub struct IconAtlas {
    pub width: u32,
    pub height: u32,
    pub cell_h: u32,
    pub keys: Vec<u32>,
    pub rgba: Vec<u8>,
    /// Pixel rect `(x, y, w, h)` of each key (icons are cells; the banner is wider).
    rects: Vec<[u32; 4]>,
}

/// Keys of the game's own UI icons in `icons.rgba` (white art, tinted when drawn).
pub mod ui {
    /// First UI icon key; lower keys are weapon classes.
    pub const FIRST: u8 = 32;
    pub const SETTINGS: u8 = 32;
    pub const PERSON: u8 = 33;
    pub const MAP: u8 = 34;
    pub const GANGS: u8 = 35;
    pub const FLAG: u8 = 36;
    pub const LOCATION: u8 = 37;
    pub const SHIELD: u8 = 38;
    pub const HELP: u8 = 39;
    pub const HEADSET_ON: u8 = 40;
    pub const HEADSET_OFF: u8 = 41;
    pub const LOCK: u8 = 42;
    pub const CHECK: u8 = 43;
    pub const CROSS: u8 = 44;
    pub const ARROW: u8 = 45;
    pub const HEALTH: u8 = 46;
    pub const STAR: u8 = 47;
    pub const RACING: u8 = 48;
    pub const PROGRESS: u8 = 49;
    pub const BRIEF: u8 = 50;
    pub const GAMEPAD: u8 = 51;
    pub const QUIT: u8 = 52;
    /// The game's map `$` (cash) blip, in its own colours (not tinted).
    pub const CASH: u8 = 53;
    /// The game's waypoint pin blip.
    pub const PIN: u8 = 54;
    /// The game's health (heart) blip.
    pub const HEART: u8 = 55;
}

/// Key of the Vice Link banner (outside the `u8` icon-character range).
pub const BANNER_KEY: u32 = 0x1_0000;
const BANNER_W: u32 = 512;
const BANNER_H: u32 = 128;
static BANNER_RGBA: &[u8] = include_bytes!("../assets/banner.rgba");
/// Key of the news picture in the browser's "What's new" panel (0.20.0).
pub const NEWS_IMAGE_KEY: u32 = 0x1_0001;
/// The news picture is raw RGBA of exactly this size (16:9, as wide as the banner): never a
/// decoded file, so nothing from the network goes through an image decoder.
pub const NEWS_IMAGE_W: u32 = 512;
pub const NEWS_IMAGE_H: u32 = 288;

const MAGIC: &[u8; 4] = b"G2AI";
/// Width of one atlas cell.
pub const CELL_W: u32 = 128;
/// Icon keys go up to this (exclusive): `ICON_CHAR_BASE + key` stays in the private-use area.
pub const KEY_END: u32 = 0x1900;
const MAX_SIDE: u32 = 2048;
/// First private-use code point; `ICON_CHAR_BASE + key` marks an icon inside text.
pub const ICON_CHAR_BASE: u32 = 0xE000;

impl IconAtlas {
    /// Validates and reads an `icons.rgba` file (`None` for anything malformed).
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        let u32_at = |o: usize| bytes.get(o..o + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
        if bytes.get(..4)? != MAGIC {
            return None;
        }
        let (width, cell_h, count) = (u32_at(4)?, u32_at(8)?, u32_at(12)?);
        if width == 0 || cell_h == 0 || count == 0 || width > MAX_SIDE || count > MAX_SIDE {
            return None;
        }
        let cols = (width / CELL_W).max(1);
        let cell_w = width / cols;
        let height = cell_h.checked_mul(count.div_ceil(cols))?;
        if height > MAX_SIDE {
            return None;
        }
        let keys: Vec<u32> = (0..count as usize).map(|i| u32_at(16 + i * 4)).collect::<Option<_>>()?;
        let start = 16 + count as usize * 4;
        let len = width as usize * height as usize * 4;
        if bytes.len() != start + len {
            return None;
        }
        let rgba = &bytes[start..];
        // UI icons (keys from [`ui::FIRST`]) are square, centered in their cell; other pictures
        // are cut to the columns they draw in, so text after them does not start far away.
        let rects = (0..count)
            .map(|i| {
                let (x0, y0) = ((i % cols) * cell_w, (i / cols) * cell_h);
                if keys[i as usize] >= u32::from(ui::FIRST) && keys[i as usize] < 0x100 && cell_w > cell_h {
                    return [x0 + (cell_w - cell_h) / 2, y0, cell_h, cell_h];
                }
                let drawn = |x: u32| (y0..y0 + cell_h).any(|y| rgba[((y * width + x) * 4 + 3) as usize] != 0);
                match ((x0..x0 + cell_w).find(|&x| drawn(x)), (x0..x0 + cell_w).rev().find(|&x| drawn(x))) {
                    (Some(a), Some(b)) => [a, y0, b - a + 1, cell_h],
                    _ => [x0, y0, cell_w, cell_h],
                }
            })
            .collect();
        Some(Self { width, height, cell_h, keys, rgba: rgba.to_vec(), rects })
    }

    /// `icons` (may be absent) with the built-in banner added below them.
    pub fn with_banner(icons: Option<Self>) -> Self {
        let a = icons.unwrap_or(Self { width: 1, height: 0, cell_h: 1, keys: Vec::new(), rgba: Vec::new(), rects: Vec::new() });
        a.append(BANNER_KEY, BANNER_W, BANNER_H, BANNER_RGBA)
    }

    /// The atlas with a news picture added below (`None` unless `rgba` is exactly
    /// [`NEWS_IMAGE_W`] x [`NEWS_IMAGE_H`] x 4 bytes).
    pub fn with_news_image(self, rgba: &[u8]) -> Option<Self> {
        (rgba.len() == (NEWS_IMAGE_W * NEWS_IMAGE_H * 4) as usize).then(|| self.append(NEWS_IMAGE_KEY, NEWS_IMAGE_W, NEWS_IMAGE_H, rgba))
    }

    /// Adds the `iw` x `ih` RGBA image `src` under `key` below everything else.
    fn append(mut self, key: u32, iw: u32, ih: u32, src: &[u8]) -> Self {
        let w = self.width.max(iw);
        let mut rgba = vec![0u8; (w * (self.height + ih) * 4) as usize];
        let row = |dst: &mut [u8], y: u32, src: &[u8]| dst[(y * w * 4) as usize..][..src.len()].copy_from_slice(src);
        for y in 0..self.height {
            row(&mut rgba, y, &self.rgba[(y * self.width * 4) as usize..][..(self.width * 4) as usize]);
        }
        for y in 0..ih {
            row(&mut rgba, self.height + y, &src[(y * iw * 4) as usize..][..(iw * 4) as usize]);
        }
        self.keys.push(key);
        self.rects.push([0, self.height, iw, ih]);
        self.width = w;
        self.height += ih;
        self.rgba = rgba;
        self
    }

    /// Normalized `(u0, v0, u1, v1)` of the image for `key`.
    pub fn uv(&self, key: u32) -> Option<[f32; 4]> {
        let [x, y, w, h] = self.rects[self.keys.iter().position(|&k| k == key)?];
        let (aw, ah) = (self.width as f32, self.height as f32);
        Some([x as f32 / aw, y as f32 / ah, (x + w) as f32 / aw, (y + h) as f32 / ah])
    }

    /// `[x, y, w, h]` in texels of the image for `key`.
    pub fn rect(&self, key: u32) -> Option<[u32; 4]> {
        Some(self.rects[self.keys.iter().position(|&k| k == key)?])
    }

    /// Width / height of the image for `key` (`1.0` if missing).
    pub fn aspect(&self, key: u32) -> f32 {
        self.keys.iter().position(|&k| k == key).map_or(1.0, |i| self.rects[i][2] as f32 / self.rects[i][3] as f32)
    }
}

static ICONS: Mutex<Option<Arc<IconAtlas>>> = Mutex::new(None);

/// Installs the icon atlas. Call before the overlay draws its first frame (the GPU texture is
/// created then).
pub fn set_icon_atlas(atlas: IconAtlas) {
    *ICONS.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(atlas));
}

pub fn icon_atlas() -> Option<Arc<IconAtlas>> {
    ICONS.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Character that stands for icon `key` inside HUD text.
pub fn icon_char(key: impl Into<u32>) -> char {
    let key = key.into();
    if key < KEY_END { char::from_u32(ICON_CHAR_BASE + key).unwrap_or(' ') } else { ' ' }
}

/// Icon key of `c`, if it is an icon character.
pub fn icon_key(c: char) -> Option<u32> {
    let v = u32::from(c);
    (ICON_CHAR_BASE..ICON_CHAR_BASE + KEY_END).contains(&v).then(|| v - ICON_CHAR_BASE)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(w: u32, h: u32, keys: &[u32]) -> Vec<u8> {
        let mut b = MAGIC.to_vec();
        for v in [w, h, keys.len() as u32].iter().chain(keys) {
            b.extend_from_slice(&v.to_le_bytes());
        }
        b.resize(b.len() + (w * h * keys.len() as u32 * 4) as usize, 0x7F);
        b
    }

    #[test]
    fn parses_valid_files_and_rejects_broken_ones() {
        let a = IconAtlas::parse(&file(8, 2, &[1, 6])).expect("valid");
        assert_eq!((a.width, a.height), (8, 4));
        assert_eq!(a.uv(6), Some([0.0, 0.5, 1.0, 1.0]));
        assert_eq!(a.uv(3), None);
        assert_eq!(a.aspect(6), 4.0);
        let mut short = file(8, 2, &[1]);
        short.pop();
        assert!(IconAtlas::parse(&short).is_none());
        assert!(IconAtlas::parse(b"nope").is_none());
        assert!(IconAtlas::parse(&file(4096, 2, &[1])).is_none());
    }

    #[test]
    fn ui_icons_are_square_in_the_middle_of_their_cell() {
        let a = IconAtlas::parse(&file(8, 2, &[1, u32::from(ui::CHECK)])).expect("valid");
        assert_eq!(a.aspect(1), 4.0, "weapon icon keeps the wide cell");
        assert_eq!(a.aspect(u32::from(ui::CHECK)), 1.0);
        assert_eq!(a.uv(u32::from(ui::CHECK)), Some([3.0 / 8.0, 0.5, 5.0 / 8.0, 1.0]));
    }

    #[test]
    fn grid_atlas_cells_and_tight_pictures() {
        // 2 columns of 128x2 cells, 3 icons -> 256x4; icon 0x100 draws only in columns 10..=19.
        let (w, h) = (256u32, 4u32);
        let mut b = MAGIC.to_vec();
        for v in [w, 2, 3, 0x100, u32::from(ui::CHECK), 0x101] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        let start = b.len();
        b.resize(start + (w * h * 4) as usize, 0);
        for x in 10..20 {
            b[start + (x * 4 + 3) as usize] = 255;
        }
        let a = IconAtlas::parse(&b).expect("valid grid");
        assert_eq!((a.width, a.height), (256, 4));
        assert_eq!(a.uv(0x100), Some([10.0 / 256.0, 0.0, 20.0 / 256.0, 0.5]));
        assert_eq!(a.aspect(0x100), 5.0);
        assert_eq!(a.uv(u32::from(ui::CHECK)), Some([(128.0 + 63.0) / 256.0, 0.0, (128.0 + 65.0) / 256.0, 0.5]));
        assert_eq!(a.uv(0x101), Some([0.0, 0.5, 0.5, 1.0]), "empty cell keeps the whole cell");
    }

    #[test]
    fn banner_goes_below_the_icons_and_keeps_their_pixels() {
        assert_eq!(BANNER_RGBA.len(), (BANNER_W * BANNER_H * 4) as usize);
        let a = IconAtlas::with_banner(IconAtlas::parse(&file(8, 2, &[1, 6])));
        assert_eq!((a.width, a.height), (BANNER_W, 4 + BANNER_H));
        assert_eq!(a.rgba[0], 0x7F, "icon pixel kept");
        assert_eq!(a.rgba[8 * 4], 0, "padding right of the icon is clear");
        assert_eq!(a.uv(1), Some([0.0, 0.0, 8.0 / 512.0, 2.0 / 132.0]));
        assert_eq!(a.aspect(1), 4.0);
        assert_eq!(a.aspect(BANNER_KEY), 4.0);
        assert_eq!(a.uv(BANNER_KEY).unwrap()[1], 4.0 / 132.0);
        let only = IconAtlas::with_banner(None);
        assert_eq!((only.width, only.height, only.keys.len()), (BANNER_W, BANNER_H, 1));
    }

    #[test]
    fn news_image_needs_its_exact_size() {
        let px = vec![9u8; (NEWS_IMAGE_W * NEWS_IMAGE_H * 4) as usize];
        assert!(IconAtlas::with_banner(None).with_news_image(&px[1..]).is_none(), "one byte short");
        let a = IconAtlas::with_banner(None).with_news_image(&px).expect("exact size");
        assert_eq!((a.width, a.height), (BANNER_W, BANNER_H + NEWS_IMAGE_H));
        assert_eq!(a.uv(NEWS_IMAGE_KEY).unwrap()[1], BANNER_H as f32 / a.height as f32);
        assert!((a.aspect(NEWS_IMAGE_KEY) - 16.0 / 9.0).abs() < 1e-6);
        assert_eq!(a.rgba[(BANNER_W * BANNER_H * 4) as usize], 9, "picture pixels below the banner");
        assert_eq!(a.rect(NEWS_IMAGE_KEY), Some([0, BANNER_H, NEWS_IMAGE_W, NEWS_IMAGE_H]));
    }

    #[test]
    fn icon_chars_round_trip() {
        assert_eq!(icon_key(icon_char(9u8)), Some(9));
        assert_eq!(icon_key(icon_char(0x1234u32)), Some(0x1234), "per-weapon keys go past u8");
        assert_eq!(icon_char(KEY_END), ' ');
        assert_eq!(icon_key('A'), None);
    }
}
