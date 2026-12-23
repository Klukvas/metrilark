-- 4-06 S6: the ready lifecycle_cancel_operator and lifecycle_fence_break_glass
-- bodies (owner and ACL of the stage-1 stubs unchanged). The break-glass
-- fence shares S4's internal lifecycle_fence_effects, so the recipients of the
-- deleted letter and the cancel_now provider row come from one code path.
-- Lock order as S4: owner memberships (user_id), organization, subscription
-- (organization job of the break-glass fence only), project, the deletion_job
-- row, affected users (id, organization cancel only), then the shared
-- registry/lifecycle advisory lock right before the sequence.
-- Refusals (no side effects):
--   22023 operator reason required / request_ref required / invalid target;
--   P0002 deletion job not found / lifecycle target not found;
--   MLK01 invalid_lifecycle_state - not a project/organization job, a deleted
--         job, an entity out of step with its job, or no deletion requested;
--   MLK02 deletion_not_cancellable - the cancel window is over or fenced;
--   MLK01 fence_not_due - a cancel is pending (its PUT failed);
--   MLK01 fence_held - an unconfirmed registry hold covers the entity.
-- Repeats have no effect: a cancelled job returns its lifecycle_seq, a fenced
-- one its registry_seq.
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

CREATE OR REPLACE FUNCTION public.lifecycle_cancel_operator(deletion_job_id uuid, reason text) RETURNS bigint
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
#variable_conflict use_column
DECLARE org uuid; job record; seq bigint; org_state text; sub_provider text; sub_ref text;
BEGIN
  IF session_user <> ALL (ARRAY['cp_operator_cli']::name[]) THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;
  IF lifecycle_cancel_operator.reason IS NULL OR length(btrim(lifecycle_cancel_operator.reason)) < 1 OR length(lifecycle_cancel_operator.reason) > 256 THEN
    RAISE EXCEPTION USING ERRCODE='22023', MESSAGE='operator reason required';
  END IF;
  SELECT j.organization_id INTO org FROM public.deletion_job j WHERE j.id=lifecycle_cancel_operator.deletion_job_id;
  IF NOT FOUND THEN RAISE EXCEPTION USING ERRCODE='P0002', MESSAGE='deletion job not found'; END IF;
  PERFORM 1 FROM public.membership m WHERE m.organization_id=org AND m.role='owner' ORDER BY m.user_id FOR UPDATE;
  SELECT o.lifecycle_state INTO org_state FROM public.organization o WHERE o.id=org FOR UPDATE;
  PERFORM 1 FROM public.project p WHERE p.id=(SELECT j.project_id FROM public.deletion_job j WHERE j.id=lifecycle_cancel_operator.deletion_job_id) FOR UPDATE;
  -- The same row lock as the fence: whoever takes it first wins (ADR-0007 p. 11).
  SELECT j.id,j.kind,j.project_id,j.state,j.purge_after,j.lifecycle_seq,j.requested_by,j.subscription_cancel_by_deletion INTO job
  FROM public.deletion_job j WHERE j.id=lifecycle_cancel_operator.deletion_job_id FOR UPDATE;
  IF job.kind NOT IN ('organization','project') OR job.state='deleted' THEN
    RAISE EXCEPTION USING ERRCODE='MLK01', MESSAGE='invalid_lifecycle_state';
  END IF;
  -- A repeated CLI call finds its own cancel: no second event, audit or resume.
  IF job.state='cancelled' THEN
    RETURN job.lifecycle_seq;
  END IF;
  IF job.state <> 'deleting.scheduled' OR job.purge_after <= now() THEN
    RAISE EXCEPTION USING ERRCODE='MLK02', MESSAGE='deletion_not_cancellable';
  END IF;
  IF job.kind='project' AND org_state <> 'active' THEN
    RAISE EXCEPTION USING ERRCODE='MLK01', MESSAGE='invalid_lifecycle_state';
  END IF;
  IF job.kind='organization' THEN
    PERFORM u.id FROM public.user u WHERE u.id IN (SELECT m.user_id FROM public.membership m WHERE m.organization_id=org) ORDER BY u.id FOR NO KEY UPDATE;
  END IF;
  -- The CLI writes the cancelled object to the copy before COMMIT, as the API does.
  seq := public.lifecycle_apply(job.kind,COALESCE(job.project_id,org),job.id,'cancelled',now(),NULL);
  UPDATE public.deletion_job SET state='cancelled',cancel_pending_at=NULL,last_error=NULL WHERE id=job.id;
  IF job.kind='organization' THEN
    -- Cancelling an auto-deletion is also «keep data» (ADR-0004 p. 2a).
    UPDATE public.organization SET lifecycle_state='active',deletion_requested_at=NULL,requested_by=NULL,
      data_kept_at=CASE WHEN job.requested_by IS NULL THEN now() ELSE data_kept_at END WHERE id=org;
    UPDATE public.user SET authz_version=authz_version+1 WHERE id IN (SELECT m.user_id FROM public.membership m WHERE m.organization_id=org);
  ELSE
    UPDATE public.project SET lifecycle_state='active',deletion_requested_at=NULL,requested_by=NULL WHERE id=job.project_id;
  END IF;
  -- Keys of projects still under their own deletion stay paused.
  UPDATE public.backend_key SET suspended_at=NULL WHERE suspended_at IS NOT NULL AND revoked_at IS NULL AND environment_id IN (
    SELECT e.id FROM public.environment e JOIN public.project p ON p.id=e.project_id WHERE p.organization_id=org AND p.lifecycle_state='active' AND (job.kind='organization' OR p.id=job.project_id));
  UPDATE public.public_identifier SET suspended_at=NULL WHERE suspended_at IS NOT NULL AND revoked_at IS NULL AND environment_id IN (
    SELECT e.id FROM public.environment e JOIN public.project p ON p.id=e.project_id WHERE p.organization_id=org AND p.lifecycle_state='active' AND (job.kind='organization' OR p.id=job.project_id));
  INSERT INTO public.operator_event (actor_kind,target_type,target_id,action,details)
  VALUES ('operator','deletion',job.id,'lifecycle.cancel',
    jsonb_build_object('reason',lifecycle_cancel_operator.reason,'organization_id',org,'kind',job.kind,'lifecycle_seq',seq));
  -- An operator action on an organization is repeated in its own audit.
  INSERT INTO public.audit_event (organization_id,actor_kind,actor_user_id,action,target_type,target_id)
  VALUES (org,'operator',NULL,'operator.deletion_cancelled','deletion',job.id);
  -- Resume only what the deletion itself set (ADR-0007 p. 6, N3-13).
  IF job.subscription_cancel_by_deletion THEN
    SELECT s.provider,s.provider_ref INTO sub_provider,sub_ref FROM public.subscription s WHERE s.organization_id=org;
    IF sub_provider IS NOT NULL AND sub_ref IS NOT NULL THEN
      INSERT INTO public.provider_outbox (organization_id,deletion_job_id,kind,provider,provider_ref)
      VALUES (org,job.id,'resume',sub_provider,sub_ref)
      ON CONFLICT (deletion_job_id,kind) WHERE deletion_job_id IS NOT NULL DO NOTHING;
    END IF;
  END IF;
  RETURN seq;
