-- 3-02 S2: drop event_name_registry and revoke registry grants introduced here.
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

REVOKE ALL ON TABLE public."event_name_registry" FROM "cp_collector";
REVOKE ALL ON TABLE public."property_key_registry" FROM "cp_collector";
REVOKE ALL ON TABLE public."event_name_registry" FROM "cp_readonly";
REVOKE ALL ON TABLE public."event_name_registry" FROM "cp_api";
DROP TABLE public."event_name_registry";

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
