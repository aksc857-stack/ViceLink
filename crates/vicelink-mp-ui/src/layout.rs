// SPDX-License-Identifier: GPL-3.0-or-later
//! Pure-Rust resolution-scaled layout pass turning [`UiState`] + [`FontAtlas`]
//! into GPU-ready [`QuadInstance`]s (no D3D or OS dependencies).

use crate::font::FontAtlas;
use crate::model::{
    ConfirmDialog, Menu, MenuAnchor, MenuItem, MenuItemKind, MenuPage, MenuPlacement,
    PillState, ServerEntry, StatusPill, TextInputField, UiState,
};
use crate::quad::{MAX_QUADS, QuadInstance, Rgba};
use crate::theme as t;

/// Plain axis-aligned screen rectangle in pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    #[inline]
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    #[inline]
    pub fn right(self) -> f32 {
        self.x + self.w
    }

    #[inline]
    pub fn bottom(self) -> f32 {
        self.y + self.h
    }
}

/// Output of [`build_layout`]: GPU quad list plus logical bounding boxes for inspection/tests.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LayoutOutput {
    pub quads: Vec<QuadInstance>,
    pub scale: f32,
    pub hud_top_left: Option<Rect>,
    pub hud_bottom_right: Option<Rect>,
    pub menu_panel: Option<Rect>,
    pub confirm_panel: Option<Rect>,
    /// Where each clickable thing was drawn (mouse, 0.20.0).
    pub hits: Vec<Hit>,
}

/// What a mouse click on a [`Hit`] means.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HitTarget {
    /// A menu item, by index in the current page.
    Item(usize),
    /// The news card (the wheel scrolls it).
    News,
    /// A confirm dialog button: `true` = Yes.
    Confirm(bool),
    /// One option of a choice drawn as segments (the browser's All / Favourites / ... chips).
    Option { item: usize, option: usize },
    /// The star on a server row (0.20.0): favourite or not.
    Star(usize),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hit {
    pub rect: Rect,
    pub target: HitTarget,
}

impl Rect {
    #[inline]
    pub fn contains(self, p: [f32; 2]) -> bool {
        p[0] >= self.x && p[0] < self.right() && p[1] >= self.y && p[1] < self.bottom()
    }
}

static LAST_HITS: std::sync::Mutex<(Vec<Hit>, (u32, u32))> = std::sync::Mutex::new((Vec::new(), (0, 0)));

/// The menu mouse pointer (0.20.0), kept outside [`crate::UiState`] so it moves on every game
/// frame: the Present path and the UI loop both feed it raw counts, the renderer draws it where it
/// is now. Before, it moved only on the UI loop (~8 ms) and rounded each step, so it stepped.
struct Pointer {
    at: Option<[f32; 2]>,
    moved: bool,
}
static POINTER: std::sync::Mutex<Pointer> = std::sync::Mutex::new(Pointer { at: None, moved: false });

/// One pointer step: about one pixel per raw count at 1080p, more on bigger screens. The fraction
/// is kept, so slow moves are neither lost nor doubled by rounding.
fn advance_pointer(at: [f32; 2], dx: i32, dy: i32, vw: u32, vh: u32) -> [f32; 2] {
    let k = vh.max(1) as f32 / 1080.0;
    let (mx, my) = (vw.max(1) as f32 - 1.0, vh.max(1) as f32 - 1.0);
    [(at[0] + dx as f32 * k).clamp(0.0, mx), (at[1] + dy as f32 * k).clamp(0.0, my)]
}

/// Present path: moves a shown pointer by the counts since the last call; a hidden one stays hidden.
pub fn pointer_nudge(dx: i32, dy: i32, vw: u32, vh: u32) {
    if (dx, dy) == (0, 0) {
        return;
    }
    let mut p = POINTER.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(at) = p.at {
        p.at = Some(advance_pointer(at, dx, dy, vw, vh));
        p.moved = true;
    }
}

/// UI loop: shows the pointer (first in the middle of the screen), moves it, and returns the pixel
/// it is on and whether it moved since the last call (here or on the Present path).
pub fn pointer_step(dx: i32, dy: i32, vw: u32, vh: u32) -> ([i32; 2], bool) {
    let mut p = POINTER.lock().unwrap_or_else(|e| e.into_inner());
    let start = p.at.unwrap_or([(vw / 2) as f32, (vh / 2) as f32]);
    let at = advance_pointer(start, dx, dy, vw, vh);
    let moved = std::mem::take(&mut p.moved) || (dx, dy) != (0, 0);
    p.at = Some(at);
    ([at[0] as i32, at[1] as i32], moved)
}

/// Hides the pointer (menu closed or being moved); it comes back in the middle.
pub fn pointer_hide() {
    let mut p = POINTER.lock().unwrap_or_else(|e| e.into_inner());
    (p.at, p.moved) = (None, false);
}

/// The pixel the pointer is on now, if shown.
pub fn live_pointer() -> Option<[i32; 2]> {
    POINTER.lock().unwrap_or_else(|e| e.into_inner()).at.map(|a| [a[0] as i32, a[1] as i32])
}

/// The pointer's quads at `(x, y)` for a `viewport_h` high screen, drawn on top of the menu.
pub fn pointer_quads(atlas: &FontAtlas, x: i32, y: i32, viewport_h: u32) -> Vec<QuadInstance> {
    let mut b = QuadBuilder::new(atlas);
    draw_pointer(&mut b, x as f32, y as f32, resolution_scale(viewport_h));
    b.finish()
}

/// The clickable places of the last drawn menu and the viewport they were drawn for.
pub fn last_hits() -> (Vec<Hit>, (u32, u32)) {
    LAST_HITS.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The topmost [`Hit`] under `p` (later draws are on top).
pub fn hit_at(hits: &[Hit], p: [f32; 2]) -> Option<HitTarget> {
    hits.iter().rev().find(|h| h.rect.contains(p)).map(|h| h.target)
}

// Plain status text (no status pill), the corner version badge and chat.
const COLOR_HUD_TOP_LEFT: Rgba = Rgba::new(235, 240, 245, 235);
const COLOR_HUD_BOTTOM_RIGHT: Rgba = Rgba::new(170, 178, 190, 160);
const COLOR_CHAT: Rgba = Rgba::new(245, 245, 245, 240);
/// Chat name colors (light enough to read on any scene); `PvP` lines are red.
const CHAT_NAME_COLORS: [Rgba; 8] = [
    Rgba::new(118, 196, 255, 245),
    Rgba::new(255, 196, 92, 245),
    Rgba::new(150, 232, 140, 245),
    Rgba::new(236, 140, 220, 245),
    Rgba::new(120, 226, 214, 245),
    Rgba::new(255, 156, 120, 245),
    Rgba::new(196, 170, 255, 245),
    Rgba::new(230, 226, 120, 245),
];

/// Same name, same color, on every screen (FNV-1a of the name).
pub fn chat_name_color(name: &str) -> Rgba {
    if name == "PvP" {
        return t::BAD;
    }
    let h = name.bytes().fold(0x811c_9dc5u32, |h, b| (h ^ u32::from(b)).wrapping_mul(0x0100_0193));
    CHAT_NAME_COLORS[(h % CHAT_NAME_COLORS.len() as u32) as usize]
}

/// Selected row / tile / button: a soft cyan tint (0.24.0, the design system).
pub(crate) const SEL_FILL: Rgba = t::SELECT_SOFT;

const MAX_REVAMP_BROWSER_ROWS: usize = 8;

/// Computes the resolution scale factor relative to 1080p (`1.0` at 1080p, `1.333` at 1440p, `2.0` at 4K).
#[inline]
pub fn resolution_scale(viewport_h: u32) -> f32 {
    if viewport_h == 0 {
        return 1.0;
    }
    (viewport_h as f32 / 1080.0).clamp(0.5, 4.0)
}

/// Resolves the screen-space `(x, y)` origin for a menu panel given its [`MenuPlacement`],
/// clamped strictly within safe viewport margins.
pub fn resolve_panel_origin(
    placement: MenuPlacement,
    panel_w: f32,
    panel_h: f32,
    vw: f32,
    vh: f32,
    scale: f32,
) -> (f32, f32) {
    let margin = (24.0 * scale).round();
    let top_margin = (56.0 * scale).round();
    let safe_margin = (12.0 * scale).round();

    let base_x = match placement.anchor {
        MenuAnchor::TopLeft | MenuAnchor::Left | MenuAnchor::BottomLeft => margin,
        MenuAnchor::TopCenter | MenuAnchor::Center | MenuAnchor::BottomCenter => {
            ((vw - panel_w) * 0.5).round()
        }
        MenuAnchor::TopRight | MenuAnchor::Right | MenuAnchor::BottomRight => {
            (vw - panel_w - margin).round()
        }
    };

    let base_y = match placement.anchor {
        MenuAnchor::TopLeft | MenuAnchor::TopCenter | MenuAnchor::TopRight => top_margin,
        MenuAnchor::Left | MenuAnchor::Center | MenuAnchor::Right => {
            ((vh - panel_h) * 0.5).round()
        }
        MenuAnchor::BottomLeft | MenuAnchor::BottomCenter | MenuAnchor::BottomRight => {
            (vh - panel_h - margin).round()
        }
    };

    let dx = (f32::from(placement.offset_x_pct) / 100.0) * vw;
    let dy = (f32::from(placement.offset_y_pct) / 100.0) * vh;

    let max_x = (vw - panel_w - safe_margin).max(safe_margin);
    let max_y = (vh - panel_h - safe_margin).max(safe_margin);

    let x = (base_x + dx).round().clamp(safe_margin, max_x);
    let y = (base_y + dy).round().clamp(safe_margin, max_y);
    (x, y)
}

/// Converts the current [`UiState`] into screen-space [`QuadInstance`]s for `(viewport_w, viewport_h)`.
///
/// Returns zero quads when nothing is visible (or viewport is zero-sized).
pub fn build_layout(
    state: &UiState,
    atlas: &FontAtlas,
    viewport_w: u32,
    viewport_h: u32,
) -> LayoutOutput {
    let mut out = LayoutOutput {
        quads: Vec::new(),
        scale: resolution_scale(viewport_h),
        hud_top_left: None,
        hud_bottom_right: None,
        menu_panel: None,
        confirm_panel: None,
        hits: Vec::new(),
    };

    if viewport_w == 0 || viewport_h == 0 || !state.is_visible() {
        return out;
    }

    let vw = viewport_w as f32;
    let vh = viewport_h as f32;
    let scale = out.scale;
    let mut builder = QuadBuilder::new(atlas);
    builder.view = [vw, vh];

    // 1. Top centre, stacked: the server-update banner (0.15.0), then the status pill and its
    // event line. A 1v1 score bar owns the top centre, so the pill steps aside while one is shown.
    let mut top = (10.0 * scale).round();
    if state.hud_visible {
        if let Some(n) = &state.hud.notice {
            top = draw_notice(&mut builder, n, vw, top, scale) + (8.0 * scale).round();
        }
        if let Some(st) = state.hud.status.as_ref().filter(|_| state.hud.duel.is_none()) {
            let (pill, bottom) = draw_status_pill(&mut builder, st, &state.hud, vw, top, scale);
            out.hud_top_left = Some(pill);
            top = bottom;
        } else if !state.hud.top_left.is_empty() && state.hud.duel.is_none() {
            let pill = draw_plain_status(&mut builder, &state.hud, vw, top, scale);
            out.hud_top_left = Some(pill);
            top = pill.bottom();
        }
        if !state.hud.bottom_right.is_empty() {
            let font_px = (12.0 * scale).round();
            let margin_x = (14.0 * scale).round();
            let margin_y = (8.0 * scale).round();
            let ext = atlas.measure_text(font_px, &state.hud.bottom_right);
            let x = (vw - ext.width - margin_x).floor().max(0.0);
            let y = (vh - ext.height - margin_y).floor().max(0.0);
            builder.push_text(x, y, font_px, &state.hud.bottom_right, COLOR_HUD_BOTTOM_RIGHT, true);
            out.hud_bottom_right = Some(Rect::new(x, y, ext.width, ext.height));
        }
    }

    // 1b. Death screen, notifications, scoreboard (0.5.0), under the menu.
    if state.hud_visible {
        crate::overlays::draw(&mut builder, &state.hud, vw, vh, scale, top);
    }

    // 2. MP menu.
    if state.menu.open {
        if let Some(page) = state.menu.current_page() {
            out.menu_panel = Some(layout_menu_page_revamp(&mut builder, &state.menu, page, vw, vh, scale));
        }
        if let Some(dlg) = &state.menu.confirm_dialog {
            out.confirm_panel = Some(layout_confirm_dialog_revamp(&mut builder, dlg, vw, vh, scale));
        }
    }

    // 3. Chat lines: beside the menu when space allows, otherwise on the opposite/safe side so
    //    right-anchored or centered menus never push chat off-screen.
    if state.hud_visible && !state.hud.chat.is_empty() {
        let font_px = (14.0 * scale).round();
        let line_h = (20.0 * scale).round();
        let gap = (16.0 * scale).round();
        let chat_min_w = (260.0 * scale).round();
        let chat_h = (state.hud.chat.len() as f32 * line_h).max(line_h);
        let (x, mut y) = match out.menu_panel {
            Some(p) => {
                let right_x = p.x + p.w + gap;
                if right_x + chat_min_w <= vw - gap {
                    (right_x, p.y.min((vh - chat_h - gap).max(gap)))
                } else if p.x - gap >= chat_min_w + gap {
                    (gap, (vh * 0.30).round().min((vh - chat_h - gap).max(gap)))
                } else if p.y >= chat_h + gap * 2.0 {
                    (gap, (p.y - chat_h - gap).max(gap))
                } else {
                    (gap, (p.bottom() + gap).min((vh - chat_h - gap).max(gap)))
                }
            }
            None => (gap, (vh * 0.30).round()),
        };
        let max_line_w = (vw - x - gap).max(80.0);
        // Chat is what players wrote: never translated.
        let _raw = crate::i18n::raw();
        for line in &state.hud.chat {
            let fitted = atlas.truncate_to_width(font_px, line, max_line_w);
            // "Name: message": the name gets its own stable color, the message stays white.
            match fitted.split_once(": ") {
                Some((name, msg)) if !name.is_empty() && name.chars().count() <= 32 => {
                    let head = format!("{name}:");
                    builder.push_text(x, y, font_px, &head, chat_name_color(name), true);
                    let space = atlas.measure_text(font_px, &format!("{head} ")).width;
                    builder.push_text_with_icons(x + space, y, font_px, msg, COLOR_CHAT);
                }
                _ => builder.push_text(x, y, font_px, &fitted, COLOR_CHAT, true),
            }
            y += line_h;
        }
    }

    // 4. The mouse pointer is drawn by the renderer each frame on top ([`pointer_quads`]).

    out.hits = std::mem::take(&mut builder.hits);
    *LAST_HITS.lock().unwrap_or_else(|e| e.into_inner()) = (out.hits.clone(), (viewport_w, viewport_h));
    out.quads = builder.finish();
    out
}

/// An arrow pointer: a dark outline under a white body, built from thin rows.
fn draw_pointer(b: &mut QuadBuilder<'_>, x: f32, y: f32, scale: f32) {
    let s = scale.max(0.75);
    let rows = 16;
    for i in 0..rows {
        let fi = i as f32;
        let w = (fi * 0.62 + 1.0).round();
        b.push_rect(x - s, y + fi * s - s * 0.5, (w + 2.0) * s, s * 1.6, Rgba::new(0, 0, 0, 200));
    }
    for i in 0..rows - 1 {
        let fi = i as f32;
        let w = (fi * 0.62).round().max(1.0);
        b.push_rect(x, y + fi * s, w * s, s, Rgba::new(255, 255, 255, 250));
    }
}

fn visible_tail_for_input(atlas: &FontAtlas, px: f32, value: &str, max_w: f32) -> String {
    if atlas.measure_text(px, value).width <= max_w {
        return value.to_string();
    }
    // Keep the trailing end visible while typing long links/addresses.
    let chars: Vec<char> = value.chars().collect();
    let mut start = chars.len();
    let mut acc = String::new();
    while start > 0 {
        let cand: String = chars[start - 1..].iter().collect();
        if atlas.measure_text(px, &cand).width > max_w {
            break;
        }
        acc = cand;
        start -= 1;
    }
    acc
}

/// Height of the Vice Link banner inside a panel `panel_w` wide (0 without the image).
fn banner_height(panel_w: f32, scale: f32) -> f32 {
    if crate::icons::icon_atlas().is_some_and(|a| a.uv(crate::icons::BANNER_KEY).is_some()) {
        let w = panel_w - 16.0 * scale;
        // The logo is drawn whole over the picture (0.24.0), so the header only needs room for it.
        if panel_w > 900.0 * scale { (w / 7.5).min(176.0 * scale).round() } else { (w / 4.4).min(150.0 * scale).round() }
    } else {
        0.0
    }
}

/// Draws a menu panel `w` wide holding `content_h` px under the banner, placed by the menu's
/// anchor. Returns the whole panel and the part under the banner.
#[allow(clippy::too_many_arguments)]
fn menu_frame(b: &mut QuadBuilder<'_>, menu: &Menu, w: f32, content_h: f32, vw: f32, vh: f32, scale: f32) -> (Rect, Rect) {
    let safe_margin = (24.0 * scale).round();
    let inset = (8.0 * scale).round();
    let bh = banner_height(w, scale);
    let top = if bh > 0.0 { inset + bh } else { 0.0 };
    let h = (top + content_h).min((vh - safe_margin).max(120.0));
    let (x, y) = resolve_panel_origin(menu.placement, w, h, vw, vh, scale);
    t::panel(b, x, y, w, h, t::R_PANEL, t::SURFACE, scale, 255);
    if bh > 0.0 {
        let page = menu.page_stack.last().map_or("root", String::as_str);
        draw_menu_header(b, x + inset, y + inset, w - inset * 2.0, bh, page, scale);
    }
    (Rect::new(x, y, w, h), Rect::new(x, y + top, w, h - top))
}

/// The menu header (0.24.0): a scene from the game for this kind of menu (night when the
/// player's game files gave none), the whole logo centred over it, and the orbit line under it.
fn draw_menu_header(b: &mut QuadBuilder<'_>, x: f32, y: f32, w: f32, h: f32, page: &str, scale: f32) {
    let r = (t::R_CARD * scale).round();
    let art = crate::icons::art::for_page(page);
    let has = |k: u32| crate::icons::icon_atlas().is_some_and(|a| a.uv(k).is_some());
    let pic = if has(art) { Some(art) } else { Some(crate::icons::art::MAIN).filter(|&k| has(k)) };
    match pic {
        Some(k) => b.push_image_cover(x, y, w, h, r, k),
        None => b.push_round_rect(x, y, w, h, r, t::BG),
    }
    let lh = (h * 0.84).round();
    let lw = (lh * crate::icons::icon_atlas().map_or(1.0, |a| a.aspect(crate::icons::BANNER_KEY))).round();
    b.push_icon_alpha((x + (w - lw) * 0.5).round(), (y + (h - lh) * 0.5).round(), lh, crate::icons::BANNER_KEY, 255);
    // grad-orbit: magenta, pink, coral, faded at both ends.
    let (lw2, line) = ((w * 0.5).round(), (2.0 * scale).round().max(1.0));
    let ly = y + h - line;
    b.push_hgradient(x, ly, lw2, line, 0.0, t::alpha(t::VL_MAGENTA, 0), t::VL_PINK, false);
    b.push_hgradient(x + lw2, ly, w - lw2, line, 0.0, t::VL_PINK, t::alpha(t::VL_CORAL, 0), false);
}

/// Page header: a small rose eyebrow, the title in the display face, a readout on the right and
/// a divider. Returns its height.
fn draw_header(b: &mut QuadBuilder<'_>, body: Rect, pad_x: f32, page: &MenuPage, right_readout: &str, scale: f32) -> f32 {
    let header_h = (66.0 * scale).round();
    let eyebrow_px = (11.0 * scale).round();
    let title_px = (24.0 * scale).round();
    let inner_w = (body.w - pad_x * 2.0).max(80.0);
    let eyebrow = if page.id == "root" { "VICE LINK  \u{00B7}  MULTIPLAYER" } else { "VICE LINK" };
    let ey = body.y + (14.0 * scale).round();
    // Arabic reads from the right: the eyebrow and title there, the readout on the left.
    let (l, r) = (body.x + pad_x, body.right() - pad_x);
    let at = |w: f32, start: bool| if crate::i18n::arabic() == start { (r - w).floor().max(l) } else { l };
    let ew = b.atlas.measure_text(eyebrow_px, eyebrow).width;
    b.push_text(at(ew, true), ey, eyebrow_px, eyebrow, t::ACCENT, false);
    if !right_readout.is_empty() {
        let px = (12.0 * scale).round();
        let fitted = b.atlas.truncate_to_width(px, right_readout, (inner_w * 0.5).max(40.0));
        let ext = b.atlas.measure_text(px, &fitted);
        b.push_text(at(ext.width, false), ey - (1.0 * scale).round(), px, &fitted, t::MUTED, false);
    }
    let title = b.atlas.truncate_to_width(title_px, &page.title, inner_w);
    let tw = b.atlas.measure_text(title_px, &title).width;
    b.push_text(at(tw, true), body.y + (28.0 * scale).round(), title_px, &title, t::TEXT, false);
    b.push_rect(body.x + pad_x, body.y + header_h - 1.0, body.w - pad_x * 2.0, scale.round().max(1.0), t::DIVIDER);
    header_h
}

/// The plain status line (no [`StatusPill`]): one small glass pill with signal bars and the text.
fn draw_plain_status(b: &mut QuadBuilder<'_>, hud: &crate::model::Hud, vw: f32, y0: f32, scale: f32) -> Rect {
    let font_px = (13.0 * scale).round();
    let pad_x = (14.0 * scale).round();
    let h = (32.0 * scale).round();
    let ext = b.atlas.measure_text(font_px, &hud.top_left);
    let bars_w = if hud.ping_ms.is_some() { (18.0 * scale).round() + (8.0 * scale).round() } else { 0.0 };
    let w = (pad_x * 2.0 + bars_w + ext.width).round();
    let x0 = ((vw - w) / 2.0).round().max(0.0);
    t::panel(b, x0, y0, w, h, h / scale / 2.0, t::SURFACE, scale, 255);
    let mut x = x0 + pad_x;
    if let Some(ms) = hud.ping_ms {
        let full = (12.0 * scale).round();
        x += t::signal_bars(b, x, y0 + ((h + full) * 0.5).round(), full, crate::model::ping_bars(ms), t::ping_color(ms), scale) + (8.0 * scale).round();
    }
    b.push_text(x, y0 + ((h - ext.height) * 0.5).round(), font_px, &hud.top_left, COLOR_HUD_TOP_LEFT, true);
    Rect::new(x0, y0, w, h)
}

const PILL_FILL_ENDED: Rgba = Rgba::new(52, 16, 22, 230);

/// One pass over the pill's contents from `x`: measures (`draw = false`) or draws. Returns the
/// x after the last item.
#[allow(clippy::too_many_arguments)]
fn status_pill_items(b: &mut QuadBuilder<'_>, st: &StatusPill, ping: Option<u32>, mut x: f32, y: f32, line_h: f32, scale: f32, draw: bool) -> f32 {
    let px = (13.0 * scale).round();
    let tag_px = (10.5 * scale).round();
    let gap = (11.0 * scale).round();
    let text_y = y + ((line_h - b.atlas().measure_text(px, "Ag").height) * 0.5).floor();
    let (dot_col, title_col) = match st.state {
        PillState::Live => (t::GOOD, t::TEXT),
        PillState::Connecting => (t::WARN, t::TEXT),
        PillState::Ended => (t::BAD, Rgba::new(255, 218, 218, 255)),
    };
    // The live dot sits in a soft halo of its own color.
    let dot = (8.0 * scale).round().max(4.0);
    let halo = (16.0 * scale).round();
    if draw {
        let cy = y + line_h * 0.5;
        b.push_round_rect((x + dot * 0.5 - halo * 0.5).round(), (cy - halo * 0.5).round(), halo, halo, halo * 0.5, t::alpha(dot_col, 46));
        b.push_round_rect(x, (cy - dot * 0.5).round(), dot, dot, dot * 0.5, dot_col);
    }
    x += dot + (10.0 * scale).round();
    let title = b.atlas().truncate_to_width(px, &st.title, 320.0 * scale);
    if draw {
        b.push_text(x, text_y, px, &title, title_col, true);
    }
    x += b.atlas().measure_text(px, &title).width;
    if st.state != PillState::Live {
        return x;
    }
    let sep = |b: &mut QuadBuilder<'_>, x: &mut f32| {
        *x += gap;
        if draw {
            let sh = (14.0 * scale).round();
            b.push_rect(*x, y + ((line_h - sh) * 0.5).round(), scale.round().max(1.0), sh, t::HAIRLINE);
        }
        *x += gap;
    };
    let text = |b: &mut QuadBuilder<'_>, x: &mut f32, s: &str, col: Rgba| {
        if draw {
            b.push_text(*x, text_y, px, s, col, true);
        }
        *x += b.atlas().measure_text(px, s).width;
    };
    if let Some((n, max)) = st.players {
        sep(b, &mut x);
        let ih = (px * 1.15).round();
        let iy = y + ((line_h - ih) * 0.5).round();
        let key = u32::from(crate::icons::ui::PERSON);
        let iw = if draw { b.push_icon_tinted(x, iy, ih, key, t::MUTED) } else { crate::icons::icon_atlas().filter(|a| a.uv(key).is_some()).map_or(0.0, |a| (ih * a.aspect(key)).round()) };
        if iw > 0.0 {
            x += iw + (5.0 * scale).round();
        }
        text(b, &mut x, &format!("{n}/{max}"), t::TEXT);
    }
    sep(b, &mut x);
    let full_h = (12.0 * scale).round();
    let bottom = y + ((line_h + full_h) * 0.5).round();
    let (lit, col) = ping.map_or((0, t::BAR_OFF), |ms| (crate::model::ping_bars(ms), t::ping_color(ms)));
    let bars_w = 4.0 * (3.0 * scale).round().max(2.0) + 3.0 * (2.0 * scale).round().max(1.0);
    if draw {
        t::signal_bars(b, x, bottom, full_h, lit, col, scale);
    }
    x += bars_w + (6.0 * scale).round();
    text(b, &mut x, &ping.map_or_else(|| "\u{2014} ms".to_owned(), |p| format!("{p} ms")), t::TEXT);
    if st.hosting.is_some() || st.elapsed_s.is_some() {
        sep(b, &mut x);
    }
    if let Some(hosting) = st.hosting {
        let (label, col) = if hosting { ("HOST", t::GOOD) } else { ("PLAYER", t::INFO) };
        let th = (tag_px + 7.0 * scale).round();
        let w = if draw { t::chip(b, x, y + ((line_h - th) * 0.5).round(), th, tag_px, label, col, scale) } else { t::chip_width(b, tag_px, label, scale) };
        x += w + (9.0 * scale).round();
    }
    if let Some(s) = st.elapsed_s {
        text(b, &mut x, &crate::model::format_elapsed(s), t::MUTED);
    }
    x
}

