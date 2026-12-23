-- R-22 addition (2026-12-20). control_plane_purge deletes the organization's
-- invitations (ADR-0007 p. 12); their tokens and letters reference them ON
-- DELETE RESTRICT and must go first, in the same transaction. The runner gets
-- no grant on one_time_token or notification_outbox (they hold every user's
-- tokens and mail): the scope comes from an organization job in
-- deleting.purging, never from the caller. Returns how many rows went.
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;
CREATE FUNCTION public.invitation_mail_purge(job uuid)
RETURNS integer
LANGUAGE plpgsql VOLATILE SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
DECLARE
  org uuid;
  tokens integer;
  letters integer;
BEGIN
  IF session_user <> ALL (ARRAY['cp_deletion_runner']::name[]) THEN
    RAISE EXCEPTION USING ERRCODE='42501', MESSAGE='unauthorized function caller';
  END IF;
  SELECT j.organization_id INTO org
    FROM public.deletion_job j
   WHERE j.id=invitation_mail_purge.job AND j.kind='organization'
     AND j.project_id IS NULL AND j.state='deleting.purging';
  IF NOT FOUND THEN
    RAISE EXCEPTION USING ERRCODE='22023', MESSAGE='invalid invitation purge job';
  END IF;
  DELETE FROM public.one_time_token t
   WHERE t.invitation_id IN (SELECT i.id FROM public.invitation i WHERE i.organization_id=org);
  GET DIAGNOSTICS tokens = ROW_COUNT;
  DELETE FROM public.notification_outbox o
   WHERE o.invitation_id IN (SELECT i.id FROM public.invitation i WHERE i.organization_id=org);
  GET DIAGNOSTICS letters = ROW_COUNT;
  RETURN tokens + letters;
END
$function$;
REVOKE ALL ON FUNCTION public.invitation_mail_purge(uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION public.invitation_mail_purge(uuid) TO cp_deletion_runner;
RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
