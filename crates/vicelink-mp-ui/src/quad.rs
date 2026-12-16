// SPDX-License-Identifier: GPL-3.0-or-later
//! GPU-ready quad instance and color primitives shared between layout and D3D12 rendering.

/// Atlas dimensions: `512 × 512` `DXGI_FORMAT_R8_UNORM` = 256 KiB VRAM (0.24.0: + every Arabic form in all three tiers).
pub const ATLAS_WIDTH: u32 = 512;
pub const ATLAS_HEIGHT: u32 = 512;
pub const ATLAS_BYTE_SIZE: usize = (ATLAS_WIDTH as usize) * (ATLAS_HEIGHT as usize);

/// Maximum quads per draw call (`2048 × 32 B = 64 KiB` per ring slot; 4 slots = 256 KiB total).
pub const MAX_QUADS: usize = 2048;

/// Number of frame-in-flight slots in the persistently mapped instance upload ring.
pub const INSTANCE_RING_SLOTS: usize = 4;

/// Total size in bytes of the persistently mapped instance upload ring (`256 KiB`).
pub const INSTANCE_RING_BYTES: usize =
    INSTANCE_RING_SLOTS * MAX_QUADS * core::mem::size_of::<QuadInstance>();

/// Flag bit 0: quad is a glyph that gets a subtle 1 px dark drop-shadow in the pixel shader.
pub const FLAG_TEXT_SHADOW: u32 = 1 << 0;

/// Flag bit 1: quad samples the RGBA icon texture (t2) tinted by its color.
pub const FLAG_ICON: u32 = 1 << 1;

/// Flag bit 2: plain rect with rounded corners; the radius in px is in bits 8..15 (0.14.0).
pub const FLAG_ROUNDED: u32 = 1 << 2;

/// Flag bit 3: rounded outline only; `uv_min[0] / 16` is the line width in px.
/// Shape quads (bits 3..5) carry parameters in the uv fields and never sample the font atlas.
pub const FLAG_OUTLINE: u32 = 1 << 3;

/// Flag bit 4: soft shadow of a rounded rect inset by `uv_min[1] / 16` px (the blur) on each side.
pub const FLAG_SOFT: u32 = 1 << 4;

/// Flag bit 5: vertical gradient from `rgba` (top) to the color packed in `uv_max` (bottom).
pub const FLAG_GRADIENT: u32 = 1 << 5;

/// Flag bit 6 (0.24.0, with [`FLAG_GRADIENT`]): the gradient runs left to right instead.
pub const FLAG_GRADIENT_H: u32 = 1 << 6;
/// Flag bit 7 (0.24.0): the design system's forward slant: the top leans right by
/// `tan(12°)` of the height (badges, bars). Never on Arabic text.
pub const FLAG_SKEW: u32 = 1 << 7;
/// `tan(12°)`.
pub const SKEW_TAN: f32 = 0.212_556_56;
/// Any shape flag (the uv fields hold parameters, not atlas coordinates).
pub const SHAPE_FLAGS: u32 = FLAG_OUTLINE | FLAG_SOFT | FLAG_GRADIENT;

/// Straight (non-premultiplied) 8-bit sRGB RGBA color.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba {
    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    /// Packs as `R | (G << 8) | (B << 16) | (A << 24)` matching the HLSL unpacker.
    #[inline]
    pub const fn to_u32(self) -> u32 {
        (self.r as u32)
            | ((self.g as u32) << 8)
            | ((self.b as u32) << 16)
            | ((self.a as u32) << 24)
    }

    #[inline]
    pub const fn from_u32(v: u32) -> Self {
        Self {
            r: (v & 0xFF) as u8,
            g: ((v >> 8) & 0xFF) as u8,
            b: ((v >> 16) & 0xFF) as u8,
            a: ((v >> 24) & 0xFF) as u8,
        }
    }
}

