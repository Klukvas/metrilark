-- 4-07 S3: LOGIN and the grants of cp_failover and cp_restore, strictly per
-- their rows of the data model (owner approval 2026-12-16, R-1). Both roles
-- belong to the operator's host only: the password lives there and pg_hba
-- admits them only from its address (the stand's rule: deploy/local-staging,
-- K-5; production: 4-09).
--
-- cp_failover (`metrilark failover`, `restore`, `registry reconcile`) changes
-- state through the EXECUTE list; direct writes are the pause, holds,
-- operator events, the revoke/expire columns, the quarantine state and the
-- reconcile letters. provider_outbox is S(- provider_ref) U(state) (decision
-- 2026-12-10). cp_restore (`restore` data steps) writes digests, data gaps and
-- the project floors and calls the ready restore_gap/archive_load bodies.
--
-- Sensitive registry columns stay unread, as the registry has no restore
-- reader: ledger_cursor's ordinary pointers, ledger_rebase_operation's receipt
-- and input digests, usage_adjustment.ref. The seven cp_failover functions
-- but ledger_set_epoch and salt_restore_check of both are still 1-03 stubs
-- (bodies: 4-07 S5/S6). No process opens either login before S10.
ALTER ROLE cp_failover LOGIN;
ALTER ROLE cp_restore LOGIN;

GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

GRANT USAGE ON SCHEMA public TO "cp_failover";
GRANT USAGE ON SCHEMA public TO "cp_restore";

GRANT SELECT ("job", "paused_at", "reason", "actor"), INSERT ("job", "paused_at", "reason", "actor"), UPDATE ("job", "paused_at", "reason", "actor"), DELETE ON TABLE public."maintenance_pause" TO "cp_failover";
GRANT SELECT ("registry_seq", "kind", "organization_id", "project_id", "user_id", "up_to_generation", "key_name", "held_at", "confirmed_at", "voided_at"), INSERT ("registry_seq", "kind", "organization_id", "project_id", "user_id", "up_to_generation", "key_name", "held_at", "confirmed_at", "voided_at"), UPDATE ("registry_seq", "kind", "organization_id", "project_id", "user_id", "up_to_generation", "key_name", "held_at", "confirmed_at", "voided_at") ON TABLE public."registry_hold" TO "cp_failover";
GRANT SELECT ("id", "at", "actor_kind", "actor_user_id", "target_type", "target_id", "details", "action"), INSERT ("id", "at", "actor_kind", "actor_user_id", "target_type", "target_id", "details", "action") ON TABLE public."operator_event" TO "cp_failover";
GRANT SELECT ("registry_seq", "kind", "organization_id", "project_id", "user_id", "up_to_generation", "key_name", "id", "fenced_at") ON TABLE public."deletion_registry" TO "cp_failover";
GRANT SELECT ("lifecycle_seq", "target_kind", "target_id", "deletion_job_id", "event", "at") ON TABLE public."lifecycle_event" TO "cp_failover";
GRANT SELECT ("id", "name", "lifecycle_state", "created_by", "created_at", "trial_started_at", "trial_eligible", "unpaid_since", "data_kept_at", "deletion_requested_at", "fenced_at", "deleted_at", "requested_by", "provider_customer_ref", "verification", "autodelete_warned_at") ON TABLE public."organization" TO "cp_failover";
GRANT SELECT ("id", "organization_id", "name", "timezone", "timezone_next", "timezone_switch_at", "timezone_floor_date", "timezone_floor_day_start", "timezone_effective_at", "lifecycle_state", "generation", "deletion_requested_at", "fenced_at", "deleted_at", "requested_by", "raw_floor_date", "agg_floor_date", "verification", "created_at", "first_analytic_date", "primary_goal_id") ON TABLE public."project" TO "cp_failover";
GRANT SELECT ("dataset_id", "activation_id", "epoch", "txid", "seq", "sealed_until") ON TABLE public."ledger_cursor" TO "cp_failover";
GRANT SELECT ("operation_id", "expected_dataset", "expected_activation", "expected_epoch", "expected_txid", "expected_seq", "target_dataset", "target_activation", "target_epoch", "target_txid", "target_seq", "created_at") ON TABLE public."ledger_rebase_operation" TO "cp_failover";
GRANT SELECT ("id", "state", "deleted_at", "authz_version", "email_change_seq", "failed_streak", "trial_used_at", "created_at") ON TABLE public."user" TO "cp_failover";
GRANT SELECT ("id", "kind", "organization_id", "project_id", "property_keys", "state", "lifecycle_seq", "cancel_pending_at", "requested_at", "requested_by", "purge_after", "fenced_at", "fence_acked_at", "purged_at", "completed_at", "attempts", "last_error", "verification", "subscription_cancel_by_deletion", "notify_user_ids", "target_name"), UPDATE ("purge_after") ON TABLE public."deletion_job" TO "cp_failover";
GRANT SELECT ("id", "environment_id", "suspended_at", "revoked_at"), UPDATE ("suspended_at", "revoked_at", "revoke_reason") ON TABLE public."backend_key" TO "cp_failover";
GRANT SELECT ("id", "environment_id", "suspended_at", "revoked_at"), UPDATE ("suspended_at", "revoked_at", "revoke_reason") ON TABLE public."public_identifier" TO "cp_failover";
GRANT SELECT ("public_id", "user_id", "created_at", "last_seen_at", "idle_expires_at", "absolute_expires_at", "auth_at", "reauth_at", "amr", "aal", "device_label", "revoked_at", "revoke_reason"), UPDATE ("revoked_at", "revoke_reason") ON TABLE public."auth_session" TO "cp_failover";
GRANT SELECT ("id", "kind", "user_id", "expires_at", "consumed_at"), UPDATE ("expires_at", "new_email", "new_email_canonical") ON TABLE public."one_time_token" TO "cp_failover";
GRANT SELECT ("id", "state", "closed_at"), UPDATE ("email", "email_canonical") ON TABLE public."invitation" TO "cp_failover";
GRANT SELECT ("id", "organization_id", "deletion_job_id", "kind", "provider", "state", "attempts", "next_attempt_at", "last_error_code", "created_at", "done_at"), UPDATE ("state") ON TABLE public."provider_outbox" TO "cp_failover";
GRANT SELECT ("id", "kind", "user_id", "invitation_id", "registration_request_id", "organization_id", "project_id", "deletion_job_id", "email_change_seq", "recipient_limit_hmac", "state", "attempts", "created_at", "sent_at", "terminal_at", "smtp_code"), INSERT ("id", "kind", "user_id", "invitation_id", "registration_request_id", "organization_id", "project_id", "deletion_job_id", "email_change_seq", "recipient", "recipient_limit_hmac", "state", "attempts", "created_at", "sent_at", "smtp_code"), UPDATE ("recipient", "state") ON TABLE public."notification_outbox" TO "cp_failover";

