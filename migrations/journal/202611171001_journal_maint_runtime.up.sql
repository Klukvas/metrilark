-- 2-01 S5: the actual journal_maint session for partition lifecycle and readback
-- (ADR-0001 §5 «Жизненный цикл партиций», §7, §12; model «Роли journal-pg»;
-- decision В-3 of the S5 council). journal_maint gets LOGIN without a password:
-- credentials are deployment state (S8 compose, runbooks), never a migration.
--
-- Hourly leaves live in their own schema journal_part (owner journal_owner,
-- PUBLIC closed, USAGE and CREATE only for journal_maint). No role or routine
-- has journal_part in its search_path. journal_maint gets no CREATE on schema
-- journal, no TEMP and no file-read right. It may create tables, never its own
-- code: USAGE on the languages plpgsql and sql is revoked from PUBLIC and kept
-- only for journal_owner, which creates every journal routine. A function or
-- operator of journal_maint could otherwise take over overload resolution of
-- the S1–S4 roles and SECURITY DEFINER bodies (CVE-2018-1058 class).
ALTER ROLE journal_maint LOGIN;
DO $database$
BEGIN
  EXECUTE pg_catalog.format('GRANT CONNECT ON DATABASE %I TO journal_maint', pg_catalog.current_database());
END
$database$;
CREATE SCHEMA journal_part AUTHORIZATION journal_owner;
REVOKE ALL ON SCHEMA journal_part FROM PUBLIC;
GRANT USAGE, CREATE ON SCHEMA journal_part TO journal_maint;
REVOKE USAGE ON LANGUAGE plpgsql, sql FROM PUBLIC;
GRANT USAGE ON LANGUAGE plpgsql, sql TO journal_owner;
