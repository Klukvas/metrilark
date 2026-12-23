-- S1 initial deny: only trusted DDL owners are usable via local migration authority.
-- No dataset is invented here. S2 trusted init must prove a new empty dataset
-- before inserting e1 metadata/cursors; R(1) is already enforced on the identity.
DO $preflight$
BEGIN
  IF EXISTS (SELECT FROM pg_namespace WHERE nspname = 'journal') OR
     EXISTS (SELECT FROM pg_roles WHERE rolname = ANY (ARRAY['journal_owner','journal_maint','ingest_writer','worker_reader','ledger_journal','budget_sampler','journal_guard','monitor','replicator','failover','journal_operator'])) THEN
    RAISE EXCEPTION 'journal baseline namespace or role conflict';
  END IF;
  IF EXISTS (SELECT FROM pg_namespace WHERE nspname = 'public' AND nspowner NOT IN
      (SELECT oid FROM pg_roles WHERE rolname IN (current_user, 'pg_database_owner'))) THEN
    RAISE EXCEPTION 'journal public schema owner conflict';
  END IF;
END
$preflight$;
CREATE ROLE journal_owner NOLOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOINHERIT NOREPLICATION NOBYPASSRLS;
CREATE ROLE journal_maint NOLOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOINHERIT NOREPLICATION NOBYPASSRLS;
CREATE ROLE ingest_writer NOLOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOINHERIT NOREPLICATION NOBYPASSRLS;
CREATE ROLE worker_reader NOLOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOINHERIT NOREPLICATION NOBYPASSRLS;
CREATE ROLE ledger_journal NOLOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOINHERIT NOREPLICATION NOBYPASSRLS;
CREATE ROLE budget_sampler NOLOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOINHERIT NOREPLICATION NOBYPASSRLS;
CREATE ROLE journal_guard NOLOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOINHERIT NOREPLICATION NOBYPASSRLS;
CREATE ROLE monitor NOLOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOINHERIT NOREPLICATION NOBYPASSRLS;
CREATE ROLE replicator NOLOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOINHERIT REPLICATION NOBYPASSRLS;
CREATE ROLE failover NOLOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOINHERIT NOREPLICATION NOBYPASSRLS;
CREATE ROLE journal_operator NOLOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOINHERIT NOREPLICATION NOBYPASSRLS;
DO $database_acl$
DECLARE saved jsonb;
BEGIN
  SELECT jsonb_build_object('marker','metrilark-journal-s1-v1','database_oid',d.oid,
    'public_schema_oid',n.oid,
    'public_database_privileges',COALESCE((SELECT jsonb_agg(a.privilege_type) FROM aclexplode(COALESCE(d.datacl,acldefault('d',d.datdba))) a WHERE a.grantee=0),'[]'::jsonb),
    'public_schema_privileges',COALESCE((SELECT jsonb_agg(a.privilege_type) FROM aclexplode(COALESCE(n.nspacl,acldefault('n',n.nspowner))) a WHERE a.grantee=0),'[]'::jsonb),
    'idle_timeout',(SELECT split_part(v,'=',2) FROM pg_db_role_setting ds CROSS JOIN LATERAL unnest(ds.setconfig) v
      WHERE ds.setdatabase=d.oid AND ds.setrole=0 AND v LIKE 'idle_in_transaction_session_timeout=%'))
  INTO saved FROM pg_database d CROSS JOIN pg_namespace n WHERE d.datname=current_database() AND n.nspname='public';
  EXECUTE format('COMMENT ON ROLE journal_owner IS %L',saved::text);
  EXECUTE format('REVOKE ALL ON DATABASE %I FROM PUBLIC', current_database());
  EXECUTE format('ALTER DATABASE %I SET idle_in_transaction_session_timeout = %L', current_database(), '10s');
END
$database_acl$;
REVOKE ALL ON SCHEMA public FROM PUBLIC;
CREATE SCHEMA journal AUTHORIZATION journal_owner;
DO $schema_marker$
DECLARE saved jsonb;
BEGIN
  SELECT shobj_description(oid,'pg_authid')::jsonb INTO saved FROM pg_roles WHERE rolname='journal_owner';
  EXECUTE format('COMMENT ON ROLE journal_owner IS %L', (saved || jsonb_build_object('journal_schema_oid','journal'::regnamespace::oid))::text);
