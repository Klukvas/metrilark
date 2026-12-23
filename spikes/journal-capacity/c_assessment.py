"""Authoritative read-only assessment; endpoint facts never become clock continuity."""
from __future__ import annotations

import json
from typing import Any

from c_runtime import MINUTE, OUTPUT, save
from runtime import ROOT, digest


def assess() -> dict[str, Any]:
    def read(name: str) -> dict[str, Any]:
        return json.loads((OUTPUT / (name + ".json")).read_text())

    native = read("physical-summary")
    outer = read("physical-final-validation")
    clock = read("clock-coverage-assessment")
    platform = read("clock-platform-inspection")
    primary_end = native["round"]["round_end_us"]
    standby_canary_end = next(node["observed_monotonic_us"] for node in native["canary_after"] if node["node"] == "standby")
    standby_full_readback_us = max(standby_canary_end, native["standby"]["confirmed_us"]) - primary_end
    # The v1 observer applied the1min term to later log collection. The normative
    #1min term covers standby replay/file/canary readback; logs share short3/global25.
    # Preserve its FAIL byte-for-byte, and reassess phases using its original clocks.
    short_wall = outer["all_short_work_wall_upper_us"]
    verification_end = outer["verification_end_monotonic_us"]
    original_deadline = native["round"]["persisted"]["deadline_us"]
    finite_checks = {
        "native_finite_facts": native["status"] == "PASS",
        "primary_readback": native["primary"]["decision"]["status"] == "PASS",
        "standby_readback": native["standby"]["decision"]["status"] == "PASS",
        "all_three_negative_controls_fail": all(row["status"] == "FAIL" for row in native["negative_controls"].values()),
        "all_short_work_wall_upper_le3min": short_wall <= 3 * MINUTE,
        "all_verification_inside_original_global25": verification_end <= original_deadline,
        "standby_full_file_canary_readback_le1min": standby_full_readback_us <= MINUTE,
        "clean_truncate_remove_logs": all(row["returncode"] == 0 and not row["warnings"] for row in outer["server_logs"].values()),
    }
    failures = [name for name, passed in finite_checks.items() if not passed]
    clock_proven = clock.get("status") == "PASS" and platform.get("status") == "PASS"
    if not clock_proven:
        failures.append("CLOCK_CONTINUITY_NOT_PROVEN: no justified bound for unsampled host/node clock evolution")
    result = {"status": "ADR_REVIEW_REQUIRED" if not clock_proven else "FAIL" if failures else "PASS",
              "authoritative": True, "clock_continuity_proven": clock_proven,
              "timed_load_allowed": not failures, "failures": failures,
              "native_finite_fact_checks": finite_checks,
              "timing": {"original_start_us": native["round"]["persisted"]["start_us"],
                         "original_primary_round_end_us": primary_end,
                         "original_global_deadline_us": original_deadline,
                         "all_verification_end_us": verification_end,
                         "all_short_wall_upper_us": short_wall,
                         "standby_file_canary_confirmation_us": standby_full_readback_us,
                         "phase_rule": "logs are shared short3/global25; standby replay/file/canary readback is separate1min; no deadline moved"},
              "clock_platform_inspection": platform["code"],
              "historical_inner_pass_scope": "only finite native facts; not accepted physical lifecycle or capacity PASS",
              "historical_outer_fail_scope": "preserved v1 overconservative phase classification charged log collection to standby1min; v2 fixes phase accounting without erasing the continuous-clock blocker",
              "source_sha256": digest(ROOT / "c_assessment.py"),
              "evidence_sha256": {name: digest(OUTPUT / (name + ".json")) for name in
                                  ("physical-summary", "physical-final-validation", "clock-coverage-assessment", "clock-platform-inspection")}}
    save("physical-assessment-v2", result)
    return result


if __name__ == "__main__":
    print(json.dumps(assess(), indent=2))
