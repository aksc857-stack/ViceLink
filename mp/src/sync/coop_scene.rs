// SPDX-License-Identifier: GPL-3.0-or-later
//! Co-op story cutscenes (0.17.0): watched every frame while co-op.
//!
//! - **Hold:** when a mission cutscene starts here and another player is on a story mission
//!   too, the game pauses on its first frame (`MISC::SET_GAME_PAUSED(true)`: the game tick and
//!   every pausable script stop, `0xb0c990` checks `0xABBE2E0`) and `/coopscene <n>` tells the
//!   server. The server lets everyone's scene `n` play once all reached it (60 s at most);
//!   `coop::on_pause_safe_tick` unpauses.
//! - **Skip vote:** the skip button (`input_skip_cutscene`) is held off; pressing it sends
//!   `/coopskip`. When everyone in the cutscene voted, the server tells each game to press it.

use std::time::Instant;

use vicelink_game::natives::{self, Arg};

use crate::coop;
use crate::logger::LogHandle;
use crate::sync::{SessionStartInfo, SyncModule, TickCtx};

const SKIP: u32 = vicelink_game::ped::pose::joaat_lower_const(b"input_skip_cutscene");
// Handlers in the 1.0.2.1 exe (proven by disassembly; `rvas.json` keys win when present).
const IS_CUTSCENE_PLAYING: u64 = 0x04BF_56C0;
const SET_GAME_PAUSED: u64 = 0x03E9_06E0;
/// `PAD::DISABLE_CONTROL_ACTION(pad, control, flag)`: the per-frame one (`0xF863094301664992`).
const DISABLE_CONTROL_ACTION: u64 = 0x04BC_94F0;
/// `PAD::GET_CONTROL_UNBOUND_NORMAL(pad, control)`: the button even while it is held off.
const GET_CONTROL_UNBOUND_NORMAL: u64 = 0x04BC_A9E0;
const SET_CONTROL_VALUE_NEXT_FRAME: u64 = 0x04BD_5E70;
/// `ANIMSCENE::IS_ENTITY_PLAYING_ANIM_SCENE(entity, flags, scene)`; scripts ask
/// `(PLAYER_PED_ID(), 0x1F, {})` = any scene (handler reads the scene at slot 3, `0x162c1a0`).
const IS_ENTITY_PLAYING_ANIM_SCENE: u64 = 0x03C0_E450;
/// `PLAYER::GET_PLAYER_INTERACTION_TARGET_ENTITY(player, &entity, 0, 0) -> bool`: locked on to
/// someone (the moment the talk / insult / accept / decline options show). Handler reads the
/// player byte at slot 0 and the out pointer at slot 1 (`0x20f4c30`).
const GET_PLAYER_INTERACTION_TARGET_ENTITY: u64 = 0x0450_1370;
/// The lock-on option buttons: the `input_interact_*` block of the exe's control table
/// (`0x6190884..0x61908d8`), without lock-on itself, the target info and the binoculars. Names
/// matched by hash where known (lockon_neg/pos/rob/y/a, neg, pos, option1/2, middle_finger).
const CHOICE_CONTROLS: [u32; 18] = [
    0x2c94_f83e, 0xc8a3_81c5, 0x4689_11ee, 0x26a1_8f47, 0xf63a_17f9, 0xcc84_9f51, 0x1b52_e5fd, 0x9fa5_ad07, 0x09a9_2b8b,
    0xd10a_3a36, 0x1ab8_9562, 0xe0c8_0020, 0x424b_d2d2, 0xf6bb_7378, 0x760a_9c6f, 0x8454_3902, 0x89f3_d2e0, 0x0ea7_f792,
];

#[derive(Default)]
pub struct CoopSceneModule {
    logger: Option<LogHandle>,
    in_scene: bool,
    /// The player is in a mission anim scene (a door, window or knock button starts one).
    in_anim: bool,
    /// Cutscenes and anim scenes (mission steps) of the current mission so far.
    scene: u32,
    on_mission: bool,
    skip_down: bool,
    voted: bool,
    locked: bool,
    /// Lock-on option buttons held last frame.
    choice_down: Vec<u32>,
    /// The game's phone in the hand while ours is out.
    phone_in_hand: crate::phone::in_hand::InHand,
    /// What the game's phone screen is drawn into (`game_phone_test` only).
    phone_glass: crate::phone::glass_watch::GlassWatch,
    /// The Vice Link phone drawn on that picture (`game_phone_test` only).
    phone_glass_draw: crate::phone::glass_draw::GlassDraw,
}

