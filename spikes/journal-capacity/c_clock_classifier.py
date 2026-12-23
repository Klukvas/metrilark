"""Attempt 3 clock rules fixed before execution. Pure functions; no I/O."""
from __future__ import annotations

from bisect import bisect_left
from typing import Any

SECOND = 1_000_000_000
SAMPLE_PERIOD_NS = 50_000_000
MAX_SAMPLE_PERIOD_NS = 100_000_000
MAX_SAMPLE_GAP_NS = SECOND
MAX_STEP_NS = 50_000_000
REFERENCE_PERIOD_NS = 60 * SECOND
MAX_REFERENCE_GAP_NS = 90 * SECOND
DOMAINS = ("host", "vm_primary", "vm_standby")
NTP_SOURCE = "time.cloudflare.com"
NTP_METHOD = "SNTPv4 UDP/123 four timestamps; originate-correlated, unauthenticated"

FIELDS = {
    "meta": {"type", "domain", "clock", "period_ns", "source", "method"},
    "sample": {"type", "seq", "mono_ns", "realtime_ns", "read_span_ns"},
    "reference": {"type", "kind", "mono_ns", "offset_ns", "rtt_ns", "peer"},
    "error": {"type", "message"},
    "end": {"type", "samples", "clean"},
}


def decision(failures: list[str], incomplete: list[str]) -> dict[str, Any]:
    # An observed breach stays FAIL even when other evidence is missing. Missing
    # evidence alone can never turn into FAIL or PASS.
    return {"status": "FAIL" if failures else "INCOMPLETE" if incomplete else "PASS",
            "failures": failures, "incomplete": incomplete}


def _integer(value: Any) -> bool:
    return type(value) is int


def sample_error_bounds(samples: list[dict[str, Any]], refs: list[dict[str, Any]]) -> list[int]:
    """Conservative per-sample bounds, including cumulative wall-minus-mono drift.

    Bracket each reference by actual samples rather than assuming its local clock
    baseline. Use both neighboring references for samples between references.
    Subtraction of baselines accumulates even arbitrarily small intervening steps.
    """
    if not samples or not refs:
        raise ValueError("sample error bound unavailable")
    ticks = [sample["mono_ns"] for sample in samples]
    if any(b <= a for a, b in zip(ticks, ticks[1:])):
        raise ValueError("sample error bound has unordered samples")
    baselines = []
    for ref in refs:
        tick = ref["mono_ns"]
        if not ticks[0] <= tick <= ticks[-1]:
            raise ValueError("sample error bound reference outside samples")
        index = bisect_left(ticks, tick)
        neighbors = [samples[index]] if ticks[index] == tick else samples[index - 1:index + 1]
        baselines.append([(row["realtime_ns"] - row["mono_ns"], row["read_span_ns"])
                          for row in neighbors])
    ref_ticks = [ref["mono_ns"] for ref in refs]
    if any(b <= a for a, b in zip(ref_ticks, ref_ticks[1:])):
        raise ValueError("sample error bound has unordered references")
    bounds = []
    for sample in samples:
        index = bisect_left(ref_ticks, sample["mono_ns"])
        indices = {max(0, index - 1), min(len(refs) - 1, index)}
        drift = sample["realtime_ns"] - sample["mono_ns"]
        bounds.append(max(abs(refs[n]["offset_ns"]) + (refs[n]["rtt_ns"] + 1) // 2
                          + abs(drift - baseline) + span + sample["read_span_ns"]
                          for n in indices for baseline, span in baselines[n]))
    return bounds


