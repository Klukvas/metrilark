-- 3-06 S3: hard 16-row ceiling on ingest_outcome_flush first inserts (review minor).
-- SECURITY DEFINER body runs as cp_owner, which holds EXECUTE on pg_advisory_xact_lock.
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

CREATE OR REPLACE FUNCTION public.ingest_outcome_report(
  instance_id text,
  hourly public.ingest_outcome_hourly_input[],
  last_rows public.ingest_outcome_last_input[]
)
RETURNS void
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
DECLARE
  item public.ingest_outcome_hourly_input;
  last_item public.ingest_outcome_last_input;
  lifecycle text;
  env_project uuid;
  accepted_at timestamptz;
  rejected_at timestamptz;
BEGIN
  IF session_user <> 'cp_ingest' THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;
  IF instance_id IS NULL OR instance_id !~ '^[a-z0-9-]{1,64}$' THEN
    RAISE EXCEPTION USING ERRCODE = '22023', MESSAGE = 'invalid instance_id';
  END IF;
  IF hourly IS NULL OR last_rows IS NULL
     OR (cardinality(hourly) > 0 AND array_ndims(hourly) IS DISTINCT FROM 1)
     OR (cardinality(last_rows) > 0 AND array_ndims(last_rows) IS DISTINCT FROM 1)
     OR COALESCE(cardinality(hourly), 0) + COALESCE(cardinality(last_rows), 0) > 1000 THEN
    RAISE EXCEPTION USING ERRCODE = '22023', MESSAGE = 'invalid ingest_outcome_report payload';
  END IF;

  IF cardinality(hourly) > 0 THEN
    FOREACH item IN ARRAY hourly LOOP
      IF item.project_id IS NULL OR item.environment_id IS NULL
         OR item.source_class IS NULL OR item.source_class NOT IN ('public_browser', 'trusted_server')
         OR item.hour_utc IS NULL OR NOT isfinite(item.hour_utc)
         OR item.hour_utc <> date_trunc('hour', item.hour_utc AT TIME ZONE 'UTC') AT TIME ZONE 'UTC'
         OR item.hour_utc < now() - interval '2 hours'
         OR item.hour_utc > now() + interval '5 minutes'
         OR item.outcome IS NULL OR item.outcome NOT IN (
           'accepted', 'invalid_payload', 'payload_too_large', 'invalid_occurred_at',
           'event_too_old', 'hostname_not_allowed', 'event_name_blocked',
           'diagnostic_token_invalid', 'quota_exceeded', 'rate_limited', 'temporarily_unavailable'
         )
         OR item.events IS NULL OR item.events < 0 OR item.events > 100000000 THEN
        RAISE EXCEPTION USING ERRCODE = '22023', MESSAGE = 'invalid ingest_outcome_hourly row';
      END IF;

      SELECT e.project_id INTO env_project
      FROM public.environment e
      WHERE e.id = item.environment_id;
      IF env_project IS DISTINCT FROM item.project_id THEN
        RAISE EXCEPTION USING ERRCODE = '22023', MESSAGE = 'environment does not belong to project';
      END IF;

      SELECT o.lifecycle_state INTO lifecycle
      FROM public.project p
      JOIN public.organization o ON o.id = p.organization_id
      WHERE p.id = item.project_id
      FOR SHARE OF o;
      IF NOT FOUND OR lifecycle IN ('deleting.fenced', 'deleting.purging', 'deleting.verifying', 'deleted') THEN
        CONTINUE;
      END IF;

      INSERT INTO public.ingest_outcome_hourly AS h (
        project_id, environment_id, source_class, hour_utc, outcome, events
      ) VALUES (
        item.project_id, item.environment_id, item.source_class, item.hour_utc, item.outcome, item.events
      )
      ON CONFLICT ON CONSTRAINT ingest_outcome_hourly_pkey DO UPDATE
        SET events = h.events + EXCLUDED.events;
    END LOOP;
  END IF;

  IF cardinality(last_rows) > 0 THEN
    FOREACH last_item IN ARRAY last_rows LOOP
      IF last_item.project_id IS NULL OR last_item.environment_id IS NULL
         OR last_item.source_class IS NULL OR last_item.source_class NOT IN ('public_browser', 'trusted_server')
         OR (last_item.last_accepted_at IS NULL AND last_item.last_rejected_at IS NULL)
         OR (last_item.last_rejected_at IS NULL) <> (last_item.last_reject_code IS NULL)
         OR (last_item.last_reject_code IS NOT NULL AND last_item.last_reject_code NOT IN (
           'invalid_payload', 'payload_too_large', 'invalid_occurred_at', 'event_too_old',
           'hostname_not_allowed', 'event_name_blocked', 'diagnostic_token_invalid',
           'quota_exceeded', 'rate_limited', 'temporarily_unavailable'
         ))
         OR (last_item.last_accepted_at IS NOT NULL AND NOT isfinite(last_item.last_accepted_at))
         OR (last_item.last_rejected_at IS NOT NULL AND NOT isfinite(last_item.last_rejected_at)) THEN
        RAISE EXCEPTION USING ERRCODE = '22023', MESSAGE = 'invalid ingest_last row';
      END IF;

      SELECT e.project_id INTO env_project
      FROM public.environment e
      WHERE e.id = last_item.environment_id;
      IF env_project IS DISTINCT FROM last_item.project_id THEN
        RAISE EXCEPTION USING ERRCODE = '22023', MESSAGE = 'environment does not belong to project';
      END IF;

      SELECT o.lifecycle_state INTO lifecycle
      FROM public.project p
      JOIN public.organization o ON o.id = p.organization_id
      WHERE p.id = last_item.project_id
      FOR SHARE OF o;
      IF NOT FOUND OR lifecycle IN ('deleting.fenced', 'deleting.purging', 'deleting.verifying', 'deleted') THEN
        CONTINUE;
      END IF;

      accepted_at := CASE
        WHEN last_item.last_accepted_at IS NULL THEN NULL
        ELSE least(last_item.last_accepted_at, now())
      END;
      rejected_at := CASE
        WHEN last_item.last_rejected_at IS NULL THEN NULL
        ELSE least(last_item.last_rejected_at, now())
      END;

      INSERT INTO public.ingest_last AS l (
        project_id, environment_id, source_class,
        last_accepted_at, last_rejected_at, last_reject_code
      ) VALUES (
        last_item.project_id, last_item.environment_id, last_item.source_class,
        accepted_at, rejected_at, last_item.last_reject_code
      )
      ON CONFLICT ON CONSTRAINT ingest_last_pkey DO UPDATE
        SET last_accepted_at = GREATEST(l.last_accepted_at, EXCLUDED.last_accepted_at),
            last_rejected_at = CASE
              WHEN EXCLUDED.last_rejected_at IS NULL THEN l.last_rejected_at
              WHEN l.last_rejected_at IS NULL OR EXCLUDED.last_rejected_at >= l.last_rejected_at
                THEN EXCLUDED.last_rejected_at
              ELSE l.last_rejected_at
            END,
            last_reject_code = CASE
              WHEN EXCLUDED.last_rejected_at IS NULL THEN l.last_reject_code
              WHEN l.last_rejected_at IS NULL OR EXCLUDED.last_rejected_at >= l.last_rejected_at
                THEN EXCLUDED.last_reject_code
              ELSE l.last_reject_code
            END;
    END LOOP;
  END IF;

  -- Fixed key 1296389306: serialize first-insert cardinality of ingest_outcome_flush
  -- so two parallel new instance_id reports cannot both pass the 16-row check.
  PERFORM pg_catalog.pg_advisory_xact_lock(1296389306::bigint);
  IF NOT EXISTS (SELECT 1 FROM public.ingest_outcome_flush f WHERE f.instance_id = ingest_outcome_report.instance_id)
     AND (
       SELECT count(*) FROM public.ingest_outcome_flush f
       WHERE f.flushed_at >= now() - interval '7 days'
     ) >= 16 THEN
    RAISE EXCEPTION USING ERRCODE = '54000', MESSAGE = 'ingest_outcome_flush instance limit';
  END IF;

  INSERT INTO public.ingest_outcome_flush (instance_id, flushed_at)
  VALUES (ingest_outcome_report.instance_id, now())
  ON CONFLICT ON CONSTRAINT ingest_outcome_flush_pkey DO UPDATE
    SET flushed_at = EXCLUDED.flushed_at;
END
$function$;


RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
