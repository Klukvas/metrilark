-- Ticket 1-05 owns these bodies (data-model «Владельцы миграций»): the lifecycle
-- core, request/cancel/cancel_failed, and account deletion over one shared core.
-- Applied 0001-0005 stay unchanged; replaced entry points retain their ACLs.
-- Schedule/cancel lock owner memberships (user_id order), organization, project
-- and existing deletion_job rows, then affected users (id order, NO KEY UPDATE),
-- before lifecycle_apply takes the shared registry/lifecycle advisory lock.
-- NO KEY UPDATE coexists with outbox FK KEY SHARE locks. Account deletion locks
-- owner memberships of every organization the user belongs to (in any role)
-- by organization_id/user_id, then its own memberships in the same order,
-- organizations by id, then its user before the advisory lock; its letter is
-- inserted afterwards using the old address and application-computed budget HMAC.
-- Account lock acquisition retries whole subtransactions for at most one second:
-- a newly promoted, earlier-sorting owner cannot invert a stale owner snapshot.
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

CREATE OR REPLACE FUNCTION public.lifecycle_apply(target_kind text, target_id uuid, deletion_job_id uuid, event text, at timestamptz, purge_after timestamptz) RETURNS bigint
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
#variable_conflict use_column
DECLARE seq bigint; org uuid;
BEGIN
  IF session_user <> ALL (ARRAY['cp_api', 'cp_operator_cli', 'cp_deletion_runner', 'cp_failover']::name[]) THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;
  IF lifecycle_apply.event NOT IN ('scheduled','cancelled','deleted') OR lifecycle_apply.target_kind NOT IN ('project','organization','property_keys','user') THEN
    RAISE EXCEPTION USING ERRCODE='22023', MESSAGE='invalid lifecycle event';
  END IF;
  -- The same lock as registry_seq: COMMIT order equals lifecycle_seq order.
  PERFORM pg_catalog.pg_advisory_xact_lock(1296389196::bigint);
  seq := pg_catalog.nextval('public.lifecycle_seq'::regclass);
  IF lifecycle_apply.event='scheduled' THEN
    org := lifecycle_apply.target_id;
    IF lifecycle_apply.target_kind='project' THEN
      SELECT p.organization_id INTO org FROM public.project p WHERE p.id=lifecycle_apply.target_id;
    END IF;
    INSERT INTO public.deletion_job (id,kind,organization_id,project_id,state,lifecycle_seq,requested_at,purge_after)
    VALUES (lifecycle_apply.deletion_job_id,lifecycle_apply.target_kind,org,
      CASE WHEN lifecycle_apply.target_kind='project' THEN lifecycle_apply.target_id END,
      'deleting.scheduled',seq,lifecycle_apply.at,lifecycle_apply.purge_after);
  ELSIF lifecycle_apply.deletion_job_id IS NOT NULL THEN
    UPDATE public.deletion_job SET lifecycle_seq=seq WHERE id=lifecycle_apply.deletion_job_id;
  END IF;
  INSERT INTO public.lifecycle_event (lifecycle_seq,target_kind,target_id,deletion_job_id,event,at)
  VALUES (seq,lifecycle_apply.target_kind,lifecycle_apply.target_id,lifecycle_apply.deletion_job_id,lifecycle_apply.event,lifecycle_apply.at);
  -- `cancelled` reaches the copy synchronously before COMMIT (ADR-0007 п. 11).
  IF lifecycle_apply.event <> 'cancelled' THEN
    INSERT INTO public.registry_copy_outbox (lifecycle_seq) VALUES (seq);
  END IF;
  RETURN seq;
END
$function$;

