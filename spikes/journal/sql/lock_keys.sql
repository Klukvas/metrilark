CREATE FUNCTION journal.lock_keys(bigint[]) RETURNS void LANGUAGE plpgsql AS $$
BEGIN
  PERFORM pg_advisory_xact_lock(key) FROM unnest($1) key ORDER BY key;
END
$$;
REVOKE EXECUTE ON FUNCTION journal.lock_keys(bigint[]) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION journal.lock_keys(bigint[]) TO ingest_writer;
