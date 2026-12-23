"""4-08 S16. Run directly against an isolated, in-memory PostgreSQL 18 instance.

No host mounts, network peers, published ports or configured credentials.
The TCP sessions use SCRAM on the container's own loopback. A real stand's
operator source address still needs a separate HBA acceptance check.
"""
from __future__ import annotations

import json
import os
import re
from pathlib import Path
import secrets
import tempfile
import subprocess
import time
import unittest

ROOT = Path(__file__).resolve().parents[1]
MIGRATIONS = ROOT / "migrations/journal"
UP = MIGRATIONS / "202612190001_journal_operator.up.sql"
DOWN = MIGRATIONS / "202612190001_journal_operator.down.sql"
HBA = ROOT / "deploy/local-staging/journal-operator-hba.sh"
PRODUCTION_HBA = ROOT / "infra/templates/common/postgresql/journal-hba.conf.tmpl"
OPERATOR_ADDRESS = "${METRILARK_NETWORK_OPERATOR_WIREGUARD_ADDRESS}/32"
STAND_OPERATOR_LINE = re.compile(r"printf 'host (\S+) (\S+) %s/32 (\S+)\\n' \"\$address\"")
ROLE = "journal_operator"
ALLOWED = {
    "journal_meta": "dataset_id generation epoch activation_id phase maint_paused_at",
    "journal_cursor": "dataset_id activation_id epoch txid seq accepted_at processed_until",
    "ledger_position": "dataset_id activation_id epoch txid seq at",
    "sampler_cursor": "dataset_id activation_id epoch txid seq",
    "durability_log": "mode at from_lsn to_lsn caught_up_lsn",
    "guard_disk": "free_bytes at",
}


def production_operator_line() -> dict[str, object]:
    """The one production host line for the operator address, as fields."""
    lines = [line.split() for line in PRODUCTION_HBA.read_text().splitlines()
             if line.startswith("host") and OPERATOR_ADDRESS in line.split()]
    if len(lines) != 1:
        raise AssertionError(f"{PRODUCTION_HBA.name}: expected one operator line, found {len(lines)}")
    _, database, roles, _, method = lines[0]
    return {"database": database, "roles": roles.split(","), "method": method}


def stand_operator_lines() -> list[dict[str, object]]:
    return [{"database": database, "roles": roles.split(","), "method": method}
            for database, roles, method in STAND_OPERATOR_LINE.findall(HBA.read_text())]


