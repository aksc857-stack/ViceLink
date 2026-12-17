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
    /// One weapon, and the menu action that asked for it (named in the log line).
    Give(u32, &'static str),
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
    /// Delete the spawned car we sit in, or on foot our last one nearby (0.21.0).
    Delete,
    /// Read the parts the current car can take (for the Tune page).
    ReadTune,
    /// Put `item` in `slot` of the current car; `item` 0: put back what the car had there when
    /// it was first read (Stock).
    Tune { slot: u32, item: u32 },
    /// Put one of the car's factory presets (looks) on it.
    Preset(u32),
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

/// The Tune page: the slots, and the car's factory presets with the one it has now.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tune {
    pub slots: Vec<TuneSlot>,
    pub presets: Vec<u32>,
    pub preset: Option<usize>,
}

#[derive(Default)]
struct State {
    weapons: VecDeque<WeaponReq>,
    cars: VecDeque<CarReq>,
    waypoint: bool,
    loadout: Vec<u32>,
    saved: Vec<SavedCar>,
    tune: Tune,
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

/// Why the tools can't be used now: the server's rule, or a match (0.25.0: no weapons, cars or
/// teleports in a 1v1, a race or Team Deathmatch).
pub fn blocked() -> Option<&'static str> {
    if !allowed() {
        Some("This server does not allow the tools")
    } else if crate::tdm::joined() || crate::duel::opponent().is_some() || crate::race::keep_in_car() {
        Some("Not during a match")
    } else {
        None
    }
}

pub fn push_weapon(r: WeaponReq) -> bool {
    blocked().is_none() && {
        state().weapons.push_back(r);
        true
    }
}

pub fn push_car(r: CarReq) -> bool {
    blocked().is_none() && {
        state().cars.push_back(r);
        true
    }
}

/// Teleport Locations (0.25.0): the worlds of the game's four arcade games, built far outside
/// the map. Each point is where the game itself puts the player when that game starts
/// (`arg0->m_118` in the arcadegame* scripts, read with SparkIV).
pub const PLACES: [(&str, &str, [f32; 3]); 4] = [
    ("Street Trash III: Dezombifier", "The zombie city", [2069.77, -6574.55, 151.48]),
    ("Time Jackers: Rewind", "The rooftop city", [1240.405, -6331.422, 151.033]),
    ("Tenebrae Lux", "The puzzle island", [-9892.97, -2893.65, 0.64]),
    ("Bang! For Your Buck", "The hunting grounds", [-10009.93, -2303.55, 12.88]),
];

/// Travel to [`PLACES`]`[i]` through the sky.
pub fn request_place(i: usize) -> bool {
    let Some((name, _, pos)) = PLACES.get(i) else { return false };
    blocked().is_none() && {
        crate::sync::sky_camera::request_place(*pos, (*name).to_owned());
        true
    }
}

pub fn request_waypoint() -> bool {
    blocked().is_none() && {
        state().waypoint = true;
        true
    }
}

/// Splits a group request into single weapons, given one per frame; `from` names the action.
pub fn queue_weapons_first(weapons: Vec<u32>, from: &'static str) {
    let mut s = state();
    for w in weapons.into_iter().rev() {
        s.weapons.push_front(WeaponReq::Give(w, from));
    }
}

/// The Weapon Set button (0.21.0): one well-known gun of each kind and the four throwables, in
/// this order. It replaced "Give Every Weapon" (61 weapons): the game keeps only a few guns, and
/// each later one took the place of an earlier one (0.20.1 log: 61 given, 9 carried).
/// Pistol, SMG, rifle and shotgun are the server's duel weapons.
pub const WEAPON_SET: [u32; 11] = [
    0x362c_337e, // Girardi ES9 (pistol)
    0x241c_85a2, // Wortham W-10 (SMG)
    0x298d_4e30, // Duke 556 (rifle)
    0x2e40_179c, // Girardi AZ1200 (shotgun)
    0xf6f0_83a9, // Fairview FF-50 (sniper)
    0xf2fb_85f4, // Goodwin LMG 6 (machine gun)
    0x1fef_3cbd, // Hauners H-AT (launcher)
    0xc24e_18bf, // Frag Grenade
    0x517a_b3f0, // Molotov
    0x25ea_e03c, // Sticky Bomb
    0x82ac_e2d4, // Flash Grenade
];

/// The weapons a "Give All <class>" request gives. The game carries one melee weapon: each
/// extra one is put in the hand and dropped, one a second (0.20.0 log: 33 melee given, hammers,
/// wrenches and spades changed in the hand by themselves for 70 s and fell to the ground). So a
/// group never gives melee.
pub fn group_weapons(class: crate::weapons::WeaponClass) -> Vec<u32> {
    match class {
        crate::weapons::WeaponClass::Melee => Vec::new(),
        c => crate::weapons::of_class(c),
    }
}

