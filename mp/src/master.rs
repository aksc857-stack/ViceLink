// SPDX-License-Identifier: GPL-3.0-or-later
//! Blocking WinHTTP client and pure JSON/URL/sanitization helpers for the GotTwoApples MP
//! public server list service (`vicelink-master`).
//!
//! All network calls must run off the game thread and off the 125 Hz UI thread.

use vicelink_mp_proto::{MP_VERSION, PROTO_VERSION};
use serde::{Deserialize, Serialize};

/// Timeout (in milliseconds) applied to DNS resolve, TCP connect, send, and receive.
pub const HTTP_TIMEOUT_MS: i32 = 5_000;
/// Maximum response body size accepted from the master server (256 KiB).
pub const MAX_RESPONSE_BODY_BYTES: usize = 256 * 1024;
/// Maximum character length for display names (`name`, `host_name`, `mp_version`).
pub const MAX_DISPLAY_CHARS: usize = 32;
/// Server names from the list may be longer (drawn cut to fit).
pub const MAX_SERVER_NAME_CHARS: usize = 64;
/// HTTP header carrying the server's secret on `DELETE /v1/heartbeat/{id}`.
pub const SERVER_SECRET_HEADER: &str = "X-Server-Secret";

/// JSON body for `POST /v1/heartbeat` (mirrors `master/src/model.rs`).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct HeartbeatRequest {
    pub server_id: String,
    pub secret: String,
    pub name: String,
    pub host_name: String,
    pub players: u16,
    pub max_players: u16,
    pub mp_version: String,
    pub proto_version: u32,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub address: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub port: Option<u16>,
    pub uses_tunnel: bool,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub region: Option<String>,
    /// Co-op session (0.17.0; sent since 0.20.0).
    #[serde(default)]
    pub coop: bool,
    /// 0.20.0 listing fields (see `cloud/README.md`).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub uptime_s: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub caps: Option<u32>,
    /// Only the flag: the password never leaves the host.
    #[serde(default)]
    pub password: bool,
    #[serde(default)]
    pub requires_account: bool,
    /// The in-process server's public encryption key, 64 hex (0.20.0): players joining from the
    /// list check the server they reach against it. Only this session's secret can set it.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub server_key: Option<String>,
}

/// JSON response for `POST /v1/heartbeat` (mirrors `master/src/model.rs`).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct HeartbeatResponse {
    pub server_id: String,
    pub address: String,
    pub last_seen: u64,
    pub expires_in_secs: u64,
    pub created: bool,
}

/// Public server entry returned by `GET /v1/servers` (mirrors `PublicServerEntry`).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ServerEntry {
    pub server_id: String,
    pub name: String,
    pub host_name: String,
    pub players: u16,
    pub max_players: u16,
    pub mp_version: String,
    pub proto_version: u32,
    pub address: String,
    pub uses_tunnel: bool,
    /// Co-op server (0.17.0; older lists leave it out).
    #[serde(default)]
    pub coop: bool,
    #[serde(default)]
    pub region: Option<String>,
    #[serde(default)]
    pub last_seen: u64,
    /// The server's public encryption key, 64 hex (0.20.0; absent for older servers and lists).
    /// Joining from the list passes it to the transport as the expected key.
    #[serde(default)]
    pub server_key: Option<String>,
}

/// A list entry with its 0.20.0 listing fields ([`fetch_listed_servers`], [`fetch_server`]).
/// Kept apart from [`ServerEntry`] so code built on the older shape stays as it is.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ListedServer {
    #[serde(flatten)]
    pub entry: ServerEntry,
    #[serde(flatten)]
    pub listing: ServerListing,
}

/// 0.20.0 listing fields: absent from older lists and from servers that send none. Untrusted
/// text: clean it with [`sanitize_display_text`] before showing it.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ServerListing {
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    /// Seconds the server had been up at `last_seen`.
    #[serde(default)]
    pub uptime_s: Option<u64>,
    /// How many mods the server asks for; the list itself is in [`fetch_server`].
    #[serde(default)]
    pub mods_count: usize,
    /// Only filled by [`fetch_server`].
    #[serde(default)]
    pub mods: Vec<ModEntry>,
    #[serde(default)]
    pub website: Option<String>,
    /// A tunnel server's direct `ip:port`, only when its owner chose `show_address = true`.
    #[serde(default)]
    pub direct_address: Option<String>,
    #[serde(default)]
    pub requires_account: bool,
    /// A join password is needed.
    #[serde(default)]
    pub password: bool,
    /// The server's capability bits (`vicelink_mp_proto::caps`); `None` = older server.
    #[serde(default)]
    pub caps: Option<u32>,
    #[serde(default)]
    pub encrypted: bool,
    /// SHA-256 (hex) of the server's icon; [`fetch_icon`] gets it.
    #[serde(default)]
    pub icon_hash: Option<String>,
    /// Most players the list saw today (UTC), 0.20.0 Worker; absent from older lists.
    #[serde(default)]
    pub peak_today: Option<u16>,
}

/// One mod a server asks for (0.20.0): download it from `url` (github.com or git.gtahub.st) and
/// check the file's SHA-256 against `sha256`.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModEntry {
    pub name: String,
    pub version: String,
    pub url: String,
    pub sha256: String,
}

/// JSON response for `GET /v1/servers/{server_id}` (0.20.0).
#[derive(Clone, Debug, Deserialize)]
struct ServerDetailResponse {
    server: ListedServer,
}

/// JSON response for `GET /v1/servers` (mirrors `master/src/model.rs`).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ServerListResponse {
    pub servers: Vec<ListedServer>,
    #[serde(default)]
    pub server_time: u64,
    #[serde(default)]
    pub count: usize,
}

/// JSON error body returned by `vicelink-master` on 4xx/5xx responses.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ErrorResponse {
    pub error: String,
}

/// Parsed HTTP/HTTPS base URL for WinHTTP requests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedHttpUrl {
    pub secure: bool,
    pub host: String,
    pub port: u16,
    /// Optional base path prefix without a trailing slash (empty for root URLs).
    pub base_path: String,
}

/// Canonical `User-Agent` header value sent on all master requests.
pub fn user_agent() -> String {
    format!("ViceLink/{MP_VERSION}")
}

