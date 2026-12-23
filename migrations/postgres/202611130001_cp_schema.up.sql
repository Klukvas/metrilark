-- Baseline is fail-fast: existing application names are never adopted.
DO $preflight$
DECLARE conflict text;
BEGIN
  SELECT rolname INTO conflict FROM pg_catalog.pg_roles
  WHERE rolname = ANY (ARRAY['cp_owner','cp_readonly','cp_api','cp_janitor','cp_ingest','salt_rotator','cp_operator_cli','cp_restore','cp_collector','cp_deletion_runner','cp_failover']) LIMIT 1;
  IF conflict IS NOT NULL THEN RAISE EXCEPTION 'control plane role already exists: %', conflict; END IF;
  SELECT c.relname INTO conflict FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid=c.relnamespace
  WHERE n.nspname='public' AND c.relname = ANY (ARRAY['user','authenticator','auth_session','registration_request','organization','membership','invitation','project','project_settings','project_domain','environment','public_identifier','backend_key','audit_event','account_event','operator_event','visitor_salt','deletion_registry','registry_hold','deletion_job','lifecycle_event','registry_copy_outbox','notification_outbox','one_time_token','property_key_registry','export','frozen_day_digest','data_gaps','maintenance_pause','deletion_registry_seq','lifecycle_seq','ingest_project','ingest_environment','project_id_organization_id_key','environment_id_project_id_key','registry_copy_outbox_registry_seq_key','registry_copy_outbox_lifecycle_seq_key','account_event_failed_hour','account_event_pkey','audit_event_cursor','audit_event_pkey','auth_session_pkey','auth_session_public_id_key','auth_session_user','authenticator_password','authenticator_pkey','backend_key_pkey','backend_key_secret_hash_key','data_gaps_pkey','deletion_job_active','deletion_job_pkey','deletion_registry_id_key','deletion_registry_pkey','environment_pkey','export_pkey','frozen_day_digest_pkey','invitation_pending','invitation_pkey','lifecycle_event_pkey','maintenance_pause_pkey','membership_pkey','membership_user','notification_email_change_budget','notification_outbox_pkey','notification_recipient_budget','notification_registration','notification_send','one_time_token_pkey','one_time_token_token_hash_key','operator_event_pkey','organization_pkey','project_domain_pkey','project_organization_created','project_pkey','project_settings_pkey','property_key_registry_pkey','public_identifier_current','public_identifier_pkey','public_identifier_value_key','registration_request_pkey','registry_copy_outbox_pkey','registry_hold_pkey','user_email_canonical_key','user_pkey','visitor_salt_pkey']) LIMIT 1;
  IF conflict IS NOT NULL THEN RAISE EXCEPTION 'control plane object already exists: %', conflict; END IF;
  IF EXISTS (SELECT 1 FROM pg_catalog.pg_extension e JOIN pg_catalog.pg_namespace n ON n.oid=e.extnamespace WHERE e.extname='pgcrypto' AND n.nspname <> 'public') THEN
    RAISE EXCEPTION 'pgcrypto must use public schema';
  END IF;
  IF EXISTS (SELECT 1 FROM pg_catalog.pg_proc f JOIN pg_catalog.pg_namespace n ON n.oid=f.pronamespace
    WHERE n.nspname='public' AND f.proname=ANY(ARRAY['lifecycle_apply','lifecycle_schedule','lifecycle_cancel','lifecycle_cancel_failed','lifecycle_subscription_resumed','lifecycle_cancel_operator','lifecycle_cancel_from_copy','property_keys_delete_request','lifecycle_fence','lifecycle_advance','lifecycle_fence_break_glass','lifecycle_reconcile_apply','deletion_registry_restore','restore_notify','account_delete_request','account_delete_reapply','export_open','export_keys_shred','salt_restore_check','backend_key_touch','deletion_registry_insert','registration_request_expire','notification_outbox_terminal_guard','property_key_deleted_guard','membership_owner_serialize','membership_owner_check'])) THEN
    RAISE EXCEPTION 'control plane function name already exists';
  END IF;
  IF EXISTS (SELECT 1 FROM pg_catalog.pg_type t JOIN pg_catalog.pg_namespace n ON n.oid=t.typnamespace
    WHERE n.nspname='public' AND t.typname=ANY(ARRAY['user','authenticator','auth_session','registration_request','organization','membership','invitation','project','project_settings','project_domain','environment','public_identifier','backend_key','audit_event','account_event','operator_event','visitor_salt','deletion_registry','registry_hold','deletion_job','lifecycle_event','registry_copy_outbox','notification_outbox','one_time_token','property_key_registry','export','frozen_day_digest','data_gaps','maintenance_pause'])) THEN
    RAISE EXCEPTION 'control plane type name already exists';
  END IF;
  IF NOT EXISTS (SELECT 1 FROM pg_catalog.pg_extension WHERE extname='pgcrypto')
     AND to_regprocedure('public.gen_random_bytes(integer)') IS NOT NULL THEN
    RAISE EXCEPTION 'foreign gen_random_bytes function already exists';
  END IF;
