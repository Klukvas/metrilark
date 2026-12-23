-- R-25. Resolve the owner of the retained project before applying a
-- tenant filter. No project settings or names are needed for this check.
GRANT SELECT ("id", "organization_id") ON TABLE public."project" TO "ledger_writer";
