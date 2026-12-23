-- Removes the S5 readback functions, partition helpers, privacy close and the owner's pg_stat_file grant.
DROP FUNCTION journal.privacy_reopen(text);
DROP FUNCTION journal.privacy_close(text);
DROP TABLE journal.privacy_incident;
ALTER TABLE journal.journal_meta DROP CONSTRAINT journal_meta_privacy_reason_check;
ALTER TABLE journal.journal_meta DROP CONSTRAINT journal_meta_privacy_close_check;
ALTER TABLE journal.journal_meta DROP COLUMN privacy_close_reason;
ALTER TABLE journal.journal_meta DROP COLUMN privacy_closed_at;
REVOKE EXECUTE ON FUNCTION pg_catalog.pg_stat_file(text, boolean) FROM journal_owner;
DROP FUNCTION journal.lifecycle_stage_leaf(oid);
DROP FUNCTION journal.lifecycle_create_leaf(text, timestamptz);
DROP FUNCTION journal.readback_writer_horizon(timestamptz);
DROP FUNCTION journal.readback_append(uuid, bytea, text, text, uuid, text, uuid, bytea, pg_lsn, pg_lsn);
DROP FUNCTION journal.readback_sql_witness(uuid);
DROP FUNCTION journal.readback_export(uuid, text);
DROP FUNCTION journal.readback_capture(uuid, oid, oid);
DROP FUNCTION journal.readback_reader_state(timestamptz, text);