END
$preflight$;
CREATE ROLE cp_owner NOLOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOINHERIT NOREPLICATION NOBYPASSRLS;
CREATE ROLE cp_readonly LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOINHERIT NOREPLICATION NOBYPASSRLS;
CREATE ROLE cp_api LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOINHERIT NOREPLICATION NOBYPASSRLS;
CREATE ROLE cp_janitor LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOINHERIT NOREPLICATION NOBYPASSRLS;
CREATE ROLE cp_ingest NOLOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOINHERIT NOREPLICATION NOBYPASSRLS;
CREATE ROLE salt_rotator NOLOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOINHERIT NOREPLICATION NOBYPASSRLS;
CREATE ROLE cp_operator_cli LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOINHERIT NOREPLICATION NOBYPASSRLS;
CREATE ROLE cp_restore NOLOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOINHERIT NOREPLICATION NOBYPASSRLS;
CREATE ROLE cp_collector NOLOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOINHERIT NOREPLICATION NOBYPASSRLS;
CREATE ROLE cp_deletion_runner NOLOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOINHERIT NOREPLICATION NOBYPASSRLS;
CREATE ROLE cp_failover NOLOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOINHERIT NOREPLICATION NOBYPASSRLS;
DO $prestate$
DECLARE saved jsonb;
BEGIN
  SELECT jsonb_build_object('marker','metrilark-cp-1-03-v1','database_oid',d.oid,'schema_oid',n.oid,
    'public_temporary',EXISTS (SELECT 1 FROM aclexplode(COALESCE(d.datacl,acldefault('d',d.datdba))) a WHERE a.grantee=0 AND a.privilege_type='TEMPORARY'),
    'public_usage',EXISTS (SELECT 1 FROM aclexplode(COALESCE(n.nspacl,acldefault('n',n.nspowner))) a WHERE a.grantee=0 AND a.privilege_type='USAGE'),
    'public_create',EXISTS (SELECT 1 FROM aclexplode(COALESCE(n.nspacl,acldefault('n',n.nspowner))) a WHERE a.grantee=0 AND a.privilege_type='CREATE'),
    'pgcrypto_created',NOT EXISTS (SELECT 1 FROM pg_extension WHERE extname='pgcrypto'))
  INTO saved FROM pg_database d CROSS JOIN pg_namespace n WHERE d.datname=current_database() AND n.nspname='public';
  EXECUTE format('COMMENT ON ROLE cp_owner IS %L',saved::text);
  EXECUTE format('REVOKE TEMPORARY ON DATABASE %I FROM PUBLIC',current_database());
END
$prestate$;
REVOKE CREATE, USAGE ON SCHEMA public FROM PUBLIC;
CREATE EXTENSION IF NOT EXISTS pgcrypto WITH SCHEMA public;
DO $extension_origin$
DECLARE saved jsonb;
BEGIN
  SELECT shobj_description(oid,'pg_authid')::jsonb INTO saved FROM pg_roles WHERE rolname='cp_owner';
  saved := saved || jsonb_build_object('pgcrypto_oid',(SELECT oid FROM pg_extension WHERE extname='pgcrypto'));
  EXECUTE format('COMMENT ON ROLE cp_owner IS %L',saved::text);
END
$extension_origin$;
ALTER DEFAULT PRIVILEGES FOR ROLE cp_owner REVOKE EXECUTE ON FUNCTIONS FROM PUBLIC;
GRANT USAGE ON SCHEMA public TO cp_owner WITH GRANT OPTION;
ALTER ROLE cp_owner SET search_path = pg_catalog, public, pg_temp;
ALTER ROLE cp_owner SET log_parameter_max_length = 0;
ALTER ROLE cp_owner SET log_parameter_max_length_on_error = 0;
ALTER ROLE cp_readonly SET search_path = pg_catalog, public, pg_temp;
ALTER ROLE cp_readonly SET log_parameter_max_length = 0;
ALTER ROLE cp_readonly SET log_parameter_max_length_on_error = 0;
ALTER ROLE cp_api SET search_path = pg_catalog, public, pg_temp;
ALTER ROLE cp_api SET log_parameter_max_length = 0;
ALTER ROLE cp_api SET log_parameter_max_length_on_error = 0;
ALTER ROLE cp_janitor SET search_path = pg_catalog, public, pg_temp;
ALTER ROLE cp_janitor SET log_parameter_max_length = 0;
ALTER ROLE cp_janitor SET log_parameter_max_length_on_error = 0;
ALTER ROLE cp_ingest SET search_path = pg_catalog, public, pg_temp;
ALTER ROLE cp_ingest SET log_parameter_max_length = 0;
ALTER ROLE cp_ingest SET log_parameter_max_length_on_error = 0;
ALTER ROLE salt_rotator SET search_path = pg_catalog, public, pg_temp;
ALTER ROLE salt_rotator SET log_parameter_max_length = 0;
ALTER ROLE salt_rotator SET log_parameter_max_length_on_error = 0;
ALTER ROLE cp_operator_cli SET search_path = pg_catalog, public, pg_temp;
ALTER ROLE cp_operator_cli SET log_parameter_max_length = 0;
ALTER ROLE cp_operator_cli SET log_parameter_max_length_on_error = 0;
ALTER ROLE cp_restore SET search_path = pg_catalog, public, pg_temp;
ALTER ROLE cp_restore SET log_parameter_max_length = 0;
ALTER ROLE cp_restore SET log_parameter_max_length_on_error = 0;
ALTER ROLE cp_collector SET search_path = pg_catalog, public, pg_temp;
ALTER ROLE cp_collector SET log_parameter_max_length = 0;
ALTER ROLE cp_collector SET log_parameter_max_length_on_error = 0;
ALTER ROLE cp_deletion_runner SET search_path = pg_catalog, public, pg_temp;
ALTER ROLE cp_deletion_runner SET log_parameter_max_length = 0;
ALTER ROLE cp_deletion_runner SET log_parameter_max_length_on_error = 0;
ALTER ROLE cp_failover SET search_path = pg_catalog, public, pg_temp;
ALTER ROLE cp_failover SET log_parameter_max_length = 0;
ALTER ROLE cp_failover SET log_parameter_max_length_on_error = 0;
-- Create every product object as its fresh owner, so the migration login's
-- existing global/schema default ACLs cannot grant rights on product objects.
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

CREATE SEQUENCE public.deletion_registry_seq AS bigint MINVALUE 1 START WITH 1 INCREMENT BY 1 CACHE 1 NO CYCLE;
ALTER SEQUENCE public.deletion_registry_seq OWNER TO cp_owner;
REVOKE ALL ON SEQUENCE public.deletion_registry_seq FROM PUBLIC;
CREATE SEQUENCE public.lifecycle_seq AS bigint MINVALUE 1 START WITH 1 INCREMENT BY 1 CACHE 1 NO CYCLE;
ALTER SEQUENCE public.lifecycle_seq OWNER TO cp_owner;
REVOKE ALL ON SEQUENCE public.lifecycle_seq FROM PUBLIC;

