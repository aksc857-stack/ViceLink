// SPDX-License-Identifier: GPL-3.0-or-later
//! Race overlay (0.24.0), the same glass cards as the 1v1:
//! - the invitation / open race card (top centre) with key caps and a shrinking time bar;
//! - one column on the right: the lobby (who is coming, who is ready), then the race panel
//!   (place in block font, lap or checkpoint, time, distance to the next checkpoint, the
//!   standings), then the results;
//! - the countdown and the finish as big block text in the centre;
//! - a red pill at the top centre when the server sends us back.

use crate::duel_overlay::{big_text, centered};
use crate::layout::QuadBuilder;
use crate::model::{RaceCard, RaceHud, RaceInviteCard, RacePanel, RaceRow};
use crate::quad::Rgba;
use crate::theme::{self as t, fade};

const RED: Rgba = crate::theme::DANGER;

pub(crate) fn draw(b: &mut QuadBuilder<'_>, r: &RaceHud, vw: f32, vh: f32, scale: f32) {
    if let Some(p) = &r.panel {
        panel(b, p, vw, vh, scale);
    } else if let Some(c) = &r.card {
        card(b, c, vw, vh, scale);
    }
    if let Some(i) = &r.invite {
        invite(b, i, vw, scale);
    }
    if let Some(w) = &r.warning {
        warning(b, w, vw, scale);
    }
    if let Some(big) = &r.big {
        big_text(b, big, "", vw, vh, scale);
    }
}

/// The right column: under the notifications (top right), never off the bottom.
fn column(vw: f32, vh: f32, scale: f32, h: f32) -> (f32, f32, f32) {
    let w = (340.0 * scale).round().min(vw * 0.4);
    let x = (vw - w - 24.0 * scale).round();
    let y = (vh * 0.30).max(280.0 * scale).min(vh - h - 24.0 * scale).max(8.0).round();
    (x, y, w)
}

fn row_tone(tone: u8) -> Rgba {
    match tone {
        1 => t::GOOD,
        2 => t::WARN,
        3 => t::MUTED,
        // Team Deathmatch rows (0.25.0): the number is a score (gold); the name carries the team.
        4 | 5 => t::SCORE,
        _ => t::TEXT2,
    }
}

/// One standings / lobby line; returns its height.
fn row(b: &mut QuadBuilder<'_>, r: &RaceRow, x: f32, y: f32, w: f32, scale: f32) -> f32 {
    let h = (26.0 * scale).round();
    if r.me {
        b.push_round_rect(x, y, w, h, (t::R_CARD * scale).round(), t::SELECT_SOFT);
        b.push_round_rect(x, y + (5.0 * scale).round(), (3.0 * scale).round().max(2.0), h - (10.0 * scale).round(), 1.0, t::ACCENT);
    }
    let px = (13.0 * scale).round();
    let pad = (10.0 * scale).round();
    let mut tx = x + pad;
    if r.place > 0 {
        let pl = r.place.to_string();
        b.push_text(tx, y + ((h - px) * 0.5).round() - 1.0, px, &pl, if r.place == 1 { t::WARN } else { t::MUTED }, true);
        tx += (26.0 * scale).round();
    }
    let dw = b.atlas().measure_text(px, &r.detail).width;
    let name = b.atlas().truncate_to_width(px, &r.name, (x + w - pad - dw - (10.0 * scale).round() - tx).max(0.0));
    let name_color = match r.tone {
        4 => t::MATE,
        5 => t::ENEMY,
        _ if r.me => t::TEXT,
        _ => t::TEXT2,
    };
    b.push_text(tx, y + ((h - px) * 0.5).round() - 1.0, px, &name, name_color, true);
    b.push_text(x + w - pad - dw, y + ((h - px) * 0.5).round() - 1.0, px, &r.detail, row_tone(r.tone), false);
    h
}

fn rows_height(n: usize, scale: f32) -> f32 {
    n as f32 * ((26.0 + 2.0) * scale).round()
}

