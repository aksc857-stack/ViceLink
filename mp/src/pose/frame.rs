// SPDX-License-Identifier: GPL-3.0-or-later
// Portions ported from SixM (https://github.com/traidy2222/sixm), mods/sixm/src/pose.rs, GPL-3.0-or-later.
//! Remote players' poses written where the game builds a skeleton (0.21.0).
//!
//! An animation moves about 80 of a person's ~560 shared bones. The game works out the rest
//! (muscles, joints, clothes) from those in the job at title+0x48B3530, then builds the skeleton
//! at title+0x4DA5740. We write a copy's animated bones (turn and place under the parent) into
//! the pose data before both, so the game itself works out everything after them: the weapon in
//! the hand (attachments read the built skeleton), hit capsules, clothes. Before 0.21.0 the pose
//! was swapped into the GPU upload only, the game's skeleton never held it, and the gun floated
//! beside the posed hand.
//!
//! Driven bones (worked out by the game) are learned per rig and never sent or written: written
//! as turns without their places, bodies and shirts tore (SixM, 2026-12-12).
//!
//! The two entries are patched only when their first 19 bytes are the ones they were read from
//! (game 1.0.2.1), with every other game thread suspended and none inside those bytes.
//!
//! 0.22.0: another mod may have hooked an entry first (a 0.21.0 player on VODKA got "not the one
//! these hooks were made for" and no poses at all, both ways). When the entry starts with that
//! mod's jump, we go in front of it: only the jump's own target is changed, so its code (and
//! its way back into the game) stays as it was, and our trampoline calls it.

use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use vicelink_game::mem::{USER_MIN_ADDR, veh_read};
use vicelink_game::ped::skeleton::{OFF_PART0_PARENTS, OFF_SKEL_PARENTS_SUB, OFF_SKEL_PART0, read_skeleton_header};

/// The job that works out driven bones: `(job)`; job+0x28 the pose data, *(job+0x40)+0x40 the
/// skeleton, *(*(job+0x48))+0x20 each bone's slots in the data.
pub const DRIVERS_RVA: usize = 0x48B_3530;
const DRIVERS_ENTRY: [u8; 19] =
    [0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x81, 0xEC, 0xC8, 0x00, 0x00, 0x00];
/// Builds a skeleton from its pose data: `(skeleton, data, slots, _)`. A body far off skips the
/// driver job, so the pose is written again here.
pub const COMPOSE_RVA: usize = 0x4DA_5740;
const COMPOSE_ENTRY: [u8; 19] =
    [0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x81, 0xEC, 0x28, 0x01, 0x00, 0x00];

/// Driver steps seen on a rig before its driven bones count as known (a body has about six a
/// frame, each for other bones).
const STEPS_TO_KNOW: usize = 60;
/// A pose not refreshed for this long is left alone: our tick stopped publishing it.
const STALE: Duration = Duration::from_millis(250);
/// Most bones a rig may have here (the game's shared bone counts are ~560).
const MAX_SHARED: usize = 1024;

type Quat = [f32; 4];

/// What the game has shown of a rig's shared bones.
pub struct Bones {
    driven: Vec<AtomicBool>,
    animated: Vec<AtomicBool>,
    seen: AtomicUsize,
    print: u32,
}

impl Bones {
    fn new(shared: usize, print: u32) -> Self {
        let none = || (0..shared).map(|_| AtomicBool::new(false)).collect();
        Self { driven: none(), animated: none(), seen: AtomicUsize::new(0), print }
    }
    fn driven(&self, i: usize) -> bool {
        self.driven.get(i).is_some_and(|d| d.load(Ordering::Relaxed))
    }
    /// Moved by an animation at some time, and not worked out by the game.
    pub fn animated(&self, i: usize) -> bool {
        !self.driven(i) && self.animated.get(i).is_some_and(|a| a.load(Ordering::Relaxed))
    }
    /// Whether enough driver steps were seen to tell a driven bone.
    pub fn known(&self) -> bool {
        self.seen.load(Ordering::Relaxed) >= STEPS_TO_KNOW
    }
    pub fn shared(&self) -> usize {
        self.driven.len()
    }
}

/// One copy's pose for its skeleton, refreshed by our tick.
pub struct FramePose {
    /// Local turn per shared bone, `None` where none was sent.
    pub rot: Vec<Option<Quat>>,
    /// Local places of a few bones (root, pelvis, bones that moved).
    pub pos: Vec<(usize, [f32; 3])>,
    /// `1` shows the pose; less blends it with the game's own animation.
    pub weight: f32,
    pub bones: Arc<Bones>,
    pub at: Instant,
}

