// SPDX-License-Identifier: GPL-3.0-or-later
//! Where owner scripts ([`crate::scripts`]) meet the server: each hook builds the [`World`] a
//! script sees, runs the event, and applies the [`Action`]s it returned. `server.rs` and
//! `commands.rs` call only the `scripts_*` methods here.

use std::time::Instant;

use vicelink_mp_proto::{EventPayload, ReliableEvent, caps};

use super::{CONSOLE_ID, Datagram, Server};
use crate::scripts::{Action, Event, PlayerInfo, World};
use crate::session_events::encode_teleport;

impl Server {
    fn script_world(&self) -> World {
        let players = self
            .clients
            .iter()
            .map(|c| {
                let a = self.account_of(c.id);
                PlayerInfo {
                    id: c.id,
                    number: c.number.unwrap_or(0),
                    name: c.name.clone(),
                    pos: c.pos(),
                    cash: a.cash,
                    bank: a.bank,
                    extras: c.caps & caps::SERVER_EXTRAS != 0,
                }
            })
            .collect();
        World { players }
    }

    fn apply_script_actions(&mut self, actions: Vec<Action>, now: Instant) -> Vec<Datagram> {
        let mut out = Vec::new();
        for a in actions {
            match a {
                Action::Tell { to, text } => {
                    if self.clients.iter().any(|c| c.id == to) {
                        out.extend(self.tell(to, &text, now));
                    }
                }
                Action::Broadcast { text } => {
                    let ids: Vec<u16> = self.clients.iter().map(|c| c.id).collect();
                    for id in ids {
                        out.extend(self.tell(id, &text, now));
                    }
                }
                Action::Money { id, delta, bank } => {
                    if self.clients.iter().any(|c| c.id == id) {
                        self.update_account(id, |a| {
                            let v = if bank { &mut a.bank } else { &mut a.cash };
                            *v = v.saturating_add(delta);
                        });
                        out.extend(self.send_balance(id, now));
                    }
                }
                Action::Teleport { id, pos } => out.extend(self.send_event(id, 0, encode_teleport(0, pos), now)),
                Action::Kick { id, reason } => out.extend(self.kick(id, Some(&reason), now)),
            }
        }
        out
    }

    fn run_script_event(&mut self, ev: Event<'_>, now: Instant) -> (bool, Vec<Datagram>) {
        let mut world = self.script_world();
        let outcome = self.scripts.dispatch(ev, &mut world, now);
        (outcome.claimed, self.apply_script_actions(outcome.actions, now))
    }

    /// A player joined (end of `on_hello`).
    pub(super) fn scripts_on_join(&mut self, id: u16, now: Instant) -> Vec<Datagram> {
        if !self.scripts.is_active() {
            return Vec::new();
        }
        let Some(c) = self.clients.iter().find(|c| c.id == id) else { return Vec::new() };
        let (name, number) = (c.name.clone(), c.number.unwrap_or(0));
        self.run_script_event(Event::Join { id, number, name: &name }, now).1
    }