fn panel(b: &mut QuadBuilder<'_>, p: &RacePanel, vw: f32, vh: f32, scale: f32) {
    let pad = (18.0 * scale).round();
    let cell = (6.0 * scale).round().max(3.0);
    let top_h = cell * 7.0;
    let rows_h = rows_height(p.rows.len(), scale);
    let h = pad + top_h + (16.0 * scale).round() + (4.0 * scale).round() + (14.0 * scale).round() + (18.0 * scale).round() + if p.rows.is_empty() { 0.0 } else { (14.0 * scale).round() + rows_h } + pad;
    let (x, y, w) = column(vw, vh, scale, h);
    t::panel(b, x, y, w, h, t::R_PANEL, t::SURFACE, scale, 255);
    // Our place, large, "/5" after it.
    let place = if p.place == 0 { "-".to_owned() } else { p.place.to_string() };
    let place_px = (46.0 * scale).round();
    let pm = b.atlas().measure_text(place_px, &place);
    b.push_text(x + pad, y + pad + top_h - pm.height, place_px, &place, t::ACCENT, true);
    let of = format!("/{}", p.racers);
    let of_px = (18.0 * scale).round();
    b.push_text(x + pad + pm.width + (8.0 * scale).round(), y + pad + top_h - of_px - (4.0 * scale).round(), of_px, &of, t::MUTED, true);
    // Lap or checkpoint, and the time, on the right.
    let small = (11.0 * scale).round();
    let pw2 = b.atlas().measure_text(small, &p.progress).width;
    b.push_text(x + w - pad - pw2, y + pad + (2.0 * scale).round(), small, &p.progress, t::CYAN, false);
    let time_px = (24.0 * scale).round();
    let tw = b.atlas().measure_text(time_px, &p.time).width;
    b.push_text(x + w - pad - tw, y + pad + top_h - time_px, time_px, &p.time, t::TEXT, true);
    // Progress through the race.
    let by = y + pad + top_h + (16.0 * scale).round();
    let bh = (4.0 * scale).round().max(2.0);
    let bw = w - pad * 2.0;
    b.push_round_rect(x + pad, by, bw, bh, bh * 0.5, t::BAR_OFF);
    let done = f32::from(p.progress_permille.min(1000)) / 1000.0;
    if done > 0.0 {
        b.push_round_rect(x + pad, by, (bw * done).round().max(bh), bh, bh * 0.5, t::ACCENT);
    }
    // Next checkpoint.
    let ny = by + bh + (14.0 * scale).round();
    b.push_text(x + pad, ny, (14.0 * scale).round(), &p.next, t::TEXT2, false);
    if !p.rows.is_empty() {
        let dy = ny + (18.0 * scale).round() + (6.0 * scale).round();
        b.push_rect(x + pad, dy, w - pad * 2.0, scale.max(1.0), t::DIVIDER);
        let mut ry = dy + (8.0 * scale).round();
        for r in &p.rows {
            ry += row(b, r, x + (8.0 * scale).round(), ry, w - (16.0 * scale).round(), scale) + (2.0 * scale).round();
        }
    }
}

pub(crate) fn card(b: &mut QuadBuilder<'_>, c: &RaceCard, vw: f32, vh: f32, scale: f32) {
    let pad = (18.0 * scale).round();
    let small = (11.0 * scale).round();
    let track_px = (18.0 * scale).round();
    let hint_h = if c.hint.is_empty() { 0.0 } else { (30.0 * scale).round() + (12.0 * scale).round() };
    let h = pad + small + (8.0 * scale).round() + track_px + (14.0 * scale).round() + rows_height(c.rows.len(), scale) + hint_h + pad;
    let (x, y, w) = column(vw, vh, scale, h);
    t::panel(b, x, y, w, h, t::R_PANEL, t::SURFACE, scale, 255);
    // A rose | cyan rule along the top, as on the duel cards.
    let inset = (16.0 * scale).round();
    let rh = (2.0 * scale).round().max(2.0);
    let half = (w - inset * 2.0) / 2.0;
    b.push_round_rect(x + inset, y, half, rh, rh * 0.5, t::ACCENT);
    b.push_round_rect(x + inset + half, y, half, rh, rh * 0.5, t::CYAN);
    b.push_text(x + pad, y + pad, small, &c.title, t::CYAN, false);
    let rw = b.atlas().measure_text(small, &c.right).width;
    b.push_text(x + w - pad - rw, y + pad, small, &c.right, t::MUTED, false);
    let ty = y + pad + small + (8.0 * scale).round();
    let track = b.atlas().truncate_to_width(track_px, &c.track, w - pad * 2.0);
    b.push_text(x + pad, ty, track_px, &track, t::TEXT, true);
    let mut ry = ty + track_px + (14.0 * scale).round();
    for r in &c.rows {
        ry += row(b, r, x + (8.0 * scale).round(), ry, w - (16.0 * scale).round(), scale) + (2.0 * scale).round();
    }
    if !c.hint.is_empty() {
        let ph = (30.0 * scale).round();
        let py = ry + (10.0 * scale).round();
        let color = match c.hint_tone {
            1 => t::GOOD,
            2 => t::WARN,
            _ => t::TEXT2,
        };
        b.push_round_rect(x + pad, py, w - pad * 2.0, ph, ph * 0.5, t::RAISED);
        let px = (13.0 * scale).round();
        let hint = b.atlas().truncate_to_width(px, &c.hint, w - pad * 4.0);
        centered(b, x + w / 2.0, py + ((ph - px) * 0.5).round() - 1.0, px, &hint, color);
    }
}

