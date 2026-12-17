// SPDX-License-Identifier: GPL-3.0-or-later
//! Minimal floating player nameplates for GotTwoApples MP.
//!
//! Renders each visible remote player's name (white, friends green) with the
//! shader's built-in 1 px dark drop-shadow above their head, and a thin health
//! bar under it when the player's health is known (PvP sessions).
//!
//! Communication from the game thread (`MainTick`) to the D3D12 `Present`
//! thread uses a small fixed-cap buffer protected by an atomic count +
//! `try_lock` reader so `Present` never blocks and does zero work when no
//! nameplates are visible.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, Weak};
use std::time::Instant;

use crate::font::FontAtlas;
use crate::layout::{QuadBuilder, resolution_scale};
use crate::quad::{QuadInstance, Rgba};

/// Maximum number of player nameplates stored and drawn per frame.
pub const MAX_NAMEPLATES: usize = 32;

/// Maximum UTF-8 characters shown in a single floating nameplate.
pub const MAX_NAMEPLATE_LABEL_CHARS: usize = 24;

/// Maximum glyph quads dedicated to world nameplates so HUD and menu always
/// retain ample headroom within `MAX_QUADS` (2048).
pub const MAX_NAMEPLATE_QUADS: usize = 160;

/// Milliseconds without a `MainTick` publish before cached nameplates auto-hide
/// (e.g. while the game is paused or showing the pause map).
pub const NAMEPLATE_STALE_MS: u64 = 250;

/// Small plain white text color for floating nameplates.
pub const COLOR_NAMEPLATE: Rgba = Rgba::new(255, 255, 255, 240);

/// Base logical font size at 1080p for floating nameplates.
pub const NAMEPLATE_FONT_BASE_PX: f32 = 13.0;

/// One projected remote player nameplate published from `MainTick`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NameplateEntry {
    /// Sanitized, truncated player name.
    pub label: String,
    /// Horizontal normalized coordinate multiplied by viewport aspect (`ndc_x * aspect`).
    pub x_by_aspect: f32,
    /// Vertical NDC coordinate in `[-1.0, 1.0]` (`+1` = top, `-1` = bottom).
    pub ndc_y: f32,
    /// 3D distance from camera in meters (used for closest-first priority).
    pub dist_m: f32,
    /// Health `0..=100` for the bar under the name (`None` = no bar).
    pub health_pct: Option<u8>,
    /// Friend: pink accent and star on a card (green name on a plain label).
    pub friend: bool,
    /// Armour `0..=100` for a second bar (`None` or 0 = no bar, 0.20.0).
    pub armor_pct: Option<u8>,
    /// The player's Player ID, shown before the name on a card (0 = no ID chip).
    pub player_id: u32,
    /// Our map waypoint: drawn as a pin with its distance (0.20.0).
    pub waypoint: bool,
    /// A player (drawn as a card even before their Player ID is known).
    pub player: bool,
    /// Team Deathmatch team-mate: cyan accent.
    pub mate: bool,
    /// Icon-atlas key of the player's round picture, drawn left of the name.
    pub avatar_key: Option<u32>,
}

/// Armour bar ends (the Link gradient).
const BAR_ARMOR: (Rgba, Rgba) = (crate::theme::alpha(crate::theme::VL_OCEAN, 240), crate::theme::alpha(crate::theme::VL_CYAN, 245));

/// How strongly a plate is drawn at `dist_m`: full up close, down to 55% at the far limit.
fn distance_alpha(dist_m: f32) -> u8 {
    let k = ((dist_m - 40.0) / 110.0).clamp(0.0, 1.0);
    (255.0 * (1.0 - 0.45 * k)).round() as u8
}

/// `c` moved `k` of the way to white.
fn lighten(c: Rgba, k: f32) -> Rgba {
    let m = |v: u8| (f32::from(v) + (255.0 - f32::from(v)) * k).round() as u8;
    Rgba::new(m(c.r), m(c.g), m(c.b), c.a)
}

/// Width of icon `key` drawn `h` px tall (0 without the icons file).
fn icon_w(h: f32, key: u8) -> f32 {
    crate::icons::icon_atlas().filter(|at| at.uv(u32::from(key)).is_some()).map_or(0.0, |at| (h * at.aspect(u32::from(key))).round())
}

/// Most quads one card can take besides its text.
const CARD_FIXED_QUADS: usize = 30;

