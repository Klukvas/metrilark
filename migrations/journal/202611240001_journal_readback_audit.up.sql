-- 2-31 readback audit fix, applied as a replacement of the S5 body
-- (202611171002). CREATE OR REPLACE keeps owner, ACL and the dependency
-- identity; SECURITY/search_path are restated exactly as in 202611171002.
--  * the runtime audit accepts journal_part.event_detaching on the same terms as
--    the two keytable names (relkind 'r', owner journal_maint): S7 cleanup
--    leaves it detached between cleanup_stage_event and cleanup_drop_staged, and
--    MR010 on it closed admission stickily;
--  * the lifecycle leader check requires the exclusive session lock: a shared
--    holder of (10601, 3) is not the leader.
SET LOCAL ROLE journal_owner;

CREATE OR REPLACE FUNCTION journal.readback_capture(operation_id uuid, event_key_leaf oid, business_key_leaf oid)
RETURNS TABLE(manifest_sha256 bytea, inventory_count bigint, captured_at timestamptz,
  event_key_deadline timestamptz, business_key_deadline timestamptz, exact_retry boolean)
LANGUAGE plpgsql VOLATILE SECURITY DEFINER SET search_path = pg_catalog, journal, pg_temp AS $function$
DECLARE
  v_op uuid := readback_capture.operation_id;
  v_leaves oid[] := ARRAY[readback_capture.event_key_leaf, readback_capture.business_key_leaf]::pg_catalog.oid[];
  v_parents oid[] := ARRAY['journal.dedup_event_key'::pg_catalog.regclass, 'journal.dedup_business_key'::pg_catalog.regclass]::pg_catalog.oid[];
  v_journal_tables oid[] := ARRAY['journal.event'::pg_catalog.regclass, 'journal.dedup_event_key'::pg_catalog.regclass,
    'journal.dedup_business_key'::pg_catalog.regclass]::pg_catalog.oid[];
  v_windows interval[] := ARRAY[interval '96 hours', interval '168 hours'];
  v_maint constant oid := 'journal_maint'::pg_catalog.regrole::pg_catalog.oid;
  v_leaf_schema constant oid := 'journal_part'::pg_catalog.regnamespace::pg_catalog.oid;
  v_journal_schema constant oid := 'journal'::pg_catalog.regnamespace::pg_catalog.oid;
  v_catalog_schema constant oid := 'pg_catalog'::pg_catalog.regnamespace::pg_catalog.oid;
  v_btree constant oid := (SELECT a.oid FROM pg_catalog.pg_am a WHERE a.amname = 'btree'::pg_catalog.name);
  v_segment constant bigint := pg_catalog.pg_size_bytes(pg_catalog.current_setting('segment_size'));
  v_block constant bigint := pg_catalog.current_setting('block_size')::bigint;
  v_meta journal.journal_meta%ROWTYPE;
  v_manifest journal.readback_manifest%ROWTYPE;
  v_items journal.readback_inventory[];
  v_audited oid[];
  v_hours timestamptz[] := ARRAY[NULL, NULL]::timestamptz[];
  v_class record;
  v_bound text;
  v_hour timestamptz;
  v_read timestamptz;
  v_retry boolean;
  v_drain text;
  v_count bigint;
  v_text text;
  v_digest bytea;
  i integer;
