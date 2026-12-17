// SPDX-License-Identifier: GPL-3.0-or-later
//! Test-only CPU rasterizer for UI previews: draws [`QuadInstance`]s exactly as `PSMain` does on
//! the SDR UNORM path (same SDF corners, outline, soft shadow, gradient, glyph drop-shadow, icon
//! tint, premultiplied `ONE / INV_SRC_ALPHA` blending) over a made-up game scene, and writes PNG
//! files with a stored-deflate encoder (no extra crates).
//!
//! Render every screen with:
//! `VICELINK_PREVIEW_DIR=<folder> cargo test -p vicelink-mp-ui --lib render_ui_previews -- --ignored`
//! (`VICELINK_PREVIEW_ICONS=<icons.rgba>` adds the game's icons when you have that file.)

use crate::font::FontAtlas;
use crate::icons::IconAtlas;
use crate::quad::{FLAG_GRADIENT, FLAG_GRADIENT_H, FLAG_ICON, FLAG_OUTLINE, FLAG_ROUNDED, FLAG_SKEW, FLAG_SOFT, FLAG_TEXT_SHADOW, QuadInstance, Rgba, SHAPE_FLAGS, SKEW_TAN};
use crate::renderer::DEFAULT_SHADOW_ALPHA;

/// Draws `state` over the made-up scene at `w` x `h` with the icon atlas set now, as a PNG.
pub fn render_png(state: &crate::model::UiState, w: u32, h: u32) -> Vec<u8> {
    let atlas = FontAtlas::default_for_platform();
    let out = crate::layout::build_layout(state, &atlas, w, h);
    assert!(out.quads.len() <= crate::quad::MAX_QUADS, "too many quads");
    let mut c = Canvas::scene(w, h);
    c.draw(&out.quads, &atlas, crate::icons::icon_atlas().as_deref());
    c.png()
}

/// The phone's screen alone, `side` x `side` RGBA8: the picture for the game phone's glass. The
/// glass picture is square; the phone model's own mapping gives it the phone's shape.
pub fn phone_glass_rgba(p: &crate::model::PhoneView, side: u32) -> Vec<u8> {
    const SCALE: f32 = 2.0;
    let (w, h) = (700u32, 1300u32);
    let atlas = FontAtlas::default_for_platform();
    let mut p = p.clone();
    p.slide = 255;
    p.hints.clear();
    let quads = crate::layout::phone_quads(&atlas, &p, w as f32, h as f32, SCALE);
    let mut c = Canvas { w, h, px: vec![[0.0; 3]; (w * h) as usize] };
    c.draw(&quads, &atlas, crate::icons::icon_atlas().as_deref());
    let [x, y, gw, gh] = crate::phone::glass_rect(w as f32, h as f32, SCALE);
    c.rgba_box([x, y, gw, gh], side, side)
}

pub struct Canvas {
    pub w: u32,
    pub h: u32,
    /// sRGB-encoded RGB in `0..=1`, like an `R8G8B8A8_UNORM` back buffer.
    px: Vec<[f32; 3]>,
}

fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn unpack(c: u32) -> [f32; 4] {
    let c = Rgba::from_u32(c);
    [c.r, c.g, c.b, c.a].map(|v| f32::from(v) / 255.0)
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// Bilinear sample of a single-channel `w x h` image at normalized `(u, v)` (clamped).
fn sample_r8(pixels: &[u8], w: u32, h: u32, u: f32, v: f32) -> f32 {
    let (x, y) = (u * w as f32 - 0.5, v * h as f32 - 0.5);
    let (x0, y0) = (x.floor(), y.floor());
    let (fx, fy) = (x - x0, y - y0);
    let at = |xi: f32, yi: f32| {
        let xi = (xi as i64).clamp(0, i64::from(w) - 1) as usize;
        let yi = (yi as i64).clamp(0, i64::from(h) - 1) as usize;
        f32::from(pixels[yi * w as usize + xi]) / 255.0
    };
    lerp(lerp(at(x0, y0), at(x0 + 1.0, y0), fx), lerp(at(x0, y0 + 1.0), at(x0 + 1.0, y0 + 1.0), fx), fy)
}

fn sample_rgba(a: &IconAtlas, u: f32, v: f32) -> [f32; 4] {
    let (x, y) = (u * a.width as f32 - 0.5, v * a.height as f32 - 0.5);
    let (x0, y0) = (x.floor(), y.floor());
    let (fx, fy) = (x - x0, y - y0);
    let at = |xi: f32, yi: f32, c: usize| {
        let xi = (xi as i64).clamp(0, i64::from(a.width) - 1) as usize;
        let yi = (yi as i64).clamp(0, i64::from(a.height) - 1) as usize;
        f32::from(a.rgba[(yi * a.width as usize + xi) * 4 + c]) / 255.0
    };
    // Straight alpha in the file; the GPU filters it the same way.
    [0, 1, 2, 3].map(|c| lerp(lerp(at(x0, y0, c), at(x0 + 1.0, y0, c), fx), lerp(at(x0, y0 + 1.0, c), at(x0 + 1.0, y0 + 1.0, c), fx), fy))
}

impl Canvas {
    /// A made-up evening street: sky gradient, sun, skyline with lit windows, dark road.
    pub fn scene(w: u32, h: u32) -> Self {
        let mut px = Vec::with_capacity((w * h) as usize);
        let horizon = h as f32 * 0.62;
        for y in 0..h {
            for x in 0..w {
                let (fx, fy) = (x as f32, y as f32);
                let mut c = if fy < horizon {
                    let t = fy / horizon;
                    [lerp(0.13, 0.93, t * t), lerp(0.20, 0.52, t * t), lerp(0.42, 0.40, t)]
                } else {
                    let t = (fy - horizon) / (h as f32 - horizon);
                    [lerp(0.16, 0.06, t), lerp(0.15, 0.06, t), lerp(0.18, 0.08, t)]
                };
                // Sun.
                let d = ((fx - w as f32 * 0.68).powi(2) + (fy - horizon * 0.82).powi(2)).sqrt() / h as f32;
                let glow = (1.0 - d * 3.2).max(0.0).powi(2);
                c = [c[0] + glow * 0.5, c[1] + glow * 0.35, c[2] + glow * 0.15];
                // Skyline blocks with windows.
                let col = (fx / (w as f32 / 23.0)) as u32;
                let bh = horizon - h as f32 * (0.10 + ((col * 7919 % 13) as f32) * 0.022);
                if fy > bh && fy < horizon {
                    let lit = (x / 9 + y / 13 * 3 + col) % 7 == 0 && (x % 9) > 3 && (y % 13) > 6;
                    c = if lit { [0.98, 0.80, 0.50] } else { [0.08 + col as f32 % 3.0 * 0.02, 0.07, 0.12] };
                }
                // Road lines.
                if fy > horizon + 40.0 && ((fy as u32) % 90) < 4 && (x / 60) % 2 == 0 {
                    c = [0.55, 0.52, 0.45];
                }
                px.push(c.map(|v| v.clamp(0.0, 1.0)));
            }
        }
        Self { w, h, px }
    }

    pub fn draw(&mut self, quads: &[QuadInstance], atlas: &FontAtlas, icons: Option<&IconAtlas>) {
        for q in quads {
            self.draw_quad(q, atlas, icons);
        }
    }

    fn draw_quad(&mut self, q: &QuadInstance, atlas: &FontAtlas, icons: Option<&IconAtlas>) {
        let [x, y] = q.pos_px;
        let [w, h] = q.size_px;
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        let uv0 = [f32::from(q.uv_min[0]) / 65535.0, f32::from(q.uv_min[1]) / 65535.0];
        let uv1 = [f32::from(q.uv_max[0]) / 65535.0, f32::from(q.uv_max[1]) / 65535.0];
        let color = unpack(q.rgba);
        let raw_x = u32::from(q.uv_min[0]) | (u32::from(q.uv_min[1]) << 16);
        let raw_y = u32::from(q.uv_max[0]) | (u32::from(q.uv_max[1]) << 16);
        let (aw, ah) = (atlas.width(), atlas.height());
        // Slanted quads (FLAG_SKEW): each row shifts right by (h/2 - row) * tan(12°).
        let lean = if q.flags & FLAG_SKEW != 0 { h * 0.5 * SKEW_TAN } else { 0.0 };
        let x0 = (x - lean - 0.5).ceil().max(0.0) as u32;
        let y0 = (y - 0.5).ceil().max(0.0) as u32;
        let x1 = ((x + w + lean - 0.5).ceil().max(0.0) as u32).min(self.w);
        let y1 = ((y + h - 0.5).ceil().max(0.0) as u32).min(self.h);
        let half = [w * 0.5, h * 0.5];
        for py in y0..y1 {
            for px in x0..x1 {
                let ly = py as f32 + 0.5 - y;
                let shift = if lean != 0.0 { (h * 0.5 - ly) * SKEW_TAN } else { 0.0 };
                let local = [px as f32 + 0.5 - x - shift, ly];
                if local[0] < 0.0 || local[0] >= w {
                    continue;
                }
                let t = [local[0] / w, local[1] / h];
                let uv = [lerp(uv0[0], uv1[0], t[0]), lerp(uv0[1], uv1[1], t[1])];
                // Premultiplied output (rgb * a, a).
                let (rgb, a): ([f32; 3], f32) = if q.flags & FLAG_ICON != 0 {
                    let Some(ic) = icons else { continue };
                    let s = sample_rgba(ic, uv[0], uv[1]);
                    let mut ia = s[3] * color[3];
                    if q.flags & FLAG_ROUNDED != 0 {
                        let r = ((q.flags >> 8) & 0xFF) as f32;
                        let qx = (local[0] - half[0]).abs() - (half[0] - r);
                        let qy = (local[1] - half[1]).abs() - (half[1] - r);
                        ia *= (0.5 - ((qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0) - r)).clamp(0.0, 1.0);
                    }
                    ([s[0] * color[0] * ia, s[1] * color[1] * ia, s[2] * color[2] * ia], ia)
                } else if q.flags & FLAG_TEXT_SHADOW != 0 {
                    let texel = [1.0 / aw as f32, 1.0 / ah as f32];
                    let fg = if uv[0] <= uv1[0] - texel[0] && uv[1] <= uv1[1] - texel[1] { sample_r8(atlas.pixels(), aw, ah, uv[0], uv[1]) } else { 0.0 };
                    let sh_uv = [uv[0] - texel[0], uv[1] - texel[1]];
                    let sh = if sh_uv[0] >= uv0[0] && sh_uv[1] >= uv0[1] { sample_r8(atlas.pixels(), aw, ah, sh_uv[0], sh_uv[1]) } else { 0.0 };
                    let fg_a = fg * color[3];
                    let sh_a = sh * color[3] * DEFAULT_SHADOW_ALPHA;
                    ([color[0] * fg_a, color[1] * fg_a, color[2] * fg_a], fg_a + sh_a * (1.0 - fg_a))
                } else {
                    let mut cov = if q.flags & SHAPE_FLAGS != 0 { 1.0 } else { sample_r8(atlas.pixels(), aw, ah, uv[0], uv[1]) };
                    let mut col = color;
                    if q.flags & FLAG_GRADIENT != 0 {
                        let b = unpack(raw_y);
                        let k = if q.flags & FLAG_GRADIENT_H != 0 { local[0] / w.max(1.0) } else { local[1] / h.max(1.0) }.clamp(0.0, 1.0);
                        col = [0, 1, 2, 3].map(|i| lerp(color[i], b[i], k));
                    }
                    if q.flags & FLAG_ROUNDED != 0 {
                        let r = ((q.flags >> 8) & 0xFF) as f32;
                        let blur = (raw_x >> 16) as f32 / 16.0;
                        let lw = (raw_x & 0xFFFF) as f32 / 16.0;
                        let inset = if q.flags & FLAG_SOFT != 0 { blur } else { 0.0 };
                        let hs = [half[0] - inset, half[1] - inset];
                        let qx = (local[0] - half[0]).abs() - (hs[0] - r);
                        let qy = (local[1] - half[1]).abs() - (hs[1] - r);
                        let d = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0) - r;
                        if q.flags & FLAG_SOFT != 0 {
                            cov *= 1.0 - smoothstep(-blur, blur, d);
                        } else {
                            cov *= (0.5 - d).clamp(0.0, 1.0);
                            if q.flags & FLAG_OUTLINE != 0 {
                                cov *= (0.5 + d + lw).clamp(0.0, 1.0);
                            }
                        }
                    }
                    let a = cov * col[3];
                    ([col[0] * a, col[1] * a, col[2] * a], a)
                };
                if a <= 0.001 {
                    continue;
                }
                let d = &mut self.px[(py * self.w + px) as usize];
                for i in 0..3 {
                    d[i] = (rgb[i] + d[i] * (1.0 - a)).clamp(0.0, 1.0);
                }
            }
        }
    }

    /// RGB PNG bytes (8-bit, stored deflate blocks).
    /// The rectangle `r` (x, y, w, h) scaled to `ow` x `oh` RGBA8 (each pixel the mean of its box).
    pub fn rgba_box(&self, r: [f32; 4], ow: u32, oh: u32) -> Vec<u8> {
        let mut out = Vec::with_capacity((ow * oh * 4) as usize);
        let clamp_x = |v: f32| (v.max(0.0) as u32).min(self.w);
        let clamp_y = |v: f32| (v.max(0.0) as u32).min(self.h);
        for oy in 0..oh {
            let (y0, y1) = (clamp_y(r[1] + r[3] * oy as f32 / oh as f32), clamp_y(r[1] + r[3] * (oy + 1) as f32 / oh as f32));
            for ox in 0..ow {
                let (x0, x1) = (clamp_x(r[0] + r[2] * ox as f32 / ow as f32), clamp_x(r[0] + r[2] * (ox + 1) as f32 / ow as f32));
                let (mut sum, mut n) = ([0.0f32; 3], 0u32);
                for y in y0..y1.max(y0 + 1).min(self.h) {
                    for x in x0..x1.max(x0 + 1).min(self.w) {
                        let p = self.px[(y * self.w + x) as usize];
                        sum = [sum[0] + p[0], sum[1] + p[1], sum[2] + p[2]];
                        n += 1;
                    }
                }
                let n = n.max(1) as f32;
                out.extend(sum.map(|v| (v / n * 255.0).round().clamp(0.0, 255.0) as u8));
                out.push(255);
            }
        }
        out
    }

    pub fn png(&self) -> Vec<u8> {
        let mut raw = Vec::with_capacity(((self.w * 3 + 1) * self.h) as usize);
        for y in 0..self.h {
            raw.push(0); // filter: none
            for x in 0..self.w {
                raw.extend(self.px[(y * self.w + x) as usize].map(|v| (v * 255.0).round() as u8));
            }
        }
        encode_png_rgb(self.w, self.h, &raw)
    }
}

