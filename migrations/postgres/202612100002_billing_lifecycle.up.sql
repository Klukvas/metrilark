-- 4-04 S4: lifecycle bodies of billing (ADR-0007 p. 6 G4 and p. 15,
-- ADR-0004 p. 2a, ADR-0008 p. 1 K-35). Bodies only, no new table or column;
-- CREATE OR REPLACE as cp_owner keeps signatures, owner, DEFINER, the safe
-- search_path, the session_user guard and existing ACLs.
--
-- lifecycle_schedule (new body): lock order is unchanged and gains the
-- subscription row right after the organization: owner memberships,
-- organization, subscription, project, users, outbox letters, then the shared
-- registry/lifecycle advisory lock in lifecycle_apply. Webhook apply (4-04)
-- must lock the organization before its subscription as well.
--   * actor_user_id NULL is the system auto-deletion only (organization):
--     the function rechecks the rule itself and refuses with MLK01
--     auto_deletion_not_due (D-12), so a timer bug or stale labels after a
--     restore never schedule a paying organization.
--   * a live, not yet cancelled subscription gets cancel_at_period_end from
--     the deletion itself: the job flag and one provider_outbox row in the
--     request transaction (ADR-0007 p. 6, D-9); cp_api has no U deletion_job.
-- lifecycle_subscription_resumed (ready body, EXECUTE cp_api only): the job
-- row lock cancel and fence serialize on, then the same advisory lock, and
-- nothing else, so it adds no lock-order edge; only true -> false.
-- ledger_expire: subscription.provider_ref goes with provider_customer_ref.
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

CREATE OR REPLACE FUNCTION public.lifecycle_schedule(target_kind text, target_id uuid, actor_user_id uuid) RETURNS TABLE (deletion_job_id uuid, lifecycle_seq bigint, purge_after timestamptz)
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
#variable_conflict use_column
DECLARE org uuid; job uuid := uuidv7(); seq bigint; deadline timestamptz := now() + interval '7 days'; org_state text; project_state text := 'active'; actor_role text;
  sub_state text; sub_cancelling boolean; sub_provider text; sub_ref text;
