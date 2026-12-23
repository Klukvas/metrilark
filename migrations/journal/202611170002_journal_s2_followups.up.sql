-- 2-01 S2 follow-ups (recorded at the S2 merge), applied as replacements of the
-- ready bodies. CREATE OR REPLACE keeps owner, ACL and the dependency identity;
-- SECURITY/search_path are restated exactly as in 202611160002/202611160003.
--  * commit_processing: refuses non-finite and future next_accepted_at /
--    next_processed_until (22023);
--  * bootstrap_dataset: refuses any isolation other than READ COMMITTED (25000).
SET LOCAL ROLE journal_owner;

CREATE OR REPLACE FUNCTION journal.commit_processing(expected_dataset uuid, expected_activation uuid, expected_epoch integer,
  expected_txid xid8, expected_seq bigint, next_txid xid8, next_seq bigint, next_accepted_at timestamptz,
  next_processed_until timestamptz, next_registry_seq bigint, closed_h xid8, cycle_id uuid, exposure jsonb)
RETURNS boolean LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, journal, pg_temp AS $function$
DECLARE
  v_dataset uuid := commit_processing.expected_dataset;
  v_activation uuid := commit_processing.expected_activation;
  v_epoch integer := commit_processing.expected_epoch;
  v_cur_txid xid8 := commit_processing.expected_txid;
  v_cur_seq bigint := commit_processing.expected_seq;
  v_next_txid xid8 := commit_processing.next_txid;
  v_next_seq bigint := commit_processing.next_seq;
  v_next_at timestamptz := commit_processing.next_accepted_at;
  v_until timestamptz := commit_processing.next_processed_until;
  v_registry bigint := commit_processing.next_registry_seq;
  v_closed_h xid8 := commit_processing.closed_h;
  v_cycle uuid := commit_processing.cycle_id;
  v_exposure jsonb := commit_processing.exposure;
  v_uuid constant text := '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$';
  v_xid8 constant text := '^(0|[1-9][0-9]{0,19})$';
  v_time constant text := '^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}(\.[0-9]{1,6})?(Z|[+-][0-9]{2}:[0-9]{2})$';
  v_stamp constant text := 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"';
  v_width constant numeric := 1099511627776;
  v_digest bytea;
  v_meta journal.journal_meta%ROWTYPE;
  v_cursor journal.journal_cursor%ROWTYPE;
  v_high journal.processing_highwater%ROWTYPE;
  v_edge journal.generation_lineage%ROWTYPE;
  v_walk_activation uuid;
  v_walk_generation integer;
  v_first boolean;
  v_mode text;
  v_from_txid xid8;
  v_from_seq bigint;
  v_to_txid xid8;
  v_to_seq bigint;
  v_rows bigint;
  v_min_at timestamptz;
  v_previous_floor timestamptz;
  v_same_position boolean;
  v_state text;
  v_floor timestamptz;