GRANT EXECUTE ON FUNCTION public."ledger_set_epoch"(uuid, uuid, uuid, integer, bigint, bigint, uuid, uuid, integer, bigint, bigint, uuid, bytea) TO "cp_failover";
GRANT EXECUTE ON FUNCTION public."deletion_registry_restore"(jsonb, bigint) TO "cp_failover";
GRANT EXECUTE ON FUNCTION public."lifecycle_reconcile_apply"(text, uuid, uuid, text, bigint, timestamptz, timestamptz) TO "cp_failover";
GRANT EXECUTE ON FUNCTION public."salt_restore_check"(timestamptz) TO "cp_failover";
GRANT EXECUTE ON FUNCTION public."export_keys_shred"(boolean) TO "cp_failover";
GRANT EXECUTE ON FUNCTION public."account_delete_reapply"(uuid) TO "cp_failover";
GRANT EXECUTE ON FUNCTION public."restore_notify"(timestamptz) TO "cp_failover";

GRANT SELECT ("project_id", "environment_id", "analytic_date", "frozen_at", "metrics_v", "visitors", "visits", "pageviews", "events", "dim_hash"), INSERT ("project_id", "environment_id", "analytic_date", "frozen_at", "metrics_v", "visitors", "visits", "pageviews", "events", "dim_hash"), UPDATE ("project_id", "environment_id", "analytic_date", "frozen_at", "metrics_v", "visitors", "visits", "pageviews", "events", "dim_hash") ON TABLE public."frozen_day_digest" TO "cp_restore";
GRANT SELECT ("id", "project_id", "environment_id", "from_ts", "to_ts", "reason", "created_at"), INSERT ("id", "project_id", "environment_id", "from_ts", "to_ts", "reason", "created_at") ON TABLE public."data_gaps" TO "cp_restore";
GRANT SELECT ("id", "raw_floor_date", "agg_floor_date"), UPDATE ("raw_floor_date", "agg_floor_date") ON TABLE public."project" TO "cp_restore";
GRANT SELECT ("dataset_id", "activation_id", "epoch", "txid", "seq", "sealed_until") ON TABLE public."ledger_cursor" TO "cp_restore";
GRANT SELECT ("organization_id", "environment_id", "env_kind", "source_class", "bill_class", "tariff_rules_version", "hour_utc", "units", "sealed_at") ON TABLE public."usage_ledger" TO "cp_restore";
GRANT SELECT ("id", "organization_id", "environment_id", "env_kind", "source_class", "bill_class", "tariff_rules_version", "hour_utc", "window_start", "units", "kind", "reason", "actor", "created_at") ON TABLE public."usage_adjustment" TO "cp_restore";
GRANT SELECT ("id", "organization_id", "from_hour", "to_hour", "reason", "epoch_before", "epoch_after", "actor", "created_at") ON TABLE public."ledger_gap" TO "cp_restore";

GRANT EXECUTE ON FUNCTION public."ledger_restore_gap"(uuid, uuid, text, text, timestamptz, bigint, jsonb) TO "cp_restore";
GRANT EXECUTE ON FUNCTION public."ledger_archive_load"(text, bytea, jsonb) TO "cp_restore";
GRANT EXECUTE ON FUNCTION public."salt_restore_check"(timestamptz) TO "cp_restore";

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
