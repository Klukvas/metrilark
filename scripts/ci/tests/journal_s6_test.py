#!/usr/bin/env python3
"""DB-free S6 regressions: budget_sampler allowlist, key_stats/db_size policy and
bodies, the sampler SQL registry contract, the S6 SQL checks, the E6 registry and the migration."""
from __future__ import annotations

import copy
import hashlib
import importlib.util
import inspect
import json
import re
import sys
import unittest
from pathlib import Path
from types import ModuleType

SCRIPTS = Path(__file__).resolve().parents[1]
ROOT = SCRIPTS.parents[1]
MIGRATIONS = ROOT / "migrations/journal"
UP = MIGRATIONS / "202611172001_journal_budget_sampler.up.sql"
DOWN = MIGRATIONS / "202611172001_journal_budget_sampler.down.sql"
SAMPLER = "budget_sampler"
EVENT_COLUMNS = ["txid", "seq", "accepted_at", "organization_id", "project_id", "env_kind", "source_class", "bill_class", "record_bytes"]


def load(name: str) -> ModuleType:
    spec = importlib.util.spec_from_file_location(name, SCRIPTS / f"{name}.py")
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


acl = load("journal_acl")
schema = load("journal_schema")
s6 = load("journal_s6")
e6 = load("journal_e6")
source_checks = load("cp_source_checks")