/// The server status pill at the top centre and its event line; returns the pill rect and the
/// y under everything it drew.
fn draw_status_pill(b: &mut QuadBuilder<'_>, st: &StatusPill, hud: &crate::model::Hud, vw: f32, y0: f32, scale: f32) -> (Rect, f32) {
    let pad_x = (14.0 * scale).round();
    let pad_y = (8.0 * scale).round();
    let line_h = (18.0 * scale).round();
    let inner = status_pill_items(b, st, hud.ping_ms, 0.0, 0.0, line_h, scale, false);
    let w = (inner + pad_x * 2.0).round();
    let h = line_h + pad_y * 2.0;
    let x0 = ((vw - w) / 2.0).round().max(0.0);
    let fill = if st.state == PillState::Ended { PILL_FILL_ENDED } else { t::SURFACE };
    t::panel(b, x0, y0, w, h, h / scale / 2.0, fill, scale, 255);
    status_pill_items(b, st, hud.ping_ms, x0 + pad_x, y0 + pad_y, line_h, scale, true);
    let mut bottom = y0 + h + (8.0 * scale).round();
    // The join / leave card already sits under the pill; other events get a small line.
    if let Some(ev) = st.event.as_deref().filter(|e| !e.is_empty() && hud.banner.is_none()) {
        let px = (12.0 * scale).round();
        let ev = b.atlas().truncate_to_width(px, ev, 420.0 * scale);
        let ext = b.atlas().measure_text(px, &ev);
        let ep = (11.0 * scale).round();
        let eh = (24.0 * scale).round();
        let ex = ((vw - ext.width - ep * 2.0) / 2.0).round();
        let ey = y0 + h + (6.0 * scale).round();
        b.push_round_rect(ex, ey, ext.width + ep * 2.0, eh, eh * 0.5, Rgba::new(15, 18, 24, 190));
        b.push_text(ex + ep, ey + ((eh - ext.height) * 0.5).floor(), px, &ev, t::TEXT2, true);
        bottom = ey + eh + (8.0 * scale).round();
    }
    (Rect::new(x0, y0, w, h), bottom)
}

/// The server-update banner (0.15.0) at `y` (top centre); returns the y under it.
fn draw_notice(b: &mut QuadBuilder<'_>, n: &crate::model::NoticeView, vw: f32, y: f32, scale: f32) -> f32 {
    use crate::model::NoticePhase;
    let w = (460.0 * scale).round().min(vw - (24.0 * scale).round());
    let h = (92.0 * scale).round();
    let pad = (18.0 * scale).round();
    let x = ((vw - w) / 2.0).round();
    // Slides down from above the screen as it appears.
    let y = (y - f32::from(n.slide) / 255.0 * (y + h + 24.0 * scale)).round();
    let urgent = n.phase == NoticePhase::Countdown && n.secs_left <= 10;
    let accent = if urgent { t::WARN } else { t::ACCENT };
    t::panel(b, x, y, w, h, 14.0, t::SURFACE_SOLID, scale, 255);
    if urgent {
        b.push_outline(x, y, w, h, (14.0 * scale).round(), scale.max(1.0), t::alpha(t::WARN, 110));
    }
    // A round badge with the update icon (or "!").
    let badge = (40.0 * scale).round();
    let by = y + (16.0 * scale).round();
    b.push_round_rect(x + pad, by, badge, badge, badge * 0.5, t::alpha(accent, 40));
    let ih = (22.0 * scale).round();
    if b.push_icon_tinted(x + pad + ((badge - ih) * 0.5).round(), by + ((badge - ih) * 0.5).round(), ih, u32::from(crate::icons::ui::PROGRESS), accent) <= 0.0 {
        let px = (22.0 * scale).round();
        let ext = b.atlas.measure_text(px, "!");
        b.push_text((x + pad + (badge - ext.width) * 0.5).round(), (by + (badge - ext.height) * 0.5).round(), px, "!", accent, false);
    }
    // Right: the countdown, or what is happening now.
    let right = x + w - pad;
    let (big, big_px, big_col) = match n.phase {
        NoticePhase::Countdown => (crate::model::format_countdown(n.secs_left), (36.0 * scale).round(), if urgent { t::WARN } else { t::TEXT }),
        NoticePhase::Restarting => ("Restarting\u{2026}".to_owned(), (18.0 * scale).round(), t::ACCENT),
        NoticePhase::Reconnecting => ("Reconnecting\u{2026}".to_owned(), (18.0 * scale).round(), t::INFO),
    };
    let big_ext = b.atlas.measure_text(big_px, &big);
    let big_y = by + ((badge - big_ext.height) * 0.5).round();
    // The digits keep their place while they change: right edge fixed, width of "0:00" reserved.
    let slot = b.atlas.measure_text(big_px, "0:00").width.max(big_ext.width);
    b.push_text((right - big_ext.width).round(), big_y, big_px, &big, big_col, false);
    // Middle: title and reason.
    let tx = x + pad + badge + (14.0 * scale).round();
    let text_w = (right - slot - (16.0 * scale).round() - tx).max(40.0);
    let title_px = (17.0 * scale).round();
    let reason_px = (13.0 * scale).round();
    let title = b.atlas.truncate_to_width(title_px, &n.title, text_w);
    b.push_text(tx, by - (1.0 * scale).round(), title_px, &title, t::TEXT, false);
    let reason = match n.phase {
        NoticePhase::Countdown => n.reason.clone(),
        NoticePhase::Restarting => "The server is restarting now".to_owned(),
        NoticePhase::Reconnecting => "You will be back in a moment".to_owned(),
    };
    let reason = b.atlas.truncate_to_width(reason_px, &reason, text_w);
    b.push_text(tx, by + (22.0 * scale).round(), reason_px, &reason, t::TEXT2, false);
    // Thin bar along the bottom, draining with the time left.
    let bar_h = (4.0 * scale).round().max(2.0);
    let bar_y = y + h - pad + (2.0 * scale).round();
    let bar_w = w - pad * 2.0;
    b.push_round_rect(x + pad, bar_y, bar_w, bar_h, bar_h * 0.5, t::BAR_OFF);
    let fill = (bar_w * f32::from(n.left_permille.min(1000)) / 1000.0).round();
    if fill >= 1.0 {
        b.push_round_rect(x + pad, bar_y, fill.max(bar_h), bar_h, bar_h * 0.5, accent);
    }
    y + h
}

/// The key bar: (key, what it does) pairs for the page and the selected row. Arrow keys that only
/// move the selection are not listed (0.14.0).
fn revamp_footer_keys(menu: &Menu, page: &MenuPage) -> Vec<(&'static str, String)> {
    let back = if menu.page_stack.len() > 1 { "Back" } else { "Close" }.to_owned();
    if menu.is_editing_text() {
        return vec![("Enter", "Done".into()), ("Ctrl+V", "Paste".into()), ("Esc", "Cancel".into())];
    }
    let enter = match page.selected_item().map(|i| &i.kind) {
        Some(MenuItemKind::Choice { .. }) => return vec![("\u{2039} \u{203A}", "Change".into()), ("Esc", back)],
        Some(MenuItemKind::Toggle { .. }) => "Switch".to_owned(),
        Some(MenuItemKind::ServerRow(_)) => "Join".to_owned(),
        Some(MenuItemKind::Submenu { .. }) => "Open".to_owned(),
        Some(MenuItemKind::TextInput(_)) => "Type".to_owned(),
        _ => "Select".to_owned(),
    };
    let enter = page.enter_hint.clone().unwrap_or(enter);
    if page.split
        && let Some(MenuItemKind::ServerRow(e)) = page.selected_item().map(|i| &i.kind)
    {
        let copy = if e.uses_tunnel { "Copy link" } else { "Copy address" };
        let star = if e.details.favourite { "Unstar" } else { "Star" };
        if e.details.cannot_join {
            return vec![("\u{203A}", copy.into()), ("\u{2039}", star.into()), ("Esc", back)];
        }
        let enter = if e.details.password { "Password & join".to_owned() } else { enter };
        return vec![("Enter", enter), ("\u{203A}", copy.into()), ("\u{2039}", star.into()), ("Esc", back)];
    }
    vec![("Enter", enter), ("Esc", back)]
}

/// The footer: a divider and the key hints (the first one, what Enter does, in rose).
#[allow(clippy::too_many_arguments)]
fn draw_revamp_footer(b: &mut QuadBuilder<'_>, panel: Rect, pad_x: f32, y: f32, footer_h: f32, menu: &Menu, page: &MenuPage, scale: f32) {
    b.push_rect(panel.x + pad_x, y, panel.w - pad_x * 2.0, scale.round().max(1.0), t::DIVIDER);
    let px = (12.0 * scale).round();
    let cap_h = (22.0 * scale).round();
    let cap_y = y + ((footer_h - cap_h) * 0.5).floor();
    let mut x = panel.x + pad_x;
    // Arabic: the hints run from the right edge (each drawn, then moved into place).
    let mut right = panel.right() - pad_x;
    for (i, (key, what)) in revamp_footer_keys(menu, page).iter().enumerate() {
        let from = b.quads.len();
        let w = t::key_hint(b, x, cap_y, cap_h, px, key, what, i == 0, scale, 255);
        if crate::i18n::arabic() {
            let dx = (right - w - x).floor();
            for q in &mut b.quads[from..] {
                q.pos_px[0] += dx;
            }
            right -= w + (18.0 * scale).round();
        } else {
            x += w + (18.0 * scale).round();
        }
    }
}