/// One stat: the game's icon, a slim slanted bar (dark track, gradient fill) and its value.
/// Returns the width used.
#[allow(clippy::too_many_arguments)]
fn stat(b: &mut QuadBuilder<'_>, x: f32, y: f32, h: f32, bar_w: f32, pct: u8, icon: u8, fill: (Rgba, Rgba), num_col: Rgba, px: f32, a: u8, scale: f32) -> f32 {
    use crate::theme::fade;
    let s = |v: f32| (v * scale).round();
    let ih = s(11.0);
    let mut cx = x;
    let iw = b.push_icon_tinted(cx, (y + (h - ih) * 0.5).round(), ih, u32::from(icon), fade(fill.1, a));
    if iw > 0.0 {
        cx += iw + s(3.0);
    }
    let bh = s(5.0).max(3.0);
    let by = (y + (h - bh) * 0.5).round();
    b.push_skewed(cx, by, bar_w, bh, bh * 0.5, fade(Rgba::new(10, 9, 16, 190), a));
    let fw = (bar_w * f32::from(pct.min(100)) / 100.0).round();
    if fw > 0.0 {
        b.push_hgradient(cx, by, fw.max(bh), bh, bh * 0.5, fade(fill.0, a), fade(fill.1, a), true);
    }
    cx += bar_w + s(4.0);
    let v = pct.min(100).to_string();
    let ext = b.atlas().measure_text(px, &v);
    b.push_text(cx, (y + (h - ext.height) * 0.5).round(), px, &v, fade(num_col, a), true);
    cx + ext.width - x
}

/// Width of [`stat`] for `pct`.
fn stat_w(b: &QuadBuilder<'_>, bar_w: f32, pct: u8, icon: u8, px: f32, scale: f32) -> f32 {
    let s = |v: f32| (v * scale).round();
    let iw = icon_w(s(11.0), icon);
    (if iw > 0.0 { iw + s(3.0) } else { 0.0 }) + bar_w + s(4.0) + b.atlas().measure_text(px, &pct.min(100).to_string()).width
}

