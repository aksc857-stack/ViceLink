// SPDX-License-Identifier: GPL-3.0-or-later
//! Phone calls, mod side (0.25.0, `mp-server/src/server/calls.rs`): who calls us, who we talk
//! to. The server carries the voice; this keeps what the phone and the toasts show.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use vicelink_mp_server::SessionEvent;
use vicelink_mp_server::session_events::call_state;

#[derive(Default)]
struct State {
    /// (with, talking): our call, or our ring while not answered.
    call: Option<(u16, bool)>,
    ringing: Option<u16>,
    outbox: Vec<String>,
    /// While a call rings (in or out): (since, last ring).
    ring: Option<(Instant, Instant)>,
}

/// The ring repeats this often while nobody has answered.
const RING_EVERY: Duration = Duration::from_millis(2500);
/// It stops by itself after this (the server ends an unanswered call on its own).
const RING_FOR: Duration = Duration::from_secs(40);

/// Menu thread, each loop: the ring again while a call waits for an answer. `true` = ring now.
pub fn tick(now: Instant) -> bool {
    let due = with(|s| {
        let waiting = s.ringing.is_some() || s.call.is_some_and(|c| !c.1);
        let Some((since, last)) = s.ring else { return false };
        if !waiting || now.saturating_duration_since(since) >= RING_FOR {
            s.ring = None;
            return false;
        }
        if now.saturating_duration_since(last) < RING_EVERY {
            return false;
        }
        s.ring = Some((since, now));
        true
    });
    if due {
        let _ = crate::sound::play(crate::sound::Cue::Invite);
    }
    due
}

/// On a call that has been answered: the mic stays open, no talk key needed.
pub fn talking_now() -> bool {
    with(|s| s.call.is_some_and(|c| c.1))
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
            s.ring = Some((now, now));
            toast(format!("{name} is calling: phone > Calls, or /answer (/hangup to decline)"));
            let _ = crate::sound::play(crate::sound::Cue::Invite);
        }
        call_state::RINGING_OUT => {
            s.call = Some((*who, false));
            s.ring = Some((now, now));
            toast(format!("Calling {name}…"));
            let _ = crate::sound::play(crate::sound::Cue::Invite);
        }
        call_state::TALKING => {
            s.ringing = None;
            s.ring = None;
            s.call = Some((*who, true));
            toast(format!("On a call with {name}: your mic is open, you hear each other from anywhere"));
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
    // The ring repeats until it is answered, never longer than RING_FOR.
    assert!(!tick(t + Duration::from_millis(100)));
    assert!(tick(t + RING_EVERY));
    assert!(!tick(t + RING_EVERY + Duration::from_millis(100)));
    assert!(!talking_now(), "not answered: the mic follows the talk key");
    on_notice(&SessionEvent::Call { state: call_state::TALKING, with: 4, reason: String::new() }, &name, t);
    assert_eq!((ringing(), current()), (None, Some((4, true))));
    assert!(talking_now(), "answered: the mic is open");
    assert!(!tick(t + RING_EVERY * 3), "answered: no more ring");
    on_notice(&SessionEvent::Call { state: call_state::ENDED, with: 4, reason: "Call ended".into() }, &name, t);
    assert_eq!(current(), None);
    assert!(!talking_now(), "hung up: the mic closes");
    on_notice(&SessionEvent::Call { state: call_state::RINGING_OUT, with: 5, reason: String::new() }, &name, t);
    assert!(tick(t + RING_EVERY), "our own call rings back too");
    assert!(!tick(t + RING_FOR + RING_EVERY), "a call nobody answers stops ringing by itself");
    assert!(!on_notice(&SessionEvent::Balance { cash: 1, bank: 1 }, &name, t));
    on_connected(false);
    assert!(take_outbox().is_empty(), "an older server never hears /phone");
    reset();
}
