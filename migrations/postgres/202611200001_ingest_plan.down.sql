GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;
DROP TRIGGER IF EXISTS organization_trial_version ON public.organization;
DROP TRIGGER IF EXISTS project_materialize_timezone ON public.project;
DROP FUNCTION IF EXISTS public.organization_trial_version();
DROP FUNCTION IF EXISTS public.project_materialize_timezone();
DROP VIEW IF EXISTS public.organization_plan_view;
DROP VIEW IF EXISTS public.ingest_project;
DROP VIEW IF EXISTS public.ingest_environment;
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
ALTER TABLE public.environment DROP CONSTRAINT IF EXISTS environment_pause_together;
ALTER TABLE public.environment DROP CONSTRAINT IF EXISTS environment_pause_reason_check;
ALTER TABLE public.environment
  DROP COLUMN IF EXISTS ingest_paused_at,
  DROP COLUMN IF EXISTS ingest_pause_reason,
  DROP COLUMN IF EXISTS paused_by;
ALTER TABLE public.project
  DROP COLUMN IF EXISTS timezone_floor_date,
  DROP COLUMN IF EXISTS timezone_floor_day_start,
  DROP COLUMN IF EXISTS timezone_effective_at;
DROP TABLE IF EXISTS public.plan_version;
DROP TABLE IF EXISTS public.plan;
REVOKE ALL ON TABLE public.backend_key FROM cp_ingest;
REVOKE ALL ON TABLE public.public_identifier FROM cp_ingest;
REVOKE ALL ON TABLE public.visitor_salt FROM cp_ingest;
REVOKE ALL ON TABLE public.visitor_salt FROM salt_rotator;
REVOKE EXECUTE ON FUNCTION public.backend_key_touch(uuid, boolean) FROM cp_ingest;
REVOKE USAGE ON SCHEMA public FROM cp_ingest;
REVOKE USAGE ON SCHEMA public FROM salt_rotator;
RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
ALTER ROLE cp_ingest NOLOGIN;
ALTER ROLE salt_rotator NOLOGIN;
