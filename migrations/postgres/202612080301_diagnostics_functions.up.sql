-- 3-06 S1: SECURITY DEFINER helpers for diagnostic token, ingest outcome and SDK seen.
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

CREATE TYPE public.ingest_outcome_hourly_input AS (
  project_id uuid,
  environment_id uuid,
  source_class text,
  hour_utc timestamptz,
  outcome text,
  events bigint
);
CREATE TYPE public.ingest_outcome_last_input AS (
  project_id uuid,
  environment_id uuid,
  source_class text,
  last_accepted_at timestamptz,
  last_rejected_at timestamptz,
  last_reject_code text
);
CREATE TYPE public.sdk_seen_input AS (
  project_id uuid,
  environment_id uuid,
  source_class text,
  sdk_name text,
  major smallint,
  minor smallint,
  patch smallint
);

DO $type_acl$
DECLARE item record;
BEGIN
  FOR item IN
    SELECT t.typname, a.grantee
    FROM pg_type t
    CROSS JOIN LATERAL aclexplode(t.typacl) a
    WHERE t.typnamespace = 'public'::regnamespace
      AND t.typname IN (
        'ingest_outcome_hourly_input',
        'ingest_outcome_last_input',
        'sdk_seen_input'
      )
      AND a.grantee <> t.typowner
  LOOP
    EXECUTE format(
      'REVOKE ALL ON TYPE public.%I FROM %s',
      item.typname,
      CASE WHEN item.grantee = 0 THEN 'PUBLIC' ELSE quote_ident(pg_get_userbyid(item.grantee)) END
    );
  END LOOP;
END
$type_acl$;
REVOKE ALL ON TYPE public.ingest_outcome_hourly_input, public.ingest_outcome_last_input, public.sdk_seen_input FROM PUBLIC;

CREATE FUNCTION public.diagnostic_token_lookup(
  token_hash bytea,
  project_id uuid,
  environment_id uuid,
  source_class text
)
RETURNS TABLE(token_id uuid, status text)
LANGUAGE plpgsql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
DECLARE
  row public.diagnostic_token%ROWTYPE;
BEGIN
  IF session_user <> 'cp_ingest' THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;
  IF token_hash IS NULL OR octet_length(token_hash) <> 32
     OR project_id IS NULL OR environment_id IS NULL
     OR source_class IS NULL OR source_class NOT IN ('public_browser', 'trusted_server') THEN
    RAISE EXCEPTION USING ERRCODE = '22023', MESSAGE = 'invalid diagnostic_token_lookup arguments';
  END IF;

  SELECT t.* INTO row
  FROM public.diagnostic_token t
  WHERE t.token_hash = diagnostic_token_lookup.token_hash;

  IF NOT FOUND OR row.project_id <> diagnostic_token_lookup.project_id THEN
    token_id := NULL;
    status := 'unknown';
    RETURN NEXT;
    RETURN;
  END IF;

  token_id := row.id;
  IF row.environment_id <> diagnostic_token_lookup.environment_id
     OR row.source_class <> diagnostic_token_lookup.source_class THEN
    status := 'binding_mismatch';
  ELSIF row.replaced_at IS NOT NULL THEN
    status := 'replaced';
  ELSIF row.expires_at <= now() THEN
    status := 'expired';
  ELSIF cardinality(row.used_event_tags) >= 10 THEN
    status := 'exhausted';
  ELSE
    status := 'ok';
  END IF;
  RETURN NEXT;
END
$function$;

CREATE FUNCTION public.diagnostic_token_reserve(
  token_id uuid,
  project_id uuid,
  environment_id uuid,
  source_class text,
  event_tag bytea
)
RETURNS text
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
DECLARE
  row public.diagnostic_token%ROWTYPE;
