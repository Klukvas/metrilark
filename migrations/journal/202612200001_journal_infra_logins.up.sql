-- 4-08 R1 (R-14 W-1, R-15): the 2-01 closed roles `replicator` and `monitor`
-- become the logins of physical replication and of postgres_exporter.
-- Credentials are deployment state: no password here, release_secrets.py
-- role-sql --cluster journal sets them; pg_hba admits each from its own peer.
--
-- replicator: LOGIN REPLICATION, no CONNECT on this database, no grants.
-- CONNECTION LIMIT 2 bounds ordinary sessions only (and those are refused
-- anyway without CONNECT): PostgreSQL 18 counts no walsender (physical or
-- logical) against rolconnlimit, so the streams are bounded by
-- max_wal_senders and pg_hba, which admits only the `replication`
-- pseudo-database from the peer /32.
-- monitor: LOGIN, pg_read_all_stats with INHERIT TRUE and SET FALSE, plus
-- EXECUTE on pg_ls_waldir() for the WAL size metric. Not pg_monitor: its
-- pg_read_all_settings would show superuser-only settings (primary_conninfo
-- with its connection string, hba_file, data_directory). It still sees other
-- sessions' query text.
-- CONNECT on this database only (PUBLIC has none since 202611160001), no
-- schema USAGE, read-only by default, 5 s statements (the 2-01 default was
-- 10 s), CONNECTION LIMIT 3. Its other 2-01 settings stay as they are.
-- Refuse an altered base before making either role usable. A verifier left
-- on a NOLOGIN role would become a working login before the release sets the
-- real one, so a set password is refused too.
DO $infra_logins$
DECLARE
  base text[] := ARRAY['search_path=pg_catalog, journal, pg_temp', 'log_parameter_max_length=0',
    'log_parameter_max_length_on_error=0', 'log_error_verbosity=terse', 'log_statement=none',
    'log_min_duration_statement=-1', 'statement_timeout=10s', 'transaction_timeout=30s',
    'lock_timeout=1s', 'idle_in_transaction_session_timeout=5s', 'synchronous_commit=local'];
  roles oid[] := ARRAY['monitor'::regrole::oid, 'replicator'::regrole::oid];
  holder text;
BEGIN
  SELECT rolname INTO holder FROM pg_catalog.pg_authid
   WHERE oid = ANY (roles) AND rolpassword IS NOT NULL ORDER BY rolname LIMIT 1;
  IF holder IS NOT NULL THEN
    RAISE EXCEPTION 'journal infra logins: % already has a password verifier, clear it before the up', holder;
  END IF;
  IF (SELECT count(*) FROM pg_catalog.pg_roles
       WHERE oid = ANY (roles) AND NOT (rolcanlogin OR rolsuper OR rolcreatedb OR rolcreaterole
         OR rolinherit OR rolbypassrls) AND rolreplication = (rolname = 'replicator')
         AND rolconnlimit = -1 AND rolconfig @> base AND rolconfig <@ base) <> 2
  OR EXISTS (
    SELECT FROM pg_catalog.pg_auth_members WHERE roleid = ANY (roles) OR member = ANY (roles)
  ) OR EXISTS (
    SELECT FROM pg_catalog.pg_db_role_setting WHERE setrole = ANY (roles) AND setdatabase <> 0
  ) OR EXISTS (
    SELECT FROM pg_catalog.pg_shdepend
     WHERE refclassid = 'pg_authid'::regclass AND refobjid = ANY (roles)
       AND deptype IN ('o','a','i','r')
  ) THEN
    RAISE EXCEPTION 'journal infra logins: unexpected role, settings, membership or ownership/ACL';
  END IF;
  EXECUTE pg_catalog.format('GRANT CONNECT ON DATABASE %I TO monitor', current_database());
END
$infra_logins$;

GRANT pg_read_all_stats TO monitor WITH INHERIT TRUE, SET FALSE;
GRANT EXECUTE ON FUNCTION pg_catalog.pg_ls_waldir() TO monitor;
ALTER ROLE monitor SET default_transaction_read_only = on;
ALTER ROLE monitor SET statement_timeout = '5s';
ALTER ROLE monitor LOGIN CONNECTION LIMIT 3;
ALTER ROLE replicator LOGIN CONNECTION LIMIT 2;
