-- 4-06 S2: the ready export_open body (owner and ACL of 1-03 unchanged) and
-- the export column grants of findings A-1 and D-6.
-- export_open is the only reader of export.enc_identity. The API checks the
-- path organization, the creator, the project state and readiness before the
-- call (S12); the body repeats the checks that guard the key itself:
--   P0002 export not found - no row, another creator, or no membership of
--         user_id in export.organization_id (a foreign export looks absent);
--   MLK05 export_not_ready - queued, running or failed;
--   MLK05 export_expired   - expired, expires_at <= now(), or an active
--         property_key hold of the export's project that the export touches
--         (a breakdowns dataset or a prop:<key> filter), as in the
--         property_keys_delete_request exports_purge predicate.
-- FOR SHARE keeps a concurrent shred from expiring the row between the checks
-- and the key read; the key read is the last statement.
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

CREATE OR REPLACE FUNCTION public.export_open(id uuid, user_id uuid) RETURNS bytea
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
#variable_conflict use_column
DECLARE org uuid; held_project uuid; creator uuid; export_state text;
  expiry timestamptz; export_request jsonb; identity bytea;
BEGIN
  IF session_user <> ALL (ARRAY['cp_api']::name[]) THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;
  SELECT e.organization_id,e.project_id,e.requested_by,e.state,e.expires_at,e.request
    INTO org,held_project,creator,export_state,expiry,export_request
    FROM public.export e WHERE e.id=export_open.id FOR SHARE;
  IF NOT FOUND OR creator IS DISTINCT FROM export_open.user_id OR NOT EXISTS (
      SELECT 1 FROM public.membership m WHERE m.organization_id=org AND m.user_id=export_open.user_id
        AND m.role IN ('owner','admin','viewer')) THEN
    RAISE EXCEPTION USING ERRCODE='P0002', MESSAGE='export not found';
  END IF;
  IF export_state IN ('queued','running','failed') THEN
    RAISE EXCEPTION USING ERRCODE='MLK05', MESSAGE='export_not_ready';
  END IF;
  IF export_state<>'ready' OR expiry IS NULL OR expiry<=now() OR EXISTS (
      SELECT 1 FROM public.registry_hold h WHERE h.kind='property_key' AND h.project_id=held_project
        AND h.confirmed_at IS NULL AND h.voided_at IS NULL
        AND (COALESCE(export_request->'datasets','[]'::jsonb) ? 'breakdowns' OR EXISTS (
          SELECT 1 FROM jsonb_array_elements_text(COALESCE(export_request->'filters','[]'::jsonb)) f
          WHERE split_part(f,':',1)='prop' AND split_part(f,':',2)=h.key_name))) THEN
    RAISE EXCEPTION USING ERRCODE='MLK05', MESSAGE='export_expired';
  END IF;
  SELECT e.enc_identity INTO identity FROM public.export e WHERE e.id=export_open.id;
  RETURN identity;
END
$function$;

-- A-1: the export job sets expires_at with ready; the janitor stamps
-- finished_at on timeout. D-6: the janitor counts stored bytes by size_bytes
-- and clears object_key once the object is gone. None of them reads the key.
GRANT UPDATE ("expires_at") ON TABLE public."export" TO "cp_api";
GRANT SELECT ("size_bytes") ON TABLE public."export" TO "cp_janitor";
GRANT UPDATE ("finished_at", "object_key") ON TABLE public."export" TO "cp_janitor";

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
