// SPDX-License-Identifier: GPL-3.0-or-later
//! HUD overlays: notifications (top right), the join / leave card (top centre), who is talking
//! (right edge), the death card (bottom centre with a countdown ring) and the scoreboard (centre,
//! while its key is held).
//!
//! 0.15.0: every one is a card in the shared design system ([`crate::theme`]): dark glass,
//! soft shadow, light hairline, rounded corners, one color per meaning (green good, red danger,
//! amber warning, blue private / information, rose = you).

use crate::layout::QuadBuilder;
use crate::model::{DeathCard, Hud, PlayerBanner, Scoreboard, Toast, ToastTone, VoiceRow};
use crate::quad::Rgba;
use crate::theme::{self as t, fade};

/// Most notifications shown at once.
pub const MAX_TOASTS: usize = 4;

fn tone_color(tone: ToastTone) -> Rgba {
    match tone {
        ToastTone::Neutral => Rgba::new(210, 216, 226, 255),
        ToastTone::Good => t::GOOD,
        ToastTone::Bad => t::BAD,
        ToastTone::Warn => t::WARN,
        ToastTone::Whisper => t::INFO,
    }
}

/// `top`: the y under whatever the top centre already shows (notice banner, status pill).
pub(crate) fn draw(b: &mut QuadBuilder<'_>, hud: &Hud, vw: f32, vh: f32, scale: f32, top: f32) {
    if let Some(d) = &hud.death {
        death(b, d, vw, vh, scale);
    }
    if let Some(d) = &hud.duel {
        crate::duel_overlay::draw(b, d, vw, vh, scale);
    }
    if let Some(r) = &hud.race {
        crate::race_overlay::draw(b, r, vw, vh, scale);
    }
    if let Some(m) = &hud.tdm {
        crate::tdm_overlay::draw(b, m, vw, vh, scale);
    }
    if let Some(p) = &hud.prompt {
        crate::duel_overlay::prompt(b, p, vw, vh, scale);
    }
    let below_money = hud.money.as_ref().map_or((16.0 * scale).round(), |m| money(b, m, vw, vh, scale));
    toasts(b, &hud.toasts, vw, scale, below_money);
    voice(b, &hud.voice, vw, vh, scale);
    let top = hud.announcement.as_ref().map_or(top, |a| announcement(b, a, vw, scale, top));
    if let Some(p) = &hud.banner {
        banner(b, p, vw, scale, top);
    }
    if let Some(sb) = &hud.scoreboard {
        scoreboard(b, sb, vw, vh, scale);
    }
}

/// Notification cards, top right, newest at the bottom: a tone badge, then the text. They slide
/// in from the right and fade (`slide` / `alpha` come from the mod).
fn toasts(b: &mut QuadBuilder<'_>, list: &[Toast], vw: f32, scale: f32, top: f32) {
    let px = (14.0 * scale).round();
    let pad_x = (14.0 * scale).round();
    let h = (44.0 * scale).round();
    let badge = (24.0 * scale).round();
    let gap = (8.0 * scale).round();
    let margin = (16.0 * scale).round();
    let mut y = top;
    let max_w = (vw * 0.30).max(240.0 * scale);
    for toast in list.iter().rev().take(MAX_TOASTS).rev() {
        let a = toast.alpha;
        if a == 0 {
            continue;
        }
        let text = b.atlas().truncate_to_width(px, &toast.text, max_w);
        let tw = b.measure_with_icons(px, &text);
        let w = (pad_x * 2.0 + badge + (12.0 * scale).round() + tw).round();
        let slide = (f32::from(toast.slide) / 255.0 * (w * 0.35 + margin)).round();
        let x = (vw - margin - w + slide).round();
        t::panel(b, x, y, w, h, 10.0, t::SURFACE, scale, a);
        let col = tone_color(toast.tone);
        let by = y + ((h - badge) * 0.5).round();
        b.push_round_rect(x + pad_x, by, badge, badge, badge * 0.5, fade(t::alpha(col, 46), a));
        let dot = (8.0 * scale).round();
        b.push_round_rect(x + pad_x + ((badge - dot) * 0.5).round(), by + ((badge - dot) * 0.5).round(), dot, dot, dot * 0.5, fade(col, a));
        let ext_h = b.atlas().measure_text(px, "Ag").height;
        b.push_text_with_icons(x + pad_x + badge + (12.0 * scale).round(), y + ((h - ext_h) * 0.5).round(), px, &text, fade(t::TEXT, a));
        y += h + gap;
    }
}

