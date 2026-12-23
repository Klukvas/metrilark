-- 2-03 owns DDL only. Normal writer activation/body belongs to 3-03.
CREATE ROLE ledger_writer NOLOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOINHERIT NOREPLICATION NOBYPASSRLS;
ALTER ROLE ledger_writer SET search_path = pg_catalog, public, pg_temp;
ALTER ROLE ledger_writer SET log_parameter_max_length = 0;
ALTER ROLE ledger_writer SET log_parameter_max_length_on_error = 0;
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;
CREATE TABLE public.ledger_cursor (
  dataset_id uuid NOT NULL,
  activation_id uuid NOT NULL,
  epoch integer NOT NULL CHECK (epoch BETWEEN 1 AND 8388607),
  txid bigint,
  seq bigint,
  sealed_until timestamptz,
  ordinary_certificate_id uuid,
  ordinary_rebase_operation_id uuid,
  CHECK ((txid IS NULL AND seq IS NULL) OR (txid >= 1 AND seq >= 1 AND txid IS NOT NULL AND seq IS NOT NULL)),
  CHECK (sealed_until IS NULL OR (isfinite(sealed_until) AND sealed_until = date_trunc('hour',sealed_until AT TIME ZONE 'UTC') AT TIME ZONE 'UTC'))
);
CREATE UNIQUE INDEX ledger_cursor_singleton ON public.ledger_cursor ((true));
CREATE TABLE public.ledger_ordinary_seal (
  certificate_id uuid PRIMARY KEY,
  dataset_id uuid NOT NULL,
  activation_id uuid NOT NULL,
  epoch integer NOT NULL CHECK (epoch BETWEEN 1 AND 8388607),
  cursor_txid bigint NOT NULL CHECK (cursor_txid >= 1),
  cursor_seq bigint NOT NULL CHECK (cursor_seq >= 1),
  journal_cycle_id uuid NOT NULL,
  anchor_t_k timestamptz NOT NULL,
  anchor_x_k xid8 NOT NULL,
  observed_h xid8 NOT NULL,
  processed_until timestamptz NOT NULL,
  ordinary_until timestamptz NOT NULL,
  proof_version integer NOT NULL CHECK (proof_version=1),
  input_sha256 bytea NOT NULL CHECK (octet_length(input_sha256)=32),
  created_at timestamptz NOT NULL DEFAULT now(),
  journal_exposure_state text NOT NULL CHECK (journal_exposure_state='known_clear'),
  journal_exposure_cycle_id uuid NOT NULL,
  journal_exposure_floor_p timestamptz NOT NULL,
  journal_exposure_continuity_id uuid NOT NULL,
  journal_exposure_sha256 bytea NOT NULL CHECK (octet_length(journal_exposure_sha256)=32),
  CHECK (isfinite(ordinary_until) AND ordinary_until=date_trunc('hour',ordinary_until AT TIME ZONE 'UTC') AT TIME ZONE 'UTC'),
  CHECK (ordinary_until<=processed_until AND ordinary_until<=anchor_t_k-interval '31 seconds'),
  CHECK (ordinary_until<=journal_exposure_floor_p AND observed_h>=anchor_x_k)
);
ALTER TABLE public.ledger_cursor ADD FOREIGN KEY (ordinary_certificate_id) REFERENCES public.ledger_ordinary_seal(certificate_id);
CREATE TABLE public.usage_open (
  organization_id uuid NOT NULL REFERENCES public.organization(id),
  environment_id uuid NOT NULL REFERENCES public.environment(id),
  env_kind text NOT NULL CHECK (env_kind IN ('production','staging')),
  source_class text NOT NULL CHECK (source_class IN ('public_browser','trusted_server')),
  bill_class text NOT NULL CHECK (bill_class IN ('billable','bot','diagnostic')),
  tariff_rules_version integer NOT NULL,
  hour_utc timestamptz NOT NULL,
  units bigint NOT NULL CHECK (units>=0),
  PRIMARY KEY (organization_id,environment_id,env_kind,source_class,bill_class,tariff_rules_version,hour_utc),
  FOREIGN KEY (organization_id,tariff_rules_version) REFERENCES public.plan_version(organization_id,version),
  CHECK (isfinite(hour_utc) AND hour_utc=date_trunc('hour',hour_utc AT TIME ZONE 'UTC') AT TIME ZONE 'UTC')
);
CREATE TABLE public.usage_ledger (
  organization_id uuid NOT NULL REFERENCES public.organization(id),
  environment_id uuid NOT NULL REFERENCES public.environment(id),
  env_kind text NOT NULL CHECK (env_kind IN ('production','staging')),
  source_class text NOT NULL CHECK (source_class IN ('public_browser','trusted_server')),
  bill_class text NOT NULL CHECK (bill_class IN ('billable','bot','diagnostic')),
  tariff_rules_version integer NOT NULL,
  hour_utc timestamptz NOT NULL,
  units bigint NOT NULL CHECK (units>=0),
  sealed_at timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (organization_id,environment_id,env_kind,source_class,bill_class,tariff_rules_version,hour_utc),
  FOREIGN KEY (organization_id,tariff_rules_version) REFERENCES public.plan_version(organization_id,version),
  CHECK (isfinite(hour_utc) AND hour_utc=date_trunc('hour',hour_utc AT TIME ZONE 'UTC') AT TIME ZONE 'UTC')
);
CREATE TABLE public.usage_adjustment (
  id uuid PRIMARY KEY DEFAULT uuidv7(),
  organization_id uuid NOT NULL REFERENCES public.organization(id),
  environment_id uuid NOT NULL REFERENCES public.environment(id),
  env_kind text NOT NULL CHECK (env_kind IN ('production','staging')),
  source_class text NOT NULL CHECK (source_class IN ('public_browser','trusted_server')),
  bill_class text NOT NULL CHECK (bill_class IN ('billable','bot','diagnostic')),
  tariff_rules_version integer NOT NULL,
  hour_utc timestamptz,
  window_start timestamptz NOT NULL,
  units bigint NOT NULL,
  kind text NOT NULL CHECK (kind IN ('late','correction','credit')),
  reason text NOT NULL,
  actor text NOT NULL,
  ref jsonb NOT NULL,
  created_at timestamptz NOT NULL DEFAULT now(),
  FOREIGN KEY (organization_id,tariff_rules_version) REFERENCES public.plan_version(organization_id,version),
  CHECK ((kind='credit' AND hour_utc IS NULL) OR (kind IN ('late','correction') AND hour_utc IS NOT NULL)),
  CHECK (hour_utc IS NULL OR (isfinite(hour_utc) AND hour_utc=date_trunc('hour',hour_utc AT TIME ZONE 'UTC') AT TIME ZONE 'UTC'))
);
-- The seed is bounded by each organization's current quota window.
CREATE INDEX usage_open_seed_window ON public.usage_open (organization_id,hour_utc);
CREATE INDEX usage_ledger_seed_window ON public.usage_ledger (organization_id,hour_utc);
CREATE INDEX usage_adjustment_seed_window ON public.usage_adjustment (organization_id,hour_utc)
  WHERE kind IN ('late','correction');

