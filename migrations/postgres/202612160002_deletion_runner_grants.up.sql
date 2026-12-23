-- 4-06 S3: LOGIN and the grants of cp_deletion_runner, strictly per its row
-- of the data model (owner approval 2026-12-16). The runner reads the
-- registry, holds, entities and jobs; it advances jobs only through
-- lifecycle_fence / lifecycle_advance / lifecycle_cancel_from_copy (stubs until
-- S4/S5); exports_purge nulls export keys without reading them, and
-- control_plane_purge (ADR-0007 p. 12) anonymizes or deletes per-entity rows.
-- public_identifier has no name/created_by: its U covers the existing columns.
-- No worker uses the login before S21.
ALTER ROLE cp_deletion_runner LOGIN;

GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

GRANT USAGE ON SCHEMA public TO "cp_deletion_runner";

GRANT SELECT ("registry_seq", "kind", "organization_id", "project_id", "user_id", "up_to_generation", "key_name", "id", "fenced_at") ON TABLE public."deletion_registry" TO "cp_deletion_runner";
GRANT SELECT ("registry_seq", "kind", "organization_id", "project_id", "user_id", "up_to_generation", "key_name", "held_at", "confirmed_at", "voided_at") ON TABLE public."registry_hold" TO "cp_deletion_runner";
GRANT SELECT ("job", "paused_at", "reason", "actor") ON TABLE public."maintenance_pause" TO "cp_deletion_runner";
GRANT SELECT ("id", "kind", "organization_id", "project_id", "property_keys", "state", "lifecycle_seq", "cancel_pending_at", "requested_at", "requested_by", "purge_after", "fenced_at", "fence_acked_at", "purged_at", "completed_at", "attempts", "last_error", "verification", "subscription_cancel_by_deletion", "notify_user_ids", "target_name"), UPDATE ("fence_acked_at", "attempts", "last_error", "verification") ON TABLE public."deletion_job" TO "cp_deletion_runner";
GRANT SELECT ("id", "registry_seq", "lifecycle_seq", "created_at"), DELETE ON TABLE public."registry_copy_outbox" TO "cp_deletion_runner";
GRANT SELECT ("id", "organization_id", "project_id", "state", "request"), UPDATE ("state", "request", "enc_identity", "error_code"), DELETE ON TABLE public."export" TO "cp_deletion_runner";
GRANT SELECT ("id", "project_id", "kind", "hostname_filter_enabled", "created_at", "ingest_paused_at", "ingest_pause_reason", "paused_by"), UPDATE ("ingest_paused_at", "ingest_pause_reason", "paused_by") ON TABLE public."environment" TO "cp_deletion_runner";
GRANT SELECT ("id", "name", "lifecycle_state", "created_by", "created_at", "trial_started_at", "trial_eligible", "unpaid_since", "data_kept_at", "deletion_requested_at", "fenced_at", "deleted_at", "requested_by", "provider_customer_ref", "verification", "autodelete_warned_at"), UPDATE ("name", "verification") ON TABLE public."organization" TO "cp_deletion_runner";
GRANT SELECT ("id", "organization_id", "name", "timezone", "timezone_next", "timezone_switch_at", "timezone_floor_date", "timezone_floor_day_start", "timezone_effective_at", "lifecycle_state", "generation", "deletion_requested_at", "fenced_at", "deleted_at", "requested_by", "raw_floor_date", "agg_floor_date", "verification", "created_at", "first_analytic_date", "primary_goal_id"), UPDATE ("name", "timezone", "timezone_next", "timezone_switch_at", "timezone_floor_date", "timezone_floor_day_start", "timezone_effective_at", "verification", "first_analytic_date", "primary_goal_id") ON TABLE public."project" TO "cp_deletion_runner";
GRANT SELECT ("id", "environment_id"), UPDATE ("name", "created_by", "suspended_at", "revoked_at", "revoke_reason") ON TABLE public."backend_key" TO "cp_deletion_runner";
GRANT SELECT ("id", "environment_id"), UPDATE ("suspended_at", "revoked_at", "revoke_reason") ON TABLE public."public_identifier" TO "cp_deletion_runner";
GRANT SELECT ("id", "organization_id"), DELETE ON TABLE public."invitation" TO "cp_deletion_runner";
GRANT SELECT ("id", "project_id", "environment_id", "source_class", "expires_at", "used_event_tags", "replaced_at", "last_outcome", "last_attempt_at", "created_by", "created_at"), DELETE ON TABLE public."diagnostic_token" TO "cp_deletion_runner";
GRANT SELECT ("project_id", "config_version", "path_templates", "property_policy", "property_denylist", "property_allowlist", "deleted_property_keys", "blocked_event_names", "updated_at", "updated_by"), DELETE ON TABLE public."project_settings" TO "cp_deletion_runner";
GRANT SELECT ("project_id", "hostname"), DELETE ON TABLE public."project_domain" TO "cp_deletion_runner";
GRANT SELECT ("id", "project_id", "definition", "created_at", "updated_at"), DELETE ON TABLE public."goal" TO "cp_deletion_runner";
GRANT SELECT ("id", "project_id", "definition", "created_at", "updated_at"), DELETE ON TABLE public."funnel" TO "cp_deletion_runner";
GRANT SELECT ("project_id", "key", "status", "value_types", "events_7d", "max_daily_cardinality", "probable_identifier", "high_cardinality", "redacted_values_7d", "first_seen_on", "last_seen_on"), DELETE ON TABLE public."property_key_registry" TO "cp_deletion_runner";
GRANT SELECT ("project_id", "name", "events_7d", "source_class", "first_seen_on", "last_seen_on", "probable_identifier", "over_daily_limit"), DELETE ON TABLE public."event_name_registry" TO "cp_deletion_runner";
GRANT SELECT ("project_id", "environment_id", "source_class", "sdk_name", "major", "minor", "patch", "first_seen_at", "last_seen_at", "hours_seen"), DELETE ON TABLE public."sdk_version_seen" TO "cp_deletion_runner";
GRANT SELECT ("project_id", "environment_id", "source_class", "hour_utc", "outcome", "events"), DELETE ON TABLE public."ingest_outcome_hourly" TO "cp_deletion_runner";
GRANT SELECT ("project_id", "environment_id", "source_class", "last_accepted_at", "last_rejected_at", "last_reject_code"), DELETE ON TABLE public."ingest_last" TO "cp_deletion_runner";
GRANT SELECT ("project_id", "environment_id", "analytic_date", "frozen_at", "metrics_v", "visitors", "visits", "pageviews", "events", "dim_hash"), DELETE ON TABLE public."frozen_day_digest" TO "cp_deletion_runner";
GRANT SELECT ("id", "project_id", "environment_id", "from_ts", "to_ts", "reason", "created_at"), DELETE ON TABLE public."data_gaps" TO "cp_deletion_runner";
GRANT SELECT ("organization_id", "user_id", "role", "joined_at"), DELETE ON TABLE public."membership" TO "cp_deletion_runner";
GRANT SELECT ("organization_id", "window_start", "stop_state", "seeded_epoch", "mirrored_at"), DELETE ON TABLE public."quota_state" TO "cp_deletion_runner";
GRANT SELECT ("organization_id", "window_start", "project_id", "prod_accepted", "prod_billable", "trusted_billable", "bot", "staging", "diagnostic"), DELETE ON TABLE public."quota_state_project" TO "cp_deletion_runner";
GRANT SELECT ("organization_id", "window_start", "threshold", "first_sent_at", "repeat_after"), DELETE ON TABLE public."quota_notice" TO "cp_deletion_runner";
GRANT SELECT ("organization_id", "window_start", "window_end", "plan_id", "included_events", "billable_units", "over_100", "closed_at"), DELETE ON TABLE public."quota_window_close" TO "cp_deletion_runner";

GRANT EXECUTE ON FUNCTION public."lifecycle_fence"(uuid) TO "cp_deletion_runner";
GRANT EXECUTE ON FUNCTION public."lifecycle_advance"(uuid, text) TO "cp_deletion_runner";
GRANT EXECUTE ON FUNCTION public."lifecycle_cancel_from_copy"(uuid, bigint, timestamptz) TO "cp_deletion_runner";

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
