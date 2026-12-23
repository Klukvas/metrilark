-- 2-01 S5: product readback and partition helpers (ADR-0001 §5 «Readback в продукте»,
-- «Доверие inventory и native readback (2-19)», §12; model «Inventory и native
-- readback (2-19)», «Функции journal-pg»; S5 council В-2/В-3). The readback tables
-- are the S1 DDL, unchanged; leaves live in journal_part (202611171001).
--
-- SECURITY DEFINER owner journal_owner, fixed search_path, PUBLIC closed,
-- runtime EXECUTE only journal_maint (session_user checked inside). None of them
-- reads rows of journal_maint's tables: only catalogs, file sizes, readback rows.
--   readback_capture        runtime audit + drain proof + inventory + immutable manifest (exact retry);
--   readback_export         saved inventory/manifest/phases and bootstrap facts for the native actor;
--   readback_sql_witness    pg_stat_file only on paths of the saved inventory;
--   readback_append         append-only phase/result records;
--   readback_writer_horizon in-flight cut of keytable writers (retired-kid cut), boolean only;
--   readback_reader_state   internal (owner only): the drain predicate of both.
-- SECURITY INVOKER partition helpers (journal_maint's own rights; SQL literals
-- cannot carry leaf identifiers, DETACH CONCURRENTLY needs a fixed name):
--   lifecycle_create_leaf   standalone CREATE TABLE + stats 0 + ATTACH of one UTC hour;
--   lifecycle_stage_leaf    fixed name <parent>_detaching, autovacuum off (frozen fork set).
-- Bodies are fully schema-qualified; operands carry exact types.
-- Closed SQLSTATEs (class MR): MR001 readers not drained, MR002 visibility
-- unknown, MR003 not due, MR004 leaf shape, MR005 inventory rule, MR006 manifest
-- conflict, MR007 not serialized, MR008 journal not active, MR009 phase
-- precondition, MR010 runtime audit (tampered catalog around the keytables).
SET LOCAL ROLE journal_owner;

-- Internal (EXECUTE only the owner): the positive proof that no live client
-- backend of a role holding `privilege` (SELECT: dedup readers, INSERT: key
-- writers) on a keytable — or a superuser — runs a transaction begun before
-- `threshold`. 'unknown' when a field is not visible. Returns a closed word,
-- never another session's data.
CREATE FUNCTION journal.readback_reader_state(threshold timestamptz, privilege text)
RETURNS text
LANGUAGE plpgsql STABLE SECURITY DEFINER SET search_path = pg_catalog, journal, pg_temp AS $function$
DECLARE
  v_threshold timestamptz := readback_reader_state.threshold;
  v_privilege text := readback_reader_state.privilege;
  v_parents oid[] := ARRAY['journal.dedup_event_key'::pg_catalog.regclass, 'journal.dedup_business_key'::pg_catalog.regclass]::pg_catalog.oid[];
  v_database oid;
BEGIN
  IF v_threshold IS NULL OR NOT pg_catalog.isfinite(v_threshold) OR v_privilege IS NULL
      OR v_privilege OPERATOR(pg_catalog.<>) ALL (ARRAY['SELECT', 'INSERT']::text[]) THEN
    RAISE EXCEPTION 'readback_reader_state: threshold and SELECT or INSERT required' USING ERRCODE = '22023';
  END IF;
  SELECT d.oid INTO v_database FROM pg_catalog.pg_database d WHERE d.datname OPERATOR(pg_catalog.=) pg_catalog.current_database();
  IF EXISTS (SELECT FROM pg_catalog.pg_stat_activity a JOIN pg_catalog.pg_roles r ON r.oid OPERATOR(pg_catalog.=) a.usesysid
      WHERE a.datid OPERATOR(pg_catalog.=) v_database AND a.backend_type OPERATOR(pg_catalog.=) 'client backend'::text
        AND a.pid OPERATOR(pg_catalog.<>) pg_catalog.pg_backend_pid()
        AND (r.rolsuper OR pg_catalog.has_table_privilege(r.oid, v_parents[1], v_privilege)
             OR pg_catalog.has_table_privilege(r.oid, v_parents[2], v_privilege))
        AND (a.state IS NULL OR (a.xact_start IS NULL AND a.state OPERATOR(pg_catalog.<>) 'idle'::text))) THEN
    RETURN 'unknown';
  END IF;
  IF EXISTS (SELECT FROM pg_catalog.pg_stat_activity a JOIN pg_catalog.pg_roles r ON r.oid OPERATOR(pg_catalog.=) a.usesysid
      WHERE a.datid OPERATOR(pg_catalog.=) v_database AND a.backend_type OPERATOR(pg_catalog.=) 'client backend'::text
        AND a.pid OPERATOR(pg_catalog.<>) pg_catalog.pg_backend_pid()
        AND (r.rolsuper OR pg_catalog.has_table_privilege(r.oid, v_parents[1], v_privilege)
             OR pg_catalog.has_table_privilege(r.oid, v_parents[2], v_privilege))
        AND a.xact_start OPERATOR(pg_catalog.<) v_threshold) THEN
    RETURN 'not_drained';
  END IF;
  RETURN 'drained';
END
$function$;

