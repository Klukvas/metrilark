"""Offline tests of the drill scenario file: the real file is valid, and each rule refuses its bad case."""
from __future__ import annotations

import copy
import importlib.util
import json
import sys
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]


def load(name: str, path: Path):
    if name not in sys.modules:
        spec = importlib.util.spec_from_file_location(name, path)
        module = importlib.util.module_from_spec(spec)
        sys.modules[name] = module
        spec.loader.exec_module(module)
    return sys.modules[name]


scenarios = load("metrilark_chaos_scenarios", HERE / "scenarios.py")
DOCUMENT = json.loads((HERE / "scenarios.json").read_text())


def broken(change) -> dict:
    document = copy.deepcopy(DOCUMENT)
    change(document)
    return document


def worker(document: dict) -> dict:
    return document["scenarios"]["worker_kill"]


class RealFile(unittest.TestCase):
    def test_the_committed_scenarios_are_valid(self) -> None:
        document = scenarios.load(HERE / "scenarios.json")
        self.assertGreaterEqual(len(document["scenarios"]), 8)

    def test_every_reference_points_at_an_existing_line(self) -> None:
        """A file:line that does not exist is an invented source."""
        refs = [spec["source"]["ref"] for scenario in DOCUMENT["scenarios"].values() for spec in scenario["invariants"]]
        refs += [entry["ref"] for entry in DOCUMENT["hosting_only"].values()]
        for ref in refs:
            path, line = ref.rsplit(":", 1)
            with self.subTest(ref=ref):
                lines = (ROOT / path).read_text().splitlines()
                self.assertLessEqual(int(line), len(lines))

    def test_every_drill_checks_loss_and_duplicates_in_both_stores(self) -> None:
        for name, scenario in DOCUMENT["scenarios"].items():
            stores = {kind: set(spec["stores"]) for spec in scenario["invariants"]
                      for kind in [spec["kind"]] if kind in ("no_loss", "no_duplicates")}
            self.assertEqual(stores, {"no_loss": {"journal", "clickhouse"}, "no_duplicates": {"journal", "clickhouse"}},
                             name)

    def test_control_plane_traffic_classes_are_judged_separately(self) -> None:
        kinds = {(spec["kind"], spec.get("path")) for spec in DOCUMENT["scenarios"]["control_pg_pause"]["invariants"]}
        for expected in [("all_accepted", "direct"), ("all_accepted", "caddy"), ("readiness", None),
                         ("allowed_outcomes", "backend"), ("retry_after_on_503", "backend"),
                         ("outcomes_in_window", "backend"), ("outcomes_in_window", "backend_cold")]:
            self.assertIn(expected, kinds)

    def test_data_stores_are_paused_never_stopped(self) -> None:
        """A stopped container comes back on another port (staging-up.sh:39)."""
        for name, scenario in DOCUMENT["scenarios"].items():
            if scenario["fault"]["target"] in ("clickhouse", "journal-pg", "journal-pg-standby", "control-pg", "garage"):
                self.assertIn(scenario["fault"]["action"], ("pause_container", "pause_container_cold_restart"), name)


