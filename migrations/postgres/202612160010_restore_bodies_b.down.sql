-- 4-07 S6: back to the 1-03 fail-closed stubs of deletion_registry_restore
-- and lifecycle_reconcile_apply (owner and EXECUTE unchanged), without
-- registry_orphan_insert.
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

DROP FUNCTION public.registry_orphan_insert(uuid, uuid);

CREATE OR REPLACE FUNCTION public.deletion_registry_restore(entry jsonb, lower_bound bigint) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
BEGIN
  IF session_user <> ALL (ARRAY['cp_failover']::name[]) THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;
  RAISE EXCEPTION USING ERRCODE = '0A000', MESSAGE = 'function implementation is not available in this stage';
END
$function$;

CREATE OR REPLACE FUNCTION public.lifecycle_reconcile_apply(target_kind text, target_id uuid, deletion_job_id uuid, event text, lifecycle_seq bigint, at timestamptz, purge_after timestamptz) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
BEGIN
  IF session_user <> ALL (ARRAY['cp_failover']::name[]) THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;
  RAISE EXCEPTION USING ERRCODE = '0A000', MESSAGE = 'function implementation is not available in this stage';
END
$function$;

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
