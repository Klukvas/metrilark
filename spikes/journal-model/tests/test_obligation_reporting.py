"""Regression tests for complete evidence, failure and skip propagation."""

import io
import json
import sys
from types import ModuleType
import unittest
from unittest.mock import patch

from model_types import Closed
from obligations import CATALOG, OBLIGATIONS, Obligation, SECTIONS, evaluate, overall
from run import Results, healthy_result, run_suite


def fixture_outcomes(scope: str, phase: str, *, skip: bool = False) -> dict[str, str]:
    """Exercise real unittest fixture dispatch with isolated synthetic modules."""
    broken_module = ModuleType("fixture_broken")
    healthy_module = ModuleType("fixture_healthy")

    def fixture(*args: object) -> None:
        if skip:
            raise unittest.SkipTest("fixture unavailable")
        raise RuntimeError("fixture failed")

    def vector(self: unittest.TestCase) -> None:
        self.assertTrue(True)

    broken_attributes = {"__module__": broken_module.__name__, "test_vector": vector}
    if scope == "Class":
        broken_attributes[phase + scope] = classmethod(fixture)
    else:
        setattr(broken_module, phase + scope, fixture)
    broken = type("Broken", (unittest.TestCase,), broken_attributes)
    sibling = type("Sibling", (unittest.TestCase,), {
        "__module__": broken_module.__name__, "test_sibling": vector,
    })
    healthy = type("Healthy", (unittest.TestCase,), {
        "__module__": healthy_module.__name__, "test_vector": vector,
    })
    suite = unittest.TestSuite((broken("test_vector"), sibling("test_sibling"),
                               healthy("test_vector")))
    with patch.dict(sys.modules, {broken_module.__name__: broken_module,
                                 healthy_module.__name__: healthy_module}):
        return run_suite(suite, io.StringIO()).outcomes


