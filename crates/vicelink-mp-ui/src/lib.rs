// SPDX-License-Identifier: GPL-3.0-or-later
//! Minimal D3D12 instanced overlay and pure-Rust retained UI model for GotTwoApples MP.
//!
//! - **Font ([`font`]):** 32 KiB `R8_UNORM` glyph atlas (`256 × 128`) with a `2×2` white texel,
//!   ~14 px and ~18 px tiers, advance/kerning tables, and one-time GDI `Segoe UI` baking on Windows.
//! - **Model & Input ([`model`], [`input`]):** Pure-Rust retained [`Hud`], multi-page [`Menu`],
//!   scrolling server browser, text-input field, modal [`ConfirmDialog`], and deterministic [`PressTimer`].
//! - **Layout ([`layout`]):** Resolution-scaled pure-Rust pass emitting [`QuadInstance`]s.
//! - **Renderer ([`renderer`]):** Windows D3D12 single-PSO, 256 KiB persistently mapped ring,
//!   single `DrawInstanced(4, N, 0, 0)` pass with atomic zero-work bypass and SDR/sRGB/HDR support.

pub mod arabic;
pub mod i18n;
pub mod font;
pub mod icons;
pub mod input;
pub mod layout;
pub mod model;
pub mod nameplates;
mod duel_overlay;
mod race_overlay;
mod tdm_overlay;
mod phone;
mod overlays;
mod theme;
/// CPU previews of the menus (tests), and the phone's picture for the game phone's glass.
#[cfg(any(test, feature = "preview"))]
pub mod preview;
pub mod quad;
pub mod renderer;

