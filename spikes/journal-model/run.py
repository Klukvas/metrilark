#!/usr/bin/env python3
"""Reproducible finite MODEL runner; JSON on stdout, no output files or services."""
from __future__ import annotations

import argparse
from collections import deque
from dataclasses import asdict, replace
import io
import importlib
import json
from pathlib import Path
import resource
import sys
from time import perf_counter
import unittest
from typing import cast

ROOT = Path(__file__).resolve().parent
sys.path.insert(0, str(ROOT))
sys.path.insert(0, str(ROOT / "tests"))

from exposure import (
    ContinuityReceipt,
    CycleInput,
    Event,
    SnapshotObservation,
    TimeObservation,
    ExposureState,
    normal_cycle,
    trusted_new_dataset,
)
from model_types import Origin
from proof_store import ProofRow, full_seed_envelope
from restore import fixture_cut
from obligations import OBLIGATIONS, evaluate, overall


class Results(unittest.TextTestResult):
    """Record every required outcome; no passing-subset inference is allowed."""

    def __init__(self, *args: object, **kwargs: object) -> None:
        super().__init__(*args, **kwargs)
        self.outcomes: dict[str, str] = {}

    def startTest(self, test: unittest.TestCase) -> None:
        super().startTest(test)
        self.outcomes[test.id()] = "RUNNING"

    def addSuccess(self, test: unittest.TestCase) -> None:
        super().addSuccess(test)
        self.outcomes[test.id()] = "PASS"

    def addFailure(self, test: unittest.TestCase, error: object) -> None:
        super().addFailure(test, error)
        self.outcomes[test.id()] = "FAIL"

    def addError(self, test: unittest.TestCase, error: object) -> None:
        super().addError(test, error)
        self.outcomes[test.id()] = "ERROR"

    def addSkip(self, test: unittest.TestCase, reason: str) -> None:
        super().addSkip(test, reason)
        self.outcomes[test.id()] = "SKIP"

    def addExpectedFailure(self, test: unittest.TestCase, error: object) -> None:
        super().addExpectedFailure(test, error)
        self.outcomes[test.id()] = "EXPECTED_FAILURE"

    def addUnexpectedSuccess(self, test: unittest.TestCase) -> None:
        super().addUnexpectedSuccess(test)
        self.outcomes[test.id()] = "FAIL"

    def addSubTest(self, test: unittest.TestCase, subtest: unittest.TestCase,
                   error: object) -> None:
        super().addSubTest(test, subtest, error)
        if error is not None:
            self.outcomes[test.id()] = "FAIL"


def healthy_result() -> dict[str, object]:
    """A regressed helper is evidence in JSON, never an uncaught CLI traceback."""
    try:
        healthy = importlib.import_module("test_integration").healthy_live_restore
        return {"status": "PASS", **healthy()}
    except Exception as error:
        return {"status": "FAIL", "error": f"{type(error).__name__}: {error}"}


def run_suite(suite: unittest.TestSuite, stream: io.StringIO) -> Results:
    """Retain planned test identities even when a class/module setup stops them."""
    def identities(tests: unittest.TestSuite) -> tuple[str, ...]:
        return tuple(
            name for test in tests
            for name in (identities(test) if isinstance(test, unittest.TestSuite)
                         else (test.id(),))
        )

    planned = identities(suite)

    def result_factory(*args: object, **kwargs: object) -> Results:
        result = Results(*args, **kwargs)
        result.outcomes = {name: "NOT_RUN" for name in planned}
        return result

    return cast(Results, unittest.TextTestRunner(
        stream=stream, verbosity=2, resultclass=result_factory,
    ).run(suite))


