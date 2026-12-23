-- 2-01 S7: journal cleanup and the H ancestry check (ADR-0001 §4а, §9).
-- journal_maint already has SELECT on meta, cursor, H, lineage, ledger history
-- and sampler_cursor. These routines are SECURITY INVOKER: DELETE and DROP run
-- with journal_maint's ownership of journal.event, and the checks read only
-- those grants. No file read, no allocator, no sequence, no meta DML, no new
-- role. quota_usage is never deleted here.
--
-- Destructive work requires REPEATABLE READ and session advisory lock
-- (10601, 4), which is not the lifecycle/sampler lock (10601, 3). The ancestry
-- and bound reads run twice in that snapshot before DELETE, RENAME or DROP.
-- DETACH CONCURRENTLY cannot run inside a function: Rust stages the leaf to
-- the fixed name journal_part.event_detaching, commits, detaches, then calls
-- cleanup_drop_staged in a new REPEATABLE READ transaction.
--
-- Product ceilings are 72 h (259200 s) and 8 GiB (8589934592 bytes). A larger
-- argument is rejected. A smaller one is the same owner bypass as a direct
-- DROP (К-1); the product caller passes only the ceilings, and test-hooks may
-- pass a shorter value. The 15 min history age and the 5 min hour close stay
-- on clock_timestamp().

SET LOCAL ROLE journal_owner;

CREATE FUNCTION journal.cleanup_session()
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

-- Structural chain H → current meta. No writes. O(1) state, at most 8388607 links.
-- ok, or missing|sibling|cycle|ambiguous|corrupt|receipt_mismatch|bottom|unknown.
CREATE FUNCTION journal.cleanup_ancestry()
RETURNS text
LANGUAGE plpgsql STABLE SECURITY INVOKER SET search_path = pg_catalog, pg_temp AS $function$
DECLARE
  v_meta journal.journal_meta%ROWTYPE;
  v_high journal.processing_highwater%ROWTYPE;
  v_edge journal.generation_lineage%ROWTYPE;
  v_walk uuid;
  v_generation integer;
  v_links integer := 0;
  v_count bigint;
  v_first boolean;
BEGIN
  PERFORM journal.cleanup_session();
  SELECT * INTO v_meta FROM journal.journal_meta AS m;
  IF NOT FOUND THEN
    RETURN 'missing';
  END IF;
  SELECT * INTO v_high FROM journal.processing_highwater AS h;
  IF NOT FOUND OR v_high.dataset_id IS DISTINCT FROM v_meta.dataset_id THEN
    RETURN 'missing';
  END IF;
  IF v_high.exposure_state IS DISTINCT FROM 'known_clear' THEN
    RETURN 'unknown';
  END IF;
  IF v_high.txid IS NULL OR v_high.seq IS NULL THEN
    RETURN 'bottom';
  END IF;
  IF v_high.origin_activation_id = v_meta.activation_id THEN
    IF v_high.epoch IS DISTINCT FROM v_meta.generation OR v_high.ancestry_receipt_id IS NOT NULL THEN
      RETURN 'receipt_mismatch';
    END IF;
    IF octet_length(v_high.exposure_continuity_sha256) IS DISTINCT FROM 32 THEN
      RETURN 'corrupt';
    END IF;
    RETURN 'ok';
  END IF;
  v_walk := v_meta.activation_id;
  v_generation := v_meta.generation;
  v_first := true;
  LOOP
    v_links := v_links + 1;
    IF v_links > 8388607 THEN
      RETURN 'cycle';
    END IF;
    SELECT count(*) INTO v_count FROM journal.generation_lineage AS gl
      WHERE gl.child_activation_id = v_walk;
    IF v_count = 0 THEN
      RETURN 'missing';
    END IF;
    IF v_count > 1 THEN
      RETURN 'ambiguous';
    END IF;
    SELECT * INTO v_edge FROM journal.generation_lineage AS gl
      WHERE gl.child_activation_id = v_walk;
    IF v_edge.dataset_id IS DISTINCT FROM v_meta.dataset_id
      OR v_edge.receipt_id IS NULL OR v_edge.coverage_id IS NULL
      OR octet_length(v_edge.receipt_sha256) IS DISTINCT FROM 32
      OR octet_length(v_edge.coverage_sha256) IS DISTINCT FROM 32
      OR v_edge.system_identifier IS NULL
      OR v_edge.system_identifier < 1 OR v_edge.system_identifier > 18446744073709551615
      OR v_edge.parent_timeline IS NULL OR v_edge.child_timeline IS NULL
      OR v_edge.parent_timeline < 1 OR v_edge.parent_timeline > 4294967295
      OR v_edge.child_timeline < 1 OR v_edge.child_timeline > 4294967295
      OR v_edge.child_timeline <= v_edge.parent_timeline
      OR v_edge.fork_lsn IS NULL
      OR v_edge.target_slot IS NULL OR v_edge.target_slot NOT IN ('slot_a', 'slot_b')
      OR v_edge.child_generation IS DISTINCT FROM v_generation
      OR v_edge.parent_generation IS DISTINCT FROM v_edge.child_generation - 1 THEN
      RETURN 'corrupt';
    END IF;
    IF v_first AND v_edge.receipt_id IS DISTINCT FROM v_high.ancestry_receipt_id THEN
      RETURN 'receipt_mismatch';
    END IF;
    v_first := false;
    IF v_edge.parent_activation_id = v_edge.child_activation_id THEN
      RETURN 'cycle';
    END IF;
    IF v_edge.parent_activation_id = v_high.origin_activation_id
      AND v_edge.parent_generation = v_high.epoch THEN
      RETURN 'ok';
    END IF;
    IF v_edge.parent_generation <= v_high.epoch
      OR v_edge.parent_activation_id = v_high.origin_activation_id THEN
      RETURN 'sibling';
    END IF;
    v_walk := v_edge.parent_activation_id;
    v_generation := v_edge.parent_generation;
  END LOOP;
