-- Removes only the S5 journal_maint runtime rights, the language restriction
-- and the leaf schema (RESTRICT: refused while any leaf still lives there).
REVOKE USAGE ON LANGUAGE plpgsql, sql FROM journal_owner;
GRANT USAGE ON LANGUAGE plpgsql, sql TO PUBLIC;
DROP SCHEMA journal_part RESTRICT;
DO $database$
BEGIN
  EXECUTE pg_catalog.format('REVOKE CONNECT ON DATABASE %I FROM journal_maint', pg_catalog.current_database());
END
$database$;
ALTER ROLE journal_maint NOLOGIN;