CREATE FUNCTION journal.readback_capture(operation_id uuid, event_key_leaf oid, business_key_leaf oid)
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
      AND l.objid OPERATOR(pg_catalog.=) 3::pg_catalog.oid AND l.objsubid OPERATOR(pg_catalog.=) 2::pg_catalog.int2 AND l.granted) THEN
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
               OR c.relname OPERATOR(pg_catalog.=) ANY (ARRAY['dedup_event_key_detaching', 'dedup_business_key_detaching']::pg_catalog.name[])))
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

CREATE FUNCTION journal.readback_export(operation_id uuid, phase text)
RETURNS TABLE(row_kind text, item_no bigint, leaf_oid oid, relation_oid oid, relation_kind text, tablespace_oid oid,
  relfilenode oid, fork text, segment bigint, size_bytes bigint, allocated_bytes bigint, header text)
LANGUAGE plpgsql STABLE SECURITY DEFINER SET search_path = pg_catalog, journal, pg_temp AS $function$
DECLARE
  v_op uuid := readback_export.operation_id;
  v_phase text := readback_export.phase;
  v_manifest journal.readback_manifest%ROWTYPE;
  v_meta journal.journal_meta%ROWTYPE;
  v_fence pg_lsn;
  v_dropped boolean;
  v_bootstrap jsonb;
BEGIN
  IF session_user OPERATOR(pg_catalog.<>) 'journal_maint'::pg_catalog.name THEN
    RAISE EXCEPTION 'readback_export: only journal_maint' USING ERRCODE = '42501';
  END IF;
  IF v_op IS NULL OR v_phase IS NULL
      OR v_phase OPERATOR(pg_catalog.<>) ALL (ARRAY['pre_drop', 'primary', 'standby', 'tombstone', 'status']::text[]) THEN
    RAISE EXCEPTION 'readback_export: fixed phase required' USING ERRCODE = '22023';
  END IF;
  SELECT m.* INTO v_meta FROM journal.journal_meta m;
  -- Trusted dataset facts from the bootstrap receipt (S2): the bootstrap hour
  -- bounds retro business leaves; the physical system identifier binds a node
  -- receipt to the replicated catalog.
  SELECT pg_catalog.jsonb_build_object('dataset_id', b.dataset_id,
           'bootstrap_at_us', (EXTRACT(EPOCH FROM b.created_at) OPERATOR(pg_catalog.*) 1000000::numeric)::bigint,
           'system_identifier', b.receipt_body OPERATOR(pg_catalog.->>) 'system_identifier'::text,
           'active_slot', v_meta.active_slot, 'incarnation', v_meta.incarnation)
    INTO v_bootstrap FROM journal.dataset_bootstrap_receipt b
    WHERE b.dataset_id OPERATOR(pg_catalog.=) v_meta.dataset_id;
  IF v_phase OPERATOR(pg_catalog.=) 'status'::text THEN
    RETURN QUERY SELECT 'bootstrap'::text, NULL::bigint, NULL::oid, NULL::oid, NULL::text, NULL::oid, NULL::oid, NULL::text,
      NULL::bigint, NULL::bigint, NULL::bigint, v_bootstrap::text;
  END IF;
  SELECT m.* INTO v_manifest FROM journal.readback_manifest m WHERE m.operation_id OPERATOR(pg_catalog.=) v_op;
  IF NOT FOUND THEN
    RETURN;
  END IF;
  SELECT p.fence_lsn INTO v_fence FROM journal.readback_phase p
    WHERE p.operation_id OPERATOR(pg_catalog.=) v_op AND p.phase OPERATOR(pg_catalog.=) 'drop_committed'::text
      AND p.result OPERATOR(pg_catalog.=) 'pass'::text;
  v_dropped := FOUND;
  IF (v_phase OPERATOR(pg_catalog.=) 'pre_drop'::text AND v_dropped)
      OR (v_phase OPERATOR(pg_catalog.=) ANY (ARRAY['primary', 'standby', 'tombstone']::text[]) AND NOT v_dropped) THEN
    RAISE EXCEPTION 'readback_export: phase does not match the operation state' USING ERRCODE = 'MR009';
  END IF;
  RETURN QUERY SELECT 'manifest'::text, NULL::bigint, NULL::oid, NULL::oid, NULL::text, NULL::oid, NULL::oid, NULL::text,
    NULL::bigint, NULL::bigint, NULL::bigint, (v_bootstrap OPERATOR(pg_catalog.||) pg_catalog.jsonb_build_object(
    'operation_id', v_manifest.operation_id, 'manifest_dataset_id', v_manifest.dataset_id, 'activation_id', v_manifest.activation_id,
    'event_key_leaf_oid', v_manifest.event_key_leaf_oid::bigint, 'business_key_leaf_oid', v_manifest.business_key_leaf_oid::bigint,
    'inventory_count', v_manifest.inventory_count, 'manifest_sha256', pg_catalog.encode(v_manifest.manifest_sha256, 'hex'::text),
    'captured_at_us', (EXTRACT(EPOCH FROM v_manifest.captured_at) OPERATOR(pg_catalog.*) 1000000::numeric)::bigint,
    'event_key_deadline_us', (EXTRACT(EPOCH FROM v_manifest.event_key_deadline) OPERATOR(pg_catalog.*) 1000000::numeric)::bigint,
    'business_key_deadline_us', (EXTRACT(EPOCH FROM v_manifest.business_key_deadline) OPERATOR(pg_catalog.*) 1000000::numeric)::bigint,
    'database_oid', (SELECT d.oid::bigint FROM pg_catalog.pg_database d WHERE d.datname OPERATOR(pg_catalog.=) pg_catalog.current_database()),
    'database_tablespace', (SELECT t.spcname FROM pg_catalog.pg_database d JOIN pg_catalog.pg_tablespace t
                             ON t.oid OPERATOR(pg_catalog.=) d.dattablespace WHERE d.datname OPERATOR(pg_catalog.=) pg_catalog.current_database()),
    'segment_size', pg_catalog.pg_size_bytes(pg_catalog.current_setting('segment_size'::text)),
    'block_size', pg_catalog.current_setting('block_size'::text)::bigint,
    'fence_lsn', v_fence::text,
    'phases', COALESCE((SELECT pg_catalog.jsonb_agg(pg_catalog.jsonb_build_object('phase', p.phase, 'node_slot', p.node_slot,
        'node_incarnation', p.node_incarnation, 'result', p.result, 'receipt_sha256', pg_catalog.encode(p.receipt_sha256, 'hex'::text),
        'fence_lsn', p.fence_lsn::text, 'replay_lsn', p.replay_lsn::text,
        'at_us', (EXTRACT(EPOCH FROM p.at) OPERATOR(pg_catalog.*) 1000000::numeric)::bigint) ORDER BY p.at, p.record_id)
      FROM journal.readback_phase p WHERE p.operation_id OPERATOR(pg_catalog.=) v_op), '[]'::jsonb)))::text;
  IF v_phase OPERATOR(pg_catalog.<>) 'status'::text THEN
    RETURN QUERY SELECT 'item'::text, i.item_no, i.leaf_oid, i.relation_oid, i.relation_kind, i.tablespace_oid, i.relfilenode,
      i.fork, i.segment, i.size_bytes, i.allocated_bytes, NULL::text
      FROM journal.readback_inventory i WHERE i.operation_id OPERATOR(pg_catalog.=) v_op ORDER BY i.item_no;
  END IF;
