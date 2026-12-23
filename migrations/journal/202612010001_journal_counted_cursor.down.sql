SET LOCAL ROLE journal_owner;
SET LOCAL lock_timeout = '1s';
ALTER TABLE journal.budget_snapshot
  DROP CONSTRAINT budget_snapshot_counted_origin_check,
  DROP CONSTRAINT budget_snapshot_counted_scope_check,
  DROP COLUMN counted_txid,
  DROP COLUMN counted_epoch;
RESET ROLE;
