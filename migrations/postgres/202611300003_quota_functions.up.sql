-- Quota APIs accept typed rows, never a serialized SQL/JSON payload.
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;
CREATE TYPE public.quota_state_input AS (
  organization_id uuid,
  window_start timestamptz,
  stop_state text[],
  seeded_epoch integer
);
CREATE TYPE public.quota_state_project_input AS (
  organization_id uuid,
  window_start timestamptz,
  project_id uuid,
  prod_accepted bigint,
  prod_billable bigint,
  trusted_billable bigint,
  bot bigint,
  staging bigint,
  diagnostic bigint
);
DO $type_acl$
DECLARE item record;
BEGIN
 FOR item IN SELECT t.typname,a.grantee FROM pg_type t CROSS JOIN LATERAL aclexplode(t.typacl) a
 WHERE t.typnamespace='public'::regnamespace AND t.typname IN ('quota_state_input','quota_state_project_input') AND a.grantee<>t.typowner LOOP
   EXECUTE format('REVOKE ALL ON TYPE public.%I FROM %s',item.typname,
     CASE WHEN item.grantee=0 THEN 'PUBLIC' ELSE quote_ident(pg_get_userbyid(item.grantee)) END);
 END LOOP;
END
$type_acl$;
REVOKE ALL ON TYPE public.quota_state_input, public.quota_state_project_input FROM PUBLIC;

CREATE FUNCTION public.quota_seed()
RETURNS TABLE(dataset_id uuid,activation_id uuid,epoch integer,txid bigint,seq bigint,sealed_until timestamptz,
 organization_id uuid,window_start timestamptz,project_id uuid,environment_id uuid,
 env_kind text,source_class text,bill_class text,units bigint)
LANGUAGE plpgsql STABLE SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
DECLARE invalid_ownership boolean;
BEGIN
  IF session_user <> 'cp_ingest' THEN
    RAISE EXCEPTION USING ERRCODE='42501',MESSAGE='quota seed requires ingestion session';
  END IF;
  -- STABLE pins every read to the caller snapshot. With no cursor, even
  -- historical usage is a consistency error; EXISTS stops at its first row.
  IF NOT EXISTS (SELECT 1 FROM public.ledger_cursor) AND (
    EXISTS (SELECT 1 FROM public.usage_open) OR EXISTS (SELECT 1 FROM public.usage_ledger)
    OR EXISTS (SELECT 1 FROM public.usage_adjustment WHERE kind IN ('late','correction'))
  ) THEN
    RAISE EXCEPTION USING ERRCODE='55000',MESSAGE='usage exists without ledger cursor';
  END IF;
  -- Read each current-window source once. Both validation and totals consume
  -- this bounded materialization, never a second scan over ten years of usage.
  FOR dataset_id,activation_id,epoch,txid,seq,sealed_until,
      organization_id,window_start,project_id,environment_id,env_kind,source_class,bill_class,units,invalid_ownership IN
  WITH windows AS MATERIALIZED (
    SELECT DISTINCT v.organization_id,v.window_start,v.window_end
    FROM public.organization_plan_view v WHERE v.window_start IS NOT NULL
  ), accounted AS MATERIALIZED (
    SELECT a.*,e.project_id,p.organization_id AS mapped_organization_id
    FROM (
    SELECT u.organization_id,w.window_start,u.environment_id,u.env_kind,u.source_class,u.bill_class,u.units
    FROM windows w JOIN public.usage_ledger u ON u.organization_id=w.organization_id
      AND u.hour_utc>=w.window_start AND u.hour_utc<w.window_end
    UNION ALL
    SELECT u.organization_id,w.window_start,u.environment_id,u.env_kind,u.source_class,u.bill_class,u.units
    FROM windows w JOIN public.usage_open u ON u.organization_id=w.organization_id
      AND u.hour_utc>=w.window_start AND u.hour_utc<w.window_end
    UNION ALL
    SELECT u.organization_id,w.window_start,u.environment_id,u.env_kind,u.source_class,u.bill_class,u.units
    FROM windows w JOIN public.usage_adjustment u ON u.organization_id=w.organization_id
      AND u.hour_utc>=w.window_start AND u.hour_utc<w.window_end
    WHERE u.kind IN ('late','correction')
    ) a LEFT JOIN public.environment e ON e.id=a.environment_id
    LEFT JOIN public.project p ON p.id=e.project_id
  ), validation AS (
    SELECT coalesce(bool_or(a.mapped_organization_id IS DISTINCT FROM a.organization_id),false) AS invalid
    FROM accounted a
  ), totals AS (
    SELECT a.organization_id,a.window_start,a.project_id,a.environment_id,a.env_kind,a.source_class,a.bill_class,
      sum(a.units)::bigint AS units
    FROM accounted a
    GROUP BY a.organization_id,a.window_start,a.project_id,a.environment_id,a.env_kind,a.source_class,a.bill_class
  )
  SELECT c.dataset_id,c.activation_id,c.epoch,c.txid,c.seq,c.sealed_until,
    t.organization_id,t.window_start,t.project_id,t.environment_id,t.env_kind,t.source_class,t.bill_class,t.units,g.invalid
  FROM public.ledger_cursor c CROSS JOIN validation g LEFT JOIN totals t ON true
  ORDER BY t.organization_id,t.project_id,t.environment_id,t.env_kind,t.source_class,t.bill_class
  LOOP
    IF invalid_ownership THEN
      RAISE EXCEPTION USING ERRCODE='55000',MESSAGE='usage environment ownership mismatch';
    END IF;
    RETURN NEXT;
  END LOOP;