def _monitor(records: list[dict[str, Any]], domain: str,
             received_at_ns: list[int], standby_readback_ns: int) -> dict[str, Any]:
    failures: list[str] = []
    incomplete: list[str] = []
    if not isinstance(records, list) or not records:
        return decision([], [f"{domain}: missing monitor"])
    valid = []
    for record in records:
        if (not isinstance(record, dict) or not isinstance(record.get("type"), str)
                or record["type"] not in FIELDS
                or set(record) != FIELDS[record["type"]]):
            incomplete.append(f"{domain}: unknown/missing field or record")
            continue
        valid.append(record)
    metas = [r for r in valid if r["type"] == "meta"]
    ends = [r for r in valid if r["type"] == "end"]
    samples = [r for r in valid if r["type"] == "sample"]
    refs = [r for r in valid if r["type"] == "reference"]
    expected_meta = {"type": "meta", "domain": domain,
                     "clock": metas[0]["clock"] if metas else None,
                     "period_ns": SAMPLE_PERIOD_NS, "source": NTP_SOURCE,
                     "method": NTP_METHOD}
    if (len(metas) != 1 or metas[0] != expected_meta
            or metas[0]["clock"] not in (("CLOCK_MONOTONIC_RAW", "CLOCK_MONOTONIC", "time.monotonic_ns")
                                        if domain == "host" else ("CLOCK_MONOTONIC_RAW", "CLOCK_MONOTONIC"))
            or records[0] != metas[0]):
        incomplete.append(f"{domain}: invalid metadata")
    if (len(ends) != 1 or ends[0]["clean"] is not True
            or type(ends[0]["samples"]) is not int
            or ends[0] != {"type": "end", "samples": len(samples), "clean": True}
            or records[-1] != ends[0]):
        incomplete.append(f"{domain}: missing clean monitor exit")
    if any(r["type"] == "error" for r in valid):
        incomplete.append(f"{domain}: monitor/reference failure")
    if len(samples) < 2:
        incomplete.append(f"{domain}: insufficient samples")
    numeric_samples = []
    for index, sample in enumerate(samples):
        if (not all(_integer(sample[key]) for key in
                    ("seq", "mono_ns", "realtime_ns", "read_span_ns"))):
            incomplete.append(f"{domain}: invalid sample value")
            continue
        if (sample["seq"] != index or sample["read_span_ns"] < 0
                or sample["read_span_ns"] > MAX_SAMPLE_PERIOD_NS):
            incomplete.append(f"{domain}: invalid sample/sequence")
        numeric_samples.append(sample)
    samples = numeric_samples
    for before, sample in zip(samples, samples[1:]):
        gap = sample["mono_ns"] - before["mono_ns"]
        if gap <= 0 or gap > MAX_SAMPLE_GAP_NS:
            incomplete.append(f"{domain}: sample gap/order")
        elif gap > MAX_SAMPLE_PERIOD_NS:
            # No missing scheduled samples are accepted, even below 1 s.
            incomplete.append(f"{domain}: sampling cadence exceeds100ms")
        step = ((sample["realtime_ns"] - sample["mono_ns"])
                - (before["realtime_ns"] - before["mono_ns"]))
        if abs(step) > MAX_STEP_NS:
            failures.append(f"{domain}: realtime-minus-monotonic step exceeds50ms")
    kinds = [r["kind"] for r in refs]
    references_complete = (len(refs) >= 2 and kinds[0] == "start" and kinds[-1] == "end")
    if (not references_complete
            or kinds.count("start") != 1 or kinds.count("end") != 1
            or any(kind != "periodic" for kind in kinds[1:-1])):
        incomplete.append(f"{domain}: missing/invalid start/end reference")
    numeric_refs = []
    for ref in refs:
        if (not all(_integer(ref[key]) for key in ("mono_ns", "offset_ns", "rtt_ns"))
                or ref["rtt_ns"] < 0 or not isinstance(ref["peer"], str)
                or not ref["peer"]):
            incomplete.append(f"{domain}: invalid reference")
            continue
        numeric_refs.append(ref)
        if 2 * abs(ref["offset_ns"]) + ref["rtt_ns"] > 2 * SECOND:
            failures.append(f"{domain}: abs(offset)+RTT/2 exceeds1s")
    references_complete = references_complete and len(numeric_refs) == len(refs)
    refs = numeric_refs
    for index, ref in enumerate(refs):
        if index and not 0 < ref["mono_ns"] - refs[index - 1]["mono_ns"] <= MAX_REFERENCE_GAP_NS:
            incomplete.append(f"{domain}: reference gap/order exceeds90s")
    bounds = []
    try:
        bounds = sample_error_bounds(samples, refs)
        if any(bound > SECOND for bound in bounds):
            failures.append(f"{domain}: sample error bound exceeds1s")
    except (ValueError, IndexError):
        incomplete.append(f"{domain}: sample error bound unavailable")
    coverage: list[int] = []
    if samples and references_complete:
        if not (samples[0]["mono_ns"] <= refs[0]["mono_ns"]
                <= refs[-1]["mono_ns"] <= samples[-1]["mono_ns"]):
            incomplete.append(f"{domain}: references outside sampling")
        # SNTP offset is reference minus local, so ADD it to local wall UTC.
        # Latest possible start and earliest possible end must enclose the
        # earliest/latest possible host anchors on the same reference UTC axis.
        for ref, sign in ((refs[0], 1), (refs[-1], -1)):
            nearest = min(samples, key=lambda sample: abs(sample["mono_ns"] - ref["mono_ns"]))
            local = nearest["realtime_ns"] + ref["mono_ns"] - nearest["mono_ns"]
            uncertainty = (ref["rtt_ns"] + 1) // 2 + nearest["read_span_ns"]
            coverage.append(local + ref["offset_ns"] + sign * uncertainty)
    gaps = [right["mono_ns"] - left["mono_ns"] for left, right in zip(samples, samples[1:])]
    steps = [abs((right["realtime_ns"] - right["mono_ns"])
                 - (left["realtime_ns"] - left["mono_ns"]))
             for left, right in zip(samples, samples[1:])]
    return {**decision(failures, incomplete), "samples": len(samples),
            "max_sample_gap_ns": max(gaps, default=0), "max_abs_step_ns": max(steps, default=0),
            "max_sample_error_bound_ns": max(bounds, default=None),
            "reference_points": refs, "reference_coverage_utc_ns": coverage,
            "max_offset_error_bound_ns": max(((2 * abs(r["offset_ns"]) + r["rtt_ns"] + 1) // 2
                                               for r in refs), default=None)}


