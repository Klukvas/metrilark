-- 3-13: cp_operator_cli SELECT maintenance_pause to verify all/deletion_runner
-- before and between quarantine reprocess batches (same lock as builder/deletion).
SET LOCAL ROLE cp_owner;
GRANT SELECT ("actor", "job", "paused_at", "reason") ON TABLE public."maintenance_pause" TO "cp_operator_cli";
RESET ROLE;
