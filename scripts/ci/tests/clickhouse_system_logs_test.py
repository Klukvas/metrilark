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


if __name__ == "__main__":
    unittest.main()
