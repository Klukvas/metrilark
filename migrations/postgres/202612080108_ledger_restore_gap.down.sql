-- Restore fail-closed stub for ledger_restore_gap (2-03 / pre-S7).
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

CREATE OR REPLACE FUNCTION public.ledger_restore_gap(
  organization_id uuid,
  project_id uuid,
  env_kind text,
  source_class text,
  hour_utc timestamptz,
  units bigint,
  proof jsonb
) RETURNS uuid
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp
AS $function$
BEGIN
  RAISE EXCEPTION USING ERRCODE = '0A000', MESSAGE = 'function implementation is not available in this stage';
END
$function$;

ALTER FUNCTION public.ledger_restore_gap(uuid, uuid, text, text, timestamptz, bigint, jsonb) OWNER TO cp_owner;
REVOKE ALL ON FUNCTION public.ledger_restore_gap(uuid, uuid, text, text, timestamptz, bigint, jsonb) FROM PUBLIC;

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
