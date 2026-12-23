"""Offline cases of the cp_catalog infra-role pins (4-08 P4): the shape of
schema_manifest `infra_roles` and the live comparator on a replayed catalog.

Run through infra_secrets_test.py (registered in steps.sh, step
infra-secrets), which imports these classes beside the secret of each login;
standalone: python3 -I scripts/ci/tests/cp_catalog_infra_cases.py"""
from __future__ import annotations

import copy
import importlib.util
import json
import re
import sys
import unittest
from pathlib import Path
from types import ModuleType

ROOT = Path(__file__).resolve().parents[3]


def load_module() -> ModuleType:
    name = "cp_catalog_under_test"
    spec = importlib.util.spec_from_file_location(name, ROOT / "scripts/ci/cp_catalog.py")
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


CATALOG = load_module()
MANIFEST = json.loads((ROOT / "migrations/postgres/schema_manifest.json").read_text())
MIGRATION = ROOT / "migrations/postgres/202612200001_infra_logins"
PRIVILEGE_STATEMENT = re.compile(r"\b(CREATE ROLE|ALTER ROLE|DROP ROLE|GRANT|REVOKE|ALTER DEFAULT PRIVILEGES|ALTER DATABASE|"
                                 r"ALTER SYSTEM|SET ROLE|SET SESSION AUTHORIZATION|REASSIGN OWNED|DROP OWNED|SECURITY DEFINER|EXECUTE)\b",
                                 re.IGNORECASE)


def privilege_statements(sql: str) -> list[str]:
    """Privilege-bearing statements of a migration, top level or inside a DO
    body, from their first privilege keyword outside a string literal (a
    dynamic EXECUTE keeps its literal). SQL keywords are case-insensitive, so
    the match ignores case and the leading keyword is upper-cased; whitespace,
    line breaks included, is collapsed; identifiers stay as written."""
    code = re.sub(r"--[^\n]*", "", sql)
    statements = []
    for fragment in (" ".join(part.split()) for part in code.split(";")):
        masked = re.sub(r"'[^']*'", lambda literal: "'" + " " * (len(literal.group()) - 2) + "'", fragment)
        if match := PRIVILEGE_STATEMENT.search(masked):
            statements.append(match.group().upper() + fragment[match.end():])
    return statements


class InfraCatalog:
    """Replays the catalog answers of a correctly migrated control-pg."""

    def __init__(self) -> None:
        self.attributes = {"cp_monitor": ["cp_monitor", "t", "f", "f", "f", "f", "f", "f", "3"],
                           "cp_replicator": ["cp_replicator", "t", "f", "f", "f", "f", "t", "f", "2"]}
        self.memberships = [["pg_read_all_stats", "cp_monitor", "postgres", "t", "f", "f"]]
        self.settings = [["cp_monitor", "default_transaction_read_only=on"], ["cp_monitor", "statement_timeout=5s"]]
        self.per_database: list[list[str]] = []
        self.function_acl = [["cp_monitor", "pg_ls_waldir()", "EXECUTE", "f", "postgres"]]
        self.dependencies = [["cp_monitor", "pg_proc", "pg_ls_waldir()", "a"]]
        self.granted: list[list[str]] = []
        self.denied = True
        self.setting_refusal = ('ERROR:  permission denied to examine "primary_conninfo"\nDETAIL:  Only roles with privileges '
                                'of the "pg_read_all_settings" role may examine this parameter.\n')
        self.read_only = "on"
        self.hidden_queries = "0"
        self.waldir = {"cp_monitor": "t"}

    def run(self, sql: str, role: str = "postgres", *, fail: bool = False) -> str:
        if fail:
            if role in self.waldir and "pg_ls_waldir" in sql:
                raise AssertionError(f"unexpected SQL success for {role}")
            if not self.denied:
                raise AssertionError(f"unexpected SQL success for {role}")
            if sql == "SHOW primary_conninfo":
                return self.setting_refusal
            if "pg_ls_waldir" in sql:
                return "ERROR:  permission denied for function pg_ls_waldir"
            return "ERROR:  permission denied for schema public"
        if role != "postgres":
            if sql == "SELECT session_user":
                return role
            if sql.startswith("SHOW default_transaction_read_only"):
                return self.read_only
            if "pg_stat_activity" in sql:
                return self.hidden_queries
            if "pg_ls_waldir" in sql and role in self.waldir:
                return self.waldir[role]
            raise AssertionError(f"unexpected session query: {sql}")
        table = (sorted(self.attributes.values()) if "rolconnlimit" in sql
                 else self.memberships if "pg_auth_members" in sql
                 else self.per_database if "pg_db_role_setting" in sql
                 else self.function_acl if "aclexplode" in sql
                 else self.dependencies if "pg_shdepend" in sql
                 else self.settings if "rolconfig" in sql
                 else self.granted if "has_schema_privilege" in sql
                 else None)
        if table is None:
            raise AssertionError(f"unexpected query: {sql}")
        return "\n".join("\t".join(row) for row in table)


