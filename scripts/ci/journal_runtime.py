#!/usr/bin/env python3
"""2-28 runtime acceptance on an owned disposable E5 two-node fixture."""
from __future__ import annotations

import importlib.util
import os
import re
import subprocess
import sys
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[2]
EXPECTED_TESTS = frozenset({
    "a_sampler_and_lifecycle_lead_at_the_same_time",
    "b_forward_leaves_appear_for_every_parent",
    "c_snapshot_appears_and_refreshes",
    "d_cleanup_ticks_and_reports_an_aged_pause",
    "e_forward_only_leaves_a_due_pair_alone",
    "f_rounds_enabled_complete_a_due_pair_next_to_cleanup",
    "g_stop_releases_both_leader_locks",
    "h_stop_interrupts_a_blocked_pass",
})
CARGO = ["cargo", "test", "--locked", "-p", "metrilark-ingestion", "--features", "test-hooks", "--test", "journal_runtime"]


def e5_module() -> Any:
    spec = importlib.util.spec_from_file_location("journal_e5", Path(__file__).with_name("journal_e5.py"))
    if spec is None or spec.loader is None:
        raise RuntimeError("journal-runtime: cannot load E5 fixture")
    module = importlib.util.module_from_spec(spec)
    sys.modules["journal_e5"] = module
    spec.loader.exec_module(module)
    return module


def run() -> int:
    env = {key: value for key, value in os.environ.items() if key != "CARGO_TARGET_DIR"}
    env.update({"SQLX_OFFLINE": "true", "CARGO_BUILD_JOBS": "1"})
    subprocess.run(["cargo", "build", "--locked", "-p", "metrilark-cli", "--bin", "metrilark"], cwd=ROOT, env=env, check=True)
    e5 = e5_module()
    actor = e5.build_actor()
    with e5.E5Nodes() as nodes:
        fixture = {key: value for key, value in e5.prepare(nodes, actor).items() if key != "CARGO_TARGET_DIR"}
        fixture["METRILARK_RUNTIME_SAMPLER_URL"] = f"postgres://budget_sampler@127.0.0.1:{nodes.port}/{e5.DATABASE}"
        listing = subprocess.run([*CARGO, "--", "--ignored", "--list"], cwd=ROOT, env=fixture, text=True, capture_output=True, timeout=1800, check=True)
        names = {line.removesuffix(": test") for line in listing.stdout.splitlines() if line.endswith(": test")}
        if names != EXPECTED_TESTS:
            raise RuntimeError(f"journal-runtime: test registry mismatch: {sorted(names)}")
        result = subprocess.run([*CARGO, "--", "--ignored", "--test-threads=1"], cwd=ROOT, env=fixture, text=True, capture_output=True, timeout=1800)
        sys.stdout.write(result.stdout)
        sys.stderr.write(result.stderr)
        summary = re.findall(r"test result: ok\. (\d+) passed; (\d+) failed; (\d+) ignored; (\d+) measured; (\d+) filtered out", result.stdout)
        skipped = re.search(r"\bSKIP\b", result.stdout + result.stderr, re.IGNORECASE)
        if result.returncode != 0 or skipped or summary != [("8", "0", "0", "0", "0")]:
            raise RuntimeError(f"journal-runtime: failed or incomplete: exit={result.returncode}, summary={summary}")
    print("journal-runtime: sampler + maintenance on two-node E5 fixture, 8/8 PASS", flush=True)
    return 8


def main() -> int:
    try:
        return 0 if run() == len(EXPECTED_TESTS) else 1
    except (OSError, RuntimeError, subprocess.SubprocessError) as error:
        print(f"journal-runtime: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
