-- 4-07 S5: ready bodies of salt_restore_check, export_keys_shred,
-- account_delete_reapply and restore_notify. Owner, DEFINER, search_path, the
-- session_user guard and EXECUTE stay as the 1-03 stubs and the S3 grants left
-- them; this migration adds no grant and no function.
--   salt_restore_check - step 3a and restore verify (ADR-0008 п. 14): MLK06
--     names the failed check; the caller needs no SELECT on visitor_salt.
--   export_keys_shred  - step 5a: nulls the keys without reading them and
--     returns how many rows it shredded (dry_run only counts them).
--   account_delete_reapply - step 5: the ADR-0003 п. 16 transaction in its
--     restore mode (account_delete_core with reapply).
--   restore_notify     - ADR-0003 п. 5 steps 4-5: one letter per user, a retry
--     with the same restored_at queues nothing new.
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

CREATE OR REPLACE FUNCTION public.salt_restore_check(opened_at timestamptz DEFAULT NULL) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
DECLARE persistence "char";
BEGIN
  IF session_user <> ALL (ARRAY['cp_failover', 'cp_restore']::name[]) THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;
  SELECT c.relpersistence INTO persistence FROM pg_catalog.pg_class c WHERE c.oid='public.visitor_salt'::regclass;
  IF persistence IS DISTINCT FROM 'u' THEN
    RAISE EXCEPTION USING ERRCODE='MLK06', MESSAGE='salt_check visitor_salt_logged';
  END IF;
  -- Step 3a proves the table empty. The rotator creates salts ahead of time,
  -- so verify compares with the moment of step 3a, not with step 11 (N3-07).
  IF salt_restore_check.opened_at IS NULL THEN
    IF EXISTS (SELECT 1 FROM public.visitor_salt s) THEN
      RAISE EXCEPTION USING ERRCODE='MLK06', MESSAGE='salt_check visitor_salt_not_empty';
    END IF;
  ELSIF EXISTS (SELECT 1 FROM public.visitor_salt s WHERE s.created_at<salt_restore_check.opened_at) THEN
    RAISE EXCEPTION USING ERRCODE='MLK06', MESSAGE='salt_check salt_older_than_step_3a';
  END IF;
  -- The owner of the table sees its pg_stats rows; pg_statistic is replicated
  -- physically, so it is the real leak path (0-27, N-18, N3-06).
  IF EXISTS (SELECT 1 FROM pg_catalog.pg_stats st WHERE st.schemaname='public' AND st.tablename='visitor_salt' AND st.attname='salt') THEN
    RAISE EXCEPTION USING ERRCODE='MLK06', MESSAGE='salt_check salt_statistics_present';
  END IF;
  -- The statistics rule of the CI catalog check: text, bytea, jsonb and array
  -- columns keep attstattarget = 0, less the timezone exemption of cp_policy.
  IF EXISTS (SELECT 1 FROM pg_catalog.pg_attribute a JOIN pg_catalog.pg_type t ON t.oid=a.atttypid
      WHERE a.attrelid='public.visitor_salt'::regclass AND a.attnum>0 AND NOT a.attisdropped
        AND a.attname<>'timezone' AND (t.typname IN ('text','bytea','jsonb') OR t.typcategory='A')
        AND a.attstattarget IS DISTINCT FROM 0) THEN
    RAISE EXCEPTION USING ERRCODE='MLK06', MESSAGE='salt_check statistics_target_not_zero';
  END IF;
END
$function$;

