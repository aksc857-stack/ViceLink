// SPDX-License-Identifier: GPL-3.0-or-later
//! SixM's own example resources (`mp-server/examples/resources`, copied unchanged from SixM's
//! docs) run here as they are, server and client side, plus the limits.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use vicelink_luau::client::{ClientAction, ClientHost, ClientWorld, FROM_SERVER, TO_SERVER};

use super::{ResAction, ResPlayer, ResourceHost};
use crate::Logger;

struct Setup {
    host: ResourceHost,
    log: Arc<Mutex<Vec<String>>>,
    dir: PathBuf,
}

impl Drop for Setup {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            copy_dir(&p, &to.join(e.file_name()));
        } else {
            std::fs::copy(&p, to.join(e.file_name())).unwrap();
        }
    }
}

/// A server folder in temp with SixM's examples (and `extra` resources) in `resources/`.
fn setup(tag: &str, extra: &[(&str, &[(&str, &str)])]) -> Setup {
    let dir = std::env::temp_dir().join(format!("vl-res-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let res = dir.join("resources");
    copy_dir(&Path::new(env!("CARGO_MANIFEST_DIR")).join("examples").join("resources"), &res);
    for (name, files) in extra {
        for (path, text) in *files {
            let p = res.join(name).join(path);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        }
    }
    let log = Arc::new(Mutex::new(Vec::new()));
    let l = log.clone();
    let logger = Logger::with_callback(move |_, line| l.lock().unwrap().push(line.to_owned()));
    let mut host = ResourceHost::new(Some(res), Some(dir.join("data").join("db")), logger);
    host.start_all();
    Setup { host, log, dir }
}

fn ana() -> ResPlayer {
    ResPlayer { id: 1, name: "Ana".into(), key: "fluxer:1".into(), dimension: 0, pos: Some([0.0, 0.0, 30.0]), admin: false, runs_scripts: true, fetches: false, seen: None }
}

fn notices(actions: &[ResAction]) -> Vec<String> {
    actions.iter().filter_map(|a| if let ResAction::Notice { text, .. } = a { Some(text.clone()) } else { None }).collect()
}

fn logged(s: &Setup, needle: &str) -> bool {
    s.log.lock().unwrap().iter().any(|l| l.contains(needle))
}

#[test]
fn sixm_examples_start_unchanged() {
    let s = setup("start", &[]);
    for name in ["delivery", "hello", "lap", "notes", "shop"] {
        assert!(logged(&s, &format!("[res] {name} started")), "{name}: {:?}", s.log.lock().unwrap());
    }
    assert!(s.host.list().iter().all(|l| l.contains("running")), "{:?}", s.host.list());
}

#[test]
fn hello_runs_on_both_sides() {
    let mut s = setup("hello", &[]);
    s.host.take_actions();
    s.host.set_players(vec![ana()]);
    // The server half: the command from SixM's docs.
    s.host.command(1, "demohello", "").unwrap();
    assert_eq!(notices(&s.host.take_actions()), ["Hello from the server"]);
    s.host.command(0, "demohello", "").unwrap();
    assert!(logged(&s, "[hello] Hello from the server"));
    // The client half: Ana joins and gets hello's client.luau, which runs.
    s.host.on_join(&ana());
    let lines: Vec<String> = s.host.take_actions().into_iter().filter_map(|a| if let ResAction::Line { to: Some(1), text } = a { Some(text) } else { None }).collect();
    assert!(!lines.is_empty());
    let clog = Arc::new(Mutex::new(Vec::<String>::new()));
    let l = clog.clone();
    let mut client = ClientHost::new(move |line| l.lock().unwrap().push(line));
    client.set_world(ClientWorld { me: Some((1, "Ana".into())), ..Default::default() });
    let now = Instant::now();
    for line in &lines {
        client.on_line(line.strip_prefix(FROM_SERVER).unwrap(), now);
    }
    assert_eq!(client.names(), ["hello"], "{:?}", clog.lock().unwrap());
    // F3 pages are not on Vice Link yet: ui.page answers false and the log names it.
    assert!(clog.lock().unwrap().iter().any(|l| l.contains("hello uses what Vice Link doesn't have yet: ui.page")), "{:?}", clog.lock().unwrap());
    client.fire("menu_select", &[vicelink_luau::serde_json::json!("hello")]);
    assert_eq!(client.take_actions(), [ClientAction::Notify { text: "Hello from this screen".into(), ms: 4000 }]);
    // `restart hello` on the server: the client gets the new copy, `stop` takes it away.
    s.host.start("hello").unwrap();
    s.host.stop("hello");
    for a in s.host.take_actions() {
        if let ResAction::Line { text, .. } = a {
            client.on_line(text.strip_prefix(FROM_SERVER).unwrap(), now);
        }
    }
    assert!(client.names().is_empty());
}

#[test]
fn notes_saves_in_sqlite() {
    let mut s = setup("notes", &[]);
    s.host.set_players(vec![ana()]);
    s.host.take_actions();
    s.host.command(1, "note", "add buy milk").unwrap();
    assert_eq!(notices(&s.host.take_actions()), ["Note saved."]);
    s.host.command(1, "note", "add call Ben").unwrap();
    s.host.take_actions();
    s.host.command(1, "note", "list").unwrap();
    assert_eq!(notices(&s.host.take_actions()), ["call Ben", "buy milk"]);
    assert!(s.dir.join("data").join("db").join("notes.db").is_file());
    // A player without a key gets nothing, as in SixM.
    s.host.set_players(vec![ResPlayer { key: String::new(), ..ana() }]);
    s.host.command(1, "note", "list").unwrap();
    assert!(notices(&s.host.take_actions()).is_empty());
}

#[test]
fn lap_counts_with_positions_and_timers() {
    let mut s = setup("lap", &[]);
    s.host.set_players(vec![ana()]);
    s.host.take_actions();
    s.host.command(1, "demolap", "").unwrap();
    assert_eq!(notices(&s.host.take_actions()), ["Go 40 m out, then return within 5 m of here. Two minutes."]);
    s.host.set_players(vec![ResPlayer { pos: Some([45.0, 0.0, 30.0]), ..ana() }]);
    std::thread::sleep(Duration::from_millis(300));
    s.host.tick(Instant::now());
    assert_eq!(notices(&s.host.take_actions()), ["Checkpoint! Come back to the start."]);
    s.host.set_players(vec![ana()]);
    std::thread::sleep(Duration::from_millis(300));
    s.host.tick(Instant::now());
    let n = notices(&s.host.take_actions());
    assert!(n.len() == 1 && n[0].starts_with("Lap: "), "{n:?}");
}

#[test]
fn delivery_and_shop_answer_what_vice_link_lacks() {
    let mut s = setup("delivery", &[]);
    s.host.set_players(vec![ana()]);
    s.host.take_actions();
    // spawn_car is not on Vice Link yet: nil, so the script's own failure line.
    s.host.command(1, "demodeliver", "").unwrap();
    assert_eq!(notices(&s.host.take_actions()), ["Car request failed; try later"]);
    assert!(logged(&s, "delivery uses what Vice Link doesn't have yet: spawn_car"));
    s.host.command(1, "demoshop", "sky").unwrap();
    assert_eq!(notices(&s.host.take_actions()), ["Blue skies!"]);
}

const ROUND_TRIP: &[(&str, &str)] = &[
    ("resource.toml", "description = \"echo\"\nserver_scripts = [\"s.luau\"]\nclient_scripts = [\"c.luau\"]\nfiles = [\"data.json\"]\n"),
    ("s.luau", "net.on(\"echo:ask\", function(src, text) net.emit(src, \"echo:back\", string.upper(text), player(src).name) end)\nregister_command(\"secret\", function() end, {restricted = true})"),
    ("c.luau", "net.on(\"echo:back\", function(text, who) ui.notify(text .. \" \" .. who .. \" \" .. files.read(\"data.json\")) end)\nregister_command(\"ping\", function() net.emit(\"echo:ask\", \"hi\") end)"),
    ("data.json", "[1]"),
];

#[test]
fn a_client_event_goes_to_the_server_and_back() {
    let mut s = setup("echo", &[("echo", ROUND_TRIP)]);
    s.host.set_players(vec![ana()]);
    s.host.on_join(&ana());
    let mut client = ClientHost::new(|_| {});
    client.set_world(ClientWorld { me: Some((1, "Ana".into())), ..Default::default() });
    let now = Instant::now();
    let deliver = |host: &mut ResourceHost, client: &mut ClientHost| {
        for a in host.take_actions() {
            if let ResAction::Line { text, .. } = a {
                client.on_line(text.strip_prefix(FROM_SERVER).unwrap(), now);
            }
        }
    };
    deliver(&mut s.host, &mut client);
    assert!(client.names().contains(&"echo".to_owned()));
    // `/ping` is the client's own command: it sends echo:ask.
    assert!(client.command("/ping"));
    for a in client.take_actions() {
        let ClientAction::Send(line) = a else { panic!("{a:?}") };
        s.host.on_client_line(1, line.strip_prefix(TO_SERVER).unwrap(), now);
    }
    deliver(&mut s.host, &mut client);
    assert_eq!(client.take_actions(), [ClientAction::Notify { text: "HI Ana [1]".into(), ms: 4000 }]);
    // Restricted: admins only.
    s.host.command(1, "secret", "").unwrap();
    assert_eq!(notices(&s.host.take_actions()), ["/secret is for admins only"]);
}

#[test]
fn bad_resources_are_refused_with_the_reason() {
    let s = setup(
        "bad",
        &[
            ("loop", &[("resource.toml", "server_scripts = [\"s.luau\"]"), ("s.luau", "while true do end")]),
            ("keys", &[("resource.toml", "server_script = [\"s.luau\"]")]),
            ("escape", &[("resource.toml", "server_scripts = [\"../x.luau\"]")]),
            ("fivem", &[("fxmanifest.lua", "fx_version 'cerulean'")]),
            ("off", &[("resource.toml", "autostart = false")]),
        ],
    );
    assert!(logged(&s, "[res] loop refused: s.luau: took longer than 500 ms"));
    assert!(logged(&s, "[res] keys refused: resource.toml"));
    assert!(logged(&s, "[res] escape refused: '../x.luau' is not a relative path"));
    assert!(logged(&s, "[res] fivem refused: FiveM resources"));
    assert!(logged(&s, "[res] off: autostart = false"));
    assert!(logged(&s, "[res] hello started"), "the others still start");
}

#[test]
fn a_flood_from_one_player_is_dropped() {
    let mut s = setup("flood", &[("echo", ROUND_TRIP)]);
    s.host.set_players(vec![ana()]);
    s.host.take_actions();
    let now = Instant::now();
    let msg = r#"{"e":"echo:ask","a":["x"]}"#;
    for i in 0..100 {
        s.host.on_client_line(1, &format!("{i}:0/1:{msg}"), now);
    }
    let answers = s.host.take_actions().iter().filter(|a| matches!(a, ResAction::Line { .. })).count();
    assert_eq!(answers, 60, "a burst of 60, then 20 a second");
    assert!(logged(&s, "dropped from id=1: more than 20 resource events a second"));
    // A stranger's line raises nothing.
    s.host.on_client_line(9, &format!("1:0/1:{msg}"), now);
    assert!(s.host.take_actions().is_empty());
}

#[test]
fn store_survives_a_restart() {
    let mut s = setup("store", &[("count", &[("resource.toml", "server_scripts = [\"s.luau\"]"), ("s.luau", "register_command(\"count\", function(src) local n = (store.get(\"n\") or 0) + 1 store.set(\"n\", n) notice(src, tostring(n)) end)")])]);
    s.host.set_players(vec![ana()]);
    s.host.take_actions();
    s.host.command(1, "count", "").unwrap();
    s.host.start("count").unwrap();
    s.host.command(1, "count", "").unwrap();
    assert_eq!(notices(&s.host.take_actions()), ["1", "2"]);
    assert!(s.dir.join("resources").join("count").join("store.json").is_file());
}
