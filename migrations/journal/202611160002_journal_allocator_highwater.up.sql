-- 2-01 S2: ready allocator, processing highwater and hourly evidence bodies.
-- Every external EXECUTE stays closed: allocator helpers until 4-07,
-- commit_processing until 3-02, quota_usage_hourly until 3-03/4-07. The only
-- explicit grant is the internal installer EXECUTE for journal_owner.
-- SQL checks closed shapes and CAS only; it never proves infrastructure
-- fencing, reads files or authenticates externally supplied evidence.
SET LOCAL ROLE journal_owner;

CREATE FUNCTION journal.register_candidate(expected_epoch integer, expected_activation uuid, expected_assignment uuid,
  target_slot text, target_incarnation uuid, assignment_id uuid)
RETURNS void LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, journal, pg_temp AS $function$
DECLARE
  v_epoch integer := register_candidate.expected_epoch;
  v_activation uuid := register_candidate.expected_activation;
  v_old_assignment uuid := register_candidate.expected_assignment;
  v_slot text := register_candidate.target_slot;
  v_incarnation uuid := register_candidate.target_incarnation;
  v_assignment uuid := register_candidate.assignment_id;
  v_meta journal.journal_meta%ROWTYPE;
BEGIN
  IF session_user IS DISTINCT FROM 'failover' THEN
    RAISE EXCEPTION 'journal allocator: session_user must be failover' USING ERRCODE = '42501';
  END IF;
  IF v_epoch IS NULL OR v_activation IS NULL OR v_slot IS NULL OR v_incarnation IS NULL OR v_assignment IS NULL THEN
    RAISE EXCEPTION 'journal register: required argument is NULL' USING ERRCODE = '22004';
  END IF;
  IF v_slot NOT IN ('slot_a', 'slot_b') THEN
    RAISE EXCEPTION 'journal register: target is not a registered slot' USING ERRCODE = '22023';
  END IF;
  SELECT * INTO v_meta FROM journal.journal_meta jm FOR UPDATE;
  IF NOT FOUND THEN
    RAISE EXCEPTION 'journal register: dataset is not bootstrapped' USING ERRCODE = '55000';
  END IF;
  IF v_meta.phase <> 'active' OR v_meta.generation <> v_epoch OR v_meta.activation_id <> v_activation THEN
    RAISE EXCEPTION 'journal register: active epoch/activation CAS failed' USING ERRCODE = '55000';
  END IF;
  -- Exact retry under the row lock returns without any write.
  IF v_meta.assignment_id = v_assignment THEN
    IF v_meta.designated_target = v_slot AND v_meta.target_incarnation = v_incarnation THEN
      RETURN;
    END IF;
    RAISE EXCEPTION 'journal register: assignment retry conflict' USING ERRCODE = '55000';
  END IF;
  IF v_slot = v_meta.active_slot OR v_incarnation = v_meta.incarnation THEN
    RAISE EXCEPTION 'journal register: target must differ from the active slot' USING ERRCODE = '55000';
  END IF;
  IF v_old_assignment IS NULL THEN
    IF v_meta.assignment_id IS NOT NULL THEN
      RAISE EXCEPTION 'journal register: blind assignment replacement denied' USING ERRCODE = '55000';
    END IF;
  ELSIF v_meta.assignment_id IS DISTINCT FROM v_old_assignment THEN
    RAISE EXCEPTION 'journal register: expected assignment CAS failed' USING ERRCODE = '55000';
  END IF;
  IF EXISTS (SELECT FROM journal.generation_lineage gl WHERE gl.assignment_id = v_assignment) THEN
    RAISE EXCEPTION 'journal register: assignment already consumed' USING ERRCODE = '55000';
  END IF;
  UPDATE journal.journal_meta jm
    SET designated_target = v_slot, target_incarnation = v_incarnation, assignment_id = v_assignment
    WHERE jm.singleton;
END
$function$;

CREATE FUNCTION journal.reserve_generation(expected_epoch integer, expected_activation uuid, assignment_id uuid,
  operation_id uuid, evidence jsonb)
