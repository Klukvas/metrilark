-- Allow org.set_plan in operator_event: `metrilark org set-plan` moves an
-- existing organization to the internal plan and journals the old and the new
-- plan with the reason. The organization's own audit_event reuses
-- subscription.plan_changed, so its CHECK stays as it is.
-- Expand only: no grant changes; cp_operator_cli already holds S I on
-- operator_event and plan_version (2-02).
-- Locks: ACCESS EXCLUSIVE on operator_event for its CHECK and the scan that
-- validates it, given up after 5 s of waiting.
SET LOCAL lock_timeout = '5s';
SET LOCAL ROLE cp_owner;
ALTER TABLE public.operator_event DROP CONSTRAINT operator_event_action_check;
ALTER TABLE public.operator_event ADD CONSTRAINT operator_event_action_check
  CHECK (action IN ('auth.revoke_user', 'auth.revoke_all', 'auth.expire_tokens', 'email.unsuppress', 'registry.reconcile', 'restore.run', 'lifecycle.cancel', 'deletion.break_glass', 'owner.assign', 'usage.credit', 'usage.correction', 'ledger.gap', 'ledger.expire', 'ledger.set_epoch', 'salt.break_glass', 'failover.run', 'journal.maint_resume', 'quarantine.reprocess', 'maintenance.pause', 'maintenance.resume', 'ingest.pause', 'ingest.resume', 'org.internal_create', 'email.maintenance_notice', 'org.set_plan')) NOT VALID;
ALTER TABLE public.operator_event VALIDATE CONSTRAINT operator_event_action_check;
RESET ROLE;
