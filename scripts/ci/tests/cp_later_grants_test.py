"""Offline tests of the later-grants guard (scripts/ci/cp_later_grants.py)."""
from __future__ import annotations

import importlib.util
import tempfile
import unittest
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parents[1]


def load(name: str):
    spec = importlib.util.spec_from_file_location(name, SCRIPTS / f"{name}.py")
    assert spec and spec.loader
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


guard = load("cp_later_grants")
export_schema = load("cp_export_schema")
restore_schema = load("cp_restore_schema")

BASE = "202612160002_deletion_runner_grants"
ROLE = ("cp_deletion_runner",)
COLUMN_GRANT = 'GRANT SELECT ("last_failed_at"), UPDATE ("last_failed_at") ON TABLE public."deletion_job" TO "cp_deletion_runner";'


class LaterGrantsTests(unittest.TestCase):
    def setUp(self) -> None:
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.migrations = Path(self.directory.name)
        self.write(BASE, "REVOKE ALL ON TABLE public.deletion_job FROM cp_deletion_runner;")

    def write(self, stem: str, sql: str) -> None:
        (self.migrations / f"{stem}.up.sql").write_text(sql)

    def run_check(self, listed=(), allow=None, roles=ROLE, routines=False) -> list[str]:
        return guard.check(
            migrations=self.migrations, rolled_back=BASE, roles=roles, listed=tuple(listed),
            list_name="THE_LIST", harness="harness.py fn", include_routines=routines, allow=allow,
        )

    def test_unlisted_column_grant_fails_naming_migration_and_list(self) -> None:
        self.write("202612200003_new_column", COLUMN_GRANT)
        (error,) = self.run_check()
        self.assertIn("202612200003_new_column.up.sql", error)
        self.assertIn("THE_LIST", error)
        self.assertIn("cp_deletion_runner", error)

    def test_listed_migration_passes(self) -> None:
        self.write("202612200003_new_column", COLUMN_GRANT)
        self.assertEqual(self.run_check(listed=["202612200003_new_column"]), [])

    def test_older_migration_is_not_scanned(self) -> None:
        self.write("202612150001_older", COLUMN_GRANT)
        self.assertEqual(self.run_check(), [])

    def test_role_mentioned_without_a_grant_passes(self) -> None:
        self.write(
            "202612200004_mention",
            "-- GRANT SELECT ON t TO cp_deletion_runner;\n"
            "/* GRANT SELECT ON t TO cp_deletion_runner; */\n"
            "CREATE FUNCTION f() RETURNS void LANGUAGE plpgsql AS $$\n"
            "BEGIN IF session_user <> ALL (ARRAY['cp_deletion_runner']::name[]) THEN RAISE EXCEPTION 'no'; END IF; END $$;\n",
        )
        self.assertEqual(self.run_check(), [])

    def test_grant_to_another_role_passes(self) -> None:
        self.write("202612200004_other", 'GRANT SELECT ("a") ON TABLE public."deletion_job" TO "cp_readonly";')
        self.assertEqual(self.run_check(), [])

    def test_routine_grant_counts_only_when_asked(self) -> None:
        self.write("202612200004_fn", "GRANT EXECUTE ON FUNCTION public.f(uuid) TO cp_deletion_runner;")
        self.assertEqual(self.run_check(), [])
        (error,) = self.run_check(routines=True)
        self.assertIn("202612200004_fn.up.sql", error)

    def test_multiline_quoted_multi_role_grant_is_caught(self) -> None:
        self.write(
            "202612200004_multi",
            'GRANT\n  SELECT ("a",\n  "b"),\n  UPDATE ("a")\nON\n  public."some_table"\nTO "cp_readonly",\n   "cp_deletion_runner"\n  WITH GRANT OPTION;',
        )
        (error,) = self.run_check()
        self.assertIn("202612200004_multi.up.sql", error)

    def test_all_tables_in_schema_is_caught(self) -> None:
        self.write("202612200004_all", "GRANT SELECT ON ALL TABLES IN SCHEMA public TO cp_deletion_runner;")
        self.assertEqual(len(self.run_check()), 1)

    def test_two_roles_either_one_is_caught(self) -> None:
        self.write("202612200004_either", 'GRANT SELECT ("a") ON TABLE public."x" TO cp_restore;')
        self.assertEqual(self.run_check(roles=("cp_failover", "cp_restore"))[0].count("cp_restore"), 2)

    def test_grant_inside_do_block_is_caught(self) -> None:
        self.write(
            "202612200004_do",
            "DO $$\nBEGIN\n  GRANT SELECT (a) ON TABLE public.x TO cp_deletion_runner;\nEND\n$$;",
        )
        (error,) = self.run_check()
        self.assertIn("202612200004_do.up.sql", error)

    def test_dynamic_grant_in_a_string_is_not_passed_silently(self) -> None:
        self.write(
            "202612200004_dynamic",
            "DO $$ BEGIN EXECUTE 'GRANT SELECT ON public.x TO cp_deletion_runner'; END $$;",
        )
        (error,) = self.run_check()
        self.assertIn("cannot parse", error)

    def test_unparseable_grant_naming_the_role_is_reported(self) -> None:
        self.write("202612200004_membership", "GRANT cp_deletion_runner TO somebody;")
        (error,) = self.run_check()
        self.assertIn("cannot parse", error)

    def test_semicolon_inside_string_does_not_hide_the_grant(self) -> None:
        self.write("202612200004_semi", "COMMENT ON TABLE t IS 'a;b';\nGRANT SELECT ON t TO cp_deletion_runner;")
        self.assertEqual(len(self.run_check()), 1)

    def test_unquoted_role_folds_to_lower_case(self) -> None:
        for spelling in ("CP_DELETION_RUNNER", "Cp_Deletion_Runner"):
            with self.subTest(spelling=spelling):
                self.write("202612200004_case", f"GRANT SELECT (a) ON TABLE x TO {spelling};")
                self.assertEqual(len(self.run_check()), 1)

    def test_quoted_role_in_another_case_is_another_role(self) -> None:
        self.write("202612200004_case", 'GRANT SELECT (a) ON TABLE x TO "CP_DELETION_RUNNER";')
        self.assertEqual(self.run_check(), [])

    def test_group_keyword_before_the_grantee_is_caught(self) -> None:
        self.write("202612200004_group", "GRANT SELECT (a) ON TABLE x TO cp_readonly, GROUP cp_deletion_runner;")
        self.assertEqual(len(self.run_check()), 1)

    def test_owner_to_the_role_is_reported(self) -> None:
        for statement in ('ALTER TABLE public.x OWNER TO cp_deletion_runner;', 'alter table x owner to "cp_deletion_runner";'):
            with self.subTest(statement=statement):
                self.write("202612200004_owner", statement)
                (error,) = self.run_check()
                self.assertIn("OWNER TO", error)

    def test_owner_to_another_role_passes(self) -> None:
        self.write("202612200004_owner", "ALTER TABLE public.x OWNER TO cp_owner;")
        self.assertEqual(self.run_check(), [])

    def test_escaped_quote_in_an_e_string_does_not_swallow_a_grant(self) -> None:
        self.write("202612200004_estr", "SELECT E'\\'';\nGRANT SELECT (a) ON TABLE x TO cp_deletion_runner;")
        (error,) = self.run_check()
        self.assertIn("GRANT to cp_deletion_runner", error)

    def test_escaped_quote_in_an_e_string_is_not_a_false_alarm(self) -> None:
        self.write("202612200004_estr", "SELECT E'it\\'s cp_deletion_runner; text';\nSELECT 1;")
        self.assertEqual(self.run_check(), [])

    def test_allow_listed_false_positive_passes(self) -> None:
        self.write("202612200004_fn", "GRANT UPDATE (a) ON TABLE public.x TO cp_deletion_runner;")
        self.assertEqual(self.run_check(allow={"202612200004_fn": "revoked again in the same file"}), [])

    def test_stale_allow_entry_fails(self) -> None:
        self.write("202612200004_fn", "SELECT 1;")
        (error,) = self.run_check(allow={"202612200004_fn": "was a false positive"})
        self.assertIn("allow-list entry 202612200004_fn", error)
        self.assertIn("remove it", error)

    def test_listed_or_allowed_migration_without_a_file_fails(self) -> None:
        errors = self.run_check(listed=["202612200009_gone"], allow={"202612200008_gone": "x"})
        self.assertEqual(len(errors), 2)

    def test_real_tree_passes(self) -> None:
        self.assertEqual(guard.check_repository(export_schema, restore_schema), [])

    def test_real_tree_fails_when_the_failure_migration_is_dropped_from_the_list(self) -> None:
        listed = tuple(
            path.name for path in export_schema.RUNNER_LATER_GRANT_MIGRATIONS
            if "last_failed_at" not in path.name
        )
        errors = guard.check(
            migrations=guard.MIGRATIONS, rolled_back=export_schema.RUNNER_MIGRATION.name,
            roles=ROLE, listed=listed, list_name="RUNNER_LATER_GRANT_MIGRATIONS", harness="cp_export_schema.py",
        )
        self.assertEqual(len(errors), 1)
        self.assertIn("202612200003_deletion_job_last_failed_at.up.sql", errors[0])

    def test_real_restore_list_is_needed_in_full(self) -> None:
        for dropped in restore_schema.LATER_GRANT_MIGRATIONS:
            with self.subTest(dropped=dropped.name):
                listed = tuple(p.name for p in restore_schema.LATER_GRANT_MIGRATIONS if p != dropped)
                errors = guard.check(
                    migrations=guard.MIGRATIONS, rolled_back=restore_schema.ROLES_MIGRATION.name,
                    roles=tuple(restore_schema.RESTORE_ROLES), listed=listed, list_name="LATER_GRANT_MIGRATIONS",
                    harness="cp_restore_schema.py", include_routines=True,
                )
                self.assertEqual(len(errors), 1)
                self.assertIn(dropped.name + ".up.sql", errors[0])


if __name__ == "__main__":
    unittest.main()
