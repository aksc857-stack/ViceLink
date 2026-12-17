// SPDX-License-Identifier: GPL-3.0-or-later
//! Public server-list heartbeats for the standalone dedicated server.
//!
//! Sends `POST /v1/heartbeat` to a `vicelink-master` list service every 30 s (sooner when
//! the player count changes, never closer than 11 s) and `DELETE /v1/heartbeat/{id}` on a clean
//! stop. `http://` is spoken directly; `https://` (the live Cloudflare list service) goes through
//! [`crate::winhttp::request`] (WinHTTP on Windows, the system `curl` elsewhere). The server's
//! listing identity is kept in `server.id` ([`Identity`]) so a restart updates the same entry.
//! Uses only `std`.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use vicelink_mp_proto::listing::{ICON_MAX_BYTES, ModInfo, icon_info, sha256_hex};

use crate::server::ServerInfo;

/// Regular heartbeat interval (the list service expires entries after 90 s).
pub const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(30);
/// Minimum gap between two heartbeats (the list service rejects anything under 10 s).
pub const MIN_HEARTBEAT_GAP: Duration = Duration::from_secs(11);
/// Longest `name` / `host_name` the list service accepts, in characters.
pub const MAX_LIST_TEXT_CHARS: usize = 32;
/// The server name may be longer than the other list texts (the browser cuts it to fit).
pub const MAX_LIST_NAME_CHARS: usize = 64;
/// Shown as `host_name` while nobody is connected.
pub const EMPTY_HOST_NAME: &str = "Dedicated server";

const HTTP_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_RESPONSE_BYTES: usize = 16 * 1024;

/// Parsed `http://host[:port]` list-service base URL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MasterUrl {
    pub host: String,
    pub port: u16,
    /// `https://` (0.5.0: the Cloudflare list service), sent through WinHTTP.
    pub secure: bool,
}

impl MasterUrl {
    fn host_header(&self) -> String {
        if self.port == if self.secure { 443 } else { 80 } { self.host.clone() } else { format!("{}:{}", self.host, self.port) }
    }
}

/// Parses a list-service URL: `http://master:8080` or `https://list.example.workers.dev`.
pub fn parse_master_url(raw: &str) -> Result<MasterUrl, String> {
    let trimmed = raw.trim().trim_end_matches('/');
    let (secure, rest) = if let Some(r) = trimmed.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = trimmed.strip_prefix("http://") {
        (false, r)
    } else {
        return Err("master_url must start with http:// or https://".into());
    };
    if rest.is_empty() || rest.contains(['/', '?', '#', '@', ' ']) {
        return Err("master_url must be http(s)://host or http(s)://host:port".into());
    }
    let default_port = if secure { 443 } else { 80 };
    let (host, port) = match rest.rsplit_once(':') {
        Some((h, p)) if !h.contains(':') || h.ends_with(']') => {
            let port = p.parse::<u16>().map_err(|_| format!("invalid master_url port: {p}"))?;
            (h, port)
        }
        _ => (rest, default_port),
    };
    if host.is_empty() || port == 0 {
        return Err("master_url is missing a host or port".into());
    }
    Ok(MasterUrl { host: host.trim_start_matches('[').trim_end_matches(']').to_owned(), port, secure })
}

/// Validates the `ip:port` players should connect to.
pub fn parse_public_address(raw: &str) -> Result<SocketAddr, String> {
    let addr: SocketAddr = raw.trim().parse().map_err(|_| {
        format!("public_address must be this machine's public ip:port (e.g. 203.0.113.7:27460), not {raw:?}")
    })?;
    if addr.ip().is_unspecified() || addr.port() == 0 {
        return Err("public_address needs a real IP and a non-zero port".into());
    }
    Ok(addr)
}

/// What the heartbeat advertises as the join address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ListingAddress {
    /// Direct UDP `ip:port`.
    Direct(SocketAddr),
    /// Cloudflare Tunnel: the live `https://….trycloudflare.com` URL from [`ServerInfo`].
    Tunnel,
}

/// The server's entry in the list: `server_id` and the `secret` that proves it owns it.
#[derive(Clone, PartialEq, Eq)]
pub struct Identity {
    pub server_id: String,
    pub secret: String,
}

impl std::fmt::Debug for Identity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Identity").field("server_id", &self.server_id).finish_non_exhaustive()
    }
}

/// File name of the saved [`Identity`], next to the INI file.
pub const IDENTITY_FILE_NAME: &str = "server.id";

impl Identity {
    /// A fresh 128-bit id and secret.
    pub fn random() -> Self {
        Self { server_id: random_hex(2), secret: random_hex(2) }
    }

    fn parse(text: &str) -> Option<Self> {
        let field = |key: &str| {
            text.lines()
                .filter_map(|l| l.split_once('='))
                .find(|(k, _)| k.trim() == key)
                .map(|(_, v)| v.trim().to_ascii_lowercase())
                .filter(|v| v.len() == 32 && v.bytes().all(|b| b.is_ascii_hexdigit()))
        };
        Some(Self { server_id: field("server_id")?, secret: field("secret")? })
    }

