-- 2-03: billing projections and typed quota mirrors. No provider payload/state.
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

CREATE TABLE public.subscription (
  organization_id uuid PRIMARY KEY REFERENCES public.organization(id),
  plan_id text NOT NULL REFERENCES public.plan(id),
  state text NOT NULL CHECK (state IN ('pending','active','past_due','canceled')),
  past_due_since timestamptz,
  current_period_end timestamptz,
  canceled_at timestamptz,
  cancel_at_period_end boolean NOT NULL DEFAULT false,
  updated_at timestamptz NOT NULL DEFAULT now(),
  CHECK (state <> 'past_due' OR past_due_since IS NOT NULL),
  CHECK (state IN ('past_due','canceled') OR past_due_since IS NULL),
  CHECK (state <> 'canceled' OR canceled_at IS NOT NULL),
  CHECK (NOT cancel_at_period_end OR current_period_end IS NOT NULL)
);
CREATE TABLE public.plan_window_credit (
  organization_id uuid NOT NULL REFERENCES public.organization(id),
  window_start timestamptz NOT NULL,
  units bigint NOT NULL CHECK (units > 0),
  actor text NOT NULL CHECK (length(actor) BETWEEN 1 AND 256),
  created_at timestamptz NOT NULL DEFAULT now(),
  CHECK (isfinite(window_start) AND window_start = date_trunc('hour',window_start AT TIME ZONE 'UTC') AT TIME ZONE 'UTC')
);
CREATE INDEX plan_window_credit_organization_window_idx
  ON public.plan_window_credit(organization_id,window_start);
CREATE TABLE public.quota_state (
  organization_id uuid NOT NULL REFERENCES public.organization(id),
  window_start timestamptz NOT NULL,
  stop_state text[] NOT NULL CHECK (stop_state <@ ARRAY['stopped','trusted_stopped','staging_stopped']::text[] AND array_position(stop_state,NULL) IS NULL),
  seeded_epoch integer NOT NULL CHECK (seeded_epoch BETWEEN 1 AND 8388607),
  mirrored_at timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (organization_id,window_start),
  CHECK (isfinite(window_start) AND window_start = date_trunc('hour',window_start AT TIME ZONE 'UTC') AT TIME ZONE 'UTC')
);
CREATE TABLE public.quota_state_project (
  organization_id uuid NOT NULL,
  window_start timestamptz NOT NULL,
  project_id uuid NOT NULL,
  prod_accepted bigint NOT NULL,
  prod_billable bigint NOT NULL,
  trusted_billable bigint NOT NULL,
  bot bigint NOT NULL,
  staging bigint NOT NULL,
  diagnostic bigint NOT NULL,
  PRIMARY KEY (organization_id,window_start,project_id),
  FOREIGN KEY (organization_id,window_start) REFERENCES public.quota_state(organization_id,window_start),
  FOREIGN KEY (project_id,organization_id) REFERENCES public.project(id,organization_id)
);
CREATE TABLE public.quota_notice (
  organization_id uuid NOT NULL REFERENCES public.organization(id),
  window_start timestamptz NOT NULL,
  threshold text NOT NULL CHECK (threshold IN ('80','100','stop','anomaly','upgrade_suggest')),
  first_sent_at timestamptz NOT NULL DEFAULT now(),
  repeat_after timestamptz,
  PRIMARY KEY (organization_id,window_start,threshold)
);
CREATE TABLE public.quota_anomaly (
  project_id uuid NOT NULL REFERENCES public.project(id),
  hour_utc timestamptz NOT NULL,
  kind text NOT NULL CHECK (kind IN ('billable_spike','bot_share')),
  value numeric NOT NULL CHECK (value >= 0 AND value <> 'NaN'::numeric AND value <> 'Infinity'::numeric),
  created_at timestamptz NOT NULL DEFAULT now(),
  notified_at timestamptz,
  PRIMARY KEY (project_id,hour_utc,kind),
  CHECK (isfinite(hour_utc) AND hour_utc = date_trunc('hour',hour_utc AT TIME ZONE 'UTC') AT TIME ZONE 'UTC')
);
CREATE TABLE public.quota_window_close (
  organization_id uuid NOT NULL REFERENCES public.organization(id),
  window_start timestamptz NOT NULL,
  window_end timestamptz NOT NULL,
  plan_id text NOT NULL REFERENCES public.plan(id) CHECK (plan_id NOT IN ('trial','internal')),
  included_events bigint NOT NULL CHECK (included_events > 0),
  billable_units bigint NOT NULL,
  over_100 boolean NOT NULL,
  closed_at timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (organization_id,window_start),
  CHECK (window_end > window_start AND over_100 = (billable_units > included_events))
);
CREATE TABLE public.quota_mirror_flush (
  instance_id text PRIMARY KEY CHECK (instance_id ~ '^[a-z0-9-]{1,64}$'),
  flushed_at timestamptz NOT NULL DEFAULT now()
);

