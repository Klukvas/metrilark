-- 3-03 S5: ordinary-seal late_violation idempotent under race; archive only when true.
-- Replaces ready body from 202612080104; EXECUTE grant unchanged (202612080101).
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

CREATE OR REPLACE FUNCTION public.ledger_record_ordinary_seal(evidence jsonb) RETURNS uuid
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp
AS $function$
DECLARE
  v_evidence jsonb := ledger_record_ordinary_seal.evidence;
  v_kind text;
  v_cursor public.ledger_cursor%ROWTYPE;
  v_cert public.ledger_ordinary_seal%ROWTYPE;
  v_id uuid;
  v_digest bytea;
  v_dataset uuid;
  v_activation uuid;
  v_epoch integer;
  v_cursor_txid bigint;
  v_cursor_seq bigint;
  v_cycle uuid;
  v_anchor_t timestamptz;
  v_anchor_x xid8;
  v_observed_h xid8;
  v_processed timestamptz;
  v_ordinary timestamptz;
  v_floor timestamptz;
  v_exp_state text;
  v_exp_cycle uuid;
  v_exp_continuity uuid;
  v_exp_sha bytea;
  v_adj uuid;
  v_bytes integer;
BEGIN
  IF session_user <> 'ledger_writer' THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;
  IF v_evidence IS NULL OR jsonb_typeof(v_evidence) <> 'object' THEN
    RAISE EXCEPTION USING ERRCODE = '22P02', MESSAGE = 'ledger_record_ordinary_seal: malformed evidence';
  END IF;
  v_bytes := octet_length(convert_to(v_evidence::text, 'UTF8'));
  IF v_bytes IS NULL OR v_bytes > 4096 THEN
    RAISE EXCEPTION USING ERRCODE = '22001', MESSAGE = 'ledger_record_ordinary_seal: evidence exceeds 4096 bytes';
  END IF;
  v_kind := v_evidence->>'kind';
  IF v_kind IS NULL OR v_kind NOT IN ('ordinary_seal', 'late_violation') THEN
    RAISE EXCEPTION USING ERRCODE = '22P02', MESSAGE = 'ledger_record_ordinary_seal: unknown evidence kind';
  END IF;

  SELECT * INTO v_cursor FROM public.ledger_cursor WHERE true FOR UPDATE;
  IF NOT FOUND THEN
    RAISE EXCEPTION USING ERRCODE = 'P0002', MESSAGE = 'ledger_record_ordinary_seal: ledger_cursor missing';
  END IF;

  IF v_kind = 'late_violation' THEN
    BEGIN
      v_adj := (v_evidence->>'adjustment_id')::uuid;
    EXCEPTION WHEN invalid_text_representation THEN
      RAISE EXCEPTION USING ERRCODE = '22P02', MESSAGE = 'ledger_record_ordinary_seal: malformed late_violation';
    END;
    IF v_adj IS NULL OR (SELECT count(*) FROM jsonb_object_keys(v_evidence)) <> 2 THEN
      RAISE EXCEPTION USING ERRCODE = '22P02', MESSAGE = 'ledger_record_ordinary_seal: malformed late_violation';
    END IF;
    IF v_cursor.ordinary_certificate_id IS NULL THEN
      RETURN NULL;
    END IF;
    IF EXISTS (SELECT 1 FROM public.ledger_ordinary_seal_violation v WHERE v.adjustment_id = v_adj) THEN
      SELECT v.certificate_id INTO v_id FROM public.ledger_ordinary_seal_violation v WHERE v.adjustment_id = v_adj;
      RETURN v_id;
    END IF;
    IF NOT EXISTS (
      SELECT 1 FROM public.usage_adjustment a
      WHERE a.id = v_adj AND a.kind = 'late' AND a.hour_utc IS NOT NULL
        AND a.hour_utc < (
          SELECT s.ordinary_until FROM public.ledger_ordinary_seal s
          WHERE s.certificate_id = v_cursor.ordinary_certificate_id
        )
    ) THEN
      RETURN NULL;
    END IF;
    -- Concurrent late_violation retries: UNIQUE(adjustment_id) must stay idempotent.
    INSERT INTO public.ledger_ordinary_seal_violation(certificate_id, adjustment_id, at)
      VALUES (v_cursor.ordinary_certificate_id, v_adj, now())
      ON CONFLICT (adjustment_id) DO NOTHING
      RETURNING certificate_id INTO v_id;
    IF v_id IS NULL THEN
      SELECT v.certificate_id INTO STRICT v_id
        FROM public.ledger_ordinary_seal_violation v WHERE v.adjustment_id = v_adj;
      IF v_id IS DISTINCT FROM v_cursor.ordinary_certificate_id THEN
        RAISE EXCEPTION USING ERRCODE = '23514',
          MESSAGE = 'ledger_record_ordinary_seal: late_violation identity conflict';
      END IF;
    END IF;
    RETURN v_id;
  END IF;

  -- ordinary_seal: archive mint only when archive is JSON true (not key presence).
  IF (v_evidence->'archive') = 'true'::jsonb
     OR coalesce(v_evidence->>'source', '') IN ('archive', 'bootstrap', 'cli') THEN
    RETURN NULL;
  END IF;
  IF coalesce(v_evidence->>'proof_version', '') <> '1' THEN
    RETURN NULL;
  END IF;

  BEGIN
    v_dataset := (v_evidence->>'dataset_id')::uuid;
    v_activation := (v_evidence->>'activation_id')::uuid;
    v_epoch := (v_evidence->>'epoch')::integer;
    v_cursor_txid := (v_evidence->>'cursor_txid')::bigint;
    v_cursor_seq := (v_evidence->>'cursor_seq')::bigint;
    v_cycle := (v_evidence->>'journal_cycle_id')::uuid;
    v_anchor_t := (v_evidence->>'anchor_t_k')::timestamptz;
    v_anchor_x := (v_evidence->>'anchor_x_k')::xid8;
    v_observed_h := (v_evidence->>'observed_h')::xid8;
    v_processed := (v_evidence->>'processed_until')::timestamptz;
    v_ordinary := (v_evidence->>'ordinary_until')::timestamptz;
    v_exp_state := v_evidence->>'journal_exposure_state';
    v_exp_cycle := (v_evidence->>'journal_exposure_cycle_id')::uuid;
    v_floor := (v_evidence->>'journal_exposure_floor_p')::timestamptz;
    v_exp_continuity := (v_evidence->>'journal_exposure_continuity_id')::uuid;
    v_exp_sha := decode(v_evidence->>'journal_exposure_sha256', 'hex');
  EXCEPTION WHEN others THEN
    RAISE EXCEPTION USING ERRCODE = '22P02', MESSAGE = 'ledger_record_ordinary_seal: malformed ordinary_seal fields';
  END;

  IF v_dataset IS NULL OR v_activation IS NULL OR v_epoch IS NULL
     OR v_cursor_txid IS NULL OR v_cursor_seq IS NULL OR v_cycle IS NULL
     OR v_anchor_t IS NULL OR v_anchor_x IS NULL OR v_observed_h IS NULL
     OR v_processed IS NULL OR v_ordinary IS NULL OR v_exp_state IS NULL
     OR v_exp_cycle IS NULL OR v_floor IS NULL OR v_exp_continuity IS NULL
     OR v_exp_sha IS NULL OR octet_length(v_exp_sha) <> 32 THEN
    RAISE EXCEPTION USING ERRCODE = '22P02', MESSAGE = 'ledger_record_ordinary_seal: incomplete ordinary_seal';
  END IF;

  IF v_cursor.txid IS NULL OR v_cursor.seq IS NULL THEN
    RETURN NULL;
  END IF;
  IF v_cursor.dataset_id IS DISTINCT FROM v_dataset
     OR v_cursor.activation_id IS DISTINCT FROM v_activation
     OR v_cursor.epoch IS DISTINCT FROM v_epoch
     OR v_cursor.txid IS DISTINCT FROM v_cursor_txid
     OR v_cursor.seq IS DISTINCT FROM v_cursor_seq THEN
    RETURN NULL;
  END IF;
  IF v_exp_state IS DISTINCT FROM 'known_clear' THEN
    RETURN NULL;
  END IF;
  IF v_observed_h < v_anchor_x THEN
    RETURN NULL;
  END IF;
  IF v_processed IS DISTINCT FROM (v_anchor_t - interval '31 seconds') THEN
    RETURN NULL;
  END IF;
  IF v_ordinary IS DISTINCT FROM (date_trunc('hour', v_processed AT TIME ZONE 'UTC') AT TIME ZONE 'UTC') THEN
    RETURN NULL;
  END IF;
  -- Legacy sealed_until = inclusive last sealed hour key; ordinary_until exclusive next hour.
  IF v_cursor.sealed_until IS NULL OR v_ordinary > (v_cursor.sealed_until + interval '1 hour') THEN
    RETURN NULL;
  END IF;
  IF v_ordinary > v_floor THEN
    RETURN NULL;
  END IF;
  IF v_cursor.ordinary_certificate_id IS NOT NULL AND EXISTS (
    SELECT 1 FROM public.ledger_ordinary_seal_violation v
    WHERE v.certificate_id = v_cursor.ordinary_certificate_id
  ) THEN
    RETURN NULL;
  END IF;

  IF v_cursor.ordinary_certificate_id IS NOT NULL THEN
    SELECT * INTO v_cert FROM public.ledger_ordinary_seal
      WHERE certificate_id = v_cursor.ordinary_certificate_id;
    IF FOUND
       AND v_cert.dataset_id = v_dataset AND v_cert.activation_id = v_activation
       AND v_cert.epoch = v_epoch AND v_cert.cursor_txid = v_cursor_txid
       AND v_cert.cursor_seq = v_cursor_seq AND v_cert.ordinary_until = v_ordinary
       AND v_cert.journal_cycle_id = v_cycle AND v_cert.anchor_t_k = v_anchor_t
       AND v_cert.anchor_x_k = v_anchor_x AND v_cert.observed_h = v_observed_h
       AND v_cert.processed_until = v_processed
       AND v_cert.journal_exposure_state = v_exp_state
       AND v_cert.journal_exposure_cycle_id = v_exp_cycle
       AND v_cert.journal_exposure_floor_p = v_floor
       AND v_cert.journal_exposure_continuity_id = v_exp_continuity
       AND v_cert.journal_exposure_sha256 = v_exp_sha THEN
      RETURN v_cert.certificate_id;
    END IF;
    IF FOUND AND v_cert.activation_id = v_activation AND v_ordinary <= v_cert.ordinary_until THEN
      RAISE EXCEPTION USING ERRCODE = '23514', MESSAGE = 'ledger_record_ordinary_seal: conflicting certificate identity';
    END IF;
  END IF;

  v_id := gen_random_uuid();
  v_digest := sha256(convert_to(v_evidence::text, 'UTF8'));
  INSERT INTO public.ledger_ordinary_seal(
    certificate_id, dataset_id, activation_id, epoch, cursor_txid, cursor_seq,
    journal_cycle_id, anchor_t_k, anchor_x_k, observed_h, processed_until, ordinary_until,
    proof_version, input_sha256, journal_exposure_state, journal_exposure_cycle_id,
    journal_exposure_floor_p, journal_exposure_continuity_id, journal_exposure_sha256
  ) VALUES (
    v_id, v_dataset, v_activation, v_epoch, v_cursor_txid, v_cursor_seq,
    v_cycle, v_anchor_t, v_anchor_x, v_observed_h, v_processed, v_ordinary,
    1, v_digest, v_exp_state, v_exp_cycle, v_floor, v_exp_continuity, v_exp_sha
  );
  UPDATE public.ledger_cursor SET ordinary_certificate_id = v_id;
  RETURN v_id;
END
$function$;

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
