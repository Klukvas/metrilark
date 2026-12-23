"""Publish sanitized machine metadata; exact originals remain ignored until acceptance."""

from __future__ import annotations

import hashlib
import json
from typing import Any
from machine import info, stats
from runtime import ROOT, save


def digest(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def run() -> dict[str, Any]:
    private = ROOT / ".private-evidence"
    private.mkdir(exist_ok=True)
    records = []
    for name in ("seed", "benchmark-hourly-summary"):
        path = ROOT / "evidence" / f"{name}.json"
        if not path.exists():
            continue
        raw = path.read_bytes()
        value = json.loads(raw)
        raw_info = (
            value.get("docker_info")
            if name == "seed"
            else value["before"]["docker_info"]
        )
        if not isinstance(raw_info, str):
            continue
        original = private / f"{name}-{digest(raw)[:16]}.original.json"
        if original.exists():
            assert original.read_bytes() == raw
        else:
            original.write_bytes(raw)
        value = json.loads(raw)
        changes = []
        if name == "seed":
            value["docker_info"] = info(value["docker_info"])
            value["docker_stats"] = stats(value["docker_stats"])
            changes = ["/docker_info", "/docker_stats"]
        else:
            value["before"]["docker_info"] = info(value["before"]["docker_info"])
            value["before"]["docker_stats"] = stats(value["before"]["docker_stats"])
            value["after"]["docker_stats"] = stats(value["after"]["docker_stats"])
            changes = [
                "/before/docker_info",
                "/before/docker_stats",
                "/after/docker_stats",
            ]
        path.write_text(json.dumps(value, indent=2) + "\n")
        records.append(
            {
                "artifact": str(path.relative_to(ROOT)),
                "original_ignored": str(original.relative_to(ROOT)),
                "original_sha256": digest(raw),
                "published_sha256": digest(path.read_bytes()),
                "changed_json_pointers": changes,
                "scope": "machine metadata only; numerical latency/results/counters/times unchanged",
            }
        )
    summary_path = ROOT / "evidence/benchmark-hourly-summary.json"
    if not summary_path.exists():
        return {"version": "180006", "artifacts": records, "outcome": "PASS"}
    summary = json.loads(summary_path.read_text())
    normalized = []
    for profile in summary["profiles"]:
        batch = profile["batch"]
        path = ROOT / "evidence" / f"benchmark-hourly-b{batch}-measured.json"
        raw = json.loads(path.read_text())
        normalized.append(
            {
                "batch": batch,
                "source_raw_sha256": digest(path.read_bytes()),
                "scheduled_events": raw["scheduled_events"],
                "result_events": raw["completed_events"],
                "successful_events": raw["successful_events"],
                "failed_events": raw["completed_events"] - raw["successful_events"],
                "offered_eps": 1000,
                "successful_eps_including_drain": raw["achieved_eps_including_drain"],
                "original_achieved_eps_measurement_window_actually": "all result events divided by offered window, including failures and drain; NOT successfulEPS",
                "original_lookup_p95_ms": raw["stages"]["lookup_ms"]["p95"],
                "lookup_note": "includes zero for not-executed stages on failed requests; lower-bound adverse evidence when errors present",
            }
        )
    save(
        "diagnostic-normalized",
        {
            "version": "180006",
            "profiles": normalized,
            "scope": "derived correction only; originals and numerical samples retained",
        },
    )
    return {"version": "180006", "artifacts": records, "outcome": "PASS"}


if __name__ == "__main__":
    result = run()
    save("redactions", result)
    print("machine metadata sanitized; numerical samples unchanged", flush=True)