-- Billing time labels are defined here once; ingestion compares them to its clock.
CREATE VIEW public.organization_billing_state WITH (security_barrier=true) AS
WITH basis AS (
 SELECT o.*, s.state, s.plan_id AS subscription_plan_id, s.past_due_since,
        s.current_period_end, s.canceled_at, s.cancel_at_period_end,
        CASE WHEN current_plan.plan_id='internal' THEN current_plan.effective_from END AS internal_from,
        (o.trial_eligible AND o.trial_started_at IS NOT NULL) AS has_trial
 FROM public.organization o
 LEFT JOIN public.subscription s ON s.organization_id=o.id
 LEFT JOIN LATERAL (
   SELECT v.effective_from,v.plan_id FROM public.plan_version v
   WHERE v.organization_id=o.id AND v.effective_from<=now()
   ORDER BY v.effective_from DESC,v.version DESC LIMIT 1
 ) current_plan ON true
), labels AS (
 SELECT b.*,
 CASE WHEN internal_from IS NOT NULL THEN internal_from
      WHEN state IN ('active','past_due','canceled') THEN (
        SELECT min(v.limits_effective_at) FROM public.plan_version v
        WHERE v.organization_id=b.id AND v.plan_id=b.subscription_plan_id)
      WHEN has_trial THEN trial_started_at ELSE NULL END AS allowed_from,
 CASE WHEN internal_from IS NOT NULL THEN NULL
      WHEN state='canceled' AND past_due_since IS NOT NULL THEN least(past_due_since+interval '14 days',canceled_at)
      WHEN state='canceled' THEN least(canceled_at,current_period_end)
      WHEN state='past_due' THEN least(past_due_since+interval '14 days',CASE WHEN cancel_at_period_end THEN current_period_end END)
      WHEN state='active' THEN CASE WHEN cancel_at_period_end THEN current_period_end END
      WHEN has_trial THEN trial_started_at+interval '30 days' ELSE NULL END AS stops_at
 FROM basis b
)
SELECT id AS organization_id,
 CASE WHEN internal_from IS NOT NULL THEN 'internal'
      WHEN state IS NOT NULL THEN state
      WHEN has_trial AND now()<trial_started_at+interval '30 days' THEN 'trialing'
      ELSE 'none' END::text AS billing_state,
 allowed_from AS ingest_allowed_from, stops_at AS ingest_stops_at,
 (trial_eligible AND trial_started_at IS NULL AND now()<created_at+interval '30 days') AS trial_available,
 past_due_since,current_period_end,cancel_at_period_end,canceled_at,unpaid_since
FROM labels;

