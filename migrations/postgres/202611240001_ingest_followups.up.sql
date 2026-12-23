-- 2-29: the rest of the 2-02 acceptance. Applied migrations stay untouched.
-- 1. The salt rotator cycle holds one session with an advisory lock under a
--    30 s client limit (crates/ingestion/src/salt.rs, CYCLE_LIMIT). A statement
--    stuck on a lock or on VACUUM must end on the server before that limit.
-- 2. backend_key_touch gets its ready body; owner, ACL and the session_user
--    defense of the 1-03 signature stay as they are.
-- 3. project_materialize_timezone leaves a purged project (timezone NULL)
--    alone, so a purge cannot get its zone written back by the trigger.
ALTER ROLE salt_rotator SET lock_timeout = '5s';
ALTER ROLE salt_rotator SET statement_timeout = '25s';

GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

-- The hour is truncated in UTC: a caller session TimeZone with a non-hour
-- offset would otherwise yield a half-hour stamp. The predicate on the target
-- values keeps repeated calls within one hour from writing a row version.
CREATE OR REPLACE FUNCTION public.backend_key_touch(id uuid, from_browser boolean) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
DECLARE touched_hour timestamptz := date_trunc('hour', now(), 'UTC');
BEGIN
  IF session_user <> ALL (ARRAY['cp_ingest']::name[]) THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;
  UPDATE public.backend_key AS k
     SET last_used_at = touched_hour,
         browser_use_seen_at = CASE WHEN backend_key_touch.from_browser THEN touched_hour ELSE k.browser_use_seen_at END
   WHERE k.id = backend_key_touch.id
     AND k.revoked_at IS NULL
     AND k.suspended_at IS NULL
     AND (k.expires_at IS NULL OR k.expires_at > now())
     AND (k.last_used_at IS DISTINCT FROM touched_hour
          OR (backend_key_touch.from_browser AND k.browser_use_seen_at IS DISTINCT FROM touched_hour));
END
$function$;

CREATE OR REPLACE FUNCTION public.project_materialize_timezone() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
BEGIN
  IF NEW.timezone IS NULL THEN
    RETURN NEW;
  END IF;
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
