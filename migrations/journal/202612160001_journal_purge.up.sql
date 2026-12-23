-- 4-06 S7: journal_purge of a deleted project or organization (ADR-0007 p. 7,
-- D-8). Two routines, both on one concrete hourly leaf of event,
-- dedup_event_key or dedup_business_key:
--   purge_count  rows of the scope left in that leaf (read-only);
--   purge_batch  deletes at most 5000 of them in the caller's transaction.
--
-- Same shape as cleanup_*: SECURITY INVOKER, owner journal_owner, EXECUTE for
-- journal_maint only. DELETE runs with journal_maint's ownership of the three
-- partitioned tables, so no table grant is added. A definer would need either
-- a journal_maint owner (the readback audit allows only
-- install_generation_bounds) or DELETE for journal_owner on journal_maint's
-- tables; both widen rights the plan does not grant.
--
-- The bound is cleanup_bound() (min of journal_cursor, the 15 min aged ledger
-- position, sampler_cursor and H in the current epoch), so purge needs the
-- same journal_maint session, REPEATABLE READ and the cleanup lock (10601, 4)
-- and never runs next to cleanup. Event rows above the bound stay. Key rows of
-- the scope stay while any event row of the scope is above the bound: the
-- ledger and the sampler have not counted it yet. maint_paused_at set → no
-- DELETE. key_usage is not written here; the sampler's closed-hour sweep
-- recounts it from key_stats().
--
-- Scope: event by organization_id and, for a project, project_id; key tables
-- by the entity's environment_id list within the same organization_id.

SET LOCAL ROLE journal_owner;

CREATE FUNCTION journal.purge_count(relation text, hour timestamptz, organization_id uuid, project_id uuid, environment_ids uuid[])
RETURNS bigint
LANGUAGE plpgsql VOLATILE SECURITY INVOKER SET search_path = pg_catalog, pg_temp AS $function$
DECLARE
  v_relation text := purge_count.relation;
  v_hour timestamptz := purge_count.hour;
  v_org uuid := purge_count.organization_id;
  v_project uuid := purge_count.project_id;
  v_envs uuid[] := purge_count.environment_ids;
  v_leaves bigint;
  v_rows bigint;
BEGIN
  PERFORM journal.cleanup_session();
  PERFORM pg_catalog.set_config('statement_timeout', '5s', true);
  IF v_relation IS NULL OR v_relation <> ALL (ARRAY['event', 'dedup_event_key', 'dedup_business_key']) THEN
    RAISE EXCEPTION 'purge: fixed relation required' USING ERRCODE = '22023';
  END IF;
  IF v_hour IS NULL OR NOT pg_catalog.isfinite(v_hour)
    OR pg_catalog.date_trunc('hour', pg_catalog.timezone('UTC', v_hour))
      IS DISTINCT FROM pg_catalog.timezone('UTC', v_hour) THEN
    RAISE EXCEPTION 'purge: one UTC hour required' USING ERRCODE = '22023';
  END IF;
  IF v_org IS NULL OR v_envs IS NULL OR pg_catalog.array_position(v_envs, NULL) IS NOT NULL THEN
    RAISE EXCEPTION 'purge: organization and environment list required' USING ERRCODE = '22004';
  END IF;
  SELECT count(*) INTO v_leaves
    FROM pg_catalog.pg_inherits AS h
    JOIN pg_catalog.pg_class AS c ON c.oid = h.inhrelid
    WHERE h.inhparent = pg_catalog.format('journal.%I', v_relation)::regclass AND NOT h.inhdetachpending
      AND pg_catalog.pg_get_expr(c.relpartbound, c.oid) = pg_catalog.format(
        'FOR VALUES FROM (%L) TO (%L)', v_hour, v_hour + interval '1 hour');
  IF v_leaves > 1 THEN
    RAISE EXCEPTION 'purge_count: more than one partition' USING ERRCODE = '55000';
  END IF;
  IF v_leaves = 0 THEN
    RETURN 0;
  END IF;
  IF v_relation = 'event' THEN
    SELECT count(*) INTO v_rows FROM journal.event AS e
      WHERE e.accepted_at >= v_hour AND e.accepted_at < v_hour + interval '1 hour'
        AND e.organization_id = v_org AND (v_project IS NULL OR e.project_id = v_project);
  ELSIF v_relation = 'dedup_event_key' THEN
    SELECT count(*) INTO v_rows FROM journal.dedup_event_key AS k
      WHERE k.accepted_at >= v_hour AND k.accepted_at < v_hour + interval '1 hour'
        AND k.environment_id = ANY (v_envs) AND k.organization_id = v_org;
  ELSE
    SELECT count(*) INTO v_rows FROM journal.dedup_business_key AS k
      WHERE k.accepted_at >= v_hour AND k.accepted_at < v_hour + interval '1 hour'
        AND k.environment_id = ANY (v_envs) AND k.organization_id = v_org;
  END IF;
  RETURN v_rows;
END
$function$;

-- One batch. 'ok' with deleted < batch_limit means the leaf holds no more
-- deletable rows of the scope; paused|denied|above_bound and the bound
-- verdicts (missing_bound, ledger_young, ancestry) delete nothing.
CREATE FUNCTION journal.purge_batch(relation text, hour timestamptz, organization_id uuid, project_id uuid, environment_ids uuid[], batch_limit integer)
RETURNS TABLE(verdict text, deleted bigint)
LANGUAGE plpgsql VOLATILE SECURITY INVOKER SET search_path = pg_catalog, pg_temp AS $function$
DECLARE
  v_relation text := purge_batch.relation;
  v_hour timestamptz := purge_batch.hour;
  v_org uuid := purge_batch.organization_id;
  v_project uuid := purge_batch.project_id;
  v_envs uuid[] := purge_batch.environment_ids;
  v_limit integer := purge_batch.batch_limit;
  v_b1 text;
  v_b2 text;
  v_tx1 xid8;
  v_tx2 xid8;
  v_sq1 bigint;
  v_sq2 bigint;
  v_p1 boolean;
  v_p2 boolean;
  v_rows bigint;
  v_deleted bigint;
