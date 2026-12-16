// SPDX-License-Identifier: GPL-3.0-or-later
//! Where SixM-style resources ([`crate::resources`], docs/MODDING.md) meet the server: each hook
//! gives the host the players, runs the event and carries out the [`ResAction`]s.

use std::time::Instant;

use vicelink_mp_proto::{EventPayload, ReliableEvent, caps};

use super::{CONSOLE_ID, Client, Datagram, Server};
use crate::resources::{ResAction, ResPlayer};
use crate::session_events::role;

/// The line prefix a player's resource messages carry (`vicelink_luau::client::TO_SERVER`).
const TO_SERVER: &str = "$VLMP:XC:";

/// Console lines a resource's `execute` may queue in one tick; the rest wait for the next.
const CONSOLE_PER_TICK: usize = 16;

impl Server {
    fn res_player(&self, c: &Client) -> ResPlayer {
        ResPlayer {
            id: c.id,
            name: c.name.clone(),
            key: c.number_key.clone().unwrap_or_default(),
            dimension: c.dimension,
            pos: c.pos(),
            admin: self.role_of(c.id).0 >= role::ADMIN,
            runs_scripts: c.caps & caps::RESOURCES != 0,
            fetches: c.caps & caps::RESOURCES != 0 && c.caps & caps::CONTENT != 0,
        }
    }

    fn res_sync(&mut self) {
        let players = self.clients.iter().map(|c| self.res_player(c)).collect();
        self.resources.set_players(players);
    }

    fn res_apply(&mut self, now: Instant) -> Vec<Datagram> {
        let mut out = Vec::new();
        for a in self.resources.take_actions() {
            match a {
                ResAction::Notice { to, text } => out.extend(self.tell(to, &text, now)),
                ResAction::Line { to, text } => {
                    let ids: Vec<u16> = self.clients.iter().filter(|c| c.caps & caps::RESOURCES != 0 && to.is_none_or(|t| t == c.id)).map(|c| c.id).collect();
                    for id in ids {
                        out.extend(self.send_event(id, 0, EventPayload::Chat { text: text.clone() }, now));
                    }
                }
                ResAction::Kick { id, reason } => {
                    self.cfg.logger.info(format!("[res] a resource kicks {} (id={id}): {reason}", self.name_of(id)));
                    out.extend(self.kick(id, Some(&reason), now));
                }
                ResAction::Console(line) => self.res_console_queue.push(line),
                ResAction::World { hour, minute, weather, frozen } => {
                    let w = crate::resources::ScriptWorld { hour, minute, weather, frozen };
                    self.cfg.logger.info(format!("[res] the server's clock and weather now: {hour:02}:{minute:02}, weather {weather}, {}", if frozen { "frozen" } else { "moving" }));
                    self.script_world = Some((w, now));
                    out.extend(self.send_script_world(now));
                }
            }
        }
        out
    }

    /// The script clock now: it moves one game minute every [`super::SCRIPT_MINUTE`] unless frozen.
    pub(super) fn script_world_now(&self, now: Instant) -> Option<vicelink_mp_proto::WorldState> {
        let (w, at) = self.script_world?;
        let start = u32::from(w.hour) * 60 + u32::from(w.minute);
        let moved = if w.frozen { 0 } else { (now.saturating_duration_since(at).as_millis() / super::SCRIPT_MINUTE.as_millis()) as u32 };
        let m = (start + moved) % 1440;
        let mut flags = vicelink_mp_proto::wflag::APPLY_TIME;
        if w.weather >= 0 {
            flags |= vicelink_mp_proto::wflag::APPLY_WEATHER;
        }
        if w.frozen {
            flags |= vicelink_mp_proto::wflag::FREEZE_TIME;
        }
        if self.pvp_enabled() {
            flags |= vicelink_mp_proto::wflag::PVP;
        }
        Some(vicelink_mp_proto::WorldState { hour: (m / 60) as u8, minute: (m % 60) as u8, weather: w.weather, flags })
    }

