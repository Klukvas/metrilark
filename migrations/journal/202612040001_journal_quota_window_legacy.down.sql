-- Drop the N-1 stamp before the 2-38 down migration drops the column.
SET LOCAL ROLE journal_owner;
SET LOCAL lock_timeout = '1s';
DROP TRIGGER budget_snapshot_legacy_window ON journal.budget_snapshot;
DROP FUNCTION journal.budget_snapshot_legacy_window();
RESET ROLE;