fn crc32(data: &[u8]) -> u32 {
    let mut c = !0u32;
    for &b in data {
        c ^= u32::from(b);
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
        }
    }
    !c
}

fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for chunk in data.chunks(5552) {
        for &x in chunk {
            a += u32::from(x);
            b += a;
        }
        a %= 65521;
        b %= 65521;
    }
    (b << 16) | a
}

/// PNG of already-filtered scanlines (`raw` = per row: filter byte + RGB).
pub fn encode_png_rgb(w: u32, h: u32, raw: &[u8]) -> Vec<u8> {
    let mut z = vec![0x78, 0x01];
    let blocks: Vec<&[u8]> = raw.chunks(65535).collect();
    for (i, blk) in blocks.iter().enumerate() {
        z.push(u8::from(i + 1 == blocks.len()));
        let n = blk.len() as u16;
        z.extend(n.to_le_bytes());
        z.extend((!n).to_le_bytes());
        z.extend_from_slice(blk);
    }
    z.extend(adler32(raw).to_be_bytes());
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut chunk = |kind: &[u8; 4], data: &[u8]| {
        out.extend((data.len() as u32).to_be_bytes());
        let mut c = kind.to_vec();
        c.extend_from_slice(data);
        out.extend_from_slice(&c);
        out.extend(crc32(&c).to_be_bytes());
    };
    let mut ihdr = Vec::new();
    ihdr.extend(w.to_be_bytes());
    ihdr.extend(h.to_be_bytes());
    ihdr.extend([8, 2, 0, 0, 0]);
    chunk(b"IHDR", &ihdr);
    chunk(b"IDAT", &z);
    chunk(b"IEND", &[]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::icons::{icon_char, ui};
    use crate::model::*;
    use crate::nameplates::{NameplateEntry, build_nameplate_quads};

    fn ic(k: u8) -> String {
        icon_char(k).to_string()
    }

    /// The mod's menu (see `mp/src/menu.rs::build_mp_menu`) with made-up names.
    fn menu() -> Menu {
        let tile = |id: &str, icon: u8, label: &str, target: &str, detail: &str| MenuItem::submenu(id, format!("{}{label}", ic(icon)), target).with_detail(detail);
        let root = MenuPage::new(
            "root",
            "Main Menu",
            vec![
                tile("server_browser", ui::MAP, "Play Online", "browser", "Find a server"),
                tile("host", ui::FLAG, "Host a Game", "host", "Friends join you"),
                tile("host_settings", ui::RACING, "Host Rules", "host_settings", "PvP, duels, world"),
                tile("join", ui::LOCATION, "Join by Link", "join", "Link or address"),
                tile("friends", ui::STAR, "Friends", "friends", "Your crew"),
                tile("settings", ui::SETTINGS, "Settings", "settings", "Keys, sound, voice"),
                tile("profile", ui::PERSON, "Character", "profile", "Who you play as"),
                tile("account", ui::SHIELD, "Account", "account", "Sign in"),
                tile("about", ui::HELP, "About", "about", "Version and credits").with_enabled(false),
            ],
        )
        .with_tiles();
        let browser = MenuPage::new("browser", "Server Browser", vec![MenuItem::action("browser_refresh", "Refresh")]).with_max_visible_rows(12).with_wide(true);
        let host = MenuPage::new(
            "host",
            "Host",
            vec![
                MenuItem::action("host_start", "Start Hosting").with_enabled(false),
                MenuItem::action("host_copy_link", "Copy Link"),
                MenuItem::action("host_stop", "Stop Hosting"),
                MenuItem::label("host_status", "Status", "Live \u{00B7} 3 players"),
                MenuItem::label("host_note", "Network", "Tunnel ready, your IP stays hidden"),
            ],
        )
        .with_wide(true);
        let join = MenuPage::new(
            "join",
            "Join by Link or Address",
            vec![
                MenuItem::text_input("join_address", "Link or Address", TextInputField::new("Paste link or IP:port (Ctrl+V)", 128).with_value("https://sunset-drive.trycloudflare.com")),
                MenuItem::text_input("join_password", "Password", TextInputField::new("Only if the server has one", 32)),
                MenuItem::action("join_connect", "Connect"),
                MenuItem::label("join_status", "Status", "Ready"),
            ],
        )
        .with_wide(true);
        let sec = |id: &str, icon: u8, title: &str| MenuItem::label(id, format!("{}{title}", ic(icon)), "");
        let row = |icon: u8, item: MenuItem| MenuItem { label: format!("{}{}", ic(icon), item.label), ..item };
        let settings = MenuPage::new(
            "settings",
            "Settings",
            vec![
                sec("sec_you", ui::PERSON, "You"),
                row(ui::PERSON, MenuItem::text_input("settings_name", "Player Name", TextInputField::new("Enter player name", 32).with_value("Nova"))),
                row(ui::BRIEF, MenuItem::toggle("settings_nameplates", "Nameplates", true)),
                row(ui::MAP, MenuItem::toggle("settings_player_blips", "Player Blips", false)),
                sec("sec_keys", ui::GAMEPAD, "Keys"),
                row(ui::SETTINGS, MenuItem::choice("settings_menu_key", "Menu Key", vec!["F11".into(), "F3".into()], 0)),
                row(ui::HEADSET_ON, MenuItem::choice("settings_chat_key", "Chat Key", vec!["T".into()], 0)),
                row(ui::LOCATION, MenuItem::choice("settings_ui_anchor", "Menu Position", vec!["Center".into(), "Left".into()], 0)),
                row(ui::ARROW, MenuItem::action("settings_ui_move", "Move menu")),
            ],
        )
        .with_wide(true)
        .with_max_visible_rows(14);
        let mut m = Menu::new(vec![root, browser, host, join, settings]);
        m.set_servers(vec![
            ServerEntry::new("Sunset Drive Free Roam", "https://sunset.trycloudflare.com", 12, 32, 38).with_host_name("Nova").with_region("EU-West").with_uses_tunnel(true).with_mp_version("0.19.0"),
            ServerEntry::new("Ocean Beach Racing", "203.0.113.5:27460", 6, 8, 92).with_host_name("Kai").with_mp_version("0.19.0"),
            ServerEntry::new("Night Market Roleplay", "198.51.100.2:27460", 16, 16, 140).with_host_name("Remy").with_region("US-East").with_is_full(true).with_mp_version("0.19.0"),
            ServerEntry::new("Harbor Duels 1v1", "https://harbor.trycloudflare.com", 3, 10, 0).with_host_name("Ivo").with_uses_tunnel(true).with_mp_version("0.14.0").with_version_mismatch(true),
            ServerEntry::new("Palm Grove Cruise", "192.0.2.44:27460", 1, 8, 230).with_host_name("Lumi").with_region("ASIA").with_mp_version("0.19.0"),
        ]);
        m.open_menu();
        m
    }

    fn with_page(id: &str, sel: usize) -> UiState {
        let mut st = UiState::new();
        st.menu = menu();
        if id != "root" {
            st.menu.push_page(id);
        }
        if let Some(p) = st.menu.current_page_mut() {
            p.selected = sel;
            p.sync_scroll();
        }
        st.set_hud(Hud::new("", "Vice Link 0.17.1"));
        st
    }

    fn live_pill() -> StatusPill {
        StatusPill { state: PillState::Live, title: "Sunset Drive Free Roam".into(), players: Some((12, 32)), hosting: Some(false), elapsed_s: Some(1834), event: None }
    }

    fn hud_base() -> Hud {
        Hud::new("", "Vice Link 0.17.1").with_ping(Some(38)).with_status(live_pill())
    }

    fn screens() -> Vec<(&'static str, UiState, Vec<NameplateEntry>)> {
        let mut v = Vec::new();
        v.push(("01-home", with_page("root", 0), vec![]));
        v.push(("02-server-browser", with_page("browser", 1), vec![]));
        v.push(("03-host", with_page("host", 1), vec![]));
        let mut join = with_page("join", 0);
        crate::input::handle_ui_input(&mut join, crate::input::InputEvent::Select);
        v.push(("04-join-typing", join, vec![]));
        v.push(("05-settings", with_page("settings", 2), vec![]));
        let mut confirm = with_page("host", 1);
        confirm.menu.show_confirm(ConfirmDialog::public_server_warning());
        v.push(("06-confirm-dialog", confirm, vec![]));

        let mut hud = UiState::new();
        let mut h = hud_base()
            .with_chat(vec!["Kai: anyone up for a race at the pier?".into(), "Nova: omw".into(), "Remy: meet at the diner".into()])
            .with_overlays(
                vec![
                    Toast { tone: ToastTone::Good, text: "Kai joined the game".into(), alpha: 255, slide: 0 },
                    Toast { tone: ToastTone::Whisper, text: "Remy whispers: nice car".into(), alpha: 255, slide: 0 },
                    Toast { tone: ToastTone::Warn, text: "Lumi left the game".into(), alpha: 200, slide: 40 },
                ],
                None,
                None,
            )
            .with_people(vec![VoiceRow { name: "Nova".into(), me: true }, VoiceRow { name: "Kai".into(), me: false }], None)
            .with_duel(None, Some("E\tKai".into()));
        h.status.as_mut().unwrap().event = Some("Remy is now the host".into());
        h.announcement = Some(crate::model::Announcement { text: "Car meet at the pier in 5 minutes: bring your best ride, prizes for the top three".into(), alpha: 255, slide: 0 });
        hud.set_hud(h);
        let plates = vec![
            NameplateEntry { label: "Kai".into(), x_by_aspect: -0.35, ndc_y: 0.05, dist_m: 12.0, health_pct: Some(82), friend: true, armor_pct: Some(60), player_id: 3, ..Default::default() },
            NameplateEntry { label: "Remy".into(), x_by_aspect: 0.55, ndc_y: 0.12, dist_m: 20.0, health_pct: Some(34), friend: false, player_id: 12, ..Default::default() },
            NameplateEntry { label: "240 m".into(), x_by_aspect: 0.95, ndc_y: -0.1, dist_m: 120.0, waypoint: true, ..Default::default() },
            NameplateEntry { label: "Lumi".into(), x_by_aspect: 0.1, ndc_y: 0.2, dist_m: 30.0, health_pct: None, friend: false, ..Default::default() },
        ];
        v.push(("07-hud-live", hud, plates));

        // Arabic (0.24.0): joined letters, right to left, Latin names and numbers inside.
        let mut ar = UiState::new();
        let mut h = hud_base()
            .with_chat(vec!["Kai: مين جاهز لسباق عند الرصيف؟".into(), "نورة: جاية بعد 5 دقائق".into()])
            .with_overlays(vec![Toast { tone: ToastTone::Good, text: "انضم Kai إلى اللعبة".into(), alpha: 255, slide: 0 }], None, None);
        h.announcement = Some(crate::model::Announcement { text: "لقاء السيارات عند الرصيف بعد 5 دقائق: هاتوا أفضل سياراتكم".into(), alpha: 255, slide: 0 });
        ar.set_hud(h);
        v.push(("07d-arabic", ar, vec![NameplateEntry { label: "سارة".into(), x_by_aspect: -0.3, ndc_y: 0.05, dist_m: 12.0, health_pct: Some(70), player_id: 4, ..Default::default() }]));

        let mut sb = UiState::new();
        sb.set_hud(hud_base().with_overlays(
            vec![],
            None,
            Some(Scoreboard {
                title: "Players 5/32".into(),
                rows: vec![
                    ScoreRow { name: "Nova".into(), kills: 7, deaths: 2, ping_ms: Some(0), is_local: true, is_host: false },
                    ScoreRow { name: "Kai".into(), kills: 5, deaths: 4, ping_ms: Some(42), is_local: false, is_host: true },
                    ScoreRow { name: "Remy".into(), kills: 3, deaths: 6, ping_ms: Some(131), is_local: false, is_host: false },
                    ScoreRow { name: "Lumi".into(), kills: 1, deaths: 1, ping_ms: Some(240), is_local: false, is_host: false },
                    ScoreRow { name: "Ivo".into(), kills: 0, deaths: 3, ping_ms: None, is_local: false, is_host: false },
                ],
            }),
        ));
        v.push(("08-scoreboard", sb, vec![]));

        let mut death = UiState::new();
        death.set_hud(hud_base().with_overlays(
            vec![],
            Some(DeathCard { kicker: "Killed by".into(), headline: "Kai".into(), weapon: "Pistol \u{00B7} 24 m".into(), footer: "Back as Street Vendor".into(), progress_permille: Some(400), seconds_left: 3, alpha: 255, calm: false }),
            None,
        ));
        v.push(("09-death-card", death, vec![]));
        // 0.25.0: the death screen while it comes in (its lines one after another), in Arabic,
        // with no killer, and the teleport card that shares it.
        let card = |kicker: &str, headline: &str, weapon: &str, footer: &str, alpha: u8, calm: bool, done: u16| {
            let mut s = UiState::new();
            s.set_hud(hud_base().with_overlays(
                vec![],
                Some(DeathCard { kicker: kicker.into(), headline: headline.into(), weapon: weapon.into(), footer: footer.into(), progress_permille: Some(done), seconds_left: 3, alpha, calm }),
                None,
            ));
            s
        };
        v.push(("09a-death-in-25", card("Killed by", "Kai", "Pistol \u{00B7} 24 m", "Back as Street Vendor", 64, false, 60), vec![]));
        v.push(("09b-death-in-55", card("Killed by", "Kai", "Pistol \u{00B7} 24 m", "Back as Street Vendor", 140, false, 150), vec![]));
        v.push(("09c-no-killer", card("", "You died", "", "Back as Street Vendor", 255, false, 700), vec![]));
        v.push(("ar-09d-death", card("Killed by", "Kai", "Pistol \u{00B7} 24 m", "Back as Street Vendor", 255, false, 400), vec![]));
        v.push(("09e-teleport", card("Teleporting to", "Street Trash III: Dezombifier", "", "Loading the area...", 255, true, 500), vec![]));

        let mut duel = UiState::new();
        duel.set_hud(Hud::new("", "Vice Link 0.17.1").with_duel(
            Some(DuelHud {
                invite: Some(DuelInviteCard { from: "Kai".into(), first_to: 10, minutes: 15, teleport: false, accept_key: "Y".into(), decline_key: "N".into(), left_permille: 620, seconds_left: 12 }),
                score: Some(DuelScoreBar { me: "Nova".into(), them: "Remy".into(), my_kills: 6, their_kills: 4, first_to: 10, secs_left: Some(312) }),
                big: None,
                reason: String::new(),
                warning: Some("RETURN TO THE ARENA  7".into()),
                callout: Some(("YOU SCORED".into(), DuelTone::Good, 300)),
            }),
            None,
        ));
        v.push(("10-duel-invite-and-score", duel, vec![]));

        let mut win = UiState::new();
        win.set_hud(Hud::new("", "Vice Link 0.17.1").with_duel(
            Some(DuelHud { invite: None, score: None, big: Some(DuelBig { text: "VICTORY".into(), sub: "Nova  10 - 7  Remy".into(), tone: DuelTone::Good, phase_permille: 400 }), reason: "first to 10".into(), warning: None, callout: None }),
            None,
        ));
        v.push(("11-duel-victory", win, vec![]));

        let mut fight = UiState::new();
        fight.set_hud(Hud::new("", "").with_duel(Some(DuelHud { big: Some(DuelBig { text: "3".into(), sub: String::new(), tone: DuelTone::Pink, phase_permille: 300 }), ..DuelHud::default() }), None));
        v.push(("12-duel-countdown", fight, vec![]));

        // Races (0.24.0): invitation, lobby, the count, racing, our finish, the results.
        let row = |place: u8, name: &str, detail: &str, me: bool, tone: u8| RaceRow { place, name: name.into(), detail: detail.into(), me, tone };
        let race = |h: RaceHud| {
            let mut st = UiState::new();
            st.set_hud(Hud::new("", "").with_race(Some(h)));
            st
        };
        v.push(("30-race-invite", race(RaceHud {
            invite: Some(RaceInviteCard { title: "RACE INVITE".into(), line: "Kai invites you to race".into(), sub: "Harbor Loop  ·  2 laps  ·  3 of 16 racers".into(), accept_key: "Y".into(), decline_key: "N".into(), accept_label: "Race".into(), left_permille: 640, seconds_left: 19 }),
            ..RaceHud::default()
        }), vec![]));
        v.push(("31-race-lobby", race(RaceHud {
            card: Some(RaceCard { title: "LOBBY".into(), track: "Harbor Loop  ·  2 laps".into(), right: "38s".into(), rows: vec![row(0, "Tide", "On the way", true, 2), row(0, "Kai", "Ready", false, 1), row(0, "Lumi", "Invited", false, 2), row(0, "Remy", "Not coming", false, 3)], hint: "Drive to your grid spot: 240 m".into(), hint_tone: 2 }),
            ..RaceHud::default()
        }), vec![]));
        let standings = vec![row(1, "Kai", "5/18", false, 0), row(2, "Tide", "4/18", true, 0), row(3, "Lumi", "4/18", false, 0), row(4, "Nova", "2/18", false, 0)];
        let panel = |time: &str| RacePanel { place: 2, racers: 4, progress: "LAP 1/2".into(), progress_permille: 222, time: time.into(), next: "NEXT  320 m".into(), rows: standings.clone() };
        v.push(("32-race-countdown", race(RaceHud { panel: Some(panel("0:00.0")), big: Some(DuelBig { text: "3".into(), sub: String::new(), tone: DuelTone::Pink, phase_permille: 250 }), ..RaceHud::default() }), vec![]));
        v.push(("33-race-on", race(RaceHud { panel: Some(panel("1:04.7")), warning: Some("BACK TO CHECKPOINT 4".into()), ..RaceHud::default() }),
            vec![NameplateEntry { label: "5/18  ·  320 m".into(), x_by_aspect: 0.2, ndc_y: 0.05, dist_m: 320.0, waypoint: true, ..Default::default() }]));
        v.push(("34-race-finish", race(RaceHud {
            panel: Some(RacePanel { place: 1, racers: 4, progress: "LAP 2/2".into(), progress_permille: 1000, time: "2:41.3".into(), next: "FINISHED  ·  1ST".into(), rows: vec![row(1, "Tide", "2:41.3", true, 1), row(2, "Kai", "9/18", false, 0)] }),
            big: Some(DuelBig { text: "1ST".into(), sub: "Harbor Loop  ·  2:41.3".into(), tone: DuelTone::Good, phase_permille: 350 }),
            ..RaceHud::default()
        }), vec![]));
        v.push(("35-race-results", race(RaceHud {
            card: Some(RaceCard { title: "RESULTS".into(), track: "Harbor Loop".into(), right: String::new(), rows: vec![row(1, "Tide", "2:41.3", true, 1), row(2, "Kai", "2:44.0", false, 0), row(3, "Lumi", "2:58.9", false, 0)], hint: "Everyone finished".into(), hint_tone: 0 }),
            ..RaceHud::default()
        }), vec![]));

        // Team Deathmatch (0.25.0): the open match, the lobby, the 3-2-1, the fight, the held
        // board, the result.
        let tdm = |h: TdmHud| {
            let mut st = UiState::new();
            st.set_hud(Hud::new("", "").with_tdm(Some(h)));
            st
        };
        let score = |a: u16, b: u16, secs: u32, enter: u16| TdmScoreBar { my_team: 0, a, b, kills: 50, secs_left: secs, enter };
        let kill = |k: &str, kt: u8, v: &str, vt: u8, me: bool, age: u32| TdmFeedRow { killer: k.into(), killer_team: kt, victim: v.into(), victim_team: vt, me, age_ms: age };
        let lobby_rows = vec![row(0, "Tide", "ready", true, 4), row(0, "Kai", "", false, 4), row(0, "Lumi", "ready", false, 5), row(0, "Nova", "", false, 5)];
        v.push(("40-tdm-open", tdm(TdmHud {
            common: RaceHud { invite: Some(RaceInviteCard { title: "TEAM DEATHMATCH".into(), line: "Kai opened a match".into(), sub: "Street Trash III  \u{00B7}  first to 50 kills  \u{00B7}  10 min".into(), accept_key: "Y".into(), decline_key: "N".into(), accept_label: "Join".into(), left_permille: 700, seconds_left: 84 }), ..RaceHud::default() },
            ..TdmHud::default()
        }), vec![]));
        v.push(("41-tdm-lobby", tdm(TdmHud {
            common: RaceHud { card: Some(RaceCard { title: "TEAM DEATHMATCH".into(), track: "Your team in blue, the enemy in red".into(), right: "1:24".into(), rows: lobby_rows.clone(), hint: "Weapons: Rifle".into(), hint_tone: 0 }), ..RaceHud::default() },
            ..TdmHud::default()
        }), vec![]));
        v.push(("ar-41b-tdm-lobby", tdm(TdmHud {
            common: RaceHud { card: Some(RaceCard { title: "TEAM DEATHMATCH".into(), track: "Your team in blue, the enemy in red".into(), right: "1:24".into(), rows: lobby_rows, hint: "Weapons: Rifle".into(), hint_tone: 0 }), ..RaceHud::default() },
            ..TdmHud::default()
        }), vec![]));
        v.push(("42-tdm-countdown", tdm(TdmHud {
            common: RaceHud { big: Some(DuelBig { text: "3".into(), sub: String::new(), tone: DuelTone::Pink, phase_permille: 250 }), ..RaceHud::default() },
            score: Some(score(0, 0, 600, 700)),
            ..TdmHud::default()
        }), vec![]));
        let feed = vec![kill("Tide", 0, "Nova", 1, true, 900), kill("Lumi", 1, "Kai", 0, false, 2400), kill("", 1, "Remy", 1, false, 4000), kill("Kai", 0, "Lumi", 1, false, 5600)];
        v.push(("43-tdm-fight", tdm(TdmHud {
            score: Some(score(37, 34, 214, 1000)),
            feed: feed.clone(),
            callout: Some(("YOUR TEAM TAKES THE LEAD".into(), DuelTone::Good, 300)),
            ..TdmHud::default()
        }), vec![]));
        v.push(("ar-43b-tdm-fight", tdm(TdmHud {
            score: Some(score(37, 34, 214, 1000)),
            feed: feed.clone(),
            callout: Some(("YOUR TEAM TAKES THE LEAD".into(), DuelTone::Good, 300)),
            ..TdmHud::default()
        }), vec![]));
        v.push(("44-tdm-last-minute-outside", tdm(TdmHud {
            common: RaceHud { warning: Some("BACK TO THE FIGHT  5".into()), ..RaceHud::default() },
            score: Some(score(46, 48, 41, 1000)),
            callout: Some(("2 KILLS TO WIN".into(), DuelTone::Pink, 400)),
            ..TdmHud::default()
        }), vec![]));
        let board_rows = vec![row(1, "Tide", "14 / 6", true, 4), row(2, "Kai", "11 / 9", false, 4), row(3, "Remy", "9 / 10", false, 4), row(1, "Lumi", "16 / 8", false, 5), row(2, "Nova", "10 / 12", false, 5), row(3, "Sol", "8 / 11", false, 5)];
        v.push(("45-tdm-board", tdm(TdmHud {
            score: Some(score(34, 34, 260, 1000)),
            board: Some(RaceCard { title: "TEAM DEATHMATCH".into(), track: "Street Trash III".into(), right: "34 - 34".into(), rows: board_rows.clone(), hint: "Kills / deaths".into(), hint_tone: 0 }),
            ..TdmHud::default()
        }), vec![]));
        v.push(("46-tdm-victory", tdm(TdmHud {
            common: RaceHud {
                big: Some(DuelBig { text: "VICTORY".into(), sub: "Your team 50 - 47 Enemy".into(), tone: DuelTone::Good, phase_permille: 300 }),
                card: Some(RaceCard { title: "RESULTS".into(), track: "Street Trash III".into(), right: "Best: Tide".into(), rows: board_rows, hint: "Kills / deaths".into(), hint_tone: 0 }),
                ..RaceHud::default()
            },
            ..TdmHud::default()
        }), vec![]));

        // The border (0.25.0): a fence of light on the ground, seen from 1.7 m up looking along
        // it; outside, it turns red and the screen's edges glow.
        let fence: Vec<crate::model::FencePost> = {
            let tan = (30.0f32).to_radians().tan();
            let mut v = Vec::new();
            let mut post = |x: f32, y: f32| {
                let k = |h: f32| ((h / (y * tan)) * 1000.0) as i32;
                v.push(crate::model::FencePost { x_by_aspect: k(x), top_ndc: k(2.6 - 1.7), foot_ndc: k(-0.4 - 1.7), dist_mm: ((x * x + y * y).sqrt() * 1000.0) as i32 });
            };
            for i in 0..22 {
                post(7.0, 3.0 + i as f32 * 3.0);
            }
            for i in 0..14 {
                post(7.0 - i as f32 * 3.0, 64.0);
            }
            v.sort_by_key(|p| -p.dist_mm);
            v
        };
        v.push(("50-tdm-border-inside", tdm(TdmHud { score: Some(score(12, 9, 420, 1000)), fence: fence.clone(), ..TdmHud::default() }), vec![]));
        v.push(("51-tdm-border-outside", tdm(TdmHud {
            common: RaceHud { warning: Some("BACK TO THE FIGHT  5".into()), ..RaceHud::default() },
            score: Some(score(12, 9, 420, 1000)),
            fence,
            outside_ms: Some(1000),
            ..TdmHud::default()
        }), vec![]));

        // The end card in motion (0.25.0): letters dropping in, the glint, settled, leaving.
        for (name, text, tone, phase) in [
            ("47a-end-in-25", "VICTORY", DuelTone::Good, 25u16),
            ("47b-end-in-55", "VICTORY", DuelTone::Good, 55),
            ("47c-end-out-960", "VICTORY", DuelTone::Good, 960),
            ("47d-end-settled", "VICTORY", DuelTone::Good, 400),
            ("47e-end-leaving", "VICTORY", DuelTone::Good, 950),
            ("48-defeat", "DEFEAT", DuelTone::Bad, 400),
            ("49-draw", "DRAW", DuelTone::Cyan, 400),
            ("ar-47f-victory", "VICTORY", DuelTone::Good, 400),
        ] {
            v.push((name, tdm(TdmHud {
                common: RaceHud { big: Some(DuelBig { text: text.into(), sub: "Your team 50 - 47 Enemy".into(), tone, phase_permille: phase }), ..RaceHud::default() },
                ..TdmHud::default()
            }), vec![]));
        }

        let mut join_card = UiState::new();
        join_card.set_hud(hud_base().with_people(vec![], Some(PlayerBanner { name: "Kai".into(), what: "joined the game".into(), joined: true, alpha: 255, slide: 0 })));
        v.push(("13-player-joined", join_card, vec![]));

        for (name, state) in [("14-pill-connecting", PillState::Connecting), ("15-pill-ended", PillState::Ended)] {
            let mut st = UiState::new();
            let title = if state == PillState::Connecting { "Connecting to sunset-drive\u{2026}" } else { "Disconnected: the host closed the server" };
            st.set_hud(Hud::new("", "Vice Link 0.17.1").with_status(StatusPill { state, title: title.into(), ..StatusPill::default() }));
            v.push((name, st, vec![]));
        }

        let notice = ServerNotice::starting("Server update", "New weapon sync and faster joins", 0, 120);
        for (name, now) in [("16-update-60s", 60_000u64), ("17-update-10s", 110_000), ("18-update-0s-restarting", 120_500), ("19-update-reconnecting", 128_000)] {
            let mut st = UiState::new();
            st.set_hud(hud_base().with_server_notice(Some(&notice), now));
            v.push((name, st, vec![]));
        }

        // The phone (0.25.0).
        let phone = |screen: PhoneScreen, call: Option<PhoneCall>, hints: &[&str]| {
            let mut st = UiState::new();
            st.set_hud(hud_base().with_phone(Some(PhoneView {
                slide: 255,
                clock: "21:40".into(),
                server: "Sunset Drive Free Roam".into(),
                ping_ms: Some(38),
                screen,
                call,
                hints: hints.iter().map(|h| (*h).to_string()).collect(),
            })));
            st
        };
        let app = |label: &str, icon: u8, accent: PhoneAccent, badge: u32| PhoneApp { label: label.into(), icon, accent, badge };
        let apps = vec![
            app("Players", ui::GANGS, PhoneAccent::Cyan, 0),
            app("Messages", ui::BRIEF, PhoneAccent::Pink, 3),
            app("Wallet", ui::CASH, PhoneAccent::Success, 0),
            app("Map", ui::MAP, PhoneAccent::Ocean, 0),
            app("Races", ui::RACING, PhoneAccent::Coral, 0),
            app("Team Match", ui::FLAG, PhoneAccent::Violet, 12),
            app("Friends", ui::STAR, PhoneAccent::Warning, 1),
            app("Settings", ui::SETTINGS, PhoneAccent::Violet, 0),
        ];
        let home = PhoneScreen::Home { apps, selected: 1 };
        v.push(("07p1-phone-home", phone(home.clone(), None, &["Enter\tOpen", "Backspace\tClose"]), vec![]));
        let person = |name: &str, id: u32, friend: bool| PhoneRow { text: name.into(), detail: format!("ID {id}"), kind: PhoneRowKind::Go, person: true, friend, avatar: None, ..Default::default() };
        let back = PhoneRow { text: "Back".into(), kind: PhoneRowKind::Back, ..Default::default() };
        let mut people = vec![back.clone()];
        for (i, (n, f)) in [("Kai", true), ("Remy", false), ("Nova", true), ("Lumi", false), ("Ivo", false), ("Alexandria The Great", true), ("Tide", false), ("Sam", false)].into_iter().enumerate() {
            people.push(person(n, 1201 + i as u32 * 37, f));
        }
        let players = PhonePage { title: "Players".into(), sub: "8 here".into(), icon: ui::GANGS, accent: PhoneAccent::Cyan, card: None, rows: people, selected: 3 };
        v.push(("07p2-phone-players", phone(PhoneScreen::Page(players), None, &["Enter\tOpen", "Backspace\tBack"]), vec![]));
        let wallet = PhonePage {
            title: "Wallet".into(),
            sub: "Cash and bank".into(),
            icon: ui::CASH,
            accent: PhoneAccent::Success,
            card: Some(PhoneCard::Wallet { cash: 12_450, bank: 1_250_000 }),
            rows: vec![
                back.clone(),
                PhoneRow { text: "Send money".into(), kind: PhoneRowKind::Go, ..Default::default() },
                PhoneRow { text: "Deposit all".into(), detail: "$12,450".into(), kind: PhoneRowKind::Do, ..Default::default() },
                PhoneRow { text: "Withdraw $500".into(), kind: PhoneRowKind::Do, ..Default::default() },
                PhoneRow { text: "Banks: open the map to find one".into(), kind: PhoneRowKind::Info, ..Default::default() },
            ],
            selected: 2,
        };
        v.push(("07p3-phone-wallet", phone(PhoneScreen::Page(wallet), None, &["Enter\tDo", "Backspace\tBack"]), vec![]));
        let msg = |n: &str, d: &str, f: bool| PhoneRow { text: n.into(), detail: d.into(), kind: PhoneRowKind::Go, person: true, friend: f, ..Default::default() };
        let messages = PhonePage {
            title: "Messages".into(),
            sub: "3 unread".into(),
            icon: ui::BRIEF,
            accent: PhoneAccent::Pink,
            card: None,
            rows: vec![back.clone(), msg("Kai", "2 new", true), msg("Remy", "now", false), msg("Lumi", "5 min", false), PhoneRow { text: "New message".into(), kind: PhoneRowKind::Do, ..Default::default() }, PhoneRow { text: "Clear all".into(), kind: PhoneRowKind::Danger, ..Default::default() }],
            selected: 1,
        };
        v.push(("07p4-phone-messages", phone(PhoneScreen::Page(messages), Some(PhoneCall { name: "Remy".into(), state: CallState::Talking, avatar: None, hints: vec![] }), &["Enter\tOpen", "Backspace\tBack"]), vec![]));
        let ring = PhoneCall { name: "Kai".into(), state: CallState::Incoming, avatar: None, hints: vec!["Y\tAnswer".into(), "X\tDecline".into()] };
        v.push(("07p5-phone-incoming-call", phone(home.clone(), Some(ring), &["Enter\tOpen", "Backspace\tClose"]), vec![]));
        v.push(("07p6-phone-calling", phone(home, Some(PhoneCall { name: "Alexandria The Great".into(), state: CallState::Calling, avatar: None, hints: vec!["X\tHang up".into()] }), &["Backspace\tClose"]), vec![]));
        let mut ar_people = vec![PhoneRow { text: "رجوع".into(), kind: PhoneRowKind::Back, ..Default::default() }];
        for (i, (n, f)) in [("سارة", true), ("Kai", false), ("نورة", true), ("عمر", false), ("Remy", false), ("خالد", true)].into_iter().enumerate() {
            ar_people.push(person(n, 1201 + i as u32 * 37, f));
        }
        ar_people.push(PhoneRow { text: "خروج".into(), kind: PhoneRowKind::Danger, ..Default::default() });
        let ar_players = PhonePage { title: "اللاعبون".into(), sub: "6 هنا".into(), icon: ui::GANGS, accent: PhoneAccent::Cyan, card: None, rows: ar_people, selected: 2 };
        v.push(("ar-07p7-phone-players", phone(PhoneScreen::Page(ar_players), None, &["Enter\tOpen", "Backspace\tBack"]), vec![]));
        let ar_wallet = PhonePage {
            title: "المحفظة".into(),
            sub: "النقود والبنك".into(),
            icon: ui::CASH,
            accent: PhoneAccent::Success,
            card: Some(PhoneCard::Wallet { cash: 12_450, bank: 1_250_000 }),
            rows: vec![PhoneRow { text: "رجوع".into(), kind: PhoneRowKind::Back, ..Default::default() }, PhoneRow { text: "إرسال المال".into(), kind: PhoneRowKind::Go, ..Default::default() }],
            selected: 1,
        };
        v.push(("ar-07p8-phone-wallet-call", phone(PhoneScreen::Page(ar_wallet), Some(PhoneCall { name: "سارة".into(), state: CallState::Incoming, avatar: None, hints: vec!["Y\tAnswer".into(), "X\tDecline".into()] }), &["Enter\tOpen"]), vec![]));
        v
    }

    /// Made-up 16:9 news picture (raw RGBA, the size the news feed would send): a dusk sky,
    /// a sun and road stripes.
    fn news_picture() -> Vec<u8> {
        use crate::icons::{NEWS_IMAGE_H as H, NEWS_IMAGE_W as W};
        let mut px = Vec::with_capacity((W * H * 4) as usize);
        for y in 0..H {
            for x in 0..W {
                let t = y as f32 / H as f32;
                let mut c = [lerp(40.0, 255.0, t * t), lerp(20.0, 90.0, t), lerp(90.0, 140.0, t)];
                let d = ((x as f32 - 330.0).powi(2) + (y as f32 - 170.0).powi(2)).sqrt();
                if d < 70.0 && y < 190 && !((y / 9) % 2 == 1 && y > 140) {
                    c = [255.0, lerp(220.0, 120.0, (y as f32 - 100.0).max(0.0) / 90.0), 120.0];
                }
                if y >= 190 {
                    c = [30.0, 14.0, 48.0];
                    let lane = (x as f32 - 256.0) / (y as f32 - 170.0);
                    if (lane.abs() * 20.0).fract() < 0.08 {
                        c = [255.0, 111.0, 163.0];
                    }
                }
                px.extend([c[0] as u8, c[1] as u8, c[2] as u8, 255]);
            }
        }
        px
    }

    fn news() -> NewsFeed {
        let item = |date: &str, title: &str, lines: &[&str], image: Option<u32>| NewsItem { date: date.into(), title: title.into(), lines: lines.iter().map(|l| (*l).to_owned()).collect(), image };
        NewsFeed {
            installed: "0.20.0".into(),
            latest: "0.20.0".into(),
            items: vec![
                item("Dec 14", "One menu for everything", &["Online, Co-op Story and Me right on the home page", "One Server Browser for every server, Co-op ones marked"], Some(crate::icons::NEWS_IMAGE_KEY)),
                item("Nov 28", "Server restarts you can see coming", &["A countdown for everyone, then you rejoin on your own"], None),
                item("Nov 10", "Car radio and shared weather", &["Everyone hears the same station in your car"], None),
            ],
            error: String::new(),
        }
    }

    /// The 0.20.0 menus, round two: hero cards and the two-pane Server Browser.
    fn proposal_screens() -> Vec<(&'static str, UiState)> {
        let tile = |id: &str, icon: u8, label: &str, target: &str, detail: &str| MenuItem::submenu(id, format!("{}{label}", ic(icon)), target).with_detail(detail);
        let home = MenuPage::new(
            "root",
            "Main Menu",
            vec![
                tile("online", ui::MAP, "Online", "online", "Free roam with everyone on a server").with_chip("6 servers", 4),
                tile("coop", ui::GANGS, "Co-op Story", "coop", "Play the story together, as Jason, Lucia or you").with_chip("Chapter 1", 3),
                tile("me", ui::PERSON, "Me", "me", "Your character, friends and account").with_chip("3 friends on", 0),
                tile("settings", ui::SETTINGS, "Settings", "settings", "Keys, sound, voice"),
                tile("about", ui::HELP, "About", "about", "Version and credits"),
            ],
        )
        .with_hero();
        let online = MenuPage::new(
            "online",
            "Online",
            vec![
                tile("browser", ui::MAP, "Server Browser", "browser", "Every server in one list, sorted your way").with_chip("6 online", 4),
                tile("join", ui::LOCATION, "Join by Link", "join", "Paste a friend's link or an address"),
                tile("host", ui::FLAG, "Host a Game", "host", "Friends join you, your IP stays hidden"),
                tile("host_rules", ui::RACING, "Host Rules", "host_rules", "PvP, duels, world"),
            ],
        )
        .with_hero();
        let coop = MenuPage::new(
            "coop",
            "Co-op Story",
            vec![
                tile("story_char", ui::PERSON, "Who do you play?", "story_char", "Jason, Lucia or your own character").with_chip("Jason", 3),
                tile("browser", ui::MAP, "Server Browser", "browser", "The same list, Co-op servers are marked"),
                tile("host_coop", ui::FLAG, "Host Co-op", "host_coop", "Your story, friends join you").with_chip("Up to 6", 4),
                tile("join", ui::LOCATION, "Join by Link", "join", "Link or address"),
                tile("coop_help", ui::HELP, "How Co-op Works", "coop_help", "Who saves, who leads"),
            ],
        )
        .with_hero();
        let story = MenuPage::new(
            "story_char",
            "Who do you play?",
            vec![
                tile("as_jason", ui::PERSON, "Jason", "story_char", "Nobody plays him yet. Pick him and the story follows you.").with_chip("Free", 0),
                tile("as_lucia", ui::PERSON, "Lucia", "story_char", "Kai plays her in this story.").with_chip("Taken by Kai", 1).with_enabled(false),
                tile("as_mine", ui::STAR, "My Character", "story_char", "Your own look, helping Jason and Lucia.").with_chip("Always free", 0),
            ],
        )
        .with_hero();
        let story = MenuPage { enter_hint: Some("Play as".into()), ..story };
        let me = MenuPage::new(
            "me",
            "Me",
            vec![
                tile("profile", ui::PERSON, "Character", "profile", "Street Vendor. Change your look").with_chip("Online", 4),
                tile("friends", ui::STAR, "Friends", "friends", "Codes, requests, who is playing").with_chip("3 on", 0),
                tile("account", ui::SHIELD, "Account", "account", "Signed in as Nova").with_chip("Signed in", 0),
            ],
        )
        .with_hero();
        let in_online = MenuPage::new(
            "root",
            "Sunset Drive Free Roam",
            vec![
                tile("tools", ui::RACING, "Tools", "tools", "Weapons, cars, waypoint, teleport"),
                tile("players", ui::GANGS, "Players", "players", "Who is here, whisper, duel").with_chip("12 here", 4),
                tile("me", ui::PERSON, "Me", "me", "Your character, friends and account"),
                tile("switch", ui::ARROW, "Switch to Co-op", "coop", "Leave and pick a story game"),
                tile("settings", ui::SETTINGS, "Settings", "settings", "Keys, sound, voice"),
                tile("leave", ui::QUIT, "Leave", "root", "Back to your own game"),
            ],
        )
        .with_hero();
        let in_coop = MenuPage::new(
            "root",
            "Kai's Story",
            vec![
                tile("story_char", ui::PERSON, "Story Character", "story_char", "Switch between Jason, Lucia and yours").with_chip("You: Jason", 3),
                tile("players", ui::GANGS, "Players", "players", "Who plays whom in this story").with_chip("3 here", 4),
                tile("switch", ui::ARROW, "Switch to Online", "online", "Leave and pick a free roam server"),
                tile("settings", ui::SETTINGS, "Settings", "settings", "Keys, sound, voice"),
                tile("leave", ui::QUIT, "Leave", "root", "Back to your own game"),
            ],
        )
        .with_hero();
        let browser = MenuPage::new("browser", "Server Browser", vec![]).with_max_visible_rows(8).with_split();

        let det = |coop: bool, desc: &str, tags: &[&str], reason: &str, uptime: &str| ServerDetails {
            coop,
            description: desc.into(),
            tags: tags.iter().map(|t| (*t).to_owned()).collect(),
            reason: reason.into(),
            uptime: uptime.into(),
            ..ServerDetails::default()
        };
        let servers = vec![
            ServerEntry::new("Sunset Drive Free Roam", "https://sunset-drive.trycloudflare.com", 12, 32, 38).with_host_name("Nova").with_uses_tunnel(true).with_mp_version("0.20.0").with_region("EU-West").with_badge("Compatible", 0)
                .with_details(ServerDetails { website: "sunset-drive.example.org".into(), ..det(false, "Relaxed free roam on the coast. Races at the pier every evening, no griefing, friendly staff.", &["freeroam", "chill", "racing"], "Compatible", "2 d 5 h") }),
            ServerEntry::new("Kai's Story", "https://kai-story.trycloudflare.com", 3, 6, 54).with_host_name("Kai").with_uses_tunnel(true).with_mp_version("0.20.0").with_badge("Compatible", 0)
                .with_details(det(true, "Chapter 1 with friends. Jason is still free, Lucia is taken. We play most evenings.", &["coop", "chill"], "Compatible", "5 h 12 min")),
            ServerEntry::new("Ocean Beach Racing", "203.0.113.5:27460", 6, 8, 92).with_host_name("Remy").with_mp_version("0.20.0").with_region("US-East").with_badge("Password", 2)
                .with_details(ServerDetails { password: true, mods_count: 2, website: "oceanbeach.example.net".into(), ..det(false, "Street races and drift nights. Ask for the password on our page.", &["racing", "drift"], "Needs the server's password", "1 d 2 h") }),
            ServerEntry::new("Night Market Roleplay", "198.51.100.2:27460", 16, 16, 140).with_host_name("Lumi").with_mp_version("0.20.0").with_is_full(true).with_badge("Full", 2)
                .with_details(ServerDetails { requires_account: true, cannot_join: true, ..det(false, "Serious roleplay downtown. Apply for an account first.", &["roleplay"], "Server is full (16/16)", "6 d 1 h") }),
            ServerEntry::new("Harbor Duels 1v1", "https://harbor-duels.trycloudflare.com", 3, 10, 0).with_host_name("Ivo").with_uses_tunnel(true).with_mp_version("0.19.0").with_badge("Older server", 1)
                .with_details(ServerDetails { ping_note: "measuring...".into(), ..det(false, "", &["duel", "pvp"], "Server is older (v0.19.0): weapon attachments do not work", "3 h 40 min") }),
            ServerEntry::new("Palm Grove Cruise", "192.0.2.44:27460", 1, 8, 230).with_host_name("Teo").with_mp_version("0.20.0").with_region("ASIA").with_badge("Compatible", 0)
                .with_details(det(false, "Slow cruising and car meets.", &["chill"], "Compatible", "40 min")),
        ];
        const SORTS: [&str; 4] = ["Best ping", "Worst ping", "Most players", "Fewest players"];
        let state = |pages: Vec<MenuPage>, open: &str, sel: usize, sort: usize, filters: &str| {
            let mut st = UiState::new();
            let mut m = Menu::new(pages);
            let mut list = servers.clone();
            match sort {
                0 => list.sort_by_key(|s| if s.ping_ms == 0 { u32::MAX } else { s.ping_ms }),
                2 => list.sort_by_key(|s| std::cmp::Reverse(s.players)),
                _ => {}
            }
            let n = list.len();
            m.set_servers(list);
            if let Some(p) = m.page_mut("browser") {
                let tools = vec![
                    MenuItem::choice("browser_sort", format!("{}Sort", ic(ui::ARROW)), SORTS.iter().map(|s| (*s).to_owned()).collect(), sort),
                    MenuItem::submenu("browser_filters", format!("{}Filters", ic(ui::SETTINGS)), "browser_filters").with_detail(filters),
                    MenuItem::label("browser_status", format!("{n} servers"), ""),
                ];
                p.items[0].label = format!("{}Refresh", ic(ui::PROGRESS));
                p.items.splice(1..1, tools);
            }
            m.news = news();
            m.open_menu();
            st.menu = m;
            if open != "root" {
                st.menu.push_page(open);
            }
            if let Some(p) = st.menu.current_page_mut() {
                p.selected = sel;
                p.sync_scroll();
            }
            st.set_hud(Hud::new("", "Vice Link 0.20.0"));
            st
        };
        let all = || vec![home.clone(), online.clone(), coop.clone(), story.clone(), me.clone(), browser.clone()];
        // Browser items: 0 Refresh, 1 Sort, 2 Filters, 3 status, 4.. servers.
        let mut v = vec![
            ("v01-home", state(all(), "root", 0, 0, "")),
            ("v02-online", state(all(), "online", 0, 0, "")),
            ("v03-coop", state(all(), "coop", 0, 0, "")),
            ("v04-who-do-you-play", state(all(), "story_char", 0, 0, "")),
            ("v05-me", state(all(), "me", 1, 0, "")),
            ("v06-browser-news", state(all(), "browser", 0, 0, "")),
        ];
        let mut fallback = state(all(), "browser", 0, 0, "");
        fallback.menu.news = NewsFeed {
            installed: "0.20.0".into(),
            latest: String::new(),
            items: vec![NewsItem { date: "This version".into(), title: "Vice Link 0.20.0".into(), lines: ["One menu for Online, Co-op Story and Me", "One Server Browser for every server, Co-op ones marked", "Sort by ping or players, filters on top", "Everything about a server on the right before you join", "Locked servers ask for the password when you join", "Pick Jason, Lucia or your own character in Co-op"].iter().map(|l| (*l).to_owned()).collect(), image: None }],
            error: "No answer from the news server. Showing what came with this version.".into(),
        };
        v.push(("v07-browser-news-fallback", fallback));
        // Best ping first: Sunset 38, Kai 54, Ocean 92, Night 140, Palm 230, Harbor (measuring).
        v.push(("v08-browser-coop-selected", state(all(), "browser", 5, 0, "")));
        v.push(("v09-browser-locked-selected", state(all(), "browser", 6, 0, "Hide empty")));
        v.push(("v10-browser-sorted-by-players", state(all(), "browser", 4, 2, "")));
        let mut live = state(vec![in_online, online.clone(), coop.clone(), me.clone()], "root", 0, 0, "");
        live.set_hud(Hud::new("", "Vice Link 0.20.0").with_ping(Some(38)).with_status(live_pill()));
        v.push(("v11-in-online-game", live));
        let mut live = state(vec![in_coop, online, coop, story, me], "root", 0, 0, "");
        live.set_hud(Hud::new("", "Vice Link 0.20.0").with_ping(Some(54)).with_status(StatusPill { state: PillState::Live, title: "Kai's Story".into(), players: Some((3, 6)), hosting: Some(false), elapsed_s: Some(912), event: None }));
        v.push(("v12-in-coop-game", live));
        v
    }

    #[test]
    fn menu_proposal_fits_the_quad_budget() {
        let atlas = FontAtlas::builtin();
        for (name, state) in proposal_screens() {
            let out = crate::layout::build_layout(&state, &atlas, 1920, 1080);
            assert!(out.quads.len() < crate::quad::MAX_QUADS, "{name}: {} quads", out.quads.len());
        }
    }

    #[test]
    #[ignore = "writes PNG previews; run with --ignored"]
    fn render_menu_proposal() {
        let dir = std::path::PathBuf::from(std::env::var("VICELINK_PREVIEW_DIR").unwrap_or_else(|_| "target/ui-previews".into()));
        std::fs::create_dir_all(&dir).expect("preview dir");
        let icons = std::env::var("VICELINK_PREVIEW_ICONS").ok().and_then(|p| std::fs::read(p).ok()).and_then(|b| IconAtlas::parse(&b));
        crate::icons::set_icon_atlas(IconAtlas::with_banner(icons).with_news_image(&news_picture()).expect("news picture size"));
        let icon_atlas = crate::icons::icon_atlas();
        let atlas = FontAtlas::default_for_platform();
        for (name, state) in proposal_screens() {
            let out = crate::layout::build_layout(&state, &atlas, 1920, 1080);
            assert!(out.quads.len() < crate::quad::MAX_QUADS, "{name}");
            println!("{name}: {} quads", out.quads.len());
            let mut c = Canvas::scene(1920, 1080);
            c.draw(&out.quads, &atlas, icon_atlas.as_deref());
            std::fs::write(dir.join(format!("{name}.png")), c.png()).expect("write png");
        }
    }

    /// Renders every screen to PNG (run on demand; see the module docs).
    #[test]
    #[ignore = "writes PNG previews; run with --ignored"]
    fn render_ui_previews() {
        let dir = std::path::PathBuf::from(std::env::var("VICELINK_PREVIEW_DIR").unwrap_or_else(|_| "target/ui-previews".into()));
        std::fs::create_dir_all(&dir).expect("preview dir");
        let icons = std::env::var("VICELINK_PREVIEW_ICONS").ok().and_then(|p| std::fs::read(p).ok()).and_then(|b| IconAtlas::parse(&b));
        crate::icons::set_icon_atlas(IconAtlas::with_banner(icons));
        let icon_atlas = crate::icons::icon_atlas();
        let atlas = FontAtlas::default_for_platform();
        let (w, h) = std::env::var("VICELINK_PREVIEW_SIZE").ok().and_then(|s| s.split_once('x').and_then(|(a, b)| Some((a.parse().ok()?, b.parse().ok()?)))).unwrap_or((1920u32, 1080u32));
        for (name, state, plates) in screens() {
            crate::i18n::set_arabic(name.starts_with("ar-"));
            let out = crate::layout::build_layout(&state, &atlas, w, h);
            assert!(out.quads.len() <= crate::quad::MAX_QUADS, "{name}");
            let mut c = Canvas::scene(w, h);
            c.draw(&build_nameplate_quads(&plates, &atlas, w, h, crate::nameplates::MAX_NAMEPLATE_QUADS), &atlas, icon_atlas.as_deref());
            c.draw(&out.quads, &atlas, icon_atlas.as_deref());
            std::fs::write(dir.join(format!("{name}.png")), c.png()).expect("write png");
            println!("{name}: {} quads", out.quads.len());
            if name.starts_with("07") {
                // The money HUD over a bright daytime sky too.
                let mut c = Canvas { w, h, px: vec![[0.80, 0.87, 0.95]; (w * h) as usize] };
                c.draw(&out.quads, &atlas, icon_atlas.as_deref());
                std::fs::write(dir.join(format!("{name}-bright-sky.png")), c.png()).expect("write png");
            }
        }
    }

    #[test]
    fn png_checksums_and_layout_are_standard() {
        assert_eq!(crc32(b"IEND"), 0xAE42_6082);
        assert_eq!(adler32(b"Wikipedia"), 0x11E6_0398);
        let png = encode_png_rgb(1, 1, &[0, 255, 0, 0]);
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(&png[png.len() - 8..png.len() - 4], b"IEND");
    }

    #[test]
    fn rasterizer_matches_the_shader_shapes() {
        let atlas = FontAtlas::builtin();
        let white = atlas.white_uv();
        let mut c = Canvas { w: 40, h: 40, px: vec![[0.0; 3]; 1600] };
        let at = |c: &Canvas, x: u32, y: u32| c.px[(y * 40 + x) as usize][0];
        // Rounded rect: centre filled, the very corner left empty.
        c.draw(&[QuadInstance::rounded_rect(0.0, 0.0, 20.0, 20.0, 8.0, white, Rgba::new(255, 255, 255, 255))], &atlas, None);
        assert!(at(&c, 10, 10) > 0.99);
        assert!(at(&c, 0, 0) < 0.01);
        // Outline: edge lit, centre empty.
        let o = QuadInstance::shape(20.0, 0.0, 20.0, 20.0, 4.0, FLAG_OUTLINE, 1.0, 0.0, Rgba::new(255, 255, 255, 255), Rgba::default());
        c.draw(&[o], &atlas, None);
        assert!(at(&c, 30, 0) > 0.9 && at(&c, 30, 10) < 0.01);
        // Soft shadow: strong inside, fading to nothing at the quad edge.
        let s = QuadInstance::shape(0.0, 20.0, 20.0, 20.0, 4.0, FLAG_SOFT, 0.0, 6.0, Rgba::new(255, 255, 255, 255), Rgba::default());
        c.draw(&[s], &atlas, None);
        assert!(at(&c, 10, 30) > 0.85 && at(&c, 0, 30) < 0.05, "{} {}", at(&c, 10, 30), at(&c, 0, 30));
        // Gradient: top colour at the top, bottom colour at the bottom.
        let g = QuadInstance::shape(20.0, 20.0, 20.0, 20.0, 0.0, FLAG_GRADIENT, 0.0, 0.0, Rgba::new(255, 0, 0, 255), Rgba::new(0, 0, 0, 255));
        c.draw(&[g], &atlas, None);
        assert!(at(&c, 30, 20) > 0.9 && at(&c, 30, 39) < 0.1);
    }

    /// 0.24.0: the sideways gradient runs left to right, and a slanted quad's top leans right.
    #[test]
    fn sideways_gradient_and_slant() {
        let atlas = FontAtlas::builtin();
        let mut c = Canvas { w: 80, h: 40, px: vec![[0.0; 3]; 3200] };
        let g = QuadInstance::shape(0.0, 0.0, 40.0, 10.0, 0.0, FLAG_GRADIENT | FLAG_GRADIENT_H, 0.0, 0.0, Rgba::new(255, 0, 0, 255), Rgba::new(0, 0, 255, 255));
        c.draw(&[g], &atlas, None);
        let (l, r) = (c.px[(5 * 80 + 1) as usize], c.px[(5 * 80 + 38) as usize]);
        assert!(l[0] > 0.9 && l[2] < 0.1 && r[2] > 0.9 && r[0] < 0.1, "red on the left, blue on the right: {l:?} {r:?}");
        let mut c = Canvas { w: 80, h: 40, px: vec![[0.0; 3]; 3200] };
        let s = QuadInstance::shape(30.0, 0.0, 20.0, 40.0, 0.0, FLAG_GRADIENT | FLAG_GRADIENT_H | FLAG_SKEW, 0.0, 0.0, Rgba::new(255, 255, 255, 255), Rgba::new(255, 255, 255, 255));
        c.draw(&[s], &atlas, None);
        let lean = (20.0 * SKEW_TAN).round() as u32;
        assert!(c.px[(1 * 80 + 30 + lean + 1) as usize][0] > 0.9, "the top leans right");
        assert!(c.px[(1 * 80 + 31) as usize][0] < 0.1, "nothing left of the top");
        assert!(c.px[(38 * 80 + 30 - lean + 1) as usize][0] > 0.9, "the bottom leans left");
    }
}
