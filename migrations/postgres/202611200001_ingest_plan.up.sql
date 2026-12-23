-- 2-02: plan catalog, initial plan_version, organization_plan_view, timezone floor,
-- environment pause, and LOGIN for cp_ingest and salt_rotator.
-- Applied 1-03 migrations stay untouched. cp_deletion_runner stays NOLOGIN
-- with no grants; its pause-column UPDATE is 4-06.
ALTER ROLE cp_ingest LOGIN;
ALTER ROLE salt_rotator LOGIN;

GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

CREATE TABLE public.plan (
  id text PRIMARY KEY,
  name text NOT NULL,
  included_events bigint,
  stop_point_pct integer,
  trusted_stop_pct integer,
  tolerance bigint,
  staging_limit bigint,
  self_serve boolean NOT NULL,
  created_at timestamptz NOT NULL DEFAULT now(),
  CHECK (id <> 'free'),
  CHECK (id <> 'internal' OR (included_events IS NULL AND stop_point_pct IS NULL AND trusted_stop_pct IS NULL AND tolerance IS NULL AND staging_limit IS NULL AND self_serve = false)),
  CHECK (id <> 'trial' OR (included_events = 100000 AND stop_point_pct = 100 AND trusted_stop_pct IS NULL AND tolerance = 4000 AND staging_limit = 10000 AND self_serve = true))
);
ALTER TABLE public.plan OWNER TO cp_owner;
ALTER TABLE public.plan ALTER COLUMN id SET STATISTICS 0;
ALTER TABLE public.plan ALTER COLUMN name SET STATISTICS 0;
REVOKE ALL ON TABLE public.plan FROM PUBLIC;

INSERT INTO public.plan (id, name, included_events, stop_point_pct, trusted_stop_pct, tolerance, staging_limit, self_serve)
VALUES
  ('trial', 'trial', 100000, 100, NULL, 4000, 10000, true),
  ('internal', 'internal', NULL, NULL, NULL, NULL, NULL, false);

CREATE TABLE public.plan_version (
  organization_id uuid NOT NULL REFERENCES public.organization (id) ON DELETE RESTRICT,
  version integer NOT NULL CHECK (version >= 1),
  effective_from timestamptz NOT NULL,
  limits_effective_at timestamptz NOT NULL,
  plan_id text NOT NULL REFERENCES public.plan (id),
  included_events bigint,
  stop_point_pct integer,
  trusted_stop_pct integer,
  tolerance bigint,
  staging_limit bigint,
  created_at timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (organization_id, version),
  CHECK (effective_from = date_trunc('hour', effective_from)),
  CHECK (
    (plan_id = 'internal' AND included_events IS NULL AND stop_point_pct IS NULL AND tolerance IS NULL AND staging_limit IS NULL)
    OR (plan_id <> 'internal' AND included_events IS NOT NULL AND stop_point_pct IS NOT NULL AND tolerance IS NOT NULL AND staging_limit IS NOT NULL)
  )
);
ALTER TABLE public.plan_version OWNER TO cp_owner;
ALTER TABLE public.plan_version ALTER COLUMN plan_id SET STATISTICS 0;
REVOKE ALL ON TABLE public.plan_version FROM PUBLIC;
CREATE INDEX plan_version_effective ON public.plan_version (organization_id, effective_from);

CREATE FUNCTION public.organization_trial_version() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
BEGIN
  IF NEW.trial_started_at IS NULL OR OLD.trial_started_at IS NOT NULL THEN
    RETURN NEW;
  END IF;
  IF NEW.trial_started_at <> date_trunc('hour', NEW.trial_started_at) THEN
    RAISE EXCEPTION USING ERRCODE = '23514', MESSAGE = 'trial start is not hour aligned';
  END IF;
  INSERT INTO public.plan_version (organization_id, version, effective_from, limits_effective_at, plan_id, included_events, stop_point_pct, trusted_stop_pct, tolerance, staging_limit)
  SELECT NEW.id, 1, NEW.trial_started_at, NEW.trial_started_at, plan.id, plan.included_events, plan.stop_point_pct, plan.trusted_stop_pct, plan.tolerance, plan.staging_limit
  FROM public.plan
  WHERE plan.id = 'trial';
  IF NOT FOUND THEN
    RAISE EXCEPTION USING ERRCODE = 'P0001', MESSAGE = 'trial plan catalog row is missing';
  END IF;
  RETURN NEW;
