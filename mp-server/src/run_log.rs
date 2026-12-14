// SPDX-License-Identifier: GPL-3.0-or-later
//! What a server run writes about itself: the start header (versions, machine, settings with
//! secrets hidden), the slow-pass warnings, and the summary at stop.

use std::time::{Duration, Instant};

use vicelink_diag::{SERVER, codes};

use crate::config::Config;
use crate::logging::Logger;

/// A loop pass (one packet, one maintenance tick, one console command) this slow is logged.
pub const SLOW_PASS: Duration = Duration::from_millis(50);
/// At most one slow-pass warning this often (the others are counted in it).
const SLOW_WARN_EVERY: Duration = Duration::from_secs(10);

fn set_or_empty(s: &str) -> &'static str {
    if s.is_empty() { "(empty)" } else { "<hidden>" }
}

fn path_set<T>(p: &Option<T>) -> &'static str {
    if p.is_some() { "set" } else { "not set" }
}

/// Every setting, with passwords, tokens, addresses and paths hidden.
pub fn config_snapshot(c: &Config) -> String {
    let lines = [
        format!("name = {}", c.name),
        format!("host_name = {}", c.host_name.as_deref().unwrap_or("(first player)")),
        format!("port = {}", c.port),
        format!("max_players = {}", c.max_players),
        format!("public = {}", c.public),
        format!("tick_hz = player {} / vehicle {} / traffic {}", c.player_tick_hz, c.vehicle_tick_hz, c.traffic_tick_hz),
        format!("timeout = {:?}, ping every {:?}, roster every {:?}", c.timeout, c.ping_interval, c.roster_interval),
        format!("caps = server {:#x}, required {:#x}", c.server_caps, c.required_caps),
        format!("strict_mp_version = {}", c.strict_mp_version),
        format!("password = {}", set_or_empty(&c.password)),
        format!("admin_password = {}", set_or_empty(&c.admin_password)),
        format!("require_character = {}", c.require_character),
        format!("spawn_points = {}", c.spawn_points.len()),
        format!("nearby_chat_m = {}, voice_range_m = {}", c.nearby_chat_m, c.voice_range_m),
        format!("npc_sync = {}, coop = {}", c.npc_sync, c.coop),
        format!(
            "duel = {} (first to {}, arena {} m, {} min, own weapons {}, loadout {})",
            c.duel, c.duel_first_to, c.duel_arena_m, c.duel_minutes, c.duel_own_weapons, c.duel_loadout.len()
        ),
        format!("teleport = {:?}", c.teleport),
        format!("accounts_url = {}", if c.accounts_url.is_empty() { "(none)" } else { &c.accounts_url }),
        format!("server_accounts = {} ({:?}), rules_file = {}", c.server_accounts, c.account_approval, path_set(&c.rules_file)),
        format!("bans_file = {}, economy_file = {}", path_set(&c.bans_file), path_set(&c.economy_file)),
        format!("tunnel = {}, ws_bridge = {}, ws_port = {}, upnp = {}", c.tunnel, c.ws_bridge, c.ws_port, c.upnp),
        format!("tunnel_token = {}, tunnel_url = {}", set_or_empty(&c.tunnel_token), set_or_empty(&c.tunnel_url)),
        format!("max_relay_distance_m = {:?}, relay_filter = {}", c.max_relay_distance_m, c.relay_filter.is_some()),
        format!("log_days = {}", c.log_days),
    ];
    lines.join("\n")
}

/// The start header: versions, machine, settings.
pub fn start_header(c: &Config, port: u16) -> String {
    let mut s = String::from("==== Vice Link server start ====\n");
    s.push_str(&format!(
        "  Vice Link server {} (build {}, proto v{}), UDP port {port}\n",
        vicelink_mp_proto::MP_VERSION,
        vicelink_diag::BUILD,
        vicelink_mp_proto::PROTO_VERSION
    ));
    s.push_str(&format!("  OS: {}\n", vicelink_diag::sysinfo::os_line()));
    s.push_str(&format!("  CPU: {}\n", vicelink_diag::sysinfo::cpu_line()));
    s.push_str(&format!("  RAM: {}\n", vicelink_diag::sysinfo::ram_line()));
    s.push_str("  settings (secrets hidden):\n");
    for l in config_snapshot(c).lines() {
        s.push_str("    ");
        s.push_str(l);
        s.push('\n');
    }
    s.push_str("==== end of start header ====");
    s
}

/// Times loop passes of the server thread and warns about slow ones.
pub struct PassTimer {
    next_warn: Instant,
    held: u32,
}

impl Default for PassTimer {
    fn default() -> Self {
        Self { next_warn: Instant::now(), held: 0 }
    }
}

