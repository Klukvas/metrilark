-- Function ACLs are closed here; 003 publishes stage-1 EXECUTE grants.
-- The fresh object owner supplies default ACLs, never the migration login.
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

CREATE FUNCTION public.lifecycle_apply(target_kind text, target_id uuid, deletion_job_id uuid, event text, at timestamptz, purge_after timestamptz) RETURNS bigint
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
BEGIN
  IF session_user <> ALL (ARRAY['cp_api', 'cp_operator_cli', 'cp_deletion_runner', 'cp_failover']::name[]) THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;
  RAISE EXCEPTION USING ERRCODE = '0A000', MESSAGE = 'function implementation is not available in this stage';
END
$function$;
ALTER FUNCTION public.lifecycle_apply(text, uuid, uuid, text, timestamptz, timestamptz) OWNER TO cp_owner;
REVOKE ALL ON FUNCTION public.lifecycle_apply(text, uuid, uuid, text, timestamptz, timestamptz) FROM PUBLIC;

CREATE FUNCTION public.lifecycle_schedule(target_kind text, target_id uuid, actor_user_id uuid) RETURNS TABLE (deletion_job_id uuid, lifecycle_seq bigint, purge_after timestamptz)
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
BEGIN
  IF session_user <> ALL (ARRAY['cp_api']::name[]) THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;
  RAISE EXCEPTION USING ERRCODE = '0A000', MESSAGE = 'function implementation is not available in this stage';
END
$function$;
ALTER FUNCTION public.lifecycle_schedule(text, uuid, uuid) OWNER TO cp_owner;
REVOKE ALL ON FUNCTION public.lifecycle_schedule(text, uuid, uuid) FROM PUBLIC;

CREATE FUNCTION public.lifecycle_cancel(deletion_job_id uuid, actor_user_id uuid) RETURNS bigint
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
BEGIN
  IF session_user <> ALL (ARRAY['cp_api']::name[]) THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;
  RAISE EXCEPTION USING ERRCODE = '0A000', MESSAGE = 'function implementation is not available in this stage';
END
$function$;
ALTER FUNCTION public.lifecycle_cancel(uuid, uuid) OWNER TO cp_owner;
REVOKE ALL ON FUNCTION public.lifecycle_cancel(uuid, uuid) FROM PUBLIC;

CREATE FUNCTION public.lifecycle_cancel_failed(deletion_job_id uuid, actor_user_id uuid) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
BEGIN
  IF session_user <> ALL (ARRAY['cp_api']::name[]) THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;
  RAISE EXCEPTION USING ERRCODE = '0A000', MESSAGE = 'function implementation is not available in this stage';
END
$function$;
ALTER FUNCTION public.lifecycle_cancel_failed(uuid, uuid) OWNER TO cp_owner;
REVOKE ALL ON FUNCTION public.lifecycle_cancel_failed(uuid, uuid) FROM PUBLIC;

CREATE FUNCTION public.lifecycle_subscription_resumed(organization_id uuid, deletion_job_id uuid) RETURNS boolean
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
BEGIN
  IF session_user <> ALL (ARRAY['cp_api']::name[]) THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;
  RAISE EXCEPTION USING ERRCODE = '0A000', MESSAGE = 'function implementation is not available in this stage';
END
$function$;
ALTER FUNCTION public.lifecycle_subscription_resumed(uuid, uuid) OWNER TO cp_owner;
REVOKE ALL ON FUNCTION public.lifecycle_subscription_resumed(uuid, uuid) FROM PUBLIC;

CREATE FUNCTION public.lifecycle_cancel_operator(deletion_job_id uuid, reason text) RETURNS bigint
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
BEGIN
  IF session_user <> ALL (ARRAY['cp_operator_cli']::name[]) THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;
  RAISE EXCEPTION USING ERRCODE = '0A000', MESSAGE = 'function implementation is not available in this stage';
