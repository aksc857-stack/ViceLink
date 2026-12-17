-- GotTwoApples MP list service + accounts (Cloudflare D1). Apply with:
--   npx wrangler d1 execute vicelink --remote --file=schema.sql
CREATE TABLE IF NOT EXISTS servers (
  server_id     TEXT PRIMARY KEY,
  secret        TEXT NOT NULL,
  name          TEXT NOT NULL,
  host_name     TEXT NOT NULL,
  players       INTEGER NOT NULL,
  max_players   INTEGER NOT NULL,
  mp_version    TEXT NOT NULL,
  proto_version INTEGER NOT NULL,
  address       TEXT NOT NULL,
  uses_tunnel   INTEGER NOT NULL,
  coop          INTEGER NOT NULL DEFAULT 0,   -- 0.17.0; existing databases: migrate-0.17.0-coop.sql
  region        TEXT,
  owner_ip      TEXT NOT NULL,
  last_seen_ms  INTEGER NOT NULL,
  -- 0.20.0 listing fields; existing databases: migrate-0.20.0-listing.sql
  description      TEXT,                      -- up to 200 characters
  tags             TEXT,                      -- JSON list, up to 5 from the fixed list
  uptime_s         INTEGER,
  mods             TEXT,                      -- JSON list of {name, version, url, sha256}, up to 20
  website          TEXT,                      -- https only
  direct_address   TEXT,                      -- tunnel servers that chose show_address = true
  requires_account INTEGER NOT NULL DEFAULT 0,
  has_password     INTEGER NOT NULL DEFAULT 0, -- a flag only, never the password
  caps             INTEGER,
  encrypted        INTEGER NOT NULL DEFAULT 0,
  server_key       TEXT,                      -- 64 hex, the server's public encryption key; migrate-0.20.0-server-key.sql
  peak_today       INTEGER,                   -- most players on peak_day (UTC); migrate-0.20.0-peak.sql
  peak_day         TEXT                       -- "YYYY-MM-DD"
);
CREATE INDEX IF NOT EXISTS servers_seen ON servers(last_seen_ms);
CREATE INDEX IF NOT EXISTS servers_ip ON servers(owner_ip);

-- 0.20.0: one icon per listed server (PNG or GIF, checked header, at most 64 KB and 256x256).
-- Removed with the server's listing.
CREATE TABLE IF NOT EXISTS icons (
  server_id    TEXT PRIMARY KEY,
  hash         TEXT NOT NULL,     -- SHA-256 of data, hex; the list shows it as icon_hash
  content_type TEXT NOT NULL,     -- image/png or image/gif
  width        INTEGER NOT NULL,
  height       INTEGER NOT NULL,
  data         BLOB NOT NULL,
  updated_ms   INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS accounts (
  id              TEXT PRIMARY KEY,   -- "fluxer:<user id>"
  name            TEXT NOT NULL,
  created_ms      INTEGER NOT NULL,
  last_login_ms   INTEGER NOT NULL,
  profile         TEXT,               -- validated JSON, at most 20 KB
  profile_updated INTEGER,
  avatar          TEXT                -- 0.25.0: hash in avatars, or NULL; migrate-0.25.0-avatars.sql
);

-- 0.25.0: Fluxer pictures kept at sign-in (checked PNG, at most 256 KiB and 1024x1024),
-- served by hash at /v1/avatar/{hash}.
CREATE TABLE IF NOT EXISTS avatars (
  hash       TEXT PRIMARY KEY,        -- SHA-256 of png, hex
  png        BLOB NOT NULL,
  created_ms INTEGER NOT NULL
);

-- One row per sign-in in progress: the mod polls with its secret until the browser part ends.
-- Rows live 10 minutes at most and the token is handed out once.
CREATE TABLE IF NOT EXISTS logins (
  id         TEXT PRIMARY KEY,
  poll_hash  TEXT NOT NULL,         -- SHA-256 of the mod's poll secret
  created_ms INTEGER NOT NULL,
  token      TEXT,
  name       TEXT,
  error      TEXT
);

-- One-use join tickets (2 minutes): a short random id fits in a chat command.
CREATE TABLE IF NOT EXISTS tickets (
  ticket     TEXT PRIMARY KEY,
  account_id TEXT NOT NULL,
  name       TEXT NOT NULL,
  exp_ms     INTEGER NOT NULL
);

-- 0.20.0: "What's new" in the mod's Server Browser. Written with tools/news.mjs (see README.md).
CREATE TABLE IF NOT EXISTS news (
  id         INTEGER PRIMARY KEY AUTOINCREMENT,
  date       TEXT NOT NULL,              -- YYYY-MM-DD
  title      TEXT NOT NULL,              -- at most 80 characters
  lines      TEXT NOT NULL DEFAULT '[]', -- JSON list of at most 4 lines, 140 characters each
  image      TEXT,                       -- id in news_image_parts, or NULL
  created_ms INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS news_meta (
  k TEXT PRIMARY KEY,                    -- 'version_latest'
  v TEXT NOT NULL
);
-- A picture is raw RGBA, 512 x 288, in parts of 32 KiB (one SQL statement stays under 100 KB).
CREATE TABLE IF NOT EXISTS news_image_parts (
  image_id TEXT NOT NULL,
  part     INTEGER NOT NULL,
  data     BLOB NOT NULL,
  PRIMARY KEY (image_id, part)
);