class InfraRoleShapeTest(unittest.TestCase):
    def manifest(self) -> dict:
        return copy.deepcopy(MANIFEST)

    def rejected(self, change, message: str) -> None:
        manifest = self.manifest()
        change(manifest)
        with self.assertRaisesRegex(ValueError, message):
            CATALOG.infra_roles(manifest)

    def test_repository_manifest_pins_both_logins(self) -> None:
        roles = CATALOG.infra_roles(MANIFEST)
        self.assertEqual(roles["cp_replicator"], {"login": True, "replication": True, "connlimit": 2,
                                                  "member_of": [], "execute": [], "settings": []})
        self.assertEqual(roles["cp_monitor"], {"login": True, "replication": False, "connlimit": 3,
                                               "member_of": ["pg_read_all_stats"], "execute": ["pg_ls_waldir()"],
                                               "settings": ["default_transaction_read_only=on", "statement_timeout=5s"]})
        self.assertFalse(set(roles) & set(MANIFEST["roles"]))

    def test_missing_section(self) -> None:
        self.rejected(lambda m: m.pop("infra_roles"), "non-empty object")

    def test_unlimited_or_oversized_connection_limit(self) -> None:
        for value in (-1, 0, 6, True, "2"):
            with self.subTest(value=value):
                self.rejected(lambda m, v=value: m["infra_roles"]["cp_replicator"].update(connlimit=v), "connlimit")

    def test_replication_and_monitoring_together(self) -> None:
        self.rejected(lambda m: m["infra_roles"]["cp_monitor"].update(replication=True), "exactly one")
        self.rejected(lambda m: m["infra_roles"]["cp_replicator"].update(member_of=["pg_read_all_stats"]), "exactly one")
        self.rejected(lambda m: m["infra_roles"]["cp_replicator"].update(execute=["pg_ls_waldir()"]), "exactly one")
        self.rejected(lambda m: m["infra_roles"]["cp_monitor"].update(execute=[]), "exactly one")

    def test_wider_builtin_membership(self) -> None:
        for member_of in (["pg_monitor"], ["pg_read_all_settings", "pg_read_all_stats"],
                          ["pg_read_all_stats", "pg_stat_scan_tables"], ["pg_read_all_data", "pg_read_all_stats"]):
            with self.subTest(member_of=member_of):
                self.rejected(lambda m, v=member_of: m["infra_roles"]["cp_monitor"].update(member_of=v), "member_of")

    def test_wider_function_execute(self) -> None:
        for execute in (["pg_ls_logdir()"], ["pg_ls_waldir()", "pg_ls_tmpdir()"], "pg_ls_waldir()"):
            with self.subTest(execute=execute):
                self.rejected(lambda m, v=execute: m["infra_roles"]["cp_monitor"].update(execute=v), "execute")

    def test_extra_key_or_nologin(self) -> None:
        self.rejected(lambda m: m["infra_roles"]["cp_monitor"].update(bypassrls=True), "keys must be exactly")
        self.rejected(lambda m: m["infra_roles"]["cp_monitor"].update(login=False), "login must be true")

    def test_application_role_name_reused(self) -> None:
        self.rejected(lambda m: m["infra_roles"].update(cp_api=dict(m["infra_roles"]["cp_monitor"])), "outside manifest roles")

    def test_unsorted_settings(self) -> None:
        self.rejected(lambda m: m["infra_roles"]["cp_monitor"]["settings"].reverse(), "settings")