END
$function$;

-- min(current cursor, aged ledger history of this epoch, sampler cursor, H).
-- Another epoch, or a missing piece, is missing_bound. History of this epoch
-- that is entirely younger than 15 min is ledger_young. H is not inferred
-- from the cursor.
CREATE FUNCTION journal.cleanup_bound()
RETURNS TABLE(verdict text, bound_txid xid8, bound_seq bigint)
LANGUAGE plpgsql VOLATILE SECURITY INVOKER SET search_path = pg_catalog, pg_temp AS $function$
DECLARE
  v_meta journal.journal_meta%ROWTYPE;
  v_ancestry text;
  v_cursor_txid xid8;
  v_cursor_seq bigint;
  v_ledger_txid xid8;
  v_ledger_seq bigint;
  v_sampler_txid xid8;
  v_sampler_seq bigint;
  v_high_txid xid8;
  v_high_seq bigint;
  v_young boolean;
BEGIN
  PERFORM journal.cleanup_session();
  v_ancestry := journal.cleanup_ancestry();
  IF v_ancestry IS DISTINCT FROM 'ok' THEN
    RETURN QUERY SELECT v_ancestry, NULL::xid8, NULL::bigint;
    RETURN;
  END IF;
  SELECT * INTO v_meta FROM journal.journal_meta AS m;
  SELECT c.txid, c.seq INTO v_cursor_txid, v_cursor_seq
    FROM journal.journal_cursor AS c
    WHERE c.dataset_id = v_meta.dataset_id AND c.activation_id = v_meta.activation_id
      AND c.epoch = v_meta.generation AND c.txid IS NOT NULL AND c.seq IS NOT NULL;
  IF NOT FOUND THEN
    RETURN QUERY SELECT 'missing_bound'::text, NULL::xid8, NULL::bigint;
    RETURN;
  END IF;
  SELECT s.txid, s.seq INTO v_sampler_txid, v_sampler_seq
    FROM journal.sampler_cursor AS s
    WHERE s.dataset_id = v_meta.dataset_id AND s.activation_id = v_meta.activation_id
      AND s.epoch = v_meta.generation AND s.txid IS NOT NULL AND s.seq IS NOT NULL;
  IF NOT FOUND THEN
    RETURN QUERY SELECT 'missing_bound'::text, NULL::xid8, NULL::bigint;
    RETURN;
  END IF;
  SELECT h.txid, h.seq INTO v_high_txid, v_high_seq
    FROM journal.processing_highwater AS h
    WHERE h.dataset_id = v_meta.dataset_id AND h.txid IS NOT NULL AND h.seq IS NOT NULL;
  IF NOT FOUND THEN
    RETURN QUERY SELECT 'missing_bound'::text, NULL::xid8, NULL::bigint;
    RETURN;
  END IF;
  SELECT t.txid, t.seq INTO v_ledger_txid, v_ledger_seq
    FROM journal.ledger_position_history AS t
    WHERE t.dataset_id = v_meta.dataset_id AND t.activation_id = v_meta.activation_id
      AND t.epoch = v_meta.generation AND t.txid IS NOT NULL AND t.seq IS NOT NULL
      AND t.at <= pg_catalog.clock_timestamp() - interval '15 minutes'
    ORDER BY t.at DESC
    LIMIT 1;
  IF NOT FOUND THEN
    SELECT EXISTS (
      SELECT FROM journal.ledger_position_history AS t
      WHERE t.dataset_id = v_meta.dataset_id AND t.activation_id = v_meta.activation_id
        AND t.epoch = v_meta.generation AND t.txid IS NOT NULL
        AND t.at > pg_catalog.clock_timestamp() - interval '15 minutes'
    ) INTO v_young;
    IF v_young THEN
      RETURN QUERY SELECT 'ledger_young'::text, NULL::xid8, NULL::bigint;
    ELSE
      RETURN QUERY SELECT 'missing_bound'::text, NULL::xid8, NULL::bigint;
    END IF;
    RETURN;
  END IF;
  -- Least (txid, seq) of the four. Row order is not a substitute for H.
  verdict := 'ok';
  bound_txid := v_cursor_txid;
  bound_seq := v_cursor_seq;
  IF (v_ledger_txid, v_ledger_seq) < (bound_txid, bound_seq) THEN
    bound_txid := v_ledger_txid;
    bound_seq := v_ledger_seq;
  END IF;
  IF (v_sampler_txid, v_sampler_seq) < (bound_txid, bound_seq) THEN
    bound_txid := v_sampler_txid;
    bound_seq := v_sampler_seq;
  END IF;
  IF (v_high_txid, v_high_seq) < (bound_txid, bound_seq) THEN
    bound_txid := v_high_txid;
    bound_seq := v_high_seq;
  END IF;
  RETURN NEXT;
