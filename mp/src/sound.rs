// SPDX-License-Identifier: GPL-3.0-or-later
//! Invite sounds. Two kinds:
//! - the game's own UI sounds ([`GAME_SOUNDS`]): pairs the game's scripts play with
//!   `_AUDIO_SOUND_SET_SOUND_PLAY_FRONTEND`. Their names aren't in the game files (hashes only),
//!   so the player picks one by ear in Settings; they play on the game thread ([`service`]);
//! - the mod's own sounds ([`Cue`], 0.25.0): Kenney's CC0 library sounds played with
//!   `PlaySoundW` (async, from memory); the invite one is also the fallback when a game sound
//!   can't be made. Never sounds made in code.

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};

use vicelink_game::entity::GameThread;
use vicelink_game::natives::{self, Arg, rva};

use crate::sync::TickCtx;

/// (sound set hash, sound hash, script it came from), as read from the game's scripts.
/// Only the "shared" sets are loaded in free roam; the other 13 the scripts use gave set id -1
/// every time (0.8.0 log), so they were dropped.
pub const GAME_SOUNDS: [(u32, u32, &str); 4] = [
    (0x52056AAE, 0xE7D00E40, "shared"),
    (0x52056AAE, 0x3CA3713B, "shared"),
    (0x52056AAE, 0x41E9CBBB, "shared"),
    (0x1141A368, 0xA5012EDE, "shared"),
];

/// 1-based index into [`GAME_SOUNDS`] waiting for the game thread (0 = none).
static PENDING: AtomicUsize = AtomicUsize::new(0);
/// When the queued sound was asked for: one that waited past [`STALE_AFTER`] (picked outside a
/// session, where nothing services it) is dropped, not played minutes later.
static PENDING_AT: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
const STALE_AFTER: std::time::Duration = std::time::Duration::from_millis(1500);
/// The last game sound id we made (-1 = none), freed before the next one.
static LAST_SOUND: AtomicI64 = AtomicI64::new(-1);
/// Set id of [`LAST_SOUND`], freed with it (0.14.0).
static LAST_SET: AtomicI64 = AtomicI64::new(-1);

/// The game's script sound table (RVA, 16 slots of 0x80; read from the PLAY_FRONTEND handler 0x04C0F5C0).
/// PLAY only sets slot+0x79 = 1; the game's update (0x04862C40) plays it once vtable+0x20 says "ready".
const SOUND_TABLE_RVA: usize = 0x0AA5_2808;
const WATCH_FOR: std::time::Duration = std::time::Duration::from_secs(3);

/// The running script thread's context: `[TLS slot 0] + 0x1478` (read by 0x04F61F00 as
/// `ctx -> [+8] thread -> +0x348 id`). Null on our main-tick call, so the game gave every sound
/// no owner script and never made it "ready" (0.8.0 log: play flag stuck at 1, slot+0x18 null).
const TLS_SCRIPT_CTX: usize = 0x1478;
const THREAD_ID_OFF: usize = 0x348;
const THREAD_STATE_OFF: usize = 0x344;
/// `state` 7 = killed (0x01ADE3C0 refuses it).
const THREAD_KILLED: u32 = 7;

/// The earliest started live script thread (lowest id): it runs for the whole session, so a
/// sound it owns lives as long as needed.
fn borrow_thread(title_base: u64, rvas: &vicelink_game::rva::RvaTable) -> Option<usize> {
    use vicelink_game::mem::{USER_MIN_ADDR, veh_read};
    let arr_at = (title_base as usize).checked_add(rvas.get("g_scr_threads").unwrap_or(0x09DF_7858) as usize)?;
    let arr = veh_read::<u64>(arr_at)? as usize;
    let count = veh_read::<u16>(arr_at + 8)?;
    if arr < USER_MIN_ADDR {
        return None;
    }
    (0..usize::from(count).min(512))
        .filter_map(|i| veh_read::<u64>(arr + i * 8).map(|t| t as usize))
        .filter(|&t| t >= USER_MIN_ADDR)
        .filter_map(|t| Some((veh_read::<u32>(t + THREAD_ID_OFF)?, veh_read::<u32>(t + THREAD_STATE_OFF)?, t)))
        .filter(|&(id, state, _)| id != 0 && state != THREAD_KILLED)
        .min_by_key(|&(id, _, _)| id)
        .map(|(_, _, t)| t)
}

