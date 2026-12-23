-- 4-07 S21b (orchestrator decision 2026-12-17, decisions.md): `ch restore
-- gaps` writes a data_gaps row for every environment, including one that
-- existed only in the window the restore lost and so has no ClickHouse rows.
-- Ids only, no personal data; every other column of environment stays
-- refused to cp_restore.
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

GRANT SELECT ("id", "project_id") ON TABLE public."environment" TO "cp_restore";

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
