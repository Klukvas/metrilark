-- 3-02 S1: first-consumer activation of the existing worker_reader base
-- (ADR-0001 §8, §12; model «Роли journal-pg», «Активация прав по стадиям»;
-- transfers from 2-01 S2/S3, 2-31, 2-30). LOGIN without a password: credentials
-- are deployment state (compose, runbooks), never part of a migration. DDL and
-- ready bodies of commit_processing / standby_flush_lsn / processing_leader_try
-- stay with 2-01; this migration only opens the approved full-base allowlist.
-- Direct cursor/H/event DML, keys, sequences, meta writes, memberships,
-- CREATE and TEMP stay denied. Role row_security=off: worker_reader SELECTs
-- journal.event owned by journal_maint (Дополнение 2-40, same threat as the
-- other LOGIN readers of those tables).

ALTER ROLE worker_reader LOGIN;
ALTER ROLE worker_reader SET row_security = off;

DO $database_acl$
BEGIN
  EXECUTE pg_catalog.format('GRANT CONNECT ON DATABASE %I TO worker_reader', pg_catalog.current_database());
END
$database_acl$;
GRANT USAGE ON SCHEMA journal TO worker_reader;

-- Journal payload and provenance for the processing cycle (ADR-0001 §8, §12).
GRANT SELECT ON journal.event, journal.journal_meta, journal.journal_cursor,
  journal.processing_highwater, journal.generation_lineage TO worker_reader;
-- Counters updated in the same outer transaction as commit_processing (К-7).
GRANT SELECT, INSERT, UPDATE ON journal.org_processed_bytes, journal.worker_restart TO worker_reader;

-- EXECUTE only through the ready helpers; no direct UPDATE of cursor/H.
GRANT EXECUTE ON FUNCTION
  journal.commit_processing(uuid, uuid, integer, xid8, bigint, xid8, bigint, timestamptz, timestamptz, bigint, xid8, uuid, jsonb)
  TO worker_reader;
GRANT EXECUTE ON FUNCTION journal.standby_flush_lsn() TO worker_reader;
GRANT EXECUTE ON FUNCTION journal.processing_leader_try() TO worker_reader;