/// Parses a master server base URL (`https://...` or `http://...`).
pub fn parse_master_url(raw: &str) -> Result<ParsedHttpUrl, String> {
    let s = raw.trim();
    if s.is_empty() {
        return Err("master URL is empty".to_owned());
    }
    if s.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("master URL contains whitespace or control characters".to_owned());
    }

    let lower = s.to_ascii_lowercase();
    let (secure, rest) = if lower.starts_with("https://") {
        (true, &s["https://".len()..])
    } else if lower.starts_with("http://") {
        (false, &s["http://".len()..])
    } else {
        return Err("master URL must start with https:// or http://".to_owned());
    };

    let (authority, path_raw) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    if authority.is_empty() {
        return Err("master URL is missing host".to_owned());
    }
    if authority.contains('@') || authority.contains('?') || authority.contains('#') {
        return Err("master URL authority is invalid".to_owned());
    }

    let default_port = if secure { 443 } else { 80 };
    let (host, port) = if let Some(after_bracket) = authority.strip_prefix('[') {
        let Some(end) = after_bracket.find(']') else {
            return Err("master URL has unclosed IPv6 bracket".to_owned());
        };
        let h = &after_bracket[..end];
        let rem = &after_bracket[end + 1..];
        let p = if rem.is_empty() {
            default_port
        } else if let Some(ps) = rem.strip_prefix(':') {
            parse_port(ps)?
        } else {
            return Err("master URL has invalid suffix after IPv6 host".to_owned());
        };
        (h.to_owned(), p)
    } else if let Some((h, ps)) = authority.rsplit_once(':') {
        if h.is_empty() {
            return Err("master URL is missing host".to_owned());
        }
        (h.to_owned(), parse_port(ps)?)
    } else {
        (authority.to_owned(), default_port)
    };

    if host.is_empty() {
        return Err("master URL is missing host".to_owned());
    }
    if path_raw.contains('?') || path_raw.contains('#') {
        return Err("master base URL must not contain query or fragment".to_owned());
    }
    let base_path = path_raw.trim_end_matches('/').to_owned();

    Ok(ParsedHttpUrl {
        secure,
        host,
        port,
        base_path,
    })
}

fn parse_port(raw: &str) -> Result<u16, String> {
    let p = raw
        .parse::<u16>()
        .map_err(|_| format!("invalid port '{raw}'"))?;
    if p == 0 {
        return Err("port cannot be 0".to_owned());
    }
    Ok(p)
}

/// Joins a parsed base path (without trailing `/`) and an API endpoint path.
pub fn join_url_path(base_path: &str, endpoint_path: &str) -> String {
    let base = base_path.trim_end_matches('/');
    let ep = endpoint_path.trim_start_matches('/');
    if base.is_empty() {
        format!("/{ep}")
    } else {
        format!("{base}/{ep}")
    }
}

/// Path for `GET /v1/servers?proto=<proto_version>`.
pub fn servers_endpoint_path(proto_version: u32) -> String {
    format!("/v1/servers?proto={proto_version}")
}

/// Path for `GET /v1/servers/{server_id}` and `GET /v1/icon/{server_id}` (0.20.0). Only a
/// 32-hex id is put in a path.
fn server_path(kind: &str, server_id: &str) -> Result<String, String> {
    if server_id.len() != 32 || !server_id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("server id must be 32 hex characters".to_owned());
    }
    Ok(format!("/v1/{kind}/{server_id}"))
}

/// Path for `POST /v1/heartbeat`.
pub const fn heartbeat_endpoint_path() -> &'static str {
    "/v1/heartbeat"
}

/// Path for `DELETE /v1/heartbeat/{server_id}`.
pub fn delete_heartbeat_endpoint_path(server_id: &str) -> String {
    format!("/v1/heartbeat/{server_id}")
}

/// Truncates `s` to at most `max_chars` Unicode scalar values on a valid character boundary.
pub fn truncate_chars(s: &str, max_chars: usize) -> String {
    match s.char_indices().nth(max_chars) {
        Some((byte_idx, _)) => s[..byte_idx].to_owned(),
        None => s.to_owned(),
    }
}

/// Returns `true` for control or invisible formatting/bidi characters that must be stripped from
/// untrusted display strings and heartbeat fields.
fn is_disallowed_display_char(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{200B}'..='\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2066}'..='\u{2069}'
                | '\u{FEFF}'
        )
}

/// Strips control/bidi characters from an untrusted display string, trims outer whitespace, and
/// truncates to `max_chars` characters on a character boundary.
pub fn sanitize_display_text(raw: &str, max_chars: usize) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|&c| !is_disallowed_display_char(c))
        .collect();
    let trimmed = cleaned.trim();
    truncate_chars(trimmed, max_chars).trim_end().to_owned()
}

/// Formats `"<player_name>'s session"` cut to 32 characters on a character boundary.
pub fn format_session_name(player_name: &str) -> String {
    let host = sanitize_display_text(player_name, MAX_DISPLAY_CHARS);
    let host = if host.is_empty() { "Player" } else { &host };
    let full = format!("{host}'s session");
    truncate_chars(&full, MAX_DISPLAY_CHARS).trim_end().to_owned()
}

/// Parameters needed to build a [`HeartbeatRequest`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeartbeatParams<'a> {
    pub server_id: &'a str,
    pub secret: &'a str,
    pub player_name: &'a str,
    pub players: u16,
    pub max_players: u16,
    pub mp_version: &'a str,
    pub proto_version: u32,
    pub uses_tunnel: bool,
    pub tunnel_url: Option<&'a str>,
    pub server_port: u16,
    pub coop: bool,
    /// Host's own words for the list (`server_description` in `mp.ini`); empty = none.
    pub description: &'a str,
    pub uptime_s: u64,
    pub caps: u32,
    pub password: bool,
    /// Public half of the in-process server's key; `None` leaves `server_key` out.
    pub server_key: Option<[u8; 32]>,
}

/// Builds a validated [`HeartbeatRequest`] ready to serialize as JSON.
pub fn build_heartbeat_request(params: HeartbeatParams<'_>) -> Result<HeartbeatRequest, String> {
    let name = format_session_name(params.player_name);
    let mut host_name = sanitize_display_text(params.player_name, MAX_DISPLAY_CHARS);
    if host_name.is_empty() {
        host_name = "Player".to_owned();
    }
    let max_players = params.max_players.max(1);
    let players = params.players.min(max_players);

    let (address, port) = if params.uses_tunnel {
        let url = params
            .tunnel_url
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "tunnel URL is not ready yet".to_owned())?;
        (Some(url.to_owned()), None)
    } else {
        if params.server_port == 0 {
            return Err("server port cannot be 0".to_owned());
        }
        (None, Some(params.server_port))
    };

    Ok(HeartbeatRequest {
        server_id: params.server_id.to_owned(),
        secret: params.secret.to_owned(),
        name,
        host_name,
        players,
        max_players,
        mp_version: params.mp_version.to_owned(),
        proto_version: params.proto_version,
        address,
        port,
        uses_tunnel: params.uses_tunnel,
        region: None,
        coop: params.coop,
        description: Some(sanitize_display_text(params.description, vicelink_mp_proto::listing::MAX_DESCRIPTION_CHARS))
            .filter(|d| !d.is_empty()),
        uptime_s: Some(params.uptime_s.min(vicelink_mp_proto::listing::MAX_UPTIME_S)),
        caps: Some(params.caps),
        password: params.password,
        requires_account: false,
        server_key: params.server_key.map(|k| vicelink_mp_proto::secure::to_hex(&k)),
    })
}

