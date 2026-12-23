-- Removes only the S4 journal_guard allowlist and the allow_degraded flag.
REVOKE INSERT, UPDATE ON journal.guard_disk FROM journal_guard;
REVOKE SELECT, INSERT, DELETE ON journal.durability_log FROM journal_guard;
REVOKE USAGE ON SCHEMA journal FROM journal_guard;
DO $database$
BEGIN
  EXECUTE pg_catalog.format('ALTER DATABASE %I RESET journal.allow_degraded', pg_catalog.current_database());
  EXECUTE pg_catalog.format('REVOKE CONNECT ON DATABASE %I FROM journal_guard', pg_catalog.current_database());
END
$database$;
ALTER ROLE journal_guard NOLOGIN;
REVOKE pg_monitor FROM journal_guard;
REVOKE pg_signal_backend FROM journal_guard;
REVOKE EXECUTE ON FUNCTION pg_catalog.pg_reload_conf() FROM journal_guard;
REVOKE ALTER SYSTEM ON PARAMETER synchronous_standby_names FROM journal_guard;
