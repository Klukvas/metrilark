"""Focused evidence predicates; missing facts are invalid, never implicitly PASS."""

from __future__ import annotations
from typing import Any


def evaluate(identifier: str, data: dict[str, Any]) -> bool:
    if identifier.startswith("DDL_"):
        cases = data["cases"]
        names = [case["operation"] for case in cases]
        expected = (
            {"create_partition", "ordinary_detach", "attach"}
            if identifier == "DDL_ARRIVING_INSERT"
            else {
                "create_partition",
                "standalone_create",
                "attach",
                "detach",
                "detach_concurrent",
            }
        )
        assert len(names) == len(expected) and set(names) == expected
        if identifier != "DDL_ARRIVING_INSERT":
            assert all(
                case["writer_locks"]
                and case["precondition_writer_pid"] > 1
                and 0 <= case["seconds"]
                for case in cases
            )
        if identifier == "DDL_ARRIVING_INSERT":
            return len(cases) == 3 and all(
                case["precondition"]
                and not case["insert_result"]["errors"]
                and case["insert_seconds"] < 1.5
                for case in cases
            )
        if identifier == "DDL_CREATE":
            case = next(
                case for case in cases if case["operation"] == "create_partition"
            )
            return (
                case["first"]["errors"][0]["C"] == "55P03"
                and case["seconds"] < 1.5
                and not case["retry"]["errors"]
            )
        if identifier == "DDL_ATTACH":
            return all(
                not case["first"]["errors"]
                for case in cases
                if case["operation"] in ("standalone_create", "attach")
            )
        return all(
            (not case["first"]["errors"])
            or (case["seconds"] < 1.5 and not case["retry"]["errors"])
            for case in cases
            if case["operation"] in ("detach", "detach_concurrent")
        )
    if identifier == "DETACH_PHASE2":
        horizons = [int(sample[0][0]) for sample in data["horizon_samples"]]
        return (
            data["reader_touched"]
            and data["pending_observed"]
            and data["phase2_state"][0][1] is None
            and horizons[-1] > horizons[0]
        )
    if identifier == "DETACH_FINALIZE":
        return (
            data["pending_after_interrupt"] == [["true"]]
            and data["interrupt"]["errors"][0]["C"] == "57014"
            and not data["finalize"]["errors"]
            and data["data_after"] == [["0", "intact"]]
        )
    raise KeyError(identifier)
