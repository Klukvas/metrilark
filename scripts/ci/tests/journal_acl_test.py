#!/usr/bin/env python3
"""Fast regression tests for the fail-closed journal policy evaluator."""
from __future__ import annotations

import contextlib
import copy
import importlib.util
import inspect
import io
import json
import re
import sys
import unittest
from pathlib import Path
from subprocess import CompletedProcess
from types import ModuleType
from unittest.mock import patch

SCRIPT = Path(__file__).resolve().parents[1] / "journal_acl.py"
spec = importlib.util.spec_from_file_location("journal_acl", SCRIPT)
assert spec is not None and spec.loader is not None
acl = importlib.util.module_from_spec(spec)
spec.loader.exec_module(acl)


def sibling(name: str) -> ModuleType:
    module_spec = importlib.util.spec_from_file_location(name, SCRIPT.with_name(name + ".py"))
    assert module_spec is not None and module_spec.loader is not None
    module = importlib.util.module_from_spec(module_spec)
    sys.modules[name] = module
    module_spec.loader.exec_module(module)
    return module


fixtures = sibling("journal_fixtures")
schema = sibling("journal_schema")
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


class RoleSnapshot:
    def __init__(self, *, login: bool = True, replication: bool = True, membership: bool = False, transitive: bool = False, owns: bool = False, dependency: bool = False, operator_acl_class: str | None = None, connection_limits: dict[str, int] | None = None) -> None:
        # Actual rolconnlimit overrides (4-08 R1); unset roles answer the policy value.
        self.connection_limits = connection_limits or {}
        self.login = login
        self.replication = replication
        self.membership = membership
        self.transitive = transitive
        self.owns = owns
        self.dependency = dependency
        # Catalog of one journal_operator ACL dependency (deptype 'a'), e.g. 'pg_proc'.
        self.operator_acl_class = operator_acl_class
        self.queries: list[str] = []

    def operator_acl_reported(self, sql: str) -> bool:
        """Replay the operator exemption: without a classid filter every class is exempt."""
        if self.operator_acl_class is None or "r.rolname='journal_operator'" not in sql:
            return self.operator_acl_class is not None
        exempt = re.search(r"d\.classid IN \(([^)]*)\)", sql)
        if exempt is None:
            return False
        return f"'{self.operator_acl_class}'::regclass" not in exempt.group(1)

    def run(self, sql: str) -> str:
        self.queries.append(sql)
        policy = acl.load()
        if "SELECT rolname,rolcanlogin" in sql:
            login = set(policy["login"]) - (set() if self.login else {"journal_operator"})
            return "\n".join("\t".join([role, "t" if role in login else "f", "f", "f", "f", "f", "t" if self.replication and role == "replicator" else "f", "f"]) for role in sorted(policy["roles"]))
        if "SELECT rolname,rolconnlimit" in sql:
            limits = {**{role: -1 for role in policy["roles"]}, **policy["connection_limits"], **self.connection_limits}
            return "\n".join(f"{role}\t{limits[role]}" for role in sorted(policy["roles"]))
        if "pg_auth_members" in sql:
            flag = {True: "t", False: "f"}
            rows = [[r, m, g, flag[i], flag[s], flag[a]] for r, m, g, i, s, a in policy["memberships"]]
            rows += [["journal_owner", "journal_operator", "postgres", "t", "t", "f"]] if self.membership else []
            return "\n".join("\t".join(row) for row in sorted(rows))
        if "pg_has_role" in sql:
            rows = [[role, target, "t", "f"] for role, targets in policy["inherited_roles"].items() for target in targets]
            rows += [["journal_operator", "journal_owner", "t", "t"]] if self.transitive else []
            return "\n".join("\t".join(row) for row in sorted(rows))
        if "pg_shdepend" in sql:
            violation = self.owns if "d.deptype='o'" in sql else self.dependency or self.operator_acl_reported(sql)
            return "1" if violation else "0"
        if "array_to_string(rolconfig" in sql:
            return "row_security=off"
        raise AssertionError("unexpected query")


class DefaultSnapshot:
    """Replay catalog rows at the real comparator seam, without a database."""

    def __init__(self) -> None:
        self.inventory = [list(row) for row in acl.load()["default_acl"]]
        self.grants = [list(row) for row in acl.load()["default_acl_grants"]]

    def run(self, sql: str) -> str:
        policy = acl.load()
        relations, columns = acl.grant_rows(policy)
        replay = {
            "aclexplode(c.relacl) a WHERE c.relnamespace='journal'::regnamespace AND (a.is_grantable": relations,
            "pg_get_userbyid(x.grantee),x.privilege_type,x.is_grantable FROM pg_attribute": columns,
            "n.nspname='journal' AND (a.is_grantable": [[role, "USAGE", "f"] for role in policy["schema_usage"] if role != policy["schema_owner"]],
            "aclexplode(d.datacl) a WHERE d.datname=current_database() AND a.grantee<>d.datdba ORDER BY": [[role, "CONNECT", "f"] for role in policy["connect"]],
        }
        for needle, data in replay.items():
            if needle in sql:
                return "\n".join("\t".join(row) for row in sorted(data))
        if "FROM pg_default_acl" not in sql:
            return "0"
        data = self.grants if "aclexplode(d.defaclacl)" in sql else self.inventory
        return "\n".join("\t".join(row) for row in sorted(data))


class CatalogSnapshot:
    """Replay raw catalog and effective privileges, including inherited grants."""

    def __init__(self) -> None:
        self.name = "journal_s1"
        self.cluster = self
        self.commands: list[tuple[str, str]] = []
        self.queries: list[str] = []
        self.baseline = [
            {"signature": "abs(integer)", "oid": "1", "acl": None, "public_execute": True},
            {"signature": "pg_promote(boolean,integer)", "oid": "2", "acl": "{}", "public_execute": False},
            {"signature": "pg_switch_wal()", "oid": "3", "acl": "{postgres=X/postgres}", "public_execute": False},
            *[{"signature": signature, "oid": str(index), "acl": "{postgres=X/postgres}", "public_execute": False}
              for index, signature in enumerate(("pg_reload_conf()", "pg_rotate_logfile()", "pg_stat_file(text)", "pg_stat_file(text,boolean)"), 4)],
        ]
        # S3/S4: journal_owner and journal_guard inherit pg_monitor; its
        # PUBLIC-protected functions exist in both databases. S4 grants
        # pg_reload_conf() directly: the policy raw override is the current ACL.
        # 4-08 R1: monitor's direct pg_ls_waldir() grant overrides a
        # pg_monitor-protected function, so the template1 row stays pg_monitor's.
        policy = acl.load()
        overrides, _ = acl.function_allowances(policy)
        listed = {row["signature"] for row in self.baseline}
        signatures = sorted({signature for _, signature in policy["catalog_function_execute"]} - listed)
        self.baseline += [{"signature": signature, "oid": str(index), "acl": "{postgres=X/postgres,pg_monitor=X/postgres}", "public_execute": False}
                          for index, signature in enumerate(signatures, 20)]
        direct = [row for row in policy["catalog_function_execute"]
                  if row[1] in overrides and row[0] in acl.acl_holders(overrides[row[1]] or "")]
        self.inherited = {tuple(row) for row in policy["catalog_function_execute"] if row not in direct}
        self.direct = {tuple(row) for row in direct}
        self.current = [{**row, "oid": str(int(row["oid"]) + 100), "acl": overrides.get(row["signature"], row["acl"])} for row in self.baseline]
        self.grants: set[tuple[str, str]] = set()

    def command(self, role: str, database: str) -> list[str]:
        self.commands.append((role, database))
        return ["fixture-psql", database]

    def run(self, sql: str) -> str:
        self.queries.append(sql)
        if "json_agg" in sql:
            return json.dumps(self.current)
        selected = re.search(r"p.oid IN \(([^)]*)\)", sql).group(1).split(",")
        roles = [role for role in acl.load()["roles"] if acl.literal(role) in sql]
        return "\n".join("\t".join(row) for row in sorted(
            [role, row["signature"], "t" if (role, row["signature"]) in self.grants | self.inherited | self.direct else "f"]
            for role in roles for row in self.current if row["oid"] in selected))

    def audit(self, policy: dict | None = None) -> None:
        response = CompletedProcess([], 0, json.dumps(self.baseline), "")
        with patch.object(acl.subprocess, "run", return_value=response) as run:
            acl.check_catalog_functions(self, policy or acl.load())
        self.queries.append(run.call_args.kwargs["input"])