/// `truncate_to_width` for text that may hold icon characters (icons kept whole, text cut).
fn truncate_with_icons(b: &QuadBuilder<'_>, px: f32, text: &str, max_w: f32) -> String {
    if b.measure_with_icons(px, text) <= max_w {
        return text.to_owned();
    }
    let mut out = String::new();
    for ch in text.chars() {
        out.push(ch);
        if b.measure_with_icons(px, &format!("{out}...")) > max_w {
            out.pop();
            break;
        }
    }
    out.push_str("...");
    out
}

fn is_ui_icon(key: u32) -> bool {
    (u32::from(crate::icons::ui::FIRST)..0x100).contains(&key)
}

/// `"\u{E020}Settings"` -> (Some(icon key), "Settings"); text without a leading icon is returned whole.
fn split_leading_icon(label: &str) -> (Option<u32>, &str) {
    let mut chars = label.chars();
    match chars.next().and_then(crate::icons::icon_key) {
        Some(key) => (Some(key), chars.as_str().trim_start()),
        None => (None, label),
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_scrollbar(b: &mut QuadBuilder<'_>, x: f32, y: f32, h: f32, offset: usize, visible_count: usize, total_count: usize, scale: f32) {
    if total_count <= visible_count || visible_count == 0 || h <= 4.0 {
        return;
    }
    let bar_w = (3.0 * scale).round().max(2.0);
    b.push_round_rect(x, y, bar_w, h, bar_w * 0.5, Rgba::new(255, 255, 255, 18));
    let thumb_h = ((visible_count as f32 / total_count as f32) * h).max((18.0 * scale).round()).min(h);
    let max_off = (total_count - visible_count) as f32;
    let frac = (offset as f32 / max_off).clamp(0.0, 1.0);
    b.push_round_rect(x, y + frac * (h - thumb_h), bar_w, thumb_h, bar_w * 0.5, Rgba::new(255, 255, 255, 90));
}

/// The selected row's highlight: a cyan tint and a short cyan bar on its left (the design:
/// selection and focus are Link cyan).
fn draw_selection(b: &mut QuadBuilder<'_>, x: f32, y: f32, w: f32, h: f32, scale: f32) {
    b.push_round_rect(x, y, w, h, (t::R_CARD * scale).round(), SEL_FILL);
    let bar_w = (3.0 * scale).round().max(2.0);
    let inset = (h * 0.26).round();
    // On the side reading starts from: the right in Arabic.
    let bx = if crate::i18n::arabic() { x + w - (4.0 * scale).round() - bar_w } else { x + (4.0 * scale).round() };
    b.push_round_rect(bx, y + inset, bar_w, h - inset * 2.0, bar_w * 0.5, t::SELECT);
}

fn layout_menu_page_revamp(b: &mut QuadBuilder<'_>, menu: &Menu, page: &MenuPage, vw: f32, vh: f32, scale: f32) -> Rect {
    if page.id == "browser" {
        if page.split {
            return layout_server_browser_split(b, menu, page, vw, vh, scale);
        }
        return layout_server_browser_revamp(b, menu, page, vw, vh, scale);
    }
    if page.tiles {
        return layout_menu_tiles_revamp(b, menu, page, vw, vh, scale);
    }
    if let Some(term) = &page.terminal {
        return layout_terminal(b, page, term, vw, vh, scale);
    }

    let safe_margin = (24.0 * scale).round();
    let base_w = if page.drop_down { 960.0 } else if page.wide { 560.0 } else { 440.0 };
    let panel_w = (base_w * scale).round().min((vw - safe_margin * 2.0).max(220.0));
    // The console drops from the top centre like a game console, wherever the menu sits.
    let placed;
    let menu = if page.drop_down {
        placed = Menu { placement: MenuPlacement::new(MenuAnchor::TopCenter, 0, 0), ..menu.clone() };
        &placed
    } else {
        menu
    };

    let pad_x = (20.0 * scale).round();
    let row_h = (40.0 * scale).round();
    let input_row_h = (66.0 * scale).round();
    let footer_h = (46.0 * scale).round();
    let header_h = (66.0 * scale).round();
    let list_pad = (8.0 * scale).round();
    let item_px = (14.0 * scale).round();
    let hint_px = (12.0 * scale).round();

    let visible = page.visible_range();
    let mut rows_total_h = 0.0f32;
    for idx in visible.clone() {
        rows_total_h += match page.items[idx].kind {
            MenuItemKind::TextInput(_) => input_row_h,
            _ => row_h,
        };
    }

    let (full, panel) = menu_frame(b, menu, panel_w, header_h + list_pad * 2.0 + rows_total_h + footer_h, vw, vh, scale);
    let counter = if page.items.is_empty() { String::new() } else { format!("{} / {}", page.selected + 1, page.items.len()) };
    draw_header(b, panel, pad_x, page, &counter, scale);

    let mut cursor_y = panel.y + header_h + list_pad;
    let rows_start_y = cursor_y;
    let has_scroll = page.items.len() > page.max_visible_rows;
    let scrollbar_pad = if has_scroll { (10.0 * scale).round() } else { 0.0 };
    let inner_w = (panel.w - pad_x * 2.0 - scrollbar_pad).max(60.0);
    let row_right_edge = panel.right() - pad_x - scrollbar_pad;
    let sel_x = panel.x + pad_x - (10.0 * scale).round();
    let sel_w = inner_w + (20.0 * scale).round();

    for idx in visible {
        let item = &page.items[idx];
        let is_selected = idx == page.selected && item.is_selectable();
        let row_full_h = if matches!(item.kind, MenuItemKind::TextInput(_)) { input_row_h } else { row_h };
        if item.is_selectable() {
            b.hit(Rect::new(sel_x, cursor_y, sel_w, row_full_h), HitTarget::Item(idx));
        }
        let cur_h = match &item.kind {
            MenuItemKind::TextInput(field) => {
                if is_selected {
                    draw_selection(b, sel_x, cursor_y, sel_w, input_row_h, scale);
                }
                layout_text_input_row_revamp(b, panel.x + pad_x + (6.0 * scale).round(), cursor_y, inner_w - (6.0 * scale).round(), input_row_h, &item.label, field, is_selected, item_px, hint_px, scale);
                input_row_h
            }
            _ => {
                if is_selected {
                    draw_selection(b, sel_x, cursor_y, sel_w, row_h, scale);
                }
                layout_standard_row_revamp(b, panel.x + pad_x + (6.0 * scale).round(), row_right_edge, cursor_y, inner_w - (6.0 * scale).round(), row_h, item, is_selected, item_px, scale);
                row_h
            }
        };
        cursor_y += cur_h;
    }

    if has_scroll {
        draw_scrollbar(b, panel.right() - (9.0 * scale).round(), rows_start_y + (4.0 * scale).round(), (rows_total_h - (8.0 * scale).round()).max(12.0), page.scroll_offset, page.max_visible_rows, page.items.len(), scale);
    }

    draw_revamp_footer(b, panel, pad_x, cursor_y + list_pad, footer_h, menu, page, scale);
    full
}

/// Colour of a [`MenuItem::chip`] level.
fn chip_color(level: u8) -> Rgba {
    match level {
        0 => t::GOOD,
        1 => t::WARN,
        2 => t::BAD,
        3 => t::ACCENT,
        _ => t::INFO,
    }
}

/// The home page: a grid of cards, each with the game's icon in a soft badge, a name and one line
/// under it. A hero page (0.20.0) draws its first row as big cards over a wider panel.
fn layout_menu_tiles_revamp(b: &mut QuadBuilder<'_>, menu: &Menu, page: &MenuPage, vw: f32, vh: f32, scale: f32) -> Rect {
    let cols = crate::model::TILE_COLS;
    let safe_margin = (24.0 * scale).round();
    let panel_w = ((if page.hero { 920.0 } else { 660.0 }) * scale).round().min((vw - safe_margin * 2.0).max(260.0));
    let pad_x = ((if page.hero { 24.0 } else { 20.0 }) * scale).round();
    let gap = ((if page.hero { 14.0 } else { 10.0 }) * scale).round();
    let header_h = (66.0 * scale).round();
    let footer_h = (46.0 * scale).round();
    let tile_h = ((if page.hero { 72.0 } else { 66.0 }) * scale).round();
    let hero_h = (200.0 * scale).round();
    let hero_n = if page.hero { page.items.len().min(cols) } else { 0 };
    let rest = page.items.len() - hero_n;
    let rows = rest.div_ceil(cols);
    let mut grid_h = rows as f32 * tile_h + (rows as f32 - 1.0).max(0.0) * gap;
    if hero_n > 0 {
        grid_h += hero_h + if rows > 0 { gap } else { 0.0 };
    }
    grid_h += pad_x * 2.0 - gap;

    let (full, panel) = menu_frame(b, menu, panel_w, header_h + grid_h + footer_h, vw, vh, scale);
    draw_header(b, panel, pad_x, page, "", scale);

    let inner = panel.w - pad_x * 2.0;
    let mut top = (panel.y + header_h + pad_x - gap * 0.5).round();
    if hero_n > 0 {
        let w = ((inner - gap * (hero_n as f32 - 1.0)) / hero_n as f32).floor();
        for (i, item) in page.items.iter().take(hero_n).enumerate() {
            let sel = i == page.selected && item.is_selectable();
            let hx = panel.x + pad_x + i as f32 * (w + gap);
            // Arabic: the first card on the right.
            let hx = if crate::i18n::arabic() { panel.x + pad_x + inner - (hx - panel.x - pad_x) - w } else { hx };
            draw_hero_card(b, hx, top, w, hero_h, item, sel, scale);
            if item.is_selectable() {
                b.hit(Rect::new(hx, top, w, hero_h), HitTarget::Item(i));
            }
        }
        top += hero_h + gap;
    }
    for (j, item) in page.items.iter().enumerate().skip(hero_n) {
        let k = j - hero_n;
        let (row, c) = (k / cols, k % cols);
        // A short last row of a hero page spreads over the whole width.
        let in_row = if page.hero { (rest - row * cols).min(cols) } else { cols };
        let tile_w = ((inner - gap * (in_row as f32 - 1.0)) / in_row as f32).floor();
        let x = panel.x + pad_x + c as f32 * (tile_w + gap);
        let x = if crate::i18n::arabic() { panel.x + pad_x + inner - (x - panel.x - pad_x) - tile_w } else { x };
        let y = (top + row as f32 * (tile_h + gap)).round();
        draw_small_tile(b, x, y, tile_w, tile_h, item, j == page.selected && item.is_selectable(), scale);
        if item.is_selectable() {
            b.hit(Rect::new(x, y, tile_w, tile_h), HitTarget::Item(j));
        }
    }
    draw_revamp_footer(b, panel, pad_x, panel.y + panel.h - footer_h, footer_h, menu, page, scale);
    full
}

/// One small card: icon badge, name, one line.
#[allow(clippy::too_many_arguments)]
fn draw_small_tile(b: &mut QuadBuilder<'_>, x: f32, y: f32, tile_w: f32, tile_h: f32, item: &MenuItem, sel: bool, scale: f32) {
    let (label_px, detail_px) = ((14.0 * scale).round(), (12.0 * scale).round());
    let badge = (36.0 * scale).round();
    let icon_h = (22.0 * scale).round();
    let r = (10.0 * scale).round();
    if sel {
        b.push_round_rect(x, y, tile_w, tile_h, r, SEL_FILL);
        b.push_outline(x, y, tile_w, tile_h, r, (1.5 * scale).max(1.0), t::SELECT_LINE);
    } else {
        b.push_round_rect(x, y, tile_w, tile_h, r, t::RAISED);
    }
    let (icon, text) = split_leading_icon(&item.label);
    // Arabic mirrors the card: badge on the right, text right-aligned before it.
    let m = |left: f32, w: f32| if crate::i18n::arabic() { (2.0 * x + tile_w - left - w).floor() } else { left };
    let bx = x + (12.0 * scale).round();
    let by = y + ((tile_h - badge) * 0.5).round();
    let mut tx = x + (14.0 * scale).round();
    if let Some(key) = icon.filter(|&k| crate::icons::icon_atlas().is_some_and(|a| a.uv(k).is_some())) {
        b.push_round_rect(m(bx, badge), by, badge, badge, (8.0 * scale).round(), if sel { t::alpha(t::SELECT, 60) } else { Rgba::new(255, 255, 255, 14) });
        let icol = if !item.enabled { t::DISABLED } else if sel { t::TEXT } else { t::ACCENT };
        b.push_icon_tinted(m(bx, badge) + ((badge - icon_h) * 0.5).round(), by + ((badge - icon_h) * 0.5).round(), icon_h, key, icol);
        tx = bx + badge + (12.0 * scale).round();
    }
    let text_w = (x + tile_w - tx - (8.0 * scale).round()).max(20.0);
    let label = b.atlas.truncate_to_width(label_px, text, text_w);
    let (label_col, detail_col) = if !item.enabled { (t::DISABLED, t::DISABLED) } else if sel { (t::TEXT, t::TEXT2) } else { (t::TEXT, t::MUTED) };
    let mid = y + (tile_h * 0.5).round();
    let lw = b.atlas.measure_text(label_px, &label).width;
    if item.detail.is_empty() {
        let ext = b.atlas.measure_text(label_px, &label);
        b.push_text(m(tx, lw), y + ((tile_h - ext.height) * 0.5).floor(), label_px, &label, label_col, false);
    } else {
        b.push_text(m(tx, lw), mid - (19.0 * scale).round(), label_px, &label, label_col, false);
        let detail = b.atlas.truncate_to_width(detail_px, &item.detail, text_w);
        let dw = b.atlas.measure_text(detail_px, &detail).width;
        b.push_text(m(tx, dw), mid + (2.0 * scale).round(), detail_px, &detail, detail_col, false);
    }
}

/// One big card (hero row): a large icon badge, its chip, the name in the display face and up to
/// two lines under it.
#[allow(clippy::too_many_arguments)]
fn draw_hero_card(b: &mut QuadBuilder<'_>, x: f32, y: f32, w: f32, h: f32, item: &MenuItem, sel: bool, scale: f32) {
    let r = (14.0 * scale).round();
    let pad = (20.0 * scale).round();
    // A scene from the game for what the card opens (0.24.0), darker toward the text.
    let art = crate::icons::art::for_page(&item.id);
    if crate::icons::icon_atlas().is_some_and(|a| a.uv(art).is_some()) {
        if sel {
            b.push_shadow(x, y, w, h, r, (18.0 * scale).round(), 0.0, t::alpha(t::SELECT, 60));
        }
        b.push_image_cover(x, y, w, h, r, art);
        let top = if sel { t::alpha(t::SELECT, 40) } else { t::alpha(t::BG, 70) };
        b.push_gradient(x, y, w, h, r, top, t::alpha(t::SURFACE_TOKEN, 236));
        let (line_w, col) = if sel { ((1.5 * scale).max(1.0), t::SELECT_LINE) } else { (scale.max(1.0), t::HAIRLINE) };
        b.push_outline(x, y, w, h, r, line_w, col);
    } else if sel {
        b.push_shadow(x, y, w, h, r, (18.0 * scale).round(), 0.0, t::alpha(t::SELECT, 60));
        b.push_gradient(x, y, w, h, r, t::alpha(t::SELECT, 70), t::alpha(t::SELECT, 16));
        b.push_outline(x, y, w, h, r, (1.5 * scale).max(1.0), t::SELECT_LINE);
    } else {
        b.push_gradient(x, y, w, h, r, Rgba::new(255, 255, 255, 20), Rgba::new(255, 255, 255, 7));
        b.push_outline(x, y, w, h, r, scale.max(1.0), t::HAIRLINE);
    }
    let (icon, text) = split_leading_icon(&item.label);
    let badge = (60.0 * scale).round();
    let (bx, by) = (x + pad, y + pad);
    // Arabic mirrors the card: badge and text on the right, the chip on the left.
    let card_w = w;
    let m = |left: f32, iw: f32| if crate::i18n::arabic() { (2.0 * x + card_w - left - iw).floor() } else { left };
    let off = !item.enabled;
    if let Some(key) = icon.filter(|&k| crate::icons::icon_atlas().is_some_and(|a| a.uv(k).is_some())) {
        b.push_round_rect(m(bx, badge), by, badge, badge, (14.0 * scale).round(), if sel { t::alpha(t::SELECT, 80) } else { Rgba::new(255, 255, 255, 16) });
        let ih = (34.0 * scale).round();
        let icol = if off { t::DISABLED } else if sel { t::TEXT } else { t::ACCENT };
        b.push_icon_tinted(m(bx, badge) + ((badge - ih) * 0.5).round(), by + ((badge - ih) * 0.5).round(), ih, key, icol);
    }
    if let Some((chip, level)) = &item.chip {
        let px = (12.0 * scale).round();
        let ch = (24.0 * scale).round();
        let cw = t::chip_width(b, px, chip, scale);
        let cx = (x + w - pad - cw).max(bx + badge + (8.0 * scale).round());
        // On a picture the tinted chip gets a night backing, so it stays readable.
        b.push_round_rect(m(cx, cw), by, cw, ch, (t::R_CHIP * scale).round(), t::alpha(t::BG, 210));
        t::chip(b, m(cx, cw), by, ch, px, chip, if off { t::MUTED } else { chip_color(*level) }, scale);
    }
    let text_w = (w - pad * 2.0).max(40.0);
    // A long name ("Host a Free Roam Game") steps down a little before it is cut.
    let mut title_px = (26.0 * scale).round();
    let min_px = (20.0 * scale).round();
    while title_px > min_px && b.atlas.measure_text(title_px, text).width > text_w {
        title_px = (title_px - scale.max(1.0)).max(min_px);
    }
    let title = b.atlas.truncate_to_width(title_px, text, text_w);
    let ty = by + badge + (22.0 * scale).round();
    let title_w = b.atlas.measure_text(title_px, &title).width;
    b.push_text(m(bx, title_w), ty, title_px, &title, if off { t::DISABLED } else { t::TEXT }, false);
    let dpx = (14.0 * scale).round();
    let line_h = (20.0 * scale).round();
    let mut dy = ty + (40.0 * scale).round();
    let dcol = if off { t::DISABLED } else if sel { t::TEXT2 } else { t::MUTED };
    for line in b.atlas.wrap_text(dpx, &item.detail, text_w).iter().take(2) {
        let lw = b.atlas.measure_text(dpx, line).width;
        b.push_text(m(bx, lw), dy, dpx, line, dcol, false);
        dy += line_h;
    }
}

/// A section title inside a page: icon and small caps text in muted grey, a hairline to the right.
fn draw_section_header(b: &mut QuadBuilder<'_>, x: f32, right_edge: f32, y: f32, row_h: f32, label: &str, scale: f32) {
    let px = (11.0 * scale).round();
    let (icon, text) = split_leading_icon(label);
    let icon_h = (px * 1.4).round();
    let base = y + row_h - (10.0 * scale).round();
    let mut tx = x;
    if let Some(key) = icon {
        // Arabic: the icon sits at the right edge (the title follows it leftwards below).
        let ix = if crate::i18n::arabic() { right_edge - icon_h } else { x };
        tx += b.push_icon_tinted(ix, base - icon_h + (2.0 * scale).round(), icon_h, key, t::ACCENT) + (8.0 * scale).round();
    }
    let title = crate::i18n::tr(text).to_uppercase();
    let ext = b.atlas.measure_text(px, &title);
    let line_y = base - (ext.height * 0.5).round();
    if crate::i18n::arabic() {
        // Mirrored: the icon at the right edge (drawn above), the title left of it, the line
        // running on to the left.
        let title_x = (right_edge - (tx - x) - ext.width).floor();
        b.push_text(title_x, base - ext.height, px, &title, t::MUTED, false);
        let line_end = title_x - (12.0 * scale).round();
        if line_end > x {
            b.push_rect(x, line_y, line_end - x, scale.round().max(1.0), t::DIVIDER);
        }
        return;
    }
    b.push_text(tx, base - ext.height, px, &title, t::MUTED, false);
    let line_x = tx + ext.width + (12.0 * scale).round();
    if right_edge > line_x {
        b.push_rect(line_x, line_y, right_edge - line_x, scale.round().max(1.0), t::DIVIDER);
    }
}

#[allow(clippy::too_many_arguments)]
fn layout_standard_row_revamp(b: &mut QuadBuilder<'_>, x: f32, right_edge: f32, y: f32, inner_w: f32, row_h: f32, item: &MenuItem, is_selected: bool, item_px: f32, scale: f32) {
    if item.id.starts_with("sec_") {
        draw_section_header(b, x - (6.0 * scale).round(), right_edge, y, row_h, &item.label, scale);
        return;
    }
    let is_label = matches!(item.kind, MenuItemKind::Label { .. });
    let label_col = if !item.enabled && !is_label {
        t::DISABLED
    } else if is_selected {
        t::TEXT
    } else if is_label {
        t::MUTED
    } else {
        t::TEXT2
    };
    let gap = (12.0 * scale).round();
    let switch_w = (30.0 * scale).round();

    // What sits at the right edge: text (and for a toggle, a switch after it).
    let right_display: Option<(String, Rgba)> = match &item.kind {
        MenuItemKind::Action | MenuItemKind::TextInput(_) => None,
        MenuItemKind::Submenu { value, .. } => {
            let text = if value.is_empty() { "\u{203A}".to_owned() } else { format!("{value}  \u{203A}") };
            Some((text, if is_selected { t::ACCENT } else if value.is_empty() { t::MUTED } else { t::TEXT2 }))
        }
        MenuItemKind::Label { value } => (!value.is_empty()).then(|| (value.clone(), t::TEXT)),
        MenuItemKind::Toggle { value, on_text, off_text } => {
            // The switch says on / off; custom words ("Public") are still shown next to it.
            let text = if *value { on_text } else { off_text };
            let plain = matches!(text.as_str(), "On" | "Off" | "ON" | "OFF");
            Some((if plain { String::new() } else { text.clone() }, if *value { t::TEXT2 } else { t::MUTED }))
        }
        MenuItemKind::Choice { options, selected } => options.get(*selected).map(|opt| {
            let formatted = if is_selected && options.len() > 1 { format!("\u{2039}  {opt}  \u{203A}") } else { opt.clone() };
            (formatted, if is_selected { t::TEXT } else { t::TEXT2 })
        }),
        MenuItemKind::ServerRow(entry) => Some((format!("{} / {}", entry.players, entry.max_players), if is_selected { t::TEXT } else { t::MUTED })),
    };
    let switch_pad = if matches!(item.kind, MenuItemKind::Toggle { .. }) { switch_w + (10.0 * scale).round() } else { 0.0 };

    let min_label_w = b.atlas.measure_text(item_px, &item.label).width.min(inner_w * 0.48);
    let right_max_w = (inner_w - min_label_w - gap - switch_pad).max(36.0);
    let fitted_right = right_display.as_ref().map(|(text, col)| (b.atlas.truncate_to_width(item_px, text, right_max_w), *col));
    let right_w = fitted_right.as_ref().map_or(0.0, |(text, _)| b.atlas.measure_text(item_px, text).width + gap) + switch_pad;

    let (icon, label_text) = split_leading_icon(&item.label);
    let icon_h = (item_px * 1.3).round();
    let icon_w = if icon.is_some() { icon_h + (10.0 * scale).round() } else { 0.0 };
    let label_max_w = (inner_w - right_w - icon_w).max(36.0);
    let label = b.atlas.truncate_to_width(item_px, label_text, label_max_w);
    let label_ext = b.atlas.measure_text(item_px, &label);
    let ty = y + ((row_h - label_ext.height) * 0.5).floor();
    // Arabic mirrors the row: icon and label from the right, the value and switch on the left.
    let m = |left: f32, w: f32| if crate::i18n::arabic() { (x + right_edge - left - w).floor() } else { left };
    if let Some(key) = icon {
        let icon_col = if !item.enabled { t::DISABLED } else if is_selected { t::ACCENT } else { t::MUTED };
        b.push_icon_tinted(m(x, icon_h), y + ((row_h - icon_h) * 0.5).floor(), icon_h, key, icon_col);
    }
    b.push_text(m(x + icon_w, label_ext.width), ty, item_px, &label, label_col, false);
    // A small tag after the name ("you", "host"), when the row has room for it.
    if let Some((chip, level)) = &item.chip {
        let (cpx, ch) = ((item_px * 0.78).round(), (item_px * 1.35).round());
        let cw = t::chip_width(b, cpx, chip, scale);
        let cx = x + icon_w + label_ext.width + (8.0 * scale).round();
        if cx + cw <= x + inner_w - right_w {
            t::chip(b, m(cx, cw), y + ((row_h - ch) * 0.5).floor(), ch, cpx, chip, chip_color(*level), scale);
        }
    }

    let mut rx_end = right_edge;
    if let MenuItemKind::Toggle { value, .. } = item.kind {
        let sh = (16.0 * scale).round();
        t::switch(b, m((right_edge - switch_w).floor(), switch_w), y + ((row_h - sh) * 0.5).floor(), value, scale);
        rx_end -= switch_pad;
    }
    if let Some((rt, rcol)) = fitted_right.filter(|(text, _)| !text.is_empty()) {
        let rt_ext = b.atlas.measure_text(item_px, &rt);
        let rx = (rx_end - rt_ext.width).floor().max(x);
        b.push_text(m(rx, rt_ext.width), ty, item_px, &rt, rcol, false);
    }
}

#[allow(clippy::too_many_arguments)]
fn layout_text_input_row_revamp(b: &mut QuadBuilder<'_>, x: f32, y: f32, w: f32, h: f32, label: &str, field: &TextInputField, is_selected: bool, item_px: f32, hint_px: f32, scale: f32) {
    let (icon, label) = split_leading_icon(label);
    let mut lx = x;
    if let Some(key) = icon {
        lx += b.push_icon_tinted(x, y + (8.0 * scale).round(), (hint_px * 1.3).round(), key, if is_selected { t::ACCENT } else { t::MUTED }) + (6.0 * scale).round();
    }
    b.push_text(lx, y + (9.0 * scale).round(), hint_px, label, if is_selected { t::TEXT2 } else { t::MUTED }, false);

    let box_y = y + (28.0 * scale).round();
    let box_h = (h - (36.0 * scale).round()).max((22.0 * scale).round());
    let w = w - (8.0 * scale).round();
    let r = (t::R_CHIP * scale).round();
    b.push_round_rect(x, box_y, w, box_h, r, if is_selected { Rgba::new(0, 0, 0, 70) } else { Rgba::new(0, 0, 0, 50) });
    // Editing: a cyan focus ring around the box and a cyan caret (the design: focus is cyan).
    let line = scale.max(1.0);
    b.push_outline(x, box_y, w, box_h, r, line, if field.editing { t::SELECT_LINE } else { t::HAIRLINE });

    let text_pad = (10.0 * scale).round();
    let inner_w = (w - text_pad * 2.0).max(16.0);
    // What was typed is drawn as typed (never translated); the hint is.
    let _raw = (!field.value.is_empty() || field.editing).then(crate::i18n::raw);
    let (display, color, show_cursor) = if field.value.is_empty() && !field.editing {
        (b.atlas.truncate_to_width(item_px, &field.placeholder, inner_w), t::MUTED, false)
    } else {
        (visible_tail_for_input(b.atlas, item_px, &field.shown(), inner_w), t::TEXT, field.editing)
    };

    let ext = b.atlas.measure_text(item_px, &display);
    let ty = box_y + ((box_h - ext.height) * 0.5).floor();
    b.push_text(x + text_pad, ty, item_px, &display, color, false);

    if show_cursor {
        let prefix: String = field.shown().chars().take(field.cursor).collect();
        let prefix_w = b.atlas.measure_text(item_px, &prefix).width.min(inner_w);
        let cur_x = (x + text_pad + prefix_w).round();
        let cur_w = (2.0 * scale).round().max(1.0);
        let cur_y = box_y + (6.0 * scale).round();
        let cur_h = (box_h - (12.0 * scale).round()).max(8.0);
        b.push_rect(cur_x, cur_y, cur_w, cur_h, t::SELECT);
    }
}

fn layout_server_browser_revamp(b: &mut QuadBuilder<'_>, menu: &Menu, page: &MenuPage, vw: f32, vh: f32, scale: f32) -> Rect {
    let safe_margin = (24.0 * scale).round();
    let panel_w = (800.0 * scale).round().min((vw - safe_margin * 2.0).max(320.0));

    let pad_x = (20.0 * scale).round();
    let header_h = (66.0 * scale).round();
    let toolbar_h = (52.0 * scale).round();
    let col_hdr_h = (24.0 * scale).round();
    let row_h = (58.0 * scale).round();
    let row_gap = (6.0 * scale).round();
    let empty_h = (88.0 * scale).round();
    let footer_h = (46.0 * scale).round();

    let refresh_idx = page.items.iter().position(|i| i.id == "browser_refresh");
    let status_text = page.items.iter().find(|i| i.id == "browser_status" || i.id == "browser_empty").map(|i| i.label.clone()).unwrap_or_default();
    let server_indices: Vec<usize> = page
        .items
        .iter()
        .enumerate()
        // Server cards, plus the list's own rows drawn as cards (Filters, the page switch).
        .filter(|(_, item)| {
            matches!(item.kind, MenuItemKind::ServerRow(_))
                || item.id.starts_with("server_")
                || (item.id.starts_with("browser_") && !matches!(item.id.as_str(), "browser_refresh" | "browser_status" | "browser_empty"))
        })
        .map(|(i, _)| i)
        .collect();

    let fixed_h = header_h + toolbar_h + col_hdr_h + footer_h + row_gap;
    let max_rows_by_vh = ((vh - safe_margin - fixed_h - banner_height(panel_w, scale) - 8.0 * scale) / (row_h + row_gap)).floor().max(1.0) as usize;
    let vis_cap = page.max_visible_rows.clamp(1, MAX_REVAMP_BROWSER_ROWS).min(max_rows_by_vh);
    let vis_server_count = server_indices.len().min(vis_cap);
    let rows_area_h = if server_indices.is_empty() { empty_h } else { vis_server_count as f32 * (row_h + row_gap) };

    let (full, panel) = menu_frame(b, menu, panel_w, fixed_h + rows_area_h, vw, vh, scale);
    // The list's count is the status text in the toolbar (it knows about filters and pages).
    draw_header(b, panel, pad_x, page, "", scale);

    let mut cy = panel.y + header_h;
    let inner_w = (panel.w - pad_x * 2.0).max(100.0);

    // Toolbar: the Refresh button, and the list's state on the right.
    if let Some(r_idx) = refresh_idx {
        let r_item = &page.items[r_idx];
        let r_sel = page.selected == r_idx && r_item.is_selectable();
        let bh = (32.0 * scale).round();
        let by = cy + ((toolbar_h - bh) * 0.5).round();
        let px = (13.0 * scale).round();
        let lbl = "Refresh list";
        let lw = b.atlas.measure_text(px, lbl).width;
        let bw = (lw + (28.0 * scale).round()).round();
        let r = (t::R_CARD * scale).round();
        if r_item.is_selectable() {
            b.hit(Rect::new(panel.x + pad_x, by, bw, bh), HitTarget::Item(r_idx));
        }
        if r_sel {
            b.push_round_rect(panel.x + pad_x, by, bw, bh, r, SEL_FILL);
            b.push_outline(panel.x + pad_x, by, bw, bh, r, scale.max(1.0), t::SELECT_LINE);
        } else {
            b.push_round_rect(panel.x + pad_x, by, bw, bh, r, t::RAISED);
            b.push_outline(panel.x + pad_x, by, bw, bh, r, scale.max(1.0), t::HAIRLINE);
        }
        let ext = b.atlas.measure_text(px, lbl);
        b.push_text(panel.x + pad_x + (14.0 * scale).round(), by + ((bh - ext.height) * 0.5).round(), px, lbl, if r_sel { t::TEXT } else { t::TEXT2 }, false);
        if !status_text.is_empty() && !server_indices.is_empty() {
            let spx = (12.0 * scale).round();
            let st = b.atlas.truncate_to_width(spx, &status_text, inner_w * 0.5);
            let sext = b.atlas.measure_text(spx, &st);
            b.push_text(panel.right() - pad_x - sext.width, by + ((bh - sext.height) * 0.5).round(), spx, &st, t::MUTED, false);
        }
    }
    cy += toolbar_h;

    // Column headers: SERVER | PLAYERS | PING.
    let col_px = (11.0 * scale).round();
    let has_scroll = server_indices.len() > vis_cap;
    let scroll_pad = if has_scroll { (10.0 * scale).round() } else { 0.0 };
    let name_col_x = panel.x + pad_x + (16.0 * scale).round();
    let ping_col_right = panel.right() - pad_x - (34.0 * scale).round() - scroll_pad;
    let players_col_right = ping_col_right - (120.0 * scale).round();
    let hdr_ext = b.atlas.measure_text(col_px, "SERVER");
    let hdr_y = cy + ((col_hdr_h - hdr_ext.height) * 0.5).floor();
    b.push_text(name_col_x, hdr_y, col_px, "SERVER", t::MUTED, false);
    let pl_w = b.atlas.measure_text(col_px, "PLAYERS").width;
    b.push_text((players_col_right - pl_w).floor(), hdr_y, col_px, "PLAYERS", t::MUTED, false);
    let pg_w = b.atlas.measure_text(col_px, "PING").width;
    b.push_text((ping_col_right - pg_w).floor(), hdr_y, col_px, "PING", t::MUTED, false);
    cy += col_hdr_h + row_gap;

    let rows_start_y = cy;
    if server_indices.is_empty() {
        let msg = if status_text.is_empty() { "No public servers right now" } else { status_text.as_str() };
        let msg_px = (15.0 * scale).round();
        let fitted = b.atlas.truncate_to_width(msg_px, msg, inner_w);
        let ext = b.atlas.measure_text(msg_px, &fitted);
        let my = cy + (22.0 * scale).round();
        b.push_text(panel.x + ((panel.w - ext.width) * 0.5).floor(), my, msg_px, &fitted, t::TEXT2, false);
        let hint = "Host a game, or join a friend by link";
        let hpx = (12.0 * scale).round();
        let hext = b.atlas.measure_text(hpx, hint);
        b.push_text(panel.x + ((panel.w - hext.width) * 0.5).floor(), my + (26.0 * scale).round(), hpx, hint, t::MUTED, false);
        cy += empty_h;
    } else {
        // Scroll window around the selected server row.
        let sel_srv_pos = server_indices.iter().position(|&idx| idx == page.selected).unwrap_or(0);
        let max_srv_off = server_indices.len().saturating_sub(vis_cap);
        let srv_start = if sel_srv_pos >= vis_cap { (sel_srv_pos + 1 - vis_cap).min(max_srv_off) } else { 0 };
        let srv_slice = &server_indices[srv_start..(srv_start + vis_cap).min(server_indices.len())];
        let card_x = panel.x + pad_x;
        let card_w = panel.w - pad_x * 2.0 - scroll_pad;
        let r = (t::R_CARD * scale).round();
        for &item_idx in srv_slice {
            let item = &page.items[item_idx];
            let is_selected = item_idx == page.selected && item.is_selectable();
            if item.is_selectable() {
                b.hit(Rect::new(card_x, cy, card_w, row_h), HitTarget::Item(item_idx));
            }
            if is_selected {
                draw_selection(b, card_x, cy, card_w, row_h, scale);
                b.push_outline(card_x, cy, card_w, row_h, r, scale.max(1.0), t::alpha(t::SELECT, 90));
                let px = (20.0 * scale).round();
                let ext = b.atlas.measure_text(px, "\u{203A}");
                b.push_text(card_x + card_w - (18.0 * scale).round() - ext.width * 0.5, cy + ((row_h - ext.height) * 0.5).round(), px, "\u{203A}", t::SELECT, false);
            } else {
                b.push_round_rect(card_x, cy, card_w, row_h, r, t::RAISED);
            }
            match &item.kind {
                MenuItemKind::ServerRow(entry) => draw_revamp_server_row(b, name_col_x, players_col_right, ping_col_right, cy, row_h, entry, item.enabled, scale),
                _ => {
                    let row_px = (14.0 * scale).round();
                    let col = if is_selected { t::TEXT } else if item.enabled { t::TEXT2 } else { t::DISABLED };
                    let txt = b.atlas.truncate_to_width(row_px, &item.label, (players_col_right - name_col_x - (16.0 * scale).round()).max(60.0));
                    let ext = b.atlas.measure_text(row_px, &txt);
                    b.push_text(name_col_x, cy + ((row_h - ext.height) * 0.5).floor(), row_px, &txt, col, false);
                }
            }
            cy += row_h + row_gap;
        }
        if has_scroll {
            draw_scrollbar(b, panel.right() - pad_x * 0.5 - (2.0 * scale).round(), rows_start_y, (rows_area_h - row_gap).max(12.0), srv_start, vis_cap, server_indices.len(), scale);
        }
    }

    draw_revamp_footer(b, panel, pad_x, cy, footer_h, menu, page, scale);
    full
}

/// Items drawn as toolbar buttons in the two-pane browser, in this order.
const TOOLBAR_IDS: [&str; 5] = ["browser_search", "browser_refresh", "browser_sort", "browser_filters", "browser_quick"];
/// The second toolbar row: which servers (a choice drawn as segments), then quick toggles (0.20.0).
const CHIP_IDS: [&str; 5] = ["browser_view", "bq_space", "bq_version", "bq_password", "bq_ping"];

/// The chip row: the view as segments with counts, then the quick toggles as chips (lit when on).
fn draw_chip_row(b: &mut QuadBuilder<'_>, page: &MenuPage, x0: f32, y: f32, h: f32, scale: f32) {
    let ch = (30.0 * scale).round();
    let cy = y + ((h - ch) * 0.5).round();
    let px = (12.0 * scale).round();
    let pad = (12.0 * scale).round();
    let r = (t::R_CARD * scale).round();
    let text_y = |b: &QuadBuilder<'_>| cy + ((ch - b.atlas.measure_text(px, "Ag").height) * 0.5).round();
    let mut x = x0;
    for id in CHIP_IDS {
        let Some((idx, item)) = page.items.iter().enumerate().find(|(_, i)| i.id == id) else { continue };
        let focus = idx == page.selected && item.is_selectable();
        match &item.kind {
            MenuItemKind::Choice { options, selected } => {
                let widths: Vec<f32> = options.iter().map(|o| (b.atlas.measure_text(px, o).width + pad * 2.0).round()).collect();
                let total: f32 = widths.iter().sum();
                b.push_round_rect(x, cy, total, ch, r, t::RAISED);
                b.push_outline(x, cy, total, ch, r, scale.max(1.0), if focus { t::SELECT_LINE } else { t::HAIRLINE });
                let mut sx = x;
                for (j, (o, w)) in options.iter().zip(&widths).enumerate() {
                    let on = j == *selected;
                    if on {
                        b.push_round_rect(sx + 2.0, cy + 2.0, w - 4.0, ch - 4.0, (r - 2.0).max(2.0), t::SELECT_SOFT);
                    }
                    let ty = text_y(b);
                    b.push_text(sx + pad, ty, px, o, if on { t::ACCENT } else { t::TEXT2 }, false);
                    b.hit(Rect::new(sx, cy, *w, ch), HitTarget::Option { item: idx, option: j });
                    sx += w;
                }
                x += total + (16.0 * scale).round();
            }
            MenuItemKind::Toggle { value, .. } => {
                let check = crate::icons::ui::CHECK;
                let ih = (px * 1.1).round();
                let has_icon = *value && crate::icons::icon_atlas().is_some_and(|a| a.uv(u32::from(check)).is_some());
                let icon_w = if has_icon { ih + (6.0 * scale).round() } else { 0.0 };
                let w = (b.atlas.measure_text(px, &item.label).width + pad * 2.0 + icon_w).round();
                if *value {
                    b.push_round_rect(x, cy, w, ch, r, t::alpha(t::SELECT, 46));
                } else {
                    b.push_round_rect(x, cy, w, ch, r, t::RAISED);
                }
                b.push_outline(x, cy, w, ch, r, scale.max(1.0), if focus { t::SELECT_LINE } else if *value { t::alpha(t::SELECT, 90) } else { t::HAIRLINE });
                if has_icon {
                    b.push_icon_tinted(x + pad, cy + ((ch - ih) * 0.5).round(), ih, u32::from(check), t::SELECT);
                }
                let ty = text_y(b);
                b.push_text(x + pad + icon_w, ty, px, &item.label, if *value { t::TEXT } else { t::TEXT2 }, false);
                b.hit(Rect::new(x, cy, w, ch), HitTarget::Item(idx));
                x += w + (8.0 * scale).round();
            }
            _ => {}
        }
    }
}

/// A toolbar button: `Refresh`, `Sort  ‹ Best ping ›`, `Filters  none ›`. Returns its width.
fn draw_tool_button(b: &mut QuadBuilder<'_>, x: f32, y: f32, h: f32, item: &MenuItem, sel: bool, scale: f32) -> f32 {
    let px = (13.0 * scale).round();
    let pad = (14.0 * scale).round();
    let gap = (8.0 * scale).round();
    let (icon, label) = split_leading_icon(&item.label);
    let value = match &item.kind {
        MenuItemKind::Choice { options, selected } => options.get(*selected).map(|o| if sel { format!("\u{2039} {o} \u{203A}") } else { o.clone() }),
        MenuItemKind::Submenu { .. } => Some(format!("{}  \u{203A}", if item.detail.is_empty() { "none" } else { item.detail.as_str() })),
        // The search box: what was typed (a caret while typing), else the hint.
        MenuItemKind::TextInput(f) => Some(if f.editing {
            format!("{}|", f.value)
        } else if f.value.is_empty() {
            f.placeholder.clone()
        } else {
            f.value.clone()
        }),
        _ => None,
    };
    // Typed search text stays as typed (marked so later measuring and drawing keep it).
    let typed = matches!(&item.kind, MenuItemKind::TextInput(f) if f.editing || !f.value.is_empty());
    let value = value.map(|v| {
        let _raw = typed.then(crate::i18n::raw);
        let v = b.atlas.truncate_to_width(px, &v, 260.0 * scale);
        if typed { crate::i18n::typed(&v) } else { v }
    });
    let ih = (px * 1.3).round();
    let icon_w = icon.filter(|&k| crate::icons::icon_atlas().is_some_and(|a| a.uv(k).is_some())).map_or(0.0, |_| ih + gap);
    let lw = b.atlas.measure_text(px, label).width;
    let vwid = value.as_ref().map_or(0.0, |v| gap + b.atlas.measure_text(px, v).width);
    let w = (pad * 2.0 + icon_w + lw + vwid).round();
    let r = (t::R_CARD * scale).round();
    if sel {
        b.push_round_rect(x, y, w, h, r, SEL_FILL);
        b.push_outline(x, y, w, h, r, scale.max(1.0), t::SELECT_LINE);
    } else {
        b.push_round_rect(x, y, w, h, r, t::RAISED);
        b.push_outline(x, y, w, h, r, scale.max(1.0), t::HAIRLINE);
    }
    let mut tx = x + pad;
    if let Some(key) = icon.filter(|_| icon_w > 0.0) {
        b.push_icon_tinted(tx, y + ((h - ih) * 0.5).round(), ih, key, if sel { t::ACCENT } else { t::MUTED });
        tx += icon_w;
    }
    let ty = y + ((h - b.atlas.measure_text(px, "Ag").height) * 0.5).round();
    b.push_text(tx, ty, px, label, if sel { t::TEXT } else { t::TEXT2 }, false);
    if let Some(v) = value {
        b.push_text(tx + lw + gap, ty, px, &v, if sel { t::ACCENT } else { t::MUTED }, false);
    }
    w
}

/// The two-pane Server Browser (0.20.0): toolbar (refresh, sort, filters, list state), the list
/// on the left, and on the right everything about the selected server, or the news.
fn layout_server_browser_split(b: &mut QuadBuilder<'_>, menu: &Menu, page: &MenuPage, vw: f32, vh: f32, scale: f32) -> Rect {
    let safe_margin = (24.0 * scale).round();
    // Its own place and size (Settings > Screen), centered by default (0.20.0 test).
    let size = f32::from(menu.browser_size_pct.clamp(60, 100)) / 100.0;
    let panel_w = (1240.0 * size * scale).round().min((vw - safe_margin * 2.0).max(480.0));
    let placed = Menu { placement: MenuPlacement::new(menu.browser_anchor, 0, 0), ..menu.clone() };
    let menu = &placed;
    let pad_x = (24.0 * scale).round();
    let header_h = (66.0 * scale).round();
    let toolbar_h = (60.0 * scale).round();
    let chips_h = (44.0 * scale).round();
    let col_hdr_h = (26.0 * scale).round();
    let row_h = (64.0 * scale).round();
    let row_gap = (6.0 * scale).round();
    let footer_h = (46.0 * scale).round();
    let detail_min = (560.0 * scale).round();

    let status_text = page.items.iter().find(|i| i.id == "browser_status" || i.id == "browser_empty").map(|i| i.label.clone()).unwrap_or_default();
    let row_indices: Vec<usize> = page
        .items
        .iter()
        .enumerate()
        .filter(|(_, i)| !TOOLBAR_IDS.contains(&i.id.as_str()) && !CHIP_IDS.contains(&i.id.as_str()) && !matches!(i.id.as_str(), "browser_status" | "browser_empty"))
        .map(|(i, _)| i)
        .collect();

    let fixed_h = header_h + toolbar_h + chips_h + footer_h + pad_x * 0.5;
    let avail = vh - safe_margin - fixed_h - banner_height(panel_w, scale) - (64.0 * scale).round();
    let vis_cap = ((avail - col_hdr_h) / (row_h + row_gap)).floor().max(1.0) as usize;
    let vis_cap = page.max_visible_rows.clamp(1, MAX_REVAMP_BROWSER_ROWS).min(vis_cap);
    let vis_n = row_indices.len().min(vis_cap);
    let body_h = (col_hdr_h + vis_n as f32 * (row_h + row_gap)).max(detail_min).min(avail.max(detail_min * 0.6));

    let (full, panel) = menu_frame(b, menu, panel_w, fixed_h + body_h, vw, vh, scale);
    let readout = if menu.news.installed.is_empty() { String::new() } else { format!("Vice Link v{}", menu.news.installed.trim_start_matches(['v', 'V'])) };
    draw_header(b, panel, pad_x, page, &readout, scale);
    let inner_w = panel.w - pad_x * 2.0;
    let x0 = panel.x + pad_x;

    // Toolbar.
    let mut cy = panel.y + header_h;
    let bh = (34.0 * scale).round();
    let by = cy + ((toolbar_h - bh) * 0.5).round();
    let mut bx = x0;
    for id in TOOLBAR_IDS {
        if let Some((idx, item)) = page.items.iter().enumerate().find(|(_, i)| i.id == id) {
            let bw = draw_tool_button(b, bx, by, bh, item, idx == page.selected && item.is_selectable(), scale);
            if item.is_selectable() {
                b.hit(Rect::new(bx, by, bw, bh), HitTarget::Item(idx));
            }
            bx += bw + (10.0 * scale).round();
        }
    }
    if !status_text.is_empty() {
        let spx = (13.0 * scale).round();
        let st = b.atlas.truncate_to_width(spx, &status_text, (x0 + inner_w - bx - (12.0 * scale).round()).max(40.0));
        let ext = b.atlas.measure_text(spx, &st);
        b.push_text(x0 + inner_w - ext.width, by + ((bh - ext.height) * 0.5).round(), spx, &st, t::MUTED, false);
    }
    cy += toolbar_h;
    draw_chip_row(b, page, x0, cy - (8.0 * scale).round(), chips_h, scale);
    cy += chips_h;

    // Left: the list.
    // 60/40: the list is the bigger side (0.20.0 test).
    let list_w = (inner_w * 0.60).round();
    let gap = (18.0 * scale).round();
    let has_scroll = row_indices.len() > vis_cap;
    let scroll_pad = if has_scroll { (10.0 * scale).round() } else { 0.0 };
    let card_w = list_w - scroll_pad;
    let name_col_x = x0 + (16.0 * scale).round();
    let ping_col_right = x0 + card_w - (30.0 * scale).round();
    let players_col_right = ping_col_right - (104.0 * scale).round();
    let col_px = (11.0 * scale).round();
    let hdr_y = cy + ((col_hdr_h - b.atlas.measure_text(col_px, "SERVER").height) * 0.5).floor();
    b.push_text(name_col_x, hdr_y, col_px, "SERVER", t::MUTED, false);
    for (label, right) in [("PLAYERS", players_col_right), ("PING", ping_col_right)] {
        let w = b.atlas.measure_text(col_px, label).width;
        b.push_text((right - w).floor(), hdr_y, col_px, label, t::MUTED, false);
    }
    let rows_y = cy + col_hdr_h;
    let rows_bottom = cy + body_h;
    let mut ry = rows_y;
    if row_indices.is_empty() {
        let msg = if status_text.is_empty() { "No public servers right now" } else { status_text.as_str() };
        let mpx = (15.0 * scale).round();
        let m = b.atlas.truncate_to_width(mpx, msg, list_w);
        let ext = b.atlas.measure_text(mpx, &m);
        let my = rows_y + (40.0 * scale).round();
        b.push_text(x0 + ((list_w - ext.width) * 0.5).floor(), my, mpx, &m, t::TEXT2, false);
        let hint = "Host a game, or join a friend by link";
        let hpx = (12.0 * scale).round();
        let hext = b.atlas.measure_text(hpx, hint);
        b.push_text(x0 + ((list_w - hext.width) * 0.5).floor(), my + (26.0 * scale).round(), hpx, hint, t::MUTED, false);
    } else {
        let sel_pos = row_indices.iter().position(|&i| i == page.selected).unwrap_or(0);
        let max_off = row_indices.len().saturating_sub(vis_cap);
        let start = if sel_pos >= vis_cap { (sel_pos + 1 - vis_cap).min(max_off) } else { 0 };
        let r = (t::R_CARD * scale).round();
        for &idx in &row_indices[start..(start + vis_cap).min(row_indices.len())] {
            let item = &page.items[idx];
            let is_sel = idx == page.selected && item.is_selectable();
            if item.is_selectable() {
                b.hit(Rect::new(x0, ry, card_w, row_h), HitTarget::Item(idx));
            }
            if is_sel {
                draw_selection(b, x0, ry, card_w, row_h, scale);
                b.push_outline(x0, ry, card_w, row_h, r, scale.max(1.0), t::alpha(t::SELECT, 90));
                let px = (20.0 * scale).round();
                let ext = b.atlas.measure_text(px, "\u{203A}");
                b.push_text(x0 + card_w - (16.0 * scale).round() - ext.width * 0.5, ry + ((row_h - ext.height) * 0.5).round(), px, "\u{203A}", t::SELECT, false);
            } else {
                b.push_round_rect(x0, ry, card_w, row_h, r, t::RAISED);
            }
            match &item.kind {
                MenuItemKind::ServerRow(entry) => {
                    draw_revamp_server_row(b, name_col_x, players_col_right, ping_col_right, ry + (3.0 * scale).round(), row_h - (6.0 * scale).round(), entry, item.enabled, scale);
                    // The star, left of the players: a click stars or unstars without joining.
                    let sw = (26.0 * scale).round();
                    let sx = players_col_right - (104.0 * scale).round();
                    let lit = entry.details.favourite;
                    if lit || is_sel {
                        draw_star(b, sx, ry + ((row_h - sw) * 0.5).round(), sw, if lit { t::WARN } else { t::MUTED }, scale);
                    }
                    if item.is_selectable() {
                        b.hit(Rect::new(sx - (4.0 * scale).round(), ry, sw + (8.0 * scale).round(), row_h), HitTarget::Star(idx));
                    }
                }
                _ => {
                    let px = (14.0 * scale).round();
                    let col = if is_sel { t::TEXT } else if item.enabled { t::TEXT2 } else { t::DISABLED };
                    let txt = b.atlas.truncate_to_width(px, &item.label, card_w - (40.0 * scale).round());
                    let ext = b.atlas.measure_text(px, &txt);
                    b.push_text(name_col_x, ry + ((row_h - ext.height) * 0.5).floor(), px, &txt, col, false);
                }
            }
            ry += row_h + row_gap;
        }
        if has_scroll {
            draw_scrollbar(b, x0 + list_w - (4.0 * scale).round(), rows_y, (vis_cap as f32 * (row_h + row_gap) - row_gap).max(12.0), start, vis_cap, row_indices.len(), scale);
        } else if rows_bottom - ry > (60.0 * scale).round() {
            // A short list says it is all there is instead of leaving a hole.
            let hpx = (12.0 * scale).round();
            let hint = "That's every server. Refresh to look again.";
            let ext = b.atlas.measure_text(hpx, hint);
            b.push_text(x0 + ((list_w - ext.width) * 0.5).floor(), ry + (14.0 * scale).round(), hpx, hint, t::MUTED, false);
        }
    }

    // Right: the selected server, or the news.
    let dx = x0 + list_w + gap;
    let dw = x0 + inner_w - dx;
    let card = Rect::new(dx, cy, dw, body_h);
    let r = (12.0 * scale).round();
    b.push_gradient(card.x, card.y, card.w, card.h, r, Rgba::new(255, 255, 255, 16), Rgba::new(255, 255, 255, 6));
    b.push_outline(card.x, card.y, card.w, card.h, r, scale.max(1.0), t::HAIRLINE);
    match page.selected_item().map(|i| &i.kind) {
        Some(MenuItemKind::ServerRow(e)) => draw_server_detail(b, card, e, scale),
        _ => {
            draw_news(b, card, &menu.news, menu.news_scroll, scale);
            b.hit(card, HitTarget::News);
        }
    }

    draw_revamp_footer(b, panel, pad_x, panel.y + panel.h - footer_h, footer_h, menu, page, scale);
    full
}

/// Pushes `text` wrapped to `w` from `y`, at most `max_lines` lines (the last one cut with "...").
/// Returns the y under it.
#[allow(clippy::too_many_arguments)]
fn push_wrapped(b: &mut QuadBuilder<'_>, x: f32, y: f32, w: f32, px: f32, line_h: f32, text: &str, max_lines: usize, color: Rgba) -> f32 {
    let lines = b.atlas.wrap_text(px, text, w);
    let mut y = y;
    for (i, line) in lines.iter().take(max_lines).enumerate() {
        let line = if i + 1 == max_lines && lines.len() > max_lines { b.atlas.truncate_to_width(px, &format!("{line} \u{2026}"), w) } else { line.clone() };
        b.push_text(x, y, px, &line, color, false);
        y += line_h;
    }
    y
}

/// A wide button with a key cap: `[Enter] Join`. Returns its width.
#[allow(clippy::too_many_arguments)]
fn draw_key_button(b: &mut QuadBuilder<'_>, x: f32, y: f32, h: f32, key: &str, label: &str, primary: bool, enabled: bool, scale: f32) -> f32 {
    let px = (14.0 * scale).round();
    let kpx = (12.0 * scale).round();
    let pad = (16.0 * scale).round();
    let cap_h = (22.0 * scale).round();
    let kw = b.atlas.measure_text(kpx, key).width + (14.0 * scale).round();
    let lw = b.atlas.measure_text(px, label).width;
    let w = (pad * 2.0 + kw.max(cap_h) + (10.0 * scale).round() + lw).round();
    let r = (t::R_CARD * scale).round();
    let (fill, text_col) = if !enabled { (t::RAISED, t::DISABLED) } else if primary { (t::ACCENT, t::ON_ACCENT) } else { (t::RAISED_HI, t::TEXT) };
    if primary && enabled {
        // The design's one warm primary button: pink to coral, with the pink glow.
        b.push_shadow(x, y, w, h, h * 0.5, (14.0 * scale).round(), 0.0, t::alpha(t::VL_PINK, 110));
        b.push_hgradient(x, y, w, h, h * 0.5, t::GRAD_CTA.0, t::GRAD_CTA.1, false);
    } else {
        b.push_round_rect(x, y, w, h, r, fill);
    }
    if !primary || !enabled {
        b.push_outline(x, y, w, h, r, scale.max(1.0), t::HAIRLINE);
    }
    let cap_y = y + ((h - cap_h) * 0.5).round();
    let cw = if primary && enabled {
        // Dark cap on the rose button.
        let cw = kw.max(cap_h).round();
        b.push_round_rect(x + pad, cap_y, cw, cap_h, (5.0 * scale).round(), Rgba::new(34, 10, 22, 70));
        let ext = b.atlas.measure_text(kpx, key);
        b.push_text((x + pad + (cw - ext.width) * 0.5).round(), (cap_y + (cap_h - ext.height) * 0.5).round(), kpx, key, t::ON_ACCENT, false);
        cw
    } else {
        t::key_cap(b, x + pad, cap_y, cap_h, kpx, key, false, scale, if enabled { 255 } else { 120 })
    };
    let ext = b.atlas.measure_text(px, label);
    b.push_text(x + pad + cw + (10.0 * scale).round(), y + ((h - ext.height) * 0.5).round(), px, label, text_col, false);
    w
}

/// Right panel with a server selected: everything the list knows about it, Join and Copy.
fn draw_server_detail(b: &mut QuadBuilder<'_>, card: Rect, e: &ServerEntry, scale: f32) {
    let d = &e.details;
    let pad = (24.0 * scale).round();
    let x = card.x + pad;
    let w = card.w - pad * 2.0;
    let mut y = card.y + pad;

    // Head: the server's logo (or its initial), bigger than in the list, the name, the host
    // and the version.
    let badge = (72.0 * scale).round();
    draw_server_logo(b, x, y, badge, e, scale);
    let tx = x + badge + (16.0 * scale).round();
    let tw = (x + w - tx).max(60.0);
    let name_px = (26.0 * scale).round();
    let name = b.atlas.truncate_to_width(name_px, &e.name, tw);
    let head_y = y + ((badge - (56.0 * scale).round()) * 0.5).round();
    b.push_text(tx, head_y - (1.0 * scale).round(), name_px, &name, t::TEXT, false);
    let spx = (13.0 * scale).round();
    let chip_h = (20.0 * scale).round();
    let line2 = head_y + (36.0 * scale).round();
    let mut cx = tx;
    if !e.host_name.is_empty() {
        let host = format!("{} Hosted by {}", crate::icons::icon_char(crate::icons::ui::PERSON), e.host_name);
        let host = truncate_with_icons(b, spx, &host, tw * 0.55);
        b.push_text_with_icons(cx, line2 + ((chip_h - b.atlas.measure_text(spx, "Ag").height) * 0.5).round(), spx, &host, t::TEXT2);
        cx += b.measure_with_icons(spx, &host) + (12.0 * scale).round();
    }
    let cpx = (12.0 * scale).round();
    if d.coop {
        cx += t::chip(b, cx, line2, chip_h, cpx, "Co-op Story", t::ACCENT, scale) + (6.0 * scale).round();
    }
    if !e.mp_version.is_empty() {
        let v = format!("v{}", e.mp_version.trim_start_matches(['v', 'V']));
        t::chip(b, cx, line2, chip_h, cpx, &v, if e.version_mismatch { t::BAD } else { t::GOOD }, scale);
    }
    y += badge + (18.0 * scale).round();

    // Can I join? The badge's word and its whole reason, in its colour.
    let level_col = match e.badge_level {
        0 => t::GOOD,
        1 => t::WARN,
        _ => t::BAD,
    };
    let state = match e.badge_level {
        0 => "Can join",
        1 => "Joins, with limits",
        _ if d.cannot_join => "Can't join",
        _ => "Can't join as is",
    };
    let rpx = (13.0 * scale).round();
    let line_h = (19.0 * scale).round();
    let reason = if d.reason.is_empty() || d.reason == e.badge { String::new() } else { d.reason.clone() };
    let reason_lines = b.atlas.wrap_text(rpx, &reason, w - (28.0 * scale).round()).len().min(2);
    let box_h = (40.0 * scale).round() + reason_lines as f32 * line_h;
    b.push_round_rect(x, y, w, box_h, (t::R_CARD * scale).round(), t::alpha(level_col, 24));
    b.push_round_rect(x, y + (8.0 * scale).round(), (3.0 * scale).round().max(2.0), box_h - (16.0 * scale).round(), 1.5 * scale, level_col);
    let hpx = (15.0 * scale).round();
    b.push_text(x + (14.0 * scale).round(), y + (11.0 * scale).round(), hpx, state, level_col, false);
    if !e.badge.is_empty() && e.badge_level > 0 {
        let sw = b.atlas.measure_text(hpx, state).width;
        let bw = t::chip_width(b, cpx, &e.badge, scale);
        if sw + bw + (40.0 * scale).round() < w {
            t::chip(b, x + w - bw - (12.0 * scale).round(), y + (10.0 * scale).round(), chip_h, cpx, &e.badge, level_col, scale);
        }
    }
    push_wrapped(b, x + (14.0 * scale).round(), y + (34.0 * scale).round(), w - (28.0 * scale).round(), rpx, line_h, &reason, 2, t::TEXT2);
    y += box_h + (16.0 * scale).round();

    // What the owner wrote, then the tags.
    let btn_h = (42.0 * scale).round();
    let btn_y = card.bottom() - pad - btn_h;
    if !d.description.is_empty() {
        y = push_wrapped(b, x, y, w, (15.0 * scale).round(), (22.0 * scale).round(), &d.description, 3, t::TEXT2) + (10.0 * scale).round();
    }
    if !d.tags.is_empty() {
        let mut tx = x;
        for tag in &d.tags {
            let tw = t::chip_width(b, cpx, tag, scale);
            if tx + tw > x + w {
                break;
            }
            tx += t::chip(b, tx, y, chip_h, cpx, tag, t::TEXT2, scale) + (6.0 * scale).round();
        }
        y += chip_h + (16.0 * scale).round();
    }

    // Quick stats: six tiles, three a row (caption, value, an optional small line).
    let gap = (8.0 * scale).round();
    let col_w = ((w - gap * 2.0) / 3.0).floor();
    let cap_px = (11.0 * scale).round();
    let val_px = (17.0 * scale).round();
    let sub_px = (11.0 * scale).round();
    let tile_h = (64.0 * scale).round();
    let tpad = (10.0 * scale).round();
    let dash = || "\u{2014}".to_owned();
    let ping = if e.ping_ms > 0 { format!("{} ms", e.ping_ms) } else if d.ping_note.is_empty() { dash() } else { d.ping_note.clone() };
    let peak = d.peak_today.filter(|&p| p > 0).map(|p| format!("peak {p} today")).unwrap_or_default();
    let (pvp, pvp_col) = match d.pvp {
        Some(true) => ("On".to_owned(), t::WARN),
        Some(false) => ("Off".to_owned(), t::TEXT),
        None => (dash(), t::MUTED),
    };
    let (conn, conn_col) = if d.lan {
        ("Your network", t::CYAN)
    } else if e.uses_tunnel {
        ("IP hidden", t::INFO)
    } else {
        ("Direct", t::TEXT)
    };
    let tiles: [(&str, String, Rgba, String); 6] = [
        ("PING", ping, if e.ping_ms > 0 { t::TEXT } else { t::MUTED }, d.ping_range.clone()),
        ("PLAYERS", format!("{} / {}", e.players, e.max_players), if e.is_full { t::WARN } else { t::TEXT }, peak),
        ("UP FOR", if d.uptime.is_empty() { dash() } else { d.uptime.clone() }, t::TEXT, String::new()),
        ("PVP", pvp, pvp_col, String::new()),
        ("WORLD", if d.world.is_empty() { dash() } else { d.world.clone() }, if d.world.is_empty() { t::MUTED } else { t::TEXT }, String::new()),
        ("CONNECTION", conn.to_owned(), conn_col, String::new()),
    ];
    for (i, (cap, val, col, sub)) in tiles.iter().enumerate() {
        let fx = x + (i % 3) as f32 * (col_w + gap);
        let fy = y + (i / 3) as f32 * (tile_h + gap);
        b.push_round_rect(fx, fy, col_w, tile_h, (t::R_CARD * scale).round(), t::RAISED);
        let ix = fx + tpad;
        let iw = col_w - tpad * 2.0;
        b.push_text(ix, fy + (8.0 * scale).round(), cap_px, cap, t::MUTED, false);
        let mut vx = ix;
        let vy = fy + (23.0 * scale).round();
        if *cap == "PING" && e.ping_ms > 0 {
            let full = (13.0 * scale).round();
            vx += t::signal_bars(b, ix, vy + (17.0 * scale).round(), full, crate::model::ping_bars(e.ping_ms), t::ping_color(e.ping_ms), scale) + (7.0 * scale).round();
        }
        // A long word ("Shared people", "Your network") steps down a size before it is cut.
        let avail = iw - (vx - ix);
        let px = if b.atlas.measure_text(val_px, val).width > avail { (13.0 * scale).round() } else { val_px };
        let v = b.atlas.truncate_to_width(px, val, avail);
        b.push_text(vx, vy + (val_px - px) * 0.6, px, &v, *col, false);
        if *cap == "PLAYERS" && e.max_players > 0 {
            let vw = b.atlas.measure_text(px, &v).width;
            let bx = vx + vw + (8.0 * scale).round();
            let bw = (ix + iw - bx).min(60.0 * scale);
            if bw > 12.0 * scale {
                let bar_h = (4.0 * scale).round().max(2.0);
                let fill = (f32::from(e.players) / f32::from(e.max_players)).clamp(0.0, 1.0);
                let byy = vy + (9.0 * scale).round();
                b.push_round_rect(bx, byy, bw, bar_h, bar_h * 0.5, t::BAR_OFF);
                if fill > 0.0 {
                    b.push_round_rect(bx, byy, (bw * fill).round().max(bar_h), bar_h, bar_h * 0.5, if e.is_full { t::WARN } else { t::CYAN });
                }
            }
        }
        if !sub.is_empty() {
            let st = b.atlas.truncate_to_width(sub_px, sub, iw);
            b.push_text(ix, fy + (46.0 * scale).round(), sub_px, &st, t::MUTED, false);
        }
    }
    y += tile_h * 2.0 + gap + (14.0 * scale).round();

    // Who is playing (from the server's own answer), at most two lines.
    let lpx = (13.0 * scale).round();
    let lh = (20.0 * scale).round();
    if !d.player_names.is_empty() && y + lh * 2.0 < btn_y {
        b.push_text(x, y, cap_px, "IN THIS SESSION", t::MUTED, false);
        y += (17.0 * scale).round();
        let more = usize::from(e.players).saturating_sub(d.player_names.len());
        let mut names = d.player_names.join("  \u{00B7}  ");
        if more > 0 {
            names.push_str(&format!("  +{more} more"));
        }
        y = push_wrapped(b, x, y, w, lpx, lh, &names, 2, t::TEXT2) + (8.0 * scale).round();
    }

    // Requirements and the website, one line each.
    let mut lines: Vec<(u8, String, Rgba)> = Vec::new();
    if d.coop {
        lines.push((crate::icons::ui::GANGS, "Co-op Story: pick Jason, Lucia or your own character".to_owned(), t::ACCENT));
    }
    if d.password {
        lines.push((crate::icons::ui::LOCK, "Locked: Enter asks for the password".to_owned(), t::WARN));
    }
    if d.requires_account {
        lines.push((crate::icons::ui::SHIELD, "Needs an account on this server (sign in after you join)".to_owned(), t::WARN));
    }
    if d.mods_count > 0 {
        let n = d.mods_count;
        lines.push((crate::icons::ui::BRIEF, format!("{n} mod{} needed", if n == 1 { "" } else { "s" }), t::WARN));
    }
    if !d.website.is_empty() {
        lines.push((crate::icons::ui::BRIEF, d.website.clone(), t::INFO));
    }
    if !e.address.is_empty() {
        lines.push((crate::icons::ui::LOCATION, e.address.clone(), t::TEXT2));
    }
    let lh = (24.0 * scale).round();
    for (icon, text, col) in lines {
        if y + lh > btn_y - (8.0 * scale).round() {
            break;
        }
        let text = format!("{}  {text}", crate::icons::icon_char(icon));
        let text = truncate_with_icons(b, lpx, &text, w);
        b.push_text_with_icons(x, y, lpx, &text, col);
        y += lh;
    }

    // Join and Copy.
    let join = if d.cannot_join { "Can't join" } else if d.password { "Join with password" } else { "Join" };
    let jw = draw_key_button(b, x, btn_y, btn_h, "Enter", join, true, !d.cannot_join, scale);
    let copy = if e.uses_tunnel { "Copy link" } else { "Copy address" };
    draw_key_button(b, x + jw + (12.0 * scale).round(), btn_y, btn_h, "\u{203A}", copy, false, true, scale);
}

/// Right panel with nothing selected: the version and what is new (from the news feed, or the
/// text that came with this version when it could not be loaded).
fn draw_news(b: &mut QuadBuilder<'_>, card: Rect, news: &crate::model::NewsFeed, scroll: usize, scale: f32) {
    let pad = (24.0 * scale).round();
    let x = card.x + pad;
    let w = card.w - pad * 2.0;
    let mut y = card.y + pad;
    b.push_text(x, y, (11.0 * scale).round(), "VICE LINK", t::ACCENT, false);
    let cpx = (12.0 * scale).round();
    let chip_h = (22.0 * scale).round();
    if !news.installed.is_empty() {
        let (label, col) = if news.update_available() {
            (format!("v{} available", news.latest.trim_start_matches(['v', 'V'])), t::WARN)
        } else if news.latest.is_empty() {
            (format!("v{}", news.installed.trim_start_matches(['v', 'V'])), t::TEXT2)
        } else {
            ("Up to date".to_owned(), t::GOOD)
        };
        let cw = t::chip_width(b, cpx, &label, scale);
        t::chip(b, x + w - cw, y - (2.0 * scale).round(), chip_h, cpx, &label, col, scale);
    }
    y += (18.0 * scale).round();
    b.push_text(x, y, (28.0 * scale).round(), "What's new", t::TEXT, false);
    y += (48.0 * scale).round();

    if !news.error.is_empty() {
        let h = (54.0 * scale).round();
        b.push_round_rect(x, y, w, h, (t::R_CARD * scale).round(), t::alpha(t::WARN, 22));
        b.push_text(x + (14.0 * scale).round(), y + (9.0 * scale).round(), (14.0 * scale).round(), "Could not load the news", t::WARN, false);
        let why = b.atlas.truncate_to_width((12.0 * scale).round(), &news.error, w - (28.0 * scale).round());
        b.push_text(x + (14.0 * scale).round(), y + (30.0 * scale).round(), (12.0 * scale).round(), &why, t::TEXT2, false);
        y += h + (14.0 * scale).round();
    }

    let hint_y = card.bottom() - pad - (18.0 * scale).round();
    let limit = hint_y - (16.0 * scale).round();
    let tpx = (17.0 * scale).round();
    let dpx = (12.0 * scale).round();
    let lpx = (13.0 * scale).round();
    let lh = (19.0 * scale).round();
    let mut drew_image = false;
    let skip = scroll.min(news.items.len().saturating_sub(1));
    for (n, item) in news.items.iter().enumerate().skip(skip) {
        let n = n - skip;
        if y + (48.0 * scale).round() > limit {
            break;
        }
        if n > 0 {
            b.push_rect(x, y, w, scale.round().max(1.0), t::DIVIDER);
            y += (14.0 * scale).round();
        }
        // The newest item with a picture shows it full width (16:9), once.
        if let Some(key) = item.image.filter(|&k| !drew_image && crate::icons::icon_atlas().is_some_and(|a| a.uv(k).is_some())) {
            let ih = (w * 9.0 / 16.0).round();
            if y + ih + (60.0 * scale).round() <= limit {
                b.push_image_cover(x, y, w, ih, (t::R_CARD * scale).round(), key);
                b.push_outline(x, y, w, ih, (t::R_CARD * scale).round(), scale.max(1.0), t::HAIRLINE);
                y += ih + (14.0 * scale).round();
                drew_image = true;
            }
        }
        let date_w = b.atlas.measure_text(dpx, &item.date).width;
        let title = b.atlas.truncate_to_width(tpx, &item.title, w - date_w - (16.0 * scale).round());
        b.push_text(x, y, tpx, &title, t::TEXT, false);
        b.push_text(x + w - date_w, y + (4.0 * scale).round(), dpx, &item.date, t::MUTED, false);
        y += (28.0 * scale).round();
        let bullet_w = (16.0 * scale).round();
        'lines: for line in &item.lines {
            for (i, part) in b.atlas.wrap_text(lpx, line, w - bullet_w).iter().enumerate() {
                if y + lh > limit {
                    break 'lines;
                }
                if i == 0 {
                    b.push_round_rect(x + (2.0 * scale).round(), y + (7.0 * scale).round(), (5.0 * scale).round(), (5.0 * scale).round(), 2.5 * scale, t::ACCENT);
                }
                b.push_text(x + bullet_w, y, lpx, part, t::TEXT2, false);
                y += lh;
            }
        }
        y += (12.0 * scale).round();
    }

    let hpx = (13.0 * scale).round();
    let hint = format!("{} Pick a server on the left to see everything about it", crate::icons::icon_char(crate::icons::ui::ARROW));
    b.push_text_with_icons(x, hint_y, hpx, &hint, t::MUTED);
}

/// The favourite star: the atlas icon, or a drawn `*` without icons.
fn draw_star(b: &mut QuadBuilder<'_>, x: f32, y: f32, h: f32, color: Rgba, scale: f32) {
    let key = u32::from(crate::icons::ui::STAR);
    if crate::icons::icon_atlas().is_some_and(|a| a.uv(key).is_some()) {
        let ih = (h * 0.72).round();
        b.push_icon_tinted(x + ((h - ih) * 0.5).round(), y + ((h - ih) * 0.5).round(), ih, key, color);
    } else {
        let px = (20.0 * scale).round();
        let ext = b.atlas.measure_text(px, "*");
        b.push_text(x + ((h - ext.width) * 0.5).round(), y + ((h - ext.height) * 0.5).round(), px, "*", color, false);
    }
}

/// A server's logo in a `size` square (its picture once fetched and on the GPU, else the
/// name's first letter or digit on a tinted tile).
fn draw_server_logo(b: &mut QuadBuilder<'_>, x: f32, y: f32, size: f32, e: &ServerEntry, scale: f32) {
    if size <= 0.0 {
        return;
    }
    let r = (size * 0.22).round();
    match e.logo.filter(|&k| crate::icons::icon_atlas().is_some_and(|a| a.uv(k).is_some())) {
        Some(key) => {
            b.push_round_rect(x, y, size, size, r, t::SURFACE_2);
            b.push_image_cover(x, y, size, size, r, key);
        }
        None => {
            b.push_round_rect(x, y, size, size, r, t::alpha(t::SELECT, 44));
            let initial = e.name.chars().find(|c| c.is_alphanumeric()).map_or('#', |c| c.to_uppercase().next().unwrap_or(c)).to_string();
            let px = (size * 0.45).round();
            let ext = b.atlas.measure_text(px, &initial);
            b.push_text((x + (size - ext.width) * 0.5).round(), (y + (size - ext.height) * 0.5).round(), px, &initial, t::ACCENT, false);
        }
    }
    b.push_outline(x, y, size, size, r, scale.max(1.0), t::HAIRLINE);
}

/// One server card's contents: name and version chip, a line of facts as chips, the players
/// with a fill bar, and the ping with signal bars.
#[allow(clippy::too_many_arguments)]
fn draw_revamp_server_row(b: &mut QuadBuilder<'_>, name_col_x: f32, players_col_right: f32, ping_col_right: f32, y: f32, row_h: f32, entry: &ServerEntry, enabled: bool, scale: f32) {
    // The server's logo (or its initial) before both lines (0.24.0).
    let logo = (40.0 * scale).round().min(row_h - (12.0 * scale).round()).max(0.0);
    draw_server_logo(b, name_col_x, y + ((row_h - logo) * 0.5).round(), logo, entry, scale);
    let name_col_x = name_col_x + logo + (12.0 * scale).round();
    let primary_col = if enabled { t::TEXT } else { t::MUTED };
    let name_px = (15.0 * scale).round();
    let sub_px = (11.5 * scale).round();
    // Room for the players and the star (0.20.0).
    let name_max_w = (players_col_right - name_col_x - (112.0 * scale).round()).max(80.0);

    // Line 1: the name, then the server's version (green = ours, red = another one).
    let ver_tag = (!entry.mp_version.is_empty()).then(|| {
        let v = entry.mp_version.trim_start_matches(['v', 'V']);
        if entry.version_mismatch { format!("v{v} \u{00B7} can't join") } else { format!("v{v}") }
    });
    let chip_h = (18.0 * scale).round();
    let ver_w = ver_tag.as_deref().map_or(0.0, |tag| t::chip_width(b, sub_px, tag, scale) + (10.0 * scale).round());
    let line1_y = y + (9.0 * scale).round();
    let name_x = name_col_x;
    let title = b.atlas.truncate_to_width(name_px, &entry.name, (name_max_w - ver_w - (name_x - name_col_x)).max(60.0));
    b.push_text(name_x, line1_y, name_px, &title, primary_col, false);
    if let Some(tag) = ver_tag.as_deref() {
        let col = if entry.version_mismatch { t::BAD } else { t::GOOD };
        let tx = name_x + b.atlas.measure_text(name_px, &title).width + (10.0 * scale).round();
        t::chip(b, tx, line1_y + (1.0 * scale).round(), chip_h, sub_px, tag, col, scale);
    }

    // Line 2: host, then chips (transport, region, full).
    let line2_y = y + (32.0 * scale).round();
    let mut x = name_col_x;
    let gap = (6.0 * scale).round();
    if !entry.host_name.is_empty() {
        let host = format!("{}{}", crate::icons::icon_char(crate::icons::ui::PERSON), entry.host_name);
        let host = truncate_with_icons(b, sub_px, &host, (name_max_w * 0.4).max(60.0));
        let ext_h = b.atlas.measure_text(sub_px, "Ag").height;
        b.push_text_with_icons(x, line2_y + ((chip_h - ext_h) * 0.5).round(), sub_px, &host, t::TEXT2);
        x += b.measure_with_icons(sub_px, &host) + (10.0 * scale).round();
    }
    let mut chips: Vec<(&str, Rgba)> = Vec::new();
    if entry.details.coop {
        chips.push(("Co-op", t::ACCENT));
    }
    if entry.details.lan {
        chips.push(("LAN", t::CYAN));
    }
    if !entry.badge.is_empty() {
        chips.push((entry.badge.as_str(), match entry.badge_level { 0 => t::GOOD, 1 => t::WARN, _ => t::BAD }));
    }
    chips.push(if entry.uses_tunnel { ("IP hidden", t::INFO) } else { ("Direct", t::MUTED) });
    if !entry.region.is_empty() {
        chips.push((entry.region.as_str(), t::MUTED));
    }
    // The compatibility badge may already say "Full".
    if entry.is_full && entry.badge != "Full" {
        chips.push(("Full", t::WARN));
    }
    for (label, col) in chips {
        let w = t::chip_width(b, sub_px, label, scale);
        if x + w > name_col_x + name_max_w {
            break;
        }
        t::chip(b, x, line2_y, chip_h, sub_px, label, col, scale);
        x += w + gap;
    }

    // Players: "12 / 32" and a fill bar under it.
    let players_str = format!("{} / {}", entry.players, entry.max_players);
    let pext = b.atlas.measure_text(name_px, &players_str);
    let py = y + (12.0 * scale).round();
    let pcol = if entry.is_full { t::WARN } else { primary_col };
    b.push_text((players_col_right - pext.width).floor(), py, name_px, &players_str, pcol, false);
    let bar_w = (64.0 * scale).round();
    let bar_h = (4.0 * scale).round().max(2.0);
    let bar_x = (players_col_right - bar_w).floor();
    let bar_y = y + row_h - (16.0 * scale).round();
    let fill = if entry.max_players == 0 { 0.0 } else { (f32::from(entry.players) / f32::from(entry.max_players)).clamp(0.0, 1.0) };
    b.push_round_rect(bar_x, bar_y, bar_w, bar_h, bar_h * 0.5, t::BAR_OFF);
    if fill > 0.0 {
        b.push_round_rect(bar_x, bar_y, (bar_w * fill).round().max(bar_h), bar_h, bar_h * 0.5, if entry.is_full { t::WARN } else { t::CYAN });
    }

    // Ping: signal bars and "38 ms" (a tunnel without a measured ping shows only "—").
    let (label, lit, col) = if entry.ping_ms > 0 {
        (format!("{} ms", entry.ping_ms), crate::model::ping_bars(entry.ping_ms), t::ping_color(entry.ping_ms))
    } else {
        ("\u{2014}".to_owned(), 0, t::MUTED)
    };
    let lpx = (13.0 * scale).round();
    let lext = b.atlas.measure_text(lpx, &label);
    let ly = y + ((row_h - lext.height) * 0.5).floor();
    b.push_text((ping_col_right - lext.width).floor(), ly, lpx, &label, if enabled { t::TEXT2 } else { t::MUTED }, false);
    let full_h = (13.0 * scale).round();
    let bars_w = 4.0 * (3.0 * scale).round().max(2.0) + 3.0 * (2.0 * scale).round().max(1.0);
    t::signal_bars(b, (ping_col_right - (58.0 * scale).round() - bars_w).floor(), y + ((row_h + full_h) * 0.5).round(), full_h, lit, col, scale);
}

fn layout_confirm_dialog_revamp(b: &mut QuadBuilder<'_>, dlg: &ConfirmDialog, vw: f32, vh: f32, scale: f32) -> Rect {
    let dlg_w = (480.0 * scale).round().min((vw - 32.0).max(220.0));
    let pad = (24.0 * scale).round();
    let title_px = (20.0 * scale).round();
    let body_px = (14.0 * scale).round();
    let btn_h = (40.0 * scale).round();
    let badge = (40.0 * scale).round();

    let inner_w = (dlg_w - pad * 2.0).max(80.0);
    let lines = b.atlas.wrap_text(body_px, &dlg.message, inner_w);
    let line_h = (b.atlas.measure_text(body_px, "Ag").line_height * 1.15).ceil();
    let head_h = badge + (16.0 * scale).round();
    let body_h = lines.len().max(1) as f32 * line_h;
    let dlg_h = pad + head_h + body_h + (24.0 * scale).round() + btn_h + pad;

    let dlg_x = ((vw - dlg_w) * 0.5).round().max(0.0);
    let dlg_y = ((vh - dlg_h) * 0.5).round().max(0.0);
    let rect = Rect::new(dlg_x, dlg_y, dlg_w, dlg_h);

    // Dim what is behind so the question stands out.
    b.push_rect(0.0, 0.0, vw, vh, Rgba::new(4, 6, 10, 110));
    t::panel(b, rect.x, rect.y, rect.w, rect.h, 14.0, t::SURFACE_SOLID, scale, 255);

    // Header: a warning badge and the title.
    let by = rect.y + pad;
    b.push_round_rect(rect.x + pad, by, badge, badge, badge * 0.5, t::alpha(t::WARN, 40));
    let bpx = (22.0 * scale).round();
    let bext = b.atlas.measure_text(bpx, "!");
    b.push_text((rect.x + pad + (badge - bext.width) * 0.5).round(), (by + (badge - bext.height) * 0.5).round(), bpx, "!", t::WARN, false);
    let title = b.atlas.truncate_to_width(title_px, &dlg.title, inner_w - badge - (14.0 * scale).round());
    let text = b.atlas.measure_text(title_px, &title);
    b.push_text(rect.x + pad + badge + (14.0 * scale).round(), (by + (badge - text.height) * 0.5).round(), title_px, &title, t::TEXT, false);

    let mut cy = by + head_h;
    for line in &lines {
        b.push_text(rect.x + pad, cy, body_px, line, t::TEXT2, false);
        cy += line_h;
    }

    let gap = (12.0 * scale).round();
    let btn_w = ((inner_w - gap) * 0.5).floor();
    let btn_y = rect.bottom() - pad - btn_h;
    // The design's pill buttons: Confirm is the warm primary (its glow only while chosen), Cancel
    // the cyan secondary; the chosen one also gets the cyan focus ring.
    let r = btn_h * 0.5;
    for (i, label) in [&dlg.cancel_label, &dlg.confirm_label].into_iter().enumerate() {
        let bx = rect.x + pad + i as f32 * (btn_w + gap);
        let sel = (i == 1) == dlg.selected_confirm;
        let primary = i == 1;
        b.hit(Rect::new(bx, btn_y, btn_w, btn_h), HitTarget::Confirm(i == 1));
        if primary {
            if sel {
                b.push_shadow(bx, btn_y, btn_w, btn_h, r, (14.0 * scale).round(), 0.0, t::alpha(t::VL_PINK, 110));
            }
            b.push_hgradient(bx, btn_y, btn_w, btn_h, r, t::GRAD_CTA.0, t::GRAD_CTA.1, false);
        } else {
            b.push_round_rect(bx, btn_y, btn_w, btn_h, r, t::alpha(t::VL_CYAN, 20));
            b.push_outline(bx, btn_y, btn_w, btn_h, r, (1.5 * scale).max(1.0), t::VL_CYAN);
        }
        if sel {
            let ring = (4.0 * scale).round();
            b.push_outline(bx - ring, btn_y - ring, btn_w + ring * 2.0, btn_h + ring * 2.0, r + ring, ring, t::alpha(t::VL_CYAN, 40));
        }
        let ext = b.atlas.measure_text(body_px, label);
        let col = if primary { t::ON_WARM } else { t::ON_SECONDARY };
        b.push_text(bx + ((btn_w - ext.width) * 0.5).floor(), btn_y + ((btn_h - ext.height) * 0.5).floor(), body_px, label, col, false);
    }
    rect
}

/// The phone alone at `scale` in a `vw` x `vh` view (the phone's picture for the game's glass).
#[cfg(any(test, feature = "preview"))]
pub(crate) fn phone_quads(atlas: &FontAtlas, p: &crate::model::PhoneView, vw: f32, vh: f32, scale: f32) -> Vec<QuadInstance> {
    let mut b = QuadBuilder::new(atlas);
    b.view = [vw, vh];
    crate::phone::draw(&mut b, p, vw, vh, scale);
    b.finish()
}

pub(crate) struct QuadBuilder<'a> {
    atlas: &'a FontAtlas,
    quads: Vec<QuadInstance>,
    limit: usize,
    /// Viewport size; soft shadows shrink so they never spill past it.
    view: [f32; 2],
    hits: Vec<Hit>,
}

