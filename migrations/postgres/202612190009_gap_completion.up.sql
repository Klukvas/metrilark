-- R-29. Preserve the existing signature, owner and grants.
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

CREATE OR REPLACE FUNCTION public.ledger_restore_gap(
  organization_id uuid,
  project_id uuid,
  env_kind text,
  source_class text,
  hour_utc timestamptz,
  units bigint,
  proof jsonb
) RETURNS uuid
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp
AS $function$
DECLARE
  v_cursor public.ledger_cursor%ROWTYPE;
  v_cert public.ledger_ordinary_seal%ROWTYPE;
  v_op public.ledger_restore_gap_operation%ROWTYPE;
  v_env uuid;
  v_tariff integer;
  v_window timestamptz;
  v_adj uuid;
  v_digest bytea;
  v_op_id uuid;
  v_cert_id uuid;
  v_held_dataset uuid;
  v_held_activation uuid;
  v_held_epoch integer;
  v_held_txid bigint;
  v_held_seq bigint;
  v_actuals_receipt uuid;
  v_actuals_sha bytea;
  v_source_receipt uuid;
  v_source_sha bytea;
  v_exposure_id uuid;
  v_exposure_sha bytea;
  v_scope text;
  v_scope_org uuid;
  v_from timestamptz;
  v_to timestamptz;
  v_expected numeric;
  v_source numeric;
  v_overlap numeric;
  v_h0 timestamptz;
  v_live numeric;
  v_correction numeric;
  v_proof_bytes integer;
  v_other uuid;
  v_pause boolean;
  v_last jsonb;