END
$function$;

CREATE FUNCTION journal.readback_sql_witness(operation_id uuid)
RETURNS TABLE(item_no bigint, present boolean, size_bytes bigint)
LANGUAGE plpgsql STABLE SECURITY DEFINER SET search_path = pg_catalog, journal, pg_temp AS $function$
DECLARE
  v_op uuid := readback_sql_witness.operation_id;
  v_database oid;
BEGIN
  IF session_user OPERATOR(pg_catalog.<>) 'journal_maint'::pg_catalog.name THEN
    RAISE EXCEPTION 'readback_sql_witness: only journal_maint' USING ERRCODE = '42501';
  END IF;
  IF NOT EXISTS (SELECT FROM journal.readback_manifest m WHERE m.operation_id OPERATOR(pg_catalog.=) v_op) THEN
    RAISE EXCEPTION 'readback_sql_witness: unknown operation' USING ERRCODE = 'MR009';
  END IF;
  -- Only the registered default tablespace; never a caller path.
  IF EXISTS (SELECT FROM journal.readback_inventory i WHERE i.operation_id OPERATOR(pg_catalog.=) v_op
        AND i.tablespace_oid OPERATOR(pg_catalog.<>) 0::pg_catalog.oid)
      OR (SELECT t.spcname FROM pg_catalog.pg_database d JOIN pg_catalog.pg_tablespace t ON t.oid OPERATOR(pg_catalog.=) d.dattablespace
          WHERE d.datname OPERATOR(pg_catalog.=) pg_catalog.current_database()) OPERATOR(pg_catalog.<>) 'pg_default'::pg_catalog.name THEN
    RAISE EXCEPTION 'readback_sql_witness: foreign tablespace' USING ERRCODE = 'MR004';
  END IF;
  SELECT d.oid INTO v_database FROM pg_catalog.pg_database d WHERE d.datname OPERATOR(pg_catalog.=) pg_catalog.current_database();
  RETURN QUERY SELECT i.item_no, s.size IS NOT NULL, s.size
    FROM journal.readback_inventory i
    CROSS JOIN LATERAL pg_catalog.pg_stat_file('base/'::text OPERATOR(pg_catalog.||) v_database::text OPERATOR(pg_catalog.||) '/'::text
      OPERATOR(pg_catalog.||) i.relfilenode::text
      OPERATOR(pg_catalog.||) CASE i.fork WHEN 'main'::text THEN ''::text ELSE '_'::text OPERATOR(pg_catalog.||) i.fork END
      OPERATOR(pg_catalog.||) CASE WHEN i.segment OPERATOR(pg_catalog.=) 0::bigint THEN ''::text
                                   ELSE '.'::text OPERATOR(pg_catalog.||) i.segment::text END, true) AS s
    WHERE i.operation_id OPERATOR(pg_catalog.=) v_op ORDER BY i.item_no;
END
$function$;

CREATE FUNCTION journal.readback_append(operation_id uuid, manifest_sha256 bytea, phase text, node_slot text,
  node_incarnation uuid, result text, receipt_id uuid, receipt_sha256 bytea, fence_lsn pg_lsn, replay_lsn pg_lsn)
