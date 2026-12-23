-- 4-07 S4: close the installer, then open reserve_generation to failover
-- (K-12, D-4; owner approval 2026-12-16 «Yes, new role»; ADR-0001 §4а).
--
-- reserve_generation runs journal.install_generation_bounds, which the LOGIN
-- journal_maint owned and so could change (ALTER, CREATE OR REPLACE). The
-- installer runs ALTER SEQUENCE on journal.event_seq, and PostgreSQL 18 lets
-- only the owner of that sequence do it: no privilege grants it, and an
-- identity sequence keeps the owner of its table, journal_maint. SET ROLE is
-- refused inside SECURITY DEFINER, so the owner's rights must be inherited.
--
-- The installer goes to a new NOLOGIN journal_installer that inherits
-- journal_maint's rights through one membership (INHERIT TRUE, SET FALSE,
-- ADMIN FALSE) and owns nothing else. journal_maint is not a member of it, so
-- it can no longer change the installer. journal_owner, the owner of every
-- other definer routine, gets no membership: the 2-40 rule «journal_owner
-- holds no DML on journal_maint tables» stays. EXECUTE on the installer stays
-- only with journal_owner (reserve_generation). Only after that failover
-- gets EXECUTE on reserve_generation.
CREATE ROLE journal_installer NOLOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOINHERIT NOREPLICATION NOBYPASSRLS;
ALTER ROLE journal_installer SET search_path = pg_catalog, journal, pg_temp;
ALTER ROLE journal_installer SET log_parameter_max_length = '0';
ALTER ROLE journal_installer SET log_parameter_max_length_on_error = '0';
ALTER ROLE journal_installer SET log_error_verbosity = 'terse';
ALTER ROLE journal_installer SET log_statement = 'none';
ALTER ROLE journal_installer SET log_min_duration_statement = '-1';
ALTER ROLE journal_installer SET statement_timeout = '10s';
ALTER ROLE journal_installer SET transaction_timeout = '30s';
ALTER ROLE journal_installer SET lock_timeout = '1s';
ALTER ROLE journal_installer SET idle_in_transaction_session_timeout = '5s';
ALTER ROLE journal_installer SET synchronous_commit = 'local';
GRANT journal_maint TO journal_installer WITH INHERIT TRUE, SET FALSE, ADMIN FALSE;

-- The ACL follows the owner: {journal_installer=X/..., journal_owner=X/...}.
ALTER FUNCTION journal.install_generation_bounds(integer) OWNER TO journal_installer;

GRANT EXECUTE ON FUNCTION journal.reserve_generation(integer, uuid, uuid, uuid, jsonb) TO failover;
