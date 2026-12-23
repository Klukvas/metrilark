-- Restore the 1-03 fail-closed backend_key_touch, the 2-02 trigger body and
-- the role defaults; owner and ACL have not changed.
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

CREATE OR REPLACE FUNCTION public.backend_key_touch(id uuid, from_browser boolean) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
BEGIN
  IF session_user <> ALL (ARRAY['cp_ingest']::name[]) THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;
  RAISE EXCEPTION USING ERRCODE = '0A000', MESSAGE = 'function implementation is not available in this stage';
END
$function$;

CREATE OR REPLACE FUNCTION public.project_materialize_timezone() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
BEGIN
  IF OLD.timezone_switch_at IS NULL OR OLD.timezone_switch_at > now() OR OLD.timezone IS NULL OR OLD.timezone_next IS NULL THEN
    RETURN NEW;
  END IF;
  IF OLD.timezone_floor_date IS NULL OR (OLD.timezone_switch_at AT TIME ZONE OLD.timezone)::date > OLD.timezone_floor_date THEN
    NEW.timezone_floor_date := (OLD.timezone_switch_at AT TIME ZONE OLD.timezone)::date;
    NEW.timezone_floor_day_start := OLD.timezone_switch_at;
  END IF;
  NEW.timezone := OLD.timezone_next;
  NEW.timezone_effective_at := OLD.timezone_switch_at;
  RETURN NEW;
END
$function$;

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;

ALTER ROLE salt_rotator RESET statement_timeout;
ALTER ROLE salt_rotator RESET lock_timeout;
