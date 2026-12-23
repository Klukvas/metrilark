-- Removes only the S7 cleanup routines. Leaves, roles and earlier functions stay.
DROP FUNCTION IF EXISTS journal.cleanup_drop_staged(bigint, bigint);
DROP FUNCTION IF EXISTS journal.cleanup_staged_status(bigint, bigint);
DROP FUNCTION IF EXISTS journal.cleanup_stage_event(timestamptz, bigint, bigint);
DROP FUNCTION IF EXISTS journal.cleanup_candidate(bigint, bigint);
DROP FUNCTION IF EXISTS journal.cleanup_delete(timestamptz, uuid, boolean);
DROP FUNCTION IF EXISTS journal.cleanup_count(timestamptz);
DROP FUNCTION IF EXISTS journal.cleanup_accounted_bytes();
DROP FUNCTION IF EXISTS journal.cleanup_bound();
DROP FUNCTION IF EXISTS journal.cleanup_ancestry();
DROP FUNCTION IF EXISTS journal.cleanup_session();
