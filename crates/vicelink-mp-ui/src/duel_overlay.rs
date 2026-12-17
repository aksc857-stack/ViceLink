// SPDX-License-Identifier: GPL-3.0-or-later
//! 1v1 duel overlay (0.7.0; glass cards since 0.15.0), rose for you, cyan for them:
//! - the invite card (top centre) with key caps and a shrinking time bar;
//! - the score bar (top centre) with block-font scores and one pip per kill;
//! - big block-font text in the centre: 3, 2, 1, FIGHT (pops in, glows) and VICTORY / DEFEAT;
//! - the aim hint under the crosshair.
//!
//! The big text is drawn as lit tiles from a 5x7 font, slanted a little, never as scaled-up glyphs,
//! so it stays sharp at any size.

use crate::layout::QuadBuilder;
use crate::model::{DuelBig, DuelHud, DuelInviteCard, DuelScoreBar, DuelTone};
use crate::quad::Rgba;
use crate::theme::{self as t, fade};

const PINK: Rgba = crate::theme::ACCENT;
const CYAN: Rgba = crate::theme::CYAN;
const GOLD: Rgba = crate::theme::WARNING;
const RED: Rgba = crate::theme::DANGER;
const TEXT: Rgba = crate::theme::TEXT;
const MUTED: Rgba = crate::theme::MUTED;
const PIP_OFF: Rgba = Rgba::new(255, 255, 255, 34);

pub(crate) fn tone(t: DuelTone) -> Rgba {
    match t {
        DuelTone::Pink => PINK,
        DuelTone::Cyan => CYAN,
        DuelTone::Good => GOLD,
        DuelTone::Bad => RED,
    }
}

/// 5x7 block glyphs, one string per row, `#` = lit.
fn glyph(c: char) -> Option<[&'static str; 7]> {
    Some(match c {
        '0' => [".###.", "#...#", "#..##", "#.#.#", "##..#", "#...#", ".###."],
        '1' => ["..#..", ".##..", "..#..", "..#..", "..#..", "..#..", ".###."],
        '2' => [".###.", "#...#", "....#", "...#.", "..#..", ".#...", "#####"],
        '3' => ["####.", "....#", "....#", ".###.", "....#", "....#", "####."],
        '4' => ["...#.", "..##.", ".#.#.", "#..#.", "#####", "...#.", "...#."],
        '5' => ["#####", "#....", "####.", "....#", "....#", "#...#", ".###."],
        '6' => ["..##.", ".#...", "#....", "####.", "#...#", "#...#", ".###."],
        '7' => ["#####", "....#", "...#.", "..#..", ".#...", ".#...", ".#..."],
        '8' => [".###.", "#...#", "#...#", ".###.", "#...#", "#...#", ".###."],
        '9' => [".###.", "#...#", "#...#", ".####", "....#", "...#.", ".##.."],
        'A' => [".###.", "#...#", "#...#", "#####", "#...#", "#...#", "#...#"],
        'C' => [".###.", "#...#", "#....", "#....", "#....", "#...#", ".###."],
        'D' => ["####.", "#...#", "#...#", "#...#", "#...#", "#...#", "####."],
        'E' => ["#####", "#....", "#....", "####.", "#....", "#....", "#####"],
        'F' => ["#####", "#....", "#....", "####.", "#....", "#....", "#...."],
        'G' => [".###.", "#...#", "#....", "#.###", "#...#", "#...#", ".###."],
        'H' => ["#...#", "#...#", "#...#", "#####", "#...#", "#...#", "#...#"],
        'I' => [".###.", "..#..", "..#..", "..#..", "..#..", "..#..", ".###."],
        'K' => ["#...#", "#..#.", "#.#..", "##...", "#.#..", "#..#.", "#...#"],
        'L' => ["#....", "#....", "#....", "#....", "#....", "#....", "#####"],
        'M' => ["#...#", "##.##", "#.#.#", "#.#.#", "#...#", "#...#", "#...#"],
        'N' => ["#...#", "##..#", "#.#.#", "#..##", "#...#", "#...#", "#...#"],
        'P' => ["####.", "#...#", "#...#", "####.", "#....", "#....", "#...."],
        'U' => ["#...#", "#...#", "#...#", "#...#", "#...#", "#...#", ".###."],
        '/' => ["....#", "....#", "...#.", "..#..", ".#...", "#....", "#...."],
        'O' => [".###.", "#...#", "#...#", "#...#", "#...#", "#...#", ".###."],
        'R' => ["####.", "#...#", "#...#", "####.", "#.#..", "#..#.", "#...#"],
        'S' => [".####", "#....", "#....", ".###.", "....#", "....#", "####."],
        'T' => ["#####", "..#..", "..#..", "..#..", "..#..", "..#..", "..#.."],
        'V' => ["#...#", "#...#", "#...#", "#...#", "#...#", ".#.#.", "..#.."],
        'W' => ["#...#", "#...#", "#...#", "#.#.#", "#.#.#", "##.##", "#...#"],
        'Y' => ["#...#", "#...#", ".#.#.", "..#..", "..#..", "..#..", "..#.."],
        ' ' => [".....", ".....", ".....", ".....", ".....", ".....", "....."],
        _ => return None,
    })
}