END
$function$;
ALTER FUNCTION public.lifecycle_cancel_operator(uuid, text) OWNER TO cp_owner;
REVOKE ALL ON FUNCTION public.lifecycle_cancel_operator(uuid, text) FROM PUBLIC;

CREATE FUNCTION public.lifecycle_cancel_from_copy(deletion_job_id uuid, lifecycle_seq bigint, at timestamptz) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
BEGIN
  IF session_user <> ALL (ARRAY['cp_deletion_runner']::name[]) THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;
  RAISE EXCEPTION USING ERRCODE = '0A000', MESSAGE = 'function implementation is not available in this stage';
END
$function$;
ALTER FUNCTION public.lifecycle_cancel_from_copy(uuid, bigint, timestamptz) OWNER TO cp_owner;
REVOKE ALL ON FUNCTION public.lifecycle_cancel_from_copy(uuid, bigint, timestamptz) FROM PUBLIC;

CREATE FUNCTION public.property_keys_delete_request(project_id uuid, keys text[], actor_user_id uuid) RETURNS TABLE (deletion_job_id uuid, registry_seq bigint[])
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
BEGIN
  IF session_user <> ALL (ARRAY['cp_api']::name[]) THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;
  RAISE EXCEPTION USING ERRCODE = '0A000', MESSAGE = 'function implementation is not available in this stage';
END
$function$;
ALTER FUNCTION public.property_keys_delete_request(uuid, text[], uuid) OWNER TO cp_owner;
REVOKE ALL ON FUNCTION public.property_keys_delete_request(uuid, text[], uuid) FROM PUBLIC;

CREATE FUNCTION public.lifecycle_fence(deletion_job_id uuid) RETURNS bigint
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
BEGIN
  IF session_user <> ALL (ARRAY['cp_deletion_runner']::name[]) THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;
  RAISE EXCEPTION USING ERRCODE = '0A000', MESSAGE = 'function implementation is not available in this stage';
END
$function$;
ALTER FUNCTION public.lifecycle_fence(uuid) OWNER TO cp_owner;
REVOKE ALL ON FUNCTION public.lifecycle_fence(uuid) FROM PUBLIC;

CREATE FUNCTION public.lifecycle_advance(deletion_job_id uuid, to_state text) RETURNS bigint
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
BEGIN
  IF session_user <> ALL (ARRAY['cp_deletion_runner']::name[]) THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;
  RAISE EXCEPTION USING ERRCODE = '0A000', MESSAGE = 'function implementation is not available in this stage';
END
$function$;
ALTER FUNCTION public.lifecycle_advance(uuid, text) OWNER TO cp_owner;
REVOKE ALL ON FUNCTION public.lifecycle_advance(uuid, text) FROM PUBLIC;

CREATE FUNCTION public.lifecycle_fence_break_glass(target_kind text, target_id uuid, request_ref text) RETURNS bigint
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
BEGIN
  IF session_user <> ALL (ARRAY['cp_operator_cli']::name[]) THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;
  RAISE EXCEPTION USING ERRCODE = '0A000', MESSAGE = 'function implementation is not available in this stage';
END
$function$;
ALTER FUNCTION public.lifecycle_fence_break_glass(text, uuid, text) OWNER TO cp_owner;
REVOKE ALL ON FUNCTION public.lifecycle_fence_break_glass(text, uuid, text) FROM PUBLIC;

CREATE FUNCTION public.lifecycle_reconcile_apply(target_kind text, target_id uuid, deletion_job_id uuid, event text, lifecycle_seq bigint, at timestamptz, purge_after timestamptz) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
BEGIN
  IF session_user <> ALL (ARRAY['cp_failover']::name[]) THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;
  RAISE EXCEPTION USING ERRCODE = '0A000', MESSAGE = 'function implementation is not available in this stage';
END
$function$;
ALTER FUNCTION public.lifecycle_reconcile_apply(text, uuid, uuid, text, bigint, timestamptz, timestamptz) OWNER TO cp_owner;
REVOKE ALL ON FUNCTION public.lifecycle_reconcile_apply(text, uuid, uuid, text, bigint, timestamptz, timestamptz) FROM PUBLIC;

