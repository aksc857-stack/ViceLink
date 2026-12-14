-- 0.20.0: richer server list (description, tags, mods, icon, ...). Run once on the live database
-- before deploying the 0.20.0 Worker:
--   npx wrangler d1 execute vicelink --remote --file=migrate-0.20.0-listing.sql
-- Old servers that send none of the new fields keep working: every new column may be empty.
ALTER TABLE servers ADD COLUMN description TEXT;
ALTER TABLE servers ADD COLUMN tags TEXT;
ALTER TABLE servers ADD COLUMN uptime_s INTEGER;
ALTER TABLE servers ADD COLUMN mods TEXT;
ALTER TABLE servers ADD COLUMN website TEXT;
ALTER TABLE servers ADD COLUMN direct_address TEXT;
ALTER TABLE servers ADD COLUMN requires_account INTEGER NOT NULL DEFAULT 0;
ALTER TABLE servers ADD COLUMN has_password INTEGER NOT NULL DEFAULT 0;
ALTER TABLE servers ADD COLUMN caps INTEGER;
ALTER TABLE servers ADD COLUMN encrypted INTEGER NOT NULL DEFAULT 0;
CREATE TABLE IF NOT EXISTS icons (
  server_id    TEXT PRIMARY KEY,
  hash         TEXT NOT NULL,
  content_type TEXT NOT NULL,
  width        INTEGER NOT NULL,
  height       INTEGER NOT NULL,
  data         BLOB NOT NULL,
  updated_ms   INTEGER NOT NULL
);
