-- 4-06 S3: revoke every cp_deletion_runner grant and return it to NOLOGIN,
-- the 1-03 state (no grants, EXECUTE only through PUBLIC-revoked stubs).
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

REVOKE EXECUTE ON FUNCTION public."lifecycle_fence"(uuid) FROM "cp_deletion_runner";
REVOKE EXECUTE ON FUNCTION public."lifecycle_advance"(uuid, text) FROM "cp_deletion_runner";
REVOKE EXECUTE ON FUNCTION public."lifecycle_cancel_from_copy"(uuid, bigint, timestamptz) FROM "cp_deletion_runner";
REVOKE ALL ON TABLE public."deletion_registry" FROM "cp_deletion_runner";
REVOKE ALL ON TABLE public."registry_hold" FROM "cp_deletion_runner";
REVOKE ALL ON TABLE public."maintenance_pause" FROM "cp_deletion_runner";
REVOKE ALL ON TABLE public."deletion_job" FROM "cp_deletion_runner";
REVOKE ALL ON TABLE public."registry_copy_outbox" FROM "cp_deletion_runner";
REVOKE ALL ON TABLE public."export" FROM "cp_deletion_runner";
REVOKE ALL ON TABLE public."environment" FROM "cp_deletion_runner";
REVOKE ALL ON TABLE public."organization" FROM "cp_deletion_runner";
REVOKE ALL ON TABLE public."project" FROM "cp_deletion_runner";
REVOKE ALL ON TABLE public."backend_key" FROM "cp_deletion_runner";
REVOKE ALL ON TABLE public."public_identifier" FROM "cp_deletion_runner";
REVOKE ALL ON TABLE public."invitation" FROM "cp_deletion_runner";
REVOKE ALL ON TABLE public."diagnostic_token" FROM "cp_deletion_runner";
REVOKE ALL ON TABLE public."project_settings" FROM "cp_deletion_runner";
REVOKE ALL ON TABLE public."project_domain" FROM "cp_deletion_runner";
REVOKE ALL ON TABLE public."goal" FROM "cp_deletion_runner";
REVOKE ALL ON TABLE public."funnel" FROM "cp_deletion_runner";
REVOKE ALL ON TABLE public."property_key_registry" FROM "cp_deletion_runner";
REVOKE ALL ON TABLE public."event_name_registry" FROM "cp_deletion_runner";
REVOKE ALL ON TABLE public."sdk_version_seen" FROM "cp_deletion_runner";
REVOKE ALL ON TABLE public."ingest_outcome_hourly" FROM "cp_deletion_runner";
REVOKE ALL ON TABLE public."ingest_last" FROM "cp_deletion_runner";
REVOKE ALL ON TABLE public."frozen_day_digest" FROM "cp_deletion_runner";
REVOKE ALL ON TABLE public."data_gaps" FROM "cp_deletion_runner";
REVOKE ALL ON TABLE public."membership" FROM "cp_deletion_runner";
REVOKE ALL ON TABLE public."quota_state" FROM "cp_deletion_runner";
REVOKE ALL ON TABLE public."quota_state_project" FROM "cp_deletion_runner";
REVOKE ALL ON TABLE public."quota_notice" FROM "cp_deletion_runner";
REVOKE ALL ON TABLE public."quota_window_close" FROM "cp_deletion_runner";
REVOKE USAGE ON SCHEMA public FROM "cp_deletion_runner";

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
ALTER ROLE cp_deletion_runner NOLOGIN;