CREATE TABLE public.ledger_ordinary_seal_violation (
  certificate_id uuid NOT NULL REFERENCES public.ledger_ordinary_seal(certificate_id),
  adjustment_id uuid NOT NULL UNIQUE REFERENCES public.usage_adjustment(id),
  at timestamptz NOT NULL DEFAULT now()
);
CREATE TABLE public.ledger_gap (
  id uuid PRIMARY KEY DEFAULT uuidv7(),
  organization_id uuid REFERENCES public.organization(id),
  from_hour timestamptz NOT NULL,
  to_hour timestamptz NOT NULL,
  reason text NOT NULL CHECK (reason IN ('journal_lost','account_lost')),
  epoch_before integer NOT NULL CHECK (epoch_before BETWEEN 1 AND 8388607),
  epoch_after integer NOT NULL CHECK (epoch_after BETWEEN 1 AND 8388607),
  actor text NOT NULL,
  created_at timestamptz NOT NULL DEFAULT now(),
  CHECK (to_hour>=from_hour)
);
CREATE TABLE public.ledger_restore_gap_operation (
  operation_id uuid NOT NULL,
  organization_id uuid NOT NULL REFERENCES public.organization(id),
  project_id uuid NOT NULL,
  env_kind text NOT NULL CHECK (env_kind IN ('production','staging')),
  source_class text NOT NULL CHECK (source_class IN ('public_browser','trusted_server')),
  hour_utc timestamptz NOT NULL,
  input_sha256 bytea NOT NULL CHECK (octet_length(input_sha256)=32),
  ordinary_certificate_id uuid NOT NULL REFERENCES public.ledger_ordinary_seal(certificate_id),
  actuals_receipt_id uuid NOT NULL,
  actuals_sha256 bytea NOT NULL CHECK (octet_length(actuals_sha256)=32),
  source_receipt_id uuid NOT NULL,
  source_sha256 bytea NOT NULL CHECK (octet_length(source_sha256)=32),
  exposure_source_id uuid NOT NULL,
  exposure_sha256 bytea NOT NULL CHECK (octet_length(exposure_sha256)=32),
  units bigint NOT NULL CHECK (units>0),
  adjustment_id uuid NOT NULL REFERENCES public.usage_adjustment(id),
  created_at timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (operation_id,organization_id,project_id,env_kind,source_class,hour_utc),
  FOREIGN KEY (project_id,organization_id) REFERENCES public.project(id,organization_id),
  CHECK (isfinite(hour_utc) AND hour_utc=date_trunc('hour',hour_utc AT TIME ZONE 'UTC') AT TIME ZONE 'UTC')
);
CREATE FUNCTION public.ledger_record_ordinary_seal(evidence jsonb) RETURNS uuid
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp
AS $function$
BEGIN
  RAISE EXCEPTION USING ERRCODE = '0A000', MESSAGE = 'function implementation is not available in this stage';