/// Width of `text` in block font with tile size `cell`.
pub(crate) fn block_width(text: &str, cell: f32) -> f32 {
    let n = text.chars().filter(|c| glyph(*c).is_some()).count() as f32;
    if n == 0.0 { 0.0 } else { n * 5.0 * cell + (n - 1.0) * 1.4 * cell }
}

/// Draws `text` in block font, top-left at `(x, y)`, tiles `cell` px. `glow` adds a soft halo.
pub(crate) fn block_text(b: &mut QuadBuilder<'_>, x: f32, y: f32, cell: f32, text: &str, color: Rgba, glow: bool) {
    let tile = (cell * 0.84).max(1.0);
    // Rows lean right as they go up: a sporty slant from axis-aligned tiles.
    let slant = cell * 0.22;
    let halo = cell * 0.55;
    let mut pen = x;
    for ch in text.chars() {
        let Some(rows) = glyph(ch) else { continue };
        for pass in [glow, false] {
            for (r, row) in rows.iter().enumerate() {
                let dx = (6 - r) as f32 * slant;
                for (c, on) in row.bytes().enumerate() {
                    if on != b'#' {
                        continue;
                    }
                    let (cx, cy) = (pen + c as f32 * cell + dx, y + r as f32 * cell);
                    if pass {
                        b.push_shadow(cx.round(), cy.round(), tile, tile, tile * 0.3, halo, 0.0, fade(color, 60));
                    } else {
                        b.push_rect(cx.round(), cy.round(), tile.round().max(1.0), tile.round().max(1.0), color);
                    }
                }
            }
            if !glow {
                break;
            }
        }
        pen += 6.4 * cell;
    }
}

pub(crate) fn draw(b: &mut QuadBuilder<'_>, d: &DuelHud, vw: f32, vh: f32, scale: f32) {
    if let Some(s) = &d.score {
        score_bar(b, s, d.warning.as_deref(), vw, scale);
        if let Some((text, t, phase)) = &d.callout {
            callout(b, text, *t, *phase, d.warning.is_some(), vw, scale);
        }
    }
    if let Some(i) = &d.invite {
        invite(b, i, vw, scale);
    }
    if let Some(big) = &d.big {
        big_text(b, big, &d.reason, vw, vh, scale);
    }
}

pub(crate) fn centered(b: &mut QuadBuilder<'_>, cx: f32, y: f32, px: f32, text: &str, color: Rgba) {
    let w = b.atlas().measure_text(px, text).width;
    b.push_text((cx - w / 2.0).round(), y, px, text, color, true);
}

/// A thin pink | cyan rule along the top of a card, kept inside its rounded corners.
fn split_rule(b: &mut QuadBuilder<'_>, x: f32, y: f32, w: f32, scale: f32) {
    let inset = (16.0 * scale).round();
    let h = (2.0 * scale).round().max(2.0);
    let half = (w - inset * 2.0) / 2.0;
    b.push_round_rect(x + inset, y, half, h, h * 0.5, PINK);
    b.push_round_rect(x + inset + half, y, half, h, h * 0.5, CYAN);
}