CREATE TABLE public."user" (
  id uuid PRIMARY KEY DEFAULT uuidv7(),
  email text,
  email_canonical text UNIQUE,
  name text CHECK (length(name) <= 100),
  state text NOT NULL DEFAULT 'active' CHECK (state IN ('active','deleted')),
  deleted_at timestamptz,
  authz_version bigint NOT NULL DEFAULT 0 CHECK (authz_version >= 0),
  email_change_seq bigint NOT NULL DEFAULT 0 CHECK (email_change_seq >= 0),
  failed_streak integer NOT NULL DEFAULT 0 CHECK (failed_streak >= 0),
  trial_used_at timestamptz,
  created_at timestamptz NOT NULL DEFAULT now()
);
ALTER TABLE public."user" OWNER TO cp_owner;
ALTER TABLE public."user" ALTER COLUMN "email" SET STATISTICS 0;
ALTER TABLE public."user" ALTER COLUMN "email_canonical" SET STATISTICS 0;
ALTER TABLE public."user" ALTER COLUMN "name" SET STATISTICS 0;

CREATE TABLE public."authenticator" (
  id uuid PRIMARY KEY DEFAULT uuidv7(),
  user_id uuid NOT NULL REFERENCES public."user"(id) ON DELETE RESTRICT,
  kind text NOT NULL CHECK (kind IN ('password','totp','webauthn')),
  secret text NOT NULL,
  pepper_kid smallint NOT NULL CHECK (pepper_kid >= 0),
  disabled_at timestamptz,
  created_at timestamptz NOT NULL DEFAULT now(),
  updated_at timestamptz NOT NULL DEFAULT now()
);
ALTER TABLE public."authenticator" OWNER TO cp_owner;
ALTER TABLE public."authenticator" ALTER COLUMN "secret" SET STATISTICS 0;

CREATE TABLE public."auth_session" (
  id_hash bytea PRIMARY KEY CHECK (octet_length(id_hash) = 32),
  public_id uuid NOT NULL UNIQUE DEFAULT uuidv4(),
  user_id uuid NOT NULL REFERENCES public."user"(id) ON DELETE RESTRICT,
  created_at timestamptz NOT NULL DEFAULT now(),
  last_seen_at timestamptz NOT NULL DEFAULT now(),
  idle_expires_at timestamptz NOT NULL,
  absolute_expires_at timestamptz NOT NULL,
  auth_at timestamptz NOT NULL DEFAULT now(),
  reauth_at timestamptz NOT NULL DEFAULT now(),
  amr text[] NOT NULL DEFAULT '{}',
  aal smallint NOT NULL DEFAULT 1 CHECK (aal >= 1),
  device_label text NOT NULL,
  revoked_at timestamptz,
  revoke_reason text
);
ALTER TABLE public."auth_session" OWNER TO cp_owner;
ALTER TABLE public."auth_session" ALTER COLUMN "id_hash" SET STATISTICS 0;
ALTER TABLE public."auth_session" ALTER COLUMN "amr" SET STATISTICS 0;
ALTER TABLE public."auth_session" ALTER COLUMN "device_label" SET STATISTICS 0;

CREATE TABLE public."registration_request" (
  id uuid PRIMARY KEY DEFAULT uuidv7(),
  email text,
  email_canonical text,
  created_at timestamptz NOT NULL DEFAULT now(),
  expires_at timestamptz NOT NULL DEFAULT (now() + interval '24 hours')
);
ALTER TABLE public."registration_request" OWNER TO cp_owner;
ALTER TABLE public."registration_request" ALTER COLUMN "email" SET STATISTICS 0;
ALTER TABLE public."registration_request" ALTER COLUMN "email_canonical" SET STATISTICS 0;

CREATE TABLE public."organization" (
  id uuid PRIMARY KEY DEFAULT uuidv7(),
  name text CHECK (length(name) BETWEEN 1 AND 100),
  lifecycle_state text NOT NULL DEFAULT 'active' CHECK (lifecycle_state IN ('active','deleting.scheduled','deleting.fenced','deleting.purging','deleting.verifying','deleted')),
  created_by uuid NOT NULL REFERENCES public."user"(id) ON DELETE RESTRICT,
  created_at timestamptz NOT NULL DEFAULT now(),
  trial_started_at timestamptz,
  trial_eligible boolean NOT NULL DEFAULT false,
  unpaid_since timestamptz,
  data_kept_at timestamptz,
  deletion_requested_at timestamptz,
  fenced_at timestamptz,
  deleted_at timestamptz,
  requested_by uuid REFERENCES public."user"(id) ON DELETE RESTRICT,
  provider_customer_ref text,
  verification jsonb
);
ALTER TABLE public."organization" OWNER TO cp_owner;
ALTER TABLE public."organization" ALTER COLUMN "name" SET STATISTICS 0;
ALTER TABLE public."organization" ALTER COLUMN "provider_customer_ref" SET STATISTICS 0;
ALTER TABLE public."organization" ALTER COLUMN "verification" SET STATISTICS 0;

CREATE TABLE public."membership" (
  organization_id uuid NOT NULL REFERENCES public.organization(id) ON DELETE RESTRICT,
  user_id uuid NOT NULL REFERENCES public."user"(id) ON DELETE RESTRICT,
  role text NOT NULL CHECK (role IN ('owner','admin','viewer')),
  joined_at timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (organization_id, user_id)
);
ALTER TABLE public."membership" OWNER TO cp_owner;

