SET LOCAL ROLE cp_owner;
REVOKE EXECUTE ON FUNCTION public.backend_key_metadata_cleared(uuid) FROM cp_deletion_runner;
DROP FUNCTION public.backend_key_metadata_cleared(uuid);
RESET ROLE;
