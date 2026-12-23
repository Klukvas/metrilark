"""4-06 S7 journal_purge on real journal PostgreSQL (registered in journal_schema.py).

Runs the `journal_purge_live` Rust tests (crates/processing) as the product
LOGIN roles journal_maint, worker_reader and budget_sampler, one disposable
clone of the migrated journal-schema database per test. The exact test list
and `1 passed; 0 failed; 0 ignored` per test are required; nothing is skipped.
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
    "journal_purge_respects_ledger_position",
    "journal_purge_batches_under_5s_and_recounts_keys",
    "journal_purge_idle_under_maint_pause",
)
LOGINS = ("journal_maint", "worker_reader", "budget_sampler")
CARGO = ["cargo", "test", "--locked", "-p", "metrilark-processing", "--test", "journal_purge_live"]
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
    assert result.returncode == 0, f"journal-purge: cargo test --list failed: {result.stderr[-4000:]}"
    return {line.removesuffix(": test") for line in result.stdout.splitlines() if line.endswith(": test")}


def run(pg: Any) -> int:
    for role in LOGINS:
        assert pg.run(f"SELECT rolcanlogin FROM pg_roles WHERE rolname = '{role}'") == "t", (
            f"{role} must stay a product LOGIN for journal_purge")
    passed = 0
    for name in EXPECTED_TESTS:
        db = pg.clone(f"journal_purge_{name.removeprefix('journal_purge_')[:40]}")
        try:
            env = environment(pg, db.name)
            if passed == 0:
                listed = listed_tests(env)
                assert listed == set(EXPECTED_TESTS), f"journal-purge: test list differs: {sorted(listed)}"
            result = subprocess.run([*CARGO, name, "--", "--ignored", "--exact", "--nocapture"], cwd=ROOT,
                                    env=env, text=True, capture_output=True, timeout=900)
            sys.stdout.write(result.stdout[-8000:])
            sys.stderr.write(result.stderr[-4000:])
            assert result.returncode == 0 and PASSED.search(result.stdout), f"{name} failed: exit={result.returncode}"
            passed += 1
        finally:
            pg.cluster.run(f'DROP DATABASE "{db.name}" WITH (FORCE)')
            pg.harness_databases.discard(db.name)
    print(f"journal-purge: {passed} live tests (ledger bound, 5000-row batches + key recount, maint pause) PASS",
          flush=True)
    return passed
