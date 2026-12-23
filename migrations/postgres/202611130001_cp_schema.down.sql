DO $validate$
DECLARE saved jsonb;
BEGIN
  SELECT shobj_description(oid,'pg_authid')::jsonb INTO saved FROM pg_roles WHERE rolname='cp_owner';
  IF saved->>'marker' IS DISTINCT FROM 'metrilark-cp-1-03-v1'
     OR (saved->>'database_oid')::oid IS DISTINCT FROM (SELECT oid FROM pg_database WHERE datname=current_database())
     OR (saved->>'schema_oid')::oid IS DISTINCT FROM 'public'::regnamespace::oid THEN
    RAISE EXCEPTION 'baseline prestate marker does not match this database/schema';
  END IF;
  IF (saved->>'pgcrypto_created')::boolean AND
     (saved->>'pgcrypto_oid')::oid IS DISTINCT FROM (SELECT oid FROM pg_extension WHERE extname='pgcrypto') THEN
    RAISE EXCEPTION 'baseline pgcrypto extension was replaced';
  END IF;
  IF EXISTS (SELECT 1 FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
    WHERE n.nspname='public' AND c.relname=ANY(ARRAY['user','authenticator','auth_session','registration_request','organization','membership','invitation','project','project_settings','project_domain','environment','public_identifier','backend_key','audit_event','account_event','operator_event','visitor_salt','deletion_registry','registry_hold','deletion_job','lifecycle_event','registry_copy_outbox','notification_outbox','one_time_token','property_key_registry','export','frozen_day_digest','data_gaps','maintenance_pause','deletion_registry_seq','lifecycle_seq','ingest_project','ingest_environment'])
      AND c.relowner <> (SELECT oid FROM pg_roles WHERE rolname='cp_owner')) THEN
    RAISE EXCEPTION 'baseline object owner changed';
  END IF;
END
$validate$;
DROP VIEW public.ingest_project;
DROP VIEW public.ingest_environment;
DROP TABLE public."maintenance_pause";
DROP TABLE public."data_gaps";
DROP TABLE public."frozen_day_digest";
DROP TABLE public."export";
DROP TABLE public."property_key_registry";
DROP TABLE public."one_time_token";
DROP TABLE public."notification_outbox";
DROP TABLE public."registry_copy_outbox";
DROP TABLE public."lifecycle_event";
DROP TABLE public."deletion_job";
DROP TABLE public."registry_hold";
DROP TABLE public."deletion_registry";
DROP TABLE public."visitor_salt";
DROP TABLE public."operator_event";
DROP TABLE public."account_event";
DROP TABLE public."audit_event";
DROP TABLE public."backend_key";
DROP TABLE public."public_identifier";
DROP TABLE public."environment";
DROP TABLE public."project_domain";
DROP TABLE public."project_settings";
DROP TABLE public."project";
DROP TABLE public."invitation";
DROP TABLE public."membership";
DROP TABLE public."organization";
DROP TABLE public."registration_request";
DROP TABLE public."auth_session";
DROP TABLE public."authenticator";
DROP TABLE public."user";
DROP SEQUENCE public.lifecycle_seq;
DROP SEQUENCE public.deletion_registry_seq;
ALTER DEFAULT PRIVILEGES FOR ROLE cp_owner GRANT EXECUTE ON FUNCTIONS TO PUBLIC;
REVOKE USAGE ON SCHEMA public FROM cp_owner;
DO $restore$
DECLARE saved jsonb;
BEGIN
  SELECT shobj_description(oid,'pg_authid')::jsonb INTO saved FROM pg_roles WHERE rolname='cp_owner';
  IF (saved->>'public_temporary')::boolean THEN EXECUTE format('GRANT TEMPORARY ON DATABASE %I TO PUBLIC',current_database()); END IF;
  IF (saved->>'public_usage')::boolean THEN GRANT USAGE ON SCHEMA public TO PUBLIC; END IF;
  IF (saved->>'public_create')::boolean THEN GRANT CREATE ON SCHEMA public TO PUBLIC; END IF;
  IF (saved->>'pgcrypto_created')::boolean THEN DROP EXTENSION pgcrypto; END IF;
END
$restore$;
DROP ROLE cp_failover;
DROP ROLE cp_deletion_runner;
DROP ROLE cp_collector;
DROP ROLE cp_restore;
DROP ROLE cp_operator_cli;
DROP ROLE salt_rotator;
DROP ROLE cp_ingest;
DROP ROLE cp_janitor;
DROP ROLE cp_api;
DROP ROLE cp_readonly;
DROP ROLE cp_owner;
