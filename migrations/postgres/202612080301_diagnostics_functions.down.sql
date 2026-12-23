-- 3-06 S1: drop diagnostic / outcome / SDK functions and input types.
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

DROP FUNCTION IF EXISTS public.sdk_seen_report(text, public.sdk_seen_input[]);
DROP FUNCTION IF EXISTS public.ingest_outcome_report(text, public.ingest_outcome_hourly_input[], public.ingest_outcome_last_input[]);
DROP FUNCTION IF EXISTS public.diagnostic_token_outcome(uuid, uuid, text);
DROP FUNCTION IF EXISTS public.diagnostic_token_reserve(uuid, uuid, uuid, text, bytea);
DROP FUNCTION IF EXISTS public.diagnostic_token_lookup(bytea, uuid, uuid, text);
DROP TYPE IF EXISTS public.sdk_seen_input;
DROP TYPE IF EXISTS public.ingest_outcome_last_input;
DROP TYPE IF EXISTS public.ingest_outcome_hourly_input;

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
