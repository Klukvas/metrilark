-- 4-06 S19b (decision 2026-12-16).
-- 1. ingest_project keeps a project whose settings control_plane_purge
--    deleted: same columns, settings NULL, lifecycle not `active`, so its
--    keys answer 410 `project_unavailable` (ADR-0007 p. 9) instead of
--    leaving the projection. Owner, grants and columns do not change.
-- 2. property_keys_delete_request expires a `ready` export with
--    expires_at = now(), as exports_purge does: the nightly job counts a
--    keyless object's age from the moment it was ended.
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

CREATE OR REPLACE FUNCTION public.property_keys_delete_request(project_id uuid, keys text[], actor_user_id uuid) RETURNS TABLE (deletion_job_id uuid, registry_seq bigint[])
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
#variable_conflict use_column
DECLARE org uuid; org_state text; project_state text; actor_role text;
  job uuid := uuidv7(); seq bigint; sequences bigint[] := '{}'; key_name text;
  canonical_keys text[]; recent integer; earliest timestamptz;
BEGIN
  IF session_user <> ALL (ARRAY['cp_api']::name[]) THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;
  IF keys IS NULL OR cardinality(keys) NOT BETWEEN 1 AND 20 OR array_ndims(keys) <> 1
     OR EXISTS (SELECT 1 FROM unnest(keys) k WHERE k IS NULL OR k !~ '^[a-z][a-z0-9_]{0,63}$') THEN
    RAISE EXCEPTION USING ERRCODE='22023', MESSAGE='invalid property keys';
  END IF;
  SELECT array_agg(k ORDER BY k) INTO canonical_keys FROM (SELECT DISTINCT unnest(keys) k) names;
  IF cardinality(canonical_keys) <> cardinality(keys) THEN
    RAISE EXCEPTION USING ERRCODE='22023', MESSAGE='duplicate property keys';
  END IF;
  SELECT p.organization_id INTO org FROM public.project p WHERE p.id=property_keys_delete_request.project_id;
  PERFORM 1 FROM public.membership m WHERE m.organization_id=org AND m.role='owner' ORDER BY m.user_id FOR UPDATE;
  SELECT o.lifecycle_state INTO org_state FROM public.organization o WHERE o.id=org FOR UPDATE;
  SELECT p.lifecycle_state INTO project_state FROM public.project p WHERE p.id=property_keys_delete_request.project_id FOR UPDATE;
  IF NOT FOUND THEN RAISE EXCEPTION USING ERRCODE='P0002', MESSAGE='project not found'; END IF;
  SELECT m.role INTO actor_role FROM public.membership m WHERE m.organization_id=org AND m.user_id=property_keys_delete_request.actor_user_id;
  IF actor_role IS NULL OR actor_role NOT IN ('owner','admin') THEN
    RAISE EXCEPTION USING ERRCODE='42501', MESSAGE='actor may not request this deletion';
  END IF;
  IF org_state <> 'active' OR project_state <> 'active' OR EXISTS (
    SELECT 1 FROM public.registry_hold h WHERE h.organization_id=org AND h.kind IN ('organization','project')
      AND h.confirmed_at IS NULL AND h.voided_at IS NULL AND (h.kind='organization' OR h.project_id=property_keys_delete_request.project_id)) THEN
    RAISE EXCEPTION USING ERRCODE='MLK01', MESSAGE='invalid_lifecycle_state';
  END IF;
  SELECT count(*),min(j.requested_at) INTO recent,earliest FROM public.deletion_job j
    WHERE j.kind='property_keys' AND j.project_id=property_keys_delete_request.project_id AND j.requested_at>now()-interval '1 day';
  IF recent >= 10 THEN
    RAISE EXCEPTION USING ERRCODE='MLK04', MESSAGE=greatest(1,ceil(extract(epoch FROM earliest+interval '1 day'-now())))::text;
  END IF;
  UPDATE public.project_settings SET deleted_property_keys=(
    SELECT array_agg(DISTINCT k ORDER BY k) FROM unnest(deleted_property_keys||canonical_keys) k)
    WHERE project_id=property_keys_delete_request.project_id;
  -- The request is a closed ExportRequest shape. Null only affected filter
  -- values; unrelated filters/datasets stay intact. Never read crypto keys.
  UPDATE public.export e SET enc_identity=NULL,
    error_code=CASE WHEN e.state IN ('queued','running') THEN 'property_deleted' ELSE e.error_code END,
    finished_at=CASE WHEN e.state IN ('queued','running') THEN now() ELSE e.finished_at END,
    expires_at=CASE WHEN e.state='ready' THEN now() ELSE e.expires_at END,
    state=CASE WHEN e.state IN ('queued','running') THEN 'failed' WHEN e.state='ready' THEN 'expired' ELSE e.state END,
    request=CASE WHEN EXISTS (SELECT 1 FROM jsonb_array_elements_text(COALESCE(e.request->'filters','[]'::jsonb)) f WHERE split_part(f,':',1)='prop' AND split_part(f,':',2)=ANY(canonical_keys))
      THEN jsonb_set(e.request,'{filters}',(SELECT jsonb_agg(CASE WHEN split_part(f,':',1)='prop' AND split_part(f,':',2)=ANY(canonical_keys) THEN 'null'::jsonb ELSE to_jsonb(f) END ORDER BY ordinal)
        FROM jsonb_array_elements_text(e.request->'filters') WITH ORDINALITY filters(f,ordinal))) ELSE e.request END
    WHERE e.project_id=property_keys_delete_request.project_id AND e.created_at<=now() AND (e.expires_at IS NULL OR e.expires_at>now())
      AND (COALESCE(e.request->'datasets','[]'::jsonb) ? 'breakdowns' OR EXISTS (
        SELECT 1 FROM jsonb_array_elements_text(COALESCE(e.request->'filters','[]'::jsonb)) f WHERE split_part(f,':',1)='prop' AND split_part(f,':',2)=ANY(canonical_keys)));
  -- Match 0006's lifecycle/account order for every overlapping lock: owner
  -- memberships (user_id), organization, project/settings, then affected exports.
  -- Account deletion also locks its own memberships, user/auth/outbox rows before
  -- exports; an ex-member shares only exports with this project. Take the shared
  -- registry/lifecycle advisory lock last, immediately before sequence allocation.
  PERFORM pg_catalog.pg_advisory_xact_lock(1296389196::bigint);
  seq := pg_catalog.nextval('public.lifecycle_seq'::regclass);
  INSERT INTO public.deletion_job (id,kind,organization_id,project_id,property_keys,state,lifecycle_seq,requested_by,purge_after,fenced_at)
  VALUES (job,'property_keys',org,property_keys_delete_request.project_id,canonical_keys,'deleting.fenced',seq,property_keys_delete_request.actor_user_id,now(),now());
  FOREACH key_name IN ARRAY canonical_keys LOOP
    INSERT INTO public.property_key_registry (project_id,key,status,first_seen_on,last_seen_on)
    VALUES (property_keys_delete_request.project_id,key_name,'deleted',current_date,current_date)
    ON CONFLICT (project_id,key) DO UPDATE SET status='deleted';
    SELECT r.registry_seq INTO seq FROM public.deletion_registry r WHERE r.kind='property_key' AND r.project_id=property_keys_delete_request.project_id AND r.key_name=key_name;
    IF NOT FOUND THEN
      seq := public.deletion_registry_insert(uuidv7(),'property_key',org,property_keys_delete_request.project_id,NULL,NULL,key_name);
    END IF;
    sequences := array_append(sequences,seq);
  END LOOP;
  INSERT INTO public.audit_event (organization_id,actor_kind,actor_user_id,action,target_type,target_id)
  VALUES (org,'user',property_keys_delete_request.actor_user_id,'property.deletion_requested','property_deletion',job);
  RETURN QUERY SELECT job,sequences;
