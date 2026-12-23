-- 4-06 S13: the runner turns registry_copy_outbox rows into lifecycle/ copy
-- objects (data-model §lifecycle_event, ADR-0007 p. 11). A lifecycle_seq row
-- carries only the sequence; the object needs the event's job, target, name
-- and time, which live only in lifecycle_event (user deletions have no job,
-- and a job's lifecycle_seq moves on). Read-only, the six columns cp_api and
-- cp_readonly already read (orchestrator decision 2026-12-16).
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

GRANT SELECT ("lifecycle_seq", "target_kind", "target_id", "deletion_job_id", "event", "at") ON TABLE public."lifecycle_event" TO "cp_deletion_runner";

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
