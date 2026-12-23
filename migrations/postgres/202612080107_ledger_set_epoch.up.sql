-- 3-03 S6: LOGGED ledger_rebase_operation + ready body ledger_set_epoch (typed CAS).
-- EXECUTE stays closed until 4-07 (cp_failover LOGIN/grant).
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

CREATE TABLE public.ledger_rebase_operation (
  operation_id uuid PRIMARY KEY,
  expected_dataset uuid NOT NULL,
  expected_activation uuid NOT NULL,
  expected_epoch integer NOT NULL CHECK (expected_epoch BETWEEN 1 AND 8388607),
  expected_txid bigint,
  expected_seq bigint,
  target_dataset uuid NOT NULL,
  target_activation uuid NOT NULL,
  target_epoch integer NOT NULL CHECK (target_epoch BETWEEN 1 AND 8388607),
  target_txid bigint,
  target_seq bigint,
  receipt_id uuid NOT NULL,
  receipt_sha256 bytea NOT NULL CHECK (octet_length(receipt_sha256) = 32),
  input_sha256 bytea NOT NULL CHECK (octet_length(input_sha256) = 32),
  created_at timestamptz NOT NULL DEFAULT now(),
  CHECK ((expected_txid IS NULL AND expected_seq IS NULL)
      OR (expected_txid IS NOT NULL AND expected_seq IS NOT NULL AND expected_txid >= 1 AND expected_seq >= 1)),
  CHECK ((target_txid IS NULL AND target_seq IS NULL)
      OR (target_txid IS NOT NULL AND target_seq IS NOT NULL AND target_txid >= 1 AND target_seq >= 1)),
  CHECK (target_dataset = expected_dataset)
);
ALTER TABLE public.ledger_rebase_operation OWNER TO cp_owner;
REVOKE ALL ON TABLE public.ledger_rebase_operation FROM PUBLIC;
ALTER TABLE public.ledger_rebase_operation ALTER COLUMN receipt_id SET STATISTICS 0;
ALTER TABLE public.ledger_rebase_operation ALTER COLUMN receipt_sha256 SET STATISTICS 0;
ALTER TABLE public.ledger_rebase_operation ALTER COLUMN input_sha256 SET STATISTICS 0;

ALTER TABLE public.ledger_cursor
  ADD CONSTRAINT ledger_cursor_ordinary_rebase_operation_id_fkey
  FOREIGN KEY (ordinary_rebase_operation_id)
  REFERENCES public.ledger_rebase_operation(operation_id);

CREATE OR REPLACE FUNCTION public.ledger_set_epoch(
  operation_id uuid,
  expected_dataset uuid,
  expected_activation uuid,
  expected_epoch integer,
  expected_txid bigint,
  expected_seq bigint,
  target_dataset uuid,
  target_activation uuid,
  target_epoch integer,
  target_txid bigint,
  target_seq bigint,
  receipt_id uuid,
  receipt_sha256 bytea
) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp
AS $function$
DECLARE
  v_op public.ledger_rebase_operation%ROWTYPE;
  v_cursor public.ledger_cursor%ROWTYPE;
  v_digest bytea;
  v_usage_open bigint;
  v_usage_ledger bigint;
  v_usage_adj bigint;
  v_sealed timestamptz;
  v_cert uuid;