/// Address of this thread's script-context slot, if TLS slot 0 exists.
#[cfg(all(windows, target_arch = "x86_64"))]
fn tls_ctx_slot() -> Option<usize> {
    let teb_tls: usize;
    // SAFETY: gs:[0x58] is the TEB's ThreadLocalStoragePointer on x64 Windows; reading it is
    // always valid. The pointers behind it are read with veh_read.
    unsafe { core::arch::asm!("mov {}, gs:[0x58]", out(reg) teb_tls, options(nostack, readonly, preserves_flags)) };
    let slot0 = vicelink_game::mem::veh_read::<u64>(teb_tls)? as usize;
    (slot0 >= vicelink_game::mem::USER_MIN_ADDR).then_some(slot0 + TLS_SCRIPT_CTX)
}
#[cfg(not(all(windows, target_arch = "x86_64")))]
fn tls_ctx_slot() -> Option<usize> {
    None
}

/// Runs `f` as if inside script `thread`: puts `{0, thread}` in the script-context slot and
/// restores the old value after. A static scan (depth 7) of the four sound handlers found one
/// read of this slot (0x04F61F0C, the id lookup), nothing else. Does nothing extra when a
/// context is already set (then the game's own script owns the sound).
fn with_script_context<R>(thread: Option<usize>, f: impl FnOnce() -> R) -> (R, bool) {
    use vicelink_game::mem::{veh_read, veh_write};
    let (Some(slot), Some(thread)) = (tls_ctx_slot(), thread) else { return (f(), false) };
    let old = veh_read::<u64>(slot).unwrap_or(1);
    if old != 0 {
        return (f(), false);
    }
    let fake: [u64; 2] = [0, thread as u64];
    if !veh_write::<u64>(slot, fake.as_ptr() as u64) {
        return (f(), false);
    }
    let r = f();
    let _ = veh_write::<u64>(slot, 0);
    (r, true)
}

/// Slot being watched after a play: (sound id, started, last state seen). Main tick only.
static WATCH: std::sync::Mutex<Option<(u32, std::time::Instant, String)>> = std::sync::Mutex::new(None);

/// What the game's slot says: the play flag, the entity link, and which "ready" check it runs.
fn slot_state(title_base: usize, sound: u32) -> String {
    use vicelink_game::mem::veh_read;
    if sound >= 16 || title_base == 0 {
        return format!("slot {sound} out of the table");
    }
    let e = title_base + SOUND_TABLE_RVA + sound as usize * 0x80;
    let vt = veh_read::<u64>(e).unwrap_or(0) as usize;
    let ready_fn = if vt > title_base { veh_read::<u64>(vt + 0x20).map_or(0, |f| (f as usize).wrapping_sub(title_base)) } else { 0 };
    format!(
        "vtable {:#x} ready_fn {:#x} voice(+0x18)={:#x} +0x10={:#x} play(+0x79)={} +0x7a={} entity(+0x74)={:#x} +0x7c={:#x}",
        vt.wrapping_sub(title_base),
        ready_fn,
        veh_read::<u64>(e + 0x18).unwrap_or(0xdead),
        veh_read::<u32>(e + 0x10).unwrap_or(0xdead),
        veh_read::<u8>(e + 0x79).unwrap_or(0xff),
        veh_read::<u8>(e + 0x7a).unwrap_or(0xff),
        veh_read::<u32>(e + 0x74).unwrap_or(0xdead),
        veh_read::<u32>(e + 0x7c).unwrap_or(0xdead),
    )
}

