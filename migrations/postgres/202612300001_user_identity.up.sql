-- ADR-0014: the link between an account and its Google identity.
-- Expand only: a new table, two more account actions, and an account deletion
-- that also removes the link. The previous binary neither reads the table nor
-- writes the actions; its recovery still removes the link through the trigger.
-- The link keeps the opaque provider subject and nothing else of the profile.
-- Locks: SHARE ROW EXCLUSIVE on user for the foreign key and ACCESS EXCLUSIVE
-- on account_event for its CHECK, the scan that validates it and the trigger,
-- both given up after 5 s of waiting. Replacing the function locks no table.
SET LOCAL lock_timeout = '5s';
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;
CREATE TABLE public.user_identity (
  user_id uuid NOT NULL REFERENCES public.user (id) ON DELETE RESTRICT,
  provider text NOT NULL CHECK (provider IN ('google')),
  subject text NOT NULL CHECK (octet_length(subject) BETWEEN 1 AND 255),
  created_at timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (user_id, provider),
  UNIQUE (provider, subject)
);
ALTER TABLE public.user_identity OWNER TO cp_owner;
REVOKE ALL ON TABLE public.user_identity FROM PUBLIC;
ALTER TABLE public.user_identity ALTER COLUMN provider SET STATISTICS 0;
ALTER TABLE public.user_identity ALTER COLUMN subject SET STATISTICS 0;
GRANT SELECT (user_id, provider, subject, created_at),
  INSERT (user_id, provider, subject),
  DELETE
  ON public.user_identity TO cp_api;
GRANT DELETE ON public.user_identity TO cp_failover;
GRANT SELECT (user_id), DELETE ON public.user_identity TO cp_operator_cli;
GRANT SELECT (user_id, provider, created_at) ON public.user_identity TO cp_readonly;
ALTER TABLE public.account_event DROP CONSTRAINT account_event_action_check;
ALTER TABLE public.account_event ADD CONSTRAINT account_event_action_check
  CHECK (action IN ('login.succeeded', 'login.failed', 'logout', 'session.revoked', 'sessions.revoked_others', 'password.changed', 'password.disabled', 'email.changed', 'recovery.completed', 'reauth.succeeded', 'reauth.failed', 'google.linked', 'google.unlinked')) NOT VALID;
ALTER TABLE public.account_event VALIDATE CONSTRAINT account_event_action_check;
-- Recovery ends every other way into the account. The rule lives here, not in
-- the API alone, so a recovery made by the previous binary during a rollback
-- also removes the link, in its own transaction.
CREATE FUNCTION public.user_identity_recovery_unlink() RETURNS trigger
LANGUAGE plpgsql SECURITY INVOKER
SET search_path = pg_catalog, public, pg_temp
AS $function$
BEGIN
  DELETE FROM public.user_identity WHERE user_id=NEW.user_id;
  RETURN NULL;
END
$function$;
ALTER FUNCTION public.user_identity_recovery_unlink() OWNER TO cp_owner;
REVOKE ALL ON FUNCTION public.user_identity_recovery_unlink() FROM PUBLIC;
CREATE TRIGGER user_identity_recovery_unlink AFTER INSERT ON public.account_event
  FOR EACH ROW WHEN (NEW.action = 'recovery.completed') EXECUTE FUNCTION public.user_identity_recovery_unlink();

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
  DELETE FROM public.user_identity WHERE user_id=uid;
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