/// Serializes a [`HeartbeatRequest`] to UTF-8 JSON bytes.
pub fn serialize_heartbeat_request(req: &HeartbeatRequest) -> Result<Vec<u8>, String> {
    serde_json::to_vec(req).map_err(|e| format!("failed to encode heartbeat JSON: {e}"))
}

fn extract_http_error(status: u32, body: &[u8]) -> String {
    if !body.is_empty()
        && body.len() <= MAX_RESPONSE_BODY_BYTES
        && let Ok(err) = serde_json::from_slice::<ErrorResponse>(body)
    {
        let clean = sanitize_display_text(&err.error, 96);
        if !clean.is_empty() {
            return format!("HTTP {status}: {clean}");
        }
    }
    format!("HTTP {status}")
}

/// Parses an HTTP response from `GET /v1/servers`. Never panics on garbage or oversized bodies.
pub fn parse_server_list_response(status: u32, body: &[u8]) -> Result<Vec<ServerEntry>, String> {
    Ok(parse_listed_servers(status, body)?.into_iter().map(|s| s.entry).collect())
}

/// [`parse_server_list_response`] keeping the 0.20.0 listing fields.
pub fn parse_listed_servers(status: u32, body: &[u8]) -> Result<Vec<ListedServer>, String> {
    if body.len() > MAX_RESPONSE_BODY_BYTES {
        return Err("response exceeded 256 KiB limit".to_owned());
    }
    if status != 200 {
        return Err(extract_http_error(status, body));
    }
    let parsed: ServerListResponse =
        serde_json::from_slice(body).map_err(|e| format!("invalid server list JSON: {e}"))?;
    Ok(parsed.servers)
}

/// Parses an HTTP response from `POST /v1/heartbeat`. Never panics on garbage or oversized bodies.
pub fn parse_heartbeat_response(status: u32, body: &[u8]) -> Result<HeartbeatResponse, String> {
    if body.len() > MAX_RESPONSE_BODY_BYTES {
        return Err("response exceeded 256 KiB limit".to_owned());
    }
    if status != 200 {
        return Err(extract_http_error(status, body));
    }
    serde_json::from_slice::<HeartbeatResponse>(body)
        .map_err(|e| format!("invalid heartbeat response JSON: {e}"))
}

/// Parses an HTTP response from `DELETE /v1/heartbeat/{id}`.
pub fn parse_delete_response(status: u32, body: &[u8]) -> Result<(), String> {
    if body.len() > MAX_RESPONSE_BODY_BYTES {
        return Err("response exceeded 256 KiB limit".to_owned());
    }
    if status == 204 || status == 200 {
        return Ok(());
    }
    Err(extract_http_error(status, body))
}

/// Generates a fresh random 128-bit hex `server_id` (32 lowercase hex chars) and a random
/// secret (32 lowercase hex chars, >= 16 characters). Never log the returned secret.
pub fn generate_server_identity() -> (String, String) {
    let mut raw = [0u8; 32];
    fill_random_bytes(&mut raw);
    (hex_encode(&raw[..16]), hex_encode(&raw[16..]))
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}

