-- ADR-0013: read-only API tokens of one user in one organization.
-- Expand only: a new table and two more audit actions. The previous binary
-- neither reads the table nor writes the actions.
-- The row belongs to the membership, not to the user or the organization: those
-- rows stay as tombstones, while leaving, account deletion and the purge of an
-- organization all delete the membership, so the cascade removes the tokens
-- whichever binary does it.
-- Locks: SHARE ROW EXCLUSIVE on membership for the foreign key and ACCESS
-- EXCLUSIVE on audit_event for its CHECK, both given up after 5 s of waiting.
SET LOCAL lock_timeout = '5s';
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;
CREATE TABLE public.api_read_token (
  id uuid PRIMARY KEY DEFAULT uuidv7(),
  organization_id uuid NOT NULL,
  user_id uuid NOT NULL,
  name text NOT NULL CHECK (char_length(name) BETWEEN 1 AND 60),
  token_hash bytea NOT NULL UNIQUE CHECK (octet_length(token_hash) = 32),
  display_prefix text NOT NULL CHECK (display_prefix ~ '^mlk_rt_[0-9A-Za-z]{4}$'),
  created_at timestamptz NOT NULL DEFAULT now(),
  expires_at timestamptz NOT NULL,
  last_used_at timestamptz,
  revoked_at timestamptz,
  revoke_reason text CHECK (revoke_reason IN ('user', 'password_changed', 'recovery', 'email_changed', 'operator', 'restore')),
  FOREIGN KEY (organization_id, user_id)
    REFERENCES public.membership (organization_id, user_id) ON DELETE CASCADE,
  CHECK (isfinite(created_at) AND isfinite(expires_at)),
  CHECK (expires_at > created_at AND expires_at - created_at <= interval '365 days'),
  CHECK ((revoked_at IS NULL) = (revoke_reason IS NULL))
);
-- One index serves the list, the cap, the revocation by user and the cascade.
CREATE INDEX api_read_token_member ON public.api_read_token (user_id, organization_id);
ALTER TABLE public.api_read_token OWNER TO cp_owner;
REVOKE ALL ON TABLE public.api_read_token FROM PUBLIC;
ALTER TABLE public.api_read_token ALTER COLUMN name SET STATISTICS 0;
ALTER TABLE public.api_read_token ALTER COLUMN token_hash SET STATISTICS 0;
ALTER TABLE public.api_read_token ALTER COLUMN display_prefix SET STATISTICS 0;
ALTER TABLE public.api_read_token ALTER COLUMN revoke_reason SET STATISTICS 0;
GRANT SELECT (id, organization_id, user_id, name, token_hash, display_prefix, created_at, expires_at, last_used_at, revoked_at, revoke_reason),
  INSERT (organization_id, user_id, name, token_hash, display_prefix, expires_at),
  UPDATE (last_used_at, revoked_at, revoke_reason)
  ON public.api_read_token TO cp_api;
GRANT SELECT (expires_at, revoked_at), DELETE ON public.api_read_token TO cp_janitor;
GRANT SELECT (user_id, revoked_at), UPDATE (revoked_at, revoke_reason) ON public.api_read_token TO cp_operator_cli;
GRANT SELECT (revoked_at), UPDATE (revoked_at, revoke_reason) ON public.api_read_token TO cp_failover;
GRANT SELECT (id, organization_id, user_id, name, display_prefix, created_at, expires_at, last_used_at, revoked_at, revoke_reason)
  ON public.api_read_token TO cp_readonly;
ALTER TABLE public.audit_event DROP CONSTRAINT audit_event_action_check;
ALTER TABLE public.audit_event ADD CONSTRAINT audit_event_action_check
  CHECK (action IN ('member.invited', 'invitation.resent', 'invitation.revoked', 'invitation.accepted', 'member.role_changed', 'member.removed', 'ownership.transferred', 'organization.created', 'organization.renamed', 'project.created', 'project.updated', 'project.settings_updated', 'environment.hostname_filter_changed', 'key.created', 'key.revoked', 'public_id.rotated', 'export.requested', 'export.downloaded', 'project.deletion_requested', 'project.deletion_cancelled', 'project.deletion_fenced', 'project.deleted', 'organization.deletion_requested', 'organization.deletion_cancelled', 'organization.deletion_fenced', 'organization.deleted', 'organization.data_kept', 'organization.auto_deletion_scheduled', 'property.deletion_requested', 'property.purged', 'subscription.state_changed', 'subscription.plan_changed', 'subscription.cancel_scheduled', 'subscription.resumed', 'usage.credit_granted', 'operator.break_glass_deletion', 'operator.deletion_cancelled', 'operator.owner_assigned', 'operator.ingest.pause', 'operator.ingest.resume', 'read_token.created', 'read_token.revoked')) NOT VALID;
ALTER TABLE public.audit_event VALIDATE CONSTRAINT audit_event_action_check;
RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
