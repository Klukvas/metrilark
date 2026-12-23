-- 4-08 S12: back to the 4-07 operator_event and the 1-16 audit_event CHECKs.
-- VALIDATE refuses the down while rows of the 4-08 actions exist: the audit
-- trail is never dropped to make a contract fit.
SET LOCAL lock_timeout = '5s';
SET LOCAL ROLE cp_owner;
ALTER TABLE public.operator_event DROP CONSTRAINT operator_event_action_check;
ALTER TABLE public.operator_event ADD CONSTRAINT operator_event_action_check
  CHECK (action IN ('auth.revoke_user', 'auth.revoke_all', 'auth.expire_tokens', 'email.unsuppress', 'registry.reconcile', 'restore.run', 'lifecycle.cancel', 'deletion.break_glass', 'owner.assign', 'usage.credit', 'usage.correction', 'ledger.gap', 'ledger.expire', 'ledger.set_epoch', 'salt.break_glass', 'failover.run', 'journal.maint_resume', 'quarantine.reprocess', 'maintenance.pause', 'maintenance.resume')) NOT VALID;
ALTER TABLE public.operator_event VALIDATE CONSTRAINT operator_event_action_check;
ALTER TABLE public.audit_event DROP CONSTRAINT audit_event_action_check;
ALTER TABLE public.audit_event ADD CONSTRAINT audit_event_action_check
  CHECK (action IN ('member.invited', 'invitation.resent', 'invitation.revoked', 'invitation.accepted', 'member.role_changed', 'member.removed', 'ownership.transferred', 'organization.created', 'organization.renamed', 'project.created', 'project.updated', 'project.settings_updated', 'environment.hostname_filter_changed', 'key.created', 'key.revoked', 'public_id.rotated', 'export.requested', 'export.downloaded', 'project.deletion_requested', 'project.deletion_cancelled', 'project.deletion_fenced', 'project.deleted', 'organization.deletion_requested', 'organization.deletion_cancelled', 'organization.deletion_fenced', 'organization.deleted', 'organization.data_kept', 'organization.auto_deletion_scheduled', 'property.deletion_requested', 'property.purged', 'subscription.state_changed', 'subscription.plan_changed', 'subscription.cancel_scheduled', 'subscription.resumed', 'usage.credit_granted', 'operator.break_glass_deletion', 'operator.deletion_cancelled', 'operator.owner_assigned')) NOT VALID;
ALTER TABLE public.audit_event VALIDATE CONSTRAINT audit_event_action_check;
RESET ROLE;