#[cfg(windows)]
fn fill_random_bytes(dst: &mut [u8]) {
    use windows_sys::Win32::Security::Cryptography::{
        BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom,
    };

    let status = unsafe {
        BCryptGenRandom(
            std::ptr::null_mut(),
            dst.as_mut_ptr(),
            dst.len() as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status == 0 {
        return;
    }
    fallback_random_bytes(dst);
}

#[cfg(not(windows))]
fn fill_random_bytes(dst: &mut [u8]) {
    fallback_random_bytes(dst);
}

fn fallback_random_bytes(dst: &mut [u8]) {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static COUNTER: AtomicU64 = AtomicU64::new(1);
    let now_ns = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    let pid = u64::from(std::process::id());
    for chunk in dst.chunks_mut(8) {
        let mut h = RandomState::new().build_hasher();
        h.write_u64(now_ns);
        h.write_u64(pid);
        h.write_u64(COUNTER.fetch_add(1, Ordering::Relaxed));
        let val = h.finish().to_le_bytes();
        chunk.copy_from_slice(&val[..chunk.len()]);
    }
}

// ---------------------------------------------------------------------------
// Public Blocking Master API (WinHTTP)
// ---------------------------------------------------------------------------

/// Fetches the public server list for our [`PROTO_VERSION`] (`GET /v1/servers?proto=N`).
pub fn fetch_servers(master_url: &str) -> Result<Vec<ServerEntry>, String> {
    let parsed = parse_master_url(master_url)?;
    let path = join_url_path(&parsed.base_path, &servers_endpoint_path(u32::from(PROTO_VERSION)));
    let (status, body) = http_get(&parsed, &path)?;
    parse_server_list_response(status, &body)
}

/// Every listed server with the 0.20.0 listing fields (description, tags, icon hash, ...), every
/// version: the browser marks another version red with its reason (`menu::browser::compat`).
pub fn fetch_listed_servers(master_url: &str) -> Result<Vec<ListedServer>, String> {
    let parsed = parse_master_url(master_url)?;
    let path = join_url_path(&parsed.base_path, "/v1/servers");
    let (status, body) = http_get(&parsed, &path)?;
    parse_listed_servers(status, &body)
}

/// One server with its full mod list (`GET /v1/servers/{server_id}`, 0.20.0).
pub fn fetch_server(master_url: &str, server_id: &str) -> Result<ListedServer, String> {
    let parsed = parse_master_url(master_url)?;
    let path = join_url_path(&parsed.base_path, &server_path("servers", server_id)?);
    let (status, body) = http_get(&parsed, &path)?;
    if status != 200 {
        return Err(extract_http_error(status, &body));
    }
    let parsed: ServerDetailResponse = serde_json::from_slice(&body).map_err(|e| format!("invalid server JSON: {e}"))?;
    Ok(parsed.server)
}

/// Checks a downloaded icon: PNG or GIF by its header (at most 64 KB and 256x256, never
/// decoded here) and, when the list gave one, the same SHA-256 as `icon_hash`.
pub fn check_icon(
    status: u32,
    body: &[u8],
    expected_hash: Option<&str>,
) -> Result<vicelink_mp_proto::listing::IconKind, String> {
    if status != 200 {
        return Err(extract_http_error(status, body));
    }
    let (kind, _, _) = vicelink_mp_proto::listing::icon_info(body)?;
    if let Some(h) = expected_hash
        && !vicelink_mp_proto::listing::sha256_hex(body).eq_ignore_ascii_case(h)
    {
        return Err("icon does not match the list's icon_hash".to_owned());
    }
    Ok(kind)
}

/// A server's icon (`GET /v1/icon/{server_id}`, 0.20.0), checked with [`check_icon`]. The
/// download stops past 64 KB.
pub fn fetch_icon(
    master_url: &str,
    server_id: &str,
    expected_hash: Option<&str>,
) -> Result<(vicelink_mp_proto::listing::IconKind, Vec<u8>), String> {
    let parsed = parse_master_url(master_url)?;
    let path = join_url_path(&parsed.base_path, &server_path("icon", server_id)?);
    let (status, body) = winhttp_request_capped(
        "GET",
        &parsed,
        &path,
        &[("Accept", "image/png, image/gif")],
        None,
        vicelink_mp_proto::listing::ICON_MAX_BYTES,
    )?;
    let kind = check_icon(status, &body, expected_hash)?;
    Ok((kind, body))
}

/// `GET <list>/<endpoint>`, reading at most `max_body` bytes (the list's HTTP timeout applies).
pub fn get_capped(master_url: &str, endpoint: &str, accept: &str, max_body: usize) -> Result<(u32, Vec<u8>), String> {
    let parsed = parse_master_url(master_url)?;
    let path = join_url_path(&parsed.base_path, endpoint);
    winhttp_request_capped("GET", &parsed, &path, &[("Accept", accept)], None, max_body)
}

/// Sends a server heartbeat (`POST /v1/heartbeat`) to register or refresh a hosted session.
pub fn send_heartbeat(master_url: &str, req: &HeartbeatRequest) -> Result<HeartbeatResponse, String> {
    let parsed = parse_master_url(master_url)?;
    let path = join_url_path(&parsed.base_path, heartbeat_endpoint_path());
    let json_bytes = serialize_heartbeat_request(req)?;
    let (status, body) = http_post_json(&parsed, &path, &json_bytes)?;
    parse_heartbeat_response(status, &body)
}

/// Removes a hosted session from the public list (`DELETE /v1/heartbeat/{id}`).
pub fn delete_heartbeat(master_url: &str, server_id: &str, secret: &str) -> Result<(), String> {
    let parsed = parse_master_url(master_url)?;
    let path = join_url_path(&parsed.base_path, &delete_heartbeat_endpoint_path(server_id));
    let (status, body) = http_delete(&parsed, &path, &[(SERVER_SECRET_HEADER, secret)])?;
    parse_delete_response(status, &body)
}

/// `POST /v1/auth/start` reply (0.5.0 accounts, `cloud/src/index.js`).
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct AuthStart {
    pub login_id: String,
    pub poll_secret: String,
    pub url: String,
    pub expires_in_secs: u64,
}

/// One `POST /v1/auth/poll` answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AuthPoll {
    Pending,
    Done { token: String, name: String },
}

#[derive(Deserialize)]
struct AuthDoneBody {
    token: String,
    name: String,
}

#[derive(Deserialize)]
struct TicketBody {
    ticket: String,
}

fn auth_post(master_url: &str, endpoint: &str, bearer: Option<&str>, body: &[u8]) -> Result<(u32, Vec<u8>), String> {
    auth_request("POST", master_url, endpoint, bearer, body)
}

/// Replaces our online profile (`PUT /v1/profile`, 0.7.0: the stats).
pub fn put_profile(master_url: &str, token: &str, body: &[u8]) -> Result<(), String> {
    let (status, resp) = auth_request("PUT", master_url, "/v1/profile", Some(token), body)?;
    if status == 200 { Ok(()) } else { Err(extract_http_error(status, &resp)) }
}

/// Our online profile (`GET /v1/profile`): the `profile` object as saved.
pub fn get_profile(master_url: &str, token: &str) -> Result<serde_json::Value, String> {
    let (status, resp) = auth_request("GET", master_url, "/v1/profile", Some(token), b"")?;
    if status != 200 {
        return Err(extract_http_error(status, &resp));
    }
    let v: serde_json::Value = serde_json::from_slice(&resp).map_err(|e| format!("profile reply is not JSON: {e}"))?;
    Ok(v.get("profile").cloned().unwrap_or(serde_json::Value::Null))
}

fn auth_request(method: &str, master_url: &str, endpoint: &str, bearer: Option<&str>, body: &[u8]) -> Result<(u32, Vec<u8>), String> {
    let parsed = parse_master_url(master_url)?;
    if !parsed.secure && !vicelink_mp_server::winhttp::is_loopback_host(&parsed.host) {
        return Err("sign-in needs an https:// server list".to_owned());
    }
    let path = join_url_path(&parsed.base_path, endpoint);
    let auth = bearer.map(|t| format!("Bearer {t}"));
    let mut headers = vec![("Content-Type", "application/json"), ("Accept", "application/json")];
    if let Some(a) = auth.as_deref() {
        headers.push(("Authorization", a));
    }
    winhttp_request(method, &parsed, &path, &headers, (!body.is_empty()).then_some(body))
}

/// Starts a Fluxer sign-in: the reply holds the page to open and the poll secret.
pub fn auth_start(master_url: &str) -> Result<AuthStart, String> {
    let (status, body) = auth_post(master_url, "/v1/auth/start", None, b"{}")?;
    if status != 200 {
        return Err(extract_http_error(status, &body));
    }
    let s: AuthStart = serde_json::from_slice(&body).map_err(|e| format!("invalid sign-in reply: {e}"))?;
    // The page must be on the list service itself, never somewhere a reply could point us.
    let base = parse_master_url(master_url)?;
    let page = parse_master_url(&s.url)?;
    if page.host != base.host || page.secure != base.secure || page.port != base.port {
        return Err("sign-in page is not on the server list's own address".to_owned());
    }
    Ok(s)
}

pub fn parse_auth_poll(status: u32, body: &[u8]) -> Result<AuthPoll, String> {
    match status {
        202 => Ok(AuthPoll::Pending),
        200 => {
            let d: AuthDoneBody = serde_json::from_slice(body).map_err(|e| format!("invalid sign-in reply: {e}"))?;
            if d.token.is_empty() || d.token.len() > 1024 || !d.token.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)) {
                return Err("invalid sign-in token".to_owned());
            }
            Ok(AuthPoll::Done { token: d.token, name: sanitize_display_text(&d.name, MAX_DISPLAY_CHARS) })
        }
        _ => Err(extract_http_error(status, body)),
    }
}