CREATE FUNCTION public.deletion_registry_restore(entry jsonb, lower_bound bigint) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
BEGIN
  IF session_user <> ALL (ARRAY['cp_failover']::name[]) THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;
  RAISE EXCEPTION USING ERRCODE = '0A000', MESSAGE = 'function implementation is not available in this stage';
END
$function$;
ALTER FUNCTION public.deletion_registry_restore(jsonb, bigint) OWNER TO cp_owner;
REVOKE ALL ON FUNCTION public.deletion_registry_restore(jsonb, bigint) FROM PUBLIC;

CREATE FUNCTION public.restore_notify(restored_at timestamptz) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
BEGIN
  IF session_user <> ALL (ARRAY['cp_failover']::name[]) THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;
  RAISE EXCEPTION USING ERRCODE = '0A000', MESSAGE = 'function implementation is not available in this stage';
END
$function$;
ALTER FUNCTION public.restore_notify(timestamptz) OWNER TO cp_owner;
REVOKE ALL ON FUNCTION public.restore_notify(timestamptz) FROM PUBLIC;

CREATE FUNCTION public.account_delete_request(user_id uuid) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
BEGIN
  IF session_user <> ALL (ARRAY['cp_api']::name[]) THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;
  RAISE EXCEPTION USING ERRCODE = '0A000', MESSAGE = 'function implementation is not available in this stage';
END
$function$;
ALTER FUNCTION public.account_delete_request(uuid) OWNER TO cp_owner;
REVOKE ALL ON FUNCTION public.account_delete_request(uuid) FROM PUBLIC;

CREATE FUNCTION public.account_delete_reapply(user_id uuid) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
BEGIN
  IF session_user <> ALL (ARRAY['cp_failover']::name[]) THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;
  RAISE EXCEPTION USING ERRCODE = '0A000', MESSAGE = 'function implementation is not available in this stage';
END
$function$;
ALTER FUNCTION public.account_delete_reapply(uuid) OWNER TO cp_owner;
REVOKE ALL ON FUNCTION public.account_delete_reapply(uuid) FROM PUBLIC;

CREATE FUNCTION public.export_open(id uuid, user_id uuid) RETURNS bytea
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
BEGIN
  IF session_user <> ALL (ARRAY['cp_api']::name[]) THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;
  RAISE EXCEPTION USING ERRCODE = '0A000', MESSAGE = 'function implementation is not available in this stage';
END
$function$;
ALTER FUNCTION public.export_open(uuid, uuid) OWNER TO cp_owner;
REVOKE ALL ON FUNCTION public.export_open(uuid, uuid) FROM PUBLIC;

CREATE FUNCTION public.export_keys_shred(dry_run boolean DEFAULT false) RETURNS bigint
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
BEGIN
  IF session_user <> ALL (ARRAY['cp_failover']::name[]) THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;
  RAISE EXCEPTION USING ERRCODE = '0A000', MESSAGE = 'function implementation is not available in this stage';
END
$function$;
ALTER FUNCTION public.export_keys_shred(boolean) OWNER TO cp_owner;
REVOKE ALL ON FUNCTION public.export_keys_shred(boolean) FROM PUBLIC;

CREATE FUNCTION public.salt_restore_check(opened_at timestamptz DEFAULT NULL) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
BEGIN
  IF session_user <> ALL (ARRAY['cp_failover', 'cp_restore']::name[]) THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;
  RAISE EXCEPTION USING ERRCODE = '0A000', MESSAGE = 'function implementation is not available in this stage';
END
$function$;
ALTER FUNCTION public.salt_restore_check(timestamptz) OWNER TO cp_owner;
REVOKE ALL ON FUNCTION public.salt_restore_check(timestamptz) FROM PUBLIC;

