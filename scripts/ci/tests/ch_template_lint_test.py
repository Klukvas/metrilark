"""Offline regressions for the tenant-scope rule of ch_template_lint.py (SEC-13)."""
from __future__ import annotations

import importlib.util
import unittest
from pathlib import Path

LINT_PATH = Path(__file__).resolve().parents[1] / "ch_template_lint.py"
spec = importlib.util.spec_from_file_location("ch_template_lint", LINT_PATH)
lint = importlib.util.module_from_spec(spec)
spec.loader.exec_module(lint)

SCOPED = "SELECT 1 FROM events_raw WHERE project_id = {project:UUID}"


def messages(text: str, kind: str = "template") -> list[str]:
    return [message for _, message in lint.lint_text(kind, text)]


class TenantScopeRed(unittest.TestCase):
    def test_every_control_is_red_and_every_clean_control_green(self) -> None:
        self.assertEqual([s for k, s in lint.CONTROLS if not lint.lint_text(k, s)], [])
        self.assertEqual([s for k, s in lint.CLEAN_CONTROLS if lint.lint_text(k, s)], [])

    def test_template_without_predicate(self) -> None:
        self.assertTrue(messages("SELECT count() FROM events_raw WHERE x = {x:UInt8}"))

    def test_predicate_only_in_outer_query(self) -> None:
        sql = "SELECT * FROM (SELECT x FROM events_raw) WHERE project_id = {project:UUID}"
        self.assertEqual(len(messages(sql)), 1)

    def test_predicate_only_in_subquery(self) -> None:
        sql = "SELECT x FROM agg_day WHERE x IN (SELECT x FROM agg_day WHERE project_id = {project:UUID})"
        self.assertEqual(len(messages(sql)), 1)

    def test_cte_read_without_predicate(self) -> None:
        sql = f"WITH ids AS (SELECT project_id FROM agg_day) {SCOPED}"
        self.assertEqual(len(messages(sql)), 1)

    def test_union_branch_without_predicate(self) -> None:
        sql = f"{SCOPED} UNION ALL SELECT 1 FROM quarantine WHERE x = {{x:UInt8}}"
        self.assertEqual(len(messages(sql)), 1)

    def test_predicate_that_does_not_filter(self) -> None:
        self.assertTrue(messages("SELECT project_id = {project:UUID} FROM events_raw"))
        self.assertTrue(messages("SELECT 1 FROM events_raw WHERE NOT project_id = {project:UUID}"))
        self.assertTrue(messages(f"{SCOPED} OR x = {{x:UInt8}}"))
        self.assertTrue(messages("SELECT 1 FROM events_raw WHERE project = {project:UUID}"))

    def test_join_of_a_table_and_comma_join(self) -> None:
        self.assertTrue(messages(f"{SCOPED} AND 1 = 1".replace("FROM events_raw", "FROM events_raw AS a JOIN agg_day AS b ON a.x = b.x")))
        self.assertTrue(messages(SCOPED.replace("events_raw", "events_raw AS a, agg_day AS b")))

    def test_unbalanced_parentheses_are_refused(self) -> None:
        self.assertTrue(messages("SELECT 1 FROM events_raw WHERE (project_id = {project:UUID}"))

    def test_rust_inline_query_is_checked(self) -> None:
        text = 'use clickhouse::Client;\nclient.query("SELECT 1 FROM events_raw WHERE x = {x:UInt8}")'
        self.assertEqual(len(messages(text, "rust")), 1)
        escaped = 'use clickhouse::Client;\nclient.query("SELECT 1\\nFROM events_raw\\nWHERE x = {x:UInt8}")'
        self.assertEqual(len(messages(escaped, "rust")), 1)