-- Internal effects run only after schedule has locked every affected user.
CREATE FUNCTION public.lifecycle_schedule_effects(target_kind text, target_id uuid, org uuid, actor_user_id uuid, job uuid) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
#variable_conflict use_column
BEGIN
  IF session_user <> ALL (ARRAY['cp_api']::name[]) THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;
  UPDATE public.deletion_job SET requested_by=lifecycle_schedule_effects.actor_user_id WHERE id=lifecycle_schedule_effects.job;
  IF lifecycle_schedule_effects.target_kind='organization' THEN
    UPDATE public.organization SET lifecycle_state='deleting.scheduled',deletion_requested_at=now(),requested_by=lifecycle_schedule_effects.actor_user_id WHERE id=org;
    -- Reads close at once: every member's access version moves (ADR-0007 п. 2).
    UPDATE public.user SET authz_version=authz_version+1 WHERE id IN (SELECT m.user_id FROM public.membership m WHERE m.organization_id=org);
  ELSE
    UPDATE public.project SET lifecycle_state='deleting.scheduled',deletion_requested_at=now(),requested_by=lifecycle_schedule_effects.actor_user_id WHERE id=lifecycle_schedule_effects.target_id;
  END IF;
  -- Keys pause, never revoke, inside the window: cancel restores them.
  UPDATE public.backend_key SET suspended_at=now() WHERE suspended_at IS NULL AND revoked_at IS NULL AND environment_id IN (SELECT e.id FROM public.environment e JOIN public.project p ON p.id=e.project_id WHERE p.organization_id=org AND (lifecycle_schedule_effects.target_kind='organization' OR p.id=lifecycle_schedule_effects.target_id));
  UPDATE public.public_identifier SET suspended_at=now() WHERE suspended_at IS NULL AND revoked_at IS NULL AND environment_id IN (SELECT e.id FROM public.environment e JOIN public.project p ON p.id=e.project_id WHERE p.organization_id=org AND (lifecycle_schedule_effects.target_kind='organization' OR p.id=lifecycle_schedule_effects.target_id));
  -- Unsent letters of the entity stop, except the deletion letters themselves.
  UPDATE public.notification_outbox SET state='cancelled' WHERE organization_id=org AND (lifecycle_schedule_effects.target_kind='organization' OR project_id=lifecycle_schedule_effects.target_id) AND state IN ('pending','deferred','sending') AND kind NOT LIKE '%.deletion_%';
  INSERT INTO public.audit_event (organization_id,actor_kind,actor_user_id,action,target_type,target_id)
  VALUES (org,CASE WHEN lifecycle_schedule_effects.actor_user_id IS NULL THEN 'system' ELSE 'user' END,lifecycle_schedule_effects.actor_user_id,
    CASE WHEN lifecycle_schedule_effects.target_kind='project' THEN 'project.deletion_requested' WHEN lifecycle_schedule_effects.actor_user_id IS NULL THEN 'organization.auto_deletion_scheduled' ELSE 'organization.deletion_requested' END,
    'deletion',lifecycle_schedule_effects.job);
END
$function$;
ALTER FUNCTION public.lifecycle_schedule_effects(text, uuid, uuid, uuid, uuid) OWNER TO cp_owner;
REVOKE ALL ON FUNCTION public.lifecycle_schedule_effects(text, uuid, uuid, uuid, uuid) FROM PUBLIC;

CREATE OR REPLACE FUNCTION public.lifecycle_schedule(target_kind text, target_id uuid, actor_user_id uuid) RETURNS TABLE (deletion_job_id uuid, lifecycle_seq bigint, purge_after timestamptz)
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
#variable_conflict use_column
DECLARE org uuid; job uuid := uuidv7(); seq bigint; deadline timestamptz := now() + interval '7 days'; org_state text; project_state text := 'active'; actor_role text;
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
  IF lifecycle_schedule.target_kind='project' THEN
    SELECT p.lifecycle_state INTO project_state FROM public.project p WHERE p.id=lifecycle_schedule.target_id FOR UPDATE;
  END IF;
  IF lifecycle_schedule.actor_user_id IS NOT NULL THEN
    SELECT m.role INTO actor_role FROM public.membership m WHERE m.organization_id=org AND m.user_id=lifecycle_schedule.actor_user_id;
    IF actor_role IS NULL OR NOT (actor_role='owner' OR (actor_role='admin' AND lifecycle_schedule.target_kind='project')) THEN
      RAISE EXCEPTION USING ERRCODE='42501', MESSAGE='actor may not request this deletion';
    END IF;
  END IF;
  IF org_state <> 'active' OR project_state <> 'active' OR EXISTS (SELECT 1 FROM public.registry_hold h WHERE h.organization_id=org AND h.kind IN ('organization','project') AND h.confirmed_at IS NULL AND h.voided_at IS NULL AND (h.kind='organization' OR h.project_id=lifecycle_schedule.target_id)) THEN
    RAISE EXCEPTION USING ERRCODE='MLK01', MESSAGE='invalid_lifecycle_state';
  END IF;
  IF lifecycle_schedule.target_kind='organization' THEN
    PERFORM u.id FROM public.user u WHERE u.id IN (SELECT m.user_id FROM public.membership m WHERE m.organization_id=org) ORDER BY u.id FOR NO KEY UPDATE;
  END IF;
  seq := public.lifecycle_apply(lifecycle_schedule.target_kind,lifecycle_schedule.target_id,job,'scheduled',now(),deadline);
  PERFORM public.lifecycle_schedule_effects(lifecycle_schedule.target_kind,lifecycle_schedule.target_id,org,lifecycle_schedule.actor_user_id,job);
  RETURN QUERY SELECT job,seq,deadline;
