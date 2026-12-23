-- 3-06 S4: lookup by (token_hash, project_id) so a foreign hash is
-- indistinguishable from a miss (S3 review minor).
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

CREATE OR REPLACE FUNCTION public.diagnostic_token_lookup(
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
  WHERE t.token_hash = diagnostic_token_lookup.token_hash
    AND t.project_id = diagnostic_token_lookup.project_id;

  IF NOT FOUND THEN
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

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