BEGIN
  IF session_user IS DISTINCT FROM 'worker_reader' THEN
    RAISE EXCEPTION 'journal processing: session_user must be worker_reader' USING ERRCODE = '42501';
  END IF;
  IF v_dataset IS NULL OR v_activation IS NULL OR v_epoch IS NULL OR v_registry IS NULL OR v_closed_h IS NULL
    OR v_cycle IS NULL OR v_exposure IS NULL THEN
    RAISE EXCEPTION 'journal processing: required argument is NULL' USING ERRCODE = '22004';
  END IF;
  IF (v_cur_txid IS NULL) <> (v_cur_seq IS NULL) OR (v_next_txid IS NULL) <> (v_next_seq IS NULL) THEN
    RAISE EXCEPTION 'journal processing: partial NULL position' USING ERRCODE = '22023';
  END IF;
  -- S2 follow-up: both timestamps are finite and not ahead of the primary clock.
  -- A real next_accepted_at is the primary received_at of a committed row and
  -- next_processed_until = T_k - 31 s of a past cycle (ADR-0001 §8): neither can
  -- exceed clock_timestamp() of this later call. Statement time, not now():
  -- the producer may read rows committed after its transaction started.
  IF NOT isfinite(v_next_at) OR NOT isfinite(v_until) THEN
    RAISE EXCEPTION 'journal processing: timestamp argument is not finite' USING ERRCODE = '22023';
  END IF;
  IF v_next_at > clock_timestamp() OR v_until > clock_timestamp() THEN
    RAISE EXCEPTION 'journal processing: timestamp argument is ahead of the primary clock' USING ERRCODE = '22023';
  END IF;
  -- A durably published offset lies in R(1..e); signed values outside it are refused.
  IF v_next_seq IS NOT NULL AND (v_next_seq < 1 OR v_next_seq > v_epoch::numeric * v_width) THEN
    RAISE EXCEPTION 'journal processing: next_seq is outside R(1..e)' USING ERRCODE = '22023';
  END IF;
  IF NOT EXISTS (SELECT FROM pg_locks lk WHERE lk.locktype = 'advisory' AND lk.pid = pg_backend_pid() AND lk.granted
      AND lk.mode = 'ExclusiveLock' AND lk.classid = 10601 AND lk.objid = 1 AND lk.objsubid = 2
      AND lk.database = (SELECT d.oid FROM pg_database d WHERE d.datname = current_database())) THEN
    RAISE EXCEPTION 'journal processing: worker leader lock is not held by this session' USING ERRCODE = '55000';
  END IF;
  -- Closed exposure v1 (typed source receipt), at most 4096 bytes.
  IF jsonb_typeof(v_exposure) IS DISTINCT FROM 'object' OR octet_length(v_exposure::text) > 4096 THEN
    RAISE EXCEPTION 'journal processing: exposure must be a JSON object of at most 4096 bytes' USING ERRCODE = '22023';
  END IF;
  IF (SELECT array_agg(k ORDER BY k COLLATE "C") FROM jsonb_object_keys(v_exposure) k) IS DISTINCT FROM
     ARRAY['cycle_id','from_seq','from_txid','min_accepted_at','mode','observed_h','previous_floor_p','reason','row_count',
       'source_activation_id','source_dataset_id','source_epoch','to_seq','to_txid','version'] THEN
    RAISE EXCEPTION 'journal processing: exposure keys differ from closed v1' USING ERRCODE = '22023';
  END IF;
  IF jsonb_typeof(v_exposure->'version') IS DISTINCT FROM 'number' OR v_exposure->>'version' <> '1'
    OR jsonb_typeof(v_exposure->'mode') IS DISTINCT FROM 'string'
    OR v_exposure->>'mode' NOT IN ('advancing','already_covered','empty','unavailable')
    OR jsonb_typeof(v_exposure->'reason') NOT IN ('string','null')
    OR (v_exposure->>'mode' = 'unavailable') <> (jsonb_typeof(v_exposure->'reason') = 'string')
    OR (jsonb_typeof(v_exposure->'reason') = 'string'
      AND v_exposure->>'reason' NOT IN ('gap','time_pruning','resource_limit','unknown_continuity'))
    OR EXISTS (SELECT FROM unnest(ARRAY['source_dataset_id','source_activation_id','cycle_id']) n
       WHERE jsonb_typeof(v_exposure->n) IS DISTINCT FROM 'string' OR (v_exposure->>n) !~ v_uuid)
    OR jsonb_typeof(v_exposure->'source_epoch') IS DISTINCT FROM 'number'
    OR (v_exposure->>'source_epoch') !~ '^[1-9][0-9]{0,6}$' OR (v_exposure->>'source_epoch')::numeric > 8388607
    OR EXISTS (SELECT FROM unnest(ARRAY['from_txid','to_txid']) n
       WHERE jsonb_typeof(v_exposure->n) NOT IN ('string','null')
         OR (jsonb_typeof(v_exposure->n) = 'string' AND ((v_exposure->>n) !~ v_xid8
           OR (v_exposure->>n)::numeric > 18446744073709551615)))
    OR jsonb_typeof(v_exposure->'observed_h') IS DISTINCT FROM 'string' OR (v_exposure->>'observed_h') !~ v_xid8
    OR (v_exposure->>'observed_h')::numeric > 18446744073709551615
    OR EXISTS (SELECT FROM unnest(ARRAY['from_seq','to_seq']) n
       WHERE jsonb_typeof(v_exposure->n) NOT IN ('number','null')
         OR (jsonb_typeof(v_exposure->n) = 'number' AND ((v_exposure->>n) !~ '^-?(0|[1-9][0-9]{0,18})$'
           OR (v_exposure->>n)::numeric NOT BETWEEN -9223372036854775808 AND 9223372036854775807)))
    OR (jsonb_typeof(v_exposure->'from_txid') = 'null') <> (jsonb_typeof(v_exposure->'from_seq') = 'null')
    OR (jsonb_typeof(v_exposure->'to_txid') = 'null') <> (jsonb_typeof(v_exposure->'to_seq') = 'null')
    OR jsonb_typeof(v_exposure->'row_count') IS DISTINCT FROM 'number'
    OR (v_exposure->>'row_count') !~ '^(0|[1-9][0-9]{0,18})$' OR (v_exposure->>'row_count')::numeric > 9223372036854775807
    OR EXISTS (SELECT FROM unnest(ARRAY['min_accepted_at','previous_floor_p']) n
       WHERE jsonb_typeof(v_exposure->n) NOT IN ('string','null')
         OR (jsonb_typeof(v_exposure->n) = 'string' AND (v_exposure->>n) !~ v_time))
    OR ((v_exposure->>'row_count') = '0') <> (jsonb_typeof(v_exposure->'min_accepted_at') = 'null') THEN
    RAISE EXCEPTION 'journal processing: exposure field type or bound differs from closed v1' USING ERRCODE = '22023';
  END IF;
  v_mode := v_exposure->>'mode';
  v_from_txid := (v_exposure->>'from_txid')::xid8;
  v_from_seq := (v_exposure->>'from_seq')::bigint;
  v_to_txid := (v_exposure->>'to_txid')::xid8;
  v_to_seq := (v_exposure->>'to_seq')::bigint;
  v_rows := (v_exposure->>'row_count')::bigint;
  v_min_at := (v_exposure->>'min_accepted_at')::timestamptz;
  v_previous_floor := (v_exposure->>'previous_floor_p')::timestamptz;
  -- Retry digest covers every input in a fixed UTC text form, independent of
  -- the session DateStyle/TimeZone/IntervalStyle.
  v_digest := sha256(convert_to(jsonb_build_array(v_dataset, v_activation, v_epoch, v_cur_txid::text, v_cur_seq,
    v_next_txid::text, v_next_seq, to_char(v_next_at AT TIME ZONE 'UTC', v_stamp),
    to_char(v_until AT TIME ZONE 'UTC', v_stamp), v_registry, v_closed_h::text, v_cycle,
    v_exposure || jsonb_build_object('min_accepted_at', to_char(v_min_at AT TIME ZONE 'UTC', v_stamp),
      'previous_floor_p', to_char(v_previous_floor AT TIME ZONE 'UTC', v_stamp)))::text, 'UTF8'));

  SELECT * INTO v_meta FROM journal.journal_meta jm FOR SHARE;
  IF NOT FOUND THEN
    RAISE EXCEPTION 'journal processing: dataset is not bootstrapped' USING ERRCODE = '55000';
  END IF;
  SELECT * INTO v_cursor FROM journal.journal_cursor jc FOR UPDATE;
  IF NOT FOUND THEN
    RAISE EXCEPTION 'journal processing: cursor is missing' USING ERRCODE = '55000';
  END IF;
  SELECT * INTO v_high FROM journal.processing_highwater ph FOR UPDATE;
  IF NOT FOUND THEN
    RAISE EXCEPTION 'journal processing: highwater is missing' USING ERRCODE = '55000';
  END IF;
  -- Exact cycle retry: same inputs and the cursor still equals the result.
  IF v_cursor.last_cycle_id = v_cycle THEN
    IF v_cursor.input_sha256 = v_digest AND v_cursor.dataset_id = v_dataset AND v_cursor.activation_id = v_activation
      AND v_cursor.epoch = v_epoch AND v_cursor.txid IS NOT DISTINCT FROM v_next_txid
      AND v_cursor.seq IS NOT DISTINCT FROM v_next_seq AND v_cursor.processed_until IS NOT DISTINCT FROM v_until
      AND v_cursor.registry_seq = v_registry AND (v_next_at IS NULL OR v_cursor.accepted_at = v_next_at) THEN
      RETURN false;
    END IF;
    RAISE EXCEPTION 'journal processing: cycle retry conflicts with the committed result' USING ERRCODE = '55000';
  END IF;
  IF v_meta.phase <> 'active' THEN
    RAISE EXCEPTION 'journal processing: pending generation admits no processing' USING ERRCODE = '55000';
  END IF;
  -- Provenance before any comparison: unbound/foreign/sibling origin is
  -- CLOSED even when epoch/txid/seq numbers are identical.
  IF v_meta.dataset_id <> v_dataset OR v_meta.activation_id <> v_activation OR v_meta.generation <> v_epoch
    OR v_cursor.dataset_id <> v_dataset OR v_cursor.activation_id <> v_activation OR v_cursor.epoch <> v_epoch THEN
    RAISE EXCEPTION 'journal processing: cursor origin is not the active activation' USING ERRCODE = '55000';
  END IF;
  IF v_cursor.txid IS DISTINCT FROM v_cur_txid OR v_cursor.seq IS DISTINCT FROM v_cur_seq THEN
    RAISE EXCEPTION 'journal processing: expected cursor CAS failed' USING ERRCODE = '55000';
  END IF;
  IF v_high.dataset_id <> v_meta.dataset_id
    OR v_high.exposure_dataset_id IS DISTINCT FROM v_high.dataset_id
    OR v_high.exposure_activation_id IS DISTINCT FROM v_high.origin_activation_id
    OR v_high.exposure_epoch IS DISTINCT FROM v_high.epoch
    OR v_high.exposure_txid IS DISTINCT FROM v_high.txid OR v_high.exposure_seq IS DISTINCT FROM v_high.seq THEN
    RAISE EXCEPTION 'journal processing: highwater exposure cut is missing or corrupt' USING ERRCODE = '55000';
  END IF;
  IF v_high.origin_activation_id = v_meta.activation_id THEN
    IF v_high.epoch <> v_meta.generation OR v_high.ancestry_receipt_id IS NOT NULL THEN
      RAISE EXCEPTION 'journal processing: highwater ancestry is unknown' USING ERRCODE = '55000';
    END IF;
  ELSE
    v_walk_activation := v_meta.activation_id;
    v_walk_generation := v_meta.generation;
    v_first := true;
    LOOP
      SELECT * INTO v_edge FROM journal.generation_lineage gl WHERE gl.child_activation_id = v_walk_activation;
      IF NOT FOUND OR v_edge.dataset_id <> v_meta.dataset_id OR v_edge.child_generation <> v_walk_generation
        OR (v_first AND v_edge.receipt_id IS DISTINCT FROM v_high.ancestry_receipt_id) THEN
        RAISE EXCEPTION 'journal processing: highwater ancestry is unknown' USING ERRCODE = '55000';
      END IF;
      v_first := false;
      v_walk_activation := v_edge.parent_activation_id;
      v_walk_generation := v_edge.parent_generation;
      EXIT WHEN v_walk_activation = v_high.origin_activation_id;
      IF v_walk_generation <= v_high.epoch THEN
        RAISE EXCEPTION 'journal processing: highwater ancestry is unknown' USING ERRCODE = '55000';
      END IF;
    END LOOP;
    IF v_walk_generation <> v_high.epoch THEN
      RAISE EXCEPTION 'journal processing: highwater ancestry is unknown' USING ERRCODE = '55000';
    END IF;
  END IF;
  -- A cycle that reads rows publishes a watermark that never trails the
  -- PREVIOUS qualified floor (the floor itself is sticky across restores).
  IF v_mode IN ('advancing', 'already_covered')
    AND (v_until IS NULL OR v_until < v_high.qualified_floor_p) THEN
    RAISE EXCEPTION 'journal processing: processed_until must be set and not below the previous qualified floor' USING ERRCODE = '22023';
  END IF;
  IF v_closed_h > pg_snapshot_xmin(pg_current_snapshot()) THEN
    RAISE EXCEPTION 'journal processing: closed_h exceeds the current horizon' USING ERRCODE = '22023';
  END IF;
  IF v_next_txid IS NOT NULL AND v_next_txid >= v_closed_h THEN
    RAISE EXCEPTION 'journal processing: next_txid must be below closed_h' USING ERRCODE = '22023';
  END IF;
  IF (v_next_txid IS NULL AND v_cursor.txid IS NOT NULL)
    OR (v_next_txid IS NOT NULL AND v_cursor.txid IS NOT NULL AND (v_next_txid, v_next_seq) < (v_cursor.txid, v_cursor.seq))
    OR v_registry < v_cursor.registry_seq
    OR (v_cursor.processed_until IS NOT NULL AND (v_until IS NULL OR v_until < v_cursor.processed_until)) THEN
    RAISE EXCEPTION 'journal processing: next cursor regresses' USING ERRCODE = '22023';
  END IF;
  IF (v_exposure->>'source_dataset_id')::uuid <> v_dataset OR (v_exposure->>'source_activation_id')::uuid <> v_activation
    OR (v_exposure->>'source_epoch')::integer <> v_epoch OR (v_exposure->>'cycle_id')::uuid <> v_cycle
    OR (v_exposure->>'observed_h')::xid8 <> v_closed_h THEN
    RAISE EXCEPTION 'journal processing: exposure source does not match the protected call' USING ERRCODE = '22023';
  END IF;
  IF v_previous_floor IS DISTINCT FROM v_high.qualified_floor_p THEN
    RAISE EXCEPTION 'journal processing: exposure previous floor differs from the committed floor' USING ERRCODE = '22023';
  END IF;
  IF v_from_txid IS DISTINCT FROM v_high.exposure_txid OR v_from_seq IS DISTINCT FROM v_high.exposure_seq THEN
    RAISE EXCEPTION 'journal processing: exposure interval must start at the covered cut' USING ERRCODE = '22023';
  END IF;
  v_same_position := v_next_txid IS NOT DISTINCT FROM v_cursor.txid AND v_next_seq IS NOT DISTINCT FROM v_cursor.seq;
  IF v_mode = 'advancing' THEN
    IF v_next_txid IS NULL OR v_to_txid IS DISTINCT FROM v_next_txid OR v_to_seq IS DISTINCT FROM v_next_seq
      OR (v_from_txid IS NOT NULL AND (v_to_txid, v_to_seq) <= (v_from_txid, v_from_seq))
      OR v_rows < 1 OR v_next_at IS NULL OR v_min_at > v_next_at THEN
      RAISE EXCEPTION 'journal processing: advancing exposure is inconsistent' USING ERRCODE = '22023';
    END IF;
  ELSIF v_mode = 'already_covered' THEN
    IF v_next_txid IS NULL OR v_from_txid IS NULL OR v_to_txid IS DISTINCT FROM v_next_txid
      OR v_to_seq IS DISTINCT FROM v_next_seq OR (v_next_txid, v_next_seq) > (v_from_txid, v_from_seq)
      OR v_rows <> 0 OR v_next_at IS NULL THEN
      RAISE EXCEPTION 'journal processing: already-covered exposure is inconsistent' USING ERRCODE = '22023';
    END IF;
  ELSE
    -- empty and unavailable keep the exact position and its timestamp marker.
    IF NOT v_same_position OR v_to_txid IS DISTINCT FROM v_from_txid OR v_to_seq IS DISTINCT FROM v_from_seq
      OR v_rows <> 0 OR v_next_at IS DISTINCT FROM v_cursor.accepted_at THEN
      RAISE EXCEPTION 'journal processing: empty/unavailable exposure must keep the cursor and cut' USING ERRCODE = '22023';
    END IF;
    IF v_mode = 'unavailable' THEN
      IF v_until IS DISTINCT FROM v_cursor.processed_until OR v_registry <> v_cursor.registry_seq THEN
        RAISE EXCEPTION 'journal processing: unavailable exposure must not advance the cursor' USING ERRCODE = '22023';
      END IF;
      -- Sticky negative: no H, floor, counter or restart effect (returns false).
      UPDATE journal.processing_highwater ph
        SET exposure_state = CASE WHEN ph.exposure_state = 'known_clear' THEN 'unknown' ELSE ph.exposure_state END
        WHERE ph.singleton;
      UPDATE journal.journal_cursor jc SET last_cycle_id = v_cycle, input_sha256 = v_digest WHERE jc.singleton;
      RETURN false;
    END IF;
  END IF;
  -- Compare the actual advancing minimum with the PREVIOUS floor before the
  -- new P is published in the same transaction.
  v_state := v_high.exposure_state;
  v_floor := v_high.qualified_floor_p;
  IF v_mode = 'advancing' AND v_high.qualified_floor_p IS NOT NULL AND v_min_at < v_high.qualified_floor_p THEN
    v_state := 'poisoned';
  END IF;
  IF v_mode IN ('advancing', 'empty') THEN
    v_floor := GREATEST(v_high.qualified_floor_p, v_until);
  END IF;
  IF v_mode = 'advancing' THEN
    UPDATE journal.processing_highwater ph
      SET origin_activation_id = v_activation, epoch = v_epoch, txid = v_next_txid, seq = v_next_seq,
          closed_h = v_closed_h, cycle_id = v_cycle, ancestry_receipt_id = NULL, exposure_state = v_state,
          exposure_dataset_id = v_dataset, exposure_activation_id = v_activation, exposure_epoch = v_epoch,
          exposure_txid = v_next_txid, exposure_seq = v_next_seq, qualified_floor_p = v_floor
      WHERE ph.singleton;
  ELSIF v_floor IS DISTINCT FROM v_high.qualified_floor_p THEN
    UPDATE journal.processing_highwater ph SET qualified_floor_p = v_floor WHERE ph.singleton;
  END IF;
  IF v_mode IN ('advancing', 'already_covered') THEN
    UPDATE journal.journal_cursor jc
      SET txid = v_next_txid, seq = v_next_seq, accepted_at = v_next_at, timestamp_state = 'known',
          certificate_kind = 'processed', closed_h = v_closed_h, prefix_receipt_id = NULL,
          processed_until = v_until, registry_seq = v_registry, last_cycle_id = v_cycle, input_sha256 = v_digest
      WHERE jc.singleton;
  ELSE
    UPDATE journal.journal_cursor jc
      SET processed_until = v_until, registry_seq = v_registry, last_cycle_id = v_cycle, input_sha256 = v_digest
      WHERE jc.singleton;
  END IF;
  RETURN true;
