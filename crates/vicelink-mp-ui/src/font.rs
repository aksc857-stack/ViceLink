// SPDX-License-Identifier: GPL-3.0-or-later
//! `R8_UNORM` glyph atlas (`512 × 256`, 128 KiB) with `2×2` solid-white texel,
//! ~14 px / ~18 px tiers plus a 30 px semibold display tier (titles, big numbers; used from
//! 24 px), advance/kerning tables, and text measurement.
//!
//! On Windows, [`FontAtlas::bake_segoe_ui`] bakes real antialiased `Segoe UI`
//! glyphs once at init via Win32 GDI (`GetGlyphOutlineW` + `GetKerningPairsW`).
//! [`FontAtlas::builtin`] provides a deterministic pure-Rust fallback used on
//! non-Windows hosts and GPU-less unit tests.

use std::collections::HashMap;

use crate::quad::{ATLAS_BYTE_SIZE, ATLAS_HEIGHT, ATLAS_WIDTH, pack_uv_norm};

/// Small tier nominal pixel height (1080p HUD & menu items).
pub const FONT_SIZE_SMALL_PX: f32 = 14.0;
/// Large tier nominal pixel height (1080p headers & 1440p/4K scaling).
pub const FONT_SIZE_LARGE_PX: f32 = 18.0;
/// Display tier nominal pixel height (semibold; titles, countdowns, and any text from 24 px).
pub const FONT_SIZE_DISPLAY_PX: f32 = 30.0;
/// Text at or above this size uses the display tier.
pub const DISPLAY_FROM_PX: f32 = 24.0;
/// Money tier nominal pixel height (Bahnschrift SemiBold, only [`MONEY_CHARS`]).
pub const FONT_SIZE_MONEY_PX: f32 = 40.0;
/// The only characters baked in the money tier (the on-screen cash and its change line).
pub const MONEY_CHARS: &str = "$0123456789,.+- bank";
/// Windows face for the money digits (DIN-like, as the brand art); absent: Segoe UI display tier.
pub const MONEY_FACE: &str = "Bahnschrift SemiBold";

/// Common Latin-1 and typographic characters (beyond ASCII `0x20..=0x7E`) baked into the atlas.
/// Includes middle dot `·` (`U+00B7`) and em-dash `—` (`U+2014`) for `— ms · 1/8 · Host: Tide`.
pub const COMMON_LATIN1: &[char] = &[
    '·', '—', '‹', '›', '…', '•', '¡', '£', '¥', '§', '©', '«', '®', '°', '±', '»', '¿', 'À', 'Á', 'Â', 'Ä', 'Å',
    'Æ', 'Ç', 'È', 'É', 'Ê', 'Ë', 'Ì', 'Í', 'Î', 'Ï', 'Ñ', 'Ò', 'Ó', 'Ô', 'Ö', 'Ø', 'Ù', 'Ú',
    'Û', 'Ü', 'ß', 'à', 'á', 'â', 'ä', 'å', 'æ', 'ç', 'è', 'é', 'ê', 'ë', 'ì', 'í', 'î', 'ï',
    'ñ', 'ò', 'ó', 'ô', 'ö', 'ø', 'ù', 'ú', 'û', 'ü', 'ÿ',
];

/// Returns the canonical glyph charset: printable ASCII `0x20..=0x7E` + [`COMMON_LATIN1`].
pub fn canonical_charset() -> Vec<char> {
    let mut chars = Vec::with_capacity(95 + COMMON_LATIN1.len());
    for code in 0x20u8..=0x7Eu8 {
        chars.push(code as char);
    }
    chars.extend_from_slice(COMMON_LATIN1);
    chars
}

/// Baked font size tier inside the shared 32 KiB atlas.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FontTier {
    /// ~14 px em height.
    Small = 0,
    /// ~18 px em height.
    Large = 1,
    /// ~30 px em height, semibold.
    Display = 2,
    /// ~40 px Bahnschrift SemiBold, [`MONEY_CHARS`] only; never chosen by size.
    Money = 3,
}

impl FontTier {
    #[inline]
    pub const fn nominal_px(self) -> f32 {
        match self {
            Self::Small => FONT_SIZE_SMALL_PX,
            Self::Large => FONT_SIZE_LARGE_PX,
            Self::Display => FONT_SIZE_DISPLAY_PX,
            Self::Money => FONT_SIZE_MONEY_PX,
        }
    }

    /// Tier to try when this one lacks a glyph.
    #[inline]
    pub const fn fallback(self) -> Self {
        match self {
            Self::Small | Self::Display => Self::Large,
            Self::Large => Self::Small,
            Self::Money => Self::Display,
        }
    }

    #[inline]
    pub const fn index(self) -> usize {
        self as usize
    }
}

/// Metrics and atlas placement for a single baked glyph.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlyphMetrics {
    /// Pixel position in the `256 × 128` atlas (0 if empty bitmap such as space).
    pub atlas_x: u16,
    pub atlas_y: u16,
    /// Tight bitmap width/height in atlas texels (excluding 1 px transparent gutter).
    pub width: u16,
    pub height: u16,
    /// Horizontal bearing from pen x to bitmap left edge (pixels at tier nominal size).
    pub bearing_x: f32,
    /// Vertical offset from line top (baseline - ascent) to bitmap top edge.
    pub offset_y: f32,
    /// Horizontal cursor advance in pixels at tier nominal size.
    pub advance: f32,
}

impl GlyphMetrics {
    /// Packed `uv_min` for the glyph quad (`[u0, v0]` in `0..=65535`).
    #[inline]
    pub fn uv_min(&self, atlas_w: u32, atlas_h: u32) -> [u16; 2] {
        [
            pack_uv_norm(f32::from(self.atlas_x) / atlas_w as f32),
            pack_uv_norm(f32::from(self.atlas_y) / atlas_h as f32),
        ]
    }

    /// Packed `uv_max` expanded by `extra_texels` on +x/+y (1 texel for shader drop-shadow).
    #[inline]
    pub fn uv_max_padded(&self, atlas_w: u32, atlas_h: u32, extra_texels: f32) -> [u16; 2] {
        [
            pack_uv_norm((f32::from(self.atlas_x + self.width) + extra_texels) / atlas_w as f32),
            pack_uv_norm((f32::from(self.atlas_y + self.height) + extra_texels) / atlas_h as f32),
        ]
    }
}

/// Resolved glyph with scale factor to draw at an arbitrary requested pixel size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ResolvedGlyph {
    pub metrics: GlyphMetrics,
    /// Scale multiplier from `metrics` pixels to target screen pixels.
    pub scale: f32,
}

/// Vertical metrics for one baked tier.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TierMetrics {
    pub nominal_px: f32,
    pub ascent: f32,
    pub descent: f32,
    pub line_height: f32,
}

/// Measured bounding box of a single-line string.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextExtent {
    pub width: f32,
    pub height: f32,
    pub ascent: f32,
    pub line_height: f32,
}

/// Single-texture `256 × 128` `R8_UNORM` glyph atlas (32 KiB) + metrics & kerning tables.
#[derive(Clone, Debug)]
pub struct FontAtlas {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
    white_uv: [u16; 2],
    tiers: [TierMetrics; 4],
    glyphs: [HashMap<char, GlyphMetrics>; 4],
    kerning: [HashMap<(char, char), f32>; 4],
}

static SOURCE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

fn set_source(v: u8) {
    SOURCE.store(v, std::sync::atomic::Ordering::Relaxed);
}

