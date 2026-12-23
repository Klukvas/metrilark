"""Emit the bounded negative preflight as JSON; exit 0 means it ran, not PASS."""

import json
import sys
from dataclasses import asdict

from retention import CASES, hourly_snapshot_witness


def result() -> dict[str, object]:
    return {
        "ticket": "2-08",
        "resource_profile": "MODEL_LIGHT",
        "verdict": "ADR_REVIEW_REQUIRED",
        "admitted_candidates": 0,
        "basis": "integer_microsecond_counterexamples_and_council_stop",
        "retention_cases": [
            {
                **asdict(case),
                **asdict(case.bounds),
                "ideal_drop_feasible": case.bounds.is_feasible,
            }
            for case in CASES
        ],
        "hourly_allowed_schedule_witness": asdict(hourly_snapshot_witness()),
        "allocator_eligibility_restore_model": "NOT_RUN",
        "R2-R7_vectors": "NOT_COMPLETED",
        "sql_candidate": "NONE_ADMITTED",
        "freeze": "NOT_RUN",
        "diagnostic": "NOT_RUN",
        "performance": "NOT_RUN",
        "2-01": "CLOSED",
        "runtime_physical_proof": False,
        "full_2-08_pass": False,
    }


if __name__ == "__main__":
    json.dump(result(), sys.stdout, indent=2, sort_keys=True)
    sys.stdout.write("\n")
