// SPDX-License-Identifier: GPL-3.0-or-later
//! The Vice Link phone (0.25.0), bottom right: a rounded body with a bright rim, a dark glass
//! screen with a camera pill and a status bar, then the home grid or a page, a call strip on top
//! when a call rings or goes on, and the key hints under it. It slides up from below.
//! In Arabic the inside is mirrored: text starts on the right, chevrons point left.

use crate::layout::QuadBuilder;
use crate::model::{CallState, PhoneAccent, PhoneApp, PhoneCall, PhoneCard, PhonePage, PhoneRow, PhoneRowKind, PhoneScreen, PhoneView};
use crate::overlays::ease_out;
use crate::quad::Rgba;
use crate::theme::{self as t, alpha};

/// Dark text for the light accents.
const INK: Rgba = Rgba::new(0x12, 0x0E, 0x1A, 255);

/// An accent's two gradient ends.
fn accent(a: PhoneAccent) -> (Rgba, Rgba) {
    match a {
        PhoneAccent::Pink => (t::VL_PINK, t::VL_CORAL),
        PhoneAccent::Cyan => (t::VL_CYAN, t::VL_OCEAN),
        PhoneAccent::Coral => (t::VL_CORAL, t::VL_PINK),
        PhoneAccent::Violet => (t::VL_VIOLET, t::VL_MAGENTA),
        PhoneAccent::Ocean => (t::VL_OCEAN, t::VL_VIOLET),
        PhoneAccent::Success => (t::SUCCESS, Rgba::new(0x22, 0xB8, 0xC8, 255)),
        PhoneAccent::Warning => (t::WARNING, t::VL_CORAL),
    }
}

/// Text and icons on an accent fill.
fn on(a: PhoneAccent) -> Rgba {
    match a {
        PhoneAccent::Cyan | PhoneAccent::Success | PhoneAccent::Warning => INK,
        _ => t::TEXT,
    }
}

/// Mirrors `left` (a box `w` wide) inside `[x0, x0 + span]` when the HUD is Arabic.
fn mx(ar: bool, x0: f32, span: f32, left: f32, w: f32) -> f32 {
    if ar { (2.0 * x0 + span - left - w).round() } else { left.round() }
}

/// An app's icon: white art in `col`; the game's blips keep their own colours.
fn app_icon(b: &mut QuadBuilder<'_>, x: f32, y: f32, h: f32, key: u8, col: Rgba) -> f32 {
    use crate::icons::ui;
    if matches!(key, ui::CASH | ui::PIN | ui::HEART) {
        b.push_icon_alpha(x, y, h, u32::from(key), col.a)
    } else {
        b.push_icon_tinted(x, y, h, u32::from(key), col)
    }
}

fn text_h(b: &QuadBuilder<'_>, px: f32) -> f32 {
    b.atlas().measure_text(px, "Ag").height
}

fn width(b: &QuadBuilder<'_>, px: f32, s: &str) -> f32 {
    b.atlas().measure_text(px, s).width
}

/// The phone's screen (inside the bezel) when it is all the way up with no key hints.
pub(crate) fn glass_rect(vw: f32, vh: f32, scale: f32) -> [f32; 4] {
    let s = |v: f32| (v * scale).round();
    let (w, h) = (s(300.0), s(600.0));
    let x = (vw - s(28.0) - w).round().max(0.0);
    let y = (vh - s(28.0) - h).round().max(s(8.0));
    let bez = s(7.0);
    [x + bez, y + bez, w - bez * 2.0, h - bez * 2.0]
}

