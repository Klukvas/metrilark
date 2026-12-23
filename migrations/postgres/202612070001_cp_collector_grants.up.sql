-- 3-01: LOGIN and CP retention grants for cp_collector.
-- property_key_registry / event_name_registry grants stay with 3-02.
ALTER ROLE cp_collector LOGIN;

GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

GRANT USAGE ON SCHEMA public TO cp_collector;

GRANT SELECT ("project_id", "environment_id", "analytic_date", "frozen_at", "metrics_v", "visitors", "visits", "pageviews", "events", "dim_hash"), INSERT ("project_id", "environment_id", "analytic_date", "frozen_at", "metrics_v", "visitors", "visits", "pageviews", "events", "dim_hash"), UPDATE ("project_id", "environment_id", "analytic_date", "frozen_at", "metrics_v", "visitors", "visits", "pageviews", "events", "dim_hash"), DELETE ON TABLE public."frozen_day_digest" TO "cp_collector";
GRANT SELECT ("id", "project_id", "environment_id", "from_ts", "to_ts", "reason", "created_at"), DELETE ON TABLE public."data_gaps" TO "cp_collector";
GRANT SELECT ("id", "name", "lifecycle_state", "created_by", "created_at", "trial_started_at", "trial_eligible", "unpaid_since", "data_kept_at", "deletion_requested_at", "fenced_at", "deleted_at", "requested_by", "provider_customer_ref", "verification") ON TABLE public."organization" TO "cp_collector";
GRANT SELECT ("organization_id", "billing_state", "ingest_allowed_from", "ingest_stops_at", "trial_available", "past_due_since", "current_period_end", "cancel_at_period_end", "canceled_at", "unpaid_since") ON TABLE public."organization_billing_state" TO "cp_collector";
GRANT SELECT ("registry_seq", "kind", "organization_id", "project_id", "user_id", "up_to_generation", "key_name", "id", "fenced_at") ON TABLE public."deletion_registry" TO "cp_collector";
GRANT SELECT ("registry_seq", "kind", "organization_id", "project_id", "user_id", "up_to_generation", "key_name", "held_at", "confirmed_at", "voided_at") ON TABLE public."registry_hold" TO "cp_collector";
GRANT SELECT ("actor", "job", "paused_at", "reason") ON TABLE public."maintenance_pause" TO "cp_collector";
GRANT SELECT ("agg_floor_date", "created_at", "deleted_at", "deletion_requested_at", "fenced_at", "first_analytic_date", "generation", "id", "lifecycle_state", "name", "organization_id", "raw_floor_date", "requested_by", "timezone", "timezone_effective_at", "timezone_floor_date", "timezone_floor_day_start", "timezone_next", "timezone_switch_at", "verification"), UPDATE ("raw_floor_date", "agg_floor_date") ON TABLE public."project" TO "cp_collector";

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
