-- R-27. Keep the existing function signature, owner and ACL.
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

CREATE OR REPLACE FUNCTION public.ledger_archive_load(
  object_key text,
  sha256 bytea,
  rows jsonb
) RETURNS TABLE(inserted bigint, skipped bigint)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp
AS $function$
DECLARE
  v_projection bytea := pg_catalog.sha256(convert_to('metrilark-archive-usage-v1', 'UTF8'));
  v_last jsonb;
  v_cursor public.ledger_cursor%ROWTYPE;
  v_row jsonb;
  v_org uuid;
  v_env uuid;
  v_env_kind text;
  v_source text;
  v_bill text;
  v_tariff integer;
  v_hour timestamptz;
  v_units bigint;
  v_existing bigint;
  v_project uuid;
  v_skip boolean;
  v_org_known boolean;
  v_registered boolean;
  v_inserted bigint := 0;
  v_skipped bigint := 0;
  v_max_hour timestamptz;
  v_epoch integer;
  v_cert uuid;
  v_rebase uuid;
  v_hour_key text;
  v_missing jsonb := '{}'::jsonb;
  v_pause boolean;
BEGIN
  IF session_user <> 'cp_restore' THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;

  IF ledger_archive_load.object_key IS NULL
     OR ledger_archive_load.sha256 IS NULL
     OR ledger_archive_load.rows IS NULL THEN
    RAISE EXCEPTION USING ERRCODE = '22P02', MESSAGE = 'ledger_archive_load: required argument is null';
  END IF;
  IF octet_length(ledger_archive_load.sha256) <> 32 THEN
    RAISE EXCEPTION USING ERRCODE = '22P02', MESSAGE = 'ledger_archive_load: sha256 must be 32 bytes';
  END IF;
  IF length(ledger_archive_load.object_key) < 1 OR length(ledger_archive_load.object_key) > 1024 THEN
    RAISE EXCEPTION USING ERRCODE = '22P02', MESSAGE = 'ledger_archive_load: object_key length invalid';
  END IF;
  IF jsonb_typeof(ledger_archive_load.rows) <> 'array' THEN
    RAISE EXCEPTION USING ERRCODE = '22P02', MESSAGE = 'ledger_archive_load: rows must be jsonb array';
  END IF;

  -- Serialize the helper with step 9. Its loader holds NO KEY UPDATE,
  -- then upgrades to UPDATE before checking the committed day prefix.
  -- A stale transaction snapshot must not miss the completion event.
  IF current_setting('transaction_isolation') <> 'read committed' THEN
    RAISE EXCEPTION USING ERRCODE = '55000', MESSAGE = 'archive requires current recovery state';
  END IF;
  PERFORM job FROM public.maintenance_pause WHERE job='all' FOR KEY SHARE;
  v_pause := FOUND;
  SELECT e.details INTO v_last FROM public.operator_event e
    WHERE e.action='restore.run' AND e.details->>'step' IN ('1','9')
    ORDER BY e.id DESC LIMIT 1;
  IF v_last->>'step'='9' AND (v_last#>>'{result,stage,kind}') IS DISTINCT FROM 'before' THEN
    RAISE EXCEPTION USING ERRCODE = '55000', MESSAGE = 'archive inventory already closed';
  END IF;

  IF NOT EXISTS (SELECT 1 FROM public.maintenance_pause) THEN
    RAISE EXCEPTION USING ERRCODE = 'P0001', MESSAGE = 'ledger_archive_load: maintenance_pause required';
  END IF;
  -- Another job's pause is not the restore's: without the locked `all` row
  -- nothing serializes this call with step 9.
  IF NOT v_pause THEN
    RAISE EXCEPTION USING ERRCODE = '55000', MESSAGE = 'archive outside restore pause';
  END IF;

  SELECT * INTO v_cursor FROM public.ledger_cursor WHERE true FOR UPDATE;
  IF NOT FOUND THEN
    RAISE EXCEPTION USING ERRCODE = 'P0002', MESSAGE = 'ledger_archive_load: ledger_cursor missing';
  END IF;
  v_epoch := v_cursor.epoch;
  v_cert := v_cursor.ordinary_certificate_id;
  v_rebase := v_cursor.ordinary_rebase_operation_id;
  v_max_hour := v_cursor.sealed_until;

  FOR v_row IN SELECT value FROM jsonb_array_elements(ledger_archive_load.rows)
  LOOP
    BEGIN
      v_org := (v_row->>'organization_id')::uuid;
      v_env := (v_row->>'environment_id')::uuid;
      v_env_kind := v_row->>'env_kind';
      v_source := v_row->>'source_class';
      v_bill := v_row->>'bill_class';
      v_tariff := (v_row->>'tariff_rules_version')::integer;
      v_hour := (v_row->>'hour_utc')::timestamptz;
      v_units := (v_row->>'units')::bigint;
    EXCEPTION WHEN OTHERS THEN
      RAISE EXCEPTION USING ERRCODE = '22P02', MESSAGE = 'ledger_archive_load: malformed row';
    END;

    IF v_org IS NULL OR v_env IS NULL OR v_env_kind IS NULL OR v_source IS NULL
       OR v_bill IS NULL OR v_tariff IS NULL OR v_hour IS NULL OR v_units IS NULL THEN
      RAISE EXCEPTION USING ERRCODE = '22P02', MESSAGE = 'ledger_archive_load: incomplete row';
    END IF;
    IF v_units < 0 THEN
      RAISE EXCEPTION USING ERRCODE = '22023', MESSAGE = 'ledger_archive_load: units must be nonnegative';
    END IF;
    IF NOT (isfinite(v_hour) AND v_hour = date_trunc('hour', v_hour AT TIME ZONE 'UTC') AT TIME ZONE 'UTC') THEN
      RAISE EXCEPTION USING ERRCODE = '22P02', MESSAGE = 'ledger_archive_load: hour_utc must be UTC hour';
    END IF;

    -- Hash the ordered projection actually consumed by the helper. The
    -- object digest is supplied separately and cannot prove these values.
    v_projection := pg_catalog.sha256(v_projection || convert_to(array_to_json(ARRAY[
      v_row->>'organization_id', v_row->>'environment_id', v_row->>'env_kind',
      v_row->>'source_class', v_row->>'bill_class', v_row->>'tariff_rules_version',
      v_row->>'hour_utc', v_row->>'units'
    ])::text, 'UTF8'));

    v_skip := false;
    v_org_known := EXISTS (SELECT 1 FROM public.organization o WHERE o.id = v_org);
    SELECT e.project_id INTO v_project FROM public.environment e WHERE e.id = v_env;
    v_registered := EXISTS (
      SELECT 1 FROM public.deletion_registry d
      WHERE (d.kind = 'organization' AND d.organization_id = v_org)
         OR (d.kind = 'project' AND d.project_id = v_project)
    ) OR EXISTS (
      SELECT 1 FROM public.registry_hold h
      WHERE h.confirmed_at IS NULL AND h.voided_at IS NULL
        AND (
          (h.kind = 'organization' AND h.organization_id = v_org)
          OR (h.kind = 'project' AND h.project_id = v_project)
        )
    );
    IF v_project IS NULL
       OR NOT v_org_known
       OR NOT EXISTS (
         SELECT 1 FROM public.plan_version pv
         WHERE pv.organization_id = v_org AND pv.version = v_tariff
       )
       OR NOT EXISTS (
         SELECT 1 FROM public.environment e
         JOIN public.project p ON p.id = e.project_id
         WHERE e.id = v_env AND e.kind = v_env_kind AND p.organization_id = v_org
       ) THEN
      v_skip := true;
    ELSIF v_registered THEN
      v_skip := true;
    END IF;

    IF v_skip AND NOT v_org_known THEN
      -- An organization absent from the restored base cannot be referenced, so
      -- its hour goes to ledger_gap with organization_id NULL (data-model.md
      -- ledger_archive_load, ledger_gap: NULL = all). A deleted or held
      -- organization is skipped without a gap. Either way the organization,
      -- hours and unit sums are attributed in this call's operator_event.
      IF NOT v_registered AND NOT EXISTS (
        SELECT 1 FROM public.ledger_gap g
        WHERE g.organization_id IS NULL
          AND g.from_hour = v_hour AND g.to_hour = v_hour
          AND g.reason = 'account_lost' AND g.actor = 'ledger_archive_load'
      ) THEN
        INSERT INTO public.ledger_gap(
          organization_id, from_hour, to_hour, reason, epoch_before, epoch_after, actor
        ) VALUES (
          NULL, v_hour, v_hour, 'account_lost', v_epoch, v_epoch, 'ledger_archive_load'
        );
      END IF;
      v_hour_key := to_char(v_hour AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24":00:00Z"');
      v_missing := jsonb_set(
        v_missing,
        ARRAY[v_org::text],
        COALESCE(v_missing -> v_org::text, '{}'::jsonb)
          || jsonb_build_object(
               v_hour_key,
               COALESCE((v_missing -> v_org::text ->> v_hour_key)::bigint, 0) + v_units
             )
      );
      v_skipped := v_skipped + 1;
      CONTINUE;
    END IF;
    IF v_skip THEN
      -- One gap per organization hour: reloading the same object adds nothing.
      IF NOT EXISTS (
        SELECT 1 FROM public.ledger_gap g
        WHERE g.organization_id = v_org
          AND g.from_hour = v_hour AND g.to_hour = v_hour
          AND g.reason = 'account_lost' AND g.actor = 'ledger_archive_load'
      ) THEN
        INSERT INTO public.ledger_gap(
          organization_id, from_hour, to_hour, reason, epoch_before, epoch_after, actor
        ) VALUES (
          v_org, v_hour, v_hour, 'account_lost', v_epoch, v_epoch, 'ledger_archive_load'
        );
      END IF;
      v_skipped := v_skipped + 1;
      CONTINUE;
    END IF;

    SELECT ul.units INTO v_existing
    FROM public.usage_ledger ul
    WHERE ul.organization_id = v_org
      AND ul.environment_id = v_env
      AND ul.env_kind = v_env_kind
      AND ul.source_class = v_source
      AND ul.bill_class = v_bill
      AND ul.tariff_rules_version = v_tariff
      AND ul.hour_utc = v_hour;

    IF FOUND THEN
      IF v_existing IS DISTINCT FROM v_units THEN
        RAISE EXCEPTION USING ERRCODE = '23514',
          MESSAGE = 'ledger_archive_load: units disagree with sealed hour';
      END IF;
      v_skipped := v_skipped + 1;
      CONTINUE;
    END IF;

    -- Only hours newer than the restored sealed frontier are inserted. A sealed
    -- hour without a row for this key holds zero units (metering.md step 5).
    IF v_cursor.sealed_until IS NOT NULL AND v_hour <= v_cursor.sealed_until THEN
      IF v_units <> 0 THEN
        RAISE EXCEPTION USING ERRCODE = '23514',
          MESSAGE = 'ledger_archive_load: units disagree with sealed hour';
      END IF;
      v_skipped := v_skipped + 1;
      CONTINUE;
    END IF;

    INSERT INTO public.usage_ledger(
      organization_id, environment_id, env_kind, source_class, bill_class,
      tariff_rules_version, hour_utc, units
    ) VALUES (
      v_org, v_env, v_env_kind, v_source, v_bill, v_tariff, v_hour, v_units
    )
    ON CONFLICT DO NOTHING;

    IF FOUND THEN
      v_inserted := v_inserted + 1;
      IF v_max_hour IS NULL OR v_hour > v_max_hour THEN
        v_max_hour := v_hour;
      END IF;
    ELSE
      -- Concurrent identical insert: treat as skip after units check above.
      v_skipped := v_skipped + 1;
    END IF;
  END LOOP;

  IF v_max_hour IS NOT NULL
     AND (v_cursor.sealed_until IS NULL OR v_max_hour > v_cursor.sealed_until) THEN
    -- A sealed hour has no open rows (metering.md step 7): an open row in an
    -- hour this call would seal either collides with the archive row on the
    -- next seal or is counted twice, so the restore stops for the operator.
    IF EXISTS (
      SELECT 1 FROM public.usage_open uo
      WHERE uo.hour_utc <= v_max_hour
        AND (v_cursor.sealed_until IS NULL OR uo.hour_utc > v_cursor.sealed_until)
    ) THEN
      RAISE EXCEPTION USING ERRCODE = '55000',
        MESSAGE = 'ledger_archive_load: usage_open has rows in hours the archive would seal';
    END IF;
    UPDATE public.ledger_cursor
    SET sealed_until = v_max_hour
    WHERE true;
  END IF;

  -- Ordinary certificate / rebase pointer must stay unchanged.
  IF (SELECT ordinary_certificate_id FROM public.ledger_cursor) IS DISTINCT FROM v_cert
     OR (SELECT ordinary_rebase_operation_id FROM public.ledger_cursor) IS DISTINCT FROM v_rebase THEN
    RAISE EXCEPTION USING ERRCODE = 'XX000', MESSAGE = 'ledger_archive_load: ordinary pointers mutated';
  END IF;

  INSERT INTO public.operator_event(actor_kind, target_type, target_id, action, details)
  VALUES (
    'operator',
    'ledger',
    NULL,
    'restore.run',
    jsonb_build_object(
      'helper', 'ledger_archive_load',
      'object_key', ledger_archive_load.object_key,
      'sha256', encode(ledger_archive_load.sha256, 'hex'),
      'usage_projection', encode(v_projection, 'hex'),
      'inserted', v_inserted,
      'skipped', v_skipped,
      'missing_organizations', v_missing
    )
  );

  inserted := v_inserted;
  skipped := v_skipped;
  RETURN NEXT;
END
$function$;

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