/// Online money, top right, like the game's own: no card, only the game's `$` and the cash with a
/// shadow, and the last change (green gain, red loss) under it, all fading out together.
/// Returns the y under it (toasts go there).
fn money(b: &mut QuadBuilder<'_>, m: &crate::model::MoneyView, vw: f32, vh: f32, scale: f32) -> f32 {
    use crate::model::money_text;
    let s = |v: f32| (v * scale).round();
    let margin = s(20.0);
    if m.alpha == 0 {
        return s(16.0);
    }
    let a = m.alpha;
    // Bahnschrift (DIN, as the brand art) when Windows has it, else Segoe UI semibold.
    let (px, dpx) = (s(40.0), s(23.0));
    let cash = money_text(m.cash).replacen('$', "", 1);
    let ext = b.atlas().measure_text_face(px, &cash, true);
    let dext = b.atlas().measure_text_face(dpx, "$", true);
    let right = (vw - margin).round();
    // Under the game's own money and weapon icon (top right, about the top 15%), not over them.
    let y = (vh * 0.17).round().max(margin);
    let cx = (right - ext.width).round();
    let dx = (cx - s(4.0) - dext.width).round();
    // A small `$` hung from the digits' cap line, like a price tag.
    let dy = (y + ext.ascent - px * 0.70 - dext.ascent + dpx * 0.80).round();
    let base = y + ext.ascent;

    // Readability on a bright sky: a soft dark vignette behind (no box edge), then a faint rose bloom.
    let (bx, bw) = (dx, right - s(8.0) - dx);
    b.push_shadow(bx, base - px * 0.66, bw, px * 0.62, s(16.0), s(26.0), 0.0, fade(Rgba::new(16, 4, 30, 105), a));
    b.push_shadow(cx + s(4.0), base - px * 0.56, ext.width - s(8.0), px * 0.42, s(12.0), s(14.0), 0.0, fade(t::alpha(t::ACCENT, 80), a));

    glow_text(b, cx, y, px, &cash, Rgba::new(255, 245, 250, 255), t::ACCENT, a, scale);
    glow_text(b, dx, dy, dpx, "$", t::CYAN, t::CYAN, a, scale);

    // Hairline: fades in from the left, rose to cyan, with a soft glow under it.
    let line_y = (base + s(9.0)).round();
    let (lx, lw) = (dx - s(26.0), right - (dx - s(26.0)));
    const STEPS: usize = 24;
    for k in 0..STEPS {
        let f = k as f32 / (STEPS - 1) as f32;
        let mix = |p: u8, q: u8| (f32::from(p) + (f32::from(q) - f32::from(p)) * f) as u8;
        let c = Rgba::new(mix(t::ACCENT.r, t::CYAN.r), mix(t::ACCENT.g, t::CYAN.g), mix(t::ACCENT.b, t::CYAN.b), (235.0 * (f * 2.5).min(1.0)) as u8);
        let x0 = (lx + lw * k as f32 / STEPS as f32).round();
        let x1 = (lx + lw * (k + 1) as f32 / STEPS as f32).round();
        b.push_rect(x0, line_y, x1 - x0, s(1.5).max(1.0), fade(c, a));
    }
    b.push_shadow(lx + lw * 0.35, line_y, lw * 0.6, s(1.5).max(1.0), 0.0, s(6.0), 0.0, fade(t::alpha(t::ACCENT, 70), a));

    let mut bottom = line_y + s(10.0);
    if let Some((dc, db, ca)) = m.change
        && ca > 0
    {
        let ca = ca.min(a);
        let part = |d: i64, what: &str| (d != 0).then(|| format!("{}{}{what}", if d > 0 { "+" } else { "" }, money_text(d)));
        let text = [part(dc, ""), part(db, " bank")].into_iter().flatten().collect::<Vec<_>>().join("   ");
        if !text.is_empty() {
            let col = if dc + db >= 0 { t::GOOD } else { t::BAD };
            let cpx = s(22.0);
            let ext = b.atlas().measure_text_face(cpx, &text, true);
            glow_text(b, (right - ext.width).round(), bottom, cpx, &text, col, col, ca, scale);
            bottom += ext.height + s(8.0);
        }
    }
    bottom
}