static TARGETS: RwLock<Option<HashMap<usize, Arc<FramePose>>>> = RwLock::new(None);
/// Our own skeleton(s), whose bones are learned while we send them.
static LEARNING: RwLock<Option<HashMap<usize, Arc<Bones>>>> = RwLock::new(None);
static RIGS: RwLock<Option<HashMap<u32, Arc<Bones>>>> = RwLock::new(None);
static DRIVERS_TRAMPOLINE: AtomicUsize = AtomicUsize::new(0);
static COMPOSE_TRAMPOLINE: AtomicUsize = AtomicUsize::new(0);
static HOOKED: AtomicBool = AtomicBool::new(false);
/// Bytes to put back on unload: `(address, original bytes)`.
static RESTORE: std::sync::Mutex<Vec<(usize, Vec<u8>)>> = std::sync::Mutex::new(Vec::new());
static BASE: AtomicUsize = AtomicUsize::new(0);
static WRITES: AtomicU64 = AtomicU64::new(0);
static DRIVER_STEPS: AtomicU64 = AtomicU64::new(0);
static FAULTS: AtomicU64 = AtomicU64::new(0);
/// Rigs that just became known: (print, shared bones, animated, driven), for the log.
static NEWLY_KNOWN: std::sync::Mutex<Vec<(u32, usize, usize, usize)>> = std::sync::Mutex::new(Vec::new());

/// Lines for the rigs learned since the last call.
pub fn take_learned() -> Vec<String> {
    NEWLY_KNOWN.lock().map_or_else(
        |_| Vec::new(),
        |mut n| {
            n.drain(..)
                .map(|(print, shared, animated, driven)| {
                    format!("[pose] rig {print:#010x} learned after {STEPS_TO_KNOW} steps: {shared} shared bones, {animated} moved by animation (sent and written), {driven} worked out by the game (never touched)")
                })
                .collect()
        },
    )
}

/// 0.26.0: learned rigs are kept in `rigs.cache` in the data folder, so a known body is posed
/// from the first frame of the next game (learning took up to ~40 s).
const RIGS_FILE: &str = "rigs.cache";
/// First line of the cache: its format and the game build the bones were read from.
const RIGS_HEADER: &str = "vicelink-rigs 1 game 1.0.2.1";
static RIGS_DIR: RwLock<Option<std::path::PathBuf>> = RwLock::new(None);

fn bits_hex(v: &[AtomicBool]) -> String {
    v.chunks(4).map(|c| {
        let n = c.iter().enumerate().fold(0u8, |n, (i, b)| n | (u8::from(b.load(Ordering::Relaxed)) << i));
        char::from_digit(u32::from(n), 16).unwrap_or('0')
    }).collect()
}

fn hex_bits(s: &str, len: usize) -> Option<Vec<AtomicBool>> {
    if s.len() != len.div_ceil(4) {
        return None;
    }
    let mut out = Vec::with_capacity(len);
    for c in s.chars() {
        let n = c.to_digit(16)?;
        for i in 0..4 {
            if out.len() < len {
                out.push(AtomicBool::new(n & (1 << i) != 0));
            }
        }
    }
    Some(out)
}

/// The cache text of every known rig.
fn rigs_text() -> String {
    let mut lines = vec![RIGS_HEADER.to_string()];
    if let Some(all) = RIGS.read().ok().and_then(|r| r.clone()) {
        let mut rigs: Vec<_> = all.values().filter(|b| b.known()).cloned().collect();
        rigs.sort_by_key(|b| b.print);
        for b in rigs {
            lines.push(format!("{:08x} {} {} {}", b.print, b.shared(), bits_hex(&b.driven), bits_hex(&b.animated)));
        }
    }
    lines.join("\n") + "\n"
}

/// Reads rigs from cache text; a bad line is skipped, a cache of another format or game is not used.
fn rigs_from_text(text: &str) -> Vec<Bones> {
    let mut lines = text.lines();
    if lines.next() != Some(RIGS_HEADER) {
        return Vec::new();
    }
    lines
        .filter_map(|l| {
            let mut f = l.split(' ');
            let print = u32::from_str_radix(f.next()?, 16).ok()?;
            let shared: usize = f.next()?.parse().ok()?;
            if shared == 0 || shared > MAX_SHARED {
                return None;
            }
            let driven = hex_bits(f.next()?, shared)?;
            let animated = hex_bits(f.next()?, shared)?;
            f.next().is_none().then(|| Bones { driven, animated, seen: AtomicUsize::new(STEPS_TO_KNOW), print })
        })
        .collect()
}

/// Loads the rig cache from `dir` (once at start); returns how many rigs it had.
pub fn load_rigs(dir: &std::path::Path) -> usize {
    if let Ok(mut d) = RIGS_DIR.write() {
        *d = Some(dir.to_path_buf());
    }
    let Ok(text) = std::fs::read_to_string(dir.join(RIGS_FILE)) else { return 0 };
    let rigs = rigs_from_text(&text);
    let n = rigs.len();
    if let Ok(mut all) = RIGS.write() {
        let map = all.get_or_insert_default();
        for b in rigs {
            map.entry(b.print).or_insert_with(|| Arc::new(b));
        }
    }
    n
}

/// Writes the known rigs to the cache (when one became known). Errors are left to the caller's log.
pub fn save_rigs() -> std::io::Result<()> {
    let Some(dir) = RIGS_DIR.read().ok().and_then(|d| d.clone()) else { return Ok(()) };
    let tmp = dir.join(format!("{RIGS_FILE}.tmp"));
    std::fs::write(&tmp, rigs_text())?;
    std::fs::rename(&tmp, dir.join(RIGS_FILE))
}

