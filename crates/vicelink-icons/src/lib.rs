// SPDX-License-Identifier: GPL-3.0-or-later
//! Builds the Vice Link icon atlas (`icons.rgba`) from the player's own GTA VI files:
//! weapon pictures from `data/ttdb/ui/ttdb_ui.ttpf`, menu and cause icons from the UI texture
//! dictionaries in `textures.rpf` (its table is decrypted with keys read from the game exe).
//! Nothing from the game is shipped with the mod. [`menu_art`] builds the menu header pictures
//! the same way.
//!
//! Readers are ports of SparkIV (GPL-3) by its authors.
//!
//! Atlas file: `b"G2AI"`, `u32 width`, `u32 cell_h`, `u32 count`, `count x u32 key`, then RGBA8
//! rows (straight alpha). Cells are [`CELL_W`] x `cell_h`, left to right, then top to bottom.

pub mod bc;
pub mod inflate;
pub mod logo;
pub mod menu_art;
mod rpf9;
mod tiling;
mod ttpf;
mod ztd;

use std::collections::HashMap;
use std::fs::File;
use std::path::{Path, PathBuf};

pub const CELL_W: usize = 128;
pub const CELL_H: usize = 32;
const COLS: usize = 16;

/// The UI texture dictionaries icons can come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Dict {
    Blips,
    HudTextures,
    PausemenuTextures,
    ControlsCore,
}

impl Dict {
    /// Name hash of the dictionary entry inside its nested archive in `textures.rpf`
    /// (`textures/ui/ui_hud.rpf/blips.ztd`, ...), read from the 1.0.2.1 archive tables.
    fn entry_hash(self) -> u64 {
        match self {
            Dict::Blips => 0x6d1c_c0f2_d547_99bb,
            Dict::HudTextures => 0x02eb_b4fb_ad3a_bf9c,
            Dict::PausemenuTextures => 0xf12c_8d5e_71c5_119b,
            Dict::ControlsCore => 0x75c5_206a_ef67_001b,
        }
    }
}

/// Where an icon's picture comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Art {
    /// Item picture in `ttdb_ui.ttpf` by asset key.
    Pool(u64),
    /// Texture `name` in a UI dictionary.
    Ui(Dict, &'static str),
}

#[derive(Debug, Clone, Copy)]
pub struct Icon {
    pub key: u32,
    pub art: Art,
    /// Draw as white art (alpha only), tinted by the UI when drawn.
    pub white: bool,
}

/// Game files the atlas is built from.
pub struct GameFiles {
    pub exe: PathBuf,
    pub textures_rpf: PathBuf,
    pub ttpf: PathBuf,
}

impl GameFiles {
    /// Game files in `dir`, if they are all there.
    pub fn in_dir(dir: &Path) -> Option<Self> {
        let f = Self { exe: dir.join("game_scarlett_master.exe"), textures_rpf: dir.join("textures.rpf"), ttpf: dir.join("data/ttdb/ui/ttdb_ui.ttpf") };
        (f.exe.is_file() && f.textures_rpf.is_file() && f.ttpf.is_file()).then_some(f)
    }
}

/// Stamp of an icon list: changes whenever keys or pictures change, so an old atlas is rebuilt.
pub fn stamp(icons: &[Icon]) -> String {
    let mut s = String::from("G2AI-2");
    for i in icons {
        s += &format!(";{:x}={:?}{}", i.key, i.art, if i.white { "w" } else { "" });
    }
    format!("G2AI-2 {} {:016x}", icons.len(), rpf9::fnv1a64(s.as_bytes()))
}