class NegativeSnapshot:
    def __init__(self, name: str = "journal_s1") -> None:
        self.name = name
        self.mutation = ""
        self.clones: list[NegativeSnapshot] = []
        self.calls: list[str] = []
        self.shared_system_acl = SystemSnapshot().trusted

    def clone(self, name: str) -> NegativeSnapshot:
        clone = NegativeSnapshot(name)
        self.clones.append(clone)
        return clone

    def run(self, sql: str) -> str:
        self.calls.append(sql)
        # The first statement is the control mutation; later ones are cleanups.
        if not self.mutation and not sql.startswith("UPDATE pg_catalog"):
            self.mutation = sql
        return ""

    def audit(self, database: NegativeSnapshot, *, wrong_reason: str = "") -> None:
        if not database.mutation or database.mutation.startswith("REVOKE journal_owner") or database.mutation.startswith("REVOKE pg_read_server_files"):
            return
        name = database.name.removeprefix("journal_negative_")
        reasons = {
            "grant": "exact effective column ACL including secrets",
            "membership": "memberships including incoming SET ROLE",
            "overload": "routine inventory including all overloads",
            "grant_execute": "journal routine owner/SD/search_path/raw ACL/body: missing=[['commit_processing']] extra=[]",
            "old_signature": "routine inventory including all overloads",
            "public_execute": "journal routine owner/SD/search_path/raw ACL/body",
            "search_path": "journal routine owner/SD/search_path/raw ACL/body",
            "bootstrap_execute": "journal routine owner/SD/search_path/raw ACL/body",
            "default_missing": "exact default ACL rows missing/extra",
            "default_empty": "exact default ACL rows missing/extra",
            "statistics_default": "sensitive parent/leaf statistics targets",
            "array_expression": "sensitive expression-index statistics targets",
            "integer_expression": "sensitive expression-index statistics targets",
            "array_retained": "no preexisting sensitive statistics",
            "integer_retained": "no preexisting expression-index statistics",
            "catalog_public": "pg_catalog function ACL differs from template1: pg_promote; effective EXECUTE",
            "catalog_role": "pg_catalog function ACL differs from template1: pg_switch_wal; effective EXECUTE",
            "system_public": "system relation ACL differs from template1",
            "system_column": "system column ACL differs from template1",
            "system_local": "system relation ACL differs from template1",
            "ingest_grant": "exact effective column ACL including secrets",
            "ingest_seq_insert": "exact effective column ACL including secrets",
            "ingest_table_insert": "exact effective table ACL (missing and extra)",
            "ingest_membership": "memberships including incoming SET ROLE",
            "monitor_set_option": "memberships including incoming SET ROLE",
            "ingest_overload": "routine inventory including all overloads",
            "ingest_revoke_execute": "journal routine owner/SD/search_path/raw ACL/body: missing=[['lock_keys']] extra=[]",
            "ingest_revoke_payload_insert": "exact effective column ACL including secrets: missing=[['payload']] extra=[]",
            "ingest_revoke_meta_select": "exact effective table ACL (missing and extra): missing=[['journal_meta']] extra=[]",
            "guard_revoke_reload": "pg_catalog function ACL differs from template1: pg_reload_conf; effective EXECUTE on template1 PUBLIC-protected functions: extra=[] missing=[['journal_guard', 'pg_reload_conf()', 't']]",
            "guard_revoke_log_insert": "exact effective table ACL (missing and extra): missing=[['durability_log']] extra=[]",
            "guard_revoke_monitor": "memberships including incoming SET ROLE: missing=[['pg_monitor']] extra=[]",
            "guard_update_log": "exact effective table ACL (missing and extra)",
            "guard_select_event": "exact effective table ACL (missing and extra)",
            "guard_snapshot_insert": "exact effective table ACL (missing and extra)",
            "guard_set_option": "memberships including incoming SET ROLE",
            "guard_owner_membership": "memberships including incoming SET ROLE",
            "database_flag_off": "exact database settings: actual=['idle_in_transaction_session_timeout=10s', 'journal.allow_degraded=off']",
            "database_role_setting": "no per-role database settings: actual='1' expected='0'",
            # S5 journal_maint and readback.
            "maint_readback_insert": "exact effective table ACL (missing and extra)",
            "maint_readback_update": "exact effective table ACL (missing and extra)",
            "maint_readback_delete": "exact effective table ACL (missing and extra)",
            "maint_readback_truncate": "exact effective table ACL (missing and extra)",
            "maint_stat_file": "pg_catalog function ACL differs from template1: pg_stat_file; effective EXECUTE",
            "maint_read_server_files": "memberships including incoming SET ROLE",
            "owner_stat_file_overload": "pg_catalog function ACL differs from template1: pg_stat_file; effective EXECUTE",
            "capture_revoke_execute": "journal routine owner/SD/search_path/raw ACL/body: missing=[['readback_capture']] extra=[]",
            "witness_public_execute": "journal routine owner/SD/search_path/raw ACL/body",
            "horizon_public_execute": "journal routine owner/SD/search_path/raw ACL/body",
            "open_rounds_public_execute": "journal routine owner/SD/search_path/raw ACL/body",
            "export_search_path": "journal routine owner/SD/search_path/raw ACL/body",
            "readback_grant": "exact effective table ACL (missing and extra)",
            "readback_membership": "memberships including incoming SET ROLE",
            "readback_overload": "routine inventory including all overloads",
            "maint_revoke_login": "roles/login/attributes: missing=[['journal_maint']] extra=[]",
            "maint_create_journal": "exact schema capabilities",
            "maint_language": "catalog ACL differs from baseline: pg_language.lanacl",
            "maint_temp": "exact database capabilities",
            "part_create_other": "exact schema capabilities",
            "keytable_trigger": "no triggers, rules, policies or RLS on journal tables",
            "keytable_policy": "no triggers, rules, policies or RLS on journal tables",
            "sampler_revoke_execute": "journal routine owner/SD/search_path/raw ACL/body: missing=[['key_stats']] extra=[]",
            "sampler_revoke_cursor_select": "exact effective column ACL including secrets: missing=[['seq']] extra=[]",
            "sampler_revoke_quota_delete": "exact effective table ACL (missing and extra): missing=[['quota_usage']] extra=[]",
            "sampler_nologin": "roles/login/attributes: missing=[['budget_sampler']] extra=[]",
            "sampler_payload": "exact effective column ACL including secrets",
            "sampler_snapshot_delete": "exact effective table ACL (missing and extra)",
            "sampler_key_select": "exact effective column ACL including secrets",
            "sampler_log_insert": "exact effective table ACL (missing and extra)",
            "sampler_overload": "routine inventory including all overloads",
            "sampler_public_execute": "journal routine owner/SD/search_path/raw ACL/body",
            "sampler_search_path": "journal routine owner/SD/search_path/raw ACL/body",
            "sampler_owner_membership": "memberships including incoming SET ROLE",
            "sampler_alter_role": "roles/login/attributes",
            "owner_key_widen": "exact effective column ACL including secrets",
            "cleanup_revoke_execute": "journal routine owner/SD/search_path/raw ACL/body: missing=[['cleanup_ancestry']] extra=[]",
            "cleanup_public_execute": "journal routine owner/SD/search_path/raw ACL/body",
            "cleanup_search_path": "journal routine owner/SD/search_path/raw ACL/body",
            "cleanup_meta_update": "exact effective table ACL (missing and extra)",
            "cleanup_allocator": "journal routine owner/SD/search_path/raw ACL/body",
            "cleanup_overload": "routine inventory including all overloads",
            # 2-31 advisory locks.
            "advisory_public": "pg_catalog advisory functions: public=['pg_advisory_lock(integer,integer)'] unlisted=[] extra=[['budget_sampler', 'pg_advisory_lock(integer,integer)']] missing=[]",
            "advisory_maint_shared": "pg_catalog advisory functions: public=[] unlisted=[] extra=[['journal_maint', 'pg_try_advisory_lock_shared(integer,integer)']] missing=[]",
            "advisory_sampler_bigint": "pg_catalog advisory functions: public=[] unlisted=[] extra=[['budget_sampler', 'pg_advisory_lock(bigint)']] missing=[]",
            "advisory_revoke_owner": "pg_catalog advisory functions: public=[] unlisted=[] extra=[] missing=[['journal_owner', 'pg_try_advisory_lock(integer,integer)']]",
            "advisory_revoke_writer": "pg_catalog advisory functions: public=[] unlisted=[] extra=[] missing=[['ingest_writer', 'pg_advisory_xact_lock(bigint)']]",
            "leader_lifecycle_sampler": "journal routine owner/SD/search_path/raw ACL/body",
            "leader_cleanup_sampler": "journal routine owner/SD/search_path/raw ACL/body",
            "leader_release_public": "journal routine owner/SD/search_path/raw ACL/body",
            "leader_sampler_maint": "journal routine owner/SD/search_path/raw ACL/body",
            "leader_processing_worker": "journal routine owner/SD/search_path/raw ACL/body: missing=[['processing_leader_try']] extra=[]",
            "leader_revoke_sampler": "journal routine owner/SD/search_path/raw ACL/body: missing=[['sampler_leader_try']] extra=[]",
            "leader_invoker": "journal routine owner/SD/search_path/raw ACL/body",
            "leader_owner": "journal routine owner/SD/search_path/raw ACL/body",
            "leader_overload": "routine inventory including all overloads",
            "definer_row_security_reader": "journal routine owner/SD/search_path/raw ACL/body",
            "definer_row_security_leader": "journal routine owner/SD/search_path/raw ACL/body",
            "login_row_security_sampler": "role row_security=off",
            "login_row_security_writer": "role row_security=off",
            "login_row_security_worker": "role row_security=off",
            "login_row_security_ledger": "role row_security=off",
            "worker_revoke_standby": "journal routine owner/SD/search_path/raw ACL/body: missing=[['standby_flush_lsn']] extra=[]",
            "worker_nologin": "roles/login/attributes: missing=[['worker_reader']] extra=[]",
            "worker_cursor_update": "exact effective table ACL (missing and extra)",
            "worker_highwater_update": "exact effective table ACL (missing and extra)",
            "worker_event_delete": "exact effective table ACL (missing and extra)",
            "worker_bytes_delete": "exact effective table ACL (missing and extra)",
            "worker_restart_delete": "exact effective table ACL (missing and extra)",
            "worker_keys": "exact effective table ACL (missing and extra)",
            "worker_meta_update": "exact effective table ACL (missing and extra)",
            "worker_seq": "exact effective sequence ACL",
            "worker_owner_membership": "memberships including incoming SET ROLE",
            "ledger_revoke_hourly": "journal routine owner/SD/search_path/raw ACL/body: missing=[['quota_usage_hourly']] extra=[]",
            "ledger_nologin": "roles/login/attributes: missing=[['ledger_journal']] extra=[]",
            "ledger_payload": "exact effective column ACL including secrets",
            "ledger_cursor_update": "exact effective table ACL (missing and extra)",
            "ledger_highwater_update": "exact effective table ACL (missing and extra)",
            "ledger_event_table": "exact effective table ACL (missing and extra)",
            "ledger_position_delete": "exact effective table ACL (missing and extra)",
            "ledger_keys": "exact effective table ACL (missing and extra)",
            "ledger_meta_update": "exact effective table ACL (missing and extra)",
            "ledger_seq": "exact effective sequence ACL",
            "ledger_owner_membership": "memberships including incoming SET ROLE",
            "owner_maint_dml": "journal_owner DML on journal_maint objects",
            "installer_owner_membership": "memberships including incoming SET ROLE",
            "installer_set_option": "memberships including incoming SET ROLE",
            "installer_admin_option": "memberships including incoming SET ROLE",
            "installer_member": "memberships including incoming SET ROLE",
            "installer_maint_owner": "journal routine owner/SD/search_path/raw ACL/body",
            "installer_login": "roles/login/attributes",
            "legacy_quota_rebound": "legacy quota window trigger",
        }
        raise AssertionError("unrelated failure" if name == wrong_reason else reasons.get(name, "fixture violation"))


class SystemSnapshot:
    """Replay system catalogs independently of relation OIDs in template1."""

    def __init__(self) -> None:
        self.relations = [
            {"schema": "pg_catalog", "relation": "pg_authid", "oid": "11", "shared": True, "acl": None, "public_select": False},
            {"schema": "pg_catalog", "relation": "pg_statistic", "oid": "12", "shared": False, "acl": "{}", "public_select": False},
            {"schema": "information_schema", "relation": "tables", "oid": "13", "shared": False, "acl": "{=r/postgres}", "public_select": True},
        ]
        self.columns = [{**row, "column": "rolpassword", "attnum": "1", "acl": None} for row in self.relations]
        self.trusted = self.inventory(shared=True)
        self.baseline = self.inventory()
        self.current = self.inventory()
        self.grants: set[tuple[str, ...]] = set()
        self.queries: list[str] = []

    def inventory(self, *, shared: bool = False) -> dict:
        return {kind: {tuple(row[key] for key in keys): dict(row) for row in data if not shared or row["shared"]}
                for kind, data, keys in (("relations", self.relations, ("schema", "relation")), ("columns", self.columns, ("schema", "relation", "column")))}

    def run(self, sql: str) -> str:
        self.queries.append(sql)
        column = "has_column_privilege" in sql
        kind = "columns" if column else "relations"
        if column:
            targets = set(re.findall(r"\(([0-9]+),(-?[0-9]+)\)", sql))
            selected = [row for row in self.current[kind].values() if (row["oid"], row["attnum"]) in targets]
        else:
            targets = re.search(r"c.oid IN \(([^)]*)\)", sql).group(1).split(",")
            selected = [row for row in self.current[kind].values() if row["oid"] in targets]
        return "\n".join("\t".join([role, *key, "t" if (role, *key) in self.grants else "f"])
                         for role in sorted(acl.load()["roles"]) for key, row in sorted(self.current[kind].items()) if row in selected)

    def audit(self) -> None:
        with patch.object(acl, "catalog_relations", create=True, side_effect=[self.current, self.baseline]):
            acl.check_system_relations(self, acl.load(), self.trusted)