class ObligationReportingTests(unittest.TestCase):
    def setUp(self) -> None:
        self.spec = Obligation("example", "R2", "two required vectors",
                               ("example:test_positive", "example:test_negative"))
        self.positive = "example.Cases.test_positive"
        self.negative = "example.Cases.test_negative"

    def test_all_required_positive_and_negative_evidence(self) -> None:
        row = evaluate(self.spec, {self.positive: "PASS", self.negative: "PASS"})
        self.assertEqual(row["status"], "PASS")
        self.assertEqual(set(row["tests"]), {self.positive, self.negative})

    def test_failure_not_hidden_by_other_passing_evidence(self) -> None:
        for outcome in ("FAIL", "ERROR"):
            row = evaluate(self.spec, {self.positive: "PASS", self.negative: outcome})
            self.assertEqual(row["status"], "FAIL")
            self.assertEqual(row["tests"][self.negative], outcome)
            self.assertEqual(overall({"example": row}), "FAIL")

    def test_skip_missing_and_no_evidence_are_incomplete(self) -> None:
        for outcomes in ({self.positive: "PASS"}, {},
                         {self.positive: "PASS", self.negative: "SKIP"},
                         {self.positive: "PASS", self.negative: "EXPECTED_FAILURE"}):
            self.assertEqual(evaluate(self.spec, outcomes)["status"], "INCOMPLETE")
        empty = Obligation("empty", "R2", "no accidental vacuous PASS", ())
        self.assertEqual(evaluate(empty, {})["status"], "INCOMPLETE")

    def test_all_matching_tests_are_required_not_any_one_prefix_match(self) -> None:
        spec = Obligation("group", "R2", "all variants", ("example:test_",))
        row = evaluate(spec, {self.positive: "PASS", self.negative: "FAIL"})
        self.assertEqual(row["status"], "FAIL")
        self.assertEqual(len(row["tests"]), 2)

    def test_module_import_error_fails_required_module_obligations(self) -> None:
        failed_import = "unittest.loader._FailedTest.example"
        row = evaluate(self.spec, {failed_import: "ERROR"})
        self.assertEqual(row["status"], "FAIL")
        self.assertEqual(row["tests"], {failed_import: "ERROR"})

    def test_class_setup_and_teardown_errors_are_required_failures(self) -> None:
        spec = Obligation("class", "R2", "fixture evidence", ("fixture_broken:test_vector",))
        for phase in ("setUp", "tearDown"):
            with self.subTest(phase=phase):
                outcomes = fixture_outcomes("Class", phase)
                row = evaluate(spec, outcomes)
                self.assertEqual(row["status"], "FAIL")
                self.assertEqual(row["tests"][phase + "Class (fixture_broken.Broken)"], "ERROR")
                sibling = Obligation("sibling", "R2", "unaffected", ("fixture_broken:test_sibling",))
                self.assertEqual(evaluate(sibling, outcomes)["status"], "PASS")

    def test_module_setup_and_teardown_errors_affect_only_their_module(self) -> None:
        spec = Obligation("module", "R2", "fixture evidence", ("fixture_broken:test_",))
        for phase in ("setUp", "tearDown"):
            with self.subTest(phase=phase):
                outcomes = fixture_outcomes("Module", phase)
                row = evaluate(spec, outcomes)
                self.assertEqual(row["status"], "FAIL")
                self.assertEqual(row["tests"][phase + "Module (fixture_broken)"], "ERROR")
                healthy = Obligation("healthy", "R2", "unaffected", ("fixture_healthy:test_vector",))
                self.assertEqual(evaluate(healthy, outcomes)["status"], "PASS")

    def test_class_and_module_fixture_skips_are_incomplete_without_pass_claim(self) -> None:
        spec = Obligation("skip", "R2", "fixture evidence", ("fixture_broken:test_vector",))
        for scope in ("Class", "Module"):
            for phase in ("setUp", "tearDown"):
                with self.subTest(scope=scope, phase=phase):
                    row = evaluate(spec, fixture_outcomes(scope, phase, skip=True))
                    self.assertEqual(row["status"], "INCOMPLETE")
                    self.assertIn("SKIP", row["tests"].values())
                    self.assertNotIn("passed", row["reason"])

    def test_missing_required_model_test_has_no_generic_pass_reason(self) -> None:
        row = evaluate(self.spec, {})
        self.assertEqual(row["status"], "INCOMPLETE")
        self.assertNotIn("passed", row["reason"])

    def test_subtest_failure_is_parent_failure(self) -> None:
        class Broken(unittest.TestCase):
            def test_vector(self) -> None:
                with self.subTest(vector="negative"):
                    self.assertEqual(1, 2)

        result = unittest.TextTestRunner(stream=io.StringIO(), resultclass=Results).run(
            unittest.TestSuite((Broken("test_vector"),)))
        self.assertEqual(tuple(result.outcomes.values()), ("FAIL",))

    def test_runtime_helper_exception_remains_json_evidence(self) -> None:
        with patch("test_integration.healthy_live_restore", side_effect=Closed("regressed")):
            result = healthy_result()
        self.assertEqual(json.loads(json.dumps(result))["status"], "FAIL")
        self.assertEqual(result["error"], "Closed: regressed")

    def test_full_catalog_sections_and_legacy_ids_preserved(self) -> None:
        legacy = {
            "ALLOC-ARITH-CACHE", "ALLOC-ELIGIBILITY-3FORK", "ALLOC-CRASH-CAS-READBACK",
            "R2-H-ORIGIN-FRONTIER", "R2-POST-CATALOG-SUFFIX", "R2-PIECEWISE-INDEPENDENT",
            "R2-MEMBERSHIP-ANCESTRY", "R3-CLEANUP-H-NOT-RESTOREFLOOR", "R3-BOTTOM-FIRST101",
            "R4-CHECKPOINT-TAGS-NULLS-ORDER", "R4-OLD-HOURLY-FINAL-SEED",
            "R5-COVERED-UNAVAILABLE-HOURLY", "R5-DIMENSIONED-OVERLAP-INCREMENTS",
            "R6-ORDINARY-CERTIFICATE", "R6-PRE9-ACTUALS-SCOPE-RETRY",
            "R7-SIGNED-WIDE-SEVEN-ARGS", "R7-STICKY-EXPOSURE-OLD-FLOOR",
            "R7-EVERY-EDGE-ROW-MARKER-LOSS", "FULL-PROOF-BODIES-CAPS-COPY",
            "INTEGRATED-CP40-J30-STEP16", "INTEGRATED-OWNER-RECEIPTS",
            "NEGATIVE-ALGORITHM-CONTROLS",
        }
        self.assertTrue(legacy <= OBLIGATIONS.keys())
        self.assertEqual({item.section for item in CATALOG}, set(SECTIONS))
        self.assertEqual(len(CATALOG), len(OBLIGATIONS))
        self.assertTrue(all(item.requirement and item.reason for item in CATALOG))
        self.assertEqual(overall({"gap": {"status": "ADR_REVIEW_REQUIRED"}}), "INCOMPLETE")


if __name__ == "__main__":
    unittest.main()
