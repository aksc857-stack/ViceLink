// SPDX-License-Identifier: GPL-3.0-or-later
//! Minimal D3D12 instanced overlay renderer:
//! - One `512 × 512` `DXGI_FORMAT_R8_UNORM` glyph atlas (256 KiB) uploaded ONCE at init.
//! - One persistently mapped `256 KiB` instance upload ring (`4 × 2048 × 32 B`).
//! - One PSO (per swapchain RTV format) and ONE `DrawInstanced(4, N, 0, 0)` per frame.
//! - Zero work when nothing is shown (atomic `quad_count` / `wants_draw` check).
//! - Full SDR UNORM, SDR sRGB, scRGB FP16 HDR, and HDR10 PQ format handling.

/// Swapchain color-space encoding selected from the backbuffer `DXGI_FORMAT`.
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SwapchainColorMode {
    /// Standard sRGB-encoded `R8G8B8A8_UNORM` / `B8G8R8A8_UNORM` (passthrough).
    SdrUnorm = 0,
    /// Hardware-sRGB `*_UNORM_SRGB` target (linearize sRGB in pixel shader).
    SdrSrgb = 1,
    /// `R16G16B16A16_FLOAT` scRGB HDR (`1.0 = 80 nits`; scales linear RGB by `sdr_white_scale`).
    ScRgbHdr = 2,
    /// `R10G10B10A2_UNORM` HDR10 (Rec.709 -> Rec.2020 + ST.2084 PQ OETF).
    Hdr10Pq = 3,
}

/// Default scRGB/HDR10 SDR-white multiplier (`2.5 × 80 nits = 200 nits`, S2 §3.2).
pub const DEFAULT_SDR_WHITE_SCALE: f32 = 2.5;

/// Default subtle drop-shadow opacity relative to text alpha (`~140 / 220`).
pub const DEFAULT_SHADOW_ALPHA: f32 = 0.65;

// Raw DXGI_FORMAT numeric values (platform-independent so format logic is unit-tested anywhere).
pub const DXGI_FMT_R16G16B16A16_TYPELESS: u32 = 9;
pub const DXGI_FMT_R16G16B16A16_FLOAT: u32 = 10;
pub const DXGI_FMT_R10G10B10A2_TYPELESS: u32 = 23;
pub const DXGI_FMT_R10G10B10A2_UNORM: u32 = 24;
pub const DXGI_FMT_R8G8B8A8_TYPELESS: u32 = 27;
pub const DXGI_FMT_R8G8B8A8_UNORM: u32 = 28;
pub const DXGI_FMT_R8G8B8A8_UNORM_SRGB: u32 = 29;
pub const DXGI_FMT_B8G8R8A8_UNORM: u32 = 87;
pub const DXGI_FMT_B8G8R8A8_TYPELESS: u32 = 90;
pub const DXGI_FMT_B8G8R8A8_UNORM_SRGB: u32 = 91;

/// Normalizes typeless swapchain backbuffer formats to concrete RTV/PSO-compatible formats.
#[inline]
pub const fn normalize_dxgi_format_raw(raw_fmt: u32) -> u32 {
    match raw_fmt {
        DXGI_FMT_R8G8B8A8_TYPELESS => DXGI_FMT_R8G8B8A8_UNORM,
        DXGI_FMT_B8G8R8A8_TYPELESS => DXGI_FMT_B8G8R8A8_UNORM,
        DXGI_FMT_R10G10B10A2_TYPELESS => DXGI_FMT_R10G10B10A2_UNORM,
        DXGI_FMT_R16G16B16A16_TYPELESS => DXGI_FMT_R16G16B16A16_FLOAT,
        other => other,
    }
}

/// Classifies a swapchain `DXGI_FORMAT` into its shader output encoding mode.
#[inline]
pub const fn classify_dxgi_format_raw(raw_fmt: u32) -> SwapchainColorMode {
    match normalize_dxgi_format_raw(raw_fmt) {
        DXGI_FMT_R8G8B8A8_UNORM_SRGB | DXGI_FMT_B8G8R8A8_UNORM_SRGB => SwapchainColorMode::SdrSrgb,
        DXGI_FMT_R16G16B16A16_FLOAT => SwapchainColorMode::ScRgbHdr,
        DXGI_FMT_R10G10B10A2_UNORM => SwapchainColorMode::Hdr10Pq,
        _ => SwapchainColorMode::SdrUnorm,
    }
}

/// Root-constant payload (8 × 32-bit values) passed via `SetGraphicsRoot32BitConstants`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OverlayRootConstants {
    pub inv_viewport: [f32; 2],
    pub inv_atlas_size: [f32; 2],
    pub sdr_white_scale: f32,
    pub color_mode: u32,
    pub shadow_alpha: f32,
    pub _pad: f32,
}

const _: () = assert!(core::mem::size_of::<OverlayRootConstants>() == 32);

/// HLSL Shader Model 5.0 source for the single instanced quad pass (`DrawInstanced(4, N, 0, 0)`).
pub const OVERLAY_SHADER_HLSL: &str = r#"
cbuffer OverlayParams : register(b0) {
    float2 gInvViewport;
    float2 gInvAtlasSize;
    float  gSdrWhiteScale;
    uint   gColorMode;
    float  gShadowAlpha;
    float  gPad;
};

struct QuadInstance {
    float2 pos_px;
    float2 size_px;
    uint   uv_min;
    uint   uv_max;
    uint   rgba;
    uint   flags;
};

Texture2D<float> gAtlas : register(t0);
StructuredBuffer<QuadInstance> gQuads : register(t1);
Texture2D<float4> gIcons : register(t2);
SamplerState gSamp : register(s0);

struct VSOut {
    float4 pos    : SV_Position;
    float2 uv     : TEXCOORD0;
    float4 uvRect : TEXCOORD1;
    float4 color  : COLOR0;
    nointerpolation uint flags : TEXCOORD2;
    float2 local  : TEXCOORD3;
    nointerpolation float2 half_size : TEXCOORD4;
    nointerpolation uint2 raw : TEXCOORD5;
};

float2 unpack_uv(uint packed) {
    return float2(float(packed & 0xFFFFu), float(packed >> 16u)) * (1.0 / 65535.0);
}

float4 unpack_rgba(uint packed) {
    return float4(
        float(packed & 0xFFu),
        float((packed >> 8u) & 0xFFu),
        float((packed >> 16u) & 0xFFu),
        float((packed >> 24u) & 0xFFu)
    ) * (1.0 / 255.0);
}

VSOut VSMain(uint vid : SV_VertexID, uint iid : SV_InstanceID) {
    QuadInstance q = gQuads[iid];
    float2 corner = float2(float(vid & 1u), float(vid >> 1u));
    float2 px = q.pos_px + q.size_px * corner;
    // Forward slant (flag 128): the top leans right, the middle stays where it was.
    if ((q.flags & 128u) != 0u) px.x += (0.5 - corner.y) * q.size_px.y * 0.21255656;
    float2 ndc = float2(px.x * gInvViewport.x * 2.0 - 1.0,
                        1.0 - px.y * gInvViewport.y * 2.0);
    float2 uv0 = unpack_uv(q.uv_min);
    float2 uv1 = unpack_uv(q.uv_max);

    VSOut o;
    o.pos = float4(ndc, 0.0, 1.0);
    o.uv = lerp(uv0, uv1, corner);
    o.uvRect = float4(uv0, uv1);
    o.color = unpack_rgba(q.rgba);
    o.flags = q.flags;
    o.local = q.size_px * corner;
    o.half_size = q.size_px * 0.5;
    o.raw = uint2(q.uv_min, q.uv_max);
    return o;
}

float3 srgb_to_linear(float3 c) {
    float3 lo = c / 12.92;
    float3 hi = pow(max((c + 0.055) / 1.055, 0.0), 2.4);
    return lerp(hi, lo, step(c, 0.04045));
}

float3 rec709_to_rec2020(float3 c) {
    return float3(
        dot(c, float3(0.6274040, 0.3292820, 0.0433136)),
        dot(c, float3(0.0690970, 0.9195400, 0.0113612)),
        dot(c, float3(0.0163916, 0.0880132, 0.8955950))
    );
}

