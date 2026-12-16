// SPDX-License-Identifier: GPL-3.0-or-later
//! Standalone dedicated server executable `vicelink-mp-server` for GotTwoApples MP v3.
//!
//! Logs to `stdout` and to a daily file in `logs/` next to the INI. Supports both CLI flags and
//! an optional `vicelink-mp-server.ini` configuration file beside the executable. The console
//! (stdin, or lines dropped into `console.cmd` next to the INI) runs every owner command.

use std::io::BufRead;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use vicelink_mp_proto::{MP_VERSION, PROTO_VERSION};
use vicelink_mp_server::config::{self, Config};
use vicelink_mp_server::heartbeat::{
    Heartbeat, HeartbeatConfig, IDENTITY_FILE_NAME, Identity, ListingAddress, ListingDetails, parse_master_url,
    parse_public_address, read_icon,
};
use vicelink_mp_server::logging::DailyFileLog;
use vicelink_mp_server::server::CONSOLE_SERVER_COMMANDS;
use vicelink_mp_server::{EXIT_RESTART, ExitKind, LogLevel, Logger, ServerHandle, local_addresses, start, tunnel};

mod update;

/// Lines written to this file (next to the INI) run as console commands, then it is deleted.
/// Each line ends with a line break (`echo "say hi" > console.cmd`).
const COMMAND_FILE_NAME: &str = "console.cmd";

const USAGE: &str = "\
vicelink-server: Vice Link dedicated server

Usage:
  vicelink-server [OPTIONS]          run the server
  vicelink-server update [OPTIONS]   install the newest signed release safely (--help for more)
  vicelink-server gen-password       print a strong random password for server.ini
  vicelink-server new-config <FILE> [key=value ...]
                                     write a new settings file (the default one with these
                                     settings filled in); never overwrites
  vicelink-server pkg new <FOLDER>   make a starter package (package.toml and two scripts)
  vicelink-server pkg check <FOLDER> read a package the way the server will, and say what is wrong

Options:
  --config, -c <FILE>        Path to INI config file (default: vicelink-mp-server.ini next to exe;
                             a given path is created with defaults if missing). Its folder also
                             holds bans.txt, economy.txt, players.txt, staff.txt,
                             audit.txt, reports.txt, server.id, logs/ and backups/
  --port, -p <PORT>          UDP port to listen on (default: 27460)
  --name, -n <NAME>          Public server name
  --host-name <NAME>         Fixed host player display name
  --max-players, -m <N>      Maximum players (1..=200, default: 8)
  --public / --private       Advertise server as public or private in INFO queries
  --tunnel / --no-tunnel     Ignored: a dedicated server is plain UDP (the tunnel is only for
                             Host a Free Roam Game in the game)
  --cloudflared <PATH>       Explicit path to cloudflared binary
  --upnp / --no-upnp         Enable or disable optional UPnP UDP port mapping
  --master-url <URL>         Server list to announce to when public, e.g.
                             https://vicelink.vicelink-mp.workers.dev (https uses curl off Windows)
  --public-address <IP:PORT> Address players connect to, sent to the server list (direct UDP only)
  --check-config             Check the settings (passwords, server list) and exit: 0 = OK
  --version, -V              Print the version and exit
  --help, -h                 Show this help message

Environment variables (overridden by flags): MP_NAME, MP_HOST_NAME, MP_PORT, MP_MAX_PLAYERS,
  MP_PUBLIC, MP_MASTER_URL, MP_PUBLIC_ADDRESS.

Console commands while running: type 'help' (also read from console.cmd next to the INI).";

