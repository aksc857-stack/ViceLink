// SPDX-License-Identifier: GPL-3.0-or-later
// GotTwoApples MP list service + accounts on Cloudflare Workers and D1.
//
// The list API is the same contract as master/src (the Rust service): same paths, same JSON,
// same validation messages and limits, so mods and servers built before 0.5.0 keep working.
// Accounts (0.5.0): Fluxer sign-in polled by the mod, HMAC-signed player tokens, one-use
// join tickets the game server checks, and a small profile per player.

export const LIMITS = {
  ttlMs: 90_000,
  maxServers: 2_000,
  maxPerIp: 20,
  minIntervalMs: 10_000,
  maxPlayersLimit: 200,
  maxBody: 8 * 1024,
  // 0.20.0: a heartbeat with 20 mods and a description is up to about 9 KB.
  maxHeartbeatBody: 16 * 1024,
  iconMaxBytes: 64 * 1024,
  iconMaxSide: 256,
  iconMinIntervalMs: 60_000,
  loginTtlMs: 10 * 60_000,
  tokenTtlMs: 30 * 24 * 3600_000,
  ticketTtlMs: 120_000,
  // 0.19.0: room for the saved loadout and 12 saved cars with every part (about 16 KB at most).
  maxProfileBytes: 20 * 1024,
  // 0.25.0: the Fluxer picture kept at sign-in.
  avatarMaxBytes: 256 * 1024,
  avatarMaxSide: 1024,
  avatarTimeoutMs: 5_000,
};

import { getNews, getNewsImage } from "./news.js";

const TEXT_MAX = 32;
const NAME_MAX = 64; // server names; the mod cuts them to fit when drawn

// ---------- small helpers ----------

const json = (status, body, extra = {}) =>
  new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json", "cache-control": "no-store", ...extra },
  });
const err = (status, msg, extra) => json(status, { error: msg }, extra);
const limited = (msg, retry) => err(429, msg, { "retry-after": String(retry) });

const enc = new TextEncoder();
const b64url = (bytes) =>
  btoa(String.fromCharCode(...new Uint8Array(bytes))).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
const fromB64url = (s) => {
  const t = s.replace(/-/g, "+").replace(/_/g, "/");
  return Uint8Array.from(atob(t + "===".slice((t.length + 3) % 4)), (c) => c.charCodeAt(0));
};
const randomId = (n = 16) => [...crypto.getRandomValues(new Uint8Array(n))].map((b) => b.toString(16).padStart(2, "0")).join("");
const sha256hex = async (s) =>
  [...new Uint8Array(await crypto.subtle.digest("SHA-256", enc.encode(s)))].map((b) => b.toString(16).padStart(2, "0")).join("");

function ctEq(a, b) {
  if (typeof a !== "string" || typeof b !== "string" || a.length !== b.length) return false;
  let d = 0;
  for (let i = 0; i < a.length; i++) d |= a.charCodeAt(i) ^ b.charCodeAt(i);
  return d === 0;
}

async function readJson(req, max = LIMITS.maxBody) {
  const text = await req.text();
  if (text.length > max) throw new Error("request body too large");
  return JSON.parse(text);
}

// ---------- validation (mirrors master/src/model.rs) ----------

const BAD_CHARS = /[\u0000-\u001F\u007F-\u009F​-‏‪-‮⁦-⁩﻿]/;
const graphicAscii = (s) => /^[\x21-\x7E]+$/.test(s);

export function validText(field, raw, max = TEXT_MAX) {
  if (typeof raw !== "string") throw new Error(`${field} must be a string`);
  if (BAD_CHARS.test(raw)) throw new Error(`${field} contains non-printable or control characters`);
  const t = raw.trim();
  if (!t) throw new Error(`${field} must not be empty`);
  if ([...t].length > max) throw new Error(`${field} must be at most ${max} characters`);
  return t;
}

export function validTunnel(raw) {
  const t = String(raw).trim();
  if (!t || t.length > 256) throw new Error("tunnel address must be between 1 and 256 characters");
  if (!t.startsWith("https://")) throw new Error("tunnel address must start with https://");
  let rest = t.slice(8).replace(/\/$/, "");
  if (!rest) throw new Error("tunnel address is missing host");
  if (/[^\x21-\x7E]|[/?#@\\[\]]/.test(rest)) throw new Error("tunnel address must be a plain https://<sub.trycloudflare.com> URL");
  const colon = rest.indexOf(":");
  if (colon >= 0) {
    if (rest.slice(colon + 1) !== "443") throw new Error("tunnel address may only use default HTTPS port 443");
    rest = rest.slice(0, colon);
  }
  const host = rest.toLowerCase();
  if (host.length > 253) throw new Error("tunnel host is too long");
  if (!host.endsWith(".trycloudflare.com")) throw new Error("tunnel address host must be a subdomain of trycloudflare.com");
  const sub = host.slice(0, -".trycloudflare.com".length);
  if (!sub) throw new Error("tunnel address must include a subdomain before .trycloudflare.com");
  for (const label of sub.split(".")) {
    if (!label || label.length > 63) throw new Error("tunnel host contains an invalid DNS label");
    if (label.startsWith("-") || label.endsWith("-")) throw new Error("tunnel host DNS labels must not start or end with '-'");
    if (!/^[a-z0-9-]+$/.test(label)) throw new Error("tunnel host contains invalid characters");
  }
  return `https://${host}`;
}

function parseSocket(s) {
  let m = /^\[([0-9a-fA-F:.]+)\]:(\d{1,5})$/.exec(s);
  if (m) return { ip: m[1].toLowerCase(), v6: true, port: +m[2] };
  m = /^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3}):(\d{1,5})$/.exec(s);
  if (m && m.slice(1, 5).every((o) => +o <= 255 && String(+o) === o)) return { ip: m.slice(1, 5).join("."), v6: false, port: +m[5] };
  return null;
}
const fmtSock = (ip, port) => (ip.includes(":") ? `[${ip}]:${port}` : `${ip}:${port}`);
const unspecified = (ip) => ip === "0.0.0.0" || /^[0:]+$/.test(ip);

