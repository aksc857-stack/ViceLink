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

/// Selected row / tile / button: a soft rose tint (0.15.0; rows were inverted pink before).
pub(crate) const SEL_FILL: Rgba = t::ACCENT_SOFT;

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

    out.quads = builder.finish();
    out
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
        ((panel_w - 16.0 * scale) / 4.0).min(112.0 * scale).round()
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
        b.push_image_cover(x + inset, y + inset, w - inset * 2.0, bh, (t::R_CARD * scale).round(), crate::icons::BANNER_KEY);
    }
    (Rect::new(x, y, w, h), Rect::new(x, y + top, w, h - top))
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
    b.push_text(body.x + pad_x, ey, eyebrow_px, eyebrow, t::ACCENT, false);
    if !right_readout.is_empty() {
        let px = (12.0 * scale).round();
        let fitted = b.atlas.truncate_to_width(px, right_readout, (inner_w * 0.5).max(40.0));
        let ext = b.atlas.measure_text(px, &fitted);
        let rx = (body.right() - pad_x - ext.width).floor().max(body.x + pad_x);
        b.push_text(rx, ey - (1.0 * scale).round(), px, &fitted, t::MUTED, false);
    }
    let title = b.atlas.truncate_to_width(title_px, &page.title, inner_w);
    b.push_text(body.x + pad_x, body.y + (28.0 * scale).round(), title_px, &title, t::TEXT, false);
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
        Some(MenuItemKind::Choice { .. }) => return vec![("\u{2190} \u{2192}", "Change".into()), ("Esc", back)],
        Some(MenuItemKind::Toggle { .. }) => "Switch".to_owned(),
        Some(MenuItemKind::ServerRow(_)) => "Join".to_owned(),
        Some(MenuItemKind::Submenu { .. }) => "Open".to_owned(),
        Some(MenuItemKind::TextInput(_)) => "Type".to_owned(),
        _ => "Select".to_owned(),
    };
    let enter = page.enter_hint.clone().unwrap_or(enter);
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
    for (i, (key, what)) in revamp_footer_keys(menu, page).iter().enumerate() {
        x += t::key_hint(b, x, cap_y, cap_h, px, key, what, i == 0, scale, 255) + (18.0 * scale).round();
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

/// The selected row's highlight: rose tint and a short rose bar on its left.
fn draw_selection(b: &mut QuadBuilder<'_>, x: f32, y: f32, w: f32, h: f32, scale: f32) {
    b.push_round_rect(x, y, w, h, (t::R_CARD * scale).round(), SEL_FILL);
    let bar_w = (3.0 * scale).round().max(2.0);
    let inset = (h * 0.26).round();
    b.push_round_rect(x + (4.0 * scale).round(), y + inset, bar_w, h - inset * 2.0, bar_w * 0.5, t::ACCENT);
}

fn layout_menu_page_revamp(b: &mut QuadBuilder<'_>, menu: &Menu, page: &MenuPage, vw: f32, vh: f32, scale: f32) -> Rect {
    if page.id == "browser" {
        return layout_server_browser_revamp(b, menu, page, vw, vh, scale);
    }
    if page.tiles {
        return layout_menu_tiles_revamp(b, menu, page, vw, vh, scale);
    }

    let safe_margin = (24.0 * scale).round();
    let base_w = if page.wide { 560.0 } else { 440.0 };
    let panel_w = (base_w * scale).round().min((vw - safe_margin * 2.0).max(220.0));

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

/// The home page: a grid of cards, each with the game's icon in a soft badge, a name and one line
/// under it.
fn layout_menu_tiles_revamp(b: &mut QuadBuilder<'_>, menu: &Menu, page: &MenuPage, vw: f32, vh: f32, scale: f32) -> Rect {
    let cols = crate::model::TILE_COLS;
    let safe_margin = (24.0 * scale).round();
    let panel_w = (660.0 * scale).round().min((vw - safe_margin * 2.0).max(260.0));
    let pad_x = (20.0 * scale).round();
    let gap = (10.0 * scale).round();
    let header_h = (66.0 * scale).round();
    let footer_h = (46.0 * scale).round();
    let tile_h = (66.0 * scale).round();
    let rows = page.items.len().div_ceil(cols).max(1);
    let grid_h = rows as f32 * tile_h + (rows as f32 - 1.0) * gap + pad_x * 2.0 - gap;

    let (full, panel) = menu_frame(b, menu, panel_w, header_h + grid_h + footer_h, vw, vh, scale);
    draw_header(b, panel, pad_x, page, "", scale);

    let tile_w = ((panel.w - pad_x * 2.0 - gap * (cols as f32 - 1.0)) / cols as f32).floor();
    let top = panel.y + header_h + pad_x - gap * 0.5;
    let (label_px, detail_px) = ((14.0 * scale).round(), (12.0 * scale).round());
    let badge = (36.0 * scale).round();
    let icon_h = (22.0 * scale).round();
    let r = (10.0 * scale).round();
    for (i, item) in page.items.iter().enumerate() {
        let (row, c) = (i / cols, i % cols);
        let x = panel.x + pad_x + c as f32 * (tile_w + gap);
        let y = (top + row as f32 * (tile_h + gap)).round();
        let sel = i == page.selected && item.is_selectable();
        if sel {
            b.push_round_rect(x, y, tile_w, tile_h, r, SEL_FILL);
            b.push_outline(x, y, tile_w, tile_h, r, (1.5 * scale).max(1.0), t::ACCENT_LINE);
        } else {
            b.push_round_rect(x, y, tile_w, tile_h, r, t::RAISED);
        }
        let (icon, text) = split_leading_icon(&item.label);
        let bx = x + (12.0 * scale).round();
        let by = y + ((tile_h - badge) * 0.5).round();
        let mut tx = x + (14.0 * scale).round();
        if let Some(key) = icon.filter(|&k| crate::icons::icon_atlas().is_some_and(|a| a.uv(k).is_some())) {
            b.push_round_rect(bx, by, badge, badge, (8.0 * scale).round(), if sel { t::alpha(t::ACCENT, 60) } else { Rgba::new(255, 255, 255, 14) });
            let icol = if !item.enabled { t::DISABLED } else if sel { t::TEXT } else { t::ACCENT };
            b.push_icon_tinted(bx + ((badge - icon_h) * 0.5).round(), by + ((badge - icon_h) * 0.5).round(), icon_h, key, icol);
            tx = bx + badge + (12.0 * scale).round();
        }
        let text_w = (x + tile_w - tx - (8.0 * scale).round()).max(20.0);
        let label = b.atlas.truncate_to_width(label_px, text, text_w);
        let (label_col, detail_col) = if !item.enabled { (t::DISABLED, t::DISABLED) } else if sel { (t::TEXT, t::TEXT2) } else { (t::TEXT, t::MUTED) };
        if item.detail.is_empty() {
            let ext = b.atlas.measure_text(label_px, &label);
            b.push_text(tx, y + ((tile_h - ext.height) * 0.5).floor(), label_px, &label, label_col, false);
        } else {
            b.push_text(tx, y + (14.0 * scale).round(), label_px, &label, label_col, false);
            let detail = b.atlas.truncate_to_width(detail_px, &item.detail, text_w);
            b.push_text(tx, y + (35.0 * scale).round(), detail_px, &detail, detail_col, false);
        }
    }
    draw_revamp_footer(b, panel, pad_x, panel.y + panel.h - footer_h, footer_h, menu, page, scale);
    full
}

/// A section title inside a page: icon and small caps text in muted grey, a hairline to the right.
fn draw_section_header(b: &mut QuadBuilder<'_>, x: f32, right_edge: f32, y: f32, row_h: f32, label: &str, scale: f32) {
    let px = (11.0 * scale).round();
    let (icon, text) = split_leading_icon(label);
    let icon_h = (px * 1.4).round();
    let base = y + row_h - (10.0 * scale).round();
    let mut tx = x;
    if let Some(key) = icon {
        tx += b.push_icon_tinted(x, base - icon_h + (2.0 * scale).round(), icon_h, key, t::ACCENT) + (8.0 * scale).round();
    }
    let title = text.to_uppercase();
    let ext = b.atlas.measure_text(px, &title);
    b.push_text(tx, base - ext.height, px, &title, t::MUTED, false);
    let line_x = tx + ext.width + (12.0 * scale).round();
    let line_y = base - (ext.height * 0.5).round();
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
        MenuItemKind::Submenu { .. } => Some(("\u{203A}".to_owned(), if is_selected { t::ACCENT } else { t::MUTED })),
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
    if let Some(key) = icon {
        let icon_col = if !item.enabled { t::DISABLED } else if is_selected { t::ACCENT } else { t::MUTED };
        b.push_icon_tinted(x, y + ((row_h - icon_h) * 0.5).floor(), icon_h, key, icon_col);
    }
    b.push_text(x + icon_w, ty, item_px, &label, label_col, false);

    let mut rx_end = right_edge;
    if let MenuItemKind::Toggle { value, .. } = item.kind {
        let sh = (16.0 * scale).round();
        t::switch(b, (right_edge - switch_w).floor(), y + ((row_h - sh) * 0.5).floor(), value, scale);
        rx_end -= switch_pad;
    }
    if let Some((rt, rcol)) = fitted_right.filter(|(text, _)| !text.is_empty()) {
        let rt_ext = b.atlas.measure_text(item_px, &rt);
        let rx = (rx_end - rt_ext.width).floor().max(x);
        b.push_text(rx, ty, item_px, &rt, rcol, false);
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
    // Editing: a rose ring around the box and a rose caret.
    let line = scale.max(1.0);
    b.push_outline(x, box_y, w, box_h, r, line, if field.editing { t::ACCENT_LINE } else { t::HAIRLINE });

    let text_pad = (10.0 * scale).round();
    let inner_w = (w - text_pad * 2.0).max(16.0);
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
        b.push_rect(cur_x, cur_y, cur_w, cur_h, t::ACCENT);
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
        if r_sel {
            b.push_round_rect(panel.x + pad_x, by, bw, bh, r, SEL_FILL);
            b.push_outline(panel.x + pad_x, by, bw, bh, r, scale.max(1.0), t::ACCENT_LINE);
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
            if is_selected {
                draw_selection(b, card_x, cy, card_w, row_h, scale);
                b.push_outline(card_x, cy, card_w, row_h, r, scale.max(1.0), t::alpha(t::ACCENT, 90));
                let px = (20.0 * scale).round();
                let ext = b.atlas.measure_text(px, "\u{203A}");
                b.push_text(card_x + card_w - (18.0 * scale).round() - ext.width * 0.5, cy + ((row_h - ext.height) * 0.5).round(), px, "\u{203A}", t::ACCENT, false);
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

/// One server card's contents: name and version chip, a line of facts as chips, the players
/// with a fill bar, and the ping with signal bars.
#[allow(clippy::too_many_arguments)]
fn draw_revamp_server_row(b: &mut QuadBuilder<'_>, name_col_x: f32, players_col_right: f32, ping_col_right: f32, y: f32, row_h: f32, entry: &ServerEntry, enabled: bool, scale: f32) {
    let primary_col = if enabled { t::TEXT } else { t::MUTED };
    let name_px = (15.0 * scale).round();
    let sub_px = (11.5 * scale).round();
    let name_max_w = (players_col_right - name_col_x - (70.0 * scale).round()).max(80.0);

    // Line 1: the name, then the server's version (green = ours, red = another one).
    let ver_tag = (!entry.mp_version.is_empty()).then(|| {
        let v = entry.mp_version.trim_start_matches(['v', 'V']);
        if entry.version_mismatch { format!("v{v} \u{00B7} can't join") } else { format!("v{v}") }
    });
    let chip_h = (18.0 * scale).round();
    let ver_w = ver_tag.as_deref().map_or(0.0, |tag| t::chip_width(b, sub_px, tag, scale) + (10.0 * scale).round());
    let line1_y = y + (9.0 * scale).round();
    // Server icons are not drawn (the mod has no image decoder): a chip with the name's initial instead.
    let initial = entry.name.chars().find(char::is_ascii_alphanumeric).map_or('#', |c| c.to_ascii_uppercase()).to_string();
    let name_x = name_col_x + t::chip(b, name_col_x, line1_y + (1.0 * scale).round(), chip_h, sub_px, &initial, t::TEXT2, scale) + (8.0 * scale).round();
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
    let r = (t::R_CARD * scale).round();
    for (i, label) in [&dlg.cancel_label, &dlg.confirm_label].into_iter().enumerate() {
        let bx = rect.x + pad + i as f32 * (btn_w + gap);
        let sel = (i == 1) == dlg.selected_confirm;
        if sel {
            b.push_round_rect(bx, btn_y, btn_w, btn_h, r, t::ACCENT);
        } else {
            b.push_round_rect(bx, btn_y, btn_w, btn_h, r, t::RAISED_HI);
            b.push_outline(bx, btn_y, btn_w, btn_h, r, scale.max(1.0), t::HAIRLINE);
        }
        let ext = b.atlas.measure_text(body_px, label);
        b.push_text(bx + ((btn_w - ext.width) * 0.5).floor(), btn_y + ((btn_h - ext.height) * 0.5).floor(), body_px, label, if sel { t::ON_ACCENT } else { t::TEXT }, false);
    }
    rect
}

pub(crate) struct QuadBuilder<'a> {
    atlas: &'a FontAtlas,
    quads: Vec<QuadInstance>,
    limit: usize,
    /// Viewport size; soft shadows shrink so they never spill past it.
    view: [f32; 2],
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
        }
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
        if text.is_empty() || color.a == 0 {
            return;
        }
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
                pen_x += self.atlas.kerning(font_px, p, ch);
            }
            if let Some(g) = self.atlas.resolve_glyph(font_px, ch) {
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
