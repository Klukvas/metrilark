SET LOCAL ROLE cp_owner;
REVOKE EXECUTE ON FUNCTION public.invitation_mail_purge(uuid) FROM cp_deletion_runner;
DROP FUNCTION public.invitation_mail_purge(uuid);
RESET ROLE;
