"""Offline check of the actual 50% warning instrumentation and operator rule."""

from pathlib import Path
import unittest

ROOT = Path(__file__).resolve().parents[3]
WARNING = "ingest_organizations_key_share_warning"
VALID_UNTIL = "ingest_key_share_snapshot_valid_until_timestamp_seconds"
ALERT = f"max({WARNING} and (time() <= {VALID_UNTIL})) > 0"


class AdmissionObservabilityTests(unittest.TestCase):
    def test_operator_alert_references_the_emitted_unlabelled_gauge(self) -> None:
        source = (ROOT / "crates/ingestion/src/admission/mod.rs").read_text()
        metric = "ingest_organizations_key_share_warning"
        self.assertIn(f'metrics::gauge!("{metric}")', source)
        self.assertIn("organization_key_permille >= 500", source)
        document = (ROOT / "docs/operations/README.md").read_text()
        section = document.split("<!-- BEGIN INGEST SUPPORT METRICS -->")[1].split(
            "<!-- END INGEST SUPPORT METRICS -->"
        )[0]
        row = next(line for line in section.splitlines() if f"`{metric}`" in line)
        self.assertIn("| gauge | нет |", row)
        self.assertIn(f"`{ALERT}`", row)
        self.assertIn("≥ 50%", row)
        self.assertIn("включая 0", row)

    def test_expired_replica_is_filtered_before_aggregation(self) -> None:
        document = (ROOT / "docs/operations/README.md").read_text()
        self.assertIn(f"`{ALERT}`", document)
        source = (ROOT / "crates/ingestion/src/admission/mod.rs").read_text()
        self.assertIn(f'metrics::gauge!("{VALID_UNTIL}")', source)
        # Default vector matching pairs the two gauges for each scrape target,
        # before max; fresh B cannot make stale A's positive warning current.
        now = 100.0
        for warnings, expiries, expected in [
            ({"A": 1, "B": 0}, {"A": 99, "B": 110}, False),
            ({"A": 1, "B": 1}, {"A": 99, "B": 110}, True),
            ({"A": 1}, {"A": 100}, True),
            ({"A": 1}, {"A": 99.999}, False),
            ({"A": 1}, {}, False),
        ]:
            with self.subTest(warnings=warnings, expiries=expiries):
                matched = [
                    value for target, value in warnings.items()
                    if target in expiries and now <= expiries[target]
                ]
                self.assertEqual(max(matched, default=0) > 0, expected)


if __name__ == "__main__":
    unittest.main()
