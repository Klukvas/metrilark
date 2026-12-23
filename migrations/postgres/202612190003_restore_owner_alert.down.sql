-- R-10. Preserve the deferred checks, trigger ACL and normal account deletion guard.
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

CREATE OR REPLACE FUNCTION public.membership_owner_check() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
DECLARE parent_id uuid; parent_ids uuid[];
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
      RAISE EXCEPTION USING ERRCODE='23514', MESSAGE='organization must retain an owner';
    END IF;
  END LOOP;
  RETURN NULL;
END
$function$;

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
