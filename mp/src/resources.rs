// SPDX-License-Identifier: GPL-3.0-or-later
//! The game's side of SixM-style resources (docs/MODDING.md): the Luau client scripts a server
//! sends run here, in [`vicelink_luau::client::ClientHost`] (SixM's sandbox: no files, no
//! network, 64 MiB and 100 ms a call). The host lives on the game thread (the session driver's
//! tick); what it sends to the server waits in an outbox the runtime thread sends, like the
//! join gate's answers.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::sync::Mutex;
use std::time::Instant;

use vicelink_luau::client::{ClientAction, ClientHost, ClientPlayer, ClientWorld};
use vicelink_mp_server::SessionEvent;

use crate::logger::LogHandle;

thread_local! {
    static HOST: RefCell<Option<ClientHost>> = const { RefCell::new(None) };
}

/// Lines for the server (`$VLMP:XC:...`), sent by the runtime thread.
static OUTBOX: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// `/commands` typed in chat that a running resource registered, for the game thread.
static TYPED: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// The running resources' command names, so the chat thread can tell them from server commands.
static COMMANDS: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
/// The most typed commands kept for the next frame.
const MOST_TYPED: usize = 32;

fn with<R>(log: Option<&LogHandle>, f: impl FnOnce(&mut ClientHost) -> R) -> R {
    HOST.with(|h| {
        let mut h = h.borrow_mut();
        let host = h.get_or_insert_with(|| {
            let log = log.cloned();
            ClientHost::new(move |line| {
                if let Some(l) = log.as_ref() {
                    l.info(line);
                }
            })
        });
        f(host)
    })
}

/// A server event for resources: `true` when it was a resource line (nothing else to do).
/// A server notice line is also told to resources (`server_notice`), and handled as before.
pub fn on_notice(ev: &SessionEvent, log: Option<&LogHandle>, now: Instant) -> bool {
    match ev {
        SessionEvent::ResourceLine(line) => {
            with(log, |h| h.on_line(line, now));
            true
        }
        SessionEvent::Info { text } => {
            HOST.with(|h| {
                if let Some(h) = h.borrow_mut().as_mut() {
                    h.fire("server_notice", &[vicelink_luau::Json::from(text.as_str())]);
                }
            });
            false
        }
        _ => false,
    }
}

/// A player came into (or left) our session: `player_joined` / `player_left`.
pub fn on_player(joined: bool, id: u16, name: &str) {
    HOST.with(|h| {
        if let Some(h) = h.borrow_mut().as_mut() {
            let p = vicelink_luau::serde_json::json!({ "id": id, "name": name });
            h.fire(if joined { "player_joined" } else { "player_left" }, &[p]);
        }
    });
}

/// Once a frame on the game thread, while connected: typed commands, `tick`, timers, and what
/// the scripts asked for.
pub fn tick(me: Option<(u16, String)>, players: Vec<(u16, String)>, latency_ms: Option<u32>, now: Instant) {
    HOST.with(|h| {
        let mut h = h.borrow_mut();
        let Some(host) = h.as_mut() else { return };
        if host.names().is_empty() && !host.has_waiting() {
            return;
        }
        host.set_world(ClientWorld {
            me: me.map(|(id, n)| (u32::from(id), n)),
            // shortcut: positions of ourselves and others are not given to client scripts yet (`player(id).pos` is nil); upgrade from the sync modules' latest copies.
            players: players.into_iter().map(|(id, name)| ClientPlayer { id: u32::from(id), name, pos: None }).collect(),
            latency_ms,
            // shortcut: `teleport.busy()` is false while a sky-camera move runs (its state is private to sync/sky_camera.rs); upgrade with a getter there.
            ..Default::default()
        });
        let typed = std::mem::take(&mut *TYPED.lock().unwrap_or_else(|e| e.into_inner()));
        for line in typed {
            host.command(&line);
        }
        host.tick(now);
        for a in host.take_actions() {
            match a {
                ClientAction::Notify { text, .. } => crate::toasts::push(crate::toasts::ToastKind::Info, text, now),
                ClientAction::Teleport { pos, ground } => crate::sync::sky_camera::request_travel(pos, "a script's place".into(), ground),
                ClientAction::Send(line) => OUTBOX.lock().unwrap_or_else(|e| e.into_inner()).push(line),
                ClientAction::Fetch(req) => crate::content::add_job(req, now),
            }
        }
        let (ready, refused) = crate::content::take_ready();
        for (name, files) in ready {
            if let Err(e) = host.provide(&name, files) {
                crate::toasts::push(crate::toasts::ToastKind::Info, format!("{name} did not start: {e}"), now);
            }
        }
        for (name, why) in refused {
            host.refuse(&name, &why);
        }
        *COMMANDS.lock().unwrap_or_else(|e| e.into_inner()) = host.command_names();
    });
}

/// We left the server: every resource stops (it gets `resource_stopping`).
pub fn stop_all() {
    HOST.with(|h| {
        if let Some(host) = h.borrow_mut().as_mut()
            && !host.names().is_empty()
        {
            host.stop_all();
            COMMANDS.lock().unwrap_or_else(|e| e.into_inner()).clear();
            OUTBOX.lock().unwrap_or_else(|e| e.into_inner()).clear();
        }
    });
}

/// Chat thread: `/name ...` is a running resource's own command; it runs on the next frame.
pub fn take_typed_command(line: &str) -> bool {
    let Some(name) = line.trim().strip_prefix('/').and_then(|l| l.split_whitespace().next()) else { return false };
    if !COMMANDS.lock().unwrap_or_else(|e| e.into_inner()).contains(&name.to_lowercase()) {
        return false;
    }
    let mut t = TYPED.lock().unwrap_or_else(|e| e.into_inner());
    if t.len() < MOST_TYPED {
        t.push(line.trim().to_owned());
    }
    true
}

/// Lines to send to the server now.
pub fn take_outbox() -> Vec<String> {
    std::mem::take(&mut *OUTBOX.lock().unwrap_or_else(|e| e.into_inner()))
}
