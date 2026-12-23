"""Predeclared B profiles; preserve failures, repeat borderline cases only."""

from __future__ import annotations

import json
import subprocess
import time
from typing import Any
from runtime import ROOT, docker, save, sync_ready
from preserve import preserve_before_write

URL = "postgres://ingest_writer@127.0.0.1:26432/journal?sslmode=disable"


def one(
    topology: str, batch: int, seconds: int, run_id: int, phase: str
) -> dict[str, Any]:
    sync_ready()
    path = ROOT / "evidence" / f"benchmark-{topology}-b{batch}-{phase}.json"
    error_path = path.with_suffix(".stderr.txt")
    preserve_before_write((path, error_path), ROOT / "evidence/strict-freeze.json")
    started = time.monotonic()
    with path.open("w") as output, error_path.open("w") as error:
        process = subprocess.Popen(
            [
                str(ROOT / "target/release/journal-spike"),
                "benchmark",
                URL,
                str(batch),
                str(seconds),
                str(run_id),
            ],
            stdout=output,
            stderr=error,
        )
        while process.poll() is None:
            if time.monotonic() - started > seconds + 180:
                process.terminate()
                process.wait(timeout=10)
                raise TimeoutError(
                    f"benchmark exceeded bounded drain; preserve {path.name}"
                )
            time.sleep(1)
            if int(time.monotonic() - started) % 30 == 0:
                print(
                    f"phase=benchmark topology={topology} batch={batch} {phase} elapsed={time.monotonic() - started:.0f}s",
                    flush=True,
                )
        assert process.returncode == 0, error_path.read_text()
    result = json.loads(path.read_text())
    result = {
        **result,
        "run_id": run_id,
        "topology": topology,
        "phase": phase,
        "driver": "SQLx0.9.0 Tokio1.54.1 Rust1.99.1 release",
        "version": "180006",
    }
    path.write_text(json.dumps(result, indent=2) + "\n")
    return result


def classify(result: dict[str, Any]) -> dict[str, Any]:
    lookup = result["stages"]["lookup_ms"]["p95"]
    total = result["stages"]["scheduled_to_result_ms"]["p95"]
    lost = result["scheduled_events"] != result["completed_events"]
    backlogs = [
        max(0, item["offered_events"] - item["completed_events"])
        for item in result["backlog_samples"]
    ]
    queue_growth = max(0, backlogs[-1] - backlogs[0])
    windows = result["third_window_total_ms"]
    variation = (
        windows[-1]["p95"] > windows[0]["p95"] * 1.25
        and windows[-1]["p95"] - windows[0]["p95"] > 5
    )
    hard_failure = lookup > 20 or total > 200 or bool(result["errors"]) or lost
    borderline = (16 <= lookup <= 20) or (160 <= total <= 200)
    unstable = queue_growth > 1000 or variation
    return {
        "lookup_p95_ms": lookup,
        "total_p95_ms": total,
        "queue_growth_events": queue_growth,
        "material_window_variation": variation,
        "outcome": "CONTRADICTED" if hard_failure or unstable else "PASS",
        "hard_failure": hard_failure,
        "repeat_affected": not hard_failure and (borderline or unstable),
        "lost_arrivals": lost,
        "offered_eps": 1000,
        "all_event_results_per_offered_window": result["completed_events"]
        / result["seconds"],
        "successful_events": result["successful_events"],
        "failed_events": result["completed_events"] - result["successful_events"],
        "achieved_eps_including_drain": result["achieved_eps_including_drain"],
    }


def run(topology: str) -> dict[str, Any]:
    print(f"phase=benchmark START topology={topology}", flush=True)
    before = {
        "docker_stats": docker("stats", "--no-stream", "--format", "{{json .}}"),
        "docker_info": docker("info", "--format", "{{json .}}"),
        "host_load": subprocess.check_output(["uptime"], text=True).strip(),
    }
    profiles = []
    for index, (batch, seconds) in enumerate(((1, 60), (10, 60), (100, 300))):
        one(
            topology,
            batch,
            60,
            10_000 + index + (100 if topology == "4h" else 0),
            "warmup",
        )
        measured = one(
            topology,
            batch,
            seconds,
            20_000 + index + (100 if topology == "4h" else 0),
            "measured",
        )
        classification = classify(measured)
        print(
            f"phase=benchmark RESULT {topology} b{batch} {classification}", flush=True
        )
        repeats = []
        if classification["repeat_affected"]:
            for repetition in range(3):
                repeated = one(
                    topology,
                    batch,
                    300,
                    30_000 + index * 10 + repetition + (100 if topology == "4h" else 0),
                    f"repeat{repetition + 1}",
                )
                repeats.append(classify(repeated))
        profiles.append(
            {"batch": batch, "measured": classification, "repeats": repeats}
        )
    after = {
        "docker_stats": docker("stats", "--no-stream", "--format", "{{json .}}"),
        "host_load": subprocess.check_output(["uptime"], text=True).strip(),
    }
    summary = {
        "run_id": time.time_ns(),
        "version": "180006",
        "topology": topology,
        "before": before,
        "after": after,
        "profiles": profiles,
        "outcome": "PASS"
        if all(
            p["measured"]["outcome"] == "PASS"
            and all(r["outcome"] == "PASS" for r in p["repeats"])
            for p in profiles
        )
        else "CONTRADICTED",
    }
    save(f"benchmark-{topology}-summary", summary)
    print(
        f"phase=benchmark FINISH topology={topology} outcome={summary['outcome']}",
        flush=True,
    )
    return summary


if __name__ == "__main__":
    import sys

    run(sys.argv[1] if len(sys.argv) > 1 else "hourly")
