// SPDX-License-Identifier: GPL-3.0-or-later
//! JSON API types and strict input validation for `vicelink-master`.

use std::net::{IpAddr, SocketAddr};

use serde::{Deserialize, Serialize};

/// Exact length of a 128-bit hex `server_id`.
pub const SERVER_ID_HEX_LEN: usize = 32;
/// Minimum length of a server `secret` token.
pub const MIN_SECRET_LEN: usize = 8;
/// Maximum length of a server `secret` token.
pub const MAX_SECRET_LEN: usize = 128;
/// Maximum character length of `name`, `host_name`, `mp_version`, and `region`.
pub const MAX_TEXT_CHARS: usize = 32;
/// Server names may be longer (the mod cuts them to fit when drawn).
pub const MAX_NAME_CHARS: usize = 64;
/// Maximum length of a tunnel URL.
pub const MAX_URL_LEN: usize = 256;

/// JSON body for `POST /v1/heartbeat`.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct HeartbeatRequest {
    pub server_id: String,
    pub secret: String,
    pub name: String,
    pub host_name: String,
    pub players: u16,
    pub max_players: u16,
    pub mp_version: String,
    pub proto_version: u32,
    #[serde(default)]
    pub address: Option<String>,
    /// Used when `uses_tunnel` is `false` and `address` is omitted:
    /// the master server combines the request's source IP with this port.
    #[serde(default)]
    pub port: Option<u16>,
    pub uses_tunnel: bool,
    #[serde(default)]
    pub region: Option<String>,
    /// Co-op server (0.17.0).
    #[serde(default)]
    pub coop: Option<bool>,
    // 0.20.0 listing fields, all optional (rules in [`validate_listing`]).
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub tags: Option<Vec<String>>,
    #[serde(default)]
    pub uptime_s: Option<u64>,
    #[serde(default)]
    pub mods: Option<Vec<ModEntry>>,
    #[serde(default)]
    pub website: Option<String>,
    #[serde(default)]
    pub show_address: Option<bool>,
    #[serde(default)]
    pub direct_address: Option<String>,
    #[serde(default)]
    pub requires_account: Option<bool>,
    #[serde(default)]
    pub password: Option<bool>,
    #[serde(default)]
    pub caps: Option<u32>,
    #[serde(default)]
    pub encrypted: Option<bool>,
    /// The server's public X25519 key, 64 hex (0.20.0). Players check the server they reach
    /// against it. Only this entry's secret holder can set it (it is part of the heartbeat).
    #[serde(default)]
    pub server_key: Option<String>,
}

/// One mod a server asks players to have (0.20.0).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct ModEntry {
    pub name: String,
    pub version: String,
    pub url: String,
    pub sha256: String,
}

/// 0.20.0 listing fields as listed: each one only when set, so old clients see the old shape.
/// `mods` only in `GET /v1/servers/{id}`; the list carries `mods_count`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct Listing {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uptime_s: Option<u64>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub mods_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mods: Option<Vec<ModEntry>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub website: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direct_address: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub requires_account: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub password: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caps: Option<u32>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub encrypted: bool,
    /// Lowercase 64 hex; absent for servers that do not send one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_key: Option<String>,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// Validated, canonicalized heartbeat ready to store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedHeartbeat {
    pub server_id: String,
    pub secret: String,
    pub name: String,
    pub host_name: String,
    pub players: u16,
    pub max_players: u16,
    pub mp_version: String,
    pub proto_version: u32,
    pub address: String,
    pub uses_tunnel: bool,
    pub region: Option<String>,
    pub coop: bool,
    /// `mods` is always `Some` here (the full list).
    pub listing: Listing,
}

/// JSON response for `POST /v1/heartbeat`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HeartbeatResponse {
    pub server_id: String,
    pub address: String,
    pub last_seen: u64,
    pub expires_in_secs: u64,
    pub created: bool,
}

/// Public server entry returned by `GET /v1/servers`.
/// Never contains `secret`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PublicServerEntry {
    pub server_id: String,
    pub name: String,
    pub host_name: String,
    pub players: u16,
    pub max_players: u16,
    pub mp_version: String,
    pub proto_version: u32,
    pub address: String,
    pub uses_tunnel: bool,
    #[serde(default)]
    pub coop: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    pub last_seen: u64,
    #[serde(flatten)]
    pub listing: Listing,
}

/// JSON response for `GET /v1/servers/{server_id}` (0.20.0).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ServerDetailResponse {
    pub server: PublicServerEntry,
    pub server_time: u64,
}