impl PassTimer {
    /// Runs one loop pass `f` as the step `name` (`arg`: e.g. the packet type) and warns when slow.
    pub fn time<T>(&mut self, log: &Logger, name: &'static str, arg: u64, f: impl FnOnce() -> T) -> T {
        let since = SERVER.events();
        let start = Instant::now();
        let r = {
            let _s = SERVER.quiet_n(name, arg);
            f()
        };
        self.done(log, name, arg, start, since);
        r
    }

    /// After a pass `what` (with `arg`) that started at `start` with breadcrumb count `since`.
    fn done(&mut self, log: &Logger, what: &str, arg: u64, start: Instant, since: u64) {
        let took = start.elapsed();
        if took < SLOW_PASS {
            return;
        }
        let now = Instant::now();
        if now < self.next_warn {
            self.held += 1;
            return;
        }
        self.next_warn = now + SLOW_WARN_EVERY;
        let parts = SERVER.slowest_since(since, 4);
        let held = std::mem::take(&mut self.held);
        log.warn(format!(
            "[{}] slow server pass: {what}{} took {:.0} ms{}{}",
            codes::SLOW_SERVER_TICK,
            if arg != 0 { format!(" #{arg:#x}") } else { String::new() },
            took.as_secs_f64() * 1000.0,
            if parts.is_empty() { String::new() } else { format!(" (slowest parts: {parts})") },
            if held > 0 { format!("; {held} more slow passes since the last warning") } else { String::new() }
        ));
    }
}

/// The summary at stop: the run's counts plus the loop's slow passes and stalls.
pub fn summary(log: &Logger, stop_reason: &str) -> String {
    let tally = log.take_tally(Some(&SERVER));
    tally.summary("Server run summary", Instant::now(), Some(&SERVER), &[("stopped", stop_reason.to_owned())])
}

/// Starts the server loop's hang watcher; it ends when `stop` is set.
pub fn start_watcher(log: &Logger, stop: std::sync::Arc<std::sync::atomic::AtomicBool>) -> Option<std::thread::JoinHandle<()>> {
    use vicelink_diag::watch::{self, Level, WatchCfg};
    let cfg = WatchCfg { label: "server loop", stuck: codes::HANG_SERVER, idle: codes::HANG_SERVER, idle_from: Duration::from_secs(2) };
    let log2 = log.clone();
    let stop_now = move || stop.load(std::sync::atomic::Ordering::Relaxed);
    match watch::spawn(&SERVER, cfg, stop_now, move |level, line| match level {
        Level::Warn => log2.warn(line),
        Level::Info => log2.info(line),
    }) {
        Ok(h) => Some(h),
        Err(e) => {
            log.warn(format!("hang watcher not started: {e}"));
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_slow_pass_is_warned_with_its_slowest_part() {
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let s2 = seen.clone();
        let log = Logger::with_callback(move |_, m| s2.lock().unwrap().push(m.to_owned()));
        let mut timer = PassTimer::default();
        timer.time(&log, "srv.tick", 0, || {
            let _s = SERVER.step("srv.test_slow_part");
            std::thread::sleep(SLOW_PASS + Duration::from_millis(5));
        });
        timer.time(&log, "srv.tick", 0, || std::thread::sleep(SLOW_PASS));
        let lines = seen.lock().unwrap().clone();
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].starts_with("[VL-HANG-004] slow server pass: srv.tick took"), "{}", lines[0]);
        assert!(lines[0].contains("slowest parts: srv.test_slow_part"), "{}", lines[0]);
    }

    #[test]
    fn header_and_summary_never_show_secrets() {
        let cfg = Config {
            password: "join-secret-1".into(),
            admin_password: "admin-secret-2".into(),
            tunnel_token: "token-secret-3".into(),
            tunnel_url: "https://secret-4.example".into(),
            bans_file: Some(r"C:\Users\Owner\bans.txt".into()),
            ..Config::default()
        };
        let h = start_header(&cfg, 27460);
        assert!(h.contains(vicelink_mp_proto::MP_VERSION) && h.contains("UDP port 27460"), "{h}");
        assert!(h.contains("password = <hidden>") && h.contains("bans_file = set"), "{h}");
        let log = Logger::new();
        log.tally(|t| {
            t.player("Alex");
            t.bump("refused VL-NET-003 (from 203.0.113.9:5000)");
        });
        let s = summary(&log, "stop command");
        assert!(s.contains("players seen: 1 (Alex)") && s.contains("stopped: stop command"), "{s}");
        for text in [&h, &s] {
            for secret in ["join-secret-1", "admin-secret-2", "token-secret-3", "secret-4", "Owner", "203.0.113.9"] {
                assert!(!text.contains(secret), "{secret} leaked:\n{text}");
            }
        }
    }
}