/// A player's card over their head, with no box behind it, only a soft shadow so it reads over
/// a bright sky and at night. Row 1: picture, Player ID chip (pink for a friend, cyan for a
/// team-mate), bold name, friend star. Row 2: health and armour bars with their values.
/// It all fades with distance.
fn draw_player_card(b: &mut QuadBuilder<'_>, e: &NameplateEntry, ax: f32, ay: f32, font_px: f32, scale: f32) {
    // Names are drawn as written, never translated.
    let _raw = crate::i18n::raw();
    use crate::icons::ui;
    use crate::theme::{self as t, fade};
    let a = distance_alpha(e.dist_m);
    let atlas = b.atlas();
    let s = |v: f32| (v * scale).round();
    let gap = s(5.0);
    let accent = if e.friend { Some((t::VL_PINK, t::ON_WARM)) } else if e.mate { Some((t::VL_CYAN, t::ON_COOL)) } else { None };

    // Row 1 sizes.
    let name_px = (font_px * 1.08).round();
    let name = atlas.measure_text(name_px, &e.label);
    let row1_h = name.height.round();
    let pic = e.avatar_key.map(|_| (row1_h + s(4.0)).round());
    let id_px = (font_px * 0.72).round();
    let num = (e.player_id != 0).then(|| e.player_id.to_string());
    let chip_h = (row1_h * 0.86).round();
    let chip_pad = s(6.0);
    let id_tag_w = atlas.measure_text(id_px, "ID").width;
    let chip_w = num.as_ref().map(|n| (chip_pad * 2.0 + id_tag_w + s(3.0) + atlas.measure_text(id_px, n).width).round());
    // No chip: friends and mates still get a slanted accent tab.
    let tab_w = if chip_w.is_none() && accent.is_some() { s(4.0).max(2.0) } else { 0.0 };
    let star = if e.friend { (row1_h * 0.8).round() } else { 0.0 };
    let row1_w = pic.map_or(0.0, |d| d + gap)
        + chip_w.map_or(0.0, |w| w + gap)
        + if tab_w > 0.0 { tab_w + gap } else { 0.0 }
        + name.width
        + if star > 0.0 { s(3.0) + star } else { 0.0 };

    // Row 2 sizes.
    let num_px = (font_px * 0.78).round();
    let hp = e.health_pct.map(|p| p.min(100));
    let ar = e.armor_pct.filter(|&p| p > 0).map(|p| p.min(100));
    let (hp_bar, ar_bar, stat_gap) = (s(56.0), s(30.0), s(9.0));
    let hp_w = hp.map_or(0.0, |p| stat_w(b, hp_bar, p, ui::HEART, num_px, scale));
    let ar_w = ar.map_or(0.0, |p| stat_w(b, ar_bar, p, ui::SHIELD, num_px, scale));
    let row2_w = hp_w + ar_w + if hp_w > 0.0 && ar_w > 0.0 { stat_gap } else { 0.0 };
    let row2_h = if row2_w > 0.0 { atlas.measure_text(num_px, "0").height.round().max(s(11.0)) } else { 0.0 };
    let row_gap = if row2_w > 0.0 { s(4.0) } else { 0.0 };

    let h = row1_h + row_gap + row2_h;
    let top = (ay - h).round();
    let card_w = row1_w.max(row2_w);

    // Soft shadow under the whole card.
    let pad = s(7.0);
    b.push_shadow((ax - card_w * 0.5 - pad).round(), top - s(3.0), (card_w + pad * 2.0).round(), h + s(6.0), s(14.0), s(14.0), 0.0, fade(Rgba::new(0, 0, 0, 92), a));

    // Row 1.
    let mut cx = (ax - row1_w * 0.5).round();
    if let (Some(d), Some(key)) = (pic, e.avatar_key) {
        let py = (top + (row1_h - d) * 0.5).round();
        b.push_round_rect(cx, py, d, d, d * 0.5, fade(t::alpha(t::SURFACE_TOKEN, 230), a));
        // A player's picture is already cut round; any other icon is square, so it sits well inside the circle.
        let is_picture = (crate::icons::AVATAR_KEY..crate::icons::AVATAR_KEY + crate::icons::AVATAR_CELLS).contains(&key);
        let inset = if is_picture { scale.max(1.0).round() } else { (d * 0.22).round() };
        b.push_icon_tinted(cx + inset, py + inset, d - inset * 2.0, key, fade(t::TEXT, a));
        let ring = accent.map_or(Rgba::new(255, 255, 255, 150), |(c, _)| c);
        b.push_outline(cx, py, d, d, d * 0.5, (1.5 * scale).max(1.0), fade(ring, a));
        cx += d + gap;
    }
    if let (Some(w), Some(n)) = (chip_w, num.as_deref()) {
        let cy = (top + (row1_h - chip_h) * 0.5).round();
        let (fill, tag, txt) = match accent {
            Some((c, on)) => (c, t::alpha(on, 190), on),
            None => (t::alpha(t::SURFACE_TOKEN, 215), t::TEXT_MUTED, t::TEXT),
        };
        b.push_skewed(cx, cy, w, chip_h, s(4.0), fade(fill, a));
        let ty = (cy + (chip_h - atlas.measure_text(id_px, n).height) * 0.5).round();
        b.push_text_slanted(cx + chip_pad, ty, id_px, "ID", fade(tag, a));
        b.push_text_slanted(cx + chip_pad + id_tag_w + s(3.0), ty, id_px, n, fade(txt, a));
        cx += w + gap;
    }
    if let (true, Some((c, _))) = (tab_w > 0.0, accent) {
        b.push_skewed(cx, top + s(2.0), tab_w, row1_h - s(4.0), tab_w * 0.5, fade(c, a));
        cx += tab_w + gap;
    }
    b.push_text(cx, top, name_px, &e.label, fade(COLOR_NAMEPLATE, a), true);
    if star > 0.0 {
        b.push_icon_tinted((cx + name.width + s(3.0)).round(), (top + (row1_h - star) * 0.5).round(), star, u32::from(ui::STAR), fade(t::VL_PINK, a));
    }

    // Row 2: health then armour, centred under the name.
    let y2 = top + row1_h + row_gap;
    let mut x2 = (ax - row2_w * 0.5).round();
    if let Some(p) = hp {
        let c = health_bar_color(p);
        // Low health: number in red too.
        let num_col = if p <= 25 { lighten(t::DANGER, 0.15) } else { t::TEXT };
        x2 += stat(b, x2, y2, row2_h, hp_bar, p, ui::HEART, (c, lighten(c, 0.3)), num_col, num_px, a, scale) + stat_gap;
    }
    if let Some(p) = ar {
        stat(b, x2, y2, row2_h, ar_bar, p, ui::SHIELD, BAR_ARMOR, t::TEXT, num_px, a, scale);
    }
}