export function resolveDirect(address, port, clientIp) {
  const raw = typeof address === "string" ? address.trim() : "";
  if (raw) {
    const s = parseSocket(raw);
    if (!s || s.port > 65535) throw new Error("address must be a plain ip:port (or [ipv6]:port) when uses_tunnel is false");
    if (s.port === 0) throw new Error("address port must be between 1 and 65535");
    if (unspecified(s.ip)) throw new Error("address IP must not be unspecified (0.0.0.0 or ::)");
    if (port != null && port !== s.port) throw new Error("port field does not match the port in address");
    return fmtSock(s.ip, s.port);
  }
  if (port == null) throw new Error("port is required when uses_tunnel is false and address is omitted");
  if (!Number.isInteger(port) || port < 1 || port > 65535) throw new Error("port must be between 1 and 65535");
  if (!clientIp || unspecified(clientIp)) throw new Error("cannot derive address from an unspecified client IP");
  return fmtSock(clientIp, port);
}

const u16 = (v) => Number.isInteger(v) && v >= 0 && v <= 65535;

// ---------- listing fields (0.20.0; mirrors crates/vicelink-mp-proto/src/listing.rs) ----------

export const TAGS = ["roleplay", "coop", "pvp", "freeroam", "racing", "drift", "duel", "chill", "hardcore", "events"];
const MOD_HOSTS = ["github.com", "git.gtahub.st"];
const MAX_UPTIME_S = 10 * 365 * 86_400;
const URL_MAX = 200;

export function validDescription(raw) {
  if (raw == null) return null;
  if (typeof raw !== "string") throw new Error("description must be a string");
  if (BAD_CHARS.test(raw)) throw new Error("description contains non-printable or control characters");
  const t = raw.trim();
  if ([...t].length > 200) throw new Error("description must be at most 200 characters");
  return t || null;
}

export function validTags(raw) {
  if (raw == null) return [];
  if (!Array.isArray(raw)) throw new Error("tags must be a list");
  const out = [];
  for (const v of raw) {
    const t = typeof v === "string" ? v.trim().toLowerCase() : "";
    if (!TAGS.includes(t)) throw new Error(`tags must be from: ${TAGS.join(", ")}`);
    if (!out.includes(t)) out.push(t);
  }
  if (out.length > 5) throw new Error("tags: at most 5");
  return out;
}

