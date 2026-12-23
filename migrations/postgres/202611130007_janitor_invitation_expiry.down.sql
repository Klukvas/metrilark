-- Takes back exactly the grants of the up migration; the 0003 ones stay.
SET LOCAL ROLE cp_owner;
REVOKE UPDATE ("closed_at", "state") ON TABLE public."invitation" FROM "cp_janitor";
REVOKE SELECT ("expires_at") ON TABLE public."invitation" FROM "cp_janitor";
RESET ROLE;