END
$function$;
ALTER FUNCTION public.organization_trial_version() OWNER TO cp_owner;
REVOKE ALL ON FUNCTION public.organization_trial_version() FROM PUBLIC;

CREATE TRIGGER organization_trial_version
AFTER UPDATE OF trial_started_at ON public.organization
FOR EACH ROW EXECUTE FUNCTION public.organization_trial_version();

INSERT INTO public.plan_version (
  organization_id, version, effective_from, limits_effective_at, plan_id,
  included_events, stop_point_pct, trusted_stop_pct, tolerance, staging_limit
)
SELECT o.id, 1, o.trial_started_at, o.trial_started_at, p.id,
       p.included_events, p.stop_point_pct, p.trusted_stop_pct, p.tolerance, p.staging_limit
FROM public.organization o
JOIN public.plan p ON p.id = 'trial'
WHERE o.trial_started_at IS NOT NULL
  AND NOT EXISTS (SELECT 1 FROM public.plan_version v WHERE v.organization_id = o.id);

DO $trial_backfill$
BEGIN
  IF EXISTS (
    SELECT 1 FROM public.organization o
    WHERE o.trial_started_at IS NOT NULL
      AND NOT EXISTS (
        SELECT 1 FROM public.plan_version v
        WHERE v.organization_id = o.id AND v.version = 1
          AND v.effective_from = o.trial_started_at
          AND v.limits_effective_at = o.trial_started_at
      )
  ) THEN
    RAISE EXCEPTION USING ERRCODE = '23514', MESSAGE = 'trial start has no hour-aligned plan_version';
  END IF;
END
$trial_backfill$;

ALTER TABLE public.project
  ADD COLUMN timezone_floor_date date,
  ADD COLUMN timezone_floor_day_start timestamptz,
  ADD COLUMN timezone_effective_at timestamptz;

CREATE FUNCTION public.project_materialize_timezone() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
BEGIN
  IF OLD.timezone_switch_at IS NULL OR OLD.timezone_switch_at > now() OR OLD.timezone IS NULL OR OLD.timezone_next IS NULL THEN
    RETURN NEW;
  END IF;
  IF OLD.timezone_floor_date IS NULL OR (OLD.timezone_switch_at AT TIME ZONE OLD.timezone)::date > OLD.timezone_floor_date THEN
    NEW.timezone_floor_date := (OLD.timezone_switch_at AT TIME ZONE OLD.timezone)::date;
    NEW.timezone_floor_day_start := OLD.timezone_switch_at;
  END IF;
  NEW.timezone := OLD.timezone_next;
  NEW.timezone_effective_at := OLD.timezone_switch_at;
  RETURN NEW;
END
$function$;
ALTER FUNCTION public.project_materialize_timezone() OWNER TO cp_owner;
REVOKE ALL ON FUNCTION public.project_materialize_timezone() FROM PUBLIC;

CREATE TRIGGER project_materialize_timezone
BEFORE UPDATE OF timezone, timezone_next, timezone_switch_at ON public.project
FOR EACH ROW EXECUTE FUNCTION public.project_materialize_timezone();