/// The bones known so far of the rig with `print` (shared bone count `shared`).
pub fn rig_bones(print: u32, shared: usize) -> Arc<Bones> {
    if let Some(b) = RIGS.read().ok().and_then(|r| r.as_ref()?.get(&print).cloned())
        && b.shared() == shared
    {
        return b;
    }
    let Ok(mut all) = RIGS.write() else { return Arc::new(Bones::new(shared, print)) };
    let entry = all.get_or_insert_default().entry(print).or_insert_with(|| Arc::new(Bones::new(shared, print)));
    if entry.shared() != shared {
        *entry = Arc::new(Bones::new(shared, print));
    }
    entry.clone()
}

/// Learns our own skeleton's bones from the game's steps while we send its pose.
pub fn learn_own(skeleton: u64, bones: Arc<Bones>) {
    if let Ok(mut l) = LEARNING.write() {
        let map = l.get_or_insert_default();
        map.retain(|&s, _| s == skeleton as usize);
        map.insert(skeleton as usize, bones);
    }
}

/// Shows `pose` on `skeleton` from its next build on.
pub fn publish(skeleton: u64, pose: FramePose) {
    if let Ok(mut t) = TARGETS.write() {
        let map = t.get_or_insert_default();
        map.retain(|_, p| p.at.elapsed() <= STALE);
        map.insert(skeleton as usize, Arc::new(pose));
    }
}

/// Stops posing `skeleton` (its copy stopped taking poses or is gone).
pub fn forget(skeleton: u64) {
    if let Ok(mut t) = TARGETS.write()
        && let Some(map) = t.as_mut()
    {
        map.remove(&(skeleton as usize));
    }
}

pub fn clear() {
    if let Ok(mut t) = TARGETS.write() {
        *t = None;
    }
    if let Ok(mut l) = LEARNING.write() {
        *l = None;
    }
}

pub fn hooked() -> bool {
    HOOKED.load(Ordering::Acquire)
}

/// `(bone writes, driver steps seen, faults caught)` since start, for the log.
pub fn counters() -> (u64, u64, u64) {
    (WRITES.load(Ordering::Relaxed), DRIVER_STEPS.load(Ordering::Relaxed), FAULTS.load(Ordering::Relaxed))
}

/// A skeleton's shared bone count and the print of their parents (FNV-1a over the count and each
/// parent, `0xFFFF` for none): two bodies take each other's poses only on the same print.
pub fn rig_of(skeleton: u64) -> Option<(usize, u32)> {
    let h = read_skeleton_header(skeleton)?;
    let shared = usize::try_from(h.part0_bones).ok().filter(|&n| (1..=MAX_SHARED).contains(&n))?;
    let parents = parents_of(skeleton, shared)?;
    let mut hash: u32 = 0x811C_9DC5;
    let mut eat = |b: u8| {
        hash ^= u32::from(b);
        hash = hash.wrapping_mul(0x0100_0193);
    };
    for b in (shared as u32).to_le_bytes() {
        eat(b);
    }
    for p in &parents {
        for b in p.map_or(u16::MAX, |p| p as u16).to_le_bytes() {
            eat(b);
        }
    }
    Some((shared, hash))
}

/// Each shared bone's parent (`None` for a root). A parent is always a lower index.
pub fn parents_of(skeleton: u64, shared: usize) -> Option<Vec<Option<usize>>> {
    let part0 = veh_read::<u64>((skeleton + OFF_SKEL_PART0) as usize)? as usize;
    let table = veh_read::<u64>(part0 + OFF_PART0_PARENTS as usize)? as usize;
    if table < USER_MIN_ADDR {
        return None;
    }
    let _ = OFF_SKEL_PARENTS_SUB; // parents past the shared bones: never sent, never needed here
    (0..shared)
        .map(|i| veh_read::<i16>(table + 2 * i).map(|p| usize::try_from(p).ok().filter(|&p| p < i)))
        .collect()
}

/// A bone's slots in the pose data: (turn, place); `None` where the data has no room for it.
///
/// # Safety
/// `map` is the slot map of the pose data at `frame`, with more than `i` bones.
unsafe fn slots(frame: usize, map: usize, i: usize) -> (Option<*mut [f32; 4]>, Option<*mut [f32; 4]>) {
    // SAFETY: by the caller's contract; 12 bytes per bone, u16 place then u16 turn, in 4-byte units.
    let (t, q) = unsafe {
        let m = (map + 12 * i) as *const u16;
        (m.read_unaligned(), m.add(1).read_unaligned())
    };
    let slot = |v: u16| (v & 0x8000 == 0).then(|| (frame + 4 * usize::from(v)) as *mut [f32; 4]);
    (slot(q), slot(t))
}

fn blend(a: Quat, b: Quat, t: f32) -> Quat {
    let side = if (0..4).map(|k| a[k] * b[k]).sum::<f32>() < 0.0 { -1.0 } else { 1.0 };
    let mix: Quat = std::array::from_fn(|k| a[k] * side * (1.0 - t) + b[k] * t);
    let n = mix.iter().map(|v| v * v).sum::<f32>().sqrt();
    if n > 0.001 { mix.map(|v| v / n) } else { b }
}