END
$function$;

RESET ROLE;
-- bootstrap_dataset grants EXECUTE to nobody, owner included: replaced by the
-- migration identity; CREATE OR REPLACE keeps owner journal_owner and the empty ACL.
CREATE OR REPLACE FUNCTION journal.bootstrap_dataset()
RETURNS TABLE (dataset_id uuid, activation_id uuid, incarnation uuid, receipt_id uuid, receipt_sha256 bytea, receipt_body jsonb)
LANGUAGE plpgsql SECURITY INVOKER SET search_path = pg_catalog, pg_temp AS $function$
DECLARE
  v_roles constant text[] := ARRAY['journal_owner','journal_maint','ingest_writer','worker_reader','ledger_journal',
    'budget_sampler','journal_guard','monitor','replicator','failover','journal_operator'];
  v_width constant numeric := 1099511627776;
  v_relation record;
  v_flag boolean;
  v_relations jsonb := '[]'::jsonb;
  v_sequences jsonb := '[]'::jsonb;
  v_dataset uuid := pg_catalog.gen_random_uuid();
  v_activation uuid := pg_catalog.gen_random_uuid();
  v_incarnation uuid := pg_catalog.gen_random_uuid();
  v_receipt uuid := pg_catalog.gen_random_uuid();
  v_body jsonb;
  v_digest bytea;
