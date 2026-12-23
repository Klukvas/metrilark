-- 4-06 S2: back to the 1-03 fail-closed export_open (owner and ACL have not
-- changed) and without the A-1/D-6 export column grants.
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

CREATE OR REPLACE FUNCTION public.export_open(id uuid, user_id uuid) RETURNS bytea
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
BEGIN
  IF session_user <> ALL (ARRAY['cp_api']::name[]) THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;
  RAISE EXCEPTION USING ERRCODE = '0A000', MESSAGE = 'function implementation is not available in this stage';
END
$function$;

REVOKE UPDATE ("finished_at", "object_key") ON TABLE public."export" FROM "cp_janitor";
REVOKE SELECT ("size_bytes") ON TABLE public."export" FROM "cp_janitor";
REVOKE UPDATE ("expires_at") ON TABLE public."export" FROM "cp_api";

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
