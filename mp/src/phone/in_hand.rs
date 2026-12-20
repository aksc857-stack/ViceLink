// SPDX-License-Identifier: GPL-3.0-or-later
//! The game's phone in the player's hand while the Vice Link phone is out (0.25.0, the
//! `phone_in_hand` setting, off until proven): the character holds the game's own phone, the
//! model the Vice Link phone is to be drawn on (its glass picture, see `glass_watch`). Only the
//! phone model and its pose: the game's phone apps never
//! start (its phone key stays held shut on a server, see [`crate::phone::apps::hold_game_phone`]),
//! so its Contacts app, which closes the game outside the story, cannot open.
//!
//! The natives (handlers in this build, their layouts read from the handlers):
//! - `_GET_MOBILE_PHONE_MODEL_FOR_PED(ped) -> u64 model`
//! - `_CREATE_MOBILE_PHONE_FOR_PED(ped, unused, state, f32, bool, u64 model, bool)`: the phone in
//!   the hand in `state` (9: out on its home screen);
//! - `_DESTROY_MOBILE_PHONE_FOR_PED(ped, false, false)`: the phone put away;
//! - `_GET_MOBILE_PHONE_STATE_FOR_PED(ped) -> i32` (-1: none in the hand).
//!
//! Every step is bounded and logged; the first use of a game build leaves a crash marker until
//! the phone has been in the hand for a while ([`crate::crash_guard`]), so a build where this
//! closes the game turns it off at the next start.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use vicelink_game::natives::{self, Arg};

use crate::sync::TickCtx;
use crate::sync::coop_scene::{call, local_handle};

const GUARD: &str = "phone-in-hand";
const GET_MODEL: u64 = 0x04C1_8300;
const CREATE: u64 = 0x04C1_2940;
const DESTROY: u64 = 0x04C1_2E30;
const GET_STATE: u64 = 0x04C1_35F0;
/// The phone out on its home screen.
const STATE_OUT: i32 = 9;
/// How often the state is read while the phone is in the hand.
const EVERY: Duration = Duration::from_millis(250);
/// The phone gone from the hand this long while ours is out: the game took it (a car, a fall).
const GONE_AFTER: Duration = Duration::from_millis(1500);
/// Times the phone is put back in the hand after the game took it, per take-out.
const MOST_RETRIES: u32 = 2;
/// In the hand this long, once: the game build carries it (the crash marker goes).
const PROVEN_AFTER: Duration = Duration::from_secs(5);

/// The setting (`phone_in_hand`), copied in by the menu thread each loop.
pub static ENABLED: AtomicBool = AtomicBool::new(false);
/// The phone is in the hand now.
static HELD: AtomicBool = AtomicBool::new(false);

/// Whether the game's phone is in the player's hand (put there by us).
pub fn held() -> bool {
    HELD.load(Ordering::Acquire)
}

#[derive(Default)]
pub(crate) struct InHand {
    made: Option<Instant>,
    model: u64,
    state: Option<i32>,
    gone_since: Option<Instant>,
    retries: u32,
    next: Option<Instant>,
    proven: bool,
    /// A reason it does not run, logged once.
    said: Option<&'static str>,
}

impl InHand {
    /// Game thread, every frame. Lines for the log.
    pub(crate) fn tick(&mut self, ctx: &TickCtx<'_>, out: &mut Vec<String>) {
        if ctx.game.is_none() {
            return;
        }
        let want = ENABLED.load(Ordering::Relaxed) && crate::phone::apps::live() && crate::phone::apps::is_open();
        if !want {
            if self.made.is_some() {
                self.put_away(ctx, out, "the Vice Link phone was put away");
            }
            self.retries = 0;
            return;
        }
        if crate::crash_guard::is_off(GUARD) {
            self.say(out, "turned off after a crash: the phone stays out of the hand");
            return;
        }
        if self.next.is_some_and(|t| ctx.now < t) {
            return;
        }
        self.next = Some(ctx.now + EVERY);
        let Some(ped) = local_handle(ctx) else { return };
        match self.made {
            None => self.take_out(ctx, ped, out),
            Some(since) => self.follow(ctx, ped, since, out),
        }
    }