/// Writes `pose` into the pose data `skeleton` is about to be built from.
///
/// # Safety
/// `frame` and `map` are the pose data the game is building `skeleton` from on this thread.
unsafe fn write(skeleton: usize, frame: usize, map: usize, pose: &FramePose) {
    let Some(h) = read_skeleton_header(skeleton as u64) else { return };
    let shared = h.part0_bones as usize;
    // A driven bone written before it is known as one would never be worked out again.
    if shared != pose.bones.shared() || !pose.bones.known() || pose.weight <= 0.0 {
        return;
    }
    let w = pose.weight.min(1.0);
    // SAFETY (whole block): slots inside the data the game handed this build.
    unsafe {
        for (i, q) in pose.rot.iter().enumerate().take(shared) {
            let Some(q) = q else { continue };
            if pose.bones.driven(i) {
                continue;
            }
            let Some(slot) = slots(frame, map, i).0 else { continue };
            let q = if w < 1.0 {
                let game = slot.read_unaligned();
                let norm = game.iter().map(|x| x * x).sum::<f32>();
                if !(0.8..1.2).contains(&norm) {
                    continue;
                }
                blend(game, *q, w)
            } else {
                *q
            };
            slot.write_unaligned(q);
        }
        for &(i, v) in &pose.pos {
            if i >= shared || pose.bones.driven(i) {
                continue;
            }
            let Some(slot) = slots(frame, map, i).1 else { continue };
            let v = if w < 1.0 {
                let game = slot.read_unaligned();
                if !game[..3].iter().all(|x| x.is_finite()) {
                    continue;
                }
                std::array::from_fn(|k| game[k] + (v[k] - game[k]) * w)
            } else {
                v
            };
            slot.write_unaligned([v[0], v[1], v[2], 0.0]);
        }
    }
    WRITES.fetch_add(1, Ordering::Relaxed);
}

fn target_of(skeleton: usize) -> Option<Arc<FramePose>> {
    TARGETS
        .read()
        .ok()
        .and_then(|t| t.as_ref()?.get(&skeleton).cloned())
        .filter(|p| p.at.elapsed() <= STALE)
}

type Fn4 = extern "system" fn(usize, usize, usize, usize) -> usize;

fn tramp(t: &AtomicUsize) -> Fn4 {
    // SAFETY: set before the entry was patched; runs the moved bytes and goes on in the game.
    unsafe { std::mem::transmute::<usize, Fn4>(t.load(Ordering::Acquire)) }
}

extern "system" fn compose_hook(skeleton: usize, frame: usize, map: usize, d: usize) -> usize {
    if catch_unwind(AssertUnwindSafe(|| {
        if let Some(p) = target_of(skeleton) {
            // SAFETY: the pose data the game is about to build this skeleton from.
            unsafe { write(skeleton, frame, map, &p) };
        }
    }))
    .is_err()
    {
        FAULTS.fetch_add(1, Ordering::Relaxed);
    }
    tramp(&COMPOSE_TRAMPOLINE)(skeleton, frame, map, d)
}

thread_local! {
    static TURNS: std::cell::RefCell<Vec<u32>> = const { std::cell::RefCell::new(Vec::new()) };
}

extern "system" fn drivers_hook(job: usize, b: usize, c: usize, d: usize) -> usize {
    let run = || tramp(&DRIVERS_TRAMPOLINE)(job, b, c, d);
    let parts = (|| {
        let frame = veh_read::<usize>(job + 0x28)?;
        let creature = veh_read::<usize>(job + 0x40)?;
        let map = veh_read::<usize>(veh_read::<usize>(job + 0x48)?)?;
        let skeleton = veh_read::<usize>(creature + 0x40)?;
        (frame >= USER_MIN_ADDR && map >= USER_MIN_ADDR && skeleton >= USER_MIN_ADDR).then_some((skeleton, frame, map + 0x20))
    })();
    let Some((skeleton, frame, map)) = parts else { return run() };
    let mut bones = None;
    if let Ok(Some(p)) = catch_unwind(AssertUnwindSafe(|| target_of(skeleton))) {
        // SAFETY: the job's own pose data.
        if catch_unwind(AssertUnwindSafe(|| unsafe { write(skeleton, frame, map, &p) })).is_err() {
            FAULTS.fetch_add(1, Ordering::Relaxed);
        }
        bones = Some(p.bones.clone());
    }
    if bones.is_none() {
        bones = LEARNING.read().ok().and_then(|l| l.as_ref()?.get(&skeleton).cloned());
    }
    match bones {
        Some(bones) => learned(skeleton, frame, map, &bones, run),
        None => run(),
    }
}

