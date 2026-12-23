-- 4-08 P4: drop the two infrastructure logins. They own nothing and hold no
-- object privilege except the one EXECUTE the up granted (cp_monitor on
-- pg_ls_waldir(), no grant option). If either holds anything else now (a
-- manual grant, an object created through another path, the EXECUTE widened
-- or missing, a membership other than the up's pg_read_all_stats), stop
-- instead of reassigning or revoking what this migration never created.
-- DROP ROLE removes the role settings.
DO $owned$
DECLARE
  waldir constant oid := 'pg_catalog.pg_ls_waldir()'::pg_catalog.regprocedure;
  holder text;
BEGIN
  SELECT r.rolname INTO holder FROM pg_catalog.pg_shdepend d
  JOIN pg_catalog.pg_roles r ON r.oid = d.refobjid
  WHERE d.refclassid = 'pg_catalog.pg_authid'::pg_catalog.regclass
    AND r.rolname = ANY (ARRAY['cp_replicator','cp_monitor'])
    AND d.deptype IN ('o','a','i','r')
    AND NOT (r.rolname = 'cp_monitor' AND d.deptype = 'a'
             AND d.classid = 'pg_catalog.pg_proc'::pg_catalog.regclass AND d.objid = waldir
             AND d.dbid = (SELECT oid FROM pg_catalog.pg_database WHERE datname = pg_catalog.current_database()))
  LIMIT 1;
  IF holder IS NOT NULL THEN
    RAISE EXCEPTION 'control plane infrastructure login still owns or holds privileges: %', holder;
  END IF;
  IF (SELECT pg_catalog.array_agg(a.privilege_type || ':' || a.is_grantable::text || ':' || pg_catalog.pg_get_userbyid(a.grantor)::text)
      FROM pg_catalog.pg_proc p CROSS JOIN LATERAL pg_catalog.aclexplode(p.proacl) a
      WHERE p.oid = waldir AND a.grantee = 'cp_monitor'::pg_catalog.regrole)
     IS DISTINCT FROM ARRAY['EXECUTE:false:postgres'] THEN
    RAISE EXCEPTION 'control plane infrastructure login: cp_monitor EXECUTE on pg_ls_waldir() is not exactly what the up granted';
  END IF;
  IF (SELECT pg_catalog.array_agg(ARRAY[pg_catalog.pg_get_userbyid(m.roleid)::text, pg_catalog.pg_get_userbyid(m.member)::text,
                                        m.inherit_option::text, m.set_option::text, m.admin_option::text])
      FROM pg_catalog.pg_auth_members m JOIN pg_catalog.pg_roles r ON r.oid IN (m.roleid, m.member)
      WHERE r.rolname = ANY (ARRAY['cp_replicator','cp_monitor']))
     IS DISTINCT FROM ARRAY[ARRAY['pg_read_all_stats','cp_monitor','true','false','false']] THEN
    RAISE EXCEPTION 'control plane infrastructure login: memberships are not exactly what the up granted';
  END IF;
END
$owned$;

REVOKE EXECUTE ON FUNCTION pg_catalog.pg_ls_waldir() FROM cp_monitor;
REVOKE pg_read_all_stats FROM cp_monitor;
DROP ROLE cp_monitor;
DROP ROLE cp_replicator;
