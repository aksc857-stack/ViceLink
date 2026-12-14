//! Free tools (0.19.0): weapons, cars and waypoint teleport from the menu.
//!
//! The menu (UI thread) queues requests here; the game thread carries them out:
//! weapons in `sync::players`, cars in `sync::vehicles::garage`, the waypoint in `sync::sky_camera`.
//! The server decides whether they are allowed (`free_tools` in server.ini, sent on join).
//! Saved loadout and saved cars live in `<data_dir>\free_tools.ini` and, while signed in, in the
//! account's online profile (`tools`, 0.19.0): the newer copy wins, as for the character.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{LazyLock, Mutex};

/// Most saved cars kept.
pub const MAX_SAVED_CARS: usize = 12;
pub const FILE_NAME: &str = "free_tools.ini";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WeaponReq {
    Give(u32),
    /// Every weapon of this class (index into `crate::weapons::MENU_CLASSES`).
    Class(usize),
    All,
    RemoveAll,
    SaveLoadout,
    LoadLoadout,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CarReq {
    Spawn(u64),
    SpawnSaved(usize),
    SaveCurrent,
    Repair,
    /// Read the parts the current car can take (for the Tune page).
    ReadTune,
    /// Put `item` in `slot` of the current car.
    Tune { slot: u32, item: u32 },
}

/// One saved car: model and every fitted `(slot, item)` part.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedCar {
    pub name: String,
    pub model: u64,
    pub kit: u32,
    pub preset: u32,
    pub parts: Vec<(u32, u32)>,
}

/// One tunable slot of the current car.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TuneSlot {
    pub slot: u32,
    pub items: Vec<u32>,
    pub current: Option<usize>,
}

#[derive(Default)]
struct State {
    weapons: VecDeque<WeaponReq>,
    cars: VecDeque<CarReq>,
    waypoint: bool,
    loadout: Vec<u32>,
    saved: Vec<SavedCar>,
    tune: Vec<TuneSlot>,
    path: Option<PathBuf>,
    /// When the loadout or the saved cars last changed (Unix ms, 0 = never).
    changed_ms: u64,
}

#[cfg(not(test))]
static ALLOWED: AtomicBool = AtomicBool::new(false);
// Tests: per thread, so the end-to-end tests' real server never turns the tools on for others.
#[cfg(test)]
thread_local! {
    static ALLOWED: AtomicBool = const { AtomicBool::new(false) };
}

fn allowed_swap(on: bool) -> bool {
    #[cfg(not(test))]
    return ALLOWED.swap(on, Ordering::AcqRel);
    #[cfg(test)]
    return ALLOWED.with(|a| a.swap(on, Ordering::AcqRel));
}
static STATE: LazyLock<Mutex<State>> = LazyLock::new(Mutex::default);
/// Bumped when the saved cars or the tune slots change (the menu rebuilds its pages).
static GEN: AtomicU32 = AtomicU32::new(1);

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn generation() -> u32 {
    GEN.load(Ordering::Acquire)
}

fn bump() {
    GEN.fetch_add(1, Ordering::AcqRel);
}

/// The server allows the tools (its `$VLMP:FT` line); off again when the session ends.
pub fn set_allowed(on: bool) {
    if allowed_swap(on) != on {
        bump();
    }
    if !on {
        let mut s = state();
        s.weapons.clear();
        s.cars.clear();
        s.waypoint = false;
    }
}

pub fn allowed() -> bool {
    #[cfg(not(test))]
    return ALLOWED.load(Ordering::Acquire);
    #[cfg(test)]
    return ALLOWED.with(|a| a.load(Ordering::Acquire));
}

pub fn push_weapon(r: WeaponReq) -> bool {
    allowed() && {
        state().weapons.push_back(r);
        true
    }
}

pub fn push_car(r: CarReq) -> bool {
    allowed() && {
        state().cars.push_back(r);
        true
    }
}