const CONSOLE_HELP: &str = "\
Console (runs as the owner and can do everything, also to owners; no /login):
  status | players | who | invite | help
  say <text> | announce <text>
  <player> = name, player number (17 or No.17) or #session id
  kick <player> [reason]
  ban <player|number|name> [30m|2h|7d|2w|perm] [reason]   (no time = permanent)
  unban <name|number|#ban id> | bans
  player <number>   (who has that player number here, their role and ban)
  mute <player> [10m|2h|1d] [reason] | unmute <player>   (memory only: a restart lifts mutes)
  pinfo <player>   (ping, time here, kills/deaths, money)
  staff | staff add <player|number> <owner|admin|moderator|helper> | staff remove <player|number>
  staff perms <player|number> +ban -kick   (permissions: kick ban ban_perm unban tp bring invisible
    noclip spectate economy see_inventory announce rules staff logs update server_control mute accounts)
  rules | rules add <line> | rules remove <n> | rules clear | rules reload   (rules.txt: every player
    agrees on their first join and after a change; no answer in 5 min = kicked)
  accounts | accounts approve|deny|allow|remove <name>   (server_accounts = true: join requests,
    whitelist; passwords are Argon2id hashes in server_accounts.txt)
  audit [n] | undo <audit id> | reports [n]
  password <new> | password off   (join password, saved to server.ini; private = true needs one)
  money <player> | inv <player> | give/take <player> cash|bank <amount> | give/take <player> weapon <name>
  save | backup | perf   (perf: load since the last perf: packets, bytes, tick times, CPU)
  scripts | scripts reload | scripts off <name>   (owner scripts, docs/SCRIPTING.md)
  resources | start <name> | stop <name> | restart <name>   (SixM-style resources in resources/,
    docs/MODDING.md; restart sends players the new scripts at once; a resource's own commands too)
  sendlogs [note]   (encrypted report for the Vice Link team in reports/; nothing is uploaded)
  mods | mods on <name> | mods off <name>   (scripts start/stop at once; listed mods need a restart)
  restart [seconds] [reason]   (countdown for every player, save, backup, then exit code 75:
    Docker, systemd and run-server.cmd start it again; default 60 s, at most 3600)
  shutdown [seconds] [reason]   (the same, then exit 0 and stay stopped; refused in Docker:
    there use docker compose stop on the host)
  cancel   (stops a restart, shutdown or update countdown)
  update-notice <seconds> <reason>   (countdown for every player, then a clean restart)
  update-cancel | stop   (stop: at once, no countdown)";

/// The server-list page from `server.ini` (0.20.0). A direct server cannot hide its ip:port
/// (players need it), so `show_address = false` without a tunnel stops the start.
fn listing_details(cfg: &Config, data_dir: &Path, public_addr: Option<SocketAddr>, log: &Logger) -> ListingDetails {
    let l = &cfg.listing;
    let show = l.show_address.unwrap_or(!cfg.tunnel);
    if !show && !cfg.tunnel {
        eprintln!("show_address = false needs tunnel = true: without a tunnel the ip:port is how players join");
        std::process::exit(2);
    }
    let direct_address = match (cfg.tunnel && show, public_addr) {
        (true, Some(a)) => {
            log.info(format!("Server list: also showing the direct address {a} (show_address = true)"));
            Some(a)
        }
        (true, None) => {
            log.warn("show_address = true with a tunnel needs --public-address <ip:port>: only the tunnel link is listed");
            None
        }
        _ => None,
    };
    let icon = l.icon.as_ref().map(|p| if p.is_relative() { data_dir.join(p) } else { p.clone() });
    if let Some(path) = &icon {
        match read_icon(path) {
            Ok((bytes, kind, _)) => log.info(format!("Server list: icon {} ({kind}, {} bytes)", path.display(), bytes.len())),
            Err(e) => log.warn(format!("Server list: icon: {e} (fix the file; it is checked again with every heartbeat)")),
        }
    }
    ListingDetails {
        description: l.description.clone(),
        tags: l.tags.clone(),
        website: l.website.clone(),
        mods: l.mods.clone(),
        direct_address,
        caps: cfg.advertised_caps(),
        requires_account: false,
        icon,
        server_key: None, // known once the server has started
    }
}

fn main() {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    match argv.first().map(String::as_str) {
        Some("update") => std::process::exit(update::run(&argv[1..])),
        Some("gen-password") => {
            println!("{}", gen_password());
            return;
        }
        Some("new-config") => std::process::exit(new_config(&argv[1..])),
        Some("pkg") => std::process::exit(pkg(&argv[1..])),
        _ => {}
    }
    let mut check_only = false;
    let mut ini_path: Option<PathBuf> = None;
    let mut overrides: Vec<(&'static str, String)> = Vec::new();
    let env = |k: &str| std::env::var(k).ok().map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
    for (var, key) in [
        ("MP_NAME", "name"),
        ("MP_HOST_NAME", "host_name"),
        ("MP_PORT", "port"),
        ("MP_MAX_PLAYERS", "max_players"),
        ("MP_PUBLIC", "public"),
    ] {
        if let Some(v) = env(var) {
            overrides.push((key, v));
        }
    }
    let mut master_url = env("MP_MASTER_URL");
    let mut public_address = env("MP_PUBLIC_ADDRESS");

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut take_val = |what: &str| {
            args.next().unwrap_or_else(|| {
                eprintln!("{arg} requires {what}\n\n{USAGE}");
                std::process::exit(2);
            })
        };
        match arg.as_str() {
            "--config" | "-c" => ini_path = Some(PathBuf::from(take_val("a file path"))),
            "--port" | "-p" => overrides.push(("port", take_val("a port number"))),
            "--name" | "-n" => overrides.push(("name", take_val("a server name"))),
            "--host-name" => overrides.push(("host_name", take_val("a host name"))),
            "--max-players" | "-m" => overrides.push(("max_players", take_val("a player count"))),
            "--public" => overrides.push(("public", "true".into())),
            "--private" => overrides.push(("public", "false".into())),
            "--tunnel" => overrides.push(("tunnel", "true".into())),
            "--no-tunnel" => overrides.push(("tunnel", "false".into())),
            "--cloudflared" => overrides.push(("cloudflared", take_val("a binary path"))),
            "--upnp" => overrides.push(("upnp", "true".into())),
            "--no-upnp" => overrides.push(("upnp", "false".into())),
            "--master-url" => master_url = Some(take_val("a URL")),
            "--public-address" => public_address = Some(take_val("an ip:port")),
            "--check-config" => check_only = true,
            "--version" | "-V" => {
                println!("vicelink-server {}", env!("CARGO_PKG_VERSION"));
                return;
            }
            "--help" | "-h" | "/?" => {
                println!("{USAGE}");
                return;
            }
            other => {
                eprintln!("Unknown option: {other}\n\n{USAGE}");
                std::process::exit(2);
            }
        }
    }

    let explicit_ini = ini_path.is_some();
    let ini = ini_path.unwrap_or_else(config::default_ini_path);
    if check_only && explicit_ini && !ini.is_file() {
        eprintln!("[ERROR] {} does not exist", ini.display());
        std::process::exit(2);
    }
    let data_dir = ini.parent().filter(|p| !p.as_os_str().is_empty()).map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    let (mut cfg, problems) = if ini.is_file() || explicit_ini {
        if !ini.is_file() {
            println!("[INFO] Writing default settings to {}", ini.display());
        }
        Config::load_or_create(&ini)
    } else {
        (Config::default(), Vec::new())
    };
    for p in problems {
        println!("[WARN] {}: {p} (ignored)", ini.display());
    }

    // What starts this server again after `restart` (set by the compose file, the systemd unit
    // and run-server.cmd).
    cfg.supervisor = env("VICELINK_SUPERVISOR").unwrap_or_default();
    for (k, v) in overrides {
        if let Err(e) = cfg.set(k, &v) {
            eprintln!("Invalid option {k}: {e}");
            std::process::exit(2);
        }
    }

    // A dedicated server is reachable by anyone: weak passwords are refused, not warned about.
    let weak = cfg.weak_passwords();
    if !weak.is_empty() {
        for w in &weak {
            eprintln!("[ERROR] {}: {w}", ini.display());
        }
        eprintln!(
            "The server did not start. Put a strong password in {} (make one with: vicelink-server gen-password), \
             or leave it blank to have none, then start again.",
            ini.display()
        );
        std::process::exit(2);
    }
    // Phase 1 rules (a private server needs a join password), here too so --check-config sees them.
    if let Err(e) = cfg.check_start() {
        eprintln!("[ERROR] {}: {e}", ini.display());
        std::process::exit(2);
    }
    // 0.24.0: a dedicated server is plain UDP only. The tunnel carries the game over TCP (one lost
    // packet holds up the ones after it), so it stays for hosting from the game alone.
    let tunnel_ignored = cfg.tunnel;
    if cfg.tunnel {
        eprintln!(
            "[WARN] tunnel = true is ignored: a dedicated server uses plain UDP. Forward UDP {} on the router \
             (or use a VPS); to host without a router change, use Host a Free Roam Game in the game.",
            cfg.port
        );
        cfg.tunnel = false;
    }
    let target = listing_target(cfg.public, cfg.tunnel, master_url.as_deref(), public_address.as_deref()).unwrap_or_else(|e| {
        eprintln!("{e}");
        std::process::exit(2);
    });
    if check_only {
        println!(
            "Config OK: vicelink-server {} | \"{}\" | UDP port {} | up to {} players | {}",
            env!("CARGO_PKG_VERSION"),
            cfg.name,
            cfg.port,
            cfg.max_players,
            if target.is_some() { "listed in the server browser" } else { "not listed" }
        );
        return;
    }

    let file_log = if cfg.log_days > 0 {
        match DailyFileLog::new(&data_dir.join("logs"), cfg.log_days) {
            Ok(f) => Some(Arc::new(f)),
            Err(e) => {
                println!("[WARN] cannot create {}: {e} (logging to the console only)", data_dir.join("logs").display());
                None
            }
        }
    } else {
        None
    };
    let file_log_poll = file_log.clone();
    cfg.logger = Logger::with_callback(move |level, msg| {
        if level != LogLevel::Debug {
            println!("[{}] {msg}", level.as_str());
            if let Some(f) = &file_log {
                f.write(level, msg);
            }
        }
    });
    let log = cfg.logger.clone();
    if tunnel_ignored {
        log.warn("tunnel = true in server.ini was ignored: a dedicated server uses plain UDP".to_owned());
    }
    // 0.20.0 encryption: `server.key` lives in this folder even when there is no server.ini yet.
    if cfg.data_dir.is_none() {
        cfg.data_dir = Some(data_dir.clone());
    }

    if cfg.accounts_url.is_empty()
        && let Some(url) = master_url.as_deref().filter(|u| u.trim().starts_with("https://"))
    {
        cfg.accounts_url = url.trim().trim_end_matches('/').to_owned();
    }
    if cfg.server_accounts {
        log.info("Server accounts are on: players sign in with this server's own accounts (Fluxer sign-ins are not used)");
    } else if !cfg.accounts_url.is_empty() {
        log.info(format!("Fluxer sign-ins are checked with {}", cfg.accounts_url));
    }

    if cfg.tunnel && cfg.tunnel_url_file.is_none() {
        let url_file = ini
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(|p| p.join(tunnel::TUNNEL_URL_FILE_NAME))
            .unwrap_or_else(|| PathBuf::from(tunnel::TUNNEL_URL_FILE_NAME));
        cfg.tunnel_url_file = Some(url_file);
    }

    // Server-list heartbeat settings are checked before starting so mistakes fail fast.
    shutdown::install();
    let public_addr = public_address.as_deref().and_then(|a| parse_public_address(a).ok());
    let facts = JoinFacts {
        admins: !cfg.admin_password.is_empty(),
        strict_version: cfg.strict_mp_version,
        accounts: !cfg.accounts_url.is_empty(),
        server_accounts: cfg.server_accounts.then_some(cfg.account_approval),
        listed: cfg.public && master_url.is_some(),
        public_addr,
    };
    let supervisor = cfg.supervisor.clone();
    // For `sendlogs` (`backup` runs on the server thread with the same list).
    let saved_files = cfg.saved_files(&data_dir);
    let listing = match target {
        Some((master, address)) => {
            let identity = match Identity::load_or_create(&data_dir.join(IDENTITY_FILE_NAME)) {
                Ok((id, true)) => {
                    log.info(format!("Server list: new identity saved in {IDENTITY_FILE_NAME} (keep it private, back it up)"));
                    id
                }
                Ok((id, false)) => id,
                Err(e) => {
                    log.warn(format!("Server list: {e}; using a temporary identity for this run"));
                    Identity::random()
                }
            };
            let listing = listing_details(&cfg, &data_dir, public_addr, &log);
            Some(HeartbeatConfig { master, address, identity, listing })
        }
        None if cfg.public => {
            log.info("public = true but no master URL: not listed in the server browser");
            None
        }
        None => None,
    };

    let handle = match start(cfg) {
        Ok(h) => h,
        Err(e) => {
            log.error(format!("Failed to start Vice Link server: {e}"));
            std::process::exit(1);
        }
    };

    let info = handle.info();
    let (v4, v6) = handle.listening();
    let (lan4, pub6) = local_addresses();
    println!(
        "Vice Link v{MP_VERSION} (proto v{PROTO_VERSION}) server \"{}\" is ready.",
        info.name
    );
    println!("  Local UDP:   127.0.0.1:{}", info.port);
    if let (true, Some(ip)) = (v4, lan4) {
        println!("  LAN UDP:     {ip}:{}", info.port);
    }
    if let (true, Some(ip)) = (v6, pub6) {
        println!("  IPv6 UDP:    [{ip}]:{}", info.port);
    }
    if let Some(ws_port) = info.ws_port {
        println!("  WS bridge:   127.0.0.1:{ws_port}");
    }
    if info.uses_tunnel {
        println!("  Tunnel:      {}", handle.tunnel_status().describe());
    }
    let heartbeat = listing.map(|mut cfg| {
        cfg.listing.server_key = Some(handle.public_key());
        let hb_log = log.clone();
        Heartbeat::spawn(cfg, handle.info_reader(), move |line| hb_log.info(line))
    });
    println!("Type 'help' for commands, 'stop' to shut down.");

    let console = Console { handle: &handle, facts, lan4, data_dir: &data_dir, saved_files };
    let (tx, rx) = mpsc::channel::<String>();
    let _ = std::thread::Builder::new().name("console-stdin".into()).spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    let command_file = data_dir.join(COMMAND_FILE_NAME);
    let mut stdin_open = true;
    let mut next_file_check = Instant::now();
    let mut exit_code = 0;
    'run: loop {
        if let Some(f) = &file_log_poll {
            f.flush_repeats(false);
        }
        if shutdown::requested() {
            log.info("Stop signal received");
            break;
        }
        if handle.exit_requested() {
            break;
        }
        if !handle.is_running() {
            log.error("The server loop ended unexpectedly");
            exit_code = 1;
            break;
        }
        if Instant::now() >= next_file_check {
            next_file_check = Instant::now() + Duration::from_secs(1);
            for line in take_command_file(&command_file) {
                log.info(format!("[console] {COMMAND_FILE_NAME}: {}", loggable(&line)));
                if console.run(&line, &|reply| log.info(format!("[console] {reply}"))) {
                    break 'run;
                }
            }
        }
        if !stdin_open {
            std::thread::sleep(Duration::from_millis(250));
            continue;
        }
        match rx.recv_timeout(Duration::from_millis(250)) {
            Ok(line) => {
                if console.run(&line, &|reply| println!("{reply}")) {
                    break;
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                // No console (a service, or a container without stdin): keep serving.
                stdin_open = false;
                log.info(format!(
                    "Console input closed; running until stopped (a stop signal, or 'stop' in {COMMAND_FILE_NAME})"
                ));
            }
        }
    }

    let handle_exit = handle.exit_kind();
    log.info("Shutting down: saving, telling players, leaving the server list");
    for line in handle.console("save") {
        log.info(format!("[console] {line}"));
    }
    if let Err(e) = handle.stop() {
        log.error(format!("Error stopping server: {e}"));
        exit_code = 1;
    }
    if let Some(hb) = heartbeat {
        hb.stop();
    }
    if exit_code == 0 && handle_exit == Some(ExitKind::Restart) {
        exit_code = EXIT_RESTART;
        if supervisor.is_empty() {
            println!("Restart requested: start the server again (nothing here does it: see docs/HOSTING.md)");
        } else {
            log.info(format!("Restart requested: {supervisor} starts the server again (exit code {EXIT_RESTART})"));
        }
    }
    log.info(format!("Shut down cleanly (exit code {exit_code})"));
    if let Some(f) = &file_log_poll {
        f.flush_repeats(true);
    }
    std::process::exit(exit_code);
}

/// Where and how to announce the server in the server list, checked before anything starts so
/// mistakes fail fast; `None` when it is not listed.
fn listing_target(
    public: bool,
    tunnel: bool,
    master_url: Option<&str>,
    public_address: Option<&str>,
) -> Result<Option<(vicelink_mp_server::heartbeat::MasterUrl, ListingAddress)>, String> {
    let (true, Some(url)) = (public, master_url) else { return Ok(None) };
    let master = parse_master_url(url).map_err(|e| format!("Invalid master URL: {e}"))?;
    let address = if tunnel {
        ListingAddress::Tunnel
    } else {
        match public_address.map(parse_public_address) {
            Some(Ok(a)) => ListingAddress::Direct(a),
            Some(Err(e)) => return Err(format!("Invalid public address: {e}")),
            None => {
                return Err("public = true with a master URL needs --public-address <ip:port> \
                            (or MP_PUBLIC_ADDRESS): the address players should connect to"
                    .into());
            }
        }
    };
    Ok(Some((master, address)))
}

/// A strong random password (20 characters, never `;` `#` `=` or spaces, which the INI reads
/// specially), from the same random source as the server-list identity.
fn gen_password() -> String {
    const SET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789!@%^*-_+.?";
    let fair = 256 - 256 % SET.len(); // bytes past this would favour the first characters
    loop {
        let hex = vicelink_mp_server::heartbeat::random_hex(8);
        let pw: String = (0..hex.len() / 2)
            .filter_map(|i| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok())
            .filter(|b| usize::from(*b) < fair)
            .take(20)
            .map(|b| char::from(SET[usize::from(b) % SET.len()]))
            .collect();
        if pw.len() == 20 && config::password_weakness(&pw).is_none() {
            return pw;
        }
    }
}

/// `new-config <FILE> [key=value ...]`: the setup scripts' way to write server.ini.
/// `pkg new <folder>` / `pkg check <folder>` (0.24.0, the plan's C10 `vicelink-pkg`).
fn pkg(args: &[String]) -> i32 {
    let (Some(verb), Some(dir)) = (args.first(), args.get(1)) else {
        eprintln!("usage: vicelink-server pkg new <FOLDER> | pkg check <FOLDER>");
        return 2;
    };
    let dir = Path::new(dir);
    match verb.as_str() {
        "new" => match pkg_new(dir) {
            Ok(()) => {
                println!("Made {}: edit package.toml, then: vicelink-server pkg check {}", dir.display(), dir.display());
                0
            }
            Err(e) => {
                eprintln!("{e}");
                1
            }
        },
        "check" => pkg_check(dir),
        _ => {
            eprintln!("usage: vicelink-server pkg new <FOLDER> | pkg check <FOLDER>");
            2
        }
    }
}

fn pkg_new(dir: &Path) -> Result<(), String> {
    let name = dir.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    if !(1..=48).contains(&name.len()) || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
        return Err(format!("'{name}' is not a package name: 1-48 letters, digits, - or _"));
    }
    if dir.exists() {
        return Err(format!("{} is already there: nothing changed", dir.display()));
    }
    let files = [
        (
            "package.toml",
            format!(
                "name = \"{name}\"\nversion = \"0.1.0\"\ntitle = \"{name}\"\ndescription = \"\"\nserver_scripts = [\"server/main.luau\"]\nclient_scripts = [\"client/main.luau\"]\nfiles = []\n\n[client]\nui = [\"hud\"]\n"
            ),
        ),
        ("server/main.luau", format!("-- Runs on the server.\nregister_command(\"{name}\", function(src, args)\n    net.emit(src, \"{name}:hello\", \"hello from the server\")\nend)\n")),
        ("client/main.luau", format!("-- Runs in each player's game.\nnet.on(\"{name}:hello\", function(text)\n    ui.notify(text)\nend)\n")),
    ];
    for (path, text) in files {
        let p = dir.join(path);
        std::fs::create_dir_all(p.parent().unwrap_or(dir)).map_err(|e| format!("{}: {e}", p.display()))?;
        std::fs::write(&p, text).map_err(|e| format!("{}: {e}", p.display()))?;
    }
    Ok(())
}

