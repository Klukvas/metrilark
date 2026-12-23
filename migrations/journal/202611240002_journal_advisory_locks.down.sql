-- Restores PUBLIC EXECUTE on the advisory functions of pg_catalog as the catalog
-- had it (no ACL), removes the five leader functions and restores the S7 body of
-- journal.cleanup_session.
REVOKE EXECUTE ON FUNCTION pg_catalog.pg_advisory_xact_lock(bigint) FROM ingest_writer;
REVOKE EXECUTE ON FUNCTION pg_catalog.pg_try_advisory_lock(integer, integer), pg_catalog.pg_advisory_unlock(integer, integer) FROM journal_owner;
GRANT EXECUTE ON FUNCTION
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
  TO PUBLIC;
-- The GRANT leaves an explicit ACL that says what the default says. Before this
-- migration these functions had no ACL at all, and the exact audit of that
-- schema compares the raw catalog value with template1. No GRANT or REVOKE can
-- write a NULL back, so the catalog row is restored directly, and only where
-- the ACL is exactly the default one: a foreign grant is never dropped here.
UPDATE pg_catalog.pg_proc AS p SET proacl = NULL
WHERE p.pronamespace = 'pg_catalog'::pg_catalog.regnamespace AND p.proname LIKE '%advisory%'
  AND (SELECT pg_catalog.array_agg(a::text ORDER BY a::text) FROM pg_catalog.unnest(p.proacl) AS a)
    = (SELECT pg_catalog.array_agg(a::text ORDER BY a::text) FROM pg_catalog.unnest(pg_catalog.acldefault('f', p.proowner)) AS a);
DROP FUNCTION journal.processing_leader_try();
DROP FUNCTION journal.sampler_leader_try();
DROP FUNCTION journal.cleanup_leader_release();
DROP FUNCTION journal.cleanup_leader_try();
DROP FUNCTION journal.lifecycle_leader_try();

SET LOCAL ROLE journal_owner;

CREATE OR REPLACE FUNCTION journal.cleanup_session()
RETURNS void
LANGUAGE plpgsql STABLE SECURITY INVOKER SET search_path = pg_catalog, pg_temp AS $function$
BEGIN
  IF session_user IS DISTINCT FROM 'journal_maint' THEN
    RAISE EXCEPTION 'cleanup: session_user must be journal_maint' USING ERRCODE = '42501';
  END IF;
  IF pg_catalog.current_setting('transaction_isolation') IS DISTINCT FROM 'repeatable read' THEN
    RAISE EXCEPTION 'cleanup: repeatable read is required' USING ERRCODE = '25001';
  END IF;
  IF NOT EXISTS (
    SELECT FROM pg_catalog.pg_locks AS l
    WHERE l.locktype = 'advisory' AND l.granted AND l.pid = pg_catalog.pg_backend_pid()
      AND l.classid = 10601::oid AND l.objid = 4::oid AND l.objsubid = 2::int2
  ) THEN
    RAISE EXCEPTION 'cleanup: session lock 10601,4 is required' USING ERRCODE = '55000';
  END IF;
END
$function$;
RESET ROLE;
