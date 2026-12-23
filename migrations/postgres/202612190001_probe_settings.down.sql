SET LOCAL ROLE cp_owner;
REVOKE INSERT ("project_id") ON TABLE public."project_settings" FROM "cp_operator_cli";
RESET ROLE;