    /// Reads `path`, or creates it with a new identity. `Ok((identity, created))`. A file that
    /// exists but can't be read is an error (it is never overwritten).
    pub fn load_or_create(path: &std::path::Path) -> Result<(Self, bool), String> {
        match std::fs::read_to_string(path) {
            Ok(text) => Self::parse(&text)
                .map(|id| (id, false))
                .ok_or_else(|| format!("{} is damaged (fix or delete it to get a new listing)", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let id = Self::random();
                let text = format!(
                    "; Vice Link server identity in the public server list. Keep it private and back it up.\n\
                     server_id = {}\nsecret = {}\n",
                    id.server_id, id.secret
                );
                crate::fsutil::write_atomic(path, text.as_bytes()).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
                Ok((id, true))
            }
            Err(e) => Err(format!("cannot read {}: {e}", path.display())),
        }
    }
}

/// What the list shows besides the live [`ServerInfo`] (0.20.0). Fixed for the whole run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ListingDetails {
    /// Checked with the list's rules already (`config::ListingSettings`).
    pub description: String,
    pub tags: Vec<String>,
    pub website: String,
    pub mods: Vec<ModInfo>,
    /// A tunnel server that chose `show_address = true`: its direct `ip:port` (never for
    /// `show_address = false`, the default with a tunnel).
    pub direct_address: Option<SocketAddr>,
    /// [`crate::config::Config::advertised_caps`]: lets a browser tell what works on this server.
    pub caps: u32,
    /// Only signed-in players may join (nothing enforces this yet, so it stays `false`).
    pub requires_account: bool,
    /// PNG or GIF uploaded with `PUT /v1/icon/{id}` whenever the list does not have this file.
    pub icon: Option<PathBuf>,
    /// Public half of `server.key` ([`crate::ServerHandle::public_key`]), listed as `server_key` so a
    /// player's first visit is checked too. It rides inside the heartbeat that `server.id`'s secret
    /// authenticates, so only this entry's owner can set it.
    pub server_key: Option<[u8; 32]>,
}

/// Settings for [`Heartbeat::spawn`].
#[derive(Clone, Debug)]
pub struct HeartbeatConfig {
    pub master: MasterUrl,
    pub address: ListingAddress,
    pub identity: Identity,
    pub listing: ListingDetails,
}

/// Pure scheduling state: when the next heartbeat is due.
#[derive(Clone, Debug, Default)]
pub struct Schedule {
    last_attempt: Option<Instant>,
    last_players: Option<u8>,
}

impl Schedule {
    pub fn due(&self, now: Instant, players: u8) -> bool {
        let Some(last) = self.last_attempt else { return true };
        let elapsed = now.saturating_duration_since(last);
        elapsed >= HEARTBEAT_INTERVAL
            || (self.last_players != Some(players) && elapsed >= MIN_HEARTBEAT_GAP)
    }

    /// Records an attempt. A failed attempt forgets the player count so it retries after the
    /// minimum gap instead of waiting a full interval.
    pub fn record(&mut self, now: Instant, players: u8, ok: bool) {
        self.last_attempt = Some(now);
        self.last_players = if ok { Some(players) } else { None };
    }
}

/// Cuts `s` to at most `max` characters after dropping control characters.
pub fn list_text(s: &str, max: usize) -> String {
    let clean: String = s.chars().filter(|c| !c.is_control()).collect();
    clean.trim().chars().take(max).collect::<String>().trim_end().to_owned()
}

