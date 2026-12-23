-- 4-06 S13: the runner reads lifecycle_event no more (the S3 grant set).
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

REVOKE ALL ON TABLE public."lifecycle_event" FROM "cp_deletion_runner";

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
