# Vice Link list service on Cloudflare

One Worker with a D1 database. It does two jobs:

- **The server list.** It has the same API as `master/` (`POST /v1/heartbeat`,
  `DELETE /v1/heartbeat/{id}`, `GET /v1/servers`, `GET /v1/servers/{id}`, `GET /healthz`), so old
  mods and servers work with it. Server icons (`PUT|GET /v1/icon/{id}`) are only here, not in `master/`.
- **Fluxer sign-in.**
  - The mod opens the browser and waits for the result.
  - The token stays on the player's PC.
  - When joining a server, the mod sends a one-use ticket (`/auth`). The server checks it with
    `POST /v1/auth/verify` and marks the player as verified in `/players`.
  - Each player gets a small profile, up to 4 KB, at `GET|PUT /v1/profile`.

Free-plan limits are well above what we need: 100k requests a day, and D1 at 5M reads a day.

## Deploy (you do these; no secret ever goes to anyone else)

You need Node 18+ and a free Cloudflare account.

1. In this folder, log in once (this opens Cloudflare in your browser):
   `npx wrangler login`
2. Create the database. Copy the `database_id` it prints into `wrangler.toml`:
   `npx wrangler d1 create vicelink`
3. Create the tables:
   `npx wrangler d1 execute vicelink --remote --file=schema.sql`
4. Deploy. Wrangler prints the address, e.g. `https://vicelink.<you>.workers.dev`:
   `npx wrangler deploy`
5. Set Fluxer sign-in up. You can skip this step: the server list works without it.
   1. In Fluxer, go to User Settings → Developer → Applications, and create an app.
   2. Set the redirect URL to `https://vicelink.<you>.workers.dev/v1/auth/callback`.
   3. In `wrangler.toml`, set:
      - `PUBLIC_BASE_URL = "https://vicelink.<you>.workers.dev"`
      - `FLUXER_CLIENT_ID = "<the app's client id>"`
   4. Check `FLUXER_AUTHORIZE_URL` against your app page.
   5. Store the two secrets. Wrangler asks for each value, and they never go in a file:
      - `npx wrangler secret put FLUXER_CLIENT_SECRET`
      - `npx wrangler secret put TOKEN_KEY` (type any long random text, 32 characters or more)
   6. Deploy again: `npx wrangler deploy`
6. Point players and servers at it:
   - **Mod:** in `mp.ini`, set `master_url = https://vicelink.<you>.workers.dev`
   - **Dedicated server:** use `--master-url https://vicelink.<you>.workers.dev`. Fluxer
     checks are then on by themselves. `accounts_url =` in `server.ini` overrides that.

`https://<address>/healthz` shows `"accounts": true` once sign-in is set up.

## Upgrading an existing database to 0.20.0

Run these once, in this order, **before** deploying the 0.20.0 Worker (the new Worker reads and
writes the new columns; deployed first, the list and every heartbeat fail until they exist):

1. `npx wrangler d1 execute vicelink --remote --file=migrate-0.20.0-listing.sql`
2. `npx wrangler d1 execute vicelink --remote --file=migrate-0.20.0-server-key.sql`
3. `npx wrangler d1 execute vicelink --remote --file=migrate-0.20.0-peak.sql`
4. `npx wrangler deploy`