fn json_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Builds the `POST /v1/heartbeat` JSON body, or `None` while a tunnel URL is not ready yet.
pub fn heartbeat_body(
    server_id: &str,
    secret: &str,
    info: &ServerInfo,
    address: &ListingAddress,
    listing: &ListingDetails,
    uptime_s: u64,
) -> Option<String> {
    let (address, uses_tunnel) = match address {
        ListingAddress::Direct(a) => (a.to_string(), false),
        ListingAddress::Tunnel => (info.tunnel_url.clone()?, true),
    };
    let mut name = list_text(&info.name, MAX_LIST_NAME_CHARS);
    if name.is_empty() {
        name = "Vice Link Server".into();
    }
    let mut host_name = list_text(&info.host_name, MAX_LIST_TEXT_CHARS);
    if host_name.is_empty() {
        host_name = EMPTY_HOST_NAME.into();
    }
    let max_players = info.max_players.max(1);
    let players = info.players.min(max_players);
    // Only a tunnel server can keep its ip:port off the list (players need some way in).
    let direct = listing.direct_address.filter(|_| uses_tunnel);
    let mut body = format!(
        "{{\"server_id\":{},\"secret\":{},\"name\":{},\"host_name\":{},\"players\":{},\
         \"max_players\":{},\"mp_version\":{},\"proto_version\":{},\"address\":{},\
         \"uses_tunnel\":{},\"coop\":{},\"uptime_s\":{},\"caps\":{},\"password\":{},\
         \"requires_account\":{},\"show_address\":{}",
        json_string(server_id),
        json_string(secret),
        json_string(&name),
        json_string(&host_name),
        players,
        max_players,
        json_string(&info.mp_version),
        info.proto_version,
        json_string(&address),
        uses_tunnel,
        info.coop,
        uptime_s.min(vicelink_mp_proto::listing::MAX_UPTIME_S),
        listing.caps,
        info.password,
        listing.requires_account,
        !uses_tunnel || direct.is_some(),
    );
    if let Some(d) = direct {
        body.push_str(&format!(",\"direct_address\":{}", json_string(&d.to_string())));
    }
    if let Some(k) = &listing.server_key {
        body.push_str(&format!(",\"server_key\":\"{}\"", vicelink_mp_proto::secure::to_hex(k)));
    }
    if !listing.description.is_empty() {
        body.push_str(&format!(",\"description\":{}", json_string(&listing.description)));
    }
    if !listing.tags.is_empty() {
        let tags: Vec<String> = listing.tags.iter().map(|t| json_string(t)).collect();
        body.push_str(&format!(",\"tags\":[{}]", tags.join(",")));
    }
    if !listing.website.is_empty() {
        body.push_str(&format!(",\"website\":{}", json_string(&listing.website)));
    }
    if !listing.mods.is_empty() {
        let mods: Vec<String> = listing
            .mods
            .iter()
            .map(|m| {
                format!(
                    "{{\"name\":{},\"version\":{},\"url\":{},\"sha256\":{}}}",
                    json_string(&m.name),
                    json_string(&m.version),
                    json_string(&m.url),
                    json_string(&m.sha256)
                )
            })
            .collect();
        body.push_str(&format!(",\"mods\":[{}]", mods.join(",")));
    }
    body.push('}');
    Some(body)
}

/// `icon_hash` from a heartbeat reply: the icon the list has for us (`None`: none, or an older
/// list service that keeps no icons).
pub fn listed_icon_hash(reply: &str) -> Option<String> {
    let rest = reply.split_once("\"icon_hash\":\"")?.1;
    let hash = rest.get(..64)?;
    (rest[64..].starts_with('"') && hash.bytes().all(|b| b.is_ascii_hexdigit())).then(|| hash.to_ascii_lowercase())
}

/// Reads and checks an icon file (PNG or GIF header, size): `(bytes, content type, sha256 hex)`.
pub fn read_icon(path: &std::path::Path) -> Result<(Vec<u8>, &'static str, String), String> {
    let len = std::fs::metadata(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?.len();
    if len > ICON_MAX_BYTES as u64 {
        return Err(format!("{} is larger than {} KB", path.display(), ICON_MAX_BYTES / 1024));
    }
    let bytes = std::fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let (kind, _, _) = icon_info(&bytes).map_err(|e| format!("{}: {e}", path.display()))?;
    let hash = sha256_hex(&bytes);
    Ok((bytes, kind.content_type(), hash))
}

/// `count` × 16 random hex characters: from `/dev/urandom` on Unix, otherwise from std
/// `RandomState` keys (seeded from the OS random source).
pub fn random_hex(count: usize) -> String {
    #[cfg(unix)]
    {
        let mut buf = vec![0u8; count * 8];
        if std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut buf)).is_ok() {
            return buf.iter().map(|b| format!("{b:02x}")).collect();
        }
    }
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    (0..count)
        .map(|i| {
            let mut h = RandomState::new().build_hasher();
            h.write_usize(i);
            h.write_u128(nanos);
            h.write_u32(std::process::id());
            format!("{:016x}", h.finish())
        })
        .collect()
}

/// Splits a raw HTTP/1.x response into `(status, body)`.
pub fn parse_http_response(raw: &[u8]) -> Result<(u16, String), String> {
    let text = String::from_utf8_lossy(raw);
    let status_line = text.lines().next().unwrap_or("");
    let mut parts = status_line.split_whitespace();
    let proto = parts.next().unwrap_or("");
    let status = parts.next().and_then(|s| s.parse::<u16>().ok());
    let (true, Some(status)) = (proto.starts_with("HTTP/1."), status) else {
        return Err("the server list sent an invalid HTTP response".into());
    };
    let body = text.split_once("\r\n\r\n").map(|(_, b)| b.trim().to_owned()).unwrap_or_default();
    Ok((status, body))
}

pub(crate) fn http_request(
    master: &MasterUrl,
    method: &str,
    path: &str,
    extra_headers: &[(&str, &str)],
    body: Option<&str>,
) -> Result<(u16, String), String> {
    http_send(master, method, path, extra_headers, body.map(|b| ("application/json", b.as_bytes())))
}

