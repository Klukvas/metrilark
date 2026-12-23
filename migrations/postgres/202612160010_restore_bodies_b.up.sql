-- 4-07 S6: ready bodies of deletion_registry_restore and
-- lifecycle_reconcile_apply (owner, DEFINER, search_path, session_user guard
-- and the S3 EXECUTE unchanged), and the new registry_orphan_insert
-- (4-06 D-11, owner approval R-4) with EXECUTE for cp_failover only.
-- Lock order, as the lifecycle functions: owner memberships, organization,
-- project, the deletion_job row, then the shared registry/lifecycle advisory
-- lock right before any number is taken or written.
--   deletion_registry_restore - a copy entry with its own registry_seq; the
--     same entry again is a repeat, another entry under the number 23505.
--     The entity moves to deleting.fenced (never back), keys are revoked, a
--     user is anonymised again, a property key gets its deletion job. Both
--     sequences end at or above lower_bound and above the entry; every call
--     is a registry.reconcile operator event (K-26).
--   lifecycle_reconcile_apply - a copy event with its own lifecycle_seq. It
--     changes state only when its number is above the job's (never by time,
--     never down); a lost job comes back. A job left in deleting.scheduled
--     gets purge_after >= now() + 72 h and one letter per owner (ADR-0007
--     p. 11 steps 2 and 4).
--   registry_orphan_insert - a project still unknown 7 days after the last
--     registry.reconcile gets a project registry entry (ADR-0007 p. 4).
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

CREATE OR REPLACE FUNCTION public.deletion_registry_restore(entry jsonb, lower_bound bigint) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
DECLARE seq bigint; entry_id uuid; entry_kind text; entry_org uuid; entry_project uuid; entry_user uuid;
  generation bigint; entry_key text; fenced timestamptz; taken uuid; inserted boolean := false;
  entity_state text; reason text; job record;