pub fn auth_poll(master_url: &str, start: &AuthStart) -> Result<AuthPoll, String> {
    let body = serde_json::json!({ "login_id": start.login_id, "poll_secret": start.poll_secret }).to_string();
    let (status, resp) = auth_post(master_url, "/v1/auth/poll", None, body.as_bytes())?;
    parse_auth_poll(status, &resp)
}

/// A one-use join ticket (32 hex) for `/auth` on the server we just joined.
pub fn auth_ticket(master_url: &str, token: &str) -> Result<String, String> {
    let (status, body) = auth_post(master_url, "/v1/auth/ticket", Some(token), b"{}")?;
    if status != 200 {
        return Err(extract_http_error(status, &body));
    }
    let t: TicketBody = serde_json::from_slice(&body).map_err(|e| format!("invalid ticket reply: {e}"))?;
    if t.ticket.len() != 32 || !t.ticket.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("invalid ticket".to_owned());
    }
    Ok(t.ticket)
}

fn http_get(url: &ParsedHttpUrl, path: &str) -> Result<(u32, Vec<u8>), String> {
    winhttp_request("GET", url, path, &[("Accept", "application/json")], None)
}

fn http_post_json(url: &ParsedHttpUrl, path: &str, body: &[u8]) -> Result<(u32, Vec<u8>), String> {
    winhttp_request(
        "POST",
        url,
        path,
        &[
            ("Content-Type", "application/json"),
            ("Accept", "application/json"),
        ],
        Some(body),
    )
}

fn http_delete(
    url: &ParsedHttpUrl,
    path: &str,
    headers: &[(&str, &str)],
) -> Result<(u32, Vec<u8>), String> {
    winhttp_request("DELETE", url, path, headers, None)
}

/// HTTP(S) through WinHTTP (system proxy and certificate store); shared with the dedicated
/// server (`vicelink_mp_server::winhttp`, 0.5.0).
fn winhttp_request(
    method: &str,
    url: &ParsedHttpUrl,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
) -> Result<(u32, Vec<u8>), String> {
    winhttp_request_capped(method, url, path, headers, body, MAX_RESPONSE_BODY_BYTES)
}

fn winhttp_request_capped(
    method: &str,
    url: &ParsedHttpUrl,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
    max_body: usize,
) -> Result<(u32, Vec<u8>), String> {
    vicelink_mp_server::winhttp::request(&vicelink_mp_server::winhttp::Request {
        secure: url.secure,
        host: &url.host,
        port: url.port,
        method,
        path,
        headers,
        body,
        user_agent: &user_agent(),
        timeout_ms: HTTP_TIMEOUT_MS,
        max_body,
    })
}

#[cfg(test)]
mod tests {
    /// Against the real Worker (`node cloud/test/serve.js 8787`); skipped unless
    /// `VICELINK_WORKER_URL` is set.
    #[test]
    #[ignore]
    fn worker_list_and_sign_in_roundtrip() {
        let Ok(base) = std::env::var("VICELINK_WORKER_URL") else { return };
        let (id, secret) = generate_server_identity();
        let req = HeartbeatRequest {
            server_id: id.clone(), secret: secret.clone(), name: "Cross test".into(), host_name: "Tide".into(),
            players: 1, max_players: 8, mp_version: "1.0.2".into(), proto_version: u32::from(PROTO_VERSION),
            address: None, port: Some(27460), uses_tunnel: false, region: None, coop: true,
            description: Some("Cross test server".into()), uptime_s: Some(5), caps: Some(1), password: false, requires_account: false, server_key: None,
        };
        let hb = send_heartbeat(&base, &req).expect("heartbeat");
        assert_eq!(hb.address, "127.0.0.1:27460");
        assert!(fetch_servers(&base).unwrap().iter().any(|s| s.server_id == id));
        // 0.20.0: listing fields, the single-server reply and an icon round trip.
        let listed = fetch_server(&base, &id).expect("one server");
        assert_eq!((listed.entry.coop, listed.listing.description.as_deref(), listed.listing.uptime_s), (true, Some("Cross test server"), Some(5)));
        let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13, b'I', b'H', b'D', b'R'];
        png.extend_from_slice(&[0, 0, 0, 24, 0, 0, 0, 24, 8, 6, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82]);
        let parsed = parse_master_url(&base).unwrap();
        let (st, _) = winhttp_request("PUT", &parsed, &format!("/v1/icon/{id}"), &[(SERVER_SECRET_HEADER, &secret), ("Content-Type", "image/png")], Some(&png)).unwrap();
        assert_eq!(st, 200);
        let hash = fetch_listed_servers(&base).unwrap().into_iter().find(|s| s.entry.server_id == id).and_then(|s| s.listing.icon_hash).expect("icon_hash");
        let (kind, bytes) = fetch_icon(&base, &id, Some(&hash)).expect("icon");
        assert_eq!((kind, bytes), (vicelink_mp_proto::listing::IconKind::Png, png));
        delete_heartbeat(&base, &id, &secret).expect("delete");
        assert!(!fetch_servers(&base).unwrap().iter().any(|s| s.server_id == id));

