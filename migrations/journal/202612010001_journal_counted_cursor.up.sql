-- 2-03: the conservative counted txid boundary of the atomic sampler publication.
SET LOCAL ROLE journal_owner;
SET LOCAL lock_timeout = '1s';
ALTER TABLE journal.budget_snapshot
  ADD COLUMN counted_epoch integer
    CONSTRAINT budget_snapshot_counted_epoch_check CHECK (counted_epoch BETWEEN 1 AND 8388607),
  ADD COLUMN counted_txid xid8,
  ADD CONSTRAINT budget_snapshot_counted_scope_check CHECK (scope = 'global' OR (counted_epoch IS NULL AND counted_txid IS NULL)),
  ADD CONSTRAINT budget_snapshot_counted_origin_check CHECK (counted_epoch IS NOT NULL OR counted_txid IS NULL);
-- Epoch with a NULL txid is confirmed bottom; all NULL means unknown.
-- Existing table grants cover these columns. No new privileges.
RESET ROLE;