/// Money-face text with a soft drop shadow (bright skies) and a faint `glow` halo (the neon).
#[allow(clippy::too_many_arguments)]
fn glow_text(b: &mut QuadBuilder<'_>, x: f32, y: f32, px: f32, text: &str, col: Rgba, glow: Rgba, alpha: u8, scale: f32) {
    // Wide faint glow, a hair-thin dark edge (bright skies), one soft drop shadow, then the fill.
    let r = (2.5 * scale).max(1.0);
    for k in 0..12 {
        let ang = k as f32 * std::f32::consts::TAU / 12.0;
        b.push_text_face(x + r * ang.cos(), y + r * ang.sin(), px, text, fade(t::alpha(glow, 16), alpha), false, true);
    }
    let e = scale.max(1.0);
    for (ox, oy) in [(-e, 0.0), (e, 0.0), (0.0, -e)] {
        b.push_text_face(x + ox, y + oy, px, text, fade(Rgba::new(20, 6, 34, 70), alpha), false, true);
    }
    b.push_text_face(x, y + (2.0 * scale).max(1.0), px, text, fade(Rgba::new(16, 4, 28, 150), alpha), false, true);
    b.push_text_face(x, y, px, text, fade(col, alpha), false, true);
}

/// Who is talking: right edge, a bit above the middle, one small pill per talker with a headset
/// icon in rose (you) or cyan (others).
fn voice(b: &mut QuadBuilder<'_>, rows: &[VoiceRow], vw: f32, vh: f32, scale: f32) {
    // Names are drawn as written, never translated.
    let _raw = crate::i18n::raw();
    if rows.is_empty() {
        return;
    }
    let px = (14.0 * scale).round();
    let h = (30.0 * scale).round();
    let icon_h = (18.0 * scale).round();
    let pad = (11.0 * scale).round();
    let gap = (6.0 * scale).round();
    let margin = (20.0 * scale).round();
    let max_w = (200.0 * scale).round();
    let shown = rows.len().min(6);
    let mut y = (vh * 0.42 - (h + gap) * shown as f32 / 2.0).round();
    for r in rows.iter().take(shown) {
        let name = b.atlas().truncate_to_width(px, &r.name, max_w);
        let ext = b.atlas().measure_text(px, &name);
        let col = if r.me { t::ACCENT } else { t::CYAN };
        let w = (pad * 2.0 + icon_h + (8.0 * scale).round() + ext.width).round();
        let x = (vw - margin - w).round();
        t::panel(b, x, y, w, h, h / scale / 2.0, Rgba::new(15, 18, 24, 200), scale, 255);
        b.push_outline(x, y, w, h, h * 0.5, scale.max(1.0), t::alpha(col, 120));
        let iy = y + ((h - icon_h) * 0.5).round();
        if b.push_icon_tinted(x + pad, iy, icon_h, u32::from(crate::icons::ui::HEADSET_ON), col) <= 0.0 {
            // No icons file: a small dot instead.
            let d = (8.0 * scale).round();
            b.push_round_rect(x + pad + ((icon_h - d) * 0.5).round(), y + ((h - d) * 0.5).round(), d, d, d * 0.5, col);
        }
        b.push_text(x + pad + icon_h + (8.0 * scale).round(), y + ((h - ext.height) * 0.5).round(), px, &name, t::TEXT, true);
        y += h + gap;
    }
}

