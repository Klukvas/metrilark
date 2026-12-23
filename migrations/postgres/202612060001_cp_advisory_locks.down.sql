-- Restore PUBLIC EXECUTE on advisory functions as the catalog had it (NULL ACL),
-- drop the salt leader wrappers, revoke the narrow direct grants of the up.
REVOKE EXECUTE ON FUNCTION
  pg_catalog.pg_try_advisory_lock(bigint),
  pg_catalog.pg_advisory_xact_lock(bigint),
  pg_catalog.pg_advisory_xact_lock(integer, integer)
  FROM cp_api;
REVOKE EXECUTE ON FUNCTION
  pg_catalog.pg_try_advisory_lock(bigint),
  pg_catalog.pg_advisory_unlock(bigint),
  pg_catalog.pg_advisory_xact_lock(bigint),
  pg_catalog.pg_advisory_xact_lock(integer, integer)
  FROM cp_owner;

GRANT EXECUTE ON FUNCTION
  pg_catalog.pg_advisory_lock(bigint),
  pg_catalog.pg_advisory_lock(integer, integer),
  pg_catalog.pg_advisory_lock_shared(bigint),
  pg_catalog.pg_advisory_lock_shared(integer, integer),
  pg_catalog.pg_advisory_unlock(bigint),
  pg_catalog.pg_advisory_unlock(integer, integer),
  pg_catalog.pg_advisory_unlock_all(),
  pg_catalog.pg_advisory_unlock_shared(bigint),
  pg_catalog.pg_advisory_unlock_shared(integer, integer),
  pg_catalog.pg_advisory_xact_lock(bigint),
  pg_catalog.pg_advisory_xact_lock(integer, integer),
  pg_catalog.pg_advisory_xact_lock_shared(bigint),
  pg_catalog.pg_advisory_xact_lock_shared(integer, integer),
  pg_catalog.pg_try_advisory_lock(bigint),
  pg_catalog.pg_try_advisory_lock(integer, integer),
  pg_catalog.pg_try_advisory_lock_shared(bigint),
  pg_catalog.pg_try_advisory_lock_shared(integer, integer),
  pg_catalog.pg_try_advisory_xact_lock(bigint),
  pg_catalog.pg_try_advisory_xact_lock(integer, integer),
  pg_catalog.pg_try_advisory_xact_lock_shared(bigint),
  pg_catalog.pg_try_advisory_xact_lock_shared(integer, integer)
  TO PUBLIC;

-- The GRANT leaves an explicit ACL that says what the default says. Before this
-- migration these functions had no ACL at all; restore NULL where the ACL is
-- exactly the default one so a foreign grant is never dropped here.
UPDATE pg_catalog.pg_proc AS p SET proacl = NULL
WHERE p.pronamespace = 'pg_catalog'::pg_catalog.regnamespace AND p.proname LIKE '%advisory%'
  AND (SELECT pg_catalog.array_agg(a::text ORDER BY a::text) FROM pg_catalog.unnest(p.proacl) AS a)
    = (SELECT pg_catalog.array_agg(a::text ORDER BY a::text) FROM pg_catalog.unnest(pg_catalog.acldefault('f', p.proowner)) AS a);

DROP FUNCTION public.salt_leader_release();
DROP FUNCTION public.salt_leader_try();