They add the listing columns, the `icons` table, the `server_key` column and the `peak_today` /
`peak_day` columns (most players today, UTC, shown in the Server Browser's details). Rows already there keep working, and servers
that send none of the new fields list exactly as before. A new database gets everything from
`schema.sql`.

## News in the Server Browser (0.20.0)

The mod's Server Browser shows "What's new" from `GET /news` (at most 5 posts, newest first) and
one picture from `GET /news/image/<id>` (raw RGBA, exactly 512 x 288). Without posts, or when the
Worker cannot be reached, the mod shows the notes of its own version. You write posts with
`tools/news.mjs` on your PC; it only writes SQL, it never talks to the network:

1. Once: `npx wrangler d1 execute vicelink --remote --file=migrate-0.20.0-news.sql`
   (a new database already has the tables from `schema.sql`).
2. A picture (optional), from an 8-bit RGB or RGBA PNG of exactly 512 x 288:
   `node tools/news.mjs image menus.png menus --out image.sql`, then
   `npx wrangler d1 execute vicelink --remote --file=image.sql`
3. The post (title up to 80 characters, up to 4 lines of 140, `--image` only if you did step 2):
   `node tools/news.mjs post --date 2026-12-14 --title "New menus" --line "Online, Co-op Story and Me" --image menus --out post.sql`, then
   `npx wrangler d1 execute vicelink --remote --file=post.sql`
4. The newest version the panel names ("Up to date" or "vX available"):
   `node tools/news.mjs latest 0.20.0 --out latest.sql`, then
   `npx wrangler d1 execute vicelink --remote --file=latest.sql`

To take a post down: `npx wrangler d1 execute vicelink --remote --command="DELETE FROM news WHERE title = 'New menus'"`.
Players see changes within a minute or two (the answer is cached 60 s; the mod asks at most once a minute).

## Server list API (0.20.0 additions)

Old servers and old mods keep working: every new heartbeat field is optional, and every new
list field is left out when it is not set. Validation is strict; a bad field rejects the whole
heartbeat with `400` and a message (the Rust `master/` and the dedicated server use the same
rules and messages, see `crates/vicelink-mp-proto/src/listing.rs`).

`POST /v1/heartbeat` (body up to 16 KB) also takes:

| Field | Rule |
| --- | --- |
| `max_players` | Now 1 to 200 (was 64). |
| `description` | Text, at most 200 characters, no control, zero-width or bidi characters. Empty = none. |
| `tags` | List of at most 5 from `roleplay, coop, pvp, freeroam, racing, drift, duel, chill, hardcore, events` (case does not matter, repeats are dropped). |
| `uptime_s` | Whole seconds, 0 to 315360000. |
| `mods` | List of at most 20 `{name, version, url, sha256}`: name 1 to 40 printable characters, version 1 to 16 printable ASCII, `url` a plain `https://` address on exactly `github.com` or `git.gtahub.st`, `sha256` 64 hex. |
| `website` | Plain `https://` address with a domain name: no user name, no port, no IP, printable ASCII, at most 200 characters. |
| `show_address` | `true` (default) or `false`. See below. |
| `direct_address` | Tunnel servers only: their direct `ip:port`. |
| `requires_account`, `password`, `encrypted` | `true` or `false` (default). `password` is only the flag. |
| `caps` | The server's capability bits, a 32-bit unsigned number. |
| `server_key` | The server's public encryption key (X25519), exactly 64 hex characters; stored lowercase. |

**`show_address`.** The list never shows a hidden address anywhere:

- Direct server (`uses_tunnel: false`): `address` is the `ip:port` players join, so it is always
  listed. `show_address: false` is refused (`400`): players would have no way in.
- Tunnel server (`uses_tunnel: true`): `address` is the tunnel link. With `show_address: true` and a
  `direct_address`, the list also shows `direct_address` so players can choose direct UDP. With
  `show_address: false` the `direct_address` is dropped and never stored; players use the tunnel link.

The reply has `icon_hash` too (the server's stored icon, or `null`), so a server can tell when to
upload its icon again (after its listing expired, for example).

`GET /v1/servers` entries may now also have: `description`, `tags`, `uptime_s` (at `last_seen`),
`mods_count`, `website`, `direct_address`, `requires_account`, `password`, `caps`, `encrypted`,
`server_key`, `icon_hash`. The flags appear only when `true`. The mods themselves are not in the list, to keep it
small for older mods (they read at most 256 KB):

`GET /v1/servers/{server_id}` returns `{server, server_time}`: one listed server with every field,
`mods` included. `404` when it is not listed.

**`server_key`.** The full 32-byte key, not its short fingerprint: the game compares all 256 bits
with the key the server proves it holds in the encrypted handshake, and a truncated fingerprint
would be weaker for the same purpose. It is part of the heartbeat body, so only the holder of the
entry's secret (`server.id`) can set or change it (`403` otherwise). A player joining from the list
refuses a server whose key differs ("possible fake server"). This protects the first visit too, as
long as the list itself is honest: whoever controls the list service (or the Cloudflare account)
could list a wrong key, and the list does not prove who owns an `address`, so another entry may
name the same address with its own key.

**Icons.**

- `PUT /v1/icon/{server_id}` with the server's `X-Server-Secret` (or `Authorization: Bearer`), the
  raw file as the body. Only a listed server (`404` otherwise). Accepted: PNG (signature, `IHDR`
  first, `IEND` last) or GIF (`GIF87a`/`GIF89a`, ends with `;`), at most 64 KB (`413`) and 256x256
  pixels. Only these headers are read; the image is never decoded. The same file again is a no-op
  (`changed: false`); a different one is allowed once a minute per server (`429` with
  `Retry-After`). Reply: `{icon_hash, changed}` (`icon_hash` = SHA-256 of the file, hex).
- `GET /v1/icon/{server_id}` serves it while the server is listed, with `Content-Type` `image/png`
  or `image/gif`, `Cache-Control: public, max-age=300`, `ETag`, `X-Content-Type-Options: nosniff`
  and `Content-Security-Policy: default-src 'none'; sandbox`. A client should compare the file's
  SHA-256 with `icon_hash` from the list.
- The icon is deleted with the listing: on `DELETE /v1/heartbeat/{id}`, when the listing expires
  (next heartbeat from anyone, or the cron), and an expired server's icon is never served.
- Storage: at most 2,000 servers x 64 KB = 128 MB in D1, inside the free plan's 500 MB.

## Player pictures (0.25.0)

- Off until you set the `FLUXER_MEDIA_URL` var in `wrangler.toml` (where Fluxer serves profile
  pictures; an example is in the file). Unset, sign-in works exactly as before.
- At sign-in the Worker asks for the player's picture as a 128 px PNG (5 s timeout). It keeps it
  only if it is HTTP 200, at most 256 KiB, a real PNG and at most 1024x1024. Any problem: the player
  just has no picture; sign-in never fails because of it.
- Pictures are stored once each in the `avatars` table, by SHA-256; `accounts.avatar` holds the hash.
- `POST /v1/auth/verify` answers `{account_id, name, avatar}`: `avatar` is the hash or `null`.
- `GET /v1/avatar/{hash}` (64 lowercase hex) serves the PNG with `Content-Type: image/png`,
  `Cache-Control: public, max-age=31536000, immutable` and `X-Content-Type-Options: nosniff`;
  400 for a bad hash, 404 when unknown. Like the other reads it has no per-IP limit in the Worker
  (see "Not done" below).
- Existing database: run `npx wrangler d1 execute vicelink --remote --file=migrate-0.25.0-avatars.sql`
  before deploying the 0.25.0 Worker.

## Test locally

- `npm test` runs the unit tests on Node's built-in SQLite instead of D1.
- `node test/serve.js 8787` serves the Worker locally. In a second shell, run the Rust
  cross-tests against it:
  - `VICELINK_WORKER_URL=http://127.0.0.1:8787 cargo test -p vicelink-mp --lib worker_ -- --ignored`
  - then the same command with `-p vicelink-mp-server`

## Not done (on purpose)

- **Per-IP rate limits for list reads.** The Rust master had them. Add a Cloudflare
  rate-limiting rule on `/v1/*` (Dashboard → Security → WAF) if someone floods it.
- **A Linux build of the dedicated server cannot reach an https list.** WinHTTP is Windows-only.
  A plain `http://` list service still works there.
