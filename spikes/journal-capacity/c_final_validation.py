"""Independent immediate supervisor charges ALL native verification to original deadlines."""
from __future__ import annotations

from datetime import datetime, timezone
import json
import re
import subprocess
import time
from typing import Any

from c_runtime import MINUTE, OUTPUT, now, save
from runtime import ROOT, digest, owned


def validate() -> dict[str, Any]:
    physical = json.loads((OUTPUT / "physical-summary.json").read_text())
    if physical["status"] != "PASS":
        value = {"status": "ADR_REVIEW_REQUIRED", "failures": ["native physical stage is not PASS"],
                 "native_status": physical["status"]}
        save("physical-final-validation", value)
        return value
    logs = {}
    failures = []
    raw = OUTPUT / "raw"
    raw.mkdir(exist_ok=True)
    since = json.loads((OUTPUT / "start.json").read_text())["sync"]["utc_us"]
    since_text = datetime.fromtimestamp(since / 1e6, timezone.utc).isoformat()
    warning_pattern = re.compile(r"(?:WARNING|ERROR|FATAL).*\b(?:truncate|truncating|remove|removing|unlink|unlinking)\b", re.I)
    for node in ("primary", "standby"):
        captured = subprocess.run(["docker", "logs", "--since", since_text, owned(node)],
                                capture_output=True, text=True, timeout=10)
        body = captured.stdout + captured.stderr
        path = raw / (node + "-server.log")
        with path.open("x") as target:
            target.write(body)
        warnings = [line for line in body.splitlines() if warning_pattern.search(line)]
        logs[node] = {"returncode": captured.returncode, "warnings": warnings,
                      "path": str(path.relative_to(ROOT)), "sha256": digest(path), "since_utc": since_text}
        if captured.returncode or warnings:
            failures.append("server truncate/remove logs not clean: " + node)
    ended = now()
    state = physical["round"]["persisted"]
    original_start = state["start_us"]
    original_round_end = physical["round"]["round_end_us"]
    global_deadline = state["deadline_us"]
    # A conservative upper bound counts every wall-clock microsecond, including waits,
    # all catalog probes, subprocess restart, forward DDL, scans, clocks, logs and handoff.
    all_short_work_upper = ended - original_start
    standby_full_confirmation = ended - original_round_end
    if global_deadline != original_start + 25 * MINUTE or ended > global_deadline:
        failures.append("original global25min deadline missed/renewed")
    if all_short_work_upper > 3 * MINUTE:
        failures.append("all verification short-work upper bound exceeds3min")
    if standby_full_confirmation > MINUTE:
        failures.append("full standby canary/log/clock confirmation exceeds1min from original primary round completion")
    scheduler = physical["scheduler"]
    actual_bound = (60 + 1 + scheduler["dispatch_delay_us"] / MINUTE
                    + (original_round_end - original_start) / MINUTE
                    + standby_full_confirmation / MINUTE + 1)
    if actual_bound >= 90:
        failures.append("actual full healthy bound not belowW+90min")
    result = {"status": "FAIL" if failures else "PASS", "failures": failures,
              "verification_end_monotonic_us": ended, "original_round_start_us": original_start,
              "original_primary_round_end_us": original_round_end, "original_global_deadline_us": global_deadline,
              "all_short_work_wall_upper_us": all_short_work_upper,
              "full_standby_confirmation_us": standby_full_confirmation,
              "actual_full_healthy_bound_minutes_beyond_W": actual_bound,
              "normative_terms_minutes": {"width": 60, "guard": 1, "dispatch": 1, "round": 25, "standby": 1, "clock_reserve": 1},
              "server_logs": logs,
              "scope": "original round/deadlines never moved; ALL post-DROP scans/clock/log verification charged; post-physical full-seed integrity hash is separate external validation"}
    save("physical-final-validation", result)
    return result


def watch() -> None:
    files = sorted((OUTPUT / "canary-preparation").glob("*.json"))
    original_preparation = json.loads(files[0].read_text())["observed_us"]
    deadline = original_preparation + 32 * MINUTE
    save("physical-supervisor-source", {"source": __file__, "sha256": digest(ROOT / "c_final_validation.py"),
                                       "original_preparation_us": original_preparation,
                                       "original_preparation32_deadline_us": deadline,
                                       "note": "loaded native attempt has stricter20min preparation cap; no automatic new32min lease"})
    while not (OUTPUT / "physical-summary.json").exists():
        if now() > deadline + 25 * MINUTE + MINUTE:
            raise TimeoutError("physical supervisor deadline exhausted without native outcome")
        time.sleep(0.05)
    print("FINAL_PHYSICAL", json.dumps(validate()), flush=True)


if __name__ == "__main__":
    watch()