pub fn request_waypoint() -> bool {
    allowed() && {
        state().waypoint = true;
        true
    }
}

/// Splits a group request into single weapons, given one per frame.
pub fn queue_weapons_first(weapons: Vec<u32>) {
    let mut s = state();
    for w in weapons.into_iter().rev() {
        s.weapons.push_front(WeaponReq::Give(w));
    }
}

/// No weapon request waits.
pub fn weapons_idle() -> bool {
    state().weapons.is_empty()
}

pub fn take_weapon() -> Option<WeaponReq> {
    state().weapons.pop_front()
}

pub fn take_car() -> Option<CarReq> {
    state().cars.pop_front()
}

pub fn take_waypoint() -> bool {
    std::mem::take(&mut state().waypoint)
}

pub fn loadout() -> Vec<u32> {
    state().loadout.clone()
}

pub fn saved_cars() -> Vec<SavedCar> {
    state().saved.clone()
}

pub fn tune_slots() -> Vec<TuneSlot> {
    state().tune.clone()
}

pub fn set_tune_slots(t: Vec<TuneSlot>) {
    state().tune = t;
    bump();
}

pub fn save_loadout(weapons: Vec<u32>) {
    let mut s = state();
    s.loadout = weapons;
    changed(&mut s);
}

/// A change made on this PC: stamped now, saved, and queued for the online profile.
fn changed(s: &mut State) {
    s.changed_ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
    write(s);
    crate::stats::mark_unsent();
}

pub fn save_car(car: SavedCar) {
    let mut s = state();
    if s.saved.len() >= MAX_SAVED_CARS {
        s.saved.remove(0);
    }
    s.saved.push(car);
    changed(&mut s);
    drop(s);
    bump();
}

pub fn delete_car(i: usize) {
    let mut s = state();
    if i < s.saved.len() {
        s.saved.remove(i);
        changed(&mut s);
        drop(s);
        bump();
    }
}

/// Loads `<data_dir>\free_tools.ini` (missing = nothing saved).
pub fn init(data_dir: &std::path::Path) {
    let path = data_dir.join(FILE_NAME);
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    let (loadout, saved, changed_ms) = parse(&text);
    let mut s = state();
    s.loadout = loadout;
    s.saved = saved;
    s.changed_ms = changed_ms;
    s.path = Some(path);
}

fn write(s: &State) {
    let Some(path) = &s.path else { return };
    let _ = std::fs::write(path, format_file(&s.loadout, &s.saved, s.changed_ms));
}

// ---- the account's online copy (0.19.0) ----------------------------------------------------

/// `model|kit|preset|slot:item,...` (hex): a car without its name, which comes from the car list.
fn encode_car(c: &SavedCar) -> String {
    let parts: Vec<String> = c.parts.iter().map(|(s, i)| format!("{s:x}:{i:x}")).collect();
    format!("{:x}|{:x}|{:x}|{}", c.model, c.kit, c.preset, parts.join(","))
}

fn decode_car(v: &str) -> Option<SavedCar> {
    let (_, mut cars, _) = parse(&format!("car = |{v}"));
    let mut c = cars.pop()?;
    c.name = crate::cars_table::name_of(c.model).map_or_else(|| format!("Car {:08X}", c.model as u32), str::to_owned);
    Some(c)
}

/// The `tools` object of the online profile, at most `budget` bytes: the loadout, then the
/// newest cars that fit (the rest stay on this PC only; the profile is small online).
pub fn to_json(budget: usize) -> serde_json::Value {
    let s = state();
    let mut v = serde_json::json!({
        "loadout": s.loadout.iter().map(|w| format!("{w:x}")).collect::<Vec<_>>(),
        "cars": [],
        "changed_ms": s.changed_ms,
    });
    let mut used = v.to_string().len();
    let mut cars = Vec::new();
    for c in s.saved.iter().rev() {
        let e = encode_car(c);
        if used + e.len() + 3 > budget {
            break;
        }
        used += e.len() + 3;
        cars.insert(0, e);
    }
    v["cars"] = cars.into();
    v
}