/// After a play: one log line now, one whenever the slot changes, one at the end (finds why it is silent).
fn watch_step(ctx: &TickCtx<'_>) -> Option<String> {
    let mut w = WATCH.lock().unwrap_or_else(|e| e.into_inner());
    let (sound, since, last) = w.as_mut()?;
    let now = slot_state(ctx.title_base as usize, *sound);
    let age = ctx.now.saturating_duration_since(*since);
    let done = age >= WATCH_FOR;
    let line = (done || now != *last).then(|| format!("[sound] slot {sound} after {} ms: {now}{}", age.as_millis(), if done { " (end of watch)" } else { "" }));
    *last = now;
    if done {
        *w = None;
    }
    line
}

/// The player's invite sound (from `mp.ini` `invite_sound`).
static CHOICE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(1);

pub fn set_invite_choice(n: u8) {
    CHOICE.store(n, Ordering::Relaxed);
}

/// Plays the player's invite sound. `false` only when the chime could not start.
pub fn invite() -> bool {
    play_choice(CHOICE.load(Ordering::Relaxed))
}

/// Labels for the Settings choice: index 0 is the chime, `n` is `GAME_SOUNDS[n - 1]`.
pub fn choice_labels() -> Vec<String> {
    std::iter::once("Vice Link Chime".to_owned()).chain((1..=GAME_SOUNDS.len()).map(|n| format!("Game Sound {n}"))).collect()
}

/// Plays invite sound `choice` (0 = chime). `false` only when the chime could not start; a game
/// sound is queued for [`service`], which logs what happened and falls back to the chime.
pub fn play_choice(choice: u8) -> bool {
    match usize::from(choice) {
        0 => chime(),
        n if n <= GAME_SOUNDS.len() => {
            *PENDING_AT.lock().unwrap_or_else(|e| e.into_inner()) = Some(std::time::Instant::now());
            PENDING.store(n, Ordering::Relaxed);
            true
        }
        _ => chime(),
    }
}

/// Game thread, every frame: plays a queued game sound. Returns a log line when it did something.
pub fn service(ctx: &TickCtx<'_>, gt: &GameThread) -> Option<String> {
    let n = PENDING.swap(0, Ordering::Relaxed);
    if n == 0 {
        return watch_step(ctx);
    }
    let asked = PENDING_AT.lock().unwrap_or_else(|e| e.into_inner()).take();
    if asked.is_some_and(|t| t.elapsed() > STALE_AFTER) {
        return Some(format!("[sound] game sound {n} asked for outside a session: not played late"));
    }
    let call = |key: &str, fallback: u64, args: &[Arg]| natives::call(gt, ctx.title_base, ctx.rvas.get(key).unwrap_or(fallback), args);
    let thread = borrow_thread(ctx.title_base, ctx.rvas);
    let (line, borrowed) = with_script_context(thread, || play_now(ctx, &call, n));
    line.map(|l| format!("{l} (script context: {})", if borrowed { "borrowed" } else { "none" }))
}

