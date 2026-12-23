-- 4-07 S2: allow operator_event.action = maintenance.pause / maintenance.resume
-- (`metrilark maintenance pause|resume` under cp_failover, data-model
-- operator_event). Expand only: no grant changes; cp_failover stays NOLOGIN
-- until the owner's role package. ingest.* and org.internal_create are 4-08's.
SET LOCAL lock_timeout = '5s';
SET LOCAL ROLE cp_owner;
ALTER TABLE public.operator_event DROP CONSTRAINT operator_event_action_check;
ALTER TABLE public.operator_event ADD CONSTRAINT operator_event_action_check
  CHECK (action IN ('auth.revoke_user', 'auth.revoke_all', 'auth.expire_tokens', 'email.unsuppress', 'registry.reconcile', 'restore.run', 'lifecycle.cancel', 'deletion.break_glass', 'owner.assign', 'usage.credit', 'usage.correction', 'ledger.gap', 'ledger.expire', 'ledger.set_epoch', 'salt.break_glass', 'failover.run', 'journal.maint_resume', 'quarantine.reprocess', 'maintenance.pause', 'maintenance.resume')) NOT VALID;
ALTER TABLE public.operator_event VALIDATE CONSTRAINT operator_event_action_check;
RESET ROLE;