impl<'a> QuadBuilder<'a> {
    pub(crate) fn new(atlas: &'a FontAtlas) -> Self {
        Self::with_limit(atlas, MAX_QUADS)
    }

    pub(crate) fn with_limit(atlas: &'a FontAtlas, limit: usize) -> Self {
        let cap = limit.min(MAX_QUADS);
        Self {
            atlas,
            quads: Vec::with_capacity(cap.min(64)),
            limit: cap,
            view: [f32::INFINITY; 2],
            hits: Vec::new(),
        }
    }

    /// Records a clickable place (mouse).
    pub(crate) fn hit(&mut self, rect: Rect, target: HitTarget) {
        self.hits.push(Hit { rect, target });
    }

    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.quads.len()
    }

    pub(crate) fn push_rect(&mut self, x: f32, y: f32, w: f32, h: f32, color: Rgba) {
        if self.quads.len() >= self.limit || w <= 0.0 || h <= 0.0 || color.a == 0 {
            return;
        }
        self.quads
            .push(QuadInstance::rect(x, y, w, h, self.atlas.white_uv(), color));
    }

    /// A rect with rounded corners (`r` px).
    pub(crate) fn push_round_rect(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, color: Rgba) {
        if self.quads.len() >= self.limit || w <= 0.0 || h <= 0.0 || color.a == 0 {
            return;
        }
        self.quads.push(QuadInstance::rounded_rect(x, y, w, h, r, self.atlas.white_uv(), color));
    }

    fn push_shape(&mut self, q: QuadInstance) {
        if self.quads.len() < self.limit && q.size_px[0] > 0.0 && q.size_px[1] > 0.0 && ((q.rgba >> 24) != 0 || q.flags & crate::quad::FLAG_GRADIENT != 0) {
            self.quads.push(q);
        }
    }

    /// A rounded outline `line` px wide just inside `(x, y, w, h)`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn push_outline(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, line: f32, color: Rgba) {
        self.push_shape(QuadInstance::shape(x, y, w, h, r, crate::quad::FLAG_OUTLINE, line, 0.0, color, color));
    }

    /// A soft shadow under the rounded rect `(x, y, w, h)`, spreading `blur` px past its edges and
    /// dropped `dy` px.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn push_shadow(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, blur: f32, dy: f32, color: Rgba) {
        let [vw, vh] = self.view;
        let blur = blur.min(x).min(y + dy).min(vw - x - w).min(vh - y - h - dy);
        if blur < 1.0 {
            return;
        }
        self.push_shape(QuadInstance::shape(x - blur, y - blur + dy, w + blur * 2.0, h + blur * 2.0, r, crate::quad::FLAG_SOFT, 0.0, blur, color, color));
    }

    /// A rounded rect fading from `top` to `bottom`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn push_gradient(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, top: Rgba, bottom: Rgba) {
        if top.a == 0 && bottom.a == 0 {
            return;
        }
        self.push_shape(QuadInstance::shape(x, y, w, h, r, crate::quad::FLAG_GRADIENT, 0.0, 0.0, top, bottom));
    }

    /// A rounded rect fading from `left` to `right` (0.24.0: the design's warm button, bars),
    /// slanted −12° when `skew`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn push_hgradient(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, left: Rgba, right: Rgba, skew: bool) {
        if left.a == 0 && right.a == 0 {
            return;
        }
        let extra = crate::quad::FLAG_GRADIENT | crate::quad::FLAG_GRADIENT_H | if skew { crate::quad::FLAG_SKEW } else { 0 };
        self.push_shape(QuadInstance::shape(x, y, w, h, r, extra, 0.0, 0.0, left, right));
    }

    /// A rounded rect slanted −12° (the design's badges and bars).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn push_skewed(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, color: Rgba) {
        self.push_hgradient(x, y, w, h, r, color, color, true);
    }

    /// Fills `w` x `h` with image `key`, cropped from its middle to keep its proportions.
    /// (`r` > 0 rounds its corners.)
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn push_image_cover(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, key: u32) {
        let Some(atlas) = crate::icons::icon_atlas() else { return };
        let Some([mut u0, mut v0, mut u1, mut v1]) = atlas.uv(key) else { return };
        if self.quads.len() >= self.limit || w <= 0.0 || h <= 0.0 {
            return;
        }
        let (img, want) = (atlas.aspect(key), w / h);
        if want > img {
            let m = (v1 - v0) * (1.0 - img / want) * 0.5;
            (v0, v1) = (v0 + m, v1 - m);
        } else {
            let m = (u1 - u0) * (1.0 - want / img) * 0.5;
            (u0, u1) = (u0 + m, u1 - m);
        }
        let p = crate::quad::pack_uv_norm;
        self.quads.push(QuadInstance {
            pos_px: [x, y],
            size_px: [w, h],
            uv_min: [p(u0), p(v0)],
            uv_max: [p(u1), p(v1)],
            rgba: Rgba::new(255, 255, 255, 255).to_u32(),
            flags: crate::quad::FLAG_ICON | if r > 0.0 { crate::quad::FLAG_ROUNDED | ((r.min(w.min(h) * 0.5).clamp(0.0, 255.0).round() as u32) << 8) } else { 0 },
        });
    }

    /// Draws icon `key` (see [`crate::icons`]) `h` px tall at `(x, y)`; returns its width
    /// (`0` when there is no icon atlas or no such icon).
    /// (`alpha` fades it with the text around it.)
    pub(crate) fn push_icon_alpha(&mut self, x: f32, y: f32, h: f32, key: u32, alpha: u8) -> f32 {
        let Some(atlas) = crate::icons::icon_atlas() else { return 0.0 };
        let Some([u0, v0, u1, v1]) = atlas.uv(key) else { return 0.0 };
        if self.quads.len() >= self.limit || h <= 0.0 {
            return 0.0;
        }
        let w = (h * atlas.aspect(key)).round();
        let p = crate::quad::pack_uv_norm;
        self.quads.push(QuadInstance {
            pos_px: [x, y],
            size_px: [w, h],
            uv_min: [p(u0), p(v0)],
            uv_max: [p(u1), p(v1)],
            rgba: Rgba::new(255, 255, 255, alpha).to_u32(),
            flags: crate::quad::FLAG_ICON,
        });
        w
    }

    /// A UI icon (white art) drawn in `color`. Returns its width (0 if the atlas has no such icon).
    pub(crate) fn push_icon_tinted(&mut self, x: f32, y: f32, h: f32, key: u32, color: Rgba) -> f32 {
        let Some(atlas) = crate::icons::icon_atlas() else { return 0.0 };
        let Some([u0, v0, u1, v1]) = atlas.uv(key) else { return 0.0 };
        if self.quads.len() >= self.limit || h <= 0.0 {
            return 0.0;
        }
        let w = (h * atlas.aspect(key)).round();
        let p = crate::quad::pack_uv_norm;
        self.quads.push(QuadInstance {
            pos_px: [x, y],
            size_px: [w, h],
            uv_min: [p(u0), p(v0)],
            uv_max: [p(u1), p(v1)],
            rgba: color.to_u32(),
            flags: crate::quad::FLAG_ICON,
        });
        w
    }

    /// Text that may hold icon characters: each one is drawn as its icon, the rest as text.
    pub(crate) fn push_text_with_icons(&mut self, x: f32, y: f32, font_px: f32, text: &str, color: Rgba) {
        let mut pen = x;
        let mut run = String::new();
        for ch in text.chars() {
            if let Some(key) = crate::icons::icon_key(ch) {
                if !run.is_empty() {
                    self.push_text(pen, y, font_px, &run, color, true);
                    pen += self.atlas.measure_text(font_px, &run).width;
                    run.clear();
                }
                let ih = (font_px * 1.25).round();
                let iy = y - ((ih - font_px) * 0.5).round();
                // Game UI icons are white art and take the text color; weapon pictures keep theirs.
                pen += if is_ui_icon(key) { self.push_icon_tinted(pen, iy, ih, key, color) } else { self.push_icon_alpha(pen, iy, ih, key, color.a) };
            } else {
                run.push(ch);
            }
        }
        if !run.is_empty() {
            self.push_text(pen, y, font_px, &run, color, true);
        }
    }

    pub(crate) fn push_text(
        &mut self,
        x: f32,
        y: f32,
        font_px: f32,
        text: &str,
        color: Rgba,
        shadow: bool,
    ) {
        self.push_text_face(x, y, font_px, text, color, shadow, false);
    }

    /// [`Self::push_text`] leaning forward −12° (the design's Latin badges and numbers). Text with
    /// any non-Latin letter is drawn upright: Arabic is never slanted.
    pub(crate) fn push_text_slanted(&mut self, x: f32, y: f32, font_px: f32, text: &str, color: Rgba) {
        let from = self.quads.len();
        self.push_text(x, y, font_px, text, color, false);
        if crate::i18n::tr(text).chars().all(|c| c.is_ascii() || ('\u{00C0}'..='\u{024F}').contains(&c)) {
            for q in &mut self.quads[from..] {
                q.flags |= crate::quad::FLAG_SKEW;
            }
        }
    }

    /// [`Self::push_text`] in the money face (Bahnschrift) when `money`; Segoe UI without it.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn push_text_face(&mut self, x: f32, y: f32, font_px: f32, text: &str, color: Rgba, shadow: bool, money: bool) {
        if text.is_empty() || color.a == 0 {
            return;
        }
        // The overlay's language, then Arabic joined and in screen order (no change in English).
        let text = crate::i18n::tr(text);
        let text = &*crate::arabic::visual(&text, None);
        let atlas_w = self.atlas.width();
        let atlas_h = self.atlas.height();
        let extra_uv = if shadow { 1.0 } else { 0.0 };

        let mut pen_x = x;
        let mut prev: Option<char> = None;
        for ch in text.chars() {
            if self.quads.len() >= self.limit {
                break;
            }
            if let Some(p) = prev {
                pen_x += self.atlas.kerning_face(font_px, p, ch, money);
            }
            if let Some(g) = self.atlas.resolve_glyph_face(font_px, ch, money) {
                if g.metrics.width > 0 && g.metrics.height > 0 {
                    let gx = (pen_x + g.metrics.bearing_x * g.scale).round();
                    let gy = (y + g.metrics.offset_y * g.scale).round();
                    let gw = f32::from(g.metrics.width) * g.scale + extra_uv * g.scale;
                    let gh = f32::from(g.metrics.height) * g.scale + extra_uv * g.scale;
                    let uv_min = g.metrics.uv_min(atlas_w, atlas_h);
                    let uv_max = g.metrics.uv_max_padded(atlas_w, atlas_h, extra_uv);
                    self.quads
                        .push(QuadInstance::glyph(gx, gy, gw, gh, uv_min, uv_max, color, shadow));
                }
                pen_x += g.metrics.advance * g.scale;
            }
            prev = Some(ch);
        }
    }

    /// Width of text that may hold icon characters (as [`Self::push_text_with_icons`] draws it).
    pub(crate) fn measure_with_icons(&self, font_px: f32, text: &str) -> f32 {
        let ih = (font_px * 1.25).round();
        let mut w = 0.0;
        let mut run = String::new();
        for ch in text.chars() {
            if let Some(key) = crate::icons::icon_key(ch) {
                w += self.atlas.measure_text(font_px, &run).width;
                run.clear();
                if let Some(a) = crate::icons::icon_atlas().filter(|a| a.uv(key).is_some()) {
                    w += (ih * a.aspect(key)).round();
                }
            } else {
                run.push(ch);
            }
        }
        w + self.atlas.measure_text(font_px, &run).width
    }

    pub(crate) fn atlas(&self) -> &'a FontAtlas {
        self.atlas
    }

    pub(crate) fn finish(self) -> Vec<QuadInstance> {
        self.quads
    }
}

