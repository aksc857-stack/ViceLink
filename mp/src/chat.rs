// SPDX-License-Identifier: GPL-3.0-or-later
//! Text chat: a small process-wide log of recent chat lines shown on the HUD.
//!
//! - The game-thread [`crate::driver::SessionDriver`] pushes lines received from other players
//!   (reliable `EventPayload::Chat` with a non-zero, server-stamped `sender_id`).
//! - The UI thread pushes our own sent lines (the server does not echo them back) and reads
//!   the visible lines for the HUD every poll.
//!
//! Lines stay on screen for [`CHAT_LINE_LIFETIME`]; while the chat box is open the last
//! [`MAX_VISIBLE_LINES`] are shown regardless of age.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use vicelink_mp_proto::events::MAX_CHAT_BYTES;

/// How long a chat line stays on the HUD after it arrives.
pub const CHAT_LINE_LIFETIME: Duration = Duration::from_secs(15);
/// Most lines shown at once.
pub const MAX_VISIBLE_LINES: usize = 8;
/// Most characters a player can type into the chat box.
pub const MAX_CHAT_INPUT_CHARS: usize = 120;
/// Lines kept in memory.
const MAX_KEPT_LINES: usize = 300; // the console shows them all, the chat box its last few
/// Prefix the server reserves for its own structured session events (never sent as chat).
const RESERVED_PREFIX: &str = "$VLMP:";

struct ChatLine {
    text: String,
    at: Instant,
}

static LOG: Mutex<VecDeque<ChatLine>> = Mutex::new(VecDeque::new());
static GENERATION: AtomicU64 = AtomicU64::new(0);

/// Cleans a message before sending or showing it: drops control characters, trims, caps it at
/// the protocol's byte limit (on a character boundary), and never lets it look like a reserved
/// session event. Returns `None` when nothing is left to send.
pub fn sanitize_message(raw: &str) -> Option<String> {
    let cleaned: String = raw.chars().filter(|c| !c.is_control()).collect();
    let mut text = cleaned.trim();
    while let Some(rest) = text.strip_prefix(RESERVED_PREFIX) {
        text = rest.trim_start();
    }
    if text.is_empty() {
        return None;
    }
    let mut end = 0;
    for (i, ch) in text.char_indices() {
        let next = i + ch.len_utf8();
        if next > MAX_CHAT_BYTES {
            break;
        }
        end = next;
    }
    Some(text[..end].trim_end().to_owned()).filter(|s| !s.is_empty())
}

/// `"Name: message"`.
pub fn format_line(name: &str, text: &str) -> String {
    let name = name.trim();
    let name = if name.is_empty() { "Player" } else { name };
    format!("{name}: {text}")
}

/// Adds a line from `name` (already-sanitized `text` is re-sanitized defensively).
pub fn push_line(name: &str, text: &str, now: Instant) {
    let Some(text) = sanitize_message(text) else { return };
    let mut log = LOG.lock().unwrap_or_else(|e| e.into_inner());
    log.push_back(ChatLine {
        text: format_line(name, &text),
        at: now,
    });
    while log.len() > MAX_KEPT_LINES {
        log.pop_front();
    }
    GENERATION.fetch_add(1, Ordering::Release);
}

// ---- chat commands (0.5.0) ------------------------------------------------------------------

/// The server answers `/` commands (negotiated `caps::SERVER_EXTRAS`).
static SERVER_COMMANDS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Who whispered us last (`/r` replies to them); 0 = nobody yet.
static LAST_WHISPER_FROM: std::sync::atomic::AtomicU16 = std::sync::atomic::AtomicU16::new(0);

pub fn set_server_commands(on: bool) {
    SERVER_COMMANDS.store(on, Ordering::Release);
    LAST_WHISPER_FROM.store(0, Ordering::Release);
}

pub fn server_commands() -> bool {
    SERVER_COMMANDS.load(Ordering::Acquire)
}

pub fn note_whisper_from(player_id: u16) {
    LAST_WHISPER_FROM.store(player_id, Ordering::Release);
}

