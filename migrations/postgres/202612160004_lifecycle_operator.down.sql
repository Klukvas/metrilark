-- 4-06 S6: back to the fail-closed stage-1 lifecycle_cancel_operator and
-- lifecycle_fence_break_glass (owner and ACL have not changed).
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

CREATE OR REPLACE FUNCTION public.lifecycle_cancel_operator(deletion_job_id uuid, reason text) RETURNS bigint
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
BEGIN
  IF session_user <> ALL (ARRAY['cp_operator_cli']::name[]) THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;
  RAISE EXCEPTION USING ERRCODE = '0A000', MESSAGE = 'function implementation is not available in this stage';
END
$function$;

CREATE OR REPLACE FUNCTION public.lifecycle_fence_break_glass(target_kind text, target_id uuid, request_ref text) RETURNS bigint
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
BEGIN
  IF session_user <> ALL (ARRAY['cp_operator_cli']::name[]) THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;
  RAISE EXCEPTION USING ERRCODE = '0A000', MESSAGE = 'function implementation is not available in this stage';
END
$function$;

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
