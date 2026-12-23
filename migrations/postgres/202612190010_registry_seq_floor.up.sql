-- R-16 (decided by delegation 2026-12-19): a copy that holds entries but
-- applies none leaves deletion_registry_seq below the held numbers, so a new
-- fence could take a held number and the later --confirm would hit 23505.
-- registry reconcile raises the sequence to max(copy, journal cursor,
-- verified voids) before it applies anything, through this function; deletion_registry_restore keeps its insert-only body.
--   deletion_registry_seq_floor - raises deletion_registry_seq to at least
--     registry_seq, never lowers it; under the registry advisory lock every
--     nextval of the sequence takes first. Returns the highest number already
--     handed out or burnt (the next nextval is above it). A value above 2^53
--     is refused with 22023.
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

CREATE FUNCTION public.deletion_registry_seq_floor(registry_seq bigint) RETURNS bigint
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
DECLARE current_seq bigint;
BEGIN
  IF session_user <> ALL (ARRAY['cp_failover']::name[]) THEN
    RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'unauthorized function caller';
  END IF;
  -- 2^53, the reconcile copy bound (MAX_COPY_SEQ): no real registry gets
  -- near it, and a forged number above it must not pin the sequence.
  IF deletion_registry_seq_floor.registry_seq IS NULL OR deletion_registry_seq_floor.registry_seq<1
     OR deletion_registry_seq_floor.registry_seq>9007199254740992 THEN
    RAISE EXCEPTION USING ERRCODE='22023', MESSAGE='invalid registry floor';
  END IF;
  -- The read and the setval below must not interleave with a nextval.
  PERFORM pg_catalog.pg_advisory_xact_lock(1296389196::bigint);
  -- An unused sequence hands out last_value itself next.
  SELECT CASE WHEN s.is_called THEN s.last_value ELSE s.last_value-1 END INTO current_seq
  FROM public.deletion_registry_seq s;
  IF current_seq>=deletion_registry_seq_floor.registry_seq THEN
    RETURN current_seq;
  END IF;
  RETURN pg_catalog.setval('public.deletion_registry_seq'::regclass,deletion_registry_seq_floor.registry_seq,true);
END
$function$;
ALTER FUNCTION public.deletion_registry_seq_floor(bigint) OWNER TO cp_owner;
REVOKE ALL ON FUNCTION public.deletion_registry_seq_floor(bigint) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION public.deletion_registry_seq_floor(bigint) TO cp_failover;

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