pub(crate) fn draw(b: &mut QuadBuilder<'_>, p: &PhoneView, vw: f32, vh: f32, scale: f32) {
    if p.slide == 0 {
        return;
    }
    let s = |v: f32| (v * scale).round();
    let ar = crate::i18n::arabic();
    let (w, h) = (s(300.0), s(600.0));
    let hints_h = if p.hints.is_empty() { 0.0 } else { s(40.0) };
    let margin = s(28.0);
    let x = (vw - margin - w).round().max(0.0);
    let rest_y = (vh - margin - hints_h - h).round().max(s(8.0));
    let e = ease_out(f32::from(p.slide) / 255.0);
    let y = (rest_y + (1.0 - e) * (vh - rest_y + s(40.0))).round();

    let tint = match &p.screen {
        PhoneScreen::Home { .. } => PhoneAccent::Pink,
        PhoneScreen::Page(pg) => pg.accent,
    };
    let (a0, _) = accent(tint);

    // Body: shadow, bright rim with a faint pink-to-cyan sheen, black bezel, glass screen.
    let r = s(38.0);
    b.push_shadow(x, y, w, h, r, s(30.0), s(12.0), Rgba::new(0, 0, 0, 170));
    b.push_gradient(x, y, w, h, r, Rgba::new(0x9A, 0x92, 0xB8, 255), Rgba::new(0x34, 0x30, 0x46, 255));
    b.push_hgradient(x, y, w, h, r, alpha(t::VL_PINK, 80), alpha(t::VL_CYAN, 80), false);
    let rim = s(2.0).max(1.0);
    b.push_round_rect(x + rim, y + rim, w - rim * 2.0, h - rim * 2.0, r - rim, Rgba::new(6, 5, 9, 255));
    let bez = s(7.0);
    let (sx, sy, sw, sh) = (x + bez, y + bez, w - bez * 2.0, h - bez * 2.0);
    let sr = s(31.0);
    b.push_gradient(sx, sy, sw, sh, sr, Rgba::new(0x1C, 0x19, 0x27, 255), t::BG);
    b.push_gradient(sx, sy, sw, s(200.0), sr, alpha(a0, 46), alpha(a0, 0));

    // Camera pill and status bar.
    let (pw, ph) = (s(80.0), s(22.0));
    let (px0, py0) = ((sx + (sw - pw) * 0.5).round(), sy + s(9.0));
    b.push_round_rect(px0, py0, pw, ph, ph * 0.5, Rgba::new(0, 0, 0, 255));
    let lens = s(8.0);
    b.push_round_rect(px0 + pw - ph * 0.5 - lens * 0.5, py0 + ((ph - lens) * 0.5).round(), lens, lens, lens * 0.5, Rgba::new(0x1A, 0x22, 0x40, 255));
    let mid = py0 + ph * 0.5;
    let small = s(13.0);
    let th = text_h(b, small);
    {
        let _raw = crate::i18n::raw();
        b.push_text(sx + s(24.0), (mid - th * 0.5).round(), small, &p.clock, t::TEXT, false);
    }
    let bars_h = s(11.0);
    let mut right = sx + sw - s(22.0);
    if let Some(ms) = p.ping_ms {
        let bw = 4.0 * (s(3.0).max(2.0)) + 3.0 * s(2.0).max(1.0);
        t::signal_bars(b, right - bw, (mid + bars_h * 0.5).round(), bars_h, crate::model::ping_bars(ms), t::ping_color(ms), scale);
        right -= bw + s(6.0);
    }
    let tiny = s(11.0);
    let room = right - (px0 + pw + s(8.0));
    if room > s(12.0) {
        let _raw = crate::i18n::raw();
        let name = b.atlas().truncate_to_width(tiny, &p.server, room);
        let nw = width(b, tiny, &name);
        b.push_text((right - nw).round(), (mid - text_h(b, tiny) * 0.5).round(), tiny, &name, t::TEXT2, false);
    }

    // Home indicator.
    let hw = s(100.0);
    b.push_round_rect((sx + (sw - hw) * 0.5).round(), sy + sh - s(12.0), hw, s(4.0).max(2.0), s(2.0), Rgba::new(255, 255, 255, 110));

    let pad = s(14.0);
    let (ix, iw) = (sx + pad, sw - pad * 2.0);
    let bottom = sy + sh - s(24.0);
    let mut cy = sy + s(42.0);
    if let Some(c) = &p.call {
        cy = call_strip(b, c, ix, cy, iw, scale, ar) + s(10.0);
    }
    match &p.screen {
        PhoneScreen::Home { apps, selected } => home(b, apps, *selected, &p.clock, &p.server, ix, cy, iw, bottom, p.call.is_some(), scale, ar),
        PhoneScreen::Page(pg) => page(b, pg, ix, cy, iw, bottom, scale, ar),
    }

    if !p.hints.is_empty() {
        hints(b, &p.hints, x + w * 0.5, y + h + s(10.0), vw, scale, ar);
    }
}

/// A round picture: the player's avatar, else their initial on their name colour.
fn avatar(b: &mut QuadBuilder<'_>, x: f32, y: f32, d: f32, key: Option<u32>, name: &str, scale: f32) {
    let rr = d * 0.5;
    match key.filter(|&k| crate::icons::icon_atlas().is_some_and(|a| a.uv(k).is_some())) {
        Some(k) => {
            b.push_round_rect(x, y, d, d, rr, t::SURFACE_2);
            b.push_image_cover(x, y, d, d, rr, k);
        }
        None => {
            let c = crate::layout::chat_name_color(name);
            let dark = Rgba::new(c.r / 2, c.g / 2, c.b / 2, 255);
            b.push_gradient(x, y, d, d, rr, c, dark);
            let initial = name.chars().find(|c| c.is_alphanumeric()).map_or('?', |c| c.to_uppercase().next().unwrap_or(c)).to_string();
            let px = (d * 0.46).round();
            let _raw = crate::i18n::raw();
            let ew = width(b, px, &initial);
            b.push_text((x + (d - ew) * 0.5).round(), (y + (d - text_h(b, px)) * 0.5).round(), px, &initial, t::TEXT, true);
        }
    }
    b.push_outline(x, y, d, d, rr, scale.max(1.0), Rgba::new(255, 255, 255, 70));
}