impl CoopSceneModule {
    pub fn new(logger: Option<LogHandle>) -> Self {
        Self { logger, ..Self::default() }
    }

    fn log(&self, ctx: &TickCtx<'_>, msg: String) {
        if let Some(l) = self.logger.as_ref().or(ctx.logger) {
            l.important(msg);
        }
    }
}

impl CoopSceneModule {
    /// Lock-on options on a shared mission: held back, a press is a vote, the decision is pressed.
    fn choices(&mut self, ctx: &TickCtx<'_>, on_mission: bool) {
        let press = coop::take_choice_press();
        if let Some(c) = press {
            let _ = call(ctx, "native.set_control_value_next_frame", SET_CONTROL_VALUE_NEXT_FRAME, &[Arg::I32(0), Arg::U32(c), Arg::F32(1.0)]);
        }
        if !on_mission || !coop::others_on_mission() {
            self.locked = false;
            return;
        }
        let mut target = [0u64; 4];
        let locked = call(
            ctx,
            "native.get_player_interaction_target_entity",
            GET_PLAYER_INTERACTION_TARGET_ENTITY,
            &[Arg::I32(0), Arg::U64(target.as_mut_ptr() as u64), Arg::Bool(false), Arg::Bool(false)],
        )
        .is_some_and(natives::ret_bool);
        if locked != self.locked {
            self.locked = locked;
            self.choice_down.clear();
            self.log(ctx, format!("[coop] lock-on {} (target {:#x})", if locked { "on someone: options are voted" } else { "ended" }, target[0]));
        }
        // 0.20.0: without the pause tick nothing would end the vote's pause: no vote then.
        if !locked || coop::choosing() || !coop::pause_tick_ready() {
            return;
        }
        let mut down = Vec::new();
        for c in CHOICE_CONTROLS {
            if press == Some(c) {
                continue;
            }
            let _ = call(ctx, "native.disable_control_action", DISABLE_CONTROL_ACTION, &[Arg::I32(0), Arg::U32(c), Arg::Bool(true)]);
            let v = call(ctx, "native.get_control_unbound_normal", GET_CONTROL_UNBOUND_NORMAL, &[Arg::I32(0), Arg::U32(c)])
                .map_or(0.0, |r| f32::from_bits(r[0] as u32));
            if v > 0.5 {
                down.push(c);
            }
        }
        let new = down.iter().copied().find(|c| !self.choice_down.contains(c));
        self.choice_down = down;
        let Some(c) = new else { return };
        let _ = ctx.outbound.send_reliable_event(vicelink_mp_proto::EventPayload::Chat { text: format!("/coopchoice {c:x}") });
        coop::start_choice_hold(c);
        crate::toasts::push(crate::toasts::ToastKind::Info, "Choice sent: waiting for the others to choose...", ctx.now);
        let paused = call(ctx, "native.set_game_paused", SET_GAME_PAUSED, &[Arg::Bool(true)]).is_some();
        self.log(ctx, format!("[coop] lock-on option {c:#010x} pressed: vote sent, holding until everyone chose (paused {paused})"));
    }
}

pub(crate) fn local_handle(ctx: &TickCtx<'_>) -> Option<vicelink_game::entity::ScriptHandle> {
    if ctx.rvas.local_player_ped == 0 {
        return None;
    }
    let p = vicelink_game::mem::veh_read::<u64>((ctx.title_base + ctx.rvas.local_player_ped) as usize)?;
    if (p as usize) < vicelink_game::mem::USER_MIN_ADDR {
        return None;
    }
    vicelink_game::entity::get_script_handle(ctx.game?, ctx.title_base, ctx.rvas, p)
}

pub(crate) fn call(ctx: &TickCtx<'_>, key: &str, rva: u64, args: &[Arg]) -> Option<[u64; 2]> {
    natives::call(ctx.game?, ctx.title_base, ctx.rvas.get(key).unwrap_or(rva), args)
}