fn invite(b: &mut QuadBuilder<'_>, i: &DuelInviteCard, vw: f32, scale: f32) {
    let w = (460.0 * scale).round().min(vw - 32.0 * scale);
    let h = (128.0 * scale).round();
    let x = ((vw - w) / 2.0).round();
    // Below the score bar and its warning pill when both are up.
    let y = (160.0 * scale).round();
    let pad = (18.0 * scale).round();
    t::panel(b, x, y, w, h, 14.0, t::SURFACE_SOLID, scale, 255);
    split_rule(b, x, y, w, scale);
    // "1V1" in block font as the card's emblem.
    let cell = (4.0 * scale).round().max(2.0);
    let emblem = if i.teleport { "GO" } else { "1V1" };
    block_text(b, x + pad, y + pad + (4.0 * scale).round(), cell, emblem, if i.teleport { CYAN } else { PINK }, true);
    let tx = x + pad + block_width(emblem, cell) + (20.0 * scale).round();
    let small = (11.0 * scale).round();
    b.push_text(tx, y + pad, small, if i.teleport { "TELEPORT REQUEST" } else { "CHALLENGE" }, CYAN, false);
    let line_px = (17.0 * scale).round();
    let what = if i.teleport { format!("{} wants to come to you", i.from) } else { format!("{} challenges you", i.from) };
    let line = b.atlas().truncate_to_width(line_px, &what, x + w - pad - tx);
    b.push_text(tx, y + pad + small + (6.0 * scale).round(), line_px, &line, TEXT, true);
    let sub = if i.teleport { "They appear next to you".to_owned() } else { rules_line(i.first_to, i.minutes) };
    b.push_text(tx, y + pad + small + line_px + (14.0 * scale).round(), (12.0 * scale).round(), &sub, MUTED, false);
    // Keys, and the seconds left on the right.
    let cap_h = (24.0 * scale).round();
    let ky = y + h - pad - cap_h - (4.0 * scale).round();
    let kpx = (12.0 * scale).round();
    let used = t::key_hint(b, x + pad, ky, cap_h, kpx, &i.accept_key, "Accept", true, scale, 255);
    t::key_hint(b, x + pad + used + (20.0 * scale).round(), ky, cap_h, kpx, &i.decline_key, "Decline", false, scale, 255);
    let secs = format!("{}s", i.seconds_left);
    let sw = b.atlas().measure_text(kpx, &secs);
    b.push_text(x + w - pad - sw.width, ky + ((cap_h - sw.height) * 0.5).round(), kpx, &secs, MUTED, false);
    // Time bar along the bottom: cyan, turning red in the last third.
    let left = f32::from(i.left_permille.min(1000)) / 1000.0;
    let bar_h = (3.0 * scale).round().max(2.0);
    let (bx, bw, by) = (x + pad, w - pad * 2.0, y + h - (9.0 * scale).round());
    b.push_round_rect(bx, by, bw, bar_h, bar_h * 0.5, PIP_OFF);
    if left > 0.0 {
        b.push_round_rect(bx, by, (bw * left).round().max(bar_h), bar_h, bar_h * 0.5, if left < 0.33 { RED } else { CYAN });
    }
}

