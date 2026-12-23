-- Install only during separately authorized phase-2 preparation.
CREATE FUNCTION journal.lock_keys_received(bigint[]) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE
  received_at timestamptz := clock_timestamp();
BEGIN
  PERFORM pg_advisory_xact_lock(key) FROM unnest($1) key ORDER BY key;
  -- EXTRACT returns numeric; microsecond precision makes this product integral.
  RETURN (EXTRACT(EPOCH FROM received_at) * 1000000)::bigint;
END
$$;
REVOKE EXECUTE ON FUNCTION journal.lock_keys_received(bigint[]) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION journal.lock_keys_received(bigint[]) TO ingest_writer;