RETURNS uuid
LANGUAGE plpgsql VOLATILE SECURITY DEFINER SET search_path = pg_catalog, journal, pg_temp AS $function$
DECLARE
  v_op uuid := readback_append.operation_id;
  v_digest bytea := readback_append.manifest_sha256;
  v_phase text := readback_append.phase;
  v_slot text := readback_append.node_slot;
  v_incarnation uuid := readback_append.node_incarnation;
  v_result text := readback_append.result;
  v_receipt uuid := readback_append.receipt_id;
  v_receipt_sha bytea := readback_append.receipt_sha256;
  v_fence pg_lsn := readback_append.fence_lsn;
  v_replay pg_lsn := readback_append.replay_lsn;
  v_meta journal.journal_meta%ROWTYPE;
  v_manifest journal.readback_manifest%ROWTYPE;
  v_dropped_fence pg_lsn;
  v_record uuid := pg_catalog.gen_random_uuid();
  v_primary_phase boolean;
BEGIN
  IF session_user OPERATOR(pg_catalog.<>) 'journal_maint'::pg_catalog.name THEN
    RAISE EXCEPTION 'readback_append: only journal_maint' USING ERRCODE = '42501';
  END IF;
  SELECT m.* INTO v_manifest FROM journal.readback_manifest m WHERE m.operation_id OPERATOR(pg_catalog.=) v_op FOR UPDATE;
  IF NOT FOUND OR v_digest IS NULL OR v_digest OPERATOR(pg_catalog.<>) v_manifest.manifest_sha256 THEN
    RAISE EXCEPTION 'readback_append: unknown operation or manifest digest' USING ERRCODE = 'MR009';
  END IF;
  IF v_phase IS NULL OR v_phase OPERATOR(pg_catalog.<>) ALL (ARRAY['captured', 'drop_committed', 'primary_readback', 'standby_readback',
        'complete', 'incident']::text[])
      OR v_result IS NULL OR v_result OPERATOR(pg_catalog.<>) ALL (ARRAY['pending', 'pass', 'fail', 'unknown']::text[])
      OR v_slot IS NULL OR v_slot OPERATOR(pg_catalog.<>) ALL (ARRAY['slot_a', 'slot_b']::text[]) OR v_incarnation IS NULL
      OR (v_receipt IS NULL) OPERATOR(pg_catalog.<>) (v_receipt_sha IS NULL)
      OR (v_receipt_sha IS NOT NULL AND pg_catalog.length(v_receipt_sha) OPERATOR(pg_catalog.<>) 32) THEN
    RAISE EXCEPTION 'readback_append: closed phase/result/node values required' USING ERRCODE = '22023';
  END IF;
  SELECT m.* INTO v_meta FROM journal.journal_meta m;
  SELECT p.fence_lsn INTO v_dropped_fence FROM journal.readback_phase p
    WHERE p.operation_id OPERATOR(pg_catalog.=) v_op AND p.phase OPERATOR(pg_catalog.=) 'drop_committed'::text
      AND p.result OPERATOR(pg_catalog.=) 'pass'::text;
  v_primary_phase := v_phase OPERATOR(pg_catalog.=) ANY (ARRAY['captured', 'drop_committed', 'primary_readback', 'complete']::text[]);
  IF v_primary_phase AND (v_slot OPERATOR(pg_catalog.<>) v_meta.active_slot OR v_incarnation OPERATOR(pg_catalog.<>) v_meta.incarnation) THEN
    RAISE EXCEPTION 'readback_append: primary phase from another node' USING ERRCODE = 'MR009';
  END IF;
  IF v_phase OPERATOR(pg_catalog.=) 'incident'::text THEN
    IF v_result OPERATOR(pg_catalog.<>) ALL (ARRAY['fail', 'unknown']::text[]) THEN
      RAISE EXCEPTION 'readback_append: incident is fail or unknown' USING ERRCODE = 'MR009';
    END IF;
  ELSIF v_phase OPERATOR(pg_catalog.=) 'captured'::text THEN
    -- Native pre-DROP verification of the primary: only before DROP, with a receipt.
    IF v_receipt IS NULL OR v_result OPERATOR(pg_catalog.<>) ALL (ARRAY['pass', 'fail']::text[]) OR v_dropped_fence IS NOT NULL
        OR v_fence IS NOT NULL OR v_replay IS NOT NULL THEN
      RAISE EXCEPTION 'readback_append: pre-drop record needs a receipt before DROP' USING ERRCODE = 'MR009';
    END IF;
  ELSIF v_phase OPERATOR(pg_catalog.=) 'drop_committed'::text THEN
    -- Catalog readback 1 (ADR-0001 §5): no OID, no inheritance link, no filenode owner.
    IF v_result OPERATOR(pg_catalog.<>) 'pass'::text OR v_fence IS NULL OR v_replay IS NOT NULL OR v_receipt IS NOT NULL
        OR v_dropped_fence IS NOT NULL OR v_fence OPERATOR(pg_catalog.>) pg_catalog.pg_current_wal_flush_lsn()
        OR EXISTS (SELECT FROM journal.readback_inventory i JOIN pg_catalog.pg_class c ON c.oid OPERATOR(pg_catalog.=) i.relation_oid
                   WHERE i.operation_id OPERATOR(pg_catalog.=) v_op)
        OR EXISTS (SELECT FROM journal.readback_inventory i JOIN pg_catalog.pg_inherits h
                     ON h.inhrelid OPERATOR(pg_catalog.=) i.relation_oid OR h.inhparent OPERATOR(pg_catalog.=) i.relation_oid
                   WHERE i.operation_id OPERATOR(pg_catalog.=) v_op)
        OR EXISTS (SELECT FROM journal.readback_inventory i WHERE i.operation_id OPERATOR(pg_catalog.=) v_op
                   AND pg_catalog.pg_filenode_relation(0::pg_catalog.oid, i.relfilenode) IS NOT NULL) THEN
      RAISE EXCEPTION 'readback_append: catalog still holds the leaves or the fence is invalid' USING ERRCODE = 'MR009';
    END IF;
  ELSIF v_phase OPERATOR(pg_catalog.=) 'primary_readback'::text THEN
    IF v_dropped_fence IS NULL OR v_receipt IS NULL OR v_result OPERATOR(pg_catalog.<>) ALL (ARRAY['pass', 'fail']::text[]) THEN
      RAISE EXCEPTION 'readback_append: primary readback needs the fence and a receipt' USING ERRCODE = 'MR009';
    END IF;
  ELSIF v_phase OPERATOR(pg_catalog.=) 'standby_readback'::text THEN
    IF v_dropped_fence IS NULL OR v_receipt IS NULL OR v_result OPERATOR(pg_catalog.<>) ALL (ARRAY['pass', 'fail']::text[])
        OR v_slot OPERATOR(pg_catalog.=) v_meta.active_slot OR v_replay IS NULL OR v_replay OPERATOR(pg_catalog.<) v_dropped_fence THEN
      RAISE EXCEPTION 'readback_append: standby readback needs replay >= fence and a receipt' USING ERRCODE = 'MR009';
    END IF;
  ELSIF v_phase OPERATOR(pg_catalog.=) 'complete'::text THEN
    IF v_result OPERATOR(pg_catalog.<>) 'pass'::text OR v_dropped_fence IS NULL
        OR NOT EXISTS (SELECT FROM journal.readback_phase p WHERE p.operation_id OPERATOR(pg_catalog.=) v_op
                       AND p.phase OPERATOR(pg_catalog.=) 'primary_readback'::text AND p.result OPERATOR(pg_catalog.=) 'pass'::text)
        OR NOT EXISTS (SELECT FROM journal.readback_phase p WHERE p.operation_id OPERATOR(pg_catalog.=) v_op
                       AND p.phase OPERATOR(pg_catalog.=) 'standby_readback'::text AND p.result OPERATOR(pg_catalog.=) 'pass'::text)
        OR EXISTS (SELECT FROM journal.readback_phase p WHERE p.operation_id OPERATOR(pg_catalog.=) v_op
                   AND p.phase OPERATOR(pg_catalog.=) ANY (ARRAY['incident', 'complete']::text[])) THEN
      RAISE EXCEPTION 'readback_append: complete needs every pass and no incident' USING ERRCODE = 'MR009';
    END IF;
  ELSE
    RAISE EXCEPTION 'readback_append: pending is never recorded' USING ERRCODE = 'MR009';
  END IF;
  INSERT INTO journal.readback_phase (record_id, operation_id, manifest_sha256, phase, node_slot, node_incarnation, result,
      receipt_id, receipt_sha256, fence_lsn, replay_lsn, at)
    VALUES (v_record, v_op, v_digest, v_phase, v_slot, v_incarnation, v_result, v_receipt, v_receipt_sha, v_fence, v_replay,
      pg_catalog.clock_timestamp());
  RETURN v_record;
