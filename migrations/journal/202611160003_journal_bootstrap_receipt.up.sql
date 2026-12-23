-- 2-01 S2: product bootstrap of a proven new empty dataset and its durable receipt.
-- Split from 202611160002 only to keep each migration under the 800-line limit.
SET LOCAL ROLE journal_owner;
-- One LOGGED row: the bootstrap receipt stays recoverable after COMMIT even if
-- the caller lost the function result. No grants to anyone (PUBLIC included).
-- The digest is sha256(convert_to(body::text)); convert_to is not immutable,
-- so bootstrap_dataset() verifies it in the same transaction instead of a CHECK.
CREATE TABLE journal.dataset_bootstrap_receipt (
  dataset_id uuid PRIMARY KEY,
  receipt_id uuid NOT NULL UNIQUE,
  receipt_sha256 bytea NOT NULL CONSTRAINT dataset_bootstrap_receipt_receipt_sha256_check CHECK (octet_length(receipt_sha256) = 32),
  receipt_body jsonb NOT NULL,
  created_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT dataset_bootstrap_receipt_body_binding_check CHECK (jsonb_typeof(receipt_body) = 'object'
    AND receipt_body->>'receipt_id' = receipt_id::text AND receipt_body->>'dataset_id' = dataset_id::text
    AND receipt_body->>'kind' = 'bootstrap')
);
CREATE UNIQUE INDEX dataset_bootstrap_receipt_singleton ON journal.dataset_bootstrap_receipt ((true));
ALTER INDEX journal.dataset_bootstrap_receipt_singleton ALTER COLUMN 1 SET STATISTICS 0;
ALTER TABLE journal.dataset_bootstrap_receipt ALTER COLUMN receipt_sha256 SET STATISTICS 0;
ALTER TABLE journal.dataset_bootstrap_receipt ALTER COLUMN receipt_body SET STATISTICS 0;

-- Trusted migration/init actor only (SECURITY INVOKER, EXECUTE granted to
-- nobody): proves a new empty dataset from the catalog, not from a fixed list,
-- and generates every identifier itself. No journal role may run it.
CREATE FUNCTION journal.bootstrap_dataset()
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
RESET ROLE;
REVOKE ALL ON journal.dataset_bootstrap_receipt FROM PUBLIC;
REVOKE ALL ON FUNCTION journal.bootstrap_dataset() FROM PUBLIC, journal_owner;