CREATE TABLE public."invitation" (
  id uuid PRIMARY KEY DEFAULT uuidv7(),
  organization_id uuid NOT NULL REFERENCES public.organization(id) ON DELETE RESTRICT,
  email text,
  email_canonical text,
  role text NOT NULL CHECK (role IN ('owner','admin','viewer')),
  state text NOT NULL DEFAULT 'pending' CHECK (state IN ('pending','accepted','expired','revoked')),
  invited_by uuid NOT NULL REFERENCES public."user"(id) ON DELETE RESTRICT,
  created_at timestamptz NOT NULL DEFAULT now(),
  expires_at timestamptz NOT NULL DEFAULT (now() + interval '7 days'),
  closed_at timestamptz,
  delivery text NOT NULL DEFAULT 'queued' CHECK (delivery IN ('queued','sent','failed')),
  delivery_at timestamptz
);
ALTER TABLE public."invitation" OWNER TO cp_owner;
ALTER TABLE public."invitation" ALTER COLUMN "email" SET STATISTICS 0;
ALTER TABLE public."invitation" ALTER COLUMN "email_canonical" SET STATISTICS 0;

CREATE TABLE public."project" (
  id uuid PRIMARY KEY DEFAULT uuidv7(),
  organization_id uuid NOT NULL REFERENCES public.organization(id) ON DELETE RESTRICT,
  name text CHECK (length(name) BETWEEN 1 AND 100),
  timezone text,
  timezone_next text,
  timezone_switch_at timestamptz,
  lifecycle_state text NOT NULL DEFAULT 'active' CHECK (lifecycle_state IN ('active','deleting.scheduled','deleting.fenced','deleting.purging','deleting.verifying','deleted')),
  generation bigint NOT NULL DEFAULT 1 CHECK (generation >= 1),
  deletion_requested_at timestamptz,
  fenced_at timestamptz,
  deleted_at timestamptz,
  requested_by uuid REFERENCES public."user"(id) ON DELETE RESTRICT,
  raw_floor_date date,
  agg_floor_date date,
  verification jsonb,
  created_at timestamptz NOT NULL DEFAULT now(),
  first_analytic_date date,
  UNIQUE (id, organization_id)
);
ALTER TABLE public."project" OWNER TO cp_owner;
ALTER TABLE public."project" ALTER COLUMN "name" SET STATISTICS 0;
ALTER TABLE public."project" ALTER COLUMN "verification" SET STATISTICS 0;

CREATE TABLE public."project_settings" (
  project_id uuid PRIMARY KEY REFERENCES public.project(id) ON DELETE RESTRICT,
  config_version integer NOT NULL DEFAULT 1 CHECK (config_version >= 1),
  path_templates text[] NOT NULL DEFAULT '{}' CHECK (cardinality(path_templates) <= 50),
  property_policy text NOT NULL DEFAULT 'open' CHECK (property_policy IN ('open','allowlist')),
  property_denylist text[] NOT NULL DEFAULT '{}' CHECK (cardinality(property_denylist) <= 200),
  property_allowlist text[] NOT NULL DEFAULT '{}' CHECK (cardinality(property_allowlist) <= 100),
  deleted_property_keys text[] NOT NULL DEFAULT '{}',
  blocked_event_names text[] NOT NULL DEFAULT '{}',
  updated_at timestamptz NOT NULL DEFAULT now(),
  updated_by uuid REFERENCES public."user"(id) ON DELETE RESTRICT
);
ALTER TABLE public."project_settings" OWNER TO cp_owner;
ALTER TABLE public."project_settings" ALTER COLUMN "path_templates" SET STATISTICS 0;
ALTER TABLE public."project_settings" ALTER COLUMN "property_denylist" SET STATISTICS 0;
ALTER TABLE public."project_settings" ALTER COLUMN "property_allowlist" SET STATISTICS 0;
ALTER TABLE public."project_settings" ALTER COLUMN "deleted_property_keys" SET STATISTICS 0;
ALTER TABLE public."project_settings" ALTER COLUMN "blocked_event_names" SET STATISTICS 0;

CREATE TABLE public."project_domain" (
  project_id uuid NOT NULL REFERENCES public.project(id) ON DELETE RESTRICT,
  hostname text NOT NULL CHECK (length(hostname) BETWEEN 1 AND 253 AND hostname = lower(hostname)),
  PRIMARY KEY (project_id, hostname)
);
ALTER TABLE public."project_domain" OWNER TO cp_owner;
ALTER TABLE public."project_domain" ALTER COLUMN "hostname" SET STATISTICS 0;

CREATE TABLE public."environment" (
  id uuid PRIMARY KEY DEFAULT uuidv7(),
  project_id uuid NOT NULL REFERENCES public.project(id) ON DELETE RESTRICT,
  kind text NOT NULL CHECK (kind IN ('production','staging')),
  hostname_filter_enabled boolean NOT NULL,
  created_at timestamptz NOT NULL DEFAULT now(),
  UNIQUE (project_id, kind),
  UNIQUE (id, project_id)
);
ALTER TABLE public."environment" OWNER TO cp_owner;

CREATE TABLE public."public_identifier" (
  id uuid PRIMARY KEY DEFAULT uuidv7(),
  environment_id uuid NOT NULL REFERENCES public.environment(id) ON DELETE RESTRICT,
  value text NOT NULL UNIQUE CHECK (value ~ '^mlk_(prod|stg)_pk_[0-9a-hjkmnp-tv-z]{33}$'),
  created_at timestamptz NOT NULL DEFAULT now(),
  rotated_at timestamptz,
  valid_until timestamptz,
  suspended_at timestamptz,
  revoked_at timestamptz,
  revoke_reason text CHECK (revoke_reason IN ('user','project_deletion','organization_deletion'))
);
ALTER TABLE public."public_identifier" OWNER TO cp_owner;
ALTER TABLE public."public_identifier" ALTER COLUMN "value" SET STATISTICS 0;