END
$function$;

CREATE FUNCTION journal.readback_writer_horizon(writers_confirmed_at timestamptz)
RETURNS boolean
LANGUAGE plpgsql STABLE SECURITY DEFINER SET search_path = pg_catalog, journal, pg_temp AS $function$
DECLARE
  v_confirmed timestamptz := readback_writer_horizon.writers_confirmed_at;
  v_state text;
BEGIN
  IF session_user OPERATOR(pg_catalog.<>) 'journal_maint'::pg_catalog.name THEN
    RAISE EXCEPTION 'readback_writer_horizon: only journal_maint' USING ERRCODE = '42501';
  END IF;
  IF v_confirmed IS NULL OR NOT pg_catalog.isfinite(v_confirmed) OR v_confirmed OPERATOR(pg_catalog.>) pg_catalog.clock_timestamp() THEN
    RAISE EXCEPTION 'readback_writer_horizon: a past confirmation instant is required' USING ERRCODE = '22023';
  END IF;
  -- Retired-kid in-flight cut: true only when no backend of a role that can
  -- insert keys holds a transaction begun before the confirmation. Nothing
  -- about other sessions leaves this function except that boolean.
  v_state := journal.readback_reader_state(v_confirmed, 'INSERT'::text);
  IF v_state OPERATOR(pg_catalog.=) 'unknown'::text THEN
    RAISE EXCEPTION 'readback_writer_horizon: writer visibility unknown' USING ERRCODE = 'MR002';
  END IF;
  RETURN v_state OPERATOR(pg_catalog.=) 'drained'::text;
END
$function$;

