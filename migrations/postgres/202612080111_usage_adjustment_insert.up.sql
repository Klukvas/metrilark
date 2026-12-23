-- 3-03 S7: usage_adjustment_insert for operator correction/credit; rejects restore_gap.
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

CREATE OR REPLACE FUNCTION public.usage_adjustment_insert(
  kind text,
  reason text,
  organization_id uuid,
  environment_id uuid,
  env_kind text,
  source_class text,
  bill_class text,
  tariff_rules_version integer,
  hour_utc timestamptz,
  window_start timestamptz,
  units bigint,
  actor text,
  ref jsonb
) RETURNS uuid
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp
AS $function$
DECLARE
  v_id uuid;
  v_action text;
  v_env_kind text;
BEGIN
  IF session_user <> 'cp_operator_cli' THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;

  IF usage_adjustment_insert.kind IS NULL
     OR usage_adjustment_insert.reason IS NULL
     OR usage_adjustment_insert.organization_id IS NULL
     OR usage_adjustment_insert.environment_id IS NULL
     OR usage_adjustment_insert.env_kind IS NULL
     OR usage_adjustment_insert.source_class IS NULL
     OR usage_adjustment_insert.bill_class IS NULL
     OR usage_adjustment_insert.tariff_rules_version IS NULL
     OR usage_adjustment_insert.window_start IS NULL
     OR usage_adjustment_insert.units IS NULL
     OR usage_adjustment_insert.actor IS NULL
     OR usage_adjustment_insert.ref IS NULL THEN
    RAISE EXCEPTION USING ERRCODE = '22P02', MESSAGE = 'usage_adjustment_insert: required argument is null';
  END IF;

  -- restore_gap rows come only from ledger_restore_gap; spelling variants of
  -- the reason must not slip past that rule.
  IF lower(regexp_replace(usage_adjustment_insert.reason, '[[:space:]]', '', 'g')) = 'restore_gap' THEN
    RAISE EXCEPTION USING ERRCODE = '22023', MESSAGE = 'usage_adjustment_insert: restore_gap rejected';
  END IF;
  IF length(btrim(usage_adjustment_insert.reason)) < 1 OR length(usage_adjustment_insert.reason) > 256 THEN
    RAISE EXCEPTION USING ERRCODE = '22P02', MESSAGE = 'usage_adjustment_insert: reason length invalid';
  END IF;

  IF usage_adjustment_insert.kind NOT IN ('correction', 'credit') THEN
    RAISE EXCEPTION USING ERRCODE = '22023', MESSAGE = 'usage_adjustment_insert: kind must be correction or credit';
  END IF;

  IF usage_adjustment_insert.kind = 'credit' AND usage_adjustment_insert.hour_utc IS NOT NULL THEN
    RAISE EXCEPTION USING ERRCODE = '22023', MESSAGE = 'usage_adjustment_insert: credit hour_utc must be null';
  END IF;
  IF usage_adjustment_insert.kind = 'correction' AND usage_adjustment_insert.hour_utc IS NULL THEN
    RAISE EXCEPTION USING ERRCODE = '22023', MESSAGE = 'usage_adjustment_insert: correction hour_utc required';
  END IF;

  IF length(usage_adjustment_insert.actor) < 1 OR length(usage_adjustment_insert.actor) > 256 THEN
    RAISE EXCEPTION USING ERRCODE = '22P02', MESSAGE = 'usage_adjustment_insert: actor length invalid';
  END IF;
  -- Same 4096-byte bound as the ordinary_seal evidence union (data-model).
  IF octet_length(usage_adjustment_insert.ref::text) > 4096 THEN
    RAISE EXCEPTION USING ERRCODE = '22P02', MESSAGE = 'usage_adjustment_insert: ref too large';
  END IF;

  SELECT e.kind INTO v_env_kind
  FROM public.environment e
  JOIN public.project p ON p.id = e.project_id
  WHERE e.id = usage_adjustment_insert.environment_id
    AND p.organization_id = usage_adjustment_insert.organization_id;
  IF NOT FOUND THEN
    RAISE EXCEPTION USING ERRCODE = '22023',
      MESSAGE = 'usage_adjustment_insert: environment does not belong to organization';
  END IF;
  IF v_env_kind IS DISTINCT FROM usage_adjustment_insert.env_kind THEN
    RAISE EXCEPTION USING ERRCODE = '22023',
      MESSAGE = 'usage_adjustment_insert: env_kind differs from environment kind';
  END IF;

  v_id := uuidv7();
  INSERT INTO public.usage_adjustment(
    id, organization_id, environment_id, env_kind, source_class, bill_class,
    tariff_rules_version, hour_utc, window_start, units, kind, reason, actor, ref
  ) VALUES (
    v_id,
    usage_adjustment_insert.organization_id,
    usage_adjustment_insert.environment_id,
    usage_adjustment_insert.env_kind,
    usage_adjustment_insert.source_class,
    usage_adjustment_insert.bill_class,
    usage_adjustment_insert.tariff_rules_version,
    usage_adjustment_insert.hour_utc,
    usage_adjustment_insert.window_start,
    usage_adjustment_insert.units,
    usage_adjustment_insert.kind,
    usage_adjustment_insert.reason,
    usage_adjustment_insert.actor,
    usage_adjustment_insert.ref
  );

  v_action := CASE
    WHEN usage_adjustment_insert.kind = 'credit' THEN 'usage.credit'
    ELSE 'usage.correction'
  END;

  INSERT INTO public.operator_event(actor_kind, target_type, target_id, action, details)
  VALUES (
    'operator',
    'usage_adjustment',
    v_id,
    v_action,
    jsonb_build_object(
      'kind', usage_adjustment_insert.kind,
      'reason', usage_adjustment_insert.reason,
      'organization_id', usage_adjustment_insert.organization_id,
      'units', usage_adjustment_insert.units,
      'actor', usage_adjustment_insert.actor
    )
  );

  RETURN v_id;
END
$function$;

ALTER FUNCTION public.usage_adjustment_insert(
  text, text, uuid, uuid, text, text, text, integer, timestamptz, timestamptz, bigint, text, jsonb
) OWNER TO cp_owner;
REVOKE ALL ON FUNCTION public.usage_adjustment_insert(
  text, text, uuid, uuid, text, text, text, integer, timestamptz, timestamptz, bigint, text, jsonb
) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION public.usage_adjustment_insert(
  text, text, uuid, uuid, text, text, text, integer, timestamptz, timestamptz, bigint, text, jsonb
) TO cp_operator_cli;

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
