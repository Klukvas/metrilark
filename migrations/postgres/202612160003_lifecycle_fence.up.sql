-- 4-06 S4: the ready lifecycle_fence and lifecycle_cancel_from_copy bodies
-- (owner and ACL of the stage-1 stubs unchanged) and the internal fence helper
-- that S6's break-glass fence shares (no EXECUTE for any role).
-- Lock order of every entry point: owner memberships (user_id), organization,
-- subscription (organization job only; the order of lifecycle_schedule and of
-- the 4-04 webhook apply), project, the deletion_job row (the same row lock as
-- lifecycle_cancel: whoever takes it first wins, ADR-0007 p. 11), affected
-- property_keys jobs (id), affected users (id, organization cancel only), then
-- the shared registry/lifecycle advisory lock right before the sequence.
-- Refusals (no side effects):
--   P0002 deletion job not found;
--   MLK01 invalid_lifecycle_state - not a project/organization job, the job or
--         its entity is not in deleting.scheduled;
--   MLK01 fence_not_due - purge_after is ahead or a cancel is pending;
--   MLK01 fence_held - an unconfirmed registry hold covers the entity;
--   22023 invalid/stale lifecycle event - cancel_from_copy without a number
--         newer than the job's last event.
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

-- Everything a fence changes once the caller holds the locks and has checked
-- the window: registry entry, states, revoked keys, recipients of the deleted
-- letter, covered property-key jobs, the immediate subscription cancel, audit.
CREATE FUNCTION public.lifecycle_fence_effects(job_id uuid, actor_kind text) RETURNS bigint
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
#variable_conflict use_column
DECLARE job record; seq bigint; reason text; sub_state text; sub_provider text; sub_ref text;
BEGIN
  IF session_user <> ALL (ARRAY['cp_deletion_runner', 'cp_operator_cli']::name[]) THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;
  IF lifecycle_fence_effects.actor_kind IS NULL OR lifecycle_fence_effects.actor_kind NOT IN ('system','operator') THEN
    RAISE EXCEPTION USING ERRCODE='22023', MESSAGE='invalid fence actor';
  END IF;
  SELECT j.id,j.kind,j.organization_id AS org,j.project_id,j.requested_by INTO job
  FROM public.deletion_job j WHERE j.id=lifecycle_fence_effects.job_id AND j.kind IN ('organization','project') AND j.state='deleting.scheduled';
  IF NOT FOUND THEN RAISE EXCEPTION USING ERRCODE='MLK01', MESSAGE='invalid_lifecycle_state'; END IF;
  reason := CASE WHEN job.kind='organization' THEN 'organization_deletion' ELSE 'project_deletion' END;
  -- The project or organization registry entry covers every key deletion of
  -- its projects (K-37, 0-28): those jobs end, locked before the registry lock.
  PERFORM k.id FROM public.deletion_job k WHERE k.kind='property_keys' AND k.organization_id=job.org
    AND (job.kind='organization' OR k.project_id=job.project_id) AND k.state NOT IN ('deleted','cancelled') ORDER BY k.id FOR UPDATE;
  -- Revoked, never erased: ingestion still knows the key and answers 410
  -- instead of 401 (ADR-0007 p. 9), so secret_hash stays.
  UPDATE public.backend_key SET revoked_at=now(),revoke_reason=reason WHERE revoked_at IS NULL AND environment_id IN (
    SELECT e.id FROM public.environment e JOIN public.project p ON p.id=e.project_id WHERE p.organization_id=job.org AND (job.kind='organization' OR p.id=job.project_id));
  UPDATE public.public_identifier SET revoked_at=now(),revoke_reason=reason WHERE revoked_at IS NULL AND environment_id IN (
    SELECT e.id FROM public.environment e JOIN public.project p ON p.id=e.project_id WHERE p.organization_id=job.org AND (job.kind='organization' OR p.id=job.project_id));
  -- One registry entry per job: the job id is the entry id.
  seq := public.deletion_registry_insert(job.id,job.kind,job.org,job.project_id,NULL,NULL,NULL);
  -- Memberships are gone by deleted: the fence fixes who gets that letter -
  -- the owners now and the initiator, only the owners for a system deletion
  -- (0-32, N3-14, ADR-0007 p. 12).
  UPDATE public.deletion_job SET state='deleting.fenced',fenced_at=now(),cancel_pending_at=NULL,
    notify_user_ids=(SELECT array_agg(DISTINCT r.user_id ORDER BY r.user_id) FROM (
      SELECT m.user_id FROM public.membership m WHERE m.organization_id=job.org AND m.role='owner'
      UNION ALL SELECT job.requested_by WHERE job.requested_by IS NOT NULL) r(user_id)),
    target_name=CASE WHEN job.kind='organization' THEN (SELECT o.name FROM public.organization o WHERE o.id=job.org)
      ELSE (SELECT p.name FROM public.project p WHERE p.id=job.project_id) END
  WHERE id=job.id;
  IF job.kind='organization' THEN
    UPDATE public.organization SET lifecycle_state='deleting.fenced',fenced_at=now() WHERE id=job.org;
  ELSE
    UPDATE public.project SET lifecycle_state='deleting.fenced',fenced_at=now() WHERE id=job.project_id;
  END IF;
  UPDATE public.deletion_job SET state='cancelled',last_error=NULL WHERE kind='property_keys' AND organization_id=job.org
    AND (job.kind='organization' OR project_id=job.project_id) AND state NOT IN ('deleted','cancelled');
  -- A live subscription ends now (ADR-0007 p. 6); the 4-04 outbox sends the
  -- call after COMMIT, one row per job.
  IF job.kind='organization' THEN
    SELECT s.state,s.provider,s.provider_ref INTO sub_state,sub_provider,sub_ref FROM public.subscription s WHERE s.organization_id=job.org;
    IF sub_state IN ('active','past_due') AND sub_provider IS NOT NULL AND sub_ref IS NOT NULL THEN
      INSERT INTO public.provider_outbox (organization_id,deletion_job_id,kind,provider,provider_ref)
      VALUES (job.org,job.id,'cancel_now',sub_provider,sub_ref)
      ON CONFLICT (deletion_job_id,kind) WHERE deletion_job_id IS NOT NULL DO NOTHING;
    END IF;
  END IF;
  INSERT INTO public.audit_event (organization_id,actor_kind,actor_user_id,action,target_type,target_id)
  VALUES (job.org,lifecycle_fence_effects.actor_kind,NULL,
    CASE WHEN job.kind='project' THEN 'project.deletion_fenced' ELSE 'organization.deletion_fenced' END,'deletion',job.id);
  RETURN seq;
