// SPDX-License-Identifier: GPL-3.0-or-later
//! Team Deathmatch overlay (0.25.0), the same glass cards and motion as the rest:
//! - the score bar at the top centre: your team on the left in its colour, the kills in block
//!   font, a bar each filling towards the target, the clock between them (red in the last
//!   minute). It comes down and fades in once, eased like the death screen;
//! - the kill feed on the right: each kill slides in from the edge and fades, the killer and the
//!   victim in their team's colour, your own lines brighter;
//! - the open match, lobby, results and held board as the race cards; the 3-2-1, GO and the end
//!   as the duel's big text.

use crate::duel_overlay::{block_text, block_width, callout, centered};
use crate::layout::QuadBuilder;
use crate::model::{FencePost, TdmFeedRow, TdmHud, TdmScoreBar};
use crate::overlays::ease_out;
use crate::quad::Rgba;
use crate::theme::{self as t, fade};

/// A team's colour from where you stand: yours blue, the other red.
pub(crate) fn team_color(team: u8, mine: u8) -> Rgba {
    if team == mine { t::MATE } else { t::ENEMY }
}

/// A feed line slides in over this, stays, then fades out over the last [`FEED_OUT_MS`].
const FEED_IN_MS: f32 = 260.0;
pub const FEED_SHOW_MS: u32 = 6000;
const FEED_OUT_MS: f32 = 500.0;
pub const FEED_MAX: usize = 5;

pub(crate) fn draw(b: &mut QuadBuilder<'_>, m: &TdmHud, vw: f32, vh: f32, scale: f32) {
    // Under everything else: the border in the world, then the warning edges.
    fence(b, &m.fence, m.outside_ms.is_some(), vw, vh);
    if let Some(ms) = m.outside_ms {
        warning_edges(b, ms, vw, vh, scale);
    }
    if let Some(s) = &m.score {
        score_bar(b, s, vw, scale);
        if let Some((text, tone, phase)) = &m.callout {
            callout(b, text, *tone, *phase, m.common.warning.is_some(), vw, scale);
        }
    }
    feed(b, &m.feed, m.score.as_ref().map_or(0, |s| s.my_team), vw, vh, scale);
    // The end's big text first: its dark band must not cover the results card.
    let mut rest = m.common.clone();
    if let Some(big) = rest.big.take() {
        crate::duel_overlay::big_text(b, &big, "", vw, vh, scale);
    }
    if let Some(board) = &m.board {
        rest.card = None;
        crate::race_overlay::card(b, board, vw, vh, scale);
    }
    crate::race_overlay::draw(b, &rest, vw, vh, scale);
}