class SamplerPolicyTests(unittest.TestCase):
    def test_allowlist_is_exactly_adr_section_twelve_plus_cursor_read(self) -> None:
        policy = acl.load()
        self.assertRegex(policy["version"], r"^(?:4-08-S16-|3-03-S[134]-|3-02-S[15]-|2-40-|2-01-S[6-8]-|2-31-)")
        rw, rwd = ["INSERT", "SELECT", "UPDATE"], ["DELETE", "INSERT", "SELECT", "UPDATE"]
        self.assertEqual(policy["table_grants"][SAMPLER], {
            "budget_snapshot": rw, "sampler_cursor": rw, "org_accepted_bytes": rw,
            "key_usage": rwd, "quota_usage": rwd, "ingest_heartbeat": rwd,
            "durability_log": ["SELECT"], "guard_disk": ["SELECT"], "journal_meta": ["SELECT"],
            "ledger_position": ["SELECT"], "org_processed_bytes": ["SELECT"]})
        self.assertEqual(policy["column_grants"][SAMPLER], {
            "event": {"SELECT": EVENT_COLUMNS},
            "journal_cursor": {"SELECT": ["dataset_id", "activation_id", "epoch", "txid", "seq"]}})
        for key in ("login", "connect", "schema_usage"):
            self.assertIn(SAMPLER, policy[key], key)
        self.assertNotIn(SAMPLER, policy["future_roles"])
        self.assertFalse([row for row in policy["memberships"] if SAMPLER in row[:2]])
        self.assertNotIn(SAMPLER, policy["inherited_roles"])
        self.assertFalse([row for row in policy["catalog_function_execute"] + policy["system_select"] if row[0] == SAMPLER])

    def test_no_payload_keys_delete_snapshot_or_guard_writes(self) -> None:
        policy = acl.load()
        tables, columns = policy["table_grants"][SAMPLER], policy["column_grants"][SAMPLER]
        self.assertTrue(set(columns["event"]["SELECT"]).isdisjoint({"payload", "event_id", "environment_id", "has_business_key"}))
        self.assertTrue({"event", "dedup_event_key", "dedup_business_key", "processing_highwater"}.isdisjoint(tables))
        # 2-40 council (a): budget_snapshot allowlist is exact SIU — no DELETE/TRUNCATE/MAINTAIN
        # (ACCESS EXCLUSIVE residual via UPDATE is accepted; no separate LOCK grant).
        snapshot = set(tables["budget_snapshot"])
        self.assertEqual(snapshot, {"INSERT", "SELECT", "UPDATE"})
        self.assertTrue({"DELETE", "TRUNCATE", "MAINTAIN", "REFERENCES", "TRIGGER"}.isdisjoint(snapshot))
        self.assertEqual(tables["durability_log"] + tables["guard_disk"], ["SELECT", "SELECT"])
        self.assertTrue(all(set(rights) <= {"SELECT", "INSERT", "UPDATE", "DELETE"} for rights in tables.values()))
        deletable = {table for table, rights in tables.items() if "DELETE" in rights}
        self.assertEqual(deletable, {"key_usage", "quota_usage", "ingest_heartbeat"}, "DELETE only where a retention exists")

    def test_journal_owner_reads_only_two_key_columns(self) -> None:
        policy = acl.load()
        self.assertEqual(policy["column_grants"]["journal_owner"], {
            "dedup_event_key": {"SELECT": ["accepted_at", "organization_id"]},
            "dedup_business_key": {"SELECT": ["accepted_at", "organization_id"]}})
        self.assertNotIn("journal_owner", policy["table_grants"])

    def test_size_helpers_are_sd_owner_routines_executed_only_by_the_sampler(self) -> None:
        functions = {entry["name"]: entry for entry in acl.load()["functions"]}
        bodies = acl.migration_function_bodies()
        for name in ("key_stats", "db_size"):
            entry = functions[name]
            self.assertEqual((entry["owner"], entry["security_definer"], entry["search_path"], entry["volatility"]),
                             ("journal_owner", True, "pg_catalog, journal, pg_temp", "v"), name)
            self.assertEqual(acl.acl_grantees(entry), ["journal_owner", SAMPLER], name)
            self.assertEqual(acl.RUNTIME_EXECUTE[name], ("journal_owner", [SAMPLER]))
            self.assertEqual(entry["extra_config"], [*(["TimeZone=UTC", "DateStyle=iso, mdy"] if name == "key_stats" else []), acl.ROW_SECURITY_OFF])
            self.assertEqual(hashlib.sha256(bodies[name].encode()).hexdigest(), entry["body_sha256"], name)
        self.assertEqual(functions["key_stats"]["result"],
                         "TABLE(kind smallint, hour_utc timestamp with time zone, organization_id uuid, keys bigint, total_bytes bigint)")
        self.assertEqual(functions["db_size"]["result"], "TABLE(database_bytes bigint, wal_bytes bigint)")

    def test_key_stats_body_reads_no_key_value_and_uses_no_dynamic_sql(self) -> None:
        body = acl.migration_function_bodies()["key_stats"]
        self.assertNotRegex(body, r"\bEXECUTE\b|format\(|quote_ident|::text\b")
        for column in ("event_id", "fp_tag", "name", "bk_tag", "original_event_id", "environment_id", "kid"):
            self.assertNotRegex(body, rf"\b[eb]\.{column}\b", column)
        self.assertIn("pg_catalog.pg_partition_tree", body)
        self.assertIn("pg_catalog.pg_total_relation_size(l.relid)", body)
        self.assertEqual(body.count("USING ERRCODE = '22023'"), 2)
        self.assertIn("to_hour - from_hour <= interval '2 hours'", body)
        db_size = acl.migration_function_bodies()["db_size"]
        self.assertIn("pg_catalog.pg_ls_waldir()", db_size)
        self.assertNotIn("pg_stat_file", db_size)

    def test_loader_rejects_widened_or_unknown_sampler_routine_grants(self) -> None:
        base = acl.load()
        index = {entry["name"]: i for i, entry in enumerate(base["functions"])}
        cases = {
            "extra grantee": ("key_stats", "{journal_owner=X/journal_owner,budget_sampler=X/journal_owner,ingest_writer=X/journal_owner}"),
            "foreign consumer": ("db_size", "{journal_owner=X/journal_owner,ingest_writer=X/journal_owner}"),
            "grant option": ("db_size", "{journal_owner=X/journal_owner,budget_sampler=X*/journal_owner}"),
            "sampler on another routine": ("quota_usage_hourly", "{journal_owner=X/journal_owner,budget_sampler=X/journal_owner}"),
        }
        for label, (name, raw) in cases.items():
            policy = copy.deepcopy(base)
            policy["functions"][index[name]]["acl"] = raw
            with self.subTest(label), self.assertRaises(ValueError):
                acl.product_functions(policy)