END
$function$;

-- Bytes of closed, processed and ledger-accounted event hours. 0 when the
-- cursor or the aged ledger position of this epoch is missing, so the 8 GiB
-- path cannot bypass a ledger that is not holding those hours.
CREATE FUNCTION journal.cleanup_accounted_bytes()
RETURNS bigint
LANGUAGE plpgsql VOLATILE SECURITY INVOKER SET search_path = pg_catalog, pg_temp AS $function$
DECLARE
  v_meta journal.journal_meta%ROWTYPE;
  v_cursor_txid xid8;
  v_cursor_seq bigint;
  v_ledger_txid xid8;
  v_ledger_seq bigint;
  v_sum bigint := 0;
  v_part record;
  v_blocked boolean;
BEGIN
  PERFORM journal.cleanup_session();
  SELECT * INTO v_meta FROM journal.journal_meta AS m;
  IF NOT FOUND THEN
    RETURN 0;
  END IF;
  SELECT c.txid, c.seq INTO v_cursor_txid, v_cursor_seq
    FROM journal.journal_cursor AS c
    WHERE c.dataset_id = v_meta.dataset_id AND c.activation_id = v_meta.activation_id
      AND c.epoch = v_meta.generation AND c.txid IS NOT NULL AND c.seq IS NOT NULL;
  IF NOT FOUND THEN
    RETURN 0;
  END IF;
  SELECT t.txid, t.seq INTO v_ledger_txid, v_ledger_seq
    FROM journal.ledger_position_history AS t
    WHERE t.dataset_id = v_meta.dataset_id AND t.activation_id = v_meta.activation_id
      AND t.epoch = v_meta.generation AND t.txid IS NOT NULL AND t.seq IS NOT NULL
      AND t.at <= pg_catalog.clock_timestamp() - interval '15 minutes'
    ORDER BY t.at DESC
    LIMIT 1;
  IF NOT FOUND THEN
    RETURN 0;
  END IF;
  FOR v_part IN
    SELECT c.oid, b.lower
    FROM pg_catalog.pg_inherits AS h
    JOIN pg_catalog.pg_class AS c ON c.oid = h.inhrelid
    CROSS JOIN LATERAL (
      SELECT pg_catalog.substring(pg_catalog.pg_get_expr(c.relpartbound, c.oid),
        '^FOR VALUES FROM [(]''([^'']+)''[)] TO [(]''[^'']+''[)]$')::timestamptz AS lower
    ) AS b
    WHERE h.inhparent = 'journal.event'::regclass AND NOT h.inhdetachpending AND b.lower IS NOT NULL
      AND b.lower + interval '1 hour' <= pg_catalog.clock_timestamp() - interval '5 minutes'
    ORDER BY b.lower
  LOOP
    SELECT EXISTS (
      SELECT FROM journal.event AS e
      WHERE e.accepted_at >= v_part.lower AND e.accepted_at < v_part.lower + interval '1 hour'
        AND ((e.txid, e.seq) > (v_cursor_txid, v_cursor_seq)
          OR (e.txid, e.seq) > (v_ledger_txid, v_ledger_seq))
    ) INTO v_blocked;
    IF NOT v_blocked THEN
      v_sum := v_sum + pg_catalog.pg_total_relation_size(v_part.oid);
    END IF;
  END LOOP;
  RETURN v_sum;
