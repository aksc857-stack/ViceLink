import { test } from "node:test";
import assert from "node:assert/strict";
import { handle, LIMITS } from "../src/index.js";
import { makeDb } from "./d1shim.js";

const env0 = () => ({
  DB: makeDb(),
  TOKEN_KEY: "k".repeat(40),
  FLUXER_CLIENT_ID: "cid",
  FLUXER_CLIENT_SECRET: "csecret",
  PUBLIC_BASE_URL: "https://list.example.workers.dev",
  FLUXER_AUTHORIZE_URL: "https://fluxer.app/oauth2/authorize",
  FLUXER_TOKEN_URL: "https://api.fluxer.app/v1/oauth2/token",
  FLUXER_USERINFO_URL: "https://api.fluxer.app/v1/oauth2/userinfo",
});
const B = "https://list.example.workers.dev";
const req = (method, path, body, headers = {}) =>
  new Request(B + path, {
    method,
    headers: { "cf-connecting-ip": "203.0.113.7", "content-type": "application/json", ...headers },
    body: body === undefined ? undefined : typeof body === "string" ? body : JSON.stringify(body),
  });
const hb = (over = {}) => ({
  server_id: "a".repeat(32), secret: "s3cret-token", name: "Vice Nights", host_name: "Tide",
  players: 2, max_players: 16, mp_version: "0.5.0", proto_version: 3, port: 27460, uses_tunnel: false, ...over,
});

test("heartbeat, list, rate limit, secret, delete: same contract as master/", async () => {
  const env = env0();
  let t = 1_000_000;
  let r = await handle(req("POST", "/v1/heartbeat", hb()), env, { now: t });
  assert.equal(r.status, 200);
  let j = await r.json();
  assert.deepEqual([j.address, j.created, j.expires_in_secs], ["203.0.113.7:27460", true, 90]);

  r = await handle(req("POST", "/v1/heartbeat", hb()), env, { now: t + 3000 });
  assert.equal(r.status, 429);
  assert.equal(r.headers.get("retry-after"), "7");

  r = await handle(req("POST", "/v1/heartbeat", hb({ secret: "other-secret" })), env, { now: t + 11_000 });
  assert.equal(r.status, 403);

  r = await handle(req("POST", "/v1/heartbeat", hb({ players: 5 })), env, { now: t + 11_000 });
  assert.equal((await r.json()).created, false);

  await handle(req("POST", "/v1/heartbeat", hb({ server_id: "b".repeat(32), name: "alpha", players: 5, uses_tunnel: true, address: "https://Swift-Apple.trycloudflare.com/", proto_version: 4 })), env, { now: t + 12_000 });
  r = await handle(req("GET", "/v1/servers"), env, { now: t + 12_000 });
  j = await r.json();
  assert.deepEqual(j.servers.map((s) => s.name), ["alpha", "Vice Nights"]);
  assert.equal(j.servers[0].address, "https://swift-apple.trycloudflare.com");
  assert.equal(j.servers[0].coop, false);
  await handle(req("POST", "/v1/heartbeat", hb({ server_id: "c".repeat(32), name: "story", coop: true, proto_version: 4 })), env, { now: t + 12_000 });
  r = await handle(req("GET", "/v1/servers?proto=4"), env, { now: t + 12_000 });
  assert.equal((await r.json()).servers.find((s) => s.name === "story").coop, true);
  await handle(req("DELETE", "/v1/heartbeat/" + "c".repeat(32), undefined, { "x-server-secret": hb().secret }), env, { now: t + 12_000 });
  assert.ok(!("secret" in j.servers[0]));
  r = await handle(req("GET", "/v1/servers?proto=3"), env, { now: t + 12_000 });
  assert.equal((await r.json()).count, 1);

  // expiry after 90 s
  r = await handle(req("GET", "/v1/servers"), env, { now: t + 12_000 + LIMITS.ttlMs + 1 });
  assert.equal((await r.json()).count, 0);

  r = await handle(req("DELETE", "/v1/heartbeat/" + "b".repeat(32), undefined, { "x-server-secret": "wrong-one" }), env, { now: t + 13_000 });
  assert.equal(r.status, 403);
  r = await handle(req("DELETE", "/v1/heartbeat/" + "b".repeat(32), undefined, { authorization: "Bearer s3cret-token" }), env, { now: t + 13_000 });
  assert.equal(r.status, 204);
});

