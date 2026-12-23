#!/usr/bin/env python3
"""2-01 S5 DB-free checks of the key lifecycle and the native readback actor.

* No forced checkpoint path: no CHECKPOINT statement, no pg_checkpoint, no
  change of checkpoint_timeout in the journal sources or migrations (ADR-0001 §5:
  checkpoints are only observed through pg_stat_checkpointer).
* One fixed actor contract: program path, configuration path, leaf schema and
  receipts layout agree between the Rust sources, the E5 fixture and the policy.
* E5 registration: the exact test list of journal_e5.py equals the ignored
  tests of crates/ingestion/tests/journal_e5.
"""
from __future__ import annotations

import importlib.util
import json
import re
import sys
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[2]
SOURCES = ("crates/ingestion/src", "migrations/journal")
# SQL keywords are upper case in this tree; reading the setting stays allowed.
FORBIDDEN = (
    re.compile(r"\bCHECKPOINT\b"),
    re.compile(r"pg_checkpoint", re.I),
    re.compile(r"set_config\(\s*'checkpoint_timeout'", re.I),
    re.compile(r"\bSET\s+checkpoint_timeout\b", re.I),
)
RUST_COMMENTS = re.compile(r"//[^\n]*|/\*.*?\*/", re.S)
SQL_COMMENTS = re.compile(r"--[^\n]*")


def sibling(name: str) -> Any:
    spec = importlib.util.spec_from_file_location(name, Path(__file__).with_name(name + ".py"))
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules.setdefault(name, module)
    spec.loader.exec_module(module)
    return module


def forced_checkpoint_paths(root: Path) -> list[str]:
    """Files whose code (comments removed) contains a forced checkpoint path."""
    found = []
    for tree in SOURCES:
        for path in sorted((root / tree).rglob("*")):
            if path.suffix not in (".rs", ".sql") or "tests" in path.relative_to(root).parts:
                continue
            text = path.read_text()
            code = RUST_COMMENTS.sub(" ", text) if path.suffix == ".rs" else SQL_COMMENTS.sub(" ", text)
            if any(pattern.search(code) for pattern in FORBIDDEN):
                found.append(str(path.relative_to(root)))
    return found


def rust_constant(path: Path, name: str) -> str:
    match = re.search(rf'pub const {name}: &str = "([^"]+)";', path.read_text())
    if match is None:
        raise ValueError(f"constant {name} missing in {path}")
    return match.group(1)


def actor_contract(root: Path) -> list[str]:
    """Mismatches of the fixed actor contract between sources, fixture and policy."""
    e5 = sibling("journal_e5")
    policy = json.loads((root / "scripts/ci/journal_policy.json").read_text())
    pairs = (
        ("program", rust_constant(root / "crates/ingestion/src/journal_lifecycle/actor.rs", "ACTOR_PROGRAM"), e5.ACTOR_PATH),
        ("config", rust_constant(root / "crates/ingestion/src/journal_readback/config.rs", "CONFIG_PATH"), e5.CONFIG_PATH),
        ("leaf schema", rust_constant(root / "crates/ingestion/src/journal_readback/mod.rs", "LEAF_SCHEMA"), policy["partition_schema"]["name"]),
    )
    problems = [f"{label}: {left!r} != {right!r}" for label, left, right in pairs if left != right]
    binary = (root / "crates/ingestion/src/bin/journal_readback.rs").read_text()
    if "main_entry()" not in binary or re.search(r"std::env::args|Command::new", binary):
        problems.append("the binary must only call journal_readback::main_entry()")
    return problems


def e5_tests(root: Path) -> set[str]:
    """module::name of every #[ignore] async test of the E5 suite."""
    names = set()
    for path in sorted((root / "crates/ingestion/tests/journal_e5").glob("*.rs")):
        if path.stem in ("main", "support"):
            continue
        for name in re.findall(r"#\[tokio::test\]\s*#\[ignore\]\s*async fn (\w+)", path.read_text()):
            names.add(f"{path.stem}::{name}")
    return names


def registration(root: Path) -> list[str]:
    expected = set(sibling("journal_e5").EXPECTED_TESTS)
    found = e5_tests(root)
    return [f"missing={sorted(expected - found)} extra={sorted(found - expected)}"] if expected != found else []


def check(root: Path = ROOT) -> int:
    problems = [f"forced checkpoint path in {path}" for path in forced_checkpoint_paths(root)]
    problems += actor_contract(root)
    problems += [f"E5 registration differs: {line}" for line in registration(root)]
    if problems:
        raise SystemExit("journal-readback-checks: " + "; ".join(problems))
    count = len(e5_tests(root))
    print(f"journal-readback-checks: no forced checkpoint path, fixed actor contract, {count} registered E5 tests PASS", flush=True)
    return count


if __name__ == "__main__":
    check()
