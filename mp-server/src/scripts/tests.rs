// SPDX-License-Identifier: GPL-3.0-or-later
//! Sandbox limits, permissions, rate limits, the store and reload, with modules built from WAT.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::engine::parse_manifest;
use super::kv::{Kv, KvError, MAX_TOTAL, MAX_VALUE};
use super::*;

/// A fresh scripts folder for one test.
fn folder(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("vl_scripts_{tag}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn put(dir: &std::path::Path, name: &str, wat: &str, perms: &str) {
    std::fs::write(dir.join(format!("{name}.wasm")), wat::parse_str(wat).unwrap()).unwrap();
    std::fs::write(dir.join(format!("{name}.toml")), format!("name = \"{name}\"\nversion = \"1.0\"\nauthor = \"test\"\npermissions = [{perms}]\n")).unwrap();
}

fn logger() -> (crate::Logger, Arc<Mutex<Vec<String>>>) {
    let lines = Arc::new(Mutex::new(Vec::new()));
    let l = lines.clone();
    (crate::Logger::with_callback(move |_, m| l.lock().unwrap().push(m.to_owned())), lines)
}

fn host(dir: &std::path::Path, names: &[&str], limits: Limits, t0: Instant) -> (ScriptHost, Arc<Mutex<Vec<String>>>) {
    let (log, lines) = logger();
    (ScriptHost::with_limits(Some(dir.to_path_buf()), names.iter().map(|s| (*s).to_owned()).collect(), log, t0, limits), lines)
}

fn one_player() -> World {
    World { players: vec![PlayerInfo { id: 1, number: 7, name: "Ana".into(), pos: Some([1.0, 2.0, 3.0]), cash: 50, bank: 0, extras: true }] }
}

const S: Duration = Duration::from_secs(1);

#[test]
fn endless_loop_is_turned_off_with_a_reason() {
    let dir = folder("loop");
    put(&dir, "spin", r#"(module (func (export "on_tick") (loop br 0)))"#, "");
    let t0 = Instant::now();
    let (mut h, lines) = host(&dir, &["spin"], Limits { fuel_per_call: 100_000, ..Limits::default() }, t0);
    assert!(h.is_active());
    assert!(h.tick_due(t0 + S));
    let _ = h.tick(&mut World::default(), t0 + S);
    let why = h.off_reason("spin").unwrap();
    assert!(why.contains("more than 100000 instructions"), "{why}");
    assert!(!h.is_active() && !h.tick_due(t0 + S * 5), "never retried");
    assert!(lines.lock().unwrap().iter().any(|l| l.contains("spin turned off")));
    assert!(h.console("", t0).iter().any(|l| l.contains("OFF: ran more than")));
}

#[test]
fn slow_calls_trip_the_watchdog() {
    let dir = folder("watchdog");
    put(&dir, "slow", r#"(module (func (export "on_tick") (local i32)
        (loop (local.set 0 (i32.add (local.get 0) (i32.const 1))) (br_if 0 (i32.lt_u (local.get 0) (i32.const 1000))))))"#, "");
    let t0 = Instant::now();
    let (mut h, _) = host(&dir, &["slow"], Limits { call_time: Duration::ZERO, ..Limits::default() }, t0);
    let _ = h.tick(&mut World::default(), t0 + S);
    assert!(h.off_reason("slow").unwrap().contains("one call took"), "{:?}", h.off_reason("slow"));
}

#[test]
fn memory_cannot_grow_past_the_cap() {
    let dir = folder("memory");
    // 1000 pages (64 MiB) must fail with -1 while one more page works; otherwise `unreachable`.
    put(&dir, "grow", r#"(module (memory (export "memory") 1)
        (func (export "on_load")
            (if (i32.ne (memory.grow (i32.const 1000)) (i32.const -1)) (then unreachable))
            (if (i32.eq (memory.grow (i32.const 1)) (i32.const -1)) (then unreachable))))"#, "");
    put(&dir, "huge", r#"(module (memory (export "memory") 300))"#, "");
    let t0 = Instant::now();
    let (h, _) = host(&dir, &["grow", "huge"], Limits::default(), t0);
    assert_eq!(h.off_reason("grow"), None, "the failed grow is an answer, not a crash");
    let why = h.off_reason("huge").unwrap();
    assert_eq!(why, "cannot start: it needs more than 16 MiB of memory");
}

#[test]
fn strings_outside_memory_turn_the_script_off() {
    let dir = folder("bounds");
    put(&dir, "oob", r#"(module
        (import "vicelink" "broadcast" (func $b (param i32 i32) (result i32)))
        (memory (export "memory") 1)
        (func (export "on_load")
            ;; Too long is an answer (-3), not a crash.
            (if (i32.ne (call $b (i32.const 0) (i32.const 100000)) (i32.const -3)) (then unreachable)))
        (func (export "on_tick") (drop (call $b (i32.const 65530) (i32.const 100)))))"#, r#""chat""#);
    let t0 = Instant::now();
    let (mut h, _) = host(&dir, &["oob"], Limits::default(), t0);
    assert_eq!(h.off_reason("oob"), None);
    let acts = h.tick(&mut World::default(), t0 + S);
    assert!(acts.is_empty());
    let why = h.off_reason("oob").unwrap();
    assert!(why.contains("broadcast: memory range 65530+100 is outside"), "{why}");
}

#[test]
fn calls_without_the_permission_are_refused() {
    let dir = folder("perms");
    put(&dir, "nope", r#"(module
        (import "vicelink" "broadcast" (func $b (param i32 i32) (result i32)))
        (import "vicelink" "money_give" (func $give (param i32 i64 i32) (result i32)))
        (import "vicelink" "money_get" (func $get (param i32 i32) (result i64)))
        (import "vicelink" "kick" (func $kick (param i32 i32 i32) (result i32)))
        (import "vicelink" "teleport" (func $tp (param i32 f32 f32 f32) (result i32)))
        (import "vicelink" "timer_set" (func $timer (param i32 i32) (result i32)))
        (memory (export "memory") 1)
        (func (export "on_tick")
            (if (i32.ne (call $b (i32.const 0) (i32.const 2)) (i32.const -1)) (then unreachable))
            (if (i32.ne (call $give (i32.const 1) (i64.const 5) (i32.const 0)) (i32.const -1)) (then unreachable))
            (if (i64.ne (call $get (i32.const 1) (i32.const 0)) (i64.const -1)) (then unreachable))
            (if (i32.ne (call $kick (i32.const 1) (i32.const 0) (i32.const 0)) (i32.const -1)) (then unreachable))
            (if (i32.ne (call $tp (i32.const 1) (f32.const 0) (f32.const 0) (f32.const 0)) (i32.const -1)) (then unreachable))
            (if (i32.ne (call $timer (i32.const 500) (i32.const 1)) (i32.const -1)) (then unreachable))))"#, "");
    let t0 = Instant::now();
    let (mut h, lines) = host(&dir, &["nope"], Limits::default(), t0);
    let mut w = one_player();
    assert!(h.tick(&mut w, t0 + S).is_empty());
    assert_eq!(h.off_reason("nope"), None);
    assert!(h.take_deferred().is_empty(), "no kick either");
    assert_eq!(w, one_player(), "nothing changed");
    assert!(lines.lock().unwrap().iter().any(|l| l.contains("broadcast refused") && l.contains("'chat'")));
}

#[test]
fn actions_are_rate_limited_per_second() {
    let dir = folder("rate");
    // 20 broadcasts answer 0, the 21st -2.
    put(&dir, "chatty", r#"(module
        (import "vicelink" "broadcast" (func $b (param i32 i32) (result i32)))
        (memory (export "memory") 1)
        (data (i32.const 0) "hi")
        (func (export "on_tick") (local i32)
            (loop
                (if (i32.ne (call $b (i32.const 0) (i32.const 2)) (i32.const 0)) (then unreachable))
                (local.set 0 (i32.add (local.get 0) (i32.const 1)))
                (br_if 0 (i32.lt_u (local.get 0) (i32.const 20))))
            (if (i32.ne (call $b (i32.const 0) (i32.const 2)) (i32.const -2)) (then unreachable))))"#, r#""chat""#);
    let t0 = Instant::now();
    let (mut h, _) = host(&dir, &["chatty"], Limits::default(), t0);
    let acts = h.tick(&mut World::default(), t0 + S);
    assert_eq!(acts.len(), 20);
    assert!(acts.iter().all(|a| *a == Action::Broadcast { text: "hi".into() }));
    // The next second the window is fresh again.
    assert_eq!(h.tick(&mut World::default(), t0 + S * 2).len(), 20);
    assert_eq!(h.off_reason("chatty"), None);
    assert!(h.console("", t0).iter().any(|l| l.contains("actions refused")));
}

#[test]
fn money_take_checks_the_balance_and_kicks_wait_for_the_tick() {
    let dir = folder("money");
    put(&dir, "bank", r#"(module
        (import "vicelink" "money_take" (func $take (param i32 i64 i32) (result i32)))
        (import "vicelink" "money_get" (func $get (param i32 i32) (result i64)))
        (import "vicelink" "kick" (func $kick (param i32 i32 i32) (result i32)))
        (memory (export "memory") 1)
        (data (i32.const 0) "broke")
        (func (export "on_player_join") (param i32 i32)
            (if (i32.ne (local.get 1) (i32.const 7)) (then unreachable))
            (if (i32.ne (call $take (local.get 0) (i64.const 30) (i32.const 0)) (i32.const 0)) (then unreachable))
            (if (i64.ne (call $get (local.get 0) (i32.const 0)) (i64.const 20)) (then unreachable))
            (if (i32.ne (call $take (local.get 0) (i64.const 30) (i32.const 0)) (i32.const -5)) (then unreachable))
            (if (i32.ne (call $take (i32.const 99) (i64.const 1) (i32.const 0)) (i32.const -4)) (then unreachable))
            (if (i32.ne (call $kick (local.get 0) (i32.const 0) (i32.const 5)) (i32.const 0)) (then unreachable))))"#, r#""economy", "kick""#);
    let t0 = Instant::now();
    let (mut h, _) = host(&dir, &["bank"], Limits::default(), t0);
    let mut w = one_player();
    let out = h.dispatch(Event::Join { id: 1, number: 7, name: "Ana" }, &mut w, t0);
    assert_eq!(h.off_reason("bank"), None);
    assert_eq!(out.actions, vec![Action::Money { id: 1, delta: -30, bank: false }]);
    assert_eq!(w.players[0].cash, 20);
    assert_eq!(h.take_deferred(), vec![Action::Kick { id: 1, reason: "broke".into() }]);
}

#[test]
fn chat_block_and_commands_stop_at_the_first_script() {
    let dir = folder("chat");
    // Blocks lines starting with 'x'; handles /dice by telling the player a number 1..6.
    let wat = r#"(module
        (import "vicelink" "event_str" (func $str (param i32 i32 i32) (result i32)))
        (import "vicelink" "send_chat" (func $say (param i32 i32 i32) (result i32)))
        (import "vicelink" "random" (func $rnd (param i32) (result i32)))
        (memory (export "memory") 1)
        (func (export "on_chat") (param i32) (result i32)
            (drop (call $str (i32.const 0) (i32.const 100) (i32.const 16)))
            (i32.eq (i32.load8_u (i32.const 100)) (i32.const 120)))
        (func (export "on_command") (param i32) (result i32)
            (if (i32.ne (call $str (i32.const 0) (i32.const 100) (i32.const 16)) (i32.const 4)) (then (return (i32.const 0))))
            (if (i32.ne (i32.load (i32.const 100)) (i32.const 0x65636964)) (then (return (i32.const 0))))
            (i32.store8 (i32.const 200) (i32.add (i32.const 49) (call $rnd (i32.const 6))))
            (drop (call $say (local.get 0) (i32.const 200) (i32.const 1)))
            (i32.const 1)))"#;
    put(&dir, "a", wat, r#""chat""#);
    put(&dir, "b", wat, r#""chat""#);
    let t0 = Instant::now();
    let (mut h, _) = host(&dir, &["a", "b"], Limits::default(), t0);
    let mut w = one_player();
    assert!(h.dispatch(Event::Chat { id: 1, text: "xbad" }, &mut w, t0).claimed);
    assert!(!h.dispatch(Event::Chat { id: 1, text: "hello" }, &mut w, t0).claimed);
    let out = h.dispatch(Event::Command { id: 1, cmd: "dice", args: "" }, &mut w, t0);
    assert!(out.claimed);
    let [Action::Tell { to: 1, text }] = &out.actions[..] else { panic!("{:?}", out.actions) };
    assert!(("1"..="6").contains(&text.as_str()), "one script answered: {text}");
    assert!(!h.dispatch(Event::Command { id: 1, cmd: "other", args: "" }, &mut w, t0).claimed);
}

#[test]
fn only_the_vicelink_api_can_be_imported() {
    let dir = folder("imports");
    put(&dir, "wasi", r#"(module (import "wasi_snapshot_preview1" "fd_write" (func (param i32 i32 i32 i32) (result i32))))"#, "");
    put(&dir, "fake", r#"(module (import "vicelink" "open_file" (func (param i32))))"#, "");
    put(&dir, "typo", r#"(module (func (export "on_chat") (param i64)))"#, "");
    std::fs::write(dir.join("junk.wasm"), b"not wasm").unwrap();
    std::fs::write(dir.join("junk.toml"), "permissions = []").unwrap();
    let t0 = Instant::now();
    let (h, _) = host(&dir, &["wasi", "fake", "typo", "junk", "../server", "missing"], Limits::default(), t0);
    assert!(h.off_reason("wasi").unwrap().contains("imports wasi_snapshot_preview1.fd_write"));
    assert!(h.off_reason("fake").unwrap().contains("(vicelink,open_file)"), "{:?}", h.off_reason("fake"));
    assert!(h.off_reason("typo").unwrap().contains("on_chat has the wrong parameters"));
    assert!(h.off_reason("junk").unwrap().starts_with("not a valid WebAssembly module"));
    assert!(h.off_reason("../server").unwrap().contains("a-z, 0-9"));
    assert!(h.off_reason("missing").unwrap().starts_with("cannot read"));
    assert!(!h.is_active());
}

#[test]
fn store_keeps_its_cap_and_survives_a_reload() {
    let dir = folder("kv");
    // on_load: a 5000-byte value is refused (-3); 15 values of 4096 bytes fit and the 16th is
    // refused (-6, 64 KiB in all); the count of loads is kept under "n".
    put(&dir, "store", r#"(module
        (import "vicelink" "kv_set" (func $set (param i32 i32 i32 i32) (result i32)))
        (import "vicelink" "kv_get" (func $get (param i32 i32 i32 i32) (result i32)))
        (memory (export "memory") 1)
        (data (i32.const 0) "nABCDEFGHIJKLMNOP")
        (func (export "on_load") (local i32)
            (if (i32.ne (call $set (i32.const 1) (i32.const 1) (i32.const 1000) (i32.const 5000)) (i32.const -3)) (then unreachable))
            (loop
                (if (i32.ne (call $set (i32.add (i32.const 1) (local.get 0)) (i32.const 1) (i32.const 1000) (i32.const 4096)) (i32.const 0)) (then unreachable))
                (local.set 0 (i32.add (local.get 0) (i32.const 1)))
                (br_if 0 (i32.lt_u (local.get 0) (i32.const 15))))
            (if (i32.ne (call $set (i32.const 16) (i32.const 1) (i32.const 1000) (i32.const 4096)) (i32.const -6)) (then unreachable))
            ;; n = n + 1 (missing = 0); the 16 key bytes before stay below the cap since "n" is 2 bytes.
            (if (i32.eq (call $get (i32.const 0) (i32.const 1) (i32.const 900) (i32.const 1)) (i32.const -7))
                (then (i32.store8 (i32.const 900) (i32.const 0))))
            (i32.store8 (i32.const 900) (i32.add (i32.load8_u (i32.const 900)) (i32.const 1)))
            (if (i32.ne (call $set (i32.const 0) (i32.const 1) (i32.const 900) (i32.const 1)) (i32.const 0)) (then unreachable))))"#, "");
    let t0 = Instant::now();
    let (mut h, _) = host(&dir, &["store"], Limits::default(), t0);
    assert_eq!(h.off_reason("store"), None);
    h.console("reload", t0);
    assert_eq!(h.off_reason("store"), None);
    drop(h);
    let kv = Kv::load(Some(dir.join("store.kv")));
    assert_eq!(kv.get(b"n"), Some(&[2u8][..]), "counted two loads across the reload");
    assert_eq!(kv.get(b"A").map(<[u8]>::len), Some(MAX_VALUE));
}

#[test]
fn reload_and_off_from_the_console() {
    let dir = folder("reload");
    let v = |text: &str| {
        format!(
            r#"(module (import "vicelink" "broadcast" (func $b (param i32 i32) (result i32)))
            (memory (export "memory") 1) (data (i32.const 0) "{text}")
            (func (export "on_command") (param i32) (result i32) (drop (call $b (i32.const 0) (i32.const 2))) (i32.const 1)))"#
        )
    };
    put(&dir, "mode", &v("v1"), r#""chat""#);
    let t0 = Instant::now();
    let (mut h, lines) = host(&dir, &["mode"], Limits::default(), t0);
    let cmd = |h: &mut ScriptHost| h.dispatch(Event::Command { id: 1, cmd: "x", args: "" }, &mut one_player(), t0).actions;
    assert_eq!(cmd(&mut h), vec![Action::Broadcast { text: "v1".into() }]);
    put(&dir, "mode", &v("v2"), r#""chat""#);
    let shown = h.console("reload", t0);
    assert!(shown.iter().any(|l| l.contains("mode: running")), "{shown:?}");
    assert_eq!(cmd(&mut h), vec![Action::Broadcast { text: "v2".into() }]);
    assert_eq!(h.console("off mode", t0), vec!["mode is off ('scripts reload' starts it again)".to_owned()]);
    assert!(cmd(&mut h).is_empty());
    assert_eq!(h.off_reason("mode"), Some("turned off from the console"));
    assert_eq!(h.console("off nobody", t0), vec!["No script called 'nobody' (type 'scripts')".to_owned()]);
    let shas: Vec<String> = lines.lock().unwrap().iter().filter(|l| l.contains("loaded mode")).cloned().collect();
    assert_eq!(shas.len(), 2);
    assert_ne!(shas[0], shas[1], "a new file, a new sha256 in the log");
    assert!(shas[0].contains("sha256 ") && shas[0].contains("permissions: chat"));
}

#[test]
fn timers_fire_once_when_due() {
    let dir = folder("timers");
    put(&dir, "t", r#"(module
        (import "vicelink" "timer_set" (func $set (param i32 i32) (result i32)))
        (import "vicelink" "broadcast" (func $b (param i32 i32) (result i32)))
        (memory (export "memory") 1) (data (i32.const 0) "ding")
        (func (export "on_load")
            (if (i32.ne (call $set (i32.const 50) (i32.const 1)) (i32.const -3)) (then unreachable))
            (if (i32.ne (call $set (i32.const 1500) (i32.const 9)) (i32.const 0)) (then unreachable)))
        (func (export "on_timer") (param i32)
            (if (i32.ne (local.get 0) (i32.const 9)) (then unreachable))
            (drop (call $b (i32.const 0) (i32.const 4)))))"#, r#""timers", "chat""#);
    let t0 = Instant::now();
    let (mut h, _) = host(&dir, &["t"], Limits::default(), t0);
    assert!(h.tick(&mut World::default(), t0 + S).is_empty());
    assert!(!h.tick_due(t0 + Duration::from_millis(1400)));
    assert_eq!(h.tick(&mut World::default(), t0 + Duration::from_millis(1500)).len(), 1);
    assert!(h.tick(&mut World::default(), t0 + S * 3).is_empty(), "once");
    assert_eq!(h.off_reason("t"), None);
}

#[test]
fn manifests_must_name_known_permissions() {
    let m = parse_manifest("# a game mode\nname = \"Welcome\"\nversion = \"1.2\"\nauthor = \"Owner\"\npermissions = [\"chat\", \"timers\"]\n", "w").unwrap();
    assert_eq!((m.name.as_str(), m.version.as_str(), m.author.as_str()), ("Welcome", "1.2", "Owner"));
    assert_eq!(super::api::permission_names(m.perms), ["chat", "timers"]);
    assert_eq!(parse_manifest("permissions = []", "w").unwrap().perms, 0);
    let example = parse_manifest(include_str!("../../scripts-example/welcome.toml"), "welcome").unwrap();
    assert_eq!(super::api::permission_names(example.perms), ["chat"]);
    assert!(parse_manifest("name = \"x\"", "w").unwrap_err().contains("no permissions line"));
    assert!(parse_manifest("permissions = [\"files\"]", "w").unwrap_err().contains("unknown permission 'files'"));
    assert!(parse_manifest("permissions = [\"chat\"]\nnetwork = \"yes\"", "w").unwrap_err().contains("unknown key"));
}

#[test]
fn on_race_gets_the_moment_the_numbers_and_the_track() {
    let dir = folder("race");
    // On a finish (what 3): tells the racer the track name.
    let wat = r#"(module
        (import "vicelink" "event_str" (func $str (param i32 i32 i32) (result i32)))
        (import "vicelink" "send_chat" (func $say (param i32 i32 i32) (result i32)))
        (memory (export "memory") 1)
        (func (export "on_race") (param $what i32) (param $race i32) (param $p i32) (param $a i32) (param $b i32)
            (if (i32.ne (local.get $what) (i32.const 3)) (then (return)))
            (if (i32.ne (local.get $a) (i32.const 1)) (then (return)))
            (drop (call $say (local.get $p) (i32.const 100) (call $str (i32.const 0) (i32.const 100) (i32.const 32))))))"#;
    put(&dir, "a", wat, r#""chat""#);
    let t0 = Instant::now();
    let (mut h, _) = host(&dir, &["a"], Limits::default(), t0);
    let mut w = one_player();
    let race = |what: i32, a: i32| Event::Race { what, race: 4, player: 1, a, b: 83_000, track: "Dock Run", reason: "" };
    assert!(h.dispatch(race(race_what::CHECKPOINT, 1), &mut w, t0).actions.is_empty());
    let out = h.dispatch(race(race_what::FINISH, 1), &mut w, t0);
    assert_eq!(out.actions, vec![Action::Tell { to: 1, text: "Dock Run".into() }]);
}

#[test]
fn scripts_for_a_newer_api_ask_for_a_server_update() {
    assert!(parse_manifest("api = 1\npermissions = []", "w").is_ok());
    // Unknown things of a newer API (here after the api line or before it) say "update", not "unknown".
    let e = parse_manifest("permissions = [\"world\"]\napi = 3", "w").unwrap_err();
    assert!(e.contains("needs scripting API 3") && e.contains("update the server"), "{e}");
    assert!(parse_manifest("api = 2\npermissions = []", "w").is_ok(), "API 2: races");
    assert!(parse_manifest("api = 0\npermissions = []", "w").unwrap_err().contains("whole number from 1"));
    assert!(parse_manifest("api = x\npermissions = []", "w").unwrap_err().contains("whole number from 1"));
}

#[test]
fn kv_caps() {
    let mut kv = Kv::default();
    assert_eq!(kv.set(b"", b"x"), Err(KvError::Size));
    assert_eq!(kv.set(&[0; 65], b"x"), Err(KvError::Size));
    assert_eq!(kv.set(b"k", &vec![0; MAX_VALUE + 1]), Err(KvError::Size));
    let mut n = 0u8;
    while kv.set(&[n], &vec![1; MAX_VALUE]).is_ok() {
        n += 1;
    }
    assert_eq!(usize::from(n), MAX_TOTAL / (MAX_VALUE + 1));
    // Replacing a value counts its old size back.
    assert_eq!(kv.set(&[0], &vec![2; MAX_VALUE]), Ok(()));
    assert!(kv.delete(&[0]));
    assert_eq!(kv.set(&[200], &vec![3; MAX_VALUE]), Ok(()));
}
