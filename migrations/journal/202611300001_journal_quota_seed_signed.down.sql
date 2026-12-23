-- 2-03: never discard or clamp signed seed data during rollback.
SET LOCAL ROLE journal_owner;
SET LOCAL lock_timeout = '1s';
LOCK TABLE journal.quota_usage IN ACCESS EXCLUSIVE MODE;
DO $rollback$
BEGIN
  IF EXISTS (SELECT FROM journal.quota_usage WHERE count < 0) THEN
    RAISE EXCEPTION 'quota_seed_signed: negative seed counts block rollback' USING ERRCODE = '23514';
  END IF;
END
$rollback$;
ALTER TABLE journal.quota_usage
  DROP CONSTRAINT quota_usage_count_check,
  ADD CONSTRAINT quota_usage_count_check CHECK (count >= 0),
  DROP COLUMN seeded;
RESET ROLE;