class Refusals(unittest.TestCase):
    def assertRefused(self, document: dict, pattern: str) -> None:
        with self.assertRaisesRegex(ValueError, pattern):
            scenarios.validate_document(document)

    def test_wrong_schema(self) -> None:
        self.assertRefused(broken(lambda d: d.update(schema="v0")), "schema")

    def test_invariant_without_source(self) -> None:
        self.assertRefused(broken(lambda d: worker(d)["invariants"][0].pop("source")), "no source")

    def test_source_with_an_unknown_basis(self) -> None:
        self.assertRefused(broken(lambda d: worker(d)["invariants"][0]["source"].update(basis="guess")), "basis")

    def test_source_without_a_line(self) -> None:
        self.assertRefused(broken(lambda d: worker(d)["invariants"][0]["source"].update(ref="docs/x.md")), "file:line")

    def test_source_without_a_reason(self) -> None:
        self.assertRefused(broken(lambda d: worker(d)["invariants"][0]["source"].update(why=" ")), "why")

    def test_unknown_invariant_kind(self) -> None:
        self.assertRefused(broken(lambda d: worker(d)["invariants"][0].update(kind="vibes")), "unknown invariant")

    def test_missing_invariant_parameter(self) -> None:
        self.assertRefused(broken(lambda d: worker(d)["invariants"][0].pop("min_share")), "missing")

    def test_path_without_traffic(self) -> None:
        self.assertRefused(broken(lambda d: worker(d)["invariants"][0].update(path="caddy")), "no traffic")

    def test_share_above_one(self) -> None:
        self.assertRefused(broken(lambda d: worker(d)["invariants"][0].update(min_share=1.5)), "share")

    def test_fault_on_a_target_it_cannot_touch(self) -> None:
        self.assertRefused(broken(lambda d: worker(d)["fault"].update(target="API")), "cannot target")

    def test_pausing_caddy_is_not_a_listed_fault(self) -> None:
        self.assertRefused(broken(lambda d: worker(d).update(
            fault={"action": "pause_container", "target": "caddy", "duration_s": 5})), "cannot target")

    def test_kill_without_signal(self) -> None:
        self.assertRefused(broken(lambda d: worker(d)["fault"].pop("signal")), "signal")

    def test_pause_of_zero_seconds(self) -> None:
        self.assertRefused(broken(lambda d: d["scenarios"]["clickhouse_pause"]["fault"].update(duration_s=0)),
                           "duration_s")

    def test_heavy_traffic(self) -> None:
        self.assertRefused(broken(lambda d: worker(d)["traffic"].update(direct_eps=500)), "traffic rates")

    def test_no_direct_sender(self) -> None:
        self.assertRefused(broken(lambda d: worker(d)["traffic"].update(direct_eps=0)), "direct sender")

    def test_drill_without_loss_check(self) -> None:
        self.assertRefused(broken(lambda d: worker(d).update(
            invariants=[spec for spec in worker(d)["invariants"] if spec["kind"] != "no_loss"])), "no_loss")

    def test_unknown_requirement(self) -> None:
        self.assertRefused(broken(lambda d: worker(d).update(requires={"journal": "huge"})), "requires")

    def test_unknown_outcome(self) -> None:
        self.assertRefused(broken(lambda d: d["scenarios"]["journal_pause"]["invariants"][0].update(
            outcomes=["202", "fine"])), "allowed_outcomes")

    def test_hosting_entry_without_reason(self) -> None:
        self.assertRefused(broken(lambda d: d["hosting_only"]["clock_skew"].update(why="")), "hosting_only")

    def test_cold_restart_outside_the_pause(self) -> None:
        self.assertRefused(broken(lambda d: d["scenarios"]["control_pg_pause_cold"]["fault"].update(
            restart_after_s=90)), "inside the pause")

    def test_cold_restart_of_the_worker(self) -> None:
        self.assertRefused(broken(lambda d: d["scenarios"]["control_pg_pause_cold"]["fault"].update(
            process="WORKER")), "cold restart may only")

    def test_warm_up_past_the_cache_refresh_horizon(self) -> None:
        self.assertRefused(broken(lambda d: d["defaults"].update(warmup_s=50)), "warmup_s")

    def test_run_order_names_every_scenario(self) -> None:
        self.assertRefused(broken(lambda d: d["run_order"].pop()), "run_order")

    def test_traffic_together_over_the_ceiling(self) -> None:
        self.assertRefused(broken(lambda d: d["scenarios"]["control_pg_pause"]["traffic"].update(backend_eps=15)),
                           "together")

    def test_unknown_traffic_path(self) -> None:
        self.assertRefused(broken(lambda d: worker(d)["traffic"].update(grpc_eps=1)), "unknown traffic")

    def test_window_on_a_path_without_traffic(self) -> None:
        self.assertRefused(broken(lambda d: d["scenarios"]["control_pg_pause"]["traffic"].update(backend_cold_eps=0)),
                           "no traffic")

    def test_retry_after_is_checked_by_documented_classes_only(self) -> None:
        backend = lambda d: d["scenarios"]["control_pg_pause"]["invariants"][4]  # noqa: E731
        self.assertRefused(broken(lambda d: backend(d).update(value="5")), "server jitters it")
        for classes in ([], [7], ["5"], 5):
            with self.subTest(classes=classes):
                self.assertRefused(broken(lambda d: backend(d).update(classes=classes)), "Retry-After class bases")
        self.assertRefused(broken(lambda d: backend(d).pop("classes")), "missing \\['classes'\\]")

    def test_unsaid_limits(self) -> None:
        self.assertRefused(broken(lambda d: worker(d).update(does_not_prove="")), "does_not_prove")


if __name__ == "__main__":
    unittest.main()