-- SECURITY INVOKER: executes with journal_maint's own rights (owner of the
-- parents, USAGE and CREATE on journal_part). One UTC hour: standalone CREATE
-- TABLE, statistics 0 on every sensitive column before any data, then ATTACH.
CREATE FUNCTION journal.lifecycle_create_leaf(parent text, hour timestamptz)
RETURNS oid
LANGUAGE plpgsql VOLATILE SECURITY INVOKER SET search_path = pg_catalog, pg_temp AS $function$
DECLARE
  v_parent text := lifecycle_create_leaf.parent;
  v_hour timestamptz := lifecycle_create_leaf.hour;
  v_upper timestamptz;
  v_name text;
  v_leaf oid;
  v_column record;
BEGIN
  IF v_parent IS NULL OR v_parent OPERATOR(pg_catalog.<>) ALL (ARRAY['event', 'dedup_event_key', 'dedup_business_key']::text[]) THEN
    RAISE EXCEPTION 'lifecycle_create_leaf: fixed parent required' USING ERRCODE = '22023';
  END IF;
  IF v_hour IS NULL OR NOT pg_catalog.isfinite(v_hour)
      OR pg_catalog.date_trunc('hour'::text, pg_catalog.timezone('UTC'::text, v_hour)) OPERATOR(pg_catalog.<>) pg_catalog.timezone('UTC'::text, v_hour) THEN
    RAISE EXCEPTION 'lifecycle_create_leaf: one UTC hour required' USING ERRCODE = '22023';
  END IF;
  v_upper := v_hour OPERATOR(pg_catalog.+) interval '1 hour';
  v_name := v_parent OPERATOR(pg_catalog.||) '_p'::text OPERATOR(pg_catalog.||)
    pg_catalog.to_char(pg_catalog.timezone('UTC'::text, v_hour), 'YYYYMMDDHH24'::text);
  SELECT c.oid INTO v_leaf FROM pg_catalog.pg_class c
    WHERE c.relnamespace OPERATOR(pg_catalog.=) 'journal_part'::pg_catalog.regnamespace::pg_catalog.oid
      AND c.relname OPERATOR(pg_catalog.=) v_name::pg_catalog.name;
  IF FOUND THEN
    IF NOT EXISTS (SELECT FROM pg_catalog.pg_inherits h JOIN pg_catalog.pg_class c ON c.oid OPERATOR(pg_catalog.=) h.inhrelid
        WHERE h.inhrelid OPERATOR(pg_catalog.=) v_leaf
          AND h.inhparent OPERATOR(pg_catalog.=) pg_catalog.format('journal.%I', v_parent)::pg_catalog.regclass::pg_catalog.oid
          AND NOT h.inhdetachpending
          AND pg_catalog.pg_get_expr(c.relpartbound, c.oid) OPERATOR(pg_catalog.=) pg_catalog.format('FOR VALUES FROM (%L) TO (%L)', v_hour, v_upper)) THEN
      RAISE EXCEPTION 'lifecycle_create_leaf: existing leaf has another shape' USING ERRCODE = 'MR004';
    END IF;
    RETURN v_leaf;
  END IF;
  EXECUTE pg_catalog.format('CREATE TABLE journal_part.%I (LIKE journal.%I INCLUDING DEFAULTS INCLUDING CONSTRAINTS INCLUDING STORAGE)',
    v_name, v_parent);
  v_leaf := pg_catalog.format('journal_part.%I', v_name)::pg_catalog.regclass::pg_catalog.oid;
  FOR v_column IN SELECT a.attname FROM pg_catalog.pg_attribute a
      WHERE a.attrelid OPERATOR(pg_catalog.=) v_leaf AND a.attnum OPERATOR(pg_catalog.>) 0::pg_catalog.int2 AND NOT a.attisdropped
        AND (a.atttypid OPERATOR(pg_catalog.=) ANY (ARRAY['pg_catalog.text'::pg_catalog.regtype, 'pg_catalog.bytea'::pg_catalog.regtype,
               'pg_catalog.jsonb'::pg_catalog.regtype]::pg_catalog.oid[])
             OR a.atttypid OPERATOR(pg_catalog.=) ANY (SELECT t.oid FROM pg_catalog.pg_type t WHERE t.typcategory OPERATOR(pg_catalog.=) 'A'::"char"))
      ORDER BY a.attnum LOOP
    EXECUTE pg_catalog.format('ALTER TABLE journal_part.%I ALTER COLUMN %I SET STATISTICS 0', v_name, v_column.attname);
  END LOOP;
  -- The matching CHECK lets ATTACH skip the validation scan.
  EXECUTE pg_catalog.format('ALTER TABLE journal_part.%I ADD CONSTRAINT %I CHECK (accepted_at >= %L::timestamptz AND accepted_at < %L::timestamptz)',
    v_name, v_name OPERATOR(pg_catalog.||) '_bound'::text, v_hour, v_upper);
  EXECUTE pg_catalog.format('ALTER TABLE journal.%I ATTACH PARTITION journal_part.%I FOR VALUES FROM (%L) TO (%L)',
    v_parent, v_name, v_hour, v_upper);
  EXECUTE pg_catalog.format('ALTER TABLE journal_part.%I DROP CONSTRAINT %I', v_name, v_name OPERATOR(pg_catalog.||) '_bound'::text);
  RETURN v_leaf;
