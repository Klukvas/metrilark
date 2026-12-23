SET LOCAL ROLE cp_owner;
REVOKE EXECUTE ON FUNCTION public.ledger_recovery_seal() FROM ledger_writer;
DROP FUNCTION public.ledger_recovery_seal();
RESET ROLE;
