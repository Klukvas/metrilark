"""Shared helpers: failure collection, paths, small parsers."""
from __future__ import annotations

import json
from contextlib import contextmanager
from dataclasses import dataclass
from datetime import datetime
from pathlib import Path
from typing import Callable, Iterator

FIXTURES = Path(__file__).resolve().parent.parent
CONTRACTS = FIXTURES.parent

_failures: list[str] = []


def fail(where: str, message: str) -> None:
    _failures.append(f"{where}: {message}")


def failures() -> list[str]:
    return list(_failures)


@contextmanager
def capture() -> Iterator[list[str]]:
    """Collect failures raised inside the block separately (used by the self-test)."""
    global _failures
    outer, _failures = _failures, []
    try:
        yield _failures
    finally:
        _failures = outer


def load_json(path: Path):
    return json.loads(path.read_text(encoding="utf-8"))


def parse_instant(text: str) -> datetime:
    return datetime.fromisoformat(text.replace("Z", "+00:00"))


@dataclass(frozen=True)
class NegativeCase:
    """A deliberately broken fixture: running it must record at least one failure.

    `run` receives the Schemas object (or None) and calls the module's checks on
    an in-memory mutated copy. `needs_schema` cases are skipped without jsonschema.
    `expect`, when set, must occur in one of the failures, so the case is caught
    by the check it targets and not by a side effect of the mutation.
    """
    name: str
    run: Callable[[object], None]
    needs_schema: bool = False
    expect: str | None = None
