-- 4-06 S1: expand-only schema of export and deletion; no functions, no grants.
-- N-1 binaries keep working: every change only widens what a row may hold.
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

-- `too_large` (decision D-5): a decrypted zip over 1 GiB fails for good, so a
-- client must not retry it. The closed list stays equal to ExportJob.error_code.
ALTER TABLE public."export" DROP CONSTRAINT export_error_code_check;
ALTER TABLE public."export" ADD CONSTRAINT export_error_code_check
  CHECK (error_code IN ('timeout','property_deleted','account_deleted','entity_deleted','too_large','internal_error'));

-- Organization limit (2 running, 20 per rolling 24 h) and the fair queue /
-- nightly janitor read export by these keys.
CREATE INDEX export_organization_created ON public."export" (organization_id, created_at);
CREATE INDEX export_state_created ON public."export" (state, created_at);

-- Decision D-3: the "deleted" letters are queued by lifecycle_advance, which has
-- no HMAC key; the address budget does not apply to them. Every other kind
-- still needs the budget HMAC.
ALTER TABLE public."notification_outbox" ALTER COLUMN recipient_limit_hmac DROP NOT NULL;
ALTER TABLE public."notification_outbox" ADD CONSTRAINT notification_outbox_recipient_limit_hmac_required
  CHECK (recipient_limit_hmac IS NOT NULL OR kind IN ('project.deleted','organization.deleted'));

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