/// Builds the atlas file bytes. Icons whose picture cannot be read are left out and reported
/// through `log`; it fails only when nothing could be read.
pub fn build(files: &GameFiles, icons: &[Icon], log: &mut dyn FnMut(String)) -> Result<Vec<u8>, String> {
    let mut dicts: HashMap<Dict, (Vec<u8>, usize)> = HashMap::new();
    let wanted: Vec<Dict> = {
        let mut v: Vec<Dict> = icons.iter().filter_map(|i| if let Art::Ui(d, _) = i.art { Some(d) } else { None }).collect();
        v.sort_by_key(|d| *d as u8);
        v.dedup();
        v
    };
    if !wanted.is_empty() {
        match load_dicts(files, &wanted) {
            Ok(d) => dicts = d,
            Err(e) => log(format!("UI icons skipped: {e}")),
        }
    }
    let mut pool = icons.iter().any(|i| matches!(i.art, Art::Pool(_))).then(|| Pool::open(&files.ttpf));
    if let Some(Err(e)) = &pool {
        log(format!("weapon icons skipped: {e}"));
    }
    let mut cells: Vec<(u32, Vec<u8>)> = Vec::new();
    for icon in icons {
        let pic = match icon.art {
            Art::Pool(k) => match pool.as_mut() {
                Some(Ok(p)) => p.mip0(k),
                _ => continue,
            },
            Art::Ui(d, name) => match dicts.get(&d) {
                Some((res, ss)) => ztd::find(res, *ss, name).ok_or_else(|| format!("{name} not found in {d:?}")),
                None => continue,
            },
        };
        let rgba = pic.and_then(|(fmt, w, h, blocks)| bc::decode(fmt, &blocks, w, h).map(|px| (w, h, px)).ok_or(format!("format {fmt} not supported")));
        match rgba {
            Ok((w, h, px)) => cells.push((icon.key, cell(&px, w, h, icon.white))),
            Err(e) => log(format!("icon {:#x} ({:?}) skipped: {e}", icon.key, icon.art)),
        }
    }
    if cells.is_empty() {
        return Err("no icon could be read".into());
    }
    Ok(atlas(&cells))
}

use ttpf::Pool;

fn load_dicts(files: &GameFiles, wanted: &[Dict]) -> Result<HashMap<Dict, (Vec<u8>, usize)>, String> {
    let cipher = rpf9::Cipher::from_exe(&mut File::open(&files.exe).map_err(|e| format!("{}: {e}", files.exe.display()))?)?;
    let mut f = File::open(&files.textures_rpf).map_err(|e| format!("{}: {e}", files.textures_rpf.display()))?;
    let size = f.metadata().map_err(|e| e.to_string())?.len();
    let mut out = HashMap::new();
    for top in rpf9::read_entries(&mut f, &cipher, 0, size)? {
        if top.res || out.len() == wanted.len() {
            continue;
        }
        // Nested archives only; the UI ones are small, so a failed one is simply skipped.
        let Ok(inner) = rpf9::read_entries(&mut f, &cipher, top.off, top.stored) else { continue };
        for e in inner {
            if let Some(&d) = wanted.iter().find(|d| d.entry_hash() == e.name) {
                out.insert(d, (rpf9::load_resource(&mut f, &e)?, e.ss));
            }
        }
    }
    match wanted.iter().find(|d| !out.contains_key(d)) {
        Some(d) => Err(format!("{d:?} not found in textures.rpf")),
        None => Ok(out),
    }
}

/// Area-average resize of premultiplied RGBA (`f32`, 4 per pixel), one axis at a time.
fn resize_axis(src: &[f32], w: usize, h: usize, nw: usize, nh: usize, horizontal: bool) -> Vec<f32> {
    let (n_in, n_out, lines) = if horizontal { (w, nw, h) } else { (h, nh, w) };
    let (ow, oh) = if horizontal { (nw, h) } else { (w, nh) };
    let mut out = vec![0f32; ow * oh * 4];
    let scale = n_in as f32 / n_out as f32;
    for line in 0..lines {
        for o in 0..n_out {
            let (a, b) = (o as f32 * scale, (o + 1) as f32 * scale);
            let mut acc = [0f32; 4];
            let mut i = a.floor() as usize;
            while (i as f32) < b && i < n_in {
                let cover = (b.min(i as f32 + 1.0) - a.max(i as f32)).max(0.0);
                let p = if horizontal { (line * w + i) * 4 } else { (i * w + line) * 4 };
                for k in 0..4 {
                    acc[k] += src[p + k] * cover;
                }
                i += 1;
            }
            let q = if horizontal { (line * ow + o) * 4 } else { (o * ow + line) * 4 };
            for k in 0..4 {
                out[q + k] = acc[k] / scale;
            }
        }
    }
    out
}

