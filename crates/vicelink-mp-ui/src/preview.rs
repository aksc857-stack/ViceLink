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
use crate::quad::{FLAG_GRADIENT, FLAG_ICON, FLAG_OUTLINE, FLAG_ROUNDED, FLAG_SOFT, FLAG_TEXT_SHADOW, QuadInstance, Rgba, SHAPE_FLAGS};
use crate::renderer::DEFAULT_SHADOW_ALPHA;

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
        let x0 = (x - 0.5).ceil().max(0.0) as u32;
        let y0 = (y - 0.5).ceil().max(0.0) as u32;
        let x1 = ((x + w - 0.5).ceil().max(0.0) as u32).min(self.w);
        let y1 = ((y + h - 0.5).ceil().max(0.0) as u32).min(self.h);
        let half = [w * 0.5, h * 0.5];
        for py in y0..y1 {
            for px in x0..x1 {
                let local = [px as f32 + 0.5 - x, py as f32 + 0.5 - y];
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
                        let k = (local[1] / (h).max(1.0)).clamp(0.0, 1.0);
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
        hud.set_hud(h);
        let plates = vec![
            NameplateEntry { label: "Kai".into(), x_by_aspect: -0.35, ndc_y: 0.05, dist_m: 12.0, health_pct: Some(82), friend: true },
            NameplateEntry { label: "Remy".into(), x_by_aspect: 0.55, ndc_y: 0.12, dist_m: 20.0, health_pct: Some(34), friend: false },
            NameplateEntry { label: "Lumi".into(), x_by_aspect: 0.1, ndc_y: 0.2, dist_m: 30.0, health_pct: None, friend: false },
        ];
        v.push(("07-hud-live", hud, plates));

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
            Some(DeathCard { headline: "Killed by Kai".into(), weapon: "Pistol \u{00B7} 24 m".into(), footer: "Back as Street Vendor".into(), progress_permille: Some(400), seconds_left: 3, alpha: 255, calm: false }),
            None,
        ));
        v.push(("09-death-card", death, vec![]));

        let mut duel = UiState::new();
        duel.set_hud(Hud::new("", "Vice Link 0.17.1").with_duel(
            Some(DuelHud {
                invite: Some(DuelInviteCard { from: "Kai".into(), first_to: 10, minutes: 15, teleport: false, accept_key: "Y".into(), decline_key: "N".into(), left_permille: 620, seconds_left: 12 }),
                score: Some(DuelScoreBar { me: "Nova".into(), them: "Remy".into(), my_kills: 6, their_kills: 4, first_to: 10, secs_left: Some(312) }),
                big: None,
                reason: String::new(),
                warning: Some("RETURN TO THE ARENA  7".into()),
            }),
            None,
        ));
        v.push(("10-duel-invite-and-score", duel, vec![]));

        let mut win = UiState::new();
        win.set_hud(Hud::new("", "Vice Link 0.17.1").with_duel(
            Some(DuelHud { invite: None, score: None, big: Some(DuelBig { text: "VICTORY".into(), sub: "Nova  10 - 7  Remy".into(), tone: DuelTone::Good, phase_permille: 400 }), reason: "first to 10".into(), warning: None }),
            None,
        ));
        v.push(("11-duel-victory", win, vec![]));

        let mut fight = UiState::new();
        fight.set_hud(Hud::new("", "").with_duel(Some(DuelHud { big: Some(DuelBig { text: "3".into(), sub: String::new(), tone: DuelTone::Pink, phase_permille: 300 }), ..DuelHud::default() }), None));
        v.push(("12-duel-countdown", fight, vec![]));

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
        v
    }

    /// The 0.20.0 menu proposal (Online / Co-op Story / Me), drawn with today's widgets only.
    fn proposal_screens() -> Vec<(&'static str, UiState)> {
        let tile = |id: &str, icon: u8, label: &str, target: &str, detail: &str| MenuItem::submenu(id, format!("{}{label}", ic(icon)), target).with_detail(detail);
        let sec = |id: &str, icon: u8, title: &str| MenuItem::label(id, format!("{}{title}", ic(icon)), "");
        let go = |id: &str, icon: u8, label: &str, target: &str, detail: &str| MenuItem::submenu(id, format!("{}{label}", ic(icon)), target).with_detail(detail);
        let home = MenuPage::new(
            "root",
            "Main Menu",
            vec![
                tile("online", ui::MAP, "Online", "online", "Free roam with everyone"),
                tile("coop", ui::GANGS, "Co-op Story", "coop", "Jason and Lucia together"),
                tile("me", ui::PERSON, "Me", "me", "Character, friends"),
                tile("settings", ui::SETTINGS, "Settings", "settings", "Keys, sound, voice"),
                tile("about", ui::HELP, "About", "about", "Version and credits"),
            ],
        )
        .with_tiles();
        let online = MenuPage::new(
            "online",
            "Online",
            vec![
                sec("sec_play", ui::MAP, "Play"),
                go("browser", ui::MAP, "Server Browser", "browser", "Every server, Co-op ones marked"),
                go("join", ui::LOCATION, "Join by Link", "join", "Link or address"),
                sec("sec_host", ui::FLAG, "Host"),
                go("host", ui::FLAG, "Host a Free Roam Game", "host", "Friends join you"),
                go("host_rules", ui::RACING, "Host Rules", "host_rules", "PvP, duels, world"),
            ],
        )
        .with_wide(true);
        let coop = MenuPage::new(
            "coop",
            "Co-op Story",
            vec![
                sec("sec_who", ui::PERSON, "Play as"),
                go("story_char", ui::PERSON, "Story Character", "story_char", "Jason \u{00B7} Kai plays Lucia"),
                sec("sec_play", ui::GANGS, "Play"),
                go("browser", ui::MAP, "Server Browser", "browser", "Same list, Co-op servers marked"),
                go("join", ui::LOCATION, "Join by Link", "join", "Link or address"),
                go("host_coop", ui::FLAG, "Host a Co-op Game", "host_coop", "Up to 6 players"),
                MenuItem::label("coop_note", format!("{}Your story", ic(ui::BRIEF)), "Chapter 1: only Jason so far"),
            ],
        )
        .with_wide(true);
        let story = MenuPage::new(
            "story_char",
            "Who do you play?",
            vec![
                tile("as_jason", ui::PERSON, "Jason", "story_char", "Free, pick to play him"),
                tile("as_lucia", ui::PERSON, "Lucia", "story_char", "Kai plays her"),
                tile("as_mine", ui::STAR, "My Character", "story_char", "Help with your own look"),
            ],
        )
        .with_tiles();
        let me = MenuPage::new(
            "me",
            "Me",
            vec![
                sec("sec_char", ui::PERSON, "Character"),
                go("profile", ui::PERSON, "Online Character", "profile", "Street Vendor \u{00B7} change look"),
                sec("sec_friends", ui::STAR, "Friends"),
                go("friends", ui::STAR, "Friends", "friends", "3 online"),
                sec("sec_account", ui::SHIELD, "Account"),
                go("account", ui::SHIELD, "Account", "account", "Signed in as Nova"),
            ],
        )
        .with_wide(true);
        let in_online = MenuPage::new(
            "root",
            "Sunset Drive Free Roam",
            vec![
                tile("tools", ui::RACING, "Tools", "tools", "Weapons, cars, waypoint"),
                tile("players", ui::GANGS, "Players", "players", "12 here"),
                tile("me", ui::PERSON, "Me", "me", "Character, friends"),
                tile("switch", ui::ARROW, "Switch to Co-op", "coop", "Leave and pick a story game"),
                tile("settings", ui::SETTINGS, "Settings", "settings", "Keys, sound, voice"),
                tile("leave", ui::QUIT, "Leave", "root", "Back to your game"),
            ],
        )
        .with_tiles();
        let in_coop = MenuPage::new(
            "root",
            "Kai's Story",
            vec![
                tile("story_char", ui::PERSON, "Story Character", "story_char", "You are Jason"),
                tile("players", ui::GANGS, "Players", "players", "3 here"),
                tile("switch", ui::ARROW, "Switch to Online", "online", "Leave and pick a server"),
                tile("settings", ui::SETTINGS, "Settings", "settings", "Keys, sound, voice"),
                tile("leave", ui::QUIT, "Leave", "root", "Back to your game"),
            ],
        )
        .with_tiles();
        let browser = MenuPage::new("browser", "Server Browser", vec![MenuItem::action("browser_refresh", "Refresh")]).with_max_visible_rows(12).with_wide(true);
        let state = |pages: Vec<MenuPage>, open: &str, sel: usize| {
            let mut st = UiState::new();
            let mut m = Menu::new(pages);
            m.set_servers(vec![
                ServerEntry::new("Sunset Drive Free Roam", "https://sunset.trycloudflare.com", 12, 32, 38).with_host_name("Nova").with_uses_tunnel(true).with_mp_version("0.20.0").with_badge("Can join", 0),
                ServerEntry::new("Kai's Story", "https://kai.trycloudflare.com", 3, 6, 54).with_host_name("Kai").with_uses_tunnel(true).with_mp_version("0.20.0").with_badge("Co-op \u{00B7} Can join", 0),
                ServerEntry::new("Ocean Beach Racing", "203.0.113.5:27460", 6, 8, 92).with_host_name("Remy").with_mp_version("0.20.0").with_badge("Password", 2),
                ServerEntry::new("Night Market Roleplay", "198.51.100.2:27460", 16, 16, 140).with_host_name("Lumi").with_is_full(true).with_mp_version("0.20.0").with_badge("Full", 2),
            ]);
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
        let mut v = vec![
            ("p1-home", state(all(), "root", 0)),
            ("p2-online", state(all(), "online", 1)),
            ("p3-coop", state(all(), "coop", 1)),
            ("p4-who-do-you-play", state(all(), "story_char", 0)),
            ("p5-me", state(all(), "me", 1)),
            ("p6-one-server-browser", state(all(), "browser", 2)),
        ];
        let mut live = state(vec![in_online, online.clone(), coop.clone(), me.clone()], "root", 0);
        live.set_hud(hud_base());
        v.push(("p7-in-online-game", live));
        let mut live = state(vec![in_coop, online, coop, story, me], "root", 0);
        live.set_hud(Hud::new("", "Vice Link 0.20.0").with_ping(Some(54)).with_status(StatusPill { state: PillState::Live, title: "Kai's Story".into(), players: Some((3, 6)), hosting: Some(false), elapsed_s: Some(912), event: None }));
        v.push(("p8-in-coop-game", live));
        v
    }

    #[test]
    #[ignore = "writes PNG previews; run with --ignored"]
    fn render_menu_proposal() {
        let dir = std::path::PathBuf::from(std::env::var("VICELINK_PREVIEW_DIR").unwrap_or_else(|_| "target/ui-previews".into()));
        std::fs::create_dir_all(&dir).expect("preview dir");
        let icons = std::env::var("VICELINK_PREVIEW_ICONS").ok().and_then(|p| std::fs::read(p).ok()).and_then(|b| IconAtlas::parse(&b));
        crate::icons::set_icon_atlas(IconAtlas::with_banner(icons));
        let icon_atlas = crate::icons::icon_atlas();
        let atlas = FontAtlas::default_for_platform();
        for (name, state) in proposal_screens() {
            let out = crate::layout::build_layout(&state, &atlas, 1920, 1080);
            assert!(out.quads.len() <= crate::quad::MAX_QUADS, "{name}");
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
            let out = crate::layout::build_layout(&state, &atlas, w, h);
            assert!(out.quads.len() <= crate::quad::MAX_QUADS, "{name}");
            let mut c = Canvas::scene(w, h);
            c.draw(&build_nameplate_quads(&plates, &atlas, w, h, crate::nameplates::MAX_NAMEPLATE_QUADS), &atlas, icon_atlas.as_deref());
            c.draw(&out.quads, &atlas, icon_atlas.as_deref());
            std::fs::write(dir.join(format!("{name}.png")), c.png()).expect("write png");
            println!("{name}: {} quads", out.quads.len());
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
}
