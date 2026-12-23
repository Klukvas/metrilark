-- Initial CP ledger_cursor from the journal's trusted e1 bootstrap receipt
-- (data-model: "legal initial cursor ... trusted init ... NULL/NULL bottom").
-- Only ledger_set_epoch existed, and it needs a row, so nothing created one
-- and the ledger task stopped on a missing cursor. Same trust model as
-- journal.bootstrap_dataset(): the migration identity calls it once after
-- the journal bootstrap; EXECUTE is granted to nobody, the owner included,
-- and the body refuses any session that is not a superuser.
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

CREATE FUNCTION public.ledger_cursor_bootstrap(
  receipt_id uuid,
  receipt_sha256 bytea,
  receipt_body jsonb
) RETURNS boolean
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp
AS $function$
DECLARE
  v_dataset uuid;
  v_activation uuid;
  v_epoch integer;
  v_cursor_dataset uuid;
  v_cursor_activation uuid;
  v_cursor_epoch integer;
BEGIN
  IF NOT EXISTS (SELECT 1 FROM pg_catalog.pg_roles r WHERE r.rolname = session_user AND r.rolsuper) THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'ledger_cursor_bootstrap: migration identity only';
  END IF;
  IF ledger_cursor_bootstrap.receipt_id IS NULL OR ledger_cursor_bootstrap.receipt_sha256 IS NULL
     OR ledger_cursor_bootstrap.receipt_body IS NULL THEN
    RAISE EXCEPTION USING ERRCODE = '22023', MESSAGE = 'ledger_cursor_bootstrap: required argument is null';
  END IF;
  -- Same digest bootstrap_dataset() stored: sha256 of the canonical jsonb text.
  IF octet_length(ledger_cursor_bootstrap.receipt_sha256) <> 32
     OR sha256(convert_to(ledger_cursor_bootstrap.receipt_body::text, 'UTF8')) <> ledger_cursor_bootstrap.receipt_sha256 THEN
    RAISE EXCEPTION USING ERRCODE = '22023', MESSAGE = 'ledger_cursor_bootstrap: receipt digest differs from its body';
  END IF;
  IF jsonb_typeof(ledger_cursor_bootstrap.receipt_body) <> 'object'
     OR ledger_cursor_bootstrap.receipt_body->>'version' IS DISTINCT FROM '1'
     OR ledger_cursor_bootstrap.receipt_body->>'kind' IS DISTINCT FROM 'bootstrap'
     OR ledger_cursor_bootstrap.receipt_body->>'receipt_id' IS DISTINCT FROM ledger_cursor_bootstrap.receipt_id::text
     OR ledger_cursor_bootstrap.receipt_body->>'dataset_id' !~ '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
     OR ledger_cursor_bootstrap.receipt_body->>'activation_id' !~ '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$' THEN
    RAISE EXCEPTION USING ERRCODE = '22023', MESSAGE = 'ledger_cursor_bootstrap: not a journal bootstrap receipt';
  END IF;
  -- A bootstrap mints epoch 1 only; any later epoch comes through ledger_set_epoch.
  IF ledger_cursor_bootstrap.receipt_body->>'epoch' IS DISTINCT FROM '1' THEN
    RAISE EXCEPTION USING ERRCODE = '22023', MESSAGE = 'ledger_cursor_bootstrap: receipt epoch is not 1';
  END IF;
  v_dataset := (ledger_cursor_bootstrap.receipt_body->>'dataset_id')::uuid;
  v_activation := (ledger_cursor_bootstrap.receipt_body->>'activation_id')::uuid;
  v_epoch := 1;

  -- Serializes concurrent bootstraps on an empty table; the singleton index
  -- alone would turn the loser into a unique violation.
  LOCK TABLE public.ledger_cursor IN SHARE ROW EXCLUSIVE MODE;
  SELECT c.dataset_id, c.activation_id, c.epoch INTO v_cursor_dataset, v_cursor_activation, v_cursor_epoch
    FROM public.ledger_cursor c WHERE true;
  IF FOUND THEN
    IF v_cursor_dataset = v_dataset AND v_cursor_activation = v_activation AND v_cursor_epoch = v_epoch THEN
      RETURN false;
    END IF;
    RAISE EXCEPTION USING ERRCODE = '55000', MESSAGE = 'ledger_cursor_bootstrap: cursor is bound to another journal origin';
  END IF;

  -- A missing cursor beside ledger history is a lost cursor (paged alert),
  -- repaired by restore, never by a fresh bottom that would recount usage.
  IF EXISTS (SELECT 1 FROM public.usage_open) THEN
    RAISE EXCEPTION USING ERRCODE = '55000', MESSAGE = 'ledger_cursor_bootstrap: usage exists without ledger cursor';
  END IF;
  IF EXISTS (SELECT 1 FROM public.usage_ledger) THEN
    RAISE EXCEPTION USING ERRCODE = '55000', MESSAGE = 'ledger_cursor_bootstrap: usage exists without ledger cursor';
  END IF;
  IF EXISTS (SELECT 1 FROM public.usage_adjustment) THEN
    RAISE EXCEPTION USING ERRCODE = '55000', MESSAGE = 'ledger_cursor_bootstrap: usage exists without ledger cursor';
  END IF;
  IF EXISTS (SELECT 1 FROM public.ledger_ordinary_seal) THEN
    RAISE EXCEPTION USING ERRCODE = '55000', MESSAGE = 'ledger_cursor_bootstrap: ledger history exists without ledger cursor';
  END IF;
  IF EXISTS (SELECT 1 FROM public.ledger_rebase_operation) THEN
    RAISE EXCEPTION USING ERRCODE = '55000', MESSAGE = 'ledger_cursor_bootstrap: ledger history exists without ledger cursor';
  END IF;

  INSERT INTO public.ledger_cursor (dataset_id, activation_id, epoch, txid, seq, sealed_until)
    VALUES (v_dataset, v_activation, v_epoch, NULL, NULL, NULL);
  RETURN true;
END
$function$;

ALTER FUNCTION public.ledger_cursor_bootstrap(uuid, bytea, jsonb) OWNER TO cp_owner;
REVOKE ALL ON FUNCTION public.ledger_cursor_bootstrap(uuid, bytea, jsonb) FROM PUBLIC;
REVOKE ALL ON FUNCTION public.ledger_cursor_bootstrap(uuid, bytea, jsonb) FROM cp_owner;

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