/// JSON response for `GET /v1/servers`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ServerListResponse {
    pub servers: Vec<PublicServerEntry>,
    pub server_time: u64,
    pub count: usize,
}

/// JSON response for `GET /healthz`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HealthResponse {
    pub status: String,
    pub active_servers: usize,
    pub uptime_secs: u64,
}

/// JSON error body returned on 4xx/5xx responses.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ErrorResponse {
    pub error: String,
}

/// Validate and normalize a 128-bit hex `server_id` (32 lowercase hex chars).
pub fn validate_server_id(raw: &str) -> Result<String, String> {
    if raw.len() != SERVER_ID_HEX_LEN || !raw.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!(
            "server_id must be exactly {SERVER_ID_HEX_LEN} hex characters (128-bit hex)"
        ));
    }
    Ok(raw.to_ascii_lowercase())
}

/// Validate a server `secret` token.
pub fn validate_secret(raw: &str) -> Result<String, String> {
    if raw.len() < MIN_SECRET_LEN || raw.len() > MAX_SECRET_LEN {
        return Err(format!(
            "secret must be between {MIN_SECRET_LEN} and {MAX_SECRET_LEN} ASCII characters"
        ));
    }
    if !raw.bytes().all(|b| b.is_ascii_graphic()) {
        return Err("secret must contain only printable non-whitespace ASCII characters".into());
    }
    Ok(raw.to_string())
}

/// Validate a printable display string (`name`, `host_name`, `region`).
pub fn validate_printable_text(field: &str, raw: &str, max_chars: usize) -> Result<String, String> {
    if has_disallowed_char(raw) {
        return Err(format!("{field} contains non-printable or control characters"));
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("{field} must not be empty"));
    }
    if trimmed.chars().count() > max_chars {
        return Err(format!("{field} must be at most {max_chars} characters"));
    }
    Ok(trimmed.to_string())
}

/// Validate `mp_version` (printable ASCII, no whitespace, <= 32 chars).
pub fn validate_mp_version(raw: &str) -> Result<String, String> {
    if raw.is_empty() || raw.len() > MAX_TEXT_CHARS {
        return Err(format!(
            "mp_version must be between 1 and {MAX_TEXT_CHARS} characters"
        ));
    }
    if !raw.bytes().all(|b| b.is_ascii_graphic()) {
        return Err("mp_version must contain only printable non-whitespace ASCII".into());
    }
    Ok(raw.to_string())
}

/// Validate an optional `region` string. Empty/whitespace-only normalizes to `None`.
pub fn validate_region(raw: Option<&str>) -> Result<Option<String>, String> {
    let Some(r) = raw else {
        return Ok(None);
    };
    if has_disallowed_char(r) {
        return Err("region contains non-printable or control characters".into());
    }
    let trimmed = r.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().count() > MAX_TEXT_CHARS {
        return Err(format!(
            "region must be at most {MAX_TEXT_CHARS} characters"
        ));
    }
    Ok(Some(trimmed.to_string()))
}

/// Validate an `https://<subdomain>.trycloudflare.com` tunnel URL.
pub fn validate_tunnel_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_URL_LEN {
        return Err(format!(
            "tunnel address must be between 1 and {MAX_URL_LEN} characters"
        ));
    }
    let Some(rest) = trimmed.strip_prefix("https://") else {
        return Err("tunnel address must start with https://".into());
    };
    let rest = rest.strip_suffix('/').unwrap_or(rest);
    if rest.is_empty() {
        return Err("tunnel address is missing host".into());
    }
    if rest.bytes().any(|b| {
        !b.is_ascii_graphic()
            || matches!(b, b'/' | b'?' | b'#' | b'@' | b'\\' | b'[' | b']')
    }) {
        return Err("tunnel address must be a plain https://<sub.trycloudflare.com> URL".into());
    }

    let host = match rest.split_once(':') {
        Some((h, port_str)) => {
            if port_str != "443" {
                return Err("tunnel address may only use default HTTPS port 443".into());
            }
            h
        }
        None => rest,
    };

    let host_lower = host.to_ascii_lowercase();
    if host_lower.len() > 253 {
        return Err("tunnel host is too long".into());
    }
    let Some(subdomain) = host_lower.strip_suffix(".trycloudflare.com") else {
        return Err("tunnel address host must be a subdomain of trycloudflare.com".into());
    };
    if subdomain.is_empty() {
        return Err("tunnel address must include a subdomain before .trycloudflare.com".into());
    }
    for label in subdomain.split('.') {
        if label.is_empty() || label.len() > 63 {
            return Err("tunnel host contains an invalid DNS label".into());
        }
        if label.starts_with('-') || label.ends_with('-') {
            return Err("tunnel host DNS labels must not start or end with '-'".into());
        }
        if !label
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return Err("tunnel host contains invalid characters".into());
        }
    }

    Ok(format!("https://{host_lower}"))
}

