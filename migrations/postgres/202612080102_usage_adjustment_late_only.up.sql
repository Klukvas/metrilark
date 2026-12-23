-- 3-03 S3: ledger_writer may INSERT usage_adjustment only with kind='late'.
-- correction/credit stay for usage_adjustment_insert (S7) / operator path.
-- Owner and SECURITY DEFINER helpers are unaffected (session_user check).
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

CREATE FUNCTION public.usage_adjustment_ledger_writer_late_only()
RETURNS trigger
LANGUAGE plpgsql
SET search_path = pg_catalog, public, pg_temp
AS $function$
BEGIN
  IF session_user OPERATOR(pg_catalog.=) 'ledger_writer'::pg_catalog.name
     AND NEW.kind IS DISTINCT FROM 'late' THEN
    RAISE EXCEPTION 'permission denied: ledger_writer may insert usage_adjustment only with kind=late'
      USING ERRCODE = '42501';
  END IF;
  RETURN NEW;
END;
$function$;

ALTER FUNCTION public.usage_adjustment_ledger_writer_late_only() OWNER TO cp_owner;
REVOKE ALL ON FUNCTION public.usage_adjustment_ledger_writer_late_only() FROM PUBLIC;

CREATE TRIGGER usage_adjustment_ledger_writer_late_only
  BEFORE INSERT ON public.usage_adjustment
  FOR EACH ROW
  EXECUTE FUNCTION public.usage_adjustment_ledger_writer_late_only();

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