END
$function$;
CREATE FUNCTION public.ledger_restore_gap(organization_id uuid,project_id uuid,env_kind text,source_class text,hour_utc timestamptz,units bigint,proof jsonb) RETURNS uuid
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp
AS $function$
BEGIN
  RAISE EXCEPTION USING ERRCODE = '0A000', MESSAGE = 'function implementation is not available in this stage';
END
$function$;
DO $function_acl$
DECLARE item record;
BEGIN
 FOR item IN SELECT f.oid::regprocedure AS identity,a.grantee FROM pg_proc f CROSS JOIN LATERAL aclexplode(f.proacl) a
 WHERE f.pronamespace='public'::regnamespace AND f.proname=ANY(ARRAY['ledger_record_ordinary_seal','ledger_restore_gap']) AND a.grantee<>f.proowner LOOP
   EXECUTE format('REVOKE ALL ON FUNCTION %s FROM %s',item.identity,
     CASE WHEN item.grantee=0 THEN 'PUBLIC' ELSE quote_ident(pg_get_userbyid(item.grantee)) END);
 END LOOP;
END
$function_acl$;
ALTER FUNCTION public.ledger_record_ordinary_seal(jsonb) OWNER TO cp_owner;
ALTER FUNCTION public.ledger_restore_gap(uuid,uuid,text,text,timestamptz,bigint,jsonb) OWNER TO cp_owner;
REVOKE ALL ON FUNCTION public.ledger_record_ordinary_seal(jsonb) FROM PUBLIC;
REVOKE ALL ON FUNCTION public.ledger_restore_gap(uuid,uuid,text,text,timestamptz,bigint,jsonb) FROM PUBLIC;

ALTER TABLE public.ledger_cursor OWNER TO cp_owner;
REVOKE ALL ON TABLE public.ledger_cursor FROM PUBLIC;
ALTER TABLE public.ledger_cursor ALTER COLUMN ordinary_certificate_id SET STATISTICS 0;
ALTER TABLE public.ledger_cursor ALTER COLUMN ordinary_rebase_operation_id SET STATISTICS 0;