END
$function$;

CREATE FUNCTION journal.cleanup_count(hour timestamptz)
RETURNS bigint
LANGUAGE plpgsql VOLATILE SECURITY INVOKER SET search_path = pg_catalog, pg_temp AS $function$
DECLARE
  v_hour timestamptz := cleanup_count.hour;
  v_leaves bigint;
  v_rows bigint;
BEGIN
  PERFORM journal.cleanup_session();
  PERFORM pg_catalog.set_config('statement_timeout', '5s', true);
  IF v_hour IS NULL OR NOT pg_catalog.isfinite(v_hour)
    OR pg_catalog.date_trunc('hour', pg_catalog.timezone('UTC', v_hour))
      IS DISTINCT FROM pg_catalog.timezone('UTC', v_hour) THEN
    RAISE EXCEPTION 'cleanup: one UTC hour required' USING ERRCODE = '22023';
  END IF;
  SELECT count(*) INTO v_leaves
    FROM pg_catalog.pg_inherits AS h
    JOIN pg_catalog.pg_class AS c ON c.oid = h.inhrelid
    WHERE h.inhparent = 'journal.event'::regclass AND NOT h.inhdetachpending
      AND pg_catalog.pg_get_expr(c.relpartbound, c.oid) = pg_catalog.format(
        'FOR VALUES FROM (%L) TO (%L)', v_hour, v_hour + interval '1 hour');
  IF v_leaves > 1 THEN
    RAISE EXCEPTION 'cleanup_count: more than one partition' USING ERRCODE = '55000';
  END IF;
  SELECT count(*) INTO v_rows FROM journal.event AS e
    WHERE e.accepted_at >= v_hour AND e.accepted_at < v_hour + interval '1 hour';
  RETURN v_rows;
END
$function$;

-- Purge and break-glass. break_glass never skips pause, ancestry or the bound.
-- Rows above the bound stay. No UPDATE of journal.event. quota_usage is untouched.
CREATE FUNCTION journal.cleanup_delete(hour timestamptz, organization_id uuid, break_glass boolean)
RETURNS TABLE(verdict text, deleted bigint)
LANGUAGE plpgsql VOLATILE SECURITY INVOKER SET search_path = pg_catalog, pg_temp AS $function$
DECLARE
  v_hour timestamptz := cleanup_delete.hour;
  v_org uuid := cleanup_delete.organization_id;
  v_glass boolean := cleanup_delete.break_glass;
  v_b1 text;
  v_b2 text;
  v_tx1 xid8;
  v_tx2 xid8;
  v_sq1 bigint;
  v_sq2 bigint;
  v_p1 boolean;
  v_p2 boolean;
  v_deleted bigint;
  v_left bigint;