RETURNS integer LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, journal, pg_temp AS $function$
DECLARE
  v_epoch integer := reserve_generation.expected_epoch;
  v_activation uuid := reserve_generation.expected_activation;
  v_assignment uuid := reserve_generation.assignment_id;
  v_operation uuid := reserve_generation.operation_id;
  v_evidence jsonb := reserve_generation.evidence;
  v_uuid constant text := '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$';
  v_xid8 constant text := '^(0|[1-9][0-9]{0,19})$';
  v_meta journal.journal_meta%ROWTYPE;
  v_high journal.processing_highwater%ROWTYPE;
  v_prior journal.generation_lineage%ROWTYPE;
  v_edge journal.generation_lineage%ROWTYPE;
  v_walk_activation uuid;
  v_walk_generation integer;
  v_first boolean;
  v_child uuid;
  v_surviving_txid xid8;
  v_surviving_seq bigint;
  v_closed_h xid8;
BEGIN
  IF session_user IS DISTINCT FROM 'failover' THEN
    RAISE EXCEPTION 'journal allocator: session_user must be failover' USING ERRCODE = '42501';
  END IF;
  IF v_epoch IS NULL OR v_activation IS NULL OR v_assignment IS NULL OR v_operation IS NULL OR v_evidence IS NULL THEN
    RAISE EXCEPTION 'journal reserve: required argument is NULL' USING ERRCODE = '22004';
  END IF;
  -- Closed evidence v1: exact keys, canonical text forms and checked bounds.
  IF jsonb_typeof(v_evidence) IS DISTINCT FROM 'object' OR octet_length(v_evidence::text) > 4096 THEN
    RAISE EXCEPTION 'journal reserve: evidence must be a JSON object of at most 4096 bytes' USING ERRCODE = '22023';
  END IF;
  IF (SELECT array_agg(k ORDER BY k COLLATE "C") FROM jsonb_object_keys(v_evidence) k) IS DISTINCT FROM
     ARRAY['assignment_id','certificate_kind','child_timeline','closed_h','coverage_bytes','coverage_id','coverage_kind',
       'coverage_rows','coverage_sha256','dataset_id','fork_lsn','operation_id','parent_activation_id','parent_timeline',
       'receipt_id','receipt_sha256','surviving_bottom','surviving_seq','surviving_txid','system_identifier',
       'target_incarnation','target_slot','version'] THEN
    RAISE EXCEPTION 'journal reserve: evidence keys differ from closed v1' USING ERRCODE = '22023';
  END IF;
  IF jsonb_typeof(v_evidence->'version') IS DISTINCT FROM 'number' OR v_evidence->>'version' <> '1'
    OR EXISTS (SELECT FROM unnest(ARRAY['dataset_id','parent_activation_id','assignment_id','operation_id',
         'target_incarnation','receipt_id','coverage_id']) n
       WHERE jsonb_typeof(v_evidence->n) IS DISTINCT FROM 'string' OR (v_evidence->>n) !~ v_uuid)
    OR EXISTS (SELECT FROM unnest(ARRAY['receipt_sha256','coverage_sha256']) n
       WHERE jsonb_typeof(v_evidence->n) IS DISTINCT FROM 'string' OR (v_evidence->>n) !~ '^[0-9a-f]{64}$')
    OR jsonb_typeof(v_evidence->'target_slot') IS DISTINCT FROM 'string' OR v_evidence->>'target_slot' NOT IN ('slot_a','slot_b')
    OR jsonb_typeof(v_evidence->'system_identifier') IS DISTINCT FROM 'string'
    OR (v_evidence->>'system_identifier') !~ '^[1-9][0-9]{0,19}$'
    OR (v_evidence->>'system_identifier')::numeric > 18446744073709551615
    OR EXISTS (SELECT FROM unnest(ARRAY['parent_timeline','child_timeline']) n
       WHERE jsonb_typeof(v_evidence->n) IS DISTINCT FROM 'number' OR (v_evidence->>n) !~ '^[1-9][0-9]{0,9}$'
         OR (v_evidence->>n)::numeric > 4294967295)
    OR jsonb_typeof(v_evidence->'fork_lsn') IS DISTINCT FROM 'string'
    OR (v_evidence->>'fork_lsn') !~ '^[0-9A-F]{1,8}/[0-9A-F]{1,8}$'
    OR jsonb_typeof(v_evidence->'surviving_bottom') IS DISTINCT FROM 'boolean'
    OR EXISTS (SELECT FROM unnest(ARRAY['surviving_txid','closed_h']) n
       WHERE jsonb_typeof(v_evidence->n) NOT IN ('string','null')
         OR (jsonb_typeof(v_evidence->n) = 'string' AND ((v_evidence->>n) !~ v_xid8
           OR (v_evidence->>n)::numeric > 18446744073709551615)))
    OR jsonb_typeof(v_evidence->'surviving_seq') NOT IN ('number','null')
    OR (jsonb_typeof(v_evidence->'surviving_seq') = 'number' AND ((v_evidence->>'surviving_seq') !~ '^-?(0|[1-9][0-9]{0,18})$'
       OR (v_evidence->>'surviving_seq')::numeric NOT BETWEEN -9223372036854775808 AND 9223372036854775807))
    OR jsonb_typeof(v_evidence->'coverage_kind') IS DISTINCT FROM 'string'
    OR v_evidence->>'coverage_kind' <> 'monotone_highwater_suffix'
    OR jsonb_typeof(v_evidence->'certificate_kind') IS DISTINCT FROM 'string'
    OR v_evidence->>'certificate_kind' NOT IN ('monotone_processed','bootstrap')
    OR jsonb_typeof(v_evidence->'coverage_bytes') IS DISTINCT FROM 'number'
    OR (v_evidence->>'coverage_bytes') !~ '^(0|[1-9][0-9]{0,8})$' OR (v_evidence->>'coverage_bytes')::numeric > 268435456
    OR jsonb_typeof(v_evidence->'coverage_rows') IS DISTINCT FROM 'number'
    OR (v_evidence->>'coverage_rows') !~ '^(0|[1-9][0-9]{0,18})$'
    OR (v_evidence->>'coverage_rows')::numeric > 9223372036854775807 THEN
    RAISE EXCEPTION 'journal reserve: evidence field type or bound differs from closed v1' USING ERRCODE = '22023';
  END IF;
  IF ((v_evidence->>'fork_lsn')::pg_lsn)::text <> v_evidence->>'fork_lsn'
    OR (v_evidence->'surviving_bottom' = 'true'::jsonb) <> (jsonb_typeof(v_evidence->'surviving_txid') = 'null')
    OR (jsonb_typeof(v_evidence->'surviving_txid') = 'null') <> (jsonb_typeof(v_evidence->'surviving_seq') = 'null')
    OR (v_evidence->>'certificate_kind' = 'bootstrap') <> (jsonb_typeof(v_evidence->'closed_h') = 'null')
    OR (v_evidence->>'child_timeline')::bigint <= (v_evidence->>'parent_timeline')::bigint THEN
    RAISE EXCEPTION 'journal reserve: evidence pairing differs from closed v1' USING ERRCODE = '22023';
  END IF;
  v_surviving_txid := (v_evidence->>'surviving_txid')::xid8;
  v_surviving_seq := (v_evidence->>'surviving_seq')::bigint;
  v_closed_h := (v_evidence->>'closed_h')::xid8;

  SELECT * INTO v_meta FROM journal.journal_meta jm FOR UPDATE;
  IF NOT FOUND THEN
    RAISE EXCEPTION 'journal reserve: dataset is not bootstrapped' USING ERRCODE = '55000';
  END IF;
  -- Exact operation retry returns the stored generation without DDL.
  SELECT * INTO v_prior FROM journal.generation_lineage gl WHERE gl.operation_id = v_operation;
  IF FOUND THEN
    IF v_prior.parent_generation = v_epoch AND v_prior.parent_activation_id = v_activation
      AND v_prior.assignment_id = v_assignment AND v_meta.activation_id = v_prior.child_activation_id
      AND v_meta.operation_id = v_operation
      AND jsonb_build_object('version', 1, 'dataset_id', v_prior.dataset_id, 'parent_activation_id', v_prior.parent_activation_id,
        'assignment_id', v_prior.assignment_id, 'operation_id', v_prior.operation_id, 'target_slot', v_prior.target_slot,
        'target_incarnation', v_prior.target_incarnation, 'receipt_id', v_prior.receipt_id,
        'receipt_sha256', encode(v_prior.receipt_sha256, 'hex'), 'system_identifier', v_prior.system_identifier::text,
        'parent_timeline', v_prior.parent_timeline, 'child_timeline', v_prior.child_timeline, 'fork_lsn', v_prior.fork_lsn::text,
        'surviving_bottom', v_prior.surviving_bottom, 'surviving_txid', v_prior.surviving_txid::text,
        'surviving_seq', v_prior.surviving_seq, 'coverage_id', v_prior.coverage_id,
        'coverage_sha256', encode(v_prior.coverage_sha256, 'hex'), 'coverage_kind', v_prior.coverage_kind,
        'closed_h', v_prior.closed_h::text, 'certificate_kind', v_prior.certificate_kind,
        'coverage_bytes', v_prior.coverage_bytes, 'coverage_rows', v_prior.coverage_rows) = v_evidence THEN
      RETURN v_prior.child_generation;
    END IF;
    RAISE EXCEPTION 'journal reserve: operation retry differs from the stored reservation' USING ERRCODE = '55000';
  END IF;
  IF v_meta.phase <> 'active' OR v_meta.generation <> v_epoch OR v_meta.activation_id <> v_activation THEN
    RAISE EXCEPTION 'journal reserve: active parent epoch/activation CAS failed' USING ERRCODE = '55000';
  END IF;
  IF v_meta.assignment_id IS DISTINCT FROM v_assignment THEN
    RAISE EXCEPTION 'journal reserve: assignment is not the eligible registered assignment' USING ERRCODE = '55000';
  END IF;
  IF v_epoch >= 8388607 THEN
    RAISE EXCEPTION 'journal reserve: generation range exhausted' USING ERRCODE = '55000';
  END IF;
  IF (v_evidence->>'dataset_id')::uuid <> v_meta.dataset_id
    OR (v_evidence->>'parent_activation_id')::uuid <> v_meta.activation_id
    OR (v_evidence->>'assignment_id')::uuid <> v_assignment
    OR (v_evidence->>'operation_id')::uuid <> v_operation
    OR v_evidence->>'target_slot' IS DISTINCT FROM v_meta.designated_target
    OR (v_evidence->>'target_incarnation')::uuid IS DISTINCT FROM v_meta.target_incarnation THEN
    RAISE EXCEPTION 'journal reserve: evidence does not bind the expected parent/assignment/operation' USING ERRCODE = '55000';
  END IF;
  IF EXISTS (SELECT FROM journal.generation_lineage gl
      WHERE gl.receipt_id IN ((v_evidence->>'receipt_id')::uuid, (v_evidence->>'coverage_id')::uuid)
         OR gl.coverage_id IN ((v_evidence->>'receipt_id')::uuid, (v_evidence->>'coverage_id')::uuid)) THEN
    RAISE EXCEPTION 'journal reserve: receipt or coverage id is bound to another operation' USING ERRCODE = '55000';
  END IF;
  -- C = H: the fork certificate must be the authoritative highwater of a
  -- current or verified-ancestor origin of this dataset.
  SELECT * INTO v_high FROM journal.processing_highwater ph FOR UPDATE;
  IF NOT FOUND OR v_high.dataset_id <> v_meta.dataset_id THEN
    RAISE EXCEPTION 'journal reserve: highwater missing or foreign' USING ERRCODE = '55000';
  END IF;
  IF v_high.origin_activation_id = v_meta.activation_id THEN
    IF v_high.epoch <> v_meta.generation OR v_high.ancestry_receipt_id IS NOT NULL THEN
      RAISE EXCEPTION 'journal reserve: highwater origin is inconsistent' USING ERRCODE = '55000';
    END IF;
  ELSE
    v_walk_activation := v_meta.activation_id;
    v_walk_generation := v_meta.generation;
    v_first := true;
    LOOP
      SELECT * INTO v_edge FROM journal.generation_lineage gl WHERE gl.child_activation_id = v_walk_activation;
      IF NOT FOUND OR v_edge.dataset_id <> v_meta.dataset_id OR v_edge.child_generation <> v_walk_generation
        OR (v_first AND v_edge.receipt_id IS DISTINCT FROM v_high.ancestry_receipt_id) THEN
        RAISE EXCEPTION 'journal reserve: highwater ancestry is unknown' USING ERRCODE = '55000';
      END IF;
      v_first := false;
      v_walk_activation := v_edge.parent_activation_id;
      v_walk_generation := v_edge.parent_generation;
      EXIT WHEN v_walk_activation = v_high.origin_activation_id;
      IF v_walk_generation <= v_high.epoch THEN
        RAISE EXCEPTION 'journal reserve: highwater ancestry is unknown' USING ERRCODE = '55000';
      END IF;
    END LOOP;
    IF v_walk_generation <> v_high.epoch THEN
      RAISE EXCEPTION 'journal reserve: highwater ancestry is unknown' USING ERRCODE = '55000';
    END IF;
  END IF;
  IF v_surviving_txid IS DISTINCT FROM v_high.txid OR v_surviving_seq IS DISTINCT FROM v_high.seq
    OR v_closed_h IS DISTINCT FROM v_high.closed_h
    OR (v_evidence->>'certificate_kind' = 'bootstrap') <> (v_high.closed_h IS NULL) THEN
    RAISE EXCEPTION 'journal reserve: evidence certificate differs from the highwater' USING ERRCODE = '55000';
  END IF;
  -- Other sessions' cached sequence values are bounded by R(e); still the
  -- trusted CLI must have closed every SQL writer before the fork.
  IF EXISTS (SELECT FROM pg_stat_activity sa
      WHERE sa.datid = (SELECT d.oid FROM pg_database d WHERE d.datname = current_database())
        AND sa.pid <> pg_backend_pid()
        AND sa.usename IN ('ingest_writer','worker_reader','ledger_journal','budget_sampler','journal_guard','journal_maint')) THEN
    RAISE EXCEPTION 'journal reserve: SQL writers are not closed' USING ERRCODE = '55000';
  END IF;
  v_child := gen_random_uuid();
  INSERT INTO journal.generation_lineage (dataset_id, parent_activation_id, child_activation_id, assignment_id, operation_id,
    target_slot, target_incarnation, coverage_kind, certificate_kind, closed_h, parent_generation, child_generation,
    system_identifier, parent_timeline, child_timeline, fork_lsn, surviving_bottom, surviving_txid, surviving_seq,
    receipt_id, coverage_id, coverage_bytes, coverage_rows, receipt_sha256, coverage_sha256)
  VALUES (v_meta.dataset_id, v_meta.activation_id, v_child, v_assignment, v_operation,
    v_meta.designated_target, v_meta.target_incarnation, v_evidence->>'coverage_kind', v_evidence->>'certificate_kind',
    v_closed_h, v_epoch, v_epoch + 1, (v_evidence->>'system_identifier')::numeric(20,0),
    (v_evidence->>'parent_timeline')::bigint, (v_evidence->>'child_timeline')::bigint, (v_evidence->>'fork_lsn')::pg_lsn,
    (v_evidence->>'surviving_bottom')::boolean, v_surviving_txid, v_surviving_seq,
    (v_evidence->>'receipt_id')::uuid, (v_evidence->>'coverage_id')::uuid, (v_evidence->>'coverage_bytes')::bigint,
    (v_evidence->>'coverage_rows')::bigint, decode(v_evidence->>'receipt_sha256', 'hex'), decode(v_evidence->>'coverage_sha256', 'hex'));
  UPDATE journal.journal_meta jm
    SET generation = v_epoch + 1, epoch = v_epoch + 1, activation_id = v_child, phase = 'pending',
        active_slot = v_meta.designated_target, incarnation = v_meta.target_incarnation,
        designated_target = NULL, target_incarnation = NULL, assignment_id = NULL, operation_id = v_operation
    WHERE jm.singleton;
  -- H keeps its processed origin/tuple; it is bound to the new branch by the
  -- first lineage edge receipt (never lowered or replaced by restore floors).
  UPDATE journal.processing_highwater ph SET ancestry_receipt_id = (v_evidence->>'receipt_id')::uuid WHERE ph.singleton;
  PERFORM journal.install_generation_bounds(v_epoch + 1);
  RETURN v_epoch + 1;
