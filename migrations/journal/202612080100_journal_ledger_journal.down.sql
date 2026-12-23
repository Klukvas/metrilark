-- Removes only the 3-03 S1 ledger_journal LOGIN/base allowlist. Helper bodies
-- and the role itself stay with 2-01.
REVOKE EXECUTE ON FUNCTION
  journal.quota_usage_hourly(timestamp with time zone, timestamp with time zone, uuid)
  FROM ledger_journal;
REVOKE SELECT, INSERT, DELETE ON journal.ledger_position_history FROM ledger_journal;
REVOKE SELECT, UPDATE ON journal.ledger_position FROM ledger_journal;
REVOKE SELECT ON journal.journal_meta, journal.journal_cursor,
  journal.processing_highwater, journal.generation_lineage FROM ledger_journal;
REVOKE SELECT (
  txid, seq, accepted_at, organization_id, project_id, environment_id,
  env_kind, source_class, bill_class, tariff_rules_version
) ON journal.event FROM ledger_journal;
REVOKE USAGE ON SCHEMA journal FROM ledger_journal;
DO $database_acl$
BEGIN
  EXECUTE pg_catalog.format('REVOKE CONNECT ON DATABASE %I FROM ledger_journal', pg_catalog.current_database());
END
$database_acl$;
ALTER ROLE ledger_journal RESET row_security;
ALTER ROLE ledger_journal NOLOGIN;