BEGIN
  PERFORM journal.cleanup_session();
  PERFORM pg_catalog.set_config('statement_timeout', '5s', true);
  IF v_glass IS NULL THEN
    RAISE EXCEPTION 'cleanup: break_glass is required' USING ERRCODE = '22004';
  END IF;
  -- break_glass is only a request: the checks below do not read it as a bypass.
  IF v_hour IS NULL OR NOT pg_catalog.isfinite(v_hour)
    OR pg_catalog.date_trunc('hour', pg_catalog.timezone('UTC', v_hour))
      IS DISTINCT FROM pg_catalog.timezone('UTC', v_hour) THEN
    RAISE EXCEPTION 'cleanup: one UTC hour required' USING ERRCODE = '22023';
  END IF;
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
  DELETE FROM journal.event AS e
    WHERE e.accepted_at >= v_hour AND e.accepted_at < v_hour + interval '1 hour'
      AND (v_org IS NULL OR e.organization_id = v_org)
      AND (e.txid, e.seq) <= (v_tx1, v_sq1);
  GET DIAGNOSTICS v_deleted = ROW_COUNT;
  IF v_deleted = 0 THEN
    SELECT count(*) INTO v_left FROM journal.event AS e
      WHERE e.accepted_at >= v_hour AND e.accepted_at < v_hour + interval '1 hour'
        AND (v_org IS NULL OR e.organization_id = v_org);
    IF v_left > 0 THEN
      RETURN QUERY SELECT 'above_bound'::text, 0::bigint;
      RETURN;
    END IF;
  END IF;
  RETURN QUERY SELECT 'ok'::text, v_deleted;
END
$function$;

-- Oldest event hour that may be dropped, or a denial with a null hour.
-- replay is true only for the 8 GiB path (a shorter replay depth).
CREATE FUNCTION journal.cleanup_candidate(retention_seconds bigint, byte_limit bigint)
RETURNS TABLE(verdict text, hour timestamptz, replay boolean)
LANGUAGE plpgsql VOLATILE SECURITY INVOKER SET search_path = pg_catalog, pg_temp AS $function$
DECLARE
  v_retention bigint := cleanup_candidate.retention_seconds;
  v_bytes bigint := cleanup_candidate.byte_limit;
  v_meta journal.journal_meta%ROWTYPE;
  v_status text;
  v_bound_txid xid8;
  v_bound_seq bigint;
  v_cursor_txid xid8;
  v_cursor_seq bigint;
  v_paused boolean;
  v_pressure bigint;
  v_part record;
  v_unprocessed boolean;
  v_above boolean;
  v_old boolean;
