// SPDX-License-Identifier: GPL-3.0-or-later
//! The server's join gate (0.20.0): its rules to agree to, and its own account to sign in to.
//! The server holds the player (nothing they do reaches the world) until both are done; this
//! keeps what to show and queues the answers (`/rules accept`, `/account ...`). The answers go
//! straight to the server inside the encrypted session: never into the chat box, the chat
//! history or a log. The menu page is `menu/gate.rs`.

use std::sync::Mutex;

use vicelink_mp_server::SessionEvent;

/// What the gate page shows now.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum View {
    #[default]
    None,
    /// Sign in to (or make) this server's account; `note` is the server's last word.
    Account { note: String },
    /// The rules (all lines arrived), to agree to.
    Rules { version: String, lines: Vec<String> },
    /// What this server's packages will do (0.24.0, `crate::content`), to allow before anything
    /// is fetched. Ours, not the server's: the server does not hold us for it.
    Content { lines: Vec<String> },
}

#[derive(Default)]
struct State {
    view: View,
    /// Rules lines still arriving: version and one slot per line.
    parts: Option<(String, Vec<Option<String>>)>,
    /// Commands for the server.
    outbox: Vec<String>,
    changed: bool,
    /// The content question (0.24.0), shown once the server's own steps are done.
    content: Option<Vec<String>>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    let mut g = STATE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    f(g.get_or_insert_with(State::default))
}

fn set_view(s: &mut State, v: View) {
    if s.view != v {
        s.view = v;
        s.changed = true;
    }
}

/// Takes a gate event from the server; `false` for any other event.
pub fn on_notice(ev: &SessionEvent) -> bool {
    match ev {
        SessionEvent::RulesPart { version, part, parts, text } => with(|s| {
            let n = usize::from(*parts);
            if s.parts.as_ref().is_none_or(|(v, slots)| v != version || slots.len() != n) {
                s.parts = Some((version.clone(), vec![None; n]));
            }
            let Some((_, slots)) = s.parts.as_mut() else { return };
            if let Some(slot) = slots.get_mut(usize::from(*part)) {
                *slot = Some(text.clone());
            }
            if slots.iter().all(Option::is_some) {
                let lines = slots.iter_mut().map(|l| l.take().unwrap_or_default()).collect();
                s.parts = None;
                set_view(s, View::Rules { version: version.clone(), lines });
            }
        }),
        SessionEvent::AccountPrompt { note } => with(|s| {
            s.parts = None;
            // The same note again is still news (a second wrong password).
            s.view = View::Account { note: note.clone() };
            s.changed = true;
        }),
        SessionEvent::GateDone => with(|s| {
            s.parts = None;
            set_view(s, View::None);
        }),
        _ => return false,
    }
    true
}

pub fn view() -> View {
    with(|s| match (&s.view, &s.content) {
        (View::None, Some(lines)) => View::Content { lines: lines.clone() },
        (v, _) => v.clone(),
    })
}

/// Ask the player about this server's content (`crate::content`): after the rules and account.
pub fn ask_content(lines: Vec<String>) {
    with(|s| {
        s.content = Some(lines);
        s.changed = true;
    });
}

/// The content question is answered (or no longer needed).
pub fn content_done() {
    with(|s| {
        if s.content.take().is_some() {
            s.changed = true;
        }
    });
}

/// Whether the page needs a rebuild since the last call.
pub fn take_changed() -> bool {
    with(|s| std::mem::take(&mut s.changed))
}

/// The session ended: nothing to show or send.
pub fn reset() {
    with(|s| {
        if s.view != View::None || s.parts.is_some() || !s.outbox.is_empty() || s.content.is_some() {
            *s = State { changed: true, ..State::default() };
        }
    });
}

/// "I agree" on the rules shown.
pub fn agree() {
    with(|s| {
        if let View::Rules { version, .. } = &s.view {
            s.outbox.push(format!("/rules accept {version}"));
        }
    });
}

/// Sign in (`register == false`) or make an account; `Err` says what to fix first.
pub fn sign_in(register: bool, name: &str, password: &str) -> Result<(), &'static str> {
    let name = name.trim();
    if name.is_empty() || password.is_empty() {
        return Err("Type a name and a password");
    }
    if name.contains(char::is_whitespace) || password.contains(char::is_whitespace) {
        return Err("Names and passwords have no spaces");
    }
    let verb = if register { "register" } else { "login" };
    with(|s| s.outbox.push(format!("/account {verb} {name} {password}")));
    Ok(())
}

/// Commands to send to the server now.
pub fn take_outbox() -> Vec<String> {
    with(|s| std::mem::take(&mut s.outbox))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_assemble_in_any_order_then_agree_and_done_clears() {
        reset();
        let part = |i: u8, t: &str| SessionEvent::RulesPart { version: "00aa".into(), part: i, parts: 2, text: t.into() };
        assert!(on_notice(&part(1, "2. No cheats")));
        assert_eq!(view(), View::None, "not shown until every line arrived");
        assert!(on_notice(&part(0, "1. Be nice")));
        assert_eq!(view(), View::Rules { version: "00aa".into(), lines: vec!["1. Be nice".into(), "2. No cheats".into()] });
        assert!(take_changed());
        agree();
        assert_eq!(take_outbox(), vec!["/rules accept 00aa".to_owned()]);
        assert!(on_notice(&SessionEvent::GateDone));
        assert_eq!(view(), View::None);
        assert!(!on_notice(&SessionEvent::FreeTools { on: true }), "not ours");
        // The account form: bad input never leaves the PC.
        on_notice(&SessionEvent::AccountPrompt { note: "Sign in".into() });
        assert_eq!(sign_in(false, "Tide", ""), Err("Type a name and a password"));
        assert_eq!(sign_in(true, "Ti de", "x"), Err("Names and passwords have no spaces"));
        assert!(take_outbox().is_empty());
        sign_in(true, " Tide ", "Blue-Kettle-93!").unwrap();
        assert_eq!(take_outbox(), vec!["/account register Tide Blue-Kettle-93!".to_owned()]);
        reset();
        assert_eq!(view(), View::None);
    }
}
