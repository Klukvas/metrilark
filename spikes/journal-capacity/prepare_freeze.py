"""Freeze truthful stage-1 preparation; never manufacture physical/performance GO."""

from __future__ import annotations

from dataclasses import asdict
from datetime import datetime
import json
import time

from freeze import RESOURCES, SEED, plan, source_hashes, validate_budget
from runtime import ROOT, RUN, command, digest, owned, save


def main() -> None:
    validate_budget(plan())
    binary = ROOT / "target/release/journal-spike"
    binary_version = command([str(binary), "version"]).strip()
    source = source_hashes()
    seed = json.loads((RUN / "seed-manifest.json").read_text())
    native = json.loads((RUN / "physical-summary.json").read_text())
    evidence = [
        path for path in RUN.rglob("*.json") if path.name != "preparation-freeze.json"
    ]
    files = {str(path.relative_to(ROOT)): digest(path) for path in [binary, *evidence]}
    docker = command(
        ["docker", "info", "--format", "{{json .NCPU}} {{json .MemTotal}}"]
    ).strip()
    containers = {
        service: json.loads(command(["docker", "inspect", owned(service)]))[0][
            "HostConfig"
        ]["Memory"]
        for service in ("primary", "standby", "control")
    }
    base = datetime.fromisoformat(seed["base_hour"])
    save(
        "preparation-freeze",
        {
            "status": "PREPARED_BLOCKED_ADR_REVIEW_REQUIRED",
            "target_notice": "PRELIMINARY 1000 EPS target; owner O-7 unconfirmed; NO stage2 timed profiles run",
            "freeze_id": "journal210-stage1-20261113",
            "frozen_utc_us": time.time_ns() // 1000,
            "frozen_monotonic_us": time.monotonic_ns() // 1000,
            "source_sha256": source,
            "file_hashes": files,
            "binary_path": str(binary.relative_to(ROOT)),
            "binary_sha256": digest(binary),
            "binary_version": binary_version,
            "binary_build_command": "PATH=$HOME/.rustup/toolchains/1.99.1-aarch64-apple-darwin/bin:$PATH cargo build --release --locked --manifest-path spikes/journal-capacity/Cargo.toml",
            "binary_build_inputs_sha256": source,
            "binary_runtime_status": "VERSION_ONLY; load paths NOT_EXECUTED",
            "resources": RESOURCES,
            "effective_docker_cpu_memtotal": docker,
            "effective_container_memory": containers,
            "docker_nominal_memory_gib": "10GiB requested envelope; Desktop setting unreadable; MemTotal is effective",
            "seed": SEED,
            "full_seed_sha256": seed["combined_sha256"],
            "seed_base_utc_us": int(base.timestamp()) * 1000000,
            "seed_generator_version": "original-v1-fixed-prefixes-event_/fp_/business_/original_; full rows exact microseconds",
            "seed_inventory_sha256": digest(RUN / "seed-manifest.json"),
            "stats_before_data_sha256": digest(RUN / "stats-before-data.json"),
            "phase_plan": [asdict(phase) for phase in plan()],
            "offered_seconds_max": 3300,
            "writer_roster_id": "physical-native48-20261113",
            "physical_status": native["status"],
            "independent_classifier": "classifier.py: nearest rank full vectors; synthetic selftests",
            "owner_o7_confirmed": False,
            "independent_physical_review_id": None,
            "performance_go_id": None,
            "ready_for_stage2": False,
            "blockers": native["failures"],
        },
    )


if __name__ == "__main__":
    main()