/// [`http_request`] with any body: `(content type, bytes)`.
fn http_send(
    master: &MasterUrl,
    method: &str,
    path: &str,
    extra_headers: &[(&str, &str)],
    body: Option<(&str, &[u8])>,
) -> Result<(u16, String), String> {
    if master.secure {
        let mut headers: Vec<(&str, &str)> = extra_headers.to_vec();
        if let Some((content_type, _)) = body {
            headers.push(("Content-Type", content_type));
        }
        let ua = format!("vicelink-mp-server/{}", vicelink_mp_proto::MP_VERSION);
        let (status, bytes) = crate::winhttp::request(&crate::winhttp::Request {
            secure: true,
            host: &master.host,
            port: master.port,
            method,
            path,
            headers: &headers,
            body: body.map(|(_, b)| b),
            user_agent: &ua,
            timeout_ms: HTTP_TIMEOUT.as_millis() as i32,
            max_body: MAX_RESPONSE_BYTES,
        })?;
        return Ok((status.min(u32::from(u16::MAX)) as u16, String::from_utf8_lossy(&bytes).trim().to_owned()));
    }
    let addrs: Vec<SocketAddr> = (master.host.as_str(), master.port)
        .to_socket_addrs()
        .map_err(|e| format!("cannot resolve {}: {e}", master.host))?
        .collect();
    let mut last_err = format!("no address for {}", master.host);
    let mut stream = None;
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, HTTP_TIMEOUT) {
            Ok(s) => {
                stream = Some(s);
                break;
            }
            Err(e) => last_err = format!("cannot connect to {addr}: {e}"),
        }
    }
    let mut stream = stream.ok_or(last_err)?;
    let _ = stream.set_read_timeout(Some(HTTP_TIMEOUT));
    let _ = stream.set_write_timeout(Some(HTTP_TIMEOUT));

    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {}\r\nUser-Agent: vicelink-mp-server/{}\r\n\
         Connection: close\r\n",
        master.host_header(),
        vicelink_mp_proto::MP_VERSION
    );
    for (k, v) in extra_headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    match body {
        Some((content_type, b)) => req.push_str(&format!("Content-Type: {content_type}\r\nContent-Length: {}\r\n\r\n", b.len())),
        None => req.push_str("Content-Length: 0\r\n\r\n"),
    }
    let mut out = req.into_bytes();
    if let Some((_, b)) = body {
        out.extend_from_slice(b);
    }
    stream.write_all(&out).map_err(|e| format!("send failed: {e}"))?;

    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                raw.extend_from_slice(&buf[..n]);
                if raw.len() > MAX_RESPONSE_BYTES {
                    return Err("the server list sent an oversized response".into());
                }
            }
            Err(e) if raw.is_empty() => return Err(format!("no response: {e}")),
            Err(_) => break,
        }
    }
    parse_http_response(&raw)
}

fn short(body: &str) -> String {
    body.chars().take(200).collect()
}

/// Background heartbeat sender. Dropping it (or [`Heartbeat::stop`]) delists the server.
pub struct Heartbeat {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Heartbeat {
    /// Starts sending heartbeats on a background thread. `info` reads the live server info;
    /// `log` receives one line per state change (never the secret).
    pub fn spawn(
        cfg: HeartbeatConfig,
        info: impl Fn() -> ServerInfo + Send + 'static,
        log: impl Fn(&str) + Send + 'static,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);
        let thread = std::thread::Builder::new()
            .name("mp-list-heartbeat".into())
            .spawn(move || run(cfg, info, log, &stop_flag))
            .ok();
        Self { stop, thread }
    }