/// Runs the game's driver step and notes which bones it worked out.
fn learned(skeleton: usize, frame: usize, map: usize, bones: &Bones, run: impl FnOnce() -> usize) -> usize {
    let shared = bones.shared();
    if read_skeleton_header(skeleton as u64).is_none_or(|h| h.part0_bones as usize != shared) {
        return run();
    }
    // SAFETY: the running job's own pose data, its bones below `shared`.
    let first = |i: usize| unsafe { slots(frame, map, i).0.map(|p| p.cast::<u32>().read_unaligned()) };
    let mut before = TURNS.take();
    before.clear();
    before.extend((0..shared).map(|i| first(i).unwrap_or(u32::MAX)));
    let result = run();
    for (i, &was) in before.iter().enumerate() {
        // All ones in the data means no value: the rest pose is used.
        if first(i).is_none_or(|v| v == u32::MAX) {
            continue;
        }
        let which = if was != u32::MAX { &bones.animated } else { &bones.driven };
        which[i].store(true, Ordering::Relaxed);
    }
    if bones.seen.fetch_add(1, Ordering::Relaxed) + 1 == STEPS_TO_KNOW
        && let Ok(mut n) = NEWLY_KNOWN.lock()
    {
        let count = |v: &[AtomicBool]| v.iter().filter(|b| b.load(Ordering::Relaxed)).count();
        n.push((bones.print, bones.shared(), (0..bones.shared()).filter(|&i| bones.animated(i)).count(), count(&bones.driven)));
    }
    DRIVER_STEPS.fetch_add(1, Ordering::Relaxed);
    TURNS.set(before);
    result
}

fn abs_jump(to: usize) -> [u8; 14] {
    let mut j = [0xFF, 0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    j[6..].copy_from_slice(&to.to_le_bytes());
    j
}

/// What an entry starts with, when it is not the game's own code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Jump {
    /// `E9 rel32`: patched with a jump to a stub near the game.
    Rel32 { target: usize },
    /// `FF 25 00000000` + address: the address is swapped.
    Abs { target: usize },
    /// `48 B8` address `FF E0` (mov rax / jmp rax): the address is swapped.
    MovRax { target: usize },
    /// `FF 25 rel32`: jumps through a pointer at `slot`; the pointer is swapped.
    Slot { slot: usize },
}

/// The jump another mod put at `at`, from its first bytes (`None`: not a jump we can follow).
fn classify(at: usize, b: &[u8; 19]) -> Option<Jump> {
    let u64_at = |i: usize| usize::from_le_bytes(b[i..i + 8].try_into().unwrap_or_default());
    let rel_at = |i: usize| i32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]) as isize;
    match b {
        [0xE9, ..] => Some(Jump::Rel32 { target: (at as isize + 5 + rel_at(1)) as usize }),
        [0xFF, 0x25, 0, 0, 0, 0, ..] => Some(Jump::Abs { target: u64_at(6) }),
        [0xFF, 0x25, ..] => Some(Jump::Slot { slot: (at as isize + 6 + rel_at(2)) as usize }),
        [0x48, 0xB8, _, _, _, _, _, _, _, _, 0xFF, 0xE0, ..] => Some(Jump::MovRax { target: u64_at(2) }),
        _ => None,
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02X}")).collect::<Vec<_>>().join(" ")
}

/// A trampoline that runs `entry` then jumps back to `at + 19`, or (chained) jumps to `target`.
fn trampoline(entry: Option<&[u8; 19]>, at: usize, target: usize) -> Result<usize, String> {
    let t = sys::alloc_exec(64).ok_or("no executable memory for a trampoline")?;
    // SAFETY: our own fresh 64-byte RWX block.
    unsafe {
        match entry {
            Some(e) => {
                std::ptr::copy_nonoverlapping(e.as_ptr(), t as *mut u8, 19);
                std::ptr::copy_nonoverlapping(abs_jump(at + 19).as_ptr(), (t + 19) as *mut u8, 14);
            }
            None => std::ptr::copy_nonoverlapping(abs_jump(target).as_ptr(), t as *mut u8, 14),
        }
    }
    Ok(t)
}