/// Width of a row of key hints ("Enter\tOpen") at cap height `ch`.
fn hints_width(b: &QuadBuilder<'_>, list: &[String], ch: f32, px: f32, scale: f32) -> f32 {
    let gap = (14.0 * scale).round();
    list.iter()
        .map(|hnt| {
            let (k, l) = hnt.split_once('\t').unwrap_or((hnt.as_str(), ""));
            let kw = (width(b, px, k) + (14.0 * scale).round()).max(ch).round();
            if l.is_empty() { kw } else { kw + (7.0 * scale).round() + width(b, px, l) }
        })
        .sum::<f32>()
        + gap * list.len().saturating_sub(1) as f32
}

/// The phone's key hints, centred under it on a dark pill.
fn hints(b: &mut QuadBuilder<'_>, list: &[String], cx: f32, y: f32, vw: f32, scale: f32, ar: bool) {
    let s = |v: f32| (v * scale).round();
    let list: Vec<String> = list.iter().take(4).cloned().collect();
    let (ch, px, pad) = (s(22.0), s(12.0), s(10.0));
    let tw = hints_width(b, &list, ch, px, scale);
    let bw = tw + pad * 2.0;
    let bx = (cx - bw * 0.5).round().min(vw - bw - s(4.0)).max(0.0);
    b.push_round_rect(bx, y, bw, ch + s(8.0), (ch + s(8.0)) * 0.5, Rgba::new(11, 10, 16, 200));
    let mut hx = bx + pad;
    let order: Vec<&String> = if ar { list.iter().rev().collect() } else { list.iter().collect() };
    for (i, hnt) in order.into_iter().enumerate() {
        let (k, l) = hnt.split_once('\t').unwrap_or((hnt.as_str(), ""));
        let first = if ar { i + 1 == list.len() } else { i == 0 };
        hx += t::key_hint(b, hx, y + s(4.0), ch, px, k, l, first, scale, 255) + s(14.0);
    }
}

/// The call strip under the status bar. Returns the y under it.
fn call_strip(b: &mut QuadBuilder<'_>, c: &PhoneCall, x: f32, y: f32, w: f32, scale: f32, ar: bool) -> f32 {
    let s = |v: f32| (v * scale).round();
    let (top_h, hint_h) = (s(50.0), if c.hints.is_empty() { 0.0 } else { s(36.0) });
    let h = top_h + hint_h;
    let r = if hint_h > 0.0 { s(22.0) } else { h * 0.5 };
    let (fg, sub, what) = match c.state {
        CallState::Talking => {
            b.push_hgradient(x, y, w, h, r, t::SUCCESS, Rgba::new(0x22, 0xB8, 0xC8, 255), false);
            (INK, alpha(INK, 190), "On call")
        }
        CallState::Incoming => {
            b.push_hgradient(x, y, w, h, r, t::VL_PINK, t::VL_CORAL, false);
            (t::TEXT, alpha(t::TEXT, 215), "Incoming call")
        }
        CallState::Calling => {
            b.push_round_rect(x, y, w, h, r, t::SURFACE_2);
            b.push_outline(x, y, w, h, r, s(1.5).max(1.0), alpha(t::VL_CYAN, 170));
            (t::TEXT, t::VL_CYAN, "Calling\u{2026}")
        }
    };
    let d = s(34.0);
    let ay = y + ((top_h - d) * 0.5).round();
    avatar(b, mx(ar, x, w, x + s(8.0), d), ay, d, c.avatar, &c.name, scale);
    let tx = x + s(8.0) + d + s(10.0);
    let (npx, spx) = (s(14.0), s(11.0));
    let room = x + w - s(14.0) - tx;
    let block = text_h(b, npx) + text_h(b, spx) - s(2.0);
    let ny = y + ((top_h - block) * 0.5).round();
    {
        let _raw = crate::i18n::raw();
        let name = b.atlas().truncate_to_width(npx, &c.name, room);
        let nw = width(b, npx, &name);
        b.push_text(mx(ar, x, w, tx, nw), ny, npx, &name, fg, false);
    }
    let ww = width(b, spx, what);
    b.push_text(mx(ar, x, w, tx, ww), ny + text_h(b, npx) - s(2.0), spx, what, sub, false);
    if hint_h > 0.0 {
        // The keys on light caps across the bottom of the strip.
        let (ch, px) = (s(22.0), s(12.0));
        let list: Vec<String> = c.hints.iter().take(3).cloned().collect();
        let tw = hints_width(b, &list, ch, px, scale);
        let mut hx = (x + (w - tw) * 0.5).round();
        let hy = y + top_h + ((hint_h - ch) * 0.5).round() - s(4.0);
        let order: Vec<&String> = if ar { list.iter().rev().collect() } else { list.iter().collect() };
        for hnt in order {
            let (k, l) = hnt.split_once('\t').unwrap_or((hnt.as_str(), ""));
            let kw = (width(b, px, k) + s(14.0)).max(ch).round();
            b.push_round_rect(hx, hy, kw, ch, s(6.0), Rgba::new(255, 255, 255, 235));
            b.push_text((hx + (kw - width(b, px, k)) * 0.5).round(), (hy + (ch - text_h(b, px)) * 0.5).round(), px, k, INK, false);
            hx += kw;
            if !l.is_empty() {
                hx += s(7.0);
                b.push_text(hx, (hy + (ch - text_h(b, px)) * 0.5).round(), px, l, fg, false);
                hx += width(b, px, l);
            }
            hx += s(14.0);
        }
    }
    y + h
}