#[cfg(feature = "scripts")]
fn pkg_check(dir: &Path) -> i32 {
    match vicelink_luau::manifest::read(dir) {
        Ok(r) => {
            println!(
                "OK: {} {} ({}), {} server scripts, {} client scripts, {} files for players ({} KiB){}",
                r.name,
                r.manifest.version,
                if r.is_package { "package.toml" } else { "resource.toml" },
                r.server.len(),
                r.client_scripts.len(),
                r.client_files.len(),
                r.client_bytes().div_ceil(1024),
                if r.fits_chat_lines() { "" } else { "; older mods (0.22) will not get it" }
            );
            0
        }
        Err(e) => {
            eprintln!("Not loadable: {e}");
            1
        }
    }
}

#[cfg(not(feature = "scripts"))]
fn pkg_check(_dir: &Path) -> i32 {
    eprintln!("this build has no script support");
    2
}

fn new_config(args: &[String]) -> i32 {
    let Some((file, settings)) = args.split_first() else {
        eprintln!("usage: vicelink-server new-config <FILE> [key=value ...]");
        return 2;
    };
    let path = Path::new(file);
    if path.exists() {
        eprintln!("{} exists: not overwritten (edit it, or move it away first)", path.display());
        return 1;
    }
    let mut pairs = Vec::new();
    for s in settings {
        let Some((k, v)) = s.split_once('=') else {
            eprintln!("{s}: expected key=value");
            return 2;
        };
        pairs.push((k, v));
    }
    let text = match config::default_ini_with(&pairs) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    let mut cfg = Config::default();
    let weak = [cfg.apply_ini(&text), cfg.weak_passwords()].concat();
    if !weak.is_empty() {
        eprintln!("{}", weak.join("\n"));
        return 2;
    }
    // Owner-only on Unix: it holds passwords.
    match vicelink_mp_server::fsutil::write_atomic(path, text.as_bytes()) {
        Ok(()) => {
            println!("Wrote {}", path.display());
            0
        }
        Err(e) => {
            eprintln!("cannot write {}: {e}", path.display());
            1
        }
    }
}