BEGIN
  IF v_limit IS NULL OR v_limit < 1 OR v_limit > 5000 THEN
    RAISE EXCEPTION 'purge: batch_limit must be 1..5000' USING ERRCODE = '22023';
  END IF;
  -- Validates the session, relation, hour, scope and the single leaf.
  v_rows := journal.purge_count(v_relation, v_hour, v_org, v_project, v_envs);
  SELECT b.verdict, b.bound_txid, b.bound_seq INTO v_b1, v_tx1, v_sq1 FROM journal.cleanup_bound() AS b;
  SELECT m.maint_paused_at IS NOT NULL INTO v_p1 FROM journal.journal_meta AS m;
  SELECT b.verdict, b.bound_txid, b.bound_seq INTO v_b2, v_tx2, v_sq2 FROM journal.cleanup_bound() AS b;
  SELECT m.maint_paused_at IS NOT NULL INTO v_p2 FROM journal.journal_meta AS m;
  IF v_p1 OR v_p2 THEN
    RETURN QUERY SELECT 'paused'::text, 0::bigint;
    RETURN;
  END IF;
  IF v_b1 IS DISTINCT FROM v_b2 OR v_tx1 IS DISTINCT FROM v_tx2 OR v_sq1 IS DISTINCT FROM v_sq2 THEN
    RETURN QUERY SELECT 'denied'::text, 0::bigint;
    RETURN;
  END IF;
  IF v_b1 IS DISTINCT FROM 'ok' THEN
    RETURN QUERY SELECT v_b1, 0::bigint;
    RETURN;
  END IF;
  IF v_rows = 0 THEN
    RETURN QUERY SELECT 'ok'::text, 0::bigint;
    RETURN;
  END IF;
  IF v_relation = 'event' THEN
    DELETE FROM journal.event AS e
      WHERE e.accepted_at >= v_hour AND e.accepted_at < v_hour + interval '1 hour'
        AND e.organization_id = v_org AND (v_project IS NULL OR e.project_id = v_project)
        AND (e.tableoid, e.ctid) IN (
          SELECT s.tableoid, s.ctid FROM journal.event AS s
          WHERE s.accepted_at >= v_hour AND s.accepted_at < v_hour + interval '1 hour'
            AND s.organization_id = v_org AND (v_project IS NULL OR s.project_id = v_project)
            AND (s.txid, s.seq) <= (v_tx1, v_sq1)
          LIMIT v_limit);
    GET DIAGNOSTICS v_deleted = ROW_COUNT;
    IF v_deleted = 0 THEN
      RETURN QUERY SELECT 'above_bound'::text, 0::bigint;
      RETURN;
    END IF;
    RETURN QUERY SELECT 'ok'::text, v_deleted;
    RETURN;
  END IF;
  IF EXISTS (
    SELECT FROM journal.event AS e
    WHERE (e.txid, e.seq) > (v_tx1, v_sq1)
      AND e.organization_id = v_org AND (v_project IS NULL OR e.project_id = v_project)
  ) THEN
    RETURN QUERY SELECT 'above_bound'::text, 0::bigint;
    RETURN;
  END IF;
  IF v_relation = 'dedup_event_key' THEN
    DELETE FROM journal.dedup_event_key AS k
      WHERE k.accepted_at >= v_hour AND k.accepted_at < v_hour + interval '1 hour'
        AND k.environment_id = ANY (v_envs) AND k.organization_id = v_org
        AND (k.tableoid, k.ctid) IN (
          SELECT s.tableoid, s.ctid FROM journal.dedup_event_key AS s
          WHERE s.accepted_at >= v_hour AND s.accepted_at < v_hour + interval '1 hour'
            AND s.environment_id = ANY (v_envs) AND s.organization_id = v_org
          LIMIT v_limit);
  ELSE
    DELETE FROM journal.dedup_business_key AS k
      WHERE k.accepted_at >= v_hour AND k.accepted_at < v_hour + interval '1 hour'
        AND k.environment_id = ANY (v_envs) AND k.organization_id = v_org
        AND (k.tableoid, k.ctid) IN (
          SELECT s.tableoid, s.ctid FROM journal.dedup_business_key AS s
          WHERE s.accepted_at >= v_hour AND s.accepted_at < v_hour + interval '1 hour'
            AND s.environment_id = ANY (v_envs) AND s.organization_id = v_org
          LIMIT v_limit);
  END IF;
  GET DIAGNOSTICS v_deleted = ROW_COUNT;
  RETURN QUERY SELECT 'ok'::text, v_deleted;
END
$function$;

RESET ROLE;

REVOKE ALL ON FUNCTION
  journal.purge_count(text, timestamptz, uuid, uuid, uuid[]),
  journal.purge_batch(text, timestamptz, uuid, uuid, uuid[], integer)
  FROM PUBLIC;
GRANT EXECUTE ON FUNCTION
  journal.purge_count(text, timestamptz, uuid, uuid, uuid[]),
  journal.purge_batch(text, timestamptz, uuid, uuid, uuid[], integer)
  TO journal_maint;