/// The console as a terminal: a dark band across the top of the screen (46 % high), the title and
/// key hints on top, the log filling the middle (newest at the bottom, long lines wrapped), and the
/// `>` command line on a darker strip, the orbit gradient line under it all. A list tab ([`TerminalView::list`])
/// draws the page's rows first and the newest log lines under them.
///
/// [`TerminalView::list`]: crate::model::TerminalView::list
fn layout_terminal(b: &mut QuadBuilder<'_>, page: &MenuPage, term: &crate::model::TerminalView, vw: f32, vh: f32, scale: f32) -> Rect {
    let s = |v: f32| (v * scale).round();
    let (pad, title_px, hint_px, line_px, input_px) = (s(20.0), s(16.0), s(13.0), s(15.0), s(17.0));
    let h = (vh * 0.46).round().max(s(260.0));
    let bar_h = s(42.0);
    b.push_rect(0.0, 0.0, vw, h, Rgba::new(8, 10, 16, 250));
    // Title, then the tabs (the shown one in rose), hints on the right.
    let head_y = s(14.0);
    b.push_text(pad, head_y, title_px, &term.title, t::ACCENT, false);
    let mut tx = pad + b.atlas().measure_text(title_px, &term.title).width + s(22.0);
    // The tab row is the page's first choice item; it is drawn here, not as a row.
    let tab_item = if term.tabs.len() > 1 { page.items.iter().position(|it| matches!(it.kind, MenuItemKind::Choice { .. })) } else { None };
    if term.tabs.len() > 1 {
        for (i, name) in term.tabs.iter().enumerate() {
            let on = i == term.tab;
            let w = b.atlas().measure_text(hint_px, name).width;
            if on {
                b.push_round_rect(tx - s(8.0), head_y - s(3.0), w + s(16.0), title_px + s(6.0), s(5.0), t::SELECT_SOFT);
                // The tab row itself selected (Left / Right switch): a rose line under the tab.
                if term.list && tab_item == Some(page.selected) {
                    b.push_rect(tx - s(8.0), head_y + title_px + s(4.0), w + s(16.0), s(2.0).max(1.0), t::ACCENT);
                }
            }
            b.push_text(tx, head_y + s(2.0), hint_px, name, if on { t::ACCENT } else { t::MUTED }, false);
            tx += w + s(22.0);
        }
    }
    // A click on the tabs moves to the next one.
    if let Some(i) = tab_item {
        b.hit(Rect::new(0.0, 0.0, tx.max(pad), head_y + title_px + s(8.0)), HitTarget::Item(i));
    }
    let hint_w = b.atlas().measure_text(hint_px, &term.hints).width;
    if pad + hint_w < vw - tx {
        b.push_text(vw - pad - hint_w, head_y + s(2.0), hint_px, &term.hints, t::TEXT2, false);
    }
    // The log, bottom up.
    let line_h = (b.atlas().measure_text(line_px, "Ag").height + s(5.0)).round();
    let mut top = head_y + title_px + s(16.0);
    let bottom = h - bar_h - s(8.0);
    let max_w = vw - pad * 2.0;
    if term.list {
        top = terminal_rows(b, page, tab_item, top, bottom, line_h, vw, scale);
    }
    let mut rows: Vec<(String, Rgba)> = Vec::new();
    for l in &term.lines {
        let color = if l.starts_with("> ") { t::ACCENT } else if l.starts_with("Console: ") { t::TEXT } else { t::TEXT2 };
        let text = l.strip_prefix("Console: ").unwrap_or(l);
        for w in b.atlas().wrap_text(line_px, text, max_w) {
            rows.push((w, color));
        }
    }
    let fit = if bottom - top < line_h { 0 } else { ((bottom - top) / line_h).floor() as usize };
    let end = rows.len().saturating_sub(term.scroll.min(rows.len().saturating_sub(fit)));
    let start = end.saturating_sub(fit);
    let mut y = bottom - line_h * (end - start) as f32;
    for (text, color) in &rows[start..end] {
        b.push_text(pad, y.round(), line_px, text, *color, false);
        y += line_h;
    }
    if end < rows.len() && fit > 0 {
        let more = format!("{} newer lines below (PgDn)", rows.len() - end);
        let w = b.atlas().measure_text(hint_px, &more).width;
        b.push_text(vw - pad - w, bottom - line_h, hint_px, &more, t::WARN, false);
    }
    // The command line.
    let by = h - bar_h;
    b.push_rect(0.0, by, vw, bar_h, Rgba::new(0, 0, 0, 210));
    let field = page.items.get(page.selected).and_then(|i| match &i.kind {
        MenuItemKind::TextInput(f) => Some(f),
        _ => None,
    });
    // On a list tab the strip edits the selected text box; on the Console tab, the command line.
    let bar_item = if term.list { field.map(|_| page.selected) } else { page.items.iter().position(|it| matches!(it.kind, MenuItemKind::TextInput(_))) };
    if let Some(i) = bar_item {
        b.hit(Rect::new(0.0, by, vw, bar_h), HitTarget::Item(i));
    }
    let ty = by + ((bar_h - input_px) * 0.5).round() - s(1.0);
    b.push_text(pad, ty, input_px, ">", t::TEXT, false);
    let ix = pad + s(18.0);
    if term.list && field.is_none_or(|f| !f.editing && f.value.is_empty()) {
        // What Enter acts on, or the box's hint until something is typed.
        let what = match page.items.get(page.selected) {
            Some(it) if Some(page.selected) != tab_item => match &it.kind {
                MenuItemKind::TextInput(f) => format!("{}: {}", it.label, f.placeholder),
                _ => it.label.clone(),
            },
            _ => String::new(),
        };
        let what = b.atlas().truncate_to_width(input_px, &what, vw - ix - pad);
        b.push_text(ix, ty, input_px, &what, t::MUTED, false);
    } else if let Some(f) = field {
        let _raw = crate::i18n::raw();
        b.push_text(ix, ty, input_px, &f.value, t::TEXT, false);
        let before: String = f.value.chars().take(f.cursor).collect();
        let cx = ix + b.atlas().measure_text(input_px, &before).width + s(1.0);
        b.push_rect(cx.round(), ty, s(2.0).max(1.0), input_px + s(3.0), t::TEXT);
    }
    // The orbit line (the design: gradients on lines): magenta to coral.
    b.push_hgradient(0.0, h, vw, s(3.0).max(2.0), 0.0, t::GRAD_ORBIT.0, t::GRAD_ORBIT.1, false);
    Rect::new(0.0, 0.0, vw, h + s(3.0))
}