/// What `who` and `invite` say, fixed at start.
struct JoinFacts {
    admins: bool,
    strict_version: bool,
    accounts: bool,
    server_accounts: Option<vicelink_mp_server::config::AccountApproval>,
    listed: bool,
    public_addr: Option<SocketAddr>,
}

/// Where a console line goes.
#[derive(Debug, PartialEq, Eq)]
enum Route {
    Empty,
    Help,
    Status,
    Players,
    Who,
    Invite,
    SendLogs,
    Perf,
    Stop,
    /// Run on the server thread as admin ([`CONSOLE_SERVER_COMMANDS`], resources and their
    /// commands); the server answers an unknown one itself.
    Server,
}

fn route(line: &str) -> Route {
    let cmd = line.split_whitespace().next().unwrap_or("").to_ascii_lowercase();
    match cmd.as_str() {
        "" => Route::Empty,
        "help" | "?" => Route::Help,
        "status" => Route::Status,
        "players" | "list" => Route::Players,
        "who" => Route::Who,
        "invite" => Route::Invite,
        "sendlogs" => Route::SendLogs,
        "perf" => Route::Perf,
        // `stop <resource>` stops one resource; `stop` alone stops the server.
        "stop" if line.split_whitespace().nth(1).is_some() => Route::Server,
        "stop" | "quit" | "exit" => Route::Stop,
        "scripts" | "resources" | "refresh" | "start" | "ensure" => Route::Server,
        c if CONSOLE_SERVER_COMMANDS.contains(&c) => Route::Server,
        // A resource's own command (`register_command`); the server says when none has it.
        _ => Route::Server,
    }
}