    /// The script clock to everyone (when set, and every [`super::SCRIPT_WORLD_EVERY`] so clocks agree).
    pub(super) fn send_script_world(&mut self, now: Instant) -> Vec<Datagram> {
        let Some(world) = self.script_world_now(now) else { return Vec::new() };
        self.script_world_sent = Some(now);
        if let Some((w, _)) = self.script_world {
            self.resources.set_world(Some(crate::resources::ScriptWorld { hour: world.hour, minute: world.minute, ..w }));
        }
        let ids: Vec<u16> = self.clients.iter().map(|c| c.id).collect();
        let mut out = Vec::new();
        for id in ids {
            out.extend(self.send_event(id, 0, EventPayload::World(world), now));
        }
        out
    }

    /// A player joined (end of `on_hello`): their client parts, then `player_joined`.
    pub(super) fn res_on_join(&mut self, id: u16, now: Instant) -> Vec<Datagram> {
        if !self.resources.is_active() {
            return Vec::new();
        }
        let Some(p) = self.clients.iter().find(|c| c.id == id).map(|c| self.res_player(c)) else { return Vec::new() };
        self.res_sync();
        self.resources.on_join(&p);
        self.res_apply(now)
    }

    /// A player left (`leaving` is no longer in the list).
    pub(super) fn res_on_leave(&mut self, leaving: &Client, now: Instant) -> Vec<Datagram> {
        if !self.resources.is_active() {
            return Vec::new();
        }
        let p = self.res_player(leaving);
        self.res_sync();
        self.resources.on_leave(&p);
        self.res_apply(now)
    }

    /// A player's reliable events: their resource lines are taken out (never relayed) and run;
    /// deaths are told to resources.
    pub(super) fn res_on_events(&mut self, sender: u16, events: Vec<ReliableEvent>, now: Instant) -> (Vec<ReliableEvent>, Vec<Datagram>) {
        let mut kept = Vec::with_capacity(events.len());
        let mut touched = false;
        for ev in events {
            match &ev.payload {
                EventPayload::Chat { text } if text.starts_with(TO_SERVER) => {
                    // A player's resource line is for the server only, never relayed.
                    if let Some(line) = text.strip_prefix(TO_SERVER) {
                        if !touched {
                            self.res_sync();
                            touched = true;
                        }
                        self.resources.on_client_line(sender, line, now);
                    }
                }
                &EventPayload::Death { killer_id, weapon_hash, .. } => {
                    if self.resources.is_active() {
                        if !touched {
                            self.res_sync();
                            touched = true;
                        }
                        self.resources.on_death(sender, killer_id, weapon_hash);
                    }
                    kept.push(ev);
                }
                _ => kept.push(ev),
            }
        }
        let out = if touched { self.res_apply(now) } else { Vec::new() };
        (kept, out)
    }

    /// `/command` no server command took; `None` when no resource has it either.
    pub(super) fn res_command(&mut self, sender: u16, cmd: &str, args: &str, now: Instant) -> Option<Vec<Datagram>> {
        if !self.resources.is_active() {
            return None;
        }
        self.res_sync();
        self.resources.command(sender, cmd, args)?;
        Some(self.res_apply(now))
    }

    /// Console `resources`, `refresh`, `start`, `stop`, `ensure`, `restart <resource>`; and a
    /// resource's own command typed at the console. `None` when it is none of those.
    pub(super) fn res_console(&mut self, cmd: &str, rest: &str, now: Instant) -> Option<Vec<Datagram>> {
        // `packages [list|start|stop|restart <name>]` (the plan's C4.4 console): the same commands.
        if cmd == "packages" {
            let (sub, name) = rest.trim().split_once(' ').unwrap_or((rest.trim(), ""));
            return match sub {
                "" | "list" => self.res_console("resources", "", now),
                "start" | "stop" | "restart" => self.res_console(sub, name, now),
                _ => Some(self.tell(CONSOLE_ID, "packages [list | start <name> | stop <name> | restart <name>]", now)),
            };
        }
        let name = rest.split_whitespace().next().unwrap_or_default();
        let is_folder = !name.is_empty() && self.resources.folders().iter().any(|f| f == name);
        self.res_sync();
        let lines: Vec<String> = match cmd {
            "resources" | "refresh" => self.resources.list(),
            "start" | "ensure" if !name.is_empty() => vec![match self.resources.start(name) {
                Ok(()) => format!("Started {name}"),
                Err(e) => format!("{name} did not start: {e}"),
            }],
            "stop" if !name.is_empty() => vec![if self.resources.stop(name) { format!("Stopped {name}") } else { format!("{name} is not running") }],
            // `restart` alone (or with a number) is the server's own countdown.
            "restart" if is_folder => vec![match self.resources.start(name) {
                Ok(()) => format!("Restarted {name}: players got its new scripts"),
                Err(e) => format!("{name} did not start again: {e}"),
            }],
            _ => {
                self.resources.command(CONSOLE_ID, cmd, rest)?;
                Vec::new()
            }
        };
        let mut out = self.res_apply(now);
        for l in lines {
            out.extend(self.tell(CONSOLE_ID, &l, now));
        }
        Some(out)
    }