BEGIN
  IF session_user <> 'cp_restore' THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;

  IF ledger_restore_gap.organization_id IS NULL
     OR ledger_restore_gap.project_id IS NULL
     OR ledger_restore_gap.env_kind IS NULL
     OR ledger_restore_gap.source_class IS NULL
     OR ledger_restore_gap.hour_utc IS NULL
     OR ledger_restore_gap.units IS NULL
     OR ledger_restore_gap.proof IS NULL THEN
    RAISE EXCEPTION USING ERRCODE = '22P02', MESSAGE = 'ledger_restore_gap: required argument is null';
  END IF;

  IF jsonb_typeof(ledger_restore_gap.proof) <> 'object' THEN
    RAISE EXCEPTION USING ERRCODE = '22P02', MESSAGE = 'ledger_restore_gap: proof required';
  END IF;

  v_proof_bytes := octet_length(convert_to(ledger_restore_gap.proof::text, 'UTF8'));
  IF v_proof_bytes > 4096 THEN
    RAISE EXCEPTION USING ERRCODE = '22023', MESSAGE = 'ledger_restore_gap: proof exceeds 4096 bytes';
  END IF;

  IF ledger_restore_gap.env_kind NOT IN ('production', 'staging')
     OR ledger_restore_gap.source_class NOT IN ('public_browser', 'trusted_server') THEN
    RAISE EXCEPTION USING ERRCODE = '22P02', MESSAGE = 'ledger_restore_gap: invalid dimension';
  END IF;

  IF NOT (isfinite(ledger_restore_gap.hour_utc)
          AND ledger_restore_gap.hour_utc = date_trunc('hour', ledger_restore_gap.hour_utc AT TIME ZONE 'UTC') AT TIME ZONE 'UTC') THEN
    RAISE EXCEPTION USING ERRCODE = '22P02', MESSAGE = 'ledger_restore_gap: hour_utc must be UTC hour';
  END IF;

  IF ledger_restore_gap.units IS NULL OR ledger_restore_gap.units <= 0 THEN
    RAISE EXCEPTION USING ERRCODE = '22023', MESSAGE = 'ledger_restore_gap: units must be positive';
  END IF;

  BEGIN
    v_op_id := (ledger_restore_gap.proof->>'operation_id')::uuid;
    v_cert_id := (ledger_restore_gap.proof->>'ordinary_certificate_id')::uuid;
    v_held_dataset := (ledger_restore_gap.proof->>'held_dataset_id')::uuid;
    v_held_activation := (ledger_restore_gap.proof->>'held_activation_id')::uuid;
    v_held_epoch := (ledger_restore_gap.proof->>'held_epoch')::integer;
    v_held_txid := NULLIF(ledger_restore_gap.proof->>'held_txid', '')::bigint;
    v_held_seq := NULLIF(ledger_restore_gap.proof->>'held_seq', '')::bigint;
    v_actuals_receipt := (ledger_restore_gap.proof->>'actuals_receipt_id')::uuid;
    v_actuals_sha := decode(ledger_restore_gap.proof->>'actuals_sha256', 'hex');
    v_source_receipt := (ledger_restore_gap.proof->>'source_receipt_id')::uuid;
    v_source_sha := decode(ledger_restore_gap.proof->>'source_sha256', 'hex');
    v_exposure_id := (ledger_restore_gap.proof->>'exposure_source_id')::uuid;
    v_exposure_sha := decode(ledger_restore_gap.proof->>'exposure_sha256', 'hex');
    v_scope := lower(ledger_restore_gap.proof->>'organization_scope');
    v_scope_org := NULLIF(ledger_restore_gap.proof->>'organization_id', '')::uuid;
    v_from := (ledger_restore_gap.proof->>'from_hour')::timestamptz;
    v_to := (ledger_restore_gap.proof->>'to_hour')::timestamptz;
    v_expected := (ledger_restore_gap.proof->>'expected_cp_units')::numeric;
    v_source := (ledger_restore_gap.proof->>'source_units')::numeric;
    v_overlap := (ledger_restore_gap.proof->>'retained_overlap_units')::numeric;
    v_h0 := NULLIF(ledger_restore_gap.proof->>'h0_hour', '')::timestamptz;
  EXCEPTION WHEN OTHERS THEN
    RAISE EXCEPTION USING ERRCODE = '22P02', MESSAGE = 'ledger_restore_gap: malformed proof';
  END;

  IF v_op_id IS NULL OR v_cert_id IS NULL
     OR v_held_dataset IS NULL OR v_held_activation IS NULL OR v_held_epoch IS NULL
     OR v_actuals_receipt IS NULL OR v_actuals_sha IS NULL
     OR v_source_receipt IS NULL OR v_source_sha IS NULL
     OR v_exposure_id IS NULL OR v_exposure_sha IS NULL
     OR v_scope IS NULL OR v_from IS NULL OR v_to IS NULL
     OR v_expected IS NULL OR v_source IS NULL OR v_overlap IS NULL THEN
    RAISE EXCEPTION USING ERRCODE = '22P02', MESSAGE = 'ledger_restore_gap: proof required';
  END IF;

  IF octet_length(v_actuals_sha) <> 32 OR octet_length(v_source_sha) <> 32 OR octet_length(v_exposure_sha) <> 32 THEN
    RAISE EXCEPTION USING ERRCODE = '22P02', MESSAGE = 'ledger_restore_gap: digest must be 32 bytes';
  END IF;

  IF (v_held_txid IS NULL) <> (v_held_seq IS NULL) THEN
    RAISE EXCEPTION USING ERRCODE = '22P02', MESSAGE = 'ledger_restore_gap: held txid/seq must be paired';
  END IF;

  IF v_held_epoch < 1 OR v_held_epoch > 8388607 THEN
    RAISE EXCEPTION USING ERRCODE = '22P02', MESSAGE = 'ledger_restore_gap: held epoch out of range';
  END IF;

  IF v_scope NOT IN ('all', 'one') THEN
    RAISE EXCEPTION USING ERRCODE = '22P02', MESSAGE = 'ledger_restore_gap: invalid organization_scope';
  END IF;
  IF v_scope = 'one' AND (v_scope_org IS NULL OR v_scope_org IS DISTINCT FROM ledger_restore_gap.organization_id) THEN
    RAISE EXCEPTION USING ERRCODE = '22023', MESSAGE = 'ledger_restore_gap: organization outside proof scope';
  END IF;

  IF v_source < 0 OR v_overlap < 0 THEN
    RAISE EXCEPTION USING ERRCODE = '22023', MESSAGE = 'ledger_restore_gap: source/overlap must be nonnegative';
  END IF;

  IF scale(v_expected) <> 0 OR scale(v_source) <> 0 OR scale(v_overlap) <> 0 THEN
    RAISE EXCEPTION USING ERRCODE = '22P02', MESSAGE = 'ledger_restore_gap: counts must be integers';
  END IF;

  IF ledger_restore_gap.hour_utc < v_from OR ledger_restore_gap.hour_utc >= v_to THEN
    RAISE EXCEPTION USING ERRCODE = '22023', MESSAGE = 'ledger_restore_gap: hour outside proof interval';
  END IF;

  IF ledger_restore_gap.hour_utc > now() THEN
    RAISE EXCEPTION USING ERRCODE = '22023', MESSAGE = 'ledger_restore_gap: hour after now';
  END IF;

  IF v_h0 IS NOT NULL AND ledger_restore_gap.hour_utc IS DISTINCT FROM v_h0 AND v_overlap <> 0 THEN
    RAISE EXCEPTION USING ERRCODE = '22023', MESSAGE = 'ledger_restore_gap: overlap only allowed at h0';
  END IF;

  v_digest := sha256(convert_to(jsonb_build_array(
    v_op_id,
    ledger_restore_gap.organization_id,
    ledger_restore_gap.project_id,
    ledger_restore_gap.env_kind,
    ledger_restore_gap.source_class,
    ledger_restore_gap.hour_utc,
    ledger_restore_gap.units,
    v_cert_id,
    v_held_dataset,
    v_held_activation,
    v_held_epoch,
    v_held_txid,
    v_held_seq,
    v_actuals_receipt,
    encode(v_actuals_sha, 'hex'),
    v_source_receipt,
    encode(v_source_sha, 'hex'),
    v_exposure_id,
    encode(v_exposure_sha, 'hex'),
    v_scope,
    v_scope_org,
    v_from,
    v_to,
    v_expected,
    v_source,
    v_overlap,
    v_h0
  )::text, 'UTF8'));

  -- Drain in-flight calls before the final audit. Lock the pause first,
  -- in the same order as the archive helper. Read a fresh snapshot after
  -- a wait, including when a previous invocation lost its reply.
  IF current_setting('transaction_isolation') <> 'read committed' THEN
    RAISE EXCEPTION USING ERRCODE = '55000', MESSAGE = 'gap repair requires current recovery state';
  END IF;
  PERFORM job FROM public.maintenance_pause WHERE job='all' FOR KEY SHARE;
  v_pause := FOUND;

  -- Singleton lock; exact retry returns before live-count check.
  SELECT * INTO v_cursor FROM public.ledger_cursor WHERE true FOR UPDATE;
  IF NOT FOUND THEN
    RAISE EXCEPTION USING ERRCODE = 'P0002', MESSAGE = 'ledger_restore_gap: ledger_cursor missing';
  END IF;

  SELECT * INTO v_op
  FROM public.ledger_restore_gap_operation op
  WHERE op.operation_id = v_op_id
    AND op.organization_id = ledger_restore_gap.organization_id
    AND op.project_id = ledger_restore_gap.project_id
    AND op.env_kind = ledger_restore_gap.env_kind
    AND op.source_class = ledger_restore_gap.source_class
    AND op.hour_utc = ledger_restore_gap.hour_utc;
  IF FOUND THEN
    IF v_op.input_sha256 IS NOT DISTINCT FROM v_digest
       AND v_op.units IS NOT DISTINCT FROM ledger_restore_gap.units
       AND v_op.ordinary_certificate_id IS NOT DISTINCT FROM v_cert_id THEN
      RETURN v_op.adjustment_id;
    END IF;
    RAISE EXCEPTION USING ERRCODE = '23514', MESSAGE = 'ledger_restore_gap: conflicting operation request';
  END IF;

  -- Existing exact retries have returned. Once a restore is recorded,
  -- only the captured operation may create a new correction. After
  -- publication even a waiting caller must observe the closed batch.
  SELECT e.details INTO v_last FROM public.operator_event e
    WHERE e.action='restore.run' AND e.details->>'step' IN ('1','9')
    ORDER BY e.id DESC LIMIT 1;
  IF FOUND AND (
       NOT v_pause
       OR v_last#>>'{result,stage,kind}' IS DISTINCT FROM 'captured'
       OR v_last#>>'{result,operation_id}' IS DISTINCT FROM v_op_id::text
       OR v_last#>>'{result,stage,receipt,receipt_id}' IS DISTINCT FROM v_actuals_receipt::text
       OR v_last#>'{result,stage,receipt,envelope,sha256}' IS DISTINCT FROM
          (SELECT jsonb_agg(get_byte(v_actuals_sha, n) ORDER BY n) FROM generate_series(0,31) n)
     ) THEN
    RAISE EXCEPTION USING ERRCODE = '55000', MESSAGE = 'gap repair outside captured operation';
  END IF;

  SELECT a.id INTO v_other
  FROM public.usage_adjustment a
  JOIN public.environment e ON e.id = a.environment_id
  WHERE a.organization_id = ledger_restore_gap.organization_id
    AND e.project_id = ledger_restore_gap.project_id
    AND a.env_kind = ledger_restore_gap.env_kind
    AND a.source_class = ledger_restore_gap.source_class
    AND a.hour_utc = ledger_restore_gap.hour_utc
    AND a.kind = 'correction'
    AND a.reason = 'restore_gap'
  LIMIT 1;
  IF v_other IS NOT NULL THEN
    RAISE EXCEPTION USING ERRCODE = '23505', MESSAGE = 'ledger_restore_gap: dimension/hour already corrected';
  END IF;

  IF v_cursor.ordinary_certificate_id IS NULL THEN
    RAISE EXCEPTION USING ERRCODE = '22023', MESSAGE = 'ledger_restore_gap: ordinary certificate missing';
  END IF;
  IF v_cursor.ordinary_certificate_id IS DISTINCT FROM v_cert_id THEN
    RAISE EXCEPTION USING ERRCODE = '22023', MESSAGE = 'ledger_restore_gap: ordinary certificate mismatch';
  END IF;

  SELECT * INTO v_cert FROM public.ledger_ordinary_seal WHERE certificate_id = v_cert_id;
  IF NOT FOUND THEN
    RAISE EXCEPTION USING ERRCODE = 'P0002', MESSAGE = 'ledger_restore_gap: ordinary certificate missing';
  END IF;
  IF EXISTS (
    SELECT 1 FROM public.ledger_ordinary_seal_violation v WHERE v.certificate_id = v_cert_id
  ) THEN
    RAISE EXCEPTION USING ERRCODE = '22023', MESSAGE = 'ledger_restore_gap: ordinary certificate violated';
  END IF;

  -- The certificate origin must chain to the current cursor: it is the held
  -- source (equal to the cursor, or the expected side of the current rebase
  -- operation checked below) and lies at or before the held position.
  IF v_cert.dataset_id IS DISTINCT FROM v_cursor.dataset_id
     OR v_cert.dataset_id IS DISTINCT FROM v_held_dataset
     OR v_cert.activation_id IS DISTINCT FROM v_held_activation
     OR v_cert.epoch IS DISTINCT FROM v_held_epoch
     OR v_held_txid IS NULL
     OR (v_held_txid, v_held_seq) < (v_cert.cursor_txid, v_cert.cursor_seq) THEN
    RAISE EXCEPTION USING ERRCODE = '22023', MESSAGE = 'ledger_restore_gap: certificate origin does not chain to cursor';
  END IF;

  -- Reads the stored ordinary_until bound (not hour(C) / archive sealed_until).
  IF ledger_restore_gap.hour_utc < v_cert.ordinary_until THEN
    RAISE EXCEPTION USING ERRCODE = '22023', MESSAGE = 'ledger_restore_gap: hour before ordinary_until';
  END IF;

  IF v_cursor.dataset_id IS DISTINCT FROM v_held_dataset
     OR v_cursor.activation_id IS DISTINCT FROM v_held_activation
     OR v_cursor.epoch IS DISTINCT FROM v_held_epoch
     OR v_cursor.txid IS DISTINCT FROM v_held_txid
     OR v_cursor.seq IS DISTINCT FROM v_held_seq THEN
    -- Held proof cursor must match current cursor or be the rebase source of current.
    IF v_cursor.ordinary_rebase_operation_id IS NULL
       OR NOT EXISTS (
         SELECT 1 FROM public.ledger_rebase_operation r
         WHERE r.operation_id = v_cursor.ordinary_rebase_operation_id
           AND r.expected_dataset IS NOT DISTINCT FROM v_held_dataset
           AND r.expected_activation IS NOT DISTINCT FROM v_held_activation
           AND r.expected_epoch IS NOT DISTINCT FROM v_held_epoch
           AND r.expected_txid IS NOT DISTINCT FROM v_held_txid
           AND r.expected_seq IS NOT DISTINCT FROM v_held_seq
           AND r.target_dataset IS NOT DISTINCT FROM v_cursor.dataset_id
           AND r.target_activation IS NOT DISTINCT FROM v_cursor.activation_id
           AND r.target_epoch IS NOT DISTINCT FROM v_cursor.epoch
           AND r.target_txid IS NOT DISTINCT FROM v_cursor.txid
           AND r.target_seq IS NOT DISTINCT FROM v_cursor.seq
       ) THEN
      RAISE EXCEPTION USING ERRCODE = '22023', MESSAGE = 'ledger_restore_gap: held cursor does not correspond to current';
    END IF;
  END IF;

  SELECT e.id INTO v_env
  FROM public.environment e
  JOIN public.project p ON p.id = e.project_id AND p.organization_id = ledger_restore_gap.organization_id
  WHERE e.project_id = ledger_restore_gap.project_id
    AND e.kind = ledger_restore_gap.env_kind;
  IF v_env IS NULL THEN
    RAISE EXCEPTION USING ERRCODE = 'P0002', MESSAGE = 'ledger_restore_gap: environment missing';
  END IF;

  SELECT pv.version INTO v_tariff
  FROM public.plan_version pv
  WHERE pv.organization_id = ledger_restore_gap.organization_id
    AND pv.effective_from <= ledger_restore_gap.hour_utc
  ORDER BY pv.effective_from DESC, pv.version DESC
  LIMIT 1;
  IF v_tariff IS NULL THEN
    RAISE EXCEPTION USING ERRCODE = 'P0002', MESSAGE = 'ledger_restore_gap: tariff version missing';
  END IF;

  v_window := date_trunc('month', ledger_restore_gap.hour_utc AT TIME ZONE 'UTC') AT TIME ZONE 'UTC';

  -- Live CP net: sealed + open + late/correction, no credits; signed INT64 path via numeric.
  SELECT COALESCE(SUM(x.units), 0) INTO v_live FROM (
    SELECT ul.units::numeric AS units
    FROM public.usage_ledger ul
    WHERE ul.organization_id = ledger_restore_gap.organization_id
      AND ul.environment_id = v_env
      AND ul.env_kind = ledger_restore_gap.env_kind
      AND ul.source_class = ledger_restore_gap.source_class
      AND ul.bill_class = 'billable'
      AND ul.hour_utc = ledger_restore_gap.hour_utc
    UNION ALL
    SELECT uo.units::numeric
    FROM public.usage_open uo
    WHERE uo.organization_id = ledger_restore_gap.organization_id
      AND uo.environment_id = v_env
      AND uo.env_kind = ledger_restore_gap.env_kind
      AND uo.source_class = ledger_restore_gap.source_class
      AND uo.bill_class = 'billable'
      AND uo.hour_utc = ledger_restore_gap.hour_utc
    UNION ALL
    SELECT ua.units::numeric
    FROM public.usage_adjustment ua
    WHERE ua.organization_id = ledger_restore_gap.organization_id
      AND ua.environment_id = v_env
      AND ua.env_kind = ledger_restore_gap.env_kind
      AND ua.source_class = ledger_restore_gap.source_class
      AND ua.bill_class = 'billable'
      AND ua.hour_utc = ledger_restore_gap.hour_utc
      AND ua.kind IN ('late', 'correction')
  ) x;

  IF v_live IS DISTINCT FROM v_expected THEN
    RAISE EXCEPTION USING ERRCODE = '22023', MESSAGE = 'ledger_restore_gap: live CP net disagrees with expected_cp_units';
  END IF;

  v_correction := greatest(0::numeric, v_source - v_expected - v_overlap);
  IF v_correction <> ledger_restore_gap.units::numeric THEN
    RAISE EXCEPTION USING ERRCODE = '22023', MESSAGE = 'ledger_restore_gap: units disagree with formula';
  END IF;
  IF v_correction > 9223372036854775807::numeric THEN
    RAISE EXCEPTION USING ERRCODE = '22003', MESSAGE = 'ledger_restore_gap: correction overflows BIGINT';
  END IF;

  v_adj := uuidv7();
  INSERT INTO public.usage_adjustment(
    id, organization_id, environment_id, env_kind, source_class, bill_class,
    tariff_rules_version, hour_utc, window_start, units, kind, reason, actor, ref
  ) VALUES (
    v_adj,
    ledger_restore_gap.organization_id,
    v_env,
    ledger_restore_gap.env_kind,
    ledger_restore_gap.source_class,
    'billable',
    v_tariff,
    ledger_restore_gap.hour_utc,
    v_window,
    ledger_restore_gap.units,
    'correction',
    'restore_gap',
    'cp_restore',
    jsonb_build_object(
      'source', 'quota_usage',
      'operation_id', v_op_id,
      'ordinary_certificate_id', v_cert_id,
      'actuals_receipt_id', v_actuals_receipt,
      'actuals_sha256', encode(v_actuals_sha, 'hex'),
      'source_receipt_id', v_source_receipt,
      'source_sha256', encode(v_source_sha, 'hex'),
      'exposure_source_id', v_exposure_id,
      'exposure_sha256', encode(v_exposure_sha, 'hex'),
      'project_id', ledger_restore_gap.project_id
    )
  );

  INSERT INTO public.ledger_restore_gap_operation(
    operation_id, organization_id, project_id, env_kind, source_class, hour_utc,
    input_sha256, ordinary_certificate_id,
    actuals_receipt_id, actuals_sha256,
    source_receipt_id, source_sha256,
    exposure_source_id, exposure_sha256,
    units, adjustment_id
  ) VALUES (
    v_op_id,
    ledger_restore_gap.organization_id,
    ledger_restore_gap.project_id,
    ledger_restore_gap.env_kind,
    ledger_restore_gap.source_class,
    ledger_restore_gap.hour_utc,
    v_digest,
    v_cert_id,
    v_actuals_receipt, v_actuals_sha,
    v_source_receipt, v_source_sha,
    v_exposure_id, v_exposure_sha,
    ledger_restore_gap.units,
    v_adj
  );

  INSERT INTO public.operator_event(actor_kind, target_type, target_id, action, details)
  VALUES (
    'operator',
    'ledger',
    v_op_id,
    'restore.run',
    jsonb_build_object(
      'helper', 'ledger_restore_gap',
      'adjustment_id', v_adj,
      'organization_id', ledger_restore_gap.organization_id,
      'project_id', ledger_restore_gap.project_id,
      'hour_utc', ledger_restore_gap.hour_utc,
      'units', ledger_restore_gap.units
    )
  );

  RETURN v_adj;
END
$function$;

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
