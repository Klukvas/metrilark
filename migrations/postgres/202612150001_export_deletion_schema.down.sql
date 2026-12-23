-- 4-06 S1: back to the 1-03 constraints of export and notification_outbox.
-- Rows written under the expanded rules (error_code too_large, a deleted
-- letter without its HMAC) make this down fail on the restored constraint
-- instead of being rewritten here.
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

ALTER TABLE public."notification_outbox" DROP CONSTRAINT IF EXISTS notification_outbox_recipient_limit_hmac_required;
ALTER TABLE public."notification_outbox" ALTER COLUMN recipient_limit_hmac SET NOT NULL;

DROP INDEX IF EXISTS public.export_state_created;
DROP INDEX IF EXISTS public.export_organization_created;

ALTER TABLE public."export" DROP CONSTRAINT export_error_code_check;
ALTER TABLE public."export" ADD CONSTRAINT export_error_code_check
  CHECK (error_code IN ('timeout','property_deleted','account_deleted','entity_deleted','internal_error'));

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
