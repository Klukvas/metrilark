GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

DROP TRIGGER IF EXISTS usage_adjustment_ledger_writer_late_only ON public.usage_adjustment;
DROP FUNCTION IF EXISTS public.usage_adjustment_ledger_writer_late_only();

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