fn play_now(ctx: &TickCtx<'_>, call: &dyn Fn(&str, u64, &[Arg]) -> Option<[u64; 2]>, n: usize) -> Option<String> {
    let (set_hash, sound_hash, from) = GAME_SOUNDS[n - 1];
    let prev = LAST_SOUND.swap(-1, Ordering::Relaxed);
    if prev >= 0 {
        let _ = call("native.audio_sound_set_sound_cleanup", rva::AUDIO_SOUND_SET_SOUND_CLEANUP, &[Arg::U32(prev as u32)]);
    }
    let prev_set = LAST_SET.swap(-1, Ordering::Relaxed);
    if prev_set >= 0 {
        let _ = call("native.audio_sound_set_cleanup", rva::AUDIO_SOUND_SET_CLEANUP, &[Arg::U32(prev_set as u32)]);
    }
    let fail = |why: String| {
        let chimed = chime();
        Some(format!("[sound] game sound {n} ({set_hash:#010x}/{sound_hash:#010x} from {from}) failed: {why}; played the chime instead ({chimed})"))
    };
    let Some(set) = call("native.audio_sound_set_create", rva::AUDIO_SOUND_SET_CREATE, &[Arg::U32(set_hash)]).map(natives::ret_i32) else {
        return fail("sound set call refused".into());
    };
    if set < 0 {
        return fail(format!("sound set id {set}"));
    }
    let Some(sound) = call("native.audio_sound_set_sound_create", rva::AUDIO_SOUND_SET_SOUND_CREATE, &[Arg::U32(set as u32), Arg::U32(sound_hash)]).map(natives::ret_i32) else {
        return fail("sound call refused".into());
    };
    if sound < 0 {
        return fail(format!("sound id {sound} (set {set})"));
    }
    let played = call("native.audio_sound_set_sound_play_frontend", rva::AUDIO_SOUND_SET_SOUND_PLAY_FRONTEND, &[Arg::U32(sound as u32)]).is_some();
    LAST_SOUND.store(i64::from(sound), Ordering::Relaxed);
    LAST_SET.store(i64::from(set), Ordering::Relaxed);
    let state = slot_state(ctx.title_base as usize, sound as u32);
    *WATCH.lock().unwrap_or_else(|e| e.into_inner()) = Some((sound as u32, ctx.now, state.clone()));
    Some(format!("[sound] game sound {n} ({set_hash:#010x}/{sound_hash:#010x} from {from}): set {set}, sound {sound}, play {}; slot: {state}", if played { "sent" } else { "REFUSED" }))
}

/// Plays the Vice Link invite sound (returns at once). `false` when Windows could not start it.
pub fn chime() -> bool {
    play(Cue::Invite)
}

/// The mod's own sounds: Kenney's CC0 packs "Music Jingles", "Interface Sounds" and "Digital
/// Audio" (`mp/data/sounds/LICENSE-Kenney.txt`), made mono 22 kHz at a medium level.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cue {
    Win,
    Lose,
    Draw,
    Invite,
    /// 3, 2, 1.
    Count,
    /// GO / FIGHT.
    Go,
    /// We took someone down.
    Kill,
    LastMinute,
    /// A race finished (not first).
    Finish,
    Checkpoint,
    /// Each second outside a match's border.
    Outside,
    Message,
    Friend,
    Error,
}

impl Cue {
    pub const ALL: [Cue; 14] = [
        Cue::Win, Cue::Lose, Cue::Draw, Cue::Invite, Cue::Count, Cue::Go, Cue::Kill, Cue::LastMinute,
        Cue::Finish, Cue::Checkpoint, Cue::Outside, Cue::Message, Cue::Friend, Cue::Error,
    ];

    fn wav(self) -> &'static [u8] {
        match self {
            Cue::Win => include_bytes!("../data/sounds/win.wav"),
            Cue::Lose => include_bytes!("../data/sounds/lose.wav"),
            Cue::Draw => include_bytes!("../data/sounds/draw.wav"),
            Cue::Invite => include_bytes!("../data/sounds/invite.wav"),
            Cue::Count => include_bytes!("../data/sounds/count.wav"),
            Cue::Go => include_bytes!("../data/sounds/go.wav"),
            Cue::Kill => include_bytes!("../data/sounds/kill.wav"),
            Cue::LastMinute => include_bytes!("../data/sounds/last_minute.wav"),
            Cue::Finish => include_bytes!("../data/sounds/finish.wav"),
            Cue::Checkpoint => include_bytes!("../data/sounds/checkpoint.wav"),
            Cue::Outside => include_bytes!("../data/sounds/outside.wav"),
            Cue::Message => include_bytes!("../data/sounds/message.wav"),
            Cue::Friend => include_bytes!("../data/sounds/friend.wav"),
            Cue::Error => include_bytes!("../data/sounds/error.wav"),
        }
    }
}

