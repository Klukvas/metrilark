-- Ticket 1-05 owns only these indexes; applied 1-03 and 1-04 migrations remain immutable.
-- Each one serves a query that runs under a lock of a tenancy write.
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;
-- «3 organizations a day per user» (ADR-0003 п. 8), checked under the creator's row lock.
CREATE INDEX organization_created_by ON public.organization (created_by, created_at);
-- Sender budget of invitation letters: one sender across every organization.
CREATE INDEX audit_event_invitation_sender ON public.audit_event (actor_user_id, at) WHERE action IN ('member.invited','invitation.resent');
-- Invitations of one organization, newest first.
CREATE INDEX invitation_organization ON public.invitation (organization_id, created_at);
-- Tokens and letters of one invitation: consumed or cancelled when it closes.
CREATE INDEX one_time_token_invitation ON public.one_time_token (invitation_id) WHERE invitation_id IS NOT NULL;
CREATE INDEX notification_invitation ON public.notification_outbox (invitation_id, created_at) WHERE invitation_id IS NOT NULL;
-- Daily invitation-letter budget of one organization.
CREATE INDEX notification_invitation_organization ON public.notification_outbox (organization_id, created_at) WHERE kind = 'invitation';
RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