/// The home screen: a clock card, then the app grid.
#[allow(clippy::too_many_arguments)]
fn home(b: &mut QuadBuilder<'_>, apps: &[PhoneApp], selected: usize, clock: &str, server: &str, x: f32, y: f32, w: f32, bottom: f32, compact: bool, scale: f32, ar: bool) {
    let s = |v: f32| (v * scale).round();
    // Clock card (smaller under a call strip).
    let hh = if compact { s(64.0) } else { s(96.0) };
    let r = s(22.0);
    b.push_round_rect(x, y, w, hh, r, t::SURFACE_2);
    b.push_hgradient(x, y, w, hh, r, alpha(t::VL_PINK, 110), alpha(t::VL_VIOLET, 50), false);
    b.push_skewed((x + w * 0.58).round(), y, s(34.0), hh, 0.0, Rgba::new(255, 255, 255, 16));
    b.push_skewed((x + w * 0.58 + s(44.0)).round(), y, s(10.0), hh, 0.0, Rgba::new(255, 255, 255, 12));
    b.push_outline(x, y, w, hh, r, scale.max(1.0), Rgba::new(255, 255, 255, 34));
    let (big, small) = (if compact { s(30.0) } else { s(44.0) }, s(12.0));
    let inner = w - s(32.0);
    {
        let _raw = crate::i18n::raw();
        let cw = width(b, big, clock);
        let block = text_h(b, big) + text_h(b, small);
        let ty = y + ((hh - block) * 0.5).round();
        b.push_text(mx(ar, x, w, x + s(16.0), cw), ty, big, clock, t::TEXT, true);
        let name = b.atlas().truncate_to_width(small, server, inner);
        let nw = width(b, small, &name);
        b.push_text(mx(ar, x, w, x + s(16.0), nw), ty + text_h(b, big), small, &name, t::TEXT2, false);
    }
    let mark = "VICE LINK";
    let mpx = s(10.0);
    let mw = width(b, mpx, mark);
    b.push_text_slanted(mx(ar, x, w, x + w - s(16.0) - mw, mw), y + s(14.0), mpx, mark, alpha(t::TEXT, 190));

    // App grid, three across; scrolls by rows to keep the lit tile in view.
    if apps.is_empty() {
        return;
    }
    let gy = y + hh + s(18.0);
    let cell_w = (w / 3.0).floor();
    let tile = s(58.0);
    let cell_h = tile + s(34.0);
    let rows = apps.len().div_ceil(3);
    let vis = (((bottom - gy) / cell_h).floor() as usize).max(1);
    let sel = selected.min(apps.len() - 1);
    let first = (sel / 3).saturating_sub(vis - 1).min(rows.saturating_sub(vis));
    let lpx = s(12.0);
    for (i, app) in apps.iter().enumerate().skip(first * 3).take(vis * 3) {
        let (row, col) = (i / 3 - first, i % 3);
        let col = if ar { 2 - col } else { col };
        let cx = x + cell_w * col as f32 + cell_w * 0.5;
        let lit = i == sel;
        let grow = if lit { s(4.0) } else { 0.0 };
        let ts = tile + grow * 2.0;
        let tx = (cx - ts * 0.5).round();
        let ty = gy + row as f32 * cell_h - grow;
        let tr = (ts * 0.29).round();
        let (c0, c1) = accent(app.accent);
        if lit {
            b.push_shadow(tx, ty, ts, ts, tr, s(18.0), s(2.0), alpha(c0, 150));
            let o = s(4.0);
            b.push_outline(tx - o, ty - o, ts + o * 2.0, ts + o * 2.0, tr + o, s(2.0), alpha(t::TEXT, 235));
        }
        b.push_gradient(tx, ty, ts, ts, tr, c0, c1);
        b.push_gradient(tx, ty, ts, (ts * 0.5).round(), tr, Rgba::new(255, 255, 255, 46), Rgba::new(255, 255, 255, 0));
        let ih = (ts * 0.48).round();
        let ink = on(app.accent);
        if app_icon(b, (cx - ih * 0.5).round(), ty + ((ts - ih) * 0.5).round(), ih, app.icon, ink) <= 0.0 {
            let letter = app.label.chars().next().map(|c| c.to_uppercase().to_string()).unwrap_or_default();
            let gp = (ts * 0.42).round();
            b.push_text((cx - width(b, gp, &letter) * 0.5).round(), ty + ((ts - text_h(b, gp)) * 0.5).round(), gp, &letter, ink, false);
        }
        if app.badge > 0 {
            let n = if app.badge > 99 { "99+".to_string() } else { app.badge.to_string() };
            let (bh, bpx) = (s(20.0), s(11.0));
            let bw = (width(b, bpx, &n) + s(10.0)).max(bh).round();
            let bx = if ar { tx - bw * 0.35 } else { tx + ts - bw * 0.65 }.round();
            let by = ty - (bh * 0.35).round();
            let ring = s(2.0).max(1.0);
            b.push_round_rect(bx - ring, by - ring, bw + ring * 2.0, bh + ring * 2.0, (bh + ring * 2.0) * 0.5, t::BG);
            b.push_round_rect(bx, by, bw, bh, bh * 0.5, t::DANGER);
            b.push_text((bx + (bw - width(b, bpx, &n)) * 0.5).round(), (by + (bh - text_h(b, bpx)) * 0.5).round(), bpx, &n, t::TEXT, false);
        }
        let label = b.atlas().truncate_to_width(lpx, &app.label, cell_w - s(4.0));
        let lw = width(b, lpx, &label);
        b.push_text((cx - lw * 0.5).round(), gy + row as f32 * cell_h + tile + s(8.0), lpx, &label, if lit { t::TEXT } else { t::TEXT2 }, true);
    }
}

