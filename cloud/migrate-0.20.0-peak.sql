-- 0.20.0: the most players each server had today (UTC), shown in the Server Browser's details.
-- Run once on the live database, after migrate-0.20.0-server-key.sql and before deploying the
-- 0.20.0 Worker (the new Worker reads and writes these columns):
--   npx wrangler d1 execute vicelink --remote --file=migrate-0.20.0-peak.sql
-- Old mods ignore the new peak_today field in the list.
ALTER TABLE servers ADD COLUMN peak_today INTEGER;
ALTER TABLE servers ADD COLUMN peak_day TEXT;
