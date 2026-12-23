GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;
-- PostgreSQL cannot remove appended view columns with CREATE OR REPLACE.
-- Restore the literal 2-02 view contract and its column grants.
DROP VIEW public.organization_plan_view;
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
-- A recreated view must not inherit broader table grants from defaults.
DO $view_acl$
DECLARE inherited record;
BEGIN
 FOR inherited IN
   SELECT a.grantee FROM pg_class c CROSS JOIN LATERAL aclexplode(c.relacl) a
   WHERE c.oid='public.organization_plan_view'::regclass AND a.grantee<>c.relowner
 LOOP
   EXECUTE format('REVOKE ALL ON public.organization_plan_view FROM %s',
     CASE WHEN inherited.grantee=0 THEN 'PUBLIC' ELSE quote_ident(pg_get_userbyid(inherited.grantee)) END);
 END LOOP;
END
$view_acl$;

GRANT SELECT ("organization_id", "plan_kind", "trial_eligible", "organization_hold", "version", "effective_from", "limits_effective_at", "included_events", "stop_point_pct", "trusted_stop_pct", "tolerance", "staging_limit", "window_start", "window_end", "last_window_start", "ingest_allowed_from", "ingest_stops_at", "domains") ON TABLE public."organization_plan_view" TO "cp_ingest";
GRANT SELECT ("organization_id", "plan_kind", "trial_eligible", "organization_hold", "version", "effective_from", "limits_effective_at", "included_events", "stop_point_pct", "trusted_stop_pct", "tolerance", "staging_limit", "window_start", "window_end", "last_window_start", "ingest_allowed_from", "ingest_stops_at", "domains") ON TABLE public."organization_plan_view" TO "cp_api";
DROP VIEW public.organization_billing_state;
DROP TABLE public.quota_state_project;
DROP TABLE public.quota_state;
DROP TABLE public.quota_notice;
DROP TABLE public.quota_anomaly;
DROP TABLE public.quota_window_close;
DROP TABLE public.quota_mirror_flush;
DROP TABLE public.plan_window_credit;
DROP TABLE public.subscription;
RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
