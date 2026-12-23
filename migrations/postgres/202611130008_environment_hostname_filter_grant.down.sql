-- Ticket 1-06: only the mutable hostname-filter flag is writable by cp_api.
SET LOCAL ROLE cp_owner;
REVOKE UPDATE ("hostname_filter_enabled") ON TABLE public."environment" FROM "cp_api";
RESET ROLE;