END
$schema_marker$;
REVOKE ALL ON SCHEMA journal FROM PUBLIC;
ALTER ROLE journal_owner SET search_path = pg_catalog, journal, pg_temp;
ALTER ROLE journal_owner SET log_parameter_max_length = '0';
ALTER ROLE journal_owner SET log_parameter_max_length_on_error = '0';
ALTER ROLE journal_owner SET log_error_verbosity = 'terse';
ALTER ROLE journal_owner SET log_statement = 'none';
ALTER ROLE journal_owner SET log_min_duration_statement = '-1';
ALTER ROLE journal_owner SET statement_timeout = '10s';
ALTER ROLE journal_owner SET transaction_timeout = '30s';
ALTER ROLE journal_owner SET lock_timeout = '1s';
ALTER ROLE journal_owner SET idle_in_transaction_session_timeout = '5s';
ALTER ROLE journal_owner SET synchronous_commit = 'local';
-- Only actual DDL creators own default ACL rows. Future roles lack CREATE and
-- must remain without ownership, including ownership of pg_default_acl rows.
ALTER DEFAULT PRIVILEGES FOR ROLE journal_owner REVOKE EXECUTE ON FUNCTIONS FROM PUBLIC;
ALTER ROLE journal_maint SET search_path = pg_catalog, journal, pg_temp;
ALTER ROLE journal_maint SET log_parameter_max_length = '0';
ALTER ROLE journal_maint SET log_parameter_max_length_on_error = '0';
ALTER ROLE journal_maint SET log_error_verbosity = 'terse';
ALTER ROLE journal_maint SET log_statement = 'none';
ALTER ROLE journal_maint SET log_min_duration_statement = '-1';
ALTER ROLE journal_maint SET statement_timeout = '5s';
ALTER ROLE journal_maint SET transaction_timeout = '5s';
ALTER ROLE journal_maint SET lock_timeout = '1s';
ALTER ROLE journal_maint SET idle_in_transaction_session_timeout = '5s';
ALTER ROLE journal_maint SET synchronous_commit = 'local';
ALTER DEFAULT PRIVILEGES FOR ROLE journal_maint REVOKE EXECUTE ON FUNCTIONS FROM PUBLIC;
ALTER ROLE ingest_writer SET search_path = pg_catalog, journal, pg_temp;
ALTER ROLE ingest_writer SET log_parameter_max_length = '0';
ALTER ROLE ingest_writer SET log_parameter_max_length_on_error = '0';
ALTER ROLE ingest_writer SET log_error_verbosity = 'terse';
ALTER ROLE ingest_writer SET log_statement = 'none';
ALTER ROLE ingest_writer SET log_min_duration_statement = '-1';
ALTER ROLE ingest_writer SET statement_timeout = '0';
ALTER ROLE ingest_writer SET transaction_timeout = '8s';
ALTER ROLE ingest_writer SET lock_timeout = '2s';
ALTER ROLE ingest_writer SET idle_in_transaction_session_timeout = '5s';
ALTER ROLE ingest_writer SET synchronous_commit = 'on';
ALTER ROLE worker_reader SET search_path = pg_catalog, journal, pg_temp;
ALTER ROLE worker_reader SET log_parameter_max_length = '0';
ALTER ROLE worker_reader SET log_parameter_max_length_on_error = '0';
ALTER ROLE worker_reader SET log_error_verbosity = 'terse';
ALTER ROLE worker_reader SET log_statement = 'none';
ALTER ROLE worker_reader SET log_min_duration_statement = '-1';
ALTER ROLE worker_reader SET statement_timeout = '30s';
ALTER ROLE worker_reader SET transaction_timeout = '60s';
ALTER ROLE worker_reader SET lock_timeout = '5s';
ALTER ROLE worker_reader SET idle_in_transaction_session_timeout = '30s';
ALTER ROLE worker_reader SET synchronous_commit = 'local';
ALTER ROLE ledger_journal SET search_path = pg_catalog, journal, pg_temp;
ALTER ROLE ledger_journal SET log_parameter_max_length = '0';
ALTER ROLE ledger_journal SET log_parameter_max_length_on_error = '0';
ALTER ROLE ledger_journal SET log_error_verbosity = 'terse';
ALTER ROLE ledger_journal SET log_statement = 'none';
ALTER ROLE ledger_journal SET log_min_duration_statement = '-1';
ALTER ROLE ledger_journal SET statement_timeout = '5s';
ALTER ROLE ledger_journal SET transaction_timeout = '5s';
ALTER ROLE ledger_journal SET lock_timeout = '1s';
ALTER ROLE ledger_journal SET idle_in_transaction_session_timeout = '5s';
ALTER ROLE ledger_journal SET synchronous_commit = 'local';
ALTER ROLE budget_sampler SET search_path = pg_catalog, journal, pg_temp;
ALTER ROLE budget_sampler SET log_parameter_max_length = '0';
ALTER ROLE budget_sampler SET log_parameter_max_length_on_error = '0';
ALTER ROLE budget_sampler SET log_error_verbosity = 'terse';
ALTER ROLE budget_sampler SET log_statement = 'none';
ALTER ROLE budget_sampler SET log_min_duration_statement = '-1';
ALTER ROLE budget_sampler SET statement_timeout = '10s';
ALTER ROLE budget_sampler SET transaction_timeout = '30s';
ALTER ROLE budget_sampler SET lock_timeout = '1s';
ALTER ROLE budget_sampler SET idle_in_transaction_session_timeout = '5s';
ALTER ROLE budget_sampler SET synchronous_commit = 'local';
ALTER ROLE journal_guard SET search_path = pg_catalog, journal, pg_temp;
ALTER ROLE journal_guard SET log_parameter_max_length = '0';
ALTER ROLE journal_guard SET log_parameter_max_length_on_error = '0';
ALTER ROLE journal_guard SET log_error_verbosity = 'terse';
ALTER ROLE journal_guard SET log_statement = 'none';
ALTER ROLE journal_guard SET log_min_duration_statement = '-1';
ALTER ROLE journal_guard SET statement_timeout = '10s';
ALTER ROLE journal_guard SET transaction_timeout = '30s';
ALTER ROLE journal_guard SET lock_timeout = '1s';
ALTER ROLE journal_guard SET idle_in_transaction_session_timeout = '5s';
ALTER ROLE journal_guard SET synchronous_commit = 'local';
ALTER ROLE monitor SET search_path = pg_catalog, journal, pg_temp;
ALTER ROLE monitor SET log_parameter_max_length = '0';
ALTER ROLE monitor SET log_parameter_max_length_on_error = '0';
ALTER ROLE monitor SET log_error_verbosity = 'terse';
ALTER ROLE monitor SET log_statement = 'none';
ALTER ROLE monitor SET log_min_duration_statement = '-1';
ALTER ROLE monitor SET statement_timeout = '10s';
ALTER ROLE monitor SET transaction_timeout = '30s';
ALTER ROLE monitor SET lock_timeout = '1s';
ALTER ROLE monitor SET idle_in_transaction_session_timeout = '5s';
ALTER ROLE monitor SET synchronous_commit = 'local';
ALTER ROLE replicator SET search_path = pg_catalog, journal, pg_temp;
ALTER ROLE replicator SET log_parameter_max_length = '0';
ALTER ROLE replicator SET log_parameter_max_length_on_error = '0';
ALTER ROLE replicator SET log_error_verbosity = 'terse';
ALTER ROLE replicator SET log_statement = 'none';
ALTER ROLE replicator SET log_min_duration_statement = '-1';
ALTER ROLE replicator SET statement_timeout = '10s';
ALTER ROLE replicator SET transaction_timeout = '30s';
ALTER ROLE replicator SET lock_timeout = '1s';
ALTER ROLE replicator SET idle_in_transaction_session_timeout = '5s';
ALTER ROLE replicator SET synchronous_commit = 'local';
ALTER ROLE failover SET search_path = pg_catalog, journal, pg_temp;
ALTER ROLE failover SET log_parameter_max_length = '0';
ALTER ROLE failover SET log_parameter_max_length_on_error = '0';
ALTER ROLE failover SET log_error_verbosity = 'terse';
ALTER ROLE failover SET log_statement = 'none';
ALTER ROLE failover SET log_min_duration_statement = '-1';
ALTER ROLE failover SET statement_timeout = '5s';
ALTER ROLE failover SET transaction_timeout = '15s';
ALTER ROLE failover SET lock_timeout = '1s';
ALTER ROLE failover SET idle_in_transaction_session_timeout = '5s';
ALTER ROLE failover SET synchronous_commit = 'local';
ALTER ROLE journal_operator SET search_path = pg_catalog, journal, pg_temp;
ALTER ROLE journal_operator SET log_parameter_max_length = '0';
ALTER ROLE journal_operator SET log_parameter_max_length_on_error = '0';
ALTER ROLE journal_operator SET log_error_verbosity = 'terse';
ALTER ROLE journal_operator SET log_statement = 'none';
ALTER ROLE journal_operator SET log_min_duration_statement = '-1';
ALTER ROLE journal_operator SET statement_timeout = '60s';
ALTER ROLE journal_operator SET transaction_timeout = '5min';
ALTER ROLE journal_operator SET lock_timeout = '1s';
ALTER ROLE journal_operator SET idle_in_transaction_session_timeout = '30s';
ALTER ROLE journal_operator SET synchronous_commit = 'local';
ALTER ROLE ingest_writer SET plan_cache_mode = force_custom_plan;
ALTER ROLE ingest_writer SET TimeZone = 'UTC';
ALTER ROLE ingest_writer SET jit = off;
ALTER ROLE journal_operator SET default_transaction_read_only = on;
-- No role memberships: pg_monitor/replication/runtime activation belongs to later S.
-- Create as fresh owners, avoiding migration-identity default ACL leakage.
GRANT USAGE, CREATE ON SCHEMA journal TO journal_maint;
SET LOCAL ROLE journal_maint;
CREATE TABLE journal.event (
  txid xid8 NOT NULL DEFAULT pg_current_xact_id(),
  seq bigint GENERATED ALWAYS AS IDENTITY (SEQUENCE NAME journal.event_seq MINVALUE 1 MAXVALUE 1099511627776 START WITH 1 INCREMENT BY 1 CACHE 1 NO CYCLE),
  accepted_at timestamptz NOT NULL,
  organization_id uuid NOT NULL,
  project_id uuid NOT NULL,
  environment_id uuid NOT NULL,
  env_kind smallint NOT NULL CONSTRAINT event_env_kind_check CHECK (env_kind IN (1,2)),
  source_class smallint NOT NULL CONSTRAINT event_source_class_check CHECK (source_class IN (1,2)),
  bill_class smallint NOT NULL CONSTRAINT event_bill_class_check CHECK (bill_class IN (1,2,3)),
  event_id text COLLATE "C" NOT NULL CONSTRAINT event_event_id_check CHECK (length(event_id) BETWEEN 16 AND 64),
  generation bigint NOT NULL CONSTRAINT event_generation_check CHECK (generation >= 0),
  analytic_date date NOT NULL,
  tariff_rules_version integer NOT NULL,
  schema_version smallint NOT NULL,
  cleaner_version smallint NOT NULL,
  payload_format smallint NOT NULL CONSTRAINT event_payload_format_check CHECK (payload_format = 1),
  batch_index smallint NOT NULL CONSTRAINT event_batch_index_check CHECK (batch_index >= 0),
  record_bytes integer NOT NULL CONSTRAINT event_record_bytes_check CHECK (record_bytes >= 120),
  late boolean NOT NULL,
  clock_skew boolean NOT NULL,
  has_business_key boolean NOT NULL,
  payload bytea NOT NULL,
  CONSTRAINT event_record_bytes_payload_check CHECK (record_bytes = octet_length(payload) + 120)
) PARTITION BY RANGE (accepted_at);
CREATE INDEX event_offset ON journal.event (txid, seq);
CREATE TABLE journal.dedup_event_key (
  environment_id uuid NOT NULL,
  source_class smallint NOT NULL CONSTRAINT dedup_event_key_source_class_check CHECK (source_class IN (1,2)),
  event_id text COLLATE "C" NOT NULL CONSTRAINT dedup_event_key_event_id_check CHECK (length(event_id) BETWEEN 16 AND 64),
  accepted_at timestamptz NOT NULL,
  organization_id uuid NOT NULL,
  fp_tag bytea NOT NULL CONSTRAINT dedup_event_key_fp_tag_check CHECK (octet_length(fp_tag) = 16),
  kid smallint NOT NULL,
  fp_v smallint NOT NULL,
  cleaner_version smallint NOT NULL
) PARTITION BY RANGE (accepted_at);
CREATE INDEX dedup_event_lookup ON journal.dedup_event_key (environment_id, source_class, event_id);
CREATE TABLE journal.dedup_business_key (
  environment_id uuid NOT NULL,
  name text NOT NULL,
  bk_tag bytea NOT NULL CONSTRAINT dedup_business_key_bk_tag_check CHECK (octet_length(bk_tag) = 16),
  kid smallint NOT NULL,
  accepted_at timestamptz NOT NULL,
  organization_id uuid NOT NULL,
  original_event_id text NOT NULL
) PARTITION BY RANGE (accepted_at);
CREATE INDEX dedup_business_lookup ON journal.dedup_business_key (environment_id, name, bk_tag);
ALTER TABLE journal.event ALTER COLUMN payload SET STATISTICS 0;
ALTER TABLE journal.event ALTER COLUMN event_id SET STATISTICS 0;
ALTER TABLE journal.dedup_event_key ALTER COLUMN event_id SET STATISTICS 0;
ALTER TABLE journal.dedup_event_key ALTER COLUMN fp_tag SET STATISTICS 0;
ALTER TABLE journal.dedup_business_key ALTER COLUMN name SET STATISTICS 0;
ALTER TABLE journal.dedup_business_key ALTER COLUMN bk_tag SET STATISTICS 0;
ALTER TABLE journal.dedup_business_key ALTER COLUMN original_event_id SET STATISTICS 0;
RESET ROLE;
REVOKE CREATE ON SCHEMA journal FROM journal_maint;
SET LOCAL ROLE journal_owner;
CREATE TABLE journal.journal_meta (
  singleton boolean PRIMARY KEY DEFAULT true CONSTRAINT journal_meta_singleton_check CHECK (singleton),
  dataset_id uuid NOT NULL,
  generation integer NOT NULL CONSTRAINT journal_meta_generation_check CHECK (generation BETWEEN 1 AND 8388607),
  epoch integer NOT NULL CONSTRAINT journal_meta_epoch_check CHECK (epoch = generation),
  activation_id uuid NOT NULL,
  phase text NOT NULL CONSTRAINT journal_meta_phase_check CHECK (phase IN ('pending','active')),
  active_slot text NOT NULL CONSTRAINT journal_meta_active_slot_check CHECK (active_slot IN ('slot_a','slot_b')),
  incarnation uuid NOT NULL,
  designated_target text CONSTRAINT journal_meta_designated_target_check CHECK (designated_target IN ('slot_a','slot_b') AND designated_target <> active_slot),
  target_incarnation uuid,
  assignment_id uuid,
  operation_id uuid,
  maint_paused_at timestamptz,
  maint_pause_reason text,
  CONSTRAINT journal_meta_target_assignment_check CHECK ((designated_target IS NULL AND target_incarnation IS NULL AND assignment_id IS NULL) OR
    (designated_target IS NOT NULL AND target_incarnation IS NOT NULL AND assignment_id IS NOT NULL)),
  CONSTRAINT journal_meta_operation_check CHECK (operation_id IS NOT NULL OR (generation = 1 AND phase = 'active')),
  CONSTRAINT journal_meta_maintenance_pause_check CHECK ((maint_paused_at IS NULL) = (maint_pause_reason IS NULL))
);
CREATE TABLE journal.generation_lineage (
  dataset_id uuid NOT NULL,
  parent_activation_id uuid NOT NULL,
  child_activation_id uuid PRIMARY KEY,
  assignment_id uuid NOT NULL UNIQUE,
  operation_id uuid NOT NULL UNIQUE,
  target_slot text NOT NULL CONSTRAINT generation_lineage_target_slot_check CHECK (target_slot IN ('slot_a','slot_b')),
  target_incarnation uuid NOT NULL,
  coverage_kind text NOT NULL CONSTRAINT generation_lineage_coverage_kind_check CHECK (coverage_kind = 'monotone_highwater_suffix'),
  certificate_kind text NOT NULL CONSTRAINT generation_lineage_certificate_kind_check CHECK (certificate_kind IN ('bootstrap','monotone_processed')),
  closed_h xid8,
  parent_generation integer NOT NULL CONSTRAINT generation_lineage_parent_generation_check CHECK (parent_generation BETWEEN 1 AND 8388606),
  child_generation integer NOT NULL CONSTRAINT generation_lineage_child_generation_check CHECK (child_generation = parent_generation + 1 AND child_generation <= 8388607),
  system_identifier numeric(20,0) NOT NULL CONSTRAINT generation_lineage_system_identifier_check CHECK (system_identifier BETWEEN 1 AND 18446744073709551615),
  parent_timeline bigint NOT NULL CONSTRAINT generation_lineage_parent_timeline_check CHECK (parent_timeline BETWEEN 1 AND 4294967295),
  child_timeline bigint NOT NULL CONSTRAINT generation_lineage_child_timeline_check CHECK (child_timeline BETWEEN 1 AND 4294967295),
  fork_lsn pg_lsn NOT NULL,
  surviving_bottom boolean NOT NULL,
  surviving_txid xid8,
  surviving_seq bigint,
  receipt_id uuid NOT NULL,
  coverage_id uuid NOT NULL,
  coverage_bytes bigint NOT NULL CONSTRAINT generation_lineage_coverage_bytes_check CHECK (coverage_bytes BETWEEN 0 AND 268435456),
  coverage_rows bigint NOT NULL CONSTRAINT generation_lineage_coverage_rows_check CHECK (coverage_rows >= 0),
  receipt_sha256 bytea NOT NULL CONSTRAINT generation_lineage_receipt_sha256_check CHECK (octet_length(receipt_sha256) = 32),
  coverage_sha256 bytea NOT NULL CONSTRAINT generation_lineage_coverage_sha256_check CHECK (octet_length(coverage_sha256) = 32),
  UNIQUE (dataset_id, child_generation),
  CONSTRAINT generation_lineage_activation_distinct_check CHECK (child_activation_id <> parent_activation_id),
  CONSTRAINT generation_lineage_surviving_pair_check CHECK ((surviving_txid IS NULL) = (surviving_seq IS NULL)),
  CONSTRAINT generation_lineage_surviving_bottom_check CHECK (surviving_bottom = (surviving_txid IS NULL)),
  CONSTRAINT generation_lineage_certificate_check CHECK ((certificate_kind = 'bootstrap' AND closed_h IS NULL) OR
    (certificate_kind = 'monotone_processed' AND closed_h IS NOT NULL))
);
CREATE TABLE journal.journal_cursor (
  singleton boolean PRIMARY KEY DEFAULT true CONSTRAINT journal_cursor_singleton_check CHECK (singleton),
  dataset_id uuid NOT NULL,
  activation_id uuid NOT NULL,
  epoch integer NOT NULL CONSTRAINT journal_cursor_epoch_check CHECK (epoch BETWEEN 1 AND 8388607),
  txid xid8,
  seq bigint,
  certificate_kind text NOT NULL CONSTRAINT journal_cursor_certificate_kind_check CHECK (certificate_kind IN ('bootstrap','processed','restore_floor')),
  closed_h xid8,
  prefix_receipt_id uuid,
  timestamp_state text NOT NULL CONSTRAINT journal_cursor_timestamp_state_check CHECK (timestamp_state IN ('known','restored_missing','bottom')),
  accepted_at timestamptz,
  processed_until timestamptz,
  registry_seq bigint NOT NULL DEFAULT 0 CONSTRAINT journal_cursor_registry_seq_check CHECK (registry_seq >= 0),
  last_cycle_id uuid,
  input_sha256 bytea CONSTRAINT journal_cursor_input_sha256_check CHECK (octet_length(input_sha256) = 32),
  CONSTRAINT journal_cursor_position_pair_check CHECK ((txid IS NULL) = (seq IS NULL)),
  CONSTRAINT journal_cursor_cycle_input_pair_check CHECK ((last_cycle_id IS NULL) = (input_sha256 IS NULL)),
  CONSTRAINT journal_cursor_timestamp_provenance_check CHECK ((timestamp_state = 'bottom' AND txid IS NULL AND accepted_at IS NULL) OR
    (timestamp_state = 'known' AND txid IS NOT NULL AND accepted_at IS NOT NULL) OR
    (timestamp_state = 'restored_missing' AND txid IS NOT NULL AND accepted_at IS NULL)),
  CONSTRAINT journal_cursor_certificate_check CHECK ((certificate_kind = 'bootstrap' AND txid IS NULL AND epoch = 1 AND closed_h IS NULL AND prefix_receipt_id IS NULL) OR
    (certificate_kind = 'processed' AND closed_h IS NOT NULL) OR
    (certificate_kind = 'restore_floor' AND prefix_receipt_id IS NOT NULL))
);
CREATE TABLE journal.processing_highwater (
  singleton boolean PRIMARY KEY DEFAULT true CONSTRAINT processing_highwater_singleton_check CHECK (singleton),
  dataset_id uuid NOT NULL,
  origin_activation_id uuid NOT NULL,
  epoch integer NOT NULL CONSTRAINT processing_highwater_epoch_check CHECK (epoch BETWEEN 1 AND 8388607),
  txid xid8,
  seq bigint,
  closed_h xid8,
  cycle_id uuid NOT NULL,
  ancestry_receipt_id uuid,
  exposure_state text NOT NULL CONSTRAINT processing_highwater_exposure_state_check CHECK (exposure_state IN ('known_clear','poisoned','unknown')),
  exposure_dataset_id uuid,
  exposure_activation_id uuid,
  exposure_epoch integer CONSTRAINT processing_highwater_exposure_epoch_check CHECK (exposure_epoch BETWEEN 1 AND 8388607),
  exposure_txid xid8,
  exposure_seq bigint,
  qualified_floor_p timestamptz,
  exposure_continuity_id uuid,
  exposure_continuity_sha256 bytea CONSTRAINT processing_highwater_exposure_continuity_sha256_check CHECK (octet_length(exposure_continuity_sha256) = 32),
  CONSTRAINT processing_highwater_position_pair_check CHECK ((txid IS NULL) = (seq IS NULL)),
  CONSTRAINT processing_highwater_closed_h_check CHECK (closed_h IS NOT NULL OR (epoch = 1 AND txid IS NULL)),
  CONSTRAINT processing_highwater_exposure_pair_check CHECK ((exposure_txid IS NULL) = (exposure_seq IS NULL)),
  CONSTRAINT processing_highwater_exposure_origin_check CHECK ((exposure_dataset_id IS NULL AND exposure_activation_id IS NULL AND exposure_epoch IS NULL AND exposure_txid IS NULL AND exposure_seq IS NULL) OR
    (exposure_dataset_id IS NOT NULL AND exposure_activation_id IS NOT NULL AND exposure_epoch IS NOT NULL)),
  CONSTRAINT processing_highwater_continuity_pair_check CHECK ((exposure_continuity_id IS NULL) = (exposure_continuity_sha256 IS NULL))
);
CREATE TABLE journal.worker_restart (
  dataset_id uuid NOT NULL,
  activation_id uuid NOT NULL,
  epoch integer PRIMARY KEY CONSTRAINT worker_restart_epoch_check CHECK (epoch BETWEEN 1 AND 8388607),
  txid xid8,
  seq bigint,
  restarts smallint NOT NULL CONSTRAINT worker_restart_restarts_check CHECK (restarts >= 0),
  updated_at timestamptz NOT NULL,
  CONSTRAINT worker_restart_position_pair_check CHECK ((txid IS NULL) = (seq IS NULL))
);
CREATE TABLE journal.org_processed_bytes (
  organization_id uuid NOT NULL,
  lane smallint NOT NULL CONSTRAINT org_processed_bytes_lane_check CHECK (lane IN (1,2)),
  bytes bigint NOT NULL CONSTRAINT org_processed_bytes_bytes_check CHECK (bytes >= 0),
  PRIMARY KEY (organization_id, lane)
);
CREATE TABLE journal.ledger_position (
  singleton boolean PRIMARY KEY DEFAULT true CONSTRAINT ledger_position_singleton_check CHECK (singleton),
  dataset_id uuid NOT NULL,
  activation_id uuid NOT NULL,
  epoch integer NOT NULL CONSTRAINT ledger_position_epoch_check CHECK (epoch BETWEEN 1 AND 8388607),
  txid xid8,
  seq bigint,
  at timestamptz NOT NULL,
  CONSTRAINT ledger_position_position_pair_check CHECK ((txid IS NULL) = (seq IS NULL))
);
CREATE TABLE journal.ledger_position_history (
  dataset_id uuid NOT NULL,
  activation_id uuid NOT NULL,
  epoch integer NOT NULL CONSTRAINT ledger_position_history_epoch_check CHECK (epoch BETWEEN 1 AND 8388607),
  txid xid8,
  seq bigint,
  at timestamptz NOT NULL,
  CONSTRAINT ledger_position_history_position_pair_check CHECK ((txid IS NULL) = (seq IS NULL))
);
CREATE TABLE journal.sampler_cursor (
  singleton boolean PRIMARY KEY DEFAULT true CONSTRAINT sampler_cursor_singleton_check CHECK (singleton),
  dataset_id uuid NOT NULL,
  activation_id uuid NOT NULL,
  epoch integer NOT NULL CONSTRAINT sampler_cursor_epoch_check CHECK (epoch BETWEEN 1 AND 8388607),
  txid xid8,
  seq bigint,
  CONSTRAINT sampler_cursor_position_pair_check CHECK ((txid IS NULL) = (seq IS NULL))
);
CREATE INDEX ledger_history_at ON journal.ledger_position_history (at);
CREATE TABLE journal.durability_log (
  mode text NOT NULL CONSTRAINT durability_log_mode_check CHECK (mode IN ('synchronous','degraded')),
  at timestamptz NOT NULL,
  from_lsn pg_lsn,
  to_lsn pg_lsn,
  caught_up_lsn pg_lsn
);
CREATE INDEX durability_log_at ON journal.durability_log (at);
CREATE TABLE journal.guard_disk (
  singleton boolean PRIMARY KEY DEFAULT true CONSTRAINT guard_disk_singleton_check CHECK (singleton),
  free_bytes bigint NOT NULL CONSTRAINT guard_disk_free_bytes_check CHECK (free_bytes >= 0),
  at timestamptz NOT NULL
);
-- Global row also exists for a dataset with no organizations; no sentinel UUID.
-- Dimensioned quota rows use signed bigint (CP net/corrections), unlike raw quota_usage.
CREATE TABLE journal.budget_snapshot (
  scope text NOT NULL CONSTRAINT budget_snapshot_scope_check CHECK (scope IN ('global','organization','quota')),
  organization_id uuid,
  env_kind smallint CONSTRAINT budget_snapshot_env_kind_check CHECK (env_kind IN (1,2)),
  source_class smallint CONSTRAINT budget_snapshot_source_class_check CHECK (source_class IN (1,2)),
  bill_class smallint CONSTRAINT budget_snapshot_bill_class_check CHECK (bill_class IN (1,2,3)),
  window_count bigint,
  UNIQUE NULLS NOT DISTINCT (scope, organization_id, env_kind, source_class, bill_class),
  CONSTRAINT budget_snapshot_scope_dimensions_check CHECK ((scope = 'global' AND organization_id IS NULL AND env_kind IS NULL AND source_class IS NULL AND bill_class IS NULL AND window_count IS NULL) OR
    (scope = 'organization' AND organization_id IS NOT NULL AND env_kind IS NULL AND source_class IS NULL AND bill_class IS NULL AND window_count IS NULL) OR
    (scope = 'quota' AND organization_id IS NOT NULL AND env_kind IS NOT NULL AND source_class IS NOT NULL AND bill_class IS NOT NULL AND window_count IS NOT NULL)),
  unprocessed_bytes bigint NOT NULL CONSTRAINT budget_snapshot_unprocessed_bytes_check CHECK (unprocessed_bytes >= 0),
  organization_unprocessed_bytes bigint NOT NULL CONSTRAINT budget_snapshot_organization_unprocessed_bytes_check CHECK (organization_unprocessed_bytes >= 0),
  side_pool_bytes bigint NOT NULL CONSTRAINT budget_snapshot_side_pool_bytes_check CHECK (side_pool_bytes >= 0),
  organization_side_bytes bigint NOT NULL CONSTRAINT budget_snapshot_organization_side_bytes_check CHECK (organization_side_bytes >= 0),
  key_bytes bigint NOT NULL CONSTRAINT budget_snapshot_key_bytes_check CHECK (key_bytes >= 0),
  organization_key_bytes bigint NOT NULL CONSTRAINT budget_snapshot_organization_key_bytes_check CHECK (organization_key_bytes >= 0),
  free_bytes bigint NOT NULL CONSTRAINT budget_snapshot_free_bytes_check CHECK (free_bytes >= 0),
  mode text NOT NULL CONSTRAINT budget_snapshot_mode_check CHECK (mode IN ('synchronous','degraded')),
  n_live bigint NOT NULL CONSTRAINT budget_snapshot_n_live_check CHECK (n_live >= 0),
  horizon_lag_ms bigint NOT NULL CONSTRAINT budget_snapshot_horizon_lag_ms_check CHECK (horizon_lag_ms >= 0),
  seeded_epoch integer CONSTRAINT budget_snapshot_seeded_epoch_check CHECK (seeded_epoch BETWEEN 1 AND 8388607),
  written_at timestamptz NOT NULL,
  seed_op_id uuid,
  seed_phase text,
  seed_target_dataset_id uuid,
  seed_target_activation_id uuid,
  seed_target_epoch integer CONSTRAINT budget_snapshot_seed_target_epoch_check CHECK (seed_target_epoch BETWEEN 1 AND 8388607),
  seed_old_source_sha256 bytea CONSTRAINT budget_snapshot_seed_old_source_sha256_check CHECK (octet_length(seed_old_source_sha256) = 32),
  seed_input_sha256 bytea CONSTRAINT budget_snapshot_seed_input_sha256_check CHECK (octet_length(seed_input_sha256) = 32),
  seed_cut_dataset_id uuid,
  seed_cut_activation_id uuid,
  seed_cut_epoch integer CONSTRAINT budget_snapshot_seed_cut_epoch_check CHECK (seed_cut_epoch BETWEEN 1 AND 8388607),
  seed_cut_txid xid8,
  seed_cut_seq bigint,
  ledger_final_receipt_id uuid,
  CONSTRAINT budget_snapshot_seed_cut_pair_check CHECK ((seed_cut_txid IS NULL) = (seed_cut_seq IS NULL)),
  CONSTRAINT budget_snapshot_seed_state_check CHECK (
    (seed_op_id IS NULL AND seed_phase IS NULL AND seed_target_dataset_id IS NULL AND seed_target_activation_id IS NULL AND
     seed_target_epoch IS NULL AND seed_old_source_sha256 IS NULL AND seed_input_sha256 IS NULL AND
     seed_cut_dataset_id IS NULL AND seed_cut_activation_id IS NULL AND seed_cut_epoch IS NULL AND seed_cut_txid IS NULL AND seed_cut_seq IS NULL AND ledger_final_receipt_id IS NULL)
    OR
    (seed_op_id IS NOT NULL AND seed_phase IS NOT NULL AND seed_target_dataset_id IS NOT NULL AND seed_target_activation_id IS NOT NULL AND
     seed_target_epoch IS NOT NULL AND seed_old_source_sha256 IS NOT NULL AND (
       (seed_phase = 'held_old_source' AND seed_input_sha256 IS NULL AND seed_cut_dataset_id IS NULL AND seed_cut_activation_id IS NULL AND seed_cut_epoch IS NULL AND seed_cut_txid IS NULL AND seed_cut_seq IS NULL AND ledger_final_receipt_id IS NULL)
       OR
       (seed_phase IN ('final_staged','verified') AND seed_input_sha256 IS NOT NULL AND seed_cut_dataset_id IS NOT NULL AND seed_cut_activation_id IS NOT NULL AND seed_cut_epoch IS NOT NULL AND ledger_final_receipt_id IS NOT NULL AND
         ((seed_phase = 'final_staged') OR (seed_phase = 'verified' AND seeded_epoch IS NOT NULL AND seeded_epoch = seed_target_epoch)))
     ))
  )
);
CREATE TABLE journal.org_accepted_bytes (
  organization_id uuid NOT NULL,
  lane smallint NOT NULL CONSTRAINT org_accepted_bytes_lane_check CHECK (lane IN (1,2)),
  bytes bigint NOT NULL CONSTRAINT org_accepted_bytes_bytes_check CHECK (bytes >= 0),
  PRIMARY KEY (organization_id, lane)
);
CREATE TABLE journal.key_usage (
  organization_id uuid NOT NULL,
  hour timestamptz NOT NULL CONSTRAINT key_usage_hour_check CHECK (date_trunc('hour', hour AT TIME ZONE 'UTC') = hour AT TIME ZONE 'UTC'),
  kind smallint NOT NULL CONSTRAINT key_usage_kind_check CHECK (kind IN (1,2)),
  keys bigint NOT NULL CONSTRAINT key_usage_keys_check CHECK (keys >= 0),
  PRIMARY KEY (organization_id, hour, kind)
);
CREATE TABLE journal.quota_usage (
  organization_id uuid NOT NULL,
  project_id uuid NOT NULL,
  env_kind smallint NOT NULL CONSTRAINT quota_usage_env_kind_check CHECK (env_kind IN (1,2)),
  source_class smallint NOT NULL CONSTRAINT quota_usage_source_class_check CHECK (source_class IN (1,2)),
  bill_class smallint NOT NULL CONSTRAINT quota_usage_bill_class_check CHECK (bill_class IN (1,2,3)),
  hour_utc timestamptz NOT NULL CONSTRAINT quota_usage_hour_utc_check CHECK (date_trunc('hour', hour_utc AT TIME ZONE 'UTC') = hour_utc AT TIME ZONE 'UTC'),
  count bigint NOT NULL CONSTRAINT quota_usage_count_check CHECK (count >= 0),
  PRIMARY KEY (organization_id, project_id, env_kind, source_class, bill_class, hour_utc)
);
CREATE TABLE journal.ingest_heartbeat (
  instance_id text PRIMARY KEY,
  seen_at timestamptz NOT NULL
);
-- Append-only through ACL: no runtime INSERT/UPDATE/DELETE/TRUNCATE or ownership.
-- S5 adds fixed ready SD capture/export/phase bodies, never direct runtime DML.
CREATE TABLE journal.readback_manifest (
  operation_id uuid PRIMARY KEY,
  dataset_id uuid NOT NULL,
  activation_id uuid NOT NULL,
  event_key_leaf_oid oid NOT NULL,
  business_key_leaf_oid oid NOT NULL,
  inventory_count bigint NOT NULL CONSTRAINT readback_manifest_inventory_count_check CHECK (inventory_count > 0),
  manifest_sha256 bytea NOT NULL CONSTRAINT readback_manifest_manifest_sha256_check CHECK (octet_length(manifest_sha256) = 32),
  captured_at timestamptz NOT NULL,
  event_key_deadline timestamptz NOT NULL,
  business_key_deadline timestamptz NOT NULL,
  CONSTRAINT readback_manifest_leaf_distinct_check CHECK (event_key_leaf_oid <> business_key_leaf_oid),
  UNIQUE (operation_id, manifest_sha256)
);
CREATE TABLE journal.readback_inventory (
  operation_id uuid NOT NULL REFERENCES journal.readback_manifest(operation_id) ON DELETE RESTRICT,
  item_no bigint NOT NULL CONSTRAINT readback_inventory_item_no_check CHECK (item_no > 0),
  leaf_oid oid NOT NULL,
  relation_oid oid NOT NULL,
  relation_kind text NOT NULL CONSTRAINT readback_inventory_relation_kind_check CHECK (relation_kind IN ('heap','index','toast','toast_index')),
  tablespace_oid oid NOT NULL,
  relfilenode oid NOT NULL,
  fork text NOT NULL CONSTRAINT readback_inventory_fork_check CHECK (fork IN ('main','fsm','vm','init')),
  segment bigint NOT NULL CONSTRAINT readback_inventory_segment_check CHECK (segment >= 0),
  size_bytes bigint NOT NULL CONSTRAINT readback_inventory_size_bytes_check CHECK (size_bytes >= 0),
  allocated_bytes bigint NOT NULL CONSTRAINT readback_inventory_allocated_bytes_check CHECK (allocated_bytes >= 0),
  PRIMARY KEY (operation_id, item_no),
  UNIQUE (operation_id, relation_oid, fork, segment)
);
CREATE TABLE journal.readback_phase (
  record_id uuid CONSTRAINT readback_phase_pkey PRIMARY KEY,
  operation_id uuid NOT NULL,
  manifest_sha256 bytea NOT NULL CONSTRAINT readback_phase_manifest_sha256_check CHECK (octet_length(manifest_sha256) = 32),
  phase text NOT NULL CONSTRAINT readback_phase_phase_check CHECK (phase IN ('captured','drop_committed','primary_readback','standby_readback','complete','incident')),
  node_slot text NOT NULL CONSTRAINT readback_phase_node_slot_check CHECK (node_slot IN ('slot_a','slot_b')),
  node_incarnation uuid NOT NULL,
  result text NOT NULL CONSTRAINT readback_phase_result_check CHECK (result IN ('pending','pass','fail','unknown')),
  receipt_id uuid,
  receipt_sha256 bytea CONSTRAINT readback_phase_receipt_sha256_check CHECK (octet_length(receipt_sha256) = 32),
  fence_lsn pg_lsn,
  replay_lsn pg_lsn,
  at timestamptz NOT NULL,
  FOREIGN KEY (operation_id, manifest_sha256) REFERENCES journal.readback_manifest(operation_id, manifest_sha256) ON DELETE RESTRICT,
  CONSTRAINT readback_phase_receipt_pair_check CHECK ((receipt_id IS NULL) = (receipt_sha256 IS NULL))
);
RESET ROLE;
-- S1 structural H provenance access is explicitly required by model T14a.
GRANT SELECT ON journal.journal_meta, journal.journal_cursor, journal.processing_highwater,
  journal.generation_lineage, journal.ledger_position, journal.ledger_position_history,
  journal.sampler_cursor TO journal_maint;
-- Set stats zero on all sensitive service columns too, before any data.
DO $stats$
DECLARE col record;
BEGIN
  FOR col IN SELECT c.relname, a.attname FROM pg_attribute a
    JOIN pg_class c ON c.oid = a.attrelid JOIN pg_namespace n ON n.oid = c.relnamespace
    WHERE n.nspname = 'journal' AND c.relkind IN ('r','p') AND a.attnum > 0 AND NOT a.attisdropped
      AND a.atttypid IN ('text'::regtype, 'bytea'::regtype, 'jsonb'::regtype)
  LOOP
    EXECUTE format('ALTER TABLE journal.%I ALTER COLUMN %I SET STATISTICS 0', col.relname, col.attname);
  END LOOP;
END
$stats$;
REVOKE ALL ON ALL TABLES IN SCHEMA journal FROM PUBLIC;
REVOKE ALL ON ALL SEQUENCES IN SCHEMA journal FROM PUBLIC;