END
$function$;

-- Returns how many state rows were skipped for a window that is neither the
-- organization's current, last nor immediately previous one: the mirror
-- (2-03 stage B) logs and counts them instead of failing its whole batch.
CREATE FUNCTION public.quota_state_upsert(instance_id text,states public.quota_state_input[],projects public.quota_state_project_input[])
RETURNS integer LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
-- Cached generic plans underestimate typed array batches after repeated calls.
-- Replan using this package's lengths; this setting is restored on return.
SET plan_cache_mode = force_custom_plan
AS $function$
DECLARE
  accepted public.quota_state_input[];
  replaced public.quota_state_input[];
  accepted_projects public.quota_state_project_input[];
  skipped integer := 0;
  stale_epoch boolean;
  monotonic_epoch boolean;
  existing_states integer;
BEGIN
  -- The advisory lock serializes writers, but cannot refresh an RR snapshot.
  -- Every heartbeat-cap read must see the preceding writer's committed rows.
  IF current_setting('transaction_isolation') <> 'read committed' THEN
    RAISE EXCEPTION USING ERRCODE='25001',MESSAGE='quota mirror requires READ COMMITTED transaction isolation';
  END IF;
  IF session_user <> 'cp_ingest' THEN
    RAISE EXCEPTION USING ERRCODE='42501',MESSAGE='quota mirror requires ingestion session';
  END IF;
  IF instance_id IS NULL OR instance_id !~ '^[a-z0-9-]{1,64}$' OR states IS NULL OR projects IS NULL THEN
    RAISE EXCEPTION USING ERRCODE='22023',MESSAGE='invalid quota mirror input';
  END IF;
  -- A reseed must finish the complete (organization,window) replacement
  -- before COMMIT. Multiple calls may share one explicit READ COMMITTED
  -- transaction: its advisory xact lock and atomic visibility span all calls.
  IF cardinality(states)>2500 OR cardinality(projects)>5000 THEN
    RAISE EXCEPTION USING ERRCODE='22023',MESSAGE='quota mirror batch exceeds 2500 states or 5000 projects';
  END IF;
  -- Serialize mirror batches, including first state and heartbeat inserts.
  PERFORM pg_advisory_xact_lock(1296389197);
  IF EXISTS (SELECT 1 FROM unnest(states) s GROUP BY s.organization_id,s.window_start HAVING count(*)>1)
     OR EXISTS (SELECT 1 FROM unnest(projects) p GROUP BY p.organization_id,p.window_start,p.project_id HAVING count(*)>1)
     OR EXISTS (
       SELECT 1 FROM unnest(projects) p LEFT JOIN unnest(states) s
         ON (s.organization_id,s.window_start)=(p.organization_id,p.window_start)
       WHERE s.organization_id IS NULL
     ) THEN
    RAISE EXCEPTION USING ERRCODE='22023',MESSAGE='duplicate or unmatched quota rows';
  END IF;
  -- FOR SHARE fences lifecycle changes without blocking API FK inserts.
  -- Lock each organization once, in a stable order, before classifying windows.
  PERFORM o.id FROM public.organization o
    JOIN (SELECT DISTINCT s.organization_id FROM unnest(states) s) requested ON requested.organization_id=o.id
    ORDER BY o.id FOR SHARE OF o;
  IF EXISTS (
    SELECT 1 FROM unnest(states) s
    WHERE NOT EXISTS (SELECT 1 FROM public.organization o WHERE o.id=s.organization_id)
  ) THEN
    RAISE EXCEPTION USING ERRCODE='23503',MESSAGE='quota organization missing';
  END IF;
  IF EXISTS (
    SELECT 1 FROM unnest(states) s JOIN public.organization o ON o.id=s.organization_id
    WHERE o.lifecycle_state NOT IN ('deleting.fenced','deleting.purging','deleting.verifying','deleted')
      AND (s.window_start IS NULL OR s.stop_state IS NULL OR s.seeded_epoch IS NULL)
  ) THEN
    RAISE EXCEPTION USING ERRCODE='22023',MESSAGE='incomplete quota state';
  END IF;
  -- Materialize the current version once for the requested organizations.
  -- No per-state scans of either input array or the project table.
  WITH requested AS MATERIALIZED (
    SELECT DISTINCT s.organization_id FROM unnest(states) s
  ), billing AS MATERIALIZED (
    SELECT b.organization_id,b.billing_state,b.ingest_stops_at
    FROM public.organization_billing_state b JOIN requested r USING (organization_id)
  ), history_boundaries AS MATERIALIZED (
    -- Paid entitlements can begin before the hourly tariff label. Internal
    -- and trial transitions use effective_from; the next transition ends
    -- the interval in that same entitlement clock, including equal bounds.
    SELECT h.organization_id,h.plan_id,h.version,
      CASE WHEN h.plan_id IN ('trial','internal') THEN h.effective_from
           ELSE h.limits_effective_at END AS interval_from
    FROM public.plan_version h JOIN requested r USING (organization_id)
  ), history_intervals AS MATERIALIZED (
    SELECT h.organization_id,h.plan_id,h.interval_from,
      lead(h.interval_from) OVER (PARTITION BY h.organization_id ORDER BY h.interval_from,h.version) AS interval_until
    FROM history_boundaries h
  ), plan_history AS MATERIALIZED (
    -- This subscription's paid intervals end no later than its real stop,
    -- even when another version supplies a later (possibly future) bound.
    -- A tariff change does not grant a separate paid entitlement. Earlier
    -- pre-stop history keeps its overlap; trial/internal keep their bounds.
    -- Read the billing stop directly: the plan view masks it during a hold.
    SELECT h.organization_id,h.plan_id,h.interval_from,
      CASE WHEN h.plan_id NOT IN ('trial','internal')
          AND b.billing_state IN ('active','past_due','canceled')
        THEN least(h.interval_until,b.ingest_stops_at) ELSE h.interval_until END AS interval_until
    FROM history_intervals h JOIN billing b USING (organization_id)
  ), current_windows AS MATERIALIZED (
    SELECT DISTINCT ON (v.organization_id) v.organization_id,v.window_start,v.last_window_start,
      coalesce(v.window_start,v.last_window_start) AS calendar_base,
      b.billing_state IN ('active','past_due','canceled','internal') AS calendar_window
    FROM public.organization_plan_view v JOIN requested r USING (organization_id)
    JOIN billing b USING (organization_id)
    WHERE v.effective_from<=now()
    ORDER BY v.organization_id,v.effective_from DESC,v.version DESC
  ), candidates AS MATERIALIZED (
    -- Bound arithmetic to real DB window labels before evaluating history;
    -- arbitrary foreign timestamps (including extreme finite ones) skip.
    SELECT s.*,o.created_at,o.trial_started_at
    FROM unnest(states) s JOIN public.organization o ON o.id=s.organization_id
    LEFT JOIN current_windows v USING (organization_id)
    WHERE o.lifecycle_state NOT IN ('deleting.fenced','deleting.purging','deleting.verifying','deleted')
      AND (coalesce(s.window_start IN (v.window_start,v.last_window_start),false)
        -- A stopped calendar plan (canceled, expired past_due, active past
        -- its period) has no current window; its previous window is the one
        -- before the last, so a cached final flush still lands after a stop.
        OR coalesce(v.calendar_window
          AND v.calendar_base=date_trunc('month',v.calendar_base AT TIME ZONE 'UTC') AT TIME ZONE 'UTC'
          AND s.window_start=(date_trunc('month',v.calendar_base AT TIME ZONE 'UTC')-interval '1 month') AT TIME ZONE 'UTC',false)
        OR coalesce(s.window_start=o.trial_started_at AND o.trial_started_at+interval '30 days'>=v.window_start,false))
  ), history_windows AS MATERIALIZED (
    -- Join the complete candidate set once: a correlated history scan for
    -- every state would make the cold path quadratic in the batch size.
    SELECT DISTINCT s.organization_id,s.window_start
    FROM candidates s JOIN plan_history h ON h.organization_id=s.organization_id
    WHERE ((h.plan_id='trial' AND s.window_start=s.trial_started_at)
      OR (h.plan_id<>'trial' AND s.window_start=date_trunc('month',s.window_start AT TIME ZONE 'UTC') AT TIME ZONE 'UTC'))
      -- Labels alone cannot invent usage before the organization existed.
      -- The creation month remains valid when only part of it overlaps.
      AND greatest(h.interval_from,s.created_at,s.window_start)<
        least(coalesce(h.interval_until,'infinity'::timestamptz),
          CASE WHEN h.plan_id='trial' THEN s.trial_started_at+interval '30 days'
               ELSE ((s.window_start AT TIME ZONE 'UTC')+interval '1 month') AT TIME ZONE 'UTC' END)
  ), classified AS (
    SELECT s.*,h.organization_id IS NOT NULL AS allowed
    FROM unnest(states) s JOIN public.organization o ON o.id=s.organization_id
    LEFT JOIN history_windows h ON (h.organization_id,h.window_start)=(s.organization_id,s.window_start)
    WHERE o.lifecycle_state NOT IN ('deleting.fenced','deleting.purging','deleting.verifying','deleted')
  )
  SELECT coalesce(array_agg(ROW(c.organization_id,c.window_start,c.stop_state,c.seeded_epoch)::public.quota_state_input)
      FILTER (WHERE c.allowed),ARRAY[]::public.quota_state_input[]),
    count(*) FILTER (WHERE NOT c.allowed)::integer
    INTO accepted,skipped FROM classified c;
  SELECT coalesce(array_agg(p),ARRAY[]::public.quota_state_project_input[])
    INTO accepted_projects FROM unnest(projects) p JOIN unnest(accepted) s
      ON (s.organization_id,s.window_start)=(p.organization_id,p.window_start);
  -- Lock and classify existing states in one ordered pass, including an
  -- explicit same-epoch flag so inserts/reseeds skip the monotonic scan.
  WITH locked AS MATERIALIZED (
    SELECT q.organization_id,q.window_start,q.seeded_epoch
    FROM public.quota_state q JOIN unnest(accepted) s
      ON (q.organization_id,q.window_start)=(s.organization_id,s.window_start)
    ORDER BY q.organization_id,q.window_start FOR UPDATE OF q
  )
  SELECT coalesce(array_agg(ROW(s.organization_id,s.window_start,s.stop_state,s.seeded_epoch)::public.quota_state_input)
      FILTER (WHERE s.seeded_epoch>q.seeded_epoch),ARRAY[]::public.quota_state_input[]),
    coalesce(bool_or(s.seeded_epoch<q.seeded_epoch),false),
    coalesce(bool_or(s.seeded_epoch=q.seeded_epoch),false),count(*)::integer
    INTO replaced,stale_epoch,monotonic_epoch,existing_states
    FROM unnest(accepted) s JOIN locked q
      ON (q.organization_id,q.window_start)=(s.organization_id,s.window_start);
  IF stale_epoch THEN
    RAISE EXCEPTION USING ERRCODE='22023',MESSAGE='stale quota epoch';
  END IF;
  -- Unique supplied keys plus project ownership already bound every window
  -- to the organization's projects; a second project-count scan adds no check.
  -- Validate ownership even when a new epoch replaces all old counters.
  IF EXISTS (
    SELECT 1 FROM unnest(accepted_projects) r
    WHERE NOT EXISTS (SELECT 1 FROM public.project p WHERE (p.id,p.organization_id)=(r.project_id,r.organization_id))
  ) THEN
    -- Only the invalid path needs counts to preserve the public row-limit
    -- error. Valid owned unique keys cannot exceed their project's count.
    IF EXISTS (
      SELECT 1 FROM (SELECT p.organization_id,p.window_start,count(*) AS total
        FROM unnest(accepted_projects) p GROUP BY p.organization_id,p.window_start) supplied
      WHERE supplied.total>(SELECT count(*) FROM public.project p WHERE p.organization_id=supplied.organization_id)
    ) THEN
      RAISE EXCEPTION USING ERRCODE='22023',MESSAGE='quota project row limit';
    END IF;
    RAISE EXCEPTION USING ERRCODE='23503',MESSAGE='quota project belongs to another organization';
  END IF;
  IF EXISTS (SELECT 1 FROM unnest(accepted_projects) p
    WHERE p.project_id IS NULL OR p.prod_accepted IS NULL OR p.prod_billable IS NULL
      OR p.trusted_billable IS NULL OR p.bot IS NULL OR p.staging IS NULL OR p.diagnostic IS NULL) THEN
    RAISE EXCEPTION USING ERRCODE='22023',MESSAGE='incomplete quota counters';
  END IF;
  IF monotonic_epoch THEN
    IF EXISTS (
      SELECT 1 FROM unnest(accepted_projects) p JOIN public.quota_state_project q
        ON (q.organization_id,q.window_start,q.project_id)=(p.organization_id,p.window_start,p.project_id)
      JOIN public.quota_state current_state
        ON (current_state.organization_id,current_state.window_start)=(p.organization_id,p.window_start)
      JOIN unnest(accepted) s
        ON (s.organization_id,s.window_start,s.seeded_epoch)=
          (current_state.organization_id,current_state.window_start,current_state.seeded_epoch)
      WHERE p.prod_accepted<q.prod_accepted OR p.prod_billable<q.prod_billable
        OR p.trusted_billable<q.trusted_billable OR p.bot<q.bot OR p.staging<q.staging OR p.diagnostic<q.diagnostic
    ) THEN
      RAISE EXCEPTION USING ERRCODE='22023',MESSAGE='quota counters decreased';
    END IF;
  END IF;
  -- The global mirror lock and ordered state locks already proved that
  -- none of these keys exists. Avoid conflict probes and an UPDATE/RETURNING
  -- anti-join over an empty target on the measured cold insertion path.
  IF existing_states=0 THEN
    INSERT INTO public.quota_state(organization_id,window_start,stop_state,seeded_epoch,mirrored_at)
    SELECT s.organization_id,s.window_start,s.stop_state,s.seeded_epoch,now() FROM unnest(accepted) s;
    INSERT INTO public.quota_state_project(organization_id,window_start,project_id,
      prod_accepted,prod_billable,trusted_billable,bot,staging,diagnostic)
    SELECT p.organization_id,p.window_start,p.project_id,p.prod_accepted,p.prod_billable,
      p.trusted_billable,p.bot,p.staging,p.diagnostic FROM unnest(accepted_projects) p;
  ELSE
    INSERT INTO public.quota_state(organization_id,window_start,stop_state,seeded_epoch,mirrored_at)
    SELECT s.organization_id,s.window_start,s.stop_state,s.seeded_epoch,now() FROM unnest(accepted) s WHERE true
    ON CONFLICT (organization_id,window_start) DO UPDATE
      SET stop_state=EXCLUDED.stop_state,seeded_epoch=EXCLUDED.seeded_epoch,mirrored_at=EXCLUDED.mirrored_at;
    -- A new epoch replaces the set, but retained project keys update in place.
    -- Deleting/reinserting all retained keys doubles FK/index work on 20k rows.
    DELETE FROM public.quota_state_project q USING unnest(replaced) r
      WHERE (q.organization_id,q.window_start)=(r.organization_id,r.window_start)
        AND NOT EXISTS (SELECT 1 FROM unnest(accepted_projects) p
          WHERE (p.organization_id,p.window_start,p.project_id)=(q.organization_id,q.window_start,q.project_id));
    WITH updated AS (
      UPDATE public.quota_state_project q SET
        prod_accepted=p.prod_accepted,prod_billable=p.prod_billable,trusted_billable=p.trusted_billable,
        bot=p.bot,staging=p.staging,diagnostic=p.diagnostic
      FROM unnest(accepted_projects) p
      WHERE (q.organization_id,q.window_start,q.project_id)=(p.organization_id,p.window_start,p.project_id)
      RETURNING q.organization_id,q.window_start,q.project_id
    )
    INSERT INTO public.quota_state_project(organization_id,window_start,project_id,
      prod_accepted,prod_billable,trusted_billable,bot,staging,diagnostic)
    SELECT p.organization_id,p.window_start,p.project_id,p.prod_accepted,p.prod_billable,
      p.trusted_billable,p.bot,p.staging,p.diagnostic FROM unnest(accepted_projects) p
    WHERE NOT EXISTS (SELECT 1 FROM updated u
      WHERE (u.organization_id,u.window_start,u.project_id)=(p.organization_id,p.window_start,p.project_id));
  END IF;
  -- As sdk_seen_flush: only the last seven days count toward the cap.
  -- A full heartbeat set must not discard an otherwise valid mirror batch.
  IF EXISTS (SELECT 1 FROM public.quota_mirror_flush f WHERE f.instance_id=quota_state_upsert.instance_id
       AND f.flushed_at>=now()-interval '7 days')
     OR (SELECT count(*) FROM public.quota_mirror_flush f WHERE f.flushed_at>=now()-interval '7 days')<16 THEN
    INSERT INTO public.quota_mirror_flush(instance_id,flushed_at) VALUES(instance_id,now())
      ON CONFLICT ON CONSTRAINT quota_mirror_flush_pkey DO UPDATE SET flushed_at=EXCLUDED.flushed_at;
  END IF;
  RETURN skipped;
