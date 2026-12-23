-- 4-07 S7b down: cp_restore reads neither table again.
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

REVOKE SELECT ("registry_seq") ON TABLE public."deletion_registry" FROM "cp_restore";
REVOKE SELECT ("lifecycle_seq") ON TABLE public."lifecycle_event" FROM "cp_restore";

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