test("validation errors match the Rust messages", async () => {
  const env = env0();
  const bad = async (over, msg) => {
    const r = await handle(req("POST", "/v1/heartbeat", hb(over)), env, { now: 5 });
    assert.equal(r.status, 400);
    assert.equal((await r.json()).error, msg);
  };
  await bad({ server_id: "xyz" }, "server_id must be exactly 32 hex characters (128-bit hex)");
  await bad({ players: 20 }, "players must be <= max_players");
  await bad({ max_players: 201 }, "max_players must be between 1 and 200");
  await bad({ name: "a‮b" }, "name contains non-printable or control characters");
  await bad({ name: "n".repeat(65) }, "name must be at most 64 characters");
  await bad({ host_name: "h".repeat(33) }, "host_name must be at most 32 characters");
  await bad({ uses_tunnel: true, address: "https://evil.com" }, "tunnel address host must be a subdomain of trycloudflare.com");
  await bad({ address: "0.0.0.0:27460", port: null }, "address IP must not be unspecified (0.0.0.0 or ::)");
  await bad({ address: "1.2.3.4:27460", port: 1 }, "port field does not match the port in address");
  const r = await handle(req("POST", "/v1/heartbeat", "{"), env, { now: 5 });
  assert.equal(r.status, 400);
});

test("per-IP cap", async () => {
  const env = env0();
  for (let i = 0; i < LIMITS.maxPerIp; i++) {
    const r = await handle(req("POST", "/v1/heartbeat", hb({ server_id: i.toString(16).padStart(32, "0") })), env, { now: 10 });
    assert.equal(r.status, 200);
  }
  const r = await handle(req("POST", "/v1/heartbeat", hb({ server_id: "f".repeat(32) })), env, { now: 10 });
  assert.equal(r.status, 429);
});

test("Fluxer sign-in, poll, one-use ticket, profile", async () => {
  const env = env0();
  const now = 50_000_000;
  const seen = [];
  const fakeFetch = async (url, init = {}) => {
    seen.push(url);
    if (url === env.FLUXER_TOKEN_URL) {
      assert.equal(init.body.get("client_secret"), "csecret");
      assert.equal(init.body.get("code"), "the-code");
      return Response.json({ access_token: "at-1", token_type: "Bearer" });
    }
    assert.equal(init.headers.authorization, "Bearer at-1");
    return Response.json({ sub: "1234567890", username: "tide", global_name: "Tide <b>\u202E\u200B" });
  };
  let r = await handle(req("POST", "/v1/auth/start"), env, { now });
  const start = await r.json();
  assert.ok(start.url.startsWith(B + "/v1/auth/go/"));

  r = await handle(req("POST", "/v1/auth/poll", { login_id: start.login_id, poll_secret: start.poll_secret }), env, { now });
  assert.equal(r.status, 202);
  r = await handle(req("POST", "/v1/auth/poll", { login_id: start.login_id, poll_secret: "guess" }), env, { now });
  assert.equal(r.status, 403);

  r = await handle(req("GET", "/v1/auth/go/" + start.login_id), env, { now });
  assert.equal(r.status, 302);
  const go = new URL(r.headers.get("location"));
  assert.equal(go.searchParams.get("state"), start.login_id);
  assert.equal(go.searchParams.get("redirect_uri"), B + "/v1/auth/callback");

  r = await handle(req("GET", `/v1/auth/callback?state=${start.login_id}&code=the-code`), env, { now: now + 1000, fetchImpl: fakeFetch });
  assert.equal(r.status, 200);
  assert.ok((await r.text()).includes("Signed in as Tide &lt;b&gt;"));
  assert.equal(seen.length, 2);

  r = await handle(req("POST", "/v1/auth/poll", { login_id: start.login_id, poll_secret: start.poll_secret }), env, { now: now + 2000 });
  const done = await r.json();
  assert.equal(done.name, "Tide <b>");
  // handed out once
  r = await handle(req("POST", "/v1/auth/poll", { login_id: start.login_id, poll_secret: start.poll_secret }), env, { now: now + 2000 });
  assert.equal(r.status, 410);

  const auth = { authorization: "Bearer " + done.token };
  r = await handle(req("PUT", "/v1/profile", { kills: 3, character: "lucia" }, auth), env, { now: now + 3000 });
  assert.equal(r.status, 200);
  r = await handle(req("GET", "/v1/profile", undefined, auth), env, { now: now + 3000 });
  assert.deepEqual((await r.json()).profile, { kills: 3, character: "lucia" });
  // 0.19.0: up to 20 KB (saved weapons and cars), more is refused.
  r = await handle(req("PUT", "/v1/profile", { cars: "x".repeat(15000) }, auth), env, { now: now + 3000 });
  assert.equal(r.status, 200);
  r = await handle(req("PUT", "/v1/profile", { big: "x".repeat(21000) }, auth), env, { now: now + 3000 });
  assert.equal(r.status, 400);

  r = await handle(req("POST", "/v1/auth/ticket", undefined, auth), env, { now: now + 4000 });
  const { ticket } = await r.json();
  assert.match(ticket, /^[0-9a-f]{32}$/);
  assert.ok(("/auth " + ticket).length <= 200);
  // a ticket is not a player token
  r = await handle(req("GET", "/v1/profile", undefined, { authorization: "Bearer " + ticket }), env, { now: now + 4000 });
  assert.equal(r.status, 401);
  r = await handle(req("POST", "/v1/auth/verify", { ticket }), env, { now: now + 5000 });
  assert.deepEqual(await r.json(), { account_id: "fluxer:1234567890", name: "Tide <b>", avatar: null });
  r = await handle(req("POST", "/v1/auth/verify", { ticket }), env, { now: now + 5000 });
  assert.equal(r.status, 401);
  // expired ticket and forged token
  r = await handle(req("POST", "/v1/auth/ticket", undefined, auth), env, { now: now + 6000 });
  const t2 = (await r.json()).ticket;
  r = await handle(req("POST", "/v1/auth/verify", { ticket: t2 }), env, { now: now + 6000 + LIMITS.ticketTtlMs + 1 });
  assert.equal(r.status, 401);
  const forged = done.token.slice(0, -2) + (done.token.endsWith("AA") ? "BB" : "AA");
  r = await handle(req("GET", "/v1/profile", undefined, { authorization: "Bearer " + forged }), env, { now: now + 3000 });
  assert.equal(r.status, 401);
});

