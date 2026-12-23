-- R-16: without deletion_registry_seq_floor; the sequence keeps its value.
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

DROP FUNCTION public.deletion_registry_seq_floor(bigint);

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