/// Reads [`to_json`] back: `(loadout, cars, changed_ms)`, junk dropped like in the file.
pub fn from_json(v: &serde_json::Value) -> Option<(Vec<u32>, Vec<SavedCar>, u64)> {
    let changed_ms = v.get("changed_ms")?.as_u64()?;
    let strs = |k: &str| v.get(k).and_then(|a| a.as_array()).into_iter().flatten().filter_map(|x| x.as_str()).map(str::to_owned).collect::<Vec<_>>();
    let loadout = strs("loadout").iter().filter_map(|w| u32::from_str_radix(w, 16).ok()).filter(|&w| w != 0).take(64).collect();
    let cars = strs("cars").iter().filter_map(|c| decode_car(c)).take(MAX_SAVED_CARS).collect();
    Some((loadout, cars, changed_ms))
}

/// The online copy after sign-in: taken when newer than ours and not empty. `true` = taken.
pub fn adopt_online(v: Option<&serde_json::Value>) -> bool {
    let Some((loadout, cars, changed_ms)) = v.and_then(from_json) else { return false };
    let mut s = state();
    if changed_ms <= s.changed_ms || (loadout.is_empty() && cars.is_empty()) {
        if changed_ms < s.changed_ms {
            crate::stats::mark_unsent();
        }
        return false;
    }
    s.loadout = loadout;
    s.saved = cars;
    s.changed_ms = changed_ms;
    write(&s);
    drop(s);
    bump();
    true
}

/// `loadout = hex,hex` and one `car = name|model|kit|preset|slot:item,...` line per saved car.
pub fn format_file(loadout: &[u32], saved: &[SavedCar], changed_ms: u64) -> String {
    let mut out = String::from("; Vice Link free tools: your saved weapons and cars\r\n");
    out.push_str(&format!("changed = {changed_ms}\r\n"));
    out.push_str(&format!("loadout = {}\r\n", loadout.iter().map(|w| format!("{w:x}")).collect::<Vec<_>>().join(",")));
    for c in saved {
        let parts: Vec<String> = c.parts.iter().map(|(s, i)| format!("{s:x}:{i:x}")).collect();
        let name: String = c.name.chars().filter(|&ch| ch != '|' && !ch.is_control()).collect();
        out.push_str(&format!("car = {name}|{:x}|{:x}|{:x}|{}\r\n", c.model, c.kit, c.preset, parts.join(",")));
    }
    out
}

pub fn parse(text: &str) -> (Vec<u32>, Vec<SavedCar>, u64) {
    let hex32 = |v: &str| u32::from_str_radix(v.trim(), 16).ok();
    let mut loadout = Vec::new();
    let mut saved = Vec::new();
    let mut changed_ms = 0;
    for line in text.lines() {
        let Some((k, v)) = line.split_once('=') else { continue };
        match k.trim() {
            "changed" => changed_ms = v.trim().parse().unwrap_or(0),
            "loadout" => loadout = v.split(',').filter_map(hex32).filter(|&w| w != 0).take(64).collect(),
            "car" => {
                let f: Vec<&str> = v.trim().split('|').collect();
                if f.len() != 5 || saved.len() >= MAX_SAVED_CARS {
                    continue;
                }
                let Ok(model) = u64::from_str_radix(f[1], 16) else { continue };
                let parts = f[4]
                    .split(',')
                    .filter_map(|p| {
                        let (s, i) = p.split_once(':')?;
                        Some((hex32(s)?, hex32(i)?))
                    })
                    .take(vicelink_game::vehicle::MAX_VEHICLE_LOOKS_PARTS)
                    .collect();
                if model != 0 {
                    saved.push(SavedCar { name: f[0].trim().to_owned(), model, kit: hex32(f[2]).unwrap_or(0), preset: hex32(f[3]).unwrap_or(0), parts });
                }
            }
            _ => {}
        }
    }
    (loadout, saved, changed_ms)
}

