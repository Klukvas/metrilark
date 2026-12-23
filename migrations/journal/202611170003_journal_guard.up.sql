-- 2-01 S4: the actual journal_guard allowlist and the journal.allow_degraded
-- flag (ADR-0001 §3, §7, §12; model «Роли journal-pg», durability_log, guard_disk).
-- journal_guard gets LOGIN without a password: credentials are deployment
-- state (S8 compose, runbooks), never part of a migration. Nothing beyond §3/§12:
-- no budget_snapshot, no journal/key tables, no UPDATE of the append-only log.

-- Degradation switch (ADR-0001 §3 «Кто переключает», «Права guard»).
GRANT ALTER SYSTEM ON PARAMETER synchronous_standby_names TO journal_guard;
GRANT EXECUTE ON FUNCTION pg_catalog.pg_reload_conf() TO journal_guard;

-- Reaper (pg_signal_backend, §7) and visibility of wait_event/xact_start/
-- backend_xid/sync_state of other roles (pg_monitor). The role is NOINHERIT,
-- so each membership inherits explicitly; SET FALSE: nobody can become either
-- builtin role through journal_guard.
GRANT pg_signal_backend TO journal_guard WITH INHERIT TRUE, SET FALSE;
GRANT pg_monitor TO journal_guard WITH INHERIT TRUE, SET FALSE;

ALTER ROLE journal_guard LOGIN;
DO $database$
BEGIN
  EXECUTE pg_catalog.format('GRANT CONNECT ON DATABASE %I TO journal_guard', pg_catalog.current_database());
  -- ADR-0001 §3 «Флаг»: default true. A database-level user parameter, read by
  -- the guard once per start; only PostgreSQL boolean spellings are accepted,
  -- anything else fails closed.
  EXECUTE pg_catalog.format('ALTER DATABASE %I SET journal.allow_degraded = %L', pg_catalog.current_database(), 'on');
END
$database$;
GRANT USAGE ON SCHEMA journal TO journal_guard;
-- Start-up reconciliation reads the last row, entries/returns append rows and
-- the 13-month retention deletes old rows (К-37). Append-only: no UPDATE.
GRANT SELECT, INSERT, DELETE ON journal.durability_log TO journal_guard;
-- Free-space heartbeat of the PGDATA volume (one row, UPDATE without WHERE).
GRANT INSERT, UPDATE ON journal.guard_disk TO journal_guard;
