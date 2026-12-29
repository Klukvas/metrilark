-- Refuses while the audit journal holds a read_token.* row: history is not rewritten.
SET LOCAL lock_timeout = '5s';
SET LOCAL ROLE cp_owner;
ALTER TABLE public.audit_event DROP CONSTRAINT audit_event_action_check;
ALTER TABLE public.audit_event ADD CONSTRAINT audit_event_action_check
  CHECK (action IN ('member.invited', 'invitation.resent', 'invitation.revoked', 'invitation.accepted', 'member.role_changed', 'member.removed', 'ownership.transferred', 'organization.created', 'organization.renamed', 'project.created', 'project.updated', 'project.settings_updated', 'environment.hostname_filter_changed', 'key.created', 'key.revoked', 'public_id.rotated', 'export.requested', 'export.downloaded', 'project.deletion_requested', 'project.deletion_cancelled', 'project.deletion_fenced', 'project.deleted', 'organization.deletion_requested', 'organization.deletion_cancelled', 'organization.deletion_fenced', 'organization.deleted', 'organization.data_kept', 'organization.auto_deletion_scheduled', 'property.deletion_requested', 'property.purged', 'subscription.state_changed', 'subscription.plan_changed', 'subscription.cancel_scheduled', 'subscription.resumed', 'usage.credit_granted', 'operator.break_glass_deletion', 'operator.deletion_cancelled', 'operator.owner_assigned', 'operator.ingest.pause', 'operator.ingest.resume')) NOT VALID;
ALTER TABLE public.audit_event VALIDATE CONSTRAINT audit_event_action_check;
DROP TABLE public.api_read_token;
RESET ROLE;
