-- 2-40: roles that read journal_maint tables directly must not run a future
-- row policy of that owner. budget_sampler and ingest_writer keep CHECK,
-- DEFAULT and triggers on write; only the row_security GUC is turned off.
-- Runtime sessions refuse to continue when the setting is missing (see
-- budget_sampler/leader.rs and journal_pg/sql.rs).
ALTER ROLE budget_sampler SET row_security = off;
ALTER ROLE ingest_writer SET row_security = off;
