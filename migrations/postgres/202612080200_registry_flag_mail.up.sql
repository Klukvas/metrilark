-- 3-04 S5: enqueue registry-flag letters from cp_collector without key/event names.
-- SECURITY DEFINER inserts outbox rows for owner+admin; HMAC is a fixed sentinel
-- (same pattern as organization.owner_assigned): addressed by user_id at send time.

CREATE OR REPLACE FUNCTION public.registry_flag_mail(p_project_id uuid, p_kind text)
RETURNS void
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
DECLARE
  org uuid;
  uid uuid;
BEGIN
  IF p_kind NOT IN (
    'registry.property_key_auto_denied',
    'registry.property_key_probable_identifier',
    'registry.event_name_probable_identifier',
    'registry.event_names_over_daily_limit'
  ) THEN
    RAISE EXCEPTION 'invalid registry mail kind';
  END IF;
  SELECT organization_id INTO org FROM public.project WHERE id = p_project_id;
  IF org IS NULL THEN
    RETURN;
  END IF;
  FOR uid IN
    SELECT m.user_id
    FROM public.membership m
    WHERE m.organization_id = org
      AND m.role IN ('owner', 'admin')
    ORDER BY m.user_id
  LOOP
    INSERT INTO public.notification_outbox (
      kind, user_id, organization_id, project_id, recipient_limit_hmac
    ) VALUES (
      p_kind, uid, org, p_project_id, decode(repeat('00', 32), 'hex')
    );
  END LOOP;
END
$function$;

ALTER FUNCTION public.registry_flag_mail(uuid, text) OWNER TO cp_owner;
REVOKE ALL ON FUNCTION public.registry_flag_mail(uuid, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION public.registry_flag_mail(uuid, text) TO cp_collector;