END
$function$;
ALTER FUNCTION public.lifecycle_fence_effects(uuid, text) OWNER TO cp_owner;
REVOKE ALL ON FUNCTION public.lifecycle_fence_effects(uuid, text) FROM PUBLIC;

CREATE OR REPLACE FUNCTION public.lifecycle_fence(deletion_job_id uuid) RETURNS bigint
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
#variable_conflict use_column
DECLARE org uuid; job_kind text; job record; org_state text; project_state text;
BEGIN
  IF session_user <> ALL (ARRAY['cp_deletion_runner']::name[]) THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;
  SELECT j.organization_id,j.kind INTO org,job_kind FROM public.deletion_job j WHERE j.id=lifecycle_fence.deletion_job_id;
  IF NOT FOUND THEN RAISE EXCEPTION USING ERRCODE='P0002', MESSAGE='deletion job not found'; END IF;
  PERFORM 1 FROM public.membership m WHERE m.organization_id=org AND m.role='owner' ORDER BY m.user_id FOR UPDATE;
  SELECT o.lifecycle_state INTO org_state FROM public.organization o WHERE o.id=org FOR UPDATE;
  IF job_kind='organization' THEN
    PERFORM 1 FROM public.subscription s WHERE s.organization_id=org FOR UPDATE;
  END IF;
  SELECT p.lifecycle_state INTO project_state FROM public.project p
  WHERE p.id=(SELECT j.project_id FROM public.deletion_job j WHERE j.id=lifecycle_fence.deletion_job_id) FOR UPDATE;
  -- The same row lock as the cancel: a cancel that took it first wins.
  SELECT j.id,j.kind,j.project_id,j.state,j.purge_after,j.cancel_pending_at INTO job
  FROM public.deletion_job j WHERE j.id=lifecycle_fence.deletion_job_id FOR UPDATE;
  IF job.kind NOT IN ('organization','project') OR job.state <> 'deleting.scheduled'
     OR (CASE WHEN job.kind='organization' THEN org_state ELSE project_state END) IS DISTINCT FROM 'deleting.scheduled' THEN
    RAISE EXCEPTION USING ERRCODE='MLK01', MESSAGE='invalid_lifecycle_state';
  END IF;
  -- A failed cancel PUT never ends in a fence (ADR-0007 p. 11).
  IF job.purge_after > now() OR job.cancel_pending_at IS NOT NULL THEN
    RAISE EXCEPTION USING ERRCODE='MLK01', MESSAGE='fence_not_due';
  END IF;
  -- An unconfirmed copy entry waits for the operator's --confirm (ADR-0008 p. 7).
  IF EXISTS (SELECT 1 FROM public.registry_hold h WHERE h.organization_id=org AND h.kind IN ('organization','project')
      AND h.confirmed_at IS NULL AND h.voided_at IS NULL AND (job.kind='organization' OR h.kind='organization' OR h.project_id=job.project_id)) THEN
    RAISE EXCEPTION USING ERRCODE='MLK01', MESSAGE='fence_held';
  END IF;
  RETURN public.lifecycle_fence_effects(job.id,'system');