    /// A race moment ([`crate::scripts::race_what`]); `reason` only for `END`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn scripts_on_race(&mut self, what: i32, race: u32, player: u16, a: i32, b: i32, track: &str, reason: &str, now: Instant) -> Vec<Datagram> {
        if !self.scripts.is_active() {
            return Vec::new();
        }
        self.run_script_event(Event::Race { what, race, player, a, b, track, reason }, now).1
    }

    /// A player left (end of `remove_client`).
    pub(super) fn scripts_on_leave(&mut self, id: u16, now: Instant) -> Vec<Datagram> {
        if !self.scripts.is_active() {
            return Vec::new();
        }
        self.run_script_event(Event::Leave { id }, now).1
    }

    /// A player's reliable events before they are relayed: public chat lines a script blocks are
    /// dropped, and deaths are told to scripts. Commands (`/...` from mods that send them to the
    /// server) are left for [`Self::scripts_command`].
    pub(super) fn scripts_on_events(&mut self, sender: u16, events: Vec<ReliableEvent>, now: Instant) -> (Vec<ReliableEvent>, Vec<Datagram>) {
        if !self.scripts.is_active() {
            return (events, Vec::new());
        }
        let extras = self.clients.iter().any(|c| c.id == sender && c.caps & caps::SERVER_EXTRAS != 0);
        let mut kept = Vec::with_capacity(events.len());
        let mut out = Vec::new();
        for ev in events {
            match &ev.payload {
                EventPayload::Chat { text } if !(extras && text.starts_with('/')) => {
                    let (blocked, o) = self.run_script_event(Event::Chat { id: sender, text }, now);
                    out.extend(o);
                    if blocked {
                        continue;
                    }
                }
                &EventPayload::Death { killer_id, weapon_hash, .. } => {
                    out.extend(self.run_script_event(Event::Death { victim: sender, killer: killer_id, weapon: weapon_hash }, now).1);
                }
                _ => {}
            }
            kept.push(ev);
        }
        (kept, out)
    }

    /// A `/command` the server itself does not know; `None` when no script takes it.
    pub(super) fn scripts_command(&mut self, sender: u16, cmd: &str, args: &str, now: Instant) -> Option<Vec<Datagram>> {
        if sender == CONSOLE_ID || !self.scripts.is_active() {
            return None;
        }
        let cmd = cmd.trim_start_matches('/');
        let (handled, out) = self.run_script_event(Event::Command { id: sender, cmd, args }, now);
        handled.then_some(out)
    }

    /// Kicks asked for since the last tick, `on_tick` (1 Hz) and timers (called from `tick`).
    pub(super) fn scripts_tick(&mut self, now: Instant) -> Vec<Datagram> {
        let kicks = self.scripts.take_deferred();
        let mut out = self.apply_script_actions(kicks, now);
        if self.scripts.tick_due(now) {
            let mut world = self.script_world();
            let actions = self.scripts.tick(&mut world, now);
            out.extend(self.apply_script_actions(actions, now));
        }
        out
    }

    /// Console `scripts ...`.
    pub(super) fn scripts_console(&mut self, args: &str, now: Instant) -> Vec<Datagram> {
        let lines = self.scripts.console(args, now);
        let mut out = Vec::new();
        for l in lines {
            out.extend(self.tell(CONSOLE_ID, &l, now));
        }
        out
    }
}

#[cfg(all(test, feature = "scripts"))]
mod tests {
    use std::net::SocketAddr;
    use std::time::{Duration, Instant};

    use vicelink_mp_proto::{EventPayload, Hello, MP_VERSION, Packet, Payload, ReliableEvent, ReliableEventsMsg, caps};

    use crate::Config;
    use crate::server::{Datagram, Server};
    use crate::session_events::{SessionEvent, decode_session_event};

