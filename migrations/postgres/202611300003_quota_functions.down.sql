GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;
DROP FUNCTION public.quota_anomaly_report(uuid,timestamptz,text,numeric);
DROP FUNCTION public.quota_state_upsert(text,public.quota_state_input[],public.quota_state_project_input[]);
DROP FUNCTION public.quota_seed();
DROP TYPE public.quota_state_project_input;
DROP TYPE public.quota_state_input;
RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