/// The address a friend should type, and a note when it only works nearby.
fn invite_address(public: Option<SocketAddr>, tunnel_url: Option<String>, lan: Option<IpAddr>, port: u16) -> (String, &'static str) {
    if let Some(a) = public {
        (a.to_string(), "")
    } else if let Some(url) = tunnel_url {
        (url, "")
    } else if let Some(ip) = lan {
        (format!("{ip}:{port}"), " (only works on your own network: set --public-address or MP_PUBLIC_ADDRESS)")
    } else {
        (format!("127.0.0.1:{port}"), " (this machine only)")
    }
}

/// A console line as it may be logged: a new password is hidden.
fn loggable(line: &str) -> String {
    match line.split_once(char::is_whitespace) {
        Some((cmd, _)) if cmd.eq_ignore_ascii_case("password") => format!("{cmd} <hidden>"),
        _ => line.to_owned(),
    }
}

/// Reads and deletes the command file; its non-empty lines. A file not ending in a line break
/// is still being written and is left for the next look.
fn take_command_file(path: &Path) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(path) else { return Vec::new() };
    if !text.ends_with('\n') {
        return Vec::new();
    }
    let _ = std::fs::remove_file(path);
    text.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_owned).collect()
}

struct Console<'a> {
    handle: &'a ServerHandle,
    facts: JoinFacts,
    lan4: Option<IpAddr>,
    data_dir: &'a Path,
    saved_files: Vec<PathBuf>,
}