BEGIN
  PERFORM journal.cleanup_session();
  IF v_retention IS NULL OR v_retention < 1 OR v_retention > 259200
    OR v_bytes IS NULL OR v_bytes < 1 OR v_bytes > 8589934592 THEN
    RAISE EXCEPTION 'cleanup: limit is outside the product ceiling' USING ERRCODE = '22023';
  END IF;
  SELECT m.maint_paused_at IS NOT NULL INTO v_paused FROM journal.journal_meta AS m;
  IF v_paused THEN
    RETURN QUERY SELECT 'paused'::text, NULL::timestamptz, false;
    RETURN;
  END IF;
  SELECT b.verdict, b.bound_txid, b.bound_seq INTO v_status, v_bound_txid, v_bound_seq
    FROM journal.cleanup_bound() AS b;
  IF v_status IS DISTINCT FROM 'ok' THEN
    RETURN QUERY SELECT v_status, NULL::timestamptz, false;
    RETURN;
  END IF;
  SELECT * INTO v_meta FROM journal.journal_meta AS m;
  SELECT c.txid, c.seq INTO v_cursor_txid, v_cursor_seq
    FROM journal.journal_cursor AS c
    WHERE c.dataset_id = v_meta.dataset_id AND c.activation_id = v_meta.activation_id
      AND c.epoch = v_meta.generation AND c.txid IS NOT NULL;
  v_pressure := journal.cleanup_accounted_bytes();
  FOR v_part IN
    SELECT b.lower
    FROM pg_catalog.pg_inherits AS h
    JOIN pg_catalog.pg_class AS c ON c.oid = h.inhrelid
    CROSS JOIN LATERAL (
      SELECT pg_catalog.substring(pg_catalog.pg_get_expr(c.relpartbound, c.oid),
        '^FOR VALUES FROM [(]''([^'']+)''[)] TO [(]''[^'']+''[)]$')::timestamptz AS lower
    ) AS b
    WHERE h.inhparent = 'journal.event'::regclass AND NOT h.inhdetachpending AND b.lower IS NOT NULL
      AND b.lower + interval '1 hour' <= pg_catalog.clock_timestamp() - interval '5 minutes'
    ORDER BY b.lower
  LOOP
    SELECT EXISTS (
      SELECT FROM journal.event AS e
      WHERE e.accepted_at >= v_part.lower AND e.accepted_at < v_part.lower + interval '1 hour'
        AND (e.txid, e.seq) > (v_cursor_txid, v_cursor_seq)
    ) INTO v_unprocessed;
    IF v_unprocessed THEN
      CONTINUE;
    END IF;
    SELECT EXISTS (
      SELECT FROM journal.event AS e
      WHERE e.accepted_at >= v_part.lower AND e.accepted_at < v_part.lower + interval '1 hour'
        AND (e.txid, e.seq) > (v_bound_txid, v_bound_seq)
    ) INTO v_above;
    IF v_above THEN
      CONTINUE;
    END IF;
    v_old := v_part.lower + interval '1 hour'
      <= pg_catalog.clock_timestamp() - make_interval(secs => v_retention::double precision);
    IF v_old OR v_pressure > v_bytes THEN
      RETURN QUERY SELECT CASE WHEN v_old THEN 'ok_age' ELSE 'ok_replay' END,
        v_part.lower, NOT v_old;
      RETURN;
    END IF;
  END LOOP;
  RETURN QUERY SELECT 'retained'::text, NULL::timestamptz, false;
END
$function$;

CREATE FUNCTION journal.cleanup_stage_event(hour timestamptz, retention_seconds bigint, byte_limit bigint)
RETURNS text
LANGUAGE plpgsql VOLATILE SECURITY INVOKER SET search_path = pg_catalog, pg_temp AS $function$
DECLARE
  v_hour timestamptz := cleanup_stage_event.hour;
  v_retention bigint := cleanup_stage_event.retention_seconds;
  v_bytes bigint := cleanup_stage_event.byte_limit;
  v_v1 text;
  v_v2 text;
  v_h1 timestamptz;
  v_h2 timestamptz;
  v_r1 boolean;
  v_r2 boolean;
  v_name text;
