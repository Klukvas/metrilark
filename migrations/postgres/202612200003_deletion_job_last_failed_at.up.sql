-- Stage 5, P2 (hand-over of the 4-10 gate). The moment a deletion step last
-- failed, written by the runner in the same UPDATE that counts the attempt and
-- cleared with the count. A job out of attempts is retried once per 24 h from
-- this time; kept only in worker memory, every restart bought one more try.
-- Nullable without a default: PostgreSQL adds such a column in the catalog
-- only, no table rewrite and only a brief ACCESS EXCLUSIVE lock. Old rows read
-- NULL; the runner treats an exhausted job without a time as due now.
-- Grants: the runner writes and reads it; cp_readonly reads every
-- non-sensitive column (model rule). cp_api, cp_operator_cli and cp_failover
-- read deletion_job column by column and do not get it.
ALTER TABLE public.deletion_job ADD COLUMN last_failed_at timestamptz;

GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;
GRANT SELECT ("last_failed_at"), UPDATE ("last_failed_at") ON TABLE public."deletion_job" TO "cp_deletion_runner";
GRANT SELECT ("last_failed_at") ON TABLE public."deletion_job" TO "cp_readonly";
RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