class TenantScopeGreen(unittest.TestCase):
    def test_equality_in_and_tuple_predicates(self) -> None:
        self.assertEqual(messages(SCOPED), [])
        self.assertEqual(messages("SELECT 1 FROM t PREWHERE project_id IN {p:Array(UUID)}"), [])
        self.assertEqual(messages("SELECT 1 FROM t WHERE (project_id, environment_id, generation) IN {s:Array(Tuple(UUID, UUID, UInt64))}"), [])

    def test_every_union_branch_and_subquery_scoped(self) -> None:
        sql = f"SELECT * FROM ({SCOPED} UNION ALL {SCOPED.replace('events_raw', 'quarantine')}) WHERE x IN ({SCOPED})"
        self.assertEqual(messages(sql), [])

    def test_or_inside_parentheses_is_fine(self) -> None:
        self.assertEqual(messages(f"{SCOPED} AND (a = {{a:UInt8}} OR b = {{b:UInt8}})"), [])

    def test_system_tables_table_functions_and_array_join(self) -> None:
        self.assertEqual(messages("SELECT 1 FROM system.parts WHERE table = {t:String}"), [])
        self.assertEqual(messages("SELECT 1 FROM numbers(3) ARRAY JOIN [1, 2] AS n"), [])

    def test_no_table_is_read(self) -> None:
        self.assertEqual(messages("SELECT 1"), [])
        self.assertEqual(messages("ALTER TABLE events_raw DELETE WHERE project_id = {project:UUID}"), [])

    def test_comments_and_literals_do_not_count(self) -> None:
        self.assertTrue(messages("-- project_id = {project:UUID}\nSELECT 1 FROM events_raw"))


class AllowComment(unittest.TestCase):
    def test_reason_is_mandatory(self) -> None:
        self.assertEqual(len(messages("-- ch-lint: allow-no-project\nSELECT 1 FROM events_raw")), 1)
        self.assertEqual(len(messages("-- ch-lint: allow-no-project: short\nSELECT 1 FROM events_raw")), 1)

    def test_allowed_query_is_listed_with_its_reason(self) -> None:
        text = "-- ch-lint: allow-no-project: operator query over every tenant\nSELECT 1 FROM events_raw"
        problems, allowed = lint.lint_file("template", text)
        self.assertEqual(problems, [])
        self.assertEqual(allowed, [(1, "[no-project] operator query over every tenant")])

    def test_allow_on_a_query_that_needs_none_is_refused(self) -> None:
        self.assertEqual(len(messages(f"-- ch-lint: allow-no-project: scoped anyway, drop it\n{SCOPED}")), 1)
        self.assertEqual(len(messages("-- ch-lint: allow-no-project: reads no table at all\nSELECT 1")), 1)

    def test_rust_comment_counts_up_to_three_lines_above_the_call(self) -> None:
        reason = "// ch-lint: allow-no-project: test reads every tenant row"
        near = f'use clickhouse::Client;\n{reason}\nclient\n    .query("SELECT 1 FROM events_raw")'
        far = f'use clickhouse::Client;\n{reason}\n\n\n\nclient.query("SELECT 1 FROM events_raw")'
        self.assertEqual(lint.lint_file("rust", near)[0], [])
        problems = [message for _, message in lint.lint_file("rust", far)[0]]
        self.assertEqual(len(problems), 2)  # the read itself, and the marker that is too far to cover it

    def test_one_marker_covers_one_call(self) -> None:
        reason = "// ch-lint: allow-no-project: operator reads every tenant"
        one = f'use clickhouse::Client;\n{reason}\nclient.query("SELECT 1 FROM events_raw");\nclient.query("SELECT 2 FROM agg_day");'
        problems, allowed = lint.lint_file("rust", one)
        self.assertEqual(len(problems), 1)
        self.assertEqual(len(allowed), 1)
        two = one.replace('\nclient.query("SELECT 2', f'\n{reason} again\nclient.query("SELECT 2')
        self.assertEqual(lint.lint_file("rust", two)[0], [])
        self.assertEqual(len(lint.lint_file("rust", two)[1]), 2)

    def test_marker_inside_a_string_or_the_query_is_ignored(self) -> None:
        in_string = 'use clickhouse::Client;\nlet note = "// ch-lint: allow-no-project: text in a string";\nclient.query("SELECT 1 FROM events_raw");'
        self.assertEqual(len(lint.lint_file("rust", in_string)[0]), 1)
        in_query = 'use clickhouse::Client;\nclient.query("SELECT 1 FROM events_raw -- ch-lint: allow-no-project: inside the query");'
        self.assertEqual(len(lint.lint_file("rust", in_query)[0]), 1)

    def test_marker_without_a_query_is_stale(self) -> None:
        text = "use clickhouse::Client;\n// ch-lint: allow-no-project: nothing follows this comment\nlet x = 1;"
        self.assertEqual(len(lint.lint_file("rust", text)[0]), 1)


