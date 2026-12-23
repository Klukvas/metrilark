-- 3-01: revoke cp_collector retention grants and return the role to NOLOGIN.
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

REVOKE ALL ON TABLE public."frozen_day_digest" FROM "cp_collector";
REVOKE ALL ON TABLE public."data_gaps" FROM "cp_collector";
REVOKE ALL ON TABLE public."organization" FROM "cp_collector";
REVOKE ALL ON TABLE public."organization_billing_state" FROM "cp_collector";
REVOKE ALL ON TABLE public."deletion_registry" FROM "cp_collector";
REVOKE ALL ON TABLE public."registry_hold" FROM "cp_collector";
REVOKE ALL ON TABLE public."maintenance_pause" FROM "cp_collector";
REVOKE ALL ON TABLE public."project" FROM "cp_collector";
REVOKE USAGE ON SCHEMA public FROM "cp_collector";

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
ALTER ROLE cp_collector NOLOGIN;