    /// Timers, database callbacks and queued console lines (from `tick`).
    pub(super) fn res_tick(&mut self, now: Instant) -> Vec<Datagram> {
        if self.script_world.is_some()
            && self.script_world_sent.is_none_or(|t| now.saturating_duration_since(t) >= super::SCRIPT_WORLD_EVERY)
        {
            let mut out = self.send_script_world(now);
            out.extend(self.res_tick_inner(now));
            return out;
        }
        self.res_tick_inner(now)
    }

    fn res_tick_inner(&mut self, now: Instant) -> Vec<Datagram> {
        if !self.resources.is_active() && self.res_console_queue.is_empty() {
            return Vec::new();
        }
        self.res_sync();
        self.resources.tick(now);
        let mut out = self.res_apply(now);
        let n = self.res_console_queue.len().min(CONSOLE_PER_TICK);
        for line in self.res_console_queue.drain(..n).collect::<Vec<_>>() {
            self.cfg.logger.info(format!("[res] execute: {line}"));
            out.extend(self.console_command(&line, now));
        }
        out
    }

    /// Every resource gets `resource_stopping` (the server is stopping).
    pub(super) fn res_stop_all(&mut self, now: Instant) -> Vec<Datagram> {
        if !self.resources.is_active() {
            return Vec::new();
        }
        self.res_sync();
        self.resources.stop_all();
        self.res_apply(now)
    }
}

#[cfg(all(test, feature = "scripts"))]
mod tests {
    use std::net::SocketAddr;
    use std::time::Instant;

    use vicelink_luau::client::{ClientAction, ClientHost, ClientWorld};
    use vicelink_mp_proto::{EventPayload, Hello, MP_VERSION, Packet, Payload, ReliableEvent, ReliableEventsMsg, caps};

    use crate::Config;
    use crate::server::{Datagram, Server};
    use crate::session_events::{SessionEvent, decode_session_event};