class SamplerRegistryTests(unittest.TestCase):
    """Contract for the Rust stage: literals of crates/ingestion/src/budget_sampler/ equal "sampler_queries"."""

    def test_registry_and_module_are_fixed_and_consistent(self) -> None:
        self.assertEqual(acl.SAMPLER_MODULE, source_checks.JOURNAL_SAMPLER_MODULE)
        self.assertEqual(source_checks.JOURNAL_MODULES[source_checks.JOURNAL_SAMPLER_MODULE], "sampler_queries")
        registry = acl.sampler_queries(acl.load())
        found = [list(item) for item in source_checks.journal_writer_queries() if item[0].startswith(acl.SAMPLER_MODULE)]
        self.assertEqual(registry, sorted(found))
        if not (ROOT / acl.SAMPLER_MODULE).exists():
            self.assertEqual(registry, [], "no registered sampler SQL before the module exists")

    def test_registry_shape_is_validated(self) -> None:
        good = [[acl.SAMPLER_MODULE + "sql.rs", "SELECT 1"]]
        acl.sampler_queries({"sampler_queries": good})
        for label, rows in {"outside module": [["crates/ingestion/src/journal_pg/sql.rs", "SELECT 1"]],
                            "not rust": [[acl.SAMPLER_MODULE + "sql.txt", "SELECT 1"]],
                            "empty sql": [[acl.SAMPLER_MODULE + "sql.rs", ""]],
                            "duplicate": good + good,
                            "unsorted": [[acl.SAMPLER_MODULE + "sql.rs", "SELECT 2"], *good],
                            "not a list": {"sql.rs": "SELECT 1"}}.items():
            with self.subTest(label), self.assertRaises(ValueError):
                acl.sampler_queries({"sampler_queries": rows})

    def test_unregistered_sampler_sql_and_cancel_paths_are_red(self) -> None:
        source_checks.journal_writer_controls()
        source_checks.no_cancel_controls()
        controls = inspect.getsource(source_checks.journal_writer_controls)
        self.assertIn('"unregistered sampler SQL"', controls)
        self.assertIn("sampler_queries SQL literals differ", controls)
        self.assertIn("crates/ingestion/src/budget_sampler/sql.rs", inspect.getsource(source_checks.no_cancel_controls))


FORBIDDEN_WORDS = {"payload", "event_id", "environment_id", "has_business_key", "fp_tag", "bk_tag", "original_event_id",
                   "dedup_event_key", "dedup_business_key", "processing_highwater"}
LANE_SQL = "CASE WHEN env_kind = 1 THEN 1::smallint ELSE 2::smallint END"


def sampler_sql() -> list[str]:
    return [sql for _, sql in acl.sampler_queries(acl.load())]


ORDINARY_SQL = {"sql.rs", "sql/upkeep.rs"}
QUOTA_SQL = {"quota.rs"}
SEED_SQL = {"seed_state.rs", "seed/sql.rs"}
REGISTERED_SQL = ORDINARY_SQL | QUOTA_SQL | SEED_SQL | {"quota_windows.rs", "seed/control.rs", "seed/capture.rs", "mirror.rs", "mirror_rows.rs", "anomaly.rs"}
CP_SEED_QUERY = "DECLARE metrilark_quota_seed NO SCROLL CURSOR FOR SELECT dataset_id,activation_id,epoch,txid,seq,sealed_until,organization_id,window_start,project_id,environment_id,env_kind,source_class,bill_class,units FROM public.quota_seed()"


