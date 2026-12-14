// SPDX-License-Identifier: GPL-3.0-or-later
//! Example Vice Link server script: greets each player who joins, and `/dice [sides]` rolls a die
//! for everyone to see. The whole API is in docs/SCRIPTING.md.

#[link(wasm_import_module = "vicelink")]
unsafe extern "C" {
    fn event_str(index: i32, ptr: *mut u8, cap: i32) -> i32;
    fn send_chat(to: i32, ptr: *const u8, len: i32) -> i32;
    fn broadcast(ptr: *const u8, len: i32) -> i32;
    fn player_name(id: i32, ptr: *mut u8, cap: i32) -> i32;
    fn random(n: i32) -> i32;
}

/// Text argument `index` of the current event (0 = name, chat text or command; 1 = arguments).
fn arg(index: i32) -> String {
    let mut buf = [0u8; 256];
    // SAFETY: the host writes at most `buf.len()` bytes into `buf`.
    let n = unsafe { event_str(index, buf.as_mut_ptr(), buf.len() as i32) };
    String::from_utf8_lossy(&buf[..n.clamp(0, buf.len() as i32) as usize]).into_owned()
}

fn name_of(id: i32) -> String {
    let mut buf = [0u8; 64];
    // SAFETY: as in `arg`.
    let n = unsafe { player_name(id, buf.as_mut_ptr(), buf.len() as i32) };
    String::from_utf8_lossy(&buf[..n.clamp(0, buf.len() as i32) as usize]).into_owned()
}

fn tell(id: i32, text: &str) {
    // SAFETY: the host only reads `text`.
    unsafe { send_chat(id, text.as_ptr(), text.len() as i32) };
}

fn tell_all(text: &str) {
    // SAFETY: as in `tell`.
    unsafe { broadcast(text.as_ptr(), text.len() as i32) };
}

#[unsafe(no_mangle)]
pub extern "C" fn on_player_join(id: i32, number: i32) {
    let name = arg(0);
    let seen = if number > 0 { format!(" (player #{number})") } else { String::new() };
    tell(id, &format!("Welcome, {name}{seen}! Type /dice to roll a die."));
}

/// `1` = this script handled the command, `0` = not ours (the server answers "Unknown command").
#[unsafe(no_mangle)]
pub extern "C" fn on_command(id: i32) -> i32 {
    if arg(0) != "dice" {
        return 0;
    }
    let sides = arg(1).trim().parse::<i32>().ok().filter(|n| (2..=100).contains(n)).unwrap_or(6);
    // SAFETY: a plain call with no pointers.
    let roll = unsafe { random(sides) } + 1;
    tell_all(&format!("{} rolled {roll} (1-{sides})", name_of(id)));
    1
}
