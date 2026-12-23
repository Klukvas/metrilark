"""4-07 S13 shared allocator core on real journal PostgreSQL (registered in journal_schema.py).

Runs the `restore_allocator` Rust test (crates/ops) as the actual LOGIN roles
failover and worker_reader on one disposable clone of the migrated
journal-schema database. The exact test list and `1 passed; 0 failed;
0 ignored` are required; nothing is skipped.
"""
from __future__ import annotations

import os
import re
import subprocess
import sys
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[2]
EXPECTED_TESTS = ("shared_core_allocator_acl_vectors",)
LOGINS = ("failover", "worker_reader")
CARGO = ["cargo", "test", "--locked", "-p", "metrilark-ops", "--test", "restore_allocator"]
PASSED = re.compile(r"test result: ok\. 1 passed; 0 failed; 0 ignored;")


def environment(pg: Any, database: str) -> dict[str, str]:
    env = os.environ.copy()
    base = f"127.0.0.1:{pg.cluster.port}/{database}"
    env["METRILARK_TEST_ALLOCATOR_ADMIN_URL"] = f"postgres://postgres@{base}"
    env["METRILARK_TEST_ALLOCATOR_FAILOVER_URL"] = f"postgres://failover@{base}"
    env["METRILARK_TEST_ALLOCATOR_FOREIGN_URL"] = f"postgres://worker_reader@{base}"
    env["SQLX_OFFLINE"] = "true"
    env.setdefault("CARGO_TARGET_DIR", str(ROOT / "target"))
    # rustup and cargo must resolve inside the journal-schema subprocess.
    preferred = ["/opt/homebrew/opt/rustup/bin", str(Path.home() / ".cargo" / "bin")]
    toolchains = sorted((Path.home() / ".rustup" / "toolchains").glob("*/bin"))
    env["PATH"] = os.pathsep.join(preferred + [str(path) for path in toolchains] + [env.get("PATH", "")])
    return env


def run(pg: Any) -> int:
    for role in LOGINS:
        assert pg.run(f"SELECT rolcanlogin FROM pg_roles WHERE rolname = '{role}'") == "t", f"{role} must be a product LOGIN"
    db = pg.clone("journal_allocator_core")
    try:
        env = environment(pg, db.name)
        listed = subprocess.run([*CARGO, "--", "--ignored", "--list"], cwd=ROOT, env=env, text=True,
                                capture_output=True, timeout=900)
        assert listed.returncode == 0, f"journal-allocator: cargo test --list failed: {listed.stderr[-4000:]}"
        names = {line.removesuffix(": test") for line in listed.stdout.splitlines() if line.endswith(": test")}
        assert names == set(EXPECTED_TESTS), f"journal-allocator: test list differs: {sorted(names)}"
        result = subprocess.run([*CARGO, EXPECTED_TESTS[0], "--", "--ignored", "--exact", "--nocapture"], cwd=ROOT,
                                env=env, text=True, capture_output=True, timeout=900)
        sys.stdout.write(result.stdout[-8000:])
        sys.stderr.write(result.stderr[-4000:])
        assert result.returncode == 0 and PASSED.search(result.stdout), f"journal-allocator failed: exit={result.returncode}"
    finally:
        pg.cluster.run(f'DROP DATABASE "{db.name}" WITH (FORCE)')
        pg.harness_databases.discard(db.name)
    print("journal-allocator: register/consume/reserve/CP readback/publish as failover with exact retries; "
          "foreign role, blind CAS, raw setval, allocator UPDATE, membership refused without a host record PASS", flush=True)
    return len(EXPECTED_TESTS)