/// A list tab's rows inside the terminal (every item but the tab row): `>` and a rose tint on the
/// selected one, the label, its value (`< choice >`, toggle, text typed or the hint) and the detail
/// on the right; scrolls to keep the selection shown. Returns where the log starts under them.
#[allow(clippy::too_many_arguments)]
fn terminal_rows(b: &mut QuadBuilder<'_>, page: &MenuPage, tab_item: Option<usize>, top: f32, bottom: f32, line_h: f32, vw: f32, scale: f32) -> f32 {
    let s = |v: f32| (v * scale).round();
    let (pad, px) = (s(20.0), s(15.0));
    let row_h = line_h + s(6.0);
    let rows: Vec<usize> = (0..page.items.len()).filter(|&i| Some(i) != tab_item).collect();
    // Two thirds of the band for the rows, the rest for the newest answers.
    let room = (((bottom - top) * 0.66 / row_h).floor() as usize).max(1);
    let first = rows.iter().position(|&i| i >= page.scroll_offset).unwrap_or(0);
    let start = match rows.iter().position(|&i| i == page.selected) {
        Some(sel) if sel < first => sel,
        Some(sel) if sel >= first + room => sel + 1 - room,
        _ => first,
    }
    .min(rows.len().saturating_sub(room));
    let end = (start + room).min(rows.len());
    let lx = pad + s(18.0);
    let label_w = rows.iter().map(|&i| b.atlas().measure_text(px, &page.items[i].label).width).fold(0.0, f32::max).min((vw - pad * 2.0) * 0.32);
    let right = vw - pad - s(10.0);
    let mut y = top;
    for &i in &rows[start..end] {
        let it = &page.items[i];
        let sel = i == page.selected && it.is_selectable();
        if sel {
            b.push_round_rect(pad - s(8.0), y, vw - pad * 2.0 + s(16.0), row_h, s(5.0), t::SELECT_SOFT);
        }
        let ty = (y + (row_h - px) * 0.5 - s(1.0)).round();
        if sel {
            b.push_text(pad, ty, px, ">", t::ACCENT, false);
        }
        let label_c = if !it.enabled { t::DISABLED } else if matches!(it.kind, MenuItemKind::Label { .. }) { t::TEXT2 } else { t::TEXT };
        let label = b.atlas().truncate_to_width(px, &it.label, label_w);
        b.push_text(lx, ty, px, &label, label_c, false);
        let (value, value_c) = match &it.kind {
            MenuItemKind::TextInput(f) if f.value.is_empty() && !f.editing => (f.placeholder.clone(), t::MUTED),
            MenuItemKind::TextInput(f) => (if f.masked { "*".repeat(f.value.chars().count()) } else { f.value.clone() }, t::TEXT),
            MenuItemKind::Choice { .. } => (format!("<  {}  >", it.right_text().unwrap_or_default()), if sel { t::ACCENT } else { t::TEXT }),
            MenuItemKind::Toggle { value, .. } => (format!("[{}]", it.right_text().unwrap_or_default()), if *value { t::GOOD } else { t::MUTED }),
            _ => (it.right_text().unwrap_or_default(), t::TEXT2),
        };
        let detail_w = if it.detail.is_empty() { 0.0 } else { b.atlas().measure_text(px, &it.detail).width.min((right - lx) * 0.4) };
        let vx = if it.label.is_empty() { lx } else { lx + label_w + s(28.0) };
        let typed = matches!(&it.kind, MenuItemKind::TextInput(f) if f.editing || !f.value.is_empty());
        let value = {
            let _raw = typed.then(crate::i18n::raw);
            b.atlas().truncate_to_width(px, &value, (right - vx - detail_w - s(16.0)).max(0.0))
        };
        let value = if typed { crate::i18n::typed(&value) } else { value };
        b.push_text(vx, ty, px, &value, value_c, false);
        if detail_w > 0.0 {
            let detail = b.atlas().truncate_to_width(px, &it.detail, detail_w);
            let w = b.atlas().measure_text(px, &detail).width;
            b.push_text(right - w, ty, px, &detail, t::MUTED, false);
        }
        b.hit(Rect::new(0.0, y, vw, row_h), HitTarget::Item(i));
        y += row_h;
    }
    draw_scrollbar(b, vw - s(8.0), top, y - top, start, end - start, rows.len(), scale);
    // A line between the rows and the log.
    let y = y + s(6.0);
    b.push_rect(pad, y, vw - pad * 2.0, s(1.0).max(1.0), t::DIVIDER);
    y + s(8.0)
}