BEGIN
  IF session_user <> ALL (ARRAY['cp_failover']::name[]) THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;
  IF deletion_registry_restore.entry IS NULL OR jsonb_typeof(deletion_registry_restore.entry)<>'object'
     OR deletion_registry_restore.lower_bound IS NULL OR deletion_registry_restore.lower_bound<1
     OR EXISTS (SELECT 1 FROM jsonb_object_keys(deletion_registry_restore.entry) k WHERE k NOT IN
       ('registry_seq','id','kind','organization_id','project_id','user_id','up_to_generation','key_name','fenced_at')) THEN
    RAISE EXCEPTION USING ERRCODE='22023', MESSAGE='invalid registry entry';
  END IF;
  BEGIN
    seq := (deletion_registry_restore.entry->>'registry_seq')::bigint;
    entry_id := (deletion_registry_restore.entry->>'id')::uuid;
    entry_kind := deletion_registry_restore.entry->>'kind';
    entry_org := (deletion_registry_restore.entry->>'organization_id')::uuid;
    entry_project := (deletion_registry_restore.entry->>'project_id')::uuid;
    entry_user := (deletion_registry_restore.entry->>'user_id')::uuid;
    generation := (deletion_registry_restore.entry->>'up_to_generation')::bigint;
    entry_key := deletion_registry_restore.entry->>'key_name';
    fenced := (deletion_registry_restore.entry->>'fenced_at')::timestamptz;
  EXCEPTION WHEN data_exception THEN
    RAISE EXCEPTION USING ERRCODE='22023', MESSAGE='invalid registry entry';
  END;
  IF seq IS NULL OR seq<1 OR entry_id IS NULL OR fenced IS NULL
     OR entry_kind IS NULL OR entry_kind NOT IN ('project','organization','property_key','user') THEN
    RAISE EXCEPTION USING ERRCODE='22023', MESSAGE='invalid registry entry';
  END IF;
  -- The entity first, in the lifecycle lock order; account_delete_core takes
  -- the account's own locks.
  IF entry_kind='user' THEN
    IF EXISTS (SELECT 1 FROM public.user u WHERE u.id=entry_user) THEN
      PERFORM public.account_delete_core(entry_user,true);
    END IF;
  ELSE
    PERFORM 1 FROM public.membership m WHERE m.organization_id=entry_org AND m.role='owner' ORDER BY m.user_id FOR UPDATE;
    SELECT o.lifecycle_state INTO entity_state FROM public.organization o WHERE o.id=entry_org FOR UPDATE;
    IF entry_kind<>'organization' THEN
      SELECT p.lifecycle_state INTO entity_state FROM public.project p WHERE p.id=entry_project AND p.organization_id=entry_org FOR UPDATE;
    END IF;
    SELECT j.id,j.state,j.requested_by INTO job FROM public.deletion_job j WHERE j.id=entry_id FOR UPDATE;
  END IF;
  IF entry_kind IN ('project','organization') AND entity_state IS NOT NULL THEN
    reason := entry_kind||'_deletion';
    -- Revoked, never erased: ingestion answers 410 rather than 401 (ADR-0007 p. 9).
    UPDATE public.backend_key SET revoked_at=now(),revoke_reason=reason WHERE revoked_at IS NULL AND environment_id IN (
      SELECT e.id FROM public.environment e JOIN public.project p ON p.id=e.project_id WHERE p.organization_id=entry_org AND (entry_kind='organization' OR p.id=entry_project));
    UPDATE public.public_identifier SET revoked_at=now(),revoke_reason=reason WHERE revoked_at IS NULL AND environment_id IN (
      SELECT e.id FROM public.environment e JOIN public.project p ON p.id=e.project_id WHERE p.organization_id=entry_org AND (entry_kind='organization' OR p.id=entry_project));
    IF entity_state IN ('active','deleting.scheduled') THEN
      IF entry_kind='organization' THEN
        UPDATE public.organization SET lifecycle_state='deleting.fenced',fenced_at=fenced WHERE id=entry_org;
        -- Reads close at once if the restored base still had it active.
        UPDATE public.user SET authz_version=authz_version+1 WHERE id IN (SELECT m.user_id FROM public.membership m WHERE m.organization_id=entry_org);
      ELSE
        UPDATE public.project SET lifecycle_state='deleting.fenced',fenced_at=fenced WHERE id=entry_project;
      END IF;
    END IF;
    -- The entry id is the job id (lifecycle_fence): the job follows the entity,
    -- with the deleted-letter recipients the fence would have fixed.
    IF job.state='deleting.scheduled' THEN
      UPDATE public.deletion_job SET state='deleting.fenced',fenced_at=fenced,cancel_pending_at=NULL,
        notify_user_ids=(SELECT array_agg(DISTINCT r.user_id ORDER BY r.user_id) FROM (
          SELECT m.user_id FROM public.membership m WHERE m.organization_id=entry_org AND m.role='owner'
          UNION ALL SELECT job.requested_by WHERE job.requested_by IS NOT NULL) r(user_id)),
        target_name=CASE WHEN entry_kind='organization' THEN (SELECT o.name FROM public.organization o WHERE o.id=entry_org)
          ELSE (SELECT p.name FROM public.project p WHERE p.id=entry_project) END
      WHERE id=job.id;
    END IF;
    UPDATE public.deletion_job SET state='cancelled',last_error=NULL WHERE kind='property_keys' AND organization_id=entry_org
      AND (entry_kind='organization' OR project_id=entry_project) AND state NOT IN ('deleted','cancelled');
  ELSIF entry_kind='property_key' AND entity_state IS NOT NULL THEN
    UPDATE public.project_settings SET deleted_property_keys=(
      SELECT array_agg(DISTINCT k ORDER BY k) FROM unnest(deleted_property_keys||ARRAY[entry_key]) k)
    WHERE project_id=entry_project;
    INSERT INTO public.property_key_registry (project_id,key,status,first_seen_on,last_seen_on)
    VALUES (entry_project,entry_key,'deleted',current_date,current_date)
    ON CONFLICT (project_id,key) DO UPDATE SET status='deleted';
  END IF;
  PERFORM pg_catalog.pg_advisory_xact_lock(1296389196::bigint);
  SELECT r.id INTO taken FROM public.deletion_registry r WHERE r.registry_seq=seq;
  IF FOUND AND taken<>entry_id THEN
    RAISE EXCEPTION USING ERRCODE='23505', MESSAGE='registry_seq taken by another entry';
  END IF;
  IF NOT FOUND THEN
    IF EXISTS (SELECT 1 FROM public.deletion_registry r WHERE r.id=entry_id) THEN
      RAISE EXCEPTION USING ERRCODE='23505', MESSAGE='registry entry stored under another registry_seq';
    END IF;
    -- Already in the copy: no registry_copy_outbox row.
    INSERT INTO public.deletion_registry (registry_seq,id,kind,organization_id,project_id,user_id,up_to_generation,key_name,fenced_at)
    VALUES (seq,entry_id,entry_kind,entry_org,entry_project,entry_user,generation,entry_key,fenced);
    inserted := true;
  END IF;
  -- A key deletion is an ordinary job (data model, registry_hold --confirm).
  IF entry_kind='property_key' AND entity_state IS NOT NULL AND NOT EXISTS (
      SELECT 1 FROM public.deletion_job j WHERE j.kind='property_keys' AND j.project_id=entry_project
        AND j.state<>'cancelled' AND entry_key=ANY(j.property_keys)) THEN
    INSERT INTO public.deletion_job (id,kind,organization_id,project_id,property_keys,state,lifecycle_seq,purge_after,fenced_at)
    VALUES (uuidv7(),'property_keys',entry_org,entry_project,ARRAY[entry_key],'deleting.fenced',
      pg_catalog.nextval('public.lifecycle_seq'::regclass),now(),now());
  END IF;
  -- Numbers burnt before the restore are never handed out again.
  PERFORM pg_catalog.setval('public.deletion_registry_seq'::regclass,
    greatest(deletion_registry_restore.lower_bound-1,seq,(SELECT s.last_value FROM public.deletion_registry_seq s)),true);
  PERFORM pg_catalog.setval('public.lifecycle_seq'::regclass,
    greatest(deletion_registry_restore.lower_bound-1,(SELECT s.last_value FROM public.lifecycle_seq s)),true);
  INSERT INTO public.operator_event (actor_kind,target_type,target_id,action,details)
  VALUES ('operator','deletion_registry',entry_id,'registry.reconcile',
    jsonb_build_object('registry_seq',seq,'kind',entry_kind,'inserted',inserted));
