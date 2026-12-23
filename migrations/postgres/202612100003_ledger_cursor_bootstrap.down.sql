-- Drop the initial ledger_cursor bootstrap; an existing cursor row stays.
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

DROP FUNCTION IF EXISTS public.ledger_cursor_bootstrap(uuid, bytea, jsonb);

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
