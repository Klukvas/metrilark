-- 3-03 S1: first-consumer activation of the existing ledger_journal base
-- (ADR-0001 §12; model «Роли journal-pg», «Активация прав по стадиям»;
-- R3 FULL base; Передача 0-37 ACL). LOGIN without a password: credentials
-- are deployment state (compose, runbooks), never part of a migration. DDL and
-- ready body of quota_usage_hourly stay with 2-01; this migration only opens
-- the approved full-base allowlist. Payload, keys, sequences, cursor/H/meta
-- DML, memberships, CREATE and TEMP stay denied. Role row_security=off:
-- ledger_journal SELECTs journal.event owned by journal_maint (Дополнение 2-40,
-- same threat as the other LOGIN readers of those tables).

ALTER ROLE ledger_journal LOGIN;
ALTER ROLE ledger_journal SET row_security = off;

DO $database_acl$
BEGIN
  EXECUTE pg_catalog.format('GRANT CONNECT ON DATABASE %I TO ledger_journal', pg_catalog.current_database());
END
$database_acl$;
GRANT USAGE ON SCHEMA journal TO ledger_journal;

-- Column-level event allowlist only (ADR-0001 §12); payload stays closed.
GRANT SELECT (
  txid, seq, accepted_at, organization_id, project_id, environment_id,
  env_kind, source_class, bill_class, tariff_rules_version
) ON journal.event TO ledger_journal;

-- Cursor / meta / H / lineage for the accounting cycle and ordinary-seal mint.
GRANT SELECT ON journal.journal_meta, journal.journal_cursor,
  journal.processing_highwater, journal.generation_lineage TO ledger_journal;

-- Mirror of ledger_cursor after CP COMMIT (metering.md cycle step 9).
GRANT SELECT, UPDATE ON journal.ledger_position TO ledger_journal;
GRANT SELECT, INSERT, DELETE ON journal.ledger_position_history TO ledger_journal;

-- Hourly verification provider; body stays with 2-01.
GRANT EXECUTE ON FUNCTION
  journal.quota_usage_hourly(timestamp with time zone, timestamp with time zone, uuid)
  TO ledger_journal;
