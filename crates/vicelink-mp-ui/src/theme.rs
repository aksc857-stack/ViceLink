// SPDX-License-Identifier: GPL-3.0-or-later
//! Vice Link Design System v1.0 (0.24.0; the owner's design, `brand/design-system/tokens.css`).
//!
//! The design's tokens first, under its own names, then what each screen part uses them for.
//! Rules kept here: neon on night; pink and coral are Vice (warm), cyan is Link (cold); links,
//! selection and focus are cyan; one warm primary button and at most one glow per screen;
//! gradients on letters and lines, not whole areas; the −12° slant only on Latin badges, bars and
//! numbers, never on Arabic.

// The design's whole token set is here under its own names; not every token is drawn yet.
#![allow(dead_code)]

use crate::layout::QuadBuilder;
use crate::quad::Rgba;

// ---- Design tokens (tokens.css, same names) ----
pub(crate) const VL_PINK: Rgba = Rgba::new(0xFF, 0x4F, 0xA3, 255);
pub(crate) const VL_BLUSH: Rgba = Rgba::new(0xFF, 0xD3, 0xE2, 255);
pub(crate) const VL_CORAL: Rgba = Rgba::new(0xFF, 0x8A, 0x5C, 255);
pub(crate) const VL_MAGENTA: Rgba = Rgba::new(0xC0, 0x3C, 0xE0, 255);
pub(crate) const VL_VIOLET: Rgba = Rgba::new(0x7B, 0x5C, 0xFF, 255);
pub(crate) const VL_CYAN: Rgba = Rgba::new(0x38, 0xD6, 0xF5, 255);
pub(crate) const VL_OCEAN: Rgba = Rgba::new(0x3A, 0x8D, 0xF0, 255);
pub(crate) const BG: Rgba = Rgba::new(0x0B, 0x0A, 0x10, 255);
pub(crate) const SURFACE_TOKEN: Rgba = Rgba::new(0x15, 0x13, 0x1C, 255);
pub(crate) const SURFACE_2: Rgba = Rgba::new(0x1E, 0x1B, 0x28, 255);
pub(crate) const LINE: Rgba = Rgba::new(0x2E, 0x2A, 0x3B, 255);
pub(crate) const TEXT_SUBTLE: Rgba = Rgba::new(0x8A, 0x83, 0x99, 255);
pub(crate) const TEXT_MUTED: Rgba = Rgba::new(0xAB, 0xA4, 0xBA, 255);
pub(crate) const TEXT: Rgba = Rgba::new(0xF6, 0xF2, 0xFA, 255);
pub(crate) const SUCCESS: Rgba = Rgba::new(0x3E, 0xE6, 0xA8, 255);
pub(crate) const WARNING: Rgba = Rgba::new(0xFF, 0xC3, 0x4D, 255);
pub(crate) const DANGER: Rgba = Rgba::new(0xFF, 0x5C, 0x7A, 255);
pub(crate) const ON_WARM: Rgba = Rgba::new(0x1A, 0x08, 0x12, 255);
pub(crate) const ON_COOL: Rgba = Rgba::new(0x06, 0x18, 0x20, 255);
/// Text on the cyan secondary button.
pub(crate) const ON_SECONDARY: Rgba = Rgba::new(0xA9, 0xEE, 0xFC, 255);
/// `grad-cta` (100°, drawn left to right): the one warm primary button.
pub(crate) const GRAD_CTA: (Rgba, Rgba) = (VL_PINK, VL_CORAL);
/// `grad-orbit` ends (90°): top arcs and lines.
pub(crate) const GRAD_ORBIT: (Rgba, Rgba) = (VL_MAGENTA, VL_CORAL);
/// `grad-link` ends: cold lines and the switch when on.
pub(crate) const GRAD_LINK: (Rgba, Rgba) = (VL_CYAN, VL_OCEAN);
/// `grad-signature` ends: glowing borders, the user card.
pub(crate) const GRAD_SIGNATURE: (Rgba, Rgba) = (VL_PINK, VL_CYAN);
/// Spacing steps (base 4) and radii at 1080p.
pub(crate) const SPACE: [f32; 9] = [4.0, 8.0, 12.0, 16.0, 24.0, 32.0, 48.0, 64.0, 96.0];
pub(crate) const RADIUS_SM: f32 = 8.0;
pub(crate) const RADIUS_MD: f32 = 12.0;
pub(crate) const RADIUS_LG: f32 = 20.0;
/// Motion (ms) and the `ease-orbit` curve `cubic-bezier(.2,.8,.2,1)`.
pub(crate) const MOTION_FAST_MS: u32 = 140;
pub(crate) const MOTION_BASE_MS: u32 = 240;
pub(crate) const MOTION_SLOW_MS: u32 = 480;