ALTER TABLE public.environment
  ADD COLUMN ingest_paused_at timestamptz,
  ADD COLUMN ingest_pause_reason text,
  ADD COLUMN paused_by uuid,
  ADD CONSTRAINT environment_pause_together CHECK (
    (ingest_paused_at IS NULL AND ingest_pause_reason IS NULL AND paused_by IS NULL)
    OR (ingest_paused_at IS NOT NULL AND ingest_pause_reason IS NOT NULL AND paused_by IS NOT NULL)
  ),
  ADD CONSTRAINT environment_pause_reason_check CHECK (
    ingest_pause_reason IS NULL OR ingest_pause_reason IN ('abuse', 'incident', 'maintenance')
  );
ALTER TABLE public.environment ALTER COLUMN ingest_pause_reason SET STATISTICS 0;

CREATE OR REPLACE VIEW public.ingest_environment WITH (security_barrier=true) AS
SELECT id, project_id, kind, hostname_filter_enabled, ingest_paused_at FROM public.environment;
ALTER VIEW public.ingest_environment OWNER TO cp_owner;

CREATE OR REPLACE VIEW public.ingest_project WITH (security_barrier=true) AS
SELECT p.id AS project_id, p.organization_id, p.generation,
 CASE WHEN EXISTS (SELECT 1 FROM public.registry_hold h
   WHERE h.confirmed_at IS NULL AND h.voided_at IS NULL
     AND ((h.kind='project' AND h.project_id=p.id) OR (h.kind='organization' AND h.organization_id=p.organization_id)))
   THEN 'deleting.fenced' ELSE p.lifecycle_state END AS lifecycle_state,
 p.timezone, p.timezone_next, p.timezone_switch_at, s.config_version, s.path_templates,
 s.property_policy, s.property_denylist, s.property_allowlist, s.deleted_property_keys, s.blocked_event_names,
 ARRAY(SELECT d.hostname FROM public.project_domain d WHERE d.project_id=p.id ORDER BY d.hostname) AS domains,
 p.timezone_floor_date, p.timezone_floor_day_start, p.timezone_effective_at,
 COALESCE((SELECT jsonb_agg(jsonb_build_object('environment_id', e.id, 'ingest_paused_at', e.ingest_paused_at) ORDER BY e.id) FROM public.environment e WHERE e.project_id=p.id), '[]'::jsonb) AS environment_pauses
FROM public.project p JOIN public.project_settings s ON s.project_id=p.id;
ALTER VIEW public.ingest_project OWNER TO cp_owner;

CREATE VIEW public.organization_plan_view WITH (security_barrier=true) AS
WITH org_hold AS (
  SELECT h.organization_id, min(h.held_at) AS held_at
  FROM public.registry_hold h
  WHERE h.kind = 'organization' AND h.confirmed_at IS NULL AND h.voided_at IS NULL
  GROUP BY h.organization_id
)
SELECT
  o.id AS organization_id,
  v.plan_id AS plan_kind,
  o.trial_eligible,
  (hold.organization_id IS NOT NULL) AS organization_hold,
  v.version,
  v.effective_from,
  v.limits_effective_at,
  v.included_events,
  v.stop_point_pct,
  v.trusted_stop_pct,
  v.tolerance,
  v.staging_limit,
  CASE
    WHEN current.current_version AND v.plan_id = 'trial' AND now() < v.effective_from + interval '30 days' THEN v.effective_from
    WHEN current.current_version AND v.plan_id = 'internal' THEN date_trunc('month', now())
    ELSE NULL
  END AS window_start,
  CASE
    WHEN current.current_version AND v.plan_id = 'trial' AND now() < v.effective_from + interval '30 days' THEN v.effective_from + interval '30 days'
    WHEN current.current_version AND v.plan_id = 'internal' THEN date_trunc('month', now()) + interval '1 month'
    ELSE NULL
  END AS window_end,
  CASE
    WHEN v.plan_id = 'trial' THEN v.effective_from
    WHEN v.plan_id = 'internal' AND v.effective_from <= now() THEN date_trunc('month', now())
    ELSE NULL
  END AS last_window_start,
  CASE
    WHEN hold.organization_id IS NOT NULL THEN NULL
    WHEN EXISTS (
      SELECT 1 FROM public.plan_version cur
      WHERE cur.organization_id = o.id AND cur.plan_id = 'internal' AND cur.effective_from <= now()
    ) THEN (
      SELECT cur.effective_from FROM public.plan_version cur
      WHERE cur.organization_id = o.id AND cur.plan_id = 'internal' AND cur.effective_from <= now()
      ORDER BY cur.effective_from DESC LIMIT 1
    )
    WHEN o.trial_eligible AND o.trial_started_at IS NOT NULL THEN o.trial_started_at
    ELSE NULL
  END AS ingest_allowed_from,
  CASE
    WHEN hold.organization_id IS NOT NULL THEN hold.held_at
    WHEN EXISTS (
      SELECT 1 FROM public.plan_version cur
      WHERE cur.organization_id = o.id AND cur.plan_id = 'internal' AND cur.effective_from <= now()
    ) THEN NULL
    WHEN o.trial_started_at IS NOT NULL THEN o.trial_started_at + interval '30 days'
    ELSE NULL
  END AS ingest_stops_at,
  ARRAY(
    SELECT d.hostname FROM public.project_domain d
    JOIN public.project p ON p.id = d.project_id
    WHERE p.organization_id = o.id
    ORDER BY d.hostname
  ) AS domains
