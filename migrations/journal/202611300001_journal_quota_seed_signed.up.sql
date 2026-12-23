-- 2-03: final-ledger CP window nets are signed; raw sampler counts remain nonnegative.
-- Existing rows receive false before the widened check. No role or ACL changes.
SET LOCAL ROLE journal_owner;
SET LOCAL lock_timeout = '1s';
ALTER TABLE journal.quota_usage
  ADD COLUMN seeded boolean NOT NULL DEFAULT false;
ALTER TABLE journal.quota_usage
  DROP CONSTRAINT quota_usage_count_check,
  ADD CONSTRAINT quota_usage_count_check CHECK (count >= 0 OR seeded);
RESET ROLE;
