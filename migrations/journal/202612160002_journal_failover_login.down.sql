-- Removes the 4-07 S4 failover LOGIN/base allowlist and the failover leader
-- function, then gives the installer back to journal_maint with its 2-01 ACL
-- (journal_maint owner, explicit EXECUTE for journal_owner) and drops the
-- membership. The role itself and the allocator bodies stay with 2-01.
REVOKE EXECUTE ON FUNCTION journal.register_candidate(integer, uuid, uuid, text, uuid, uuid),
  journal.publish_generation(integer, uuid) FROM failover;
REVOKE EXECUTE ON FUNCTION journal.quota_usage_hourly(timestamptz, timestamptz, uuid) FROM failover;
REVOKE SELECT, INSERT, DELETE ON journal.ledger_position_history FROM failover;
REVOKE SELECT, UPDATE ON journal.ledger_position FROM failover;
REVOKE UPDATE (dataset_id, activation_id, epoch, txid, seq, accepted_at, processed_until, registry_seq,
  certificate_kind, prefix_receipt_id, timestamp_state) ON journal.journal_cursor FROM failover;
REVOKE UPDATE (maint_paused_at, maint_pause_reason) ON journal.journal_meta FROM failover;
REVOKE SELECT (txid, seq, accepted_at) ON journal.event FROM failover;
REVOKE SELECT ON journal.journal_meta, journal.generation_lineage, journal.processing_highwater,
  journal.journal_cursor FROM failover;
REVOKE USAGE ON SCHEMA journal FROM failover;
DO $database_acl$
BEGIN
  EXECUTE pg_catalog.format('REVOKE CONNECT ON DATABASE %I FROM failover', pg_catalog.current_database());
END
$database_acl$;
ALTER ROLE failover RESET row_security;
ALTER ROLE failover NOLOGIN;

DROP FUNCTION journal.processing_leader_try_failover();