pub use font::{
    COMMON_LATIN1, DISPLAY_FROM_PX, FONT_SIZE_DISPLAY_PX, FONT_SIZE_LARGE_PX, FONT_SIZE_SMALL_PX, FontAtlas, FontTier, GlyphMetrics,
    ResolvedGlyph, TextExtent, TierMetrics, canonical_charset,
};
pub use input::{InputEvent, InputState, PressTimer, handle_menu_input, handle_ui_input};
pub use tdm_overlay::fence_seen_m as tdm_fence_seen_m;
pub use layout::{
    Hit, HitTarget, LayoutOutput, Rect, build_layout, hit_at, last_hits, live_pointer, pointer_hide, pointer_nudge,
    pointer_quads, pointer_step, resolution_scale,
};
pub use model::{
    Announcement, money_text, CallState, PhoneAccent, PhoneApp, PhoneCall, PhoneCard, PhonePage, PhoneRow, PhoneRowKind, PhoneScreen, PhoneView, ConfirmDialog, DeathCard, NoticePhase, NoticeView, ServerNotice, format_countdown, NOTICE_RECONNECTING_MS, NOTICE_RESTARTING_MS, DuelBig, DuelHud, DuelInviteCard, DuelScoreBar, DuelTone, RaceCard, RaceHud, RaceInviteCard, RacePanel, RaceRow, FencePost, TdmFeedRow, TdmHud, TdmScoreBar, Hud, ScoreRow, Scoreboard, Toast, ToastTone, StatusPill, PillState, format_elapsed, MAX_OFFSET_PCT, MIN_OFFSET_PCT, Menu, MenuAnchor, MenuItem,
    MenuItemKind, MenuPage, MenuPlacement, TerminalView, NewsFeed, NewsItem, ServerDetails, ServerEntry, TextInputField, UiAction, UiState, PlayerBanner, VoiceRow,
};
pub use nameplates::{
    COLOR_NAMEPLATE, MAX_NAMEPLATE_LABEL_CHARS, MAX_NAMEPLATE_QUADS, MAX_NAMEPLATES,
    NAMEPLATE_FONT_BASE_PX, NAMEPLATE_STALE_MS, NameplateEntry, active_nameplate_count,
    build_nameplate_quads, clear_nameplates, last_viewport_size, publish_nameplates,
    truncate_nameplate_label, truncate_nameplate_label_to,
};
pub use quad::{
    ATLAS_BYTE_SIZE, ATLAS_HEIGHT, ATLAS_WIDTH, FLAG_GRADIENT, FLAG_OUTLINE, FLAG_ROUNDED, FLAG_SOFT, FLAG_TEXT_SHADOW, INSTANCE_RING_BYTES,
    INSTANCE_RING_SLOTS, MAX_QUADS, QuadInstance, Rgba, pack_uv_norm,
};
pub use renderer::{
    DEFAULT_SDR_WHITE_SCALE, DEFAULT_SHADOW_ALPHA, OVERLAY_SHADER_HLSL, OverlayRootConstants,
    SwapchainColorMode, classify_dxgi_format_raw, normalize_dxgi_format_raw,
};
#[cfg(windows)]
pub use renderer::{OverlayRenderer, compile_overlay_shader, normalize_rtv_format};

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_atlas_invariants(atlas: &FontAtlas) {
        assert_eq!(atlas.width(), ATLAS_WIDTH);
        assert_eq!(atlas.height(), ATLAS_HEIGHT);
        assert_eq!(atlas.pixels().len(), ATLAS_BYTE_SIZE);
        // 0.15.0: 512 x 256 (128 KiB) to hold the 30 px semibold display tier.
        assert_eq!(ATLAS_BYTE_SIZE, 256 * 1024);

        // Verify 2×2 opaque white texel at (0, 0)..(2, 2) and 1 px transparent gutter.
        let w = atlas.width() as usize;
        for y in 0..2 {
            for x in 0..2 {
                assert_eq!(atlas.pixels()[y * w + x], 0xFF, "white texel ({x},{y})");
            }
        }
        assert_eq!(atlas.pixels()[2], 0x00, "gutter right of white block");
        assert_eq!(atlas.pixels()[2 * w], 0x00, "gutter below white block");

        // Every canonical char (ASCII + `·` + common Latin-1) must resolve at Small tier.
        for ch in canonical_charset() {
            let g = atlas
                .glyph_in_tier(FontTier::Small, ch)
                .unwrap_or_else(|| panic!("missing small glyph for U+{:04X} ({ch})", ch as u32));
            assert!(g.advance > 0.0, "non-positive advance for {ch:?}");
            if ch != ' ' {
                assert!(g.width > 0 && g.height > 0, "empty bitmap for {ch:?}");
                assert!(
                    u32::from(g.atlas_x + g.width) <= atlas.width()
                        && u32::from(g.atlas_y + g.height) <= atlas.height(),
                    "glyph {ch:?} out of atlas bounds"
                );
            }
        }

        // Large and display tiers must contain all ASCII + middle dot `·`.
        for code in 0x20u8..=0x7Eu8 {
            let ch = code as char;
            for tier in [FontTier::Large, FontTier::Display] {
                assert!(atlas.glyph_in_tier(tier, ch).is_some(), "missing {tier:?} ASCII glyph {ch:?}");
            }
        }
        assert!(
            atlas.glyph_in_tier(FontTier::Large, '·').is_some(),
            "missing large middle dot `·`"
        );

        // No two placed glyph rectangles across both tiers may overlap each other or (0..2, 0..2).
        let mut rects: Vec<(u16, u16, u16, u16)> = vec![(0, 0, 2, 2)];
        for tier in [FontTier::Small, FontTier::Large, FontTier::Display, FontTier::Money] {
            for ch in canonical_charset() {
                if let Some(g) = atlas.glyph_in_tier(tier, ch)
                    && g.width > 0
                    && g.height > 0
                {
                    let r = (g.atlas_x, g.atlas_y, g.atlas_x + g.width, g.atlas_y + g.height);
                    for &(x0, y0, x1, y1) in &rects {
                        let overlaps = r.0 < x1 && r.2 > x0 && r.1 < y1 && r.3 > y0;
                        assert!(!overlaps, "atlas overlap for {tier:?} {ch:?}: {r:?} vs ({x0},{y0},{x1},{y1})");
                    }
                    rects.push(r);
                }
            }
        }
    }

    #[test]
    fn builtin_atlas_is_valid_and_non_overlapping() {
        let atlas = FontAtlas::builtin();
        assert_atlas_invariants(&atlas);
        assert!(atlas.measure_text(14.0, "46 ms · 3/8 · Host: Tide").width > 0.0);
        assert!(atlas.measure_text(18.0, "Multiplayer").width > atlas.measure_text(14.0, "Multiplayer").width);
        // No money face baked: money text falls back to the Segoe UI tiers exactly.
        assert_eq!(atlas.glyph_count(FontTier::Money), 0);
        assert_eq!(atlas.measure_text_face(40.0, "$12,450", true), atlas.measure_text(40.0, "$12,450"));
    }

    #[cfg(windows)]
    #[test]
    fn segoe_ui_gdi_bake_fits_the_atlas_with_all_three_tiers() {
        let atlas = FontAtlas::bake_segoe_ui().expect("Segoe UI GDI bake must succeed on Windows");
        assert_atlas_invariants(&atlas);
        // Verify real non-zero antialiased alpha pixels were written beyond the white block.
        let non_zero = atlas.pixels().iter().filter(|&&b| b > 0).count();
        assert!(non_zero > 500, "expected rasterized Segoe UI coverage, got {non_zero} px");
        assert!(atlas.measure_text(14.0, "46 ms · 3/8 · Host: Tide").width > 80.0);
        // Every canonical char also has a display glyph (Latin-1 fits too at 512 x 256).
        let missing: Vec<char> = canonical_charset().into_iter().filter(|&c| atlas.glyph_in_tier(FontTier::Display, c).is_none()).collect();
        assert!(missing.is_empty(), "display tier missing {missing:?}");
        // Arabic: every joined form in the small tier (the big tiers may scale it up).
        let arabic_missing: Vec<char> = crate::arabic::atlas_chars().into_iter().filter(|&c| atlas.glyph_in_tier(FontTier::Small, c).is_none()).collect();
        assert!(arabic_missing.is_empty(), "small tier missing Arabic {arabic_missing:?}");
        // ... and in the big tiers too (512 x 512 holds them), so a word never mixes sizes.
        for tier in [FontTier::Large, FontTier::Display] {
            let gone: Vec<char> = crate::arabic::atlas_chars().into_iter().filter(|&c| atlas.glyph_in_tier(tier, c).is_none()).collect();
            assert!(gone.is_empty(), "{tier:?} missing Arabic {gone:?}");
        }
        assert_eq!(atlas.choose_tier(28.0).0, FontTier::Display);
        assert_eq!(atlas.choose_tier(18.0).0, FontTier::Large);
        // Bahnschrift ships with Windows 10/11: the whole money tier or none of it.
        let n = atlas.glyph_count(FontTier::Money);
        assert!(n == 0 || n == crate::font::MONEY_CHARS.chars().collect::<std::collections::HashSet<_>>().len(), "partial money tier: {n}");
    }

    #[test]
    fn text_measuring_kerning_wrapping_and_truncation() {
        let atlas = FontAtlas::builtin();
        assert_eq!(atlas.measure_text(14.0, "").width, 0.0);

        let w_short = atlas.measure_text(14.0, "MP").width;
        let w_long = atlas.measure_text(14.0, "MP 1.0.0").width;
        assert!(w_long > w_short);

        // Kerning pair ("AV") must be tighter than unkerned sum of individual widths.
        let w_a = atlas.measure_text(14.0, "A").width;
        let w_v = atlas.measure_text(14.0, "V").width;
        let w_av = atlas.measure_text(14.0, "AV").width;
        assert!(w_av < w_a + w_v, "expected negative kerning for AV: {w_av} vs {}", w_a + w_v);

        // Word wrap splits the privacy warning cleanly within a narrow column.
        let msg = "Your IP address will be visible to everyone in the server browser.";
        let lines = atlas.wrap_text(14.0, msg, 180.0);
        assert!(lines.len() >= 2, "expected multi-line wrap, got {lines:?}");
        for line in &lines {
            assert!(
                atlas.measure_text(14.0, line).width <= 180.5,
                "wrapped line too wide: {line:?}"
            );
        }

        // Truncation appends ellipsis and fits within limit.
        let trunc = atlas.truncate_to_width(14.0, "Very Long Server Name That Should Truncate", 100.0);
        assert!(trunc.ends_with("..."));
        assert!(atlas.measure_text(14.0, &trunc).width <= 100.5);
    }

    #[test]
    fn server_notice_banner_sits_above_the_pill_and_scales() {
        let atlas = FontAtlas::builtin();
        let n = ServerNotice::starting("Server update", "New build", 0, 60);
        for (w, h) in [(1280u32, 720u32), (1920, 1080), (3840, 2160)] {
            let mut state = UiState::new();
            let live = StatusPill { state: PillState::Live, title: "Sunset".into(), players: Some((3, 8)), ..Default::default() };
            state.set_hud(Hud::new("", "").with_ping(Some(40)).with_status(live).with_server_notice(Some(&n), 30_000));
            let out = build_layout(&state, &atlas, w, h);
            let pill = out.hud_top_left.expect("pill still shown");
            let s = resolution_scale(h);
            // Banner (92 px tall at 1080p) + gap: the pill starts under it.
            assert!(pill.y >= ((10.0 + 92.0 + 8.0) * s).floor() - 1.0, "{w}x{h}: pill at {}", pill.y);
            for q in &out.quads {
                assert!(q.pos_px[0] >= -1.0 && q.pos_px[1] >= -1.0 && q.pos_px[0] + q.size_px[0] <= w as f32 + 1.0, "{w}x{h}: {:?}", q.pos_px);
            }
        }
        // Gone after the reconnect window: the pill moves back to the top.
        let mut state = UiState::new();
        let live = StatusPill { state: PillState::Live, title: "Sunset".into(), ..Default::default() };
        state.set_hud(Hud::new("", "").with_status(live).with_server_notice(Some(&n), 10_000_000));
        assert_eq!(build_layout(&state, &atlas, 1920, 1080).hud_top_left.unwrap().y, 10.0);
    }

    #[test]
    fn every_menu_row_is_a_mouse_target_and_the_pointer_draws_on_top() {
        let atlas = FontAtlas::builtin();
        let mut state = UiState::new();
        state.menu.open = true;
        let page = state.menu.current_page().unwrap().clone();
        let out = build_layout(&state, &atlas, 1920, 1080);
        let selectable = page.items.iter().filter(|i| i.is_selectable()).count();
        let items: Vec<_> = out.hits.iter().filter(|h| matches!(h.target, HitTarget::Item(_))).collect();
        assert_eq!(items.len(), selectable.min(page.max_visible_rows.max(selectable)), "{:?}", out.hits);
        for h in &items {
            let HitTarget::Item(i) = h.target else { unreachable!() };
            let c = [h.rect.x + h.rect.w * 0.5, h.rect.y + h.rect.h * 0.5];
            assert_eq!(hit_at(&out.hits, c), Some(HitTarget::Item(i)), "the middle of a row is that row");
        }
        assert_eq!(hit_at(&out.hits, [-5.0, -5.0]), None);
        assert!(!pointer_quads(&atlas, 100, 100, 1080).is_empty(), "pointer drawn");
    }

    #[test]
    fn layout_empty_and_hidden_produces_zero_quads() {
        let atlas = FontAtlas::builtin();
        let mut state = UiState::new();
        assert!(!state.is_visible());
        assert!(build_layout(&state, &atlas, 1920, 1080).quads.is_empty());

        state.set_hud(Hud::connected(46, 3, 8, "Tide", "1.0.0"));
        state.set_hud_visible(false);
        assert!(!state.is_visible());
        assert!(build_layout(&state, &atlas, 1920, 1080).quads.is_empty());

        // Zero viewport also produces 0 quads safely.
        state.set_hud_visible(true);
        assert!(build_layout(&state, &atlas, 0, 1080).quads.is_empty());
    }

    #[test]
    fn layout_hud_positions_across_1080p_1440p_4k_and_right_alignment() {
        let atlas = FontAtlas::builtin();
        let mut state = UiState::new();
        // Ping bars are checked at the end; the text layout is checked without them.
        state.set_hud(Hud::connected(46, 3, 8, "Tide", "1.0.0").with_ping(None));
        assert_eq!(state.hud.top_left, "46 ms · 3/8 · Host: Tide");
        assert_eq!(state.hud.bottom_right, "MP 1.0.0");

        let cases = [
            (1920u32, 1080u32, 1.0f32, 14.0f32, 12.0f32),
            (2560, 1440, 2560.0 / 1920.0, 19.0, 16.0),
            (3840, 2160, 2.0, 28.0, 24.0),
        ];

        let mut prev_tl_w = 0.0f32;
        for (vw, vh, expected_scale, exp_x, exp_y) in cases {
            let out = build_layout(&state, &atlas, vw, vh);
            assert!((out.scale - expected_scale).abs() < 1e-3);
            assert!(!out.quads.is_empty());

            // 0.15.0: one glass pill at the top centre: shadow, fill and hairline outline.
            assert_eq!(out.quads.iter().filter(|q| !q.is_shadowed_text()).count(), 3, "pill shadow, fill, outline");
            let _ = (exp_x, exp_y);

            let tl = out.hud_top_left.expect("top_left bounds");
            assert!((tl.x + tl.w / 2.0 - vw as f32 / 2.0).abs() <= 1.0, "status centred at {vw}x{vh}");
            assert_eq!(tl.y, (10.0 * expected_scale).round(), "status y at {vw}x{vh}");
            assert!(tl.w > prev_tl_w, "top_left text should scale up with resolution");
            prev_tl_w = tl.w;

            let br = out.hud_bottom_right.expect("bottom_right bounds");
            let expected_margin_x = (14.0 * expected_scale).round();
            assert!(
                (br.right() - (vw as f32 - expected_margin_x)).abs() <= 1.5,
                "bottom_right not right-aligned at {vw}x{vh}: right={} vs target={}",
                br.right(),
                vw as f32 - expected_margin_x
            );
            assert!(br.bottom() <= vh as f32, "bottom_right clipped vertically at {vw}x{vh}");
            assert!(br.y > vh as f32 * 0.92, "bottom_right should be near bottom edge");

            // Every emitted quad must stay within the viewport.
            for q in &out.quads {
                assert!(q.pos_px[0] >= 0.0 && q.pos_px[0] + q.size_px[0] <= vw as f32 + 2.0);
                assert!(q.pos_px[1] >= 0.0 && q.pos_px[1] + q.size_px[1] <= vh as f32 + 2.0);
            }
        }
        // With ping: 4 signal bars inside the pill, still centred.
        state.set_hud(Hud::connected(46, 3, 8, "Tide", "1.0.0"));
        let out = build_layout(&state, &atlas, 1920, 1080);
        assert_eq!(out.quads.iter().filter(|q| !q.is_shadowed_text()).count(), 7);
        let tl = out.hud_top_left.expect("top_left");
        assert!((tl.x + tl.w / 2.0 - 960.0).abs() <= 1.0);
    }

    #[test]
    fn status_pill_is_centred_rounded_and_shows_each_state() {
        let atlas = FontAtlas::builtin();
        let mut state = UiState::new();
        let live = StatusPill {
            state: PillState::Live,
            title: "Tide's server".into(),
            players: Some((3, 8)),
            hosting: Some(true),
            elapsed_s: Some(724),
            event: Some("Alex joined".into()),
        };
        state.set_hud(Hud::new("", "").with_ping(Some(46)).with_status(live.clone()));
        let out = build_layout(&state, &atlas, 1920, 1080);
        let pill = out.hud_top_left.expect("pill");
        assert!((pill.x + pill.w / 2.0 - 960.0).abs() <= 1.0, "centred");
        let rounded = |o: &LayoutOutput| o.quads.iter().filter(|q| q.flags & quad::FLAG_ROUNDED != 0).count();
        // 0.15.0: pill (shadow, fill, outline), dot and its halo, 4 signal bars, HOST chip, event line.
        assert_eq!(rounded(&out), 11);
        let below = out.quads.iter().filter(|q| q.pos_px[1] > pill.bottom()).count();
        assert!(below > 0, "the event line sits under the pill");

        // Connecting and ended pills show only the dot and the message: narrower than live.
        for st in [PillState::Connecting, PillState::Ended] {
            let s = StatusPill { state: st, title: "Kicked by host".into(), ..StatusPill::default() };
            state.set_hud(Hud::new("", "").with_status(s));
            let o = build_layout(&state, &atlas, 1920, 1080);
            assert_eq!(rounded(&o), 5, "{st:?}: pill (3) and dot with halo (2)");
            assert!(o.hud_top_left.expect("pill").w < pill.w);
        }
        assert_eq!(format_elapsed(724), "12:04");
        assert_eq!(format_elapsed(4000), "1:06:40");
    }

    #[test]
    fn layout_menu_and_centered_confirm_dialog_and_max_quad_cap() {
        let atlas = FontAtlas::builtin();
        let mut state = UiState::new();
        state.menu.open_menu();

        let out_1080 = build_layout(&state, &atlas, 1920, 1080);
        let out_4k = build_layout(&state, &atlas, 3840, 2160);
        let p1080 = out_1080.menu_panel.expect("menu panel at 1080p");
        let p4k = out_4k.menu_panel.expect("menu panel at 4K");
        assert!((p4k.w / p1080.w - 2.0).abs() < 0.05);
        assert!((p4k.h / p1080.h - 2.0).abs() < 0.05);

        // Must contain both flat rects (flags == 0, white_uv) and menu glyphs.
        let rect_count = out_1080
            .quads
            .iter()
            .filter(|q| !q.is_shadowed_text() && q.uv_min == atlas.white_uv())
            .count();
        let text_count = out_1080
            .quads
            .iter()
            .filter(|q| q.uv_min != atlas.white_uv())
            .count();
        assert!(rect_count >= 4, "expected bg + separators + highlight bar, got {rect_count}");
        assert!(text_count > 20, "expected menu glyphs, got {text_count}");

        // Modal confirm dialog must be centered across resolutions.
        state.menu.show_confirm(ConfirmDialog::public_server_warning());
        for (vw, vh) in [(1920, 1080), (2560, 1440), (3840, 2160)] {
            let out = build_layout(&state, &atlas, vw, vh);
            let dlg = out.confirm_panel.expect("confirm panel");
            let cx = dlg.x + dlg.w * 0.5;
            let cy = dlg.y + dlg.h * 0.5;
            assert!((cx - vw as f32 * 0.5).abs() <= 1.5, "confirm not X-centered at {vw}x{vh}");
            assert!((cy - vh as f32 * 0.5).abs() <= 1.5, "confirm not Y-centered at {vw}x{vh}");
        }

        // Massive server list stays safely within MAX_QUADS (2048).
        state.menu.confirm_dialog = None;
        let many: Vec<ServerEntry> = (0..40)
            .map(|i| ServerEntry::new(format!("Los Santos Server #{i:02} Free Roam"), "1.2.3.4:7777", 4, 8, 35 + i))
            .collect();
        state.menu.set_servers(many);
        state.menu.push_page("browser");
        let out_big = build_layout(&state, &atlas, 1920, 1080);
        assert!(out_big.quads.len() <= MAX_QUADS);
    }

    #[test]
    fn press_timer_edge_and_630ms_55ms_repeat_cadence() {
        let mut timer = PressTimer::new();

        // While closed, directional holds produce nothing; open edge emits ToggleOpen once.
        let closed_hold = InputState { down: true, ..Default::default() };
        assert!(timer.step(closed_hold, false, 0).is_empty());
        assert!(timer.step(closed_hold, false, 1000).is_empty());

        let open_tap = InputState { open: true, ..Default::default() };
        assert_eq!(timer.step(open_tap, false, 1100), vec![InputEvent::ToggleOpen]);
        assert!(timer.step(open_tap, true, 1120).is_empty());

        // Tap Down at t=2000 -> fires once immediately.
        let down = InputState { down: true, ..Default::default() };
        assert_eq!(timer.step(down, true, 2000), vec![InputEvent::Down]);

        // Held at 2500 (< 630 ms) -> no repeat yet.
        assert!(timer.step(down, true, 2500).is_empty());
        assert!(timer.step(down, true, 2629).is_empty());

        // At 2630 ms (exactly +630 ms) -> first repeat fires.
        assert_eq!(timer.step(down, true, 2630), vec![InputEvent::Down]);
        // 54 ms later -> not yet.
        assert!(timer.step(down, true, 2684).is_empty());
        // 55 ms later -> second repeat fires.
        assert_eq!(timer.step(down, true, 2685), vec![InputEvent::Down]);
        // Another 55 ms -> third repeat.
        assert_eq!(timer.step(down, true, 2740), vec![InputEvent::Down]);

        // Release clears hold; pressing again resets delay.
        assert!(timer.step(InputState::default(), true, 2760).is_empty());
        assert_eq!(timer.step(down, true, 2800), vec![InputEvent::Down]);
        assert!(timer.step(down, true, 3000).is_empty());
    }

    #[test]
    fn menu_navigation_toggles_submenus_and_scrolling_server_browser() {
        let mut ui = UiState::new();
        let g0 = ui.generation();

        // Open menu.
        assert_eq!(handle_ui_input(&mut ui, InputEvent::ToggleOpen), Some(UiAction::Opened));
        assert!(ui.menu.is_open());
        assert!(ui.generation() > g0);

        // Root has 5 items; Leave is disabled while disconnected so Down wraps over first 4 items.
        assert_eq!(ui.menu.current_page().unwrap().selected_item().unwrap().id, "server_browser");
        handle_ui_input(&mut ui, InputEvent::Up);
        assert_eq!(ui.menu.current_page().unwrap().selected_item().unwrap().id, "settings");
        handle_ui_input(&mut ui, InputEvent::Down);
        assert_eq!(ui.menu.current_page().unwrap().selected_item().unwrap().id, "server_browser");

        // Enable Leave when connected.
        ui.menu.set_connected(true);
        handle_ui_input(&mut ui, InputEvent::Up);
        assert_eq!(ui.menu.current_page().unwrap().selected_item().unwrap().id, "leave");
        assert_eq!(
            handle_ui_input(&mut ui, InputEvent::Select),
            Some(UiAction::Triggered("leave".into()))
        );

        // Enter Settings and test toggle + choice.
        handle_ui_input(&mut ui, InputEvent::Up);
        assert_eq!(
            handle_ui_input(&mut ui, InputEvent::Select),
            Some(UiAction::PageChanged("settings".into()))
        );
        handle_ui_input(&mut ui, InputEvent::Down); // settings_show_hud (initially On)
        assert_eq!(
            ui.menu.current_page().unwrap().selected_item().unwrap().right_text().as_deref(),
            Some("On")
        );
        assert_eq!(
            handle_ui_input(&mut ui, InputEvent::Right),
            Some(UiAction::ToggleChanged {
                id: "settings_show_hud".into(),
                value: false,
            })
        );
        assert_eq!(
            ui.menu.current_page().unwrap().selected_item().unwrap().right_text().as_deref(),
            Some("Off")
        );

        handle_ui_input(&mut ui, InputEvent::Down); // settings_toggle_key (F11 / F3)
        assert_eq!(
            handle_ui_input(&mut ui, InputEvent::Right),
            Some(UiAction::ChoiceChanged {
                id: "settings_toggle_key".into(),
                index: 1,
                value: "F3".into(),
            })
        );

        // Back pops to root.
        assert_eq!(
            handle_ui_input(&mut ui, InputEvent::Back),
            Some(UiAction::PageChanged("root".into()))
        );

        // Populate 15 servers and verify scrolling window.
        let servers: Vec<ServerEntry> = (0..15)
            .map(|i| ServerEntry::new(format!("Server {i}"), format!("10.0.0.{i}:7777"), 2, 8, 20 + i))
            .collect();
        ui.menu.set_servers(servers);
        // Move back to Server Browser and open it.
        ui.menu.current_page_mut().unwrap().selected = 0;
        assert_eq!(
            handle_ui_input(&mut ui, InputEvent::Select),
            Some(UiAction::PageChanged("browser".into()))
        );
        let max_vis = ui.menu.current_page().unwrap().max_visible_rows;
        assert_eq!(ui.menu.current_page().unwrap().scroll_offset, 0);

        // Scroll past the visible window.
        for _ in 0..(max_vis + 3) {
            handle_ui_input(&mut ui, InputEvent::Down);
        }
        let page = ui.menu.current_page().unwrap();
        assert_eq!(page.selected, max_vis + 3);
        assert!(page.scroll_offset > 0);
        assert!(page.visible_range().contains(&page.selected));

        // Selecting the highlighted server emits ServerSelected with the right entry.
        let expected_name = format!("Server {}", max_vis + 2);
        match handle_ui_input(&mut ui, InputEvent::Select) {
            Some(UiAction::ServerSelected(s)) => assert_eq!(s.name, expected_name),
            other => panic!("expected ServerSelected, got {other:?}"),
        }
        // Right copies it, Left does nothing.
        assert!(matches!(handle_ui_input(&mut ui, InputEvent::Right), Some(UiAction::ServerCopy(s)) if s.name == expected_name));
        assert_eq!(handle_ui_input(&mut ui, InputEvent::Left), None);

        // Scroll back to top and verify scroll_offset returns to 0.
        for _ in 0..(max_vis + 3) {
            handle_ui_input(&mut ui, InputEvent::Up);
        }
        assert_eq!(ui.menu.current_page().unwrap().scroll_offset, 0);
    }

    #[test]
    fn text_input_typing_cursor_paste_cancel_and_submit() {
        let mut ui = UiState::new();
        ui.menu.open_menu();
        assert!(ui.menu.push_page("join"));

        // Direct paste while field is selected (not yet editing) works too.
        handle_ui_input(
            &mut ui,
            InputEvent::Paste("  https://demo.trycloudflare.com\r\n".into()),
        );
        assert_eq!(
            match &ui.menu.current_page().unwrap().selected_item().unwrap().kind {
                MenuItemKind::TextInput(f) => f.value.as_str(),
                _ => panic!("expected text input"),
            },
            "https://demo.trycloudflare.com"
        );

        // Enter edit mode, modify, then cancel with Back -> restores previous value.
        handle_ui_input(&mut ui, InputEvent::Select);
        assert!(ui.is_typing_text());
        handle_ui_input(&mut ui, InputEvent::Backspace);
        handle_ui_input(&mut ui, InputEvent::Char('!'));
        handle_ui_input(&mut ui, InputEvent::Back);
        assert!(!ui.is_typing_text());
        assert_eq!(
            match &ui.menu.current_page().unwrap().selected_item().unwrap().kind {
                MenuItemKind::TextInput(f) => f.value.as_str(),
                _ => panic!("expected text input"),
            },
            "https://demo.trycloudflare.com"
        );

        // Edit with Home / Right / Delete / Char / Paste and commit with Select.
        handle_ui_input(&mut ui, InputEvent::Select);
        handle_ui_input(&mut ui, InputEvent::Home);
        handle_ui_input(&mut ui, InputEvent::Delete); // removes 'h'
        handle_ui_input(&mut ui, InputEvent::Char('H'));
        handle_ui_input(&mut ui, InputEvent::End);
        handle_ui_input(&mut ui, InputEvent::Paste(":443".into()));
        let action = handle_ui_input(&mut ui, InputEvent::Select);
        assert!(!ui.is_typing_text());
        assert_eq!(
            action,
            Some(UiAction::TextSubmitted {
                id: "join_address".into(),
                value: "Https://demo.trycloudflare.com:443".into(),
            })
        );
    }

    #[test]
    fn confirm_dialog_intercepts_input_and_emits_confirmed_or_cancelled() {
        let mut ui = UiState::new();
        ui.menu.open_menu();
        let initial_sel = ui.menu.current_page().unwrap().selected;

        ui.menu.show_confirm(ConfirmDialog::public_server_warning());
        // Defaults safely to Cancel.
        assert!(!ui.menu.confirm_dialog.as_ref().unwrap().selected_confirm);

        // Down switches dialog button rather than moving underlying menu selection.
        handle_ui_input(&mut ui, InputEvent::Down);
        assert!(ui.menu.confirm_dialog.as_ref().unwrap().selected_confirm);
        assert_eq!(ui.menu.current_page().unwrap().selected, initial_sel);

        // Select confirms and closes the modal dialog.
        assert_eq!(
            handle_ui_input(&mut ui, InputEvent::Select),
            Some(UiAction::Confirmed("confirm_public_host".into()))
        );
        assert!(ui.menu.confirm_dialog.is_none());

        // Re-open and cancel via Back.
        ui.menu.show_confirm(ConfirmDialog::public_server_warning());
        assert_eq!(
            handle_ui_input(&mut ui, InputEvent::Back),
            Some(UiAction::Cancelled("confirm_public_host".into()))
        );
        assert!(ui.menu.confirm_dialog.is_none());
    }

    #[test]
    fn text_input_utf8_cursor_max_len_and_layout_cursor_quad() {
        let mut field = TextInputField::new("Address", 10);
        field.begin_edit();
        assert!(field.paste("café·1234567890"));
        assert_eq!(field.char_len(), 10);
        assert_eq!(field.value, "café·12345");
        assert!(field.move_left());
        assert!(field.backspace()); // removes '4'
        assert_eq!(field.value, "café·1235");

        // Layout with active text input emits input box + cursor quad cleanly.
        let atlas = FontAtlas::builtin();
        let mut ui = UiState::new();
        ui.menu.open_menu();
        ui.menu.push_page("join");
        let before_edit = build_layout(&ui, &atlas, 1920, 1080);
        handle_ui_input(&mut ui, InputEvent::Select); // enters editing mode
        let while_editing = build_layout(&ui, &atlas, 1920, 1080);
        let white_uv = atlas.white_uv();
        let rects_before = before_edit
            .quads
            .iter()
            .filter(|q| q.uv_min == white_uv && !q.is_shadowed_text())
            .count();
        let rects_editing = while_editing
            .quads
            .iter()
            .filter(|q| q.uv_min == white_uv && !q.is_shadowed_text())
            .count();
        // 0.24.0: editing rings the box in cyan (outline) and shows a cyan caret; neither is
        // drawn before editing. (Key caps are now rounded shapes, so plain-rect counts no longer
        // tell the editing state apart.)
        let accent_ring = |o: &LayoutOutput| o.quads.iter().any(|q| q.flags & quad::FLAG_OUTLINE != 0 && Rgba::from_u32(q.rgba) == crate::theme::SELECT_LINE);
        let caret = |o: &LayoutOutput| o.quads.iter().any(|q| q.flags == 0 && q.uv_min == white_uv && Rgba::from_u32(q.rgba) == crate::theme::SELECT);
        assert!(!accent_ring(&before_edit) && !caret(&before_edit));
        assert!(accent_ring(&while_editing) && caret(&while_editing));
        assert!(rects_editing > rects_before);
    }

    #[test]
    fn ui_state_generation_only_changes_on_actual_mutations() {
        let mut ui = UiState::new();
        let g0 = ui.generation();
        let hud = Hud::connected(46, 3, 8, "Tide", "1.0.0");
        assert!(ui.set_hud(hud.clone()));
        let g1 = ui.generation();
        assert!(g1 > g0);
        // Setting identical HUD must not bump generation (keeps GPU upload at 0 B/frame).
        assert!(!ui.set_hud(hud));
        assert_eq!(ui.generation(), g1);

        // PressTimer::step_ui drives open + navigation end-to-end.
        let mut timer = PressTimer::new();
        let acts = timer.step_ui(InputState { open: true, ..Default::default() }, 100, &mut ui);
        assert_eq!(acts, vec![UiAction::Opened]);
        assert!(ui.generation() > g1);
    }

    #[test]
    fn swapchain_format_normalization_and_hdr_srgb_classification() {
        use renderer::*;

        assert_eq!(normalize_dxgi_format_raw(DXGI_FMT_R8G8B8A8_TYPELESS), DXGI_FMT_R8G8B8A8_UNORM);
        assert_eq!(normalize_dxgi_format_raw(DXGI_FMT_B8G8R8A8_TYPELESS), DXGI_FMT_B8G8R8A8_UNORM);
        assert_eq!(normalize_dxgi_format_raw(DXGI_FMT_R10G10B10A2_TYPELESS), DXGI_FMT_R10G10B10A2_UNORM);
        assert_eq!(normalize_dxgi_format_raw(DXGI_FMT_R16G16B16A16_TYPELESS), DXGI_FMT_R16G16B16A16_FLOAT);

        assert_eq!(classify_dxgi_format_raw(DXGI_FMT_B8G8R8A8_UNORM), SwapchainColorMode::SdrUnorm);
        assert_eq!(classify_dxgi_format_raw(DXGI_FMT_R8G8B8A8_TYPELESS), SwapchainColorMode::SdrUnorm);
        assert_eq!(classify_dxgi_format_raw(DXGI_FMT_R8G8B8A8_UNORM_SRGB), SwapchainColorMode::SdrSrgb);
        assert_eq!(classify_dxgi_format_raw(DXGI_FMT_B8G8R8A8_UNORM_SRGB), SwapchainColorMode::SdrSrgb);
        assert_eq!(classify_dxgi_format_raw(DXGI_FMT_R16G16B16A16_FLOAT), SwapchainColorMode::ScRgbHdr);
        assert_eq!(classify_dxgi_format_raw(DXGI_FMT_R16G16B16A16_TYPELESS), SwapchainColorMode::ScRgbHdr);
        assert_eq!(classify_dxgi_format_raw(DXGI_FMT_R10G10B10A2_UNORM), SwapchainColorMode::Hdr10Pq);
        assert_eq!(classify_dxgi_format_raw(DXGI_FMT_R10G10B10A2_TYPELESS), SwapchainColorMode::Hdr10Pq);
    }

    #[cfg(windows)]
    #[test]
    fn hlsl_shaders_compile_and_renderer_zero_work_bypass() {
        use std::sync::atomic::Ordering;
        use windows::core::s;

        let vs = compile_overlay_shader(s!("VSMain"), s!("vs_5_0")).expect("VSMain HLSL compile");
        let ps = compile_overlay_shader(s!("PSMain"), s!("ps_5_0")).expect("PSMain HLSL compile");
        assert!(unsafe { vs.GetBufferSize() } > 0);
        assert!(unsafe { ps.GetBufferSize() } > 0);

        let renderer = OverlayRenderer::with_atlas(FontAtlas::builtin());
        assert_eq!(renderer.quad_count(), 0);
        assert!(!renderer.wants_draw_flag().load(Ordering::Acquire));

        let mut state = UiState::new();
        renderer.sync_state(&state);
        assert_eq!(renderer.quad_count(), 0);
        assert!(!renderer.wants_draw_flag().load(Ordering::Acquire));

        state.set_hud(Hud::connected(46, 3, 8, "Tide", "1.0.0"));
        renderer.sync_state(&state);
        assert!(renderer.quad_count() > 10);
        assert!(renderer.wants_draw_flag().load(Ordering::Acquire));

        state.clear_hud();
        renderer.sync_state(&state);
        assert_eq!(renderer.quad_count(), 0);
        assert!(!renderer.wants_draw_flag().load(Ordering::Acquire));

        // Publishing nameplates flips `wants_draw` even when HUD/menu are hidden, and clearing
        // restores the 0.000 ms zero-work idle bypass immediately.
        publish_nameplates(&[NameplateEntry {
            label: "Alex".into(),
            x_by_aspect: 0.0,
            ndc_y: 0.0,
            dist_m: 15.0,
            health_pct: None,
            friend: false, ..Default::default()
        }]);
        assert!(renderer.wants_draw_flag().load(Ordering::Acquire));
        clear_nameplates();
        assert!(!renderer.wants_draw_flag().load(Ordering::Acquire));
    }

    #[test]
    fn revamp_server_browser_renders_table_inverted_selection_and_scales_cleanly() {
        assert_eq!(MAX_QUADS, 2048);
        assert_eq!(INSTANCE_RING_BYTES, 262_144);

        let atlas = FontAtlas::builtin();
        let mut ui = UiState::new();
        ui.set_menu_placement(MenuPlacement::new(MenuAnchor::Center, 0, 0));
        ui.menu.open_menu();

        let servers = vec![
            ServerEntry::new("Miami Vice Free Roam", "https://miami.trycloudflare.com", 12, 32, 38)
                .with_host_name("Tide")
                .with_region("US-East")
                .with_uses_tunnel(true),
            ServerEntry::new("Direct Ocean Beach", "203.0.113.5:27460", 6, 8, 118)
                .with_host_name("Alex")
                .with_uses_tunnel(false),
            ServerEntry::new("Full Session", "198.51.100.2:27460", 8, 8, 220)
                .with_host_name("Bob")
                .with_is_full(true),
            ServerEntry::new("Tunnel No Ping", "https://nop.trycloudflare.com", 3, 16, 0)
                .with_host_name("Sam")
                .with_uses_tunnel(true),
        ];
        ui.menu.set_servers(servers);
        assert!(ui.menu.push_page("browser"));
        // Select the first server row (below Refresh).
        ui.menu.current_page_mut().unwrap().selected = 1;

        let out_1080 = build_layout(&ui, &atlas, 1920, 1080);
        let out_4k = build_layout(&ui, &atlas, 3840, 2160);
        let p1080 = out_1080.menu_panel.expect("revamp browser panel 1080p");
        let p4k = out_4k.menu_panel.expect("revamp browser panel 4k");
        assert!(p1080.w >= 700.0, "expected wide revamp table, got {}", p1080.w);
        assert!((p4k.w / p1080.w - 2.0).abs() < 0.05);
        assert!(out_1080.quads.len() <= MAX_QUADS);
        assert!(out_4k.quads.len() <= MAX_QUADS);

        // 0.15.0: the selected card is a rounded rose tint (rows were inverted pink before),
        // plus crisp unshadowed glyphs.
        let white_uv = atlas.white_uv();
        let has_sel_card = out_1080.quads.iter().any(|q| {
            q.flags & quad::FLAG_ROUNDED != 0 && q.flags & quad::FLAG_OUTLINE == 0 && Rgba::from_u32(q.rgba) == crate::theme::SELECT_SOFT
        });
        assert!(has_sel_card, "expected the rose selection card");

        let has_unshadowed_glyphs = out_1080
            .quads
            .iter()
            .any(|q| q.uv_min != white_uv && !q.is_shadowed_text());
        assert!(has_unshadowed_glyphs, "revamp should emit crisp unshadowed text");

        // Text input editing in Revamp preserves the exact +2 rects (underline + cursor).
        ui.menu.push_page("join");
        let before_edit = build_layout(&ui, &atlas, 1920, 1080);
        handle_ui_input(&mut ui, InputEvent::Select);
        let while_editing = build_layout(&ui, &atlas, 1920, 1080);
        let rects_before = before_edit
            .quads
            .iter()
            .filter(|q| q.uv_min == white_uv && !q.is_shadowed_text())
            .count();
        let rects_editing = while_editing
            .quads
            .iter()
            .filter(|q| q.uv_min == white_uv && !q.is_shadowed_text())
            .count();
        // 0.24.0: editing rings the box in cyan (outline) and shows a cyan caret; neither is
        // drawn before editing. (Key caps are now rounded shapes, so plain-rect counts no longer
        // tell the editing state apart.)
        let accent_ring = |o: &LayoutOutput| o.quads.iter().any(|q| q.flags & quad::FLAG_OUTLINE != 0 && Rgba::from_u32(q.rgba) == crate::theme::SELECT_LINE);
        let caret = |o: &LayoutOutput| o.quads.iter().any(|q| q.flags == 0 && q.uv_min == white_uv && Rgba::from_u32(q.rgba) == crate::theme::SELECT);
        assert!(!accent_ring(&before_edit) && !caret(&before_edit));
        assert!(accent_ring(&while_editing) && caret(&while_editing));
        assert!(rects_editing > rects_before);
    }

    #[test]
    fn menu_placement_anchors_offsets_clamp_inside_viewports_and_chat_stays_on_screen() {
        let atlas = FontAtlas::builtin();
        let mut ui = UiState::new();
        ui.menu.open_menu();
        ui.set_hud(
            Hud::connected(32, 4, 8, "Tide", "1.0.1")
                .with_chat(vec!["Alex: Heading to Ocean View".into(), "Tide: Omw".into()]),
        );

        for (vw, vh) in [
            (1280u32, 720u32),
            (1920, 1080),
            (2560, 1440),
            (3840, 2160),
            (3440, 1440),
        ] {
            for anchor in MenuAnchor::ALL {
                for (ox, oy) in [(0i8, 0i8), (-40, -40), (40, 40)] {
                    ui.set_menu_placement(MenuPlacement::new(anchor, ox, oy));
                    let out = build_layout(&ui, &atlas, vw, vh);
                    assert!(!out.quads.is_empty());
                    let p = out.menu_panel.expect("menu panel");
                    assert!(p.x >= 0.0 && p.right() <= vw as f32 + 1.0, "{anchor:?} ({ox},{oy}) @ {vw}x{vh}");
                    assert!(p.y >= 0.0 && p.bottom() <= vh as f32 + 1.0, "{anchor:?} ({ox},{oy}) @ {vw}x{vh}");
                    for q in &out.quads {
                        assert!(
                            q.pos_px[0] >= -1.0 && q.pos_px[0] + q.size_px[0] <= vw as f32 + 2.0,
                            "quad X out of bounds for {anchor:?} @ {vw}x{vh}: {:?}",
                            q.pos_px
                        );
                        assert!(
                            q.pos_px[1] >= -1.0 && q.pos_px[1] + q.size_px[1] <= vh as f32 + 2.0,
                            "quad Y out of bounds for {anchor:?} @ {vw}x{vh}: {:?}",
                            q.pos_px
                        );
                    }
                }
            }
        }

        // Verify relative ordering between Left, Center, Right and Top, Center, Bottom at 1080p.
        ui.set_menu_placement(MenuPlacement::new(MenuAnchor::TopLeft, 0, 0));
        let tl = build_layout(&ui, &atlas, 1920, 1080).menu_panel.unwrap();
        ui.set_menu_placement(MenuPlacement::new(MenuAnchor::Center, 0, 0));
        let ctr = build_layout(&ui, &atlas, 1920, 1080).menu_panel.unwrap();
        ui.set_menu_placement(MenuPlacement::new(MenuAnchor::BottomRight, 0, 0));
        let br = build_layout(&ui, &atlas, 1920, 1080).menu_panel.unwrap();
        assert!(tl.x < ctr.x && ctr.x < br.x);
        assert!(tl.y < ctr.y && ctr.y < br.y);
    }
}