test("sign-in refuses when not set up, and callback errors reach the poll", async () => {
  const off = { ...env0(), FLUXER_CLIENT_SECRET: undefined };
  let r = await handle(req("POST", "/v1/auth/start"), off, { now: 1 });
  assert.equal(r.status, 503);

  const env = env0();
  r = await handle(req("POST", "/v1/auth/start"), env, { now: 1 });
  const s = await r.json();
  r = await handle(req("GET", `/v1/auth/callback?state=${s.login_id}&error=access_denied`), env, { now: 2 });
  assert.equal(r.status, 400);
  r = await handle(req("POST", "/v1/auth/poll", { login_id: s.login_id, poll_secret: s.poll_secret }), env, { now: 3 });
  assert.equal((await r.json()).error, "access was not granted");
  r = await handle(req("GET", `/v1/auth/go/${s.login_id}`), env, { now: 1 + LIMITS.loginTtlMs + 1 });
  assert.equal(r.status, 410);
});

// ---------- 0.20.0 listing fields and icons ----------

const SHA = "ab".repeat(32);
const rich = (over = {}) =>
  hb({
    max_players: 200, players: 150, description: "  Real-life RP, jobs and cars ", tags: ["Roleplay", "events", "roleplay"],
    uptime_s: 3600, website: "https://Example.org/rules", requires_account: true, password: true, caps: 0xffffffff,
    encrypted: false, mods: [{ name: "Menu", version: "1.2.0", url: "https://github.com/someone/menu/releases", sha256: SHA.toUpperCase() }],
    ...over,
  });

const OLD_KEYS = ["server_id", "name", "host_name", "players", "max_players", "mp_version", "proto_version", "address", "uses_tunnel", "coop", "last_seen"];

