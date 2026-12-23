SET LOCAL ROLE journal_owner;
SET LOCAL lock_timeout = '1s';
-- The rows keep their counts; 2-03 readers never looked at the window.
ALTER TABLE journal.budget_snapshot
  DROP CONSTRAINT budget_snapshot_window_start_scope_check,
  DROP COLUMN window_start;
RESET ROLE;
