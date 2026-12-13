-- 0.17.0: Co-op servers are marked in the list. Run once on the live database before deploying:
--   npx wrangler d1 execute vicelink --remote --file=migrate-0.17.0-coop.sql
ALTER TABLE servers ADD COLUMN coop INTEGER NOT NULL DEFAULT 0;
