-- 4-08 S15b: back to the 4-08 S12 operator_event CHECK. VALIDATE refuses the
-- down while an email.maintenance_notice row exists: the audit trail is never
-- dropped to make a contract fit.
SET LOCAL lock_timeout = '5s';
SET LOCAL ROLE cp_owner;
ALTER TABLE public.operator_event DROP CONSTRAINT operator_event_action_check;
ALTER TABLE public.operator_event ADD CONSTRAINT operator_event_action_check
  CHECK (action IN ('auth.revoke_user', 'auth.revoke_all', 'auth.expire_tokens', 'email.unsuppress', 'registry.reconcile', 'restore.run', 'lifecycle.cancel', 'deletion.break_glass', 'owner.assign', 'usage.credit', 'usage.correction', 'ledger.gap', 'ledger.expire', 'ledger.set_epoch', 'salt.break_glass', 'failover.run', 'journal.maint_resume', 'quarantine.reprocess', 'maintenance.pause', 'maintenance.resume', 'ingest.pause', 'ingest.resume', 'org.internal_create')) NOT VALID;
ALTER TABLE public.operator_event VALIDATE CONSTRAINT operator_event_action_check;
RESET ROLE;