BEGIN
  IF session_user <> 'cp_failover' THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;

  IF ledger_set_epoch.operation_id IS NULL
     OR ledger_set_epoch.expected_dataset IS NULL
     OR ledger_set_epoch.expected_activation IS NULL
     OR ledger_set_epoch.expected_epoch IS NULL
     OR ledger_set_epoch.target_dataset IS NULL
     OR ledger_set_epoch.target_activation IS NULL
     OR ledger_set_epoch.target_epoch IS NULL
     OR ledger_set_epoch.receipt_id IS NULL
     OR ledger_set_epoch.receipt_sha256 IS NULL THEN
    RAISE EXCEPTION USING ERRCODE = '22P02', MESSAGE = 'ledger_set_epoch: required argument is null';
  END IF;
  IF ledger_set_epoch.expected_epoch < 1 OR ledger_set_epoch.expected_epoch > 8388607
     OR ledger_set_epoch.target_epoch < 1 OR ledger_set_epoch.target_epoch > 8388607 THEN
    RAISE EXCEPTION USING ERRCODE = '22P02', MESSAGE = 'ledger_set_epoch: epoch out of range';
  END IF;
  IF (ledger_set_epoch.expected_txid IS NULL) <> (ledger_set_epoch.expected_seq IS NULL)
     OR (ledger_set_epoch.target_txid IS NULL) <> (ledger_set_epoch.target_seq IS NULL) THEN
    RAISE EXCEPTION USING ERRCODE = '22P02', MESSAGE = 'ledger_set_epoch: txid/seq must be paired';
  END IF;
  IF ledger_set_epoch.expected_txid IS NOT NULL
     AND (ledger_set_epoch.expected_txid < 1 OR ledger_set_epoch.expected_seq < 1) THEN
    RAISE EXCEPTION USING ERRCODE = '22P02', MESSAGE = 'ledger_set_epoch: expected position must be bottom or >=1';
  END IF;
  IF ledger_set_epoch.target_txid IS NOT NULL
     AND (ledger_set_epoch.target_txid < 1 OR ledger_set_epoch.target_seq < 1) THEN
    RAISE EXCEPTION USING ERRCODE = '22P02', MESSAGE = 'ledger_set_epoch: target position must be bottom or >=1';
  END IF;
  IF octet_length(ledger_set_epoch.receipt_sha256) <> 32 THEN
    RAISE EXCEPTION USING ERRCODE = '22P02', MESSAGE = 'ledger_set_epoch: receipt_sha256 must be 32 bytes';
  END IF;
  IF ledger_set_epoch.target_dataset IS DISTINCT FROM ledger_set_epoch.expected_dataset THEN
    RAISE EXCEPTION USING ERRCODE = '22023', MESSAGE = 'ledger_set_epoch: target dataset must equal expected dataset';
  END IF;

  v_digest := sha256(convert_to(jsonb_build_array(
    ledger_set_epoch.operation_id,
    ledger_set_epoch.expected_dataset,
    ledger_set_epoch.expected_activation,
    ledger_set_epoch.expected_epoch,
    ledger_set_epoch.expected_txid,
    ledger_set_epoch.expected_seq,
    ledger_set_epoch.target_dataset,
    ledger_set_epoch.target_activation,
    ledger_set_epoch.target_epoch,
    ledger_set_epoch.target_txid,
    ledger_set_epoch.target_seq,
    ledger_set_epoch.receipt_id,
    encode(ledger_set_epoch.receipt_sha256, 'hex')
  )::text, 'UTF8'));

  -- Singleton lock first; exact-op retry is checked before source CAS.
  SELECT * INTO v_cursor FROM public.ledger_cursor WHERE true FOR UPDATE;
  IF NOT FOUND THEN
    RAISE EXCEPTION USING ERRCODE = 'P0002', MESSAGE = 'ledger_set_epoch: ledger_cursor missing';
  END IF;

  SELECT * INTO v_op FROM public.ledger_rebase_operation op
    WHERE op.operation_id = ledger_set_epoch.operation_id;
  IF FOUND THEN
    IF v_op.expected_dataset IS NOT DISTINCT FROM ledger_set_epoch.expected_dataset
       AND v_op.expected_activation IS NOT DISTINCT FROM ledger_set_epoch.expected_activation
       AND v_op.expected_epoch IS NOT DISTINCT FROM ledger_set_epoch.expected_epoch
       AND v_op.expected_txid IS NOT DISTINCT FROM ledger_set_epoch.expected_txid
       AND v_op.expected_seq IS NOT DISTINCT FROM ledger_set_epoch.expected_seq
       AND v_op.target_dataset IS NOT DISTINCT FROM ledger_set_epoch.target_dataset
       AND v_op.target_activation IS NOT DISTINCT FROM ledger_set_epoch.target_activation
       AND v_op.target_epoch IS NOT DISTINCT FROM ledger_set_epoch.target_epoch
       AND v_op.target_txid IS NOT DISTINCT FROM ledger_set_epoch.target_txid
       AND v_op.target_seq IS NOT DISTINCT FROM ledger_set_epoch.target_seq
       AND v_op.receipt_id IS NOT DISTINCT FROM ledger_set_epoch.receipt_id
       AND v_op.receipt_sha256 IS NOT DISTINCT FROM ledger_set_epoch.receipt_sha256
       AND v_op.input_sha256 IS NOT DISTINCT FROM v_digest THEN
      RETURN;
    END IF;
    RAISE EXCEPTION USING ERRCODE = '23514',
      MESSAGE = 'ledger_set_epoch: conflicting operation request';
  END IF;

  IF v_cursor.dataset_id IS DISTINCT FROM ledger_set_epoch.expected_dataset
     OR v_cursor.activation_id IS DISTINCT FROM ledger_set_epoch.expected_activation
     OR v_cursor.epoch IS DISTINCT FROM ledger_set_epoch.expected_epoch
     OR v_cursor.txid IS DISTINCT FROM ledger_set_epoch.expected_txid
     OR v_cursor.seq IS DISTINCT FROM ledger_set_epoch.expected_seq THEN
    RAISE EXCEPTION USING ERRCODE = '40001',
      MESSAGE = 'ledger_set_epoch: source CAS conflict';
  END IF;

  SELECT count(*) INTO v_usage_open FROM public.usage_open;
  SELECT count(*) INTO v_usage_ledger FROM public.usage_ledger;
  SELECT count(*) INTO v_usage_adj FROM public.usage_adjustment;
  v_sealed := v_cursor.sealed_until;
  v_cert := v_cursor.ordinary_certificate_id;

  INSERT INTO public.ledger_rebase_operation(
    operation_id, expected_dataset, expected_activation, expected_epoch, expected_txid, expected_seq,
    target_dataset, target_activation, target_epoch, target_txid, target_seq,
    receipt_id, receipt_sha256, input_sha256
  ) VALUES (
    ledger_set_epoch.operation_id,
    ledger_set_epoch.expected_dataset,
    ledger_set_epoch.expected_activation,
    ledger_set_epoch.expected_epoch,
    ledger_set_epoch.expected_txid,
    ledger_set_epoch.expected_seq,
    ledger_set_epoch.target_dataset,
    ledger_set_epoch.target_activation,
    ledger_set_epoch.target_epoch,
    ledger_set_epoch.target_txid,
    ledger_set_epoch.target_seq,
    ledger_set_epoch.receipt_id,
    ledger_set_epoch.receipt_sha256,
    v_digest
  );

  UPDATE public.ledger_cursor SET
    dataset_id = ledger_set_epoch.target_dataset,
    activation_id = ledger_set_epoch.target_activation,
    epoch = ledger_set_epoch.target_epoch,
    txid = ledger_set_epoch.target_txid,
    seq = ledger_set_epoch.target_seq,
    ordinary_rebase_operation_id = ledger_set_epoch.operation_id;

  IF (SELECT count(*) FROM public.usage_open) IS DISTINCT FROM v_usage_open
     OR (SELECT count(*) FROM public.usage_ledger) IS DISTINCT FROM v_usage_ledger
     OR (SELECT count(*) FROM public.usage_adjustment) IS DISTINCT FROM v_usage_adj THEN
    RAISE EXCEPTION USING ERRCODE = 'XX000', MESSAGE = 'ledger_set_epoch: usage mutated';
  END IF;
  IF (SELECT sealed_until FROM public.ledger_cursor) IS DISTINCT FROM v_sealed
     OR (SELECT ordinary_certificate_id FROM public.ledger_cursor) IS DISTINCT FROM v_cert THEN
    RAISE EXCEPTION USING ERRCODE = 'XX000', MESSAGE = 'ledger_set_epoch: seal/certificate mutated';
  END IF;

  INSERT INTO public.operator_event(actor_kind, target_type, target_id, action, details)
  VALUES (
    'operator',
    'ledger',
    ledger_set_epoch.operation_id,
    'ledger.set_epoch',
    jsonb_build_object(
      'operation_id', ledger_set_epoch.operation_id,
      'expected_epoch', ledger_set_epoch.expected_epoch,
      'target_epoch', ledger_set_epoch.target_epoch,
      'receipt_id', ledger_set_epoch.receipt_id
    )
  );
END
$function$;

ALTER FUNCTION public.ledger_set_epoch(
  uuid, uuid, uuid, integer, bigint, bigint, uuid, uuid, integer, bigint, bigint, uuid, bytea
) OWNER TO cp_owner;
REVOKE ALL ON FUNCTION public.ledger_set_epoch(
  uuid, uuid, uuid, integer, bigint, bigint, uuid, uuid, integer, bigint, bigint, uuid, bytea
) FROM PUBLIC;

-- Ordinary projection only; receipt/input digests stay denied (PROOF_COLUMNS).
-- cp_failover SELECT/EXECUTE remains closed until 4-07.
GRANT SELECT (
  "operation_id", "expected_dataset", "expected_activation", "expected_epoch",
  "expected_txid", "expected_seq", "target_dataset", "target_activation",
  "target_epoch", "target_txid", "target_seq", "created_at"
) ON TABLE public.ledger_rebase_operation TO cp_readonly;

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