test("listing fields: stored, listed compactly, mods in the single-server reply, old servers unchanged", async () => {
  const env = env0();
  let r = await handle(req("POST", "/v1/heartbeat", rich()), env, { now: 1000 });
  assert.equal(r.status, 200);
  assert.equal((await r.json()).icon_hash, null);
  await handle(req("POST", "/v1/heartbeat", hb({ server_id: "b".repeat(32) })), env, { now: 1000 });

  r = await handle(req("GET", "/v1/servers"), env, { now: 2000 });
  const [a, old] = (await r.json()).servers;
  assert.equal(a.description, "Real-life RP, jobs and cars");
  assert.deepEqual(a.tags, ["roleplay", "events"]);
  assert.deepEqual([a.uptime_s, a.mods_count, a.website, a.requires_account, a.password, a.caps], [3600, 1, "https://example.org/rules", true, true, 0xffffffff]);
  assert.ok(!("mods" in a) && !("encrypted" in a) && !("secret" in a));
  assert.deepEqual(Object.keys(old), OLD_KEYS, "a server that sends no new field looks exactly as before");

  r = await handle(req("GET", "/v1/servers/" + "A".repeat(32)), env, { now: 2000 });
  const one = (await r.json()).server;
  assert.deepEqual(one.mods, [{ name: "Menu", version: "1.2.0", url: "https://github.com/someone/menu/releases", sha256: SHA }]);
  r = await handle(req("GET", "/v1/servers/" + "c".repeat(32)), env, { now: 2000 });
  assert.equal(r.status, 404);
  r = await handle(req("GET", "/v1/servers/xyz"), env, { now: 2000 });
  assert.equal(r.status, 400);

  // A later heartbeat without the fields clears them (today's peak is the server's, not a field it sent).
  await handle(req("POST", "/v1/heartbeat", hb()), env, { now: 12_000 });
  r = await handle(req("GET", "/v1/servers/" + "a".repeat(32)), env, { now: 12_000 });
  const later = (await r.json()).server;
  assert.deepEqual(Object.keys(later), [...OLD_KEYS, "mods", "peak_today"]);
  assert.equal(later.peak_today, rich().players);
});

test("listing fields are validated strictly", async () => {
  const env = env0();
  const bad = async (over, msg) => {
    const r = await handle(req("POST", "/v1/heartbeat", hb(over)), env, { now: 5 });
    assert.equal(r.status, 400, JSON.stringify(over));
    assert.equal((await r.json()).error, msg);
  };
  const mod = (o) => ({ mods: [{ name: "M", version: "1", url: "https://git.gtahub.st/a/b", sha256: SHA, ...o }] });
  await bad({ description: "x".repeat(201) }, "description must be at most 200 characters");
  await bad({ description: "bad\u2067text" }, "description contains non-printable or control characters");
  await bad({ description: "two\nlines" }, "description contains non-printable or control characters");
  await bad({ tags: ["pvp", "nsfw"] }, "tags must be from: roleplay, coop, pvp, freeroam, racing, drift, duel, chill, hardcore, events");
  await bad({ tags: ["pvp", "coop", "duel", "chill", "drift", "racing"] }, "tags: at most 5");
  await bad({ tags: "pvp" }, "tags must be a list");
  await bad({ website: "http://example.org" }, "website must be a plain https:// address");
  await bad({ website: "https://me:pw@example.org" }, "website must not contain a user name or port");
  await bad({ website: "https://203.0.113.9/" }, "website must use a domain name");
  await bad({ website: "https://exa\u0430mple.org" }, "website must be a plain https:// address");
  await bad(mod({ url: "https://github.com.evil.org/x" }), "mod url host must be github.com or git.gtahub.st");
  await bad(mod({ url: "https://evil.org/github.com" }), "mod url host must be github.com or git.gtahub.st");
  await bad(mod({ sha256: "abc" }), "mod sha256 must be 64 hex characters");
  await bad(mod({ name: "x".repeat(41) }), "mod name must be 1 to 40 printable characters");
  await bad(mod({ version: "1 beta" }), "mod version must be 1 to 16 printable ASCII characters");
  await bad({ mods: Array(21).fill(mod({}).mods[0]) }, "mods: at most 20");
  await bad({ uptime_s: -1 }, "uptime_s must be between 0 and 315360000");
  await bad({ caps: 2 ** 32 }, "caps must be a 32-bit unsigned number");
  await bad({ encrypted: "yes" }, "encrypted must be true or false");
  await bad({ server_key: "ab".repeat(31) }, "server_key must be 64 hex characters");
  await bad({ server_key: "zz".repeat(32) }, "server_key must be 64 hex characters");
  await bad({ server_key: 7 }, "server_key must be 64 hex characters");
  await bad({ show_address: false }, "show_address = false needs uses_tunnel = true (players have no other way in)");
  await bad({ direct_address: "198.51.100.4:27460" }, "direct_address is only for tunnel servers (address is the direct one)");
  await bad({ max_players: 201 }, "max_players must be between 1 and 200");
  const big = await handle(req("POST", "/v1/heartbeat", hb({ description: "x".repeat(17_000) })), env, { now: 5 });
  assert.equal((await big.json()).error, "request body too large");
});