/// The waypoint: the game's own map pin in rose over the spot, the distance on a glass pill
/// above it. Without the icons file a drawn pin stands in.
fn draw_waypoint_pin(b: &mut QuadBuilder<'_>, e: &NameplateEntry, ax: f32, ay: f32, font_px: f32, scale: f32) {
    // Names are drawn as written, never translated.
    let _raw = crate::i18n::raw();
    // 0.20.0 (after the test): the game's pin in a calm gold, the distance as plain text with a
    // shadow above it, no card: like the money, it sits on the world instead of covering it.
    let s = |v: f32| (v * scale).round();
    let ih = s(28.0);
    let top = ay - ih;
    let iw = crate::icons::icon_atlas().map_or(0.0, |at| (ih * at.aspect(u32::from(crate::icons::ui::PIN))).round());
    let drawn = iw > 0.0 && b.push_icon_tinted((ax - iw * 0.5).round(), top, ih, u32::from(crate::icons::ui::PIN), WAYPOINT) > 0.0;
    if !drawn {
        let r = s(8.0);
        let cy = top + r;
        let rows = (r * 1.2).round().max(4.0) as i32;
        for i in 0..rows {
            let w = (r * 1.3 * (1.0 - i as f32 / rows as f32)).max(1.0);
            b.push_rect((ax - w * 0.5).round(), cy + r * 0.6 + i as f32, w.round(), 1.0, WAYPOINT);
        }
        b.push_round_rect(ax - r, cy - r, r * 2.0, r * 2.0, r, WAYPOINT);
        let dot = (r * 0.45).round().max(2.0);
        b.push_round_rect(ax - dot, cy - dot, dot * 2.0, dot * 2.0, dot, Rgba::new(20, 16, 8, 230));
    }
    let px = (font_px * 0.95).round();
    let ext = b.atlas().measure_text(px, &e.label);
    b.push_text((ax - ext.width * 0.5).round(), (top - s(4.0) - ext.height).round(), px, &e.label, COLOR_NAMEPLATE, true);
}

/// The waypoint pin's colour: a calm gold, apart from the rose of the menus.
const WAYPOINT: Rgba = crate::theme::alpha(crate::theme::WARNING, 245);

/// Friend name color (matches the menu's signal green).
pub const COLOR_NAMEPLATE_FRIEND: Rgba = crate::theme::alpha(crate::theme::SUCCESS, 245);
const BAR_BG: Rgba = Rgba::new(8, 10, 14, 170);
const BAR_GREEN: Rgba = crate::theme::alpha(crate::theme::SUCCESS, 240);
const BAR_AMBER: Rgba = crate::theme::alpha(crate::theme::WARNING, 240);
const BAR_RED: Rgba = crate::theme::alpha(crate::theme::DANGER, 240);

/// Fill color of a health bar at `pct`.
pub fn health_bar_color(pct: u8) -> Rgba {
    match pct {
        51..=u8::MAX => BAR_GREEN,
        26..=50 => BAR_AMBER,
        _ => BAR_RED,
    }
}

/// Sanitizes and truncates a player name for a floating nameplate.
///
/// Strips control characters and NUL bytes, trims surrounding whitespace,
/// limits to [`MAX_NAMEPLATE_LABEL_CHARS`] Unicode scalar values (appending
/// `"..."` when truncated), and returns an empty string if nothing printable
/// remains.
pub fn truncate_nameplate_label(raw: &str) -> String {
    truncate_nameplate_label_to(raw, MAX_NAMEPLATE_LABEL_CHARS)
}

/// Same as [`truncate_nameplate_label`] with an explicit character cap.
pub fn truncate_nameplate_label_to(raw: &str, max_chars: usize) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|&c| c != '\0' && !c.is_control())
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() || max_chars == 0 {
        return String::new();
    }
    let count = trimmed.chars().count();
    if count <= max_chars {
        return trimmed.to_owned();
    }
    if max_chars <= 3 {
        return trimmed.chars().take(max_chars).collect();
    }
    let mut out: String = trimmed.chars().take(max_chars - 3).collect();
    let trimmed_len = out.trim_end().len();
    out.truncate(trimmed_len);
    out.push_str("...");
    out
}

