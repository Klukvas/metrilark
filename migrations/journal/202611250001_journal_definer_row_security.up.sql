-- A SECURITY DEFINER function of the journal reads with the rights of its
-- owner. The key tables and journal.event belong to journal_maint, a role that
-- logs in: once it enables row security on its table, a policy expression of
-- its choice runs as the function owner inside the session of whoever calls
-- the function. Through journal.key_stats that takes a leader key of class
-- 10601 for the sampler session (the owner holds the two advisory grants of
-- 202611240002) and reads tables journal_maint may not read. With
-- row_security off such a query fails with 42501 before any policy expression
-- runs. Every definer function gets the setting, not only the one reader of
-- today, so the exact audit keeps one rule for all of them and for the next
-- function: CREATE OR REPLACE without the clause drops it and turns the audit red.
ALTER FUNCTION journal.cleanup_leader_release() SET row_security = off;
ALTER FUNCTION journal.cleanup_leader_try() SET row_security = off;
ALTER FUNCTION journal.commit_processing(uuid, uuid, integer, xid8, bigint, xid8, bigint, timestamp with time zone, timestamp with time zone, bigint, xid8, uuid, jsonb) SET row_security = off;
ALTER FUNCTION journal.db_size() SET row_security = off;
ALTER FUNCTION journal.install_generation_bounds(integer) SET row_security = off;
ALTER FUNCTION journal.key_stats(timestamp with time zone, timestamp with time zone) SET row_security = off;
ALTER FUNCTION journal.lifecycle_leader_try() SET row_security = off;
ALTER FUNCTION journal.privacy_close(text) SET row_security = off;
ALTER FUNCTION journal.privacy_reopen(text) SET row_security = off;
ALTER FUNCTION journal.processing_leader_try() SET row_security = off;
ALTER FUNCTION journal.publish_generation(integer, uuid) SET row_security = off;
ALTER FUNCTION journal.quota_usage_hourly(timestamp with time zone, timestamp with time zone, uuid) SET row_security = off;
ALTER FUNCTION journal.readback_append(uuid, bytea, text, text, uuid, text, uuid, bytea, pg_lsn, pg_lsn) SET row_security = off;
ALTER FUNCTION journal.readback_capture(uuid, oid, oid) SET row_security = off;
ALTER FUNCTION journal.readback_export(uuid, text) SET row_security = off;
ALTER FUNCTION journal.readback_reader_state(timestamp with time zone, text) SET row_security = off;
ALTER FUNCTION journal.readback_sql_witness(uuid) SET row_security = off;
ALTER FUNCTION journal.readback_writer_horizon(timestamp with time zone) SET row_security = off;
ALTER FUNCTION journal.register_candidate(integer, uuid, uuid, text, uuid, uuid) SET row_security = off;
ALTER FUNCTION journal.reserve_generation(integer, uuid, uuid, uuid, jsonb) SET row_security = off;
ALTER FUNCTION journal.sampler_leader_try() SET row_security = off;
ALTER FUNCTION journal.standby_flush_lsn() SET row_security = off;