impl FontAtlas {
    /// Returns the best atlas for the current platform: real GDI-baked `Segoe UI` on Windows
    /// (falling back to [`Self::builtin`] if GDI is unavailable), and [`Self::builtin`] elsewhere.
    pub fn default_for_platform() -> Self {
        #[cfg(windows)]
        {
            if let Some(atlas) = Self::bake_brand() {
                set_source(1);
                return atlas;
            }
            if let Some(atlas) = Self::bake_segoe_ui() {
                set_source(2);
                return atlas;
            }
        }
        set_source(3);
        Self::builtin()
    }

    /// Which font the last [`Self::default_for_platform`] used, for the log.
    pub fn last_source() -> &'static str {
        match SOURCE.load(std::sync::atomic::Ordering::Relaxed) {
            1 => "Vice Link fonts (Cairo, Exo 2)",
            2 => "Segoe UI (the Vice Link fonts did not load)",
            3 => "built-in pixel font (no system font loaded)",
            _ => "not built yet",
        }
    }

    /// Raw `R8_UNORM` atlas bytes (`width * height` = `32,768` bytes = 32 KiB).
    #[inline]
    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }

    #[inline]
    pub fn width(&self) -> u32 {
        self.width
    }

    #[inline]
    pub fn height(&self) -> u32 {
        self.height
    }

    /// Normalized `[u, v]` pointing at the exact center `(1.0, 1.0)` of the `2×2` solid-white
    /// texel block at `(0, 0)..(2, 2)`, guaranteeing `1.0` coverage under linear filtering.
    #[inline]
    pub fn white_uv(&self) -> [u16; 2] {
        self.white_uv
    }

    #[inline]
    pub fn tier_metrics(&self, tier: FontTier) -> TierMetrics {
        self.tiers[tier.index()]
    }

    /// Direct lookup of a glyph baked in `tier`.
    #[inline]
    pub fn glyph_in_tier(&self, tier: FontTier, ch: char) -> Option<&GlyphMetrics> {
        self.glyphs[tier.index()].get(&ch)
    }

    /// Number of glyphs baked into `tier`.
    pub fn glyph_count(&self, tier: FontTier) -> usize {
        self.glyphs[tier.index()].len()
    }

    /// Selects the closest baked tier and relative scale factor for `target_px`.
    #[inline]
    pub fn choose_tier(&self, target_px: f32) -> (FontTier, f32) {
        let px = target_px.max(6.0);
        let tier = if px <= 16.0 {
            FontTier::Small
        } else if px < DISPLAY_FROM_PX {
            FontTier::Large
        } else {
            FontTier::Display
        };
        (tier, px / self.tiers[tier.index()].nominal_px)
    }

    /// The money tier when `money` and it was baked, else [`Self::choose_tier`].
    #[inline]
    fn pick(&self, target_px: f32, money: bool) -> (FontTier, f32) {
        if money && !self.glyphs[FontTier::Money.index()].is_empty() {
            return (FontTier::Money, target_px.max(6.0) / FONT_SIZE_MONEY_PX);
        }
        self.choose_tier(target_px)
    }

    /// Resolves `ch` for `target_px`, falling back to the alternate tier or `'?'` if absent.
    pub fn resolve_glyph(&self, target_px: f32, ch: char) -> Option<ResolvedGlyph> {
        self.resolve_glyph_face(target_px, ch, false)
    }

    /// [`Self::resolve_glyph`] in the money face when `money` (Segoe UI if it was not baked).
    pub fn resolve_glyph_face(&self, target_px: f32, ch: char, money: bool) -> Option<ResolvedGlyph> {
        let (primary, primary_scale) = self.pick(target_px, money);
        if let Some(&m) = self.glyphs[primary.index()].get(&ch) {
            return Some(ResolvedGlyph {
                metrics: m,
                scale: primary_scale,
            });
        }
        let alt = primary.fallback();
        let alt_scale = target_px.max(6.0) / self.tiers[alt.index()].nominal_px;
        if let Some(&m) = self.glyphs[alt.index()].get(&ch) {
            return Some(ResolvedGlyph {
                metrics: m,
                scale: alt_scale,
            });
        }
        if ch != '?' {
            return self.resolve_glyph_face(target_px, '?', money);
        }
        None
    }

    /// Kerning adjustment (in pixels at `target_px`) between `left` and `right`.
    pub fn kerning(&self, target_px: f32, left: char, right: char) -> f32 {
        self.kerning_face(target_px, left, right, false)
    }

    /// [`Self::kerning`] in the money face when `money`.
    pub fn kerning_face(&self, target_px: f32, left: char, right: char, money: bool) -> f32 {
        let (tier, scale) = self.pick(target_px, money);
        if let Some(&k) = self.kerning[tier.index()].get(&(left, right)) {
            return k * scale;
        }
        let alt = tier.fallback();
        if let Some(&k) = self.kerning[alt.index()].get(&(left, right)) {
            let alt_scale = target_px.max(6.0) / self.tiers[alt.index()].nominal_px;
            return k * alt_scale;
        }
        0.0
    }

    /// Measures a single-line string at `target_px` (including kerning).
    pub fn measure_text(&self, target_px: f32, text: &str) -> TextExtent {
        self.measure_text_face(target_px, text, false)
    }

    /// [`Self::measure_text`] in the money face when `money`.
    pub fn measure_text_face(&self, target_px: f32, text: &str, money: bool) -> TextExtent {
        let text = crate::i18n::tr(text);
        let text = &*crate::arabic::visual(&text, None);
        let (tier, scale) = self.pick(target_px, money);
        let tm = self.tiers[tier.index()];
        let mut width = 0.0f32;
        let mut prev: Option<char> = None;
        for ch in text.chars() {
            if let Some(p) = prev {
                width += self.kerning_face(target_px, p, ch, money);
            }
            if let Some(g) = self.resolve_glyph_face(target_px, ch, money) {
                width += g.metrics.advance * g.scale;
            }
            prev = Some(ch);
        }
        TextExtent {
            width: width.max(0.0),
            height: tm.line_height * scale,
            ascent: tm.ascent * scale,
            line_height: tm.line_height * scale,
        }
    }

    /// Word-wraps `text` into lines that fit within `max_width_px`.
    pub fn wrap_text(&self, target_px: f32, text: &str, max_width_px: f32) -> Vec<String> {
        let text = &*crate::i18n::tr(text);
        if text.is_empty() {
            return Vec::new();
        }
        let limit = max_width_px.max(16.0);
        let mut lines = Vec::new();
        for paragraph in text.split('\n') {
            if paragraph.is_empty() {
                lines.push(String::new());
                continue;
            }
            let mut current = String::new();
            for word in paragraph.split_whitespace() {
                if current.is_empty() {
                    if self.measure_text(target_px, word).width <= limit {
                        current.push_str(word);
                    } else {
                        // Hard-break an overlong token (e.g., long URL/address).
                        for ch in word.chars() {
                            let mut cand = current.clone();
                            cand.push(ch);
                            if !current.is_empty()
                                && self.measure_text(target_px, &cand).width > limit
                            {
                                lines.push(std::mem::take(&mut current));
                            }
                            current.push(ch);
                        }
                    }
                } else {
                    let mut cand = current.clone();
                    cand.push(' ');
                    cand.push_str(word);
                    if self.measure_text(target_px, &cand).width <= limit {
                        current = cand;
                    } else {
                        lines.push(std::mem::take(&mut current));
                        if self.measure_text(target_px, word).width <= limit {
                            current.push_str(word);
                        } else {
                            for ch in word.chars() {
                                let mut c2 = current.clone();
                                c2.push(ch);
                                if !current.is_empty()
                                    && self.measure_text(target_px, &c2).width > limit
                                {
                                    lines.push(std::mem::take(&mut current));
                                }
                                current.push(ch);
                            }
                        }
                    }
                }
            }
            if !current.is_empty() {
                lines.push(current);
            }
        }
        lines
    }

    /// Truncates `text` with `"..."` if its measured width exceeds `max_width_px`.
    pub fn truncate_to_width(&self, target_px: f32, text: &str, max_width_px: f32) -> String {
        let text = &*crate::i18n::tr(text);
        if self.measure_text(target_px, text).width <= max_width_px {
            return text.to_string();
        }
        let ellipsis = "...";
        let ell_w = self.measure_text(target_px, ellipsis).width;
        if ell_w >= max_width_px {
            return String::new();
        }
        let mut out = String::new();
        for ch in text.chars() {
            let mut cand = out.clone();
            cand.push(ch);
            if self.measure_text(target_px, &cand).width + ell_w > max_width_px {
                break;
            }
            out.push(ch);
        }
        out.push_str(ellipsis);
        out
    }

    /// Deterministic pure-Rust 32 KiB (`256 × 128`) bitmap font atlas with 14 px and 18 px tiers,
    /// `2×2` white texel at `(0, 0)`, ASCII + `·` + common Latin-1, and kerning pairs.
    pub fn builtin() -> Self {
        let chars = canonical_charset();
        let mut raw_glyphs = Vec::with_capacity(chars.len() * 2);

        let small_metrics = TierMetrics {
            nominal_px: FONT_SIZE_SMALL_PX,
            ascent: 11.0,
            descent: 3.0,
            line_height: 16.0,
        };
        let large_metrics = TierMetrics {
            nominal_px: FONT_SIZE_LARGE_PX,
            ascent: 14.0,
            descent: 4.0,
            line_height: 21.0,
        };

        for &ch in &chars {
            raw_glyphs.push(rasterize_builtin_glyph(FontTier::Small, ch, 0));
        }
        for &ch in &chars {
            let prio = if ch.is_ascii() || "·—‹›…•".contains(ch) { 0 } else { 1 };
            raw_glyphs.push(rasterize_builtin_glyph(FontTier::Large, ch, prio));
            raw_glyphs.push(rasterize_builtin_glyph(FontTier::Display, ch, prio + 1));
        }
        let display_metrics = TierMetrics {
            nominal_px: FONT_SIZE_DISPLAY_PX,
            ascent: 23.0,
            descent: 7.0,
            line_height: 35.0,
        };

        let mut kerning = [HashMap::new(), HashMap::new(), HashMap::new(), HashMap::new()];
        for (l, r, k14) in BUILTIN_KERNING {
            for tier in [FontTier::Small, FontTier::Large, FontTier::Display] {
                kerning[tier.index()].insert((*l, *r), (*k14) * (tier.nominal_px() / FONT_SIZE_SMALL_PX));
            }
        }

        pack_atlas(
            ATLAS_WIDTH,
            ATLAS_HEIGHT,
            [small_metrics, large_metrics, display_metrics, MONEY_METRICS],
            raw_glyphs,
            kerning,
        )
    }

    /// Bakes real antialiased `Segoe UI` glyphs at ~14 px and ~18 px ONCE via Win32 GDI
    /// into a 32 KiB (`256 × 128`) `R8_UNORM` atlas with a `2×2` white texel at `(0, 0)`
    /// and TrueType kerning pairs.
    #[cfg(windows)]
    pub fn bake_segoe_ui() -> Option<Self> {
        gdi_bake::bake_font_family("Segoe UI")
    }

    /// Bakes the design's faces (Cairo Bold, Exo 2 Black Italic, Cairo ExtraBold; shipped in
    /// the DLL, SIL OFL 1.1). `None` if GDI cannot use them.
    #[cfg(windows)]
    pub fn bake_brand() -> Option<Self> {
        gdi_bake::bake_brand()
    }
}