    fn take_out(&mut self, ctx: &TickCtx<'_>, ped: vicelink_game::entity::ScriptHandle, out: &mut Vec<String>) {
        if self.retries > MOST_RETRIES {
            self.say(out, "the game kept taking its phone out of the hand: the phone stays out of the hand until it is put away");
            return;
        }
        if self.model == 0 {
            self.model = call(ctx, "native.get_mobile_phone_model_for_ped", GET_MODEL, &[Arg::Handle(ped)]).map_or(0, |r| r[0]);
            if self.model == 0 {
                self.say(out, "no phone model for the player: the phone stays out of the hand");
                return;
            }
        }
        if !self.proven && !crate::crash_guard::begin(GUARD) {
            return;
        }
        let args = [Arg::Handle(ped), Arg::I32(0), Arg::I32(STATE_OUT), Arg::F32(0.0), Arg::Bool(false), Arg::U64(self.model), Arg::Bool(false)];
        if call(ctx, "native.create_mobile_phone_for_ped", CREATE, &args).is_none() {
            crate::crash_guard::end(GUARD);
            self.say(out, "the game refused to put its phone in the hand: the phone stays out of the hand");
            return;
        }
        self.made = Some(ctx.now);
        self.state = None;
        self.gone_since = None;
        HELD.store(true, Ordering::Release);
        out.push(format!("[phone] the game's phone (model {:#x}) is in the hand{}", self.model, if self.retries > 0 { " (again)" } else { "" }));
    }

    fn follow(&mut self, ctx: &TickCtx<'_>, ped: vicelink_game::entity::ScriptHandle, since: Instant, out: &mut Vec<String>) {
        let state = call(ctx, "native.get_mobile_phone_state_for_ped", GET_STATE, &[Arg::Handle(ped)]).map(natives::ret_i32);
        if state != self.state {
            out.push(format!("[phone] the phone in the hand: state {}", state.map_or("unread".into(), |s| s.to_string())));
            self.state = state;
        }
        if !self.proven && ctx.now.saturating_duration_since(since) >= PROVEN_AFTER {
            self.proven = true;
            crate::crash_guard::end(GUARD);
        }
        // A frame or more of -1 right after it is made is normal; longer, the game took it.
        if state == Some(-1) && ctx.now.saturating_duration_since(since) >= GONE_AFTER {
            let gone = *self.gone_since.get_or_insert(ctx.now);
            if ctx.now.saturating_duration_since(gone) >= GONE_AFTER {
                self.made = None;
                HELD.store(false, Ordering::Release);
                self.retries += 1;
                out.push(format!("[phone] the game took its phone from the hand (try {} of {})", self.retries, MOST_RETRIES + 1));
            }
        } else {
            self.gone_since = None;
        }
    }

    fn put_away(&mut self, ctx: &TickCtx<'_>, out: &mut Vec<String>, why: &str) {
        self.made = None;
        if !self.proven {
            // Put away without closing the game: not a crash.
            crate::crash_guard::end(GUARD);
        }
        HELD.store(false, Ordering::Release);
        let Some(ped) = local_handle(ctx) else { return };
        let done = call(ctx, "native.destroy_mobile_phone_for_ped", DESTROY, &[Arg::Handle(ped), Arg::Bool(false), Arg::Bool(false)]).is_some();
        out.push(format!("[phone] the game's phone is out of the hand ({why}){}", if done { "" } else { ": the game refused" }));
    }

    fn say(&mut self, out: &mut Vec<String>, why: &'static str) {
        if self.said != Some(why) {
            self.said = Some(why);
            out.push(format!("[phone] no phone in the hand: {why}"));
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn bounds_are_sane() {
        assert!(super::MOST_RETRIES < 5 && super::GONE_AFTER < super::PROVEN_AFTER);
    }
}
