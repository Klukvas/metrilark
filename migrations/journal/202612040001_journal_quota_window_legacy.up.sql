-- 2-06: N-1 `budget_sampler` still inserts quota rows without `window_start`.
-- The 2-38 CHECK rejects that row, the cycle transaction rolls back, and the
-- previous binary can no longer accept events on this schema. The trigger
-- stamps the column for that role only. A direct insert that omits the window
-- still fails the CHECK, which is what the schema fixture requires.
-- The stamp is `written_at`. That is not a control-plane window start, so
-- admission of the current binary does not add the count to the current window.
SET LOCAL ROLE journal_owner;
SET LOCAL lock_timeout = '1s';

CREATE FUNCTION journal.budget_snapshot_legacy_window()
RETURNS trigger
LANGUAGE plpgsql
VOLATILE
SECURITY INVOKER
SET search_path = pg_catalog, pg_temp
AS $function$
BEGIN
  IF session_user OPERATOR(pg_catalog.=) 'budget_sampler'::pg_catalog.name
     AND NEW.scope OPERATOR(pg_catalog.=) 'quota'::text
     AND NEW.window_start IS NULL THEN
    NEW.window_start := NEW.written_at;
  END IF;
  RETURN NEW;
END
$function$;

CREATE TRIGGER budget_snapshot_legacy_window
  BEFORE INSERT OR UPDATE ON journal.budget_snapshot
  FOR EACH ROW
  EXECUTE FUNCTION journal.budget_snapshot_legacy_window();

RESET ROLE;

REVOKE ALL ON FUNCTION journal.budget_snapshot_legacy_window() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION journal.budget_snapshot_legacy_window() TO budget_sampler;