END
$function$;

CREATE FUNCTION journal.publish_generation(epoch integer, operation_id uuid)
RETURNS void LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, journal, pg_temp AS $function$
DECLARE
  v_epoch integer := publish_generation.epoch;
  v_operation uuid := publish_generation.operation_id;
  v_width constant numeric := 1099511627776;
  v_meta journal.journal_meta%ROWTYPE;
BEGIN
  IF session_user IS DISTINCT FROM 'failover' THEN
    RAISE EXCEPTION 'journal allocator: session_user must be failover' USING ERRCODE = '42501';
  END IF;
  IF v_epoch IS NULL OR v_operation IS NULL THEN
    RAISE EXCEPTION 'journal publish: required argument is NULL' USING ERRCODE = '22004';
  END IF;
  SELECT * INTO v_meta FROM journal.journal_meta jm FOR UPDATE;
  IF NOT FOUND OR v_meta.generation <> v_epoch OR v_meta.operation_id IS DISTINCT FROM v_operation THEN
    RAISE EXCEPTION 'journal publish: pending epoch/operation CAS failed' USING ERRCODE = '55000';
  END IF;
  IF NOT EXISTS (SELECT FROM journal.generation_lineage gl WHERE gl.child_activation_id = v_meta.activation_id
      AND gl.child_generation = v_epoch AND gl.operation_id = v_operation) THEN
    RAISE EXCEPTION 'journal publish: reservation lineage is missing' USING ERRCODE = '55000';
  END IF;
  -- Readback only: publish never alters or restarts the sequence.
  IF NOT EXISTS (SELECT FROM pg_sequence s WHERE s.seqrelid = 'journal.event_seq'::regclass
      AND s.seqmin = ((v_epoch::numeric - 1) * v_width + 1) AND s.seqmax = (v_epoch::numeric * v_width)
      AND s.seqstart = s.seqmin AND s.seqincrement = 1 AND s.seqcache = 1 AND NOT s.seqcycle) THEN
    RAISE EXCEPTION 'journal publish: installed sequence bounds differ from R(e)' USING ERRCODE = '55000';
  END IF;
  IF v_meta.phase = 'active' THEN
    RETURN;
  END IF;
  UPDATE journal.journal_meta jm SET phase = 'active' WHERE jm.singleton;
