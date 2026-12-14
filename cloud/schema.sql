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
  last_seen_ms  INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS servers_seen ON servers(last_seen_ms);
CREATE INDEX IF NOT EXISTS servers_ip ON servers(owner_ip);

CREATE TABLE IF NOT EXISTS accounts (
  id              TEXT PRIMARY KEY,   -- "fluxer:<user id>"
  name            TEXT NOT NULL,
  created_ms      INTEGER NOT NULL,
  last_login_ms   INTEGER NOT NULL,
  profile         TEXT,               -- validated JSON, at most 20 KB
  profile_updated INTEGER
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