/// A page: the coloured header, the wallet card, then the rows.
#[allow(clippy::too_many_arguments)]
fn page(b: &mut QuadBuilder<'_>, pg: &PhonePage, x: f32, mut y: f32, w: f32, bottom: f32, scale: f32, ar: bool) {
    let s = |v: f32| (v * scale).round();
    let (c0, c1) = accent(pg.accent);
    let ink = on(pg.accent);
    let bh = s(62.0);
    let r = s(20.0);
    b.push_hgradient(x, y, w, bh, r, c0, c1, false);
    b.push_skewed((x + w * 0.62).round(), y, s(30.0), bh, 0.0, Rgba::new(255, 255, 255, 26));
    b.push_skewed((x + w * 0.62 + s(38.0)).round(), y, s(9.0), bh, 0.0, Rgba::new(255, 255, 255, 20));
    let d = s(38.0);
    let dx = mx(ar, x, w, x + s(12.0), d);
    let dy = y + ((bh - d) * 0.5).round();
    b.push_round_rect(dx, dy, d, d, d * 0.5, alpha(ink, 40));
    let ih = s(22.0);
    if app_icon(b, dx + ((d - ih) * 0.5).round(), dy + ((d - ih) * 0.5).round(), ih, pg.icon, ink) <= 0.0 {
        let gp = s(18.0);
        let l = pg.title.chars().next().map(|c| c.to_string()).unwrap_or_default();
        b.push_text(dx + ((d - width(b, gp, &l)) * 0.5).round(), dy + ((d - text_h(b, gp)) * 0.5).round(), gp, &l, ink, false);
    }
    let tx = x + s(12.0) + d + s(12.0);
    let room = x + w - s(12.0) - tx;
    let (tpx, spx) = (s(18.0), s(11.0));
    let has_sub = !pg.sub.is_empty();
    let block = text_h(b, tpx) + if has_sub { text_h(b, spx) - s(2.0) } else { 0.0 };
    let ty = y + ((bh - block) * 0.5).round();
    let title = b.atlas().truncate_to_width(tpx, &pg.title, room);
    let tw = width(b, tpx, &title);
    b.push_text(mx(ar, x, w, tx, tw), ty, tpx, &title, ink, false);
    if has_sub {
        let sub = b.atlas().truncate_to_width(spx, &pg.sub, room);
        let sw = width(b, spx, &sub);
        b.push_text(mx(ar, x, w, tx, sw), ty + text_h(b, tpx) - s(2.0), spx, &sub, alpha(ink, 200), false);
    }
    y += bh + s(12.0);

    if let Some(PhoneCard::Wallet { cash, bank }) = &pg.card {
        y = wallet(b, *cash, *bank, x, y, w, scale, ar) + s(12.0);
    }

    let n = pg.rows.len();
    if n == 0 {
        let px = s(13.0);
        let msg = "Nothing here yet";
        let mw = width(b, px, msg);
        b.push_text((x + (w - mw) * 0.5).round(), y + s(16.0), px, msg, t::MUTED, false);
        return;
    }
    let (row_h, gap) = (s(44.0), s(6.0));
    let vis = (((bottom - y + gap) / (row_h + gap)).floor() as usize).max(1);
    let sel = pg.selected.min(n - 1);
    let start = sel.saturating_sub(vis.saturating_sub(2)).min(n.saturating_sub(vis));
    let shown = vis.min(n - start);
    // Scroll bar in the margin when the list is longer than the screen.
    if n > vis {
        let track_h = shown as f32 * (row_h + gap) - gap;
        let bw = s(3.0).max(2.0);
        let bx = if ar { x - s(9.0) } else { x + w + s(6.0) };
        b.push_round_rect(bx, y, bw, track_h, bw * 0.5, Rgba::new(255, 255, 255, 22));
        let thumb = (track_h * vis as f32 / n as f32).max(s(18.0));
        let ty = y + (track_h - thumb) * start as f32 / (n - vis) as f32;
        b.push_round_rect(bx, ty.round(), bw, thumb.round(), bw * 0.5, alpha(c0, 200));
    }
    for (k, row) in pg.rows.iter().enumerate().skip(start).take(shown) {
        let ry = y + (k - start) as f32 * (row_h + gap);
        draw_row(b, row, x, ry, w, row_h, k == sel, pg.accent, scale, ar);
    }
}

