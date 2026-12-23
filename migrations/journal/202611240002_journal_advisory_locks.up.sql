-- 2-31 advisory locks of the journal database (council Р1–Р5).
-- Every advisory function of pg_catalog was executable by PUBLIC, so any
-- journal role could take a leader key of class 10601 and silently depose its
-- job. EXECUTE is revoked from PUBLIC on all 21 of them (PostgreSQL 18), and
-- only three direct grants remain:
--   journal_owner  pg_try_advisory_lock(integer, integer), pg_advisory_unlock(integer, integer)
--                  — the SECURITY DEFINER leader functions below;
--   ingest_writer  pg_advisory_xact_lock(bigint) — journal.lock_keys stays
--                  SECURITY INVOKER (Р2).
-- journal.bootstrap_dataset is called by the migration superuser and is unchanged.
--
-- Leader functions: SECURITY DEFINER owner journal_owner, fixed search_path,
-- PUBLIC closed, the key fixed in the body, session_user checked inside. The
-- session lock belongs to the caller's backend. try is idempotent; only the
-- cleanup key has a release, keys 3 and 5 end with the session.
--   lifecycle_leader_try   (10601, 3)  journal_maint
--   cleanup_leader_try     (10601, 4)  journal_maint
--   cleanup_leader_release (10601, 4)  journal_maint
--   sampler_leader_try     (10601, 5)  budget_sampler
--   processing_leader_try  (10601, 1)  worker_reader; EXECUTE only the owner
--                          until 3-02, like journal.commit_processing.
-- cleanup_session additionally requires the exclusive mode of its lock.
SET LOCAL ROLE journal_owner;

CREATE FUNCTION journal.lifecycle_leader_try()
RETURNS boolean
LANGUAGE plpgsql VOLATILE SECURITY DEFINER SET search_path = pg_catalog, journal, pg_temp AS $function$
BEGIN
  IF session_user OPERATOR(pg_catalog.<>) 'journal_maint'::pg_catalog.name THEN
    RAISE EXCEPTION 'lifecycle_leader_try: only journal_maint' USING ERRCODE = '42501';
  END IF;
  -- Idempotent: a second pg_try_advisory_lock would stack a second hold that
  -- one release does not free.
  IF EXISTS (SELECT FROM pg_catalog.pg_locks l WHERE l.locktype OPERATOR(pg_catalog.=) 'advisory'::text
      AND l.pid OPERATOR(pg_catalog.=) pg_catalog.pg_backend_pid()
      AND l.database OPERATOR(pg_catalog.=) (SELECT d.oid FROM pg_catalog.pg_database d WHERE d.datname OPERATOR(pg_catalog.=) pg_catalog.current_database())
      AND l.classid OPERATOR(pg_catalog.=) 10601::pg_catalog.oid AND l.objid OPERATOR(pg_catalog.=) 3::pg_catalog.oid
      AND l.objsubid OPERATOR(pg_catalog.=) 2::pg_catalog.int2 AND l.mode OPERATOR(pg_catalog.=) 'ExclusiveLock'::text AND l.granted) THEN
    RETURN true;
  END IF;
  RETURN pg_catalog.pg_try_advisory_lock(10601, 3);
END
$function$;

CREATE FUNCTION journal.cleanup_leader_try()
RETURNS boolean
LANGUAGE plpgsql VOLATILE SECURITY DEFINER SET search_path = pg_catalog, journal, pg_temp AS $function$
BEGIN
  IF session_user OPERATOR(pg_catalog.<>) 'journal_maint'::pg_catalog.name THEN
    RAISE EXCEPTION 'cleanup_leader_try: only journal_maint' USING ERRCODE = '42501';
  END IF;
  -- Idempotent: a second pg_try_advisory_lock would stack a second hold that
  -- one release does not free.
  IF EXISTS (SELECT FROM pg_catalog.pg_locks l WHERE l.locktype OPERATOR(pg_catalog.=) 'advisory'::text
      AND l.pid OPERATOR(pg_catalog.=) pg_catalog.pg_backend_pid()
      AND l.database OPERATOR(pg_catalog.=) (SELECT d.oid FROM pg_catalog.pg_database d WHERE d.datname OPERATOR(pg_catalog.=) pg_catalog.current_database())
      AND l.classid OPERATOR(pg_catalog.=) 10601::pg_catalog.oid AND l.objid OPERATOR(pg_catalog.=) 4::pg_catalog.oid
      AND l.objsubid OPERATOR(pg_catalog.=) 2::pg_catalog.int2 AND l.mode OPERATOR(pg_catalog.=) 'ExclusiveLock'::text AND l.granted) THEN
    RETURN true;
  END IF;
  RETURN pg_catalog.pg_try_advisory_lock(10601, 4);
END
$function$;