/// Shown name of a tune slot.
pub fn slot_name(slot: u32) -> String {
    use vicelink_game::vehicle as v;
    match slot {
        v::SLOT_PAINT_PRIMARY => "Paint".into(),
        v::SLOT_PAINT_SECONDARY => "Second Paint".into(),
        v::SLOT_PAINT_TERTIARY => "Third Paint".into(),
        v::SLOT_PAINT_TRIM => "Accent Paint".into(),
        v::SLOT_LIVERY => "Livery".into(),
        v::SLOT_STICKER => "Stickers".into(),
        v::SLOT_WHEELS => "Wheels".into(),
        v::SLOT_RIMS => "Rims".into(),
        v::SLOT_TYRES => "Tyres".into(),
        v::SLOT_WINDOWS_TINT => "Window Tint".into(),
        other => format!("Part {other:08X}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_file_round_trips_and_ignores_bad_lines() {
        let cars = vec![SavedCar { name: "My | car".into(), model: 0x719e_595b_d68e_4625, kit: 3, preset: 0xabc, parts: vec![(0xFDB5_08CB, 0x1234), (1, 2)] }];
        let text = format_file(&[0x1b06_d571, 0xbfef_c7b3], &cars, 1_234);
        let (l, c, t) = parse(&format!("{text}car = broken\r\nloadout_x = 1\r\n"));
        assert_eq!(t, 1_234);
        assert_eq!(l, vec![0x1b06_d571, 0xbfef_c7b3]);
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].name, "My  car", "the field separator never reaches the file");
        assert_eq!((c[0].model, c[0].kit, c[0].preset), (0x719e_595b_d68e_4625, 3, 0xabc));
        assert_eq!(c[0].parts, cars[0].parts);
    }

    #[test]
    fn online_copy_round_trips_and_keeps_to_its_budget() {
        let car = |n: u32| SavedCar { name: "Bottcher 020".into(), model: 0x719e_595b_d68e_4625, kit: 1, preset: n, parts: (0..20).map(|i| (0xFDB5_0800 + i, n)).collect() };
        let cars: Vec<SavedCar> = (1..=12).map(car).collect();
        let v = {
            let mut s = state();
            let keep = (std::mem::take(&mut s.loadout), std::mem::take(&mut s.saved), s.changed_ms);
            s.loadout = vec![0x1b06_d571];
            s.saved = cars.clone();
            s.changed_ms = 77;
            drop(s);
            let v = to_json(1_500);
            let mut s = state();
            (s.loadout, s.saved, s.changed_ms) = keep;
            v
        };
        assert!(v.to_string().len() <= 1_500, "{}", v.to_string().len());
        let (l, c, t) = from_json(&v).unwrap();
        assert_eq!((l, t), (vec![0x1b06_d571], 77));
        assert!(!c.is_empty() && c.len() < 12, "only the newest that fit: {}", c.len());
        assert_eq!(c.last(), cars.last(), "the newest car is kept, name from the car list");
        // The fullest garage (12 cars, every part, 64 weapons) fits the 20 KB online limit whole.
        let full = SavedCar { name: String::new(), model: u64::MAX, kit: u32::MAX, preset: u32::MAX, parts: vec![(u32::MAX, u32::MAX); 64] };
        let size = 64 * 11 + 12 * (crate::free_tools::encode_car(&full).len() + 3) + 64;
        assert!(size + 2_000 < crate::stats::PROFILE_MAX_BYTES, "{size} bytes plus the character and stats");
    }

    #[test]
    fn requests_need_the_server_to_allow_them() {
        // Only the refused side: turning the tools on here would race the menu tests.
        assert!(!allowed(), "off until the server says so");
        assert!(!push_weapon(WeaponReq::All));
        assert!(!push_car(CarReq::Repair));
        assert!(!request_waypoint());
        assert_eq!(take_car(), None);
    }
}