BEGIN
  -- S2 follow-up: the emptiness proof reads after ACCESS EXCLUSIVE locks; a
  -- REPEATABLE READ/SERIALIZABLE snapshot would predate them.
  IF pg_catalog.current_setting('transaction_isolation') <> 'read committed' THEN
    RAISE EXCEPTION 'bootstrap_dataset: requires READ COMMITTED' USING ERRCODE = '25000';
  END IF;
  IF session_user::text = ANY (v_roles) OR current_user::text = ANY (v_roles) THEN
    RAISE EXCEPTION 'bootstrap_dataset: journal roles may not bootstrap a dataset' USING ERRCODE = '42501';
  END IF;
  IF pg_catalog.pg_is_in_recovery() THEN
    RAISE EXCEPTION 'bootstrap_dataset: server is in recovery' USING ERRCODE = '55000';
  END IF;
  IF NOT pg_catalog.has_function_privilege('pg_catalog.pg_control_system()', 'EXECUTE')
    OR NOT pg_catalog.has_function_privilege('pg_catalog.pg_control_checkpoint()', 'EXECUTE') THEN
    RAISE EXCEPTION 'bootstrap_dataset: pg_control_system/pg_control_checkpoint are not available to the caller' USING ERRCODE = '42501';
  END IF;
  IF pg_catalog.to_regclass('public._sqlx_migrations') IS NULL
    OR EXISTS (SELECT FROM public._sqlx_migrations m WHERE NOT m.success) THEN
    RAISE EXCEPTION 'bootstrap_dataset: journal migration ledger is missing or dirty' USING ERRCODE = '55000';
  END IF;
  PERFORM pg_catalog.pg_advisory_xact_lock(10601, 2);
  -- Every table of the schema (parents and any leaves), in oid order. The
  -- identity sequence is reachable only through journal.event (locked) or
  -- by its owner journal_maint.
  FOR v_relation IN SELECT c.relname FROM pg_catalog.pg_class c
      WHERE c.relnamespace = 'journal'::pg_catalog.regnamespace AND c.relkind IN ('r', 'p') ORDER BY c.oid LOOP
    EXECUTE pg_catalog.format('LOCK TABLE %I.%I IN ACCESS EXCLUSIVE MODE', 'journal', v_relation.relname);
  END LOOP;
  IF EXISTS (SELECT FROM journal.journal_meta) THEN
    RAISE EXCEPTION 'bootstrap_dataset: already_initialized' USING ERRCODE = '55000';
  END IF;
  FOR v_relation IN SELECT c.relname FROM pg_catalog.pg_class c
      WHERE c.relnamespace = 'journal'::pg_catalog.regnamespace AND c.relkind IN ('r', 'p') ORDER BY c.oid LOOP
    EXECUTE pg_catalog.format('SELECT EXISTS (SELECT FROM %I.%I)', 'journal', v_relation.relname) INTO v_flag;
    IF v_flag THEN
      RAISE EXCEPTION 'bootstrap_dataset: not_empty' USING ERRCODE = '55000';
    END IF;
    v_relations := v_relations || pg_catalog.to_jsonb(v_relation.relname::text);
  END LOOP;
  IF EXISTS (SELECT FROM pg_catalog.pg_inherits i JOIN pg_catalog.pg_class c ON c.oid = i.inhparent
      WHERE c.relnamespace = 'journal'::pg_catalog.regnamespace) THEN
    RAISE EXCEPTION 'bootstrap_dataset: not_empty' USING ERRCODE = '55000';
  END IF;
  FOR v_relation IN SELECT c.relname, s.seqmin, s.seqmax, s.seqstart, s.seqincrement, s.seqcache, s.seqcycle
      FROM pg_catalog.pg_class c JOIN pg_catalog.pg_sequence s ON s.seqrelid = c.oid
      WHERE c.relnamespace = 'journal'::pg_catalog.regnamespace ORDER BY c.oid LOOP
    EXECUTE pg_catalog.format('SELECT is_called FROM %I.%I', 'journal', v_relation.relname) INTO v_flag;
    IF v_flag OR v_relation.seqmin <> 1 OR v_relation.seqmax <> v_width OR v_relation.seqstart <> 1
      OR v_relation.seqincrement <> 1 OR v_relation.seqcache <> 1 OR v_relation.seqcycle THEN
      RAISE EXCEPTION 'bootstrap_dataset: not_empty' USING ERRCODE = '55000';
    END IF;
    v_sequences := v_sequences || pg_catalog.to_jsonb(v_relation.relname::text);
  END LOOP;
  IF v_sequences = '[]'::jsonb THEN
    RAISE EXCEPTION 'bootstrap_dataset: identity sequence is missing' USING ERRCODE = '55000';
  END IF;
  SELECT pg_catalog.jsonb_build_object('version', 1, 'kind', 'bootstrap', 'receipt_id', v_receipt,
      'dataset_id', v_dataset, 'activation_id', v_activation, 'epoch', 1, 'active_slot', 'slot_a', 'incarnation', v_incarnation,
      'system_identifier', (CASE WHEN cs.system_identifier < 0 THEN cs.system_identifier::numeric + 18446744073709551616
        ELSE cs.system_identifier::numeric END)::text,
      'timeline_id', ck.timeline_id,
      'migrations', (SELECT pg_catalog.jsonb_agg(pg_catalog.jsonb_build_array(m.version, pg_catalog.encode(m.checksum, 'hex')) ORDER BY m.version)
        FROM public._sqlx_migrations m),
      'relations', v_relations, 'sequences', v_sequences,
      'observed_at', pg_catalog.to_char(pg_catalog.clock_timestamp() AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"'))
    INTO v_body
    FROM pg_catalog.pg_control_system() cs CROSS JOIN pg_catalog.pg_control_checkpoint() ck;
  v_digest := pg_catalog.sha256(pg_catalog.convert_to(v_body::text, 'UTF8'));
  -- The receipt survives the caller: same transaction, LOGGED, recoverable after COMMIT.
  INSERT INTO journal.dataset_bootstrap_receipt (dataset_id, receipt_id, receipt_sha256, receipt_body)
    VALUES (v_dataset, v_receipt, v_digest, v_body);
  IF NOT EXISTS (SELECT FROM journal.dataset_bootstrap_receipt r WHERE r.dataset_id = v_dataset
      AND r.receipt_sha256 = pg_catalog.sha256(pg_catalog.convert_to(r.receipt_body::text, 'UTF8'))) THEN
    RAISE EXCEPTION 'bootstrap_dataset: stored receipt digest differs from its body' USING ERRCODE = '55000';
  END IF;
  INSERT INTO journal.journal_meta (dataset_id, generation, epoch, activation_id, phase, active_slot, incarnation)
    VALUES (v_dataset, 1, 1, v_activation, 'active', 'slot_a', v_incarnation);
  INSERT INTO journal.journal_cursor (dataset_id, activation_id, epoch, certificate_kind, timestamp_state)
    VALUES (v_dataset, v_activation, 1, 'bootstrap', 'bottom');
  INSERT INTO journal.processing_highwater (dataset_id, origin_activation_id, epoch, cycle_id, exposure_state,
      exposure_dataset_id, exposure_activation_id, exposure_epoch, qualified_floor_p, exposure_continuity_id, exposure_continuity_sha256)
    VALUES (v_dataset, v_activation, 1, v_receipt, 'known_clear', v_dataset, v_activation, 1, NULL, v_receipt, v_digest);
  RETURN QUERY SELECT v_dataset, v_activation, v_incarnation, v_receipt, v_digest, v_body;
END
$function$;