/// Placeholder money-tier metrics (replaced by the real face's when it is baked).
const MONEY_METRICS: TierMetrics = TierMetrics { nominal_px: FONT_SIZE_MONEY_PX, ascent: 33.0, descent: 7.0, line_height: 40.0 };

/// Intermediate rasterized glyph ready for atlas shelf packing.
struct RawGlyph {
    tier: FontTier,
    ch: char,
    priority: u8,
    width: u16,
    height: u16,
    bearing_x: f32,
    offset_y: f32,
    advance: f32,
    bitmap: Vec<u8>,
}

/// Packs rasterized glyphs into a single `atlas_w × atlas_h` `R8_UNORM` buffer with a
/// `2×2` opaque `0xFF` white block at `(0, 0)..(2, 2)` and 1 px transparent gutters.
fn pack_atlas(
    atlas_w: u32,
    atlas_h: u32,
    tiers: [TierMetrics; 4],
    mut items: Vec<RawGlyph>,
    kerning: [HashMap<(char, char), f32>; 4],
) -> FontAtlas {
    let mut pixels = vec![0u8; (atlas_w as usize) * (atlas_h as usize)];
    // 2×2 solid white block at (0, 0) for flat rectangles.
    for y in 0..2usize {
        for x in 0..2usize {
            pixels[y * (atlas_w as usize) + x] = 0xFF;
        }
    }
    let white_uv = [
        pack_uv_norm(1.0 / atlas_w as f32),
        pack_uv_norm(1.0 / atlas_h as f32),
    ];

    // Sort by priority ascending, then height descending (optimal shelf packing density),
    // then width descending and char for determinism.
    items.sort_by(|a, b| {
        a.priority
            .cmp(&b.priority)
            .then_with(|| b.height.cmp(&a.height))
            .then_with(|| b.width.cmp(&a.width))
            .then_with(|| a.tier.index().cmp(&b.tier.index()))
            .then_with(|| a.ch.cmp(&b.ch))
    });

    let mut glyphs: [HashMap<char, GlyphMetrics>; 4] = [HashMap::new(), HashMap::new(), HashMap::new(), HashMap::new()];
    let mut money_dropped = false;

    // Shelf packer: track open shelves `(y, height, cursor_x)` so shorter glyphs reuse
    // remaining horizontal room on earlier shelves before opening new rows.
    struct Shelf {
        y: u32,
        height: u32,
        cursor_x: u32,
    }
    let mut shelves: Vec<Shelf> = Vec::new();
    // Reserve top-left 3×3 (2×2 white texel + 1 px gutter) on the first shelf by starting x=3 at y=1.
    let mut next_y: u32 = 1;

    for g in items {
        if g.width == 0 || g.height == 0 {
            glyphs[g.tier.index()].insert(
                g.ch,
                GlyphMetrics {
                    atlas_x: 0,
                    atlas_y: 0,
                    width: 0,
                    height: 0,
                    bearing_x: g.bearing_x,
                    offset_y: g.offset_y,
                    advance: g.advance,
                },
            );
            continue;
        }

        let gw = u32::from(g.width);
        let gh = u32::from(g.height);
        // Leave 1 px transparent gutter on right and bottom so shadow/linear taps never bleed.
        let need_w = gw + 1;
        let need_h = gh + 1;

        // Try best-fit existing shelf first.
        let mut placed: Option<(u32, u32)> = None;
        let mut best_idx: Option<usize> = None;
        let mut best_waste = u32::MAX;
        for (idx, shelf) in shelves.iter().enumerate() {
            if gh <= shelf.height && shelf.cursor_x + need_w <= atlas_w {
                let waste = shelf.height - gh;
                if waste < best_waste {
                    best_waste = waste;
                    best_idx = Some(idx);
                }
            }
        }
        if let Some(idx) = best_idx {
            let shelf = &mut shelves[idx];
            let px = shelf.cursor_x;
            let py = shelf.y;
            shelf.cursor_x += need_w;
            placed = Some((px, py));
        } else if next_y + need_h <= atlas_h {
            let start_x = if next_y < 3 { 3 } else { 1 };
            if start_x + need_w <= atlas_w {
                let py = next_y;
                next_y += need_h;
                shelves.push(Shelf {
                    y: py,
                    height: gh,
                    cursor_x: start_x + need_w,
                });
                placed = Some((start_x, py));
            }
        }

        if let Some((ax, ay)) = placed {
            for row in 0..gh as usize {
                let dst = (ay as usize + row) * (atlas_w as usize) + (ax as usize);
                let src = row * (gw as usize);
                pixels[dst..dst + (gw as usize)].copy_from_slice(&g.bitmap[src..src + (gw as usize)]);
            }
            glyphs[g.tier.index()].insert(
                g.ch,
                GlyphMetrics {
                    atlas_x: ax as u16,
                    atlas_y: ay as u16,
                    width: g.width,
                    height: g.height,
                    bearing_x: g.bearing_x,
                    offset_y: g.offset_y,
                    advance: g.advance,
                },
            );
        }
        money_dropped |= placed.is_none() && g.tier == FontTier::Money;
        // If a low-priority Large Latin-1 glyph runs out of 32 KiB space, `resolve_glyph`
        // automatically falls back to the Small tier scaled up cleanly.
    }

    // All or nothing: one digit in another face would look broken, so then Segoe UI draws it all.
    if money_dropped {
        glyphs[FontTier::Money.index()].clear();
    }
    debug_assert_eq!(pixels.len(), ATLAS_BYTE_SIZE);
    FontAtlas {
        width: atlas_w,
        height: atlas_h,
        pixels,
        white_uv,
        tiers,
        glyphs,
        kerning,
    }
}