/// "Name joined" card under the top-centre status: slides down and fades; cyan for a join, grey
/// for a leave.
fn banner(b: &mut QuadBuilder<'_>, p: &PlayerBanner, vw: f32, scale: f32, top: f32) {
    let a = p.alpha;
    let name_px = (19.0 * scale).round();
    let small = (11.0 * scale).round();
    let pad = (14.0 * scale).round();
    let badge = (40.0 * scale).round();
    let col = if p.joined { t::CYAN } else { t::MUTED };
    // What happened, in the overlay's language; the name as written.
    let what = crate::i18n::tr(&p.what).to_uppercase();
    let _raw = crate::i18n::raw();
    let name = b.atlas().truncate_to_width(name_px, &p.name, 360.0 * scale);
    let nw = b.atlas().measure_text(name_px, &name).width;
    let ww = b.atlas().measure_text(small, &what).width;
    let w = (pad * 2.0 + badge + (12.0 * scale).round() + nw.max(ww) + pad * 0.5).round();
    let h = (badge + pad * 2.0).round();
    let x = ((vw - w) / 2.0).round();
    let y = (top + (4.0 * scale) - f32::from(p.slide) / 255.0 * 18.0 * scale).round();
    t::panel(b, x, y, w, h, 12.0, t::SURFACE, scale, a);
    let by = y + pad;
    b.push_round_rect(x + pad, by, badge, badge, badge * 0.5, fade(t::alpha(col, 40), a));
    let key = if p.joined { crate::icons::ui::GANGS } else { crate::icons::ui::QUIT };
    let ih = (22.0 * scale).round();
    if b.push_icon_tinted(x + pad + ((badge - ih) * 0.5).round(), by + ((badge - ih) * 0.5).round(), ih, u32::from(key), fade(col, a)) <= 0.0 {
        let s = if p.joined { "+" } else { "-" };
        let gpx = (22.0 * scale).round();
        let ext = b.atlas().measure_text(gpx, s);
        b.push_text((x + pad + (badge - ext.width) * 0.5).round(), (by + (badge - ext.height) * 0.5).round(), gpx, s, fade(col, a), false);
    }
    let tx = x + pad + badge + (12.0 * scale).round();
    b.push_text(tx, by + (1.0 * scale).round(), small, &what, fade(col, a), false);
    b.push_text(tx, by + small + (5.0 * scale).round(), name_px, &name, fade(t::TEXT, a), true);
}

