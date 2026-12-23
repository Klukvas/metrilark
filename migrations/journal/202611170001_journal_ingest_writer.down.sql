-- Removes only the S3 ingest allowlist, helpers and the journal_owner membership.
REVOKE SELECT ON journal.journal_meta, journal.budget_snapshot FROM ingest_writer;
REVOKE SELECT, INSERT ON journal.dedup_event_key, journal.dedup_business_key FROM ingest_writer;
REVOKE INSERT (accepted_at, organization_id, project_id, environment_id, env_kind, source_class, bill_class,
  event_id, generation, analytic_date, tariff_rules_version, schema_version, cleaner_version, payload_format,
  batch_index, record_bytes, late, clock_skew, has_business_key, payload) ON journal.event FROM ingest_writer;
REVOKE USAGE ON SCHEMA journal FROM ingest_writer;
DO $database_acl$
BEGIN
  EXECUTE pg_catalog.format('REVOKE CONNECT ON DATABASE %I FROM ingest_writer', pg_catalog.current_database());
END
$database_acl$;
ALTER ROLE ingest_writer NOLOGIN;
REVOKE pg_monitor FROM journal_owner;
DROP FUNCTION journal.standby_flush_lsn();
DROP FUNCTION journal.lock_keys(bigint[]);