/// What Load Saved Loadout gives: the saved list without tools and sports items, and with only
/// its first melee weapon. A loadout saved before 0.20.0 held the story's binoculars, camera,
/// fishing rod, metal detector and flashlight (0.20.1 log 02:47:02); saving has left them out
/// since 0.20.0, loading now does too.
pub fn loadout_to_give(list: Vec<u32>) -> Vec<u32> {
    use crate::weapons::{WeaponClass as C, class_of};
    one_melee(list).into_iter().filter(|&w| !matches!(class_of(w), Some(C::Tool | C::Sports))).collect()
}

/// `list` with only its first melee weapon (a saved loadout from before 0.21.0 may hold many).
pub fn one_melee(list: Vec<u32>) -> Vec<u32> {
    let mut melee = false;
    list.into_iter()
        .filter(|&w| crate::weapons::class_of(w) != Some(crate::weapons::WeaponClass::Melee) || !std::mem::replace(&mut melee, true))
        .collect()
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

pub fn tune() -> Tune {
    state().tune.clone()
}

pub fn set_tune(t: Tune) {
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
                    .take(vicelink_game::vehicle::MAX_FITTED_PARTS)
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

/// The game's slot hash of a slot word (joaat, lower case), as the kit lists slots.
const fn joaat(word: &str) -> u32 {
    let b = word.as_bytes();
    let mut h: u32 = 0;
    let mut i = 0;
    while i < b.len() {
        h = h.wrapping_add(b[i].to_ascii_lowercase() as u32);
        h = h.wrapping_add(h << 10);
        h ^= h >> 6;
        i += 1;
    }
    h = h.wrapping_add(h << 3);
    h ^= h >> 11;
    h.wrapping_add(h << 15)
}

/// Names of the slots the game lists. A slot hash is the joaat of the game's slot word, so a word
/// names exactly one hash and a word no kit uses never shows. Words: the slot constants, the words
/// the game's scripts use (`joaat("roof")`, `joaat("bumper_f")` ... in the decompiled scripts), and
/// words found by hashing against the slots the 0.20.0 test car listed. Last: slots whose hash is
/// also the key of the mod shop's own text for it (`idb_shop_menu`: Material, Calipers ...).
static SLOT_NAMES: &[(u32, &str)] = &[
    (joaat("paint1_colour"), "Paint"),
    (joaat("paint2_colour"), "Second Paint"),
    (joaat("paint3_colour"), "Third Paint"),
    (joaat("paint4_colour"), "Fourth Paint"),
    (vicelink_game::vehicle::SLOT_PAINT_TRIM, "Accent Paint"),
    (joaat("paint1_type"), "Paint Finish"),
    (joaat("paint2_type"), "Second Paint Finish"),
    (joaat("paint3_type"), "Third Paint Finish"),
    (joaat("paint4_type"), "Fourth Paint Finish"),
    (joaat("livery"), "Livery"),
    (joaat("sticker"), "Stickers"),
    (joaat("badges"), "Badges"),
    (joaat("wheels"), "Wheels"),
    (joaat("rims"), "Rims"),
    (joaat("tyres"), "Tyres"),
    (joaat("tyre"), "Tyre"),
    (joaat("tyres_wall"), "Tyre Walls"),
    (joaat("tyres_performance"), "Performance Tyres"),
    (joaat("wheel_rim_size"), "Rim Size"),
    (joaat("wheel_width_front"), "Front Wheel Width"),
    (joaat("wheel_width_rear"), "Rear Wheel Width"),
    (joaat("windows"), "Window Tint"),
    (joaat("spoiler"), "Spoiler"),
    (joaat("bonnet"), "Hood"),
    (joaat("roof"), "Roof"),
    (joaat("bumper_f"), "Front Bumper"),
    (joaat("bumper_r"), "Rear Bumper"),
    (joaat("side"), "Sides"),
    (joaat("exhaust"), "Exhaust"),
    (joaat("exhaust_audio"), "Exhaust Sound"),
    (joaat("exhaust_vfx"), "Exhaust Flame"),
    (joaat("engine"), "Engine"),
    (joaat("plate"), "Plate"),
    (joaat("plaque"), "Plaque"),
    (joaat("aerials"), "Aerials"),
    (joaat("cosmetics"), "Cosmetics"),
    (joaat("truckbed"), "Truck Bed"),
    (joaat("seat_f"), "Front Seats"),
    (joaat("shifter"), "Shifter"),
    (joaat("handlebars"), "Handlebars"),
    (joaat("sprocket"), "Sprocket"),
    (joaat("alarm"), "Alarm"),
    (joaat("tracker"), "Tracker"),
    (joaat("security_level"), "Security"),
    (joaat("dirt"), "Dirt"),
    (joaat("wear"), "Wear"),
    (joaat("wear_bodywork"), "Body Wear"),
    (joaat("wear_engine"), "Engine Wear"),
    (joaat("wear_exhaust"), "Exhaust Wear"),
    (joaat("wear_tires"), "Tyre Wear"),
    (joaat("wear_wheels"), "Wheel Wear"),
    (0x138D_FF3F, "Material"),
    (0x1713_BFAF, "Calipers"),
    (0x18EC_47FB, "Colour"),
    (0x4508_0836, "Respray"),
    (0xFF4F_B4A6, "Roof Attachments"),
];

/// The game's name of a tune slot, when one is known.
pub fn slot_known_name(slot: u32) -> Option<&'static str> {
    SLOT_NAMES.iter().find(|n| n.0 == slot).map(|n| n.1)
}

/// Shown name of a tune slot: its name, else a short form of its hash.
pub fn slot_name(slot: u32) -> String {
    slot_known_name(slot).map_or_else(|| format!("Part {:04X}", slot >> 16), str::to_owned)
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
    fn slot_names_are_the_game_words() {
        use vicelink_game::vehicle as v;
        // The slot constants checked against the hashes of their words (the hash is joaat).
        assert_eq!(joaat("livery"), v::SLOT_LIVERY);
        assert_eq!(joaat("paint1_colour"), v::SLOT_PAINT_PRIMARY);
        assert_eq!(joaat("paint2_colour"), v::SLOT_PAINT_SECONDARY);
        assert_eq!(joaat("paint3_colour"), v::SLOT_PAINT_TERTIARY);
        assert_eq!(joaat("sticker"), v::SLOT_STICKER);
        assert_eq!((joaat("wheels"), joaat("rims"), joaat("tyres"), joaat("windows")), (v::SLOT_WHEELS, v::SLOT_RIMS, v::SLOT_TYRES, v::SLOT_WINDOWS_TINT));
        // Slots the 0.20.0 test car listed.
        assert_eq!(joaat("wear_bodywork"), 0xFDE3_4AD2);
        assert_eq!(joaat("paint4_colour"), 0xE2A9_482F);
        assert_eq!(slot_name(v::SLOT_PAINT_PRIMARY), "Paint");
        assert_eq!(slot_name(0x2A1B_3FE0), "Exhaust Flame");
        assert_eq!(slot_name(0x1B58_79F1), "Part 1B58", "no name: a short form, not the whole hash");
        let mut seen = std::collections::BTreeSet::new();
        assert!(SLOT_NAMES.iter().all(|n| seen.insert(n.0)), "one name per slot");
    }

    #[test]
    fn a_car_with_more_than_64_parts_is_saved_whole() {
        let parts: Vec<(u32, u32)> = (1..=90).map(|i| (i, 0x1000 + i)).collect();
        let car = SavedCar { name: "Itali RSX".into(), model: 0xfc18_ef4c_ce88_602d, kit: 0x861c_5263, preset: 0x47_844df, parts: parts.clone() };
        let (_, c, _) = parse(&format_file(&[], &[car], 1));
        assert_eq!(c[0].parts, parts, "every part comes back, not only the first 64");
    }

    #[test]
    fn groups_never_give_melee_tools_or_sports() {
        use crate::weapons::{WeaponClass as C, class_of, display_name};
        // The Weapon Set: one named gun of each kind, then the four throwables, 12 at most.
        let kinds: Vec<_> = WEAPON_SET.iter().map(|&w| class_of(w)).collect();
        let guns = [C::Pistol, C::Smg, C::Rifle, C::Shotgun, C::Sniper, C::Heavy, C::Launcher].map(Some);
        assert_eq!(kinds[..7], guns);
        assert!(kinds[7..].iter().all(|&k| k == Some(C::Thrown)) && WEAPON_SET.len() <= 12);
        let names: Vec<_> = WEAPON_SET.iter().map(|&w| display_name(w)).collect();
        assert_eq!(&names[7..], ["Frag Grenade", "Molotov", "Sticky Bomb", "Flash Grenade"]);
        assert!(WEAPON_SET.iter().all(|&w| crate::weapons::carriable_hashes().any(|h| h == w)), "{names:?}");
        assert!(group_weapons(C::Melee).is_empty());
        assert_eq!(group_weapons(C::Pistol), crate::weapons::of_class(C::Pistol));
        // The 0.20.1 log's saved loadout: Sticky Bomb, Baton, DSG, Binoculars, Camera, Fishing Rod,
        // Metal Detector, Flashlight, Claw Hammer -> no tools, no sports items, one melee.
        let saved = vec![0x25ea_e03c, 0x3043_58ed, 0x3b20_9582, 0x9b1c_613c, 0xa602_3444, 0xccca_787d, 0xd17e_2826, 0xeba4_bbde, 0x573f_e73a];
        assert_eq!(loadout_to_give(saved), vec![0x25ea_e03c, 0x3043_58ed, 0x3b20_9582]);
        // Baton, Girardi ES9, Claw Hammer, Wrench: the first melee stays.
        assert_eq!(one_melee(vec![0x3043_58ed, 0x362c_337e, 0x573f_e73a, 0x5357_41a4]), vec![0x3043_58ed, 0x362c_337e]);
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