test("show_address: a tunnel server's direct ip:port is listed only when it chooses", async () => {
  const env = env0();
  const tun = { uses_tunnel: true, address: "https://a-b.trycloudflare.com", direct_address: "198.51.100.4:27460" };
  await handle(req("POST", "/v1/heartbeat", hb({ ...tun, show_address: true })), env, { now: 1 });
  await handle(req("POST", "/v1/heartbeat", hb({ ...tun, server_id: "b".repeat(32) })), env, { now: 1 });
  await handle(req("POST", "/v1/heartbeat", hb({ ...tun, server_id: "c".repeat(32), show_address: false })), env, { now: 1 });
  const list = (await (await handle(req("GET", "/v1/servers"), env, { now: 2 })).json()).servers;
  const by = Object.fromEntries(list.map((s) => [s.server_id[0], s]));
  assert.equal(by.a.direct_address, "198.51.100.4:27460");
  assert.equal(by.b.direct_address, "198.51.100.4:27460", "show_address defaults to true");
  assert.ok(!("direct_address" in by.c));
  assert.ok(!JSON.stringify(by.c).includes("198.51.100.4"), "hidden means nowhere in the entry");
  assert.ok(!JSON.stringify(list).includes("203.0.113.7"), "the owner IP is never listed");
});

const PNG_SIG = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
const IEND = [0, 0, 0, 0, 73, 69, 78, 68, 0xae, 0x42, 0x60, 0x82];
const png = (w, h, pad = 0) =>
  new Uint8Array([
    ...PNG_SIG, 0, 0, 0, 13, 73, 72, 68, 82, ...[w >>> 24, (w >> 16) & 255, (w >> 8) & 255, w & 255],
    ...[h >>> 24, (h >> 16) & 255, (h >> 8) & 255, h & 255], 8, 6, 0, 0, 0, 0, 0, 0, 0, ...new Array(pad).fill(0), ...IEND,
  ]);
const gif = (w, h) => new Uint8Array([...Buffer.from("GIF89a"), w & 255, w >> 8, h & 255, h >> 8, 0, 0, 0, 0x3b]);
const put = (id, body, headers = { "x-server-secret": "s3cret-token" }) =>
  new Request(`${B}/v1/icon/${id}`, { method: "PUT", headers: { "cf-connecting-ip": "203.0.113.7", "content-type": "image/png", ...headers }, body });

