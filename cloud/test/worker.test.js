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
  await bad({ max_players: 65 }, "max_players must be between 1 and 64");
  await bad({ name: "a‮b" }, "name contains non-printable or control characters");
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
  assert.deepEqual(await r.json(), { account_id: "fluxer:1234567890", name: "Tide <b>" });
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