END
$function$;

CREATE OR REPLACE FUNCTION public.lifecycle_reconcile_apply(target_kind text, target_id uuid, deletion_job_id uuid, event text, lifecycle_seq bigint, at timestamptz, purge_after timestamptz) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
#variable_conflict use_column
DECLARE org uuid; entity_state text; job record; seen record; due timestamptz;
  sub_provider text; sub_ref text; event_job uuid;
BEGIN
  IF session_user <> ALL (ARRAY['cp_failover']::name[]) THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;
  IF lifecycle_reconcile_apply.event IS NULL OR lifecycle_reconcile_apply.event NOT IN ('scheduled','cancelled','deleted')
     OR lifecycle_reconcile_apply.target_kind IS NULL OR lifecycle_reconcile_apply.target_kind NOT IN ('project','organization','property_keys','user')
     OR lifecycle_reconcile_apply.target_id IS NULL OR lifecycle_reconcile_apply.at IS NULL
     OR lifecycle_reconcile_apply.lifecycle_seq IS NULL OR lifecycle_reconcile_apply.lifecycle_seq<1
     OR (lifecycle_reconcile_apply.target_kind IN ('project','organization') AND lifecycle_reconcile_apply.deletion_job_id IS NULL)
     OR (lifecycle_reconcile_apply.event='scheduled' AND lifecycle_reconcile_apply.purge_after IS NULL) THEN
    RAISE EXCEPTION USING ERRCODE='22023', MESSAGE='invalid lifecycle event';
  END IF;
  IF lifecycle_reconcile_apply.target_kind='organization' THEN
    org := lifecycle_reconcile_apply.target_id;
  ELSIF lifecycle_reconcile_apply.target_kind='project' THEN
    SELECT p.organization_id INTO org FROM public.project p WHERE p.id=lifecycle_reconcile_apply.target_id;
  END IF;
  IF org IS NOT NULL THEN
    PERFORM 1 FROM public.membership m WHERE m.organization_id=org AND m.role='owner' ORDER BY m.user_id FOR UPDATE;
    SELECT o.lifecycle_state INTO entity_state FROM public.organization o WHERE o.id=org FOR UPDATE;
    IF lifecycle_reconcile_apply.target_kind='project' THEN
      SELECT p.lifecycle_state INTO entity_state FROM public.project p WHERE p.id=lifecycle_reconcile_apply.target_id FOR UPDATE;
    END IF;
  END IF;
  SELECT j.id,j.kind,j.state,j.lifecycle_seq,j.requested_by,j.subscription_cancel_by_deletion INTO job
  FROM public.deletion_job j WHERE j.id=lifecycle_reconcile_apply.deletion_job_id FOR UPDATE;
  PERFORM pg_catalog.pg_advisory_xact_lock(1296389196::bigint);
  SELECT e.target_kind,e.target_id,e.deletion_job_id,e.event INTO seen FROM public.lifecycle_event e
  WHERE e.lifecycle_seq=lifecycle_reconcile_apply.lifecycle_seq;
  IF FOUND AND (seen.target_kind,seen.target_id,seen.event)
     IS DISTINCT FROM (lifecycle_reconcile_apply.target_kind,lifecycle_reconcile_apply.target_id,lifecycle_reconcile_apply.event) THEN
    RAISE EXCEPTION USING ERRCODE='23505', MESSAGE='lifecycle_seq taken by another event';
  END IF;
  -- The copy's number is spent: the sequence never hands it out again.
  PERFORM pg_catalog.setval('public.lifecycle_seq'::regclass,
    greatest(lifecycle_reconcile_apply.lifecycle_seq,(SELECT s.last_value FROM public.lifecycle_seq s)),true);
  -- A job the restored base lost comes back from its scheduled event.
  IF job.id IS NULL AND entity_state IS NOT NULL AND lifecycle_reconcile_apply.event='scheduled' THEN
    INSERT INTO public.deletion_job (id,kind,organization_id,project_id,state,lifecycle_seq,requested_at,purge_after)
    VALUES (lifecycle_reconcile_apply.deletion_job_id,lifecycle_reconcile_apply.target_kind,org,
      CASE WHEN lifecycle_reconcile_apply.target_kind='project' THEN lifecycle_reconcile_apply.target_id END,
      'deleting.scheduled',lifecycle_reconcile_apply.lifecycle_seq,lifecycle_reconcile_apply.at,lifecycle_reconcile_apply.purge_after);
    SELECT j.id,j.kind,j.state,j.lifecycle_seq,j.requested_by,j.subscription_cancel_by_deletion INTO job
    FROM public.deletion_job j WHERE j.id=lifecycle_reconcile_apply.deletion_job_id;
  ELSIF job.id IS NOT NULL AND job.kind IN ('project','organization') AND lifecycle_reconcile_apply.lifecycle_seq>job.lifecycle_seq THEN
    -- The bigger number wins; an older event never lowers the state.
    IF lifecycle_reconcile_apply.event='cancelled' AND job.state='deleting.scheduled' THEN
      UPDATE public.deletion_job SET state='cancelled',cancel_pending_at=NULL,last_error=NULL WHERE id=job.id;
      IF job.kind='organization' THEN
        UPDATE public.organization SET lifecycle_state='active',deletion_requested_at=NULL,requested_by=NULL,
          data_kept_at=CASE WHEN job.requested_by IS NULL THEN now() ELSE data_kept_at END WHERE id=org;
        UPDATE public.user SET authz_version=authz_version+1 WHERE id IN (SELECT m.user_id FROM public.membership m WHERE m.organization_id=org);
      ELSE
        UPDATE public.project SET lifecycle_state='active',deletion_requested_at=NULL,requested_by=NULL WHERE id=lifecycle_reconcile_apply.target_id;
      END IF;
      UPDATE public.backend_key SET suspended_at=NULL WHERE suspended_at IS NOT NULL AND revoked_at IS NULL AND environment_id IN (
        SELECT e.id FROM public.environment e JOIN public.project p ON p.id=e.project_id WHERE p.organization_id=org AND p.lifecycle_state='active'
          AND (job.kind='organization' OR p.id=lifecycle_reconcile_apply.target_id));
      UPDATE public.public_identifier SET suspended_at=NULL WHERE suspended_at IS NOT NULL AND revoked_at IS NULL AND environment_id IN (
        SELECT e.id FROM public.environment e JOIN public.project p ON p.id=e.project_id WHERE p.organization_id=org AND p.lifecycle_state='active'
          AND (job.kind='organization' OR p.id=lifecycle_reconcile_apply.target_id));
      INSERT INTO public.audit_event (organization_id,actor_kind,actor_user_id,action,target_type,target_id)
      VALUES (org,'system',NULL,CASE WHEN job.kind='project' THEN 'project.deletion_cancelled' ELSE 'organization.deletion_cancelled' END,'deletion',job.id);
      IF job.subscription_cancel_by_deletion THEN
        SELECT s.provider,s.provider_ref INTO sub_provider,sub_ref FROM public.subscription s WHERE s.organization_id=org;
        IF sub_provider IS NOT NULL AND sub_ref IS NOT NULL THEN
          INSERT INTO public.provider_outbox (organization_id,deletion_job_id,kind,provider,provider_ref)
          VALUES (org,job.id,'resume',sub_provider,sub_ref)
          ON CONFLICT (deletion_job_id,kind) WHERE deletion_job_id IS NOT NULL DO NOTHING;
        END IF;
      END IF;
    ELSIF lifecycle_reconcile_apply.event='deleted' THEN
      -- The old base may have brought names, domains and memberships back:
      -- the runner repeats control_plane_purge and the check. The deleted
      -- letters went out before the restore, so the list is cleared.
      UPDATE public.deletion_job SET state='deleting.purging',fenced_at=COALESCE(fenced_at,lifecycle_reconcile_apply.at),
        fence_acked_at=COALESCE(fence_acked_at,lifecycle_reconcile_apply.at),purged_at=NULL,completed_at=NULL,
        verification=NULL,notify_user_ids=NULL,cancel_pending_at=NULL WHERE id=job.id;
      IF job.kind='organization' THEN
        UPDATE public.organization SET lifecycle_state='deleting.purging',fenced_at=COALESCE(fenced_at,lifecycle_reconcile_apply.at) WHERE id=org;
      ELSE
        UPDATE public.project SET lifecycle_state='deleting.purging',fenced_at=COALESCE(fenced_at,lifecycle_reconcile_apply.at) WHERE id=lifecycle_reconcile_apply.target_id;
      END IF;
      UPDATE public.backend_key SET revoked_at=now(),revoke_reason=job.kind||'_deletion' WHERE revoked_at IS NULL AND environment_id IN (
        SELECT e.id FROM public.environment e JOIN public.project p ON p.id=e.project_id WHERE p.organization_id=org
          AND (job.kind='organization' OR p.id=lifecycle_reconcile_apply.target_id));
      UPDATE public.public_identifier SET revoked_at=now(),revoke_reason=job.kind||'_deletion' WHERE revoked_at IS NULL AND environment_id IN (
        SELECT e.id FROM public.environment e JOIN public.project p ON p.id=e.project_id WHERE p.organization_id=org
          AND (job.kind='organization' OR p.id=lifecycle_reconcile_apply.target_id));
    END IF;
    UPDATE public.deletion_job SET lifecycle_seq=lifecycle_reconcile_apply.lifecycle_seq WHERE id=job.id;
    SELECT j.id,j.kind,j.state,j.lifecycle_seq,j.requested_by,j.subscription_cancel_by_deletion INTO job
    FROM public.deletion_job j WHERE j.id=lifecycle_reconcile_apply.deletion_job_id;
  END IF;
  IF seen.event IS NULL THEN
    -- Already in the copy: no registry_copy_outbox row.
    SELECT j.id INTO event_job FROM public.deletion_job j WHERE j.id=lifecycle_reconcile_apply.deletion_job_id;
    INSERT INTO public.lifecycle_event (lifecycle_seq,target_kind,target_id,deletion_job_id,event,at)
    VALUES (lifecycle_reconcile_apply.lifecycle_seq,lifecycle_reconcile_apply.target_kind,lifecycle_reconcile_apply.target_id,
      event_job,lifecycle_reconcile_apply.event,lifecycle_reconcile_apply.at);
  END IF;
  IF job.state IS DISTINCT FROM 'deleting.scheduled' OR job.kind NOT IN ('project','organization') THEN
    RETURN;
  END IF;
  -- The restored base may have lost the request itself: the entity follows
  -- its job back into the window, keys paused as lifecycle_schedule does.
  IF entity_state='active' THEN
    IF job.kind='organization' THEN
      UPDATE public.organization SET lifecycle_state='deleting.scheduled',deletion_requested_at=lifecycle_reconcile_apply.at WHERE id=org;
      UPDATE public.user SET authz_version=authz_version+1 WHERE id IN (SELECT m.user_id FROM public.membership m WHERE m.organization_id=org);
    ELSE
      UPDATE public.project SET lifecycle_state='deleting.scheduled',deletion_requested_at=lifecycle_reconcile_apply.at WHERE id=lifecycle_reconcile_apply.target_id;
    END IF;
    UPDATE public.backend_key SET suspended_at=now() WHERE suspended_at IS NULL AND revoked_at IS NULL AND environment_id IN (
      SELECT e.id FROM public.environment e JOIN public.project p ON p.id=e.project_id WHERE p.organization_id=org
        AND (job.kind='organization' OR p.id=lifecycle_reconcile_apply.target_id));
    UPDATE public.public_identifier SET suspended_at=now() WHERE suspended_at IS NULL AND revoked_at IS NULL AND environment_id IN (
      SELECT e.id FROM public.environment e JOIN public.project p ON p.id=e.project_id WHERE p.organization_id=org
        AND (job.kind='organization' OR p.id=lifecycle_reconcile_apply.target_id));
  END IF;
  -- ADR-0007 p. 11 step 4: a cancel lost with the tail gets 72 hours to be
  -- repeated; one letter per owner while the previous one is still unsent.
  due := greatest((SELECT j.purge_after FROM public.deletion_job j WHERE j.id=job.id),now()+interval '72 hours');
  UPDATE public.deletion_job SET purge_after=due WHERE id=job.id;
  INSERT INTO public.notification_outbox (kind,user_id,organization_id,project_id,deletion_job_id,recipient_limit_hmac)
  SELECT job.kind||'.deletion_rescheduled',m.user_id,org,
    CASE WHEN job.kind='project' THEN lifecycle_reconcile_apply.target_id END,job.id,decode(repeat('00',32),'hex')
  FROM public.membership m JOIN public.user u ON u.id=m.user_id
  WHERE m.organization_id=org AND m.role='owner' AND u.state='active'
    AND NOT EXISTS (SELECT 1 FROM public.notification_outbox n WHERE n.deletion_job_id=job.id AND n.user_id=m.user_id
      AND n.kind=job.kind||'.deletion_rescheduled' AND n.state IN ('pending','deferred','sending'))
  ORDER BY m.user_id;
