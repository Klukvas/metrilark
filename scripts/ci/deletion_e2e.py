"""4-06 S21 deletion end to end through the worker's cycle (registered in journal_schema.py).

Runs the `deletion_e2e_live` Rust tests (crates/worker) on one disposable clone
of the migrated journal-schema database per test, as the product LOGIN roles
journal_maint and worker_reader, with the compose control plane of this step
(`ensure_services`) and a throwaway ClickHouse with the test parts config
(journal_schema.py `fast_parts_environment()`; compose ClickHouse keeps replaced
parts for minutes). Each test issues and waits for mutations, so
they run one by one. The exact test list and `1 passed; 0 failed; 0 ignored`
per test are required; nothing is skipped.
"""
from __future__ import annotations

import os
import re
import subprocess
import sys
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[2]
EXPECTED_TESTS = (
    "deletion_during_ingest_then_replay_returns_nothing",
    "cancel_in_window_restores_keys_without_snippet_change",
    "autodelete_job_runs_as_ordinary_deletion",
    "deletion_letters_have_dates_and_copy_has_every_event",
    "project_deletion_end_to_end_reaches_deleted_within_window",
)
LOGINS = ("journal_maint", "worker_reader")
CARGO = ["cargo", "test", "--locked", "-p", "metrilark-worker", "--test", "deletion_e2e_live"]
PASSED = re.compile(r"test result: ok\. 1 passed; 0 failed; 0 ignored;")


def environment(pg: Any, database: str) -> dict[str, str]:
    env = os.environ.copy()
    env["METRILARK_PURGE_JOURNAL_HOST"] = "127.0.0.1"
    env["METRILARK_PURGE_JOURNAL_PORT"] = str(pg.cluster.port)
    env["METRILARK_PURGE_JOURNAL_DATABASE"] = database
    env["SQLX_OFFLINE"] = "true"
    env.setdefault("CARGO_TARGET_DIR", str(ROOT / "target"))
    # rustup and cargo must resolve inside the journal-schema subprocess.
    preferred = ["/opt/homebrew/opt/rustup/bin", str(Path.home() / ".cargo" / "bin")]
    toolchains = sorted((Path.home() / ".rustup" / "toolchains").glob("*/bin"))
    env["PATH"] = os.pathsep.join(preferred + [str(path) for path in toolchains] + [env.get("PATH", "")])
    return env


def listed_tests(env: dict[str, str]) -> set[str]:
    result = subprocess.run([*CARGO, "--", "--ignored", "--list"], cwd=ROOT, env=env, text=True,
                            capture_output=True, timeout=900)
    assert result.returncode == 0, f"deletion-e2e: cargo test --list failed: {result.stderr[-4000:]}"
    return {line.removesuffix(": test") for line in result.stdout.splitlines() if line.endswith(": test")}


def run(pg: Any) -> int:
    for role in LOGINS:
        assert pg.run(f"SELECT rolcanlogin FROM pg_roles WHERE rolname = '{role}'") == "t", (
            f"{role} must stay a product LOGIN for the deletion e2e tests")
    passed = 0
    for name in EXPECTED_TESTS:
        db = pg.clone(f"deletion_e2e_{name[:40]}")
        try:
            env = environment(pg, db.name)
            if passed == 0:
                listed = listed_tests(env)
                assert listed == set(EXPECTED_TESTS), f"deletion-e2e: test list differs: {sorted(listed)}"
            result = subprocess.run([*CARGO, name, "--", "--ignored", "--exact", "--nocapture"], cwd=ROOT,
                                    env=env, text=True, capture_output=True, timeout=900)
            sys.stdout.write(result.stdout[-8000:])
            sys.stderr.write(result.stderr[-4000:])
            assert result.returncode == 0 and PASSED.search(result.stdout), f"{name} failed: exit={result.returncode}"
            passed += 1
        finally:
            pg.cluster.run(f'DROP DATABASE "{db.name}" WITH (FORCE)')
            pg.harness_databases.discard(db.name)
    print(f"deletion-e2e: {passed} live tests (ADR-0007 «Проверка», 4-06) PASS", flush=True)
    return passed
