// SPDX-License-Identifier: GPL-3.0-or-later
//! The game's own phone, read only (0.25.0 probe): what we need to show the Vice Link phone on
//! its screen. Changes nothing in the game; every read runs under a crash marker.
//!
//! Logs, with `[phone-probe]`:
//! - the phone being taken out and put away (`IS_PED_RUNNING_MOBILE_PHONE_TASK`) and its model
//!   (`_GET_MOBILE_PHONE_MODEL_FOR_PED`);
//! - the objects near the player once it is out, and which one is the phone (its model);
//! - each control pressed while it is out, from a list of the phone's and the menus' controls;
//! - once, the first bytes of the render-target functions (allocate, free, bind to a model and
//!   their inner calls), to hook them safely later.

use std::time::{Duration, Instant};

use vicelink_game::natives::{self, Arg};
use vicelink_game::pools::{PoolIndex, PoolOffsets};

use crate::sync::TickCtx;
use crate::sync::coop_scene::{call, local_handle};

const GUARD: &str = "phone-probe";
const IS_PED_RUNNING_MOBILE_PHONE_TASK: u64 = 0x04BD_18B0;
const GET_MOBILE_PHONE_MODEL_FOR_PED: u64 = 0x04C1_8300;
const IS_CONTROL_PRESSED: u64 = 0x04BC_F600;
const GET_ENTITY_COORDS: u64 = natives::rva::GET_ENTITY_COORDS;
const GET_ENTITY_MODEL: u64 = natives::rva::GET_ENTITY_MODEL;
/// How often the phone's state is read while it is away.
const EVERY: Duration = Duration::from_millis(250);
/// The phone object is made a moment after the task starts.
const LOOK_AFTER: Duration = Duration::from_millis(700);
/// Objects this near the player are listed (metres).
const NEAR: f32 = 3.0;
const MOST_LISTED: usize = 24;

/// The functions whose first bytes are logged: (title offset, what).
const CODE: [(u64, &str); 7] = [
    (0x03C0_52D0, "native allocate render target"),
    (0x03C3_7740, "allocate render target, inner"),
    (0x03C0_6EF0, "native free render target"),
    (0x03C1_7F90, "native bind render target to a model"),
    (0x03C2_1A80, "bind render target, inner"),
    (0x0260_C980, "texture lookup"),
    (0x0261_5F50, "render target allocation"),
];

const CONTROLS: [&[u8]; 24] = [
    b"input_phone",
    b"input_cellphone_up",
    b"input_cellphone_down",
    b"input_cellphone_left",
    b"input_cellphone_right",
    b"input_cellphone_select",
    b"input_cellphone_cancel",
    b"input_cellphone_option",
    b"input_cellphone_extra_option",
    b"input_cellphone_scroll_forward",
    b"input_cellphone_scroll_backward",
    b"input_cellphone_camera_focus_lock",
    b"input_cellphone_camera_grid",
    b"input_cellphone_camera_selfie",
    b"input_cellphone_camera_dof",
    b"input_cellphone_camera_expression",
    b"input_frontend_up",
    b"input_frontend_down",
    b"input_frontend_left",
    b"input_frontend_right",
    b"input_frontend_accept",
    b"input_frontend_cancel",
    b"input_frontend_pause",
    b"input_frontend_select",
];

#[derive(Default)]
pub(crate) struct Probe {
    next: Option<Instant>,
    out_since: Option<Instant>,
    looked: bool,
    model: u32,
    code_logged: bool,
    held: u32,
    objects: Option<PoolIndex>,
}

impl Probe {
    /// Game thread, every frame. Lines for the log.
    pub(crate) fn tick(&mut self, ctx: &TickCtx<'_>, out: &mut Vec<String>) {
        if ctx.game.is_none() || !crate::phone::apps::live() {
            return;
        }
        let _ = crate::crash_guard::run(GUARD, || self.step(ctx, out));
    }