test("icons: upload with the server secret, header checks, served safely, rate limited, removed with the listing", async () => {
  const env = env0();
  const id = "a".repeat(32);
  let t = 100_000;
  let r = await handle(put(id, png(64, 64)), env, { now: t });
  assert.equal(r.status, 404, "only a listed server");
  await handle(req("POST", "/v1/heartbeat", hb()), env, { now: t });

  r = await handle(put(id, png(64, 64), {}), env, { now: t });
  assert.equal(r.status, 401);
  r = await handle(put(id, png(64, 64), { "x-server-secret": "wrong-one" }), env, { now: t });
  assert.equal(r.status, 403);
  for (const [body, msg] of [
    [new TextEncoder().encode("<svg onload=alert(1)>"), "icon must be a PNG or GIF file"],
    [png(300, 10), "icon must be at most 256x256 pixels"],
    [png(10, 10).slice(0, 40), "icon is not a complete PNG"],
    [gif(0, 10), "icon must be at most 256x256 pixels"],
  ]) {
    r = await handle(put(id, body), env, { now: t });
    assert.equal(r.status, 400);
    assert.equal((await r.json()).error, msg);
  }
  r = await handle(put(id, png(10, 10, LIMITS.iconMaxBytes)), env, { now: t });
  assert.equal(r.status, 413);

  const icon = png(64, 32);
  r = await handle(put(id, icon), env, { now: t });
  assert.equal(r.status, 200);
  const { icon_hash, changed } = await r.json();
  assert.match(icon_hash, /^[0-9a-f]{64}$/);
  assert.equal(changed, true);

  r = await handle(req("GET", "/v1/servers"), env, { now: t });
  assert.equal((await r.json()).servers[0].icon_hash, icon_hash);
  r = await handle(req("POST", "/v1/heartbeat", hb()), env, { now: t + 11_000 });
  assert.equal((await r.json()).icon_hash, icon_hash, "the heartbeat reply tells the server which icon is up");

  r = await handle(req("GET", "/v1/icon/" + id), env, { now: t });
  assert.equal(r.status, 200);
  assert.deepEqual(new Uint8Array(await r.arrayBuffer()), icon);
  assert.equal(r.headers.get("content-type"), "image/png");
  assert.equal(r.headers.get("x-content-type-options"), "nosniff");
  assert.equal(r.headers.get("content-security-policy"), "default-src 'none'; sandbox");
  assert.match(r.headers.get("cache-control"), /max-age=/);

  r = await handle(put(id, icon), env, { now: t + 1000 });
  assert.deepEqual(await r.json(), { icon_hash, changed: false });
  r = await handle(put(id, gif(16, 16)), env, { now: t + 1000 });
  assert.equal(r.status, 429);
  assert.equal(r.headers.get("retry-after"), "59");
  r = await handle(put(id, gif(16, 16)), env, { now: t + LIMITS.iconMinIntervalMs });
  assert.equal(r.status, 200);
  r = await handle(req("GET", "/v1/icon/" + id), env, { now: t + LIMITS.iconMinIntervalMs });
  assert.equal(r.headers.get("content-type"), "image/gif");

  // Removed with the listing (clean stop) ...
  r = await handle(req("DELETE", "/v1/heartbeat/" + id, undefined, { "x-server-secret": "s3cret-token" }), env, { now: t + 61_000 });
  assert.equal(r.status, 204);
  assert.equal(env.DB.raw.prepare("SELECT COUNT(*) AS n FROM icons").get().n, 0);
  r = await handle(req("GET", "/v1/icon/" + id), env, { now: t + 61_000 });
  assert.equal(r.status, 404);

  // ... and when the listing expires.
  t = 500_000;
  await handle(req("POST", "/v1/heartbeat", hb()), env, { now: t });
  await handle(put(id, icon), env, { now: t });
  r = await handle(req("GET", "/v1/icon/" + id), env, { now: t + LIMITS.ttlMs + 1 });
  assert.equal(r.status, 404, "an expired server's icon is not served");
  await handle(req("POST", "/v1/heartbeat", hb({ server_id: "b".repeat(32) })), env, { now: t + LIMITS.ttlMs + 1 });
  assert.equal(env.DB.raw.prepare("SELECT COUNT(*) AS n FROM icons").get().n, 0);
});

test("migrate-0.20.0-listing.sql upgrades a 0.17 database in place", async () => {
  const { readFileSync } = await import("node:fs");
  const old = `CREATE TABLE servers (server_id TEXT PRIMARY KEY, secret TEXT NOT NULL, name TEXT NOT NULL, host_name TEXT NOT NULL,
    players INTEGER NOT NULL, max_players INTEGER NOT NULL, mp_version TEXT NOT NULL, proto_version INTEGER NOT NULL,
    address TEXT NOT NULL, uses_tunnel INTEGER NOT NULL, coop INTEGER NOT NULL DEFAULT 0, region TEXT, owner_ip TEXT NOT NULL,
    last_seen_ms INTEGER NOT NULL);
    INSERT INTO servers VALUES ('${"d".repeat(32)}','s3cret-token','Old one','Tide',1,8,'0.17.1',4,'203.0.113.8:27460',0,0,NULL,'203.0.113.8',1);`;
  const mig = (f) => readFileSync(new URL("../" + f, import.meta.url), "utf8");
  const env = { ...env0(), DB: makeDb(old + mig("migrate-0.20.0-listing.sql") + mig("migrate-0.20.0-server-key.sql") + mig("migrate-0.20.0-peak.sql")) };
  let r = await handle(req("GET", "/v1/servers"), env, { now: 2 });
  assert.deepEqual(Object.keys((await r.json()).servers[0]), OLD_KEYS, "rows from before the migration list as before");
  r = await handle(req("POST", "/v1/heartbeat", rich()), env, { now: 2 });
  assert.equal(r.status, 200);
  r = await handle(put("a".repeat(32), png(8, 8)), env, { now: 2 });
  assert.equal(r.status, 200);
  r = await handle(req("POST", "/v1/heartbeat", hb({ server_id: "e".repeat(32), server_key: "ab".repeat(32) })), env, { now: 2 });
  assert.equal(r.status, 200, "the migrated database stores server_key");
});