/// Emits plain shadowed white text quads for `entries` onto a `viewport_w × viewport_h` canvas.
///
/// Pure and deterministic (no D3D/OS/global state). Entries outside the screen
/// frustum (`|ndc_x| > 1.0` or `|ndc_y| > 1.0`) or with empty labels are skipped.
pub fn build_nameplate_quads(
    entries: &[NameplateEntry],
    atlas: &FontAtlas,
    viewport_w: u32,
    viewport_h: u32,
    max_quads: usize,
) -> Vec<QuadInstance> {
    // Names are drawn as written, never translated.
    let _raw = crate::i18n::raw();
    if entries.is_empty() || viewport_w == 0 || viewport_h == 0 || max_quads == 0 {
        return Vec::new();
    }

    let vw = viewport_w as f32;
    let vh = viewport_h as f32;
    let aspect = vw / vh;
    if !aspect.is_finite() || aspect <= 0.1 {
        return Vec::new();
    }

    let scale = resolution_scale(viewport_h);
    let font_px = (NAMEPLATE_FONT_BASE_PX * scale).round();
    let cap = max_quads.min(crate::quad::MAX_QUADS);
    let mut builder = QuadBuilder::with_limit(atlas, cap);

    for entry in entries.iter().take(MAX_NAMEPLATES) {
        if builder.len() >= cap {
            break;
        }
        if entry.label.is_empty()
            || !entry.x_by_aspect.is_finite()
            || !entry.ndc_y.is_finite()
            || entry.ndc_y.abs() > 1.0
        {
            continue;
        }
        let ndc_x = entry.x_by_aspect / aspect;
        if !ndc_x.is_finite() || ndc_x.abs() > 1.0 {
            continue;
        }

        let anchor_x = (ndc_x * 0.5 + 0.5) * vw;
        let anchor_y = (0.5 - entry.ndc_y * 0.5) * vh;
        let ext = atlas.measure_text(font_px, &entry.label);
        if ext.width <= 0.0 || ext.height <= 0.0 {
            continue;
        }

        let tx = (anchor_x - ext.width * 0.5).round();
        let ty = (anchor_y - ext.height).round();
        // Skip if text falls completely outside the viewport.
        if tx + ext.width <= 0.0 || tx >= vw || ty + ext.height <= 0.0 || ty >= vh {
            continue;
        }

        if entry.waypoint {
            draw_waypoint_pin(&mut builder, entry, anchor_x, anchor_y, font_px, scale);
            continue;
        }
        if entry.player || entry.player_id != 0 {
            // Skip a card that would not fit whole; a farther, shorter one still may.
            if cap - builder.len() < entry.label.chars().count() + CARD_FIXED_QUADS {
                continue;
            }
            draw_player_card(&mut builder, entry, anchor_x, anchor_y, font_px, scale);
            continue;
        }
        let color = if entry.friend { COLOR_NAMEPLATE_FRIEND } else { COLOR_NAMEPLATE };
        if let Some(pct) = entry.health_pct {
            let bw = (46.0 * scale).round().max(ext.width.min(80.0 * scale)).round();
            let bh = (4.0 * scale).round().max(2.0);
            let bx = (anchor_x - bw * 0.5).round();
            // Name sits above the bar so the bar stays at the head anchor.
            let by = (anchor_y - bh).round();
            let ty = (by - ext.height - (2.0 * scale).round()).round();
            // 0.15.0: a rounded track with a rounded fill.
            builder.push_round_rect(bx - 1.0, by - 1.0, bw + 2.0, bh + 2.0, (bh + 2.0) * 0.5, BAR_BG);
            let fill = (bw * f32::from(pct.min(100)) / 100.0).round();
            if fill > 0.0 {
                builder.push_round_rect(bx, by, fill.max(bh), bh, bh * 0.5, health_bar_color(pct));
            }
            builder.push_text(tx, ty, font_px, &entry.label, color, true);
        } else {
            builder.push_text(tx, ty, font_px, &entry.label, color, true);
        }
    }

    builder.finish()
}

// ---------------------------------------------------------------------------
// Process-wide non-blocking MainTick -> Present nameplate channel
// ---------------------------------------------------------------------------

pub(crate) struct RendererWake {
    pub wants_draw: AtomicBool,
    pub has_ui_quads: AtomicBool,
}

struct NameplateSlot {
    entries: Vec<NameplateEntry>,
    generation: u64,
}

static EPOCH: LazyLock<Instant> = LazyLock::new(Instant::now);
static NAMEPLATE_COUNT: AtomicU32 = AtomicU32::new(0);
static LAST_PUBLISH_MS: AtomicU64 = AtomicU64::new(0);
static LAST_VIEWPORT_W: AtomicU32 = AtomicU32::new(1920);
static LAST_VIEWPORT_H: AtomicU32 = AtomicU32::new(1080);

static NAMEPLATE_SLOT: LazyLock<Mutex<NameplateSlot>> = LazyLock::new(|| {
    Mutex::new(NameplateSlot {
        entries: Vec::with_capacity(MAX_NAMEPLATES),
        generation: 0,
    })
});

static WAKE_LIST: LazyLock<Mutex<Vec<Weak<RendererWake>>>> = LazyLock::new(|| Mutex::new(Vec::new()));

#[inline]
fn monotonic_ms() -> u64 {
    EPOCH.elapsed().as_millis().min(u128::from(u64::MAX)) as u64
}

pub(crate) fn register_renderer_wake(wake: &Arc<RendererWake>) {
    if let Ok(mut list) = WAKE_LIST.lock() {
        list.retain(|w| w.strong_count() > 0);
        list.push(Arc::downgrade(wake));
    }
}

fn notify_renderers(has_nameplates: bool) {
    if let Ok(mut list) = WAKE_LIST.try_lock() {
        list.retain(|w| {
            let Some(target) = w.upgrade() else {
                return false;
            };
            let draw = has_nameplates || target.has_ui_quads.load(Ordering::Acquire);
            target.wants_draw.store(draw, Ordering::Release);
            true
        });
    }
}