/// Settings "Vice Link Sounds" (`mp.ini` `mod_sounds`).
static ENABLED: AtomicBool = AtomicBool::new(true);

pub fn set_enabled(on: bool) {
    ENABLED.store(on, Ordering::Relaxed);
}

/// Plays `cue` (returns at once). `false` when sounds are off or Windows could not start it.
/// shortcut: `PlaySoundW` plays one sound at a time (a new one cuts the last) and follows the
/// Windows volume of the game, not its sliders; use a mixer if players ask for overlap.
pub fn play(cue: Cue) -> bool {
    if !ENABLED.load(Ordering::Relaxed) {
        return false;
    }
    #[cfg(not(windows))]
    return { let _ = cue.wav(); true };
    #[cfg(windows)]
    {
        use windows_sys::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT};
        let wav = cue.wav();
        // SAFETY: with SND_MEMORY the "name" is a pointer to a complete WAV image; the bytes are
        // in the binary for the life of the process, so async playback never reads freed memory.
        unsafe { PlaySoundW(wav.as_ptr().cast(), std::ptr::null_mut(), SND_MEMORY | SND_ASYNC | SND_NODEFAULT) != 0 }
    }
}

/// What the HUD shows that has a sound: the big word, the callout (with its phase, so a second
/// "ENEMY DOWN" is heard), the race progress and the seconds outside a border.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HudSounds {
    pub big: String,
    pub callout: String,
    pub callout_phase: u16,
    pub progress: String,
    pub outside_s: Option<u32>,
}

/// The one sound for what changed from `last` to `now` (the most important first).
pub fn cue_for(last: &HudSounds, now: &HudSounds) -> Option<Cue> {
    if now.big != last.big {
        let b = now.big.as_str();
        let cue = match b {
            "3" | "2" | "1" => Some(Cue::Count),
            "GO" | "FIGHT" => Some(Cue::Go),
            "VICTORY" | "1ST" => Some(Cue::Win),
            "DEFEAT" => Some(Cue::Lose),
            "DRAW" => Some(Cue::Draw),
            // A race place: 2ND, 3RD, 11TH…
            _ if b.len() > 2 && b.as_bytes()[0].is_ascii_digit() && ["ND", "RD", "TH", "ST"].iter().any(|s| b.ends_with(s)) => Some(Cue::Finish),
            _ => None,
        };
        if cue.is_some() {
            return cue;
        }
    }
    if !now.callout.is_empty() && (now.callout != last.callout || now.callout_phase < last.callout_phase) {
        return Some(match now.callout.as_str() {
            "ENEMY DOWN" => Cue::Kill,
            "ONE MINUTE LEFT" => Cue::LastMinute,
            "YOUR TEAM TAKES THE LEAD" => Cue::Go,
            _ => Cue::Count,
        });
    }
    if !now.progress.is_empty() && !last.progress.is_empty() && now.progress != last.progress {
        return Some(Cue::Checkpoint);
    }
    match (last.outside_s, now.outside_s) {
        (a, Some(s)) if a != Some(s) => Some(Cue::Outside),
        _ => None,
    }
}

static LAST_HUD: std::sync::Mutex<Option<HudSounds>> = std::sync::Mutex::new(None);