    fn step(&mut self, ctx: &TickCtx<'_>, out: &mut Vec<String>) {
        if !self.code_logged {
            self.code_logged = true;
            for (rva, what) in CODE {
                let mut b = [0u8; 32];
                let at = ctx.title_base as usize + rva as usize;
                if crate::phone::pool::copy(at, &mut b) {
                    out.push(format!("[phone-probe] code {what} title+{rva:#x}: {}", hex(&b)));
                } else {
                    out.push(format!("[phone-probe] code {what} title+{rva:#x}: not readable"));
                }
            }
        }
        let out_now = self.out_since.is_some();
        if out_now {
            self.controls(ctx, out);
        }
        if self.next.is_some_and(|t| ctx.now < t) {
            return;
        }
        self.next = Some(ctx.now + EVERY);
        let Some(ped) = local_handle(ctx) else { return };
        let running = call(ctx, "native.is_ped_running_mobile_phone_task", IS_PED_RUNNING_MOBILE_PHONE_TASK, &[Arg::Handle(ped), Arg::Bool(false)]);
        let Some(running) = running.map(natives::ret_bool) else {
            if !out_now && self.model == 0 {
                self.model = u32::MAX;
                out.push("[phone-probe] the game refused IS_PED_RUNNING_MOBILE_PHONE_TASK: no phone state".into());
            }
            return;
        };
        let model = call(ctx, "native.get_mobile_phone_model_for_ped", GET_MOBILE_PHONE_MODEL_FOR_PED, &[Arg::Handle(ped)]).map_or(0, natives::ret_u32);
        if model != self.model && model != 0 {
            self.model = model;
            out.push(format!("[phone-probe] the player's phone model is {model:#010x}"));
        }
        match (running, self.out_since) {
            (true, None) => {
                self.out_since = Some(ctx.now);
                self.looked = false;
                out.push("[phone-probe] the game's phone is out".into());
            }
            (false, Some(t)) => {
                self.out_since = None;
                self.held = 0;
                out.push(format!("[phone-probe] the game's phone is put away after {:.1} s", ctx.now.saturating_duration_since(t).as_secs_f32()));
            }
            _ => {}
        }
        if let Some(t) = self.out_since
            && !self.looked
            && ctx.now.saturating_duration_since(t) >= LOOK_AFTER
        {
            self.looked = true;
            self.near_objects(ctx, ped, out);
        }
    }

    /// Each control's press and release while the phone is out.
    fn controls(&mut self, ctx: &TickCtx<'_>, out: &mut Vec<String>) {
        let mut held = 0u32;
        for (i, name) in CONTROLS.iter().enumerate() {
            let h = vicelink_game::ped::pose::joaat_lower_const(name);
            let r = call(ctx, "native.is_control_pressed", IS_CONTROL_PRESSED, &[Arg::I32(0), Arg::U32(h)]);
            if r.is_some_and(natives::ret_bool) {
                held |= 1 << i;
            }
        }
        let changed = held ^ self.held;
        for (i, name) in CONTROLS.iter().enumerate() {
            if changed & (1 << i) != 0 {
                let state = if held & (1 << i) != 0 { "pressed" } else { "released" };
                out.push(format!("[phone-probe] control {} {state}", String::from_utf8_lossy(name)));
            }
        }
        self.held = held;
    }

    /// The objects near the player, with their models: one of them is the phone in the hand.
    fn near_objects(&mut self, ctx: &TickCtx<'_>, ped: vicelink_game::entity::ScriptHandle, out: &mut Vec<String>) {
        let Some(game) = ctx.game else { return };
        let Some(me) = call(ctx, "native.get_entity_coords", GET_ENTITY_COORDS, &[Arg::Handle(ped), Arg::Bool(false)]).map(natives::ret_vec3) else {
            out.push("[phone-probe] no position for the player".into());
            return;
        };
        if ctx.rvas.object_pool == 0 {
            out.push("[phone-probe] no object pool in rvas.json".into());
            return;
        }
        if !self.objects.as_mut().is_some_and(|p| p.revalidate_or_reload(ctx.title_base, ctx.rvas, ctx.rvas.object_pool)) {
            self.objects = PoolIndex::load(ctx.title_base, ctx.rvas, ctx.rvas.object_pool);
        }
        let Some(pool) = self.objects.as_mut() else {
            out.push("[phone-probe] the object pool could not be read".into());
            return;
        };
        let max = pool.slab.max_count;
        pool.scan_slice(max, &PoolOffsets::from_rvas(ctx.rvas), 0.0, None);
        let mut near: Vec<(f32, usize, u32)> = pool
            .iter_live()
            .filter_map(|e| {
                let d = ((e.last_pos[0] - me[0]).powi(2) + (e.last_pos[1] - me[1]).powi(2) + (e.last_pos[2] - me[2]).powi(2)).sqrt();
                (d <= NEAR).then_some((d, e.ptr, e.entity_id))
            })
            .collect();
        near.sort_by(|a, b| a.0.total_cmp(&b.0));
        out.push(format!("[phone-probe] {} objects live, {} within {NEAR} m of the player", pool.live_count(), near.len()));
        for (d, ptr, id) in near.into_iter().take(MOST_LISTED) {
            let handle = vicelink_game::entity::get_script_handle(game, ctx.title_base, ctx.rvas, ptr as u64);
            let model = handle.and_then(|h| call(ctx, "native.get_entity_model", GET_ENTITY_MODEL, &[Arg::Handle(h)])).map_or(0, natives::ret_u32);
            let mine = if model != 0 && model == self.model { " <- the phone" } else { "" };
            out.push(format!("[phone-probe]   object {ptr:#x} id {id} at {d:.2} m, model {model:#010x}{mine}"));
        }
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02X}")).collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    #[test]
    fn controls_fit_the_bit_mask() {
        assert!(super::CONTROLS.len() <= 32);
        assert_eq!(super::hex(&[0x48, 0x8B]), "48 8B");
    }
}