/// Records the swapchain's latest `(width, height)` from `OverlayRenderer::record`
/// so `MainTick` can perform aspect-accurate horizontal culling.
#[inline]
pub(crate) fn record_viewport_size(width: u32, height: u32) {
    if width > 0 && height > 0 {
        LAST_VIEWPORT_W.store(width, Ordering::Relaxed);
        LAST_VIEWPORT_H.store(height, Ordering::Relaxed);
    }
}

/// Returns the most recently observed swapchain `(width, height)` (defaults to `1920×1080`).
#[inline]
pub fn last_viewport_size() -> (u32, u32) {
    (
        LAST_VIEWPORT_W.load(Ordering::Relaxed).max(1),
        LAST_VIEWPORT_H.load(Ordering::Relaxed).max(1),
    )
}

/// Lock-free count of currently published nameplates (`0` when idle / no peers).
#[inline]
pub fn active_nameplate_count() -> u32 {
    NAMEPLATE_COUNT.load(Ordering::Acquire)
}

/// Publishes the current frame's visible nameplates from the game thread (`MainTick`).
///
/// Bounded to [`MAX_NAMEPLATES`]. Updates `OverlayRenderer::wants_draw` so idle
/// frames stay strictly 0.000 ms while visible nameplates render immediately.
pub fn publish_nameplates(entries: &[NameplateEntry]) {
    let clamped_len = entries.len().min(MAX_NAMEPLATES);
    if clamped_len == 0 {
        clear_nameplates();
        return;
    }

    let now_ms = monotonic_ms();
    {
        let mut slot = NAMEPLATE_SLOT
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        slot.entries.clear();
        slot.entries.extend_from_slice(&entries[..clamped_len]);
        slot.generation = slot.generation.wrapping_add(1).max(1);
    }
    LAST_PUBLISH_MS.store(now_ms, Ordering::Release);
    NAMEPLATE_COUNT.store(clamped_len as u32, Ordering::Release);
    notify_renderers(true);
}

/// Clears all published nameplates (call on session end, disable, or when no peers are visible).
pub fn clear_nameplates() {
    let prev = NAMEPLATE_COUNT.swap(0, Ordering::AcqRel);
    if prev != 0 {
        let mut slot = NAMEPLATE_SLOT
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        slot.entries.clear();
        slot.generation = slot.generation.wrapping_add(1).max(1);
    }
    notify_renderers(false);
}

