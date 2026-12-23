"""Sanitized machine metadata; competing workloads remain unnamed aggregates."""

from __future__ import annotations

import json
from typing import Any
from runtime import docker, PROJECT


def info(raw: str | None = None) -> dict[str, Any]:
    value = json.loads(
        raw if raw is not None else docker("info", "--format", "{{json .}}")
    )
    return {
        key: value[key]
        for key in (
            "NCPU",
            "MemTotal",
            "ServerVersion",
            "KernelVersion",
            "OperatingSystem",
            "Architecture",
        )
    }


def stats(raw: str | None = None) -> dict[str, Any]:
    lines = (
        raw
        if raw is not None
        else docker("stats", "--no-stream", "--format", "{{json .}}")
    ).splitlines()
    values = [json.loads(line) for line in lines if line]
    owned = [
        {key: value[key] for key in ("Name", "CPUPerc", "MemUsage", "MemPerc", "PIDs")}
        for value in values
        if value["Name"].startswith(PROJECT)
    ]
    competing = [value for value in values if not value["Name"].startswith(PROJECT)]
    return {
        "owned": owned,
        "competing_container_count": len(competing),
        "competing_cpu_percent_sum": sum(
            float(value["CPUPerc"].rstrip("%")) for value in competing
        ),
        "note": "other project names, IDs, paths and data deliberately excluded",
    }
