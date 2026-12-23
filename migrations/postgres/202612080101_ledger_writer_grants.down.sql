-- 3-03 S2: revoke ledger_writer grants and return the role to NOLOGIN.
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

REVOKE EXECUTE ON FUNCTION public.ledger_record_ordinary_seal(jsonb) FROM ledger_writer;
REVOKE ALL ON TABLE public."ledger_cursor" FROM "ledger_writer";
REVOKE ALL ON TABLE public."ledger_ordinary_seal" FROM "ledger_writer";
REVOKE ALL ON TABLE public."ledger_ordinary_seal_violation" FROM "ledger_writer";
REVOKE ALL ON TABLE public."usage_open" FROM "ledger_writer";
REVOKE ALL ON TABLE public."usage_ledger" FROM "ledger_writer";
REVOKE ALL ON TABLE public."usage_adjustment" FROM "ledger_writer";
REVOKE ALL ON TABLE public."quota_window_close" FROM "ledger_writer";
REVOKE ALL ON TABLE public."ledger_gap" FROM "ledger_writer";
REVOKE ALL ON TABLE public."plan_version" FROM "ledger_writer";
REVOKE ALL ON TABLE public."plan_window_credit" FROM "ledger_writer";
REVOKE ALL ON TABLE public."environment" FROM "ledger_writer";
REVOKE ALL ON TABLE public."deletion_registry" FROM "ledger_writer";
REVOKE ALL ON TABLE public."data_gaps" FROM "ledger_writer";
REVOKE USAGE ON SCHEMA public FROM ledger_writer;

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
ALTER ROLE ledger_writer NOLOGIN;
