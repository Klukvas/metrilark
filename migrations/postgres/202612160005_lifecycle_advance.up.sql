-- 4-06 S5: the ready lifecycle_advance body (owner and ACL of the stage-1
-- stub unchanged): the runner's step transitions after the fence.
--   deleting.fenced    -> deleting.purging   once fence_ack is recorded;
--   deleting.purging   -> deleting.verifying the purge steps are done (purged_at);
--   deleting.verifying -> deleting.purging   the check found rows (ADR-0007 p. 12);
--   deleting.verifying -> deleted            with the proof in verification.
-- Nothing else: no skip, no other way back. A call for the state the job is
-- already in changes nothing and returns its lifecycle_seq, so a runner that
-- lost the answer can repeat it.
-- On deleted, for a project or organization job: tombstone state (names and
-- settings are control_plane_purge's, done before), the deleted event and its
-- copy row, audit *.deleted, and one deleted letter per user fixed at the
-- fence (decision D-3: user_id and deletion_job_id, no address, no budget
-- HMAC; address and name are read when sending); the list is cleared here.
-- A property-key job has no lifecycle event: its registry rows were written
-- at the request; its end is the audit property.purged.
-- Lock order: organization, project, the deletion_job row (as the fence and
-- the cancels), recipients (id, KEY SHARE), then the shared registry/lifecycle
-- advisory lock in lifecycle_apply right before the sequence.
-- Refusals (no side effects):
--   22023 invalid lifecycle transition - to_state is not one of the three;
--   P0002 deletion job not found;
--   MLK01 invalid_lifecycle_state - not a step allowed from the job's state,
--         or the project/organization is not in the job's state;
--   MLK01 fence_not_acked - purging before fence_acked_at;
--   MLK01 verification_missing - deleted without the proof.
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

CREATE OR REPLACE FUNCTION public.lifecycle_advance(deletion_job_id uuid, to_state text) RETURNS bigint
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
#variable_conflict use_column
DECLARE org uuid; job record; entity_state text; seq bigint;
BEGIN
  IF session_user <> ALL (ARRAY['cp_deletion_runner']::name[]) THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;
  IF lifecycle_advance.to_state IS NULL OR lifecycle_advance.to_state NOT IN ('deleting.purging','deleting.verifying','deleted') THEN
    RAISE EXCEPTION USING ERRCODE='22023', MESSAGE='invalid lifecycle transition';
  END IF;
  SELECT j.organization_id INTO org FROM public.deletion_job j WHERE j.id=lifecycle_advance.deletion_job_id;
  IF NOT FOUND THEN RAISE EXCEPTION USING ERRCODE='P0002', MESSAGE='deletion job not found'; END IF;
  PERFORM 1 FROM public.organization o WHERE o.id=org FOR UPDATE;
  PERFORM 1 FROM public.project p WHERE p.id=(SELECT j.project_id FROM public.deletion_job j WHERE j.id=lifecycle_advance.deletion_job_id) FOR UPDATE;
  SELECT j.id,j.kind,j.project_id,j.state,j.lifecycle_seq,j.fence_acked_at,j.verification,j.notify_user_ids,j.property_keys INTO job
  FROM public.deletion_job j WHERE j.id=lifecycle_advance.deletion_job_id FOR UPDATE;
  IF job.state=lifecycle_advance.to_state THEN
    RETURN job.lifecycle_seq;
  END IF;
  IF NOT ((job.state='deleting.fenced' AND lifecycle_advance.to_state='deleting.purging')
       OR (job.state='deleting.purging' AND lifecycle_advance.to_state='deleting.verifying')
       OR (job.state='deleting.verifying' AND lifecycle_advance.to_state IN ('deleting.purging','deleted'))) THEN
    RAISE EXCEPTION USING ERRCODE='MLK01', MESSAGE='invalid_lifecycle_state';
  END IF;
  IF job.kind='organization' THEN
    SELECT o.lifecycle_state INTO entity_state FROM public.organization o WHERE o.id=org;
  ELSIF job.kind='project' THEN
    SELECT p.lifecycle_state INTO entity_state FROM public.project p WHERE p.id=job.project_id;
  END IF;
  IF job.kind IN ('organization','project') AND entity_state IS DISTINCT FROM job.state THEN
    RAISE EXCEPTION USING ERRCODE='MLK01', MESSAGE='invalid_lifecycle_state';
  END IF;
  -- Physical purge starts only once the journal has seen the registry entry (ADR-0007 p. 5).
  IF lifecycle_advance.to_state='deleting.purging' AND job.state='deleting.fenced' AND job.fence_acked_at IS NULL THEN
    RAISE EXCEPTION USING ERRCODE='MLK01', MESSAGE='fence_not_acked';
  END IF;
  IF lifecycle_advance.to_state='deleted' AND job.verification IS NULL THEN
    RAISE EXCEPTION USING ERRCODE='MLK01', MESSAGE='verification_missing';
  END IF;
  IF lifecycle_advance.to_state<>'deleted' THEN
    -- Backups expire 35 days after purged_at: rows found by the check mean the
    -- purge is not over yet, so the moment moves to the next verifying.
    UPDATE public.deletion_job SET state=lifecycle_advance.to_state,
      purged_at=CASE WHEN lifecycle_advance.to_state='deleting.verifying' THEN now() END
    WHERE id=job.id;
    IF job.kind='organization' THEN
      UPDATE public.organization SET lifecycle_state=lifecycle_advance.to_state WHERE id=org;
    ELSIF job.kind='project' THEN
      UPDATE public.project SET lifecycle_state=lifecycle_advance.to_state WHERE id=job.project_id;
    END IF;
    RETURN job.lifecycle_seq;
  END IF;
  UPDATE public.deletion_job SET state='deleted',completed_at=now(),last_error=NULL,notify_user_ids=NULL WHERE id=job.id;
  IF job.kind='property_keys' THEN
    INSERT INTO public.audit_event (organization_id,actor_kind,actor_user_id,action,target_type,target_id,details)
    VALUES (org,'system',NULL,'property.purged','property_deletion',job.id,jsonb_build_object('keys_count',cardinality(job.property_keys)));
    RETURN job.lifecycle_seq;
  END IF;
  IF job.kind='organization' THEN
    UPDATE public.organization SET lifecycle_state='deleted',deleted_at=now() WHERE id=org;
  ELSE
    UPDATE public.project SET lifecycle_state='deleted',deleted_at=now() WHERE id=job.project_id;
  END IF;
  -- Memberships are gone by now: the letter goes to the list fixed at the
  -- fence (0-32, N3-14). An anonymised account gets none; KEY SHARE re-checks
  -- the state against an account deletion committing meanwhile.
  INSERT INTO public.notification_outbox (kind,user_id,deletion_job_id)
  SELECT CASE WHEN job.kind='project' THEN 'project.deleted' ELSE 'organization.deleted' END,r.id,job.id
  FROM (SELECT u.id FROM public.user u WHERE u.id=ANY(job.notify_user_ids) AND u.state='active' ORDER BY u.id FOR KEY SHARE) r;
  INSERT INTO public.audit_event (organization_id,actor_kind,actor_user_id,action,target_type,target_id)
  VALUES (org,'system',NULL,CASE WHEN job.kind='project' THEN 'project.deleted' ELSE 'organization.deleted' END,'deletion',job.id);
  -- The deleted event reaches the copy through registry_copy_outbox (ADR-0007 p. 11-12).
  seq := public.lifecycle_apply(job.kind,COALESCE(job.project_id,org),job.id,'deleted',now(),NULL);
  RETURN seq;
END
$function$;

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