class ReadShapes(unittest.TestCase):
    def test_parameter_and_quoted_table_names_are_reads(self) -> None:
        self.assertEqual(len(messages("SELECT 1 FROM {table:Identifier} WHERE x = {x:UInt8}")), 1)
        self.assertEqual(len(messages("SELECT 1 FROM `events_raw` WHERE x = {x:UInt8}")), 1)
        self.assertEqual(len(messages('SELECT 1 FROM "events_raw" WHERE x = {x:UInt8}')), 1)
        self.assertEqual(messages("SELECT 1 FROM {table:Identifier} WHERE project_id = {project:UUID}"), [])

    def test_except_and_intersect_start_a_new_branch(self) -> None:
        for operator in ("EXCEPT", "INTERSECT", "UNION DISTINCT"):
            sql = f"SELECT x FROM a WHERE project_id = {{project:UUID}} {operator} SELECT x FROM b"
            self.assertEqual(len(messages(sql)), 1, operator)

    def test_alias_named_like_the_column_is_refused(self) -> None:
        self.assertEqual(len(messages("SELECT {p:UUID} AS project_id FROM events_raw WHERE project_id = {p:UUID}")), 1)
        self.assertEqual(messages("SELECT project_id AS owner FROM events_raw WHERE project_id = {p:UUID}"), [])

    def test_reading_table_functions(self) -> None:
        self.assertEqual(len(messages("SELECT 1 FROM merge(currentDatabase(), {re:String})")), 1)
        self.assertEqual(messages("SELECT 1 FROM merge(currentDatabase(), {re:String}) WHERE project_id = {p:UUID}"), [])
        self.assertEqual(messages("SELECT 1 FROM numbers(3)"), [])


class OrganizationScope(unittest.TestCase):
    MARKER = "-- ch-lint: allow-org-scope: billing by organization\n"

    def test_organization_predicate_is_required_in_every_branch(self) -> None:
        both = "SELECT 1 FROM a WHERE organization_id = {o:UUID} UNION ALL SELECT 1 FROM b WHERE organization_id = {o:UUID}"
        problems, allowed = lint.lint_file("template", self.MARKER + both)
        self.assertEqual(problems, [])
        self.assertEqual(allowed, [(1, "[org-scope] billing by organization")])
        one = "SELECT 1 FROM a WHERE organization_id = {o:UUID} UNION ALL SELECT 1 FROM b WHERE x = {x:UInt8}"
        self.assertEqual(len(messages(self.MARKER + one)), 1)
        self.assertEqual(len(messages(self.MARKER + "SELECT 1 FROM a WHERE x = {x:UInt8}")), 1)

    def test_marker_on_a_project_scoped_query_or_without_reason(self) -> None:
        self.assertEqual(len(messages(self.MARKER + SCOPED)), 1)
        self.assertEqual(len(messages("-- ch-lint: allow-org-scope\nSELECT 1 FROM a WHERE organization_id = {o:UUID}")), 1)


class TestPathsAreSkipped(unittest.TestCase):
    def test_tests_directories_only(self) -> None:
        self.assertTrue(lint.is_test_path(Path("crates/processing/tests/cycle_live/main.rs")))
        self.assertTrue(lint.is_test_path(Path("tests/e2e-golden/sql/raw_rows.ch.sql")))
        self.assertFalse(lint.is_test_path(Path("crates/query/src/sql/raw_day.ch.sql")))
        self.assertFalse(lint.is_test_path(Path("crates/ingestion/src/budget_sampler/sql/tests.rs")))

    def test_scope_rule_is_off_for_a_skipped_file(self) -> None:
        unscoped = "SELECT 1 FROM events_raw"
        self.assertEqual(lint.lint_file("template", unscoped, scoped=False)[0], [])
        self.assertEqual(len(lint.lint_file("template", unscoped)[0]), 1)


if __name__ == "__main__":
    unittest.main()