/// Validate a direct `ip:port` address, or derive it from `client_ip` + `port` when omitted.
pub fn resolve_direct_address(
    address: Option<&str>,
    port: Option<u16>,
    client_ip: IpAddr,
) -> Result<String, String> {
    let raw = address.map(str::trim).filter(|s| !s.is_empty());
    if let Some(addr_str) = raw {
        let sock: SocketAddr = addr_str.parse().map_err(|_| {
            "address must be a plain ip:port (or [ipv6]:port) when uses_tunnel is false"
        })?;
        if sock.port() == 0 {
            return Err("address port must be between 1 and 65535".into());
        }
        if sock.ip().is_unspecified() {
            return Err("address IP must not be unspecified (0.0.0.0 or ::)".into());
        }
        if let Some(p) = port {
            if p != sock.port() {
                return Err("port field does not match the port in address".into());
            }
        }
        Ok(sock.to_string())
    } else {
        let p = port.ok_or_else(|| {
            "port is required when uses_tunnel is false and address is omitted"
        })?;
        if p == 0 {
            return Err("port must be between 1 and 65535".into());
        }
        if client_ip.is_unspecified() {
            return Err("cannot derive address from an unspecified client IP".into());
        }
        Ok(SocketAddr::new(client_ip, p).to_string())
    }
}

/// Validate the full [`HeartbeatRequest`] against all safety rules.
pub fn validate_heartbeat(
    req: &HeartbeatRequest,
    client_ip: IpAddr,
    max_players_limit: u16,
) -> Result<ValidatedHeartbeat, String> {
    let server_id = validate_server_id(&req.server_id)?;
    let secret = validate_secret(&req.secret)?;
    let name = validate_printable_text("name", &req.name, MAX_NAME_CHARS)?;
    let host_name = validate_printable_text("host_name", &req.host_name, MAX_TEXT_CHARS)?;
    let mp_version = validate_mp_version(&req.mp_version)?;

    if req.proto_version == 0 {
        return Err("proto_version must be >= 1".into());
    }
    if req.max_players == 0 || req.max_players > max_players_limit {
        return Err(format!(
            "max_players must be between 1 and {max_players_limit}"
        ));
    }
    if req.players > req.max_players {
        return Err("players must be <= max_players".into());
    }

    let address = if req.uses_tunnel {
        let raw = req
            .address
            .as_deref()
            .ok_or_else(|| "address is required when uses_tunnel is true")?;
        validate_tunnel_url(raw)?
    } else {
        resolve_direct_address(req.address.as_deref(), req.port, client_ip)?
    };

    let region = validate_region(req.region.as_deref())?;
    let listing = validate_listing(req)?;

    Ok(ValidatedHeartbeat {
        server_id,
        secret,
        name,
        host_name,
        players: req.players,
        max_players: req.max_players,
        mp_version,
        proto_version: req.proto_version,
        address,
        uses_tunnel: req.uses_tunnel,
        region,
        coop: req.coop == Some(true),
        listing,
    })
}

// ---------- 0.20.0 listing fields (same rules and messages as cloud/src/index.js and
// crates/vicelink-mp-proto/src/listing.rs; this crate builds alone, see deploy/Dockerfile) ----------

/// The only tags a listing may carry.
pub const TAGS: [&str; 10] = [
    "roleplay", "coop", "pvp", "freeroam", "racing", "drift", "duel", "chill", "hardcore", "events",
];
/// Where a mod's public page must be.
pub const MOD_HOSTS: [&str; 2] = ["github.com", "git.gtahub.st"];
/// Largest `uptime_s` accepted (10 years).
pub const MAX_UPTIME_S: u64 = 10 * 365 * 86_400;
const MAX_LISTING_URL: usize = 200;