END
$function$;

CREATE OR REPLACE VIEW public.ingest_project WITH (security_barrier=true) AS
SELECT p.id AS project_id, p.organization_id, p.generation,
 CASE WHEN EXISTS (SELECT 1 FROM public.registry_hold h
   WHERE h.confirmed_at IS NULL AND h.voided_at IS NULL
     AND ((h.kind='project' AND h.project_id=p.id) OR (h.kind='organization' AND h.organization_id=p.organization_id)))
   THEN 'deleting.fenced' ELSE p.lifecycle_state END AS lifecycle_state,
 p.timezone, p.timezone_next, p.timezone_switch_at, s.config_version, s.path_templates,
 s.property_policy, s.property_denylist, s.property_allowlist, s.deleted_property_keys, s.blocked_event_names,
 ARRAY(SELECT d.hostname FROM public.project_domain d WHERE d.project_id=p.id ORDER BY d.hostname) AS domains,
 p.timezone_floor_date, p.timezone_floor_day_start, p.timezone_effective_at,
 COALESCE((SELECT jsonb_agg(jsonb_build_object('environment_id', e.id, 'ingest_paused_at', e.ingest_paused_at) ORDER BY e.id) FROM public.environment e WHERE e.project_id=p.id), '[]'::jsonb) AS environment_pauses
FROM public.project p LEFT JOIN public.project_settings s ON s.project_id=p.id;

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
