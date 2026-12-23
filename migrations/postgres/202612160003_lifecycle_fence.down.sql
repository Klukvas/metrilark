-- 4-06 S4: back to the fail-closed stage-1 lifecycle_fence and
-- lifecycle_cancel_from_copy (owner and ACL have not changed); the internal
-- fence helper goes away.
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

CREATE OR REPLACE FUNCTION public.lifecycle_fence(deletion_job_id uuid) RETURNS bigint
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
BEGIN
  IF session_user <> ALL (ARRAY['cp_deletion_runner']::name[]) THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;
  RAISE EXCEPTION USING ERRCODE = '0A000', MESSAGE = 'function implementation is not available in this stage';
END
$function$;

CREATE OR REPLACE FUNCTION public.lifecycle_cancel_from_copy(deletion_job_id uuid, lifecycle_seq bigint, at timestamptz) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
BEGIN
  IF session_user <> ALL (ARRAY['cp_deletion_runner']::name[]) THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;
  RAISE EXCEPTION USING ERRCODE = '0A000', MESSAGE = 'function implementation is not available in this stage';
END
$function$;

DROP FUNCTION public.lifecycle_fence_effects(uuid, text);

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