float3 linear_to_pq(float3 l) {
    const float m1 = 0.1593017578125;
    const float m2 = 78.84375;
    const float c1 = 0.8359375;
    const float c2 = 18.8515625;
    const float c3 = 18.6875;
    float3 p = pow(max(l, 0.0), m1);
    return pow((c1 + c2 * p) / (1.0 + c3 * p), m2);
}

float3 encode_output_rgb(float3 srgb) {
    if (gColorMode == 0u) {
        return srgb;
    }
    float3 lin = srgb_to_linear(srgb);
    if (gColorMode == 1u) {
        return lin;
    }
    if (gColorMode == 2u) {
        return lin * gSdrWhiteScale;
    }
    float3 rec2020 = saturate(rec709_to_rec2020(lin));
    float nits_norm = (gSdrWhiteScale * 80.0) / 10000.0;
    return linear_to_pq(rec2020 * nits_norm);
}

// Rounded rect signed distance (px, negative inside) for the quad, inset by `inset` px.
float rounded_sd(VSOut i, float inset) {
    float r = float((i.flags >> 8u) & 0xFFu);
    float2 hs = i.half_size - inset;
    float2 q = abs(i.local - i.half_size) - (hs - r);
    return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
}

float4 PSMain(VSOut i) : SV_Target {
    if ((i.flags & 2u) != 0u) {
        float4 t = gIcons.SampleLevel(gSamp, i.uv, 0.0);
        float ia = t.a * i.color.a;
        // Rounded pictures (the menu banner).
        if ((i.flags & 4u) != 0u) ia *= saturate(0.5 - rounded_sd(i, 0.0));
        if (ia <= 0.001) discard;
        return float4(encode_output_rgb(t.rgb * i.color.rgb) * ia, ia);
    }
    if ((i.flags & 1u) != 0u) {
        float3 rgb = encode_output_rgb(i.color.rgb);
        float2 texel = gInvAtlasSize;
        float2 glyph_max = i.uvRect.zw - texel;
        float2 uv_sh = i.uv - texel;
        float fg = (i.uv.x <= glyph_max.x && i.uv.y <= glyph_max.y)
                   ? gAtlas.SampleLevel(gSamp, i.uv, 0.0).r : 0.0;
        float sh = (uv_sh.x >= i.uvRect.x && uv_sh.y >= i.uvRect.y)
                   ? gAtlas.SampleLevel(gSamp, uv_sh, 0.0).r : 0.0;
        float fg_a = fg * i.color.a;
        float sh_a = sh * i.color.a * gShadowAlpha;
        float out_a = fg_a + sh_a * (1.0 - fg_a);
        if (out_a <= 0.001) discard;
        return float4(rgb * fg_a, out_a);
    } else {
        // Shape quads (outline / soft shadow / gradient) keep parameters in the uv fields.
        bool shape = (i.flags & 56u) != 0u;
        float cov = shape ? 1.0 : gAtlas.SampleLevel(gSamp, i.uv, 0.0).r;
        float4 col = i.color;
        if ((i.flags & 32u) != 0u) {
            float k = ((i.flags & 64u) != 0u) ? i.local.x / max(i.half_size.x * 2.0, 1.0) : i.local.y / max(i.half_size.y * 2.0, 1.0);
            col = lerp(i.color, unpack_rgba(i.raw.y), saturate(k));
        }
        if ((i.flags & 4u) != 0u) {
            // Rounded rect: signed distance to the corner arcs, one pixel of anti-aliasing.
            float blur = float(i.raw.x >> 16u) * (1.0 / 16.0);
            float lw = float(i.raw.x & 0xFFFFu) * (1.0 / 16.0);
            float d = rounded_sd(i, ((i.flags & 16u) != 0u) ? blur : 0.0);
            if ((i.flags & 16u) != 0u) {
                cov *= 1.0 - smoothstep(-blur, blur, d);
            } else {
                cov *= saturate(0.5 - d);
                if ((i.flags & 8u) != 0u) cov *= saturate(0.5 + d + lw);
            }
        }
        float out_a = cov * col.a;
        if (out_a <= 0.001) discard;
        return float4(encode_output_rgb(col.rgb) * out_a, out_a);
    }
}
"#;