impl Console<'_> {
    /// Runs one line; `true` means stop the server.
    fn run(&self, line: &str, out: &dyn Fn(&str)) -> bool {
        let line = line.trim();
        match route(line) {
            Route::Empty => {}
            Route::Help => out(CONSOLE_HELP),
            Route::Status => {
                let info = self.handle.info();
                out(&format!(
                    "Server \"{}\" | host=\"{}\" | {}/{} players | port={} | tunnel={}",
                    info.name,
                    info.host_name,
                    info.players,
                    info.max_players,
                    info.port,
                    self.handle.tunnel_status().describe()
                ));
                for l in self.handle.console("status") {
                    out(&l);
                }
            }
            Route::Players => {
                let roster = self.handle.roster();
                if roster.is_empty() {
                    out("No players connected.");
                }
                for p in roster {
                    out(&format!("  #{} {} ({} ms)", p.player_id, p.name, p.ping_ms));
                }
            }
            Route::Who => {
                let info = self.handle.info();
                let f = &self.facts;
                out(&format!(
                    "Who can join now: {} ({}/{} players, {} free slots)",
                    if info.password { "players who have the address AND the join password" } else { "anyone who has the address (no join password)" },
                    info.players,
                    info.max_players,
                    info.max_players.saturating_sub(info.players)
                ));
                out(if f.listed { "  Listed in the public server browser, so anyone can find it." } else { "  Not in the public server browser: only people you give the address to." });
                out(&format!(
                    "  Mod version: {}.",
                    if f.strict_version { format!("exactly {MP_VERSION}") } else { format!("same major version as {MP_VERSION}") }
                ));
                out("  Banned players (by account, name or IP) are refused until their ban ends ('bans' lists them).");
                if let Some(a) = f.server_accounts {
                    out(&format!("  Server accounts: every player signs in with an account of this server (account_approval = {a:?}); then they agree to the rules, if rules.txt has any."));
                } else if f.accounts {
                    out("  Fluxer sign-ins are verified; unsigned players can still join.");
                }
                if !f.admins {
                    out("  No admin_password: nobody can /login in chat (the console still works).");
                }
            }
            Route::Invite => {
                let info = self.handle.info();
                let (addr, note) = invite_address(self.facts.public_addr, self.handle.tunnel_url(), self.lan4, info.port);
                out(&format!(
                    "Send this: Join my Vice Link server \"{}\": in the Vice Link menu open Join by Link and enter {addr}{}{note}",
                    info.name,
                    if info.password { " (I'll tell you the password)" } else { "" }
                ));
            }
            Route::SendLogs => vicelink_mp_server::report::sendlogs(self.data_dir, &self.saved_files, line).iter().for_each(|l| out(l)),
            Route::Perf => match self.handle.perf() {
                Some(r) => out(&r.to_string()),
                None => out("(no answer from the server)"),
            },
            Route::Stop => return true,
            Route::Server => {
                let replies = self.handle.console(line);
                if replies.is_empty() {
                    out("(no answer from the server)");
                }
                for r in replies {
                    out(&r);
                }
            }
        }
        false
    }
}