        let start = auth_start(&base).expect("start");
        assert_eq!(auth_poll(&base, &start).unwrap(), AuthPoll::Pending);
        // What the browser would do after Fluxer: hit the callback.
        let parsed = parse_master_url(&base).unwrap();
        let (st, _) = winhttp_request("GET", &parsed, &format!("/v1/auth/callback?state={}&code=ok", start.login_id), &[], None).unwrap();
        assert_eq!(st, 200);
        let AuthPoll::Done { token, name } = auth_poll(&base, &start).unwrap() else { panic!("not done") };
        assert_eq!(name, "Tide");
        let ticket = auth_ticket(&base, &token).expect("ticket");
        assert_eq!(ticket.len(), 32);
        std::fs::write(std::env::temp_dir().join("g2mp_ticket.txt"), &ticket).unwrap();
        assert!(auth_ticket(&base, "bad.token").unwrap_err().starts_with("HTTP 401"));
    }

    use super::*;

    /// The 0.20.0 fields with plain values, for `..params_extra()`.
    fn params_extra() -> HeartbeatParams<'static> {
        HeartbeatParams {
            server_id: "",
            secret: "",
            player_name: "",
            players: 0,
            max_players: 1,
            mp_version: "",
            proto_version: 1,
            uses_tunnel: false,
            tunnel_url: None,
            server_port: 1,
            coop: false,
            description: "",
            uptime_s: 0,
            caps: 0,
            password: false,
            server_key: None,
        }
    }

    #[test]
    fn heartbeat_sends_coop_description_and_flags() {
        let req = build_heartbeat_request(HeartbeatParams {
            server_id: "0123456789abcdef0123456789abcdef",
            secret: "0123456789abcdef0123456789abcdef",
            player_name: "Tide",
            players: 1,
            max_players: 6,
            mp_version: MP_VERSION,
            proto_version: u32::from(PROTO_VERSION),
            uses_tunnel: false,
            tunnel_url: None,
            server_port: 27460,
            coop: true,
            description: "  Story missions\u{202E} together  ",
            uptime_s: 90,
            caps: vicelink_mp_proto::caps::ALL_V3,
            password: true,
            server_key: Some([0xab; 32]),
        })
        .unwrap();
        let v: serde_json::Value = serde_json::from_slice(&serialize_heartbeat_request(&req).unwrap()).unwrap();
        assert_eq!(v["coop"], true);
        assert_eq!(v["description"], "Story missions together");
        assert_eq!((v["uptime_s"].clone(), v["caps"].clone()), (serde_json::json!(90), serde_json::json!(vicelink_mp_proto::caps::ALL_V3)));
        assert_eq!((v["password"].clone(), v["requires_account"].clone()), (serde_json::json!(true), serde_json::json!(false)));
        let none = build_heartbeat_request(HeartbeatParams { description: " \n ", ..params_extra() }).unwrap();
        assert_eq!(v["server_key"], "ab".repeat(32));
        assert!(serde_json::to_value(&none).unwrap().get("description").is_none());
        assert!(serde_json::to_value(&none).unwrap().get("server_key").is_none());
    }

    #[test]
    fn parses_listing_fields_and_ignores_unknown_ones() {
        let body = br#"{"servers":[{"server_id":"0123456789abcdef0123456789abcdef","name":"RP","host_name":"Tide",
            "players":150,"max_players":200,"mp_version":"0.20.0","proto_version":4,"address":"https://a.trycloudflare.com",
            "uses_tunnel":true,"coop":false,"last_seen":1,"description":"Jobs and cars","tags":["roleplay","events"],
            "uptime_s":3600,"mods_count":2,"website":"https://example.org","direct_address":"198.51.100.4:27460",
            "requires_account":true,"password":true,"caps":524287,"encrypted":true,"icon_hash":"ab","future_field":{"x":1},
            "server_key":"0101010101010101010101010101010101010101010101010101010101010101"},
            {"server_id":"fedcba9876543210fedcba9876543210","name":"Old","host_name":"Kim","players":1,"max_players":8,
            "mp_version":"0.17.1","proto_version":4,"address":"203.0.113.9:27460","uses_tunnel":false}]}"#;
        let list = parse_listed_servers(200, body).unwrap();
        assert_eq!(list[0].entry.max_players, 200);
        let a = &list[0].listing;
        assert_eq!((a.description.as_deref(), a.tags.len(), a.mods_count), (Some("Jobs and cars"), 2, 2));
        assert_eq!((a.uptime_s, a.caps, a.direct_address.as_deref()), (Some(3600), Some(524_287), Some("198.51.100.4:27460")));
        assert!(a.requires_account && a.password && a.encrypted && a.mods.is_empty());
        let old = &list[1].listing;
        assert_eq!(list[1].entry.name, "Old");
        assert_eq!((old.description.clone(), old.caps, old.icon_hash.clone(), old.password), (None, None, None, false));
        assert_eq!(list[0].entry.server_key.as_deref(), Some("01".repeat(32).as_str()));
        assert_eq!(list[1].entry.server_key, None, "an older server without a key still parses");

        let one: ServerDetailResponse = serde_json::from_slice(
            br#"{"server":{"server_id":"0123456789abcdef0123456789abcdef","name":"RP","host_name":"Tide","players":1,
            "max_players":8,"mp_version":"0.20.0","proto_version":4,"address":"203.0.113.9:27460","uses_tunnel":false,
            "mods_count":1,"mods":[{"name":"Menu","version":"1.2","url":"https://github.com/a/menu","sha256":"00"}]},"server_time":2}"#,
        )
        .unwrap();
        assert_eq!(one.server.listing.mods[0].url, "https://github.com/a/menu");
        assert_eq!(parse_server_list_response(200, body).unwrap()[0].name, "RP", "the old entry shape still parses");
        assert!(server_path("icon", "../../v1/profile").is_err(), "only a 32-hex id goes in a path");
        assert_eq!(server_path("icon", "0123456789abcdef0123456789abcdef").unwrap(), "/v1/icon/0123456789abcdef0123456789abcdef");
    }

    #[test]
    fn icons_are_checked_by_header_size_and_hash() {
        let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13, b'I', b'H', b'D', b'R'];
        png.extend_from_slice(&[0, 0, 0, 48, 0, 0, 0, 48, 8, 6, 0, 0, 0, 0, 0, 0, 0]);
        png.extend_from_slice(&[0, 0, 0, 0, b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82]);
        let hash = vicelink_mp_proto::listing::sha256_hex(&png);
        assert_eq!(check_icon(200, &png, Some(&hash.to_uppercase())), Ok(vicelink_mp_proto::listing::IconKind::Png));
        assert_eq!(check_icon(200, &png, None), Ok(vicelink_mp_proto::listing::IconKind::Png));
        assert!(check_icon(200, &png, Some(&"0".repeat(64))).unwrap_err().contains("icon_hash"));
        assert!(check_icon(200, b"<html><script>", None).is_err());
        assert!(check_icon(404, br#"{"error":"no icon"}"#, None).unwrap_err().contains("404"));
        let mut huge = png.clone();
        huge.splice(33..33, std::iter::repeat_n(0u8, vicelink_mp_proto::listing::ICON_MAX_BYTES));
        assert!(check_icon(200, &huge, None).is_err());
        assert!(fetch_icon("https://list.example", "not-an-id", None).is_err());
    }

    #[test]
    fn parses_master_urls_and_joins_paths() {
        let u = parse_master_url("https://servers.hykits.club/").unwrap();
        assert_eq!(
            u,
            ParsedHttpUrl {
                secure: true,
                host: "servers.hykits.club".into(),
                port: 443,
                base_path: String::new(),
            }
        );
        assert_eq!(
            join_url_path(&u.base_path, &servers_endpoint_path(3)),
            "/v1/servers?proto=3"
        );
        assert_eq!(
            join_url_path(&u.base_path, heartbeat_endpoint_path()),
            "/v1/heartbeat"
        );
        assert_eq!(
            join_url_path(&u.base_path, &delete_heartbeat_endpoint_path("abc123")),
            "/v1/heartbeat/abc123"
        );

        let prefixed = parse_master_url("http://127.0.0.1:21005/api/").unwrap();
        assert!(!prefixed.secure);
        assert_eq!(prefixed.host, "127.0.0.1");
        assert_eq!(prefixed.port, 21005);
        assert_eq!(prefixed.base_path, "/api");
        assert_eq!(
            join_url_path(&prefixed.base_path, "/v1/servers?proto=3"),
            "/api/v1/servers?proto=3"
        );

        let v6 = parse_master_url("http://[::1]:8080").unwrap();
        assert_eq!(v6.host, "::1");
        assert_eq!(v6.port, 8080);

        for bad in [
            "",
            "servers.hykits.club",
            "ftp://servers.hykits.club",
            "https://",
            "https://servers.hykits.club:0",
            "https://user@servers.hykits.club",
            "https://bad host.example",
            "https://servers.hykits.club?x=1",
        ] {
            assert!(parse_master_url(bad).is_err(), "expected error for {bad:?}");
        }
    }

    #[test]
    fn builds_and_serializes_tunnel_and_direct_heartbeat_json() {
        let tunnel_req = build_heartbeat_request(HeartbeatParams {
            server_id: "0123456789abcdef0123456789abcdef",
            secret: "0123456789abcdef0123456789abcdef",
            player_name: "Tide",
            players: 3,
            max_players: 8,
            mp_version: MP_VERSION,
            proto_version: u32::from(PROTO_VERSION),
            uses_tunnel: true,
            tunnel_url: Some("https://apple-demo.trycloudflare.com"),
            server_port: 27460,
            ..params_extra()
        })
        .unwrap();

        let bytes = serialize_heartbeat_request(&tunnel_req).unwrap();
        let val: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(val["server_id"], "0123456789abcdef0123456789abcdef");
        assert_eq!(val["name"], "Tide's session");
        assert_eq!(val["host_name"], "Tide");
        assert_eq!(val["players"], 3);
        assert_eq!(val["max_players"], 8);
        assert_eq!(val["mp_version"], MP_VERSION);
        assert_eq!(val["proto_version"], u32::from(PROTO_VERSION));
        assert_eq!(val["uses_tunnel"], true);
        assert_eq!(val["address"], "https://apple-demo.trycloudflare.com");
        assert!(val.get("port").is_none(), "tunnel heartbeat must omit port");

        // Tunnel on without URL yet must refuse to build.
        assert!(
            build_heartbeat_request(HeartbeatParams {
                server_id: "0123456789abcdef0123456789abcdef",
                secret: "0123456789abcdef0123456789abcdef",
                player_name: "Tide",
                players: 1,
                max_players: 8,
                mp_version: MP_VERSION,
                proto_version: u32::from(PROTO_VERSION),
                uses_tunnel: true,
                tunnel_url: None,
                server_port: 27460,
                ..params_extra()
            })
            .is_err()
        );

        // Direct hosting sends uses_tunnel=false and port, omitting address so master infers IP.
        let direct_req = build_heartbeat_request(HeartbeatParams {
            server_id: "fedcba9876543210fedcba9876543210",
            secret: "abcdef0123456789abcdef0123456789",
            player_name: "Alex",
            players: 2,
            max_players: 16,
            mp_version: MP_VERSION,
            proto_version: u32::from(PROTO_VERSION),
            uses_tunnel: false,
            tunnel_url: None,
            server_port: 27460,
            ..params_extra()
        })
        .unwrap();
        let direct_bytes = serialize_heartbeat_request(&direct_req).unwrap();
        let dval: serde_json::Value = serde_json::from_slice(&direct_bytes).unwrap();
        assert_eq!(dval["uses_tunnel"], false);
        assert_eq!(dval["port"], 27460);
        assert!(
            dval.get("address").is_none(),
            "direct heartbeat must omit address so master resolves client IP"
        );
    }

    #[test]
    fn sanitizes_names_and_cuts_session_name_on_char_boundary() {
        assert_eq!(format_session_name("Tide"), "Tide's session");
        assert_eq!(format_session_name("  \n\t\r  "), "Player's session");

        // Long ASCII name cut to 32 chars.
        let long_name = "VeryLongPlayerNameThatExceedsTheLimit";
        let sess = format_session_name(long_name);
        assert!(sess.chars().count() <= 32);
        assert_eq!(sess.chars().count(), 32);

        // Multi-byte UTF-8 name cut safely on a char boundary without panicking.
        let multi = "é".repeat(25);
        let sess_u = format_session_name(&multi);
        assert_eq!(sess_u.chars().count(), 32);
        assert!(sess_u.ends_with("'s sess"), "{sess_u}");

        // Control chars and bidi overrides stripped from untrusted names.
        let dirty = "Bad\x00\n\r\t\u{202E}Host\x1b[31m";
        assert_eq!(sanitize_display_text(dirty, 32), "BadHost[31m");

        // Untrusted long name cut to 32 chars.
        let huge = "🦀".repeat(50);
        assert_eq!(sanitize_display_text(&huge, 32).chars().count(), 32);
    }

    #[test]
    fn parses_responses_and_rejects_garbage_and_oversized_bodies() {
        let ok_json = br#"{
            "servers": [
                {
                    "server_id": "0123456789abcdef0123456789abcdef",
                    "name": "Tide's session",
                    "host_name": "Tide",
                    "players": 3,
                    "max_players": 8,
                    "mp_version": "1.0.1",
                    "proto_version": 3,
                    "address": "https://swift-apple.trycloudflare.com",
                    "uses_tunnel": true,
                    "last_seen": 1700000000
                }
            ],
            "server_time": 1700000010,
            "count": 1
        }"#;
        let servers = parse_server_list_response(200, ok_json).unwrap();
        assert_eq!(servers.len(), 1);
        assert_eq!(servers[0].name, "Tide's session");
        assert_eq!(servers[0].players, 3);
        assert_eq!(servers[0].max_players, 8);

        // Garbage JSON and raw binary never panic.
        assert!(parse_server_list_response(200, b"not json at all").is_err());
        assert!(parse_server_list_response(200, &[0xFF, 0xFE, 0x00, 0x01]).is_err());
        assert!(parse_heartbeat_response(200, b"{truncated").is_err());

        // Oversized body (> 256 KiB) rejected cleanly without parsing.
        let oversized = vec![b' '; MAX_RESPONSE_BODY_BYTES + 1];
        let err = parse_server_list_response(200, &oversized).unwrap_err();
        assert!(err.contains("256 KiB"), "{err}");
        assert!(parse_heartbeat_response(200, &oversized).is_err());
        assert!(parse_delete_response(204, &oversized).is_err());

        // Non-200 surfaces master's JSON error field when present.
        let err_json = br#"{"error":"heartbeat sent too soon for this server_id"}"#;
        let msg = parse_heartbeat_response(429, err_json).unwrap_err();
        assert!(msg.contains("429") && msg.contains("too soon"), "{msg}");

        // Delete accepts 204 and rejects 403.
        assert!(parse_delete_response(204, b"").is_ok());
        assert!(parse_delete_response(403, br#"{"error":"server secret mismatch"}"#).is_err());
    }

    #[test]
    fn generates_valid_unique_server_identities() {
        let (id1, sec1) = generate_server_identity();
        let (id2, sec2) = generate_server_identity();
        assert_eq!(id1.len(), 32);
        assert!(id1.bytes().all(|b| b.is_ascii_hexdigit()));
        assert!(sec1.len() >= 16);
        assert!(sec1.bytes().all(|b| b.is_ascii_graphic()));
        assert_ne!(id1, id2);
        assert_ne!(sec1, sec2);
        assert_ne!(id1, sec1);
        assert_eq!(user_agent(), format!("ViceLink/{MP_VERSION}"));
    }

    #[cfg(windows)]
    #[test]
    fn winhttp_roundtrip_against_real_vicelink_master_router() {
        use std::net::SocketAddr;
        use std::sync::Arc;

        use vicelink_master::{AppState, Config, SystemClock, build_router};

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("build tokio runtime");

        let (addr, shutdown_tx, server_handle) = rt.block_on(async {
            let listener = if let Ok(base_str) = std::env::var("HANGAR_PORT_BASE") {
                let base: u16 = base_str.parse().unwrap_or(0);
                let mut bound = None;
                for offset in 0..20u16 {
                    if let Ok(l) =
                        tokio::net::TcpListener::bind(("127.0.0.1", base + offset)).await
                    {
                        bound = Some(l);
                        break;
                    }
                }
                bound.expect("bind port in HANGAR_PORT_BASE range")
            } else {
                tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap()
            };
            let addr = listener.local_addr().unwrap();
            let state = AppState::new(Config::default(), Arc::new(SystemClock::new()));
            let router = build_router(state);
            let (tx, rx) = tokio::sync::oneshot::channel::<()>();
            let handle = tokio::spawn(async move {
                axum::serve(
                    listener,
                    router.into_make_service_with_connect_info::<SocketAddr>(),
                )
                .with_graceful_shutdown(async move {
                    let _ = rx.await;
                })
                .await
                .unwrap();
            });
            (addr, tx, handle)
        });

        let master_url = format!("http://127.0.0.1:{}", addr.port());

        // 1. Initially empty.
        let initial = fetch_servers(&master_url).expect("fetch initial empty list");
        assert!(initial.is_empty());

        // 2. Register a tunnel server and a direct server via real WinHTTP POST.
        let (id1, sec1) = generate_server_identity();
        let req1 = build_heartbeat_request(HeartbeatParams {
            server_id: &id1,
            secret: &sec1,
            player_name: "Tide",
            players: 3,
            max_players: 8,
            mp_version: MP_VERSION,
            proto_version: u32::from(PROTO_VERSION),
            uses_tunnel: true,
            tunnel_url: Some("https://swift-apple-99.trycloudflare.com"),
            server_port: 27460,
            ..params_extra()
        })
        .unwrap();
        let hb1 = send_heartbeat(&master_url, &req1).expect("POST tunnel heartbeat");
        assert!(hb1.created);
        assert_eq!(hb1.address, "https://swift-apple-99.trycloudflare.com");

        let (id2, sec2) = generate_server_identity();
        let req2 = build_heartbeat_request(HeartbeatParams {
            server_id: &id2,
            secret: &sec2,
            player_name: "Alex",
            players: 1,
            max_players: 4,
            mp_version: MP_VERSION,
            proto_version: u32::from(PROTO_VERSION),
            uses_tunnel: false,
            tunnel_url: None,
            server_port: 27461,
            ..params_extra()
        })
        .unwrap();
        let hb2 = send_heartbeat(&master_url, &req2).expect("POST direct heartbeat");
        assert!(hb2.created);
        assert_eq!(hb2.address, "127.0.0.1:27461");

        // 3. GET /v1/servers?proto=<PROTO_VERSION> returns both in master's sort order (players desc).
        let listed = fetch_servers(&master_url).expect("GET /v1/servers");
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].server_id, id1);
        assert_eq!(listed[0].name, "Tide's session");
        assert_eq!(listed[0].players, 3);
        assert_eq!(listed[1].server_id, id2);
        assert_eq!(listed[1].address, "127.0.0.1:27461");

        // 4. DELETE with wrong secret fails with 403; DELETE with right secret removes entry.
        assert!(delete_heartbeat(&master_url, &id1, "wrong-secret-0000").is_err());
        delete_heartbeat(&master_url, &id1, &sec1).expect("DELETE server 1");
        let after_del = fetch_servers(&master_url).expect("GET after delete");
        assert_eq!(after_del.len(), 1);
        assert_eq!(after_del[0].server_id, id2);

        delete_heartbeat(&master_url, &id2, &sec2).expect("DELETE server 2");
        assert!(fetch_servers(&master_url).unwrap().is_empty());

        let _ = shutdown_tx.send(());
        rt.block_on(async {
            let _ = server_handle.await;
        });
    }

    #[cfg(windows)]
    #[test]
    fn winhttp_rejects_oversized_response_body_cleanly() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = if let Ok(base_str) = std::env::var("HANGAR_PORT_BASE") {
            let base: u16 = base_str.parse().unwrap_or(0);
            let mut bound = None;
            for offset in 0..20u16 {
                if let Ok(l) = TcpListener::bind(("127.0.0.1", base + offset)) {
                    bound = Some(l);
                    break;
                }
            }
            bound.expect("bind port in HANGAR_PORT_BASE range")
        } else {
            TcpListener::bind("127.0.0.1:0").unwrap()
        };
        let port = listener.local_addr().unwrap().port();

        let srv = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut req_buf = [0u8; 1024];
                let _ = stream.read(&mut req_buf);
                let big = vec![b'A'; MAX_RESPONSE_BODY_BYTES + 4096];
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    big.len()
                );
                let _ = stream.write_all(header.as_bytes());
                let _ = stream.write_all(&big);
            }
        });

        let url = format!("http://127.0.0.1:{port}");
        let err = fetch_servers(&url).expect_err("oversized HTTP response must return Err");
        assert!(err.contains("256 KiB"), "unexpected error: {err}");
        let _ = srv.join();
    }

    /// Live HTTPS check against the real list service (needs internet):
    /// `cargo test --release -p vicelink-mp live_master -- --ignored`
    #[test]
    #[ignore = "needs internet and the live list service"]
    fn live_master_list_is_reachable_over_https() {
        let servers = fetch_servers(crate::config::DEFAULT_MASTER_URL)
            .expect("live server list must answer over HTTPS");
        eprintln!("live list: {} server(s)", servers.len());
    }
}