BEGIN
  PERFORM journal.cleanup_session();
  IF v_hour IS NULL OR NOT pg_catalog.isfinite(v_hour)
    OR pg_catalog.date_trunc('hour', pg_catalog.timezone('UTC', v_hour))
      IS DISTINCT FROM pg_catalog.timezone('UTC', v_hour) THEN
    RAISE EXCEPTION 'cleanup: one UTC hour required' USING ERRCODE = '22023';
  END IF;
  SELECT c.verdict, c.hour, c.replay INTO v_v1, v_h1, v_r1
    FROM journal.cleanup_candidate(v_retention, v_bytes) AS c;
  SELECT c.verdict, c.hour, c.replay INTO v_v2, v_h2, v_r2
    FROM journal.cleanup_candidate(v_retention, v_bytes) AS c;
  IF v_v1 IS DISTINCT FROM v_v2 OR v_h1 IS DISTINCT FROM v_h2 OR v_r1 IS DISTINCT FROM v_r2 THEN
    RETURN 'denied';
  END IF;
  IF v_v1 NOT IN ('ok_age', 'ok_replay') THEN
    RETURN v_v1;
  END IF;
  IF v_h1 IS DISTINCT FROM v_hour THEN
    RETURN 'not_oldest';
  END IF;
  v_name := 'event_p' || pg_catalog.to_char(pg_catalog.timezone('UTC', v_hour), 'YYYYMMDDHH24');
  IF EXISTS (
    SELECT FROM pg_catalog.pg_class AS c
    WHERE c.relnamespace = 'journal_part'::regnamespace AND c.relname = 'event_detaching'
  ) THEN
    IF pg_catalog.obj_description('journal_part.event_detaching'::regclass, 'pg_class')
      IS NOT DISTINCT FROM pg_catalog.to_char(pg_catalog.timezone('UTC', v_hour), 'YYYY-MM-DD HH24:MI:SS') THEN
      RETURN v_v1;
    END IF;
    RETURN 'busy';
  END IF;
  IF NOT EXISTS (
    SELECT FROM pg_catalog.pg_class AS c
    JOIN pg_catalog.pg_inherits AS h ON h.inhrelid = c.oid
    WHERE c.relnamespace = 'journal_part'::regnamespace AND c.relname = v_name::name
      AND h.inhparent = 'journal.event'::regclass AND NOT h.inhdetachpending
  ) THEN
    RETURN 'missing';
  END IF;
  EXECUTE pg_catalog.format('ALTER TABLE journal_part.%I RENAME TO event_detaching', v_name);
  EXECUTE pg_catalog.format('COMMENT ON TABLE journal_part.event_detaching IS %L',
    pg_catalog.to_char(pg_catalog.timezone('UTC', v_hour), 'YYYY-MM-DD HH24:MI:SS'));
  RETURN v_v1;
END
$function$;

-- Re-check of the already staged leaf. Does not drop.
CREATE FUNCTION journal.cleanup_staged_status(retention_seconds bigint, byte_limit bigint)
RETURNS text
LANGUAGE plpgsql VOLATILE SECURITY INVOKER SET search_path = pg_catalog, pg_temp AS $function$
DECLARE
  v_retention bigint := cleanup_staged_status.retention_seconds;
  v_bytes bigint := cleanup_staged_status.byte_limit;
  v_meta journal.journal_meta%ROWTYPE;
  v_comment text;
  v_hour timestamptz;
  v_paused boolean;
  v_status text;
  v_bound_txid xid8;
  v_bound_seq bigint;
  v_cursor_txid xid8;
  v_cursor_seq bigint;
  v_attached boolean;
  v_pending boolean;
  v_old boolean;
  v_pressure bigint;
