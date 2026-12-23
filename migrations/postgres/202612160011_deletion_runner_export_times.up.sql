-- 4-06 S19: exports_purge stamps the moments it ends an export at. An early
-- expire sets expires_at = now(), so the keyless-object age of the nightly
-- export job (S20, 48 h alert) counts from the shred, not from the old expiry;
-- a queued/running export it fails gets finished_at = now(), as the key
-- deletion request and the janitor's timeout do. Only these two columns,
-- next to U (state, request, enc_identity, error_code) of S3 (orchestrator
-- decision 2026-12-16).
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

GRANT UPDATE ("expires_at", "finished_at") ON TABLE public."export" TO "cp_deletion_runner";

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