END
$function$;

CREATE FUNCTION public.lifecycle_cancel_effects(org uuid, job_id uuid, job_kind text, project_id uuid, requested_by uuid, actor_user_id uuid) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
#variable_conflict use_column
BEGIN
  IF session_user <> ALL (ARRAY['cp_api']::name[]) THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;
  UPDATE public.deletion_job SET state='cancelled',cancel_pending_at=NULL,last_error=NULL WHERE id=lifecycle_cancel_effects.job_id;
  IF lifecycle_cancel_effects.job_kind='organization' THEN
    -- Cancelling an auto-deletion is also «keep data» (ADR-0004 п. 2а).
    UPDATE public.organization SET lifecycle_state='active',deletion_requested_at=NULL,requested_by=NULL,data_kept_at=CASE WHEN lifecycle_cancel_effects.requested_by IS NULL THEN now() ELSE data_kept_at END WHERE id=org;
    UPDATE public.user SET authz_version=authz_version+1 WHERE id IN (SELECT m.user_id FROM public.membership m WHERE m.organization_id=org);
  ELSE
    UPDATE public.project SET lifecycle_state='active',deletion_requested_at=NULL,requested_by=NULL WHERE id=lifecycle_cancel_effects.project_id;
  END IF;
  -- Keys of projects still under their own deletion stay paused.
  UPDATE public.backend_key SET suspended_at=NULL WHERE suspended_at IS NOT NULL AND revoked_at IS NULL AND environment_id IN (SELECT e.id FROM public.environment e JOIN public.project p ON p.id=e.project_id WHERE p.organization_id=org AND p.lifecycle_state='active' AND (lifecycle_cancel_effects.job_kind='organization' OR p.id=lifecycle_cancel_effects.project_id));
  UPDATE public.public_identifier SET suspended_at=NULL WHERE suspended_at IS NOT NULL AND revoked_at IS NULL AND environment_id IN (SELECT e.id FROM public.environment e JOIN public.project p ON p.id=e.project_id WHERE p.organization_id=org AND p.lifecycle_state='active' AND (lifecycle_cancel_effects.job_kind='organization' OR p.id=lifecycle_cancel_effects.project_id));
  INSERT INTO public.audit_event (organization_id,actor_kind,actor_user_id,action,target_type,target_id)
  VALUES (org,'user',lifecycle_cancel_effects.actor_user_id,CASE WHEN lifecycle_cancel_effects.job_kind='project' THEN 'project.deletion_cancelled' ELSE 'organization.deletion_cancelled' END,'deletion',lifecycle_cancel_effects.job_id);
END
$function$;
ALTER FUNCTION public.lifecycle_cancel_effects(uuid, uuid, text, uuid, uuid, uuid) OWNER TO cp_owner;
REVOKE ALL ON FUNCTION public.lifecycle_cancel_effects(uuid, uuid, text, uuid, uuid, uuid) FROM PUBLIC;

CREATE OR REPLACE FUNCTION public.lifecycle_cancel(deletion_job_id uuid, actor_user_id uuid) RETURNS bigint
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
#variable_conflict use_column
DECLARE org uuid; job record; seq bigint; actor_role text; org_state text;
BEGIN
  IF session_user <> ALL (ARRAY['cp_api']::name[]) THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;
  SELECT j.organization_id INTO org FROM public.deletion_job j WHERE j.id=lifecycle_cancel.deletion_job_id;
  IF NOT FOUND THEN RAISE EXCEPTION USING ERRCODE='P0002', MESSAGE='deletion job not found'; END IF;
  PERFORM 1 FROM public.membership m WHERE m.organization_id=org AND m.role='owner' ORDER BY m.user_id FOR UPDATE;
  SELECT o.lifecycle_state INTO org_state FROM public.organization o WHERE o.id=org FOR UPDATE;
  PERFORM 1 FROM public.project p WHERE p.id=(SELECT j.project_id FROM public.deletion_job j WHERE j.id=lifecycle_cancel.deletion_job_id) FOR UPDATE;
  -- The same row lock as the fence: whoever takes it first wins (ADR-0007 п. 11).
  SELECT j.id,j.kind,j.project_id,j.state,j.purge_after,j.requested_by INTO job FROM public.deletion_job j WHERE j.id=lifecycle_cancel.deletion_job_id FOR UPDATE;
  SELECT m.role INTO actor_role FROM public.membership m WHERE m.organization_id=org AND m.user_id=lifecycle_cancel.actor_user_id;
  IF job.kind NOT IN ('organization','project') OR actor_role IS NULL OR NOT (actor_role='owner' OR (actor_role='admin' AND job.kind='project')) THEN
    RAISE EXCEPTION USING ERRCODE='42501', MESSAGE='actor may not cancel this deletion';
  END IF;
  IF job.state IN ('cancelled','deleted') THEN
    RAISE EXCEPTION USING ERRCODE='MLK01', MESSAGE='invalid_lifecycle_state';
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
  seq := public.lifecycle_apply(job.kind,COALESCE(job.project_id,org),job.id,'cancelled',now(),NULL);
  PERFORM public.lifecycle_cancel_effects(org,job.id,job.kind,job.project_id,job.requested_by,lifecycle_cancel.actor_user_id);
  RETURN seq;