def sampler_content_errors(statements: list[str], module: str = "sql.rs") -> list[str]:
    """Content rules of the sampler registry (2-01 S6 D1-D3, ADR-0001 §12)."""
    errors = []
    for sql in statements:
        words = set(re.findall(r"[A-Za-z_][A-Za-z0-9_]*", sql))
        forbidden = words & FORBIDDEN_WORDS
        if module == "seed/control.rs" and sql == CP_SEED_QUERY:
            forbidden -= {"environment_id"}
        if forbidden:
            errors.append(f"forbidden column or table: {sorted(forbidden)}")
        if re.search(r"SELECT\s+\*|\.\*", sql):
            errors.append("wildcard select")
        if re.search(r"\b(?:TRUNCATE|ALTER|CREATE|DROP|GRANT|REVOKE|COPY)\b|cancel", sql, re.I):
            errors.append("DDL, TRUNCATE or a cancel path")
        # 2-40 council (a): product sampler SQL must not take LOCK TABLE (no AE grant).
        if re.search(r"\bLOCK\s+TABLE\b", sql, re.I):
            errors.append("LOCK TABLE")
        if re.search(r"(?:INSERT INTO|UPDATE|DELETE FROM)\s+journal\.(?:durability_log|guard_disk|journal_cursor|journal_meta|org_processed_bytes|ledger_position|event)\b", sql):
            errors.append("write to a read-only input")
        if "DELETE FROM journal.budget_snapshot" in sql or "DELETE FROM journal.sampler_cursor" in sql:
            errors.append("DELETE outside a retention the sampler owns")
        if "DELETE FROM journal.quota_usage" in sql:
            bounded = module == "quota.rs" and "LIMIT 1000" in sql and "old.organization_id = w.organization_id" in sql and "old.hour_utc < w.before_at" in sql
            # 2-35: organizations the CP listed without a window, by 62 days
            # alone, under the same seed pause and active meta, same portions,
            # walked along the primary-key prefix instead of a full-table scan.
            windowless = (module == "quota.rs" and "LIMIT 1000" in sql and "k.organization_id IS NULL" in sql
                          and sql.startswith("WITH RECURSIVE orgs(organization_id) AS ((SELECT u.organization_id FROM journal.quota_usage u ORDER BY u.organization_id LIMIT 1) UNION ALL ")
                          and "JOIN journal.quota_usage old ON old.organization_id = o.organization_id" in sql
                          and "old.hour_utc < g.written_at - interval '62 days'" in sql
                          and "(g.seed_phase IS NULL OR g.seed_phase = 'verified')" in sql and "m.phase = 'active'" in sql)
            replacing = module == "seed/sql.rs" and sql == "DELETE FROM journal.quota_usage"
            if not (bounded or windowless or replacing):
                errors.append("DELETE outside bounded retention or seed replacement")
        if "CASE WHEN env_kind" in sql and LANE_SQL not in sql:
            errors.append("lane derived by another expression")
        snapshot_write = re.search(r"(?:INSERT INTO|UPDATE)\s+journal\.budget_snapshot", sql)
        if snapshot_write and re.search(r"seed|window_|'quota'", sql):
            seed = module in SEED_SQL and not re.search(r"window_|'quota'", sql)
            # 2-38: a published cell carries both its count and its window.
            quota = (module == "quota.rs" and "seed" not in sql and "'quota'" in sql
                     and "window_count" in sql and "window_start" in sql)
            if not (seed or quota):
                errors.append("snapshot write touches seed fields or quota rows")
        if module not in REGISTERED_SQL:
            errors.append("unregistered sampler SQL module")
        if sql.startswith("UPDATE journal.sampler_cursor"):
            condition = sql.split(" WHERE ", 1)[1]
            if re.search(r" = \$", condition):
                errors.append("cursor CAS is not NULL-safe")
    return errors


