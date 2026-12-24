"""Offline tests of the clickhouse-system-logs check: the real file passes, each broken shape is red."""
from __future__ import annotations

import importlib.util
import re
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]


def load_module():
    sys.dont_write_bytecode = True
    name = "clickhouse_system_logs_under_test"
    spec = importlib.util.spec_from_file_location(name, ROOT / "scripts/ci/clickhouse_system_logs.py")
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


CHECK = load_module()
GOOD = CHECK.SERVER.read_text()


class ClickhouseSystemLogsTest(unittest.TestCase):
    def problems(self, text: str) -> list[str]:
        return CHECK.check_text(text)

    def test_the_repository_file_passes(self) -> None:
        self.assertEqual(self.problems(GOOD), [])

    def test_a_kept_section_without_ttl_is_red(self) -> None:
        broken = re.sub(r"\s*<ttl>[^<]*</ttl>", "", GOOD, count=1)
        self.assertRegex("\n".join(self.problems(broken)), r"neither remove")

    def test_a_removed_section_turned_into_an_empty_one_is_red(self) -> None:
        broken = GOOD.replace('<metric_log remove="1"/>', "<metric_log/>")
        self.assertRegex("\n".join(self.problems(broken)), r"metric_log: neither remove")

    def test_a_new_unknown_log_section_is_red(self) -> None:
        broken = GOOD.replace("</clickhouse>", "  <brand_new_log/>\n</clickhouse>")
        self.assertRegex("\n".join(self.problems(broken)), r"brand_new_log: unknown system log section")

    def test_a_table_the_image_creates_without_a_section_is_red(self) -> None:
        broken = GOOD.replace('<trace_log remove="1"/>', "")
        self.assertRegex("\n".join(self.problems(broken)), r"trace_log: the image creates this table")

    def test_a_ttl_beyond_the_cap_is_red(self) -> None:
        broken = GOOD.replace("<ttl>event_date + INTERVAL 7 DAY DELETE</ttl>", "<ttl>event_date + INTERVAL 90 DAY DELETE</ttl>", 1)
        self.assertRegex("\n".join(self.problems(broken)), r"outside 1\.\.30")

    def test_a_monthly_partition_or_missing_drop_setting_is_red(self) -> None:
        monthly = GOOD.replace("<partition_by>toDate(event_date)</partition_by>", "<partition_by>toYYYYMM(event_date)</partition_by>", 1)
        self.assertRegex("\n".join(self.problems(monthly)), r"partition_by")
        no_drop = GOOD.replace("<settings>ttl_only_drop_parts=1</settings>", "<settings>index_granularity=8192</settings>", 1)
        self.assertRegex("\n".join(self.problems(no_drop)), r"ttl_only_drop_parts")

    def test_a_row_expression_that_is_not_a_delete_ttl_is_red(self) -> None:
        broken = GOOD.replace("INTERVAL 7 DAY DELETE", "INTERVAL 7 DAY TO DISK 'x'", 1)
        self.assertRegex("\n".join(self.problems(broken)), r"neither remove")

    def test_a_repeated_section_is_red(self) -> None:
        broken = GOOD.replace("</clickhouse>", '  <trace_log remove="1"/>\n</clickhouse>').replace(
            '<trace_log remove="1"/>', "<trace_log><ttl>x</ttl></trace_log>", 1)
        self.assertRegex("\n".join(self.problems(broken)), r"trace_log: appears 2 times")

    def test_drop_parts_setting_must_be_exactly_one_once(self) -> None:
        for value in ("ttl_only_drop_parts=10", "ttl_only_drop_parts=1, ttl_only_drop_parts=0"):
            broken = GOOD.replace("<settings>ttl_only_drop_parts=1</settings>", f"<settings>{value}</settings>", 1)
            self.assertRegex("\n".join(self.problems(broken)), r"exactly ttl_only_drop_parts=1", value)

    def test_engine_include_and_incl_are_red(self) -> None:
        marker = "<ttl>event_date + INTERVAL 7 DAY DELETE</ttl>"
        for extra, pattern in (
            ("<engine>ENGINE = MergeTree</engine>", r"<engine> is refused"),
            ("<include_from>x</include_from>", r"<include_from> is refused"),
        ):
            self.assertRegex("\n".join(self.problems(GOOD.replace(marker, marker + extra, 1))), pattern)
        incl = GOOD.replace("<error_log>", '<error_log incl="x">', 1)
        self.assertRegex("\n".join(self.problems(incl)), r"incl= on <error_log>")
        root_include = GOOD.replace("</clickhouse>", "<include_from>x</include_from></clickhouse>")
        self.assertRegex("\n".join(self.problems(root_include)), r"include_from: refused")

    def test_overlay_files_are_clean_and_a_log_section_in_one_is_red(self) -> None:
        import tempfile
        self.assertEqual(CHECK.check_overlays(ROOT), [])
        with tempfile.TemporaryDirectory() as tmp:
            overlay = Path(tmp) / "deploy/local-staging"
            overlay.mkdir(parents=True)
            (overlay / "x.xml").write_text("<clickhouse><trace_log><ttl>a</ttl></trace_log></clickhouse>")
            sizes = Path(tmp) / "infra/sizes/s/clickhouse/config.d"
            sizes.mkdir(parents=True)
            (sizes / "y.xml").write_text("<clickhouse><metric_log/></clickhouse>")
            found = "\n".join(CHECK.check_overlays(Path(tmp)))
            self.assertIn("deploy/local-staging/x.xml", found)
            self.assertIn("infra/sizes/s/clickhouse/config.d/y.xml", found)

    def test_substitution_attributes_on_a_section_or_child_are_red(self) -> None:
        for attribute in ("incl", "from_env", "from_zk"):
            on_section = GOOD.replace("<error_log>", f'<error_log {attribute}="x">', 1)
            self.assertRegex("\n".join(self.problems(on_section)), rf"{attribute}= on <error_log>")
            on_child = GOOD.replace("<ttl>event_date + INTERVAL 7 DAY DELETE</ttl>", f'<ttl {attribute}="x">event_date + INTERVAL 7 DAY DELETE</ttl>', 1)
            self.assertRegex("\n".join(self.problems(on_child)), rf"{attribute}= on <ttl>")
        on_removed = GOOD.replace('<metric_log remove="1"/>', '<metric_log remove="1" incl="x"/>')
        self.assertRegex("\n".join(self.problems(on_removed)), r"incl= on <metric_log>")

    def test_a_repeated_child_inside_a_section_is_red(self) -> None:
        for tag, body in (("ttl", "<ttl>event_date + INTERVAL 90 DAY DELETE</ttl>"),
                          ("partition_by", "<partition_by>toYYYYMM(event_date)</partition_by>"),
                          ("settings", "<settings>ttl_only_drop_parts=0</settings>")):
            marker = f"</{tag}>"
            broken = GOOD.replace(marker, marker + body, 1)
            self.assertRegex("\n".join(self.problems(broken)), rf"<{tag}> appears more than once")

    def test_drop_parts_name_is_matched_case_insensitively(self) -> None:
        broken = GOOD.replace("<settings>ttl_only_drop_parts=1</settings>", "<settings>ttl_only_drop_parts=1, TTL_ONLY_DROP_PARTS=0</settings>", 1)
        self.assertRegex("\n".join(self.problems(broken)), r"exactly ttl_only_drop_parts=1")

    def test_any_other_setting_beside_the_drop_setting_is_red(self) -> None:
        for extra in (
            "max_number_of_merges_with_ttl_in_pool=0",
            "merge_with_ttl_timeout=999999999",
            "index_granularity=8192",
        ):
            for value in (f"ttl_only_drop_parts=1, {extra}", f"{extra},ttl_only_drop_parts=1"):
                broken = GOOD.replace("<settings>ttl_only_drop_parts=1</settings>", f"<settings>{value}</settings>", 1)
                self.assertRegex("\n".join(self.problems(broken)), r"exactly ttl_only_drop_parts=1", value)
        spaced = GOOD.replace("<settings>ttl_only_drop_parts=1</settings>", "<settings>  ttl_only_drop_parts=1 </settings>", 1)
        self.assertEqual(self.problems(spaced), [])

    def test_a_child_element_inside_settings_is_red(self) -> None:
        for value in (
            "ttl_only_drop_parts=1<x/>, merge_with_ttl_timeout=1",
            "ttl_only_drop_parts=1<x>y</x>",
        ):
            broken = GOOD.replace("<settings>ttl_only_drop_parts=1</settings>", f"<settings>{value}</settings>", 1)
            self.assertRegex("\n".join(self.problems(broken)), r"exactly ttl_only_drop_parts=1", value)

    def test_a_yaml_overlay_naming_a_log_section_or_include_is_red(self) -> None:
        import tempfile
        bodies = {
            "plain": "metric_log:\n  ttl: x\n",
            "quoted-key": "clickhouse:\n  'trace_log':\n    ttl: x\n",
            "incl-attribute": "clickhouse:\n  query_log:\n    '@incl': other\n",
            "from-env": "clickhouse:\n  a:\n    '@from_env': X\n",
            "escaped-name": 'clickhouse:\n  "metric\\x5flog": {}\n',
            "include-from": "clickhouse:\n  include_from: /x\n",
        }
        for directory in (
            "infra/templates/main/clickhouse/config.d", "deploy/local-staging", "infra/sizes/s/clickhouse/config.d",
        ):
            for suffix in (".yaml", ".yml"):
                with tempfile.TemporaryDirectory() as tmp:
                    overlay = Path(tmp) / directory
                    overlay.mkdir(parents=True)
                    for name, text in bodies.items():
                        (overlay / f"{name}{suffix}").write_text(text)
                    found = CHECK.check_overlays(Path(tmp))
                    self.assertEqual(len(found), len(bodies), (directory, suffix, found))

    def test_a_yaml_overlay_without_log_sections_is_not_a_finding(self) -> None:
        import tempfile
        with tempfile.TemporaryDirectory() as tmp:
            overlay = Path(tmp) / "deploy/local-staging"
            overlay.mkdir(parents=True)
            (overlay / "memory.yaml").write_text("clickhouse:\n  max_server_memory_usage: 1\n")
            self.assertEqual(CHECK.check_overlays(Path(tmp)), [])

    def test_overlays_refuse_substitution(self) -> None:
        import tempfile
        with tempfile.TemporaryDirectory() as tmp:
            overlay = Path(tmp) / "deploy/local-staging"
            overlay.mkdir(parents=True)
            for index, text in enumerate((
                '<clickhouse><a incl="x"/></clickhouse>', '<clickhouse><a from_env="X"/></clickhouse>',
                '<clickhouse><a from_zk="/x"/></clickhouse>', "<clickhouse><include_from>/x</include_from></clickhouse>",
            )):
                (overlay / f"{index}.xml").write_text(text)
            found = CHECK.check_overlays(Path(tmp))
            self.assertEqual(len(found), 4, found)


if __name__ == "__main__":
    unittest.main()