#[cfg(test)]
mod pointer_tests {
    use super::*;

    #[test]
    fn pointer_keeps_fractions_and_moves_on_the_present_path() {
        // 1440p: 4/3 px per count. Three 1-count steps make 4 px (rounding each made 3).
        let mut at = [100.0, 100.0];
        for _ in 0..3 {
            at = advance_pointer(at, 1, -1, 2560, 1440);
        }
        assert_eq!([at[0].round(), at[1].round()], [104.0, 96.0]);
        assert_eq!(advance_pointer([5.0, 5.0], -100, 9999, 1920, 1080), [0.0, 1079.0], "kept on screen");

        pointer_hide();
        pointer_nudge(50, 0, 1920, 1080);
        assert_eq!(live_pointer(), None, "a hidden pointer stays hidden");
        assert_eq!(pointer_step(0, 0, 1920, 1080), ([960, 540], false), "shown in the middle");
        pointer_nudge(3, 0, 1920, 1080);
        assert_eq!(live_pointer(), Some([963, 540]), "drawn where the frame moved it");
        assert_eq!(pointer_step(0, 0, 1920, 1080), ([963, 540], true), "the UI loop sees the move for hover");
        assert_eq!(pointer_step(0, 0, 1920, 1080), ([963, 540], false));
        pointer_hide();
    }
}