FROM public.organization o
LEFT JOIN public.plan_version v ON v.organization_id = o.id
LEFT JOIN org_hold hold ON hold.organization_id = o.id
LEFT JOIN LATERAL (
  SELECT (
    v.effective_from <= now()
    AND NOT EXISTS (
      SELECT 1 FROM public.plan_version newer
      WHERE newer.organization_id = o.id
        AND newer.effective_from <= now()
        AND newer.effective_from > v.effective_from
    )
  ) AS current_version
) current ON true;
ALTER VIEW public.organization_plan_view OWNER TO cp_owner;
REVOKE ALL ON TABLE public.organization_plan_view FROM PUBLIC;
REVOKE ALL ON TABLE public.ingest_environment FROM PUBLIC;
REVOKE ALL ON TABLE public.ingest_project FROM PUBLIC;

GRANT USAGE ON SCHEMA public TO cp_ingest;
GRANT USAGE ON SCHEMA public TO salt_rotator;
GRANT EXECUTE ON FUNCTION public.organization_trial_version() TO cp_api;
GRANT EXECUTE ON FUNCTION public.project_materialize_timezone() TO cp_api;
GRANT EXECUTE ON FUNCTION public.backend_key_touch(uuid, boolean) TO cp_ingest;

-- Column grants for the new tables, the new columns, and the two activated
-- roles are appended by the same policy that the catalog audit expands.
GRANT SELECT ("id", "name", "included_events", "stop_point_pct", "trusted_stop_pct", "tolerance", "staging_limit", "self_serve", "created_at") ON TABLE public."plan" TO "cp_api";
GRANT SELECT ("id", "name", "included_events", "stop_point_pct", "trusted_stop_pct", "tolerance", "staging_limit", "self_serve", "created_at") ON TABLE public."plan" TO "cp_readonly";
GRANT SELECT ("organization_id", "version", "effective_from", "limits_effective_at", "plan_id", "included_events", "stop_point_pct", "trusted_stop_pct", "tolerance", "staging_limit", "created_at"), INSERT ("organization_id", "version", "effective_from", "limits_effective_at", "plan_id", "included_events", "stop_point_pct", "trusted_stop_pct", "tolerance", "staging_limit", "created_at") ON TABLE public."plan_version" TO "cp_api";
GRANT SELECT ("organization_id", "version", "effective_from", "limits_effective_at", "plan_id", "included_events", "stop_point_pct", "trusted_stop_pct", "tolerance", "staging_limit", "created_at"), INSERT ("organization_id", "version", "effective_from", "limits_effective_at", "plan_id", "included_events", "stop_point_pct", "trusted_stop_pct", "tolerance", "staging_limit", "created_at") ON TABLE public."plan_version" TO "cp_operator_cli";
GRANT SELECT ("organization_id", "version", "effective_from", "limits_effective_at", "plan_id", "included_events", "stop_point_pct", "trusted_stop_pct", "tolerance", "staging_limit", "created_at") ON TABLE public."plan_version" TO "cp_readonly";