    fn addr(n: u8) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], 31_000 + u16::from(n)))
    }

    fn hello(n: u8, name: &str) -> Vec<u8> {
        let h = Hello { nonce: u32::from(n), mp_version: MP_VERSION.into(), player_name: name.into(), caps: caps::ALL_V3, host_key: None, password: String::new() };
        Packet::new(1, 0, 0, 10, Payload::Hello(h)).encode().unwrap()
    }

    fn chat(seq: u16, event_seq: u16, text: &str) -> Vec<u8> {
        let ev = ReliableEvent { event_seq, sender_id: 0, payload: EventPayload::Chat { text: text.into() } };
        Packet::new(seq, 0, 0, 50, Payload::ReliableEvents(ReliableEventsMsg { events: vec![ev] })).encode().unwrap()
    }

    fn events_for(out: &[Datagram], n: u8) -> Vec<ReliableEvent> {
        out.iter()
            .filter(|(a, _)| *a == addr(n))
            .filter_map(|(_, b)| Packet::decode(b).ok())
            .filter_map(|p| match p.payload {
                Payload::ReliableEvents(m) => Some(m.events),
                _ => None,
            })
            .flatten()
            .collect()
    }

    fn infos(out: &[Datagram], n: u8) -> Vec<String> {
        events_for(out, n)
            .iter()
            .filter_map(decode_session_event)
            .filter_map(|e| match e {
                SessionEvent::Info { text } => Some(text),
                _ => None,
            })
            .collect()
    }

    /// Welcome line on join; blocks chat starting with 'x'; `/dice` pays 100 cash; `/kickme`.
    const GAME: &str = r#"(module
        (import "vicelink" "event_str" (func $str (param i32 i32 i32) (result i32)))
        (import "vicelink" "send_chat" (func $say (param i32 i32 i32) (result i32)))
        (import "vicelink" "money_give" (func $give (param i32 i64 i32) (result i32)))
        (import "vicelink" "kick" (func $kick (param i32 i32 i32) (result i32)))
        (memory (export "memory") 1)
        (data (i32.const 0) "Welcome!")
        (data (i32.const 16) "bye")
        (func (export "on_player_join") (param i32 i32) (drop (call $say (local.get 0) (i32.const 0) (i32.const 8))))
        (func (export "on_chat") (param i32) (result i32)
            (drop (call $str (i32.const 0) (i32.const 100) (i32.const 8)))
            (i32.eq (i32.load8_u (i32.const 100)) (i32.const 120)))
        (func (export "on_command") (param i32) (result i32)
            (local $n i32)
            (local.set $n (call $str (i32.const 0) (i32.const 100) (i32.const 8)))
            (if (i32.and (i32.eq (local.get $n) (i32.const 4)) (i32.eq (i32.load (i32.const 100)) (i32.const 0x65636964)))
                (then (drop (call $give (local.get 0) (i64.const 100) (i32.const 0))) (return (i32.const 1))))
            (if (i32.eq (local.get $n) (i32.const 6))
                (then (drop (call $kick (local.get 0) (i32.const 16) (i32.const 3))) (return (i32.const 1))))
            (i32.const 0)))"#;

    #[test]
    fn a_script_greets_filters_chat_pays_and_kicks_through_the_server() {
        let dir = std::env::temp_dir().join(format!("vl_script_hooks_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("game.wasm"), wat::parse_str(GAME).unwrap()).unwrap();
        std::fs::write(dir.join("game.toml"), "name = \"Game\"\npermissions = [\"chat\", \"economy\", \"kick\"]\n").unwrap();
        let t0 = Instant::now();
        let cfg = Config { scripts: vec!["game".into()], scripts_dir: Some(dir.clone()), ..Config::default() };
        let mut srv = Server::new(cfg, t0);
        let out = srv.on_datagram(addr(1), &hello(1, "Ana"), t0);
        assert!(infos(&out, 1).contains(&"Welcome!".to_owned()));
        let _ = srv.on_datagram(addr(2), &hello(2, "Ben"), t0);
        let ana = srv.clients[0].id;

        // A blocked line reaches nobody; a normal one is relayed as before.
        let out = srv.on_datagram(addr(1), &chat(2, 0, "xbad"), t0);
        assert!(events_for(&out, 2).is_empty());
        let out = srv.on_datagram(addr(1), &chat(3, 1, "hello"), t0);
        assert!(events_for(&out, 2).iter().any(|e| e.payload == EventPayload::Chat { text: "hello".into() }));

        // A script command, and an unknown one still answered by the server.
        let _ = srv.on_datagram(addr(1), &chat(4, 2, "/dice"), t0);
        assert_eq!(srv.account_of(ana).cash, 100);
        let out = srv.on_datagram(addr(1), &chat(5, 3, "/nothing"), t0);
        assert!(infos(&out, 1).iter().any(|t| t.starts_with("Unknown command /nothing")));
        // Server commands never reach scripts.
        let out = srv.on_datagram(addr(1), &chat(6, 4, "/players"), t0);
        assert!(infos(&out, 1).iter().any(|t| t.contains("Ana")));

        // A kick waits for the tick.
        let _ = srv.on_datagram(addr(1), &chat(7, 5, "/kickme"), t0);
        assert_eq!(srv.clients.len(), 2);
        let _ = srv.tick(t0 + Duration::from_millis(20));
        assert_eq!(srv.clients.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["Ben"]);

        srv.console_command("scripts", t0);
        let lines = srv.take_console_out();
        assert!(lines.iter().any(|l| l.contains("game: running") && l.contains("permissions: chat, economy, kick")), "{lines:?}");
        srv.console_command("scripts off game", t0);
        assert_eq!(srv.take_console_out(), vec!["game is off ('scripts reload' starts it again)".to_owned()]);
        let out = srv.on_datagram(addr(2), &chat(2, 0, "/dice"), t0);
        assert!(infos(&out, 2).iter().any(|t| t.starts_with("Unknown command /dice")), "an off script takes no commands");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