/// Clean shutdown on Ctrl+C / SIGINT / SIGTERM (`docker stop`, systemd) using only the C
/// runtime std already links. A second signal ends the process at once.
mod shutdown {
    use std::sync::atomic::{AtomicBool, Ordering};

    static REQUESTED: AtomicBool = AtomicBool::new(false);

    pub fn requested() -> bool {
        REQUESTED.load(Ordering::SeqCst)
    }

    #[cfg(unix)]
    pub fn install() {
        unsafe extern "C" {
            fn signal(signum: i32, handler: extern "C" fn(i32)) -> usize;
            fn _exit(code: i32) -> !;
        }
        extern "C" fn on_signal(_: i32) {
            // Only async-signal-safe work here: an atomic store, or _exit.
            if REQUESTED.swap(true, Ordering::SeqCst) {
                unsafe { _exit(130) }
            }
        }
        const SIGINT: i32 = 2;
        const SIGTERM: i32 = 15;
        unsafe {
            signal(SIGINT, on_signal);
            signal(SIGTERM, on_signal);
        }
    }

    #[cfg(windows)]
    pub fn install() {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn SetConsoleCtrlHandler(handler: Option<unsafe extern "system" fn(u32) -> i32>, add: i32) -> i32;
        }
        unsafe extern "system" fn on_ctrl(kind: u32) -> i32 {
            const CTRL_CLOSE: u32 = 2;
            const CTRL_LOGOFF: u32 = 5;
            if kind == CTRL_LOGOFF {
                return 1; // Someone logging off must not stop a server started at boot.
            }
            if REQUESTED.swap(true, Ordering::SeqCst) {
                return 0; // Second Ctrl+C: let Windows end the process.
            }
            if kind >= CTRL_CLOSE {
                // Window closed / shutdown: Windows ends the process when this returns.
                std::thread::sleep(std::time::Duration::from_secs(5));
            }
            1
        }
        unsafe {
            SetConsoleCtrlHandler(Some(on_ctrl), 1);
        }
    }

    #[cfg(not(any(unix, windows)))]
    pub fn install() {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn console_routing() {
        assert_eq!(route("  "), Route::Empty);
        assert_eq!(route("HELP"), Route::Help);
        assert_eq!(route("who"), Route::Who);
        assert_eq!(route("invite"), Route::Invite);
        assert_eq!(route("SendLogs lag at 20"), Route::SendLogs);
        assert_eq!(route("PERF"), Route::Perf);
        assert_eq!(route("stop"), Route::Stop);
        for cmd in ["ban Bob", "unban bob", "bans", "say hi", "announce hi", "give Bob cash 5", "take Bob bank 5", "inv Bob", "money Bob", "kick Bob", "save", "update-notice 60 New version", "update-cancel", "staff add 3 helper", "audit", "undo 4", "reports", "player 2", "password abc", "scripts", "scripts reload", "scripts off welcome", "backup", "restart", "restart 30 New map", "shutdown 10", "cancel", "mods", "mods on welcome", "mods off Example Menu"] {
            assert_eq!(route(cmd), Route::Server, "{cmd}");
        }
        for cmd in ["resources", "start hello", "stop hello", "restart hello", "demohello", "w Bob hi"] {
            assert_eq!(route(cmd), Route::Server, "{cmd}");
        }
        assert_eq!(loggable("password s3cret pw"), "password <hidden>");
        assert_eq!(loggable("say hi"), "say hi");
    }

    #[test]
    fn invite_prefers_public_then_tunnel_then_lan() {
        let public: SocketAddr = "203.0.113.7:27460".parse().unwrap();
        let lan: IpAddr = "192.168.1.5".parse().unwrap();
        assert_eq!(invite_address(Some(public), Some("https://x".into()), Some(lan), 27460).0, "203.0.113.7:27460");
        assert_eq!(invite_address(None, Some("https://x".into()), Some(lan), 27460), ("https://x".into(), ""));
        let (a, note) = invite_address(None, None, Some(lan), 27460);
        assert_eq!(a, "192.168.1.5:27460");
        assert!(!note.is_empty());
    }

    #[test]
    fn generated_passwords_are_strong_and_ini_safe() {
        let a = gen_password();
        assert_ne!(a, gen_password());
        for _ in 0..50 {
            let pw = gen_password();
            assert_eq!(pw.chars().count(), 20);
            assert_eq!(config::password_weakness(&pw), None, "{pw}");
            assert!(!pw.contains([';', '#', '=', ' ']), "{pw}");
            let mut cfg = Config::default();
            assert!(cfg.apply_ini(&format!("admin_password = {pw}")).is_empty());
            assert_eq!(cfg.admin_password, pw, "read back whole from server.ini");
        }
    }

    #[test]
    fn listing_needs_an_address_unless_tunnelled() {
        let url = Some("https://list.example.workers.dev");
        assert!(listing_target(false, false, url, None).unwrap().is_none());
        assert!(listing_target(true, false, None, None).unwrap().is_none());
        assert!(listing_target(true, false, url, None).unwrap_err().contains("--public-address"));
        assert!(listing_target(true, false, url, Some("nonsense")).is_err());
        assert!(matches!(listing_target(true, true, url, None), Ok(Some((_, ListingAddress::Tunnel)))));
        assert!(matches!(listing_target(true, false, url, Some("203.0.113.7:27460")), Ok(Some((_, ListingAddress::Direct(_))))));
        assert!(listing_target(true, false, Some("ftp://x"), Some("203.0.113.7:27460")).is_err());
    }

    #[test]
    fn command_file_is_read_once() {
        let dir = std::env::temp_dir().join(format!("g2mp_cmdfile_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join(COMMAND_FILE_NAME);
        std::fs::write(&f, "update-notice 60 New").unwrap();
        assert!(take_command_file(&f).is_empty(), "half-written: wait");
        assert!(f.exists());
        std::fs::write(&f, "update-notice 60 New version\n\n  say hi \n").unwrap();
        assert_eq!(take_command_file(&f), vec!["update-notice 60 New version".to_owned(), "say hi".to_owned()]);
        assert!(!f.exists());
        assert!(take_command_file(&f).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