/// A staff announcement: a wide card at the top centre with a rose edge, the game's briefing
/// icon, "SERVER ANNOUNCEMENT" and the text on up to three lines. Returns the y under it.
fn announcement(b: &mut QuadBuilder<'_>, an: &crate::model::Announcement, vw: f32, scale: f32, top: f32) -> f32 {
    let a = an.alpha;
    if a == 0 {
        return top;
    }
    let s = |v: f32| (v * scale).round();
    let (title_px, text_px) = (s(12.0), s(18.0));
    let (pad, badge) = (s(16.0), s(44.0));
    let max_text = s(620.0);
    let mut lines = b.atlas().wrap_text(text_px, &an.text, max_text);
    lines.truncate(3);
    let line_h = (b.atlas().measure_text(text_px, "Ag").height + s(4.0)).round();
    let text_w = lines.iter().map(|l| b.atlas().measure_text(text_px, l).width).fold(0.0, f32::max);
    let title = "SERVER ANNOUNCEMENT";
    let title_w = b.atlas().measure_text(title_px, title).width;
    let w = (pad * 2.0 + badge + s(14.0) + text_w.max(title_w)).round();
    let body_h = title_px + s(6.0) + line_h * lines.len() as f32;
    let h = (pad * 2.0 + body_h.max(badge)).round();
    let x = ((vw - w) / 2.0).round();
    let y = (top + s(6.0) - f32::from(an.slide) / 255.0 * s(20.0)).round();
    t::panel(b, x, y, w, h, 12.0, t::SURFACE_SOLID, scale, a);
    b.push_round_rect(x, y + s(10.0), s(4.0), h - s(20.0), s(2.0), fade(t::ACCENT, a));
    let by = y + ((h - badge) * 0.5).round();
    b.push_round_rect(x + pad, by, badge, badge, badge * 0.5, fade(t::alpha(t::ACCENT, 46), a));
    let ih = s(24.0);
    if b.push_icon_tinted(x + pad + ((badge - ih) * 0.5).round(), by + ((badge - ih) * 0.5).round(), ih, u32::from(crate::icons::ui::BRIEF), fade(t::ACCENT, a)) <= 0.0 {
        let ext = b.atlas().measure_text(s(24.0), "!");
        b.push_text((x + pad + (badge - ext.width) * 0.5).round(), (by + (badge - ext.height) * 0.5).round(), s(24.0), "!", fade(t::ACCENT, a), false);
    }
    let tx = x + pad + badge + s(14.0);
    let mut ty = y + ((h - body_h) * 0.5).round();
    b.push_text(tx, ty, title_px, title, fade(t::ACCENT, a), false);
    ty += title_px + s(6.0);
    for l in &lines {
        b.push_text(tx, ty, text_px, l, fade(t::TEXT, a), true);
        ty += line_h;
    }
    y + h + s(4.0)
}

fn centered(b: &mut QuadBuilder<'_>, cx: f32, y: f32, px: f32, text: &str, color: Rgba) {
    let w = b.measure_with_icons(px, text);
    b.push_text_with_icons((cx - w / 2.0).round(), y, px, text, color);
}

/// Ease-out cubic: fast at first, settling softly (every overlay that moves uses it, 0.25.0).
pub(crate) fn ease_out(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    1.0 - (1.0 - x).powi(3)
}

/// Where line `i` of a staggered entrance is, 0..=1, when the whole is at `p` (linear 0..=1):
/// each line starts [`STAGGER`] after the one above it and takes the rest of the time.
pub(crate) fn staggered(p: f32, i: usize) -> f32 {
    const STAGGER: f32 = 0.14;
    let start = STAGGER * i as f32;
    ease_out(((p - start) / (1.0 - STAGGER * 3.0)).clamp(0.0, 1.0))
}

