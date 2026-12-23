-- 2-38: a quota row carries the window its count was summed over (ADR-0004
-- п. 3, «Окно в строках снимка»). Admission compares with the plan limits
-- only the rows of its own current window, so a window change (new month,
-- trial → paid, another tariff) can no longer stop a client early.
SET LOCAL ROLE journal_owner;
SET LOCAL lock_timeout = '1s';
ALTER TABLE journal.budget_snapshot
  ADD COLUMN window_start timestamptz;
-- The 2-03 rows name no window, so no reader can place them: they go, and the
-- next sampler cycle republishes the whole grid with its window. Until then a
-- missing cell is unknown (503), never a silent zero.
DELETE FROM journal.budget_snapshot WHERE scope = 'quota';
-- Hour alignment of the CP bound is deliberately not a CHECK: a malformed
-- window must close one organization in admission, never fail the publication
-- of every organization. The uniqueness key stays on the dimensions: the
-- sampler has no DELETE here, so a window in the key would leave a dead grid
-- behind at every window change.
ALTER TABLE journal.budget_snapshot
  ADD CONSTRAINT budget_snapshot_window_start_scope_check CHECK ((scope = 'quota') = (window_start IS NOT NULL));
RESET ROLE;
