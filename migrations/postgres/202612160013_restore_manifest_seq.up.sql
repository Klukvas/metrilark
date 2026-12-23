-- 4-07 S7b (orchestrator decision 2026-12-16, decisions.md): the backup
-- manifest (ADR-0008 п. 10) records the newest registry_seq and
-- lifecycle_seq, read by `metrilark backup manifest done` as cp_restore.
-- Sequence numbers only, no personal data; every other column of both
-- tables stays refused to cp_restore.
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

GRANT SELECT ("registry_seq") ON TABLE public."deletion_registry" TO "cp_restore";
GRANT SELECT ("lifecycle_seq") ON TABLE public."lifecycle_event" TO "cp_restore";

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
