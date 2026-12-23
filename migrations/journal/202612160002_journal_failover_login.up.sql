-- 4-07 S4: first-consumer activation of the existing failover base (ADR-0001
-- §4, §4а, §12; model «Роли journal-pg»; 4-07 D-3, D-4, K-11, K-12; owner
-- approval R-2). LOGIN without a password: credentials are deployment state
-- (operator host, runbooks), never part of a migration. DDL and ready bodies
-- of the allocator stay with 2-01.
--
-- EXECUTE on reserve_generation is not granted here (K-12): it runs the
-- installer install_generation_bounds, which the LOGIN journal_maint owns and
-- could change. 202612160003 closes the installer first and grants it then.
-- register_candidate and publish_generation do not call it.
--
-- The processing leader key (10601, 1) gets a second function for failover
-- (D-3): step 7 of promote writes the cursor restore fields under the
-- worker's key, and processing_leader_try keeps its worker_reader check.
--
-- Direct allocator/H DML, raw sequence rights, payload, memberships of
-- failover, CREATE and TEMP stay denied. Role row_security=off: failover
-- SELECTs journal.event owned by journal_maint (Дополнение 2-40).

SET LOCAL ROLE journal_owner;

CREATE FUNCTION journal.processing_leader_try_failover()
RETURNS boolean
LANGUAGE plpgsql VOLATILE SECURITY DEFINER SET search_path = pg_catalog, journal, pg_temp AS $function$
BEGIN
  IF session_user OPERATOR(pg_catalog.<>) 'failover'::pg_catalog.name THEN
    RAISE EXCEPTION 'processing_leader_try_failover: only failover' USING ERRCODE = '42501';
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

RESET ROLE;

ALTER FUNCTION journal.processing_leader_try_failover() SET row_security = off;
REVOKE ALL ON FUNCTION journal.processing_leader_try_failover() FROM PUBLIC;

ALTER ROLE failover LOGIN;
ALTER ROLE failover SET row_security = off;

DO $database_acl$
BEGIN
  EXECUTE pg_catalog.format('GRANT CONNECT ON DATABASE %I TO failover', pg_catalog.current_database());
END
$database_acl$;
GRANT USAGE ON SCHEMA journal TO failover;

-- Provenance and positions for promote/restore steps 5–7 (ADR-0001 §4, §12).
GRANT SELECT ON journal.journal_meta, journal.generation_lineage, journal.processing_highwater,
  journal.journal_cursor TO failover;
GRANT SELECT (txid, seq, accepted_at) ON journal.event TO failover;
-- Cleanup pause only; allocator columns change through the SD helpers.
GRANT UPDATE (maint_paused_at, maint_pause_reason) ON journal.journal_meta TO failover;
-- Restore fields of the cursor, under the worker's leader key (step 7).
GRANT UPDATE (dataset_id, activation_id, epoch, txid, seq, accepted_at, processed_until, registry_seq,
  certificate_kind, prefix_receipt_id, timestamp_state) ON journal.journal_cursor TO failover;
GRANT SELECT, UPDATE ON journal.ledger_position TO failover;
GRANT SELECT, INSERT, DELETE ON journal.ledger_position_history TO failover;

GRANT EXECUTE ON FUNCTION journal.processing_leader_try_failover() TO failover;
GRANT EXECUTE ON FUNCTION journal.quota_usage_hourly(timestamptz, timestamptz, uuid) TO failover;
GRANT EXECUTE ON FUNCTION journal.register_candidate(integer, uuid, uuid, text, uuid, uuid),
  journal.publish_generation(integer, uuid) TO failover;