END
$function$;

CREATE OR REPLACE FUNCTION public.lifecycle_cancel_failed(deletion_job_id uuid, actor_user_id uuid) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
#variable_conflict use_column
DECLARE org uuid; job_state text; job_kind text; actor_role text;
BEGIN
  IF session_user <> ALL (ARRAY['cp_api']::name[]) THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;
  SELECT j.organization_id INTO org FROM public.deletion_job j WHERE j.id=lifecycle_cancel_failed.deletion_job_id;
  IF NOT FOUND THEN RAISE EXCEPTION USING ERRCODE='P0002', MESSAGE='deletion job not found'; END IF;
  PERFORM 1 FROM public.membership m WHERE m.organization_id=org AND m.role='owner' ORDER BY m.user_id FOR UPDATE;
  PERFORM 1 FROM public.organization o WHERE o.id=org FOR UPDATE;
  SELECT j.state,j.kind INTO job_state,job_kind FROM public.deletion_job j WHERE j.id=lifecycle_cancel_failed.deletion_job_id FOR UPDATE;
  SELECT m.role INTO actor_role FROM public.membership m WHERE m.organization_id=org AND m.user_id=lifecycle_cancel_failed.actor_user_id;
  IF actor_role IS NULL OR NOT (actor_role='owner' OR (actor_role='admin' AND job_kind='project')) THEN
    RAISE EXCEPTION USING ERRCODE='42501', MESSAGE='actor may not cancel this deletion';
  END IF;
  -- A cancel that could not reach the copy never lets the fence through: the
  -- fence waits at least 72 h and refuses while cancel_pending_at is set.
  IF job_state='deleting.scheduled' THEN
    UPDATE public.deletion_job SET cancel_pending_at=now(),purge_after=greatest(purge_after,now()+interval '72 hours') WHERE id=lifecycle_cancel_failed.deletion_job_id;
  END IF;
END
$function$;

CREATE FUNCTION public.account_delete_guard(user_id uuid, reapply boolean) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
#variable_conflict use_column
DECLARE uid uuid := account_delete_guard.user_id; sole uuid[]; deadline timestamptz := clock_timestamp()+interval '1 second';
BEGIN
  IF session_user <> ALL (ARRAY['cp_api', 'cp_failover']::name[]) THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;
  LOOP
    IF clock_timestamp()>=deadline THEN
      RAISE EXCEPTION USING ERRCODE='55P03', MESSAGE='account deletion lock acquisition timed out';
    END IF;
    BEGIN
      -- Include owners where uid is still a viewer, then uid's own rows. A
      -- busy row releases this entire attempt, including earlier owner locks.
      PERFORM 1 FROM public.membership m WHERE m.role='owner' AND m.organization_id IN (SELECT x.organization_id FROM public.membership x WHERE x.user_id=uid) ORDER BY m.organization_id,m.user_id FOR UPDATE NOWAIT;
      PERFORM 1 FROM public.membership m WHERE m.user_id=uid ORDER BY m.organization_id,m.user_id FOR UPDATE NOWAIT;
      PERFORM 1 FROM public.organization o WHERE o.id IN (SELECT x.organization_id FROM public.membership x WHERE x.user_id=uid) ORDER BY o.id FOR UPDATE NOWAIT;
      EXIT;
    EXCEPTION WHEN lock_not_available THEN
      IF clock_timestamp()>=deadline THEN RAISE; END IF;
    END;
    PERFORM pg_catalog.pg_sleep(least(0.01,greatest(0,extract(epoch FROM deadline-clock_timestamp()))));
  END LOOP;
  -- Re-read roles after any concurrent ownership transfer releases its locks.
  IF NOT account_delete_guard.reapply THEN
    SELECT array_agg(o.id ORDER BY o.id) INTO sole FROM public.organization o
    WHERE o.lifecycle_state IN ('active','deleting.scheduled')
      AND EXISTS (SELECT 1 FROM public.membership m WHERE m.organization_id=o.id AND m.user_id=uid AND m.role='owner')
      AND NOT EXISTS (SELECT 1 FROM public.membership m WHERE m.organization_id=o.id AND m.user_id<>uid AND m.role='owner');
    IF sole IS NOT NULL THEN
      -- Identifiers only: the API answers them in details.organizations.
      RAISE EXCEPTION USING ERRCODE='MLK03', MESSAGE='sole_owner '||array_to_string(sole[1:10],',');
    END IF;
  END IF;