CREATE TABLE public."backend_key" (
  id uuid PRIMARY KEY DEFAULT uuidv7(),
  environment_id uuid NOT NULL REFERENCES public.environment(id) ON DELETE RESTRICT,
  name text CHECK (length(name) BETWEEN 1 AND 60),
  prefix text NOT NULL CHECK (prefix IN ('mlk_prod_sk_','mlk_stg_sk_')),
  secret_hash bytea NOT NULL UNIQUE CHECK (octet_length(secret_hash) = 32),
  scopes text[] NOT NULL DEFAULT '{ingest:write}' CHECK (scopes = ARRAY['ingest:write']::text[]),
  display_suffix text NOT NULL CHECK (length(display_suffix) = 4),
  created_at timestamptz NOT NULL DEFAULT now(),
  created_by uuid REFERENCES public."user"(id) ON DELETE RESTRICT,
  expires_at timestamptz,
  last_used_at timestamptz,
  browser_use_seen_at timestamptz,
  suspended_at timestamptz,
  revoked_at timestamptz,
  revoke_reason text CHECK (revoke_reason IN ('user','project_deletion','organization_deletion'))
);
ALTER TABLE public."backend_key" OWNER TO cp_owner;
ALTER TABLE public."backend_key" ALTER COLUMN "name" SET STATISTICS 0;
ALTER TABLE public."backend_key" ALTER COLUMN "secret_hash" SET STATISTICS 0;
ALTER TABLE public."backend_key" ALTER COLUMN "scopes" SET STATISTICS 0;
ALTER TABLE public."backend_key" ALTER COLUMN "display_suffix" SET STATISTICS 0;

CREATE TABLE public."audit_event" (
  id uuid PRIMARY KEY DEFAULT uuidv7(),
  at timestamptz NOT NULL DEFAULT now(),
  actor_kind text NOT NULL CHECK (actor_kind IN ('user','system','operator','provider')),
  actor_user_id uuid REFERENCES public."user"(id) ON DELETE RESTRICT,
  target_type text NOT NULL,
  target_id uuid,
  details jsonb NOT NULL DEFAULT '{}' CHECK (jsonb_typeof(details) = 'object'),
  organization_id uuid NOT NULL REFERENCES public.organization(id) ON DELETE RESTRICT,
  action text NOT NULL CHECK (action IN ('member.invited', 'invitation.resent', 'invitation.revoked', 'invitation.accepted', 'member.role_changed', 'member.removed', 'ownership.transferred', 'organization.created', 'organization.renamed', 'project.created', 'project.updated', 'environment.hostname_filter_changed', 'key.created', 'key.revoked', 'public_id.rotated', 'export.requested', 'export.downloaded', 'project.deletion_requested', 'project.deletion_cancelled', 'project.deletion_fenced', 'project.deleted', 'organization.deletion_requested', 'organization.deletion_cancelled', 'organization.deletion_fenced', 'organization.deleted', 'organization.data_kept', 'organization.auto_deletion_scheduled', 'property.deletion_requested', 'property.purged', 'subscription.state_changed', 'subscription.plan_changed', 'subscription.cancel_scheduled', 'subscription.resumed', 'usage.credit_granted', 'operator.break_glass_deletion', 'operator.deletion_cancelled', 'operator.owner_assigned'))
);
ALTER TABLE public."audit_event" OWNER TO cp_owner;
ALTER TABLE public."audit_event" ALTER COLUMN "target_type" SET STATISTICS 0;
ALTER TABLE public."audit_event" ALTER COLUMN "details" SET STATISTICS 0;

CREATE TABLE public."account_event" (
  id uuid PRIMARY KEY DEFAULT uuidv7(),
  user_id uuid NOT NULL REFERENCES public."user"(id) ON DELETE RESTRICT,
  at timestamptz NOT NULL DEFAULT now(),
  hour_utc timestamptz NOT NULL,
  action text NOT NULL CHECK (action IN ('login.succeeded', 'login.failed', 'logout', 'session.revoked', 'sessions.revoked_others', 'password.changed', 'password.disabled', 'email.changed', 'recovery.completed', 'reauth.succeeded', 'reauth.failed')),
  details jsonb NOT NULL DEFAULT '{}' CHECK (jsonb_typeof(details) = 'object'),
  count bigint NOT NULL DEFAULT 1 CHECK (count >= 0),
  first_at timestamptz NOT NULL DEFAULT now(),
  last_at timestamptz NOT NULL DEFAULT now()
);
ALTER TABLE public."account_event" OWNER TO cp_owner;
ALTER TABLE public."account_event" ALTER COLUMN "details" SET STATISTICS 0;

CREATE TABLE public."operator_event" (
  id uuid PRIMARY KEY DEFAULT uuidv7(),
  at timestamptz NOT NULL DEFAULT now(),
  actor_kind text NOT NULL CHECK (actor_kind IN ('user','system','operator','provider')),
  actor_user_id uuid REFERENCES public."user"(id) ON DELETE RESTRICT,
  target_type text NOT NULL,
  target_id uuid,
  details jsonb NOT NULL DEFAULT '{}' CHECK (jsonb_typeof(details) = 'object'),
  action text NOT NULL CHECK (action IN ('auth.revoke_user', 'auth.revoke_all', 'auth.expire_tokens', 'email.unsuppress', 'registry.reconcile', 'restore.run', 'lifecycle.cancel', 'deletion.break_glass', 'owner.assign', 'usage.credit', 'usage.correction', 'ledger.gap', 'ledger.expire', 'ledger.set_epoch', 'salt.break_glass', 'failover.run', 'journal.maint_resume'))
);
ALTER TABLE public."operator_event" OWNER TO cp_owner;
ALTER TABLE public."operator_event" ALTER COLUMN "target_type" SET STATISTICS 0;
ALTER TABLE public."operator_event" ALTER COLUMN "details" SET STATISTICS 0;

CREATE UNLOGGED TABLE public."visitor_salt" (
  timezone text NOT NULL,
  local_date date NOT NULL,
  salt bytea NOT NULL DEFAULT public.gen_random_bytes(32) CHECK (octet_length(salt) = 32),
  created_at timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (timezone, local_date)
);
ALTER TABLE public."visitor_salt" OWNER TO cp_owner;
ALTER TABLE public."visitor_salt" ALTER COLUMN "salt" SET STATISTICS 0;