/// One `CELL_W x CELL_H` cell: the picture cropped to its visible part, scaled to fit, centered.
fn cell(px: &[u8], w: usize, h: usize, white: bool) -> Vec<u8> {
    let mut out = vec![0u8; CELL_W * CELL_H * 4];
    let vis = |x: usize, y: usize| px[(y * w + x) * 4 + 3] > 0;
    let (Some(y0), Some(y1)) = ((0..h).find(|&y| (0..w).any(|x| vis(x, y))), (0..h).rev().find(|&y| (0..w).any(|x| vis(x, y)))) else {
        return out;
    };
    let x0 = (0..w).find(|&x| (y0..=y1).any(|y| vis(x, y))).unwrap_or(0);
    let x1 = (0..w).rev().find(|&x| (y0..=y1).any(|y| vis(x, y))).unwrap_or(w - 1);
    let (cw, ch) = (x1 - x0 + 1, y1 - y0 + 1);
    // UI icons keep a 1 px border, as the old tool did.
    let (bw, bh) = if white { (CELL_H - 2, CELL_H - 2) } else { (CELL_W, CELL_H) };
    let s = (bw as f32 / cw as f32).min(bh as f32 / ch as f32);
    let (nw, nh) = (((cw as f32 * s).round() as usize).clamp(1, bw), ((ch as f32 * s).round() as usize).clamp(1, bh));
    let mut src = Vec::with_capacity(cw * ch * 4);
    for y in y0..=y1 {
        for x in x0..=x1 {
            let p = &px[(y * w + x) * 4..][..4];
            let a = f32::from(p[3]) / 255.0;
            src.extend([f32::from(p[0]) * a, f32::from(p[1]) * a, f32::from(p[2]) * a, f32::from(p[3])]);
        }
    }
    let r = resize_axis(&resize_axis(&src, cw, ch, nw, ch, true), nw, ch, nw, nh, false);
    let (ox, oy) = ((CELL_W - nw) / 2, (CELL_H - nh) / 2);
    for y in 0..nh {
        for x in 0..nw {
            let p = &r[(y * nw + x) * 4..][..4];
            let a = p[3].clamp(0.0, 255.0);
            let un = |c: f32| if white { 255 } else if a > 0.0 { (c / (a / 255.0)).round().clamp(0.0, 255.0) as u8 } else { 0 };
            let q = ((oy + y) * CELL_W + ox + x) * 4;
            out[q..q + 4].copy_from_slice(&[un(p[0]), un(p[1]), un(p[2]), a.round() as u8]);
        }
    }
    out
}

fn atlas(cells: &[(u32, Vec<u8>)]) -> Vec<u8> {
    let cols = COLS.min(cells.len());
    let rows = cells.len().div_ceil(cols);
    let (w, h) = (cols * CELL_W, rows * CELL_H);
    let mut out = Vec::with_capacity(16 + cells.len() * 4 + w * h * 4);
    out.extend_from_slice(b"G2AI");
    for v in [w as u32, CELL_H as u32, cells.len() as u32] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    for (k, _) in cells {
        out.extend_from_slice(&k.to_le_bytes());
    }
    let base = out.len();
    out.resize(base + w * h * 4, 0);
    for (i, (_, c)) in cells.iter().enumerate() {
        let (cx, cy) = ((i % cols) * CELL_W, (i / cols) * CELL_H);
        for y in 0..CELL_H {
            let d = base + ((cy + y) * w + cx) * 4;
            out[d..d + CELL_W * 4].copy_from_slice(&c[y * CELL_W * 4..][..CELL_W * 4]);
        }
    }
    out
}

#[cfg(test)]
mod tests;
