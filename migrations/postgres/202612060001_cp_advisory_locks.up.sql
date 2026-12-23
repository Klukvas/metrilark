-- 2-40: close every advisory function of pg_catalog to PUBLIC, same as
-- journal 2-31. The salt rotator key 2020511 is taken only through the
-- SECURITY DEFINER wrappers below (session_user = salt_rotator). Existing
-- product LOGIN callers that still pass a variable key keep a narrow direct
-- EXECUTE, matching ingest_writer's pg_advisory_xact_lock(bigint) on journal-pg:
--   cp_owner  — wrappers and SECURITY DEFINER bodies that call advisory locks;
--   cp_api    — mail lease, quota-notice task lock, auth xact locks.
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

CREATE FUNCTION public.salt_leader_try()
RETURNS boolean
LANGUAGE plpgsql VOLATILE SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
SET row_security = off
AS $function$
BEGIN
  IF session_user OPERATOR(pg_catalog.<>) 'salt_rotator'::pg_catalog.name THEN
    RAISE EXCEPTION 'salt_leader_try: only salt_rotator' USING ERRCODE = '42501';
  END IF;
  -- Idempotent: a second pg_try_advisory_lock would stack a second hold that
  -- one release does not free. Single-key form stores high/low halves with
  -- objsubid = 1 (key 2020511 ⇒ classid 0, objid 2020511).
  IF EXISTS (
    SELECT FROM pg_catalog.pg_locks l
    WHERE l.locktype OPERATOR(pg_catalog.=) 'advisory'::text
      AND l.pid OPERATOR(pg_catalog.=) pg_catalog.pg_backend_pid()
      AND l.database OPERATOR(pg_catalog.=) (
        SELECT d.oid FROM pg_catalog.pg_database d
        WHERE d.datname OPERATOR(pg_catalog.=) pg_catalog.current_database()
      )
      AND l.classid OPERATOR(pg_catalog.=) 0::pg_catalog.oid
      AND l.objid OPERATOR(pg_catalog.=) 2020511::pg_catalog.oid
      AND l.objsubid OPERATOR(pg_catalog.=) 1::pg_catalog.int2
      AND l.mode OPERATOR(pg_catalog.=) 'ExclusiveLock'::text
      AND l.granted
  ) THEN
    RETURN true;
  END IF;
  -- Fixed key of crates/ingestion/src/salt.rs (LOCK_KEY = 2_020_511).
  RETURN pg_catalog.pg_try_advisory_lock(2020511::bigint);
END
$function$;

CREATE FUNCTION public.salt_leader_release()
RETURNS boolean
LANGUAGE plpgsql VOLATILE SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
SET row_security = off
AS $function$
BEGIN
  IF session_user OPERATOR(pg_catalog.<>) 'salt_rotator'::pg_catalog.name THEN
    RAISE EXCEPTION 'salt_leader_release: only salt_rotator' USING ERRCODE = '42501';
  END IF;
  IF NOT EXISTS (
    SELECT FROM pg_catalog.pg_locks l
    WHERE l.locktype OPERATOR(pg_catalog.=) 'advisory'::text
      AND l.pid OPERATOR(pg_catalog.=) pg_catalog.pg_backend_pid()
      AND l.database OPERATOR(pg_catalog.=) (
        SELECT d.oid FROM pg_catalog.pg_database d
        WHERE d.datname OPERATOR(pg_catalog.=) pg_catalog.current_database()
      )
      AND l.classid OPERATOR(pg_catalog.=) 0::pg_catalog.oid
      AND l.objid OPERATOR(pg_catalog.=) 2020511::pg_catalog.oid
      AND l.objsubid OPERATOR(pg_catalog.=) 1::pg_catalog.int2
      AND l.mode OPERATOR(pg_catalog.=) 'ExclusiveLock'::text
      AND l.granted
  ) THEN
    RETURN false;
  END IF;
  RETURN pg_catalog.pg_advisory_unlock(2020511::bigint);
END
$function$;

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;

REVOKE ALL ON FUNCTION public.salt_leader_try(), public.salt_leader_release() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION public.salt_leader_try(), public.salt_leader_release() TO salt_rotator;

REVOKE EXECUTE ON FUNCTION
  pg_catalog.pg_advisory_lock(bigint),
  pg_catalog.pg_advisory_lock(integer, integer),
  pg_catalog.pg_advisory_lock_shared(bigint),
  pg_catalog.pg_advisory_lock_shared(integer, integer),
  pg_catalog.pg_advisory_unlock(bigint),
  pg_catalog.pg_advisory_unlock(integer, integer),
  pg_catalog.pg_advisory_unlock_all(),
  pg_catalog.pg_advisory_unlock_shared(bigint),
  pg_catalog.pg_advisory_unlock_shared(integer, integer),
  pg_catalog.pg_advisory_xact_lock(bigint),
  pg_catalog.pg_advisory_xact_lock(integer, integer),
  pg_catalog.pg_advisory_xact_lock_shared(bigint),
  pg_catalog.pg_advisory_xact_lock_shared(integer, integer),
  pg_catalog.pg_try_advisory_lock(bigint),
  pg_catalog.pg_try_advisory_lock(integer, integer),
  pg_catalog.pg_try_advisory_lock_shared(bigint),
  pg_catalog.pg_try_advisory_lock_shared(integer, integer),
  pg_catalog.pg_try_advisory_xact_lock(bigint),
  pg_catalog.pg_try_advisory_xact_lock(integer, integer),
  pg_catalog.pg_try_advisory_xact_lock_shared(bigint),
  pg_catalog.pg_try_advisory_xact_lock_shared(integer, integer)
  FROM PUBLIC;

GRANT EXECUTE ON FUNCTION
  pg_catalog.pg_try_advisory_lock(bigint),
  pg_catalog.pg_advisory_unlock(bigint),
  pg_catalog.pg_advisory_xact_lock(bigint),
  pg_catalog.pg_advisory_xact_lock(integer, integer)
  TO cp_owner;

GRANT EXECUTE ON FUNCTION
  pg_catalog.pg_try_advisory_lock(bigint),
  pg_catalog.pg_advisory_xact_lock(bigint),
  pg_catalog.pg_advisory_xact_lock(integer, integer)
  TO cp_api;