CREATE TABLE public."deletion_registry" (
  registry_seq bigint PRIMARY KEY CHECK (registry_seq >= 1),
  kind text NOT NULL CHECK (kind IN ('project','organization','property_key','user')),
  organization_id uuid,
  project_id uuid,
  user_id uuid,
  up_to_generation bigint CHECK (up_to_generation >= 1),
  key_name text,
  id uuid NOT NULL UNIQUE,
  fenced_at timestamptz NOT NULL DEFAULT now(),
  CHECK ((kind = 'organization' AND organization_id IS NOT NULL AND project_id IS NULL AND user_id IS NULL AND key_name IS NULL) OR (kind = 'project' AND organization_id IS NOT NULL AND project_id IS NOT NULL AND user_id IS NULL AND key_name IS NULL) OR (kind = 'property_key' AND organization_id IS NOT NULL AND project_id IS NOT NULL AND user_id IS NULL AND key_name IS NOT NULL) OR (kind = 'user' AND user_id IS NOT NULL AND organization_id IS NULL AND project_id IS NULL AND key_name IS NULL))
);
ALTER TABLE public."deletion_registry" OWNER TO cp_owner;
ALTER TABLE public."deletion_registry" ALTER COLUMN "key_name" SET STATISTICS 0;

CREATE TABLE public."registry_hold" (
  registry_seq bigint PRIMARY KEY CHECK (registry_seq >= 1),
  kind text NOT NULL CHECK (kind IN ('project','organization','property_key','user')),
  organization_id uuid,
  project_id uuid,
  user_id uuid,
  up_to_generation bigint CHECK (up_to_generation >= 1),
  key_name text,
  held_at timestamptz NOT NULL DEFAULT now(),
  confirmed_at timestamptz,
  voided_at timestamptz,
  CHECK ((kind = 'organization' AND organization_id IS NOT NULL AND project_id IS NULL AND user_id IS NULL AND key_name IS NULL) OR (kind = 'project' AND organization_id IS NOT NULL AND project_id IS NOT NULL AND user_id IS NULL AND key_name IS NULL) OR (kind = 'property_key' AND organization_id IS NOT NULL AND project_id IS NOT NULL AND user_id IS NULL AND key_name IS NOT NULL) OR (kind = 'user' AND user_id IS NOT NULL AND organization_id IS NULL AND project_id IS NULL AND key_name IS NULL)),
  CHECK (confirmed_at IS NULL OR voided_at IS NULL)
);
ALTER TABLE public."registry_hold" OWNER TO cp_owner;
ALTER TABLE public."registry_hold" ALTER COLUMN "key_name" SET STATISTICS 0;

CREATE TABLE public."deletion_job" (
  id uuid PRIMARY KEY DEFAULT uuidv7(),
  kind text NOT NULL CHECK (kind IN ('project','organization','property_keys')),
  organization_id uuid NOT NULL REFERENCES public.organization(id) ON DELETE RESTRICT,
  project_id uuid REFERENCES public.project(id) ON DELETE RESTRICT,
  property_keys text[],
  state text NOT NULL CHECK (state IN ('deleting.scheduled','deleting.fenced','deleting.purging','deleting.verifying','deleted','cancelled')),
  lifecycle_seq bigint NOT NULL CHECK (lifecycle_seq >= 1),
  cancel_pending_at timestamptz,
  requested_at timestamptz NOT NULL DEFAULT now(),
  requested_by uuid REFERENCES public."user"(id) ON DELETE RESTRICT,
  purge_after timestamptz NOT NULL,
  fenced_at timestamptz,
  fence_acked_at timestamptz,
  purged_at timestamptz,
  completed_at timestamptz,
  attempts integer NOT NULL DEFAULT 0 CHECK (attempts >= 0),
  last_error text,
  verification jsonb,
  subscription_cancel_by_deletion boolean NOT NULL DEFAULT false,
  notify_user_ids uuid[],
  target_name text,
  CHECK ((kind = 'organization' AND project_id IS NULL AND property_keys IS NULL) OR (kind = 'project' AND project_id IS NOT NULL AND property_keys IS NULL) OR (kind = 'property_keys' AND project_id IS NOT NULL AND property_keys IS NOT NULL AND cardinality(property_keys) BETWEEN 1 AND 20 AND state <> 'deleting.scheduled')),
  CHECK (kind = 'organization' OR NOT subscription_cancel_by_deletion),
  FOREIGN KEY (project_id, organization_id) REFERENCES public.project(id, organization_id) ON DELETE RESTRICT
);
ALTER TABLE public."deletion_job" OWNER TO cp_owner;
ALTER TABLE public."deletion_job" ALTER COLUMN "property_keys" SET STATISTICS 0;
ALTER TABLE public."deletion_job" ALTER COLUMN "last_error" SET STATISTICS 0;
ALTER TABLE public."deletion_job" ALTER COLUMN "verification" SET STATISTICS 0;
ALTER TABLE public."deletion_job" ALTER COLUMN "notify_user_ids" SET STATISTICS 0;
ALTER TABLE public."deletion_job" ALTER COLUMN "target_name" SET STATISTICS 0;

CREATE TABLE public."lifecycle_event" (
  lifecycle_seq bigint PRIMARY KEY CHECK (lifecycle_seq >= 1),
  target_kind text NOT NULL CHECK (target_kind IN ('project','organization','property_keys','user')),
  target_id uuid NOT NULL,
  deletion_job_id uuid REFERENCES public.deletion_job(id) ON DELETE RESTRICT,
  event text NOT NULL CHECK (event IN ('scheduled','cancelled','deleted')),
  at timestamptz NOT NULL DEFAULT now()
);
ALTER TABLE public."lifecycle_event" OWNER TO cp_owner;

CREATE TABLE public."registry_copy_outbox" (
  id uuid PRIMARY KEY DEFAULT uuidv7(),
  registry_seq bigint REFERENCES public.deletion_registry(registry_seq) ON DELETE RESTRICT,
  lifecycle_seq bigint REFERENCES public.lifecycle_event(lifecycle_seq) ON DELETE RESTRICT,
  created_at timestamptz NOT NULL DEFAULT now(),
  CHECK (num_nonnulls(registry_seq, lifecycle_seq) = 1),
  UNIQUE (registry_seq),
  UNIQUE (lifecycle_seq)
);
ALTER TABLE public."registry_copy_outbox" OWNER TO cp_owner;