ALTER TABLE public.ledger_ordinary_seal OWNER TO cp_owner;
REVOKE ALL ON TABLE public.ledger_ordinary_seal FROM PUBLIC;
ALTER TABLE public.ledger_ordinary_seal ALTER COLUMN certificate_id SET STATISTICS 0;
ALTER TABLE public.ledger_ordinary_seal ALTER COLUMN dataset_id SET STATISTICS 0;
ALTER TABLE public.ledger_ordinary_seal ALTER COLUMN activation_id SET STATISTICS 0;
ALTER TABLE public.ledger_ordinary_seal ALTER COLUMN journal_cycle_id SET STATISTICS 0;
ALTER TABLE public.ledger_ordinary_seal ALTER COLUMN input_sha256 SET STATISTICS 0;
ALTER TABLE public.ledger_ordinary_seal ALTER COLUMN journal_exposure_state SET STATISTICS 0;
ALTER TABLE public.ledger_ordinary_seal ALTER COLUMN journal_exposure_cycle_id SET STATISTICS 0;
ALTER TABLE public.ledger_ordinary_seal ALTER COLUMN journal_exposure_continuity_id SET STATISTICS 0;
ALTER TABLE public.ledger_ordinary_seal ALTER COLUMN journal_exposure_sha256 SET STATISTICS 0;

ALTER TABLE public.usage_open OWNER TO cp_owner;
REVOKE ALL ON TABLE public.usage_open FROM PUBLIC;
ALTER TABLE public.usage_open ALTER COLUMN env_kind SET STATISTICS 0;
ALTER TABLE public.usage_open ALTER COLUMN source_class SET STATISTICS 0;
ALTER TABLE public.usage_open ALTER COLUMN bill_class SET STATISTICS 0;

ALTER TABLE public.usage_ledger OWNER TO cp_owner;
REVOKE ALL ON TABLE public.usage_ledger FROM PUBLIC;
ALTER TABLE public.usage_ledger ALTER COLUMN env_kind SET STATISTICS 0;
ALTER TABLE public.usage_ledger ALTER COLUMN source_class SET STATISTICS 0;
ALTER TABLE public.usage_ledger ALTER COLUMN bill_class SET STATISTICS 0;

ALTER TABLE public.usage_adjustment OWNER TO cp_owner;
REVOKE ALL ON TABLE public.usage_adjustment FROM PUBLIC;
ALTER TABLE public.usage_adjustment ALTER COLUMN env_kind SET STATISTICS 0;
ALTER TABLE public.usage_adjustment ALTER COLUMN source_class SET STATISTICS 0;
ALTER TABLE public.usage_adjustment ALTER COLUMN bill_class SET STATISTICS 0;
ALTER TABLE public.usage_adjustment ALTER COLUMN kind SET STATISTICS 0;
ALTER TABLE public.usage_adjustment ALTER COLUMN reason SET STATISTICS 0;
ALTER TABLE public.usage_adjustment ALTER COLUMN actor SET STATISTICS 0;
ALTER TABLE public.usage_adjustment ALTER COLUMN ref SET STATISTICS 0;

ALTER TABLE public.ledger_ordinary_seal_violation OWNER TO cp_owner;
REVOKE ALL ON TABLE public.ledger_ordinary_seal_violation FROM PUBLIC;
ALTER TABLE public.ledger_ordinary_seal_violation ALTER COLUMN certificate_id SET STATISTICS 0;
ALTER TABLE public.ledger_ordinary_seal_violation ALTER COLUMN adjustment_id SET STATISTICS 0;

ALTER TABLE public.ledger_gap OWNER TO cp_owner;
REVOKE ALL ON TABLE public.ledger_gap FROM PUBLIC;
ALTER TABLE public.ledger_gap ALTER COLUMN reason SET STATISTICS 0;
ALTER TABLE public.ledger_gap ALTER COLUMN actor SET STATISTICS 0;