fn score_bar(b: &mut QuadBuilder<'_>, s: &TdmScoreBar, vw: f32, scale: f32) {
    let e = ease_out(f32::from(s.enter.min(1000)) / 1000.0);
    let a = (e * 255.0) as u8;
    if a == 0 {
        return;
    }
    let w = (460.0 * scale).round().min(vw - 32.0 * scale);
    let h = (92.0 * scale).round();
    let x = ((vw - w) / 2.0).round();
    let y = (12.0 * scale - (1.0 - e) * 24.0 * scale).round();
    let pad = (16.0 * scale).round();
    let cx = x + w / 2.0;
    t::panel(b, x, y, w, h, 14.0, t::SURFACE, scale, a);
    let (mine, theirs) = (s.my_team.min(1), 1 - s.my_team.min(1));
    let (my_kills, their_kills) = if mine == 0 { (s.a, s.b) } else { (s.b, s.a) };
    let (mc, tc) = (t::MATE, t::ENEMY);
    let _ = theirs;
    // The rule along the top: your colour | theirs.
    let inset = (16.0 * scale).round();
    let rh = (2.0 * scale).round().max(2.0);
    let half = (w - inset * 2.0) / 2.0;
    b.push_round_rect(x + inset, y, half, rh, rh * 0.5, fade(mc, a));
    b.push_round_rect(x + inset + half, y, half, rh, rh * 0.5, fade(tc, a));
    let small = (11.0 * scale).round();
    b.push_text(x + pad, y + pad, small, "YOUR TEAM", fade(mc, a), false);
    let ew = b.atlas().measure_text(small, "ENEMY").width;
    b.push_text(x + w - pad - ew, y + pad, small, "ENEMY", fade(tc, a), false);
    let cell = (4.0 * scale).round().max(2.0);
    let gap = (48.0 * scale).round();
    let (ms, ts) = (my_kills.to_string(), their_kills.to_string());
    let sy = y + (30.0 * scale).round();
    block_text(b, cx - gap - block_width(&ms, cell), sy, cell, &ms, fade(t::SCORE, a), true);
    block_text(b, cx + gap, sy, cell, &ts, fade(t::SCORE, a), true);
    // The clock between them; red in the last minute.
    let left = s.secs_left;
    let clock = format!("{}:{:02}", left / 60, left % 60);
    let cpx = (16.0 * scale).round();
    centered(b, cx, sy + (4.0 * scale).round(), cpx, &clock, fade(if left <= 60 { t::BAD } else { t::TEXT }, a));
    centered(b, cx, sy + cpx + (8.0 * scale).round(), (10.0 * scale).round(), &format!("TO {}", s.kills), fade(t::MUTED, a));
    // Progress towards the target, filling outwards from the middle.
    let bh = (4.0 * scale).round().max(2.0);
    let by = y + h - (14.0 * scale).round();
    let bw = w / 2.0 - pad - (10.0 * scale).round();
    let kills = f32::from(s.kills.max(1));
    for (kills_now, c, left_side) in [(my_kills, mc, true), (their_kills, tc, false)] {
        let bx = if left_side { cx - (10.0 * scale).round() - bw } else { cx + (10.0 * scale).round() };
        b.push_round_rect(bx, by, bw, bh, bh * 0.5, fade(t::BAR_OFF, a));
        let fill = (bw * (f32::from(kills_now) / kills).min(1.0)).round();
        if fill > 0.0 {
            let fx = if left_side { bx + bw - fill } else { bx };
            b.push_round_rect(fx, by, fill.max(bh), bh, bh * 0.5, fade(c, a));
        }
    }
}

/// Posts farther than this fade out completely.
pub const FENCE_SEEN_M: f32 = 70.0;

pub fn fence_seen_m() -> f32 {
    FENCE_SEEN_M
}

/// The border: a post of light every few metres, bright at its foot and fading upwards, soft
/// blue while you are inside, red once you are out. Far posts are thinner and fainter.
fn fence(b: &mut QuadBuilder<'_>, posts: &[FencePost], out: bool, vw: f32, vh: f32) {
    let aspect = (vw / vh.max(1.0)).max(0.1);
    let c = if out { t::ENEMY } else { t::MATE };
    for p in posts {
        let k = |v: i32| v as f32 / 1000.0;
        let x = (k(p.x_by_aspect) / aspect * 0.5 + 0.5) * vw;
        let (top, foot) = ((0.5 - k(p.top_ndc) * 0.5) * vh, (0.5 - k(p.foot_ndc) * 0.5) * vh);
        let dist = k(p.dist_mm);
        if !x.is_finite() || !top.is_finite() || !foot.is_finite() || foot <= top || x < -20.0 || x > vw + 20.0 || foot < 0.0 || top > vh {
            continue;
        }
        let near = (1.0 - dist / FENCE_SEEN_M).clamp(0.0, 1.0);
        let a = ((0.25 + 0.75 * near) * near.sqrt() * 230.0) as u8;
        if a < 4 {
            continue;
        }
        let w = (160.0 / dist.max(1.0)).clamp(2.5, 16.0);
        let (top, foot) = (top.max(-vh), foot.min(vh * 2.0));
        b.push_gradient((x - w / 2.0).round(), top, w.round().max(1.0), foot - top, w * 0.3, Rgba::new(c.r, c.g, c.b, 0), fade(c, a));
        // The glow where it meets the ground.
        let g = (w * 2.4).round();
        b.push_round_rect((x - g / 2.0).round(), foot - g * 0.25, g, g * 0.5, g * 0.25, fade(c, a / 3));
    }
}

