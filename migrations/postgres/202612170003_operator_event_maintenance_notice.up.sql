-- 4-08 S15b: allow email.maintenance_notice in operator_event.
-- `metrilark email maintenance-notice` journals every run with details
-- {start}, in the transaction of its letters, so a repeated announcement is
-- visible in the audit (decision 4-08 S15 (1)). Expand only: no grant
-- changes; cp_operator_cli already holds S I on operator_event (2-02).
SET LOCAL lock_timeout = '5s';
SET LOCAL ROLE cp_owner;
ALTER TABLE public.operator_event DROP CONSTRAINT operator_event_action_check;
ALTER TABLE public.operator_event ADD CONSTRAINT operator_event_action_check
  CHECK (action IN ('auth.revoke_user', 'auth.revoke_all', 'auth.expire_tokens', 'email.unsuppress', 'registry.reconcile', 'restore.run', 'lifecycle.cancel', 'deletion.break_glass', 'owner.assign', 'usage.credit', 'usage.correction', 'ledger.gap', 'ledger.expire', 'ledger.set_epoch', 'salt.break_glass', 'failover.run', 'journal.maint_resume', 'quarantine.reprocess', 'maintenance.pause', 'maintenance.resume', 'ingest.pause', 'ingest.resume', 'org.internal_create', 'email.maintenance_notice')) NOT VALID;
ALTER TABLE public.operator_event VALIDATE CONSTRAINT operator_event_action_check;
RESET ROLE;
