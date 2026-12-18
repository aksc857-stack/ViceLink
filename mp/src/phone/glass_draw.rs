// SPDX-License-Identifier: GPL-3.0-or-later
//! The Vice Link phone on the game phone's glass (0.25.0 study, `game_phone_test` only).
//!
//! The game draws its phone's screen into a picture tied to the phone model in the hand
//! (`glass_watch`). Here the Vice Link phone's screen is drawn on the CPU (`phone_glass_rgba`),
//! put into the game's picture store as a texture, and drawn into that picture each frame with
//! the game's own script draw (`SET_TEXT_RENDER_ID` to the glass, one sprite, back to the
//! default). For the study the same sprite is also drawn small on the screen: if it shows there
//! but not on the glass, the lookup works and only the glass is in question.
//!
//! A new picture is made when the phone's screen changes (at most one a second, at most
//! `MOST_PICTURES` a session: each stays in the store until the game ends).

use std::sync::Mutex;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use vicelink_game::natives::Arg;
use vicelink_mp_ui::PhoneView;

use crate::sync::TickCtx;
use crate::sync::coop_scene::call;

const GUARD_DRAW: &str = "phone-glass-draw";
const GUARD_PICTURE: &str = "phone-glass-picture";
const SIDE: u32 = 512;
const MOST_PICTURES: u32 = 6;
const EVERY: Duration = Duration::from_secs(1);
/// The store has the picture within this, or the step gives up.
const INSERT_WAIT: Duration = Duration::from_secs(10);
/// Frames drawn before the draw counts as safe.
const PROVEN_AFTER: u32 = 120;

const SET_TEXT_RENDER_ID: u64 = 0x044C_3F40;
const DEFAULT_RENDER_ID: u64 = 0x03C0_9540;
/// `(u64 dictionary key, u32 texture hash, x, y, w, h, heading, r, g, b, a, u1, v1, u2, v2)`.
const DRAW_SPRITE_UV: u64 = 0x03C0_7B10;
const IS_TEXTURE_IN_DICT: u64 = 0x03C0_F1A0;
const DOES_TXD_EXIST: u64 = 0x044B_DB80;

static RENDERED: Mutex<Option<(u32, Vec<u8>)>> = Mutex::new(None);
static INSERTED: Mutex<Option<(u32, Result<(u64, u32), String>)>> = Mutex::new(None);

enum Stage {
    /// Waiting for a screen to draw.
    Idle,
    /// The CPU draws picture n.
    Rendering(u32),
    /// The script thread puts picture n into the store.
    Inserting(u32, Instant),
    Off,
}

pub(crate) struct GlassDraw {
    stage: Stage,
    made: u32,
    last: Option<(PhoneView, Instant)>,
    /// The picture drawn now: (dictionary key, texture hash).
    shown: Option<(u64, u32)>,
    frames: u32,
    guarded: bool,
}

impl Default for GlassDraw {
    fn default() -> Self {
        Self { stage: Stage::Idle, made: 0, last: None, shown: None, frames: 0, guarded: false }
    }
}

impl GlassDraw {
    /// Game thread, every frame.
    pub(crate) fn tick(&mut self, ctx: &TickCtx<'_>, out: &mut Vec<String>) {
        if ctx.game.is_none() || !crate::phone::apps::GAME_PHONE_TEST.load(Ordering::Relaxed) {
            return;
        }
        let Some(rt) = crate::phone::glass_watch::bound() else {
            if self.guarded {
                // Put away before the draw proved itself: a normal end, not a crash.
                crate::crash_guard::end(GUARD_DRAW);
                self.guarded = false;
            }
            return;
        };
        self.next_picture(ctx, out);
        if let Some(keys) = self.shown {
            self.draw(ctx, rt, keys, out);
        }
    }

