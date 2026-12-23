-- Restore the 2-01 closed roles: remove only what the up added and keep
-- their 2-01 settings (not RESET ALL). Refuse when either role holds more
-- (or other) than the up gave it, so nothing is left behind or revoked by
-- accident; a per-database setting of either role also refuses. The up's
-- two ACL entries are the only dependencies allowed:
-- CONNECT on this database and EXECUTE on pg_ls_waldir() in this database.
DO $infra_logins$
DECLARE
  roles oid[] := ARRAY['monitor'::regrole::oid, 'replicator'::regrole::oid];
  database_oid oid := (SELECT oid FROM pg_catalog.pg_database WHERE datname = current_database());
  waldir oid := 'pg_catalog.pg_ls_waldir()'::regprocedure::oid;
BEGIN
  IF (SELECT array_agg(ARRAY[pg_get_userbyid(roleid)::text, pg_get_userbyid(member)::text, inherit_option::text,
                             set_option::text, admin_option::text])
        FROM pg_catalog.pg_auth_members WHERE roleid = ANY (roles) OR member = ANY (roles))
     IS DISTINCT FROM ARRAY[ARRAY['pg_read_all_stats', 'monitor', 'true', 'false', 'false']]
  OR (SELECT array_agg(a.privilege_type || ':' || a.is_grantable::text)
        FROM pg_catalog.pg_database d CROSS JOIN LATERAL aclexplode(d.datacl) a
       WHERE d.oid = database_oid AND a.grantee = 'monitor'::regrole)
     IS DISTINCT FROM ARRAY['CONNECT:false']
  OR (SELECT array_agg(a.privilege_type || ':' || a.is_grantable::text)
        FROM pg_catalog.pg_proc p CROSS JOIN LATERAL aclexplode(p.proacl) a
       WHERE p.oid = waldir AND a.grantee = 'monitor'::regrole)
     IS DISTINCT FROM ARRAY['EXECUTE:false']
  OR EXISTS (
    SELECT FROM pg_catalog.pg_shdepend
     WHERE refclassid = 'pg_authid'::regclass AND refobjid = ANY (roles)
       AND deptype IN ('o','a','i','r')
       AND NOT (deptype = 'a' AND refobjid = 'monitor'::regrole
                AND ((dbid = 0 AND classid = 'pg_database'::regclass AND objid = database_oid)
                  OR (dbid = database_oid AND classid = 'pg_proc'::regclass AND objid = waldir)))
  )
  -- A setting added later in one database would outlive the down.
  OR EXISTS (
    SELECT FROM pg_catalog.pg_db_role_setting
     WHERE setrole = ANY (roles) AND setdatabase <> 0
  ) THEN
    RAISE EXCEPTION 'journal infra logins still own or hold more than the up granted';
  END IF;
  EXECUTE pg_catalog.format('REVOKE CONNECT ON DATABASE %I FROM monitor', current_database());
END
$infra_logins$;

REVOKE EXECUTE ON FUNCTION pg_catalog.pg_ls_waldir() FROM monitor;
ALTER ROLE replicator NOLOGIN CONNECTION LIMIT -1;
ALTER ROLE monitor NOLOGIN CONNECTION LIMIT -1;
-- A verifier set by the deployment must not outlive the LOGIN it was set for.
ALTER ROLE replicator PASSWORD NULL;
ALTER ROLE monitor PASSWORD NULL;
REVOKE pg_read_all_stats FROM monitor;
ALTER ROLE monitor SET statement_timeout = '10s';
ALTER ROLE monitor RESET default_transaction_read_only;