/// What to do with what the player typed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outgoing {
    /// Plain chat: send, and show it as our own line.
    Say(String),
    /// A `/` command: send; the server's answer is what shows.
    Command(String),
    /// Nothing is sent; show this note (from "You").
    Note(String),
    /// `/sendlogs [note]`: make a private log report here (never sent to the server).
    SendLogs(String),
}

/// Turns typed text into what is sent. `/r` becomes `/w #<id>`; commands never go to a server
/// that doesn't answer them (it would relay a whisper to everyone).
pub fn prepare_outgoing(text: &str) -> Outgoing {
    let Some(text) = sanitize_message(text) else { return Outgoing::Note(String::new()) };
    if !text.starts_with('/') {
        return Outgoing::Say(text);
    }
    let (cmd, rest) = text.split_once(char::is_whitespace).unwrap_or((&text, ""));
    if cmd.eq_ignore_ascii_case("/sendlogs") {
        return Outgoing::SendLogs(rest.trim().to_owned());
    }
    if cmd.eq_ignore_ascii_case("/cutscene") {
        return Outgoing::Note(crate::sync::cutscene_probe::request(rest));
    }
    if !SERVER_COMMANDS.load(Ordering::Acquire) {
        return Outgoing::Note("This server doesn't know chat commands (older version); nothing was sent".into());
    }
    if cmd.eq_ignore_ascii_case("/r") || cmd.eq_ignore_ascii_case("/reply") {
        let to = LAST_WHISPER_FROM.load(Ordering::Acquire);
        if to == 0 {
            return Outgoing::Note("Nobody has whispered you yet".into());
        }
        if rest.trim().is_empty() {
            return Outgoing::Note("Usage: /r <text>".into());
        }
        return sanitize_message(&format!("/w #{to} {}", rest.trim())).map_or(Outgoing::Note(String::new()), Outgoing::Command);
    }
    Outgoing::Command(text)
}

/// Console commands run by the mod itself, never sent (0.20.0).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LocalCommand {
    Connect(String),
    Disconnect,
    Reconnect,
    /// `/moneyscan <amount>` / `/moneyscan reset` (study of the story wallet).
    MoneyScan(Option<i64>),
}

/// `/connect <address>`, `/disconnect`, `/reconnect`; `Err` is the usage line. `None` for
/// anything else (chat, or a command for the server).
pub fn local_command(text: &str) -> Option<Result<LocalCommand, String>> {
    let text = text.trim();
    let (cmd, rest) = text.split_once(char::is_whitespace).map_or((text, ""), |(c, r)| (c, r.trim()));
    match cmd.to_ascii_lowercase().as_str() {
        "/connect" | "/join" if rest.is_empty() => Some(Err("Usage: /connect <address or link>".into())),
        "/connect" | "/join" => Some(Ok(LocalCommand::Connect(rest.to_owned()))),
        "/disconnect" | "/leave" | "/quit" => Some(Ok(LocalCommand::Disconnect)),
        "/reconnect" => Some(Ok(LocalCommand::Reconnect)),
        "/moneyscan" if rest.eq_ignore_ascii_case("reset") => Some(Ok(LocalCommand::MoneyScan(None))),
        "/moneyscan" => match rest.replace([',', '$'], "").parse::<i64>() {
            Ok(v) if v >= 0 => Some(Ok(LocalCommand::MoneyScan(Some(v)))),
            _ => Some(Err("Usage: /moneyscan <the story money the game shows now>, or /moneyscan reset".into())),
        },
        _ => None,
    }
}

/// The console's own echo of a command (`> /bans`): drawn in the console, never sent.
pub fn push_echo(cmd: &str) {
    let Some(text) = sanitize_message(cmd) else { return };
    let mut log = LOG.lock().unwrap_or_else(|e| e.into_inner());
    log.push_back(ChatLine { text: format!("> {text}"), at: Instant::now() });
    while log.len() > MAX_KEPT_LINES {
        log.pop_front();
    }
    GENERATION.fetch_add(1, Ordering::Release);
}

/// Every kept line, oldest first (the console).
pub fn all_lines() -> Vec<String> {
    LOG.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|l| l.text.clone()).collect()
}

/// Changes whenever a line is added or the log is cleared.
pub fn generation() -> u64 {
    GENERATION.load(Ordering::Acquire)
}