END
$function$;

CREATE OR REPLACE FUNCTION public.lifecycle_fence_break_glass(target_kind text, target_id uuid, request_ref text) RETURNS bigint
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
#variable_conflict use_column
DECLARE org uuid; job record; org_state text; project_state text; fenced bigint;
BEGIN
  IF session_user <> ALL (ARRAY['cp_operator_cli']::name[]) THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;
  IF lifecycle_fence_break_glass.target_kind IS NULL OR lifecycle_fence_break_glass.target_kind NOT IN ('organization','project') THEN
    RAISE EXCEPTION USING ERRCODE='22023', MESSAGE='invalid lifecycle target';
  END IF;
  -- Only on the owner's written request (ADR-0007 p. 3).
  IF lifecycle_fence_break_glass.request_ref IS NULL OR length(btrim(lifecycle_fence_break_glass.request_ref)) < 1 OR length(lifecycle_fence_break_glass.request_ref) > 256 THEN
    RAISE EXCEPTION USING ERRCODE='22023', MESSAGE='request_ref required';
  END IF;
  org := lifecycle_fence_break_glass.target_id;
  IF lifecycle_fence_break_glass.target_kind='project' THEN
    SELECT p.organization_id INTO org FROM public.project p WHERE p.id=lifecycle_fence_break_glass.target_id;
  END IF;
  PERFORM 1 FROM public.membership m WHERE m.organization_id=org AND m.role='owner' ORDER BY m.user_id FOR UPDATE;
  SELECT o.lifecycle_state INTO org_state FROM public.organization o WHERE o.id=org FOR UPDATE;
  IF NOT FOUND THEN RAISE EXCEPTION USING ERRCODE='P0002', MESSAGE='lifecycle target not found'; END IF;
  IF lifecycle_fence_break_glass.target_kind='organization' THEN
    PERFORM 1 FROM public.subscription s WHERE s.organization_id=org FOR UPDATE;
  ELSE
    SELECT p.lifecycle_state INTO project_state FROM public.project p WHERE p.id=lifecycle_fence_break_glass.target_id FOR UPDATE;
  END IF;
  -- The requested deletion skips its window; nothing requested, nothing to fence.
  SELECT j.id,j.kind,j.project_id,j.state,j.cancel_pending_at INTO job FROM public.deletion_job j
  WHERE j.organization_id=org AND j.kind=lifecycle_fence_break_glass.target_kind
    AND (lifecycle_fence_break_glass.target_kind='organization' OR j.project_id=lifecycle_fence_break_glass.target_id)
    AND j.state NOT IN ('deleted','cancelled')
  FOR UPDATE;
  IF NOT FOUND THEN
    RAISE EXCEPTION USING ERRCODE='MLK01', MESSAGE='invalid_lifecycle_state';
  END IF;
  IF job.state IN ('deleting.fenced','deleting.purging','deleting.verifying') THEN
    SELECT r.registry_seq INTO fenced FROM public.deletion_registry r WHERE r.id=job.id;
    RETURN fenced;
  END IF;
  IF (CASE WHEN job.kind='organization' THEN org_state ELSE project_state END) IS DISTINCT FROM 'deleting.scheduled' THEN
    RAISE EXCEPTION USING ERRCODE='MLK01', MESSAGE='invalid_lifecycle_state';
  END IF;
  -- A failed cancel PUT never ends in a fence (ADR-0007 p. 11).
  IF job.cancel_pending_at IS NOT NULL THEN
    RAISE EXCEPTION USING ERRCODE='MLK01', MESSAGE='fence_not_due';
  END IF;
  IF EXISTS (SELECT 1 FROM public.registry_hold h WHERE h.organization_id=org AND h.kind IN ('organization','project')
      AND h.confirmed_at IS NULL AND h.voided_at IS NULL AND (job.kind='organization' OR h.kind='organization' OR h.project_id=job.project_id)) THEN
    RAISE EXCEPTION USING ERRCODE='MLK01', MESSAGE='fence_held';
  END IF;
  -- The window ends now: the API shows purge_after as cancellable_until.
  UPDATE public.deletion_job SET purge_after=now() WHERE id=job.id AND purge_after>now();
  INSERT INTO public.operator_event (actor_kind,target_type,target_id,action,details)
  VALUES ('operator','deletion',job.id,'deletion.break_glass',
    jsonb_build_object('request_ref',lifecycle_fence_break_glass.request_ref,'organization_id',org,'kind',job.kind));
  INSERT INTO public.audit_event (organization_id,actor_kind,actor_user_id,action,target_type,target_id)
  VALUES (org,'operator',NULL,'operator.break_glass_deletion','deletion',job.id);
  RETURN public.lifecycle_fence_effects(job.id,'operator');
END
$function$;

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
