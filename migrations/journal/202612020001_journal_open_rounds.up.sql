-- 2-33: after a restart the lifecycle lists the unfinished readback rounds of
-- the current dataset instead of probing the deterministic operation ids of
-- the last 72 hours, so a round older than that is not lost. A round is open
-- until it has a passed 'complete' record, or a 'standby_readback' record
-- after which nothing is left to record: an incident, a failed standby or a
-- failed primary readback. A round whose readbacks both passed without an
-- incident is still open: 'complete' may not have been written before a
-- crash, and only the lifecycle writes it.
-- readback_phase gets its first index by operation: every readback function
-- (and this listing) reads the records of one operation, and the table only
-- grows while rounds run (one row per phase and round).
-- SECURITY DEFINER like the other readback functions: journal_maint has no
-- SELECT on the readback tables. EXECUTE only journal_maint.
SET LOCAL ROLE journal_owner;

CREATE INDEX readback_phase_operation ON journal.readback_phase (operation_id, phase);

CREATE FUNCTION journal.readback_open_operations()
RETURNS TABLE(operation_id uuid, captured_at timestamptz)
LANGUAGE plpgsql STABLE SECURITY DEFINER SET search_path = pg_catalog, journal, pg_temp SET row_security = off AS $function$
BEGIN
  IF session_user OPERATOR(pg_catalog.<>) 'journal_maint'::pg_catalog.name THEN
    RAISE EXCEPTION 'readback_open_operations: only journal_maint' USING ERRCODE = '42501';
  END IF;
  RETURN QUERY
    SELECT m.operation_id, m.captured_at
    FROM journal.readback_manifest m
    WHERE m.dataset_id OPERATOR(pg_catalog.=) (SELECT j.dataset_id FROM journal.journal_meta j)
      AND NOT EXISTS (SELECT FROM journal.readback_phase p
        WHERE p.operation_id OPERATOR(pg_catalog.=) m.operation_id
          AND p.phase OPERATOR(pg_catalog.=) 'complete'::text AND p.result OPERATOR(pg_catalog.=) 'pass'::text)
      AND (NOT EXISTS (SELECT FROM journal.readback_phase p
            WHERE p.operation_id OPERATOR(pg_catalog.=) m.operation_id
              AND p.phase OPERATOR(pg_catalog.=) 'standby_readback'::text)
        OR (EXISTS (SELECT FROM journal.readback_phase p
              WHERE p.operation_id OPERATOR(pg_catalog.=) m.operation_id
                AND p.phase OPERATOR(pg_catalog.=) 'standby_readback'::text AND p.result OPERATOR(pg_catalog.=) 'pass'::text)
          AND EXISTS (SELECT FROM journal.readback_phase p
              WHERE p.operation_id OPERATOR(pg_catalog.=) m.operation_id
                AND p.phase OPERATOR(pg_catalog.=) 'primary_readback'::text AND p.result OPERATOR(pg_catalog.=) 'pass'::text)
          AND NOT EXISTS (SELECT FROM journal.readback_phase p
              WHERE p.operation_id OPERATOR(pg_catalog.=) m.operation_id
                AND p.phase OPERATOR(pg_catalog.=) 'incident'::text)))
    ORDER BY m.captured_at, m.operation_id;
END
$function$;

RESET ROLE;

REVOKE ALL ON FUNCTION journal.readback_open_operations() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION journal.readback_open_operations() TO journal_maint;