/// Outside the border: the screen's edges glow red, breathing about once a second.
fn warning_edges(b: &mut QuadBuilder<'_>, ms: u32, vw: f32, vh: f32, scale: f32) {
    let come = ease_out(ms as f32 / 400.0);
    let beat = 0.55 + 0.45 * (ms as f32 / 1000.0 * std::f32::consts::TAU).cos().abs();
    let a = (come * beat * 150.0) as u8;
    let red = fade(t::ENEMY, a);
    let none = Rgba::new(t::ENEMY.r, t::ENEMY.g, t::ENEMY.b, 0);
    let d = (140.0 * scale).round();
    b.push_gradient(0.0, 0.0, vw, d, 0.0, red, none);
    b.push_gradient(0.0, vh - d, vw, d, 0.0, none, red);
    b.push_hgradient(0.0, 0.0, d, vh, 0.0, red, none, false);
    b.push_hgradient(vw - d, 0.0, d, vh, 0.0, none, red, false);
}

/// The kill feed, newest at the top, on the right below the notifications.
fn feed(b: &mut QuadBuilder<'_>, rows: &[TdmFeedRow], mine: u8, vw: f32, vh: f32, scale: f32) {
    let px = (13.0 * scale).round();
    let h = (28.0 * scale).round();
    let pad = (12.0 * scale).round();
    let margin = (24.0 * scale).round();
    let mut y = (vh * 0.24).max(220.0 * scale).round();
    for r in rows.iter().take(FEED_MAX) {
        let age = r.age_ms as f32;
        let enter = ease_out(age / FEED_IN_MS);
        let out = ((FEED_SHOW_MS as f32 - age) / FEED_OUT_MS).clamp(0.0, 1.0);
        let a = (enter * out * 255.0) as u8;
        if a == 0 {
            continue;
        }
        let killer = b.atlas().truncate_to_width(px, &r.killer, 160.0 * scale);
        let victim = b.atlas().truncate_to_width(px, &r.victim, 160.0 * scale);
        let kw = if killer.is_empty() { 0.0 } else { b.atlas().measure_text(px, &killer).width };
        let vwid = b.atlas().measure_text(px, &victim).width;
        let mark = (14.0 * scale).round();
        let space = (8.0 * scale).round();
        let w = pad * 2.0 + kw + if killer.is_empty() { 0.0 } else { space * 2.0 } + mark + vwid;
        let slide = ((1.0 - enter) * (w * 0.5 + margin)).round();
        let x = (vw - margin - w + slide).round();
        b.push_round_rect(x, y, w, h, h * 0.5, fade(if r.me { t::SURFACE_SOLID } else { t::SURFACE }, a));
        if r.me {
            let edge = (2.0 * scale).round().max(2.0);
            b.push_round_rect(x + h * 0.5, y + h - edge, w - h, edge, edge * 0.5, fade(t::WARN, a));
        }
        let ty = y + ((h - px) * 0.5).round() - 1.0;
        let mut tx = x + pad;
        if !killer.is_empty() {
            b.push_text(tx, ty, px, &killer, fade(team_color(r.killer_team, mine), a), true);
            tx += kw + space;
        }
        // The mark between them: a small slanted bar, the victim's colour dimmed.
        let mh = (10.0 * scale).round();
        let my = y + ((h - mh) * 0.5).round();
        b.push_round_rect(tx, my, mark, mh, mh * 0.5, fade(t::alpha(t::TEXT, 60), a));
        b.push_round_rect(tx + (3.0 * scale).round(), my + (3.0 * scale).round(), mark - (6.0 * scale).round(), mh - (6.0 * scale).round(), 1.0, fade(t::BAD, a));
        tx += mark + if killer.is_empty() { (6.0 * scale).round() } else { space };
        b.push_text(tx, ty, px, &victim, fade(team_color(r.victim_team, mine), a), true);
        y += h + (6.0 * scale).round();
    }
}