CREATE TABLE public."notification_outbox" (
  id uuid PRIMARY KEY DEFAULT uuidv7(),
  kind text NOT NULL,
  user_id uuid REFERENCES public."user"(id) ON DELETE RESTRICT,
  invitation_id uuid REFERENCES public.invitation(id) ON DELETE RESTRICT,
  registration_request_id uuid REFERENCES public.registration_request(id) ON DELETE RESTRICT,
  organization_id uuid REFERENCES public.organization(id) ON DELETE RESTRICT,
  project_id uuid REFERENCES public.project(id) ON DELETE RESTRICT,
  deletion_job_id uuid REFERENCES public.deletion_job(id) ON DELETE RESTRICT,
  email_change_seq bigint CHECK (email_change_seq >= 0),
  recipient text,
  recipient_limit_hmac bytea NOT NULL CHECK (octet_length(recipient_limit_hmac) = 32),
  state text NOT NULL DEFAULT 'pending' CHECK (state IN ('pending','deferred','sending','sent','failed','cancelled')),
  attempts smallint NOT NULL DEFAULT 0 CHECK (attempts BETWEEN 0 AND 5),
  created_at timestamptz NOT NULL DEFAULT now(),
  sent_at timestamptz,
  terminal_at timestamptz,
  smtp_code smallint,
  CHECK (num_nonnulls(user_id, invitation_id, registration_request_id) = 1),
  CHECK (recipient IS NULL OR registration_request_id IS NOT NULL OR invitation_id IS NOT NULL OR kind IN ('account.deleted','email_change.confirm','email_change.taken','email_change.notice')),
  FOREIGN KEY (project_id, organization_id) REFERENCES public.project(id, organization_id) ON DELETE RESTRICT
);
ALTER TABLE public."notification_outbox" OWNER TO cp_owner;
ALTER TABLE public."notification_outbox" ALTER COLUMN "recipient" SET STATISTICS 0;
ALTER TABLE public."notification_outbox" ALTER COLUMN "recipient_limit_hmac" SET STATISTICS 0;

CREATE TABLE public."one_time_token" (
  id uuid PRIMARY KEY DEFAULT uuidv7(),
  kind text NOT NULL CHECK (kind IN ('invitation','recovery','registration','email_change')),
  user_id uuid REFERENCES public."user"(id) ON DELETE RESTRICT,
  invitation_id uuid REFERENCES public.invitation(id) ON DELETE RESTRICT,
  registration_request_id uuid REFERENCES public.registration_request(id) ON DELETE RESTRICT,
  token_hash bytea NOT NULL UNIQUE CHECK (octet_length(token_hash) = 32),
  expires_at timestamptz NOT NULL,
  consumed_at timestamptz,
  created_at timestamptz NOT NULL DEFAULT now(),
  new_email text,
  new_email_canonical text,
  email_change_seq bigint CHECK (email_change_seq >= 0),
  outbox_id uuid REFERENCES public.notification_outbox(id) ON DELETE SET NULL,
  CHECK (num_nonnulls(user_id, invitation_id, registration_request_id) = 1),
  CHECK (kind = 'email_change' OR (new_email IS NULL AND new_email_canonical IS NULL AND email_change_seq IS NULL))
);
ALTER TABLE public."one_time_token" OWNER TO cp_owner;
ALTER TABLE public."one_time_token" ALTER COLUMN "token_hash" SET STATISTICS 0;
ALTER TABLE public."one_time_token" ALTER COLUMN "new_email" SET STATISTICS 0;
ALTER TABLE public."one_time_token" ALTER COLUMN "new_email_canonical" SET STATISTICS 0;

CREATE TABLE public."property_key_registry" (
  project_id uuid NOT NULL REFERENCES public.project(id) ON DELETE RESTRICT,
  key text NOT NULL,
  status text NOT NULL CHECK (status IN ('allowed','pending_approval','denied','auto_denied','excluded','deleted')),
  value_types text[] NOT NULL DEFAULT '{}',
  events_7d bigint NOT NULL DEFAULT 0 CHECK (events_7d >= 0),
  max_daily_cardinality bigint NOT NULL DEFAULT 0 CHECK (max_daily_cardinality >= 0),
  probable_identifier boolean NOT NULL DEFAULT false,
  high_cardinality boolean NOT NULL DEFAULT false,
  redacted_values_7d bigint NOT NULL DEFAULT 0 CHECK (redacted_values_7d >= 0),
  first_seen_on date NOT NULL,
  last_seen_on date NOT NULL,
  PRIMARY KEY (project_id, key)
);
ALTER TABLE public."property_key_registry" OWNER TO cp_owner;
ALTER TABLE public."property_key_registry" ALTER COLUMN "key" SET STATISTICS 0;
ALTER TABLE public."property_key_registry" ALTER COLUMN "value_types" SET STATISTICS 0;

CREATE TABLE public."export" (
  id uuid PRIMARY KEY DEFAULT uuidv7(),
  organization_id uuid NOT NULL REFERENCES public.organization(id) ON DELETE RESTRICT,
  project_id uuid NOT NULL REFERENCES public.project(id) ON DELETE RESTRICT,
  generation bigint NOT NULL CHECK (generation >= 1),
  requested_by uuid NOT NULL REFERENCES public."user"(id) ON DELETE RESTRICT,
  state text NOT NULL DEFAULT 'queued' CHECK (state IN ('queued','running','ready','failed','expired')),
  request jsonb NOT NULL,
  object_key text,
  enc_identity bytea,
  plaintext_size bigint CHECK (plaintext_size >= 0),
  size_bytes bigint CHECK (size_bytes >= 0),
  error_code text CHECK (error_code IN ('timeout','property_deleted','account_deleted','entity_deleted','internal_error')),
  created_at timestamptz NOT NULL DEFAULT now(),
  finished_at timestamptz,
  expires_at timestamptz,
  CHECK (state <> 'ready' OR enc_identity IS NOT NULL),
  FOREIGN KEY (project_id, organization_id) REFERENCES public.project(id, organization_id) ON DELETE RESTRICT
);
ALTER TABLE public."export" OWNER TO cp_owner;
ALTER TABLE public."export" ALTER COLUMN "request" SET STATISTICS 0;
ALTER TABLE public."export" ALTER COLUMN "object_key" SET STATISTICS 0;
ALTER TABLE public."export" ALTER COLUMN "enc_identity" SET STATISTICS 0;
ALTER TABLE public."export" ALTER COLUMN "error_code" SET STATISTICS 0;