/// The wallet: a credit-card style card in the signature gradient.
#[allow(clippy::too_many_arguments)]
fn wallet(b: &mut QuadBuilder<'_>, cash: i64, bank: i64, x: f32, y: f32, w: f32, scale: f32, ar: bool) -> f32 {
    let s = |v: f32| (v * scale).round();
    let h = s(118.0);
    let r = s(18.0);
    b.push_hgradient(x, y, w, h, r, t::VL_PINK, t::VL_CORAL, false);
    b.push_gradient(x, y, w, h, r, Rgba::new(255, 255, 255, 30), Rgba::new(0, 0, 0, 40));
    b.push_skewed((x + w * 0.52).round(), y, s(64.0), h, 0.0, Rgba::new(255, 255, 255, 30));
    b.push_skewed((x + w * 0.52 + s(76.0)).round(), y, s(14.0), h, 0.0, Rgba::new(255, 255, 255, 22));
    b.push_outline(x, y, w, h, r, scale.max(1.0), Rgba::new(255, 255, 255, 60));
    let pad = s(16.0);
    let mark = "VICE LINK";
    let mpx = s(12.0);
    let mw = width(b, mpx, mark);
    b.push_text_slanted(mx(ar, x, w, x + pad, mw), y + s(12.0), mpx, mark, t::ON_WARM);
    // The card's chip.
    let (cw, ch) = (s(30.0), s(22.0));
    let cx = mx(ar, x, w, x + w - pad - cw, cw);
    b.push_gradient(cx, y + s(12.0), cw, ch, s(5.0), Rgba::new(255, 236, 190, 230), Rgba::new(230, 180, 110, 230));
    b.push_outline(cx, y + s(12.0), cw, ch, s(5.0), scale.max(1.0), Rgba::new(120, 70, 30, 110));
    let lpx = s(10.0);
    let label = "Cash";
    let lw = width(b, lpx, label);
    b.push_text(mx(ar, x, w, x + pad, lw), y + s(44.0), lpx, label, alpha(t::ON_WARM, 190), false);
    let money_px = s(32.0);
    let cash_s = crate::model::money_text(cash);
    let mw = b.atlas().measure_text_face(money_px, &cash_s, true).width;
    let my = y + s(56.0);
    b.push_text_face(mx(ar, x, w, x + pad, mw), my, money_px, &cash_s, t::TEXT, true, true);
    let bpx = s(12.0);
    // Label and amount drawn apart: one Arabic line would reorder the amount's digits.
    let amount = crate::model::money_text(bank);
    let (lw, aw) = (width(b, bpx, "Bank"), width(b, bpx, &amount));
    let by = y + h - s(12.0) - text_h(b, bpx);
    b.push_text(mx(ar, x, w, x + w - pad - aw, aw), by, bpx, &amount, t::ON_WARM, false);
    b.push_text(mx(ar, x, w, x + w - pad - aw - s(6.0) - lw, lw), by, bpx, "Bank", alpha(t::ON_WARM, 190), false);
    y + h
}