/// Non-blocking snapshot read for the D3D12 `Present` thread.
///
/// - Fast path: if `active_nameplate_count() == 0`, clears `out` and returns `Some(0)` with zero locks.
/// - Auto-hides stale snapshots older than [`NAMEPLATE_STALE_MS`] (e.g. pause menu open).
/// - Uses `try_lock()` so `Present` never blocks on the game thread; returns `None` if contended.
pub(crate) fn try_read_nameplates_into(out: &mut Vec<NameplateEntry>) -> Option<u64> {
    if NAMEPLATE_COUNT.load(Ordering::Acquire) == 0 {
        out.clear();
        return Some(0);
    }
    let last_ms = LAST_PUBLISH_MS.load(Ordering::Acquire);
    let now_ms = monotonic_ms();
    if now_ms.saturating_sub(last_ms) > NAMEPLATE_STALE_MS {
        out.clear();
        return Some(0);
    }
    let slot = NAMEPLATE_SLOT.try_lock().ok()?;
    out.clear();
    out.extend_from_slice(&slot.entries);
    Some(slot.generation)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncate_nameplate_label_handles_whitespace_control_chars_and_unicode() {
        assert_eq!(truncate_nameplate_label("  Tide \n\0 "), "Tide");
        assert_eq!(truncate_nameplate_label("   \t\r\n\0 "), "");
        assert_eq!(truncate_nameplate_label("Short"), "Short");

        let long = "PlayerWithAnExtremelyLongDisplayNameForTesting";
        let truncated = truncate_nameplate_label(long);
        assert!(truncated.ends_with("..."), "got {truncated:?}");
        assert!(truncated.chars().count() <= MAX_NAMEPLATE_LABEL_CHARS);

        let unicode = "Élodie·Ángel·José·María·François";
        let u_trunc = truncate_nameplate_label_to(unicode, 12);
        assert!(u_trunc.ends_with("..."), "got {u_trunc:?}");
        assert!(u_trunc.chars().count() <= 12);

        assert_eq!(truncate_nameplate_label_to("Abcdef", 3), "Abc");
        assert_eq!(truncate_nameplate_label_to("Abcdef", 0), "");
    }

    #[test]
    fn build_nameplate_quads_emits_only_shadowed_white_text_and_culls_offscreen() {
        let atlas = FontAtlas::builtin();
        let entries = vec![
            NameplateEntry {
                label: "Lucia".into(),
                x_by_aspect: 0.0,
                ndc_y: 0.0,
                dist_m: 12.0,
                health_pct: None,
                friend: false, ..Default::default()
            },
            // Off-screen right (aspect 16/9 = 1.777, x_by_aspect 3.0 -> ndc_x > 1.0).
            NameplateEntry {
                label: "OffscreenRight".into(),
                x_by_aspect: 3.0,
                ndc_y: 0.0,
                dist_m: 15.0,
                health_pct: None,
                friend: false, ..Default::default()
            },
            // Off-screen top (ndc_y > 1.0).
            NameplateEntry {
                label: "OffscreenTop".into(),
                x_by_aspect: 0.0,
                ndc_y: 1.2,
                dist_m: 20.0,
                health_pct: None,
                friend: false, ..Default::default()
            },
        ];

        let quads = build_nameplate_quads(&entries, &atlas, 1920, 1080, MAX_NAMEPLATE_QUADS);
        // "Lucia" has 5 visible characters; zero boxes, pills, icons, or background rects!
        assert_eq!(quads.len(), 5, "expected exactly 5 text quads for 'Lucia'");
        assert!(
            quads.iter().all(QuadInstance::is_shadowed_text),
            "nameplates must emit ONLY shadowed text quads (no boxes/pills)"
        );
        assert!(
            quads.iter().all(|q| q.rgba == COLOR_NAMEPLATE.to_u32()),
            "nameplates must be plain white text"
        );

        // Centered horizontally around 960 px and placed above vertical center 540 px.
        let min_x = quads.iter().map(|q| q.pos_px[0]).fold(f32::INFINITY, f32::min);
        let max_x = quads
            .iter()
            .map(|q| q.pos_px[0] + q.size_px[0])
            .fold(f32::NEG_INFINITY, f32::max);
        let mid_x = (min_x + max_x) * 0.5;
        assert!((mid_x - 960.0).abs() <= 4.0, "expected centered x~960, got {mid_x}");
        assert!(
            quads.iter().all(|q| q.pos_px[1] < 540.0),
            "nameplate must sit above the head anchor y=540"
        );
    }

    #[test]
    fn health_bar_draws_background_and_colored_fill() {
        let atlas = FontAtlas::builtin();
        let e = |pct: Option<u8>| NameplateEntry {
            label: "Ali".into(),
            x_by_aspect: 0.0,
            ndc_y: 0.0,
            dist_m: 5.0,
            health_pct: pct,
            friend: false, ..Default::default()
        };
        let plain = build_nameplate_quads(&[e(None)], &atlas, 1920, 1080, 160).len();
        let full = build_nameplate_quads(&[e(Some(80))], &atlas, 1920, 1080, 160);
        assert_eq!(full.len(), plain + 2, "background + fill");
        let empty = build_nameplate_quads(&[e(Some(0))], &atlas, 1920, 1080, 160).len();
        assert_eq!(empty, plain + 1, "no fill at 0%");
        assert_eq!(health_bar_color(80), BAR_GREEN);
        assert_eq!(health_bar_color(40), BAR_AMBER);
        assert_eq!(health_bar_color(10), BAR_RED);
    }

    /// Cards with every part: picture, a 10-digit ID, a long name, star, both bars.
    fn full_card(i: usize) -> NameplateEntry {
        NameplateEntry {
            label: truncate_nameplate_label("PlayerWithAnExtremelyLongDisplayName"),
            x_by_aspect: -1.5 + (i % 8) as f32 * 0.4,
            ndc_y: -0.6 + (i / 8) as f32 * 0.4,
            dist_m: 5.0 + i as f32,
            health_pct: Some(100),
            friend: true,
            armor_pct: Some(100),
            player_id: u32::MAX,
            player: true,
            avatar_key: Some(u32::from(crate::icons::ui::PERSON)),
            ..Default::default()
        }
    }

    #[test]
    fn full_card_fits_its_estimate_and_a_full_set_stays_in_budget() {
        let atlas = FontAtlas::builtin();
        let one = build_nameplate_quads(&[full_card(0)], &atlas, 1920, 1080, MAX_NAMEPLATE_QUADS);
        assert!(!one.is_empty());
        assert!(one.len() <= full_card(0).label.chars().count() + CARD_FIXED_QUADS, "{} quads", one.len());
        let all: Vec<_> = (0..MAX_NAMEPLATES).map(full_card).collect();
        for h in [720, 1080, 2160] {
            let q = build_nameplate_quads(&all, &atlas, h * 16 / 9, h, MAX_NAMEPLATE_QUADS);
            assert!(q.len() <= MAX_NAMEPLATE_QUADS);
        }
        // Id 0 still draws a card for a player (no chip), not the plain label.
        let mut e = full_card(0);
        e.player_id = 0;
        let q = build_nameplate_quads(&[e], &atlas, 1920, 1080, MAX_NAMEPLATE_QUADS);
        assert!(q.iter().any(|q| !q.is_shadowed_text()), "card shapes expected");
    }

    /// Renders sample cards over the night scene and a bright sky:
    /// `cargo test -p vicelink-mp-ui --lib render_nameplate_previews -- --ignored`.
    #[test]
    #[ignore]
    fn render_nameplate_previews() {
        use crate::icons::IconAtlas;
        use crate::preview::Canvas;
        let dir = std::path::PathBuf::from(std::env::var("VICELINK_PREVIEW_DIR").unwrap_or_else(|_| "target/previews/nameplates".into()));
        std::fs::create_dir_all(&dir).expect("preview dir");
        let icons = std::env::var("VICELINK_PREVIEW_ICONS").ok().and_then(|p| std::fs::read(p).ok()).and_then(|b| IconAtlas::parse(&b));
        crate::icons::set_icon_atlas(IconAtlas::with_banner(icons));
        let icon_atlas = crate::icons::icon_atlas();
        let atlas = FontAtlas::default_for_platform();
        let p = |label: &str, x: f32, y: f32, d: f32| NameplateEntry { label: label.into(), x_by_aspect: x, ndc_y: y, dist_m: d, player: true, ..Default::default() };
        let plates = vec![
            NameplateEntry { health_pct: Some(82), armor_pct: Some(60), friend: true, player_id: 1234, avatar_key: Some(u32::from(crate::icons::ui::PERSON)), ..p("Kai", -1.2, 0.35, 8.0) },
            NameplateEntry { health_pct: Some(18), player_id: 87, ..p("Remy", -0.2, 0.35, 12.0) },
            NameplateEntry { health_pct: Some(46), armor_pct: Some(100), mate: true, player_id: 5, ..p("Lumi", 0.8, 0.35, 15.0) },
            NameplateEntry { health_pct: Some(100), ..p("Nova", -1.2, -0.15, 20.0) },
            NameplateEntry { mate: true, ..p("Ivo", -0.2, -0.15, 22.0) },
            NameplateEntry { health_pct: Some(64), armor_pct: Some(25), player_id: 40213, ..p(&truncate_nameplate_label("Captain_Sunset_Drive_Roleplay"), 0.8, -0.15, 90.0) },
        ];
        let (w, h) = (1920u32, 1080u32);
        let quads = build_nameplate_quads(&plates, &atlas, w, h, MAX_NAMEPLATE_QUADS);
        println!("{} quads", quads.len());
        let mut night = Canvas::scene(w, h);
        night.draw(&quads, &atlas, icon_atlas.as_deref());
        std::fs::write(dir.join("cards-night.png"), night.png()).expect("write png");
        // A bright sky: one full-screen fill under the cards.
        let mut sky = Canvas::scene(w, h);
        let fill = QuadInstance::rect(0.0, 0.0, w as f32, h as f32, atlas.white_uv(), Rgba::new(204, 222, 242, 255));
        sky.draw(&[fill], &atlas, None);
        sky.draw(&quads, &atlas, icon_atlas.as_deref());
        std::fs::write(dir.join("cards-bright-sky.png"), sky.png()).expect("write png");
    }

    #[test]
    fn publish_and_clear_nameplates_updates_count_and_nonblocking_read() {
        clear_nameplates();
        assert_eq!(active_nameplate_count(), 0);

        let mut buf = Vec::new();
        assert_eq!(try_read_nameplates_into(&mut buf), Some(0));
        assert!(buf.is_empty());

        let sample = vec![NameplateEntry {
            label: "Jason".into(),
            x_by_aspect: 0.1,
            ndc_y: 0.2,
            dist_m: 8.5,
            health_pct: None,
                friend: false, ..Default::default()
        }];
        publish_nameplates(&sample);
        assert_eq!(active_nameplate_count(), 1);

        let generation = try_read_nameplates_into(&mut buf).expect("read should succeed");
        assert!(generation > 0);
        assert_eq!(buf, sample);

        clear_nameplates();
        assert_eq!(active_nameplate_count(), 0);
        assert_eq!(try_read_nameplates_into(&mut buf), Some(0));
        assert!(buf.is_empty());
    }
}
