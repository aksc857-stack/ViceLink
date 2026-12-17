// SPDX-License-Identifier: GPL-3.0-or-later
//! Phone calls, mod side (0.25.0, `mp-server/src/server/calls.rs`): who calls us, who we talk
//! to. The server carries the voice; this keeps what the phone and the toasts show.

use std::sync::Mutex;
use std::time::Instant;

use vicelink_mp_server::SessionEvent;
use vicelink_mp_server::session_events::call_state;

#[derive(Default)]
struct State {
    /// (with, talking): our call, or our ring while not answered.
    call: Option<(u16, bool)>,
    ringing: Option<u16>,
    outbox: Vec<String>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    let mut g = STATE.lock().unwrap_or_else(|p| p.into_inner());
    f(g.get_or_insert_with(State::default))
}

pub fn reset() {
    with(|s| *s = State::default());
}

/// A new session: a server that knows the game's wallet (0.25.0) also knows calls; it hears
/// that we have the phone.
pub fn on_connected(server_has_calls: bool) {
    with(|s| {
        *s = State::default();
        if server_has_calls {
            s.outbox.push("/phone".into());
        }
    });
}

pub fn take_outbox() -> Vec<String> {
    with(|s| std::mem::take(&mut s.outbox))
}

pub fn current() -> Option<(u16, bool)> {
    with(|s| s.call)
}

pub fn ringing() -> Option<u16> {
    with(|s| s.ringing)
}

/// A call line from the server; `false` when it is not one.
pub fn on_notice(ev: &SessionEvent, name_of: &dyn Fn(u16) -> String, now: Instant) -> bool {
    let SessionEvent::Call { state, with: who, reason } = ev else { return false };
    let name = name_of(*who);
    let toast = |text: String| crate::toasts::push(crate::toasts::ToastKind::Whisper, text, now);
    with(|s| match *state {
        call_state::RINGING_IN => {
            s.ringing = Some(*who);
            toast(format!("{name} is calling: phone > Calls, or /answer (/hangup to decline)"));
            let _ = crate::sound::play(crate::sound::Cue::Invite);
        }
        call_state::RINGING_OUT => {
            s.call = Some((*who, false));
            toast(format!("Calling {name}…"));
        }
        call_state::TALKING => {
            s.ringing = None;
            s.call = Some((*who, true));
            toast(format!("On a call with {name}: you hear each other from anywhere"));
            let _ = crate::sound::play(crate::sound::Cue::Go);
        }
        _ => {
            if s.ringing == Some(*who) {
                s.ringing = None;
            }
            if s.call.is_some_and(|c| c.0 == *who) {
                s.call = None;
            }
            toast(format!("{name}: {reason}"));
        }
    });
    true
}

#[cfg(test)]
#[test]
fn a_call_goes_from_ringing_to_talking_to_ended() {
    let name = |id: u16| format!("P{id}");
    let t = Instant::now();
    on_connected(true);
    assert_eq!(take_outbox(), vec!["/phone".to_owned()]);
    assert!(on_notice(&SessionEvent::Call { state: call_state::RINGING_IN, with: 4, reason: String::new() }, &name, t));
    assert_eq!(ringing(), Some(4));
    on_notice(&SessionEvent::Call { state: call_state::TALKING, with: 4, reason: String::new() }, &name, t);
    assert_eq!((ringing(), current()), (None, Some((4, true))));
    on_notice(&SessionEvent::Call { state: call_state::ENDED, with: 4, reason: "Call ended".into() }, &name, t);
    assert_eq!(current(), None);
    assert!(!on_notice(&SessionEvent::Balance { cash: 1, bank: 1 }, &name, t));
    on_connected(false);
    assert!(take_outbox().is_empty(), "an older server never hears /phone");
    reset();
}
