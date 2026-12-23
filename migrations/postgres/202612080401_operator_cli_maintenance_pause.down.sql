-- 3-13: revoke maintenance_pause SELECT from cp_operator_cli.
SET LOCAL ROLE cp_owner;
REVOKE SELECT ("actor", "job", "paused_at", "reason") ON TABLE public."maintenance_pause" FROM "cp_operator_cli";
RESET ROLE;
