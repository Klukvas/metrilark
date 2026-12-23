SET LOCAL ROLE cp_owner;
DROP INDEX public.notification_invitation_organization;
DROP INDEX public.notification_invitation;
DROP INDEX public.one_time_token_invitation;
DROP INDEX public.invitation_organization;
DROP INDEX public.audit_event_invitation_sender;
DROP INDEX public.organization_created_by;
RESET ROLE;
