-- 3-03 S4 fix: backfill ledger_position bottom for journals that completed
-- bootstrap before 202612080103 (function REPLACE only — no data repair).
-- Idempotent: inserts only when journal_meta exists and the singleton row is
-- absent. Empty (uninitialized) journals are untouched.
INSERT INTO journal.ledger_position (dataset_id, activation_id, epoch, txid, seq, at)
SELECT m.dataset_id, m.activation_id, m.epoch, NULL, NULL, pg_catalog.clock_timestamp()
FROM journal.journal_meta m
WHERE NOT EXISTS (SELECT FROM journal.ledger_position);