class SamplerSqlContentTests(unittest.TestCase):
    """The registered sampler SQL itself (stage B, crates/ingestion/src/budget_sampler/)."""

    def test_product_sampler_sql_has_no_lock_table(self) -> None:
        """2-40 council (a): no LOCK TABLE in budget_sampler sources, registry or .sqlx."""
        hits = [
            str(path.relative_to(ROOT))
            for path in (ROOT / "crates/ingestion/src/budget_sampler").rglob("*")
            if path.suffix in {".rs", ".sql"} and re.search(r"\bLOCK\s+TABLE\b", path.read_text(), re.I)
        ]
        self.assertEqual(hits, [])
        registry = acl.sampler_queries(acl.load())
        locked = [sql for _, sql in registry if re.search(r"\bLOCK\s+TABLE\b", sql, re.I)]
        self.assertEqual(locked, [])
        registered = {sql for _, sql in registry}
        sqlx = ROOT / ".sqlx"
        if sqlx.is_dir():
            for path in sqlx.glob("query-*.json"):
                query = json.loads(path.read_text()).get("query", "")
                if query in registered:
                    self.assertIsNone(re.search(r"\bLOCK\s+TABLE\b", query, re.I), path.name)

    def test_registry_holds_every_sampler_statement_and_passes_content_rules(self) -> None:
        statements = sampler_sql()
        registry = acl.sampler_queries(acl.load())
        ordinary = [sql for path, sql in registry if path.removeprefix(acl.SAMPLER_MODULE) in ORDINARY_SQL]
        self.assertEqual(len(statements), 76)
        self.assertEqual(len(ordinary), 36)
        for path, sql in registry:
            self.assertEqual(sampler_content_errors([sql], path.removeprefix(acl.SAMPLER_MODULE)), [], path)
        for needle in ("SELECT journal.sampler_leader_try()", "BEGIN ISOLATION LEVEL REPEATABLE READ, READ ONLY",
                       "pg_catalog.pg_snapshot_xmin(pg_catalog.pg_current_snapshot())", "journal.key_stats($1::timestamptz, $2::timestamptz)",
                       "journal.db_size()",                        "pg_catalog.set_config('statement_timeout', '10min', false)",
                       "pg_catalog.set_config('transaction_timeout', '10min', false)",
                       "pg_catalog.set_config('TimeZone', 'UTC', false)",
                       "s.source FROM pg_catalog.pg_settings",
                       "split_part(l.bound, '''', 2)::timestamptz = $1::timestamptz",
                       "INSERT INTO journal.ingest_heartbeat"):
            self.assertTrue(any(needle in sql for sql in statements), needle)
        self.assertEqual(sum(LANE_SQL in sql for sql in statements), 4, "two cycle shapes, two recount shapes")

    def test_bottom_and_real_cursor_shapes_are_separate_statements(self) -> None:
        statements = sampler_sql()
        bounds = [sql for sql in statements if sql.startswith("WITH ordered")]
        applies = [sql for sql in statements if sql.startswith("WITH batch")]
        self.assertEqual((len(bounds), len(applies)), (2, 2))
        self.assertEqual(sum("(o.txid, o.seq) >" in sql for sql in bounds), 1, "bottom bounds without a lower tuple predicate")
        self.assertEqual(sum("(e.txid, e.seq) >" in sql for sql in applies), 1, "bottom apply without a lower tuple predicate")
        self.assertTrue(all("txid < $1::xid8" in sql for sql in bounds + applies), "horizon read: txid < h")
        self.assertFalse([sql for sql in statements if "accepted_at >= " in sql and "event" in sql and "o.txid" in sql],
                         "no time pruning in the cycle read (R3)")

    def test_content_rules_reject_each_red_control(self) -> None:
        good = [sql for path, sql in acl.sampler_queries(acl.load()) if path.removeprefix(acl.SAMPLER_MODULE) in ORDINARY_SQL]
        mutations = {
            "payload read": "SELECT e.payload FROM journal.event e",
            "wildcard": "SELECT * FROM journal.org_processed_bytes",
            "cancel path": "SELECT pg_catalog.pg_cancel_backend($1)",
            "guard write": "INSERT INTO journal.guard_disk (free_bytes, at) VALUES (0, now())",
            "durability write": "DELETE FROM journal.durability_log",
            "snapshot delete": "DELETE FROM journal.budget_snapshot WHERE scope = 'organization'",
            "quota retention": "DELETE FROM journal.quota_usage WHERE hour_utc < now()",
            "foreign lane": "SELECT CASE WHEN env_kind = 1 THEN 1 ELSE 2 END FROM journal.event",
            "lane by bill class": "SELECT CASE WHEN env_kind = 1 AND bill_class <> 3 THEN 1::smallint ELSE 2::smallint END FROM journal.event",
            "seed overwrite": "INSERT INTO journal.budget_snapshot (scope, seed_op_id) VALUES ('global', NULL)",
            "non NULL-safe CAS": "UPDATE journal.sampler_cursor AS c SET seq = 1 WHERE c.txid = $1::xid8",
            "key table": "SELECT count(*) FROM journal.dedup_event_key",
            "environment identity read": "SELECT e.environment_id FROM journal.event e",
            "journal event write": "DELETE FROM journal.event",
            "DDL": "CREATE TABLE journal.extra (id bigint)",
            "LOCK TABLE": "LOCK TABLE journal.budget_snapshot IN ACCESS EXCLUSIVE MODE",
        }
        for label, sql in mutations.items():
            with self.subTest(label):
                self.assertNotEqual(sampler_content_errors(good + [sql]), [], label)
        for module in REGISTERED_SQL:
            for label in ("payload read", "wildcard", "cancel path", "guard write", "durability write", "snapshot delete", "quota retention", "key table", "environment identity read", "journal event write", "DDL", "LOCK TABLE"):
                with self.subTest(module=module, label=label):
                    self.assertNotEqual(sampler_content_errors([mutations[label]], module), [])
        self.assertNotEqual(sampler_content_errors([mutations["seed overwrite"]], "quota.rs"), [])
        windowless = next(sql for path, sql in acl.sampler_queries(acl.load())
                          if path.endswith("quota.rs") and "k.organization_id IS NULL" in sql and "DELETE" in sql)
        self.assertEqual(sampler_content_errors([windowless], "quota.rs"), [])
        for label, mutated in {
            "below 62 days": windowless.replace("interval '62 days'", "interval '61 days'"),
            "on the boundary": windowless.replace("old.hour_utc < g.written_at", "old.hour_utc <= g.written_at"),
            "full-table anti-join": "DELETE FROM journal.quota_usage q WHERE q.ctid IN (SELECT old.ctid FROM journal.quota_usage old LEFT JOIN unnest($1::uuid[]) AS k(organization_id) ON k.organization_id = old.organization_id CROSS JOIN journal.budget_snapshot g CROSS JOIN journal.journal_meta m WHERE k.organization_id IS NULL AND g.scope = 'global' AND old.hour_utc < g.written_at - interval '62 days' AND (g.seed_phase IS NULL OR g.seed_phase = 'verified') AND m.phase = 'active' ORDER BY old.hour_utc LIMIT 1000)",
            "unbounded": windowless.replace(" LIMIT 1000", ""),
            "ignores the seed pause": windowless.replace(" AND (g.seed_phase IS NULL OR g.seed_phase = 'verified')", ""),
            "ignores the meta phase": windowless.replace(" AND m.phase = 'active'", ""),
        }.items():
            with self.subTest(label):
                self.assertNotEqual(mutated, windowless, label)
                self.assertNotEqual(sampler_content_errors([mutated], "quota.rs"), [], label)


