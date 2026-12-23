-- R-22. Resolve the scope from a verifying job, never from a caller's
-- project list. Neither the number of keys nor any key data is returned.
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;
CREATE FUNCTION public.backend_key_metadata_cleared(job uuid)
RETURNS boolean
LANGUAGE plpgsql STABLE SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
DECLARE
  org uuid;
  site uuid;
BEGIN
  IF session_user <> ALL (ARRAY['cp_deletion_runner']::name[]) THEN
    RAISE EXCEPTION USING ERRCODE='42501', MESSAGE='unauthorized function caller';
  END IF;
  SELECT j.organization_id,j.project_id INTO org,site
    FROM public.deletion_job j
   WHERE j.id=backend_key_metadata_cleared.job AND j.state='deleting.verifying'
     AND ((j.kind='project' AND j.project_id IS NOT NULL)
       OR (j.kind='organization' AND j.project_id IS NULL));
  IF NOT FOUND THEN
    RAISE EXCEPTION USING ERRCODE='22023', MESSAGE='invalid metadata verification job';
  END IF;
  RETURN NOT EXISTS (
    SELECT 1
      FROM public.project p
      JOIN public.environment e ON e.project_id=p.id
      JOIN public.backend_key k ON k.environment_id=e.id
     WHERE p.organization_id=org AND (site IS NULL OR p.id=site)
       AND (k.name IS NOT NULL OR k.created_by IS NOT NULL)
  );
END
$function$;
REVOKE ALL ON FUNCTION public.backend_key_metadata_cleared(uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION public.backend_key_metadata_cleared(uuid) TO cp_deletion_runner;
RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