// ---- What the screens use them for ----
/// Panels float over the game: night surface, mostly opaque.
pub(crate) const SURFACE: Rgba = alpha(SURFACE_TOKEN, 236);
/// Dialogs and cards that sit on top of other panels.
pub(crate) const SURFACE_SOLID: Rgba = alpha(SURFACE_2, 248);
pub(crate) const RAISED: Rgba = alpha(SURFACE_2, 200);
pub(crate) const RAISED_HI: Rgba = Rgba::new(0x2A, 0x26, 0x38, 230);
pub(crate) const HAIRLINE: Rgba = LINE;
pub(crate) const DIVIDER: Rgba = alpha(LINE, 200);
pub(crate) const SHADOW: Rgba = Rgba::new(0, 0, 0, 150);

pub(crate) const TEXT2: Rgba = TEXT_MUTED;
pub(crate) const MUTED: Rgba = TEXT_SUBTLE;
pub(crate) const DISABLED: Rgba = Rgba::new(0x5E, 0x58, 0x6B, 255);

/// Warm accent (Vice): the primary key, overlines, the one highlight.
pub(crate) const ACCENT: Rgba = VL_PINK;
pub(crate) const ON_ACCENT: Rgba = ON_WARM;
pub(crate) const CYAN: Rgba = VL_CYAN;
/// Selection and focus (Link, cyan): a soft tint and a ring.
pub(crate) const SELECT: Rgba = VL_CYAN;
pub(crate) const SELECT_SOFT: Rgba = alpha(VL_CYAN, 30);
pub(crate) const SELECT_LINE: Rgba = alpha(VL_CYAN, 170);

pub(crate) const GOOD: Rgba = SUCCESS;
pub(crate) const WARN: Rgba = WARNING;
pub(crate) const BAD: Rgba = DANGER;
/// Team Deathmatch, always from where you stand (0.25.0): your team a soft sky blue, the enemy a
/// soft coral red, scores a warm gold. Calm on the eyes, told apart at a glance.
pub(crate) const MATE: Rgba = Rgba::new(0x6E, 0xB6, 0xFF, 255);
pub(crate) const ENEMY: Rgba = Rgba::new(0xFF, 0x6B, 0x6B, 255);
pub(crate) const SCORE: Rgba = Rgba::new(0xFF, 0xD1, 0x66, 255);
pub(crate) const INFO: Rgba = VL_OCEAN;
pub(crate) const BAR_OFF: Rgba = alpha(LINE, 255);

/// Panel / card / chip corner radii at 1080p.
pub(crate) const R_PANEL: f32 = 12.0;
pub(crate) const R_CARD: f32 = 8.0;
pub(crate) const R_CHIP: f32 = 6.0;

/// `c` with its alpha scaled by `a / 255`.
pub(crate) fn fade(c: Rgba, a: u8) -> Rgba {
    Rgba::new(c.r, c.g, c.b, ((u16::from(c.a) * u16::from(a)) / 255) as u8)
}

/// `c` with alpha `a`.
pub(crate) const fn alpha(c: Rgba, a: u8) -> Rgba {
    Rgba::new(c.r, c.g, c.b, a)
}

/// Signal color for a round trip (green / amber / red).
pub(crate) fn ping_color(ms: u32) -> Rgba {
    match crate::model::ping_bars(ms) {
        4 | 3 => GOOD,
        2 => WARN,
        _ => BAD,
    }
}

/// A glass panel: soft shadow, fill, light hairline. `a` fades all of it.
#[allow(clippy::too_many_arguments)]
pub(crate) fn panel(b: &mut QuadBuilder<'_>, x: f32, y: f32, w: f32, h: f32, radius: f32, fill: Rgba, scale: f32, a: u8) {
    let r = (radius * scale).round();
    b.push_shadow(x, y, w, h, r, (22.0 * scale).round(), (6.0 * scale).round(), fade(SHADOW, a));
    b.push_round_rect(x, y, w, h, r, fade(fill, a));
    b.push_outline(x, y, w, h, r, scale.max(1.0), fade(HAIRLINE, a));
}

