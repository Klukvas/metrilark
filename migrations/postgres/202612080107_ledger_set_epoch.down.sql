-- 3-03 S6 down: drop ledger_set_epoch and ledger_rebase_operation.
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

DROP FUNCTION IF EXISTS public.ledger_set_epoch(
  uuid, uuid, uuid, integer, bigint, bigint, uuid, uuid, integer, bigint, bigint, uuid, bytea
);

ALTER TABLE public.ledger_cursor
  DROP CONSTRAINT IF EXISTS ledger_cursor_ordinary_rebase_operation_id_fkey;

DROP TABLE IF EXISTS public.ledger_rebase_operation;

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