def scenarios() -> dict[str, object]:
    suite = unittest.defaultTestLoader.discover(str(ROOT / "tests"))
    stream = io.StringIO()
    result = run_suite(suite, stream)
    matrix = {name: evaluate(item, result.outcomes)
              for name, item in OBLIGATIONS.items()}
    healthy = healthy_result()
    status = overall(matrix)
    if not result.wasSuccessful() or healthy["status"] == "FAIL":
        status = "FAIL"
    tests_status = ("FAIL" if not result.wasSuccessful() else
                    "INCOMPLETE" if any(value != "PASS" for value in result.outcomes.values())
                    else "PASS")
    counts = {state: sum(row["status"] == state for row in matrix.values())
              for state in ("PASS", "INCOMPLETE", "ADR_REVIEW_REQUIRED", "FAIL")}
    return {
        "suite": "scenarios", "status": status,
        "model_tests_status": tests_status,
        "tests": result.testsRun, "failures": len(result.failures),
        "errors": len(result.errors), "skipped": len(result.skipped),
        "obligation_counts": counts, "obligations": matrix,
        "healthy_live_restore": healthy,
        "runtime": "NOT_TESTED", "universal_proof": False,
        "failure_details": stream.getvalue() if not result.wasSuccessful() else "",
    }


def canonical(value: object) -> str:
    return json.dumps(value, sort_keys=True, separators=(",", ":"), default=str)


def explore(max_depth: int, max_states: int, max_transitions: int) -> dict[str, object]:
    """Enumerate a finite two-row exposure system, crashes, gaps, clock variants.

    Oracle carries only committed row identities and checks independent arithmetic;
    it never influences the transition's input or decision.
    """
    origin = Origin("exploration", "activation", 1)
    initial = trusted_new_dataset(origin, proven_new_empty=True, receipt="bootstrap")
    queue: deque[
        tuple[ExposureState, tuple[Event, ...], int, frozenset[tuple[int, int]], bool]
    ] = deque([(initial, (), 0, frozenset(), False)])
    seen: set[str] = set()
    transitions = 0
    truncated = False
    max_seen_depth = 0
    while queue:
        state, arrived, depth, truth, emptied = queue.popleft()
        consumed = len(arrived)
        key = canonical(
            (
                asdict(state),
                tuple(asdict(row) for row in arrived),
                sorted(truth),
                emptied,
            )
        )
        if key in seen:
            continue
        if len(seen) >= max_states:
            truncated = True
            break
        seen.add(key)
        max_seen_depth = max(max_seen_depth, depth)
        actions: list[tuple[str, Event | None, str]] = []
        if consumed < 2:
            for time in (43140, 43201):
                candidate = Event((101 + consumed, consumed + 1), time)
                for mode in ("full", "pruned", "missing_time", "resource"):
                    actions.append((f"row:{time}:{mode}", candidate, mode))
        if not emptied:
            actions.append(("empty", None, "empty"))
        if arrived and state.covered_cut != arrived[-1].position:
            actions.append(("retry-full-prefix", None, "retry"))
        if depth >= max_depth and actions:
            truncated = True
            continue
        for label, row, mode in sorted(actions, key=lambda action: action[0]):
            if transitions >= max_transitions:
                truncated = True
                break
            name = f"{depth}:{label}"
            next_arrived = (*arrived, row) if row else arrived
            target = (
                next_arrived[-1].position
                if mode == "retry"
                else (row.position if row else state.covered_cut)
            )
            inventory = tuple(
                item
                for item in next_arrived
                if (state.covered_cut or (0, 0)) < item.position <= (target or (0, 0))
            )
            snapshot = SnapshotObservation(
                name,
                origin,
                state.covered_cut,
                target,
                inventory,
                ContinuityReceipt(origin, state.continuity, "RR-AXIOM"),
                "resource_limit" if mode == "resource" else "observed",
            )
            selected = inventory[1:] if mode == "pruned" else inventory
            cycle = CycleInput(
                name,
                origin,
                state.cursor,
                target,
                selected,
                snapshot,
                1000,
                (),
                43231,
                900,
                None if mode == "missing_time" else TimeObservation(2, 8, 1),
                "empty" if mode == "empty" else "advancing",
            )
            next_state, _ = normal_cycle(state, cycle)
            transitions += 1
            committed = mode not in {"pruned", "resource", "empty"}
            next_truth = (
                truth | {item.position for item in inventory} if committed else truth
            )
            if next_state.accounted_rows != len(next_truth):
                raise AssertionError(
                    "independent committed identity/count oracle mismatch"
                )
            if state.state != "known_clear" and next_state.state == "known_clear":
                raise AssertionError("sticky negative was cleared")
            if mode in {"pruned", "resource"} and (
                next_state.highwater != state.highwater
                or next_state.cursor != state.cursor
            ):
                raise AssertionError("unchecked interval advanced H/cursor")
            # One failed read is retried on the next finite attempt, avoiding an
            # infinite arbitrary retry loop while still exploring failure state.
            queue.append(
                (
                    next_state,
                    next_arrived,
                    depth + 1,
                    next_truth,
                    emptied or mode == "empty",
                )
            )
        if transitions >= max_transitions and queue:
            break
    return {
        "suite": "explore",
        "status": "INCOMPLETE" if truncated else "PASS",
        "scope": "finite explored domain only",
        "states": len(seen),
        "transitions": transitions,
        "max_observed_depth": max_seen_depth,
        "bounds": {
            "depth": max_depth,
            "states": max_states,
            "transitions": max_transitions,
        },
        "domain": "two finite actual-row arrivals, full/pruned/resource/clock variants, one empty cycle",
        "universal_proof": False,
        "physical_axioms": "trusted complete RR inventory and clock measurements",
    }


