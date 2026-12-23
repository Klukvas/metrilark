-- 4-08 S16 (R-9), ADR-0001 §7 and data-model «Роли journal-pg».
-- The manual psql role already has the §7 defaults from 202611160001.
-- Refuse an altered base before making the role usable. Credentials and
-- the operator host address belong to the deployment.
DO $operator$
DECLARE
  operator_oid oid := 'journal_operator'::regrole;
BEGIN
  IF NOT EXISTS (
    SELECT FROM pg_catalog.pg_roles
     WHERE oid = operator_oid AND NOT (rolcanlogin OR rolsuper OR rolcreatedb
       OR rolcreaterole OR rolinherit OR rolreplication OR rolbypassrls)
       AND rolconfig @> ARRAY['statement_timeout=60s', 'transaction_timeout=5min',
         'lock_timeout=1s', 'idle_in_transaction_session_timeout=30s',
         'default_transaction_read_only=on', 'synchronous_commit=local']
  ) OR EXISTS (
    SELECT FROM pg_catalog.pg_auth_members
     WHERE roleid = operator_oid OR member = operator_oid
  ) OR EXISTS (
    SELECT FROM pg_catalog.pg_db_role_setting WHERE setrole = operator_oid
       AND setdatabase = (SELECT oid FROM pg_catalog.pg_database WHERE datname=current_database())
  ) OR EXISTS (
    SELECT FROM pg_catalog.pg_shdepend
     WHERE refclassid = 'pg_authid'::regclass AND refobjid = operator_oid
       AND deptype IN ('o','a','i','r')
  ) THEN
    RAISE EXCEPTION 'journal_operator: unexpected role, settings, membership or ownership/ACL';
  END IF;
  EXECUTE pg_catalog.format('GRANT CONNECT ON DATABASE %I TO journal_operator', current_database());
END
$operator$;

GRANT USAGE ON SCHEMA journal TO journal_operator;
GRANT SELECT (dataset_id, generation, epoch, activation_id, phase, maint_paused_at)
  ON journal.journal_meta TO journal_operator;
GRANT SELECT (dataset_id, activation_id, epoch, txid, seq, accepted_at, processed_until)
  ON journal.journal_cursor TO journal_operator;
GRANT SELECT (dataset_id, activation_id, epoch, txid, seq, at)
  ON journal.ledger_position TO journal_operator;
GRANT SELECT (dataset_id, activation_id, epoch, txid, seq)
  ON journal.sampler_cursor TO journal_operator;
GRANT SELECT (mode, at, from_lsn, to_lsn, caught_up_lsn)
  ON journal.durability_log TO journal_operator;
GRANT SELECT (free_bytes, at) ON journal.guard_disk TO journal_operator;
ALTER ROLE journal_operator LOGIN;