BEGIN
  IF session_user <> 'cp_ingest' THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;
  IF token_id IS NULL OR project_id IS NULL OR environment_id IS NULL
     OR source_class IS NULL OR source_class NOT IN ('public_browser', 'trusted_server')
     OR event_tag IS NULL OR octet_length(event_tag) <> 8 THEN
    RAISE EXCEPTION USING ERRCODE = '22023', MESSAGE = 'invalid diagnostic_token_reserve arguments';
  END IF;

  SELECT t.* INTO row
  FROM public.diagnostic_token t
  WHERE t.id = diagnostic_token_reserve.token_id
  FOR UPDATE;

  IF NOT FOUND OR row.project_id <> diagnostic_token_reserve.project_id THEN
    RETURN 'unknown';
  END IF;
  IF row.environment_id <> diagnostic_token_reserve.environment_id
     OR row.source_class <> diagnostic_token_reserve.source_class THEN
    RETURN 'binding_mismatch';
  END IF;
  IF row.replaced_at IS NOT NULL THEN
    RETURN 'replaced';
  END IF;
  IF row.expires_at <= now() THEN
    RETURN 'expired';
  END IF;
  IF event_tag = ANY (row.used_event_tags) THEN
    RETURN 'ok';
  END IF;
  IF cardinality(row.used_event_tags) >= 10 THEN
    RETURN 'exhausted';
  END IF;

  UPDATE public.diagnostic_token t
     SET used_event_tags = t.used_event_tags || ARRAY[diagnostic_token_reserve.event_tag]
   WHERE t.id = diagnostic_token_reserve.token_id;
  RETURN 'ok';
END
$function$;

CREATE FUNCTION public.diagnostic_token_outcome(
  token_id uuid,
  project_id uuid,
  outcome text
)
RETURNS void
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
DECLARE
  attempt_at timestamptz := clock_timestamp();
BEGIN
  IF session_user <> 'cp_ingest' THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;
  IF token_id IS NULL OR project_id IS NULL OR outcome IS NULL OR outcome NOT IN (
    'accepted',
    'diagnostic_token_expired',
    'diagnostic_token_exhausted',
    'diagnostic_token_replaced',
    'diagnostic_token_mismatch',
    'invalid_payload',
    'payload_too_large',
    'invalid_occurred_at',
    'event_too_old',
    'hostname_not_allowed',
    'event_name_blocked',
    'quota_exceeded',
    'rate_limited',
    'temporarily_unavailable'
  ) THEN
    RAISE EXCEPTION USING ERRCODE = '22023', MESSAGE = 'invalid diagnostic_token_outcome arguments';
  END IF;

  UPDATE public.diagnostic_token t
     SET last_outcome = diagnostic_token_outcome.outcome,
         last_attempt_at = attempt_at
   WHERE t.id = diagnostic_token_outcome.token_id
     AND t.project_id = diagnostic_token_outcome.project_id
     AND (t.last_attempt_at IS NULL OR t.last_attempt_at < attempt_at);
END
$function$;

