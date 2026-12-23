-- 3-03 S7: ledger_expire ready body (K-12) + EXECUTE for ledger_writer.
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

CREATE OR REPLACE FUNCTION public.ledger_expire(before timestamptz) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp
AS $function$
DECLARE
  v_deleted_ledger bigint;
  v_deleted_adj bigint;
  v_deleted_gap bigint;
  v_deleted_credit bigint;
  v_nulled_orgs bigint;
  v_keep_cert uuid;
BEGIN
  IF session_user <> 'ledger_writer' THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;

  IF ledger_expire.before IS NULL OR NOT isfinite(ledger_expire.before) THEN
    RAISE EXCEPTION USING ERRCODE = '22P02', MESSAGE = 'ledger_expire: before required';
  END IF;

  -- Refuse a retention horizon shorter than 10 years.
  IF ledger_expire.before > (now() - interval '10 years') THEN
    RAISE EXCEPTION USING ERRCODE = '22023', MESSAGE = 'ledger_expire: before must be at least 10 years ago';
  END IF;

  -- A retention job: a restore pause stops it (ADR-0008 p.14 steps 1, 16).
  IF EXISTS (
    SELECT 1 FROM public.maintenance_pause mp WHERE mp.job IN ('retention', 'all')
  ) THEN
    RETURN;
  END IF;
  -- Monthly by the audited last run, not by the caller's process: a worker
  -- restart or leader change calls daily and gets a no-op until it is due.
  IF EXISTS (
    SELECT 1 FROM public.operator_event oe
    WHERE oe.action = 'ledger.expire' AND oe.at > now() - interval '28 days'
  ) THEN
    RETURN;
  END IF;

  -- Latest referenced ordinary certificate must survive expire.
  SELECT ordinary_certificate_id INTO v_keep_cert FROM public.ledger_cursor WHERE true;

  DELETE FROM public.usage_ledger ul
  WHERE ul.hour_utc < ledger_expire.before;
  GET DIAGNOSTICS v_deleted_ledger = ROW_COUNT;

  -- Drop LOGGED restore ops and late-violation links before aged adjustments.
  DELETE FROM public.ledger_restore_gap_operation op
  WHERE EXISTS (
    SELECT 1 FROM public.usage_adjustment ua
    WHERE ua.id = op.adjustment_id AND ua.created_at < ledger_expire.before
  );
  -- A violation of the cursor's current certificate is live evidence: deleting
  -- it would make that certificate usable again, so it and its late row stay.
  DELETE FROM public.ledger_ordinary_seal_violation v
  WHERE v.certificate_id IS DISTINCT FROM v_keep_cert
    AND EXISTS (
      SELECT 1 FROM public.usage_adjustment ua
      WHERE ua.id = v.adjustment_id AND ua.created_at < ledger_expire.before
    );

  DELETE FROM public.usage_adjustment ua
  WHERE ua.created_at < ledger_expire.before
    AND NOT EXISTS (
      SELECT 1 FROM public.ledger_ordinary_seal_violation v WHERE v.adjustment_id = ua.id
    );
  GET DIAGNOSTICS v_deleted_adj = ROW_COUNT;

  DELETE FROM public.ledger_gap lg
  WHERE lg.created_at < ledger_expire.before;
  GET DIAGNOSTICS v_deleted_gap = ROW_COUNT;

  DELETE FROM public.plan_window_credit pwc
  WHERE pwc.window_start < ledger_expire.before;
  GET DIAGNOSTICS v_deleted_credit = ROW_COUNT;

  -- plan_version rows for deleted orgs whose last ledger hour is gone.
  DELETE FROM public.plan_version pv
  WHERE EXISTS (
    SELECT 1 FROM public.organization o
    WHERE o.id = pv.organization_id AND o.lifecycle_state = 'deleted'
  )
  AND NOT EXISTS (
    SELECT 1 FROM public.usage_ledger ul WHERE ul.organization_id = pv.organization_id
  )
  AND NOT EXISTS (
    SELECT 1 FROM public.usage_open uo WHERE uo.organization_id = pv.organization_id
  )
  AND NOT EXISTS (
    SELECT 1 FROM public.usage_adjustment ua WHERE ua.organization_id = pv.organization_id
  );

  -- Null provider_customer_ref on deleted orgs whose last ledger expired.
  -- subscription.provider_ref is owned by 4-04 (column absent here).
  UPDATE public.organization o
  SET provider_customer_ref = NULL
  WHERE o.lifecycle_state = 'deleted'
    AND o.provider_customer_ref IS NOT NULL
    AND NOT EXISTS (
      SELECT 1 FROM public.usage_ledger ul WHERE ul.organization_id = o.id
    )
    AND NOT EXISTS (
      SELECT 1 FROM public.usage_open uo WHERE uo.organization_id = o.id
    )
    AND NOT EXISTS (
      SELECT 1 FROM public.usage_adjustment ua WHERE ua.organization_id = o.id
    );
  GET DIAGNOSTICS v_nulled_orgs = ROW_COUNT;

  IF v_keep_cert IS NOT NULL
     AND NOT EXISTS (
       SELECT 1 FROM public.ledger_ordinary_seal s WHERE s.certificate_id = v_keep_cert
     ) THEN
    RAISE EXCEPTION USING ERRCODE = 'XX000', MESSAGE = 'ledger_expire: referenced ordinary certificate removed';
  END IF;

  INSERT INTO public.operator_event(actor_kind, target_type, target_id, action, details)
  VALUES (
    'system',
    'ledger',
    '00000000-0000-0000-0000-000000000000'::uuid,
    'ledger.expire',
    jsonb_build_object(
      'before', ledger_expire.before,
      'deleted_usage_ledger', v_deleted_ledger,
      'deleted_usage_adjustment', v_deleted_adj,
      'deleted_ledger_gap', v_deleted_gap,
      'deleted_plan_window_credit', v_deleted_credit,
      'nulled_provider_refs', v_nulled_orgs
    )
  );
END
$function$;

ALTER FUNCTION public.ledger_expire(timestamptz) OWNER TO cp_owner;
REVOKE ALL ON FUNCTION public.ledger_expire(timestamptz) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION public.ledger_expire(timestamptz) TO ledger_writer;

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