ALTER TABLE public.ledger_restore_gap_operation OWNER TO cp_owner;
REVOKE ALL ON TABLE public.ledger_restore_gap_operation FROM PUBLIC;
ALTER TABLE public.ledger_restore_gap_operation ALTER COLUMN env_kind SET STATISTICS 0;
ALTER TABLE public.ledger_restore_gap_operation ALTER COLUMN source_class SET STATISTICS 0;
ALTER TABLE public.ledger_restore_gap_operation ALTER COLUMN input_sha256 SET STATISTICS 0;
ALTER TABLE public.ledger_restore_gap_operation ALTER COLUMN ordinary_certificate_id SET STATISTICS 0;
ALTER TABLE public.ledger_restore_gap_operation ALTER COLUMN actuals_receipt_id SET STATISTICS 0;
ALTER TABLE public.ledger_restore_gap_operation ALTER COLUMN actuals_sha256 SET STATISTICS 0;
ALTER TABLE public.ledger_restore_gap_operation ALTER COLUMN source_receipt_id SET STATISTICS 0;
ALTER TABLE public.ledger_restore_gap_operation ALTER COLUMN source_sha256 SET STATISTICS 0;
ALTER TABLE public.ledger_restore_gap_operation ALTER COLUMN exposure_source_id SET STATISTICS 0;
ALTER TABLE public.ledger_restore_gap_operation ALTER COLUMN exposure_sha256 SET STATISTICS 0;
DO $initial_acl$
DECLARE item record; target text;
BEGIN
 FOR item IN
   SELECT c.relname,a.grantee FROM pg_class c CROSS JOIN LATERAL aclexplode(c.relacl) a
   WHERE c.relnamespace='public'::regnamespace AND c.relname=ANY(ARRAY['ledger_cursor','ledger_ordinary_seal','usage_open','usage_ledger','usage_adjustment','ledger_ordinary_seal_violation','ledger_gap','ledger_restore_gap_operation']) AND a.grantee<>c.relowner
 LOOP
   target:=CASE WHEN item.grantee=0 THEN 'PUBLIC' ELSE quote_ident(pg_get_userbyid(item.grantee)) END;
   EXECUTE format('REVOKE ALL ON TABLE public.%I FROM %s',item.relname,target);
 END LOOP;
END
$initial_acl$;
GRANT SELECT ("dataset_id", "activation_id", "epoch", "txid", "seq", "sealed_until") ON TABLE public.ledger_cursor TO cp_readonly;
GRANT SELECT ("organization_id", "environment_id", "env_kind", "source_class", "bill_class", "tariff_rules_version", "hour_utc", "units") ON TABLE public.usage_open TO cp_readonly;
GRANT SELECT ("organization_id", "environment_id", "env_kind", "source_class", "bill_class", "tariff_rules_version", "hour_utc", "units", "sealed_at") ON TABLE public.usage_ledger TO cp_readonly;
GRANT SELECT ("id", "organization_id", "environment_id", "env_kind", "source_class", "bill_class", "tariff_rules_version", "hour_utc", "window_start", "units", "kind", "reason", "actor", "created_at") ON TABLE public.usage_adjustment TO cp_readonly;
GRANT SELECT ("id", "organization_id", "from_hour", "to_hour", "reason", "epoch_before", "epoch_after", "actor", "created_at") ON TABLE public.ledger_gap TO cp_readonly;
GRANT SELECT ("operation_id", "organization_id", "project_id", "env_kind", "source_class", "hour_utc", "units", "adjustment_id", "created_at") ON TABLE public.ledger_restore_gap_operation TO cp_readonly;
GRANT SELECT ("id", "organization_id", "from_hour", "to_hour", "reason", "epoch_before", "epoch_after", "actor", "created_at") ON TABLE public.ledger_gap TO cp_operator_cli;
GRANT SELECT ("dataset_id", "activation_id", "epoch", "txid", "seq", "sealed_until") ON TABLE public.ledger_cursor TO cp_api;
GRANT SELECT ("organization_id", "environment_id", "env_kind", "source_class", "bill_class", "tariff_rules_version", "hour_utc", "units", "sealed_at") ON TABLE public.usage_ledger TO cp_api;
GRANT SELECT ("id", "organization_id", "environment_id", "env_kind", "source_class", "bill_class", "tariff_rules_version", "hour_utc", "window_start", "units", "kind", "reason", "actor", "ref", "created_at") ON TABLE public.usage_adjustment TO cp_api;
RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
