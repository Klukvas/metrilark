"""Exit0 PASS, exit2 complete-but-refuted ADR, exit1 incomplete/invalid evidence."""

from __future__ import annotations

import json
import argparse
import sys
from typing import Any
from checks import evaluate
from benchmark_acceptance import evaluate_profile
from manifest import REQUIREMENTS, manifest
from runtime import ROOT, save


def validate_one(identifier: str, data: dict[str, Any]) -> str:
    supported = (
        "sqlx 0.9.0 / tokio 1.54.1 / PostgreSQL 180006"
        if identifier.startswith("SQLX_")
        else "180006"
    )
    if data.get("version") != supported:
        raise ValueError(f"{identifier}: exact supported version required")
    if type(data.get("run_id")) is not int or data["run_id"] <= 0:
        raise ValueError(f"{identifier}: positive integer run_id required")
    if "outcome" in data and data["outcome"] not in ("PASS", "CONTRADICTED"):
        raise ValueError(f"{identifier}: unsupported aggregate outcome")
    return "PASS" if evaluate(identifier, data) else "CONTRADICTED"


def run() -> dict[str, Any]:
    identifiers = [item.identifier for item in REQUIREMENTS]
    assert len(identifiers) == len(set(identifiers))
    results = []
    for requirement in REQUIREMENTS:
        artifact = ROOT / "evidence" / f"{requirement.artifact}.json"
        try:
            data = json.loads(artifact.read_text())
            outcome = validate_one(requirement.identifier, data)
            if requirement.identifier.startswith(("BENCH_BATCH", "BENCH_4H_BATCH")):
                outcome = (
                    "PASS"
                    if evaluate_profile(requirement.identifier, data, ROOT / "evidence")
                    else "CONTRADICTED"
                )
            results.append(
                {
                    **vars(requirement),
                    "path": str(artifact.relative_to(ROOT)),
                    "run_id": data["run_id"],
                    "outcome": outcome,
                    "predicate_checked": True,
                }
            )
        except (
            OSError,
            ValueError,
            AssertionError,
            KeyError,
            StopIteration,
            TypeError,
            IndexError,
        ) as error:
            results.append(
                {
                    **vars(requirement),
                    "outcome": "INVALID",
                    "error": str(error),
                    "predicate_checked": False,
                }
            )
    invalid = [result for result in results if result["outcome"] == "INVALID"]
    contradicted = [result for result in results if result["outcome"] == "CONTRADICTED"]
    coverage_gaps = [
        {
            "promise": "actual downstream restore/dedup with accepted identity",
            "status": "NOT_TESTED",
            "owner": "3-07",
            "basis": "ADR-0001 promise is broader than fake policy; prototype only",
        }
    ]
    return {
        "coverage_gaps": coverage_gaps,
        "requirements": results,
        "manifest_count": len(REQUIREMENTS),
        "harness_success": not invalid,
        "invalid_ids": [item["identifier"] for item in invalid],
        "contradicted_ids": [item["identifier"] for item in contradicted],
        "gate": "INCOMPLETE"
        if invalid
        else ("ADR_REVIEW_REQUIRED" if contradicted or coverage_gaps else "PASS"),
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--check", action="store_true", help="read-only validation, no artifact writes"
    )
    arguments = parser.parse_args(argv)
    result = run()
    if not arguments.check:
        save("validation", result)
        (ROOT / "requirements.json").write_text(json.dumps(manifest(), indent=2) + "\n")
    print(json.dumps(result, indent=2), flush=True)
    return {"INCOMPLETE": 1, "ADR_REVIEW_REQUIRED": 2, "PASS": 0}[result["gate"]]


if __name__ == "__main__":
    sys.exit(main())