/// A plain `https://host/path`: no user name, no port, no IP host, printable ASCII only.
/// `hosts` empty = any host, else exactly one of them.
pub fn validate_https_url(field: &str, raw: &str, hosts: &[&str]) -> Result<String, String> {
    let t = raw.trim();
    if t.is_empty() || t.len() > MAX_LISTING_URL {
        return Err(format!("{field} must be 1 to {MAX_LISTING_URL} characters"));
    }
    let plain = |b: u8| b.is_ascii_graphic() && !b"\"<>\\^`{|}".contains(&b);
    let Some(rest) = t.strip_prefix("https://").filter(|_| t.bytes().all(plain)) else {
        return Err(format!("{field} must be a plain https:// address"));
    };
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (host, path) = rest.split_at(end);
    if host.contains(['@', ':']) {
        return Err(format!("{field} must not contain a user name or port"));
    }
    let host = host.to_ascii_lowercase();
    let labels: Vec<&str> = host.split('.').collect();
    let label_ok = |l: &&str| {
        !l.is_empty()
            && l.len() <= 63
            && !l.starts_with('-')
            && !l.ends_with('-')
            && l.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    };
    if host.len() > 253
        || labels.len() < 2
        || !labels.iter().all(label_ok)
        || labels[labels.len() - 1].bytes().all(|b| b.is_ascii_digit())
    {
        return Err(format!("{field} must use a domain name"));
    }
    if !hosts.is_empty() && !hosts.contains(&host.as_str()) {
        return Err(format!("{field} host must be {}", hosts.join(" or ")));
    }
    Ok(format!("https://{host}{path}"))
}

fn validate_mod(m: &ModEntry) -> Result<ModEntry, String> {
    let name = m.name.trim();
    if has_disallowed_char(&m.name) || name.is_empty() || name.chars().count() > 40 {
        return Err("mod name must be 1 to 40 printable characters".into());
    }
    let version = m.version.trim();
    if version.is_empty() || version.len() > 16 || !version.bytes().all(|b| b.is_ascii_graphic()) {
        return Err("mod version must be 1 to 16 printable ASCII characters".into());
    }
    let url = validate_https_url("mod url", &m.url, &MOD_HOSTS)?;
    let sha = m.sha256.trim();
    if sha.len() != 64 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("mod sha256 must be 64 hex characters".into());
    }
    Ok(ModEntry { name: name.into(), version: version.into(), url, sha256: sha.to_ascii_lowercase() })
}

/// The 0.20.0 listing fields. `show_address = false` hides `direct_address`; a direct server
/// (no tunnel) cannot hide its address, players would have no way in.
pub fn validate_listing(req: &HeartbeatRequest) -> Result<Listing, String> {
    let show = req.show_address != Some(false);
    if !show && !req.uses_tunnel {
        return Err("show_address = false needs uses_tunnel = true (players have no other way in)".into());
    }
    let mut direct_address = None;
    if let Some(raw) = req.direct_address.as_deref() {
        if !req.uses_tunnel {
            return Err("direct_address is only for tunnel servers (address is the direct one)".into());
        }
        let sock: SocketAddr = raw
            .trim()
            .parse()
            .ok()
            .filter(|s: &SocketAddr| s.port() != 0 && !s.ip().is_unspecified())
            .ok_or("direct_address must be a plain public ip:port")?;
        direct_address = show.then(|| sock.to_string());
    }
    let description = match req.description.as_deref() {
        None => None,
        Some(d) if has_disallowed_char(d) => {
            return Err("description contains non-printable or control characters".into());
        }
        Some(d) if d.trim().chars().count() > 200 => return Err("description must be at most 200 characters".into()),
        Some(d) => Some(d.trim().to_owned()).filter(|d| !d.is_empty()),
    };
    let mut tags: Vec<String> = Vec::new();
    for t in req.tags.iter().flatten() {
        let t = t.trim().to_ascii_lowercase();
        if !TAGS.contains(&t.as_str()) {
            return Err(format!("tags must be from: {}", TAGS.join(", ")));
        }
        if !tags.contains(&t) {
            tags.push(t);
        }
    }
    if tags.len() > 5 {
        return Err("tags: at most 5".into());
    }
    let mods = req.mods.clone().unwrap_or_default();
    if mods.len() > 20 {
        return Err("mods: at most 20".into());
    }
    let mods = mods.iter().map(validate_mod).collect::<Result<Vec<_>, _>>()?;
    if req.uptime_s.is_some_and(|u| u > MAX_UPTIME_S) {
        return Err(format!("uptime_s must be between 0 and {MAX_UPTIME_S}"));
    }
    let website = match req.website.as_deref() {
        None | Some("") => None,
        Some(w) => Some(validate_https_url("website", w, &[])?),
    };
    let server_key = match req.server_key.as_deref() {
        None => None,
        Some(k) if k.len() == 64 && k.bytes().all(|b| b.is_ascii_hexdigit()) => Some(k.to_ascii_lowercase()),
        Some(_) => return Err("server_key must be 64 hex characters".into()),
    };
    Ok(Listing {
        description,
        tags,
        uptime_s: req.uptime_s,
        mods_count: mods.len(),
        mods: Some(mods),
        website,
        direct_address,
        requires_account: req.requires_account == Some(true),
        password: req.password == Some(true),
        caps: req.caps,
        encrypted: req.encrypted == Some(true),
        server_key,
    })
}

