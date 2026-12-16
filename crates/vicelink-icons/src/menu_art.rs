// SPDX-License-Identifier: GPL-3.0-or-later
//! Menu header pictures (0.24.0): scenes from the game's own `data/ttdb/ui/ttdb_ui.ttpf`, cut
//! to the header's shape and toned to the menus' night-and-neon colours. Built on the player's
//! PC from their own game files, as the icons are; nothing from the game ships with the mod.
//!
//! File (`menuart.rgba`): `b"G2AM"`, `u32 width`, `u32 height`, `u32 count`, `count x u32 key`,
//! then `count` pictures of `width x height` RGBA8 (opaque), one after another.

use crate::{GameFiles, bc, rpf9, ttpf::Pool};

/// Size of one header picture (the menus scale it; wide panels show its middle).
pub const ART_W: usize = 768;
pub const ART_H: usize = 160;

/// One header picture: atlas `key`, the pool asset it comes from, and where to cut it
/// (`focus_y`: 0 keeps the top of the scene, 1 the bottom).
#[derive(Debug, Clone, Copy)]
pub struct MenuArt {
    pub key: u32,
    pub pool: u64,
    pub focus_y: f32,
}

/// Stamp of an art list: changes with the list or the toning, so an old file is rebuilt.
pub fn stamp(arts: &[MenuArt]) -> String {
    let mut s = format!("G2AM-1 {ART_W}x{ART_H}");
    for a in arts {
        s += &format!(";{:x}={:x}@{}", a.key, a.pool, a.focus_y);
    }
    format!("G2AM-1 {} {:016x}", arts.len(), rpf9::fnv1a64(s.as_bytes()))
}

/// Builds the file bytes. Pictures that cannot be read are left out and reported through
/// `log`; it fails only when none could be read.
pub fn build(files: &GameFiles, arts: &[MenuArt], log: &mut dyn FnMut(String)) -> Result<Vec<u8>, String> {
    let mut pool = Pool::open(&files.ttpf)?;
    let mut done: Vec<(u32, Vec<u8>)> = Vec::new();
    for a in arts {
        let pic = pool
            .mip0(a.pool)
            .and_then(|(fmt, w, h, blocks)| bc::decode(fmt, &blocks, w, h).map(|px| (w, h, px)).ok_or(format!("format {fmt} not supported")));
        match pic {
            Ok((w, h, px)) if w >= 64 && h >= 32 => done.push((a.key, tone(&px, w, h, a.focus_y))),
            Ok((w, h, _)) => log(format!("menu picture {:#x} ({:016x}) skipped: only {w}x{h}", a.key, a.pool)),
            Err(e) => log(format!("menu picture {:#x} ({:016x}) skipped: {e}", a.key, a.pool)),
        }
    }
    if done.is_empty() {
        return Err("no menu picture could be read".into());
    }
    let mut out = Vec::with_capacity(16 + done.len() * (4 + ART_W * ART_H * 4));
    out.extend_from_slice(b"G2AM");
    for v in [ART_W as u32, ART_H as u32, done.len() as u32] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    for (k, _) in &done {
        out.extend_from_slice(&k.to_le_bytes());
    }
    for (_, px) in &done {
        out.extend_from_slice(px);
    }
    Ok(out)
}

/// Scales the scene to cover [`ART_W`] x [`ART_H`], cuts it at `focus_y`, then tones it: a
/// little less colour, a light night-to-magenta wash, a pink-to-cyan side light, a bit darker,
/// and a fade into the panel colour at the bottom (so the header melts into the menu).
pub fn tone(px: &[u8], w: usize, h: usize, focus_y: f32) -> Vec<u8> {
    let s = (ART_W as f32 / w as f32).max(ART_H as f32 / h as f32);
    let (nw, nh) = (((w as f32 * s).round() as usize).max(ART_W), ((h as f32 * s).round() as usize).max(ART_H));
    let src: Vec<f32> = px.chunks(4).flat_map(|p| [f32::from(p[0]), f32::from(p[1]), f32::from(p[2]), 255.0]).collect();
    let scaled = crate::resize_axis(&crate::resize_axis(&src, w, h, nw, h, true), nw, h, nw, nh, false);
    let (x0, y0) = ((nw - ART_W) / 2, ((nh - ART_H) as f32 * focus_y.clamp(0.0, 1.0)).round() as usize);
    const NIGHT: [f32; 3] = [11.0, 10.0, 16.0];
    const MAGENTA: [f32; 3] = [192.0, 60.0, 224.0];
    const PINK: [f32; 3] = [255.0, 79.0, 163.0];
    const CYAN: [f32; 3] = [56.0, 214.0, 245.0];
    const PANEL: [f32; 3] = [21.0, 19.0, 28.0];
    let mut out = vec![0u8; ART_W * ART_H * 4];
    for y in 0..ART_H {
        let fade = ((y as f32 / (ART_H - 1) as f32 - 0.55) / 0.45).max(0.0).powf(1.6);
        for x in 0..ART_W {
            let p = &scaled[((y0 + y) * nw + x0 + x) * 4..][..3];
            let grey = 0.299 * p[0] + 0.587 * p[1] + 0.114 * p[2];
            let side_t = x as f32 / (ART_W - 1) as f32;
            let q = (y * ART_W + x) * 4;
            for k in 0..3 {
                let c = grey + (p[k] - grey) * 0.8;
                let l = grey / 255.0;
                let duo = NIGHT[k] * (1.0 - l) + MAGENTA[k] * l;
                let mixed = c * 0.7 + duo * 0.3;
                let side = PINK[k] * (1.0 - side_t) + CYAN[k] * side_t;
                let screen = 255.0 - (255.0 - mixed) * (255.0 - side) / 255.0;
                let lit = (mixed * 0.82 + screen * 0.18) * 0.78;
                out[q + k] = (lit * (1.0 - fade) + PANEL[k] * fade).round().clamp(0.0, 255.0) as u8;
            }
            out[q + 3] = 255;
        }
    }
    out
}