impl SyncModule for CoopSceneModule {
    fn name(&self) -> &'static str {
        "coop_scene"
    }

    fn attach_logger(&mut self, logger: LogHandle) {
        self.logger = Some(logger);
    }

    fn on_session_start(&mut self, _info: &SessionStartInfo) {
        let logger = self.logger.take();
        *self = Self { logger, ..Self::default() };
    }

    fn on_tick(&mut self, ctx: &mut TickCtx<'_>) {
        let mut lines = Vec::new();
        if let Some(line) = crate::phone::apps::hold_game_phone(ctx) {
            lines.push(line.to_string());
        }
        self.phone_in_hand.tick(ctx, &mut lines);
        self.phone_glass.tick(ctx, &mut lines);
        self.phone_glass_draw.tick(ctx, &mut lines);
        for line in lines {
            self.log(ctx, line);
        }
        if !coop::active() || ctx.game.is_none() {
            return;
        }
        let on_mission = coop::sharing_mission();
        if on_mission != self.on_mission {
            self.on_mission = on_mission;
            self.scene = 0;
        }
        let playing = call(ctx, "native.is_cutscene_playing", IS_CUTSCENE_PLAYING, &[]).is_some_and(natives::ret_bool);
        coop::set_in_cutscene(playing);
        // A mission button (open a door, climb a window, knock) plays an anim scene on the player:
        // a mission step like a cutscene, held until the others did the same.
        let anim = on_mission
            && !playing
            && local_handle(ctx).is_some_and(|h| {
                call(ctx, "native.is_entity_playing_anim_scene", IS_ENTITY_PLAYING_ANIM_SCENE, &[Arg::Handle(h), Arg::I32(0x1F), Arg::U64(0), Arg::U64(0)])
                    .is_some_and(natives::ret_bool)
            });
        let step = (playing && !self.in_scene).then_some("cutscene").or((anim && !self.in_anim && !self.in_scene).then_some("mission scene (a button or a place)"));
        if playing && !self.in_scene {
            (self.voted, self.skip_down) = (false, false);
        }
        if let Some(kind) = step
            && on_mission
        {
            self.scene += 1;
            let n = self.scene;
            let _ = ctx.outbound.send_reliable_event(vicelink_mp_proto::EventPayload::Chat { text: format!("/coopscene {n}") });
            if !coop::pause_tick_ready() {
                self.log(ctx, format!("[coop] step {n} ({kind}) started: not held (the pause hook is not registered, nothing could end a hold)"));
            } else if coop::others_on_mission() && coop::holding() == 0 {
                crate::toasts::push(crate::toasts::ToastKind::Info, "Waiting for the other players to reach this point of the mission...", ctx.now);
                coop::start_hold(n);
                let paused = call(ctx, "native.set_game_paused", SET_GAME_PAUSED, &[Arg::Bool(true)]).is_some();
                self.log(ctx, format!("[coop] step {n} ({kind}) started: holding it until the others reach it (paused {paused})"));
            } else {
                self.log(ctx, format!("[coop] step {n} ({kind}) started (nobody else on a mission, no hold)"));
            }
        }
        if playing != self.in_scene && !playing {
            self.log(ctx, format!("[coop] cutscene ended (step {})", self.scene));
        }
        if anim != self.in_anim && !anim && !playing {
            self.log(ctx, format!("[coop] mission scene ended (step {})", self.scene));
        }
        self.in_scene = playing;
        self.in_anim = anim;
        if !playing {
            self.choices(ctx, on_mission);
            return;
        }
        if coop::take_skip_press() {
            let _ = call(ctx, "native.set_control_value_next_frame", SET_CONTROL_VALUE_NEXT_FRAME, &[Arg::I32(0), Arg::U32(SKIP), Arg::F32(1.0)]);
            return;
        }
        // Only a shared mission votes; a cutscene of our own skips as usual.
        if !on_mission || !coop::others_on_mission() {
            return;
        }
        let _ = call(ctx, "native.disable_control_action", DISABLE_CONTROL_ACTION, &[Arg::I32(0), Arg::U32(SKIP), Arg::Bool(true)]);
        let v = call(ctx, "native.get_control_unbound_normal", GET_CONTROL_UNBOUND_NORMAL, &[Arg::I32(0), Arg::U32(SKIP)])
            .map_or(0.0, |r| f32::from_bits(r[0] as u32));
        let down = v > 0.5;
        if down && !self.skip_down && !self.voted {
            self.voted = true;
            let _ = ctx.outbound.send_reliable_event(vicelink_mp_proto::EventPayload::Chat { text: "/coopskip".into() });
            crate::toasts::push(crate::toasts::ToastKind::Info, "Skip vote sent: the cutscene is skipped when everyone presses skip", ctx.now);
            self.log(ctx, format!("[coop] skip pressed in cutscene {} (button value {v:.2}): vote sent", self.scene));
        }
        self.skip_down = down;
    }

    fn hud_notice(&self, _now: Instant) -> Option<&str> {
        (coop::holding() != 0 || coop::choosing()).then_some("Waiting for the other players...")
    }
}