class OperatorSnapshot:
    """Exercise fixture control flow using the committed manifest columns."""

    def __init__(self) -> None:
        manifest = json.loads((SCRIPT.parents[2] / "migrations/journal/schema_manifest.json").read_text())
        self.columns = {table: list(entry["columns"]) for table, entry in manifest["tables"].items()}
        self.calls: list[tuple[str, str, bool]] = []

    name = "fixture_clone"

    def run(self, sql: str, role: str = "postgres", *, fail: bool = False) -> str:
        self.calls.append((sql, role, fail))
        if fail:
            return "ERROR: permission denied"
        if "SELECT session_user,current_user" in sql:
            return "journal_operator\tjournal_operator"
        if "FROM pg_attribute" in sql:
            table = re.search(r"attrelid='journal\.(\w+)'", sql).group(1)
            columns = self.columns[table]
            if "attname,attidentity" in sql:
                return "\n".join(column + "\t" + ("a" if (table, column) == ("event", "seq") else "") for column in columns)
            return "\n".join(columns)
        return ""


class StatisticsSnapshot:
    """Source-contract replay, not a PostgreSQL SQL interpreter.

    The fixture replays catalog count results only when each vulnerable query
    actually covers the modeled type. Real SQL controls remain registered in CI.
    """

    def __init__(self, scenario: str) -> None:
        self.scenario = scenario

    def run(self, sql: str) -> str:
        if "SELECT pg_get_userbyid(nspowner)" in sql:
            return "journal_owner"
        if "SELECT pg_get_userbyid(datdba)" in sql:
            return "postgres"
        if "SELECT c.relname,c.relkind,c.relpersistence" in sql:
            relations = [[name, kind, "p", owner] for name, (kind, owner) in acl.load()["tables"].items()]
            return "\n".join("\t".join(row) for row in sorted([*relations, ["event_seq", "S", "p", "journal_maint"], ["privacy_incident_incident_seq_seq", "S", "p", "journal_owner"]]))
        if "SELECT c.relname,a.attname,format_type" in sql:
            manifest = json.loads((SCRIPT.parents[2] / "migrations/journal/schema_manifest.json").read_text())
            columns = [[table, column, entry["type"]] for table, spec in manifest["tables"].items() for column, entry in spec["columns"].items()]
            return "\n".join("\t".join(row) for row in sorted(columns))
        if "SELECT p.proname" in sql:
            return "\n".join(entry["name"] + "\t" + entry["arguments"] for entry in acl.load()["functions"])
        if "pg_statistic s" in sql:
            if self.scenario == "retained_array" and "typcategory='A'" in sql:
                return "1"
            if self.scenario == "retained_integer_expression" and "pg_index i" in sql and "atttypid" not in sql:
                return "1"
        if "FROM pg_index i" in sql and "attstattarget" in sql:
            if self.scenario in ("array_expression_null", "integer_expression_null") and "atttypid" not in sql:
                return "1"
        if "SELECT seqtypid=" in sql:
            return "t"
        if "SELECT attidentity" in sql:
            return "a"
        return "0"


