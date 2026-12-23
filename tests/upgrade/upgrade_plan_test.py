"""Offline tests of the upgrade smoke's comparison and version handling (python3 -I, no Docker)."""
from __future__ import annotations

import unittest
from dataclasses import replace

import upgrade_plan as plan

CURRENT = f"{plan.REPOSITORY}:26.8@sha256:" + "a" * 64


def snapshot() -> plan.Snapshot:
    return plan.Snapshot(
        version="26.8.1.1",
        schema=("column | events_raw | path | String | 13", "table | events_raw | ReplacingMergeTree | a, b | TTL x"),
        tables={"events_raw": "300\t111", "agg_day": "300\t222", "dirty_days": "0\t0"},
        queries={"raw_final_totals": "300\t300\t7\t99", "raw_latest_path": "/a"},
        detached_parts=0)


class CompareTests(unittest.TestCase):
    def test_equal_snapshots_pass_whatever_the_version(self) -> None:
        self.assertEqual(plan.compare("upgrade", snapshot(), replace(snapshot(), version="27.3.1.1")), [])

    def test_a_missing_table_is_named(self) -> None:
        after = replace(snapshot(), tables={k: v for k, v in snapshot().tables.items() if k != "agg_day"})
        self.assertEqual(plan.compare("upgrade", snapshot(), after), ["upgrade: table agg_day is missing after"])

    def test_a_new_table_is_named(self) -> None:
        after = replace(snapshot(), tables={**snapshot().tables, "extra": "0\t0"})
        self.assertEqual(plan.compare("upgrade", snapshot(), after), ["upgrade: table extra is new after"])

    def test_a_changed_checksum_is_named_with_both_values(self) -> None:
        after = replace(snapshot(), tables={**snapshot().tables, "events_raw": "300\t112"})
        self.assertEqual(plan.compare("upgrade", snapshot(), after),
                         ["upgrade: table events_raw content checksum changed (111 -> 112)"])

    def test_a_changed_row_count_is_named_instead_of_the_checksum(self) -> None:
        after = replace(snapshot(), tables={**snapshot().tables, "agg_day": "299\t5"})
        self.assertEqual(plan.compare("upgrade", snapshot(), after),
                         ["upgrade: table agg_day has 299 rows after, 300 before"])

    def test_a_changed_query_result_is_named(self) -> None:
        after = replace(snapshot(), queries={**snapshot().queries, "raw_latest_path": "/b"})
        problems = plan.compare("upgrade", snapshot(), after)
        self.assertEqual(len(problems), 1)
        self.assertIn("report query raw_latest_path returns '/b' after, '/a' before", problems[0])

    def test_a_missing_query_is_named(self) -> None:
        after = replace(snapshot(), queries={"raw_latest_path": "/a"})
        self.assertEqual(plan.compare("upgrade", snapshot(), after),
                         ["upgrade: report query raw_final_totals is missing after"])

    def test_a_changed_schema_line_names_the_old_and_the_new_line(self) -> None:
        after = replace(snapshot(), schema=("column | events_raw | path | LowCardinality(String) | 13", snapshot().schema[1]))
        problems = plan.compare("upgrade", snapshot(), after)
        self.assertEqual(problems, ["upgrade: schema line missing after: column | events_raw | path | String | 13",
                                    "upgrade: schema line new after: column | events_raw | path | LowCardinality(String) | 13"])

    def test_the_label_names_the_comparison(self) -> None:
        after = replace(snapshot(), tables={**snapshot().tables, "events_raw": "1\t1"})
        self.assertTrue(plan.compare("rollback", snapshot(), after)[0].startswith("rollback: "))

    def test_an_empty_dataset_is_not_a_pass(self) -> None:
        empty = replace(snapshot(), tables={"events_raw": "0\t0"})
        problems = plan.compare("upgrade", empty, empty)
        self.assertEqual(len(problems), 2)
        self.assertTrue(all("vacuous" in problem for problem in problems))

    def test_detached_parts_after_the_upgrade_fail_even_when_everything_else_matches(self) -> None:
        after = replace(snapshot(), detached_parts=2)
        self.assertEqual(plan.compare("upgrade", snapshot(), after), ["upgrade (after): 2 detached parts in the database"])

    def test_problems_do_not_reorder_by_dictionary_order(self) -> None:
        after = replace(snapshot(), tables={"events_raw": "1\t1", "agg_day": "1\t1", "dirty_days": "0\t0"})
        names = [problem.split()[2] for problem in plan.compare("upgrade", snapshot(), after)]
        self.assertEqual(names, ["agg_day", "events_raw"])