// A plain https://host/path: no user name, no port, no IP host, printable ASCII only.
export function validHttpsUrl(field, raw, hosts = []) {
  const t = typeof raw === "string" ? raw.trim() : "";
  if (!t || t.length > URL_MAX) throw new Error(`${field} must be 1 to ${URL_MAX} characters`);
  if (!t.startsWith("https://") || !/^[\x21-\x7E]+$/.test(t) || /["<>\\^`{|}]/.test(t)) throw new Error(`${field} must be a plain https:// address`);
  const rest = t.slice(8);
  const m = /[/?#]/.exec(rest);
  const end = m ? m.index : rest.length;
  const rawHost = rest.slice(0, end);
  if (/[@:]/.test(rawHost)) throw new Error(`${field} must not contain a user name or port`);
  const host = rawHost.toLowerCase();
  const labels = host.split(".");
  const labelOk = (l) => l.length >= 1 && l.length <= 63 && !l.startsWith("-") && !l.endsWith("-") && /^[a-z0-9-]+$/.test(l);
  if (host.length > 253 || labels.length < 2 || !labels.every(labelOk) || /^[0-9]+$/.test(labels[labels.length - 1]))
    throw new Error(`${field} must use a domain name`);
  if (hosts.length && !hosts.includes(host)) throw new Error(`${field} host must be ${hosts.join(" or ")}`);
  return `https://${host}${rest.slice(end)}`;
}

export function validMods(raw) {
  if (raw == null) return [];
  if (!Array.isArray(raw)) throw new Error("mods must be a list");
  if (raw.length > 20) throw new Error("mods: at most 20");
  return raw.map((m) => {
    if (!m || typeof m !== "object") throw new Error("each mod must be an object");
    const name = typeof m.name === "string" ? m.name : "";
    const n = name.trim();
    if (BAD_CHARS.test(name) || !n || [...n].length > 40) throw new Error("mod name must be 1 to 40 printable characters");
    const v = typeof m.version === "string" ? m.version.trim() : "";
    if (!v || v.length > 16 || !graphicAscii(v)) throw new Error("mod version must be 1 to 16 printable ASCII characters");
    const url = validHttpsUrl("mod url", m.url, MOD_HOSTS);
    const h = typeof m.sha256 === "string" ? m.sha256.trim() : "";
    if (!/^[0-9a-fA-F]{64}$/.test(h)) throw new Error("mod sha256 must be 64 hex characters");
    return { name: n, version: v, url, sha256: h.toLowerCase() };
  });
}

const optBool = (r, k) => {
  if (r[k] != null && typeof r[k] !== "boolean") throw new Error(`${k} must be true or false`);
  return r[k] === true;
};

// PNG or GIF, from the header only (magic, size, end marker); pixels are never decoded.
export function iconInfo(b) {
  if (b.length > LIMITS.iconMaxBytes) throw new Error(`icon must be at most ${LIMITS.iconMaxBytes / 1024} KB`);
  const starts = (sig) => sig.every((x, i) => b[i] === x);
  const PNG_IEND = [0, 0, 0, 0, 73, 69, 78, 68, 0xae, 0x42, 0x60, 0x82];
  let type, w, h;
  if (starts([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a])) {
    const ihdr = [0, 0, 0, 13, 73, 72, 68, 82].every((x, i) => b[8 + i] === x);
    if (b.length < 45 || !ihdr || !PNG_IEND.every((x, i) => b[b.length - 12 + i] === x)) throw new Error("icon is not a complete PNG");
    const be = (i) => ((b[i] << 24) >>> 0) + (b[i + 1] << 16) + (b[i + 2] << 8) + b[i + 3];
    [type, w, h] = ["image/png", be(16), be(20)];
  } else if (starts([71, 73, 70, 56, 55, 97]) || starts([71, 73, 70, 56, 57, 97])) {
    if (b.length < 14 || b[b.length - 1] !== 0x3b) throw new Error("icon is not a complete GIF");
    [type, w, h] = ["image/gif", b[6] | (b[7] << 8), b[8] | (b[9] << 8)];
  } else {
    throw new Error("icon must be a PNG or GIF file");
  }
  if (!w || !h || w > LIMITS.iconMaxSide || h > LIMITS.iconMaxSide)
    throw new Error(`icon must be at most ${LIMITS.iconMaxSide}x${LIMITS.iconMaxSide} pixels`);
  return { type, w, h };
}

export function validateHeartbeat(r, clientIp) {
  if (!r || typeof r !== "object") throw new Error("body must be a JSON object");
  const id = String(r.server_id ?? "");
  if (id.length !== 32 || !/^[0-9a-fA-F]+$/.test(id)) throw new Error("server_id must be exactly 32 hex characters (128-bit hex)");
  const secret = String(r.secret ?? "");
  if (secret.length < 8 || secret.length > 128) throw new Error("secret must be between 8 and 128 ASCII characters");
  if (!graphicAscii(secret)) throw new Error("secret must contain only printable non-whitespace ASCII characters");
  const name = validText("name", r.name, NAME_MAX);
  const host_name = validText("host_name", r.host_name);
  const v = String(r.mp_version ?? "");
  if (!v || v.length > TEXT_MAX) throw new Error(`mp_version must be between 1 and ${TEXT_MAX} characters`);
  if (!graphicAscii(v)) throw new Error("mp_version must contain only printable non-whitespace ASCII");
  if (!Number.isInteger(r.proto_version) || r.proto_version < 1) throw new Error("proto_version must be >= 1");
  if (!u16(r.max_players) || r.max_players === 0 || r.max_players > LIMITS.maxPlayersLimit)
    throw new Error(`max_players must be between 1 and ${LIMITS.maxPlayersLimit}`);
  if (!u16(r.players) || r.players > r.max_players) throw new Error("players must be <= max_players");
  if (typeof r.uses_tunnel !== "boolean") throw new Error("uses_tunnel must be true or false");
  if (r.coop != null && typeof r.coop !== "boolean") throw new Error("coop must be true or false");
  let address;
  if (r.uses_tunnel) {
    if (r.address == null) throw new Error("address is required when uses_tunnel is true");
    address = validTunnel(r.address);
  } else {
    address = resolveDirect(r.address, r.port ?? null, clientIp);
  }
  let region = null;
  if (r.region != null) {
    if (BAD_CHARS.test(String(r.region))) throw new Error("region contains non-printable or control characters");
    const t = String(r.region).trim();
    if (t) {
      if ([...t].length > TEXT_MAX) throw new Error(`region must be at most ${TEXT_MAX} characters`);
      region = t;
    }
  }
  // show_address = false: the list never shows an ip:port, so only a tunnel server can hide it.
  if (r.show_address != null && typeof r.show_address !== "boolean") throw new Error("show_address must be true or false");
  const show = r.show_address !== false;
  if (!show && !r.uses_tunnel) throw new Error("show_address = false needs uses_tunnel = true (players have no other way in)");
  let direct_address = null;
  if (r.direct_address != null) {
    if (!r.uses_tunnel) throw new Error("direct_address is only for tunnel servers (address is the direct one)");
    const s = parseSocket(String(r.direct_address).trim());
    if (!s || s.port < 1 || s.port > 65535 || unspecified(s.ip)) throw new Error("direct_address must be a plain public ip:port");
    if (show) direct_address = fmtSock(s.ip, s.port);
  }
  if (r.uptime_s != null && (!Number.isInteger(r.uptime_s) || r.uptime_s < 0 || r.uptime_s > MAX_UPTIME_S))
    throw new Error(`uptime_s must be between 0 and ${MAX_UPTIME_S}`);
  if (r.caps != null && (!Number.isInteger(r.caps) || r.caps < 0 || r.caps > 0xffffffff)) throw new Error("caps must be a 32-bit unsigned number");
  // The server's public encryption key: players check the server they reach against it. It is part
  // of this heartbeat, so only the holder of this entry's secret can set it.
  if (r.server_key != null && (typeof r.server_key !== "string" || !/^[0-9a-fA-F]{64}$/.test(r.server_key)))
    throw new Error("server_key must be 64 hex characters");
  return {
    server_id: id.toLowerCase(), secret, name, host_name, players: r.players, max_players: r.max_players,
    mp_version: v, proto_version: r.proto_version, address, uses_tunnel: r.uses_tunnel, coop: r.coop === true, region,
    description: validDescription(r.description), tags: validTags(r.tags), uptime_s: r.uptime_s ?? null, mods: validMods(r.mods),
    website: r.website == null || r.website === "" ? null : validHttpsUrl("website", r.website), direct_address,
    requires_account: optBool(r, "requires_account"), password: optBool(r, "password"), caps: r.caps ?? null,
    encrypted: optBool(r, "encrypted"), server_key: r.server_key == null ? null : r.server_key.toLowerCase(),
  };
}

// Cloudflare sets CF-Connecting-IP; strip IPv4-mapped IPv6 like the Rust canonicalize_ip.
export function clientIp(req) {
  const raw = (req.headers.get("cf-connecting-ip") || "").trim().toLowerCase();
  const m = /^::ffff:(\d+\.\d+\.\d+\.\d+)$/.exec(raw);
  return m ? m[1] : raw;
}

// ---------- list service ----------

// Expired servers go, and their icons with them.
async function dropExpired(env, now) {
  await env.DB.prepare("DELETE FROM servers WHERE last_seen_ms < ?").bind(now - LIMITS.ttlMs).run();
  await env.DB.prepare("DELETE FROM icons WHERE server_id NOT IN (SELECT server_id FROM servers)").run();
}

async function postHeartbeat(req, env, now) {
  const ip = clientIp(req);
  let hb;
  try {
    hb = validateHeartbeat(await readJson(req, LIMITS.maxHeartbeatBody), ip);
  } catch (e) {
    return err(400, e.message);
  }
  await dropExpired(env, now);
  const existing = await env.DB.prepare("SELECT secret, owner_ip, last_seen_ms FROM servers WHERE server_id = ?").bind(hb.server_id).first();
  if (existing) {
    if (!ctEq(existing.secret, hb.secret)) return err(403, "server secret mismatch");
    const elapsed = now - existing.last_seen_ms;
    if (elapsed < LIMITS.minIntervalMs)
      return limited("heartbeat sent too soon for this server_id", Math.max(1, Math.ceil((LIMITS.minIntervalMs - elapsed) / 1000)));
  }
  if (!existing || existing.owner_ip !== ip) {
    const { n } = await env.DB.prepare("SELECT COUNT(*) AS n FROM servers WHERE owner_ip = ?").bind(ip).first();
    if (n >= LIMITS.maxPerIp) return err(429, `IP has reached the maximum of ${LIMITS.maxPerIp} active servers`);
  }
  if (!existing) {
    const { n } = await env.DB.prepare("SELECT COUNT(*) AS n FROM servers").first();
    if (n >= LIMITS.maxServers) return err(503, `server list is at capacity (${LIMITS.maxServers} servers)`);
  }
  await env.DB.prepare(
    `INSERT INTO servers (server_id, secret, name, host_name, players, max_players, mp_version, proto_version,
       address, uses_tunnel, coop, region, owner_ip, last_seen_ms, description, tags, uptime_s, mods, website,
       direct_address, requires_account, has_password, caps, encrypted, server_key, peak_today, peak_day)
     VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)
     ON CONFLICT(server_id) DO UPDATE SET name=excluded.name, host_name=excluded.host_name, players=excluded.players,
       max_players=excluded.max_players, mp_version=excluded.mp_version, proto_version=excluded.proto_version,
       address=excluded.address, uses_tunnel=excluded.uses_tunnel, coop=excluded.coop, region=excluded.region,
       owner_ip=excluded.owner_ip, last_seen_ms=excluded.last_seen_ms, description=excluded.description,
       tags=excluded.tags, uptime_s=excluded.uptime_s, mods=excluded.mods, website=excluded.website,
       direct_address=excluded.direct_address, requires_account=excluded.requires_account,
       has_password=excluded.has_password, caps=excluded.caps, encrypted=excluded.encrypted,
       server_key=excluded.server_key,
       peak_today=CASE WHEN servers.peak_day = excluded.peak_day
         THEN MAX(COALESCE(servers.peak_today, 0), excluded.players) ELSE excluded.players END,
       peak_day=excluded.peak_day`,
  )
    .bind(hb.server_id, hb.secret, hb.name, hb.host_name, hb.players, hb.max_players, hb.mp_version, hb.proto_version,
      hb.address, hb.uses_tunnel ? 1 : 0, hb.coop ? 1 : 0, hb.region, ip, now, hb.description,
      hb.tags.length ? JSON.stringify(hb.tags) : null, hb.uptime_s, hb.mods.length ? JSON.stringify(hb.mods) : null,
      hb.website, hb.direct_address, hb.requires_account ? 1 : 0, hb.password ? 1 : 0, hb.caps, hb.encrypted ? 1 : 0,
      hb.server_key, hb.players, utcDay(now))
    .run();
  const icon = await env.DB.prepare("SELECT hash FROM icons WHERE server_id = ?").bind(hb.server_id).first();
  return json(200, {
    server_id: hb.server_id, address: hb.address, last_seen: Math.floor(now / 1000),
    expires_in_secs: LIMITS.ttlMs / 1000, created: !existing, icon_hash: icon ? icon.hash : null,
  });
}

function requestSecret(req) {
  const s = (req.headers.get("x-server-secret") || "").trim();
  if (s) return s;
  const a = (req.headers.get("authorization") || "").trim();
  if (a.length > 7 && a.slice(0, 7).toLowerCase() === "bearer ") return a.slice(7).trim() || null;
  return null;
}

const validId = (rawId) => rawId.length === 32 && /^[0-9a-fA-F]+$/.test(rawId);
const BAD_ID = "server_id must be exactly 32 hex characters (128-bit hex)";

// The listed server whose secret is in the request, or an error Response.
async function ownedServer(req, env, now, rawId) {
  if (!validId(rawId)) return err(400, BAD_ID);
  const secret = requestSecret(req);
  if (!secret) return err(401, "missing X-Server-Secret header");
  const id = rawId.toLowerCase();
  const row = await env.DB.prepare("SELECT secret FROM servers WHERE server_id = ? AND last_seen_ms >= ?").bind(id, now - LIMITS.ttlMs).first();
  if (!row) return err(404, "server not found");
  if (!ctEq(row.secret, secret)) return err(403, "server secret mismatch");
  return id;
}

async function deleteHeartbeat(req, env, now, rawId) {
  const id = await ownedServer(req, env, now, rawId);
  if (id instanceof Response) return id;
  await env.DB.prepare("DELETE FROM servers WHERE server_id = ?").bind(id).run();
  await env.DB.prepare("DELETE FROM icons WHERE server_id = ?").bind(id).run();
  return new Response(null, { status: 204 });
}

const LIST_COLUMNS = `s.server_id, s.name, s.host_name, s.players, s.max_players, s.mp_version, s.proto_version, s.address,
  s.uses_tunnel, s.coop, s.region, s.last_seen_ms, s.description, s.tags, s.uptime_s, s.mods, s.website, s.direct_address,
  s.requires_account, s.has_password, s.caps, s.encrypted, s.server_key, s.peak_today, s.peak_day, i.hash AS icon_hash`;

// "2026-12-14": the day (UTC) a peak belongs to.
const utcDay = (ms) => new Date(ms).toISOString().slice(0, 10);

// One public entry. New fields only appear when set, so old clients see the same shape as before.
// `mods` only in the single-server reply; the list has `mods_count` (keeps the list small).
function publicEntry(r, withMods, now) {
  const e = {
    server_id: r.server_id, name: r.name, host_name: r.host_name, players: r.players, max_players: r.max_players,
    mp_version: r.mp_version, proto_version: r.proto_version, address: r.address, uses_tunnel: !!r.uses_tunnel,
    coop: !!r.coop,
  };
  if (r.region) e.region = r.region;
  e.last_seen = Math.floor(r.last_seen_ms / 1000);
  if (r.description) e.description = r.description;
  if (r.tags) e.tags = JSON.parse(r.tags);
  if (r.uptime_s != null) e.uptime_s = r.uptime_s;
  const mods = r.mods ? JSON.parse(r.mods) : [];
  if (mods.length) e.mods_count = mods.length;
  if (withMods) e.mods = mods;
  if (r.website) e.website = r.website;
  if (r.direct_address) e.direct_address = r.direct_address;
  if (r.requires_account) e.requires_account = true;
  if (r.has_password) e.password = true;
  if (r.caps != null) e.caps = r.caps;
  if (r.encrypted) e.encrypted = true;
  if (r.server_key) e.server_key = r.server_key;
  if (r.icon_hash) e.icon_hash = r.icon_hash;
  // Most players seen today (UTC), when it says more than `players`; yesterday's peak is not shown.
  if (r.peak_today > r.players && r.peak_day === utcDay(now)) e.peak_today = r.peak_today;
  return e;
}

async function getServers(url, env, now) {
  const p = url.searchParams.get("proto");
  let proto = null;
  if (p != null) {
    if (!/^\d{1,10}$/.test(p)) return err(400, "proto must be a number");
    proto = +p;
  }
  const { results } = await env.DB.prepare(
    `SELECT ${LIST_COLUMNS} FROM servers s LEFT JOIN icons i ON i.server_id = s.server_id
     WHERE s.last_seen_ms >= ?1 AND (?2 IS NULL OR s.proto_version = ?2)
     ORDER BY s.players DESC, lower(s.name) ASC, s.name ASC, s.server_id ASC LIMIT 2000`,
  ).bind(now - LIMITS.ttlMs, proto).all();
  const servers = results.map((r) => publicEntry(r, false, now));
  return json(200, { servers, server_time: Math.floor(now / 1000), count: servers.length });
}

async function getServer(env, now, rawId) {
  if (!validId(rawId)) return err(400, BAD_ID);
  const r = await env.DB.prepare(
    `SELECT ${LIST_COLUMNS} FROM servers s LEFT JOIN icons i ON i.server_id = s.server_id
     WHERE s.server_id = ? AND s.last_seen_ms >= ?`,
  ).bind(rawId.toLowerCase(), now - LIMITS.ttlMs).first();
  if (!r) return err(404, "server not found");
  return json(200, { server: publicEntry(r, true, now), server_time: Math.floor(now / 1000) });
}

// ---------- server icons (0.20.0) ----------

// The body (of a request or a response), or null as soon as it passes `max` bytes (never buffers a huge one).
async function readCapped(req, max) {
  if (!req.body) return new Uint8Array(0);
  const reader = req.body.getReader();
  const parts = [];
  let n = 0;
  for (;;) {
    const { done, value } = await reader.read();
    if (done) break;
    n += value.length;
    if (n > max) {
      await reader.cancel();
      return null;
    }
    parts.push(value);
  }
  const out = new Uint8Array(n);
  let o = 0;
  for (const p of parts) {
    out.set(p, o);
    o += p.length;
  }
  return out;
}

const hex = (buf) => [...new Uint8Array(buf)].map((b) => b.toString(16).padStart(2, "0")).join("");

// PUT /v1/icon/{id}: the raw PNG or GIF, with the server's own secret. Same file again is a no-op;
// a new file at most once a minute.
async function putIcon(req, env, now, rawId) {
  const id = await ownedServer(req, env, now, rawId);
  if (id instanceof Response) return id;
  const tooBig = () => err(413, `icon must be at most ${LIMITS.iconMaxBytes / 1024} KB`);
  if (Number(req.headers.get("content-length") || 0) > LIMITS.iconMaxBytes) return tooBig();
  const bytes = await readCapped(req, LIMITS.iconMaxBytes);
  if (!bytes) return tooBig();
  let info;
  try {
    info = iconInfo(bytes);
  } catch (e) {
    return err(400, e.message);
  }
  const hash = hex(await crypto.subtle.digest("SHA-256", bytes));
  const old = await env.DB.prepare("SELECT hash, updated_ms FROM icons WHERE server_id = ?").bind(id).first();
  if (old && old.hash === hash) return json(200, { icon_hash: hash, changed: false });
  if (old && now - old.updated_ms < LIMITS.iconMinIntervalMs)
    return limited("icon changed too soon, try again later", Math.max(1, Math.ceil((LIMITS.iconMinIntervalMs - (now - old.updated_ms)) / 1000)));
  await env.DB.prepare(
    `INSERT INTO icons (server_id, hash, content_type, width, height, data, updated_ms) VALUES (?,?,?,?,?,?,?)
     ON CONFLICT(server_id) DO UPDATE SET hash=excluded.hash, content_type=excluded.content_type, width=excluded.width,
       height=excluded.height, data=excluded.data, updated_ms=excluded.updated_ms`,
  ).bind(id, hash, info.type, info.w, info.h, bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.length), now).run();
  return json(200, { icon_hash: hash, changed: true });
}

async function getIcon(env, now, rawId) {
  if (!validId(rawId)) return err(400, BAD_ID);
  const r = await env.DB.prepare(
    `SELECT i.hash, i.content_type, i.data FROM icons i JOIN servers s ON s.server_id = i.server_id
     WHERE i.server_id = ? AND s.last_seen_ms >= ?`,
  ).bind(rawId.toLowerCase(), now - LIMITS.ttlMs).first();
  if (!r) return err(404, "no icon");
  // Only the two types iconInfo let in; never sniffed, never run as a page.
  const type = r.content_type === "image/gif" ? "image/gif" : "image/png";
  return new Response(new Uint8Array(r.data), {
    status: 200,
    headers: {
      "content-type": type,
      "cache-control": "public, max-age=300",
      etag: `"${r.hash}"`,
      "x-content-type-options": "nosniff",
      "content-security-policy": "default-src 'none'; sandbox",
      "cross-origin-resource-policy": "cross-origin",
    },
  });
}

// ---------- accounts ----------

async function hmacKey(env) {
  if (!env.TOKEN_KEY || env.TOKEN_KEY.length < 32) throw new Error("TOKEN_KEY secret is not set (at least 32 characters)");
  return crypto.subtle.importKey("raw", enc.encode(env.TOKEN_KEY), { name: "HMAC", hash: "SHA-256" }, false, ["sign", "verify"]);
}

export async function signToken(env, payload) {
  const body = b64url(enc.encode(JSON.stringify(payload)));
  const sig = await crypto.subtle.sign("HMAC", await hmacKey(env), enc.encode(body));
  return `${body}.${b64url(sig)}`;
}

// Returns the payload when the signature holds, the kind matches and it has not expired.
export async function readToken(env, token, kind, now) {
  if (typeof token !== "string" || token.length > 1024) return null;
  const [body, sig, extra] = token.split(".");
  if (!body || !sig || extra !== undefined) return null;
  let ok = false;
  try {
    ok = await crypto.subtle.verify("HMAC", await hmacKey(env), fromB64url(sig), enc.encode(body));
  } catch {
    return null;
  }
  if (!ok) return null;
  let p;
  try {
    p = JSON.parse(new TextDecoder().decode(fromB64url(body)));
  } catch {
    return null;
  }
  return p && p.k === kind && typeof p.exp === "number" && p.exp > now ? p : null;
}

const bearer = (req) => {
  const a = (req.headers.get("authorization") || "").trim();
  return a.length > 7 && a.slice(0, 7).toLowerCase() === "bearer " ? a.slice(7).trim() : null;
};

function fluxerConfigured(env) {
  return env.FLUXER_CLIENT_ID && env.FLUXER_CLIENT_SECRET && env.PUBLIC_BASE_URL && env.TOKEN_KEY;
}

// Step 1 (mod): creates a sign-in and returns the page to open plus the poll secret.
async function authStart(env, now) {
  if (!fluxerConfigured(env)) return err(503, "sign-in is not set up on this list service");
  const id = randomId(16);
  const poll = randomId(24);
  await env.DB.prepare("INSERT INTO logins (id, poll_hash, created_ms) VALUES (?,?,?)").bind(id, await sha256hex(poll), now).run();
  return json(200, { login_id: id, poll_secret: poll, url: `${env.PUBLIC_BASE_URL}/v1/auth/go/${id}`, expires_in_secs: LIMITS.loginTtlMs / 1000 });
}

// Step 2 (browser): forwards to Fluxer's consent page.
async function authGo(env, now, id) {
  const row = await env.DB.prepare("SELECT created_ms, token FROM logins WHERE id = ?").bind(id).first();
  if (!row || row.token || now - row.created_ms > LIMITS.loginTtlMs) return page(410, "This sign-in link has expired. Start again from the game.");
  const u = new URL(env.FLUXER_AUTHORIZE_URL);
  u.searchParams.set("response_type", "code");
  u.searchParams.set("client_id", env.FLUXER_CLIENT_ID);
  u.searchParams.set("redirect_uri", `${env.PUBLIC_BASE_URL}/v1/auth/callback`);
  u.searchParams.set("scope", env.FLUXER_SCOPE || "identify");
  u.searchParams.set("state", id);
  return Response.redirect(u.toString(), 302);
}

export function displayNameOf(info) {
  const pick = [info.global_name, info.preferred_username, info.username, info.name].find((v) => typeof v === "string" && v.trim());
  const clean = (pick || "Player").replace(new RegExp(BAD_CHARS.source, "g"), "").trim();
  return [...clean].slice(0, TEXT_MAX).join("") || "Player";
}

// The player's Fluxer picture as checked PNG bytes, or null. Off when FLUXER_MEDIA_URL is unset.
async function fetchAvatar(env, sub, avatar, fetchImpl) {
  if (!env.FLUXER_MEDIA_URL || typeof avatar !== "string" || !/^(a_)?[0-9A-Za-z_-]{1,64}$/.test(avatar)) return null;
  const ac = new AbortController();
  const timer = setTimeout(() => ac.abort(), LIMITS.avatarTimeoutMs);
  try {
    const url = `${env.FLUXER_MEDIA_URL.replace(/\/+$/, "")}/avatars/${sub}/${avatar}.png?size=128&format=png&animated=false`;
    const r = await fetchImpl(url, { signal: ac.signal });
    if (r.status !== 200) return null;
    if (Number(r.headers.get("content-length") || 0) > LIMITS.avatarMaxBytes) return null;
    const b = await readCapped(r, LIMITS.avatarMaxBytes);
    if (!b || b.length < 24) return null;
    const isPng = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13, 73, 72, 68, 82].every((x, i) => b[i] === x);
    const be = (i) => ((b[i] << 24) >>> 0) + (b[i + 1] << 16) + (b[i + 2] << 8) + b[i + 3];
    const ok = (v) => v >= 1 && v <= LIMITS.avatarMaxSide;
    return isPng && ok(be(16)) && ok(be(20)) ? b : null;
  } catch {
    return null;
  } finally {
    clearTimeout(timer);
  }
}

// Step 3 (browser): Fluxer comes back here; exchange the code, store the token for the mod.
async function authCallback(url, env, now, fetchImpl) {
  const id = url.searchParams.get("state") || "";
  const row = /^[0-9a-f]{32}$/.test(id) ? await env.DB.prepare("SELECT created_ms, token FROM logins WHERE id = ?").bind(id).first() : null;
  if (!row || row.token || now - row.created_ms > LIMITS.loginTtlMs) return page(410, "This sign-in has expired. Start again from the game.");
  const fail = async (why) => {
    await env.DB.prepare("UPDATE logins SET error = ? WHERE id = ?").bind(why, id).run();
    return page(400, `Sign-in failed: ${why}. You can close this tab and try again from the game.`);
  };
  if (url.searchParams.get("error")) return fail("access was not granted");
  const code = url.searchParams.get("code");
  if (!code) return fail("no code from Fluxer");
  const form = new FormData();
  form.set("grant_type", "authorization_code");
  form.set("code", code);
  form.set("redirect_uri", `${env.PUBLIC_BASE_URL}/v1/auth/callback`);
  form.set("client_id", env.FLUXER_CLIENT_ID);
  form.set("client_secret", env.FLUXER_CLIENT_SECRET);
  let access;
  try {
    const t = await fetchImpl(env.FLUXER_TOKEN_URL, { method: "POST", body: form, headers: { accept: "application/json" } });
    if (!t.ok) return fail(`Fluxer refused the code (HTTP ${t.status})`);
    access = (await t.json()).access_token;
  } catch {
    return fail("Fluxer could not be reached");
  }
  if (typeof access !== "string" || !access) return fail("Fluxer sent no access token");
  let info;
  try {
    const r = await fetchImpl(env.FLUXER_USERINFO_URL, { headers: { authorization: `Bearer ${access}`, accept: "application/json" } });
    if (!r.ok) return fail(`Fluxer refused the user lookup (HTTP ${r.status})`);
    info = await r.json();
  } catch {
    return fail("Fluxer could not be reached");
  }
  const sub = String(info.sub ?? info.id ?? "");
  if (!/^[0-9A-Za-z_-]{1,64}$/.test(sub)) return fail("Fluxer sent no user id");
  const accountId = `fluxer:${sub}`;
  const name = displayNameOf(info);
  await env.DB.prepare(
    `INSERT INTO accounts (id, name, created_ms, last_login_ms) VALUES (?,?,?,?)
     ON CONFLICT(id) DO UPDATE SET name = excluded.name, last_login_ms = excluded.last_login_ms`,
  ).bind(accountId, name, now, now).run();
  // The picture never fails the sign-in: on any problem the account just has none.
  let avatarHash = null;
  try {
    const png = await fetchAvatar(env, sub, info.avatar, fetchImpl);
    if (png) {
      avatarHash = hex(await crypto.subtle.digest("SHA-256", png));
      await env.DB.prepare("INSERT OR IGNORE INTO avatars (hash, png, created_ms) VALUES (?,?,?)")
        .bind(avatarHash, png.buffer.slice(png.byteOffset, png.byteOffset + png.length), now).run();
    }
  } catch {
    avatarHash = null;
  }
  try {
    await env.DB.prepare("UPDATE accounts SET avatar = ? WHERE id = ?").bind(avatarHash, accountId).run();
  } catch {
    // A database without the 0.25.0 column still signs players in.
  }
  const token = await signToken(env, { k: "player", sub: accountId, name, exp: now + LIMITS.tokenTtlMs });
  await env.DB.prepare("UPDATE logins SET token = ?, name = ? WHERE id = ?").bind(token, name, id).run();
  return page(200, `Signed in as ${name}. You can close this tab and go back to the game.`);
}

// Step 4 (mod): polls until the token is there; handed out once, then the row goes.
async function authPoll(req, env, now) {
  let b;
  try {
    b = await readJson(req);
  } catch {
    return err(400, "body must be JSON");
  }
  const id = String(b.login_id ?? "");
  if (!/^[0-9a-f]{32}$/.test(id) || typeof b.poll_secret !== "string") return err(400, "login_id and poll_secret are required");
  const row = await env.DB.prepare("SELECT poll_hash, created_ms, token, name, error FROM logins WHERE id = ?").bind(id).first();
  if (!row || now - row.created_ms > LIMITS.loginTtlMs) return err(410, "sign-in expired");
  if (!ctEq(row.poll_hash, await sha256hex(b.poll_secret))) return err(403, "wrong poll secret");
  if (row.error) {
    await env.DB.prepare("DELETE FROM logins WHERE id = ?").bind(id).run();
    return err(400, row.error);
  }
  if (!row.token) return json(202, { status: "pending" });
  await env.DB.prepare("DELETE FROM logins WHERE id = ?").bind(id).run();
  return json(200, { status: "ok", token: row.token, name: row.name, expires_in_secs: LIMITS.tokenTtlMs / 1000 });
}

async function playerFrom(req, env, now) {
  const p = await readToken(env, bearer(req), "player", now);
  if (!p) return null;
  const acc = await env.DB.prepare("SELECT id, name, profile FROM accounts WHERE id = ?").bind(p.sub).first();
  return acc;
}

// The mod asks for a one-use ticket right before joining; the game server spends it with
// /v1/auth/verify. The long-lived token never leaves the player's PC.
async function authTicket(req, env, now) {
  const acc = await playerFrom(req, env, now);
  if (!acc) return err(401, "sign in again");
  const ticket = randomId(16);
  await env.DB.prepare("INSERT INTO tickets (ticket, account_id, name, exp_ms) VALUES (?,?,?,?)")
    .bind(ticket, acc.id, acc.name, now + LIMITS.ticketTtlMs).run();
  return json(200, { ticket, expires_in_secs: LIMITS.ticketTtlMs / 1000 });
}

async function authVerify(req, env, now) {
  let b;
  try {
    b = await readJson(req);
  } catch {
    return err(400, "body must be JSON");
  }
  const t = String(b.ticket ?? "");
  if (!/^[0-9a-f]{32}$/.test(t)) return err(401, "ticket is not valid");
  // DELETE ... RETURNING spends it in one step, so two servers cannot both accept it.
  const row = await env.DB.prepare("DELETE FROM tickets WHERE ticket = ? RETURNING account_id, name, exp_ms").bind(t).first();
  if (!row || row.exp_ms <= now) return err(401, "ticket is not valid or was already used");
  // A database without the 0.25.0 column answers avatar: null instead of failing the join.
  const acc = await env.DB.prepare("SELECT avatar FROM accounts WHERE id = ?").bind(row.account_id).first().catch(() => null);
  return json(200, { account_id: row.account_id, name: row.name, avatar: acc?.avatar ?? null });
}

// GET /v1/avatar/{sha256}: a stored player picture. Content-addressed, so it never changes.
async function getAvatar(env, hash) {
  if (!/^[0-9a-f]{64}$/.test(hash)) return err(400, "avatar must be 64 lowercase hex characters");
  const r = await env.DB.prepare("SELECT png FROM avatars WHERE hash = ?").bind(hash).first();
  if (!r) return err(404, "no avatar");
  return new Response(new Uint8Array(r.png), {
    status: 200,
    headers: {
      "content-type": "image/png",
      "cache-control": "public, max-age=31536000, immutable",
      etag: `"${hash}"`,
      "x-content-type-options": "nosniff",
      "content-security-policy": "default-src 'none'; sandbox",
      "cross-origin-resource-policy": "cross-origin",
    },
  });
}

// Profile: a small JSON object of the player's own choice (stats, outfit name, ...).
export function cleanProfile(v) {
  if (!v || typeof v !== "object" || Array.isArray(v)) throw new Error("profile must be a JSON object");
  const s = JSON.stringify(v);
  if (enc.encode(s).length > LIMITS.maxProfileBytes) throw new Error(`profile must be at most ${LIMITS.maxProfileBytes} bytes`);
  return s;
}

async function profile(req, env, now) {
  const acc = await playerFrom(req, env, now);
  if (!acc) return err(401, "sign in again");
  if (req.method === "GET") return json(200, { account_id: acc.id, name: acc.name, profile: acc.profile ? JSON.parse(acc.profile) : {} });
  let s;
  try {
    s = cleanProfile(await readJson(req, LIMITS.maxProfileBytes + 1024));
  } catch (e) {
    return err(400, e.message);
  }
  await env.DB.prepare("UPDATE accounts SET profile = ?, profile_updated = ? WHERE id = ?").bind(s, now, acc.id).run();
  return json(200, { ok: true });
}

function page(status, text) {
  const safe = text.replace(/[&<>"]/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;" })[c]);
  return new Response(
    `<!doctype html><meta charset="utf-8"><meta name="viewport" content="width=device-width"><title>GotTwoApples MP</title>
<style>body{margin:0;min-height:100vh;display:grid;place-items:center;background:#0e1014;color:#e8e9ec;font:16px/1.5 system-ui,sans-serif}
main{max-width:420px;padding:32px;border-radius:14px;background:#171a21;border-left:4px solid ${status < 300 ? "#3ecf8e" : "#e5484d"}}
h1{margin:0 0 8px;font-size:18px}</style><main><h1>GotTwoApples MP</h1><p>${safe}</p></main>`,
    { status, headers: { "content-type": "text/html; charset=utf-8", "cache-control": "no-store" } },
  );
}

