"""The k6 container: how the runner starts it, how many VUs it may hold, and what it reads of it."""
from __future__ import annotations

import json
import math
import re
import urllib.parse
from collections.abc import Mapping, Sequence
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
CONTAINER_LABEL = "metrilark.load.run"
# The generator's memory ceiling, swap included. Above it only the generator dies, not the stand in
# the same 10 GiB Docker VM, and the run ends INVALID (stand_health.generator_died).
K6_MEMORY_MIB = 1536
K6_MEMORY = f"{K6_MEMORY_MIB}m"
# What k6 holds whatever the VU count: the runtime, the shape shared between VUs (k6/lib.js
# sharedShape, a few MiB) and the Trend samples it keeps for its summary, ≈ 8 metrics × 8 B per
# request: ≈ 195 MB for abuse_5000's 3 million requests, the largest profile.
K6_BASE_MIB = 512
# Upper estimate of one VU once the shape is shared (2026-12-22, from the code, not measured). Replace it
# with the figure of the first live run: facts.json generator_memory_peak_mib over the VUs used.
VU_BUDGET_MIB = 3
# VUs started before the run: the expected concurrency, rate × response time. 50 ms is five times the
# p95 of baseline_40 (9.0 ms, docs/reviews/performance.md); k6 adds VUs up to the maximum when slower.
EXPECTED_RESPONSE_S = 0.05
PRE_ALLOCATED_MARGIN = 10
# The uncapped maximum: headroom for 600 ms responses before k6 drops iterations.
MAX_VUS_PER_RATE = 0.6
MAX_VUS_MARGIN = 50
MEMORY = re.compile(r"^\s*([0-9.]+)\s*([KMGT]?i?B)\s*$")
UNITS = {"B": 1 / 2**20, "KiB": 1 / 1024, "KB": 1 / 1024, "MiB": 1.0, "MB": 1.0, "GiB": 1024.0, "GB": 1024.0,
         "TiB": 2**20, "TB": 2**20}


def vu_cap() -> int:
    """All VUs of one run together: maxVUs × VU_BUDGET_MIB ≤ K6_MEMORY_MIB − K6_BASE_MIB."""
    return (K6_MEMORY_MIB - K6_BASE_MIB) // VU_BUDGET_MIB


def peak_rate(spec: Mapping[str, Any]) -> float:
    return spec.get("rate") or max(rate for _, rate in spec["stages"])


def vu_plan(profile: Mapping[str, Any]) -> dict[str, Any]:
    """preAllocatedVUs and maxVUs of every scenario; the one source k6/lib.js reads (VU_PLAN).

    Each scenario first gets its pre-allocation, then the room left under the cap is shared in
    proportion to what each would have wanted. The offered rate is never touched: a generator short
    of VUs shows as dropped_iterations."""
    cap = vu_cap()
    pre = {name: math.ceil(peak_rate(spec) * EXPECTED_RESPONSE_S) + PRE_ALLOCATED_MARGIN
           for name, spec in profile["scenarios"].items()}
    wanted = {name: math.ceil(peak_rate(spec) * MAX_VUS_PER_RATE) + MAX_VUS_MARGIN
              for name, spec in profile["scenarios"].items()}
    room = cap - sum(pre.values())
    if room < 0:
        raise ValueError(f"the expected concurrency alone ({sum(pre.values())} VUs) is above the cap of {cap}")
    extra = {name: wanted[name] - pre[name] for name in pre}
    capped = sum(wanted.values()) > cap
    share = room / sum(extra.values()) if capped else 1.0
    scenarios = {name: {"pre_allocated_vus": pre[name], "max_vus": pre[name] + math.floor(extra[name] * share),
                        "uncapped_max_vus": wanted[name]} for name in pre}
    return {"cap": cap, "capped": capped, "vu_budget_mib": VU_BUDGET_MIB, "base_mib": K6_BASE_MIB,
            "memory_mib": K6_MEMORY_MIB, "scenarios": scenarios}


def in_container(url: str) -> str:
    """k6 runs in Docker: a loopback host of this machine is host.docker.internal there."""
    parsed = urllib.parse.urlsplit(url)
    if parsed.hostname in ("127.0.0.1", "localhost", "::1"):
        return parsed._replace(netloc=f"host.docker.internal:{parsed.port}").geturl()
    return url


def k6_command(name: str, image: str, cpus: float, profile: str, script: str, run_dir: Path, urls: list[str],
               login: tuple[str, str], extra_hosts: list[str], plan: Mapping[str, Any]) -> list[str]:
    hosts = [arg for host in ["host.docker.internal", *extra_hosts] for arg in ("--add-host", f"{host}:host-gateway")]
    vus = {scenario: [entry["pre_allocated_vus"], entry["max_vus"]] for scenario, entry in plan["scenarios"].items()}
    # No --rm: after k6 exits the runner reads State.OOMKilled, then removes the container itself.
    return ["docker", "run", "--name", name, "--label", f"{CONTAINER_LABEL}={name}", "--cpus", f"{cpus:g}",
            "--memory", K6_MEMORY, "--memory-swap", K6_MEMORY, *hosts,
            "-v", f"{HERE}:/harness:ro", "-v", f"{run_dir}:/out",
            "-e", f"PROFILE={profile}", "-e", "PROFILES=/harness/profiles.json",
            "-e", "SHAPE=/out/shape.json", "-e", "TARGETS=/out/targets.json", "-e", "OUT=/out",
            "-e", f"VU_PLAN={json.dumps(vus, sort_keys=True, separators=(',', ':'))}",
            "-e", f"INGEST_URLS={','.join(in_container(url) for url in urls)}",
            "-e", f"LOGIN_URL={login[0]}", "-e", f"LOGIN_ORIGIN={login[1]}",
            image, "run", "--quiet", f"/harness/k6/{script}.js"]


def memory_mib(usage: str) -> float | None:
    """MiB used from `docker stats` MemUsage ("4.32GiB / 1.5GiB"); None when unreadable."""
    match = MEMORY.match(usage.split("/")[0])
    return float(match[1]) * UNITS[match[2]] if match and match[2] in UNITS else None


def memory_peak_mib(rows: Sequence[Mapping[str, Any]], container: str) -> float | None:
    """The largest memory the sampler saw for this container over the run; None when never sampled.
    docker stats every 5 s: a spike between two ticks is not seen."""
    seen = [memory_mib(str(entry.get("MemUsage", ""))) for row in rows for entry in row.get("generator", [])
            if entry.get("Name") == container]
    values = [value for value in seen if value is not None]
    return max(values) if values else None