END
$function$;

CREATE FUNCTION journal.commit_processing(expected_dataset uuid, expected_activation uuid, expected_epoch integer,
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

-- One SQL statement: meta, sampler_cursor, budget_snapshot and quota_usage
-- are read in the same snapshot. The current (incomplete) or a future hour is
-- never Covered. Retention uses absolute hours (no session TimeZone/DST day
-- arithmetic): from_hour >= now - 62d + 1h, one hour inside the sampler's
-- guaranteed 62-day retention. An invalid interval raises SQLSTATE 22P02 whose text carries
-- the stable prefix 'quota_usage_hourly: invalid hour interval' (SQL bodies
-- cannot RAISE; plpgsql cannot reuse organization_id as input and output).
CREATE FUNCTION journal.quota_usage_hourly(from_hour timestamptz, to_hour timestamptz, organization_id uuid DEFAULT NULL)
RETURNS TABLE (evidence_kind text, unavailable_reason text, organization_scope_kind text, organization_scope_id uuid,
  source_dataset_id uuid, source_activation_id uuid, source_epoch integer, cut_txid xid8, cut_seq bigint,
  source_snapshot_id text, scope_from timestamptz, scope_to timestamptz, organization_id uuid, project_id uuid,
  env_kind text, source_class text, hour_utc timestamptz, billable bigint, diagnostic bigint)
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, journal, pg_temp AS $function$
WITH request AS (
  SELECT $1 AS scope_from, $2 AS scope_to, $3 AS scope_id,
    CASE WHEN $3 IS NULL THEN 'All' ELSE 'One' END AS scope_kind,
    CASE WHEN $1 IS NULL OR $2 IS NULL OR $1 >= $2 OR $2 - $1 > interval '1488 hours'
        OR date_trunc('hour', $1, 'UTC') <> $1 OR date_trunc('hour', $2, 'UTC') <> $2
      THEN CAST('quota_usage_hourly: invalid hour interval' || COALESCE(left($1::text, 0), '') AS integer)
      ELSE 0 END AS valid
), verdict AS (
  SELECT r.scope_from, r.scope_to, r.scope_id, r.scope_kind, sc.dataset_id, sc.activation_id, sc.epoch,
    sc.txid, sc.seq, pg_current_snapshot()::text AS snapshot_id,
    CASE
      WHEN r.valid <> 0 OR jm.dataset_id IS NULL THEN 'insufficient_evidence'
      WHEN jm.generation <> 1 OR jm.operation_id IS NOT NULL OR bs.seeded_rows <> 0 THEN 'folded_only'
      WHEN jm.phase <> 'active' OR sc.dataset_id IS NULL OR sc.dataset_id <> jm.dataset_id
        OR sc.activation_id <> jm.activation_id OR sc.epoch <> jm.epoch OR bs.global_rows <> 1
        OR (sc.seq IS NOT NULL AND (sc.seq < 1 OR sc.seq > sc.epoch::numeric * 1099511627776))
        OR r.scope_from < now() - interval '1487 hours' OR r.scope_to > date_trunc('hour', now(), 'UTC') THEN 'insufficient_evidence'
    END AS reason
  FROM request r
  LEFT JOIN journal.journal_meta jm ON true
  LEFT JOIN journal.sampler_cursor sc ON true
  CROSS JOIN (SELECT count(*) FILTER (WHERE b.scope = 'global') AS global_rows,
      count(*) FILTER (WHERE b.seeded_epoch IS NOT NULL OR b.seed_op_id IS NOT NULL OR b.seed_phase IS NOT NULL
        OR b.seed_target_dataset_id IS NOT NULL OR b.seed_target_activation_id IS NOT NULL OR b.seed_target_epoch IS NOT NULL
        OR b.seed_old_source_sha256 IS NOT NULL OR b.seed_input_sha256 IS NOT NULL OR b.seed_cut_dataset_id IS NOT NULL
        OR b.seed_cut_activation_id IS NOT NULL OR b.seed_cut_epoch IS NOT NULL OR b.seed_cut_txid IS NOT NULL
        OR b.seed_cut_seq IS NOT NULL OR b.ledger_final_receipt_id IS NOT NULL) AS seeded_rows
    FROM journal.budget_snapshot b) bs
), grouped AS (
  SELECT q.organization_id, q.project_id, q.env_kind, q.source_class, q.hour_utc,
    COALESCE(sum(q.count) FILTER (WHERE q.bill_class = 1), 0)::bigint AS billable,
    COALESCE(sum(q.count) FILTER (WHERE q.bill_class = 3), 0)::bigint AS diagnostic
  FROM journal.quota_usage q CROSS JOIN verdict v
  WHERE v.reason IS NULL AND q.bill_class IN (1, 3) AND q.hour_utc >= v.scope_from AND q.hour_utc < v.scope_to
    AND (v.scope_id IS NULL OR q.organization_id = v.scope_id)
  GROUP BY q.organization_id, q.project_id, q.env_kind, q.source_class, q.hour_utc
)
SELECT t.evidence_kind, t.unavailable_reason, t.organization_scope_kind, t.organization_scope_id, t.source_dataset_id,
  t.source_activation_id, t.source_epoch, t.cut_txid, t.cut_seq, t.source_snapshot_id, t.scope_from, t.scope_to,
  t.organization_id, t.project_id, t.env_kind, t.source_class, t.hour_utc, t.billable, t.diagnostic
FROM (
  SELECT 0 AS rank, 'header'::text AS evidence_kind, NULL::text AS unavailable_reason, v.scope_kind AS organization_scope_kind,
    v.scope_id AS organization_scope_id, v.dataset_id AS source_dataset_id, v.activation_id AS source_activation_id,
    v.epoch AS source_epoch, v.txid AS cut_txid, v.seq AS cut_seq, v.snapshot_id AS source_snapshot_id,
    v.scope_from, v.scope_to, NULL::uuid AS organization_id, NULL::uuid AS project_id, NULL::text AS env_kind,
    NULL::text AS source_class, NULL::timestamptz AS hour_utc, NULL::bigint AS billable, NULL::bigint AS diagnostic
  FROM verdict v WHERE v.reason IS NULL
  UNION ALL
  SELECT 1, 'row', NULL, v.scope_kind, v.scope_id, v.dataset_id, v.activation_id, v.epoch, v.txid, v.seq, v.snapshot_id,
    v.scope_from, v.scope_to, g.organization_id, g.project_id,
    CASE g.env_kind WHEN 1 THEN 'production' WHEN 2 THEN 'staging' END,
    CASE g.source_class WHEN 1 THEN 'public_browser' WHEN 2 THEN 'trusted_server' END,
    g.hour_utc, g.billable, g.diagnostic
  FROM grouped g CROSS JOIN verdict v
  UNION ALL
  SELECT 0, 'unavailable', v.reason, v.scope_kind, v.scope_id, NULL, NULL, NULL, NULL, NULL, NULL,
    v.scope_from, v.scope_to, NULL, NULL, NULL, NULL, NULL, NULL, NULL
  FROM verdict v WHERE v.reason IS NOT NULL
) t
ORDER BY t.rank, t.hour_utc, t.organization_id, t.project_id, t.env_kind, t.source_class
$function$;

RESET ROLE;
-- The installer is owned by the actual identity owner journal_maint; no
-- ownership transfer or membership is introduced.
GRANT CREATE ON SCHEMA journal TO journal_maint;
SET LOCAL ROLE journal_maint;
CREATE FUNCTION journal.install_generation_bounds(epoch integer)
RETURNS void LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, journal, pg_temp AS $function$
DECLARE
  v_epoch integer := install_generation_bounds.epoch;
  v_width constant numeric := 1099511627776;
  v_low numeric;
  v_high numeric;
  v_meta record;
BEGIN
  IF v_epoch IS NULL OR v_epoch < 2 OR v_epoch > 8388607 THEN
    RAISE EXCEPTION 'journal installer: generation is outside R(e)' USING ERRCODE = '22023';
  END IF;
  -- Checked wide arithmetic before any bigint conversion.
  v_low := (v_epoch::numeric - 1) * v_width + 1;
  v_high := v_epoch::numeric * v_width;
  IF v_high > 9223372036854775807 THEN
    RAISE EXCEPTION 'journal installer: range overflows bigint' USING ERRCODE = '22003';
  END IF;
  SELECT jm.phase, jm.generation, jm.operation_id, jm.activation_id INTO v_meta FROM journal.journal_meta jm;
  IF NOT FOUND OR v_meta.phase <> 'pending' OR v_meta.generation <> v_epoch OR v_meta.operation_id IS NULL
    OR NOT EXISTS (SELECT FROM journal.generation_lineage gl WHERE gl.child_activation_id = v_meta.activation_id
      AND gl.child_generation = v_epoch AND gl.operation_id = v_meta.operation_id) THEN
    RAISE EXCEPTION 'journal installer: no matching pending reservation' USING ERRCODE = '55000';
  END IF;
  IF pg_get_serial_sequence('journal.event', 'seq') IS DISTINCT FROM 'journal.event_seq' THEN
    RAISE EXCEPTION 'journal installer: fixed identity sequence is missing' USING ERRCODE = '55000';
  END IF;
  -- Only the never-used range directly above the parent range R(e-1).
  IF NOT EXISTS (SELECT FROM pg_sequence s WHERE s.seqrelid = 'journal.event_seq'::regclass
      AND s.seqmin = (v_epoch::numeric - 2) * v_width + 1 AND s.seqmax = (v_epoch::numeric - 1) * v_width) THEN
    RAISE EXCEPTION 'journal installer: current bounds are not the parent range' USING ERRCODE = '55000';
  END IF;
  EXECUTE format('ALTER SEQUENCE journal.event_seq MINVALUE %s MAXVALUE %s START WITH %s RESTART WITH %s',
    v_low, v_high, v_low, v_low);
  IF NOT EXISTS (SELECT FROM pg_sequence s WHERE s.seqrelid = 'journal.event_seq'::regclass
      AND s.seqmin = v_low AND s.seqmax = v_high AND s.seqstart = v_low AND s.seqincrement = 1
      AND s.seqcache = 1 AND NOT s.seqcycle) THEN
    RAISE EXCEPTION 'journal installer: sequence readback differs from R(e)' USING ERRCODE = '55000';
  END IF;
END
$function$;
RESET ROLE;
REVOKE CREATE ON SCHEMA journal FROM journal_maint;
REVOKE ALL ON FUNCTION journal.register_candidate(integer, uuid, uuid, text, uuid, uuid),
  journal.reserve_generation(integer, uuid, uuid, uuid, jsonb), journal.publish_generation(integer, uuid),
  journal.commit_processing(uuid, uuid, integer, xid8, bigint, xid8, bigint, timestamptz, timestamptz, bigint, xid8, uuid, jsonb),
  journal.quota_usage_hourly(timestamptz, timestamptz, uuid), journal.install_generation_bounds(integer) FROM PUBLIC;
-- Explicit internal grant; the installer owner keeps only implicit rights.
SET LOCAL ROLE journal_maint;
GRANT EXECUTE ON FUNCTION journal.install_generation_bounds(integer) TO journal_owner;
RESET ROLE;