class SamplerChecksTests(unittest.TestCase):
    def test_schema_registers_s6_checks_controls_and_selftest(self) -> None:
        main = inspect.getsource(schema.main)
        self.assertIn("quick()", main)
        self.assertIn("quick_cluster(cluster, full=True)", inspect.getsource(schema.live))
        self.assertIn('sibling("journal_s6").run(pg, acl)', inspect.getsource(schema.quick_cluster))
        self.assertIn("tests/journal_s6_test.py", inspect.getsource(schema.selftests))
        controls = inspect.getsource(schema.negative_controls)
        names = re.findall(r'^        \("((?:sampler|owner_key)_[a-z_]+)", ', controls, re.M)
        self.assertEqual(len(names), 14)
        for name in ("sampler_revoke_execute", "sampler_revoke_cursor_select", "sampler_revoke_quota_delete", "sampler_nologin"):
            self.assertIn(f'"{name}"', controls.split("missing_failures", 1)[1].split("}", 1)[0])
        self.assertGreaterEqual(schema.red_controls(), 150)

    def test_runtime_checks_cover_the_required_cases(self) -> None:
        self.assertEqual(len([leaf for leaf in s6.LEAVES if leaf[3] is None]), 1, "one DEFAULT leaf: hour_utc NULL, size counted")
        self.assertEqual({kind for _, _, kind, _ in s6.LEAVES}, {1, 2})
        self.assertGreaterEqual(len(s6.INVALID_INTERVALS), 8)
        self.assertEqual(s6.FOREIGN_ROLES, ("ingest_writer", "journal_guard"))
        source = inspect.getsource(s6.key_stats)
        for needle in ("pg_total_relation_size", "SECRET not in dump", "22023", "permission denied for function"):
            self.assertIn(needle, source)
        self.assertIn("permission denied for function pg_ls_waldir", inspect.getsource(s6.db_size))
        self.assertIn("acl.check(pg)", inspect.getsource(s6.down_up))

    def test_statement_matrix_covers_every_right(self) -> None:
        columns = ["a", "b"]
        self.assertEqual([s6.statements("t", columns, right).split()[0] for right in ("SELECT", "INSERT", "UPDATE", "DELETE", "TRUNCATE")],
                         ["SELECT", "INSERT", "UPDATE", "DELETE", "TRUNCATE"])
        self.assertIn("WHERE false", s6.statements("t", columns, "UPDATE"))


