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
  maxPlayersLimit: 64,
  maxBody: 8 * 1024,
  loginTtlMs: 10 * 60_000,
  tokenTtlMs: 30 * 24 * 3600_000,
  ticketTtlMs: 120_000,
  // 0.19.0: room for the saved loadout and 12 saved cars with every part (about 16 KB at most).
  maxProfileBytes: 20 * 1024,
};

const TEXT_MAX = 32;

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

export function validateHeartbeat(r, clientIp) {
  if (!r || typeof r !== "object") throw new Error("body must be a JSON object");
  const id = String(r.server_id ?? "");
  if (id.length !== 32 || !/^[0-9a-fA-F]+$/.test(id)) throw new Error("server_id must be exactly 32 hex characters (128-bit hex)");
  const secret = String(r.secret ?? "");
  if (secret.length < 8 || secret.length > 128) throw new Error("secret must be between 8 and 128 ASCII characters");
  if (!graphicAscii(secret)) throw new Error("secret must contain only printable non-whitespace ASCII characters");
  const name = validText("name", r.name);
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
  return {
    server_id: id.toLowerCase(), secret, name, host_name, players: r.players, max_players: r.max_players,
    mp_version: v, proto_version: r.proto_version, address, uses_tunnel: r.uses_tunnel, coop: r.coop === true, region,
  };
}

// Cloudflare sets CF-Connecting-IP; strip IPv4-mapped IPv6 like the Rust canonicalize_ip.
export function clientIp(req) {
  const raw = (req.headers.get("cf-connecting-ip") || "").trim().toLowerCase();
  const m = /^::ffff:(\d+\.\d+\.\d+\.\d+)$/.exec(raw);
  return m ? m[1] : raw;
}

// ---------- list service ----------

async function postHeartbeat(req, env, now) {
  const ip = clientIp(req);
  let hb;
  try {
    hb = validateHeartbeat(await readJson(req), ip);
  } catch (e) {
    return err(400, e.message);
  }
  const cutoff = now - LIMITS.ttlMs;
  await env.DB.prepare("DELETE FROM servers WHERE last_seen_ms < ?").bind(cutoff).run();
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
       address, uses_tunnel, coop, region, owner_ip, last_seen_ms) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?)
     ON CONFLICT(server_id) DO UPDATE SET name=excluded.name, host_name=excluded.host_name, players=excluded.players,
       max_players=excluded.max_players, mp_version=excluded.mp_version, proto_version=excluded.proto_version,
       address=excluded.address, uses_tunnel=excluded.uses_tunnel, coop=excluded.coop, region=excluded.region,
       owner_ip=excluded.owner_ip, last_seen_ms=excluded.last_seen_ms`,
  )
    .bind(hb.server_id, hb.secret, hb.name, hb.host_name, hb.players, hb.max_players, hb.mp_version, hb.proto_version,
      hb.address, hb.uses_tunnel ? 1 : 0, hb.coop ? 1 : 0, hb.region, ip, now)
    .run();
  return json(200, {
    server_id: hb.server_id, address: hb.address, last_seen: Math.floor(now / 1000),
    expires_in_secs: LIMITS.ttlMs / 1000, created: !existing,
  });
}

function requestSecret(req) {
  const s = (req.headers.get("x-server-secret") || "").trim();
  if (s) return s;
  const a = (req.headers.get("authorization") || "").trim();
  if (a.length > 7 && a.slice(0, 7).toLowerCase() === "bearer ") return a.slice(7).trim() || null;
  return null;
}

async function deleteHeartbeat(req, env, now, rawId) {
  if (rawId.length !== 32 || !/^[0-9a-fA-F]+$/.test(rawId)) return err(400, "server_id must be exactly 32 hex characters (128-bit hex)");
  const secret = requestSecret(req);
  if (!secret) return err(401, "missing X-Server-Secret header");
  const id = rawId.toLowerCase();
  const row = await env.DB.prepare("SELECT secret FROM servers WHERE server_id = ? AND last_seen_ms >= ?").bind(id, now - LIMITS.ttlMs).first();
  if (!row) return err(404, "server not found");
  if (!ctEq(row.secret, secret)) return err(403, "server secret mismatch");
  await env.DB.prepare("DELETE FROM servers WHERE server_id = ?").bind(id).run();
  return new Response(null, { status: 204 });
}

async function getServers(url, env, now) {
  const p = url.searchParams.get("proto");
  let proto = null;
  if (p != null) {
    if (!/^\d{1,10}$/.test(p)) return err(400, "proto must be a number");
    proto = +p;
  }
  const { results } = await env.DB.prepare(
    `SELECT server_id, name, host_name, players, max_players, mp_version, proto_version, address, uses_tunnel, coop, region, last_seen_ms
     FROM servers WHERE last_seen_ms >= ?1 AND (?2 IS NULL OR proto_version = ?2)
     ORDER BY players DESC, lower(name) ASC, name ASC, server_id ASC LIMIT 2000`,
  ).bind(now - LIMITS.ttlMs, proto).all();
  const servers = results.map((r) => {
    const e = {
      server_id: r.server_id, name: r.name, host_name: r.host_name, players: r.players, max_players: r.max_players,
      mp_version: r.mp_version, proto_version: r.proto_version, address: r.address, uses_tunnel: !!r.uses_tunnel,
      coop: !!r.coop,
    };
    if (r.region) e.region = r.region;
    e.last_seen = Math.floor(r.last_seen_ms / 1000);
    return e;
  });
  return json(200, { servers, server_time: Math.floor(now / 1000), count: servers.length });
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
  return json(200, { account_id: row.account_id, name: row.name });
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
    if (path === "/healthz" && m === "GET") {
      const { n } = await env.DB.prepare("SELECT COUNT(*) AS n FROM servers WHERE last_seen_ms >= ?").bind(now - LIMITS.ttlMs).first();
      return json(200, { status: "ok", active_servers: n, uptime_secs: 0, accounts: !!fluxerConfigured(env) });
    }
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
      env.DB.prepare("DELETE FROM logins WHERE created_ms < ?").bind(now - LIMITS.loginTtlMs),
      env.DB.prepare("DELETE FROM tickets WHERE exp_ms < ?").bind(now),
    ]);
  },
};
