-- R-11. The verifier needs affected object IDs and a presence bit only.
-- No SELECT on enc_identity, object_key, or any extra export column.
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;
CREATE FUNCTION public.export_keys_left(project uuid, before timestamptz)
RETURNS TABLE (export_id uuid, key_present boolean)
LANGUAGE plpgsql STABLE SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
DECLARE names text[];
BEGIN
  IF session_user <> ALL (ARRAY['cp_deletion_runner']::name[]) THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;
  -- Use the persisted fence and the union of keys at the same instant.
  -- An invented cut must never look like an empty set of exports.
  SELECT array_agg(DISTINCT k) INTO names
  FROM public.deletion_job j CROSS JOIN LATERAL unnest(j.property_keys) AS keys(k)
  WHERE j.project_id=export_keys_left.project AND j.kind='property_keys'
    AND j.fenced_at=export_keys_left.before AND j.state IN ('deleting.purging','deleting.verifying');
  IF names IS NULL OR NOT isfinite(export_keys_left.before) OR export_keys_left.before>now() THEN
    RAISE EXCEPTION USING ERRCODE='22023', MESSAGE='invalid export verification cut';
  END IF;

  -- The request expires a ready export exactly at its fence. A matched
  -- filter value becomes JSON null, so looking up the original string
  -- alone would silently lose the very exports whose deletion we verify.
  RETURN QUERY
  SELECT e.id, e.enc_identity IS NOT NULL
  FROM public.export e
  WHERE e.project_id=export_keys_left.project AND e.created_at<=export_keys_left.before
    AND (e.expires_at IS NULL OR e.expires_at>=export_keys_left.before)
    AND (COALESCE(e.request->'datasets','[]'::jsonb) ? 'breakdowns'
      OR EXISTS (
        SELECT 1 FROM jsonb_array_elements_text(COALESCE(e.request->'filters','[]'::jsonb)) f
        -- Sequential deletions can redact different filters while
        -- keeping the first finished_at. A null has lost its key name.
        WHERE f IS NULL
           OR (split_part(f,':',1)='prop' AND split_part(f,':',2)=ANY(names))))
  ORDER BY e.id;
END
$function$;
REVOKE ALL ON FUNCTION public.export_keys_left(uuid,timestamptz) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION public.export_keys_left(uuid,timestamptz) TO cp_deletion_runner;
RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