/// Classic Latin kerning pairs at 14 px nominal size.
const BUILTIN_KERNING: &[(char, char, f32)] = &[
    ('A', 'V', -1.0),
    ('A', 'W', -0.8),
    ('A', 'Y', -1.0),
    ('A', 'T', -0.8),
    ('F', '.', -1.0),
    ('F', ',', -1.0),
    ('L', 'T', -0.8),
    ('L', 'V', -0.8),
    ('L', 'Y', -1.0),
    ('P', '.', -1.0),
    ('P', ',', -1.0),
    ('P', 'A', -0.8),
    ('T', 'a', -0.7),
    ('T', 'e', -0.7),
    ('T', 'o', -0.8),
    ('T', 'r', -0.5),
    ('T', 'y', -0.6),
    ('V', 'A', -1.0),
    ('V', 'a', -0.8),
    ('V', 'e', -0.7),
    ('V', 'o', -0.7),
    ('W', 'a', -0.6),
    ('W', 'e', -0.6),
    ('W', 'o', -0.6),
    ('Y', 'a', -0.8),
    ('Y', 'e', -0.8),
    ('Y', 'o', -0.8),
    ('f', '.', -0.5),
    ('r', ',', -0.6),
    ('r', '.', -0.6),
];

// ---------------------------------------------------------------------------
// Built-in pure-Rust proportional 5×7 -> 14px/18px bitmap rasterizer
// ---------------------------------------------------------------------------