BEGIN
  IF session_user <> ALL (ARRAY['cp_api']::name[]) THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;
  IF lifecycle_schedule.target_kind NOT IN ('organization','project') THEN
    RAISE EXCEPTION USING ERRCODE='22023', MESSAGE='invalid lifecycle target';
  END IF;
  org := lifecycle_schedule.target_id;
  IF lifecycle_schedule.target_kind='project' THEN
    SELECT p.organization_id INTO org FROM public.project p WHERE p.id=lifecycle_schedule.target_id;
  END IF;
  PERFORM 1 FROM public.membership m WHERE m.organization_id=org AND m.role='owner' ORDER BY m.user_id FOR UPDATE;
  SELECT o.lifecycle_state INTO org_state FROM public.organization o WHERE o.id=org FOR UPDATE;
  IF NOT FOUND THEN RAISE EXCEPTION USING ERRCODE='P0002', MESSAGE='lifecycle target not found'; END IF;
  IF lifecycle_schedule.target_kind='organization' THEN
    -- Locked so a concurrent webhook cannot flip cancel_at_period_end between
    -- this read and the flag below.
    SELECT s.state,s.cancel_at_period_end,s.provider,s.provider_ref INTO sub_state,sub_cancelling,sub_provider,sub_ref
    FROM public.subscription s WHERE s.organization_id=org FOR UPDATE;
  END IF;
  IF lifecycle_schedule.target_kind='project' THEN
    SELECT p.lifecycle_state INTO project_state FROM public.project p WHERE p.id=lifecycle_schedule.target_id FOR UPDATE;
  END IF;
  IF lifecycle_schedule.actor_user_id IS NOT NULL THEN
    SELECT m.role INTO actor_role FROM public.membership m WHERE m.organization_id=org AND m.user_id=lifecycle_schedule.actor_user_id;
    IF actor_role IS NULL OR NOT (actor_role='owner' OR (actor_role='admin' AND lifecycle_schedule.target_kind='project')) THEN
      RAISE EXCEPTION USING ERRCODE='42501', MESSAGE='actor may not request this deletion';
    END IF;
  ELSIF lifecycle_schedule.target_kind<>'organization' THEN
    -- The system deletes only unpaid organizations (ADR-0007 p. 15).
    RAISE EXCEPTION USING ERRCODE='42501', MESSAGE='actor may not request this deletion';
  END IF;
  IF org_state <> 'active' OR project_state <> 'active' OR EXISTS (SELECT 1 FROM public.registry_hold h WHERE h.organization_id=org AND h.kind IN ('organization','project') AND h.confirmed_at IS NULL AND h.voided_at IS NULL AND (h.kind='organization' OR h.project_id=lifecycle_schedule.target_id)) THEN
    RAISE EXCEPTION USING ERRCODE='MLK01', MESSAGE='invalid_lifecycle_state';
  END IF;
  IF lifecycle_schedule.actor_user_id IS NULL THEN
    -- ADR-0004 p. 2a: no active subscription (internal and trial count as
    -- one), base = max(unpaid_since, data_kept_at) at least 90 days ago, this
    -- cycle's day-60 letter at least 30 days ago, and no pending checkout:
    -- an owner who is paying right now is never auto-deleted.
    IF NOT EXISTS (
      SELECT 1 FROM public.organization o JOIN public.organization_billing_state b ON b.organization_id=o.id
      WHERE o.id=org AND o.unpaid_since IS NOT NULL
        AND b.billing_state NOT IN ('internal','trialing')
        AND NOT (b.billing_state IN ('active','past_due') AND (b.ingest_stops_at IS NULL OR b.ingest_stops_at>now()))
        AND greatest(o.unpaid_since,o.data_kept_at)+interval '90 days'<=now()
        AND o.autodelete_warned_at>=greatest(o.unpaid_since,o.data_kept_at)
        AND o.autodelete_warned_at+interval '30 days'<=now()
    ) OR EXISTS (SELECT 1 FROM public.checkout c WHERE c.organization_id=org AND c.state='pending') THEN
      RAISE EXCEPTION USING ERRCODE='MLK01', MESSAGE='auto_deletion_not_due';
    END IF;
  END IF;
  IF lifecycle_schedule.target_kind='organization' THEN
    PERFORM u.id FROM public.user u WHERE u.id IN (SELECT m.user_id FROM public.membership m WHERE m.organization_id=org) ORDER BY u.id FOR NO KEY UPDATE;
  END IF;
  -- Match account_delete_core: finish affected outbox writes before taking
  -- the shared registry/lifecycle lock, including rows visible at UPDATE time.
  PERFORM n.id FROM public.notification_outbox n WHERE n.organization_id=org AND (lifecycle_schedule.target_kind='organization' OR n.project_id=lifecycle_schedule.target_id) AND n.state IN ('pending','deferred','sending') AND n.kind NOT LIKE '%.deletion_%' ORDER BY n.id FOR UPDATE;
  -- Unsent letters of the entity stop, except the deletion letters themselves.
  UPDATE public.notification_outbox SET state='cancelled' WHERE organization_id=org AND (lifecycle_schedule.target_kind='organization' OR project_id=lifecycle_schedule.target_id) AND state IN ('pending','deferred','sending') AND kind NOT LIKE '%.deletion_%';
  seq := public.lifecycle_apply(lifecycle_schedule.target_kind,lifecycle_schedule.target_id,job,'scheduled',now(),deadline);
  PERFORM public.lifecycle_schedule_effects(lifecycle_schedule.target_kind,lifecycle_schedule.target_id,org,lifecycle_schedule.actor_user_id,job);
  -- Only what the deletion itself cancels is resumed on cancel: an owner who
  -- already cancelled renewal keeps it cancelled (ADR-0007 p. 6, N3-13).
  IF sub_state IN ('active','past_due') AND NOT sub_cancelling AND sub_provider IS NOT NULL AND sub_ref IS NOT NULL THEN
    UPDATE public.deletion_job SET subscription_cancel_by_deletion=true WHERE id=job;
    INSERT INTO public.provider_outbox (organization_id,deletion_job_id,kind,provider,provider_ref)
    VALUES (org,job,'cancel_at_period_end',sub_provider,sub_ref);
  END IF;
  RETURN QUERY SELECT job,seq,deadline;