/// Called with every HUD refresh: plays what changed.
pub fn hud_changed(now: HudSounds) {
    let cue = {
        let mut last = LAST_HUD.lock().unwrap_or_else(|e| e.into_inner());
        let cue = last.as_ref().and_then(|l| cue_for(l, &now));
        *last = Some(now);
        cue
    };
    if let Some(c) = cue {
        let _ = play(c);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choices_cover_the_chime_and_every_game_sound() {
        let labels = choice_labels();
        assert_eq!(labels.len(), GAME_SOUNDS.len() + 1);
        assert_eq!(labels[0], "Vice Link Chime");
        assert!(play_choice(3));
        assert_eq!(PENDING.swap(0, Ordering::Relaxed), 3);
    }

    #[test]
    fn every_sound_is_a_short_medium_wav() {
        for c in Cue::ALL {
            let w = c.wav();
            assert_eq!((&w[..4], &w[8..16]), (&b"RIFF"[..], &b"WAVEfmt "[..]), "{c:?}");
            assert_eq!(u32::from_le_bytes([w[4], w[5], w[6], w[7]]) as usize, w.len() - 8, "{c:?}");
            let rate = u32::from_le_bytes([w[24], w[25], w[26], w[27]]);
            let secs = (w.len() - 44) as f32 / 2.0 / rate as f32;
            assert!(secs > 0.05 && secs < 1.6, "{c:?}: {secs} s");
            let peak = w[44..].chunks(2).map(|b| i16::from_le_bytes([b[0], b[1]]).unsigned_abs()).max().unwrap();
            assert!(peak > 8000 && peak < 16000, "{c:?} medium: {peak}");
        }
    }

    #[test]
    fn the_hud_says_which_sound() {
        let h = |big: &str, callout: &str, phase: u16, progress: &str, outside: Option<u32>| HudSounds {
            big: big.into(), callout: callout.into(), callout_phase: phase, progress: progress.into(), outside_s: outside,
        };
        let none = HudSounds::default();
        assert_eq!(cue_for(&none, &h("GET READY", "", 0, "", None)), None);
        assert_eq!(cue_for(&h("GET READY", "", 0, "", None), &h("3", "", 0, "", None)), Some(Cue::Count));
        assert_eq!(cue_for(&h("3", "", 0, "", None), &h("3", "", 0, "", None)), None, "once per number");
        assert_eq!(cue_for(&h("1", "", 0, "", None), &h("FIGHT", "", 0, "", None)), Some(Cue::Go));
        assert_eq!(cue_for(&none, &h("VICTORY", "", 0, "", None)), Some(Cue::Win));
        assert_eq!(cue_for(&none, &h("DEFEAT", "", 0, "", None)), Some(Cue::Lose));
        assert_eq!(cue_for(&none, &h("DRAW", "", 0, "", None)), Some(Cue::Draw));
        assert_eq!(cue_for(&none, &h("1ST", "", 0, "", None)), Some(Cue::Win));
        assert_eq!(cue_for(&none, &h("12TH", "", 0, "", None)), Some(Cue::Finish));
        // A second kill with the same callout is heard (its phase starts again).
        let k1 = h("", "ENEMY DOWN", 600, "", None);
        assert_eq!(cue_for(&none, &h("", "ENEMY DOWN", 0, "", None)), Some(Cue::Kill));
        assert_eq!(cue_for(&h("", "ENEMY DOWN", 100, "", None), &k1), None);
        assert_eq!(cue_for(&k1, &h("", "ENEMY DOWN", 20, "", None)), Some(Cue::Kill));
        assert_eq!(cue_for(&none, &h("", "ONE MINUTE LEFT", 0, "", None)), Some(Cue::LastMinute));
        assert_eq!(cue_for(&h("", "", 0, "CHECKPOINT 1/9", None), &h("", "", 0, "CHECKPOINT 2/9", None)), Some(Cue::Checkpoint));
        assert_eq!(cue_for(&none, &h("", "", 0, "CHECKPOINT 1/9", None)), None, "the race panel appearing is not a checkpoint");
        assert_eq!(cue_for(&none, &h("", "", 0, "", Some(0))), Some(Cue::Outside));
        assert_eq!(cue_for(&h("", "", 0, "", Some(0)), &h("", "", 0, "", Some(0))), None);
        assert_eq!(cue_for(&h("", "", 0, "", Some(0)), &h("", "", 0, "", Some(1))), Some(Cue::Outside));
    }
}