fn rasterize_builtin_glyph(tier: FontTier, ch: char, priority: u8) -> RawGlyph {
    if ch == ' ' {
        let adv = match tier {
            FontTier::Small => 4.0,
            FontTier::Large => 5.0,
            FontTier::Display | FontTier::Money => 8.0,
        };
        return RawGlyph {
            tier,
            ch,
            priority,
            width: 0,
            height: 0,
            bearing_x: 0.0,
            offset_y: 0.0,
            advance: adv,
            bitmap: Vec::new(),
        };
    }

    let (base_rows, accent) = glyph_5x7_with_accent(ch);
    // Combine 5×7 base + optional 2-row diacritic above into a 5×9 grid.
    let mut grid = [0u8; 9];
    let has_top_accent = accent != Accent::None && accent != Accent::Cedilla;
    let base_top = if has_top_accent { 2 } else { 1 };
    for (i, &r) in base_rows.iter().enumerate() {
        if base_top + i < 9 {
            grid[base_top + i] = r;
        }
    }
    match accent {
        Accent::None => {}
        Accent::Grave => {
            grid[0] |= 0b01000;
            grid[1] |= 0b00100;
        }
        Accent::Acute => {
            grid[0] |= 0b00010;
            grid[1] |= 0b00100;
        }
        Accent::Circumflex => {
            grid[0] |= 0b00100;
            grid[1] |= 0b01010;
        }
        Accent::Tilde => {
            grid[0] |= 0b01101;
            grid[1] |= 0b10010;
        }
        Accent::Diaeresis => {
            grid[0] |= 0b01010;
        }
        Accent::Ring => {
            grid[0] |= 0b00100;
            grid[1] |= 0b01010;
        }
        Accent::Cedilla => {
            grid[8] |= 0b00110;
        }
    }

    // Trim tight bounding box in the 5×9 source grid.
    let mut min_x = 5usize;
    let mut max_x = 0usize;
    let mut min_y = 9usize;
    let mut max_y = 0usize;
    for (y, &row) in grid.iter().enumerate() {
        if row != 0 {
            min_y = min_y.min(y);
            max_y = max_y.max(y + 1);
            for x in 0..5 {
                if (row >> (4 - x)) & 1 != 0 {
                    min_x = min_x.min(x);
                    max_x = max_x.max(x + 1);
                }
            }
        }
    }

    if min_x >= max_x || min_y >= max_y {
        return RawGlyph {
            tier,
            ch,
            priority,
            width: 0,
            height: 0,
            bearing_x: 0.0,
            offset_y: 0.0,
            advance: 4.0,
            bitmap: Vec::new(),
        };
    }

    let src_w = max_x - min_x;
    let src_h = max_y - min_y;

    // Resample tightly to match 14px (~1.3x) or 18px (~1.7x) cleanly while keeping
    // the entire 2-tier atlas comfortably inside 256×128 (32 KiB).
    let scale = match tier {
        FontTier::Small => 1.35f32,
        FontTier::Large => 1.72f32,
        FontTier::Display | FontTier::Money => 2.9f32,
    };
    let dst_w = ((src_w as f32 * scale).ceil() as usize).max(1);
    let dst_h = ((src_h as f32 * scale).ceil() as usize).max(1);
    let mut bitmap = vec![0u8; dst_w * dst_h];

    for dy in 0..dst_h {
        let sy = (dy as f32 + 0.5) / scale + min_y as f32 - 0.5;
        for dx in 0..dst_w {
            let sx = (dx as f32 + 0.5) / scale + min_x as f32 - 0.5;
            // Bilinear coverage sample from the 5×9 grid.
            let x0 = sx.floor() as isize;
            let y0 = sy.floor() as isize;
            let fx = sx - x0 as f32;
            let fy = sy - y0 as f32;
            let sample = |ix: isize, iy: isize| -> f32 {
                if (0..5).contains(&ix) && (0..9).contains(&iy) {
                    if ((grid[iy as usize] >> (4 - ix as usize)) & 1) != 0 {
                        1.0
                    } else {
                        0.0
                    }
                } else {
                    0.0
                }
            };
            let v = sample(x0, y0) * (1.0 - fx) * (1.0 - fy)
                + sample(x0 + 1, y0) * fx * (1.0 - fy)
                + sample(x0, y0 + 1) * (1.0 - fx) * fy
                + sample(x0 + 1, y0 + 1) * fx * fy;
            // Slight contrast boost so small UI text stays sharp.
            let boosted = ((v - 0.15) * 1.35).clamp(0.0, 1.0);
            bitmap[dy * dst_w + dx] = (boosted * 255.0).round() as u8;
        }
    }

    let pad_x = match tier {
        FontTier::Small => 1.5,
        FontTier::Large => 2.0,
        FontTier::Display | FontTier::Money => 3.0,
    };
    let descender_shift = match ch {
        'g' | 'j' | 'p' | 'q' | 'y' | ',' | ';' | 'ÿ' => 1.5 * scale,
        _ => 0.0,
    };
    let offset_y = (min_y as f32 * scale) + descender_shift;

    RawGlyph {
        tier,
        ch,
        priority,
        width: dst_w as u16,
        height: dst_h as u16,
        bearing_x: 0.5,
        offset_y,
        advance: dst_w as f32 + pad_x,
        bitmap,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Accent {
    None,
    Grave,
    Acute,
    Circumflex,
    Tilde,
    Diaeresis,
    Ring,
    Cedilla,
}

fn glyph_5x7_with_accent(ch: char) -> ([u8; 7], Accent) {
    match ch {
        'À' => (ascii_5x7('A'), Accent::Grave),
        'Á' => (ascii_5x7('A'), Accent::Acute),
        'Â' => (ascii_5x7('A'), Accent::Circumflex),
        'Ä' => (ascii_5x7('A'), Accent::Diaeresis),
        'Å' => (ascii_5x7('A'), Accent::Ring),
        'Ç' => (ascii_5x7('C'), Accent::Cedilla),
        'È' => (ascii_5x7('E'), Accent::Grave),
        'É' => (ascii_5x7('E'), Accent::Acute),
        'Ê' => (ascii_5x7('E'), Accent::Circumflex),
        'Ë' => (ascii_5x7('E'), Accent::Diaeresis),
        'Ì' => (ascii_5x7('I'), Accent::Grave),
        'Í' => (ascii_5x7('I'), Accent::Acute),
        'Î' => (ascii_5x7('I'), Accent::Circumflex),
        'Ï' => (ascii_5x7('I'), Accent::Diaeresis),
        'Ñ' => (ascii_5x7('N'), Accent::Tilde),
        'Ò' => (ascii_5x7('O'), Accent::Grave),
        'Ó' => (ascii_5x7('O'), Accent::Acute),
        'Ô' => (ascii_5x7('O'), Accent::Circumflex),
        'Ö' => (ascii_5x7('O'), Accent::Diaeresis),
        'Ù' => (ascii_5x7('U'), Accent::Grave),
        'Ú' => (ascii_5x7('U'), Accent::Acute),
        'Û' => (ascii_5x7('U'), Accent::Circumflex),
        'Ü' => (ascii_5x7('U'), Accent::Diaeresis),
        'à' => (ascii_5x7('a'), Accent::Grave),
        'á' => (ascii_5x7('a'), Accent::Acute),
        'â' => (ascii_5x7('a'), Accent::Circumflex),
        'ä' => (ascii_5x7('a'), Accent::Diaeresis),
        'å' => (ascii_5x7('a'), Accent::Ring),
        'ç' => (ascii_5x7('c'), Accent::Cedilla),
        'è' => (ascii_5x7('e'), Accent::Grave),
        'é' => (ascii_5x7('e'), Accent::Acute),
        'ê' => (ascii_5x7('e'), Accent::Circumflex),
        'ë' => (ascii_5x7('e'), Accent::Diaeresis),
        'ì' => (ascii_5x7('i'), Accent::Grave),
        'í' => (ascii_5x7('i'), Accent::Acute),
        'î' => (ascii_5x7('i'), Accent::Circumflex),
        'ï' => (ascii_5x7('i'), Accent::Diaeresis),
        'ñ' => (ascii_5x7('n'), Accent::Tilde),
        'ò' => (ascii_5x7('o'), Accent::Grave),
        'ó' => (ascii_5x7('o'), Accent::Acute),
        'ô' => (ascii_5x7('o'), Accent::Circumflex),
        'ö' => (ascii_5x7('o'), Accent::Diaeresis),
        'ù' => (ascii_5x7('u'), Accent::Grave),
        'ú' => (ascii_5x7('u'), Accent::Acute),
        'û' => (ascii_5x7('u'), Accent::Circumflex),
        'ü' => (ascii_5x7('u'), Accent::Diaeresis),
        'ÿ' => (ascii_5x7('y'), Accent::Diaeresis),
        '·' => ([0, 0, 0, 0b00100, 0, 0, 0], Accent::None),
        '—' => ([0, 0, 0, 0b11111, 0, 0, 0], Accent::None),
        '‹' => ([0, 0b00010, 0b00100, 0b01000, 0b00100, 0b00010, 0], Accent::None),
        '›' => ([0, 0b01000, 0b00100, 0b00010, 0b00100, 0b01000, 0], Accent::None),
        '…' => ([0, 0, 0, 0, 0, 0, 0b10101], Accent::None),
        '•' => ([0, 0, 0b01110, 0b01110, 0b01110, 0, 0], Accent::None),
        '°' => ([0b01100, 0b10010, 0b01100, 0, 0, 0, 0], Accent::None),
        '±' => (
            [0b00100, 0b00100, 0b11111, 0b00100, 0b00100, 0, 0b11111],
            Accent::None,
        ),
        '«' => (
            [0, 0b01001, 0b10010, 0b01001, 0, 0, 0],
            Accent::None,
        ),
        '»' => (
            [0, 0b10010, 0b01001, 0b10010, 0, 0, 0],
            Accent::None,
        ),
        '¡' => ([0b00100, 0, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100], Accent::None),
        '¿' => ([0b00100, 0, 0b00100, 0b01000, 0b10000, 0b10001, 0b01110], Accent::None),
        '£' => ([0b00110, 0b01001, 0b01000, 0b11110, 0b01000, 0b01000, 0b11111], Accent::None),
        '¥' => ([0b10001, 0b01010, 0b11111, 0b00100, 0b11111, 0b00100, 0b00100], Accent::None),
        '§' => ([0b01110, 0b10000, 0b01110, 0b10001, 0b01110, 0b00001, 0b01110], Accent::None),
        '©' => ([0b01110, 0b10001, 0b10111, 0b10100, 0b10111, 0b10001, 0b01110], Accent::None),
        '®' => ([0b01110, 0b10001, 0b10110, 0b10101, 0b10110, 0b10001, 0b01110], Accent::None),
        'Æ' => ([0b01111, 0b10100, 0b10100, 0b11110, 0b10100, 0b10100, 0b10111], Accent::None),
        'æ' => ([0, 0, 0b01110, 0b00101, 0b01111, 0b10100, 0b01111], Accent::None),
        'Ø' => ([0b01111, 0b10011, 0b10101, 0b10101, 0b11001, 0b10001, 0b11110], Accent::None),
        'ø' => ([0, 0, 0b01111, 0b10011, 0b10101, 0b11001, 0b11110], Accent::None),
        'ß' => ([0b01110, 0b10001, 0b10010, 0b10110, 0b10001, 0b10001, 0b10110], Accent::None),
        other => (ascii_5x7(other), Accent::None),
    }
}

fn ascii_5x7(ch: char) -> [u8; 7] {
    match ch {
        '!' => [0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0, 0b00100],
        '"' => [0b01010, 0b01010, 0b01010, 0, 0, 0, 0],
        '#' => [0b01010, 0b11111, 0b01010, 0b01010, 0b11111, 0b01010, 0],
        '$' => [0b00100, 0b01111, 0b10100, 0b01110, 0b00101, 0b11110, 0b00100],
        '%' => [0b11001, 0b11010, 0b00100, 0b01000, 0b10011, 0b00011, 0],
        '&' => [0b01100, 0b10010, 0b10100, 0b01000, 0b10101, 0b10010, 0b01101],
        '\'' => [0b00100, 0b00100, 0b01000, 0, 0, 0, 0],
        '(' => [0b00010, 0b00100, 0b01000, 0b01000, 0b01000, 0b00100, 0b00010],
        ')' => [0b01000, 0b00100, 0b00010, 0b00010, 0b00010, 0b00100, 0b01000],
        '*' => [0, 0b00100, 0b10101, 0b01110, 0b10101, 0b00100, 0],
        '+' => [0, 0b00100, 0b00100, 0b11111, 0b00100, 0b00100, 0],
        ',' => [0, 0, 0, 0, 0, 0b00100, 0b01000],
        '-' => [0, 0, 0, 0b11111, 0, 0, 0],
        '.' => [0, 0, 0, 0, 0, 0b00100, 0b00100],
        '/' => [0b00001, 0b00010, 0b00100, 0b00100, 0b01000, 0b10000, 0],
        '0' => [0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110],
        '1' => [0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        '2' => [0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111],
        '3' => [0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110],
        '4' => [0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010],
        '5' => [0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110],
        '6' => [0b00110, 0b01000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110],
        '7' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000],
        '8' => [0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110],
        '9' => [0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100],
        ':' => [0, 0b00100, 0b00100, 0, 0b00100, 0b00100, 0],
        ';' => [0, 0b00100, 0b00100, 0, 0b00100, 0b00100, 0b01000],
        '<' => [0b00010, 0b00100, 0b01000, 0b10000, 0b01000, 0b00100, 0b00010],
        '=' => [0, 0, 0b11111, 0, 0b11111, 0, 0],
        '>' => [0b01000, 0b00100, 0b00010, 0b00001, 0b00010, 0b00100, 0b01000],
        '?' => [0b01110, 0b10001, 0b00001, 0b00110, 0b00100, 0, 0b00100],
        '@' => [0b01110, 0b10001, 0b10111, 0b10101, 0b10110, 0b10000, 0b01110],
        'A' => [0b01110, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
        'B' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10001, 0b10001, 0b11110],
        'C' => [0b01110, 0b10001, 0b10000, 0b10000, 0b10000, 0b10001, 0b01110],
        'D' => [0b11100, 0b10010, 0b10001, 0b10001, 0b10001, 0b10010, 0b11100],
        'E' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111],
        'F' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b10000],
        'G' => [0b01110, 0b10001, 0b10000, 0b10111, 0b10001, 0b10001, 0b01110],
        'H' => [0b10001, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
        'I' => [0b01110, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        'J' => [0b00111, 0b00010, 0b00010, 0b00010, 0b10010, 0b10010, 0b01100],
        'K' => [0b10001, 0b10010, 0b10100, 0b11000, 0b10100, 0b10010, 0b10001],
        'L' => [0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b11111],
        'M' => [0b10001, 0b11011, 0b10101, 0b10101, 0b10001, 0b10001, 0b10001],
        'N' => [0b10001, 0b11001, 0b10101, 0b10011, 0b10001, 0b10001, 0b10001],
        'O' => [0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        'P' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000, 0b10000],
        'Q' => [0b01110, 0b10001, 0b10001, 0b10001, 0b10101, 0b10010, 0b01101],
        'R' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001],
        'S' => [0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110],
        'T' => [0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100],
        'U' => [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        'V' => [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01010, 0b00100],
        'W' => [0b10001, 0b10001, 0b10001, 0b10101, 0b10101, 0b11011, 0b10001],
        'X' => [0b10001, 0b10001, 0b01010, 0b00100, 0b01010, 0b10001, 0b10001],
        'Y' => [0b10001, 0b10001, 0b01010, 0b00100, 0b00100, 0b00100, 0b00100],
        'Z' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b10000, 0b11111],
        '[' => [0b01110, 0b01000, 0b01000, 0b01000, 0b01000, 0b01000, 0b01110],
        '\\' => [0b10000, 0b01000, 0b00100, 0b00100, 0b00010, 0b00001, 0],
        ']' => [0b01110, 0b00010, 0b00010, 0b00010, 0b00010, 0b00010, 0b01110],
        '^' => [0b00100, 0b01010, 0b10001, 0, 0, 0, 0],
        '_' => [0, 0, 0, 0, 0, 0, 0b11111],
        '`' => [0b01000, 0b00100, 0, 0, 0, 0, 0],
        'a' => [0, 0, 0b01110, 0b00001, 0b01111, 0b10001, 0b01111],
        'b' => [0b10000, 0b10000, 0b11110, 0b10001, 0b10001, 0b10001, 0b11110],
        'c' => [0, 0, 0b01110, 0b10000, 0b10000, 0b10001, 0b01110],
        'd' => [0b00001, 0b00001, 0b01111, 0b10001, 0b10001, 0b10001, 0b01111],
        'e' => [0, 0, 0b01110, 0b10001, 0b11111, 0b10000, 0b01110],
        'f' => [0b00110, 0b01001, 0b01000, 0b11100, 0b01000, 0b01000, 0b01000],
        'g' => [0, 0, 0b01111, 0b10001, 0b01111, 0b00001, 0b01110],
        'h' => [0b10000, 0b10000, 0b11110, 0b10001, 0b10001, 0b10001, 0b10001],
        'i' => [0b00100, 0, 0b01100, 0b00100, 0b00100, 0b00100, 0b01110],
        'j' => [0b00010, 0, 0b00110, 0b00010, 0b00010, 0b10010, 0b01100],
        'k' => [0b10000, 0b10000, 0b10010, 0b10100, 0b11000, 0b10100, 0b10010],
        'l' => [0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        'm' => [0, 0, 0b11010, 0b10101, 0b10101, 0b10001, 0b10001],
        'n' => [0, 0, 0b11110, 0b10001, 0b10001, 0b10001, 0b10001],
        'o' => [0, 0, 0b01110, 0b10001, 0b10001, 0b10001, 0b01110],
        'p' => [0, 0, 0b11110, 0b10001, 0b11110, 0b10000, 0b10000],
        'q' => [0, 0, 0b01111, 0b10001, 0b01111, 0b00001, 0b00001],
        'r' => [0, 0, 0b10110, 0b11001, 0b10000, 0b10000, 0b10000],
        's' => [0, 0, 0b01111, 0b10000, 0b01110, 0b00001, 0b11110],
        't' => [0b01000, 0b01000, 0b11100, 0b01000, 0b01000, 0b01001, 0b00110],
        'u' => [0, 0, 0b10001, 0b10001, 0b10001, 0b10011, 0b01101],
        'v' => [0, 0, 0b10001, 0b10001, 0b10001, 0b01010, 0b00100],
        'w' => [0, 0, 0b10001, 0b10001, 0b10101, 0b10101, 0b01010],
        'x' => [0, 0, 0b10001, 0b01010, 0b00100, 0b01010, 0b10001],
        'y' => [0, 0, 0b10001, 0b10001, 0b01111, 0b00001, 0b01110],
        'z' => [0, 0, 0b11111, 0b00010, 0b00100, 0b01000, 0b11111],
        '{' => [0b00010, 0b00100, 0b00100, 0b01000, 0b00100, 0b00100, 0b00010],
        '|' => [0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100],
        '}' => [0b01000, 0b00100, 0b00100, 0b00010, 0b00100, 0b00100, 0b01000],
        '~' => [0, 0, 0b01001, 0b10110, 0, 0, 0],
        _ => [0b11111, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b11111],
    }
}

// ---------------------------------------------------------------------------
// Windows one-time GDI Segoe UI baker (`GetGlyphOutlineW` + `GetKerningPairsW`)
// ---------------------------------------------------------------------------

#[cfg(windows)]
mod gdi_bake {
    use std::collections::{HashMap, HashSet};

    use windows::Win32::Graphics::Gdi::{
        ANTIALIASED_QUALITY, AddFontMemResourceEx, CreateCompatibleDC, CreateFontW, DeleteDC, DeleteObject, FIXED,
        FONT_CHARSET, FONT_CLIP_PRECISION, FONT_OUTPUT_PRECISION, FONT_QUALITY, FW_BOLD, FW_NORMAL, FW_SEMIBOLD,
        RemoveFontMemResourceEx,
        GGO_GRAY8_BITMAP, GGO_METRICS, GLYPHMETRICS, GetGlyphOutlineW, GetKerningPairsW,
        GetTextFaceW, GetTextMetricsW, HFONT, HGDIOBJ, KERNINGPAIR, MAT2, SelectObject, TEXTMETRICW,
    };
    use windows::core::PCWSTR;

    use super::{
        FONT_SIZE_DISPLAY_PX, FONT_SIZE_LARGE_PX, FONT_SIZE_SMALL_PX, FontAtlas, FontTier, MONEY_CHARS, MONEY_FACE,
        MONEY_METRICS, RawGlyph, TierMetrics, canonical_charset, pack_atlas,
    };
    use crate::quad::{ATLAS_HEIGHT, ATLAS_WIDTH};

    const GDI_ERROR: u32 = u32::MAX;

    fn identity_mat2() -> MAT2 {
        MAT2 {
            eM11: FIXED { fract: 0, value: 1 },
            eM12: FIXED { fract: 0, value: 0 },
            eM21: FIXED { fract: 0, value: 0 },
            eM22: FIXED { fract: 0, value: 1 },
        }
    }

    /// A GDI face: name, weight and italic.
    #[derive(Clone, Copy)]
    struct Face {
        name: &'static str,
        weight: u32,
        italic: bool,
    }

    /// Which faces each tier bakes.
    struct Faces {
        /// Small and Large tiers.
        body: Face,
        /// Display tier (titles, big numbers).
        display: Face,
        /// Display-tier Arabic when `display` has no Arabic.
        display_arabic: Option<Face>,
        /// Fonts registered from memory: each face must be the one GDI picks (it quietly
        /// substitutes Arial otherwise), and the line metrics follow Segoe UI's proportions so
        /// every layout keeps its spacing (Cairo's own are much taller, for Arabic marks).
        brand: bool,
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// Creates `face` at `px_h` px and selects it; `None` when GDI picked another face (brand only).
    unsafe fn select_face(
        hdc: windows::Win32::Graphics::Gdi::HDC,
        face: Face,
        px_h: i32,
        must_match: bool,
    ) -> Option<(HFONT, HGDIOBJ)> {
        let name = wide(face.name);
        // SAFETY: plain GDI calls on a live DC; the font is deleted by the caller.
        unsafe {
            let hfont: HFONT = CreateFontW(
                -px_h,
                0,
                0,
                0,
                face.weight as i32,
                u32::from(face.italic),
                0,
                0,
                FONT_CHARSET(0),
                FONT_OUTPUT_PRECISION(0),
                FONT_CLIP_PRECISION(0),
                FONT_QUALITY(ANTIALIASED_QUALITY.0),
                0,
                PCWSTR(name.as_ptr()),
            );
            if hfont.is_invalid() {
                return None;
            }
            let prev = SelectObject(hdc, HGDIOBJ(hfont.0));
            if must_match {
                let mut got = [0u16; 64];
                GetTextFaceW(hdc, Some(&mut got));
                let n = got.iter().position(|&c| c == 0).unwrap_or(got.len());
                if !String::from_utf16_lossy(&got[..n]).eq_ignore_ascii_case(face.name) {
                    SelectObject(hdc, prev);
                    let _ = DeleteObject(HGDIOBJ(hfont.0));
                    return None;
                }
            }
            Some((hfont, prev))
        }
    }

    /// The fonts the mod ships (SIL OFL 1.1; see `assets/fonts/`).
    static BRAND_FONTS: [&[u8]; 3] = [
        include_bytes!("../assets/fonts/VLCairoBold.ttf"),
        include_bytes!("../assets/fonts/VLCairoExtraBold.ttf"),
        include_bytes!("../assets/fonts/Exo2-BlackItalic.ttf"),
    ];

    /// Bakes the design's faces (0.24.0): Cairo Bold for text in both languages, Exo 2 Black
    /// Italic for Latin titles and big numbers, Cairo ExtraBold for Arabic titles. `None` when
    /// a font cannot be registered or is not the one GDI picks (then Segoe UI is baked).
    pub fn bake_brand() -> Option<FontAtlas> {
        let mut handles = Vec::new();
        for bytes in BRAND_FONTS {
            let mut count = 0u32;
            // SAFETY: GDI copies the font data; the handle is released below.
            let h = unsafe { AddFontMemResourceEx(bytes.as_ptr().cast(), bytes.len() as u32, None, &mut count) };
            if h.is_invalid() || count == 0 {
                for h in handles {
                    // SAFETY: handles from AddFontMemResourceEx above.
                    let _ = unsafe { RemoveFontMemResourceEx(h) };
                }
                return None;
            }
            handles.push(h);
        }
        let atlas = bake_faces(&Faces {
            body: Face { name: "VL Cairo", weight: FW_BOLD.0, italic: false },
            display: Face { name: "Exo 2 Black", weight: FW_NORMAL.0, italic: true },
            display_arabic: Some(Face { name: "VL Cairo ExtraBold", weight: FW_NORMAL.0, italic: false }),
            brand: true,
        });
        for h in handles {
            // SAFETY: handles from AddFontMemResourceEx above; the glyphs are copied out already.
            let _ = unsafe { RemoveFontMemResourceEx(h) };
        }
        atlas
    }

    pub fn bake_font_family(face_name: &'static str) -> Option<FontAtlas> {
        bake_faces(&Faces {
            body: Face { name: face_name, weight: FW_NORMAL.0, italic: false },
            display: Face { name: face_name, weight: FW_SEMIBOLD.0, italic: false },
            display_arabic: None,
            brand: false,
        })
    }

    fn bake_faces(faces: &Faces) -> Option<FontAtlas> {
        let money_chars: Vec<char> = MONEY_CHARS.chars().collect();
        let chars = canonical_charset();
        let char_set: HashSet<char> = chars.iter().copied().collect();

        // SAFETY: self-contained Win32 GDI calls with guaranteed cleanup of HDC/HFONT.
        unsafe {
            let hdc = CreateCompatibleDC(None);
            if hdc.is_invalid() {
                return None;
            }

            let mut raw_glyphs = Vec::with_capacity(chars.len() * 2);
            let mut tier_metrics = [
                TierMetrics {
                    nominal_px: FONT_SIZE_SMALL_PX,
                    ascent: 11.0,
                    descent: 3.0,
                    line_height: 16.0,
                },
                TierMetrics {
                    nominal_px: FONT_SIZE_LARGE_PX,
                    ascent: 14.0,
                    descent: 4.0,
                    line_height: 21.0,
                },
                TierMetrics {
                    nominal_px: FONT_SIZE_DISPLAY_PX,
                    ascent: 23.0,
                    descent: 7.0,
                    line_height: 35.0,
                },
                MONEY_METRICS,
            ];
            let mut kerning = [HashMap::new(), HashMap::new(), HashMap::new(), HashMap::new()];
            let mat = identity_mat2();

            for tier in [FontTier::Small, FontTier::Large, FontTier::Display, FontTier::Money] {
                let money = tier == FontTier::Money;
                let tier_chars = if money { &money_chars } else { &chars };
                // The money face is SemiBold by name.
                let face = match tier {
                    FontTier::Money => Face { name: MONEY_FACE, weight: FW_NORMAL.0, italic: false },
                    FontTier::Display => faces.display,
                    _ => faces.body,
                };
                let px_h = tier.nominal_px().round() as i32;
                // GDI quietly substitutes a missing face (Arial): a missing money face is skipped
                // (the display tier draws the money); a missing brand face fails the whole bake.
                let Some((hfont, prev)) = select_face(hdc, face, px_h, money || faces.brand) else {
                    if money {
                        continue;
                    }
                    let _ = DeleteDC(hdc);
                    return None;
                };
                let arabic_font = match (tier, faces.display_arabic) {
                    (FontTier::Display, Some(f)) => match select_face(hdc, f, px_h, faces.brand) {
                        Some((h, _)) => {
                            SelectObject(hdc, HGDIOBJ(hfont.0));
                            Some(h)
                        }
                        None => {
                            SelectObject(hdc, prev);
                            let _ = DeleteObject(HGDIOBJ(hfont.0));
                            let _ = DeleteDC(hdc);
                            return None;
                        }
                    },
                    _ => None,
                };

                let mut tm = TEXTMETRICW::default();
                if faces.brand && !money {
                    // Segoe UI's proportions (ascent 2210, descent 514 per 2048 em).
                    let em = tier.nominal_px();
                    let (ascent, descent) = ((em * 2210.0 / 2048.0).round(), (em * 514.0 / 2048.0).round());
                    tier_metrics[tier.index()] = TierMetrics { nominal_px: em, ascent, descent, line_height: ascent + descent };
                } else if GetTextMetricsW(hdc, &mut tm).as_bool() {
                    tier_metrics[tier.index()] = TierMetrics {
                        nominal_px: tier.nominal_px(),
                        ascent: tm.tmAscent as f32,
                        descent: tm.tmDescent as f32,
                        line_height: (tm.tmHeight + tm.tmExternalLeading) as f32,
                    };
                }
                let ascent = tier_metrics[tier.index()].ascent;

                // Kerning pairs for baked characters.
                let kp_count = GetKerningPairsW(hdc, None);
                if kp_count > 0 {
                    let mut pairs = vec![KERNINGPAIR::default(); kp_count as usize];
                    let got = GetKerningPairsW(hdc, Some(&mut pairs));
                    for kp in pairs.iter().take(got as usize) {
                        if kp.iKernAmount != 0
                            && let (Some(l), Some(r)) = (
                                char::from_u32(u32::from(kp.wFirst)),
                                char::from_u32(u32::from(kp.wSecond)),
                            )
                            && char_set.contains(&l)
                            && char_set.contains(&r)
                        {
                            kerning[tier.index()].insert((l, r), kp.iKernAmount as f32);
                        }
                    }
                }

                // Arabic (0.24.0): every joined form, after Latin; the big tiers last of all, so a
                // full atlas drops them first and they draw from the small tier scaled up.
                let arabic = if money { Vec::new() } else { crate::arabic::atlas_chars() };
                for &ch in tier_chars.iter().chain(arabic.iter()) {
                    let prio = match tier {
                        _ if crate::arabic::is_rtl(ch) || ('\u{0660}'..='\u{0669}').contains(&ch) => {
                            if tier == FontTier::Small { 1 } else { 4 }
                        }
                        FontTier::Small => 0,
                        // Last, so it never pushes out a Segoe UI glyph.
                        FontTier::Money => 3,
                        FontTier::Large | FontTier::Display => {
                            let base = u8::from(tier == FontTier::Display);
                            if ch.is_ascii() || "·—‹›…•".contains(ch) {
                                base
                            } else {
                                base + 1
                            }
                        }
                    };

                    // Display-tier Arabic comes from its own face when the display face has none.
                    let alt = arabic_font.filter(|_| crate::arabic::is_rtl(ch) || ('\u{0660}'..='\u{0669}').contains(&ch));
                    if let Some(h) = alt {
                        SelectObject(hdc, HGDIOBJ(h.0));
                    }
                    let glyph = bake_glyph(hdc, tier, ch, prio, ascent, &mat);
                    if alt.is_some() {
                        SelectObject(hdc, HGDIOBJ(hfont.0));
                    }
                    raw_glyphs.extend(glyph);
                }

                SelectObject(hdc, prev);
                let _ = DeleteObject(HGDIOBJ(hfont.0));
                if let Some(h) = arabic_font {
                    let _ = DeleteObject(HGDIOBJ(h.0));
                }
            }

            let _ = DeleteDC(hdc);

            Some(pack_atlas(
                ATLAS_WIDTH,
                ATLAS_HEIGHT,
                tier_metrics,
                raw_glyphs,
                kerning,
            ))
        }
    }

    /// Rasterizes `ch` in the font selected into `hdc` (`None` if GDI fails).
    unsafe fn bake_glyph(
        hdc: windows::Win32::Graphics::Gdi::HDC,
        tier: FontTier,
        ch: char,
        prio: u8,
        ascent: f32,
        mat: &MAT2,
    ) -> Option<RawGlyph> {
        // SAFETY: GDI glyph queries on a live DC with a selected font.
        unsafe {
                    let mut gm = GLYPHMETRICS::default();
                    let bytes_needed =
                        GetGlyphOutlineW(hdc, ch as u32, GGO_GRAY8_BITMAP, &mut gm, 0, None, mat);
                    if bytes_needed == GDI_ERROR {
                        // Fallback metrics query (e.g., space or non-outline glyph).
                        let m_res =
                            GetGlyphOutlineW(hdc, ch as u32, GGO_METRICS, &mut gm, 0, None, mat);
                        let adv = if m_res != GDI_ERROR {
                            f32::from(gm.gmCellIncX)
                        } else {
                            (tier.nominal_px() * 0.35).round()
                        };
                        return Some(RawGlyph {
                            tier,
                            ch,
                            priority: prio,
                            width: 0,
                            height: 0,
                            bearing_x: 0.0,
                            offset_y: 0.0,
                            advance: adv,
                            bitmap: Vec::new(),
                        });
                    }

                    if bytes_needed == 0 || gm.gmBlackBoxX == 0 || gm.gmBlackBoxY == 0 {
                        return Some(RawGlyph {
                            tier,
                            ch,
                            priority: prio,
                            width: 0,
                            height: 0,
                            bearing_x: 0.0,
                            offset_y: 0.0,
                            advance: f32::from(gm.gmCellIncX),
                            bitmap: Vec::new(),
                        });
                    }

                    let mut buf = vec![0u8; bytes_needed as usize];
                    let res = GetGlyphOutlineW(
                        hdc,
                        ch as u32,
                        GGO_GRAY8_BITMAP,
                        &mut gm,
                        bytes_needed,
                        Some(buf.as_mut_ptr().cast()),
                        mat,
                    );
                    if res == GDI_ERROR {
                        return None;
                    }

                    let bw = gm.gmBlackBoxX as usize;
                    let bh = gm.gmBlackBoxY as usize;
                    let pitch = (bw + 3) & !3;
                    let mut packed = vec![0u8; bw * bh];
                    for y in 0..bh {
                        for x in 0..bw {
                            let level = buf.get(y * pitch + x).copied().unwrap_or(0).min(64);
                            packed[y * bw + x] = ((u16::from(level) * 255 + 32) / 64) as u8;
                        }
                    }

                    Some(RawGlyph {
                        tier,
                        ch,
                        priority: prio,
                        width: bw as u16,
                        height: bh as u16,
                        bearing_x: gm.gmptGlyphOrigin.x as f32,
                        offset_y: ascent - gm.gmptGlyphOrigin.y as f32,
                        advance: f32::from(gm.gmCellIncX),
                        bitmap: packed,
                    })
        }
    }
}