    fn addr(n: u8) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], 32_000 + u16::from(n)))
    }

    fn hello(n: u8, name: &str, caps: u32) -> Vec<u8> {
        let h = Hello { nonce: u32::from(n), mp_version: MP_VERSION.into(), player_name: name.into(), caps, host_key: None, password: String::new() };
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

    fn resource_lines(out: &[Datagram], n: u8) -> Vec<String> {
        events_for(out, n).iter().filter_map(decode_session_event).filter_map(|e| if let SessionEvent::ResourceLine(l) = e { Some(l) } else { None }).collect()
    }

    /// A script sets the clock and weather: everyone gets them from the server (sender 0), a
    /// late joiner too, the clock moves on, and `world.get` answers what was set.
    #[test]
    fn scripts_own_the_clock_and_weather_on_a_dedicated_server() {
        use vicelink_mp_proto::wflag;
        let dir = std::env::temp_dir().join(format!("vl_res_world_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let res = dir.join("resources").join("sky");
        std::fs::create_dir_all(&res).unwrap();
        std::fs::write(res.join("resource.toml"), "server_scripts = [\"s.luau\"]\n").unwrap();
        std::fs::write(
            res.join("s.luau"),
            "register_command(\"night\", function() assert(world.set_time(22, 30)); assert(world.set_weather(40)); \
             local ok, why = world.set_time(25); assert(not ok and why); \
             local w = world.get(); assert(w.hour == 22 and w.minute == 30 and w.weather == 40 and w.cycle) end)",
        )
        .unwrap();
        let t0 = Instant::now();
        let mut srv = Server::new(Config { resources_dir: Some(dir.join("resources")), ..Config::default() }, t0);
        let _ = srv.on_datagram(addr(1), &hello(1, "Ana", caps::ALL_V3), t0);
        let out = srv.console_command("night", t0);
        let worlds = |out: &[Datagram], n: u8| -> Vec<vicelink_mp_proto::WorldState> {
            events_for(out, n).into_iter().filter(|e| e.sender_id == 0).filter_map(|e| if let EventPayload::World(w) = e.payload { Some(w) } else { None }).collect()
        };
        let w = worlds(&out, 1);
        let w = &w[w.len() - 1..];
        assert_eq!((w[0].hour, w[0].minute, w[0].weather), (22, 30, 40), "Ana got the server's world: {w:?}");
        assert_eq!(w[0].flags & (wflag::APPLY_TIME | wflag::APPLY_WEATHER), wflag::APPLY_TIME | wflag::APPLY_WEATHER);
        // Ten game minutes later Ben joins and gets the time as it is then.
        let t1 = t0 + super::super::SCRIPT_MINUTE * 10;
        let out_ben = srv.on_datagram(addr(2), &hello(2, "Ben", caps::ALL_V3), t1);
        let w = worlds(&out_ben, 2);
        assert_eq!((w[0].hour, w[0].minute, w[0].weather), (22, 40, 40), "{w:?}");
        // Every SCRIPT_WORLD_EVERY it goes out again so clocks agree.
        let out = srv.tick(t0 + super::super::SCRIPT_WORLD_EVERY + std::time::Duration::from_millis(1));
        assert!(!worlds(&out, 1).is_empty(), "sent again");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn players_get_client_scripts_and_their_lines_stay_on_the_server() {
        let dir = std::env::temp_dir().join(format!("vl_res_hooks_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let res = dir.join("resources").join("echo");
        std::fs::create_dir_all(&res).unwrap();
        std::fs::write(res.join("resource.toml"), "server_scripts = [\"s.luau\"]\nclient_scripts = [\"c.luau\"]\n").unwrap();
        std::fs::write(res.join("s.luau"), "net.on(\"echo:ask\", function(src) net.emit(src, \"echo:back\", player(src).name) end)").unwrap();
        std::fs::write(res.join("c.luau"), "net.on(\"echo:back\", function(n) ui.notify(\"hi \" .. n) end)").unwrap();
        let t0 = Instant::now();
        let mut srv = Server::new(Config { resources_dir: Some(dir.join("resources")), ..Config::default() }, t0);
        // Ana's mod runs scripts (the chat-line way: no file fetching); Ben's is older.
        let out_ana = srv.on_datagram(addr(1), &hello(1, "Ana", caps::ALL_V3 & !caps::CONTENT), t0);
        let out_ben = srv.on_datagram(addr(2), &hello(2, "Ben", caps::ALL_V3 & !caps::RESOURCES), t0);
        let lines = resource_lines(&out_ana, 1);
        assert!(!lines.is_empty(), "Ana gets echo's client part");
        assert!(resource_lines(&out_ben, 2).is_empty() && resource_lines(&out_ana, 2).is_empty(), "Ben gets no lines he would show as chat");
        let mut client = ClientHost::new(|_| {});
        client.set_world(ClientWorld { me: Some((u32::from(srv.clients[0].id), "Ana".into())), ..Default::default() });
        for l in &lines {
            client.on_line(l, t0);
        }
        assert_eq!(client.names(), ["echo"]);
        // Ana's game asks; the line is never relayed to Ben; the answer comes back to Ana.
        let out = srv.on_datagram(addr(1), &chat(2, 0, &format!("{}1:0/1:{}", super::TO_SERVER, r#"{"e":"echo:ask","a":[]}"#)), t0);
        assert!(events_for(&out, 2).is_empty(), "nothing relayed");
        for l in resource_lines(&out, 1) {
            client.on_line(&l, t0);
        }
        assert_eq!(client.take_actions(), [ClientAction::Notify { text: "hi Ana".into(), ms: 4000 }]);
        // The console sees and restarts it.
        srv.console_command("resources", t0);
        assert!(srv.take_console_out().iter().any(|l| l.starts_with("echo: running")));
        let out = srv.console_command("restart echo", t0);
        assert!(srv.take_console_out().iter().any(|l| l.starts_with("Restarted echo")));
        assert!(!resource_lines(&out, 1).is_empty(), "Ana gets the new copy at once");
        srv.console_command("stop echo", t0);
        assert_eq!(srv.take_console_out(), ["Stopped echo"]);
        assert_eq!(super::TO_SERVER, vicelink_luau::client::TO_SERVER);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