CREATE FUNCTION public.backend_key_touch(id uuid, from_browser boolean) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
BEGIN
  IF session_user <> ALL (ARRAY['cp_ingest']::name[]) THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;
  RAISE EXCEPTION USING ERRCODE = '0A000', MESSAGE = 'function implementation is not available in this stage';
END
$function$;
ALTER FUNCTION public.backend_key_touch(uuid, boolean) OWNER TO cp_owner;
REVOKE ALL ON FUNCTION public.backend_key_touch(uuid, boolean) FROM PUBLIC;

CREATE FUNCTION public.deletion_registry_insert(entry_id uuid, entry_kind text, entry_organization_id uuid, entry_project_id uuid, entry_user_id uuid, entry_up_to_generation bigint, entry_key_name text) RETURNS bigint
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
DECLARE assigned_seq bigint;
BEGIN
  IF session_user <> ALL (ARRAY['cp_api','cp_operator_cli','cp_deletion_runner','cp_failover']::name[]) THEN
    RAISE EXCEPTION USING ERRCODE='42501', MESSAGE='unauthorized function caller';
  END IF;
  -- Every future lifecycle sequence allocation must use this same lock BEFORE nextval.
  PERFORM pg_catalog.pg_advisory_xact_lock(1296389196::bigint);
  assigned_seq := pg_catalog.nextval('public.deletion_registry_seq'::regclass);
  INSERT INTO public.deletion_registry (registry_seq,id,kind,organization_id,project_id,user_id,up_to_generation,key_name,fenced_at)
  VALUES (assigned_seq,entry_id,entry_kind,entry_organization_id,entry_project_id,entry_user_id,entry_up_to_generation,entry_key_name,now());
  INSERT INTO public.registry_copy_outbox (registry_seq) VALUES (assigned_seq);
  RETURN assigned_seq;
END
$function$;
ALTER FUNCTION public.deletion_registry_insert(uuid, text, uuid, uuid, uuid, bigint, text) OWNER TO cp_owner;
REVOKE ALL ON FUNCTION public.deletion_registry_insert(uuid, text, uuid, uuid, uuid, bigint, text) FROM PUBLIC;

CREATE FUNCTION public.registration_request_expire(request_id uuid) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
DECLARE request_expires_at timestamptz;
BEGIN
  IF session_user <> 'cp_janitor' THEN
    RAISE EXCEPTION USING ERRCODE='42501', MESSAGE='unauthorized function caller';
  END IF;
  SELECT r.expires_at INTO request_expires_at FROM public.registration_request r
  WHERE r.id=request_id FOR UPDATE;
  IF NOT FOUND OR request_expires_at > now() THEN RETURN; END IF;
  -- Shared request -> outbox ascending-id lock order is also required of the 1-04 worker.
  PERFORM o.id FROM public.notification_outbox o
  WHERE o.registration_request_id=request_id ORDER BY o.id FOR UPDATE;
  UPDATE public.registration_request SET email=NULL,email_canonical=NULL WHERE id=request_id;
  UPDATE public.notification_outbox SET state='cancelled',recipient=NULL
  WHERE registration_request_id=request_id AND state IN ('pending','deferred','sending');
END
$function$;
ALTER FUNCTION public.registration_request_expire(uuid) OWNER TO cp_owner;
REVOKE ALL ON FUNCTION public.registration_request_expire(uuid) FROM PUBLIC;

CREATE FUNCTION public.notification_outbox_terminal_guard() RETURNS trigger
LANGUAGE plpgsql SECURITY INVOKER
SET search_path = pg_catalog, public, pg_temp
AS $function$
BEGIN
  IF TG_OP='INSERT' THEN
    IF NEW.terminal_at IS NOT NULL THEN
      RAISE EXCEPTION USING ERRCODE='23514', MESSAGE='terminal timestamp is database owned';
    END IF;
  ELSE
    IF NEW.terminal_at IS DISTINCT FROM OLD.terminal_at THEN
      RAISE EXCEPTION USING ERRCODE='23514', MESSAGE='terminal timestamp is database owned';
    END IF;
    IF OLD.state IN ('sent','failed','cancelled') THEN
      IF NEW.state <> OLD.state THEN
        RAISE EXCEPTION USING ERRCODE='23514', MESSAGE='terminal notification state is absorbing';
      END IF;
      NEW.terminal_at := OLD.terminal_at;
      NEW.recipient := NULL;
      RETURN NEW;
    END IF;
  END IF;
  IF NEW.state IN ('sent','failed','cancelled') THEN
    NEW.terminal_at := clock_timestamp();
    NEW.recipient := NULL;
  ELSE
    NEW.terminal_at := NULL;
  END IF;
  RETURN NEW;