/// Patches both entries (once). `Ok` says how (in front of another mod or not); `Err` says why
/// nothing was patched, with the bytes found.
pub fn install(base: u64) -> Result<String, String> {
    if HOOKED.load(Ordering::Acquire) {
        return Ok("already installed".to_owned());
    }
    let base = base as usize;
    if base < USER_MIN_ADDR {
        return Err("no game base".to_owned());
    }
    let entries = [
        ("driver job", DRIVERS_RVA, DRIVERS_ENTRY, drivers_hook as *const () as usize, &DRIVERS_TRAMPOLINE),
        ("skeleton build", COMPOSE_RVA, COMPOSE_ENTRY, compose_hook as *const () as usize, &COMPOSE_TRAMPOLINE),
    ];
    // Read and decide for both before writing anything.
    let mut plans = Vec::new();
    for (name, rva, entry, hook, tramp) in entries {
        let at = base + rva;
        let mut there = [0u8; 19];
        if !vicelink_game::mem::veh_read_bytes(at, &mut there) {
            return Err(format!("the {name} code could not be read"));
        }
        if there == entry {
            plans.push((name, at, entry, hook, tramp, None));
            continue;
        }
        let Some(jump) = classify(at, &there) else {
            return Err(format!(
                "the {name} code is not the one these hooks were made for and not a jump we can go in front of (first bytes {}; in {})",
                hex(&there),
                sys::module_of(at)
            ));
        };
        plans.push((name, at, entry, hook, tramp, Some((jump, there))));
    }
    let mut patches: Vec<(usize, Vec<u8>)> = Vec::new();
    let mut restore: Vec<(usize, Vec<u8>)> = Vec::new();
    let mut how = Vec::new();
    for (name, at, entry, hook, tramp, chain) in plans {
        match chain {
            None => {
                if tramp.load(Ordering::Acquire) == 0 {
                    tramp.store(trampoline(Some(&entry), at, 0)?, Ordering::Release);
                }
                let mut patch = vec![0x90u8; 19];
                patch[..14].copy_from_slice(&abs_jump(hook));
                patches.push((at, patch));
                restore.push((at, entry.to_vec()));
                how.push(format!("{name}: game code"));
            }
            Some((jump, there)) => {
                let target = match jump {
                    Jump::Rel32 { target } | Jump::Abs { target } | Jump::MovRax { target } => target,
                    Jump::Slot { slot } => veh_read::<usize>(slot).ok_or_else(|| format!("the {name} jump's pointer could not be read"))?,
                };
                if target < USER_MIN_ADDR {
                    return Err(format!("the {name} jump goes nowhere (first bytes {})", hex(&there)));
                }
                tramp.store(trampoline(None, at, target)?, Ordering::Release);
                let hook_bytes = hook.to_le_bytes().to_vec();
                match jump {
                    Jump::Rel32 { .. } => {
                        let stub = sys::alloc_near(at, 16).ok_or_else(|| format!("no memory near the game for the {name} stub"))?;
                        // SAFETY: our own fresh block near the game.
                        unsafe { std::ptr::copy_nonoverlapping(abs_jump(hook).as_ptr(), stub as *mut u8, 14) };
                        let rel = stub as isize - (at as isize + 5);
                        let rel = i32::try_from(rel).map_err(|_| format!("the {name} stub is too far from the game"))?;
                        let mut p = vec![0xE9];
                        p.extend_from_slice(&rel.to_le_bytes());
                        patches.push((at, p));
                        restore.push((at, there[..5].to_vec()));
                    }
                    Jump::Abs { .. } => {
                        patches.push((at + 6, hook_bytes));
                        restore.push((at + 6, there[6..14].to_vec()));
                    }
                    Jump::MovRax { .. } => {
                        patches.push((at + 2, hook_bytes));
                        restore.push((at + 2, there[2..10].to_vec()));
                    }
                    Jump::Slot { slot } => {
                        patches.push((slot, hook_bytes));
                        restore.push((slot, target.to_le_bytes().to_vec()));
                    }
                }
                how.push(format!("{name}: in front of another mod's hook into {} ({:?}, first bytes {})", sys::module_of(target), jump, hex(&there[..14])));
            }
        }
    }
    sys::patch_code(&patches.iter().map(|(a, p)| (*a, &p[..])).collect::<Vec<_>>()).map_err(str::to_owned)?;
    if let Ok(mut r) = RESTORE.lock() {
        *r = restore;
    }
    BASE.store(base, Ordering::Release);
    HOOKED.store(true, Ordering::Release);
    Ok(how.join("; "))
}

/// Writes game code with every other thread stopped, never while one of them is inside the bytes
/// that change (it would resume in the middle of a new instruction): tries again for a second.
pub(crate) fn patch_code_safely(edits: &[(usize, &[u8])]) -> Result<(), &'static str> {
    sys::patch_code(edits)
}

/// Puts both entries back as they were (on unload). Threads inside our hooks finish first.
pub fn uninstall() {
    clear();
    if !HOOKED.swap(false, Ordering::AcqRel) {
        return;
    }
    let restore = RESTORE.lock().map(|mut r| std::mem::take(&mut *r)).unwrap_or_default();
    let _ = sys::patch_code(&restore.iter().map(|(a, p)| (*a, &p[..])).collect::<Vec<_>>());
    std::thread::sleep(Duration::from_millis(200));
}

