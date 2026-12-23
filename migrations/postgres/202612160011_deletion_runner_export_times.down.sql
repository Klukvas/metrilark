-- 4-06 S19: the runner updates export.expires_at and finished_at no more (the
-- S3 grant set).
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

REVOKE UPDATE ("expires_at", "finished_at") ON TABLE public."export" FROM "cp_deletion_runner";

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
