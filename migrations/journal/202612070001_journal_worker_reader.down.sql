-- Removes only the 3-02 S1 worker_reader LOGIN/base allowlist. Helper bodies
-- and the role itself stay with 2-01.
REVOKE EXECUTE ON FUNCTION journal.processing_leader_try() FROM worker_reader;
REVOKE EXECUTE ON FUNCTION journal.standby_flush_lsn() FROM worker_reader;
REVOKE EXECUTE ON FUNCTION
  journal.commit_processing(uuid, uuid, integer, xid8, bigint, xid8, bigint, timestamptz, timestamptz, bigint, xid8, uuid, jsonb)
  FROM worker_reader;
REVOKE SELECT, INSERT, UPDATE ON journal.org_processed_bytes, journal.worker_restart FROM worker_reader;
REVOKE SELECT ON journal.event, journal.journal_meta, journal.journal_cursor,
  journal.processing_highwater, journal.generation_lineage FROM worker_reader;
REVOKE USAGE ON SCHEMA journal FROM worker_reader;
DO $database_acl$
BEGIN
  EXECUTE pg_catalog.format('REVOKE CONNECT ON DATABASE %I FROM worker_reader', pg_catalog.current_database());
END
$database_acl$;
ALTER ROLE worker_reader RESET row_security;
ALTER ROLE worker_reader NOLOGIN;