fn score_bar(b: &mut QuadBuilder<'_>, s: &DuelScoreBar, warning: Option<&str>, vw: f32, scale: f32) {
    let w = (520.0 * scale).round().min(vw - 32.0 * scale);
    let h = (92.0 * scale).round();
    let x = ((vw - w) / 2.0).round();
    let y = (12.0 * scale).round();
    let pad = (16.0 * scale).round();
    let cx = x + w / 2.0;
    t::panel(b, x, y, w, h, 14.0, t::SURFACE, scale, 255);
    split_rule(b, x, y, w, scale);
    let name_px = (15.0 * scale).round();
    let half = w / 2.0 - pad - (70.0 * scale).round();
    let me = b.atlas().truncate_to_width(name_px, &s.me, half);
    let them = b.atlas().truncate_to_width(name_px, &s.them, half);
    b.push_text(x + pad, y + pad, name_px, &me, TEXT, true);
    let tw = b.atlas().measure_text(name_px, &them).width;
    b.push_text(x + w - pad - tw, y + pad, name_px, &them, TEXT, true);
    // Scores in block font either side of the centre.
    let cell = (4.0 * scale).round().max(2.0);
    let gap = (22.0 * scale).round();
    let (ms, ts) = (s.my_kills.to_string(), s.their_kills.to_string());
    let sy = y + (14.0 * scale).round();
    block_text(b, cx - gap - block_width(&ms, cell), sy, cell, &ms, PINK, true);
    block_text(b, cx + gap, sy, cell, &ts, CYAN, true);
    let small = (11.0 * scale).round();
    centered(b, cx, sy + (9.0 * scale).round(), small, "VS", MUTED);
    // One pip per kill needed, filling from the centre outwards.
    let n = usize::from(s.first_to.clamp(1, 20));
    let pip = (6.0 * scale).round().max(3.0);
    let pgap = (3.0 * scale).round().max(2.0);
    let py = y + h - (14.0 * scale).round();
    for k in 0..n {
        let off = gap + k as f32 * (pip + pgap);
        b.push_round_rect((cx - off - pip).round(), py, pip, pip, pip * 0.5, if k < usize::from(s.my_kills) { PINK } else { PIP_OFF });
        b.push_round_rect((cx + off).round(), py, pip, pip, pip * 0.5, if k < usize::from(s.their_kills) { CYAN } else { PIP_OFF });
    }
    let ry = y + (52.0 * scale).round();
    match s.secs_left {
        // The clock turns red in the last minute.
        Some(left) => centered(b, cx, ry, small, &format!("FIRST TO {}   {}:{:02}", s.first_to, left / 60, left % 60), if left <= 60 { RED } else { MUTED }),
        None => centered(b, cx, ry, small, &format!("FIRST TO {}", s.first_to), MUTED),
    }
    if let Some(warn) = warning {
        let px = (14.0 * scale).round();
        let ext = b.atlas().measure_text(px, warn);
        let ph = (32.0 * scale).round();
        let ww = ext.width + pad * 2.0;
        let wy = y + h + (10.0 * scale).round();
        let wx = (cx - ww / 2.0).round();
        b.push_shadow(wx, wy, ww, ph, ph * 0.5, (14.0 * scale).round(), (3.0 * scale).round(), t::alpha(RED, 90));
        b.push_round_rect(wx, wy, ww, ph, ph * 0.5, fade(RED, 230));
        b.push_text((cx - ext.width / 2.0).round(), wy + ((ph - ext.height) * 0.5).round(), px, warn, TEXT, false);
    }
}

/// A pill under the score bar (under the warning when one shows): a point just scored pops in
/// and fades; a steady one (`phase` 0, match point) stays.
pub(crate) fn callout(b: &mut QuadBuilder<'_>, text: &str, t: DuelTone, phase: u16, below_warning: bool, vw: f32, scale: f32) {
    let p = f32::from(phase.min(1000)) / 1000.0;
    let a = if phase == 0 { 255 } else { ((p / 0.08).min(1.0) * ((1.0 - p) / 0.25).min(1.0) * 255.0) as u8 };
    let pop = if phase == 0 { 1.0 } else { 1.0 + 0.25 * (1.0 - (p * 6.0).min(1.0)).powi(2) };
    let px = (15.0 * scale * pop).round();
    let ext = b.atlas().measure_text(px, text);
    let pad = (18.0 * scale).round();
    let ph = (30.0 * scale * pop).round();
    let w = ext.width + pad * 2.0;
    let cx = vw / 2.0;
    // Score bar: y 12, height 92; the warning pill: 10 under it, 32 high.
    let y = ((12.0 + 92.0 + 10.0 + if below_warning { 42.0 } else { 0.0 }) * scale).round();
    let x = (cx - w / 2.0).round();
    let c = tone(t);
    b.push_shadow(x, y, w, ph, ph * 0.5, (14.0 * scale).round(), (3.0 * scale).round(), t::alpha(c, (f32::from(a) * 0.35) as u8));
    b.push_round_rect(x, y, w, ph, ph * 0.5, fade(t::SURFACE_SOLID, a));
    let edge = (2.0 * scale).round().max(2.0);
    b.push_round_rect(x + ph * 0.5, y + ph - edge, w - ph, edge, edge * 0.5, fade(c, a));
    b.push_text((cx - ext.width / 2.0).round(), y + ((ph - ext.height) * 0.5).round(), px, text, fade(c, a), true);
}