-- Preserve all 18 existing column names, types, order and ACLs; append credits.
CREATE OR REPLACE VIEW public.organization_plan_view WITH (security_barrier=true) AS
WITH org_hold AS (
 SELECT h.organization_id,min(h.held_at) AS held_at FROM public.registry_hold h
 WHERE h.kind='organization' AND h.confirmed_at IS NULL AND h.voided_at IS NULL
 GROUP BY h.organization_id
), projections AS (
 SELECT o.id AS organization_id,o.trial_eligible,v.plan_id,v.version,v.effective_from,v.limits_effective_at,
        v.included_events,v.stop_point_pct,v.trusted_stop_pct,v.tolerance,v.staging_limit,
        hold.held_at,b.ingest_allowed_from,b.ingest_stops_at,
        (b.billing_state IN ('active','past_due','canceled') AND b.ingest_allowed_from<=now()
          AND (b.ingest_stops_at IS NULL OR b.ingest_stops_at>b.ingest_allowed_from)) AS has_paid_window,
        (v.effective_from<=now() AND NOT EXISTS (
          SELECT 1 FROM public.plan_version newer WHERE newer.organization_id=o.id
          AND newer.effective_from<=now() AND (newer.effective_from,newer.version)>(v.effective_from,v.version)
        )) AS current_version,
        CASE WHEN b.billing_state='internal' THEN 'internal'
             WHEN b.billing_state IN ('active','past_due') AND b.ingest_allowed_from<=now()
               AND (b.ingest_stops_at IS NULL OR now()<b.ingest_stops_at) THEN 'paid'
             WHEN o.trial_eligible AND o.trial_started_at IS NOT NULL AND now()<o.trial_started_at+interval '30 days'
               AND (b.billing_state IN ('trialing','pending')) THEN 'trial'
             ELSE NULL END::text AS entitled_kind,
        o.trial_started_at
 FROM public.organization o
 LEFT JOIN public.plan_version v ON v.organization_id=o.id
 JOIN public.organization_billing_state b ON b.organization_id=o.id
 LEFT JOIN org_hold hold ON hold.organization_id=o.id
), windows AS (
 SELECT p.*,
 CASE WHEN current_version AND entitled_kind='trial' THEN trial_started_at
      WHEN current_version AND entitled_kind IN ('paid','internal') THEN date_trunc('month',now() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC' END AS window_from,
 CASE WHEN current_version AND entitled_kind='trial' THEN trial_started_at+interval '30 days'
      WHEN current_version AND entitled_kind IN ('paid','internal') THEN (date_trunc('month',now() AT TIME ZONE 'UTC')+interval '1 month') AT TIME ZONE 'UTC' END AS window_to
 FROM projections p
)
SELECT organization_id,
 -- Tariff identity belongs to each version. Subscription labels and windows
 -- are independent. The adapter selects the version by effective_from.
 CASE WHEN plan_id IS NULL THEN NULL
      WHEN plan_id IN ('trial','internal') THEN plan_id ELSE 'paid' END::text AS plan_kind,
 trial_eligible,(held_at IS NOT NULL) AS organization_hold,version,effective_from,limits_effective_at,
 included_events,stop_point_pct,trusted_stop_pct,tolerance,staging_limit,
 window_from AS window_start,window_to AS window_end,
 CASE WHEN has_paid_window THEN date_trunc('month',least(now(),coalesce(ingest_stops_at-interval '1 microsecond',now())) AT TIME ZONE 'UTC') AT TIME ZONE 'UTC'
      WHEN plan_id='trial' THEN trial_started_at
      WHEN plan_id='internal' AND effective_from<=now() THEN date_trunc('month',now() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC' END AS last_window_start,
 CASE WHEN held_at IS NOT NULL THEN NULL ELSE ingest_allowed_from END AS ingest_allowed_from,
 CASE WHEN held_at IS NOT NULL THEN held_at ELSE ingest_stops_at END AS ingest_stops_at,
 ARRAY(SELECT d.hostname FROM public.project_domain d JOIN public.project pr ON pr.id=d.project_id
       WHERE pr.organization_id=w.organization_id ORDER BY d.hostname) AS domains,
 COALESCE((SELECT sum(c.units)::bigint FROM public.plan_window_credit c
           WHERE c.organization_id=w.organization_id AND c.window_start=w.window_from),0::bigint) AS window_credit
FROM windows w;


ALTER TABLE public.subscription OWNER TO cp_owner;
REVOKE ALL ON TABLE public.subscription FROM PUBLIC;
ALTER TABLE public.subscription ALTER COLUMN plan_id SET STATISTICS 0;
ALTER TABLE public.subscription ALTER COLUMN state SET STATISTICS 0;

ALTER TABLE public.plan_window_credit OWNER TO cp_owner;
REVOKE ALL ON TABLE public.plan_window_credit FROM PUBLIC;
ALTER TABLE public.plan_window_credit ALTER COLUMN actor SET STATISTICS 0;

ALTER TABLE public.quota_state OWNER TO cp_owner;
REVOKE ALL ON TABLE public.quota_state FROM PUBLIC;
ALTER TABLE public.quota_state ALTER COLUMN stop_state SET STATISTICS 0;

ALTER TABLE public.quota_state_project OWNER TO cp_owner;
REVOKE ALL ON TABLE public.quota_state_project FROM PUBLIC;

ALTER TABLE public.quota_notice OWNER TO cp_owner;
REVOKE ALL ON TABLE public.quota_notice FROM PUBLIC;
ALTER TABLE public.quota_notice ALTER COLUMN threshold SET STATISTICS 0;

ALTER TABLE public.quota_anomaly OWNER TO cp_owner;
REVOKE ALL ON TABLE public.quota_anomaly FROM PUBLIC;
ALTER TABLE public.quota_anomaly ALTER COLUMN kind SET STATISTICS 0;

ALTER TABLE public.quota_window_close OWNER TO cp_owner;
REVOKE ALL ON TABLE public.quota_window_close FROM PUBLIC;
ALTER TABLE public.quota_window_close ALTER COLUMN plan_id SET STATISTICS 0;

ALTER TABLE public.quota_mirror_flush OWNER TO cp_owner;
REVOKE ALL ON TABLE public.quota_mirror_flush FROM PUBLIC;
ALTER TABLE public.quota_mirror_flush ALTER COLUMN instance_id SET STATISTICS 0;
DO $initial_acl$
DECLARE item record; target text;
BEGIN
 FOR item IN
   SELECT c.relname,a.grantee FROM pg_class c CROSS JOIN LATERAL aclexplode(c.relacl) a
   WHERE c.relnamespace='public'::regnamespace AND c.relname=ANY(ARRAY['subscription','plan_window_credit','quota_state','quota_state_project','quota_notice','quota_anomaly','quota_window_close','quota_mirror_flush','organization_billing_state']) AND a.grantee<>c.relowner
 LOOP
   target:=CASE WHEN item.grantee=0 THEN 'PUBLIC' ELSE quote_ident(pg_get_userbyid(item.grantee)) END;
   EXECUTE format('REVOKE ALL ON TABLE public.%I FROM %s',item.relname,target);
 END LOOP;
END
$initial_acl$;
GRANT SELECT ("organization_id", "plan_id", "state", "past_due_since", "current_period_end", "canceled_at", "cancel_at_period_end", "updated_at") ON TABLE public.subscription TO cp_readonly;
GRANT SELECT ("organization_id", "window_start", "units", "actor", "created_at") ON TABLE public.plan_window_credit TO cp_readonly;
GRANT SELECT ("organization_id", "window_start", "stop_state", "seeded_epoch", "mirrored_at") ON TABLE public.quota_state TO cp_readonly;
GRANT SELECT ("organization_id", "window_start", "project_id", "prod_accepted", "prod_billable", "trusted_billable", "bot", "staging", "diagnostic") ON TABLE public.quota_state_project TO cp_readonly;
GRANT SELECT ("organization_id", "window_start", "threshold", "first_sent_at", "repeat_after") ON TABLE public.quota_notice TO cp_readonly;
GRANT SELECT ("project_id", "hour_utc", "kind", "value", "created_at", "notified_at") ON TABLE public.quota_anomaly TO cp_readonly;
GRANT SELECT ("organization_id", "window_start", "window_end", "plan_id", "included_events", "billable_units", "over_100", "closed_at") ON TABLE public.quota_window_close TO cp_readonly;
GRANT SELECT ("instance_id", "flushed_at") ON TABLE public.quota_mirror_flush TO cp_readonly;
GRANT SELECT ("organization_id", "plan_id", "state", "past_due_since", "current_period_end", "canceled_at", "cancel_at_period_end", "updated_at") ON TABLE public.subscription TO cp_api;
GRANT INSERT ("organization_id", "plan_id", "state", "past_due_since", "current_period_end", "canceled_at", "cancel_at_period_end", "updated_at") ON TABLE public.subscription TO cp_api;
GRANT UPDATE ("organization_id", "plan_id", "state", "past_due_since", "current_period_end", "canceled_at", "cancel_at_period_end", "updated_at") ON TABLE public.subscription TO cp_api;
GRANT SELECT ("organization_id", "window_start", "units", "actor", "created_at") ON TABLE public.plan_window_credit TO cp_api;
GRANT SELECT ("organization_id", "window_start", "stop_state", "seeded_epoch", "mirrored_at") ON TABLE public.quota_state TO cp_api;
GRANT SELECT ("organization_id", "window_start", "project_id", "prod_accepted", "prod_billable", "trusted_billable", "bot", "staging", "diagnostic") ON TABLE public.quota_state_project TO cp_api;
GRANT SELECT ("organization_id", "window_start", "threshold", "first_sent_at", "repeat_after") ON TABLE public.quota_notice TO cp_api;
GRANT SELECT ("project_id", "hour_utc", "kind", "value", "created_at", "notified_at") ON TABLE public.quota_anomaly TO cp_api;
GRANT SELECT ("organization_id", "window_start", "window_end", "plan_id", "included_events", "billable_units", "over_100", "closed_at") ON TABLE public.quota_window_close TO cp_api;
GRANT SELECT ("instance_id", "flushed_at") ON TABLE public.quota_mirror_flush TO cp_api;
GRANT SELECT ("organization_id", "window_start", "units", "actor", "created_at") ON TABLE public.plan_window_credit TO cp_operator_cli;
GRANT INSERT ("organization_id", "window_start", "units", "actor", "created_at") ON TABLE public.plan_window_credit TO cp_operator_cli;
GRANT INSERT ("organization_id", "window_start", "threshold", "first_sent_at", "repeat_after") ON TABLE public.quota_notice TO cp_api;
GRANT UPDATE ("organization_id", "window_start", "threshold", "first_sent_at", "repeat_after") ON TABLE public.quota_notice TO cp_api;
GRANT UPDATE ("notified_at") ON TABLE public.quota_anomaly TO cp_api;
GRANT SELECT ("organization_id", "window_start", "stop_state", "seeded_epoch", "mirrored_at") ON TABLE public.quota_state TO cp_janitor;
GRANT DELETE ON TABLE public.quota_state TO cp_janitor;
GRANT SELECT ("organization_id", "window_start", "project_id", "prod_accepted", "prod_billable", "trusted_billable", "bot", "staging", "diagnostic") ON TABLE public.quota_state_project TO cp_janitor;
GRANT DELETE ON TABLE public.quota_state_project TO cp_janitor;
GRANT SELECT ("organization_id", "window_start", "threshold", "first_sent_at", "repeat_after") ON TABLE public.quota_notice TO cp_janitor;
GRANT DELETE ON TABLE public.quota_notice TO cp_janitor;
GRANT SELECT ("project_id", "hour_utc", "kind", "value", "created_at", "notified_at") ON TABLE public.quota_anomaly TO cp_janitor;
GRANT DELETE ON TABLE public.quota_anomaly TO cp_janitor;
GRANT SELECT ("organization_id", "window_start", "window_end", "plan_id", "included_events", "billable_units", "over_100", "closed_at") ON TABLE public.quota_window_close TO cp_janitor;
GRANT DELETE ON TABLE public.quota_window_close TO cp_janitor;
GRANT SELECT ("flushed_at") ON TABLE public.quota_mirror_flush TO cp_janitor;
GRANT DELETE ON TABLE public.quota_mirror_flush TO cp_janitor;
ALTER VIEW public.organization_billing_state OWNER TO cp_owner;
ALTER VIEW public.organization_plan_view OWNER TO cp_owner;
REVOKE ALL ON TABLE public.organization_billing_state FROM PUBLIC;
GRANT SELECT (organization_id,billing_state,ingest_allowed_from,ingest_stops_at,trial_available,past_due_since,current_period_end,cancel_at_period_end,canceled_at,unpaid_since) ON public.organization_billing_state TO cp_api;
GRANT SELECT (window_credit) ON public.organization_plan_view TO cp_ingest,cp_api;
RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