END
$function$;

CREATE OR REPLACE FUNCTION public.lifecycle_cancel_from_copy(deletion_job_id uuid, lifecycle_seq bigint, at timestamptz) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
#variable_conflict use_column
DECLARE org uuid; job record; sub_provider text; sub_ref text;
BEGIN
  IF session_user <> ALL (ARRAY['cp_deletion_runner']::name[]) THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;
  IF lifecycle_cancel_from_copy.lifecycle_seq IS NULL OR lifecycle_cancel_from_copy.lifecycle_seq < 1 OR lifecycle_cancel_from_copy.at IS NULL THEN
    RAISE EXCEPTION USING ERRCODE='22023', MESSAGE='invalid lifecycle event';
  END IF;
  SELECT j.organization_id INTO org FROM public.deletion_job j WHERE j.id=lifecycle_cancel_from_copy.deletion_job_id;
  IF NOT FOUND THEN RAISE EXCEPTION USING ERRCODE='P0002', MESSAGE='deletion job not found'; END IF;
  PERFORM 1 FROM public.membership m WHERE m.organization_id=org AND m.role='owner' ORDER BY m.user_id FOR UPDATE;
  PERFORM 1 FROM public.organization o WHERE o.id=org FOR UPDATE;
  PERFORM 1 FROM public.project p WHERE p.id=(SELECT j.project_id FROM public.deletion_job j WHERE j.id=lifecycle_cancel_from_copy.deletion_job_id) FOR UPDATE;
  SELECT j.id,j.kind,j.project_id,j.state,j.lifecycle_seq,j.requested_by,j.subscription_cancel_by_deletion INTO job
  FROM public.deletion_job j WHERE j.id=lifecycle_cancel_from_copy.deletion_job_id FOR UPDATE;
  -- The runner compares the copy every cycle: an applied cancel is a no-op.
  IF job.state='cancelled' AND job.lifecycle_seq=lifecycle_cancel_from_copy.lifecycle_seq THEN
    RETURN;
  END IF;
  IF job.kind NOT IN ('organization','project') OR job.state <> 'deleting.scheduled' THEN
    RAISE EXCEPTION USING ERRCODE='MLK01', MESSAGE='invalid_lifecycle_state';
  END IF;
  -- Only a cancel newer than the job's last event: PUT done, COMMIT lost.
  IF lifecycle_cancel_from_copy.lifecycle_seq <= job.lifecycle_seq THEN
    RAISE EXCEPTION USING ERRCODE='22023', MESSAGE='stale lifecycle event';
  END IF;
  IF job.kind='organization' THEN
    PERFORM u.id FROM public.user u WHERE u.id IN (SELECT m.user_id FROM public.membership m WHERE m.organization_id=org) ORDER BY u.id FOR NO KEY UPDATE;
  END IF;
  -- The lifecycle lock as in lifecycle_apply, but the number is the one the
  -- lost COMMIT burned, and the event is already in the copy: no outbox row.
  PERFORM pg_catalog.pg_advisory_xact_lock(1296389196::bigint);
  INSERT INTO public.lifecycle_event (lifecycle_seq,target_kind,target_id,deletion_job_id,event,at)
  VALUES (lifecycle_cancel_from_copy.lifecycle_seq,job.kind,COALESCE(job.project_id,org),job.id,'cancelled',lifecycle_cancel_from_copy.at);
  UPDATE public.deletion_job SET state='cancelled',lifecycle_seq=lifecycle_cancel_from_copy.lifecycle_seq,cancel_pending_at=NULL,last_error=NULL WHERE id=job.id;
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
  INSERT INTO public.audit_event (organization_id,actor_kind,actor_user_id,action,target_type,target_id)
  VALUES (org,'system',NULL,CASE WHEN job.kind='project' THEN 'project.deletion_cancelled' ELSE 'organization.deletion_cancelled' END,'deletion',job.id);
  -- Resume only what the deletion itself set (ADR-0007 p. 6, N3-13); the API
  -- cancel queues the same row, its lost COMMIT took that row with it.
  IF job.subscription_cancel_by_deletion THEN
    SELECT s.provider,s.provider_ref INTO sub_provider,sub_ref FROM public.subscription s WHERE s.organization_id=org;
    IF sub_provider IS NOT NULL AND sub_ref IS NOT NULL THEN
      INSERT INTO public.provider_outbox (organization_id,deletion_job_id,kind,provider,provider_ref)
      VALUES (org,job.id,'resume',sub_provider,sub_ref)
      ON CONFLICT (deletion_job_id,kind) WHERE deletion_job_id IS NOT NULL DO NOTHING;
    END IF;
  END IF;
END
$function$;

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
