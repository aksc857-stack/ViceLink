-- 0.25.0: players' Fluxer pictures. Run once on the live database before deploying the 0.25.0 Worker:
--   npx wrangler d1 execute vicelink --remote --file=migrate-0.25.0-avatars.sql
-- Accounts from before keep working: the new column may be empty.
ALTER TABLE accounts ADD COLUMN avatar TEXT;
CREATE TABLE IF NOT EXISTS avatars (
  hash       TEXT PRIMARY KEY,
  png        BLOB NOT NULL,
  created_ms INTEGER NOT NULL
);