GRANT SELECT ("timezone_floor_date", "timezone_floor_day_start", "timezone_effective_at"), INSERT ("timezone_floor_date", "timezone_floor_day_start", "timezone_effective_at"), UPDATE ("timezone_floor_date", "timezone_floor_day_start", "timezone_effective_at") ON TABLE public."project" TO "cp_api";
GRANT SELECT ("timezone_floor_date", "timezone_floor_day_start", "timezone_effective_at"), INSERT ("timezone_floor_date", "timezone_floor_day_start", "timezone_effective_at") ON TABLE public."project" TO "cp_operator_cli";
GRANT SELECT ("timezone_floor_date", "timezone_floor_day_start", "timezone_effective_at") ON TABLE public."project" TO "cp_readonly";
GRANT SELECT ("ingest_paused_at", "ingest_pause_reason", "paused_by"), INSERT ("ingest_paused_at", "ingest_pause_reason", "paused_by"), UPDATE ("ingest_paused_at", "ingest_pause_reason", "paused_by") ON TABLE public."environment" TO "cp_operator_cli";
GRANT SELECT ("ingest_paused_at", "ingest_pause_reason", "paused_by") ON TABLE public."environment" TO "cp_readonly";

GRANT SELECT ("id", "project_id", "kind", "hostname_filter_enabled", "ingest_paused_at") ON TABLE public."ingest_environment" TO "cp_ingest";
GRANT SELECT ("project_id", "organization_id", "generation", "lifecycle_state", "timezone", "timezone_next", "timezone_switch_at", "config_version", "path_templates", "property_policy", "property_denylist", "property_allowlist", "deleted_property_keys", "blocked_event_names", "domains", "timezone_floor_date", "timezone_floor_day_start", "timezone_effective_at", "environment_pauses") ON TABLE public."ingest_project" TO "cp_ingest";
GRANT SELECT ("organization_id", "plan_kind", "trial_eligible", "organization_hold", "version", "effective_from", "limits_effective_at", "included_events", "stop_point_pct", "trusted_stop_pct", "tolerance", "staging_limit", "window_start", "window_end", "last_window_start", "ingest_allowed_from", "ingest_stops_at", "domains") ON TABLE public."organization_plan_view" TO "cp_ingest";
GRANT SELECT ("organization_id", "plan_kind", "trial_eligible", "organization_hold", "version", "effective_from", "limits_effective_at", "included_events", "stop_point_pct", "trusted_stop_pct", "tolerance", "staging_limit", "window_start", "window_end", "last_window_start", "ingest_allowed_from", "ingest_stops_at", "domains") ON TABLE public."organization_plan_view" TO "cp_api";

GRANT SELECT ("id", "environment_id", "prefix", "secret_hash", "scopes", "display_suffix", "created_at", "expires_at", "last_used_at", "browser_use_seen_at", "suspended_at", "revoked_at", "revoke_reason") ON TABLE public."backend_key" TO "cp_ingest";
GRANT SELECT ("id", "environment_id", "value", "created_at", "rotated_at", "valid_until", "suspended_at", "revoked_at", "revoke_reason") ON TABLE public."public_identifier" TO "cp_ingest";
GRANT SELECT ("timezone", "local_date", "salt", "created_at"), INSERT ("timezone", "local_date") ON TABLE public."visitor_salt" TO "cp_ingest";
GRANT SELECT ("timezone", "local_date", "created_at"), INSERT ("timezone", "local_date"), DELETE, MAINTAIN ON TABLE public."visitor_salt" TO "salt_rotator";

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