fn has_disallowed_char(s: &str) -> bool {
    s.chars().any(|c| {
        c.is_control()
            || matches!(
                c,
                '\u{200B}'..='\u{200F}'
                    | '\u{202A}'..='\u{202E}'
                    | '\u{2066}'..='\u{2069}'
                    | '\u{FEFF}'
            )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_name_may_be_longer_than_other_texts() {
        assert!(validate_printable_text("name", &"n".repeat(MAX_NAME_CHARS), MAX_NAME_CHARS).is_ok());
        assert!(validate_printable_text("name", &"n".repeat(MAX_NAME_CHARS + 1), MAX_NAME_CHARS).is_err());
        assert!(MAX_NAME_CHARS > MAX_TEXT_CHARS);
    }

    #[test]
    fn tunnel_url_validation() {
        assert_eq!(
            validate_tunnel_url("https://swift-apple-42.trycloudflare.com").unwrap(),
            "https://swift-apple-42.trycloudflare.com"
        );
        assert_eq!(
            validate_tunnel_url("https://Swift-Apple.trycloudflare.com/").unwrap(),
            "https://swift-apple.trycloudflare.com"
        );
        assert_eq!(
            validate_tunnel_url("https://a.b.trycloudflare.com:443").unwrap(),
            "https://a.b.trycloudflare.com"
        );

        for bad in [
            "http://swift-apple.trycloudflare.com",
            "https://trycloudflare.com",
            "https://eviltrycloudflare.com",
            "https://a.trycloudflare.com.evil.com",
            "https://user:pass@a.trycloudflare.com",
            "https://a.trycloudflare.com/path",
            "https://a.trycloudflare.com?q=1",
            "https://a.trycloudflare.com#frag",
            "https://a.trycloudflare.com:8443",
            "https://-bad.trycloudflare.com",
            "https://bad-.trycloudflare.com",
            "https://bad_name.trycloudflare.com",
            "203.0.113.5:27015",
        ] {
            assert!(
                validate_tunnel_url(bad).is_err(),
                "expected tunnel URL to be rejected: {bad}"
            );
        }
    }

    #[test]
    fn direct_address_resolution() {
        let client: IpAddr = "203.0.113.10".parse().unwrap();
        assert_eq!(
            resolve_direct_address(Some("198.51.100.2:27015"), None, client).unwrap(),
            "198.51.100.2:27015"
        );
        assert_eq!(
            resolve_direct_address(None, Some(27015), client).unwrap(),
            "203.0.113.10:27015"
        );
        assert_eq!(
            resolve_direct_address(Some(""), Some(27015), "2001:db8::1".parse().unwrap()).unwrap(),
            "[2001:db8::1]:27015"
        );
        assert!(resolve_direct_address(None, None, client).is_err());
        assert!(resolve_direct_address(None, Some(0), client).is_err());
        assert!(resolve_direct_address(Some("0.0.0.0:27015"), None, client).is_err());
        assert!(
            resolve_direct_address(Some("https://a.trycloudflare.com"), None, client).is_err()
        );
        assert!(
            resolve_direct_address(Some("198.51.100.2:27015"), Some(27016), client).is_err()
        );
    }

    #[test]
    fn text_and_id_validation() {
        assert_eq!(
            validate_server_id("0123456789ABCDEF0123456789abcdef").unwrap(),
            "0123456789abcdef0123456789abcdef"
        );
        assert!(validate_server_id("short").is_err());
        assert!(validate_server_id("0123456789abcdef0123456789abcdeg").is_err());

        assert!(validate_printable_text("name", &"A".repeat(32), 32).is_ok());
        assert!(validate_printable_text("name", &"A".repeat(33), 32).is_err());
        assert!(validate_printable_text("name", "   ", 32).is_err());
        assert!(validate_printable_text("name", "bad\nname", 32).is_err());
        assert!(validate_printable_text("name", "bad\tname", 32).is_err());
        assert!(validate_printable_text("name", "bad\u{202E}name", 32).is_err());
    }
}