#[cfg(windows)]
mod sys {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::Debug::{CONTEXT, CONTEXT_CONTROL_AMD64, FlushInstructionCache, GetThreadContext};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next};
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualProtect};
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetCurrentProcessId, GetCurrentThreadId, OpenThread, ResumeThread, SuspendThread, THREAD_GET_CONTEXT, THREAD_SUSPEND_RESUME,
    };

    pub fn alloc_exec(len: usize) -> Option<usize> {
        // SAFETY: a fresh allocation of our own.
        let p = unsafe { VirtualAlloc(std::ptr::null(), len, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) };
        (!p.is_null()).then_some(p as usize)
    }

    /// Executable memory within reach of an `E9 rel32` at `at` (free regions below `at` first,
    /// then above); gives up after 4096 regions.
    pub fn alloc_near(at: usize, len: usize) -> Option<usize> {
        use windows_sys::Win32::System::Memory::{MEM_FREE, MEMORY_BASIC_INFORMATION, VirtualQuery};
        const GRAN: usize = 0x1_0000;
        const REACH: usize = 0x7FF0_0000;
        let try_at = |a: usize| -> Option<usize> {
            // SAFETY: asks for a block at a free address; null when taken.
            let p = unsafe { VirtualAlloc(a as *const _, len, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) };
            (!p.is_null()).then_some(p as usize)
        };
        let query = |a: usize| -> Option<MEMORY_BASIC_INFORMATION> {
            // SAFETY: plain query of our own address space.
            let mut m: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
            (unsafe { VirtualQuery(a as *const _, &mut m, size_of::<MEMORY_BASIC_INFORMATION>()) } != 0).then_some(m)
        };
        let (lo, hi) = (at.saturating_sub(REACH).max(GRAN), at.saturating_add(REACH));
        // Down.
        let mut a = (at & !(GRAN - 1)).saturating_sub(GRAN);
        for _ in 0..4096 {
            if a < lo {
                break;
            }
            let m = query(a)?;
            let start = m.BaseAddress as usize;
            if m.State == MEM_FREE {
                let cand = (start + m.RegionSize).saturating_sub(GRAN) & !(GRAN - 1);
                if cand >= start.max(lo) && let Some(p) = try_at(cand) {
                    return Some(p);
                }
            }
            a = (m.AllocationBase as usize).min(start).saturating_sub(GRAN) & !(GRAN - 1);
        }
        // Up.
        let mut a = (at & !(GRAN - 1)) + GRAN;
        for _ in 0..4096 {
            if a > hi {
                break;
            }
            let m = query(a)?;
            let start = m.BaseAddress as usize;
            if m.State == MEM_FREE {
                let cand = (start + GRAN - 1) & !(GRAN - 1);
                if cand + len <= start + m.RegionSize && cand <= hi && let Some(p) = try_at(cand) {
                    return Some(p);
                }
            }
            a = start + m.RegionSize.max(GRAN);
        }
        None
    }

    /// The file name (no folder) of the module holding `addr`, for log lines.
    pub fn module_of(addr: usize) -> String {
        use windows_sys::Win32::Foundation::HMODULE;
        use windows_sys::Win32::System::LibraryLoader::{GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleFileNameW, GetModuleHandleExW};
        let mut m: HMODULE = std::ptr::null_mut();
        // SAFETY: looks up the module containing `addr`, without keeping a reference.
        let ok = unsafe { GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, addr as *const u16, &mut m) };
        if ok == 0 {
            return "memory of no module (a mod's own block)".to_owned();
        }
        let mut buf = [0u16; 520];
        // SAFETY: fills our buffer with the module's path.
        let n = unsafe { GetModuleFileNameW(m, buf.as_mut_ptr(), buf.len() as u32) } as usize;
        let path = String::from_utf16_lossy(&buf[..n.min(buf.len())]);
        path.rsplit(['\\', '/']).next().unwrap_or("?").to_owned()
    }

    /// Writes code with every other thread of the game suspended and none of them inside the
    /// bytes written; gives up after 50 tries (about a second) with the reason.
    pub fn patch_code(edits: &[(usize, &[u8])]) -> Result<(), &'static str> {
        for _ in 0..50 {
            let held = suspend_others();
            let inside = held.iter().any(|&t| rip(t).is_some_and(|ip| edits.iter().any(|&(at, code)| ip >= at && ip < at + code.len())));
            if !inside {
                for &(at, code) in edits {
                    let mut old = 0;
                    // SAFETY: game code the caller compared; the page is made writable for the copy.
                    unsafe {
                        if VirtualProtect(at as *const _, code.len(), PAGE_EXECUTE_READWRITE, &mut old) != 0 {
                            std::ptr::copy_nonoverlapping(code.as_ptr(), at as *mut u8, code.len());
                            VirtualProtect(at as *const _, code.len(), old, &mut old);
                            FlushInstructionCache(GetCurrentProcess(), at as *const _, code.len());
                        }
                    }
                }
            }
            resume(held);
            if !inside {
                return Ok(());
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        Err("a game thread stayed inside the code to patch for a second")
    }

    fn suspend_others() -> Vec<HANDLE> {
        let mut held = Vec::with_capacity(256);
        // SAFETY: snapshot walk of our own process's threads; every thread suspended is resumed by `resume`.
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
            if snap == INVALID_HANDLE_VALUE {
                return held;
            }
            let mut e: THREADENTRY32 = std::mem::zeroed();
            e.dwSize = size_of::<THREADENTRY32>() as u32;
            let (me, pid) = (GetCurrentThreadId(), GetCurrentProcessId());
            let mut more = Thread32First(snap, &mut e);
            while more != 0 && held.len() < 1024 {
                if e.th32OwnerProcessID == pid && e.th32ThreadID != me {
                    let t = OpenThread(THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT, 0, e.th32ThreadID);
                    if !t.is_null() {
                        if SuspendThread(t) != u32::MAX {
                            held.push(t);
                        } else {
                            CloseHandle(t);
                        }
                    }
                }
                more = Thread32Next(snap, &mut e);
            }
            CloseHandle(snap);
        }
        held
    }

    fn rip(t: HANDLE) -> Option<usize> {
        // SAFETY: a suspended thread of ours; CONTEXT is 16-byte aligned by its type.
        unsafe {
            let mut c: CONTEXT = std::mem::zeroed();
            c.ContextFlags = CONTEXT_CONTROL_AMD64;
            (GetThreadContext(t, &mut c) != 0).then_some(c.Rip as usize)
        }
    }

    fn resume(held: Vec<HANDLE>) {
        for t in held {
            // SAFETY: handles we suspended in `suspend_others`.
            unsafe {
                ResumeThread(t);
                CloseHandle(t);
            }
        }
    }
}