test("server_key: listed lowercase, bound to the entry's secret, absent for old servers", async () => {
  const env = env0();
  let r = await handle(req("POST", "/v1/heartbeat", hb({ server_key: "AB".repeat(32) })), env, { now: 1000 });
  assert.equal(r.status, 200);
  await handle(req("POST", "/v1/heartbeat", hb({ server_id: "b".repeat(32) })), env, { now: 1000 });
  // Someone without this entry's secret cannot put their own key on it.
  r = await handle(req("POST", "/v1/heartbeat", hb({ secret: "other-secret", server_key: "cd".repeat(32) })), env, { now: 20_000 });
  assert.equal(r.status, 403);
  r = await handle(req("GET", "/v1/servers"), env, { now: 20_000 });
  const [a, old] = (await r.json()).servers;
  assert.equal(a.server_key, "ab".repeat(32));
  assert.ok(!("server_key" in old), "an older server without a key lists as before");
  r = await handle(req("GET", "/v1/servers/" + "a".repeat(32)), env, { now: 20_000 });
  assert.equal((await r.json()).server.server_key, "ab".repeat(32));
});

test("peak_today: the most players today (UTC), only when above players, gone after midnight", async () => {
  const env = env0();
  const t = Date.UTC(2026, 11, 14, 23, 59, 0);
  const beat = (players, now) => handle(req("POST", "/v1/heartbeat", hb({ players })), env, { now });
  const peak = async (now) => (await (await handle(req("GET", "/v1/servers"), env, { now })).json()).servers[0].peak_today;
  assert.equal((await beat(3, t)).status, 200);
  assert.equal(await peak(t + 1000), undefined, "nothing above the current count: the entry keeps its old shape");
  assert.equal((await beat(9, t + 15_000)).status, 200);
  assert.equal((await beat(4, t + 30_000)).status, 200);
  assert.equal(await peak(t + 40_000), 9, "the highest count today, not the last");
  // Past midnight UTC: yesterday's peak is not shown; the next heartbeat starts a new day.
  assert.equal(await peak(t + 65_000), undefined);
  for (const [players, at] of [[2, 70_000], [5, 85_000], [3, 100_000]]) assert.equal((await beat(players, t + at)).status, 200);
  assert.equal(await peak(t + 101_000), 5);
  const single = await (await handle(req("GET", "/v1/servers/" + "a".repeat(32)), env, { now: t + 101_000 })).json();
  assert.equal(single.server.peak_today, 5);
});

// 0.25.0: the Fluxer picture kept at sign-in.
const MEDIA = "https://media.example.test";
async function signInWith(env, picture, info = {}) {
  let r = await handle(req("POST", "/v1/auth/start"), env, { now: 1000 });
  const s = await r.json();
  const asked = [];
  const fakeFetch = async (url, init = {}) => {
    if (url === env.FLUXER_TOKEN_URL) return Response.json({ access_token: "at-1" });
    if (url === env.FLUXER_USERINFO_URL) return Response.json({ sub: "42", username: "tide", avatar: "abc123", ...info });
    asked.push(url);
    return picture(init);
  };
  r = await handle(req("GET", `/v1/auth/callback?state=${s.login_id}&code=c`), env, { now: 2000, fetchImpl: fakeFetch });
  assert.equal(r.status, 200, "the picture never fails the sign-in");
  r = await handle(req("POST", "/v1/auth/poll", { login_id: s.login_id, poll_secret: s.poll_secret }), env, { now: 3000 });
  const { token } = await r.json();
  r = await handle(req("POST", "/v1/auth/ticket", undefined, { authorization: "Bearer " + token }), env, { now: 4000 });
  r = await handle(req("POST", "/v1/auth/verify", { ticket: (await r.json()).ticket }), env, { now: 5000 });
  return { verified: await r.json(), asked };
}