END
$function$;

-- Before capture: the fixed name for the literal DETACH/FINALIZE/DROP and
-- autovacuum off on the leaf and its TOAST, so no fsm/vm fork appears between
-- the inventory and DROP (a changed fork set would be a manifest conflict).
CREATE FUNCTION journal.lifecycle_stage_leaf(leaf oid)
RETURNS text
LANGUAGE plpgsql VOLATILE SECURITY INVOKER SET search_path = pg_catalog, pg_temp AS $function$
DECLARE
  v_leaf oid := lifecycle_stage_leaf.leaf;
  v_class record;
  v_parent text;
  v_target text;
BEGIN
  SELECT c.relname::text AS relname, c.relkind, c.relnamespace, c.relowner,
         (SELECT p.relname::text FROM pg_catalog.pg_inherits h JOIN pg_catalog.pg_class p ON p.oid OPERATOR(pg_catalog.=) h.inhparent
           WHERE h.inhrelid OPERATOR(pg_catalog.=) c.oid
             AND p.relnamespace OPERATOR(pg_catalog.=) 'journal'::pg_catalog.regnamespace::pg_catalog.oid) AS parent
    INTO v_class FROM pg_catalog.pg_class c WHERE c.oid OPERATOR(pg_catalog.=) v_leaf;
  IF NOT FOUND OR v_class.relkind OPERATOR(pg_catalog.<>) 'r'::"char"
      OR v_class.relnamespace OPERATOR(pg_catalog.<>) 'journal_part'::pg_catalog.regnamespace::pg_catalog.oid
      OR v_class.relowner OPERATOR(pg_catalog.<>) 'journal_maint'::pg_catalog.regrole::pg_catalog.oid THEN
    RAISE EXCEPTION 'lifecycle_stage_leaf: not a journal_maint leaf' USING ERRCODE = 'MR004';
  END IF;
  v_parent := COALESCE(v_class.parent, pg_catalog.substring(v_class.relname, '^(dedup_event_key|dedup_business_key)_detaching$'::text));
  IF v_parent IS NULL OR v_parent OPERATOR(pg_catalog.<>) ALL (ARRAY['dedup_event_key', 'dedup_business_key']::text[]) THEN
    RAISE EXCEPTION 'lifecycle_stage_leaf: not a keytable leaf' USING ERRCODE = 'MR004';
  END IF;
  v_target := v_parent OPERATOR(pg_catalog.||) '_detaching'::text;
  IF v_class.relname OPERATOR(pg_catalog.<>) v_target THEN
    IF EXISTS (SELECT FROM pg_catalog.pg_class c WHERE c.relnamespace OPERATOR(pg_catalog.=) 'journal_part'::pg_catalog.regnamespace::pg_catalog.oid
        AND c.relname OPERATOR(pg_catalog.=) v_target::pg_catalog.name) THEN
      RAISE EXCEPTION 'lifecycle_stage_leaf: another leaf is being detached' USING ERRCODE = 'MR004';
    END IF;
    EXECUTE pg_catalog.format('ALTER TABLE journal_part.%I RENAME TO %I', v_class.relname, v_target);
  END IF;
  EXECUTE pg_catalog.format('ALTER TABLE journal_part.%I SET (autovacuum_enabled = false, toast.autovacuum_enabled = false)', v_target);
  RETURN v_target;
END
$function$;
RESET ROLE;