/// Forgets every line (new session).
pub fn clear() {
    LOG.lock().unwrap_or_else(|e| e.into_inner()).clear();
    GENERATION.fetch_add(1, Ordering::Release);
}

/// Lines to draw now, oldest first: recent ones only, or the last few when `show_all`.
pub fn visible_lines(now: Instant, show_all: bool) -> Vec<String> {
    let log = LOG.lock().unwrap_or_else(|e| e.into_inner());
    let recent: Vec<&ChatLine> = log
        .iter()
        .filter(|l| !l.text.starts_with("> ")) // console echoes stay in the console
        .filter(|l| show_all || now.saturating_duration_since(l.at) < CHAT_LINE_LIFETIME)
        .collect();
    let skip = recent.len().saturating_sub(MAX_VISIBLE_LINES);
    recent[skip..].iter().map(|l| l.text.clone()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_need_a_server_that_answers_them_and_r_replies() {
        set_server_commands(false);
        assert_eq!(prepare_outgoing(" hi "), Outgoing::Say("hi".into()));
        assert!(matches!(prepare_outgoing("/w bob hi"), Outgoing::Note(_)), "never leak a whisper to an old server");
        set_server_commands(true);
        assert_eq!(prepare_outgoing("/w bob hi"), Outgoing::Command("/w bob hi".into()));
        assert!(matches!(prepare_outgoing("/r thanks"), Outgoing::Note(_)));
        note_whisper_from(7);
        assert_eq!(prepare_outgoing("/R thanks"), Outgoing::Command("/w #7 thanks".into()));
        assert!(matches!(prepare_outgoing("/r"), Outgoing::Note(_)));
        set_server_commands(false);
        // Local even on a server without commands: the note never goes to the server.
        assert_eq!(prepare_outgoing("/SendLogs  car fell "), Outgoing::SendLogs("car fell".into()));
        assert_eq!(prepare_outgoing("/sendlogs"), Outgoing::SendLogs(String::new()));
    }

    #[test]
    fn local_commands_are_never_sent() {
        assert_eq!(local_command(" /Connect  1.2.3.4:7788 "), Some(Ok(LocalCommand::Connect("1.2.3.4:7788".into()))));
        assert!(matches!(local_command("/connect"), Some(Err(_))));
        assert_eq!(local_command("/disconnect"), Some(Ok(LocalCommand::Disconnect)));
        assert_eq!(local_command("/RECONNECT"), Some(Ok(LocalCommand::Reconnect)));
        assert_eq!(local_command("/rules"), None, "the server answers /rules");
        assert_eq!(local_command("connect me"), None);
    }

    #[test]
    fn sanitize_trims_strips_controls_and_reserved_prefix() {
        assert_eq!(sanitize_message("  hi\tthere\n "), Some("hithere".into()));
        assert_eq!(sanitize_message("   "), None);
        assert_eq!(sanitize_message("$VLMP:J:1:Fake"), Some("J:1:Fake".into()));
        assert_eq!(sanitize_message("$VLMP:$VLMP:"), None);
        let long = "é".repeat(150); // 300 bytes
        let s = sanitize_message(&long).unwrap();
        assert!(s.len() <= MAX_CHAT_BYTES && s.chars().all(|c| c == 'é'));
    }

    #[test]
    fn lines_expire_unless_chat_is_open_and_cap_at_max_visible() {
        clear();
        let t0 = Instant::now();
        for i in 0..10 {
            push_line("Andy", &format!("m{i}"), t0);
        }
        let v = visible_lines(t0, false);
        assert_eq!(v.len(), MAX_VISIBLE_LINES);
        assert_eq!(v.last().unwrap(), "Andy: m9");
        let later = t0 + CHAT_LINE_LIFETIME;
        assert!(visible_lines(later, false).is_empty());
        assert_eq!(visible_lines(later, true).len(), MAX_VISIBLE_LINES);
        push_line("", "x", later);
        assert_eq!(visible_lines(later, false), vec!["Player: x".to_string()]);
        clear();
        assert!(visible_lines(later, true).is_empty());
    }
}