END
$function$;

CREATE FUNCTION public.registry_orphan_insert(project_id uuid, organization_id uuid) RETURNS bigint
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
#variable_conflict use_column
DECLARE last_reconcile timestamptz; seq bigint;
BEGIN
  IF session_user <> ALL (ARRAY['cp_failover']::name[]) THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;
  IF registry_orphan_insert.project_id IS NULL OR registry_orphan_insert.organization_id IS NULL THEN
    RAISE EXCEPTION USING ERRCODE='22023', MESSAGE='invalid orphan';
  END IF;
  -- A known project is not an orphan: its own deletion path applies.
  IF EXISTS (SELECT 1 FROM public.project p WHERE p.id=registry_orphan_insert.project_id) THEN
    RAISE EXCEPTION USING ERRCODE='MLK01', MESSAGE='not_an_orphan';
  END IF;
  SELECT max(e.at) INTO last_reconcile FROM public.operator_event e WHERE e.action='registry.reconcile';
  IF last_reconcile IS NULL OR last_reconcile>now()-interval '7 days' THEN
    RAISE EXCEPTION USING ERRCODE='MLK01', MESSAGE='orphan_not_due';
  END IF;
  PERFORM pg_catalog.pg_advisory_xact_lock(1296389196::bigint);
  SELECT r.registry_seq INTO seq FROM public.deletion_registry r
  WHERE r.kind='project' AND r.project_id=registry_orphan_insert.project_id;
  IF FOUND THEN
    RETURN seq;
  END IF;
  -- The ordinary insert: the entry also reaches the copy through its outbox.
  RETURN public.deletion_registry_insert(uuidv7(),'project',registry_orphan_insert.organization_id,registry_orphan_insert.project_id,NULL,NULL,NULL);
END
$function$;
ALTER FUNCTION public.registry_orphan_insert(uuid, uuid) OWNER TO cp_owner;
REVOKE ALL ON FUNCTION public.registry_orphan_insert(uuid, uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION public.registry_orphan_insert(uuid, uuid) TO cp_failover;

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