END
$function$;
ALTER FUNCTION public.notification_outbox_terminal_guard() OWNER TO cp_owner;
REVOKE ALL ON FUNCTION public.notification_outbox_terminal_guard() FROM PUBLIC;

CREATE FUNCTION public.property_key_deleted_guard() RETURNS trigger
LANGUAGE plpgsql SECURITY INVOKER
SET search_path = pg_catalog, public, pg_temp
AS $function$
BEGIN
  IF current_user <> 'cp_owner' AND
     ((TG_OP <> 'INSERT' AND OLD.status='deleted') OR (TG_OP <> 'DELETE' AND NEW.status='deleted')) THEN
    RAISE EXCEPTION USING ERRCODE='42501', MESSAGE='deleted property keys require owner function';
  END IF;
  IF TG_OP='DELETE' THEN RETURN OLD; END IF;
  RETURN NEW;
END
$function$;
ALTER FUNCTION public.property_key_deleted_guard() OWNER TO cp_owner;
REVOKE ALL ON FUNCTION public.property_key_deleted_guard() FROM PUBLIC;

CREATE FUNCTION public.membership_owner_serialize() RETURNS trigger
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
  IF TG_OP='INSERT' THEN parent_ids := ARRAY[NEW.organization_id];
  ELSIF TG_OP='DELETE' THEN parent_ids := ARRAY[OLD.organization_id];
  ELSE parent_ids := ARRAY[OLD.organization_id,NEW.organization_id]; END IF;
  FOR parent_id IN SELECT DISTINCT x FROM unnest(parent_ids) AS x ORDER BY x LOOP
    -- A real row version, rather than a bare lock, forces stale RR writers to abort.
    UPDATE public.organization SET name=name WHERE id=parent_id;
  END LOOP;
  IF TG_OP='DELETE' THEN RETURN OLD; END IF;
  RETURN NEW;
END
$function$;
ALTER FUNCTION public.membership_owner_serialize() OWNER TO cp_owner;
REVOKE ALL ON FUNCTION public.membership_owner_serialize() FROM PUBLIC;

CREATE FUNCTION public.membership_owner_check() RETURNS trigger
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
ALTER FUNCTION public.membership_owner_check() OWNER TO cp_owner;
REVOKE ALL ON FUNCTION public.membership_owner_check() FROM PUBLIC;

CREATE TRIGGER notification_outbox_terminal BEFORE INSERT OR UPDATE ON public.notification_outbox
FOR EACH ROW EXECUTE FUNCTION public.notification_outbox_terminal_guard();
CREATE TRIGGER property_key_deleted BEFORE INSERT OR UPDATE OR DELETE ON public.property_key_registry
FOR EACH ROW EXECUTE FUNCTION public.property_key_deleted_guard();
CREATE TRIGGER membership_serialize BEFORE INSERT OR UPDATE OR DELETE ON public.membership
FOR EACH ROW EXECUTE FUNCTION public.membership_owner_serialize();
CREATE CONSTRAINT TRIGGER membership_last_owner AFTER INSERT OR UPDATE OR DELETE ON public.membership
DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION public.membership_owner_check();
CREATE CONSTRAINT TRIGGER organization_initial_owner AFTER INSERT OR UPDATE OF id, lifecycle_state ON public.organization
DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION public.membership_owner_check();

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