pub(crate) fn big_text(b: &mut QuadBuilder<'_>, big: &DuelBig, reason: &str, vw: f32, vh: f32, scale: f32) {
    if !big.sub.is_empty() {
        end_card(b, big, reason, vw, vh, scale);
        return;
    }
    let p = f32::from(big.phase_permille.min(1000)) / 1000.0;
    // Pop: starts 35% bigger and settles in the first quarter; fades at the very end.
    let pop = 1.0 + 0.35 * (1.0 - (p * 4.0).min(1.0)).powi(2);
    let a = (((1.0 - p) / 0.25).min(1.0) * 255.0) as u8;
    let color = fade(tone(big.tone), a);
    let base = if big.text.len() > 1 { 16.0 } else { 24.0 };
    let cell = (base * scale * pop).round().max(3.0);
    let w = block_width(&big.text, cell);
    let y = (vh * 0.38 - cell * 3.5).round();
    block_text(b, ((vw - w) / 2.0).round(), y, cell, &big.text, color, true);
}

/// The end of a duel, a race or a match (0.25.0, replaces the dotted block letters): a dark band
/// tinted with the result's colour; the word large in the display face, leaning forward, its
/// letters dropping in one after another; a line grows out from its
/// middle; then the score and the reason rise in. At the end it all lifts and fades.
fn end_card(b: &mut QuadBuilder<'_>, big: &DuelBig, reason: &str, vw: f32, vh: f32, scale: f32) {
    use crate::overlays::{ease_out, staggered};
    let p = f32::from(big.phase_permille.min(1000)) / 1000.0;
    // The entrance takes the first 14% of the card's time; the exit the last 12%.
    let enter = (p / 0.14).min(1.0);
    let leave = ease_out(((p - 0.88) / 0.12).clamp(0.0, 1.0));
    let a_all = 1.0 - leave;
    let lift = (leave * 24.0 * scale).round();
    let c = tone(big.tone);
    let cy = (vh * 0.32).round() - lift;
    // The band: dark, its middle warmed by the result's colour, soft at the top and bottom.
    let band = (220.0 * scale).round();
    let by = cy - band * 0.5;
    let shade = ease_out((p / 0.06).min(1.0)) * a_all;
    let dark = Rgba::new(6, 6, 12, (200.0 * shade) as u8);
    let clear = Rgba::new(6, 6, 12, 0);
    b.push_gradient(0.0, by - band * 0.3, vw, band * 0.3, 0.0, clear, dark);
    b.push_rect(0.0, by, vw, band, dark);
    b.push_gradient(0.0, by + band, vw, band * 0.3, 0.0, dark, clear);
    let glow = t::alpha(c, (46.0 * shade) as u8);
    b.push_hgradient(0.0, by, vw * 0.5, band, 0.0, Rgba::new(c.r, c.g, c.b, 0), glow, false);
    b.push_hgradient(vw * 0.5, by, vw * 0.5, band, 0.0, glow, Rgba::new(c.r, c.g, c.b, 0), false);
    // The word: Latin letters drop in one by one; Arabic comes in whole (its letters join).
    let px = (84.0 * scale).round();
    let word = crate::i18n::tr(&big.text).into_owned();
    let latin = word.is_ascii();
    let total = b.atlas().measure_text(px, &word).width;
    let x0 = ((vw - total) / 2.0).round();
    let ty = (cy - px * 0.72).round();
    if latin {
        let _raw = crate::i18n::raw();
        let n = word.chars().count().max(1) as f32;
        let mut pen = x0;
        let mut done = String::new();
        for (i, ch) in word.chars().enumerate() {
            let s = ch.to_string();
            // Where this letter starts: what came before, measured together (keeps the kerning).
            done.push(ch);
            let right = x0 + b.atlas().measure_text(px, &done).width;
            let k = ease_out(((enter * 1.6) - i as f32 / n * 0.6).clamp(0.0, 1.0));
            let a = (k * a_all * 255.0) as u8;
            if a > 0 && ch != ' ' {
                let drop = ((1.0 - k) * -34.0 * scale).round();
                b.push_text_slanted(pen, ty + drop + (3.0 * scale).round(), px, &s, fade(Rgba::new(0, 0, 0, 150), a));
                b.push_text_slanted(pen, ty + drop, px, &s, fade(c, a));
            }
            pen = right;
        }
    } else {
        let k = ease_out(enter);
        let a = (k * a_all * 255.0) as u8;
        let drop = ((1.0 - k) * -34.0 * scale).round();
        b.push_text(x0, ty + drop + (3.0 * scale).round(), px, &big.text, fade(Rgba::new(0, 0, 0, 150), a), false);
        b.push_text(x0, ty + drop, px, &big.text, fade(c, a), false);
    }
    // The line grows out from the middle under the word.
    let lk = staggered(enter, 3);
    let lw = ((total + 80.0 * scale) * lk).round();
    let lh = (3.0 * scale).round().max(2.0);
    let ly = ty + px * if latin { 1.22 } else { 1.34 };
    if lw > 0.0 {
        b.push_shadow(((vw - lw) / 2.0).round(), ly, lw, lh, lh * 0.5, (10.0 * scale).round(), 0.0, t::alpha(c, (120.0 * a_all) as u8));
        b.push_round_rect(((vw - lw) / 2.0).round(), ly, lw, lh, lh * 0.5, fade(c, (230.0 * a_all) as u8));
    }
    // The score, then the reason.
    for (i, (text, px, color)) in [(big.sub.as_str(), (22.0 * scale).round(), TEXT), (reason, (14.0 * scale).round(), MUTED)].into_iter().enumerate() {
        if text.is_empty() {
            continue;
        }
        let k = staggered(enter, 4 + i);
        let a = (k * a_all * 255.0) as u8;
        let y = ly + (18.0 * scale).round() + i as f32 * (34.0 * scale).round() + ((1.0 - k) * 18.0 * scale).round();
        centered(b, vw / 2.0, y, px, text, fade(color, a));
    }
}