BEGIN
  PERFORM journal.cleanup_session();
  IF v_retention IS NULL OR v_retention < 1 OR v_retention > 259200
    OR v_bytes IS NULL OR v_bytes < 1 OR v_bytes > 8589934592 THEN
    RAISE EXCEPTION 'cleanup: limit is outside the product ceiling' USING ERRCODE = '22023';
  END IF;
  IF to_regclass('journal_part.event_detaching') IS NULL THEN
    RETURN 'missing';
  END IF;
  SELECT h.inhrelid IS NOT NULL, COALESCE(h.inhdetachpending, false)
    INTO v_attached, v_pending
    FROM pg_catalog.pg_class AS c
    LEFT JOIN pg_catalog.pg_inherits AS h ON h.inhrelid = c.oid
    WHERE c.oid = 'journal_part.event_detaching'::regclass;
  IF v_pending THEN
    RETURN 'finalize_required';
  END IF;
  IF v_attached THEN
    RETURN 'detach_required';
  END IF;
  SELECT m.maint_paused_at IS NOT NULL INTO v_paused FROM journal.journal_meta AS m;
  IF v_paused THEN
    RETURN 'paused';
  END IF;
  v_comment := pg_catalog.obj_description('journal_part.event_detaching'::regclass, 'pg_class');
  IF v_comment IS NULL OR v_comment !~ '^[0-9]{4}-[0-9]{2}-[0-9]{2} [0-9]{2}:[0-9]{2}:[0-9]{2}$' THEN
    RETURN 'missing';
  END IF;
  v_hour := v_comment::timestamp AT TIME ZONE 'UTC';
  IF EXISTS (
    SELECT FROM journal_part.event_detaching AS e
    WHERE e.accepted_at < v_hour OR e.accepted_at >= v_hour + interval '1 hour'
  ) THEN
    RETURN 'hour_mismatch';
  END IF;
  IF v_hour + interval '1 hour' > pg_catalog.clock_timestamp() - interval '5 minutes' THEN
    RETURN 'open';
  END IF;
  SELECT b.verdict, b.bound_txid, b.bound_seq INTO v_status, v_bound_txid, v_bound_seq
    FROM journal.cleanup_bound() AS b;
  IF v_status IS DISTINCT FROM 'ok' THEN
    RETURN v_status;
  END IF;
  SELECT * INTO v_meta FROM journal.journal_meta AS m;
  SELECT c.txid, c.seq INTO v_cursor_txid, v_cursor_seq
    FROM journal.journal_cursor AS c
    WHERE c.dataset_id = v_meta.dataset_id AND c.activation_id = v_meta.activation_id
      AND c.epoch = v_meta.generation AND c.txid IS NOT NULL;
  IF EXISTS (
    SELECT FROM journal_part.event_detaching AS e
    WHERE (e.txid, e.seq) > (v_cursor_txid, v_cursor_seq)
  ) THEN
    RETURN 'unprocessed';
  END IF;
  IF EXISTS (
    SELECT FROM journal_part.event_detaching AS e
    WHERE (e.txid, e.seq) > (v_bound_txid, v_bound_seq)
  ) THEN
    RETURN 'above_bound';
  END IF;
  v_old := v_hour + interval '1 hour'
    <= pg_catalog.clock_timestamp() - make_interval(secs => v_retention::double precision);
  v_pressure := journal.cleanup_accounted_bytes()
    + pg_catalog.pg_total_relation_size('journal_part.event_detaching'::regclass);
  IF v_old THEN
    RETURN 'ok_age';
  END IF;
  IF v_pressure > v_bytes THEN
    RETURN 'ok_replay';
  END IF;
  RETURN 'retained';
END
$function$;

CREATE FUNCTION journal.cleanup_drop_staged(retention_seconds bigint, byte_limit bigint)
RETURNS text
LANGUAGE plpgsql VOLATILE SECURITY INVOKER SET search_path = pg_catalog, pg_temp AS $function$
DECLARE
  v_retention bigint := cleanup_drop_staged.retention_seconds;
  v_bytes bigint := cleanup_drop_staged.byte_limit;
  v_first text;
  v_second text;
BEGIN
  PERFORM journal.cleanup_session();
  PERFORM pg_catalog.set_config('statement_timeout', '5s', true);
  v_first := journal.cleanup_staged_status(v_retention, v_bytes);
  v_second := journal.cleanup_staged_status(v_retention, v_bytes);
  IF v_first IS DISTINCT FROM v_second THEN
    RETURN 'denied';
  END IF;
  IF v_first NOT IN ('ok_age', 'ok_replay') THEN
    RETURN v_first;
  END IF;
  DROP TABLE journal_part.event_detaching;
  RETURN v_first;
END
$function$;

RESET ROLE;

REVOKE ALL ON FUNCTION
  journal.cleanup_session(),
  journal.cleanup_ancestry(),
  journal.cleanup_bound(),
  journal.cleanup_accounted_bytes(),
  journal.cleanup_count(timestamptz),
  journal.cleanup_delete(timestamptz, uuid, boolean),
  journal.cleanup_candidate(bigint, bigint),
  journal.cleanup_stage_event(timestamptz, bigint, bigint),
  journal.cleanup_staged_status(bigint, bigint),
  journal.cleanup_drop_staged(bigint, bigint)
  FROM PUBLIC;
GRANT EXECUTE ON FUNCTION
  journal.cleanup_session(),
  journal.cleanup_ancestry(),
  journal.cleanup_bound(),
  journal.cleanup_accounted_bytes(),
  journal.cleanup_count(timestamptz),
  journal.cleanup_delete(timestamptz, uuid, boolean),
  journal.cleanup_candidate(bigint, bigint),
  journal.cleanup_stage_event(timestamptz, bigint, bigint),
  journal.cleanup_staged_status(bigint, bigint),
  journal.cleanup_drop_staged(bigint, bigint)
  TO journal_maint;