END
$function$;

CREATE FUNCTION public.quota_anomaly_report(project_id uuid,hour_utc timestamptz,kind text,value numeric)
RETURNS void LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
DECLARE lifecycle text;
BEGIN
  IF session_user <> 'cp_ingest' THEN
    RAISE EXCEPTION USING ERRCODE='42501',MESSAGE='quota anomaly requires ingestion session';
  END IF;
  -- The detector reports closed hours of the last eight days only.
  IF hour_utc IS NULL OR NOT isfinite(hour_utc)
     OR hour_utc <> date_trunc('hour',hour_utc AT TIME ZONE 'UTC') AT TIME ZONE 'UTC'
     OR hour_utc < now()-interval '8 days' OR hour_utc+interval '1 hour' > now() THEN
    RAISE EXCEPTION USING ERRCODE='22023',MESSAGE='invalid anomaly hour';
  END IF;
  -- As the mirror: an organization being deleted gets no new rows.
  SELECT o.lifecycle_state INTO lifecycle FROM public.project p
    JOIN public.organization o ON o.id=p.organization_id
    WHERE p.id=quota_anomaly_report.project_id FOR SHARE OF o;
  IF lifecycle IN ('deleting.fenced','deleting.purging','deleting.verifying','deleted') THEN
    RETURN;
  END IF;
  INSERT INTO public.quota_anomaly(project_id,hour_utc,kind,value)
  VALUES(project_id,hour_utc,kind,value) ON CONFLICT ON CONSTRAINT quota_anomaly_pkey DO NOTHING;
