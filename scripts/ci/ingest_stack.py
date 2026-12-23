#!/usr/bin/env python3
"""2-30: `ingest` and `worker` as processes on an empty two-node journal.

Owns a disposable two-node journal of journal_e5.py (primary + synchronous
standby, migrated and bootstrapped, no leaf and no budget snapshot) and a
disposable control-plane PostgreSQL of ingest_real_path.py, builds the release
shape of `worker` (no features) and runs the registered `stack` test of
metrilark-ingest: only the two binaries can bring that journal to a 202. The
exact test list and `N passed; 0 failed; 0 ignored; 0 filtered` are required;
nothing is skipped. Containers and the network are always removed.
"""
from __future__ import annotations

import importlib.util
import os
import subprocess
import sys
from pathlib import Path
from types import ModuleType

ROOT = Path(__file__).resolve().parents[2]
EXPECTED_TESTS = frozenset({"ingest_and_worker_open_an_empty_journal_for_events"})
CARGO = ["cargo", "test", "--locked", "-p", "metrilark-ingest", "--features", "test-hooks", "--test", "stack"]


def sibling(name: str) -> ModuleType:
    if name in sys.modules:
        return sys.modules[name]
    spec = importlib.util.spec_from_file_location(name, Path(__file__).with_name(f"{name}.py"))
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


def build() -> Path:
    """The CLI migrates the journal; the worker is the plain build a deployment runs."""
    env = {key: value for key, value in os.environ.items() if key != "CARGO_TARGET_DIR"}
    env["SQLX_OFFLINE"] = "true"
    subprocess.run(["cargo", "build", "--locked", "-p", "metrilark-cli", "--bin", "metrilark"], cwd=ROOT, env=env, check=True)
    subprocess.run(["cargo", "build", "--locked", "-p", "metrilark-worker", "--bin", "worker"], cwd=ROOT, env=env, check=True)
    worker = ROOT / "target/debug/worker"
    if not worker.is_file():
        raise RuntimeError("ingest-stack: the worker binary was not built")
    return worker


def environment(nodes: object, database: str, control_port: int, worker: Path) -> dict[str, str]:
    journal = f"postgres://postgres@127.0.0.1:{{}}/{database}"
    env = {key: value for key, value in os.environ.items() if key != "CARGO_TARGET_DIR"}
    return {**env, "SQLX_OFFLINE": "true",
            "METRILARK_REAL_JOURNAL_URL": journal.format(nodes.port),  # type: ignore[attr-defined]
            "METRILARK_REAL_JOURNAL_STANDBY_URL": journal.format(nodes.standby_port),  # type: ignore[attr-defined]
            "METRILARK_REAL_CONTROL_URL": f"postgres://postgres@127.0.0.1:{control_port}/{sibling('ingest_real_path').DATABASE}",
            "METRILARK_STACK_WORKER_BIN": str(worker)}


def selected_tests(env: dict[str, str]) -> set[str]:
    listing = subprocess.run([*CARGO, "--", "--ignored", "--list"], cwd=ROOT, env=env, text=True, capture_output=True,
                             timeout=1800, check=True)
    names = {line.removesuffix(": test") for line in listing.stdout.splitlines() if line.endswith(": test")}
    if names != EXPECTED_TESTS:
        raise RuntimeError(f"ingest-stack: registered tests differ: missing={sorted(EXPECTED_TESTS - names)} extra={sorted(names - EXPECTED_TESTS)}")
    return names


def run() -> int:
    worker = build()
    e5 = sibling("journal_e5")
    e3 = sibling("journal_e3")
    real_path = sibling("ingest_real_path")
    with e5.E5Nodes() as nodes:
        e5.migrate(nodes)
        # The worker logs in on the standby: its roles arrive there by replay.
        e3.wait(lambda: nodes.psql("SELECT count(*) FROM journal.journal_meta", container=nodes.standby) == "1",
                "standby replayed the bootstrap")
        cluster = real_path.control_plane()
        try:
            env = environment(nodes, e5.DATABASE, cluster.port, worker)
            names = selected_tests(env)
            result = subprocess.run([*CARGO, "--", "--ignored", "--test-threads=1"], cwd=ROOT, env=env, text=True,
                                    capture_output=True, timeout=1800)
            sys.stdout.write(result.stdout[-12000:])
            sys.stderr.write(result.stderr[-6000:])
            summary = real_path.parse_summary(result.stdout)
            if result.returncode or summary != (len(names), 0, 0, 0):
                raise RuntimeError(f"ingest-stack: cargo test failed or incomplete: exit={result.returncode} summary={summary}")
        finally:
            cluster.close()
    print(f"ingest-stack: ingest + worker processes on an empty two-node journal, {summary[0]}/{len(names)} PASS", flush=True)
    return summary[0]


def main() -> int:
    try:
        return 0 if run() == len(EXPECTED_TESTS) else 1
    except (OSError, RuntimeError, subprocess.SubprocessError) as error:
        print(f"ingest-stack: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    if sys.argv[1:]:
        raise SystemExit("usage: ingest_stack.py")
    raise SystemExit(main())
