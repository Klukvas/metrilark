-- 1-06: fix 0006's schedule/account outbox lock inversion without changing
-- the cancellation predicate. Applied 0001-0009 remain immutable.
-- Schedule order: owner memberships (user_id), organization, project (if any),
-- affected users (id, NO KEY UPDATE, organization only), then affected outbox
-- rows (id, FOR UPDATE) and their cancellation, BEFORE lifecycle_apply takes
-- the shared registry/lifecycle advisory lock 1296389196 and allocates a seq.
-- Effects afterwards update the new job, entity, users, keys, and audit only.
-- Unlike 0006, no outbox write remains after acquiring the advisory lock.
-- Account deletion's existing order is owner memberships of all joined orgs
-- (organization_id/user_id), its own memberships, organizations (id), its user
-- and auth rows, outbox (now explicitly ordered by id), exports, then the same
-- advisory lock. Both callers prelock mail in id order before their unchanged
-- cancellation UPDATE, preventing a multirow heap-order cycle. Former members
-- share only mail/exports with scheduling; mail must precede the advisory lock.
-- 0009 likewise finishes affected exports before that lock. No shared
-- outbox/export lock is acquired in the reverse order by these entry points.
-- lifecycle_cancel/effects already lock owners, organization, project, job,
-- and affected users before lifecycle_apply; they never access outbox, so the
-- reported outbox inversion does not occur there and their bodies stay intact.
-- CREATE OR REPLACE as cp_owner preserves signatures, owner and existing ACLs.
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

CREATE OR REPLACE FUNCTION public.lifecycle_schedule_effects(target_kind text, target_id uuid, org uuid, actor_user_id uuid, job uuid) RETURNS void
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
  INSERT INTO public.audit_event (organization_id,actor_kind,actor_user_id,action,target_type,target_id)
  VALUES (org,CASE WHEN lifecycle_schedule_effects.actor_user_id IS NULL THEN 'system' ELSE 'user' END,lifecycle_schedule_effects.actor_user_id,
    CASE WHEN lifecycle_schedule_effects.target_kind='project' THEN 'project.deletion_requested' WHEN lifecycle_schedule_effects.actor_user_id IS NULL THEN 'organization.auto_deletion_scheduled' ELSE 'organization.deletion_requested' END,
    'deletion',lifecycle_schedule_effects.job);
END
$function$;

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
  -- Match account_delete_core: finish affected outbox writes before taking
  -- the shared registry/lifecycle lock, including rows visible at UPDATE time.
  PERFORM n.id FROM public.notification_outbox n WHERE n.organization_id=org AND (lifecycle_schedule.target_kind='organization' OR n.project_id=lifecycle_schedule.target_id) AND n.state IN ('pending','deferred','sending') AND n.kind NOT LIKE '%.deletion_%' ORDER BY n.id FOR UPDATE;
  -- Unsent letters of the entity stop, except the deletion letters themselves.
  UPDATE public.notification_outbox SET state='cancelled' WHERE organization_id=org AND (lifecycle_schedule.target_kind='organization' OR project_id=lifecycle_schedule.target_id) AND state IN ('pending','deferred','sending') AND kind NOT LIKE '%.deletion_%';
  seq := public.lifecycle_apply(lifecycle_schedule.target_kind,lifecycle_schedule.target_id,job,'scheduled',now(),deadline);
  PERFORM public.lifecycle_schedule_effects(lifecycle_schedule.target_kind,lifecycle_schedule.target_id,org,lifecycle_schedule.actor_user_id,job);
  RETURN QUERY SELECT job,seq,deadline;
END
$function$;

CREATE OR REPLACE FUNCTION public.account_delete_core(user_id uuid, reapply boolean) RETURNS void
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
  -- Use the same id order as lifecycle_schedule even when heap/index order
  -- differs; an unordered multirow UPDATE could otherwise form a row cycle.
  PERFORM n.id FROM public.notification_outbox n WHERE n.user_id=uid AND n.state IN ('pending','deferred','sending') AND (account_delete_core.reapply OR n.kind<>'account.deleted') ORDER BY n.id FOR UPDATE;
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

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
