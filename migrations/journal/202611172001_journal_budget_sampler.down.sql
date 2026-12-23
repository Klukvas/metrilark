-- Removes only the S6 budget_sampler allowlist, the two size helpers and the
-- journal_owner column read of the key parents.
REVOKE SELECT ON journal.durability_log, journal.guard_disk, journal.journal_meta, journal.ledger_position,
  journal.org_processed_bytes FROM budget_sampler;
REVOKE SELECT, INSERT, UPDATE, DELETE ON journal.key_usage, journal.quota_usage, journal.ingest_heartbeat FROM budget_sampler;
REVOKE SELECT, INSERT, UPDATE ON journal.budget_snapshot, journal.sampler_cursor, journal.org_accepted_bytes FROM budget_sampler;
REVOKE SELECT (dataset_id, activation_id, epoch, txid, seq) ON journal.journal_cursor FROM budget_sampler;
REVOKE SELECT (txid, seq, accepted_at, organization_id, project_id, env_kind, source_class, bill_class, record_bytes)
  ON journal.event FROM budget_sampler;
REVOKE USAGE ON SCHEMA journal FROM budget_sampler;
DO $database_acl$
BEGIN
  EXECUTE pg_catalog.format('REVOKE CONNECT ON DATABASE %I FROM budget_sampler', pg_catalog.current_database());
END
$database_acl$;
ALTER ROLE budget_sampler NOLOGIN;
DROP FUNCTION journal.db_size();
DROP FUNCTION journal.key_stats(timestamptz, timestamptz);
REVOKE SELECT (accepted_at, organization_id) ON journal.dedup_event_key, journal.dedup_business_key FROM journal_owner;