CREATE FUNCTION journal.cleanup_leader_release()
RETURNS boolean
LANGUAGE plpgsql VOLATILE SECURITY DEFINER SET search_path = pg_catalog, journal, pg_temp AS $function$
BEGIN
  IF session_user OPERATOR(pg_catalog.<>) 'journal_maint'::pg_catalog.name THEN
    RAISE EXCEPTION 'cleanup_leader_release: only journal_maint' USING ERRCODE = '42501';
  END IF;
  -- pg_advisory_unlock on a lock this session does not hold raises a WARNING.
  IF NOT EXISTS (SELECT FROM pg_catalog.pg_locks l WHERE l.locktype OPERATOR(pg_catalog.=) 'advisory'::text
      AND l.pid OPERATOR(pg_catalog.=) pg_catalog.pg_backend_pid()
      AND l.database OPERATOR(pg_catalog.=) (SELECT d.oid FROM pg_catalog.pg_database d WHERE d.datname OPERATOR(pg_catalog.=) pg_catalog.current_database())
      AND l.classid OPERATOR(pg_catalog.=) 10601::pg_catalog.oid AND l.objid OPERATOR(pg_catalog.=) 4::pg_catalog.oid
      AND l.objsubid OPERATOR(pg_catalog.=) 2::pg_catalog.int2 AND l.mode OPERATOR(pg_catalog.=) 'ExclusiveLock'::text AND l.granted) THEN
    RETURN false;
  END IF;
  RETURN pg_catalog.pg_advisory_unlock(10601, 4);
END
$function$;

CREATE FUNCTION journal.sampler_leader_try()
RETURNS boolean
LANGUAGE plpgsql VOLATILE SECURITY DEFINER SET search_path = pg_catalog, journal, pg_temp AS $function$
BEGIN
  IF session_user OPERATOR(pg_catalog.<>) 'budget_sampler'::pg_catalog.name THEN
    RAISE EXCEPTION 'sampler_leader_try: only budget_sampler' USING ERRCODE = '42501';
  END IF;
  -- Idempotent: a second pg_try_advisory_lock would stack a second hold that
  -- one release does not free.
  IF EXISTS (SELECT FROM pg_catalog.pg_locks l WHERE l.locktype OPERATOR(pg_catalog.=) 'advisory'::text
      AND l.pid OPERATOR(pg_catalog.=) pg_catalog.pg_backend_pid()
      AND l.database OPERATOR(pg_catalog.=) (SELECT d.oid FROM pg_catalog.pg_database d WHERE d.datname OPERATOR(pg_catalog.=) pg_catalog.current_database())
      AND l.classid OPERATOR(pg_catalog.=) 10601::pg_catalog.oid AND l.objid OPERATOR(pg_catalog.=) 5::pg_catalog.oid
      AND l.objsubid OPERATOR(pg_catalog.=) 2::pg_catalog.int2 AND l.mode OPERATOR(pg_catalog.=) 'ExclusiveLock'::text AND l.granted) THEN
    RETURN true;
  END IF;
  RETURN pg_catalog.pg_try_advisory_lock(10601, 5);
END
$function$;

CREATE FUNCTION journal.processing_leader_try()
RETURNS boolean
LANGUAGE plpgsql VOLATILE SECURITY DEFINER SET search_path = pg_catalog, journal, pg_temp AS $function$
BEGIN
  IF session_user OPERATOR(pg_catalog.<>) 'worker_reader'::pg_catalog.name THEN
    RAISE EXCEPTION 'processing_leader_try: only worker_reader' USING ERRCODE = '42501';
  END IF;
  -- Idempotent: a second pg_try_advisory_lock would stack a second hold that
  -- one release does not free.
  IF EXISTS (SELECT FROM pg_catalog.pg_locks l WHERE l.locktype OPERATOR(pg_catalog.=) 'advisory'::text
      AND l.pid OPERATOR(pg_catalog.=) pg_catalog.pg_backend_pid()
      AND l.database OPERATOR(pg_catalog.=) (SELECT d.oid FROM pg_catalog.pg_database d WHERE d.datname OPERATOR(pg_catalog.=) pg_catalog.current_database())
      AND l.classid OPERATOR(pg_catalog.=) 10601::pg_catalog.oid AND l.objid OPERATOR(pg_catalog.=) 1::pg_catalog.oid
      AND l.objsubid OPERATOR(pg_catalog.=) 2::pg_catalog.int2 AND l.mode OPERATOR(pg_catalog.=) 'ExclusiveLock'::text AND l.granted) THEN
    RETURN true;
  END IF;
  RETURN pg_catalog.pg_try_advisory_lock(10601, 1);
END
$function$;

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
      AND l.mode = 'ExclusiveLock'
  ) THEN
    RAISE EXCEPTION 'cleanup: session lock 10601,4 is required' USING ERRCODE = '55000';
  END IF;
END
$function$;

RESET ROLE;

REVOKE ALL ON FUNCTION journal.lifecycle_leader_try(), journal.cleanup_leader_try(), journal.cleanup_leader_release(),
  journal.sampler_leader_try(), journal.processing_leader_try() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION journal.lifecycle_leader_try(), journal.cleanup_leader_try(), journal.cleanup_leader_release() TO journal_maint;
GRANT EXECUTE ON FUNCTION journal.sampler_leader_try() TO budget_sampler;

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
GRANT EXECUTE ON FUNCTION pg_catalog.pg_try_advisory_lock(integer, integer), pg_catalog.pg_advisory_unlock(integer, integer) TO journal_owner;
GRANT EXECUTE ON FUNCTION pg_catalog.pg_advisory_xact_lock(bigint) TO ingest_writer;