#[cfg(windows)]
mod d3d12_impl {
    use std::sync::{Arc, Mutex};
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
    use windows::Win32::Graphics::Direct3D::{
        D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP, ID3DBlob,
    };
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_FORMAT, DXGI_FORMAT_R8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC,
    };
    use windows::core::{Interface, PCSTR, s};

    use super::{
        DEFAULT_SDR_WHITE_SCALE, DEFAULT_SHADOW_ALPHA, OVERLAY_SHADER_HLSL, OverlayRootConstants,
        classify_dxgi_format_raw, normalize_dxgi_format_raw,
    };
    use crate::font::FontAtlas;
    use crate::layout::{build_layout, live_pointer, pointer_quads};
    use crate::model::UiState;
    use crate::nameplates::{
        MAX_NAMEPLATE_QUADS, NameplateEntry, RendererWake, active_nameplate_count,
        build_nameplate_quads, record_viewport_size, register_renderer_wake,
        try_read_nameplates_into,
    };
    use crate::quad::{
        INSTANCE_RING_BYTES, INSTANCE_RING_SLOTS, MAX_QUADS, QuadInstance,
    };

    const SLOT_STRIDE_BYTES: usize = MAX_QUADS * core::mem::size_of::<QuadInstance>();
    const RTV_RING_SLOTS: u32 = 8;

    /// Normalizes a typeless swapchain `DXGI_FORMAT` to a concrete RTV/PSO format.
    #[inline]
    pub fn normalize_rtv_format(fmt: DXGI_FORMAT) -> DXGI_FORMAT {
        DXGI_FORMAT(normalize_dxgi_format_raw(fmt.0 as u32) as i32)
    }

    /// Compiles one entry point of [`OVERLAY_SHADER_HLSL`]. Exposed for unit tests.
    pub fn compile_overlay_shader(entry: PCSTR, target: PCSTR) -> windows::core::Result<ID3DBlob> {
        let mut blob: Option<ID3DBlob> = None;
        let mut err: Option<ID3DBlob> = None;
        // SAFETY: valid HLSL UTF-8 slice and NUL-terminated entry/target strings.
        let hr = unsafe {
            D3DCompile(
                OVERLAY_SHADER_HLSL.as_ptr().cast(),
                OVERLAY_SHADER_HLSL.len(),
                None,
                None,
                None,
                entry,
                target,
                0,
                0,
                &mut blob,
                Some(&mut err),
            )
        };
        if let Err(e) = hr {
            return Err(e);
        }
        blob.ok_or_else(windows::core::Error::empty)
    }

    struct CpuOverlayState {
        snapshot: UiState,
        model_gen: u64,
        built_gen: u64,
        built_size: (u32, u32),
        quads: Vec<QuadInstance>,
        cached_np_entries: Vec<NameplateEntry>,
        cached_np_gen: u64,
        sdr_white_scale: f32,
        shadow_alpha: f32,
    }

    struct GpuState {
        device_ptr: usize,
        root_sig: ID3D12RootSignature,
        pso: ID3D12PipelineState,
        pso_format: DXGI_FORMAT,
        vs_blob: ID3DBlob,
        ps_blob: ID3DBlob,
        atlas_tex: ID3D12Resource,
        atlas_staging: Option<ID3D12Resource>,
        atlas_uploaded: bool,
        atlas_staging_retire: u8,
        /// RGBA8 icon atlas (t2): the loaded `icons.rgba`, or 1x1 transparent.
        icon_tex: ID3D12Resource,
        icon_staging: Option<ID3D12Resource>,
        icon_size: (u32, u32),
        /// Where each changing picture ([`SLOT_NEWS`], [`SLOT_LOGOS`]) sits in the icon texture
        /// (reserved at startup), if it does.
        dyn_rect: [Option<[u32; 4]>; SLOTS],
        /// Picture generation copied into this texture (0: none; a new device starts blank).
        dyn_gen: [u32; SLOTS],
        /// Upload buffer of the last picture copy, kept until the GPU is surely done with it.
        dyn_staging: [Option<ID3D12Resource>; SLOTS],
        dyn_retire: [u8; SLOTS],
        srv_heap: ID3D12DescriptorHeap,
        rtv_heap: ID3D12DescriptorHeap,
        rtv_step: u32,
        rtv_cursor: u32,
        /// Keeps the persistently mapped 256 KiB upload ring resource alive for `ring_mapped`/`ring_gpu_va`.
        _ring_buf: ID3D12Resource,
        ring_mapped: *mut u8,
        ring_gpu_va: u64,
        ring_cursor: usize,
        slot_gen: [u64; INSTANCE_RING_SLOTS],
        slot_size: [(u32, u32); INSTANCE_RING_SLOTS],
    }

    // SAFETY: D3D12 COM objects and persistently mapped upload pointer are accessed exclusively
    // under `OverlayRenderer::gpu`'s Mutex.
    unsafe impl Send for GpuState {}

    /// Minimal D3D12 instanced overlay renderer designed for HookHub's shared `Present` hook.
    pub struct OverlayRenderer {
        atlas: FontAtlas,
        quad_count: AtomicU32,
        wake: Arc<RendererWake>,
        cpu: Mutex<CpuOverlayState>,
        gpu: Mutex<Option<GpuState>>,
        /// The picture to show in each slot (generation, raw RGBA of exactly the reserved size).
        dyn_want: [Mutex<Option<(u32, Arc<[u8]>)>>; SLOTS],
        /// Generation last copied into the texture (recorded before the draw that shows it).
        dyn_uploaded: [AtomicU32; SLOTS],
    }

    /// Pictures that change while the game runs, each in a place of the icon texture reserved
    /// at startup: the news picture and the server logo sheet (0.24.0).
    const SLOTS: usize = 3;
    const SLOT_NEWS: usize = 0;
    const SLOT_LOGOS: usize = 1;
    const SLOT_AVATARS: usize = 2;
    const SLOT_KEYS: [u32; SLOTS] = [crate::icons::NEWS_IMAGE_KEY, crate::icons::LOGO_SHEET_KEY, crate::icons::AVATAR_SHEET_KEY];
    const SLOT_SIZES: [(u32, u32); SLOTS] = [
        (crate::icons::NEWS_IMAGE_W, crate::icons::NEWS_IMAGE_H),
        (crate::icons::LOGO_SHEET_W, crate::icons::LOGO_SHEET_H),
        (crate::icons::AVATAR_SHEET_W, crate::icons::AVATAR_SHEET_H),
    ];

    impl Default for OverlayRenderer {
        fn default() -> Self {
            Self::new()
        }
    }

    impl OverlayRenderer {
        /// Creates a renderer using the platform's default 32 KiB glyph atlas
        /// (one-time GDI `Segoe UI` bake on Windows). GPU resources are initialized lazily
        /// on the first visible [`Self::record`] call.
        pub fn new() -> Self {
            Self::with_atlas(FontAtlas::default_for_platform())
        }

        /// Creates a renderer with an explicit [`FontAtlas`] (e.g. [`FontAtlas::builtin`]).
        pub fn with_atlas(atlas: FontAtlas) -> Self {
            let has_np = active_nameplate_count() > 0;
            let wake = Arc::new(RendererWake {
                wants_draw: AtomicBool::new(has_np),
                has_ui_quads: AtomicBool::new(false),
            });
            register_renderer_wake(&wake);
            Self {
                atlas,
                quad_count: AtomicU32::new(0),
                wake,
                cpu: Mutex::new(CpuOverlayState {
                    snapshot: UiState::new(),
                    model_gen: 0,
                    built_gen: 0,
                    built_size: (0, 0),
                    quads: Vec::new(),
                    cached_np_entries: Vec::new(),
                    cached_np_gen: 0,
                    sdr_white_scale: DEFAULT_SDR_WHITE_SCALE,
                    shadow_alpha: DEFAULT_SHADOW_ALPHA,
                }),
                gpu: Mutex::new(None),
                dyn_want: [Mutex::new(None), Mutex::new(None), Mutex::new(None)],
                dyn_uploaded: [AtomicU32::new(0), AtomicU32::new(0), AtomicU32::new(0)],
            }
        }

        /// Hands over the news picture (raw RGBA, exactly
        /// [`crate::icons::NEWS_IMAGE_W`] x [`crate::icons::NEWS_IMAGE_H`]): the next drawn frame
        /// copies it into the slot reserved with `IconAtlas::with_news_image`. `false` (nothing
        /// changes) for any other size or generation 0.
        pub fn set_news_image(&self, generation: u32, rgba: Vec<u8>) -> bool {
            self.set_slot(SLOT_NEWS, generation, rgba)
        }

        /// Generation of the news picture last copied to the GPU (0: none yet). Draw it only once
        /// this matches what was handed over, else the slot is still blank.
        pub fn news_image_uploaded(&self) -> u32 {
            self.dyn_uploaded[SLOT_NEWS].load(Ordering::Acquire)
        }

        /// Hands over the whole server logo sheet (raw RGBA, exactly
        /// [`crate::icons::LOGO_SHEET_W`] x [`crate::icons::LOGO_SHEET_H`]), as
        /// [`Self::set_news_image`] does for the news picture.
        pub fn set_server_logos(&self, generation: u32, rgba: Vec<u8>) -> bool {
            self.set_slot(SLOT_LOGOS, generation, rgba)
        }

        /// Generation of the logo sheet last copied to the GPU (0: none yet).
        pub fn server_logos_uploaded(&self) -> u32 {
            self.dyn_uploaded[SLOT_LOGOS].load(Ordering::Acquire)
        }

        /// Hands over the whole players' picture sheet (raw RGBA, exactly
        /// [`crate::icons::AVATAR_SHEET_W`] x [`crate::icons::AVATAR_SHEET_H`]).
        pub fn set_avatars(&self, generation: u32, rgba: Vec<u8>) -> bool {
            self.set_slot(SLOT_AVATARS, generation, rgba)
        }

        /// Generation of the picture sheet last copied to the GPU (0: none yet).
        pub fn avatars_uploaded(&self) -> u32 {
            self.dyn_uploaded[SLOT_AVATARS].load(Ordering::Acquire)
        }

        fn set_slot(&self, slot: usize, generation: u32, rgba: Vec<u8>) -> bool {
            let (w, h) = SLOT_SIZES[slot];
            if generation == 0 || rgba.len() != (w * h * 4) as usize {
                return false;
            }
            *self.dyn_want[slot].lock().unwrap_or_else(|e| e.into_inner()) = Some((generation, rgba.into()));
            true
        }

        /// Returns the baked 32 KiB glyph atlas.
        #[inline]
        pub fn atlas(&self) -> &FontAtlas {
            &self.atlas
        }

        /// Lock-free current quad count (`0` when disconnected and menu closed).
        #[inline]
        pub fn quad_count(&self) -> u32 {
            self.quad_count.load(Ordering::Acquire)
        }

        /// Lock-free flag suitable for HookHub's `PresentCallbacks::wants_draw`.
        #[inline]
        pub fn wants_draw_flag(&self) -> &AtomicBool {
            &self.wake.wants_draw
        }

        /// Configures the HDR SDR-white multiplier (default `2.5` ≈ 200 nits).
        pub fn set_sdr_white_scale(&self, scale: f32) {
            let mut cpu = self.cpu.lock().unwrap_or_else(|e| e.into_inner());
            cpu.sdr_white_scale = scale.clamp(0.5, 12.0);
        }

        /// Configures the subtle text drop-shadow opacity multiplier (default `0.65`).
        pub fn set_shadow_alpha(&self, alpha: f32) {
            let mut cpu = self.cpu.lock().unwrap_or_else(|e| e.into_inner());
            cpu.shadow_alpha = alpha.clamp(0.0, 1.0);
        }

        /// Publishes the latest [`UiState`] from the game/input thread.
        ///
        /// Rebuilds the CPU quad list ONLY when `state.generation()` actually changed.
        /// When `!state.is_visible()`, clears `quad_count` and `wants_draw` to zero so
        /// `Present` does strictly zero work (0.000 ms).
        pub fn sync_state(&self, state: &UiState) {
            let mut cpu = self.cpu.lock().unwrap_or_else(|e| e.into_inner());
            let has_np = active_nameplate_count() > 0;
            if !state.is_visible() {
                cpu.model_gen = state.generation();
                cpu.built_gen = state.generation();
                cpu.quads.clear();
                self.quad_count.store(0, Ordering::Release);
                self.wake.has_ui_quads.store(false, Ordering::Release);
                self.wake.wants_draw.store(has_np, Ordering::Release);
                return;
            }
            if cpu.model_gen == state.generation() && !cpu.quads.is_empty() {
                self.wake.has_ui_quads.store(true, Ordering::Release);
                self.wake.wants_draw.store(true, Ordering::Release);
                return;
            }
            cpu.snapshot = state.clone();
            cpu.model_gen = state.generation();
            let (w, h) = if cpu.built_size.0 > 0 && cpu.built_size.1 > 0 {
                cpu.built_size
            } else {
                (1920, 1080)
            };
            let layout = build_layout(&cpu.snapshot, &self.atlas, w, h);
            cpu.quads = layout.quads;
            cpu.built_gen = cpu.model_gen;
            cpu.built_size = (w, h);
            let n = cpu.quads.len().min(MAX_QUADS) as u32;
            self.quad_count.store(n, Ordering::Release);
            self.wake.has_ui_quads.store(n > 0, Ordering::Release);
            self.wake.wants_draw.store(n > 0 || has_np, Ordering::Release);
        }

        /// Call from HookHub's `on_resize` callback so the next visible frame re-layouts cleanly
        /// for the new swapchain resolution.
        pub fn on_resize(&self) {
            let mut cpu = self.cpu.lock().unwrap_or_else(|e| e.into_inner());
            cpu.built_size = (0, 0);
        }

        /// Drops all cached D3D12 GPU resources (call on device loss or DLL unload).
        pub fn reset_gpu(&self) {
            let mut gpu = self.gpu.lock().unwrap_or_else(|e| e.into_inner());
            *gpu = None;
        }

        /// Records the single instanced overlay draw onto `cmd_list` targeting `rtv`
        /// (which must already be in `D3D12_RESOURCE_STATE_RENDER_TARGET`).
        ///
        /// Returns `Ok(true)` if draw commands were recorded, `Ok(false)` on zero-work bypass.
        pub fn record(
            &self,
            cmd_list: &ID3D12GraphicsCommandList,
            rtv: D3D12_CPU_DESCRIPTOR_HANDLE,
            width: u32,
            height: u32,
            format: DXGI_FORMAT,
        ) -> windows::core::Result<bool> {
            // Fast lock-free zero-work check when nothing is shown.
            if !self.wake.wants_draw.load(Ordering::Acquire) || width == 0 || height == 0 {
                return Ok(false);
            }
            record_viewport_size(width, height);

            let (built_gen, built_size, quad_len, sdr_white_scale, shadow_alpha, quads_upload) = {
                let mut cpu = self.cpu.lock().unwrap_or_else(|e| e.into_inner());

                // Non-blocking read of floating player nameplates (reuses last frame if contended).
                if let Some(np_gen) = try_read_nameplates_into(&mut cpu.cached_np_entries) {
                    cpu.cached_np_gen = np_gen;
                }
                let np_quads = if cpu.cached_np_entries.is_empty() {
                    Vec::new()
                } else {
                    build_nameplate_quads(
                        &cpu.cached_np_entries,
                        &self.atlas,
                        width,
                        height,
                        MAX_NAMEPLATE_QUADS,
                    )
                };

                let ui_visible = cpu.snapshot.is_visible();
                if !ui_visible {
                    cpu.quads.clear();
                    self.quad_count.store(0, Ordering::Release);
                    self.wake.has_ui_quads.store(false, Ordering::Release);
                } else if cpu.built_gen != cpu.model_gen || cpu.built_size != (width, height) {
                    let layout = build_layout(&cpu.snapshot, &self.atlas, width, height);
                    cpu.quads = layout.quads;
                    cpu.built_gen = cpu.model_gen;
                    cpu.built_size = (width, height);
                    let n = cpu.quads.len().min(MAX_QUADS) as u32;
                    self.quad_count.store(n, Ordering::Release);
                    self.wake.has_ui_quads.store(n > 0, Ordering::Release);
                }

                let total = (np_quads.len() + cpu.quads.len()).min(MAX_QUADS);
                if total == 0 {
                    if !ui_visible && active_nameplate_count() == 0 {
                        self.wake.wants_draw.store(false, Ordering::Release);
                    }
                    return Ok(false);
                }

                // Draw world nameplates first so corner HUD and MP menu render on top.
                let mut combined = Vec::with_capacity(total);
                combined.extend(np_quads.into_iter().take(total));
                let rem = MAX_QUADS.saturating_sub(combined.len());
                combined.extend(cpu.quads.iter().copied().take(rem));
                // The menu pointer where it is this frame (0.20.0), on top of everything.
                let pointer = if ui_visible && cpu.snapshot.menu.open { live_pointer() } else { None };
                if let Some([px, py]) = pointer {
                    let rem = MAX_QUADS.saturating_sub(combined.len());
                    combined.extend(pointer_quads(&self.atlas, px, py, height).into_iter().take(rem));
                }

                // Mix nameplate generation into the ring-slot key only when nameplates are active
                // so static HUD-only frames preserve their 0-byte upload cache.
                let effective_gen = if cpu.cached_np_gen == 0 {
                    cpu.built_gen
                } else {
                    cpu.built_gen
                        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
                        ^ cpu.cached_np_gen.rotate_left(17)
                        | (1u64 << 63)
                };
                // A moved pointer needs a fresh upload, not the slot cached for the same model.
                let effective_gen = match pointer {
                    Some([px, py]) => {
                        let at = (px.max(0) as u64) << 20 | (py.max(0) as u64 & 0xF_FFFF);
                        (effective_gen ^ at.wrapping_mul(0xD6E8_FEB8_6659_FD93)) | (1u64 << 62)
                    }
                    None => effective_gen,
                };
                (
                    effective_gen,
                    (width, height),
                    combined.len(),
                    cpu.sdr_white_scale,
                    cpu.shadow_alpha,
                    combined,
                )
            };

            let mut device_opt: Option<ID3D12Device> = None;
            // SAFETY: valid D3D12 command list COM call.
            unsafe {
                cmd_list.GetDevice(&mut device_opt)?;
            }
            let device = device_opt.ok_or_else(windows::core::Error::empty)?;
            let dev_ptr = device.as_raw() as usize;
            let rtv_fmt = normalize_rtv_format(format);
            let color_mode = classify_dxgi_format_raw(format.0 as u32) as u32;

            let mut gpu_guard = self.gpu.lock().unwrap_or_else(|e| e.into_inner());
            let recreate = gpu_guard
                .as_ref()
                .is_none_or(|g| g.device_ptr != dev_ptr);
            if recreate {
                *gpu_guard = Some(create_gpu_state(&device, &self.atlas, rtv_fmt)?);
            }
            let gpu = gpu_guard.as_mut().unwrap();

            if gpu.pso_format != rtv_fmt {
                gpu.pso = create_pso(&device, &gpu.root_sig, &gpu.vs_blob, &gpu.ps_blob, rtv_fmt)?;
                gpu.pso_format = rtv_fmt;
            }

            // One-time 32 KiB glyph atlas upload onto the GPU.
            if !gpu.atlas_uploaded {
                if let Some(staging) = gpu.atlas_staging.as_ref() {
                    record_atlas_upload(
                        cmd_list,
                        &gpu.atlas_tex,
                        staging,
                        DXGI_FORMAT_R8_UNORM,
                        self.atlas.width(),
                        self.atlas.height(),
                        1,
                    );
                }
                if let Some(staging) = gpu.icon_staging.as_ref() {
                    let (w, h) = gpu.icon_size;
                    record_atlas_upload(cmd_list, &gpu.icon_tex, staging, DXGI_FORMAT_R8G8B8A8_UNORM, w, h, 4);
                }
                gpu.atlas_uploaded = true;
                gpu.atlas_staging_retire = 8;
            } else if gpu.atlas_staging_retire > 0 {
                gpu.atlas_staging_retire -= 1;
                if gpu.atlas_staging_retire == 0 {
                    gpu.atlas_staging = None;
                    gpu.icon_staging = None;
                }
            }

            // Changing pictures (news, server logos): after the icon texture's first copy above
            // (same list, in order), and only when no earlier copy's upload buffer may still be
            // read by the GPU.
            for slot in 0..SLOTS {
                if gpu.dyn_retire[slot] > 0 {
                    gpu.dyn_retire[slot] -= 1;
                    if gpu.dyn_retire[slot] == 0 {
                        gpu.dyn_staging[slot] = None;
                    }
                } else if let (Some(rect), Some((want_gen, px))) =
                    (gpu.dyn_rect[slot], self.dyn_want[slot].lock().unwrap_or_else(|e| e.into_inner()).clone())
                    && want_gen != gpu.dyn_gen[slot]
                {
                    // SAFETY: staging is a fresh UPLOAD buffer sized for `rect`; the copy is recorded
                    // on this command list before the draw, and the buffer lives 8 more frames.
                    match unsafe { create_upload_buffer(&device, &px, rect[2], rect[3], 4) } {
                        Ok(staging) => {
                            record_region_upload(cmd_list, &gpu.icon_tex, &staging, DXGI_FORMAT_R8G8B8A8_UNORM, rect, 4);
                            gpu.dyn_staging[slot] = Some(staging);
                            gpu.dyn_retire[slot] = 8;
                            gpu.dyn_gen[slot] = want_gen;
                            self.dyn_uploaded[slot].store(want_gen, Ordering::Release);
                        }
                        // Not fatal: the screen keeps its text (no picture); not retried for this
                        // picture, so a failing device is not asked every frame.
                        Err(_) => gpu.dyn_gen[slot] = want_gen,
                    }
                }
            }

            // Select next ring slot; copy instances ONLY if this slot does not yet hold
            // the current generation + resolution.
            let slot = gpu.ring_cursor % INSTANCE_RING_SLOTS;
            gpu.ring_cursor = gpu.ring_cursor.wrapping_add(1);
            let slot_offset = slot * SLOT_STRIDE_BYTES;

            if gpu.slot_gen[slot] != built_gen || gpu.slot_size[slot] != built_size {
                let copy_bytes = quad_len * core::mem::size_of::<QuadInstance>();
                // SAFETY: `ring_mapped` is persistently mapped for `INSTANCE_RING_BYTES` (64 KiB)
                // and `slot_offset + copy_bytes <= INSTANCE_RING_BYTES`.
                unsafe {
                    core::ptr::copy_nonoverlapping(
                        quads_upload.as_ptr().cast::<u8>(),
                        gpu.ring_mapped.add(slot_offset),
                        copy_bytes,
                    );
                }
                gpu.slot_gen[slot] = built_gen;
                gpu.slot_size[slot] = built_size;
            }

            let root_consts = OverlayRootConstants {
                inv_viewport: [1.0 / width as f32, 1.0 / height as f32],
                inv_atlas_size: [
                    1.0 / self.atlas.width() as f32,
                    1.0 / self.atlas.height() as f32,
                ],
                sdr_white_scale,
                color_mode,
                shadow_alpha,
                _pad: 0.0,
            };

            let vp = D3D12_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: width as f32,
                Height: height as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            };
            let sc = RECT {
                left: 0,
                top: 0,
                right: width as i32,
                bottom: height as i32,
            };

            // SAFETY: valid D3D12 state binding and single instanced triangle-strip draw.
            unsafe {
                let srv_gpu = gpu.srv_heap.GetGPUDescriptorHandleForHeapStart();
                let heaps = [Some(gpu.srv_heap.clone())];
                cmd_list.OMSetRenderTargets(1, Some(&rtv), false, None);
                cmd_list.RSSetViewports(&[vp]);
                cmd_list.RSSetScissorRects(&[sc]);
                cmd_list.SetGraphicsRootSignature(&gpu.root_sig);
                cmd_list.SetPipelineState(&gpu.pso);
                cmd_list.SetDescriptorHeaps(&heaps);
                cmd_list.SetGraphicsRoot32BitConstants(
                    0,
                    8,
                    (&root_consts as *const OverlayRootConstants).cast(),
                    0,
                );
                cmd_list.SetGraphicsRootDescriptorTable(1, srv_gpu);
                cmd_list.SetGraphicsRootShaderResourceView(
                    2,
                    gpu.ring_gpu_va + slot_offset as u64,
                );
                cmd_list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
                cmd_list.DrawInstanced(4, quad_len as u32, 0, 0);
            }

            Ok(true)
        }

        /// Convenience helper for HookHub `PresentFrameCtx` callbacks that supply a borrowed
        /// `backbuffer: &ID3D12Resource` rather than a pre-created RTV handle.
        pub fn record_for_backbuffer(
            &self,
            cmd_list: &ID3D12GraphicsCommandList,
            backbuffer: &ID3D12Resource,
            width: u32,
            height: u32,
            format: DXGI_FORMAT,
        ) -> windows::core::Result<bool> {
            if !self.wake.wants_draw.load(Ordering::Acquire) || width == 0 || height == 0 {
                return Ok(false);
            }
            let mut device_opt: Option<ID3D12Device> = None;
            unsafe {
                cmd_list.GetDevice(&mut device_opt)?;
            }
            let device = device_opt.ok_or_else(windows::core::Error::empty)?;
            let dev_ptr = device.as_raw() as usize;
            let rtv_fmt = normalize_rtv_format(format);

            let rtv_handle = {
                let mut gpu_guard = self.gpu.lock().unwrap_or_else(|e| e.into_inner());
                if gpu_guard.as_ref().is_none_or(|g| g.device_ptr != dev_ptr) {
                    *gpu_guard = Some(create_gpu_state(&device, &self.atlas, rtv_fmt)?);
                }
                let gpu = gpu_guard.as_mut().unwrap();
                let rtv_slot = gpu.rtv_cursor % RTV_RING_SLOTS;
                gpu.rtv_cursor = gpu.rtv_cursor.wrapping_add(1);
                let rtv_desc = D3D12_RENDER_TARGET_VIEW_DESC {
                    Format: rtv_fmt,
                    ViewDimension: D3D12_RTV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D12_RENDER_TARGET_VIEW_DESC_0 {
                        Texture2D: D3D12_TEX2D_RTV {
                            MipSlice: 0,
                            PlaneSlice: 0,
                        },
                    },
                };
                unsafe {
                    let base = gpu.rtv_heap.GetCPUDescriptorHandleForHeapStart().ptr;
                    let handle = D3D12_CPU_DESCRIPTOR_HANDLE {
                        ptr: base + (rtv_slot * gpu.rtv_step) as usize,
                    };
                    device.CreateRenderTargetView(backbuffer, Some(&rtv_desc), handle);
                    handle
                }
            };

            self.record(cmd_list, rtv_handle, width, height, format)
        }
    }

    fn create_root_signature(device: &ID3D12Device) -> windows::core::Result<ID3D12RootSignature> {
        // Heap slot 0 = t0 glyph atlas, slot 1 = t2 icon atlas (t1 is the root SRV below).
        let srv_ranges = [
            D3D12_DESCRIPTOR_RANGE {
                RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
                NumDescriptors: 1,
                BaseShaderRegister: 0,
                RegisterSpace: 0,
                OffsetInDescriptorsFromTableStart: 0,
            },
            D3D12_DESCRIPTOR_RANGE {
                RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
                NumDescriptors: 1,
                BaseShaderRegister: 2,
                RegisterSpace: 0,
                OffsetInDescriptorsFromTableStart: 1,
            },
        ];
        let params = [
            // Slot 0: 8 × 32-bit root constants (b0).
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    Constants: D3D12_ROOT_CONSTANTS {
                        ShaderRegister: 0,
                        RegisterSpace: 0,
                        Num32BitValues: 8,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
            // Slot 1: Descriptor table with 1 SRV (t0 = R8_UNORM glyph atlas).
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                        NumDescriptorRanges: srv_ranges.len() as u32,
                        pDescriptorRanges: srv_ranges.as_ptr(),
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            },
            // Slot 2: Root SRV (t1 = StructuredBuffer<QuadInstance> ring slot).
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_SRV,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    Descriptor: D3D12_ROOT_DESCRIPTOR {
                        ShaderRegister: 1,
                        RegisterSpace: 0,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_VERTEX,
            },
        ];
        let sampler = D3D12_STATIC_SAMPLER_DESC {
            Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            MaxLOD: f32::MAX,
            ..Default::default()
        };
        let rs_desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: params.len() as u32,
            pParameters: params.as_ptr(),
            NumStaticSamplers: 1,
            pStaticSamplers: &sampler,
            Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
        };

        unsafe {
            let mut blob: Option<ID3DBlob> = None;
            D3D12SerializeRootSignature(
                &rs_desc,
                D3D_ROOT_SIGNATURE_VERSION_1,
                &mut blob,
                None,
            )?;
            let blob = blob.ok_or_else(windows::core::Error::empty)?;
            let bytes = core::slice::from_raw_parts(
                blob.GetBufferPointer().cast::<u8>(),
                blob.GetBufferSize(),
            );
            device.CreateRootSignature(0, bytes)
        }
    }

    fn create_pso(
        device: &ID3D12Device,
        root_sig: &ID3D12RootSignature,
        vs: &ID3DBlob,
        ps: &ID3DBlob,
        rtv_format: DXGI_FORMAT,
    ) -> windows::core::Result<ID3D12PipelineState> {
        unsafe {
            let mut pso_desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
                pRootSignature: core::mem::ManuallyDrop::new(Some(root_sig.clone())),
                VS: D3D12_SHADER_BYTECODE {
                    pShaderBytecode: vs.GetBufferPointer(),
                    BytecodeLength: vs.GetBufferSize(),
                },
                PS: D3D12_SHADER_BYTECODE {
                    pShaderBytecode: ps.GetBufferPointer(),
                    BytecodeLength: ps.GetBufferSize(),
                },
                SampleMask: u32::MAX,
                RasterizerState: D3D12_RASTERIZER_DESC {
                    FillMode: D3D12_FILL_MODE_SOLID,
                    CullMode: D3D12_CULL_MODE_NONE,
                    ..Default::default()
                },
                PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
                NumRenderTargets: 1,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                ..Default::default()
            };
            pso_desc.RTVFormats[0] = rtv_format;
            pso_desc.BlendState.RenderTarget[0] = D3D12_RENDER_TARGET_BLEND_DESC {
                BlendEnable: true.into(),
                // Premultiplied source-over (exact Porter-Duff for both flat rects and shadowed glyphs).
                SrcBlend: D3D12_BLEND_ONE,
                DestBlend: D3D12_BLEND_INV_SRC_ALPHA,
                BlendOp: D3D12_BLEND_OP_ADD,
                SrcBlendAlpha: D3D12_BLEND_ONE,
                DestBlendAlpha: D3D12_BLEND_INV_SRC_ALPHA,
                BlendOpAlpha: D3D12_BLEND_OP_ADD,
                RenderTargetWriteMask: D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8,
                ..Default::default()
            };
            let res = device.CreateGraphicsPipelineState(&pso_desc);
            core::mem::ManuallyDrop::drop(&mut pso_desc.pRootSignature);
            res
        }
    }

    fn create_gpu_state(
        device: &ID3D12Device,
        atlas: &FontAtlas,
        rtv_format: DXGI_FORMAT,
    ) -> windows::core::Result<GpuState> {
        let vs_blob = compile_overlay_shader(s!("VSMain"), s!("vs_5_0"))?;
        let ps_blob = compile_overlay_shader(s!("PSMain"), s!("ps_5_0"))?;
        let root_sig = create_root_signature(device)?;
        let pso = create_pso(device, &root_sig, &vs_blob, &ps_blob, rtv_format)?;

        let default_heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        };
        let upload_heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_UPLOAD,
            ..Default::default()
        };

        // 1. 32 KiB DEFAULT-heap R8_UNORM glyph atlas.
        let atlas_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(atlas.width()),
            Height: atlas.height(),
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_NONE,
            ..Default::default()
        };

        // Row pitch for 256-wide R8_UNORM is 256 bytes (already D3D12_TEXTURE_DATA_PITCH_ALIGNMENT aligned).
        let atlas_row_pitch = (atlas.width().div_ceil(D3D12_TEXTURE_DATA_PITCH_ALIGNMENT))
            * D3D12_TEXTURE_DATA_PITCH_ALIGNMENT;
        let staging_bytes = u64::from(atlas_row_pitch) * u64::from(atlas.height());

        let staging_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: staging_bytes,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_UNKNOWN,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_NONE,
            ..Default::default()
        };

        // 2. 64 KiB persistently mapped UPLOAD-heap instance ring (4 × 512 × 32 B).
        let ring_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: INSTANCE_RING_BYTES as u64,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_UNKNOWN,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_NONE,
            ..Default::default()
        };

        unsafe {
            let mut atlas_tex: Option<ID3D12Resource> = None;
            device.CreateCommittedResource(
                &default_heap,
                D3D12_HEAP_FLAG_NONE,
                &atlas_desc,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut atlas_tex,
            )?;
            let atlas_tex = atlas_tex.ok_or_else(windows::core::Error::empty)?;

            let mut atlas_staging: Option<ID3D12Resource> = None;
            device.CreateCommittedResource(
                &upload_heap,
                D3D12_HEAP_FLAG_NONE,
                &staging_desc,
                D3D12_RESOURCE_STATE_GENERIC_READ,
                None,
                &mut atlas_staging,
            )?;
            let atlas_staging = atlas_staging.ok_or_else(windows::core::Error::empty)?;

            // Populate staging buffer once with the baked R8_UNORM atlas bytes.
            let zero_range = D3D12_RANGE { Begin: 0, End: 0 };
            let mut stg_ptr: *mut core::ffi::c_void = core::ptr::null_mut();
            atlas_staging.Map(0, Some(&zero_range), Some(&mut stg_ptr))?;
            let src = atlas.pixels();
            let row_w = atlas.width() as usize;
            let pitch = atlas_row_pitch as usize;
            for y in 0..atlas.height() as usize {
                core::ptr::copy_nonoverlapping(
                    src.as_ptr().add(y * row_w),
                    stg_ptr.cast::<u8>().add(y * pitch),
                    row_w,
                );
            }
            atlas_staging.Unmap(0, None);

            // Persistently mapped 64 KiB instance upload ring.
            let mut ring_buf: Option<ID3D12Resource> = None;
            device.CreateCommittedResource(
                &upload_heap,
                D3D12_HEAP_FLAG_NONE,
                &ring_desc,
                D3D12_RESOURCE_STATE_GENERIC_READ,
                None,
                &mut ring_buf,
            )?;
            let ring_buf = ring_buf.ok_or_else(windows::core::Error::empty)?;
            let mut ring_ptr: *mut core::ffi::c_void = core::ptr::null_mut();
            ring_buf.Map(0, Some(&zero_range), Some(&mut ring_ptr))?;
            let ring_gpu_va = ring_buf.GetGPUVirtualAddress();

            // 1-descriptor shader-visible SRV heap for the glyph atlas (t0).
            let srv_heap: ID3D12DescriptorHeap =
                device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: 2,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    ..Default::default()
                })?;
            let srv_desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_R8_UNORM,
                ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2D: D3D12_TEX2D_SRV {
                        MipLevels: 1,
                        ..Default::default()
                    },
                },
            };
            device.CreateShaderResourceView(
                &atlas_tex,
                Some(&srv_desc),
                srv_heap.GetCPUDescriptorHandleForHeapStart(),
            );

            // Icon atlas (t2): `icons.rgba` when loaded, else one transparent texel, so the
            // shader always has a valid texture bound.
            let icons = crate::icons::icon_atlas();
            let dyn_rect = SLOT_KEYS.map(|k| icons.as_deref().and_then(|a| a.rect(k)));
            let (icon_w, icon_h, icon_px): (u32, u32, &[u8]) = match icons.as_deref() {
                Some(a) => (a.width, a.height, &a.rgba),
                None => (1, 1, &[0, 0, 0, 0]),
            };
            let (icon_tex, icon_staging) = create_texture_with_staging(
                device,
                &default_heap,
                &upload_heap,
                DXGI_FORMAT_R8G8B8A8_UNORM,
                icon_w,
                icon_h,
                4,
                icon_px,
            )?;
            let mut icon_cpu = srv_heap.GetCPUDescriptorHandleForHeapStart();
            icon_cpu.ptr += device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
            let icon_srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                ..srv_desc
            };
            device.CreateShaderResourceView(&icon_tex, Some(&icon_srv), icon_cpu);

            // Small non-shader-visible RTV heap for `record_for_backbuffer`.
            let rtv_heap: ID3D12DescriptorHeap =
                device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                    NumDescriptors: RTV_RING_SLOTS,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
                    ..Default::default()
                })?;
            let rtv_step =
                device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV);

            Ok(GpuState {
                device_ptr: device.as_raw() as usize,
                root_sig,
                pso,
                pso_format: rtv_format,
                vs_blob,
                ps_blob,
                atlas_tex,
                atlas_staging: Some(atlas_staging),
                atlas_uploaded: false,
                atlas_staging_retire: 0,
                icon_tex,
                icon_staging: Some(icon_staging),
                icon_size: (icon_w, icon_h),
                dyn_rect,
                dyn_gen: [0; SLOTS],
                dyn_staging: [None, None, None],
                dyn_retire: [0; SLOTS],
                srv_heap,
                rtv_heap,
                rtv_step,
                rtv_cursor: 0,
                _ring_buf: ring_buf,
                ring_mapped: ring_ptr.cast::<u8>(),
                ring_gpu_va,
                ring_cursor: 0,
                slot_gen: [0; INSTANCE_RING_SLOTS],
                slot_size: [(0, 0); INSTANCE_RING_SLOTS],
            })
        }
    }

    /// Row pitch of a `width`-texel row of `bpp`-byte texels, aligned for texture copies.
    fn upload_row_pitch(width: u32, bpp: u32) -> u32 {
        (width * bpp).div_ceil(D3D12_TEXTURE_DATA_PITCH_ALIGNMENT) * D3D12_TEXTURE_DATA_PITCH_ALIGNMENT
    }

    /// DEFAULT-heap 2D texture in COPY_DEST plus a filled UPLOAD staging buffer for it.
    #[allow(clippy::too_many_arguments)]
    unsafe fn create_texture_with_staging(
        device: &ID3D12Device,
        default_heap: &D3D12_HEAP_PROPERTIES,
        upload_heap: &D3D12_HEAP_PROPERTIES,
        format: DXGI_FORMAT,
        width: u32,
        height: u32,
        bpp: u32,
        pixels: &[u8],
    ) -> windows::core::Result<(ID3D12Resource, ID3D12Resource)> {
        let row = (width * bpp) as usize;
        if pixels.len() < row * height as usize {
            return Err(windows::core::Error::empty());
        }
        let pitch = upload_row_pitch(width, bpp);
        let tex_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(width),
            Height: height,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_NONE,
            ..Default::default()
        };
        let buf_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: u64::from(pitch) * u64::from(height),
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_UNKNOWN,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_NONE,
            ..Default::default()
        };
        unsafe {
            let mut tex: Option<ID3D12Resource> = None;
            device.CreateCommittedResource(
                default_heap,
                D3D12_HEAP_FLAG_NONE,
                &tex_desc,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut tex,
            )?;
            let tex = tex.ok_or_else(windows::core::Error::empty)?;
            let mut stg: Option<ID3D12Resource> = None;
            device.CreateCommittedResource(
                upload_heap,
                D3D12_HEAP_FLAG_NONE,
                &buf_desc,
                D3D12_RESOURCE_STATE_GENERIC_READ,
                None,
                &mut stg,
            )?;
            let stg = stg.ok_or_else(windows::core::Error::empty)?;
            let zero_range = D3D12_RANGE { Begin: 0, End: 0 };
            let mut ptr: *mut core::ffi::c_void = core::ptr::null_mut();
            stg.Map(0, Some(&zero_range), Some(&mut ptr))?;
            for y in 0..height as usize {
                core::ptr::copy_nonoverlapping(
                    pixels.as_ptr().add(y * row),
                    ptr.cast::<u8>().add(y * pitch as usize),
                    row,
                );
            }
            stg.Unmap(0, None);
            Ok((tex, stg))
        }
    }

    /// A filled UPLOAD buffer for a `width` x `height` image of `bpp`-byte texels (rows padded to
    /// the copy pitch).
    unsafe fn create_upload_buffer(device: &ID3D12Device, pixels: &[u8], width: u32, height: u32, bpp: u32) -> windows::core::Result<ID3D12Resource> {
        let row = (width * bpp) as usize;
        if pixels.len() != row * height as usize {
            return Err(windows::core::Error::empty());
        }
        let pitch = upload_row_pitch(width, bpp);
        let upload_heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() };
        let buf_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: u64::from(pitch) * u64::from(height),
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_UNKNOWN,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_NONE,
            ..Default::default()
        };
        unsafe {
            let mut stg: Option<ID3D12Resource> = None;
            device.CreateCommittedResource(&upload_heap, D3D12_HEAP_FLAG_NONE, &buf_desc, D3D12_RESOURCE_STATE_GENERIC_READ, None, &mut stg)?;
            let stg = stg.ok_or_else(windows::core::Error::empty)?;
            let zero_range = D3D12_RANGE { Begin: 0, End: 0 };
            let mut ptr: *mut core::ffi::c_void = core::ptr::null_mut();
            stg.Map(0, Some(&zero_range), Some(&mut ptr))?;
            for y in 0..height as usize {
                core::ptr::copy_nonoverlapping(pixels.as_ptr().add(y * row), ptr.cast::<u8>().add(y * pitch as usize), row);
            }
            stg.Unmap(0, None);
            Ok(stg)
        }
    }

    fn transition(tex: &ID3D12Resource, before: D3D12_RESOURCE_STATES, after: D3D12_RESOURCE_STATES) -> D3D12_RESOURCE_BARRIER {
        D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: core::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    pResource: core::mem::ManuallyDrop::new(Some(tex.clone())),
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: before,
                    StateAfter: after,
                }),
            },
        }
    }

    /// Copies `staging` into the `[x, y, w, h]` part of a texture that is already in
    /// PIXEL_SHADER_RESOURCE: to COPY_DEST, CopyTextureRegion, back to PIXEL_SHADER_RESOURCE.
    fn record_region_upload(cmd_list: &ID3D12GraphicsCommandList, tex: &ID3D12Resource, staging: &ID3D12Resource, format: DXGI_FORMAT, rect: [u32; 4], bpp: u32) {
        let [x, y, w, h] = rect;
        let dst_loc = D3D12_TEXTURE_COPY_LOCATION {
            pResource: core::mem::ManuallyDrop::new(Some(tex.clone())),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
        };
        let src_loc = D3D12_TEXTURE_COPY_LOCATION {
            pResource: core::mem::ManuallyDrop::new(Some(staging.clone())),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: 0,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: format, Width: w, Height: h, Depth: 1, RowPitch: upload_row_pitch(w, bpp) },
                },
            },
        };
        let mut before = [transition(tex, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COPY_DEST)];
        let mut after = [transition(tex, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE)];
        unsafe {
            cmd_list.ResourceBarrier(&before);
            cmd_list.CopyTextureRegion(&dst_loc, x, y, 0, &src_loc, None);
            cmd_list.ResourceBarrier(&after);
            let mut dst_loc = dst_loc;
            let mut src_loc = src_loc;
            core::mem::ManuallyDrop::drop(&mut dst_loc.pResource);
            core::mem::ManuallyDrop::drop(&mut src_loc.pResource);
            for b in before.iter_mut().chain(after.iter_mut()) {
                core::mem::ManuallyDrop::drop(&mut (*b.Anonymous.Transition).pResource);
                core::mem::ManuallyDrop::drop(&mut b.Anonymous.Transition);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn record_atlas_upload(
        cmd_list: &ID3D12GraphicsCommandList,
        atlas_tex: &ID3D12Resource,
        staging: &ID3D12Resource,
        format: DXGI_FORMAT,
        width: u32,
        height: u32,
        bpp: u32,
    ) {
        let row_pitch = upload_row_pitch(width, bpp);
        let dst_loc = D3D12_TEXTURE_COPY_LOCATION {
            pResource: core::mem::ManuallyDrop::new(Some(atlas_tex.clone())),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                SubresourceIndex: 0,
            },
        };
        let src_loc = D3D12_TEXTURE_COPY_LOCATION {
            pResource: core::mem::ManuallyDrop::new(Some(staging.clone())),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: 0,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                        Format: format,
                        Width: width,
                        Height: height,
                        Depth: 1,
                        RowPitch: row_pitch,
                    },
                },
            },
        };
        let barrier = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: core::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    pResource: core::mem::ManuallyDrop::new(Some(atlas_tex.clone())),
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: D3D12_RESOURCE_STATE_COPY_DEST,
                    StateAfter: D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
                }),
            },
        };
        unsafe {
            cmd_list.CopyTextureRegion(&dst_loc, 0, 0, 0, &src_loc, None);
            let mut barriers = [barrier];
            cmd_list.ResourceBarrier(&barriers);
            let mut dst_loc = dst_loc;
            let mut src_loc = src_loc;
            core::mem::ManuallyDrop::drop(&mut dst_loc.pResource);
            core::mem::ManuallyDrop::drop(&mut src_loc.pResource);
            core::mem::ManuallyDrop::drop(&mut (*barriers[0].Anonymous.Transition).pResource);
            core::mem::ManuallyDrop::drop(&mut barriers[0].Anonymous.Transition);
        }
    }

    #[cfg(test)]
    mod gpu_tests {
        use super::*;
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;

        /// Builds the whole GPU state (root signature, 2-slot SRV heap, glyph + icon textures,
        /// PSO) on this machine's default adapter. Skipped when there is no D3D12 device.
        #[test]
        fn gpu_state_builds_with_icon_atlas() {
            let mut dev: Option<ID3D12Device> = None;
            if unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_11_0, &mut dev) }.is_err() {
                eprintln!("no D3D12 device: skipped");
                return;
            }
            let dev = dev.expect("device");
            let mut file = b"G2AI".to_vec();
            for v in [8u32, 2, 2, 1, 6] {
                file.extend_from_slice(&v.to_le_bytes());
            }
            file.resize(file.len() + 8 * 4 * 4, 0xFF);
            crate::icons::set_icon_atlas(crate::icons::IconAtlas::parse(&file).expect("atlas"));
            let gpu = create_gpu_state(&dev, &FontAtlas::default_for_platform(), DXGI_FORMAT_R8G8B8A8_UNORM)
                .expect("gpu state with icons");
            assert_eq!(gpu.icon_size, (8, 4));
            assert!(gpu.icon_staging.is_some());
            assert_eq!(gpu.dyn_rect, [None; SLOTS], "no slot reserved: no picture ever");

            // With the slot reserved at startup, the state knows where the picture goes.
            let blank = vec![0u8; (crate::icons::NEWS_IMAGE_W * crate::icons::NEWS_IMAGE_H * 4) as usize];
            crate::icons::set_icon_atlas(crate::icons::IconAtlas::with_banner(None).with_news_image(&blank).expect("slot"));
            let gpu = create_gpu_state(&dev, &FontAtlas::default_for_platform(), DXGI_FORMAT_R8G8B8A8_UNORM).expect("gpu state with news slot");
            let logo_h = crate::icons::icon_atlas().and_then(|a| a.rect(crate::icons::BANNER_KEY)).expect("logo")[3];
            assert_eq!(gpu.dyn_rect[SLOT_NEWS], Some([0, logo_h, crate::icons::NEWS_IMAGE_W, crate::icons::NEWS_IMAGE_H]));
            assert_eq!(gpu.dyn_gen, [0; SLOTS]);
            let up = unsafe { create_upload_buffer(&dev, &blank, crate::icons::NEWS_IMAGE_W, crate::icons::NEWS_IMAGE_H, 4) };
            assert!(up.is_ok());
            assert!(unsafe { create_upload_buffer(&dev, &blank[1..], crate::icons::NEWS_IMAGE_W, crate::icons::NEWS_IMAGE_H, 4) }.is_err());
        }

        /// Runs the real upload commands on this machine's GPU: the icon texture's first copy,
        /// then a picture into a part of it, then reads the texture back. Skipped without D3D12.
        #[test]
        fn region_upload_lands_in_its_rect() {
            let mut dev: Option<ID3D12Device> = None;
            if unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_11_0, &mut dev) }.is_err() {
                eprintln!("no D3D12 device: skipped");
                return;
            }
            let dev = dev.expect("device");
            let (w, h) = (64u32, 8u32);
            let rect = [0, 4, 64, 4];
            let def = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
            let up = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() };
            let base = vec![7u8; (w * h * 4) as usize];
            let pic = vec![200u8; (rect[2] * rect[3] * 4) as usize];
            unsafe {
                let (tex, stg) = create_texture_with_staging(&dev, &def, &up, DXGI_FORMAT_R8G8B8A8_UNORM, w, h, 4, &base).expect("texture");
                let pic_stg = create_upload_buffer(&dev, &pic, rect[2], rect[3], 4).expect("upload buffer");
                let pitch = upload_row_pitch(w, 4);
                let rb_desc = D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                    Width: u64::from(pitch * h),
                    Height: 1,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                    ..Default::default()
                };
                let mut rb: Option<ID3D12Resource> = None;
                dev.CreateCommittedResource(&D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() }, D3D12_HEAP_FLAG_NONE, &rb_desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut rb).expect("readback");
                let rb = rb.expect("readback");
                let queue: ID3D12CommandQueue = dev.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() }).expect("queue");
                let alloc: ID3D12CommandAllocator = dev.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).expect("allocator");
                let list: ID3D12GraphicsCommandList = dev.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).expect("list");
                record_atlas_upload(&list, &tex, &stg, DXGI_FORMAT_R8G8B8A8_UNORM, w, h, 4);
                record_region_upload(&list, &tex, &pic_stg, DXGI_FORMAT_R8G8B8A8_UNORM, rect, 4);
                // Back to COPY_SOURCE for the read.
                let mut b = [transition(&tex, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COPY_SOURCE)];
                list.ResourceBarrier(&b);
                core::mem::ManuallyDrop::drop(&mut (*b[0].Anonymous.Transition).pResource);
                core::mem::ManuallyDrop::drop(&mut b[0].Anonymous.Transition);
                let mut dst = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: core::mem::ManuallyDrop::new(Some(rb.clone())),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                            Offset: 0,
                            Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: DXGI_FORMAT_R8G8B8A8_UNORM, Width: w, Height: h, Depth: 1, RowPitch: pitch },
                        },
                    },
                };
                let mut src = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: core::mem::ManuallyDrop::new(Some(tex.clone())),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                };
                list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
                core::mem::ManuallyDrop::drop(&mut dst.pResource);
                core::mem::ManuallyDrop::drop(&mut src.pResource);
                list.Close().expect("close");
                queue.ExecuteCommandLists(&[Some(list.cast().expect("list"))]);
                let fence: ID3D12Fence = dev.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("fence");
                queue.Signal(&fence, 1).expect("signal");
                // Bounded wait: 5 s at most.
                let start = std::time::Instant::now();
                while fence.GetCompletedValue() < 1 {
                    assert!(start.elapsed() < std::time::Duration::from_secs(5), "GPU did not finish");
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                dev.GetDeviceRemovedReason().expect("device still fine");
                let mut ptr: *mut core::ffi::c_void = core::ptr::null_mut();
                rb.Map(0, None, Some(&mut ptr)).expect("map");
                let bytes = std::slice::from_raw_parts(ptr.cast::<u8>(), (pitch * h) as usize);
                assert_eq!(bytes[0], 7, "row 0 keeps the first copy");
                assert_eq!(bytes[(pitch * 3) as usize + 252], 7, "row 3 too");
                assert_eq!(bytes[(pitch * 4) as usize], 200, "row 4 is the picture");
                assert_eq!(bytes[(pitch * 7) as usize + 255], 200);
                rb.Unmap(0, None);
            }
        }

        #[test]
        fn news_picture_must_be_its_exact_size() {
            let r = OverlayRenderer::with_atlas(FontAtlas::builtin());
            let n = (crate::icons::NEWS_IMAGE_W * crate::icons::NEWS_IMAGE_H * 4) as usize;
            assert!(!r.set_news_image(1, vec![0; n - 1]));
            assert!(!r.set_news_image(0, vec![0; n]), "generation 0 means none");
            assert!(r.set_news_image(1, vec![0; n]));
            assert_eq!(r.news_image_uploaded(), 0, "nothing drawn yet");
            let n = (crate::icons::LOGO_SHEET_W * crate::icons::LOGO_SHEET_H * 4) as usize;
            assert!(!r.set_server_logos(1, vec![0; n + 1]));
            assert!(r.set_server_logos(1, vec![0; n]));
            assert_eq!(r.server_logos_uploaded(), 0);
        }
    }
}

#[cfg(windows)]
pub use d3d12_impl::{OverlayRenderer, compile_overlay_shader, normalize_rtv_format};