/// The death screen (0.25.0, replaces the boxed card with the dotted ring): the edges of the
/// screen darken and a band of shade rises from the bottom; over it, centred low, a small line
/// ("Killed by"), the killer's name large, the weapon, and a smooth bar that fills until you
/// come back. Each line rises a little and fades in after the one above it; when you are back
/// it all goes the same way in reverse. A teleport uses it too, in blue.
fn death(b: &mut QuadBuilder<'_>, d: &DeathCard, vw: f32, vh: f32, scale: f32) {
    let p = f32::from(d.alpha) / 255.0;
    let shade = ease_out(p);
    let lvl = |x: f32| (x * 255.0).round() as u8;
    let accent = if d.calm { t::INFO } else { t::BAD };
    // The shade: soft at the top, deeper at the bottom where the text sits; a thin glow of the
    // accent along the very bottom edge.
    b.push_rect(0.0, 0.0, vw, vh, fade(Rgba::new(4, 2, 8, 92), lvl(shade)));
    b.push_gradient(0.0, (vh * 0.48).round(), vw, (vh * 0.52).round() + 1.0, 0.0, Rgba::new(0, 0, 0, 0), fade(Rgba::new(6, 4, 10, 215), lvl(shade)));
    let glow_h = (90.0 * scale).round();
    b.push_gradient(0.0, vh - glow_h, vw, glow_h, 0.0, Rgba::new(0, 0, 0, 0), fade(t::alpha(accent, 34), lvl(shade)));

    let cx = (vw / 2.0).round();
    let kick_px = (15.0 * scale).round();
    let head_px = (44.0 * scale).round();
    let body_px = (16.0 * scale).round();
    let small_px = (14.0 * scale).round();
    let rise = (26.0 * scale).round();
    let bar_w = (300.0 * scale).round().min(vw * 0.6);
    let bar_h = (4.0 * scale).round().max(3.0);

    // Block height, so the block sits with its bottom at 84% of the screen.
    let gap = (10.0 * scale).round();
    let mut h = head_px;
    if !d.kicker.is_empty() {
        h += kick_px + gap;
    }
    if !d.weapon.is_empty() {
        h += body_px + gap;
    }
    if d.progress_permille.is_some() {
        h += gap * 2.0 + bar_h;
    }
    if !d.footer.is_empty() {
        h += small_px + gap;
    }
    let mut cy = (vh * 0.84 - h).round();
    let mut line = 0usize;
    let mut next = |cy: f32| {
        let s = staggered(p, line);
        line += 1;
        ((cy + (1.0 - s) * rise).round(), lvl(s))
    };

    if !d.kicker.is_empty() {
        let (y, a) = next(cy);
        centered(b, cx, y, kick_px, &d.kicker, fade(accent, a));
        cy += kick_px + gap;
    }
    let (y, a) = next(cy);
    if d.kicker.is_empty() {
        centered(b, cx, y, head_px, &d.headline, fade(t::TEXT, a));
    } else {
        // Under a kicker the headline is a player's or a place's name: drawn as it is (never
        // translated) and cut to fit the screen.
        let _raw = crate::i18n::raw();
        let name = b.atlas().truncate_to_width(head_px, &d.headline, vw * 0.8);
        centered(b, cx, y, head_px, &name, fade(t::TEXT, a));
    }
    cy += head_px + gap;
    if !d.weapon.is_empty() {
        let (y, a) = next(cy);
        centered(b, cx, y, body_px, &d.weapon, fade(t::TEXT2, a));
        cy += body_px + gap;
    }
    if let Some(done) = d.progress_permille {
        cy += gap;
        let (y, a) = next(cy);
        let x = (cx - bar_w / 2.0).round();
        b.push_round_rect(x, y, bar_w, bar_h, bar_h * 0.5, fade(t::alpha(t::TEXT, 40), a));
        let fill = (bar_w * (f32::from(done.min(1000)) / 1000.0)).max(bar_h);
        b.push_round_rect(x, y, fill, bar_h, bar_h * 0.5, fade(accent, a));
        // A soft light at the end of the fill, so the bar reads as moving.
        let dot = bar_h * 3.0;
        b.push_round_rect((x + fill - dot / 2.0).round(), (y + bar_h / 2.0 - dot / 2.0).round(), dot, dot, dot * 0.5, fade(t::alpha(accent, 90), a));
        if d.seconds_left > 0 {
            let n = d.seconds_left.to_string();
            b.push_text((x + bar_w + (12.0 * scale).round()).round(), (y + bar_h / 2.0 - small_px * 0.55).round(), small_px, &n, fade(t::TEXT, a), true);
        }
        cy += bar_h + gap;
    }
    if !d.footer.is_empty() {
        let (y, a) = next(cy);
        centered(b, cx, y, small_px, &d.footer, fade(t::MUTED, a));
    }
}