class InfraRoleCatalogTest(unittest.TestCase):
    def assert_red(self, pg: InfraCatalog, message: str) -> None:
        with self.assertRaisesRegex(AssertionError, message):
            CATALOG.check_infra_roles(pg, MANIFEST)

    def test_migrated_catalog_passes(self) -> None:
        CATALOG.check_infra_roles(InfraCatalog(), MANIFEST)

    def test_attribute_drift(self) -> None:
        for index, value in ((7, "t"), (2, "t"), (8, "-1"), (8, "4"), (1, "f")):
            with self.subTest(column=index, value=value):
                pg = InfraCatalog()
                pg.attributes["cp_monitor"][index] = value
                self.assert_red(pg, "infra role attributes")
        pg = InfraCatalog()
        pg.attributes["cp_replicator"][6] = "f"
        self.assert_red(pg, "infra role attributes")

    def test_membership_drift(self) -> None:
        for row in (["pg_read_all_stats", "cp_monitor", "postgres", "t", "t", "f"],
                    ["pg_read_all_stats", "cp_monitor", "postgres", "f", "f", "f"],
                    ["pg_monitor", "cp_monitor", "postgres", "t", "f", "f"]):
            with self.subTest(row=row):
                pg = InfraCatalog()
                pg.memberships = [row]
                self.assert_red(pg, "infra role memberships")
        for extra in (["pg_read_all_data", "cp_replicator", "postgres", "t", "f", "f"],
                      ["pg_read_all_settings", "cp_monitor", "postgres", "t", "f", "f"]):
            with self.subTest(extra=extra):
                pg = InfraCatalog()
                pg.memberships = sorted([*pg.memberships, extra])
                self.assert_red(pg, "infra role memberships")

    def test_settings_drift(self) -> None:
        pg = InfraCatalog()
        pg.settings = pg.settings[1:]
        self.assert_red(pg, "infra role settings")

    def test_per_database_setting_drift(self) -> None:
        for row in (["cp_monitor", "16384", "{default_transaction_read_only=off}"],
                    ["cp_replicator", "16384", "{statement_timeout=0}"]):
            with self.subTest(row=row):
                pg = InfraCatalog()
                pg.per_database = [row]
                self.assert_red(pg, "infra role per-database settings")

    def test_function_acl_drift(self) -> None:
        for rows in ([], [["cp_monitor", "pg_ls_waldir()", "EXECUTE", "t", "postgres"]],
                     [["cp_monitor", "pg_ls_logdir()", "EXECUTE", "f", "postgres"], ["cp_monitor", "pg_ls_waldir()", "EXECUTE", "f", "postgres"]],
                     [["cp_monitor", "pg_ls_waldir()", "EXECUTE", "f", "postgres"], ["cp_replicator", "pg_ls_waldir()", "EXECUTE", "f", "postgres"]]):
            with self.subTest(rows=rows):
                pg = InfraCatalog()
                pg.function_acl = rows
                self.assert_red(pg, "infra role function ACL")

    def test_dependency_drift(self) -> None:
        for rows in ([], [["cp_monitor", "pg_class", "16500", "o"], ["cp_monitor", "pg_proc", "pg_ls_waldir()", "a"]],
                     [["cp_monitor", "pg_database", "5", "a"], ["cp_monitor", "pg_proc", "pg_ls_waldir()", "a"]],
                     [["cp_monitor", "pg_proc", "pg_ls_waldir()", "a"], ["cp_replicator", "pg_namespace", "2200", "a"]]):
            with self.subTest(rows=rows):
                pg = InfraCatalog()
                pg.dependencies = rows
                self.assert_red(pg, "infra role ownership/ACL dependencies")

    def test_any_object_privilege(self) -> None:
        for row in (["cp_monitor", "schema", "public"], ["cp_replicator", "relation", "project"],
                    ["cp_monitor", "routine", "salt_leader_try()"], ["cp_monitor", "database", "TEMP"]):
            with self.subTest(row=row):
                pg = InfraCatalog()
                pg.granted = [row]
                self.assert_red(pg, "infra role privileges")

    def test_behaviour(self) -> None:
        pg = InfraCatalog()
        pg.denied = False
        self.assert_red(pg, "unexpected SQL success")
        pg = InfraCatalog()
        pg.setting_refusal = "primary_conninfo\n'host=peer user=cp_replicator'"
        self.assert_red(pg, "cp_")
        pg = InfraCatalog()
        pg.waldir = {"cp_monitor": "f"}
        self.assert_red(pg, "cp_monitor")
        pg = InfraCatalog()
        pg.waldir = {"cp_monitor": "t", "cp_replicator": "t"}
        self.assert_red(pg, "unexpected SQL success")
        pg = InfraCatalog()
        pg.read_only = "off"
        self.assert_red(pg, "cp_monitor")
        pg = InfraCatalog()
        pg.hidden_queries = "2"
        self.assert_red(pg, "cp_monitor")


