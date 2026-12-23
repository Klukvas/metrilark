-- 4-08 P4 (W-1, R-15; decided by delegation 2026-12-19): the two
-- infrastructure logins of control-pg. LOGIN without a password: credentials
-- are deployment state (release `role_passwords` sets the SCRAM verifier from
-- deploy/secrets, the standby receives it through physical replication),
-- never part of a migration. pg_hba admits each only from its own network.
--
-- cp_replicator: physical replication only; no grant, replication needs none.
-- CONNECTION LIMIT 2 bounds ordinary sessions only: PostgreSQL 18 counts no
-- walsender (physical or logical) against rolconnlimit, so the streams are
-- bounded by max_wal_senders (5) and pg_hba, which admits only the
-- `replication` pseudo-database from the peer /32.
-- cp_monitor: postgres_exporter. pg_read_all_stats with INHERIT (the role is
-- NOINHERIT) and without SET, plus EXECUTE on pg_ls_waldir() for the WAL size
-- metric. Not pg_monitor: its pg_read_all_settings would show superuser-only
-- settings (primary_conninfo, hba_file, data_directory). It still sees
-- other sessions' query text. No USAGE on public (PUBLIC has none since
-- 1-03), so no application table is readable; read-only default and a short
-- statement timeout. CONNECT comes from PUBLIC, as for every control-plane
-- login.
--
-- Fail-fast like the 1-03 baseline: an existing role is never adopted.
DO $preflight$
DECLARE conflict text;
BEGIN
  SELECT rolname INTO conflict FROM pg_catalog.pg_roles
  WHERE rolname = ANY (ARRAY['cp_replicator','cp_monitor']) LIMIT 1;
  IF conflict IS NOT NULL THEN RAISE EXCEPTION 'control plane role already exists: %', conflict; END IF;
END
$preflight$;

CREATE ROLE cp_replicator LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOINHERIT REPLICATION NOBYPASSRLS CONNECTION LIMIT 2;
CREATE ROLE cp_monitor LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOINHERIT NOREPLICATION NOBYPASSRLS CONNECTION LIMIT 3;

GRANT pg_read_all_stats TO cp_monitor WITH INHERIT TRUE, SET FALSE;
GRANT EXECUTE ON FUNCTION pg_catalog.pg_ls_waldir() TO cp_monitor;
ALTER ROLE cp_monitor SET default_transaction_read_only = on;
ALTER ROLE cp_monitor SET statement_timeout = '5s';