def resource_envelope() -> dict[str, object]:
    cut, _ = fixture_cut()
    envelope = full_seed_envelope(cut.body.manifest.header)
    # A real bounded small serialization stream, distinctly labeled from the
    # logical full projection above. No multi-million-row allocation occurs.
    count, measured = 4096, 0
    largest = 0
    for index in range(1, count + 1):
        encoded = ProofRow((index, index), "2026-11-13T00:00:00.000000Z").encode()
        measured += len(encoded)
        largest = max(largest, len(encoded))
    rss = resource.getrusage(resource.RUSAGE_SELF).ru_maxrss
    return {
        "suite": "resource-envelope",
        "status": "INCOMPLETE",
        "resource_disposition": envelope.disposition,
        "logical_full_seed": asdict(envelope),
        "measured_small_stream": {
            "rows": count,
            "serialized_bytes": measured,
            "largest_row_bytes": largest,
            "peak_rss_raw": rss,
            "rss_unit": "bytes on macOS; KiB on Linux",
        },
        "physical_full_seed": "NOT_TESTED",
        "production_performance": "NOT_TESTED",
        "interpretation": "defined complete event projection exceeds immutable single-file cap; no budget increase or alternate protocol",
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--suite",
        choices=("scenarios", "explore", "resource-envelope"),
        default="scenarios",
    )
    parser.add_argument("--max-depth", type=int, default=12)
    parser.add_argument("--max-states", type=int, default=20000)
    parser.add_argument("--max-transitions", type=int, default=100000)
    args = parser.parse_args()
    limits = (args.max_depth, args.max_states, args.max_transitions)
    if any(value < 1 for value in limits) or any(
        value > cap for value, cap in zip(limits, (12, 20000, 100000))
    ):
        parser.error(
            "bounds must be positive and at most depth12/states20000/transitions100000"
        )
    started = perf_counter()
    if args.suite == "scenarios":
        result = scenarios()
    elif args.suite == "explore":
        result = explore(*limits)
    else:
        result = resource_envelope()
    result["elapsed_seconds"] = round(perf_counter() - started, 6)
    print(json.dumps(result, indent=2, sort_keys=True))
    return 1 if result["status"] == "FAIL" else 0


if __name__ == "__main__":
    raise SystemExit(main())