class InfraMigrationTextTest(unittest.TestCase):
    """4-08 R1 review F2: an extra GRANT in these files is otherwise seen only by
    a live catalog. Every privilege-bearing statement is pinned in order."""

    UP = [
        "CREATE ROLE cp_replicator LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOINHERIT REPLICATION NOBYPASSRLS CONNECTION LIMIT 2",
        "CREATE ROLE cp_monitor LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOINHERIT NOREPLICATION NOBYPASSRLS CONNECTION LIMIT 3",
        "GRANT pg_read_all_stats TO cp_monitor WITH INHERIT TRUE, SET FALSE",
        "GRANT EXECUTE ON FUNCTION pg_catalog.pg_ls_waldir() TO cp_monitor",
        "ALTER ROLE cp_monitor SET default_transaction_read_only = on",
        "ALTER ROLE cp_monitor SET statement_timeout = '5s'",
    ]
    DOWN = [
        "REVOKE EXECUTE ON FUNCTION pg_catalog.pg_ls_waldir() FROM cp_monitor",
        "REVOKE pg_read_all_stats FROM cp_monitor",
        "DROP ROLE cp_monitor",
        "DROP ROLE cp_replicator",
    ]

    def text(self, direction: str) -> str:
        return MIGRATION.with_name(f"{MIGRATION.name}.{direction}.sql").read_text()

    def test_up_and_down_hold_exactly_their_privilege_statements(self) -> None:
        for direction, expected in (("up", self.UP), ("down", self.DOWN)):
            with self.subTest(direction=direction):
                self.assertEqual(privilege_statements(self.text(direction)), expected)
                self.assertNotRegex(self.text(direction), r"PASSWORD '")

    def test_any_added_removed_or_changed_statement_is_red(self) -> None:
        up, down = self.text("up"), self.text("down")
        mutations = {
            # The reviewer's mutation: a wider read for the exporter.
            "pg_read_all_data": (up + "GRANT pg_read_all_data TO cp_monitor;\n", self.UP),
            "pg_monitor": (up.replace("GRANT pg_read_all_stats TO", "GRANT pg_monitor TO"), self.UP),
            "SET TRUE": (up.replace("SET FALSE", "SET TRUE"), self.UP),
            "dynamic grant in the guard": (up.replace("END IF;", "END IF; EXECUTE 'GRANT USAGE ON SCHEMA public TO cp_monitor';", 1), self.UP),
            "grant removed": (up.replace("GRANT EXECUTE ON FUNCTION pg_catalog.pg_ls_waldir() TO cp_monitor;\n", ""), self.UP),
            "revoke removed": (down.replace("REVOKE pg_read_all_stats FROM cp_monitor;\n", ""), self.DOWN),
            # Re-verify E1: SQL keywords are case-insensitive and a statement may span lines.
            "lower-case grant": (up + "grant pg_read_all_data to cp_monitor;\n", self.UP),
            "mixed-case grant": (up + "GrAnT pg_read_all_data To cp_monitor;\n", self.UP),
            "grant over three lines": (up + "GRANT pg_read_all_data\n    TO\n  cp_monitor;\n", self.UP),
            "lower-case revoke added": (down + "revoke usage on schema public from cp_replicator;\n", self.DOWN),
        }
        for name, (mutated, expected) in mutations.items():
            with self.subTest(name):
                self.assertNotIn(mutated, (up, down))
                self.assertNotEqual(privilege_statements(mutated), expected)

    def test_keywords_compare_upper_cased_and_whitespace_collapsed(self) -> None:
        self.assertEqual(privilege_statements("grant\n  pg_read_all_stats   TO\tCp_Monitor ;"),
                         ["GRANT pg_read_all_stats TO Cp_Monitor"])


if __name__ == "__main__":
    unittest.main()