CREATE TABLE public."frozen_day_digest" (
  project_id uuid NOT NULL REFERENCES public.project(id) ON DELETE RESTRICT,
  environment_id uuid NOT NULL REFERENCES public.environment(id) ON DELETE RESTRICT,
  analytic_date date NOT NULL,
  metrics_v smallint NOT NULL CHECK (metrics_v >= 1),
  visitors bigint NOT NULL CHECK (visitors >= 0),
  visits bigint NOT NULL CHECK (visits >= 0),
  pageviews bigint NOT NULL CHECK (pageviews >= 0),
  events bigint NOT NULL CHECK (events >= 0),
  dim_hash bytea NOT NULL CHECK (octet_length(dim_hash) = 32),
  frozen_at timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (project_id, environment_id, analytic_date),
  FOREIGN KEY (environment_id, project_id) REFERENCES public.environment(id, project_id) ON DELETE RESTRICT
);
ALTER TABLE public."frozen_day_digest" OWNER TO cp_owner;
ALTER TABLE public."frozen_day_digest" ALTER COLUMN "dim_hash" SET STATISTICS 0;

CREATE TABLE public."data_gaps" (
  id uuid PRIMARY KEY DEFAULT uuidv7(),
  project_id uuid NOT NULL REFERENCES public.project(id) ON DELETE RESTRICT,
  environment_id uuid NOT NULL REFERENCES public.environment(id) ON DELETE RESTRICT,
  from_ts timestamptz NOT NULL,
  to_ts timestamptz NOT NULL,
  reason text NOT NULL CHECK (reason IN ('restore_backup_older_than_replay','journal_new_epoch')),
  created_at timestamptz NOT NULL DEFAULT now(),
  CHECK (from_ts < to_ts),
  FOREIGN KEY (environment_id, project_id) REFERENCES public.environment(id, project_id) ON DELETE RESTRICT
);
ALTER TABLE public."data_gaps" OWNER TO cp_owner;

CREATE TABLE public."maintenance_pause" (
  job text PRIMARY KEY CHECK (job IN ('retention','deletion_runner','billing_timers','reports','all')),
  paused_at timestamptz NOT NULL DEFAULT now(),
  reason text NOT NULL,
  actor text NOT NULL DEFAULT session_user
);
ALTER TABLE public."maintenance_pause" OWNER TO cp_owner;
CREATE UNIQUE INDEX authenticator_password ON public."authenticator" (user_id) WHERE kind = 'password';
CREATE INDEX auth_session_user ON public."auth_session" (user_id);
CREATE INDEX membership_user ON public."membership" (user_id);
CREATE UNIQUE INDEX invitation_pending ON public."invitation" (organization_id, email_canonical) WHERE state = 'pending';
CREATE INDEX project_organization_created ON public."project" (organization_id, created_at);
CREATE UNIQUE INDEX public_identifier_current ON public."public_identifier" (environment_id) WHERE rotated_at IS NULL;
CREATE INDEX audit_event_cursor ON public."audit_event" (organization_id, at, id);
CREATE UNIQUE INDEX account_event_failed_hour ON public."account_event" (user_id, action, hour_utc) WHERE action IN ('login.failed','reauth.failed');
CREATE INDEX notification_recipient_budget ON public."notification_outbox" (recipient_limit_hmac, created_at);
CREATE INDEX notification_send ON public."notification_outbox" (state, created_at);
CREATE INDEX notification_registration ON public."notification_outbox" (registration_request_id, id);
CREATE INDEX notification_email_change_budget ON public."notification_outbox" (user_id, kind, created_at) WHERE kind = 'email_change.confirm';
CREATE UNIQUE INDEX deletion_job_active ON public."deletion_job" (kind, organization_id, project_id) NULLS NOT DISTINCT WHERE kind IN ('project','organization') AND state NOT IN ('deleted','cancelled');

CREATE VIEW public.ingest_environment WITH (security_barrier=true) AS
SELECT id, project_id, kind, hostname_filter_enabled FROM public.environment;
ALTER VIEW public.ingest_environment OWNER TO cp_owner;
CREATE VIEW public.ingest_project WITH (security_barrier=true) AS
SELECT p.id AS project_id, p.organization_id, p.generation,
 CASE WHEN EXISTS (SELECT 1 FROM public.registry_hold h
   WHERE h.confirmed_at IS NULL AND h.voided_at IS NULL
     AND ((h.kind='project' AND h.project_id=p.id) OR (h.kind='organization' AND h.organization_id=p.organization_id)))
   THEN 'deleting.fenced' ELSE p.lifecycle_state END AS lifecycle_state,
 p.timezone, p.timezone_next, p.timezone_switch_at, s.config_version, s.path_templates,
 s.property_policy, s.property_denylist, s.property_allowlist, s.deleted_property_keys, s.blocked_event_names,
 ARRAY(SELECT d.hostname FROM public.project_domain d WHERE d.project_id=p.id ORDER BY d.hostname) AS domains
FROM public.project p JOIN public.project_settings s ON s.project_id=p.id;
ALTER VIEW public.ingest_project OWNER TO cp_owner;

ALTER TABLE public.auth_session ALTER COLUMN revoke_reason SET STATISTICS 0;
ALTER TABLE public.maintenance_pause ALTER COLUMN reason SET STATISTICS 0;
ALTER TABLE public.maintenance_pause ALTER COLUMN actor SET STATISTICS 0;
ALTER TABLE public.notification_outbox ALTER COLUMN kind SET STATISTICS 0;

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