/// One row as a pill; the selected one lit in the page's accent.
#[allow(clippy::too_many_arguments)]
fn draw_row(b: &mut QuadBuilder<'_>, row: &PhoneRow, x: f32, y: f32, w: f32, h: f32, sel: bool, acc: PhoneAccent, scale: f32, ar: bool) {
    let s = |v: f32| (v * scale).round();
    let (c0, c1) = accent(acc);
    let px = s(14.0);
    let th = text_h(b, px);
    let ty = y + ((h - th) * 0.5).round();
    let (back, fwd) = if ar { ("\u{203A}", "\u{2039}") } else { ("\u{2039}", "\u{203A}") };

    if row.kind == PhoneRowKind::Back {
        // A small chip, not a full row.
        let ch = s(28.0);
        let cy = y + ((h - ch) * 0.5).round();
        let label = if row.text.is_empty() { "Back" } else { row.text.as_str() };
        let lw = width(b, px, label);
        let aw = width(b, s(16.0), back);
        let cw = s(12.0) + aw + s(6.0) + lw + s(14.0);
        let cx = mx(ar, x, w, x, cw);
        if sel {
            b.push_hgradient(cx, cy, cw, ch, ch * 0.5, c0, c1, false);
        } else {
            b.push_round_rect(cx, cy, cw, ch, ch * 0.5, Rgba::new(255, 255, 255, 20));
            b.push_outline(cx, cy, cw, ch, ch * 0.5, scale.max(1.0), Rgba::new(255, 255, 255, 30));
        }
        let col = if sel { on(acc) } else { t::TEXT };
        let ay = cy + ((ch - text_h(b, s(16.0))) * 0.5).round() - s(1.0);
        b.push_text(mx(ar, cx, cw, cx + s(12.0), aw), ay, s(16.0), back, col, false);
        b.push_text(mx(ar, cx, cw, cx + s(12.0) + aw + s(6.0), lw), cy + ((ch - th) * 0.5).round(), px, label, col, false);
        return;
    }

    let info = row.kind == PhoneRowKind::Info;
    let danger = row.kind == PhoneRowKind::Danger;
    let lit = sel && !info;
    let (f0, f1, ink) = if danger { (t::DANGER, Rgba::new(0xD8, 0x3A, 0x5E, 255), t::TEXT) } else { (c0, c1, on(acc)) };
    let rr = h * 0.5;
    if lit {
        // The screen's one glow.
        b.push_shadow(x, y, w, h, rr, s(14.0), s(2.0), alpha(f0, 120));
        b.push_hgradient(x, y, w, h, rr, f0, f1, false);
        b.push_gradient(x, y, w, (h * 0.5).round(), rr, Rgba::new(255, 255, 255, 34), Rgba::new(255, 255, 255, 0));
    } else if !info {
        b.push_round_rect(x, y, w, h, rr, Rgba::new(255, 255, 255, 14));
        b.push_outline(x, y, w, h, rr, scale.max(1.0), Rgba::new(255, 255, 255, 20));
    }
    let text_col = if lit { ink } else if info { t::MUTED } else if danger { t::DANGER } else { t::TEXT };
    let dim_col = if lit { alpha(ink, 190) } else { t::MUTED };

    // Leading: picture, or a dot for actions.
    let mut lead = x + s(16.0);
    if row.person {
        let d = s(32.0);
        avatar(b, mx(ar, x, w, x + s(6.0), d), y + ((h - d) * 0.5).round(), d, row.avatar, &row.text, scale);
        lead = x + s(6.0) + d + s(10.0);
    } else if matches!(row.kind, PhoneRowKind::Do | PhoneRowKind::Danger) {
        let dd = s(8.0);
        let dot = if lit { ink } else if danger { t::DANGER } else { c0 };
        b.push_round_rect(mx(ar, x, w, x + s(16.0), dd), y + ((h - dd) * 0.5).round(), dd, dd, dd * 0.5, dot);
        lead = x + s(16.0) + dd + s(10.0);
    }

    // Trailing: chevron for Go, then the detail.
    let mut end = x + w - s(16.0);
    if row.kind == PhoneRowKind::Go {
        let cpx = s(18.0);
        let cw = width(b, cpx, fwd);
        b.push_text(mx(ar, x, w, end - cw, cw), y + ((h - text_h(b, cpx)) * 0.5).round() - s(1.0), cpx, fwd, if lit { ink } else { t::MUTED }, false);
        end -= cw + s(8.0);
    }
    let dpx = s(12.0);
    if !row.detail.is_empty() {
        let max_d = (w * 0.38).round();
        let det = b.atlas().truncate_to_width(dpx, &row.detail, max_d);
        let dw = width(b, dpx, &det);
        b.push_text(mx(ar, x, w, end - dw, dw), y + ((h - text_h(b, dpx)) * 0.5).round(), dpx, &det, dim_col, false);
        end -= dw + s(10.0);
    }
    let star = if row.friend { s(14.0) + s(6.0) } else { 0.0 };
    let room = (end - lead - star).max(0.0);
    let (name, nw) = {
        // A person's name is drawn as written.
        let _raw = row.person.then(crate::i18n::raw);
        let name = b.atlas().truncate_to_width(px, &row.text, room);
        let nw = width(b, px, &name);
        (name, nw)
    };
    {
        let _raw = row.person.then(crate::i18n::raw);
        b.push_text(mx(ar, x, w, lead, nw), ty, px, &name, text_col, !lit);
    }
    if row.friend {
        let sh = s(14.0);
        let sx = lead + nw + s(6.0);
        let col = if lit { ink } else { t::WARNING };
        if b.push_icon_tinted(mx(ar, x, w, sx, sh), y + ((h - sh) * 0.5).round(), sh, u32::from(crate::icons::ui::STAR), col) <= 0.0 {
            b.push_text(mx(ar, x, w, sx, width(b, px, "*")), ty, px, "*", col, false);
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::layout::build_layout;
    use crate::model::*;

    fn full_page(rows: usize, selected: usize) -> PhoneView {
        let mut list = vec![PhoneRow { text: "Back".into(), kind: PhoneRowKind::Back, ..Default::default() }];
        for i in 0..rows {
            list.push(PhoneRow { text: format!("Player Number {i} With A Long Name"), detail: format!("ID {}", 1000 + i), kind: PhoneRowKind::Go, person: true, friend: i % 3 == 0, avatar: Some(0x1_0400 + i as u32), ..Default::default() });
        }
        list.push(PhoneRow { text: "Leave".into(), kind: PhoneRowKind::Danger, ..Default::default() });
        list.push(PhoneRow { text: "Only words".into(), kind: PhoneRowKind::Info, ..Default::default() });
        PhoneView {
            slide: 255,
            clock: "21:40".into(),
            server: "Sunset Drive Free Roam With A Long Name".into(),
            ping_ms: Some(46),
            screen: PhoneScreen::Page(PhonePage { title: "Players".into(), sub: "12 here".into(), icon: 33, accent: PhoneAccent::Cyan, card: Some(PhoneCard::Wallet { cash: 1_234_567, bank: -20 }), rows: list, selected }),
            call: Some(PhoneCall { name: "Kai".into(), state: CallState::Incoming, avatar: None, hints: vec!["Y\tAnswer".into(), "X\tDecline".into()] }),
            hints: vec!["Enter\tOpen".into(), "Backspace\tBack".into(), "Up/Down\tMove".into()],
        }
    }

    fn home(n: usize, selected: usize) -> PhoneView {
        let apps = (0..n).map(|i| PhoneApp { label: format!("App {i}"), icon: 32 + i as u8, accent: PhoneAccent::Violet, badge: i as u32 * 40 }).collect();
        PhoneView { slide: 255, clock: "9:05".into(), screen: PhoneScreen::Home { apps, selected }, ..Default::default() }
    }

    #[test]
    fn the_glass_picture_is_the_phone_screen() {
        let px = crate::preview::phone_glass_rgba(&home(8, 3), 512);
        assert_eq!(px.len(), 512 * 512 * 4);
        // Middle of the screen: the screen's dark glass, not the black around the phone.
        let at = |x: usize, y: usize| &px[(y * 512 + x) * 4..(y * 512 + x) * 4 + 4];
        assert!(at(256, 256)[3] == 255 && at(256, 256)[..3].iter().any(|&c| c > 8), "{:?}", at(256, 256));
        if let Ok(dir) = std::env::var("VICELINK_PREVIEW_DIR") {
            let rgb: Vec<u8> = (0..512).flat_map(|y| std::iter::once(0u8).chain((0..512).flat_map(move |x| [0usize, 1, 2].map(|c| (y * 512 + x) * 4 + c)).map(|i| px[i])).collect::<Vec<_>>()).collect();
            std::fs::write(format!("{dir}/phone-glass.png"), crate::preview::encode_png_rgb(512, 512, &rgb)).unwrap();
        }
    }

    #[test]
    fn phone_fits_the_budget_and_never_panics() {
        let a = crate::font::FontAtlas::builtin();
        let views = [full_page(20, 7), full_page(20, 500), full_page(0, 0), home(8, 3), home(8, 99), home(0, 0), home(30, 29), PhoneView { slide: 255, ..Default::default() }];
        for ar in [false, true] {
            crate::i18n::set_arabic(ar);
            for v in &views {
                for slide in [1u8, 100, 255] {
                    let mut st = UiState::new();
                    st.set_hud(Hud { phone: Some(PhoneView { slide, ..v.clone() }), ..Hud::new("x", "") });
                    for (w, h) in [(1920, 1080), (1280, 720), (3840, 2160), (800, 600)] {
                        let out = build_layout(&st, &a, w, h);
                        assert!(out.quads.len() < crate::quad::MAX_QUADS / 2, "{w}x{h}: {}", out.quads.len());
                        if slide == 255 {
                            for q in &out.quads {
                                assert!(q.pos_px[0] >= -1.0 && q.pos_px[0] + q.size_px[0] <= w as f32 + 1.0, "{w}x{h} x {:?}", q.pos_px);
                            }
                        }
                    }
                }
            }
        }
        crate::i18n::set_arabic(false);
        // Put away: nothing of it is drawn.
        let mut st = UiState::new();
        st.set_hud(Hud { phone: Some(PhoneView { slide: 0, ..home(8, 0) }), ..Hud::new("x", "") });
        let with = build_layout(&st, &a, 1920, 1080).quads.len();
        st.set_hud(Hud::new("x", ""));
        assert_eq!(with, build_layout(&st, &a, 1920, 1080).quads.len());
    }
}
