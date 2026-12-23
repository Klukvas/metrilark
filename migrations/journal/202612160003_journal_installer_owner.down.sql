-- Closes reserve_generation to failover again, gives the installer back to
-- journal_maint with its 2-01 ACL (owner journal_maint, explicit EXECUTE for
-- journal_owner) and drops journal_installer with its membership and settings.
REVOKE EXECUTE ON FUNCTION journal.reserve_generation(integer, uuid, uuid, uuid, jsonb) FROM failover;
ALTER FUNCTION journal.install_generation_bounds(integer) OWNER TO journal_maint;
REVOKE journal_maint FROM journal_installer;
DROP ROLE journal_installer;