fn rules_line(first_to: u8, minutes: u16) -> String {
    if minutes == 0 { format!("First to {first_to} kills") } else { format!("First to {first_to} kills  ·  {minutes} min") }
}

/// The interact hint (0.13.0), bottom right like the game's own button hints: a small key cap,
/// then what it does. `text` is `"key\tlabel"`. It sits above the version badge in the corner.
pub(crate) fn prompt(b: &mut QuadBuilder<'_>, text: &str, vw: f32, vh: f32, scale: f32) {
    let (key, label) = text.split_once('\t').unwrap_or((text, ""));
    let key_px = (12.0 * scale).round();
    let label_px = (14.0 * scale).round();
    let cap_h = (26.0 * scale).round();
    let pad = (10.0 * scale).round();
    let kw = (b.atlas().measure_text(key_px, key).width + (14.0 * scale).round()).max(cap_h).round();
    let lw = b.atlas().measure_text(label_px, label).width;
    let h = cap_h + pad;
    let w = (pad * 0.5 + kw + (10.0 * scale).round() + lw + pad * 1.4).round();
    let x = (vw - (22.0 * scale).round() - w).round();
    let y = (vh - (40.0 * scale).round() - h).round();
    if x < 0.0 || y < 0.0 {
        return;
    }
    t::panel(b, x, y, w, h, h / scale / 2.0, t::SURFACE, scale, 255);
    let cx = x + (pad * 0.5).round();
    let cy = y + (pad * 0.5).round();
    b.push_round_rect(cx, cy, kw, cap_h, cap_h * 0.5, KEY_FACE);
    let ke = b.atlas().measure_text(key_px, key);
    b.push_text((cx + (kw - ke.width) / 2.0).round(), (cy + (cap_h - ke.height) / 2.0).round(), key_px, key, KEY_TEXT, false);
    let le = b.atlas().measure_text(label_px, label);
    b.push_text(cx + kw + (10.0 * scale).round(), (y + (h - le.height) / 2.0).round(), label_px, label, TEXT, true);
}

/// Key cap: light face, dark letter (the game's button-hint look).
const KEY_FACE: Rgba = Rgba::new(236, 238, 242, 245);
const KEY_TEXT: Rgba = Rgba::new(16, 18, 24, 255);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_glyph_is_five_by_seven_and_the_texts_we_draw_exist() {
        for c in "0123456789ACDEFGHIORSTVWY ".chars() {
            let g = glyph(c).unwrap();
            assert!(g.iter().all(|r| r.len() == 5 && r.bytes().all(|b| b == b'#' || b == b'.')), "{c}");
        }
        for word in ["1V1", "GO", "FIGHT", "VICTORY", "DEFEAT", "DRAW", "3", "2", "1", "10"] {
            assert!(word.chars().all(|c| glyph(c).is_some()), "{word}");
        }
        assert_eq!(block_width("1", 10.0), 50.0);
        assert_eq!(block_width("11", 10.0), 114.0);
    }
}