END
$function$;

CREATE OR REPLACE FUNCTION public.lifecycle_subscription_resumed(organization_id uuid, deletion_job_id uuid) RETURNS boolean
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
#variable_conflict use_column
DECLARE org_state text; job_org uuid; job_kind text; job_state text; job_requested timestamptz; reset_rows bigint;
BEGIN
  IF session_user <> ALL (ARRAY['cp_api']::name[]) THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;
  -- The same row lock as cancel and fence: whoever takes it first wins.
  SELECT j.organization_id,j.kind,j.state,j.requested_at INTO job_org,job_kind,job_state,job_requested
  FROM public.deletion_job j WHERE j.id=lifecycle_subscription_resumed.deletion_job_id FOR UPDATE;
  IF NOT FOUND THEN RETURN false; END IF;
  -- The lifecycle lock of lifecycle_apply: no transition commits in between.
  PERFORM pg_catalog.pg_advisory_xact_lock(1296389196::bigint);
  SELECT o.lifecycle_state INTO org_state FROM public.organization o WHERE o.id=job_org;
  -- A wrong organization, a project job, an earlier cycle or a terminal job
  -- is a no-op, never an error: a late webhook must not fail its apply.
  IF job_org <> lifecycle_subscription_resumed.organization_id OR job_kind <> 'organization'
     OR job_state <> 'deleting.scheduled' OR org_state IS DISTINCT FROM 'deleting.scheduled'
     OR EXISTS (
       SELECT 1 FROM public.deletion_job n
       WHERE n.organization_id=job_org AND n.kind='organization' AND n.id<>lifecycle_subscription_resumed.deletion_job_id
         AND (n.requested_at,n.id)>(job_requested,lifecycle_subscription_resumed.deletion_job_id)
     ) THEN
    RETURN false;
  END IF;
  UPDATE public.deletion_job SET subscription_cancel_by_deletion=false
  WHERE id=lifecycle_subscription_resumed.deletion_job_id AND subscription_cancel_by_deletion;
  GET DIAGNOSTICS reset_rows = ROW_COUNT;
  RETURN reset_rows=1;
END
$function$;
GRANT EXECUTE ON FUNCTION public.lifecycle_subscription_resumed(uuid, uuid) TO cp_api;

CREATE OR REPLACE FUNCTION public.ledger_expire(before timestamptz) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp
AS $function$
DECLARE
  v_deleted_ledger bigint;
  v_deleted_adj bigint;
  v_deleted_gap bigint;
  v_deleted_credit bigint;
  v_nulled_orgs bigint;
  v_nulled_subscriptions bigint;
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

  -- The subscription's provider reference has the same term (K-35).
  UPDATE public.subscription s
  SET provider_ref = NULL
  WHERE s.provider_ref IS NOT NULL
    AND EXISTS (
      SELECT 1 FROM public.organization o
      WHERE o.id = s.organization_id AND o.lifecycle_state = 'deleted'
    )
    AND NOT EXISTS (
      SELECT 1 FROM public.usage_ledger ul WHERE ul.organization_id = s.organization_id
    )
    AND NOT EXISTS (
      SELECT 1 FROM public.usage_open uo WHERE uo.organization_id = s.organization_id
    )
    AND NOT EXISTS (
      SELECT 1 FROM public.usage_adjustment ua WHERE ua.organization_id = s.organization_id
    );
  GET DIAGNOSTICS v_nulled_subscriptions = ROW_COUNT;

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
      'nulled_provider_refs', v_nulled_orgs,
      'nulled_subscription_refs', v_nulled_subscriptions
    )
  );
END
$function$;

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