REVOKE ALL ON FUNCTION journal.readback_reader_state(timestamptz, text), journal.readback_capture(uuid, oid, oid), journal.readback_export(uuid, text),
  journal.readback_sql_witness(uuid), journal.readback_append(uuid, bytea, text, text, uuid, text, uuid, bytea, pg_lsn, pg_lsn),
  journal.readback_writer_horizon(timestamptz), journal.lifecycle_create_leaf(text, timestamptz),
  journal.lifecycle_stage_leaf(oid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION journal.readback_capture(uuid, oid, oid), journal.readback_export(uuid, text),
  journal.readback_sql_witness(uuid), journal.readback_append(uuid, bytea, text, text, uuid, text, uuid, bytea, pg_lsn, pg_lsn),
  journal.readback_writer_horizon(timestamptz), journal.lifecycle_create_leaf(text, timestamptz),
  journal.lifecycle_stage_leaf(oid) TO journal_maint;
-- The inventory-only SQL witness: exactly this overload, only the owner.
GRANT EXECUTE ON FUNCTION pg_catalog.pg_stat_file(text, boolean) TO journal_owner;

-- Owner decision Q1 (2026-11-17): a privacy incident sticks closed on
-- journal_meta and is appended to journal.privacy_incident. Only these
-- SECURITY DEFINER functions write either. journal_maint may close;
-- reopening is the migration identity (journal_owner) until 4-08.
-- Q2: standby lag is an incident without this close (the caller omits it).
SET LOCAL ROLE journal_owner;
ALTER TABLE journal.journal_meta
  ADD COLUMN privacy_closed_at timestamptz,
  ADD COLUMN privacy_close_reason text,
  ADD CONSTRAINT journal_meta_privacy_close_check CHECK ((privacy_closed_at IS NULL) = (privacy_close_reason IS NULL)),
  ADD CONSTRAINT journal_meta_privacy_reason_check CHECK (
    privacy_close_reason IS NULL OR (
      char_length(privacy_close_reason) BETWEEN 1 AND 64
      AND privacy_close_reason OPERATOR(pg_catalog.=) lower(privacy_close_reason)
      AND pg_catalog.translate(privacy_close_reason, 'abcdefghijklmnopqrstuvwxyz0123456789_', ''::text) OPERATOR(pg_catalog.=) ''::text));
ALTER TABLE journal.journal_meta ALTER COLUMN privacy_close_reason SET STATISTICS 0;

CREATE TABLE journal.privacy_incident (
  incident_seq bigint GENERATED ALWAYS AS IDENTITY (SEQUENCE NAME journal.privacy_incident_incident_seq_seq MINVALUE 1 MAXVALUE 1099511627776 START WITH 1 INCREMENT BY 1 CACHE 1 NO CYCLE) PRIMARY KEY,
  recorded_at timestamptz NOT NULL DEFAULT pg_catalog.clock_timestamp(),
  action text NOT NULL CONSTRAINT privacy_incident_action_check CHECK (action IN ('close', 'reopen')),
  reason text NOT NULL,
  session_user_name text NOT NULL,
  CONSTRAINT privacy_incident_reason_check CHECK (
    char_length(reason) BETWEEN 1 AND 64
    AND reason OPERATOR(pg_catalog.=) lower(reason)
    AND pg_catalog.translate(reason, 'abcdefghijklmnopqrstuvwxyz0123456789_', ''::text) OPERATOR(pg_catalog.=) ''::text)
);
ALTER TABLE journal.privacy_incident ALTER COLUMN reason SET STATISTICS 0;
ALTER TABLE journal.privacy_incident ALTER COLUMN session_user_name SET STATISTICS 0;
ALTER TABLE journal.privacy_incident ALTER COLUMN action SET STATISTICS 0;
REVOKE ALL ON TABLE journal.privacy_incident FROM PUBLIC;
REVOKE ALL ON SEQUENCE journal.privacy_incident_incident_seq_seq FROM PUBLIC;

CREATE FUNCTION journal.privacy_close(reason text)
RETURNS void
LANGUAGE plpgsql VOLATILE SECURITY DEFINER SET search_path = pg_catalog, journal, pg_temp AS $function$
DECLARE
  v_reason text := privacy_close.reason;
BEGIN
  IF session_user::text OPERATOR(pg_catalog.<>) 'journal_maint'::text THEN
    RAISE EXCEPTION 'privacy_close: only journal_maint' USING ERRCODE = '42501';
  END IF;
  IF v_reason IS NULL OR char_length(v_reason) OPERATOR(pg_catalog.<) 1 OR char_length(v_reason) OPERATOR(pg_catalog.>) 64
      OR v_reason OPERATOR(pg_catalog.<>) lower(v_reason)
      OR pg_catalog.translate(v_reason, 'abcdefghijklmnopqrstuvwxyz0123456789_', ''::text) OPERATOR(pg_catalog.<>) ''::text THEN
    RAISE EXCEPTION 'privacy_close: a closed reason is required' USING ERRCODE = '22023';
  END IF;
  UPDATE journal.journal_meta AS m
     SET privacy_closed_at = pg_catalog.clock_timestamp(), privacy_close_reason = v_reason
   WHERE m.singleton AND m.privacy_closed_at IS NULL;
  INSERT INTO journal.privacy_incident (action, reason, session_user_name)
  VALUES ('close'::text, v_reason, session_user::text);
END
$function$;

CREATE FUNCTION journal.privacy_reopen(reason text)
RETURNS void
LANGUAGE plpgsql VOLATILE SECURITY DEFINER SET search_path = pg_catalog, journal, pg_temp AS $function$
DECLARE
  v_reason text := privacy_reopen.reason;
BEGIN
  IF session_user::text OPERATOR(pg_catalog.<>) 'journal_owner'::text THEN
    RAISE EXCEPTION 'privacy_reopen: only the migration identity' USING ERRCODE = '42501';
  END IF;
  IF v_reason IS NULL OR char_length(v_reason) OPERATOR(pg_catalog.<) 1 OR char_length(v_reason) OPERATOR(pg_catalog.>) 64
      OR v_reason OPERATOR(pg_catalog.<>) lower(v_reason)
      OR pg_catalog.translate(v_reason, 'abcdefghijklmnopqrstuvwxyz0123456789_', ''::text) OPERATOR(pg_catalog.<>) ''::text THEN
    RAISE EXCEPTION 'privacy_reopen: a closed reason is required' USING ERRCODE = '22023';
  END IF;
  UPDATE journal.journal_meta AS m
     SET privacy_closed_at = NULL, privacy_close_reason = NULL
   WHERE m.singleton AND m.privacy_closed_at IS NOT NULL;
  IF NOT FOUND THEN
    RAISE EXCEPTION 'privacy_reopen: admission is open' USING ERRCODE = '22023';
  END IF;
  INSERT INTO journal.privacy_incident (action, reason, session_user_name)
  VALUES ('reopen'::text, v_reason, session_user::text);
END
$function$;

RESET ROLE;
REVOKE ALL ON FUNCTION journal.privacy_close(text), journal.privacy_reopen(text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION journal.privacy_close(text) TO journal_maint;