class JournalAclTests(unittest.TestCase):
    def test_system_relation_public_grant_reaches_full_audit(self) -> None:
        snapshot = SystemSnapshot()
        snapshot.current["relations"][("pg_catalog", "pg_authid")]["acl"] = "{=r/postgres}"
        snapshot.shared_system_acl = snapshot.trusted
        with contextlib.ExitStack() as stack:
            for name in ("check_roles", "check_objects", "check_capabilities", "check_functions", "check_advisory_functions", "check_catalog_functions", "check_defaults"):
                stack.enter_context(patch.object(acl, name))
            stack.enter_context(patch.object(acl, "catalog_relations", create=True, side_effect=[snapshot.current, snapshot.baseline]))
            with self.assertRaisesRegex(AssertionError, "system relation ACL differs from template1"):
                acl.check(snapshot)

    def test_system_raw_relation_acl_drift_in_all_system_schemas_is_rejected(self) -> None:
        for key in SystemSnapshot().baseline["relations"]:
            snapshot = SystemSnapshot()
            snapshot.current["relations"][key]["acl"] = "{outsider=r/postgres}"
            with self.subTest(key=key), self.assertRaisesRegex(AssertionError, "system relation ACL differs from template1"):
                snapshot.audit()

    def test_system_raw_column_acl_preserves_null_empty_and_grant_options(self) -> None:
        for value in ("{}", "{journal_maint=r/postgres}", "{journal_maint=r*/postgres}"):
            snapshot = SystemSnapshot()
            snapshot.current["columns"][("pg_catalog", "pg_authid", "rolpassword")]["acl"] = value
            with self.subTest(acl=value), self.assertRaisesRegex(AssertionError, "system column ACL differs from template1"):
                snapshot.audit()

    def test_shared_system_drift_cannot_poison_template1_baseline(self) -> None:
        snapshot = SystemSnapshot()
        key = ("pg_catalog", "pg_authid")
        for inventory in (snapshot.current, snapshot.baseline):
            inventory["relations"][key] = {**inventory["relations"][key], "acl": "{=r/postgres}", "public_select": True}
        with self.assertRaisesRegex(AssertionError, "system relation ACL differs from template1.*effective SELECT"):
            snapshot.grants = {(role, *key) for role in acl.load()["roles"]}
            snapshot.audit()

    def test_effective_system_select_rejects_inherited_privileges_for_every_role(self) -> None:
        for role in acl.load()["roles"]:
            for key in (("pg_catalog", "pg_authid"), ("pg_catalog", "pg_statistic", "rolpassword")):
                snapshot = SystemSnapshot()
                snapshot.grants = {(role, *key)}
                with self.subTest(role=role, key=key), self.assertRaisesRegex(AssertionError, "effective SELECT"):
                    snapshot.audit()

    def test_clean_system_catalogs_allow_baseline_public_select(self) -> None:
        snapshot = SystemSnapshot()
        snapshot.grants = {(role, "information_schema", "tables") for role in acl.load()["roles"]}
        snapshot.audit()

    def test_missing_shared_system_baseline_fails_closed(self) -> None:
        with self.assertRaisesRegex(AssertionError, "shared system ACL baseline"):
            acl.check_system_relations(SystemSnapshot(), acl.load(), None)

    def test_system_inventory_uses_stable_names_and_public_table_or_column_select(self) -> None:
        snapshot = SystemSnapshot()
        wire = {"relations": snapshot.relations, "columns": snapshot.columns}
        with patch.object(snapshot, "run", return_value=json.dumps(wire)) as run:
            self.assertEqual(acl.catalog_relations(snapshot), snapshot.current)
        query = run.call_args.args[0]
        self.assertIn("('pg_catalog','information_schema')", query)
        self.assertIn("r.public_select OR EXISTS", query)
        self.assertIn("a.attnum<>0 AND NOT a.attisdropped", query)
        self.assertNotIn("relkind IN", query)
        for kind in snapshot.current:
            snapshot.current[kind] = {key: {**row, "oid": str(int(row["oid"]) + 100)} for key, row in snapshot.current[kind].items()}
        snapshot.current["columns"] = {key: {**row, "attnum": "-1"} for key, row in snapshot.current["columns"].items()}
        snapshot.audit()

    def test_system_inventory_rejects_duplicate_empty_and_invalid_rows(self) -> None:
        snapshot = SystemSnapshot()
        for wire in ({"relations": [], "columns": snapshot.columns},
                     {"relations": [*snapshot.relations, snapshot.relations[0]], "columns": snapshot.columns},
                     {"relations": snapshot.relations, "columns": [{**snapshot.columns[0], "attnum": "1);RESET ROLE"}]}):
            with self.subTest(wire=wire), patch.object(snapshot, "run", return_value=json.dumps(wire)), self.assertRaises(AssertionError):
                acl.catalog_relations(snapshot)

    def test_system_template1_connection_failure_fails_closed(self) -> None:
        snapshot = CatalogSnapshot()
        with patch.object(acl.subprocess, "run", return_value=CompletedProcess([], 1, "", "connection failed")):
            with self.assertRaisesRegex(AssertionError, "template1 system ACL baseline failed: connection failed"):
                acl.catalog_relations(snapshot, baseline=True)

    def test_missing_extra_system_relations_and_columns_are_rejected(self) -> None:
        for kind in ("relations", "columns"):
            for extra in (False, True):
                snapshot = SystemSnapshot()
                key, row = next(iter(snapshot.current[kind].items()))
                if extra:
                    snapshot.current[kind] = {**snapshot.current[kind], (*key[:-1], "unexpected"): row}
                else:
                    snapshot.current[kind] = {name: value for name, value in snapshot.current[kind].items() if name != key}
                with self.subTest(kind=kind, extra=extra), self.assertRaisesRegex(AssertionError, "ACL differs from template1"):
                    snapshot.audit()

    def test_shared_control_cleanup_verifies_even_when_cleanup_or_restore_fails(self) -> None:
        for column in (False, True):
            for failure in ("", "REVOKE", "UPDATE"):
                snapshot = NegativeSnapshot()
                def run(sql: str) -> str:
                    snapshot.calls.append(sql)
                    if failure and sql.startswith(failure):
                        raise AssertionError("cleanup failure")
                    return ""
                with self.subTest(column=column, failure=failure), patch.object(snapshot, "run", side_effect=run), patch.object(schema.acl, "catalog_relations", return_value=snapshot.shared_system_acl) as verify:
                    if failure:
                        with self.assertRaisesRegex(AssertionError, "cleanup failure"):
                            schema.restore_shared_control(snapshot, "REVOKE fixture", column=column)
                    else:
                        schema.restore_shared_control(snapshot, "REVOKE fixture", column=column)
                    verify.assert_called_once_with(snapshot, shared_only=True)
                    self.assertEqual(len(snapshot.calls), 2)
                    self.assertIn("SET attacl=NULL" if column else "SET relacl=NULL", snapshot.calls[1])

    def test_shared_control_restore_mismatch_aborts_before_next_control(self) -> None:
        snapshot = NegativeSnapshot()
        with patch.object(schema.acl, "check", side_effect=snapshot.audit), patch.object(schema.acl, "catalog_relations", return_value={}), contextlib.redirect_stdout(io.StringIO()):
            with self.assertRaisesRegex(AssertionError, "shared system ACL restore verification"):
                schema.negative_controls(snapshot)
        self.assertEqual(snapshot.clones[-1].name, "journal_negative_system_public")
        self.assertTrue(snapshot.clones[-1].calls[-1].startswith("UPDATE pg_catalog.pg_class SET relacl=NULL"))

    def test_system_control_mutation_failure_still_restores_and_verifies(self) -> None:
        snapshot = NegativeSnapshot()
        original = NegativeSnapshot.run
        def run(database: NegativeSnapshot, sql: str) -> str:
            if sql == "GRANT SELECT ON pg_catalog.pg_authid TO PUBLIC":
                raise AssertionError("mutation failure")
            return original(database, sql)
        with patch.object(NegativeSnapshot, "run", new=run), patch.object(schema.acl, "check", side_effect=snapshot.audit), patch.object(schema.acl, "catalog_relations", return_value=snapshot.shared_system_acl) as verify, contextlib.redirect_stdout(io.StringIO()):
            with self.assertRaisesRegex(AssertionError, "mutation failure"):
                schema.negative_controls(snapshot)
        verify.assert_called_once()
        self.assertEqual(len(snapshot.clones[-1].calls), 2)

    def test_all_twenty_negative_controls_and_exact_catalog_mutations_are_registered(self) -> None:
        snapshot = NegativeSnapshot()
        output = io.StringIO()
        with patch.object(schema.acl, "check", side_effect=snapshot.audit), patch.object(schema.acl, "catalog_relations", return_value=snapshot.shared_system_acl), contextlib.redirect_stdout(output):
            schema.negative_controls(snapshot)
            self.assertEqual(len(snapshot.clones), 138)
            self.assertEqual(output.getvalue().count("audit RED as required"), 138)
        self.assertEqual({clone.name for clone in snapshot.clones if "_counted_" in clone.name}, {"journal_negative_counted_"+name for name in ("epoch","scope","origin")})
        self.assertEqual([clone.name for clone in snapshot.clones if "_window_" in clone.name], ["journal_negative_window_scope"])
        self.assertEqual([(clone.name, clone.mutation) for clone in snapshot.clones if "_open_rounds_" in clone.name], [
            ("journal_negative_open_rounds_public_execute", "GRANT EXECUTE ON FUNCTION journal.readback_open_operations() TO PUBLIC")])
        # 4-07 S4 (K-12): the installer membership and owner, exactly.
        self.assertEqual([(clone.name.removeprefix("journal_negative_"), clone.mutation) for clone in snapshot.clones if "_installer_" in clone.name], [
            ("installer_owner_membership", "GRANT journal_maint TO journal_owner WITH INHERIT TRUE, SET FALSE"),
            ("installer_set_option", "GRANT journal_maint TO journal_installer WITH SET TRUE"),
            ("installer_admin_option", "GRANT journal_maint TO journal_installer WITH ADMIN TRUE"),
            ("installer_member", "GRANT journal_installer TO journal_owner WITH INHERIT TRUE, SET FALSE"),
            ("installer_maint_owner", "ALTER FUNCTION journal.install_generation_bounds(integer) OWNER TO journal_maint"),
            ("installer_login", "ALTER ROLE journal_installer LOGIN")])
        snapshot.clones = [clone for clone in snapshot.clones
                           if not any(part in clone.name for part in ("_counted_", "_open_rounds_", "_window_", "_installer_"))]
        # S5 journal_maint/readback (21), then S6 budget_sampler (14), S7 cleanup (6), 2-31 advisory locks (14),
        # definer row security (2), 2-40/3-02 role row_security (3), worker allowlist reds (11),
        # owner_maint_dml (1) and the quota-trigger rebound.
        self.assertEqual([clone.name.removeprefix("journal_negative_") for clone in snapshot.clones[-85:-64]], ['maint_readback_insert', 'maint_readback_update', 'maint_readback_delete', 'maint_readback_truncate', 'maint_stat_file', 'maint_read_server_files', 'owner_stat_file_overload', 'capture_revoke_execute', 'witness_public_execute', 'horizon_public_execute', 'export_search_path', 'readback_grant', 'readback_membership', 'readback_overload', 'maint_revoke_login', 'maint_create_journal', 'maint_language', 'maint_temp', 'part_create_other', 'keytable_trigger', 'keytable_policy'])
        self.assertIn("pg_stat_file(text,boolean) TO journal_maint", snapshot.clones[-81].mutation)
        self.assertEqual(snapshot.clones[-65].mutation, "CREATE POLICY s5_probe ON journal.dedup_business_key USING (true)")
        s4 = snapshot.clones[:-85]
        self.assertEqual([(clone.name, clone.mutation) for clone in s4[-24:-19]], [
            ("journal_negative_catalog_public", "GRANT EXECUTE ON FUNCTION pg_catalog.pg_promote(boolean,integer) TO PUBLIC"),
            ("journal_negative_catalog_role", "GRANT EXECUTE ON FUNCTION pg_catalog.pg_switch_wal() TO journal_maint"),
            ("journal_negative_system_public", "GRANT SELECT ON pg_catalog.pg_authid TO PUBLIC"),
            ("journal_negative_system_column", "GRANT SELECT (rolpassword) ON pg_catalog.pg_authid TO journal_maint"),
            ("journal_negative_system_local", "GRANT SELECT ON pg_catalog.pg_statistic TO journal_maint"),
        ])
        self.assertEqual([clone.name.removeprefix("journal_negative_") for clone in s4[-19:-10]], [
            "ingest_grant", "ingest_seq_insert", "ingest_table_insert", "ingest_membership", "monitor_set_option", "ingest_overload",
            "ingest_revoke_execute", "ingest_revoke_payload_insert", "ingest_revoke_meta_select"])
        # S4 journal_guard: three missing rights, three extra rights, SET and owner membership.
        self.assertEqual([(clone.name.removeprefix("journal_negative_"), clone.mutation) for clone in s4[-10:-2]], [
            ("guard_revoke_reload", "REVOKE EXECUTE ON FUNCTION pg_catalog.pg_reload_conf() FROM journal_guard"),
            ("guard_revoke_log_insert", "REVOKE INSERT ON journal.durability_log FROM journal_guard"),
            ("guard_revoke_monitor", "REVOKE pg_monitor FROM journal_guard"),
            ("guard_update_log", "GRANT UPDATE ON journal.durability_log TO journal_guard"),
            ("guard_select_event", "GRANT SELECT ON journal.event TO journal_guard"),
            ("guard_snapshot_insert", "GRANT INSERT ON journal.budget_snapshot TO journal_guard"),
            ("guard_set_option", "GRANT pg_signal_backend TO journal_guard WITH SET TRUE"),
            ("guard_owner_membership", "GRANT journal_owner TO journal_guard")])
        # S4 database settings: the flag value and a per-role setting.
        self.assertEqual([clone.name.removeprefix("journal_negative_") for clone in s4[-2:]], ["database_flag_off", "database_role_setting"])
        self.assertIn("journal.allow_degraded = %L', current_database(), 'off'", s4[-2].mutation)
        self.assertIn("ALTER ROLE journal_guard IN DATABASE %I SET", s4[-1].mutation)
        # S6 budget_sampler: four missing rights, extra rights/overload/ACL/path, membership and role attributes.
        self.assertEqual([clone.name.removeprefix("journal_negative_") for clone in snapshot.clones[-64:-50]], ['sampler_revoke_execute', 'sampler_revoke_cursor_select', 'sampler_revoke_quota_delete', 'sampler_nologin', 'sampler_payload', 'sampler_snapshot_delete', 'sampler_key_select', 'sampler_log_insert', 'sampler_overload', 'sampler_public_execute', 'sampler_search_path', 'sampler_owner_membership', 'sampler_alter_role', 'owner_key_widen'])
        self.assertEqual([clone.name.removeprefix("journal_negative_") for clone in snapshot.clones[-50:-44]], ['cleanup_revoke_execute', 'cleanup_public_execute', 'cleanup_search_path', 'cleanup_meta_update', 'cleanup_allocator', 'cleanup_overload'])
        self.assertEqual([clone.name.removeprefix("journal_negative_") for clone in snapshot.clones[-44:-30]], ['advisory_public', 'advisory_maint_shared', 'advisory_sampler_bigint', 'advisory_revoke_owner', 'advisory_revoke_writer', 'leader_lifecycle_sampler', 'leader_cleanup_sampler', 'leader_release_public', 'leader_sampler_maint', 'leader_processing_worker', 'leader_revoke_sampler', 'leader_invoker', 'leader_owner', 'leader_overload'])
        self.assertEqual(snapshot.clones[-44].mutation, "GRANT EXECUTE ON FUNCTION pg_catalog.pg_advisory_lock(integer,integer) TO PUBLIC")
        self.assertEqual(snapshot.clones[-31].mutation, "CREATE FUNCTION journal.sampler_leader_try(integer) RETURNS boolean LANGUAGE sql AS 'SELECT false'")
        self.assertEqual([(clone.name.removeprefix("journal_negative_"), clone.mutation) for clone in snapshot.clones[-30:]], [
            ("definer_row_security_reader", "ALTER FUNCTION journal.key_stats(timestamptz,timestamptz) RESET row_security"),
            ("definer_row_security_leader", "ALTER FUNCTION journal.sampler_leader_try() SET row_security = on"),
            ("login_row_security_sampler", "ALTER ROLE budget_sampler RESET row_security"),
            ("login_row_security_writer", "ALTER ROLE ingest_writer RESET row_security"),
            ("login_row_security_worker", "ALTER ROLE worker_reader RESET row_security"),
            ("login_row_security_ledger", "ALTER ROLE ledger_journal RESET row_security"),
            ("worker_revoke_standby", "REVOKE EXECUTE ON FUNCTION journal.standby_flush_lsn() FROM worker_reader"),
            ("worker_nologin", "ALTER ROLE worker_reader NOLOGIN"),
            ("worker_cursor_update", "GRANT UPDATE ON journal.journal_cursor TO worker_reader"),
            ("worker_highwater_update", "GRANT UPDATE ON journal.processing_highwater TO worker_reader"),
            ("worker_event_delete", "GRANT DELETE ON journal.event TO worker_reader"),
            ("worker_bytes_delete", "GRANT DELETE ON journal.org_processed_bytes TO worker_reader"),
            ("worker_restart_delete", "GRANT DELETE ON journal.worker_restart TO worker_reader"),
            ("worker_keys", "GRANT SELECT ON journal.dedup_event_key TO worker_reader"),
            ("worker_meta_update", "GRANT UPDATE ON journal.journal_meta TO worker_reader"),
            ("worker_seq", "GRANT USAGE ON SEQUENCE journal.event_seq TO worker_reader"),
            ("worker_owner_membership", "GRANT journal_owner TO worker_reader"),
            ("ledger_revoke_hourly", "REVOKE EXECUTE ON FUNCTION journal.quota_usage_hourly(timestamptz,timestamptz,uuid) FROM ledger_journal"),
            ("ledger_nologin", "ALTER ROLE ledger_journal NOLOGIN"),
            ("ledger_payload", "GRANT SELECT (payload) ON journal.event TO ledger_journal"),
            ("ledger_cursor_update", "GRANT UPDATE ON journal.journal_cursor TO ledger_journal"),
            ("ledger_highwater_update", "GRANT UPDATE ON journal.processing_highwater TO ledger_journal"),
            ("ledger_event_table", "GRANT SELECT ON journal.event TO ledger_journal"),
            ("ledger_position_delete", "GRANT DELETE ON journal.ledger_position TO ledger_journal"),
            ("ledger_keys", "GRANT SELECT ON journal.dedup_event_key TO ledger_journal"),
            ("ledger_meta_update", "GRANT UPDATE ON journal.journal_meta TO ledger_journal"),
            ("ledger_seq", "GRANT USAGE ON SEQUENCE journal.event_seq TO ledger_journal"),
            ("ledger_owner_membership", "GRANT journal_owner TO ledger_journal"),
            ("owner_maint_dml", "GRANT INSERT ON journal.event TO journal_owner"),
            ("legacy_quota_rebound", "DROP TRIGGER budget_snapshot_legacy_window ON journal.budget_snapshot; CREATE TRIGGER budget_snapshot_legacy_window BEFORE INSERT OR UPDATE ON journal.budget_snapshot FOR EACH ROW EXECUTE FUNCTION pg_catalog.suppress_redundant_updates_trigger()")])
        quick = inspect.getsource(schema.quick_cluster)
        self.assertIn("reds == red_controls()", quick)
        self.assertIn("{reds} red controls", quick)
        self.assertEqual(schema.red_controls(), 150)

    def test_missing_right_controls_require_a_missing_report(self) -> None:
        snapshot = NegativeSnapshot()
        def extra_only(database: NegativeSnapshot) -> None:
            if database.mutation.startswith("REVOKE EXECUTE ON FUNCTION journal.lock_keys"):
                raise AssertionError("journal routine owner/SD/search_path/raw ACL/body: missing=[] extra=[['x']]")
            snapshot.audit(database)
        with patch.object(schema.acl, "check", side_effect=extra_only), patch.object(schema.acl, "catalog_relations", return_value=snapshot.shared_system_acl):
            with contextlib.redirect_stdout(io.StringIO()), self.assertRaisesRegex(AssertionError, "must report the missing right"):
                schema.negative_controls(snapshot)

    def test_catalog_controls_reject_unrelated_failure_reasons(self) -> None:
        for name in ("grant", "membership", "overload", "grant_execute", "old_signature", "public_execute", "search_path", "bootstrap_execute", "default_missing", "default_empty", "statistics_default", "array_expression", "integer_expression", "array_retained", "integer_retained", "catalog_public", "catalog_role", "system_public", "system_column", "system_local", "ingest_grant", "ingest_seq_insert", "ingest_table_insert", "ingest_membership", "monitor_set_option", "ingest_overload", "ingest_revoke_execute", "ingest_revoke_payload_insert", "ingest_revoke_meta_select", "guard_revoke_reload", "guard_revoke_log_insert", "guard_revoke_monitor", "guard_update_log", "guard_select_event", "guard_snapshot_insert", "guard_set_option", "guard_owner_membership", "database_flag_off", "database_role_setting", *['maint_readback_insert', 'maint_readback_update', 'maint_readback_delete', 'maint_readback_truncate', 'maint_stat_file', 'maint_read_server_files', 'owner_stat_file_overload', 'capture_revoke_execute', 'witness_public_execute', 'horizon_public_execute', 'export_search_path', 'readback_grant', 'readback_membership', 'readback_overload', 'maint_revoke_login', 'maint_create_journal', 'maint_language', 'maint_temp', 'part_create_other', 'keytable_trigger', 'keytable_policy'], "sampler_revoke_execute", "sampler_revoke_cursor_select", "sampler_revoke_quota_delete", "sampler_nologin", "sampler_payload", "sampler_snapshot_delete", "sampler_key_select", "sampler_log_insert", "sampler_overload", "sampler_public_execute", "sampler_search_path", "sampler_owner_membership", "sampler_alter_role", "owner_key_widen", "cleanup_revoke_execute", "cleanup_public_execute", "cleanup_search_path", "cleanup_meta_update", "cleanup_allocator", "cleanup_overload", *['advisory_public', 'advisory_maint_shared', 'advisory_sampler_bigint', 'advisory_revoke_owner', 'advisory_revoke_writer', 'leader_lifecycle_sampler', 'leader_cleanup_sampler', 'leader_release_public', 'leader_sampler_maint', 'leader_processing_worker', 'leader_revoke_sampler', 'leader_invoker', 'leader_owner', 'leader_overload', 'login_row_security_worker', 'login_row_security_ledger', 'worker_revoke_standby', 'worker_nologin', 'worker_cursor_update', 'worker_highwater_update', 'worker_event_delete', 'worker_bytes_delete', 'worker_restart_delete', 'worker_keys', 'worker_meta_update', 'worker_seq', 'worker_owner_membership', 'ledger_revoke_hourly', 'ledger_nologin', 'ledger_payload', 'ledger_cursor_update', 'ledger_highwater_update', 'ledger_event_table', 'ledger_position_delete', 'ledger_keys', 'ledger_meta_update', 'ledger_seq', 'ledger_owner_membership']):
            snapshot = NegativeSnapshot()
            with self.subTest(name=name), patch.object(schema.acl, "check", side_effect=lambda database: snapshot.audit(database, wrong_reason=name)), patch.object(schema.acl, "catalog_relations", return_value=snapshot.shared_system_acl):
                with contextlib.redirect_stdout(io.StringIO()), self.assertRaisesRegex(AssertionError, f"negative {name} failed for unrelated reason"):
                    schema.negative_controls(snapshot)

    def test_both_catalog_grants_report_the_required_reasons(self) -> None:
        for index, role in ((1, "PUBLIC"), (2, "journal_maint")):
            snapshot = CatalogSnapshot()
            signature = snapshot.current[index]["signature"]
            snapshot.current[index] = {**snapshot.current[index], "acl": "{postgres=X/postgres," + ("" if role == "PUBLIC" else role) + "=X/postgres}"}
            snapshot.grants = {(name, signature) for name in (acl.load()["roles"] if role == "PUBLIC" else [role])}
            with self.subTest(role=role), self.assertRaisesRegex(AssertionError, "ACL differs from template1.*effective EXECUTE"):
                snapshot.audit()

    def test_catalog_baseline_matches_signatures_despite_different_oids(self) -> None:
        snapshot = CatalogSnapshot()
        snapshot.audit()
        self.assertEqual(snapshot.commands, [("postgres", "template1")])
        self.assertEqual(len(snapshot.queries), 3)
        for sql in snapshot.queries:
            self.assertEqual(sql.splitlines()[:2], [chr(92) + "set QUIET on", "SET search_path = pg_catalog;"])
        self.assertIn("p.oid::regprocedure::text", snapshot.queries[0])
        self.assertIn("p.proacl::text AS acl", snapshot.queries[0])
        self.assertIn("a.grantee=0 AND a.privilege_type='EXECUTE'", snapshot.queries[0])

    def test_catalog_raw_acl_preserves_null_and_empty(self) -> None:
        for index, changed in ((0, "{}"), (1, None)):
            snapshot = CatalogSnapshot()
            snapshot.current[index] = {**snapshot.current[index], "acl": changed}
            with self.subTest(index=index), self.assertRaisesRegex(AssertionError, "ACL differs from template1"):
                snapshot.audit()

    def test_catalog_missing_and_extra_functions_are_rejected(self) -> None:
        for missing in (True, False):
            snapshot = CatalogSnapshot()
            snapshot.current = snapshot.current[1:] if missing else [*snapshot.current, {**snapshot.current[0], "signature": "unexpected()", "oid": "999"}]
            with self.subTest(missing=missing), self.assertRaisesRegex(AssertionError, "ACL differs from template1"):
                snapshot.audit()

    def test_public_default_function_acl_drift_is_also_rejected(self) -> None:
        snapshot = CatalogSnapshot()
        snapshot.current[0] = {**snapshot.current[0], "acl": "{=X/postgres,outsider=X/postgres}"}
        with self.assertRaisesRegex(AssertionError, "ACL differs from template1.*abs"):
            snapshot.audit()

    def test_effective_execute_is_checked_for_every_role_and_protected_function(self) -> None:
        for role in acl.load()["roles"]:
            for signature in ("pg_promote(boolean,integer)", "pg_switch_wal()", "pg_stat_file(text)"):
                snapshot = CatalogSnapshot()
                # Raw ACLs stay unchanged: model access inherited from a builtin.
                snapshot.grants = {(role, signature)}
                with self.subTest(role=role, signature=signature), self.assertRaisesRegex(AssertionError, "effective EXECUTE"):
                    snapshot.audit()

    def test_effective_protected_set_comes_from_template1_not_current_public(self) -> None:
        snapshot = CatalogSnapshot()
        snapshot.current[1] = {**snapshot.current[1], "acl": "{=X/postgres}", "public_execute": True}
        snapshot.grants = {(role, snapshot.current[1]["signature"]) for role in acl.load()["roles"]}
        with self.assertRaisesRegex(AssertionError, "ACL differs from template1.*effective EXECUTE"):
            snapshot.audit()

    def test_unprotected_public_functions_do_not_require_role_allowances(self) -> None:
        snapshot = CatalogSnapshot()
        snapshot.grants = {(role, "abs(integer)") for role in acl.load()["roles"]}
        snapshot.audit()

    def test_future_allowances_are_exact_by_role_and_overload(self) -> None:
        snapshot = CatalogSnapshot()
        policy = acl.load()
        # pg_signal_backend is a predefined role, covered by check_roles.
        # This test-only policy demonstrates exact administrative signatures
        # beyond the S4 pg_reload_conf() grant already in the policy.
        allowances = [["journal_guard", "pg_rotate_logfile()"], ["journal_owner", "pg_stat_file(text)"]]
        policy = {**policy, "catalog_function_execute": policy["catalog_function_execute"] + allowances}
        snapshot.grants = {tuple(row) for row in allowances}
        snapshot.audit(policy)
        for extra in (("journal_maint", "pg_stat_file(text)"), ("journal_maint", "pg_stat_file(text,boolean)")):
            snapshot.grants = {*(tuple(row) for row in allowances), extra}
            with self.subTest(extra=extra), self.assertRaisesRegex(AssertionError, "effective EXECUTE"):
                snapshot.audit(policy)

    def test_raw_override_is_complete_acl_not_a_function_bypass(self) -> None:
        snapshot = CatalogSnapshot()
        expected = "{postgres=X/postgres,journal_guard=X/postgres}"
        # S4 policy: the exact raw override and the direct EXECUTE of journal_guard
        # (S5 adds only the owner's inventory-only pg_stat_file overload).
        policy = acl.load()
        waldir = "{postgres=X/postgres,pg_monitor=X/postgres,monitor=X/postgres}"
        self.assertEqual(policy["catalog_function_acl"], [["pg_reload_conf()", expected],
                                                          ["pg_stat_file(text,boolean)", "{postgres=X/postgres,journal_owner=X/postgres}"],
                                                          ["pg_ls_waldir()", waldir]])
        self.assertEqual(snapshot.current[3]["acl"], expected)
        snapshot.audit(policy)
        for changed in (None, "{}", expected.replace("guard=X", "guard=X*"), expected.replace("guard=X/postgres", "guard=X/outsider"), expected.replace("}", ",outsider=X/postgres}")):
            snapshot.current[3] = {**snapshot.current[3], "acl": changed}
            with self.subTest(acl=changed), self.assertRaisesRegex(AssertionError, "ACL differs from template1"):
                snapshot.audit(policy)
        # 4-08 R1: the same exactness for monitor's pg_ls_waldir() override.
        index = next(position for position, row in enumerate(CatalogSnapshot().current) if row["signature"] == "pg_ls_waldir()")
        for changed in ("{postgres=X/postgres,pg_monitor=X/postgres}", waldir.replace("monitor=X/", "monitor=X*/"),
                        waldir.replace("}", ",replicator=X/postgres}")):
            snapshot = CatalogSnapshot()
            snapshot.current[index] = {**snapshot.current[index], "acl": changed}
            with self.subTest(acl=changed), self.assertRaisesRegex(AssertionError, "ACL differs from template1"):
                snapshot.audit(policy)

    def test_missing_future_execute_allowance_is_rejected(self) -> None:
        # Raw override present, effective EXECUTE missing: still red.
        snapshot = CatalogSnapshot()
        snapshot.direct = set()
        with self.assertRaisesRegex(AssertionError, "effective EXECUTE.*missing=\\[\\['journal_guard', 'pg_reload_conf\\(\\)'"):
            snapshot.audit(acl.load())

    def test_unknown_role_signature_wildcard_and_malformed_allowances_are_rejected(self) -> None:
        for key, value in (("catalog_function_execute", [["outsider", "pg_reload_conf()"]]),
                           ("catalog_function_execute", [["journal_guard", "pg_stat_file(*)"]]),
                           ("catalog_function_acl", [["pg_stat_file", "{}"]]),
                           ("catalog_function_acl", [["pg_reload_conf()", []]]),
                           ("catalog_function_acl", [["pg_reload_conf()"]]),
                           ("catalog_function_execute", "all"),
                           ("catalog_function_execute", [["journal_guard", "abs(integer)"]])):
            with self.subTest(value=value), self.assertRaises(ValueError):
                CatalogSnapshot().audit({**acl.load(), key: value})

    def test_duplicate_catalog_allowances_and_inventory_are_rejected(self) -> None:
        for key, row in (("catalog_function_acl", ["pg_reload_conf()", None]), ("catalog_function_execute", ["journal_guard", "pg_reload_conf()"] )):
            with self.subTest(key=key), self.assertRaisesRegex(ValueError, "duplicate"):
                CatalogSnapshot().audit({**acl.load(), key: [row, row]})
        snapshot = CatalogSnapshot()
        snapshot.current = [*snapshot.current, snapshot.current[0]]
        with self.assertRaisesRegex(AssertionError, "duplicate"):
            snapshot.audit()

    def test_template1_failures_are_not_accepted_as_empty_inventory(self) -> None:
        snapshot = CatalogSnapshot()
        with patch.object(acl.subprocess, "run", return_value=CompletedProcess([], 1, "", "connection failed")):
            with self.assertRaisesRegex(AssertionError, "template1 function baseline failed: connection failed"):
                acl.catalog_functions(snapshot, baseline=True)

    def test_baseline_and_current_route_through_database_wrapper_in_clones(self) -> None:
        snapshot = CatalogSnapshot()
        response = CompletedProcess([], 0, json.dumps(snapshot.baseline), "")
        for name in ("journal_s1", "journal_negative_catalog_role"):
            database = schema.Database(snapshot, name)
            with patch.object(acl.subprocess, "run", return_value=response) as run:
                acl.catalog_functions(database)
                acl.catalog_functions(database, baseline=True)
            self.assertEqual(snapshot.commands[-2:], [("postgres", name), ("postgres", "template1")])
            self.assertEqual(run.call_args_list[0].args[0], ["fixture-psql", name])
            self.assertEqual(run.call_args_list[1].args[0], ["fixture-psql", "template1"])

    def test_catalog_allowances_are_exactly_the_pg_monitor_membership(self) -> None:
        policy = acl.load()
        # ADR-0001 §3/§12: journal_owner and journal_guard are members of
        # pg_monitor; journal_guard also of pg_signal_backend and EXECUTE
        # pg_reload_conf(); nothing else.
        # S5: journal_owner also EXECUTEs exactly pg_stat_file(text,boolean) (inventory-only SQL witness).
        # 4-08 R1 (R-15): monitor's only own catalog grant is EXECUTE on pg_ls_waldir().
        self.assertEqual(policy["catalog_function_acl"], [["pg_reload_conf()", "{postgres=X/postgres,journal_guard=X/postgres}"],
                                                          ["pg_stat_file(text,boolean)", "{postgres=X/postgres,journal_owner=X/postgres}"],
                                                          ["pg_ls_waldir()", "{postgres=X/postgres,pg_monitor=X/postgres,monitor=X/postgres}"]])
        owner = {signature for role, signature in policy["catalog_function_execute"] if role == "journal_owner"}
        guard = {signature for role, signature in policy["catalog_function_execute"] if role == "journal_guard"}
        # 4-08 R1 (R-15): monitor holds what pg_read_all_stats gives on PostgreSQL
        # 18.6 (the memory-context/shmem/AIO readers, derived live) plus pg_ls_waldir():
        # a strict subset of pg_monitor's set, without the log/tmp/logical directory readers.
        monitor = {signature for role, signature in policy["catalog_function_execute"] if role == "monitor"}
        self.assertEqual({role for role, _ in policy["catalog_function_execute"]}, {"journal_owner", "journal_guard", "monitor"})
        self.assertEqual(guard | {"pg_stat_file(text,boolean)"}, owner | {"pg_reload_conf()"})
        self.assertEqual(monitor, {"pg_get_aios()", "pg_get_backend_memory_contexts()", "pg_get_shmem_allocations()",
                                   "pg_get_shmem_allocations_numa()", "pg_ls_waldir()"})
        self.assertLess(monitor, guard - {"pg_reload_conf()"})
        self.assertEqual(policy["memberships"], [["pg_monitor", "journal_owner", "postgres", True, False, False],
                                                 ["pg_monitor", "journal_guard", "postgres", True, False, False],
                                                 ["pg_signal_backend", "journal_guard", "postgres", True, False, False],
                                                 ["pg_read_all_stats", "monitor", "postgres", True, False, False],
                                                 # 4-07 S4 (K-12): the installer owner inherits journal_maint.
                                                 ["journal_maint", "journal_installer", "postgres", True, False, False]])
        self.assertEqual({role for role, _, _ in policy["system_select"]}, {"journal_owner", "journal_guard", "monitor"})
        self.assertEqual({tuple(row[1:]) for row in policy["system_select"] if row[0] == "monitor"},
                         {tuple(row[1:]) for row in policy["system_select"] if row[0] == "journal_owner"})
        self.assertEqual(policy["inherited_roles"], {"journal_owner": ["pg_monitor", "pg_read_all_settings", "pg_read_all_stats", "pg_stat_scan_tables"],
                                                     "journal_guard": ["pg_monitor", "pg_read_all_settings", "pg_read_all_stats", "pg_signal_backend", "pg_stat_scan_tables"],
                                                     "journal_installer": ["journal_maint"],
                                                     "monitor": ["pg_read_all_stats"]})
        self.assertNotIn("pg_read_server_files", json.dumps(policy))

    def test_administrative_public_grant_reaches_full_audit(self) -> None:
        snapshot = type("Snapshot", (), {"run": lambda self, sql: "0"})()
        # Keep the full audit call site: the old file-function filter silently
        # accepted pg_promote grants even when every other S1 check passed.
        with contextlib.ExitStack() as stack:
            for name in ("check_roles", "check_objects", "check_capabilities", "check_functions", "check_advisory_functions", "check_defaults", "check_database_settings"):
                stack.enter_context(patch.object(acl, name))
            stack.enter_context(patch.object(acl, "catalog_functions", create=True, side_effect=[
                {"pg_promote(boolean,integer)": {"oid": "10", "acl": "{=X/postgres}", "public_execute": True}},
                {"pg_promote(boolean,integer)": {"oid": "20", "acl": "{}", "public_execute": False}},
            ]))
            with self.assertRaisesRegex(AssertionError, "pg_catalog function ACL differs from template1"):
                acl.check(snapshot, {**acl.load(), "catalog_function_acl": [], "catalog_function_execute": []})

    def test_migration_does_not_give_operator_default_acl_ownership(self) -> None:
        migration = (SCRIPT.parents[2] / "migrations/journal/202611160001_journal_schema.up.sql").read_text()
        snapshot = RoleSnapshot()
        # Each FOR ROLE alteration creates an owned pg_default_acl catalog row.
        snapshot.owns = any(
            f"ALTER DEFAULT PRIVILEGES FOR ROLE {role} " in migration
            for role in [*acl.load()["future_roles"], "journal_operator"]
        )
        acl.check_roles(snapshot, acl.load())

    def test_clean_initial_roles(self) -> None:
        acl.check_roles(RoleSnapshot(), acl.load())

    def test_operator_nologin_is_rejected(self) -> None:
        with self.assertRaisesRegex(AssertionError, "login/attributes"):
            acl.check_roles(RoleSnapshot(login=False), acl.load())

    def test_missing_replication_is_rejected(self) -> None:
        with self.assertRaisesRegex(AssertionError, "login/attributes"):
            acl.check_roles(RoleSnapshot(replication=False), acl.load())

    def test_connection_limit_drift_is_rejected(self) -> None:
        # 4-08 R1: replicator 2, monitor 3, every other role unlimited (-1).
        for drift in ({"replicator": -1}, {"replicator": 3}, {"monitor": -1}, {"monitor": 4},
                      {"ingest_writer": 5}, {"journal_operator": 1}):
            with self.subTest(drift=drift), self.assertRaisesRegex(AssertionError, "role connection limits"):
                acl.check_roles(RoleSnapshot(connection_limits=drift), acl.load())

    def test_infra_login_policy_is_exact(self) -> None:
        def monitor_rows(policy: dict) -> list:
            return [row for row in policy["memberships"] if row[1] == "monitor"]

        def waldir_row(policy: dict) -> int:
            return next(index for index, row in enumerate(policy["catalog_function_acl"]) if row[0] == "pg_ls_waldir()")
        cases = {
            "limit removed": lambda p: p["connection_limits"].pop("monitor"),
            "limit raised": lambda p: p["connection_limits"].update(replicator=3),
            "limit on another role": lambda p: p["connection_limits"].update(ingest_writer=2),
            "limit as bool": lambda p: p["connection_limits"].update(replicator=True),
            "replicator not LOGIN": lambda p: p["login"].remove("replicator"),
            "replicator CONNECT": lambda p: p["connect"].append("replicator"),
            "replicator membership": lambda p: p["memberships"].append(["pg_read_all_stats", "replicator", "postgres", True, False, False]),
            "monitor via pg_monitor": lambda p: monitor_rows(p)[0].__setitem__(0, "pg_monitor"),
            "monitor inherits pg_read_all_settings": lambda p: p["inherited_roles"]["monitor"].append("pg_read_all_settings"),
            "monitor pg_ls_waldir ACL missing": lambda p: p["catalog_function_acl"].pop(waldir_row(p)),
            "monitor pg_ls_waldir grant option": lambda p: p["catalog_function_acl"][waldir_row(p)].__setitem__(1, "{postgres=X/postgres,pg_monitor=X/postgres,monitor=X*/postgres}"),
            "monitor another function ACL": lambda p: p["catalog_function_acl"].append(["pg_ls_logdir()", "{postgres=X/postgres,pg_monitor=X/postgres,monitor=X/postgres}"]),
            "replicator pg_ls_waldir ACL": lambda p: p["catalog_function_acl"][waldir_row(p)].__setitem__(1, "{postgres=X/postgres,pg_monitor=X/postgres,monitor=X/postgres,replicator=X/postgres}"),
            "monitor executes pg_ls_logdir": lambda p: p["catalog_function_execute"].append(["monitor", "pg_ls_logdir()"]),
            "monitor misses pg_get_aios": lambda p: p["catalog_function_execute"].remove(["monitor", "pg_get_aios()"]),
            "replicator executes": lambda p: p["catalog_function_execute"].append(["replicator", "pg_ls_waldir()"]),
            "monitor selects pg_hba_file_rules": lambda p: p["system_select"].append(["monitor", "pg_catalog", "pg_hba_file_rules"]),
            "monitor misses pg_aios": lambda p: p["system_select"].remove(["monitor", "pg_catalog", "pg_aios"]),
            "replicator selects": lambda p: p["system_select"].append(["replicator", "pg_catalog", "pg_aios"]),
            "monitor without CONNECT": lambda p: p["connect"].remove("monitor"),
            "monitor schema USAGE": lambda p: p["schema_usage"].append("monitor"),
            "monitor table grant": lambda p: p["table_grants"].update(monitor={"guard_disk": ["SELECT"]}),
            "monitor column grant": lambda p: p["column_grants"].update(monitor={"guard_disk": {"SELECT": ["at"]}}),
            "monitor SET pg_read_all_stats": lambda p: monitor_rows(p)[0].__setitem__(4, True),
            "monitor no INHERIT": lambda p: monitor_rows(p)[0].__setitem__(3, False),
            "monitor ADMIN": lambda p: monitor_rows(p)[0].__setitem__(5, True),
            "monitor pg_read_all_data": lambda p: p["memberships"].append(["pg_read_all_data", "monitor", "postgres", True, False, False]),
            "monitor inherits more": lambda p: p["inherited_roles"]["monitor"].append("pg_signal_backend"),
            "monitor parameter": lambda p: p["catalog_parameter_privileges"].append(["monitor", "synchronous_standby_names", "SET"]),
        }
        for name, mutate in cases.items():
            policy = acl.load()
            mutate(policy)
            with self.subTest(name), self.assertRaises(ValueError):
                acl.infra_logins(policy)
        self.assertEqual(acl.infra_logins(acl.load()), {"monitor": 3, "replicator": 2})

    def test_e2_restores_exactly_the_policy_logins(self) -> None:
        # The E2 bootstrap resets every journal role to LOGIN iff it is in
        # LOGIN_ROLES; a role missing there would leave the product NOLOGIN.
        support = sibling("journal_e2_support")
        policy = acl.load()
        self.assertEqual(sorted(support.LOGIN_ROLES), sorted(policy["login"]))
        self.assertEqual(sorted(support.JOURNAL_ROLES), sorted(set(policy["roles"]) - {"journal_installer"}))

    def test_infra_login_migrations_hold_exactly_their_privilege_statements(self) -> None:
        # 4-08 R1 review F2: only a live catalog would notice an extra GRANT in
        # these files otherwise. Every privilege-bearing statement, top level or
        # dynamic inside the DO guards, is pinned in order; any added, removed
        # or changed one fails.
        expected = {
            "up": [
                "EXECUTE pg_catalog.format('GRANT CONNECT ON DATABASE %I TO monitor', current_database())",
                "GRANT pg_read_all_stats TO monitor WITH INHERIT TRUE, SET FALSE",
                "GRANT EXECUTE ON FUNCTION pg_catalog.pg_ls_waldir() TO monitor",
                "ALTER ROLE monitor SET default_transaction_read_only = on",
                "ALTER ROLE monitor SET statement_timeout = '5s'",
                "ALTER ROLE monitor LOGIN CONNECTION LIMIT 3",
                "ALTER ROLE replicator LOGIN CONNECTION LIMIT 2",
            ],
            "down": [
                "EXECUTE pg_catalog.format('REVOKE CONNECT ON DATABASE %I FROM monitor', current_database())",
                "REVOKE EXECUTE ON FUNCTION pg_catalog.pg_ls_waldir() FROM monitor",
                "ALTER ROLE replicator NOLOGIN CONNECTION LIMIT -1",
                "ALTER ROLE monitor NOLOGIN CONNECTION LIMIT -1",
                "ALTER ROLE replicator PASSWORD NULL",
                "ALTER ROLE monitor PASSWORD NULL",
                "REVOKE pg_read_all_stats FROM monitor",
                "ALTER ROLE monitor SET statement_timeout = '10s'",
                "ALTER ROLE monitor RESET default_transaction_read_only",
            ],
        }
        stem = SCRIPT.parents[2] / "migrations/journal/202612200001_journal_infra_logins"
        for direction, statements in expected.items():
            sql = stem.with_name(f"{stem.name}.{direction}.sql").read_text()
            with self.subTest(direction=direction):
                self.assertEqual(privilege_statements(sql), statements)
                self.assertNotRegex(sql, r"PASSWORD '")
        # The reviewer's mutation: CONNECT for replicator slipped into the up.
        up = stem.with_name(f"{stem.name}.up.sql").read_text()
        for mutated in (up.replace("TO monitor', current_database());",
                                   "TO monitor', current_database());\n  EXECUTE pg_catalog.format('GRANT CONNECT ON DATABASE %I TO replicator', current_database());"),
                        up + "GRANT CONNECT ON DATABASE journal TO replicator;\n",
                        up.replace("pg_read_all_stats TO monitor", "pg_monitor TO monitor"),
                        # Re-verify E1: SQL keywords are case-insensitive and a
                        # statement may span lines.
                        up + "grant connect on database journal to replicator;\n",
                        up + "GrAnT pg_read_all_data To monitor;\n",
                        up + "GRANT pg_read_all_data\n    TO\n  monitor;\n",
                        up.replace("GRANT EXECUTE ON FUNCTION pg_catalog.pg_ls_waldir() TO monitor;",
                                   "grant execute on function pg_catalog.pg_ls_waldir() to monitor with grant option;")):
            self.assertNotEqual(mutated, up)
            self.assertNotEqual(privilege_statements(mutated), expected["up"])
        # Keywords compare upper-cased and whitespace collapsed; identifiers as written.
        self.assertEqual(privilege_statements("grant\n  pg_read_all_stats   TO\tMonitor ;"), ["GRANT pg_read_all_stats TO Monitor"])
        # Re-verify L1: the down refuses a per-database setting of either role
        # (the guard is a catalog read, not a privilege statement, so pin its text).
        down = stem.with_name(f"{stem.name}.down.sql").read_text()
        self.assertIn("pg_catalog.pg_db_role_setting", down)
        self.assertIn("setdatabase <> 0", down)

    def test_incoming_membership_is_rejected(self) -> None:
        with self.assertRaisesRegex(AssertionError, "memberships"):
            acl.check_roles(RoleSnapshot(membership=True), acl.load())

    def test_effective_transitive_set_role_is_rejected(self) -> None:
        with self.assertRaisesRegex(AssertionError, "transitive"):
            acl.check_roles(RoleSnapshot(transitive=True), acl.load())

    def test_operator_acl_on_checked_classes_is_exempt(self) -> None:
        for catalog_class in ("pg_class", "pg_namespace", "pg_database"):
            with self.subTest(catalog_class=catalog_class):
                acl.check_roles(RoleSnapshot(operator_acl_class=catalog_class), acl.load())

    def test_operator_acl_of_another_class_is_rejected(self) -> None:
        # Negative control: an EXECUTE, type, parameter or large-object grant to
        # journal_operator is outside the exact matrices and must be reported.
        for catalog_class in ("pg_proc", "pg_type", "pg_parameter_acl", "pg_largeobject_metadata"):
            with self.subTest(catalog_class=catalog_class), self.assertRaisesRegex(AssertionError, "ACL/initial ACL/policy"):
                acl.check_roles(RoleSnapshot(operator_acl_class=catalog_class), acl.load())

    def test_operator_ownership_is_rejected(self) -> None:
        with self.assertRaisesRegex(AssertionError, "ownership"):
            acl.check_roles(RoleSnapshot(owns=True), acl.load())

    def test_policy_has_only_operator_readback(self) -> None:
        policy = acl.load()
        # S3 ingest_writer, S4 journal_guard, S5 journal_maint, S6 budget_sampler,
        # 3-02 S1 worker_reader, 3-03 S1 ledger_journal, 4-07 S4 failover.
        activated = ["ingest_writer", "journal_guard", "journal_maint", "budget_sampler",
                     "worker_reader", "ledger_journal", "failover", "journal_operator"]
        # 4-08 R1: the exporter login CONNECTs; the replication login has no CONNECT.
        self.assertEqual((policy["connect"], policy["login"]),
                         ([*activated, "monitor"], [*activated, "monitor", "replicator"]))
        grants = {entry["name"]: acl.acl_grantees(entry) for entry in policy["functions"]}
        maint = {name: ["journal_owner", "journal_maint"] for name in ("lifecycle_create_leaf", "lifecycle_stage_leaf", "privacy_close", "readback_append",
                 "readback_capture", "readback_export", "readback_sql_witness", "readback_writer_horizon",
                 "lifecycle_leader_try", "cleanup_leader_try", "cleanup_leader_release", "readback_open_operations", *acl.CLEANUP,
                 # 4-06 S7 journal_purge.
                 "purge_batch", "purge_count")}
        self.assertEqual({name: roles for name, roles in grants.items() if roles[1:]}, {
            "install_generation_bounds": ["journal_installer", "journal_owner"],
            "lock_keys": ["journal_owner", "ingest_writer"],
            "standby_flush_lsn": ["journal_owner", "ingest_writer", "worker_reader"],
            "commit_processing": ["journal_owner", "worker_reader"],
            "processing_leader_try": ["journal_owner", "worker_reader"],
            "quota_usage_hourly": ["journal_owner", "ledger_journal", "failover"],
            # 4-07 S4: the allocator, reserve_generation after the installer is closed (K-12).
            "register_candidate": ["journal_owner", "failover"],
            "reserve_generation": ["journal_owner", "failover"],
            "publish_generation": ["journal_owner", "failover"],
            "processing_leader_try_failover": ["journal_owner", "failover"],
            "db_size": ["journal_owner", "budget_sampler"], "key_stats": ["journal_owner", "budget_sampler"],
            "sampler_leader_try": ["journal_owner", "budget_sampler"],
            "budget_snapshot_legacy_window": ["journal_owner", "budget_sampler"], **maint})
        self.assertEqual(set(policy["table_grants"]) | set(policy["column_grants"]),
                         {"ingest_writer", "journal_guard", "budget_sampler", "journal_owner",
                          "worker_reader", "ledger_journal", "failover", "journal_operator"})
        self.assertEqual(policy["table_grants"]["journal_guard"], {"durability_log": ["DELETE", "INSERT", "SELECT"], "guard_disk": ["INSERT", "UPDATE"]})
        self.assertEqual(grants["bootstrap_dataset"], [])
        self.assertFalse(any(set(roles) & set(policy["future_roles"]) for roles in grants.values()))
        self.assertIn("journal_operator", policy["schema_usage"])
        self.assertNotIn("journal_operator", policy["table_grants"])
        self.assertNotIn("journal_operator", policy["future_roles"])
        self.assertEqual(policy["column_grants"]["journal_operator"], {
            table: {"SELECT": columns} for table, columns in policy["operator_select"].items()})
        self.assertNotIn("journal_installer", policy["login"])

    def test_policy_allows_exactly_the_installer_membership(self) -> None:
        # 4-07 S4 (K-12): one membership between journal roles, all three options pinned.
        base = acl.load()
        self.assertEqual([row for row in base["memberships"] if row[0] in base["roles"]], [acl.INSTALLER_MEMBERSHIP])
        self.assertEqual(acl.INSTALLER_MEMBERSHIP, ["journal_maint", "journal_installer", "postgres", True, False, False])
        cases = {
            "second membership": lambda p: p["memberships"].append(["journal_maint", "journal_owner", "postgres", True, False, False]),
            "installer with SET": lambda p: p["memberships"][-1].__setitem__(4, True),
            "installer with ADMIN": lambda p: p["memberships"][-1].__setitem__(5, True),
            "installer without INHERIT": lambda p: p["memberships"][-1].__setitem__(3, False),
            "membership removed": lambda p: p["memberships"].pop(),
            "owner inherits maint": lambda p: p["inherited_roles"]["journal_owner"].append("journal_maint"),
            "installer owns another routine": lambda p: next(f for f in p["functions"] if f["name"] == "reserve_generation").update(
                owner="journal_installer", acl="{journal_installer=X/journal_installer,failover=X/journal_installer}"),
            "installer back to journal_maint": lambda p: next(f for f in p["functions"] if f["name"] == "install_generation_bounds").update(
                owner="journal_maint", acl="{journal_maint=X/journal_maint,journal_owner=X/journal_maint}"),
        }
        for label, mutate in cases.items():
            policy = copy.deepcopy(base)
            mutate(policy)
            with self.subTest(label), self.assertRaises(ValueError):
                acl.runtime_grants(policy)
                acl.product_functions(policy)
        self.assertNotIn("worker_reader", policy["future_roles"])
        self.assertNotIn("ledger_journal", policy["future_roles"])

    def test_operator_allowlist_is_closed(self) -> None:
        actual = acl.load()["operator_select"]
        expected = {
            "journal_meta": "dataset_id generation epoch activation_id phase maint_paused_at",
            "journal_cursor": "dataset_id activation_id epoch txid seq accepted_at processed_until",
            "ledger_position": "dataset_id activation_id epoch txid seq at",
            "sampler_cursor": "dataset_id activation_id epoch txid seq",
            "durability_log": "mode at from_lsn to_lsn caught_up_lsn",
            "guard_disk": "free_bytes at",
        }
        self.assertEqual(actual, {name: columns.split() for name, columns in expected.items()})

    def test_fixed_identifier_validation(self) -> None:
        self.assertEqual(acl.ident("journal_operator"), '"journal_operator"')
        for bad in ("x;RESET ROLE", "x.y", "'", "", "a-b"):
            with self.assertRaises(ValueError):
                acl.ident(bad)

    def test_policy_inventory_matches_manifest(self) -> None:
        manifest = json.loads((SCRIPT.parents[2] / "migrations/journal/schema_manifest.json").read_text())
        self.assertEqual(set(acl.load()["tables"]), set(manifest["tables"]))
        self.assertTrue(all(entry[1] == "journal_owner" for name, entry in acl.load()["tables"].items() if not name.startswith("dedup_") and name != "event"))

    def test_default_acl_rows_and_grants_are_exact(self) -> None:
        acl.check_defaults(DefaultSnapshot(), acl.load())

    def test_missing_and_extra_default_acl_rows_are_rejected(self) -> None:
        for row in (["journal_maint", "0", "r"], ["journal_maint", "42", "f"], ["postgres", "0", "L"]):
            with self.subTest(row=row):
                snapshot = DefaultSnapshot()
                snapshot.inventory.append(row)
                with self.assertRaisesRegex(AssertionError, "default ACL rows.*extra"):
                    acl.check_defaults(snapshot, acl.load())
        snapshot = DefaultSnapshot()
        snapshot.inventory.pop()
        with self.assertRaisesRegex(AssertionError, "default ACL rows.*missing"):
            acl.check_defaults(snapshot, acl.load())

    def test_empty_or_null_default_acl_does_not_hide_missing_owner_grants(self) -> None:
        # Both '{}' and NULL explode to no rows. The expected owner grant remains.
        for empty in ([], None):
            snapshot = DefaultSnapshot()
            snapshot.grants = empty or []
            with self.assertRaisesRegex(AssertionError, "default ACL grants.*missing"):
                acl.check_defaults(snapshot, acl.load())

    def test_extra_default_acl_grantee_grantor_and_grant_option_are_rejected(self) -> None:
        for index, value in ((3, "postgres"), (4, "PUBLIC"), (5, "SELECT"), (6, "t")):
            snapshot = DefaultSnapshot()
            snapshot.grants[0][index] = value
            with self.subTest(index=index), self.assertRaisesRegex(AssertionError, "default ACL grants"):
                acl.check_defaults(snapshot, acl.load())

    def test_operator_initial_acl_dependencies_are_rejected(self) -> None:
        with self.assertRaisesRegex(AssertionError, "ACL/initial ACL/policy"):
            acl.check_roles(RoleSnapshot(dependency=True), acl.load())

    def test_dependency_queries_keep_local_and_shared_scope(self) -> None:
        snapshot = RoleSnapshot()
        acl.check_roles(snapshot, acl.load())
        queries = [sql for sql in snapshot.queries if "pg_shdepend" in sql]
        self.assertEqual(len(queries), 2)
        for sql in queries:
            self.assertIn("d.dbid IN (0,(SELECT oid FROM pg_database WHERE datname=current_database()))", sql)
        self.assertIn("d.deptype='o'", queries[0])
        self.assertIn("d.deptype IN ('a','i','r')", queries[1])
        # 2-40 / 3-02 S1 / 4-07 S4: exact role row_security=off for every LOGIN reader of journal_maint tables.
        row_security = [sql for sql in snapshot.queries if "array_to_string(rolconfig" in sql]
        self.assertEqual([re.search(r"rolname='(\w+)'", sql).group(1) for sql in row_security],
                         ["budget_sampler", "ingest_writer", "worker_reader", "ledger_journal", "failover"])

    def test_only_ddl_creators_have_default_acl_policy(self) -> None:
        policy = acl.load()
        self.assertEqual(policy["default_acl"], [["journal_maint", "0", "f"], ["journal_owner", "0", "f"]])
        self.assertEqual(policy["default_acl_grants"], [[role, "0", "f", role, role, "EXECUTE", "f"] for role in ("journal_maint", "journal_owner")])
        migration = (SCRIPT.parents[2] / "migrations/journal/202611160001_journal_schema.up.sql").read_text()
        creators = re.findall(r"ALTER DEFAULT PRIVILEGES FOR ROLE (\w+)", migration)
        self.assertEqual(sorted(creators), sorted(row[0] for row in policy["default_acl"]))

    def test_operator_checks_select_star_when_all_columns_are_allowed(self) -> None:
        snapshot = OperatorSnapshot()
        with contextlib.redirect_stdout(io.StringIO()):
            fixtures.operator(snapshot, acl.load())
        self.assertIn(("SELECT * FROM journal.durability_log LIMIT 0", "journal_operator", False), snapshot.calls)
        self.assertIn(("SET default_transaction_read_only=off; SELECT * FROM journal.journal_meta LIMIT 0", "journal_operator", True), snapshot.calls)
        updates = [sql for sql, role, fail in snapshot.calls if role == "journal_operator" and fail and "; UPDATE journal." in sql]
        for table, columns in snapshot.columns.items():
            for column in columns:
                value = "DEFAULT" if (table, column) == ("event", "seq") else "NULL"
                self.assertIn(f'SET default_transaction_read_only=off; UPDATE journal.{table} SET "{column}"={value} WHERE false', updates)
        self.assertFalse(any(sql.startswith(("GRANT ", "REVOKE ", "ALTER ROLE ")) for sql, _, _ in snapshot.calls))

    def test_operator_preserves_cluster_state_on_failure(self) -> None:
        snapshot = OperatorSnapshot()
        original = snapshot.run

        def failing(sql: str, role: str = "postgres", *, fail: bool = False) -> str:
            if sql == "SELECT session_user,current_user":
                raise AssertionError("session failure")
            return original(sql, role, fail=fail)

        with patch.object(snapshot, "run", side_effect=failing), self.assertRaisesRegex(AssertionError, "session failure"):
            fixtures.operator(snapshot, acl.load())
        self.assertFalse(any(sql.startswith(("GRANT ", "REVOKE ", "ALTER ROLE ")) for sql, _, _ in snapshot.calls))

    def test_clone_reestablishes_database_acl_and_timeout(self) -> None:
        class Cluster:
            def __init__(self) -> None:
                self.queries: list[str] = []

            def run(self, sql: str) -> None:
                self.queries.append(sql)

        cluster = Cluster()
        trusted = SystemSnapshot().trusted
        with patch.object(schema.Database, "run") as run:
            clone = schema.Database(cluster, "source", trusted).clone("clone")
        self.assertEqual(clone.name, "clone")
        self.assertIs(clone.shared_system_acl, trusted)
        self.assertEqual(cluster.queries, ['CREATE DATABASE "clone" TEMPLATE "source"'])
        self.assertEqual([call.args[0] for call in run.call_args_list], ['REVOKE ALL ON DATABASE "clone" FROM PUBLIC', 'ALTER DATABASE "clone" SET idle_in_transaction_session_timeout=\'10s\'',
                                                                          'ALTER DATABASE "clone" SET journal.allow_degraded=\'on\'',
                                                                      'GRANT CONNECT ON DATABASE "clone" TO "ingest_writer"', 'GRANT CONNECT ON DATABASE "clone" TO "journal_guard"',
                                                                      'GRANT CONNECT ON DATABASE "clone" TO "journal_maint"',
                                                                      'GRANT CONNECT ON DATABASE "clone" TO "budget_sampler"',
                                                                      'GRANT CONNECT ON DATABASE "clone" TO "worker_reader"',
                                                                      'GRANT CONNECT ON DATABASE "clone" TO "ledger_journal"',
                                                                      'GRANT CONNECT ON DATABASE "clone" TO "failover"',
                                                                      'GRANT CONNECT ON DATABASE "clone" TO "journal_operator"',
                                                                      # 4-08 R1: the exporter login; replicator has no CONNECT.
                                                                      'GRANT CONNECT ON DATABASE "clone" TO "monitor"'])

    def test_zero_target_expression_without_retained_statistics_is_accepted(self) -> None:
        acl.check_objects(StatisticsSnapshot("clean_expression"), acl.load())

    def test_default_null_array_expression_statistics_target_is_rejected(self) -> None:
        with self.assertRaisesRegex(AssertionError, "expression-index statistics targets"):
            acl.check_objects(StatisticsSnapshot("array_expression_null"), acl.load())

    def test_default_null_integer_expression_statistics_target_is_rejected(self) -> None:
        with self.assertRaisesRegex(AssertionError, "expression-index statistics targets"):
            acl.check_objects(StatisticsSnapshot("integer_expression_null"), acl.load())

    def test_retained_integer_expression_statistics_is_rejected_at_target_zero(self) -> None:
        with self.assertRaisesRegex(AssertionError, "preexisting expression-index statistics"):
            acl.check_objects(StatisticsSnapshot("retained_integer_expression"), acl.load())

    def test_retained_array_statistics_is_rejected_at_target_zero(self) -> None:
        with self.assertRaisesRegex(AssertionError, "preexisting sensitive statistics"):
            acl.check_objects(StatisticsSnapshot("retained_array"), acl.load())

    def test_expression_statistics_queries_do_not_filter_result_types(self) -> None:
        source = inspect.getsource(acl.check_objects)
        target = next(line for line in source.splitlines() if '"sensitive expression-index statistics targets"' in line)
        self.assertNotIn("atttypid", target)
        retained = next(line for line in source.splitlines() if '"no preexisting expression-index statistics"' in line)
        self.assertNotIn("atttypid", retained)
        self.assertNotIn("attstattarget", retained)
        self.assertIn("s.staattnum<=i.indnkeyatts", retained)
        self.assertIn("i.indkey[s.staattnum-1]=0", retained)

    def test_stats_query_excludes_ordinary_index_attribute_copies(self) -> None:
        source = inspect.getsource(acl.check_objects)
        table_query = next(line for line in source.splitlines() if '"sensitive parent/leaf statistics targets"' in line)
        self.assertIn("c.relkind IN ('r','p')", table_query)
        expression_query = next(line for line in source.splitlines() if '"sensitive expression-index statistics targets"' in line)
        self.assertIn("i.indexprs IS NOT NULL", expression_query)
        self.assertIn("a.attnum<=i.indnkeyatts", expression_query)
        self.assertIn("i.indkey[a.attnum-1]=0", expression_query)
        # PG18 uses NULL for a default target; <>0 would silently ignore it.
        for query in (table_query, expression_query):
            self.assertIn("a.attstattarget IS DISTINCT FROM 0", query)
            self.assertNotIn("a.attstattarget<>0", query)


if __name__ == "__main__":
    suite = unittest.defaultTestLoader.loadTestsFromTestCase(JournalAclTests)
    # 4-07 adds the two operator ACL class tests; 4-08 R1 the four infra login tests.
    assert suite.countTestCases() == 69, "selftest discovery silently changed"
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    raise SystemExit(0 if result.wasSuccessful() else 1)