#[cfg(not(windows))]
mod sys {
    pub fn alloc_exec(_: usize) -> Option<usize> {
        None
    }
    pub fn alloc_near(_: usize, _: usize) -> Option<usize> {
        None
    }
    pub fn module_of(_: usize) -> String {
        "?".to_owned()
    }
    pub fn patch_code(_: &[(usize, &[u8])]) -> Result<(), &'static str> {
        Err("not on Windows")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_reads_the_jumps_other_mods_put_in_front() {
        let at = 0x1_4000_0000usize;
        let mut b = [0x90u8; 19];
        b[..5].copy_from_slice(&[0xE9, 0xFB, 0xFF, 0xFF, 0xFF]); // jmp to itself
        assert_eq!(classify(at, &b), Some(Jump::Rel32 { target: at }));
        let mut b = [0x90u8; 19];
        b[..6].copy_from_slice(&[0xFF, 0x25, 0, 0, 0, 0]);
        b[6..14].copy_from_slice(&0x7FF6_1234_5678usize.to_le_bytes());
        assert_eq!(classify(at, &b), Some(Jump::Abs { target: 0x7FF6_1234_5678 }));
        let mut b = [0x90u8; 19];
        b[..6].copy_from_slice(&[0xFF, 0x25, 0x10, 0, 0, 0]);
        assert_eq!(classify(at, &b), Some(Jump::Slot { slot: at + 6 + 0x10 }));
        let mut b = [0x90u8; 19];
        b[..2].copy_from_slice(&[0x48, 0xB8]);
        b[2..10].copy_from_slice(&0x7FF6_0000_1000usize.to_le_bytes());
        b[10..12].copy_from_slice(&[0xFF, 0xE0]);
        assert_eq!(classify(at, &b), Some(Jump::MovRax { target: 0x7FF6_0000_1000 }));
        assert_eq!(classify(at, &DRIVERS_ENTRY), None, "the game's own code is not a jump");
        assert_eq!(hex(&[0x41, 0x0F]), "41 0F");
    }

    #[test]
    fn rig_cache_round_trips_and_refuses_bad_text() {
        let b = Bones::new(10, 0xABCD_0001);
        b.driven[3].store(true, Ordering::Relaxed);
        b.animated[0].store(true, Ordering::Relaxed);
        b.animated[9].store(true, Ordering::Relaxed);
        let text = format!("{RIGS_HEADER}\n{:08x} {} {} {}\nnonsense line\n", b.print, b.shared(), bits_hex(&b.driven), bits_hex(&b.animated));
        let back = rigs_from_text(&text);
        assert_eq!(back.len(), 1);
        let r = &back[0];
        assert!(r.known() && r.print == b.print && r.shared() == 10);
        assert!(r.driven(3) && r.animated(0) && r.animated(9) && !r.animated(3) && !r.animated(1));
        assert!(rigs_from_text(&text.replace("1.0.2.1", "1.0.3.0")).is_empty(), "another game build");
        assert!(rigs_from_text(&format!("{RIGS_HEADER}\n00000001 10 zz 000\n")).is_empty());
    }

    #[test]
    fn learning_marks_animated_and_driven_bones() {
        let b = Bones::new(4, 7);
        assert!(!b.known() && !b.animated(1));
        b.animated[1].store(true, Ordering::Relaxed);
        b.driven[2].store(true, Ordering::Relaxed);
        b.animated[2].store(true, Ordering::Relaxed);
        assert!(b.animated(1) && !b.animated(2), "a driven bone is never animated");
        b.seen.store(STEPS_TO_KNOW, Ordering::Relaxed);
        assert!(b.known());
    }

    #[test]
    fn blend_takes_the_short_way_and_stays_unit() {
        let a = [0.0, 0.0, 0.0, 1.0];
        let b = [0.0, 0.0, 0.0, -1.0]; // the same turn
        let m = blend(a, b, 0.5);
        assert!((m.iter().map(|v| v * v).sum::<f32>() - 1.0).abs() < 1e-5);
        assert!(m[3].abs() > 0.99);
    }

    #[test]
    fn pose_data_slots_follow_the_map_and_skip_full_ones() {
        let frame = [0f32; 64];
        // bone 0: place slot 4, turn slot 8; bone 1: no room for a place (top bit), turn slot 12.
        let map: [u16; 12] = [4, 8, 0, 0, 0, 0, 0x8000, 12, 0, 0, 0, 0];
        let f = frame.as_ptr() as usize;
        // SAFETY: both arrays outlive the call and hold two bones.
        let (q0, t0) = unsafe { slots(f, map.as_ptr() as usize, 0) };
        let (q1, t1) = unsafe { slots(f, map.as_ptr() as usize, 1) };
        assert_eq!(q0, Some((f + 32) as *mut [f32; 4]));
        assert_eq!(t0, Some((f + 16) as *mut [f32; 4]));
        assert_eq!(q1, Some((f + 48) as *mut [f32; 4]));
        assert_eq!(t1, None);
    }
}