    fn next_picture(&mut self, ctx: &TickCtx<'_>, out: &mut Vec<String>) {
        match self.stage {
            Stage::Off => {}
            Stage::Idle => {
                if self.made >= MOST_PICTURES {
                    return;
                }
                let now = Instant::now();
                let Some(view) = crate::phone::apps::glass_view(now) else { return };
                if self.last.as_ref().is_some_and(|(v, at)| *v == view || now.duration_since(*at) < EVERY) {
                    return;
                }
                let n = self.made + 1;
                self.last = Some((view.clone(), now));
                let spawned = std::thread::Builder::new().name("vicelink-glass".into()).spawn(move || {
                    let px = vicelink_mp_ui::preview::phone_glass_rgba(&view, SIDE);
                    *RENDERED.lock().unwrap_or_else(|e| e.into_inner()) = Some((n, px));
                });
                match spawned {
                    Ok(_) => self.stage = Stage::Rendering(n),
                    Err(e) => self.off(out, &format!("no thread to draw it: {e}")),
                }
            }
            Stage::Rendering(n) => {
                let Some((got, px)) = RENDERED.lock().unwrap_or_else(|e| e.into_inner()).take() else { return };
                if got != n {
                    return;
                }
                let name = format!("vicelink_phone_glass_{n}");
                // The hook was only ever made by the wallet: make it here too (once; false if off).
                let queued = crate::script_thread::ensure(ctx.title_base) && crate::script_thread::later(move |_| {
                    let r = crate::crash_guard::run(GUARD_PICTURE, || crate::phone::game_picture::insert_rgba(&name, SIDE, SIDE, &px))
                        .unwrap_or_else(|| Err("turned off after a crash".into()));
                    *INSERTED.lock().unwrap_or_else(|e| e.into_inner()) = Some((n, r));
                });
                if queued {
                    self.stage = Stage::Inserting(n, Instant::now());
                } else {
                    self.off(out, "the script thread is not followed");
                }
            }
            Stage::Inserting(n, since) => {
                let got = INSERTED.lock().unwrap_or_else(|e| e.into_inner()).take();
                match got {
                    Some((m, Ok((dict, tex)))) if m == n => {
                        self.made = n;
                        let in_dict = call(ctx, "native.is_texture_in_dict", IS_TEXTURE_IN_DICT, &[Arg::U64(dict), Arg::U32(tex)]).map(vicelink_game::natives::ret_bool);
                        let txd = call(ctx, "native.does_streamed_txd_exist", DOES_TXD_EXIST, &[Arg::U64(dict)]).map(vicelink_game::natives::ret_bool);
                        out.push(format!(
                            "[phone-glass] picture {n} of the Vice Link phone is in the game's store (key {dict:016x}, texture {tex:08x}; dictionary found: {txd:?}, texture in it: {in_dict:?})"
                        ));
                        self.shown = Some((dict, tex));
                        self.stage = Stage::Idle;
                    }
                    Some((m, Err(e))) if m == n => self.off(out, &format!("picture {n} not made: {e}")),
                    _ if since.elapsed() > INSERT_WAIT => self.off(out, &format!("picture {n}: the script thread did not take it within {} s", INSERT_WAIT.as_secs())),
                    _ => {}
                }
            }
        }
    }

    fn draw(&mut self, ctx: &TickCtx<'_>, rt: i32, (dict, tex): (u64, u32), out: &mut Vec<String>) {
        if self.frames == 0 && !self.guarded {
            if !crate::crash_guard::begin(GUARD_DRAW) {
                self.shown = None;
                self.off(out, "drawing on the glass turned off after a crash");
                return;
            }
            self.guarded = true;
            out.push(format!("[phone-glass] drawing the Vice Link phone on the glass (picture id {rt}), and small at the top left"));
        }
        let sprite = |x: f32, y: f32, w: f32, h: f32| {
            let args = [
                Arg::U64(dict),
                Arg::U32(tex),
                Arg::F32(x),
                Arg::F32(y),
                Arg::F32(w),
                Arg::F32(h),
                Arg::F32(0.0),
                Arg::I32(255),
                Arg::I32(255),
                Arg::I32(255),
                Arg::I32(255),
                Arg::F32(0.0),
                Arg::F32(0.0),
                Arg::F32(1.0),
                Arg::F32(1.0),
            ];
            call(ctx, "native.draw_sprite_uv", DRAW_SPRITE_UV, &args)
        };
        let back = call(ctx, "native.get_default_script_rendertarget_render_id", DEFAULT_RENDER_ID, &[]).map_or(0, vicelink_game::natives::ret_i32);
        let on_glass = call(ctx, "native.set_text_render_id", SET_TEXT_RENDER_ID, &[Arg::I32(rt)]).is_some() && sprite(0.5, 0.5, 1.0, 1.0).is_some();
        call(ctx, "native.set_text_render_id", SET_TEXT_RENDER_ID, &[Arg::I32(back)]);
        let on_screen = sprite(0.07, 0.22, 0.1, 0.2).is_some();
        if self.frames < PROVEN_AFTER {
            self.frames += 1;
            if self.frames == 1 {
                out.push(format!("[phone-glass] first frame: glass {on_glass}, screen {on_screen}, default render id {back}"));
            }
            if self.frames == PROVEN_AFTER {
                crate::crash_guard::end(GUARD_DRAW);
                self.guarded = false;
                out.push(format!("[phone-glass] drawn {PROVEN_AFTER} frames: safe"));
            }
        }
    }

    fn off(&mut self, out: &mut Vec<String>, why: &str) {
        self.stage = Stage::Off;
        out.push(format!("[phone-glass] stopped: {why}"));
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn bounds_are_sane() {
        assert!(super::MOST_PICTURES <= 8 && super::INSERT_WAIT.as_secs() <= 30 && super::PROVEN_AFTER > 0);
    }
}
