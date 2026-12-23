-- 2-01 S3: ingest transaction helpers and the actual ingest_writer allowlist
-- (ADR-0001 §5, §7, §12; model «Функции journal-pg», «Роли journal-pg», К-2, К-3).
-- worker_reader EXECUTE on standby_flush_lsn (К-2) is activated by 3-02 only
-- («Активация прав по стадиям»): 2-01 keeps worker_reader NOLOGIN/zero grants.
-- ingest_writer gets LOGIN without a password: credentials are deployment
-- state (S8 compose, runbooks), never part of a migration.
SET LOCAL ROLE journal_owner;

-- First statement of the ingest transaction after BEGIN/LOCAL settings. The
-- primary received_at is sampled once, before any advisory lock wait; locks are
-- taken over the sorted distinct hashes (deadlock-free global order). INVOKER:
-- pg_advisory_xact_lock needs no owner rights, and the role lock_timeout (2 s)
-- bounds every wait. Leader session locks use the (int4,int4) form and never
-- collide with these bigint keys.
CREATE FUNCTION journal.lock_keys(key_hashes bigint[]) RETURNS timestamptz
LANGUAGE plpgsql VOLATILE SECURITY INVOKER SET search_path = pg_catalog, pg_temp AS $function$
DECLARE
  v_received_at constant timestamptz := pg_catalog.clock_timestamp();
  v_hash bigint;
BEGIN
  -- A REPEATABLE READ snapshot would be taken here, before the locks, and the
  -- lookup would miss a concurrent winner; only a fresh READ COMMITTED
  -- statement snapshot after this call is valid (ADR-0001 §5 step 3).
  IF pg_catalog.current_setting('transaction_isolation') <> 'read committed' THEN
    RAISE EXCEPTION 'lock_keys: ingest transaction must be READ COMMITTED' USING ERRCODE = '25000';
  END IF;
  -- Nothing may be written before the key locks of this transaction.
  IF pg_catalog.pg_current_xact_id_if_assigned() IS NOT NULL THEN
    RAISE EXCEPTION 'lock_keys: must precede every write of the ingest transaction' USING ERRCODE = '25000';
  END IF;
  -- 100 events + 100 business keys x 2 live kid (ADR-0001 §5 «Блокировки»).
  IF key_hashes IS NULL OR pg_catalog.array_ndims(key_hashes) IS DISTINCT FROM 1
    OR pg_catalog.cardinality(key_hashes) > 300 OR pg_catalog.array_position(key_hashes, NULL) IS NOT NULL THEN
    RAISE EXCEPTION 'lock_keys: 1..300 non-NULL key hashes are required' USING ERRCODE = '22023';
  END IF;
  FOR v_hash IN SELECT DISTINCT u.h FROM pg_catalog.unnest(key_hashes) AS u(h) ORDER BY u.h LOOP
    PERFORM pg_catalog.pg_advisory_xact_lock(v_hash);
  END LOOP;
  RETURN v_received_at;
END
$function$;

-- flush_lsn of the synchronous standby (ADR-0001 §7 LSN barrier). NULL when no
-- standby is synchronous and streaming: the caller closes admission, it never
-- treats NULL as reached. Owner journal_owner reads other roles' walsender
-- fields through pg_monitor (pg_read_all_stats), ADR-0001 §12.
CREATE FUNCTION journal.standby_flush_lsn() RETURNS pg_lsn
LANGUAGE sql VOLATILE SECURITY DEFINER SET search_path = pg_catalog, journal, pg_temp AS $function$
  SELECT pg_catalog.max(r.flush_lsn) FROM pg_catalog.pg_stat_replication r
  WHERE r.sync_state = 'sync' AND r.state = 'streaming'
$function$;
RESET ROLE;

REVOKE ALL ON FUNCTION journal.lock_keys(bigint[]), journal.standby_flush_lsn() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION journal.lock_keys(bigint[]), journal.standby_flush_lsn() TO ingest_writer;

-- journal_owner: member of pg_monitor (ADR-0001 §12). Explicit INHERIT for the
-- NOINHERIT owner so its SECURITY DEFINER routines see walsender fields;
-- SET FALSE: nobody can become pg_monitor through journal_owner.
GRANT pg_monitor TO journal_owner WITH INHERIT TRUE, SET FALSE;

-- ingest_writer: the exact §12 allowlist and nothing else.
ALTER ROLE ingest_writer LOGIN;
DO $database_acl$
BEGIN
  EXECUTE pg_catalog.format('GRANT CONNECT ON DATABASE %I TO ingest_writer', pg_catalog.current_database());
END
$database_acl$;
GRANT USAGE ON SCHEMA journal TO ingest_writer;
-- Column-level INSERT of the input columns only: txid and seq always come from
-- DEFAULT/IDENTITY. No SELECT on the journal (payload stays unreadable).
GRANT INSERT (accepted_at, organization_id, project_id, environment_id, env_kind, source_class, bill_class,
  event_id, generation, analytic_date, tariff_rules_version, schema_version, cleaner_version, payload_format,
  batch_index, record_bytes, late, clock_skew, has_business_key, payload) ON journal.event TO ingest_writer;
GRANT SELECT, INSERT ON journal.dedup_event_key, journal.dedup_business_key TO ingest_writer;
GRANT SELECT ON journal.journal_meta, journal.budget_snapshot TO ingest_writer;