// ---------- routing ----------

export async function handle(req, env, { now = Date.now(), fetchImpl = fetch } = {}) {
  const url = new URL(req.url);
  const path = url.pathname.replace(/\/+$/, "") || "/";
  const m = req.method;
  try {
    if (path === "/v1/heartbeat" && m === "POST") return await postHeartbeat(req, env, now);
    let mm = /^\/v1\/heartbeat\/([^/]+)$/.exec(path);
    if (mm && m === "DELETE") return await deleteHeartbeat(req, env, now, mm[1]);
    if (path === "/v1/servers" && m === "GET") return await getServers(url, env, now);
    mm = /^\/v1\/servers\/([^/]+)$/.exec(path);
    if (mm && m === "GET") return await getServer(env, now, mm[1]);
    mm = /^\/v1\/icon\/([^/]+)$/.exec(path);
    if (mm && m === "PUT") return await putIcon(req, env, now, mm[1]);
    if (mm && m === "GET") return await getIcon(env, now, mm[1]);
    mm = /^\/v1\/avatar\/([^/]+)$/.exec(path);
    if (mm && m === "GET") return await getAvatar(env, mm[1]);
    if (path === "/healthz" && m === "GET") {
      const { n } = await env.DB.prepare("SELECT COUNT(*) AS n FROM servers WHERE last_seen_ms >= ?").bind(now - LIMITS.ttlMs).first();
      return json(200, { status: "ok", active_servers: n, uptime_secs: 0, accounts: !!fluxerConfigured(env) });
    }
    if (path === "/news" && m === "GET") return await getNews(env);
    mm = /^\/news\/image\/([^/]+)$/.exec(path);
    if (mm && m === "GET") return await getNewsImage(env, mm[1]);
    if (path === "/v1/auth/start" && m === "POST") return await authStart(env, now);
    mm = /^\/v1\/auth\/go\/([0-9a-f]{32})$/.exec(path);
    if (mm && m === "GET") return await authGo(env, now, mm[1]);
    if (path === "/v1/auth/callback" && m === "GET") return await authCallback(url, env, now, fetchImpl);
    if (path === "/v1/auth/poll" && m === "POST") return await authPoll(req, env, now);
    if (path === "/v1/auth/ticket" && m === "POST") return await authTicket(req, env, now);
    if (path === "/v1/auth/verify" && m === "POST") return await authVerify(req, env, now);
    if (path === "/v1/profile" && (m === "GET" || m === "PUT")) return await profile(req, env, now);
    return err(404, "not found");
  } catch (e) {
    console.error("request failed", path, e && e.message);
    return err(500, "internal error");
  }
}

export default {
  fetch: (req, env) => handle(req, env),
  async scheduled(_ev, env) {
    const now = Date.now();
    await env.DB.batch([
      env.DB.prepare("DELETE FROM servers WHERE last_seen_ms < ?").bind(now - LIMITS.ttlMs),
      env.DB.prepare("DELETE FROM icons WHERE server_id NOT IN (SELECT server_id FROM servers)"),
      env.DB.prepare("DELETE FROM logins WHERE created_ms < ?").bind(now - LIMITS.loginTtlMs),
      env.DB.prepare("DELETE FROM tickets WHERE exp_ms < ?").bind(now),
    ]);
  },
};