END
$function$;
DO $function_acl$
DECLARE item record;
BEGIN
 FOR item IN SELECT f.oid::regprocedure AS identity,a.grantee FROM pg_proc f CROSS JOIN LATERAL aclexplode(f.proacl) a
 WHERE f.pronamespace='public'::regnamespace AND f.proname=ANY(ARRAY['quota_seed','quota_state_upsert','quota_anomaly_report']) AND a.grantee<>f.proowner LOOP
   EXECUTE format('REVOKE ALL ON FUNCTION %s FROM %s',item.identity,
     CASE WHEN item.grantee=0 THEN 'PUBLIC' ELSE quote_ident(pg_get_userbyid(item.grantee)) END);
 END LOOP;
END
$function_acl$;
ALTER FUNCTION public.quota_seed() OWNER TO cp_owner;
ALTER FUNCTION public.quota_state_upsert(text,public.quota_state_input[],public.quota_state_project_input[]) OWNER TO cp_owner;
ALTER FUNCTION public.quota_anomaly_report(uuid,timestamptz,text,numeric) OWNER TO cp_owner;
REVOKE ALL ON FUNCTION public.quota_seed() FROM PUBLIC;
REVOKE ALL ON FUNCTION public.quota_state_upsert(text,public.quota_state_input[],public.quota_state_project_input[]) FROM PUBLIC;
REVOKE ALL ON FUNCTION public.quota_anomaly_report(uuid,timestamptz,text,numeric) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION public.quota_seed() TO cp_ingest;
GRANT EXECUTE ON FUNCTION public.quota_state_upsert(text,public.quota_state_input[],public.quota_state_project_input[]) TO cp_ingest;
GRANT EXECUTE ON FUNCTION public.quota_anomaly_report(uuid,timestamptz,text,numeric) TO cp_ingest;
RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