class MigrationTests(unittest.TestCase):
    def test_s6_migration_grants_exactly_the_sampler_allowlist(self) -> None:
        sql = UP.read_text()
        statements = [" ".join(line.split()) for line in re.findall(r"^(?:GRANT|REVOKE|ALTER ROLE)[^;]*;", sql, re.M | re.S)]
        self.assertEqual(statements, [
            "GRANT SELECT (accepted_at, organization_id) ON journal.dedup_event_key, journal.dedup_business_key TO journal_owner;",
            "REVOKE ALL ON FUNCTION journal.key_stats(timestamptz, timestamptz), journal.db_size() FROM PUBLIC;",
            "GRANT EXECUTE ON FUNCTION journal.key_stats(timestamptz, timestamptz), journal.db_size() TO budget_sampler;",
            "ALTER ROLE budget_sampler LOGIN;",
            "GRANT USAGE ON SCHEMA journal TO budget_sampler;",
            "GRANT SELECT (" + ", ".join(EVENT_COLUMNS) + ") ON journal.event TO budget_sampler;",
            "GRANT SELECT (dataset_id, activation_id, epoch, txid, seq) ON journal.journal_cursor TO budget_sampler;",
            "GRANT SELECT, INSERT, UPDATE ON journal.budget_snapshot, journal.sampler_cursor, journal.org_accepted_bytes TO budget_sampler;",
            "GRANT SELECT, INSERT, UPDATE, DELETE ON journal.key_usage, journal.quota_usage, journal.ingest_heartbeat TO budget_sampler;",
            "GRANT SELECT ON journal.durability_log, journal.guard_disk, journal.journal_meta, journal.ledger_position, journal.org_processed_bytes TO budget_sampler;",
        ])
        self.assertIn("GRANT CONNECT ON DATABASE %I TO budget_sampler", sql)
        code = re.sub(r"--[^\n]*", "", sql)
        self.assertNotRegex(code, r"PASSWORD|TRUNCATE|TRIGGER|REFERENCES|pg_stat_file|pg_read_server_files|ALTER DATABASE")
        for merged in ("202611160001", "202611160002", "202611160003", "202611170001", "202611170002", "202611170003"):
            self.assertNotIn(merged + "_", sql)

    def test_down_reverts_exactly_the_up_statements(self) -> None:
        up = [" ".join(line.split()) for line in re.findall(r"^(?:GRANT|ALTER ROLE)[^;]*;", UP.read_text(), re.M | re.S)]
        down = " ".join(DOWN.read_text().split())
        for statement in up:
            if " ON FUNCTION " in statement:
                continue  # DROP FUNCTION below removes the routine with its ACL.
            if statement.startswith("ALTER ROLE"):
                self.assertIn("ALTER ROLE budget_sampler NOLOGIN;", down)
                continue
            undo = statement.replace("GRANT", "REVOKE", 1).replace(" TO ", " FROM ")
            self.assertIn(undo, down, statement)
        for undo in ("REVOKE CONNECT ON DATABASE %I FROM budget_sampler", "DROP FUNCTION journal.db_size();",
                     "DROP FUNCTION journal.key_stats(timestamptz, timestamptz);"):
            self.assertIn(undo, down)
        self.assertNotRegex(down, r"journal_guard|ingest_writer|pg_monitor|allow_degraded")

    def test_migration_number_is_in_the_s6_range(self) -> None:
        numbers = sorted(path.name.split("_")[0] for path in MIGRATIONS.glob("*.up.sql"))
        self.assertEqual([n for n in numbers if n.startswith("2026111720")], ["202611172001"])
        registry = json.loads((ROOT / "scripts/ci/journal_policy.json").read_text())["sampler_queries"]
        self.assertEqual({path.removeprefix(acl.SAMPLER_MODULE) for path, _ in registry}, REGISTERED_SQL)


