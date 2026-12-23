-- 3-03 S2: LOGIN and standing baseline grants for ledger_writer.
-- Ordinary-seal body stays fail-closed until S4; EXECUTE opens here for ACL.
-- ledger_expire / archive / restore_gap EXECUTE wait for their ready bodies.
ALTER ROLE ledger_writer LOGIN;

GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

GRANT USAGE ON SCHEMA public TO ledger_writer;

GRANT SELECT ("dataset_id", "activation_id", "epoch", "txid", "seq", "sealed_until"), UPDATE ("txid", "seq", "sealed_until") ON TABLE public."ledger_cursor" TO "ledger_writer";
GRANT SELECT ("certificate_id", "dataset_id", "activation_id", "epoch", "cursor_txid", "cursor_seq", "journal_cycle_id", "anchor_t_k", "anchor_x_k", "observed_h", "processed_until", "ordinary_until", "proof_version", "input_sha256", "created_at", "journal_exposure_state", "journal_exposure_cycle_id", "journal_exposure_floor_p", "journal_exposure_continuity_id", "journal_exposure_sha256") ON TABLE public."ledger_ordinary_seal" TO "ledger_writer";
GRANT SELECT ("certificate_id", "adjustment_id", "at") ON TABLE public."ledger_ordinary_seal_violation" TO "ledger_writer";
GRANT SELECT ("organization_id", "environment_id", "env_kind", "source_class", "bill_class", "tariff_rules_version", "hour_utc", "units"), INSERT ("organization_id", "environment_id", "env_kind", "source_class", "bill_class", "tariff_rules_version", "hour_utc", "units"), UPDATE ("organization_id", "environment_id", "env_kind", "source_class", "bill_class", "tariff_rules_version", "hour_utc", "units"), DELETE ON TABLE public."usage_open" TO "ledger_writer";
GRANT SELECT ("organization_id", "environment_id", "env_kind", "source_class", "bill_class", "tariff_rules_version", "hour_utc", "units", "sealed_at"), INSERT ("organization_id", "environment_id", "env_kind", "source_class", "bill_class", "tariff_rules_version", "hour_utc", "units", "sealed_at") ON TABLE public."usage_ledger" TO "ledger_writer";
GRANT SELECT ("id", "organization_id", "environment_id", "env_kind", "source_class", "bill_class", "tariff_rules_version", "hour_utc", "window_start", "units", "kind", "reason", "actor", "ref", "created_at"), INSERT ("id", "organization_id", "environment_id", "env_kind", "source_class", "bill_class", "tariff_rules_version", "hour_utc", "window_start", "units", "kind", "reason", "actor", "ref", "created_at") ON TABLE public."usage_adjustment" TO "ledger_writer";
GRANT SELECT ("organization_id", "window_start", "window_end", "plan_id", "included_events", "billable_units", "over_100", "closed_at"), INSERT ("organization_id", "window_start", "window_end", "plan_id", "included_events", "billable_units", "over_100", "closed_at") ON TABLE public."quota_window_close" TO "ledger_writer";
GRANT SELECT ("id", "organization_id", "from_hour", "to_hour", "reason", "epoch_before", "epoch_after", "actor", "created_at") ON TABLE public."ledger_gap" TO "ledger_writer";
GRANT SELECT ("organization_id", "version", "effective_from", "limits_effective_at", "plan_id", "included_events", "stop_point_pct", "trusted_stop_pct", "tolerance", "staging_limit", "created_at") ON TABLE public."plan_version" TO "ledger_writer";
GRANT SELECT ("organization_id", "window_start", "units", "actor", "created_at") ON TABLE public."plan_window_credit" TO "ledger_writer";
GRANT SELECT ("id", "project_id", "kind", "hostname_filter_enabled", "created_at", "ingest_paused_at", "ingest_pause_reason", "paused_by") ON TABLE public."environment" TO "ledger_writer";
GRANT SELECT ("registry_seq", "kind", "organization_id", "project_id", "user_id", "up_to_generation", "key_name", "id", "fenced_at") ON TABLE public."deletion_registry" TO "ledger_writer";
GRANT SELECT ("id", "project_id", "environment_id", "from_ts", "to_ts", "reason", "created_at") ON TABLE public."data_gaps" TO "ledger_writer";

GRANT EXECUTE ON FUNCTION public.ledger_record_ordinary_seal(jsonb) TO ledger_writer;

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
