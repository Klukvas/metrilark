-- 3-06 S1: drop diagnostic / outcome / SDK tables.
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

DROP TABLE IF EXISTS public.sdk_version_seen;
DROP TABLE IF EXISTS public.sdk_seen_flush;
DROP TABLE IF EXISTS public.sdk_release;
DROP TABLE IF EXISTS public.ingest_outcome_flush;
DROP TABLE IF EXISTS public.ingest_last;
DROP TABLE IF EXISTS public.ingest_outcome_hourly;
DROP TABLE IF EXISTS public.diagnostic_token;

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