fn invite(b: &mut QuadBuilder<'_>, i: &RaceInviteCard, vw: f32, scale: f32) {
    let w = (480.0 * scale).round().min(vw - 32.0 * scale);
    let h = (128.0 * scale).round();
    let x = ((vw - w) / 2.0).round();
    let y = (160.0 * scale).round();
    let pad = (18.0 * scale).round();
    t::panel(b, x, y, w, h, 14.0, t::SURFACE_SOLID, scale, 255);
    let inset = (16.0 * scale).round();
    let rh = (2.0 * scale).round().max(2.0);
    let half = (w - inset * 2.0) / 2.0;
    b.push_round_rect(x + inset, y, half, rh, rh * 0.5, t::ACCENT);
    b.push_round_rect(x + inset + half, y, half, rh, rh * 0.5, t::CYAN);
    // The emblem: a gradient tile with the game's racing icon (a flag-less "GO" without it).
    let em = (52.0 * scale).round();
    let ey = y + pad + (2.0 * scale).round();
    b.push_gradient(x + pad, ey, em, em, (12.0 * scale).round(), t::ACCENT, Rgba::new(150, 44, 98, 255));
    let ih = (30.0 * scale).round();
    let iw = crate::icons::icon_atlas().map_or(0.0, |at| (ih * at.aspect(u32::from(crate::icons::ui::RACING))).round());
    if iw <= 0.0 || b.push_icon_tinted(x + pad + ((em - iw) * 0.5).round(), ey + ((em - ih) * 0.5).round(), ih, u32::from(crate::icons::ui::RACING), t::TEXT) <= 0.0 {
        let go_px = (20.0 * scale).round();
        let m = b.atlas().measure_text(go_px, "GO");
        b.push_text(x + pad + ((em - m.width) * 0.5).round(), ey + ((em - m.height) * 0.5).round(), go_px, "GO", t::TEXT, true);
    }
    let tx = x + pad + em + (16.0 * scale).round();
    let small = (11.0 * scale).round();
    b.push_text(tx, y + pad, small, &i.title, t::CYAN, false);
    let line_px = (17.0 * scale).round();
    let line = b.atlas().truncate_to_width(line_px, &i.line, x + w - pad - tx);
    b.push_text(tx, y + pad + small + (6.0 * scale).round(), line_px, &line, t::TEXT, true);
    let sub_px = (12.0 * scale).round();
    let sub = b.atlas().truncate_to_width(sub_px, &i.sub, x + w - pad - tx);
    b.push_text(tx, y + pad + small + line_px + (14.0 * scale).round(), sub_px, &sub, t::MUTED, false);
    let cap_h = (24.0 * scale).round();
    let ky = y + h - pad - cap_h - (4.0 * scale).round();
    let kpx = (12.0 * scale).round();
    let used = t::key_hint(b, x + pad, ky, cap_h, kpx, &i.accept_key, &i.accept_label, true, scale, 255);
    t::key_hint(b, x + pad + used + (20.0 * scale).round(), ky, cap_h, kpx, &i.decline_key, "Not now", false, scale, 255);
    let secs = format!("{}s", i.seconds_left);
    let sw = b.atlas().measure_text(kpx, &secs);
    b.push_text(x + w - pad - sw.width, ky + ((cap_h - sw.height) * 0.5).round(), kpx, &secs, t::MUTED, false);
    let left = f32::from(i.left_permille.min(1000)) / 1000.0;
    let bar_h = (3.0 * scale).round().max(2.0);
    let (bx, bw, by) = (x + pad, w - pad * 2.0, y + h - (9.0 * scale).round());
    b.push_round_rect(bx, by, bw, bar_h, bar_h * 0.5, t::BAR_OFF);
    if left > 0.0 {
        b.push_round_rect(bx, by, (bw * left).round().max(bar_h), bar_h, bar_h * 0.5, if left < 0.33 { RED } else { t::CYAN });
    }
}

fn warning(b: &mut QuadBuilder<'_>, text: &str, vw: f32, scale: f32) {
    let px = (14.0 * scale).round();
    let ext = b.atlas().measure_text(px, text);
    let pad = (18.0 * scale).round();
    let ph = (32.0 * scale).round();
    let ww = ext.width + pad * 2.0;
    let cx = vw / 2.0;
    let wy = (114.0 * scale).round();
    let wx = (cx - ww / 2.0).round();
    b.push_shadow(wx, wy, ww, ph, ph * 0.5, (14.0 * scale).round(), (3.0 * scale).round(), t::alpha(RED, 90));
    b.push_round_rect(wx, wy, ww, ph, ph * 0.5, fade(RED, 230));
    b.push_text((cx - ext.width / 2.0).round(), wy + ((ph - ext.height) * 0.5).round(), px, text, t::TEXT, false);
}
