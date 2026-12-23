-- Restore 2-01's closed role. Keep its pre-existing §7 defaults intact.
ALTER ROLE journal_operator NOLOGIN;
-- The deployment's verifier must not outlive the LOGIN it was set for.
ALTER ROLE journal_operator PASSWORD NULL;
REVOKE SELECT (free_bytes, at) ON journal.guard_disk FROM journal_operator;
REVOKE SELECT (mode, at, from_lsn, to_lsn, caught_up_lsn)
  ON journal.durability_log FROM journal_operator;
REVOKE SELECT (dataset_id, activation_id, epoch, txid, seq)
  ON journal.sampler_cursor FROM journal_operator;
REVOKE SELECT (dataset_id, activation_id, epoch, txid, seq, at)
  ON journal.ledger_position FROM journal_operator;
REVOKE SELECT (dataset_id, activation_id, epoch, txid, seq, accepted_at, processed_until)
  ON journal.journal_cursor FROM journal_operator;
REVOKE SELECT (dataset_id, generation, epoch, activation_id, phase, maint_paused_at)
  ON journal.journal_meta FROM journal_operator;
REVOKE USAGE ON SCHEMA journal FROM journal_operator;
DO $operator$
BEGIN
  EXECUTE pg_catalog.format('REVOKE CONNECT ON DATABASE %I FROM journal_operator', current_database());
END
$operator$;