# scripts/ci/tests/stand_restore_hba_test.py compares the two offline (no Docker).
class OperatorAudit(unittest.TestCase):
    def setUp(self) -> None:
        password = secrets.token_hex(32)
        self.operator_password = secrets.token_hex(32)
        self.container = subprocess.run(
            ["docker", "run", "--rm", "--pull=never", "--network", "none", "-d",
             "--tmpfs", "/var/lib/postgresql:rw,nosuid,nodev,size=512m",
             "-e", "POSTGRES_PASSWORD", "-e", "POSTGRES_DB=metrilark_journal",
             "-e", "POSTGRES_INITDB_ARGS=--auth-host=scram-sha-256",
             "-e", "STAND_JOURNAL_OPERATOR_IPV4=127.0.0.1", "--entrypoint", "/bin/bash",
             "postgres:18.6-bookworm", "-c", HBA.read_text(), "stand", "light-primary"],
            env={**os.environ, "POSTGRES_PASSWORD": password}, check=True,
            text=True, capture_output=True, timeout=30,
        ).stdout.strip()
        self.addCleanup(subprocess.run, ["docker", "stop", "-t", "2", self.container],
                        check=True, capture_output=True, timeout=15)
        for _ in range(100):
            if subprocess.run(["docker", "exec", self.container, "pg_isready", "-h", "127.0.0.1",
                               "-U", "postgres", "-d", "metrilark_journal"],
                              capture_output=True, timeout=5).returncode == 0:
                break
            time.sleep(0.2)
        else:
            self.fail("scratch PostgreSQL did not start")
        self.sql("".join(self.transaction(path) for path in sorted(MIGRATIONS.glob("*.up.sql"))
                         if path.name < UP.name))

    @staticmethod
    def transaction(path: Path) -> str:
        return f"BEGIN;\n{path.read_text()}\nCOMMIT;\n"

    def sql(self, sql: str, *, operator: bool = False, refuse: str | None = None) -> str:
        cmd = ["docker", "exec", "-i"]
        if operator:
            cmd += ["-e", "PGPASSWORD"]
        cmd += [self.container, "psql", "-XAtq", "-v", "ON_ERROR_STOP=1",
                "-v", "VERBOSITY=verbose", "-d", "metrilark_journal"]
        cmd += ["-h", "127.0.0.1", "-U", ROLE] if operator else ["-U", "postgres"]
        result = subprocess.run(cmd, input=sql, text=True, capture_output=True, timeout=30,
                                env={**os.environ, "PGPASSWORD": self.operator_password})
        if refuse:
            self.assertNotEqual(result.returncode, 0)
            self.assertIn(refuse, result.stderr)
        elif result.returncode:
            self.fail(result.stderr.replace(self.operator_password, "[redacted]")[:500])
        return result.stdout.strip()

    def hba(self, address: str, *, invalid: bool = False) -> None:
        # Exercise the inherited-command path too. The new rules go to the
        # active HBA only after rendering and validating the explicit address.
        # The active file is postgres's own in the sticky /tmp: root may not
        # open it for writing where fs.protected_regular is on (Ubuntu; not
        # Docker Desktop's VM), so its owner rewrites it.
        target = self.sql("SHOW hba_file")
        result = subprocess.run(
            ["docker", "exec", "--user", "postgres", "-e", f"STAND_JOURNAL_OPERATOR_IPV4={address}",
             "-e", f"TARGET={target}", self.container, "/bin/bash", "-c", HBA.read_text(), "stand", "command",
             'cat "$STAND_JOURNAL_HBA" > "$TARGET"'], capture_output=True, timeout=5,
        )
        if invalid:
            self.assertNotEqual(result.returncode, 0)
            self.assertIn(b"must name one IPv4 host", result.stderr)
            return
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.sql("SELECT count(*) FROM pg_hba_file_rules WHERE error IS NOT NULL"), "0")
        before = self.sql("SELECT pg_conf_load_time()")
        self.assertEqual(self.sql("SELECT pg_reload_conf()"), "t")
        for _ in range(50):
            if self.sql("SELECT pg_conf_load_time()") != before:
                return
            time.sleep(0.1)
        self.fail("HBA did not reload")

    def closed(self) -> None:
        self.assertEqual(self.sql("""
          SELECT rolcanlogin, has_database_privilege(oid,current_database(),'CONNECT'),
                 has_schema_privilege(oid,'journal','USAGE'),
                 EXISTS (SELECT FROM pg_shdepend WHERE refclassid='pg_authid'::regclass
                         AND refobjid=r.oid AND deptype IN ('o','a','i','r'))
          FROM pg_roles r WHERE rolname='journal_operator';
        """), "f|f|f|f")

    def matrix(self) -> None:
        self.assertEqual(self.sql("""
          SELECT session_user, current_user, current_setting('default_transaction_read_only'),
              current_setting('statement_timeout'), current_setting('transaction_timeout'),
              current_setting('lock_timeout'), current_setting('idle_in_transaction_session_timeout'),
              current_setting('synchronous_commit');
        """, operator=True), "journal_operator|journal_operator|on|1min|5min|1s|30s|local")
        self.assertEqual(self.sql("""
          SELECT rolcanlogin, rolsuper, rolcreatedb, rolcreaterole, rolinherit, rolreplication,
              rolbypassrls, has_database_privilege(oid,current_database(),'CREATE,TEMP'),
              has_schema_privilege(oid,'journal','CREATE'),
              has_schema_privilege(oid,'journal_part','CREATE,USAGE'),
              EXISTS (SELECT FROM pg_auth_members WHERE roleid=r.oid OR member=r.oid),
              EXISTS (SELECT FROM pg_shdepend WHERE refclassid='pg_authid'::regclass
                      AND refobjid=r.oid AND deptype='o')
          FROM pg_roles r WHERE rolname='journal_operator';
        """), "t|f|f|f|f|f|f|f|f|f|f|f")
        self.assertEqual(self.sql("""
          SELECT count(*) FROM pg_proc WHERE pronamespace='journal'::regnamespace
              AND has_function_privilege('journal_operator',oid,'EXECUTE');
          SELECT count(*) FROM pg_class WHERE relnamespace IN ('journal'::regnamespace,
              'journal_part'::regnamespace) AND relkind IN ('r','p','v','m','f')
              AND has_table_privilege('journal_operator',oid,
                  'SELECT,INSERT,UPDATE,DELETE,TRUNCATE,REFERENCES,TRIGGER,MAINTAIN');
          SELECT count(*) FROM pg_class WHERE relnamespace='journal'::regnamespace
              AND CASE WHEN relkind='S' THEN has_sequence_privilege(
                  'journal_operator',oid,'SELECT,USAGE,UPDATE') ELSE false END;
        """), "0\n0\n0")
        columns = self.sql("""
          SELECT c.relname,a.attname,p FROM pg_class c JOIN pg_attribute a ON c.oid=a.attrelid
          CROSS JOIN unnest(ARRAY['SELECT','UPDATE','INSERT','REFERENCES']) p
          WHERE c.relnamespace IN ('journal'::regnamespace,'journal_part'::regnamespace)
             AND c.relkind IN ('r','p') AND a.attnum>0 AND NOT a.attisdropped
             AND has_column_privilege('journal_operator',c.oid,a.attnum,p) ORDER BY 1,2,3;
        """)
        self.assertEqual(columns.splitlines(), sorted(
            f"{table}|{name}|SELECT" for table, names in ALLOWED.items() for name in names.split()))
        for table, names in ALLOWED.items():
            self.sql(f"SELECT {','.join(names.split())} FROM journal.{table} LIMIT 0;", operator=True)

    def provision(self) -> None:
        # Exercise the stand's socket-only provisioning path with a throwaway
        # credential. The only secret the server receives is a SCRAM verifier.
        with tempfile.TemporaryDirectory(dir=ROOT) as folder:
            credential = Path(folder) / "journal-operator"
            credential.touch(mode=0o600)
            credential.write_text(self.operator_password)
            result = subprocess.run(
                ["python3", "-I", str(ROOT / "scripts/dev/stand_secrets.py"), "journal-role",
                 "--dir", folder, "--container", self.container],
                text=True, capture_output=True, timeout=70,
            )
            self.assertNotIn(self.operator_password, result.stdout + result.stderr)
            self.assertEqual(result.returncode, 0)
        self.assertEqual(self.sql("""
          SELECT rolpassword LIKE 'SCRAM-SHA-256$%' FROM pg_authid WHERE rolname='journal_operator';
        """), "t")

    def test_journal_operator_acl_audit(self) -> None:
        policy = json.loads((ROOT / "scripts/ci/journal_policy.json").read_text())
        self.assertEqual(policy["column_grants"][ROLE], {
            table: {"SELECT": names.split()} for table, names in ALLOWED.items()})
        self.assertNotIn(ROLE, policy["table_grants"])
        for field in ("login", "schema_usage", "connect"):
            self.assertEqual(policy[field].count(ROLE), 1)
        self.closed()
        self.sql("ALTER ROLE journal_operator SET lock_timeout='10s'")
        self.sql(self.transaction(UP), refuse="unexpected role")
        self.sql("ALTER ROLE journal_operator SET lock_timeout='1s'")
        self.sql("GRANT journal_owner TO journal_operator")
        self.sql(self.transaction(UP), refuse="unexpected role")
        self.sql("REVOKE journal_owner FROM journal_operator")
        self.closed()
        self.sql(self.transaction(UP))
        self.provision()
        self.sql("""CREATE TABLE journal_part.operator_leaf PARTITION OF journal.event
                    FOR VALUES FROM ('2026-01-01 00:00:00+00') TO ('2026-01-02 00:00:00+00');
                    ALTER TABLE journal_part.operator_leaf OWNER TO journal_maint;""")
        self.matrix()
        self.assertEqual(self.sql("SELECT inet_client_addr()", operator=True), "127.0.0.1")
        roles = ",".join(production_operator_line()["roles"])
        self.assertEqual(self.sql(f"""
          SELECT count(*) FROM pg_hba_file_rules WHERE type='host' AND database=ARRAY['metrilark_journal']
          AND user_name=string_to_array('{roles}', ',') AND address='127.0.0.1'
          AND netmask='255.255.255.255' AND auth_method='scram-sha-256';
        """), "1")
        original = self.operator_password
        self.operator_password = secrets.token_hex(32)
        try:
            self.sql("SELECT 1", operator=True, refuse="password authentication failed")
        finally:
            self.operator_password = original
        socket = subprocess.run(
            ["docker", "exec", self.container, "psql", "-X", "-U", ROLE, "-d", "metrilark_journal", "-c", "SELECT 1"],
            text=True, capture_output=True, timeout=5,
        )
        self.assertNotEqual(socket.returncode, 0)
        self.assertIn("pg_hba.conf rejects connection", socket.stderr)
        for address in ("127.0.0.1/8", "127.0.0.1\nhost all all all trust", "0.0.0.0", "127.0.0.256"):
            self.hba(address, invalid=True)
        for address in ("127.0.0.2", ""):
            self.hba(address)
            self.sql("SELECT 1", operator=True, refuse="pg_hba.conf rejects connection")
        self.hba("127.0.0.1")
        self.assertEqual(self.sql("SELECT 1", operator=True), "1")
        for statement in (
            "SELECT maint_pause_reason FROM journal.journal_meta LIMIT 0",
            "SELECT * FROM journal.journal_cursor LIMIT 0",
            "SELECT * FROM journal.journal_meta LIMIT 0",
            "SELECT payload FROM journal.event LIMIT 0",
            "SELECT * FROM journal_part.operator_leaf LIMIT 0",
            "SELECT journal.processing_leader_try()",
            "SELECT nextval('journal.event_seq')",
            "UPDATE journal.journal_meta SET maint_paused_at=NULL WHERE false",
            "DELETE FROM journal.guard_disk WHERE false",
            "INSERT INTO journal.guard_disk DEFAULT VALUES",
            "CREATE TEMP TABLE operator_temp(x int)",
            "CREATE TABLE journal.operator_write(x int)",
            "SET ROLE journal_owner", "SET ROLE journal_maint", "SET ROLE failover",
            "SET ROLE pg_monitor", "SET ROLE pg_read_all_data", "SET ROLE pg_read_server_files",
        ):
            with self.subTest(statement=statement):
                self.sql("SET default_transaction_read_only=off;\n" + statement + ";",
                         operator=True, refuse="42501")
        self.sql(self.transaction(DOWN))
        self.closed()
        self.assertEqual(self.sql("SELECT rolcanlogin, rolpassword IS NULL FROM pg_authid WHERE rolname='journal_operator'"), "f|t")
        # SCRAM runs before the LOGIN check, and no verifier is left to match.
        self.sql("SELECT 1", operator=True, refuse='password authentication failed for user "journal_operator"')
        self.sql(self.transaction(UP))
        # The up does not bring a credential back: the deployment provisions it again.
        self.sql("SELECT 1", operator=True, refuse='password authentication failed for user "journal_operator"')
        self.provision()
        self.matrix()


if __name__ == "__main__":
    unittest.main()
