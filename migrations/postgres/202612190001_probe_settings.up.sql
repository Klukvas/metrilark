-- 4-08 S13. The probe inserts just the foreign key. Every setting takes
-- its database default, including settings added in a later migration.
SET LOCAL ROLE cp_owner;
GRANT INSERT ("project_id") ON TABLE public."project_settings" TO "cp_operator_cli";
RESET ROLE;