test("avatars: stored by hash at sign-in, served immutable, given to the game server", async () => {
  const env = { ...env0(), FLUXER_MEDIA_URL: MEDIA };
  const pic = png(128, 128);
  const { verified, asked } = await signInWith(env, () => new Response(pic, { headers: { "content-type": "image/png" } }));
  assert.deepEqual(asked, [MEDIA + "/avatars/42/abc123.png?size=128&format=png&animated=false"]);
  assert.match(verified.avatar, /^[0-9a-f]{64}$/);
  assert.deepEqual([verified.account_id, verified.name], ["fluxer:42", "tide"]);
  let r = await handle(req("GET", "/v1/avatar/" + verified.avatar), env, { now: 6000 });
  assert.equal(r.status, 200);
  assert.deepEqual(new Uint8Array(await r.arrayBuffer()), pic);
  assert.equal(r.headers.get("content-type"), "image/png");
  assert.equal(r.headers.get("cache-control"), "public, max-age=31536000, immutable");
  assert.equal(r.headers.get("x-content-type-options"), "nosniff");
  r = await handle(req("GET", "/v1/avatar/" + "0".repeat(64)), env, { now: 6000 });
  assert.equal(r.status, 404);
  for (const bad of ["xyz", "A".repeat(64), "0".repeat(63)]) {
    r = await handle(req("GET", "/v1/avatar/" + bad), env, { now: 6000 });
    assert.equal(r.status, 400, bad);
  }
  // Signing in again with no picture clears it; the stored file stays for its hash.
  const again = await signInWith(env, () => assert.fail("no fetch without a picture"), { avatar: null });
  assert.equal(again.verified.avatar, null);
  assert.equal(env.DB.raw.prepare("SELECT COUNT(*) AS n FROM avatars").get().n, 1);
});

test("avatars: every bad picture leaves sign-in working with avatar null", async () => {
  const saved = LIMITS.avatarTimeoutMs;
  LIMITS.avatarTimeoutMs = 50;
  try {
    const big = png(128, 128, LIMITS.avatarMaxBytes);
    const cases = {
      "too big (real bytes)": () => new Response(big),
      "too big (content-length)": () => new Response(png(8, 8), { headers: { "content-length": String(LIMITS.avatarMaxBytes + 1) } }),
      "not a PNG": () => new Response(new TextEncoder().encode("<svg onload=alert(1)>".padEnd(64))),
      "too wide": () => new Response(png(2048, 16)),
      "zero size": () => new Response(png(0, 16)),
      "HTTP error": () => new Response(png(8, 8), { status: 404 }),
      "HTTP 204": () => new Response(null, { status: 204 }),
      "network error": () => { throw new Error("down"); },
      timeout: (init) => new Promise((_, no) => init.signal.addEventListener("abort", () => no(new Error("aborted")))),
    };
    for (const [why, picture] of Object.entries(cases)) {
      const env = { ...env0(), FLUXER_MEDIA_URL: MEDIA };
      const { verified, asked } = await signInWith(env, picture);
      assert.equal(asked.length, 1, why);
      assert.equal(verified.avatar, null, why);
      assert.equal(env.DB.raw.prepare("SELECT COUNT(*) AS n FROM avatars").get().n, 0, why);
    }
    // Bad hash from Fluxer, and no media URL: nothing is fetched at all.
    for (const [env, info] of [
      [{ ...env0(), FLUXER_MEDIA_URL: MEDIA }, { avatar: "../../etc" }],
      [{ ...env0(), FLUXER_MEDIA_URL: MEDIA }, { avatar: "x".repeat(65) }],
      [env0(), {}],
    ]) {
      const { verified, asked } = await signInWith(env, () => new Response(png(8, 8)), info);
      assert.deepEqual([asked.length, verified.avatar], [0, null]);
    }
  } finally {
    LIMITS.avatarTimeoutMs = saved;
  }
});

test("migrate-0.25.0-avatars.sql: old accounts keep working, new pictures are kept", async () => {
  const { readFileSync } = await import("node:fs");
  const schema = readFileSync(new URL("../schema.sql", import.meta.url), "utf8");
  const old = schema.replace(/,\s*avatar\s+TEXT[^\n]*\n/, "\n").replace(/CREATE TABLE IF NOT EXISTS avatars[^;]*;/, "");
  assert.ok(!old.replace(/--[^\n]*/g, "").includes("avatar"), "the old schema has no avatar parts");
  const mig = readFileSync(new URL("../migrate-0.25.0-avatars.sql", import.meta.url), "utf8");
  const env = { ...env0(), DB: makeDb(old + mig), FLUXER_MEDIA_URL: MEDIA };
  const { verified } = await signInWith(env, () => new Response(png(64, 64)));
  assert.match(verified.avatar, /^[0-9a-f]{64}$/);
});