BEGIN
  IF session_user OPERATOR(pg_catalog.<>) 'journal_maint'::pg_catalog.name THEN
    RAISE EXCEPTION 'readback_capture: only journal_maint' USING ERRCODE = '42501';
  END IF;
  IF v_op IS NULL OR v_leaves[1] IS NULL OR v_leaves[2] IS NULL OR v_leaves[1] OPERATOR(pg_catalog.=) v_leaves[2] THEN
    RAISE EXCEPTION 'readback_capture: operation and two distinct leaves are required' USING ERRCODE = '22023';
  END IF;
  SELECT m.* INTO v_meta FROM journal.journal_meta m;
  IF NOT FOUND OR v_meta.phase OPERATOR(pg_catalog.<>) 'active'::text THEN
    RAISE EXCEPTION 'readback_capture: journal is not active' USING ERRCODE = 'MR008';
  END IF;
  -- Serialized maintenance: the caller holds the lifecycle leader lock (10601, 3).
  IF NOT EXISTS (SELECT FROM pg_catalog.pg_locks l WHERE l.locktype OPERATOR(pg_catalog.=) 'advisory'::text
      AND l.pid OPERATOR(pg_catalog.=) pg_catalog.pg_backend_pid() AND l.classid OPERATOR(pg_catalog.=) 10601::pg_catalog.oid
      AND l.objid OPERATOR(pg_catalog.=) 3::pg_catalog.oid AND l.objsubid OPERATOR(pg_catalog.=) 2::pg_catalog.int2 AND l.granted
      AND l.mode OPERATOR(pg_catalog.=) 'ExclusiveLock'::text) THEN
    RAISE EXCEPTION 'readback_capture: lifecycle leader lock is not held' USING ERRCODE = 'MR007';
  END IF;
  -- Runtime audit, fail-closed (В-3): around the journal/key tables and in
  -- journal_part nothing but leaf tables, their indexes and TOAST; no RLS,
  -- policy, user trigger or rule; no default/check/index on a routine outside
  -- pg_catalog; no journal_maint object in journal beyond its fixed set.
  SELECT pg_catalog.array_agg(c.oid) INTO v_audited FROM pg_catalog.pg_class c
    WHERE c.oid OPERATOR(pg_catalog.=) ANY (v_journal_tables)
       OR (c.relnamespace OPERATOR(pg_catalog.=) v_leaf_schema AND c.relkind OPERATOR(pg_catalog.=) 'r'::"char");
  IF EXISTS (SELECT FROM pg_catalog.pg_class c WHERE c.relnamespace OPERATOR(pg_catalog.=) v_leaf_schema AND NOT (
        (c.relkind OPERATOR(pg_catalog.=) 'r'::"char" AND c.relowner OPERATOR(pg_catalog.=) v_maint
          AND (EXISTS (SELECT FROM pg_catalog.pg_inherits h WHERE h.inhrelid OPERATOR(pg_catalog.=) c.oid
                         AND h.inhparent OPERATOR(pg_catalog.=) ANY (v_journal_tables))
               OR c.relname OPERATOR(pg_catalog.=) ANY (ARRAY['dedup_event_key_detaching', 'dedup_business_key_detaching', 'event_detaching']::pg_catalog.name[])))
        OR (c.relkind OPERATOR(pg_catalog.=) 'i'::"char" AND c.relowner OPERATOR(pg_catalog.=) v_maint
          AND EXISTS (SELECT FROM pg_catalog.pg_index x WHERE x.indexrelid OPERATOR(pg_catalog.=) c.oid
                        AND x.indrelid OPERATOR(pg_catalog.=) ANY (v_audited)))))
    OR EXISTS (SELECT FROM pg_catalog.pg_type t WHERE t.typnamespace OPERATOR(pg_catalog.=) v_leaf_schema
        AND t.typrelid OPERATOR(pg_catalog.=) 0::pg_catalog.oid
        AND NOT EXISTS (SELECT FROM pg_catalog.pg_type e WHERE e.typarray OPERATOR(pg_catalog.=) t.oid
                          AND e.typrelid OPERATOR(pg_catalog.<>) 0::pg_catalog.oid))
    OR EXISTS (SELECT FROM pg_catalog.pg_proc p WHERE p.pronamespace OPERATOR(pg_catalog.=) v_leaf_schema
        OR (p.proowner OPERATOR(pg_catalog.=) v_maint AND p.proname OPERATOR(pg_catalog.<>) 'install_generation_bounds'::pg_catalog.name))
    OR EXISTS (SELECT FROM pg_catalog.pg_operator o WHERE o.oprnamespace OPERATOR(pg_catalog.=) v_leaf_schema OR o.oprowner OPERATOR(pg_catalog.=) v_maint)
    OR EXISTS (SELECT FROM pg_catalog.pg_collation o WHERE o.collnamespace OPERATOR(pg_catalog.=) v_leaf_schema OR o.collowner OPERATOR(pg_catalog.=) v_maint)
    OR EXISTS (SELECT FROM pg_catalog.pg_conversion o WHERE o.connamespace OPERATOR(pg_catalog.=) v_leaf_schema OR o.conowner OPERATOR(pg_catalog.=) v_maint)
    OR EXISTS (SELECT FROM pg_catalog.pg_ts_config o WHERE o.cfgnamespace OPERATOR(pg_catalog.=) v_leaf_schema OR o.cfgowner OPERATOR(pg_catalog.=) v_maint)
    OR EXISTS (SELECT FROM pg_catalog.pg_ts_dict o WHERE o.dictnamespace OPERATOR(pg_catalog.=) v_leaf_schema OR o.dictowner OPERATOR(pg_catalog.=) v_maint)
    OR EXISTS (SELECT FROM pg_catalog.pg_statistic_ext s WHERE s.stxnamespace OPERATOR(pg_catalog.=) v_leaf_schema
        OR s.stxrelid OPERATOR(pg_catalog.=) ANY (v_audited))
    OR EXISTS (SELECT FROM pg_catalog.pg_class c WHERE c.relnamespace OPERATOR(pg_catalog.=) v_journal_schema
        AND c.relowner OPERATOR(pg_catalog.=) v_maint
        AND c.relname OPERATOR(pg_catalog.<>) ALL (ARRAY['event', 'dedup_event_key', 'dedup_business_key', 'event_seq',
          'event_offset', 'dedup_event_lookup', 'dedup_business_lookup']::pg_catalog.name[]))
    OR EXISTS (SELECT FROM pg_catalog.pg_class c WHERE c.oid OPERATOR(pg_catalog.=) ANY (v_audited) AND (c.relrowsecurity OR c.relforcerowsecurity))
    OR EXISTS (SELECT FROM pg_catalog.pg_policy p WHERE p.polrelid OPERATOR(pg_catalog.=) ANY (v_audited))
    OR EXISTS (SELECT FROM pg_catalog.pg_trigger g WHERE g.tgrelid OPERATOR(pg_catalog.=) ANY (v_audited) AND NOT g.tgisinternal)
    OR EXISTS (SELECT FROM pg_catalog.pg_rewrite w WHERE w.ev_class OPERATOR(pg_catalog.=) ANY (v_audited))
    OR EXISTS (SELECT FROM pg_catalog.pg_depend d JOIN pg_catalog.pg_proc p ON p.oid OPERATOR(pg_catalog.=) d.refobjid
        WHERE d.refclassid OPERATOR(pg_catalog.=) 'pg_catalog.pg_proc'::pg_catalog.regclass::pg_catalog.oid
          AND p.pronamespace OPERATOR(pg_catalog.<>) v_catalog_schema
          AND ((d.classid OPERATOR(pg_catalog.=) 'pg_catalog.pg_attrdef'::pg_catalog.regclass::pg_catalog.oid
                AND d.objid OPERATOR(pg_catalog.=) ANY (SELECT a.oid FROM pg_catalog.pg_attrdef a WHERE a.adrelid OPERATOR(pg_catalog.=) ANY (v_audited)))
            OR (d.classid OPERATOR(pg_catalog.=) 'pg_catalog.pg_constraint'::pg_catalog.regclass::pg_catalog.oid
                AND d.objid OPERATOR(pg_catalog.=) ANY (SELECT k.oid FROM pg_catalog.pg_constraint k WHERE k.conrelid OPERATOR(pg_catalog.=) ANY (v_audited)))
            OR (d.classid OPERATOR(pg_catalog.=) 'pg_catalog.pg_class'::pg_catalog.regclass::pg_catalog.oid
                AND d.objid OPERATOR(pg_catalog.=) ANY (SELECT x.indexrelid FROM pg_catalog.pg_index x WHERE x.indrelid OPERATOR(pg_catalog.=) ANY (v_audited))))) THEN
    RAISE EXCEPTION 'readback_capture: runtime audit of the keytables failed' USING ERRCODE = 'MR010';
  END IF;
  SELECT m.* INTO v_manifest FROM journal.readback_manifest m WHERE m.operation_id OPERATOR(pg_catalog.=) v_op FOR UPDATE;
  v_retry := FOUND;
  IF v_retry THEN
    IF v_manifest.event_key_leaf_oid OPERATOR(pg_catalog.<>) v_leaves[1] OR v_manifest.business_key_leaf_oid OPERATOR(pg_catalog.<>) v_leaves[2] THEN
      RAISE EXCEPTION 'readback_capture: operation bound to other leaves' USING ERRCODE = 'MR006';
    END IF;
    -- Exact retry: same identities, never attached to anything else.
    FOR i IN 1..2 LOOP
      PERFORM FROM pg_catalog.pg_class c WHERE c.oid OPERATOR(pg_catalog.=) v_leaves[i]
        AND c.relnamespace OPERATOR(pg_catalog.=) v_leaf_schema AND c.relowner OPERATOR(pg_catalog.=) v_maint;
      IF NOT FOUND THEN
        RAISE EXCEPTION 'readback_capture: captured leaf is gone' USING ERRCODE = 'MR006';
      END IF;
      IF EXISTS (SELECT FROM pg_catalog.pg_inherits h WHERE h.inhrelid OPERATOR(pg_catalog.=) v_leaves[i]
          AND h.inhparent OPERATOR(pg_catalog.<>) v_parents[i]) THEN
        RAISE EXCEPTION 'readback_capture: captured leaf attached elsewhere' USING ERRCODE = 'MR006';
      END IF;
    END LOOP;
  ELSE
    IF EXISTS (SELECT FROM journal.readback_manifest m
        WHERE (m.event_key_leaf_oid OPERATOR(pg_catalog.=) ANY (v_leaves) OR m.business_key_leaf_oid OPERATOR(pg_catalog.=) ANY (v_leaves))
          AND NOT EXISTS (SELECT FROM journal.readback_phase p WHERE p.operation_id OPERATOR(pg_catalog.=) m.operation_id
                            AND p.phase OPERATOR(pg_catalog.=) 'drop_committed'::text)) THEN
      RAISE EXCEPTION 'readback_capture: leaves bound to another operation' USING ERRCODE = 'MR006';
    END IF;
    FOR i IN 1..2 LOOP
      SELECT c.relkind, c.relnamespace, c.relowner, c.reltablespace, c.relpersistence, h.inhparent, h.inhdetachpending,
             pg_catalog.pg_get_expr(c.relpartbound, c.oid) AS bound INTO v_class
        FROM pg_catalog.pg_class c JOIN pg_catalog.pg_inherits h ON h.inhrelid OPERATOR(pg_catalog.=) c.oid
        WHERE c.oid OPERATOR(pg_catalog.=) v_leaves[i];
      IF NOT FOUND OR v_class.relkind OPERATOR(pg_catalog.<>) 'r'::"char" OR v_class.relnamespace OPERATOR(pg_catalog.<>) v_leaf_schema
          OR v_class.relowner OPERATOR(pg_catalog.<>) v_maint OR v_class.reltablespace OPERATOR(pg_catalog.<>) 0::pg_catalog.oid
          OR v_class.relpersistence OPERATOR(pg_catalog.<>) 'p'::"char" OR v_class.inhparent OPERATOR(pg_catalog.<>) v_parents[i]
          OR v_class.inhdetachpending THEN
        RAISE EXCEPTION 'readback_capture: leaf is not an attached journal_maint leaf of its keytable' USING ERRCODE = 'MR004';
      END IF;
      v_bound := v_class.bound;
      v_hour := pg_catalog.substring(v_bound, '^FOR VALUES FROM \(''([^'']+)''\) TO \(''[^'']+''\)$'::text)::timestamptz;
      IF v_hour IS NULL OR NOT pg_catalog.isfinite(v_hour)
          OR v_bound OPERATOR(pg_catalog.<>) pg_catalog.format('FOR VALUES FROM (%L) TO (%L)', v_hour, v_hour OPERATOR(pg_catalog.+) interval '1 hour')
          OR pg_catalog.date_trunc('hour'::text, pg_catalog.timezone('UTC'::text, v_hour)) OPERATOR(pg_catalog.<>) pg_catalog.timezone('UTC'::text, v_hour) THEN
        RAISE EXCEPTION 'readback_capture: leaf bound is not one UTC hour' USING ERRCODE = 'MR004';
      END IF;
      v_hours[i] := v_hour;
    END LOOP;
    -- Both leaves of one round are due at the same instant: t_b = t_e - 72 h.
    IF v_hours[2] OPERATOR(pg_catalog.<>) (v_hours[1] OPERATOR(pg_catalog.-) interval '72 hours') THEN
      RAISE EXCEPTION 'readback_capture: leaves are not one simultaneous pair' USING ERRCODE = 'MR004';
    END IF;
    IF pg_catalog.clock_timestamp() OPERATOR(pg_catalog.<) (v_hours[1] OPERATOR(pg_catalog.+) interval '1 hour'
        OPERATOR(pg_catalog.+) v_windows[1] OPERATOR(pg_catalog.+) interval '5 minutes') THEN
      RAISE EXCEPTION 'readback_capture: leaves are not due' USING ERRCODE = 'MR003';
    END IF;
    -- Last permissible dedup READ (ADR-0001 §5): a lookup with received_at R
    -- reads [R-W, R+1h); it reaches [t, t+1h) only for R < t+1h+W. received_at
    -- (clock_timestamp() inside the transaction) >= xact_start, so a backend that
    -- may still read the leaf has xact_start < t+1h+W. Positive proof: none lives
    -- (journal.readback_reader_state).
    v_read := v_hours[1] OPERATOR(pg_catalog.+) interval '1 hour' OPERATOR(pg_catalog.+) v_windows[1];
    v_drain := journal.readback_reader_state(v_read, 'SELECT'::text);
    IF v_drain OPERATOR(pg_catalog.=) 'unknown'::text THEN
      RAISE EXCEPTION 'readback_capture: reader visibility unknown' USING ERRCODE = 'MR002';
    ELSIF v_drain OPERATOR(pg_catalog.<>) 'drained'::text THEN
      RAISE EXCEPTION 'readback_capture: readers not drained' USING ERRCODE = 'MR001';
    END IF;
  END IF;
  -- Inventory from the catalogs only: heap, every index, TOAST, every TOAST
  -- index; forks main/fsm/vm/init, segments; main segment 0 always.
  WITH leaves(ord, leaf) AS (SELECT o.n, o.leaf FROM pg_catalog.unnest(v_leaves) WITH ORDINALITY AS o(leaf, n)),
  relations AS (
    SELECT l.ord, l.leaf, l.leaf AS rel, 'heap'::text AS kind, 1 AS kind_order FROM leaves l
    UNION ALL SELECT l.ord, l.leaf, x.indexrelid, 'index'::text, 2 FROM leaves l
      JOIN pg_catalog.pg_index x ON x.indrelid OPERATOR(pg_catalog.=) l.leaf
    UNION ALL SELECT l.ord, l.leaf, c.reltoastrelid, 'toast'::text, 3 FROM leaves l
      JOIN pg_catalog.pg_class c ON c.oid OPERATOR(pg_catalog.=) l.leaf WHERE c.reltoastrelid OPERATOR(pg_catalog.<>) 0::pg_catalog.oid
    UNION ALL SELECT l.ord, l.leaf, x.indexrelid, 'toast_index'::text, 4 FROM leaves l
      JOIN pg_catalog.pg_class c ON c.oid OPERATOR(pg_catalog.=) l.leaf
      JOIN pg_catalog.pg_index x ON x.indrelid OPERATOR(pg_catalog.=) c.reltoastrelid WHERE c.reltoastrelid OPERATOR(pg_catalog.<>) 0::pg_catalog.oid),
  forks(fork, fork_order) AS (VALUES ('main'::text, 1), ('fsm'::text, 2), ('vm'::text, 3), ('init'::text, 4)),
  sized AS (
    SELECT r.ord, r.leaf, r.rel, r.kind, r.kind_order, f.fork, f.fork_order, c.reltablespace,
           pg_catalog.pg_relation_filenode(r.rel::pg_catalog.regclass) AS filenode,
           pg_catalog.pg_relation_size(r.rel::pg_catalog.regclass, f.fork) AS size
      FROM relations r CROSS JOIN forks f JOIN pg_catalog.pg_class c ON c.oid OPERATOR(pg_catalog.=) r.rel),
  segments AS (
    SELECT s.*, g.segment FROM sized s CROSS JOIN LATERAL pg_catalog.generate_series(0::bigint,
      CASE WHEN s.size OPERATOR(pg_catalog.=) 0::bigint
           THEN CASE WHEN s.fork OPERATOR(pg_catalog.=) 'main'::text THEN 0::bigint ELSE -1::bigint END
           ELSE (s.size OPERATOR(pg_catalog.-) 1::bigint) OPERATOR(pg_catalog./) v_segment END) AS g(segment))
  SELECT pg_catalog.array_agg(ROW(v_op, s.item_no, s.leaf, s.rel, s.kind, s.reltablespace, s.filenode, s.fork, s.segment,
           s.bytes, s.bytes)::journal.readback_inventory ORDER BY s.item_no)
    INTO v_items
    FROM (SELECT g.*, pg_catalog.row_number() OVER (ORDER BY g.ord, g.kind_order, g.rel, g.fork_order, g.segment) AS item_no,
                 LEAST(v_segment, g.size OPERATOR(pg_catalog.-) (g.segment OPERATOR(pg_catalog.*) v_segment)) AS bytes
            FROM segments g) s;
  v_count := pg_catalog.cardinality(v_items);
  -- Completeness and the main-fork rule (В-2; the SQL half, the native half is
  -- the actor's pre-DROP check): each leaf has its heap, >= 1 index, TOAST and
  -- TOAST index in the default tablespace; main segment 0 of every relation by
  -- construction; per leaf the main forks hold > 0 bytes; every index and TOAST
  -- index is btree with main >= BLCKSZ.
  IF v_count IS NULL OR v_count OPERATOR(pg_catalog.=) 0::bigint OR EXISTS (
      SELECT FROM pg_catalog.unnest(v_leaves) AS l(leaf) WHERE
        (SELECT pg_catalog.count(*) FROM pg_catalog.unnest(v_items) x WHERE x.leaf_oid OPERATOR(pg_catalog.=) l.leaf
           AND x.relation_kind OPERATOR(pg_catalog.=) 'heap'::text AND x.fork OPERATOR(pg_catalog.=) 'main'::text) OPERATOR(pg_catalog.<>) 1::bigint
        OR NOT EXISTS (SELECT FROM pg_catalog.unnest(v_items) x WHERE x.leaf_oid OPERATOR(pg_catalog.=) l.leaf AND x.relation_kind OPERATOR(pg_catalog.=) 'index'::text)
        OR NOT EXISTS (SELECT FROM pg_catalog.unnest(v_items) x WHERE x.leaf_oid OPERATOR(pg_catalog.=) l.leaf AND x.relation_kind OPERATOR(pg_catalog.=) 'toast'::text)
        OR NOT EXISTS (SELECT FROM pg_catalog.unnest(v_items) x WHERE x.leaf_oid OPERATOR(pg_catalog.=) l.leaf AND x.relation_kind OPERATOR(pg_catalog.=) 'toast_index'::text)
        OR COALESCE((SELECT pg_catalog.sum(x.size_bytes) FROM pg_catalog.unnest(v_items) x WHERE x.leaf_oid OPERATOR(pg_catalog.=) l.leaf
             AND x.fork OPERATOR(pg_catalog.=) 'main'::text), 0::numeric) OPERATOR(pg_catalog.<=) 0::numeric)
    OR EXISTS (SELECT FROM pg_catalog.unnest(v_items) x WHERE x.tablespace_oid OPERATOR(pg_catalog.<>) 0::pg_catalog.oid
        OR x.relfilenode IS NULL OR x.relfilenode OPERATOR(pg_catalog.=) 0::pg_catalog.oid)
    OR EXISTS (SELECT FROM pg_catalog.unnest(v_items) x JOIN pg_catalog.pg_class c ON c.oid OPERATOR(pg_catalog.=) x.relation_oid
        WHERE x.relation_kind OPERATOR(pg_catalog.=) ANY (ARRAY['index', 'toast_index']::text[])
          AND x.fork OPERATOR(pg_catalog.=) 'main'::text AND x.segment OPERATOR(pg_catalog.=) 0::bigint
          AND (c.relam OPERATOR(pg_catalog.<>) v_btree OR x.size_bytes OPERATOR(pg_catalog.<) v_block)) THEN
    RAISE EXCEPTION 'readback_capture: empty or incomplete inventory' USING ERRCODE = 'MR005';
  END IF;
  IF NOT v_retry THEN
    v_manifest.operation_id := v_op;
    v_manifest.dataset_id := v_meta.dataset_id;
    v_manifest.activation_id := v_meta.activation_id;
    v_manifest.event_key_leaf_oid := v_leaves[1];
    v_manifest.business_key_leaf_oid := v_leaves[2];
    v_manifest.inventory_count := v_count;
    v_manifest.captured_at := pg_catalog.clock_timestamp();
    -- Absolute ends of the two DETACH CONCURRENTLY windows (2 x 11 min); the
    -- round ends at captured_at + 25 min. Restart/retry never renews them.
    v_manifest.event_key_deadline := v_manifest.captured_at OPERATOR(pg_catalog.+) interval '11 minutes';
    v_manifest.business_key_deadline := v_manifest.captured_at OPERATOR(pg_catalog.+) interval '22 minutes';
  END IF;
  -- Canonical digest text: header line, then one line per inventory item.
  SELECT pg_catalog.format('v1|%s|%s|%s|%s|%s|%s|%s|%s|%s', v_op, v_manifest.dataset_id, v_manifest.activation_id,
           v_leaves[1], v_leaves[2], v_count,
           (EXTRACT(EPOCH FROM v_manifest.captured_at) OPERATOR(pg_catalog.*) 1000000::numeric)::bigint,
           (EXTRACT(EPOCH FROM v_manifest.event_key_deadline) OPERATOR(pg_catalog.*) 1000000::numeric)::bigint,
           (EXTRACT(EPOCH FROM v_manifest.business_key_deadline) OPERATOR(pg_catalog.*) 1000000::numeric)::bigint)
         OPERATOR(pg_catalog.||) pg_catalog.string_agg(E'\n' OPERATOR(pg_catalog.||) pg_catalog.format('%s|%s|%s|%s|%s|%s|%s|%s|%s|%s',
           x.item_no, x.leaf_oid, x.relation_oid, x.relation_kind, x.tablespace_oid, x.relfilenode, x.fork, x.segment,
           x.size_bytes, x.allocated_bytes), ''::text ORDER BY x.item_no)
    INTO v_text FROM pg_catalog.unnest(v_items) x;
  v_digest := pg_catalog.sha256(pg_catalog.convert_to(v_text, 'UTF8'::pg_catalog.name));
  IF v_retry THEN
    IF v_digest OPERATOR(pg_catalog.<>) v_manifest.manifest_sha256 OR v_count OPERATOR(pg_catalog.<>) v_manifest.inventory_count THEN
      RAISE EXCEPTION 'readback_capture: identities differ from the manifest' USING ERRCODE = 'MR006';
    END IF;
  ELSE
    v_manifest.manifest_sha256 := v_digest;
    INSERT INTO journal.readback_manifest VALUES (v_manifest.*);
    INSERT INTO journal.readback_inventory SELECT x.* FROM pg_catalog.unnest(v_items) x;
    INSERT INTO journal.readback_phase (record_id, operation_id, manifest_sha256, phase, node_slot, node_incarnation, result,
        receipt_id, receipt_sha256, fence_lsn, replay_lsn, at)
      VALUES (pg_catalog.gen_random_uuid(), v_op, v_digest, 'captured', v_meta.active_slot, v_meta.incarnation, 'pass',
        NULL, NULL, NULL, NULL, pg_catalog.clock_timestamp());
  END IF;
  RETURN QUERY SELECT v_manifest.manifest_sha256, v_manifest.inventory_count, v_manifest.captured_at,
    v_manifest.event_key_deadline, v_manifest.business_key_deadline, v_retry;
END
$function$;
RESET ROLE;