    /// Stops heartbeats and removes the server from the list (best effort, ≤5 s).
    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for Heartbeat {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn run(
    cfg: HeartbeatConfig,
    info: impl Fn() -> ServerInfo,
    log: impl Fn(&str),
    stop: &AtomicBool,
) {
    let Identity { server_id, secret } = cfg.identity.clone();
    let mut schedule = Schedule::default();
    let mut listed = false;
    let mut last_error = String::new();
    let mut waiting_for_tunnel_logged = false;
    let started = Instant::now();
    let mut icon = IconSync::default();

    while !stop.load(Ordering::SeqCst) {
        let snapshot = info();
        let now = Instant::now();
        if schedule.due(now, snapshot.players) {
            let uptime_s = now.saturating_duration_since(started).as_secs();
            match heartbeat_body(&server_id, &secret, &snapshot, &cfg.address, &cfg.listing, uptime_s) {
                None => {
                    if !waiting_for_tunnel_logged {
                        log("Server list: waiting for the Cloudflare Tunnel URL before listing");
                        waiting_for_tunnel_logged = true;
                    }
                }
                Some(body) => {
                    let result = http_request(&cfg.master, "POST", "/v1/heartbeat", &[], Some(&body))
                        .and_then(|(status, resp)| match status {
                            200 | 201 => Ok(resp),
                            429 => Err("rate limited by the server list".into()),
                            _ => Err(format!("HTTP {status}: {}", short(&resp))),
                        });
                    let ok = result.is_ok();
                    schedule.record(now, snapshot.players, ok);
                    match result {
                        Ok(resp) => {
                            if !listed {
                                log("Server list: listed in the public server browser");
                            }
                            listed = true;
                            last_error.clear();
                            if let Some(path) = &cfg.listing.icon {
                                icon.sync(&cfg.master, &server_id, &secret, path, listed_icon_hash(&resp), now, &log);
                            }
                        }
                        Err(e) => {
                            if e != last_error {
                                log(&format!("Server list: heartbeat failed: {e}"));
                                last_error = e;
                            }
                        }
                    }
                }
            }
        }
        for _ in 0..5 {
            if stop.load(Ordering::SeqCst) {
                break;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    if listed {
        let path = format!("/v1/heartbeat/{server_id}");
        match http_request(&cfg.master, "DELETE", &path, &[("X-Server-Secret", &secret)], None) {
            Ok((204 | 200 | 404, _)) => log("Server list: removed from the public server browser"),
            Ok((status, body)) => log(&format!("Server list: delist failed: HTTP {status}: {}", short(&body))),
            Err(e) => log(&format!("Server list: delist failed: {e}")),
        }
    }
}

/// Keeps the list's copy of the icon in step with the file: after each good heartbeat the file is
/// read again and uploaded when its SHA-256 differs from the `icon_hash` the list reported. A
/// failure is logged once and retried after [`ICON_RETRY`] (a minute for "too soon").
#[derive(Default)]
struct IconSync {
    next_try: Option<Instant>,
    last_error: String,
}

/// Wait after a failed icon upload.
const ICON_RETRY: Duration = Duration::from_secs(300);

impl IconSync {
    #[allow(clippy::too_many_arguments)]
    fn sync(
        &mut self,
        master: &MasterUrl,
        server_id: &str,
        secret: &str,
        path: &std::path::Path,
        listed: Option<String>,
        now: Instant,
        log: &impl Fn(&str),
    ) {
        if self.next_try.is_some_and(|t| now < t) {
            return;
        }
        let result = read_icon(path).and_then(|(bytes, content_type, hash)| {
            if listed.as_deref() == Some(hash.as_str()) {
                return Ok(false);
            }
            let route = format!("/v1/icon/{server_id}");
            match http_send(master, "PUT", &route, &[("X-Server-Secret", secret)], Some((content_type, &bytes)))? {
                (200, _) => Ok(true),
                (429, _) => Err((Duration::from_secs(61), "the list allows one new icon a minute".to_owned())),
                (status, resp) => Err((ICON_RETRY, format!("HTTP {status}: {}", short(&resp)))),
            }
            .map_err(|(wait, e)| {
                self.next_try = Some(now + wait);
                e
            })
        });
        match result {
            Ok(uploaded) => {
                self.next_try = None;
                self.last_error.clear();
                if uploaded {
                    log("Server list: icon uploaded");
                }
            }
            Err(e) => {
                self.next_try.get_or_insert(now + ICON_RETRY);
                if e != self.last_error {
                    log(&format!("Server list: icon not uploaded: {e}"));
                    self.last_error = e;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::sync::mpsc;

    fn info(players: u8) -> ServerInfo {
        ServerInfo {
            name: "Tide's \"24/7\" server with a very long name indeed, longer than sixty-four".into(),
            host_name: String::new(),
            players,
            max_players: 16,
            mp_version: "1.0.1".into(),
            proto_version: 3,
            public: true,
            uses_tunnel: false,
            coop: false,
            password: false,
            port: 27460,
            ws_port: None,
            tunnel_url: None,
        }
    }

    #[test]
    fn master_url_parsing() {
        assert_eq!(
            parse_master_url("http://master:8080/").unwrap(),
            MasterUrl { host: "master".into(), port: 8080, secure: false }
        );
        assert_eq!(parse_master_url("http://10.0.0.5").unwrap().port, 80);
        assert_eq!(parse_master_url("http://[::1]:9000").unwrap().host, "::1");
        let tls = parse_master_url("https://list.example.workers.dev/").unwrap();
        assert_eq!((tls.port, tls.secure, tls.host_header()), (443, true, "list.example.workers.dev".to_owned()));
        assert!(parse_master_url("master:8080").is_err());
        assert!(parse_master_url("http://master:8080/v1").is_err());
        assert!(parse_master_url("http://user@master").is_err());
    }

    #[test]
    fn public_address_must_be_a_real_ip_port() {
        assert!(parse_public_address("203.0.113.7:27460").is_ok());
        assert!(parse_public_address("[2001:db8::1]:27460").is_ok());
        assert!(parse_public_address("0.0.0.0:27460").is_err());
        assert!(parse_public_address("203.0.113.7:0").is_err());
        assert!(parse_public_address("play.example.com:27460").is_err());
    }

    #[test]
    fn body_is_valid_for_the_list_service() {
        let addr = ListingAddress::Direct("203.0.113.7:27460".parse().unwrap());
        let body = heartbeat_body("ab", "secret-123", &info(3), &addr, &ListingDetails::default(), 0).unwrap();
        assert!(body.contains("\"name\":\"Tide's \\\"24/7\\\" server with a very long name indeed, longer than s\""), "{body}");
        assert!(body.contains(&format!("\"host_name\":\"{EMPTY_HOST_NAME}\"")));
        assert!(body.contains("\"players\":3,\"max_players\":16"));
        assert!(body.contains("\"address\":\"203.0.113.7:27460\",\"uses_tunnel\":false"));
        assert!(body.contains("\"proto_version\":3"));

        let mut tunneled = info(0);
        assert_eq!(heartbeat_body("ab", "s", &tunneled, &ListingAddress::Tunnel, &ListingDetails::default(), 0), None);
        tunneled.tunnel_url = Some("https://a-b.trycloudflare.com".into());
        let body = heartbeat_body("ab", "s", &tunneled, &ListingAddress::Tunnel, &ListingDetails::default(), 0).unwrap();
        assert!(body.contains("\"address\":\"https://a-b.trycloudflare.com\",\"uses_tunnel\":true"));
    }

    #[test]
    fn schedule_interval_min_gap_and_retry() {
        let t0 = Instant::now();
        let mut s = Schedule::default();
        assert!(s.due(t0, 0));
        s.record(t0, 0, true);
        assert!(!s.due(t0 + Duration::from_secs(5), 1), "player change still waits the min gap");
        assert!(s.due(t0 + MIN_HEARTBEAT_GAP, 1), "player change goes out after the gap");
        assert!(!s.due(t0 + Duration::from_secs(20), 0), "no change waits the full interval");
        assert!(s.due(t0 + HEARTBEAT_INTERVAL, 0));
        s.record(t0, 0, false);
        assert!(s.due(t0 + MIN_HEARTBEAT_GAP, 0), "failures retry after the min gap");
    }

    #[test]
    fn random_ids_differ_and_have_the_right_length() {
        let a = random_hex(2);
        let b = random_hex(2);
        assert_eq!(a.len(), 32);
        assert!(a.bytes().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }

    #[test]
    fn response_parsing() {
        let (status, body) =
            parse_http_response(b"HTTP/1.1 201 Created\r\nContent-Length: 2\r\n\r\n{}").unwrap();
        assert_eq!((status, body.as_str()), (201, "{}"));
        assert!(parse_http_response(b"garbage").is_err());
        assert!(parse_http_response(b"").is_err());
    }

    /// Fake list service: answers every request with `status` and reports each request line + body.
    fn fake_master(status: &'static str) -> (MasterUrl, mpsc::Receiver<String>) {
        fake_master_with(move |_| (status, String::new()))
    }

    /// Fake list service answering each request (as text) with `reply(request) = (status, body)`.
    fn fake_master_with(reply: impl Fn(&str) -> (&'static str, String) + Send + 'static) -> (MasterUrl, mpsc::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut buf = vec![0u8; 8192];
                let mut got = Vec::new();
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                // Read headers, then the body by Content-Length.
                loop {
                    let n = stream.read(&mut buf).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    got.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&got).to_string();
                    if let Some((head, body)) = text.split_once("\r\n\r\n") {
                        let len = head
                            .lines()
                            .find_map(|l| l.strip_prefix("Content-Length: "))
                            .and_then(|v| v.trim().parse::<usize>().ok())
                            .unwrap_or(0);
                        if body.len() >= len {
                            break;
                        }
                    }
                }
                let text = String::from_utf8_lossy(&got).to_string();
                let (status, body) = reply(&text);
                let _ = tx.send(text);
                let _ = stream.write_all(
                    format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes(),
                );
            }
        });
        (MasterUrl { host: "127.0.0.1".into(), port, secure: false }, rx)
    }

    #[test]
    fn heartbeat_lists_then_delists_on_stop() {
        let (master, rx) = fake_master("201 Created");
        let cfg = HeartbeatConfig {
            master,
            address: ListingAddress::Direct("203.0.113.7:27460".parse().unwrap()),
            identity: Identity::random(),
            listing: ListingDetails::default(),
        };
        let (log_tx, log_rx) = mpsc::channel::<String>();
        let hb = Heartbeat::spawn(cfg, || info(2), move |l| {
            let _ = log_tx.send(l.to_owned());
        });

        let post = rx.recv_timeout(Duration::from_secs(5)).expect("heartbeat POST");
        assert!(post.starts_with("POST /v1/heartbeat HTTP/1.1\r\n"), "{post}");
        assert!(post.contains("\"players\":2"));
        let secret = post
            .split("\"secret\":\"")
            .nth(1)
            .and_then(|s| s.split('"').next())
            .unwrap()
            .to_owned();
        let id = post.split("\"server_id\":\"").nth(1).and_then(|s| s.split('"').next()).unwrap().to_owned();
        assert_eq!(log_rx.recv_timeout(Duration::from_secs(5)).unwrap(), "Server list: listed in the public server browser");

        hb.stop();
        let delete = rx.recv_timeout(Duration::from_secs(5)).expect("DELETE on stop");
        assert!(delete.starts_with(&format!("DELETE /v1/heartbeat/{id} HTTP/1.1\r\n")), "{delete}");
        assert!(delete.contains(&format!("X-Server-Secret: {secret}\r\n")));
        let logs: Vec<String> = log_rx.try_iter().collect();
        assert!(logs.iter().all(|l| !l.contains(&secret)), "secret must never be logged");
    }

    #[test]
    fn rejected_heartbeat_is_logged_once_and_never_delists() {
        let (master, rx) = fake_master("400 Bad Request");
        let cfg = HeartbeatConfig {
            master,
            address: ListingAddress::Direct("203.0.113.7:27460".parse().unwrap()),
            identity: Identity::random(),
            listing: ListingDetails::default(),
        };
        let (log_tx, log_rx) = mpsc::channel::<String>();
        let hb = Heartbeat::spawn(cfg, || info(1), move |l| {
            let _ = log_tx.send(l.to_owned());
        });
        rx.recv_timeout(Duration::from_secs(5)).expect("heartbeat POST");
        let line = log_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(line.starts_with("Server list: heartbeat failed: HTTP 400"), "{line}");
        hb.stop();
        assert!(rx.recv_timeout(Duration::from_millis(500)).is_err(), "never listed, so no DELETE");
    }

    #[test]
    fn identity_is_created_once_then_reused() {
        let dir = std::env::temp_dir().join(format!("g2mp_identity_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(IDENTITY_FILE_NAME);
        let (a, created) = Identity::load_or_create(&path).unwrap();
        assert!(created);
        assert_eq!((a.server_id.len(), a.secret.len()), (32, 32));
        assert_ne!(a.server_id, a.secret);
        let (b, created) = Identity::load_or_create(&path).unwrap();
        assert!(!created);
        assert_eq!(a, b);
        assert!(!format!("{a:?}").contains(&a.secret), "Debug never shows the secret");
        std::fs::write(&path, "server_id = xyz\n").unwrap();
        assert!(Identity::load_or_create(&path).is_err(), "a damaged file is reported, not replaced");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "server_id = xyz\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn heartbeat_uses_the_given_identity() {
        let (master, rx) = fake_master("201 Created");
        let identity = Identity { server_id: "0123456789abcdef0123456789abcdef".into(), secret: "f".repeat(32) };
        let cfg = HeartbeatConfig {
            master,
            address: ListingAddress::Direct("203.0.113.7:27460".parse().unwrap()),
            identity,
            listing: ListingDetails::default(),
        };
        let hb = Heartbeat::spawn(cfg, || info(0), |_| {});
        let post = rx.recv_timeout(Duration::from_secs(5)).expect("heartbeat POST");
        assert!(post.contains("\"server_id\":\"0123456789abcdef0123456789abcdef\""), "{post}");
        hb.stop();
    }

    fn rich() -> ListingDetails {
        ListingDetails {
            description: "Real-life RP \"rules\" on the site".into(),
            tags: vec!["roleplay".into(), "events".into()],
            website: "https://example.org/rules".into(),
            mods: vec![vicelink_mp_proto::listing::validate_mod("Menu", "1.2", "https://github.com/a/menu", &"ab".repeat(32)).unwrap()],
            direct_address: Some("198.51.100.4:27460".parse().unwrap()),
            caps: 0x7_ffff,
            requires_account: false,
            icon: None,
            server_key: Some([7; 32]),
        }
    }

    #[test]
    fn body_carries_the_listing_fields() {
        let direct = ListingAddress::Direct("203.0.113.7:27460".parse().unwrap());
        let locked = ServerInfo { password: true, ..info(3) };
        let body = heartbeat_body("ab", "s", &locked, &direct, &rich(), 125).unwrap();
        for part in [
            "\"uptime_s\":125,\"caps\":524287,\"password\":true,\"requires_account\":false,\"show_address\":true",
            "\"description\":\"Real-life RP \\\"rules\\\" on the site\"",
            "\"tags\":[\"roleplay\",\"events\"]",
            "\"website\":\"https://example.org/rules\"",
            &format!("\"mods\":[{{\"name\":\"Menu\",\"version\":\"1.2\",\"url\":\"https://github.com/a/menu\",\"sha256\":\"{}\"}}]", "ab".repeat(32)),
            // The key travels in the same body as the secret, so only this entry's owner sets it.
            &format!("\"server_key\":\"{}\"", "07".repeat(32)),
            "\"secret\":\"s\"",
        ] {
            assert!(body.contains(part), "{part} not in {body}");
        }
        assert!(!body.contains("direct_address"), "a direct server's address is `address`");
        assert!(body.ends_with("]}"));

        let mut tunneled = info(0);
        tunneled.tunnel_url = Some("https://a-b.trycloudflare.com".into());
        let body = heartbeat_body("ab", "s", &tunneled, &ListingAddress::Tunnel, &rich(), 0).unwrap();
        assert!(body.contains("\"show_address\":true,\"direct_address\":\"198.51.100.4:27460\""), "{body}");
        let hidden = ListingDetails { direct_address: None, ..rich() };
        let body = heartbeat_body("ab", "s", &tunneled, &ListingAddress::Tunnel, &hidden, 0).unwrap();
        assert!(body.contains("\"show_address\":false") && !body.contains("198.51.100.4"), "{body}");
        let plain = heartbeat_body("ab", "s", &info(1), &direct, &ListingDetails::default(), 0).unwrap();
        assert!(plain.ends_with("\"show_address\":true}") && !plain.contains("tags"), "{plain}");
        assert!(!plain.contains("server_key"), "no key known: the field is left out, as an older server does");
    }

    #[test]
    fn icon_hash_from_the_reply() {
        let h = "AB".repeat(32);
        assert_eq!(listed_icon_hash(&format!("{{\"created\":true,\"icon_hash\":\"{h}\"}}")), Some("ab".repeat(32)));
        assert_eq!(listed_icon_hash("{\"icon_hash\":null}"), None);
        assert_eq!(listed_icon_hash("{\"created\":true}"), None);
        assert_eq!(listed_icon_hash("{\"icon_hash\":\"abc\"}"), None);
        assert_eq!(listed_icon_hash(&format!("{{\"icon_hash\":\"{h}0\"}}")), None);
    }

    fn png(w: u8, h: u8) -> Vec<u8> {
        let mut b = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13, b'I', b'H', b'D', b'R'];
        b.extend_from_slice(&[0, 0, 0, w, 0, 0, 0, h, 8, 6, 0, 0, 0, 0, 0, 0, 0]);
        b.extend_from_slice(&[0, 0, 0, 0, b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82]);
        b
    }

    #[test]
    fn icon_is_uploaded_once_then_again_when_the_file_changes() {
        let dir = std::env::temp_dir().join(format!("g2mp_icon_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("icon.png");
        std::fs::write(&path, png(32, 32)).unwrap();
        let (master, rx) = fake_master_with(|_| ("200 OK", "{}".into()));
        let mut icon = IconSync::default();
        let now = Instant::now();
        let log = |_: &str| {};
        icon.sync(&master, "ab", "secret-123", &path, None, now, &log);
        let put = rx.recv_timeout(Duration::from_secs(5)).expect("PUT");
        assert!(put.starts_with("PUT /v1/icon/ab HTTP/1.1\r\n"), "{put}");
        assert!(put.contains("Content-Type: image/png\r\n") && put.contains("X-Server-Secret: secret-123\r\n"));
        assert!(put.contains("Content-Length: 45\r\n"));

        let (_, _, first) = read_icon(&path).unwrap();
        icon.sync(&master, "ab", "secret-123", &path, Some(first.clone()), now, &log);
        assert!(rx.recv_timeout(Duration::from_millis(300)).is_err(), "the list has this file: nothing sent");

        std::fs::write(&path, png(64, 64)).unwrap();
        icon.sync(&master, "ab", "secret-123", &path, Some(first), now, &log);
        assert!(rx.recv_timeout(Duration::from_secs(5)).expect("a changed file is sent again").starts_with("PUT "));

        std::fs::write(&path, b"GIF89a not really").unwrap();
        let logged = std::sync::Mutex::new(Vec::new());
        let log = |l: &str| logged.lock().unwrap().push(l.to_owned());
        icon.sync(&master, "ab", "secret-123", &path, None, now, &log);
        assert!(rx.recv_timeout(Duration::from_millis(300)).is_err(), "a bad file is never sent");
        assert!(logged.lock().unwrap()[0].starts_with("Server list: icon not uploaded:"), "{:?}", logged.lock().unwrap());
        icon.sync(&master, "ab", "secret-123", &path, None, now + Duration::from_secs(10), &log);
        assert_eq!(logged.lock().unwrap().len(), 1, "waits before trying again, and logs once");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn heartbeat_reply_drives_the_icon_upload() {
        let dir = std::env::temp_dir().join(format!("g2mp_icon_hb_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("icon.png");
        std::fs::write(&path, png(16, 16)).unwrap();
        let (master, rx) = fake_master_with(|req| {
            if req.starts_with("POST ") { ("200 OK", "{\"created\":true,\"icon_hash\":null}".into()) } else { ("200 OK", "{}".into()) }
        });
        let cfg = HeartbeatConfig {
            master,
            address: ListingAddress::Direct("203.0.113.7:27460".parse().unwrap()),
            identity: Identity::random(),
            listing: ListingDetails { icon: Some(path), ..ListingDetails::default() },
        };
        let hb = Heartbeat::spawn(cfg, || info(1), |_| {});
        assert!(rx.recv_timeout(Duration::from_secs(5)).unwrap().starts_with("POST /v1/heartbeat "));
        let put = rx.recv_timeout(Duration::from_secs(5)).expect("icon PUT after the first heartbeat");
        assert!(put.starts_with("PUT /v1/icon/"), "{put}");
        hb.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
