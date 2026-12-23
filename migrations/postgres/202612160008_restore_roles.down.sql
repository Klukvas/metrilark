-- 4-07 S3: revoke every cp_failover and cp_restore grant and return both to
-- NOLOGIN, the 1-03 state (no grants; their functions keep PUBLIC revoked).
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

REVOKE EXECUTE ON FUNCTION public."ledger_set_epoch"(uuid, uuid, uuid, integer, bigint, bigint, uuid, uuid, integer, bigint, bigint, uuid, bytea) FROM "cp_failover";
REVOKE EXECUTE ON FUNCTION public."deletion_registry_restore"(jsonb, bigint) FROM "cp_failover";
REVOKE EXECUTE ON FUNCTION public."lifecycle_reconcile_apply"(text, uuid, uuid, text, bigint, timestamptz, timestamptz) FROM "cp_failover";
REVOKE EXECUTE ON FUNCTION public."salt_restore_check"(timestamptz) FROM "cp_failover";
REVOKE EXECUTE ON FUNCTION public."export_keys_shred"(boolean) FROM "cp_failover";
REVOKE EXECUTE ON FUNCTION public."account_delete_reapply"(uuid) FROM "cp_failover";
REVOKE EXECUTE ON FUNCTION public."restore_notify"(timestamptz) FROM "cp_failover";
REVOKE ALL ON TABLE public."maintenance_pause" FROM "cp_failover";
REVOKE ALL ON TABLE public."registry_hold" FROM "cp_failover";
REVOKE ALL ON TABLE public."operator_event" FROM "cp_failover";
REVOKE ALL ON TABLE public."deletion_registry" FROM "cp_failover";
REVOKE ALL ON TABLE public."lifecycle_event" FROM "cp_failover";
REVOKE ALL ON TABLE public."organization" FROM "cp_failover";
REVOKE ALL ON TABLE public."project" FROM "cp_failover";
REVOKE ALL ON TABLE public."ledger_cursor" FROM "cp_failover";
REVOKE ALL ON TABLE public."ledger_rebase_operation" FROM "cp_failover";
REVOKE ALL ON TABLE public."user" FROM "cp_failover";
REVOKE ALL ON TABLE public."deletion_job" FROM "cp_failover";
REVOKE ALL ON TABLE public."backend_key" FROM "cp_failover";
REVOKE ALL ON TABLE public."public_identifier" FROM "cp_failover";
REVOKE ALL ON TABLE public."auth_session" FROM "cp_failover";
REVOKE ALL ON TABLE public."one_time_token" FROM "cp_failover";
REVOKE ALL ON TABLE public."invitation" FROM "cp_failover";
REVOKE ALL ON TABLE public."provider_outbox" FROM "cp_failover";
REVOKE ALL ON TABLE public."notification_outbox" FROM "cp_failover";
REVOKE EXECUTE ON FUNCTION public."ledger_restore_gap"(uuid, uuid, text, text, timestamptz, bigint, jsonb) FROM "cp_restore";
REVOKE EXECUTE ON FUNCTION public."ledger_archive_load"(text, bytea, jsonb) FROM "cp_restore";
REVOKE EXECUTE ON FUNCTION public."salt_restore_check"(timestamptz) FROM "cp_restore";
REVOKE ALL ON TABLE public."frozen_day_digest" FROM "cp_restore";
REVOKE ALL ON TABLE public."data_gaps" FROM "cp_restore";
REVOKE ALL ON TABLE public."project" FROM "cp_restore";
REVOKE ALL ON TABLE public."ledger_cursor" FROM "cp_restore";
REVOKE ALL ON TABLE public."usage_ledger" FROM "cp_restore";
REVOKE ALL ON TABLE public."usage_adjustment" FROM "cp_restore";
REVOKE ALL ON TABLE public."ledger_gap" FROM "cp_restore";
REVOKE USAGE ON SCHEMA public FROM "cp_failover";
REVOKE USAGE ON SCHEMA public FROM "cp_restore";

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
ALTER ROLE cp_failover NOLOGIN;
ALTER ROLE cp_restore NOLOGIN;
