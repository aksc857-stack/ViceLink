-- 0.20.0: each server's public encryption key in the list, so players check the server they reach
-- on the first visit too. Run once on the live database, after migrate-0.20.0-listing.sql and
-- before deploying the 0.20.0 Worker (the new Worker reads and writes this column):
--   npx wrangler d1 execute vicelink --remote --file=migrate-0.20.0-server-key.sql
-- Old servers that send no key keep working: the column may be empty.
ALTER TABLE servers ADD COLUMN server_key TEXT;
