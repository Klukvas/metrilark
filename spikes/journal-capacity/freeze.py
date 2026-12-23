"""Source manifests are preparation; runtime freeze requires separate native evidence."""

from __future__ import annotations

from collections.abc import Mapping, Sequence
from dataclasses import dataclass
import hashlib
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parent
RESOURCES = {
    "primary_memory_bytes": 3 * 1024**3,
    "standby_memory_bytes": 1024**3,
    "control_memory_bytes": 256 * 1024**2,
    "docker_cpus": 5,
    "docker_memory_bytes": 10 * 1024**3,
    "writers": 48,
    "max_locks_per_transaction": 1024,
}
SEED = {
    "event_rows": 13_824_000,
    "business_rows": 4_838_400,
    "organizations": 50,
    "environments": 400,
    "duplicate_percent": 10,
    "live_kids": 2,
    "uuid_v7": False,
}


@dataclass(frozen=True)
class Phase:
    run_id: str
    batch: int
    phase: str
    seconds: int


def plan() -> tuple[Phase, ...]:
    return tuple(
        Phase(f"b{batch}-{phase}", batch, phase, seconds)
        for batch, measured in ((1, 60), (10, 60), (100, 300))
        for phase, seconds in (
            ("warmup", 60),
            ("measured", measured),
            ("repeat1", 300),
            ("repeat2", 300),
            ("repeat3", 300),
        )
    )


def validate_budget(phases: Sequence[Phase]) -> None:
    if len({phase.run_id for phase in phases}) != len(phases):
        raise ValueError("freeze: duplicate run IDs")
    if tuple((p.batch, p.phase, p.seconds) for p in phases) != tuple(
        (p.batch, p.phase, p.seconds) for p in plan()
    ):
        raise ValueError("freeze: changed frozen phase plan")
    if sum(phase.seconds for phase in phases) != 3300:
        raise ValueError("freeze: offered budget is not 3300s")


def source_hashes() -> dict[str, str]:
    paths = sorted(
        path
        for path in ROOT.rglob("*")
        if path.is_file()
        and (
            path.suffix in (".rs", ".py", ".sql", ".toml", ".lock", ".yml", ".sh")
            or path.name == ".gitignore"
        )
        and not set(path.relative_to(ROOT).parts).intersection(
            {"target", "results", "__pycache__", ".venv"}
        )
    )
    return {
        str(path.relative_to(ROOT)): hashlib.sha256(path.read_bytes()).hexdigest()
        for path in paths
    }


def validate_runtime_freeze(manifest: Mapping[str, Any]) -> tuple[str, ...]:
    """Reject absent obligations; consistency does not authenticate physical truth."""
    required = (
        "binary_sha256",
        "binary_build_command",
        "binary_build_inputs_sha256",
        "full_seed_sha256",
        "seed_inventory_sha256",
        "stats_before_data_sha256",
        "writer_roster_sha256",
        "config_sha256",
        "source_sha256",
        "freeze_id",
        "frozen_utc_us",
        "frozen_monotonic_us",
        "phase_plan",
        "physical_review_id",
        "performance_go_id",
        "environment_snapshots_sha256",
    )
    missing = tuple(key for key in required if not manifest.get(key))
    wrong = tuple(
        label
        for condition, label in (
            (manifest.get("resources") != RESOURCES, "resource envelope mismatch"),
            (manifest.get("seed") != SEED, "full seed mismatch"),
            (manifest.get("source_sha256") != source_hashes(), "source hash mismatch"),
            (
                manifest.get("status") != "FROZEN_BEFORE_PERFORMANCE",
                "runtime freeze NOT_RUN",
            ),
        )
        if condition
    )
    return missing + wrong
