CREATE ROLE replicator LOGIN REPLICATION;
CREATE ROLE ingest_writer LOGIN;
CREATE ROLE worker_reader LOGIN;
CREATE ROLE journal_maint LOGIN;
CREATE ROLE unrelated LOGIN;
CREATE ROLE unauthorized LOGIN;
CREATE ROLE journal_guard LOGIN;
CREATE ROLE journal_owner NOLOGIN;
GRANT pg_monitor, pg_signal_backend TO journal_guard;
GRANT pg_monitor TO journal_owner;
GRANT ALTER SYSTEM ON PARAMETER synchronous_standby_names TO journal_guard;
GRANT EXECUTE ON FUNCTION pg_reload_conf() TO journal_guard;
REVOKE TEMPORARY ON DATABASE journal FROM PUBLIC;
CREATE SCHEMA journal AUTHORIZATION journal_maint;
CREATE TABLE journal.marker (id text PRIMARY KEY, txid xid8 DEFAULT pg_current_xact_id());
ALTER TABLE journal.marker OWNER TO journal_maint;
GRANT USAGE ON SCHEMA journal TO ingest_writer,worker_reader,journal_guard,journal_owner;
GRANT SELECT,INSERT ON journal.marker TO ingest_writer,unrelated;
GRANT USAGE ON SCHEMA journal TO unrelated;
ALTER ROLE ingest_writer SET synchronous_commit=on;
ALTER ROLE journal_maint SET statement_timeout='5s';
ALTER ROLE journal_maint SET transaction_timeout='5s';
ALTER ROLE journal_maint SET lock_timeout='1s';
CREATE FUNCTION journal.standby_flush_lsn() RETURNS pg_lsn LANGUAGE sql SECURITY DEFINER SET search_path=pg_catalog,journal,pg_temp AS $$ SELECT flush_lsn FROM pg_catalog.pg_stat_replication WHERE application_name='journal_standby' AND sync_state='sync' LIMIT 1 $$;
ALTER FUNCTION journal.standby_flush_lsn() OWNER TO journal_owner;
REVOKE ALL ON FUNCTION journal.standby_flush_lsn() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION journal.standby_flush_lsn() TO ingest_writer,worker_reader;

-- Explicit interpreter avoids executable-mode ambiguity on read-only host file sharing.
\! /bin/bash /journal-fixtures/replication.sh
DO $$ BEGIN
  IF position('host replication replicator samenet trust' in pg_read_file('pg_hba.conf')) = 0 THEN
    RAISE EXCEPTION 'synthetic replication fixture HBA rule missing';
  END IF;
END $$;

ALTER ROLE ingest_writer SET statement_timeout=0;
ALTER ROLE ingest_writer SET transaction_timeout='8s';
ALTER ROLE ingest_writer SET lock_timeout='2s';
ALTER ROLE ingest_writer SET plan_cache_mode=force_custom_plan;
\i /journal-fixtures/lock_keys.sql

ALTER ROLE ingest_writer SET idle_in_transaction_session_timeout='5s';
ALTER ROLE journal_maint SET idle_in_transaction_session_timeout='5s';
ALTER ROLE journal_maint SET synchronous_commit=local;
ALTER SYSTEM SET idle_in_transaction_session_timeout='10s';
SELECT pg_reload_conf();