class SeedTests(unittest.TestCase):
    SEEDED = ("events_raw", "agg_day")

    def seeded(self, **rows: str) -> plan.Snapshot:
        return replace(snapshot(), tables={"events_raw": "300\t1", "agg_day": "300\t2", **rows})

    def test_every_seeded_table_with_the_exact_count_passes(self) -> None:
        self.assertEqual(plan.seed_problems("current", self.seeded(), self.SEEDED, 300), [])

    def test_one_empty_seeded_table_fails_though_another_holds_rows(self) -> None:
        problems = plan.seed_problems("current", self.seeded(agg_day="0\t0"), self.SEEDED, 300)
        self.assertEqual(problems, ["current: seeded table agg_day holds 0 rows, expected exactly 300"])

    def test_a_count_other_than_the_seed_fails(self) -> None:
        problems = plan.seed_problems("current", self.seeded(events_raw="299\t1"), self.SEEDED, 300)
        self.assertEqual(problems, ["current: seeded table events_raw holds 299 rows, expected exactly 300"])

    def test_a_seeded_table_missing_from_the_snapshot_fails(self) -> None:
        bare = replace(snapshot(), tables={"events_raw": "300\t1"})
        self.assertEqual(plan.seed_problems("current", bare, self.SEEDED, 300),
                         ["current: seeded table agg_day is missing from the snapshot"])


class TargetTests(unittest.TestCase):
    def test_unset_variable_is_the_same_version_round_trip_with_the_message(self) -> None:
        target = plan.resolve_target(None, CURRENT)
        self.assertEqual((target.image, target.same_version, target.note), (CURRENT, True, plan.TARGET_NOT_SET))
        self.assertEqual(plan.TARGET_NOT_SET, "целевая версия не задана — проверен только перезапуск на текущей версии")

    def test_empty_variable_counts_as_unset(self) -> None:
        self.assertEqual(plan.resolve_target("", CURRENT).note, plan.TARGET_NOT_SET)

    def test_a_bare_tag_names_the_official_image(self) -> None:
        target = plan.resolve_target("27.3", CURRENT)
        self.assertEqual((target.image, target.same_version, target.note, target.tag),
                         (f"{plan.REPOSITORY}:27.3", False, None, "27.3"))

    def test_a_full_reference_with_a_digest_is_kept_as_given(self) -> None:
        reference = f"{plan.REPOSITORY}:27.3.2@sha256:" + "b" * 64
        self.assertEqual(plan.resolve_target(reference, CURRENT).image, reference)

    def test_the_current_tag_is_the_same_version_round_trip_with_its_own_message(self) -> None:
        target = plan.resolve_target("26.8", CURRENT)
        self.assertEqual((target.same_version, target.note), (True, plan.TARGET_EQUALS_CURRENT))

    def test_anything_else_is_refused_naming_the_variable(self) -> None:
        for value in ("latest", "27", "27.3 ", "evil/clickhouse-server:27.3", f"{plan.REPOSITORY}:27.3@sha256:abc",
                      f"{plan.REPOSITORY}", "27.3;rm", "$(x)"):
            with self.subTest(value=value), self.assertRaises(ValueError) as caught:
                plan.resolve_target(value, CURRENT)
            self.assertIn(plan.TARGET_VARIABLE, str(caught.exception))

    def test_reported_version_must_start_with_the_tag(self) -> None:
        image = f"{plan.REPOSITORY}:26.8"
        self.assertTrue(plan.version_matches(image, "26.8.4.12"))
        self.assertTrue(plan.version_matches(image, "26.8"))
        self.assertFalse(plan.version_matches(image, "26.80.1.1"))
        self.assertFalse(plan.version_matches(image, "27.3.1.1"))


class CurrentImageTests(unittest.TestCase):
    def test_one_pinned_image_is_found(self) -> None:
        text = f"services:\n  clickhouse:\n    image: {CURRENT}\n"
        self.assertEqual(plan.current_image(text), CURRENT)

    def test_two_different_images_or_none_are_refused(self) -> None:
        other = f"{plan.REPOSITORY}:27.3@sha256:" + "c" * 64
        for text in (f"    image: {CURRENT}\n    image: {other}\n", "    image: postgres:18.6\n", ""):
            with self.subTest(text=text), self.assertRaises(ValueError):
                plan.current_image(text)

    def test_the_repository_compose_file_pins_one_image(self) -> None:
        text = (plan.ROOT / plan.CURRENT_IMAGE_SOURCE).read_text()
        self.assertEqual(plan.image_tag(plan.current_image(text)), "26.8")


if __name__ == "__main__":
    unittest.main()