CREATE FUNCTION public.ingest_outcome_report(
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

CREATE FUNCTION public.sdk_seen_report(
  instance_id text,
  rows public.sdk_seen_input[]
)
RETURNS integer
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
DECLARE
  item public.sdk_seen_input;
  lifecycle text;
  env_project uuid;
  seen_hour timestamptz := date_trunc('hour', now() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC';
  skipped integer := 0;
BEGIN
  IF session_user <> 'cp_ingest' THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;
  IF instance_id IS NULL OR instance_id !~ '^[a-z0-9-]{1,64}$' THEN
    RAISE EXCEPTION USING ERRCODE = '22023', MESSAGE = 'invalid instance_id';
  END IF;
  IF rows IS NULL
     OR (cardinality(rows) > 0 AND array_ndims(rows) IS DISTINCT FROM 1)
     OR COALESCE(cardinality(rows), 0) > 1000 THEN
    RAISE EXCEPTION USING ERRCODE = '22023', MESSAGE = 'invalid sdk_seen_report payload';
  END IF;

  IF cardinality(rows) > 0 THEN
    FOREACH item IN ARRAY rows LOOP
      IF item.project_id IS NULL OR item.environment_id IS NULL
         OR item.source_class IS NULL OR item.source_class NOT IN ('public_browser', 'trusted_server')
         OR item.sdk_name IS NULL OR item.sdk_name NOT IN ('browser', 'node')
         OR item.major IS NULL OR item.minor IS NULL OR item.patch IS NULL
         OR item.major < 0 OR item.minor < 0 OR item.patch < 0 THEN
        RAISE EXCEPTION USING ERRCODE = '22023', MESSAGE = 'invalid sdk_seen row';
      END IF;

      IF (item.source_class = 'public_browser' AND item.sdk_name <> 'browser')
         OR (item.source_class = 'trusted_server' AND item.sdk_name <> 'node')
         OR NOT EXISTS (
           SELECT 1 FROM public.sdk_release r
           WHERE r.sdk_name = item.sdk_name
             AND r.major = item.major
             AND r.minor = item.minor
             AND r.patch = item.patch
         ) THEN
        skipped := skipped + 1;
        CONTINUE;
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

      INSERT INTO public.sdk_version_seen AS s (
        project_id, environment_id, source_class, sdk_name, major, minor, patch,
        first_seen_at, last_seen_at, hours_seen
      ) VALUES (
        item.project_id, item.environment_id, item.source_class, item.sdk_name,
        item.major, item.minor, item.patch, seen_hour, seen_hour, 1
      )
      ON CONFLICT ON CONSTRAINT sdk_version_seen_pkey DO UPDATE
        SET last_seen_at = EXCLUDED.last_seen_at,
            hours_seen = s.hours_seen + 1
      WHERE s.last_seen_at < EXCLUDED.last_seen_at;
    END LOOP;
  END IF;

  IF NOT EXISTS (SELECT 1 FROM public.sdk_seen_flush f WHERE f.instance_id = sdk_seen_report.instance_id)
     AND (
       SELECT count(*) FROM public.sdk_seen_flush f
       WHERE f.flushed_at >= now() - interval '7 days'
     ) >= 16 THEN
    RAISE EXCEPTION USING ERRCODE = '54000', MESSAGE = 'sdk_seen_flush instance limit';
  END IF;

  INSERT INTO public.sdk_seen_flush (instance_id, flushed_at)
  VALUES (sdk_seen_report.instance_id, now())
  ON CONFLICT ON CONSTRAINT sdk_seen_flush_pkey DO UPDATE
    SET flushed_at = EXCLUDED.flushed_at;

  RETURN skipped;
END
$function$;

DO $function_acl$
DECLARE item record;
BEGIN
  FOR item IN
    SELECT f.oid::regprocedure AS identity, a.grantee
    FROM pg_proc f
    CROSS JOIN LATERAL aclexplode(f.proacl) a
    WHERE f.pronamespace = 'public'::regnamespace
      AND f.proname = ANY (ARRAY[
        'diagnostic_token_lookup',
        'diagnostic_token_reserve',
        'diagnostic_token_outcome',
        'ingest_outcome_report',
        'sdk_seen_report'
      ])
      AND a.grantee <> f.proowner
  LOOP
    EXECUTE format(
      'REVOKE ALL ON FUNCTION %s FROM %s',
      item.identity,
      CASE WHEN item.grantee = 0 THEN 'PUBLIC' ELSE quote_ident(pg_get_userbyid(item.grantee)) END
    );
  END LOOP;
END
$function_acl$;

ALTER FUNCTION public.diagnostic_token_lookup(bytea, uuid, uuid, text) OWNER TO cp_owner;
ALTER FUNCTION public.diagnostic_token_reserve(uuid, uuid, uuid, text, bytea) OWNER TO cp_owner;
ALTER FUNCTION public.diagnostic_token_outcome(uuid, uuid, text) OWNER TO cp_owner;
ALTER FUNCTION public.ingest_outcome_report(text, public.ingest_outcome_hourly_input[], public.ingest_outcome_last_input[]) OWNER TO cp_owner;
ALTER FUNCTION public.sdk_seen_report(text, public.sdk_seen_input[]) OWNER TO cp_owner;

REVOKE ALL ON FUNCTION public.diagnostic_token_lookup(bytea, uuid, uuid, text) FROM PUBLIC;
REVOKE ALL ON FUNCTION public.diagnostic_token_reserve(uuid, uuid, uuid, text, bytea) FROM PUBLIC;
REVOKE ALL ON FUNCTION public.diagnostic_token_outcome(uuid, uuid, text) FROM PUBLIC;
REVOKE ALL ON FUNCTION public.ingest_outcome_report(text, public.ingest_outcome_hourly_input[], public.ingest_outcome_last_input[]) FROM PUBLIC;
REVOKE ALL ON FUNCTION public.sdk_seen_report(text, public.sdk_seen_input[]) FROM PUBLIC;

GRANT EXECUTE ON FUNCTION public.diagnostic_token_lookup(bytea, uuid, uuid, text) TO cp_ingest;
GRANT EXECUTE ON FUNCTION public.diagnostic_token_reserve(uuid, uuid, uuid, text, bytea) TO cp_ingest;
GRANT EXECUTE ON FUNCTION public.diagnostic_token_outcome(uuid, uuid, text) TO cp_ingest;
GRANT EXECUTE ON FUNCTION public.ingest_outcome_report(text, public.ingest_outcome_hourly_input[], public.ingest_outcome_last_input[]) TO cp_ingest;
GRANT EXECUTE ON FUNCTION public.sdk_seen_report(text, public.sdk_seen_input[]) TO cp_ingest;

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
