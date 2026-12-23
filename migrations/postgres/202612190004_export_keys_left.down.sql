SET LOCAL ROLE cp_owner;
REVOKE EXECUTE ON FUNCTION public.export_keys_left(uuid,timestamptz) FROM cp_deletion_runner;
DROP FUNCTION public.export_keys_left(uuid,timestamptz);
RESET ROLE;