class E6RunnerTests(unittest.TestCase):
    def test_registered_e6_names_equal_the_ignored_rust_tests(self) -> None:
        names = set()
        for path in (ROOT / "crates/ingestion/tests/journal_e6").glob("*.rs"):
            text = path.read_text()
            names |= {f"{path.stem}::{name}" for name in re.findall(r'#\[ignore = "[^"]+"\]\s*async fn (\w+)', text)}
            self.assertEqual(len(re.findall(r"#\[tokio::test", text)), len(re.findall(r"#\[ignore = ", text)), path.name)
            self.assertLess(len(text.splitlines()), 400, path.name)
        self.assertEqual(names, set(e6.EXPECTED_TESTS))
        self.assertEqual(len(names), 52)

    def test_e6_runs_after_e4_on_the_same_fixture_with_test_hooks(self) -> None:
        self.assertEqual(e6.CARGO[-4:], ["--features", "test-hooks", "--test", "journal_e6"])
        manifest = (ROOT / "crates/ingestion/Cargo.toml").read_text()
        self.assertRegex(manifest, r'name = "journal_e6"\npath = "tests/journal_e6/main.rs"\nrequired-features = \["test-hooks"\]')
        main = inspect.getsource(schema.main)
        self.assertIn("if args.live:", main)
        self.assertIn("live()", main)
        live = inspect.getsource(schema.live)
        self.assertIn("with e3.TwoNode() as nodes:", live)
        self.assertLess(live.index("e4.run_tests(nodes)"), live.index("e6.run_tests(nodes)"))
        self.assertIn('"journal_e6.py"', inspect.getsource(schema.selftests))
        env = e6.environment(type("Nodes", (), {"port": 5, "standby": "s"})())
        self.assertEqual(env["METRILARK_E4_GUARD_BIN"], str(e6.e4.HOOKS_BIN))
        self.assertTrue(env["METRILARK_E3_ADMIN_URL"].startswith("postgres://postgres@127.0.0.1:5/"))


class DomainDatabase:
    def __init__(self, column: str = "t\tfalse", constraint: str = "t\tcount>=0ORseeded") -> None:
        self.column = column
        self.constraint = constraint

    def run(self, sql: str) -> str:
        return self.constraint if "pg_constraint" in sql else self.column


class SignedSeedTests(unittest.TestCase):
    def test_exact_seed_domain_accepts_only_nonnull_false_default_and_validated_check(self) -> None:
        acl.check_seed_domain(DomainDatabase())
        for column, constraint in [("t\ttrue", "t\tcount>=0ORseeded"), ("f\tfalse", "t\tcount>=0ORseeded"), ("t\tfalse", "t\ttrue"), ("t\tfalse", "f\tcount>=0ORseeded")]:
            with self.subTest(column=column, constraint=constraint), self.assertRaises(AssertionError):
                acl.check_seed_domain(DomainDatabase(column, constraint))

    def test_migration_uses_owner_bounded_lock_and_blocks_lossy_down(self) -> None:
        base = ROOT / "migrations/journal/202611300001_journal_quota_seed_signed"
        up = Path(str(base) + ".up.sql").read_text()
        down = Path(str(base) + ".down.sql").read_text()
        for text in (up, down):
            self.assertIn("2-03", text)
            self.assertIn("SET LOCAL ROLE journal_owner", text)
            self.assertIn("SET LOCAL lock_timeout = '1s'", text)
        self.assertIn("seeded boolean NOT NULL DEFAULT false", up)
        self.assertIn("CHECK (count >= 0 OR seeded)", up)
        self.assertLess(down.index("LOCK TABLE"), down.index("WHERE count < 0"))
        self.assertLess(down.index("RAISE EXCEPTION"), down.index("DROP COLUMN seeded"))
        self.assertNotIn("UPDATE journal.quota_usage", down)

if __name__ == "__main__":
    suite = unittest.TestSuite(unittest.defaultTestLoader.loadTestsFromTestCase(case)
                               for case in (SamplerPolicyTests, SamplerRegistryTests, SamplerSqlContentTests, SamplerChecksTests, E6RunnerTests, MigrationTests, SignedSeedTests))
    assert suite.countTestCases() == 23, "S6 selftest discovery silently changed"
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    raise SystemExit(0 if result.wasSuccessful() else 1)
