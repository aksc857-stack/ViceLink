-- 0.20.0: "What's new" in the mod's Server Browser. Run once on the live database, best before
-- deploying the 0.20.0 Worker (until it runs, /news answers 500 and the mod shows the notes of
-- its own version; the server list is not affected):
--   npx wrangler d1 execute vicelink --remote --file=migrate-0.20.0-news.sql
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