def classify_clocks(monitors: dict[str, list[dict[str, Any]]],
                    received_at_ns: list[int], standby_readback_ns: int) -> dict[str, Any]:
    """Unknown shapes/values are INCOMPLETE, never an exception or a permissive PASS."""
    if not isinstance(monitors, dict):
        return decision([], ["unknown/missing clock input"])
    problems = []
    if set(monitors) != set(DOMAINS):
        problems.append("unknown/missing monitor domain")
    if (not isinstance(received_at_ns, list) or not received_at_ns
            or not all(_integer(value) for value in received_at_ns)):
        problems.append("unknown/missing received_at")
        received_at_ns = ([v for v in received_at_ns if _integer(v)]
                          if isinstance(received_at_ns, list) else [])
    if not _integer(standby_readback_ns):
        problems.append("invalid standby readback time")
        standby_readback_ns = 0
    nodes = {}
    for domain in DOMAINS:
        try:
            nodes[domain] = _monitor(monitors.get(domain, []), domain, received_at_ns, standby_readback_ns)
        except (TypeError, ValueError, KeyError, IndexError, OverflowError):
            nodes[domain] = decision([], [f"{domain}: unexpected clock evidence"])
    if any(value > standby_readback_ns for value in received_at_ns):
        problems.append("impossible received_at after standby readback")
    host_refs = nodes["host"].get("reference_points", [])
    if host_refs and received_at_ns and _integer(standby_readback_ns):
        # Host event anchors are local host wall timestamps. Use the entire
        # observed host offset envelope instead of comparing uncorrected clocks.
        lower = min(ref["offset_ns"] - (ref["rtt_ns"] + 1) // 2 for ref in host_refs)
        upper = max(ref["offset_ns"] + (ref["rtt_ns"] + 1) // 2 for ref in host_refs)
        for domain, node in nodes.items():
            coverage = node.get("reference_coverage_utc_ns", [])
            if len(coverage) != 2:
                continue
            if any(not (coverage[0] < value + lower and value + upper < coverage[1])
                   for value in received_at_ns):
                node["failures"].append(f"{domain}: received_at outside conservative UTC coverage")
            if not coverage[0] < standby_readback_ns + lower <= standby_readback_ns + upper < coverage[1]:
                node["incomplete"].append(f"{domain}: monitor did not cover standby readback")
    else:
        problems.append("host UTC anchor correction unavailable")
    return {**decision([p for node in nodes.values() for p in node["failures"]],
                       problems + [p for node in nodes.values() for p in node["incomplete"]]),
            "nodes": {domain: {**node, **decision(node["failures"], node["incomplete"])}
                      for domain, node in nodes.items()}}