/// The scoreboard: a glass panel with a header, column titles, and one row per player; your row
/// is rose like a selection, the host has a chip.
fn scoreboard(b: &mut QuadBuilder<'_>, sb: &Scoreboard, vw: f32, vh: f32, scale: f32) {
    let px = (14.0 * scale).round();
    let micro = (11.0 * scale).round();
    let title_px = (22.0 * scale).round();
    let row_h = (36.0 * scale).round();
    let pad = (20.0 * scale).round();
    let w = (600.0 * scale).round().min(vw - 2.0 * pad);
    let rows = sb.rows.len().max(1);
    let head_h = (64.0 * scale).round();
    let col_h = (26.0 * scale).round();
    let h = (head_h + col_h + row_h * rows as f32 + pad).round();
    let x = ((vw - w) / 2.0).round();
    let y = ((vh - h) / 2.5).round().max(pad);
    t::panel(b, x, y, w, h, t::R_PANEL, t::SURFACE, scale, 255);
    b.push_text(x + pad, y + (14.0 * scale).round(), micro, "SCOREBOARD", t::ACCENT, false);
    b.push_text(x + pad, y + (28.0 * scale).round(), title_px, &sb.title, t::TEXT, false);
    let col_k = x + w - pad - (200.0 * scale).round();
    let col_d = x + w - pad - (130.0 * scale).round();
    let col_p = x + w - pad - (56.0 * scale).round();
    let mut ry = y + head_h;
    b.push_rect(x + pad, ry - 1.0, w - pad * 2.0, scale.round().max(1.0), t::DIVIDER);
    let hy = ry + ((col_h - micro) / 2.0).round();
    for (cx, label) in [(x + pad + (12.0 * scale).round(), "PLAYER"), (col_k, "KILLS"), (col_d, "DEATHS"), (col_p, "PING")] {
        b.push_text(cx, hy, micro, label, t::MUTED, false);
    }
    ry += col_h;
    if sb.rows.is_empty() {
        b.push_text(x + pad + (12.0 * scale).round(), ry + ((row_h - px) / 2.0).round(), px, "Nobody here yet", t::MUTED, true);
    }
    let r = (t::R_CARD * scale).round();
    for (i, row) in sb.rows.iter().enumerate() {
        let (rx, rw) = (x + pad - (4.0 * scale).round(), w - pad * 2.0 + (8.0 * scale).round());
        if row.is_local {
            b.push_round_rect(rx, ry, rw, row_h, r, t::SELECT_SOFT);
            let bar_w = (3.0 * scale).round().max(2.0);
            let inset = (row_h * 0.26).round();
            b.push_round_rect(rx + (4.0 * scale).round(), ry + inset, bar_w, row_h - inset * 2.0, bar_w * 0.5, t::ACCENT);
        } else if i % 2 == 1 {
            b.push_round_rect(rx, ry, rw, row_h, r, t::RAISED);
        }
        let ext_h = b.atlas().measure_text(px, "Ag").height;
        let ty = ry + ((row_h - ext_h) / 2.0).round();
        let nx = x + pad + (12.0 * scale).round();
        let host_w = if row.is_host { t::chip_width(b, micro, "HOST", scale) + (8.0 * scale).round() } else { 0.0 };
        let name_w = col_k - nx - (16.0 * scale).round() - host_w;
        let name_px_w = {
            let _raw = crate::i18n::raw();
            let name = b.atlas().truncate_to_width(px, &row.name, name_w);
            b.push_text(nx, ty, px, &name, t::TEXT, true);
            let w = b.atlas().measure_text(px, &name).width;
            w
        };

        if row.is_host {
            let chip_h = (18.0 * scale).round();
            t::chip(b, nx + name_px_w + (8.0 * scale).round(), ry + ((row_h - chip_h) / 2.0).round(), chip_h, micro, "HOST", t::GOOD, scale);
        }
        b.push_text(col_k, ty, px, &row.kills.to_string(), t::TEXT, true);
        b.push_text(col_d, ty, px, &row.deaths.to_string(), t::TEXT2, true);
        match row.ping_ms {
            Some(ms) => b.push_text(col_p, ty, px, &format!("{ms}"), t::ping_color(ms), true),
            None => b.push_text(col_p, ty, px, "\u{2014}", t::MUTED, true),
        }
        ry += row_h;
    }
}

#[cfg(test)]
mod tests {
    use crate::layout::build_layout;
    use crate::model::{DeathCard, Hud, ScoreRow, Scoreboard, Toast, ToastTone, UiState};

    fn atlas() -> crate::font::FontAtlas {
        crate::font::FontAtlas::builtin()
    }

