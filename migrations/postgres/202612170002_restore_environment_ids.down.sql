-- 4-07 S21b down: cp_restore reads no column of environment again.
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

REVOKE SELECT ("id", "project_id") ON TABLE public."environment" FROM "cp_restore";

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
