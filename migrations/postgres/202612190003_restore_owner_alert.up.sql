-- R-10. Preserve the deferred checks, trigger ACL and normal account deletion guard.
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

CREATE OR REPLACE FUNCTION public.membership_owner_check() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
DECLARE parent_id uuid; parent_ids uuid[]; runner_paused boolean;
BEGIN
  -- Only the membership writers and an actual superuser migration session are trusted.
  IF session_user <> ALL (ARRAY['cp_api','cp_operator_cli','cp_deletion_runner','cp_failover']::name[])
     AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_roles r WHERE r.rolname=session_user AND r.rolsuper) THEN
    RAISE EXCEPTION USING ERRCODE='42501', MESSAGE='unauthorized membership trigger caller';
  END IF;
  IF TG_TABLE_NAME='organization' THEN parent_ids := ARRAY[NEW.id];
  ELSIF TG_OP='INSERT' THEN parent_ids := ARRAY[NEW.organization_id];
  ELSIF TG_OP='DELETE' THEN parent_ids := ARRAY[OLD.organization_id];
  ELSE parent_ids := ARRAY[OLD.organization_id,NEW.organization_id]; END IF;
  FOR parent_id IN SELECT DISTINCT x FROM unnest(parent_ids) AS x ORDER BY x LOOP
    IF EXISTS (SELECT 1 FROM public.organization o WHERE o.id=parent_id
       AND o.lifecycle_state IN ('active','deleting.scheduled'))
       AND NOT EXISTS (SELECT 1 FROM public.membership m WHERE m.organization_id=parent_id AND m.role='owner') THEN
      -- A restored owner transfer can predate the deletion in the registry.
      -- Only the deferred DELETE of a confirmed, now anonymized account may
      -- leave a live organization ownerless. No session flags or role switches.
      -- Only while the deletion runner stands, as registry reconcile requires
      -- (job IN ('all','deletion_runner')): step 5 under the restore's `all`,
      -- a late --confirm or --deferred under the `deletion_runner` that step 16
      -- keeps. The key-share lock, in step 16's row order, holds the pause
      -- until this commit.
      runner_paused := false;
      IF TG_TABLE_NAME='membership' AND TG_OP='DELETE' AND session_user='cp_failover' THEN
        PERFORM 1 FROM public.maintenance_pause p WHERE p.job IN ('all','deletion_runner')
          ORDER BY p.job FOR KEY SHARE;
        runner_paused := FOUND;
      END IF;
      IF runner_paused THEN
        IF EXISTS (SELECT 1 FROM public.deletion_registry d WHERE d.kind='user' AND d.user_id=OLD.user_id)
           AND EXISTS (SELECT 1 FROM public.user u WHERE u.id=OLD.user_id AND u.state='deleted'
                       AND u.deleted_at IS NOT NULL AND u.email IS NULL AND u.email_canonical IS NULL AND u.name IS NULL)
           AND NOT EXISTS (SELECT 1 FROM public.membership m WHERE m.user_id=OLD.user_id AND m.organization_id=parent_id) THEN
          -- A later removal of a non-owner during the same restore is safe.
          -- Journal the alert only for the owner, atomically with the deletion.
          IF OLD.role='owner' THEN
            INSERT INTO public.operator_event (actor_kind,target_type,target_id,action,details)
            VALUES ('system','organization',parent_id,'restore.run',
              '{"step":"5.owner","alert":"restore_owner_missing"}'::jsonb);
          END IF;
          CONTINUE;
        END IF;
      END IF;
      RAISE EXCEPTION USING ERRCODE='23514', MESSAGE='organization must retain an owner';
    END IF;
  END LOOP;
  RETURN NULL;
END
$function$;

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