END
$function$;
ALTER FUNCTION public.account_delete_guard(uuid, boolean) OWNER TO cp_owner;
REVOKE ALL ON FUNCTION public.account_delete_guard(uuid, boolean) FROM PUBLIC;

CREATE FUNCTION public.account_delete_core(user_id uuid, reapply boolean) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
#variable_conflict use_column
DECLARE uid uuid := account_delete_core.user_id; user_state text;
BEGIN
  IF session_user <> ALL (ARRAY['cp_api', 'cp_failover']::name[]) THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;
  PERFORM public.account_delete_guard(uid,account_delete_core.reapply);
  WITH gone AS (DELETE FROM public.membership WHERE user_id=uid RETURNING organization_id)
  INSERT INTO public.audit_event (organization_id,actor_kind,actor_user_id,action,target_type,target_id,details)
  SELECT organization_id,'user',uid,'member.removed','user',uid,'{"reason":"account_deleted"}'::jsonb FROM gone;
  SELECT u.state INTO user_state FROM public.user u WHERE u.id=uid FOR UPDATE;
  IF NOT FOUND THEN RAISE EXCEPTION USING ERRCODE='P0002', MESSAGE='user not found'; END IF;
  IF user_state='deleted' AND NOT account_delete_core.reapply THEN RETURN; END IF;
  UPDATE public.user SET email=NULL,email_canonical=NULL,name=NULL,state='deleted',deleted_at=COALESCE(deleted_at,now()),failed_streak=0,authz_version=authz_version+1 WHERE id=uid;
  DELETE FROM public.authenticator WHERE user_id=uid;
  DELETE FROM public.auth_session WHERE user_id=uid;
  DELETE FROM public.one_time_token WHERE user_id=uid;
  DELETE FROM public.account_event WHERE user_id=uid;
  -- The caller captures the old address before this function and inserts the
  -- account.deleted letter afterwards, avoiding an early user FK KEY SHARE lock.
  UPDATE public.notification_outbox SET state='cancelled' WHERE user_id=uid AND state IN ('pending','deferred','sending') AND (account_delete_core.reapply OR kind<>'account.deleted');
  -- Keys go without being read; unfinished jobs fail, a ready one expires (N3-20, N3-21).
  UPDATE public.export SET enc_identity=NULL,
    error_code=CASE WHEN state IN ('queued','running') THEN 'account_deleted' ELSE error_code END,
    finished_at=CASE WHEN state IN ('queued','running') THEN now() ELSE finished_at END,
    state=CASE WHEN state IN ('queued','running') THEN 'failed' WHEN state='ready' THEN 'expired' ELSE state END
  WHERE requested_by=uid;
  IF NOT account_delete_core.reapply THEN
    PERFORM public.deletion_registry_insert(uuidv7(),'user',NULL,NULL,uid,NULL,NULL);
    PERFORM public.lifecycle_apply('user',uid,NULL,'deleted',now(),NULL);
  END IF;
END
$function$;
ALTER FUNCTION public.account_delete_core(uuid, boolean) OWNER TO cp_owner;
REVOKE ALL ON FUNCTION public.account_delete_core(uuid, boolean) FROM PUBLIC;

CREATE OR REPLACE FUNCTION public.account_delete_request(user_id uuid) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
BEGIN
  IF session_user <> ALL (ARRAY['cp_api']::name[]) THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;
  PERFORM public.account_delete_core(account_delete_request.user_id, false);
END
$function$;

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