/// A small badge (`"HOST"`, `"v0.15.0"`): tinted fill, colored text, slanted −12° as the design's
/// badges (upright when the text is not Latin). Returns its width.
#[allow(clippy::too_many_arguments)]
pub(crate) fn chip(b: &mut QuadBuilder<'_>, x: f32, y: f32, h: f32, px: f32, text: &str, color: Rgba, scale: f32) -> f32 {
    let pad = (7.0 * scale).round();
    let ext = b.atlas().measure_text(px, text);
    let w = (ext.width + pad * 2.0).round();
    let fill = alpha(color, ((u16::from(color.a) * 40) / 255) as u8);
    let r = (R_CHIP * scale).round();
    // Judged on what is drawn: a translated badge is Arabic, and Arabic never slants.
    if crate::i18n::tr(text).is_ascii() {
        // Inset by the lean so the slanted badge stays inside the width it reports.
        let lean = (h * 0.5 * crate::quad::SKEW_TAN).ceil();
        b.push_skewed(x + lean, y, w - lean * 2.0, h, r, fill);
        b.push_text_slanted(x + pad, (y + (h - ext.height) * 0.5).round(), px, text, color);
    } else {
        b.push_round_rect(x, y, w, h, r, fill);
        b.push_text(x + pad, (y + (h - ext.height) * 0.5).round(), px, text, color, false);
    }
    w
}

/// Width of [`chip`].
pub(crate) fn chip_width(b: &QuadBuilder<'_>, px: f32, text: &str, scale: f32) -> f32 {
    (b.atlas().measure_text(px, text).width + (14.0 * scale).round()).round()
}

/// A key cap (`"Enter"`, `"F11"`) and what it does. `primary` = rose cap. Returns the width used.
#[allow(clippy::too_many_arguments)]
pub(crate) fn key_hint(b: &mut QuadBuilder<'_>, x: f32, y: f32, h: f32, px: f32, key: &str, label: &str, primary: bool, scale: f32, a: u8) -> f32 {
    let kw = key_cap(b, x, y, h, px, key, primary, scale, a);
    if label.is_empty() {
        return kw;
    }
    let lx = x + kw + (7.0 * scale).round();
    let ext = b.atlas().measure_text(px, label);
    b.push_text(lx, (y + (h - ext.height) * 0.5).round(), px, label, fade(if primary { TEXT } else { TEXT2 }, a), true);
    lx + ext.width - x
}

/// Just the cap. Returns its width.
#[allow(clippy::too_many_arguments)]
pub(crate) fn key_cap(b: &mut QuadBuilder<'_>, x: f32, y: f32, h: f32, px: f32, key: &str, primary: bool, scale: f32, a: u8) -> f32 {
    let ext = b.atlas().measure_text(px, key);
    let w = (ext.width + (14.0 * scale).round()).max(h).round();
    let r = (5.0 * scale).round();
    if primary {
        b.push_round_rect(x, y, w, h, r, fade(ACCENT, a));
    } else {
        b.push_round_rect(x, y, w, h, r, fade(Rgba::new(255, 255, 255, 26), a));
        b.push_outline(x, y, w, h, r, scale.max(1.0), fade(Rgba::new(255, 255, 255, 40), a));
    }
    let col = if primary { ON_ACCENT } else { TEXT };
    b.push_text((x + (w - ext.width) * 0.5).round(), (y + (h - ext.height) * 0.5).round(), px, key, fade(col, a), false);
    w
}

/// A switch: rounded track, round knob (right + colored when on).
pub(crate) fn switch(b: &mut QuadBuilder<'_>, x: f32, y: f32, on: bool, scale: f32) -> f32 {
    let (w, h) = ((30.0 * scale).round(), (16.0 * scale).round());
    // The design's switch: on = the Link gradient, off = `line`.
    if on {
        b.push_hgradient(x, y, w, h, h * 0.5, GRAD_LINK.0, GRAD_LINK.1, false);
    } else {
        b.push_round_rect(x, y, w, h, h * 0.5, LINE);
    }
    let k = h - (4.0 * scale).round().max(2.0);
    let kx = if on { x + w - k - (2.0 * scale).round() } else { x + (2.0 * scale).round() };
    b.push_round_rect(kx, y + ((h - k) * 0.5).round(), k, k, k * 0.5, if on { TEXT } else { Rgba::new(220, 224, 232, 255) });
    w
}

/// Four rising signal bars lit up to `lit` in `color`; returns their width.
#[allow(clippy::too_many_arguments)]
pub(crate) fn signal_bars(b: &mut QuadBuilder<'_>, x: f32, bottom: f32, full_h: f32, lit: u8, color: Rgba, scale: f32) -> f32 {
    let bar_w = (3.0 * scale).round().max(2.0);
    let gap = (2.0 * scale).round().max(1.0);
    for i in 0..4u8 {
        let bh = (full_h * f32::from(i + 1) / 4.0).round().max(2.0);
        b.push_round_rect(x + f32::from(i) * (bar_w + gap), bottom - bh, bar_w, bh, bar_w * 0.5, if i < lit { color } else { BAR_OFF });
    }
    4.0 * bar_w + 3.0 * gap
}