    #[test]
    fn overlays_draw_on_screen_and_scale() {
        let a = atlas();
        let mut st = UiState::new();
        let hud = Hud::default().with_overlays(
            vec![Toast { tone: ToastTone::Good, text: "Alex joined".into(), alpha: 255, slide: 0 }],
            Some(DeathCard {
                kicker: "Killed by".into(),
                headline: "Alex".into(),
                weapon: "Girardi ES9".into(),
                footer: "Back as Street Vendor".into(),
                progress_permille: Some(400),
                seconds_left: 2,
                alpha: 255,
                calm: false,
            }),
            Some(Scoreboard {
                title: "Players 2/8".into(),
                rows: vec![
                    ScoreRow { name: "You".into(), kills: 1, deaths: 0, ping_ms: Some(30), is_local: true, is_host: true },
                    ScoreRow { name: "Alex".into(), kills: 0, deaths: 1, ping_ms: None, is_local: false, is_host: false },
                ],
            }),
        );
        assert!(!hud.is_empty());
        st.set_hud(hud);
        for (w, h) in [(1920, 1080), (3840, 2160), (1280, 720)] {
            let out = build_layout(&st, &a, w, h);
            assert!(out.quads.len() > 100, "{w}x{h}: {}", out.quads.len());
            for q in &out.quads {
                assert!(q.pos_px[0] >= -1.0 && q.pos_px[1] >= -1.0, "on screen");
                assert!(q.pos_px[0] + q.size_px[0] <= w as f32 + 1.0 && q.pos_px[1] + q.size_px[1] <= h as f32 + 1.0, "on screen");
            }
        }
        // The duel overlay: invite, score bar with a warning, and the biggest texts.
        for (text, sub, phase) in [("3", "", 0u16), ("FIGHT", "", 100), ("VICTORY", "You  10 - 7  Alex", 0), ("DEFEAT", "You  2 - 10  Alex", 500)] {
            let mut st = UiState::new();
            let duel = crate::model::DuelHud {
                invite: Some(crate::model::DuelInviteCard { from: "Alexandria The Great".into(), first_to: 10, minutes: 30, teleport: false, accept_key: "Y".into(), decline_key: "X".into(), left_permille: 250, seconds_left: 5 }),
                score: Some(crate::model::DuelScoreBar { me: "You".into(), them: "Alex".into(), my_kills: 10, their_kills: 7, first_to: 20, secs_left: Some(59) }),
                big: Some(crate::model::DuelBig { text: text.into(), sub: sub.into(), tone: crate::model::DuelTone::Good, phase_permille: phase }),
                reason: "first to 10".into(),
                warning: Some("RETURN TO THE ARENA  7".into()),
                callout: Some(("ALEXANDRIA THE GREAT SCORED".into(), crate::model::DuelTone::Bad, phase)),
            };
            st.set_hud(Hud::default().with_duel(Some(duel), Some("[G]  Alex".into())));
            for (w, h) in [(1920, 1080), (3840, 2160), (1280, 720)] {
                let out = build_layout(&st, &a, w, h);
                assert!(out.quads.len() > 150 && out.quads.len() < crate::quad::MAX_QUADS, "{text} {w}x{h}: {}", out.quads.len());
                for q in &out.quads {
                    assert!(q.pos_px[0] >= -1.0 && q.pos_px[1] >= -1.0, "{text} {w}x{h} on screen {:?}", q.pos_px);
                    assert!(q.pos_px[0] + q.size_px[0] <= w as f32 + 1.0 && q.pos_px[1] + q.size_px[1] <= h as f32 + 1.0, "{text} {w}x{h} on screen");
                }
            }
        }
        // A faded-out toast draws nothing.
        let mut st = UiState::new();
        st.set_hud(Hud::default().with_overlays(vec![Toast { tone: ToastTone::Bad, text: "x".into(), alpha: 0, slide: 255 }], None, None));
        assert!(build_layout(&st, &a, 1920, 1080).quads.is_empty());
    }
}