/// 32-byte per-instance GPU payload read by `StructuredBuffer<QuadInstance>` in `VSMain`.
///
/// Layout matches HLSL Shader Model 5.0:
/// - `pos_px`: top-left screen pixel coordinate
/// - `size_px`: quad width and height in pixels
/// - `uv_min`: normalized `[u0, v0]` in `0..=65535` (low/high 16 bits of a HLSL `uint`)
/// - `uv_max`: normalized `[u1, v1]` in `0..=65535` (low/high 16 bits of a HLSL `uint`)
/// - `rgba`: packed `R | (G << 8) | (B << 16) | (A << 24)`
/// - `flags`: bit 0 (`FLAG_TEXT_SHADOW`) enables the single-tap 1 px drop-shadow
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct QuadInstance {
    pub pos_px: [f32; 2],
    pub size_px: [f32; 2],
    pub uv_min: [u16; 2],
    pub uv_max: [u16; 2],
    pub rgba: u32,
    pub flags: u32,
}

const _: () = assert!(core::mem::size_of::<QuadInstance>() == 32);
const _: () = assert!(INSTANCE_RING_BYTES == 262_144);

impl QuadInstance {
    #[inline]
    pub fn rect(x: f32, y: f32, w: f32, h: f32, white_uv: [u16; 2], color: Rgba) -> Self {
        Self {
            pos_px: [x, y],
            size_px: [w, h],
            uv_min: white_uv,
            uv_max: white_uv,
            rgba: color.to_u32(),
            flags: 0,
        }
    }

    /// A rect with corners rounded by `radius` px (clamped to half the short side, max 255).
    #[inline]
    pub fn rounded_rect(x: f32, y: f32, w: f32, h: f32, radius: f32, white_uv: [u16; 2], color: Rgba) -> Self {
        let r = radius.min(w.min(h) * 0.5).clamp(0.0, 255.0).round() as u32;
        Self { flags: FLAG_ROUNDED | (r << 8), ..Self::rect(x, y, w, h, white_uv, color) }
    }

    /// A shape quad: rounded rect of `radius` with `extra` shape flags; `line` (outline width) and
    /// `blur` (soft shadow) in px, `bottom` the gradient's bottom color.
    #[allow(clippy::too_many_arguments)]
    pub fn shape(x: f32, y: f32, w: f32, h: f32, radius: f32, extra: u32, line: f32, blur: f32, top: Rgba, bottom: Rgba) -> Self {
        let r = radius.min(w.min(h) * 0.5).clamp(0.0, 255.0).round() as u32;
        let p = |v: f32| (v * 16.0).clamp(0.0, 65535.0).round() as u16;
        let b = bottom.to_u32();
        Self {
            pos_px: [x, y],
            size_px: [w, h],
            uv_min: [p(line), p(blur)],
            uv_max: [(b & 0xFFFF) as u16, (b >> 16) as u16],
            rgba: top.to_u32(),
            flags: FLAG_ROUNDED | (extra & (SHAPE_FLAGS | FLAG_GRADIENT_H | FLAG_SKEW)) | (r << 8),
        }
    }

    #[inline]
    pub fn glyph(
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        uv_min: [u16; 2],
        uv_max: [u16; 2],
        color: Rgba,
        shadow: bool,
    ) -> Self {
        Self {
            pos_px: [x, y],
            size_px: [w, h],
            uv_min,
            uv_max,
            rgba: color.to_u32(),
            flags: if shadow { FLAG_TEXT_SHADOW } else { 0 },
        }
    }

    #[inline]
    pub fn is_shadowed_text(&self) -> bool {
        (self.flags & FLAG_TEXT_SHADOW) != 0
    }
}

/// Converts a normalized `[0.0, 1.0]` UV coordinate to `0..=65535`.
#[inline]
pub fn pack_uv_norm(v: f32) -> u16 {
    (v.clamp(0.0, 1.0) * 65535.0).round() as u16
}
