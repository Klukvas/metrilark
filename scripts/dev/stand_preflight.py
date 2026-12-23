#!/usr/bin/env python3
"""Refuse to start the local staging stand where it would not fit (4-14 plan §3).

    python3 -I stand_preflight.py --budget-mib 4608 [--disk PATH --min-free-gib 10]

The Docker Desktop VM has about 10 GiB and recently ran out of memory under
the full CI. Every running container counts with its memory limit, or with
its current usage when it has none (the metrilark-ci ClickHouse, other
projects). Nothing is created; a refusal names what to stop.
"""
from __future__ import annotations

import argparse
import re
import shutil
import subprocess
import sys
from dataclasses import dataclass
from pathlib import Path

UNITS = {"b": 1, "kb": 1000, "kib": 1024, "mb": 1000**2, "mib": 1024**2,
         "gb": 1000**3, "gib": 1024**3, "tb": 1000**4, "tib": 1024**4}
MIB = 1024**2


@dataclass(frozen=True)
class Container:
    name: str
    limit: int
    usage: int

    @property
    def committed(self) -> int:
        return self.limit or self.usage


def parse_size(text: str) -> int:
    match = re.fullmatch(r"\s*([0-9]+(?:\.[0-9]+)?)\s*([A-Za-z]+)\s*", text)
    if not match or match[2].lower() not in UNITS:
        raise ValueError(f"unexpected Docker size {text!r}")
    return int(float(match[1]) * UNITS[match[2].lower()])


def docker(*args: str) -> str:
    result = subprocess.run(["docker", *args], capture_output=True, text=True, timeout=60)
    if result.returncode:
        raise RuntimeError(f"docker {args[0]} failed: {result.stderr.strip()}")
    return result.stdout.strip()


def running_containers() -> list[Container]:
    ids = docker("ps", "-q").split()
    if not ids:
        return []
    limits = {}
    for line in docker("inspect", "--format", "{{.Name}} {{.HostConfig.Memory}}", *ids).splitlines():
        name, limit = line.rsplit(" ", 1)
        limits[name.lstrip("/")] = int(limit)
    usage = {}
    if any(limit == 0 for limit in limits.values()):
        for line in docker("stats", "--no-stream", "--format", "{{.Name}}\t{{.MemUsage}}").splitlines():
            name, used = line.split("\t", 1)
            usage[name] = parse_size(used.split("/", 1)[0])
    return [Container(name, limit, usage.get(name, 0)) for name, limit in limits.items()]


def memory_problem(total: int, containers: list[Container], budget: int) -> str | None:
    committed = sum(container.committed for container in containers)
    if total - committed >= budget:
        return None
    largest = sorted(containers, key=lambda container: container.committed, reverse=True)[:5]
    listed = ", ".join(f"{container.name} {container.committed // MIB} MiB" for container in largest)
    return (f"Docker VM has {total // MIB} MiB, running containers hold {committed // MIB} MiB, "
            f"the stand needs {budget // MIB} MiB. Stop some first ({listed}); "
            "never run the stand beside scripts/ci.sh services (metrilark-ci).")


def disk_problem(path: Path, minimum_gib: float) -> str | None:
    free = shutil.disk_usage(path).free / 1024**3
    if free >= minimum_gib:
        return None
    return f"only {free:.1f} GiB free on {path}; the stand build needs {minimum_gib:g} GiB"


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--budget-mib", type=int, required=True)
    parser.add_argument("--disk", type=Path)
    parser.add_argument("--min-free-gib", type=float, default=10)
    args = parser.parse_args(argv)
    try:
        containers = running_containers()
        total = int(docker("info", "--format", "{{.MemTotal}}"))
        problems = [memory_problem(total, containers, args.budget_mib * MIB)]
        if args.disk:
            problems.append(disk_problem(args.disk, args.min_free_gib))
    except (OSError, ValueError, RuntimeError, subprocess.SubprocessError) as error:
        print(f"stand preflight: {error}", file=sys.stderr)
        return 1
    refusals = [problem for problem in problems if problem]
    for problem in refusals:
        print(f"stand preflight: {problem}", file=sys.stderr)
    if not refusals:
        committed = sum(container.committed for container in containers) // MIB
        print(f"stand preflight: Docker VM {total // MIB} MiB, committed {committed} MiB, "
              f"stand budget {args.budget_mib} MiB")
    return 1 if refusals else 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
