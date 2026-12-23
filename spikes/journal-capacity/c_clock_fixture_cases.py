"""Synthetic fixtures for the immutable classifier; never reads real clocks."""
from __future__ import annotations

from copy import deepcopy
from typing import Any

import c_clock_classifier as clocks

BASE = 1_700_000_000 * clocks.SECOND


def series(domain: str) -> list[dict[str, Any]]:
    samples = [{"type": "sample", "seq": n, "mono_ns": n * 50_000_000,
                "realtime_ns": BASE + n * 50_000_000, "read_span_ns": 1000} for n in range(121)]
    references = [{"type": "reference", "kind": kind, "mono_ns": tick,
                   "offset_ns": 0, "rtt_ns": 2_000_000, "peer": "192.0.2.1"}
                  for kind, tick in (("start", 10_000_000), ("end", 5_990_000_000))]
    return [{"type": "meta", "domain": domain, "clock": "time.monotonic_ns" if domain == "host" else "CLOCK_MONOTONIC_RAW",
             "period_ns": clocks.SAMPLE_PERIOD_NS, "source": clocks.NTP_SOURCE, "method": clocks.NTP_METHOD},
            *sorted(samples + references, key=lambda row: row["mono_ns"]),
            {"type": "end", "samples": len(samples), "clean": True}]


def cases() -> dict[str, dict[str, Any]]:
    clean = {domain: series(domain) for domain in clocks.DOMAINS}
    jumped = {domain: [{**row, "realtime_ns": row["realtime_ns"] + 3 * clocks.SECOND}
                       if row["type"] == "sample" and row["seq"] >= 60 else row for row in rows]
              for domain, rows in clean.items()}
    unchanged = deepcopy(jumped)
    for domain in ("vm_primary", "vm_standby"):
        sample = next(row for row in unchanged[domain] if row.get("seq") == 60)
        sample["mono_ns"] -= 50_000_000
    frozen = deepcopy(clean)
    for domain, rows in frozen.items():
        # The sampler is suspended for three real seconds with no intervening
        # records. Host mach ticks and both VM monotonic clocks freeze. The
        # first wake read brackets a 3s wall jump within a single 50ms tick.
        for row in rows:
            if row["type"] == "sample" and row["seq"] >= 80:
                row["realtime_ns"] += 3 * clocks.SECOND
        for row in rows:
            if row["type"] == "reference" and row["kind"] == "end":
                row["offset_ns"] = -3 * clocks.SECOND
    # During sleep no ticks/samples advance; first wake sample is one normal
    # 50ms monotonic tick later while REALTIME advances by three seconds.
    return {
        "clean": {"monitors": clean, "expected": "PASS"},
        "injected_jump": {"monitors": {**clean, "vm_primary": jumped["vm_primary"]}, "expected": "FAIL"},
        "missing_samples": {"monitors": {**clean, "vm_standby": [row for row in clean["vm_standby"] if row.get("seq") not in (60, 61)]}, "expected": "INCOMPLETE"},
        "missing_monitor": {"monitors": {**clean, "vm_standby": []}, "expected": "INCOMPLETE"},
        "macos_host_sleep_vm_small_monotonic": {"monitors": jumped, "expected": "FAIL"},
        "macos_host_sleep_vm_unchanged_monotonic": {"monitors": unchanged, "expected": "FAIL"},
        "macos_host_sleep_monotonic_freezes": {"monitors": frozen, "expected": "FAIL"},
    }


def results() -> dict[str, Any]:
    output = {}
    for name, fixture in cases().items():
        actual = clocks.classify_clocks(fixture["monitors"], [BASE + clocks.SECOND], BASE + 5 * clocks.SECOND)
        output[name] = {"expected": fixture["expected"], "actual": actual["status"],
                        "unexpected_pass": fixture["expected"] != "PASS" and actual["status"] == "PASS",
                        "classification": actual}
    return {"evidence": False, "type": "SYNTHETIC_NOT_STAGE1_EVIDENCE", "cases": output,
            "owner_question": "Classifier returned unexpected PASS: owner decision required; do not change classifier"
            if any(case["unexpected_pass"] for case in output.values()) else None}