CREATE OR REPLACE FUNCTION public.export_keys_shred(dry_run boolean DEFAULT false) RETURNS bigint
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
DECLARE doomed uuid[];
BEGIN
  IF session_user <> ALL (ARRAY['cp_failover']::name[]) THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;
  -- Only queued, running and ready rows can hold a key: every move to expired
  -- or failed nulls it in the same UPDATE (N3-21), so state stands in for the
  -- key, which is never read. Holds and deleting.scheduled are left alone: a
  -- forged copy entry destroys nothing and a scheduled deletion can still be
  -- cancelled. The request is the closed ExportRequest of the OpenAPI.
  SELECT array_agg(x.id ORDER BY x.id) INTO doomed FROM (
    SELECT e.id FROM public.export e
    WHERE e.state IN ('queued','running','ready') AND (
      e.expires_at<=now()
      OR EXISTS (SELECT 1 FROM public.project p WHERE p.id=e.project_id
        AND p.lifecycle_state IN ('deleting.fenced','deleting.purging','deleting.verifying','deleted'))
      OR EXISTS (SELECT 1 FROM public.organization o WHERE o.id=e.organization_id
        AND o.lifecycle_state IN ('deleting.fenced','deleting.purging','deleting.verifying','deleted'))
      OR EXISTS (SELECT 1 FROM public.deletion_registry r
        WHERE (r.up_to_generation IS NULL OR e.generation<=r.up_to_generation) AND (
          (r.kind='organization' AND r.organization_id=e.organization_id)
          OR (r.kind='project' AND r.project_id=e.project_id)
          OR (r.kind='user' AND r.user_id=e.requested_by)
          OR (r.kind='property_key' AND r.project_id=e.project_id AND (
            COALESCE(e.request->'datasets','[]'::jsonb) ? 'breakdowns' OR EXISTS (
              SELECT 1 FROM jsonb_array_elements_text(COALESCE(e.request->'filters','[]'::jsonb)) f
              WHERE split_part(f,':',1)='prop' AND split_part(f,':',2)=r.key_name))))))
    ORDER BY e.id FOR UPDATE) x;
  IF export_keys_shred.dry_run OR doomed IS NULL THEN
    RETURN COALESCE(cardinality(doomed),0);
  END IF;
  UPDATE public.export SET enc_identity=NULL,
    error_code=CASE WHEN state IN ('queued','running') THEN 'entity_deleted' ELSE error_code END,
    finished_at=CASE WHEN state IN ('queued','running') THEN now() ELSE finished_at END,
    state=CASE WHEN state IN ('queued','running') THEN 'failed' ELSE 'expired' END
  WHERE id=ANY(doomed);
  RETURN cardinality(doomed);
END
$function$;

CREATE OR REPLACE FUNCTION public.account_delete_reapply(user_id uuid) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
BEGIN
  IF session_user <> ALL (ARRAY['cp_failover']::name[]) THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;
  -- The restore mode skips the sole-owner check (an owner transfer may have
  -- been rolled back), the registry row and the account.deleted letter.
  PERFORM public.account_delete_core(account_delete_reapply.user_id, true);
END
$function$;

CREATE OR REPLACE FUNCTION public.restore_notify(restored_at timestamptz) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
BEGIN
  IF session_user <> ALL (ARRAY['cp_failover']::name[]) THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;
  -- Rows created at or after the restore point belong to this restore; a
  -- missing or future point would let a retry queue every letter again.
  IF restore_notify.restored_at IS NULL OR restore_notify.restored_at>now() THEN
    RAISE EXCEPTION USING ERRCODE='22023', MESSAGE='restored_at must be a past moment';
  END IF;
  -- Two concurrent retries must not both see "no letter yet".
  PERFORM pg_catalog.pg_advisory_xact_lock(pg_catalog.hashtext('restore_notify'));
  -- One letter per user: an owner of a live organization gets the owner
  -- letter, which also carries the user part; deleted and held users get none.
  -- Addressed by user_id at send time, HMAC is the fixed sentinel.
  INSERT INTO public.notification_outbox (kind,user_id,recipient_limit_hmac)
  SELECT CASE WHEN EXISTS (SELECT 1 FROM public.membership m JOIN public.organization o ON o.id=m.organization_id
      WHERE m.user_id=u.id AND m.role='owner' AND o.lifecycle_state IN ('active','deleting.scheduled'))
    THEN 'restore.owner_notice' ELSE 'restore.user_notice' END,
    u.id, decode(repeat('00',32),'hex')
  FROM public.user u
  WHERE u.state='active'
    AND NOT EXISTS (SELECT 1 FROM public.registry_hold h WHERE h.kind='user' AND h.user_id=u.id AND h.voided_at IS NULL)
    AND NOT EXISTS (SELECT 1 FROM public.notification_outbox n WHERE n.user_id=u.id
      AND n.kind IN ('restore.owner_notice','restore.user_notice') AND n.created_at>=restore_notify.restored_at)
  ORDER BY u.id;
END
$function$;

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
