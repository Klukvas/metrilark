"""Append-only attempt3 journal. Classification reads bytes back from disk."""
from __future__ import annotations

import json
import os
from pathlib import Path
import threading
import time
from typing import Any

from c_attempt3_validation import envelope_problems


class Journal:
    def __init__(self, folder: Path) -> None:
        self.path = folder / "raw" / "lifecycle.jsonl"
        self.stream = self.path.open("x")
        self.lock = threading.Lock()
        self.failed = False
        self.sequence = 0

    def emit(self, kind: str, data: dict[str, Any]) -> None:
        with self.lock:
            try:
                self.stream.write(json.dumps({"seq": self.sequence, "kind": kind,
                                              "observed_us": time.monotonic_ns() // 1000,
                                              "wall_utc_ns": time.time_ns(), "data": data}) + "\n")
                self.stream.flush()
                os.fsync(self.stream.fileno())
                self.sequence += 1
            except (OSError, ValueError, TypeError):
                self.failed = True
                raise

    def close(self) -> None:
        try:
            self.stream.close()
        except OSError:
            self.failed = True
            raise


def read_journal(path: Path) -> tuple[list[dict[str, Any]], list[str]]:
    records, problems = [], []
    try:
        lines = path.read_text().splitlines()
    except OSError:
        return [], ["missing raw lifecycle journal"]
    for number, line in enumerate(lines):
        try:
            row = json.loads(line)
            if (set(row) != {"seq", "kind", "observed_us", "wall_utc_ns", "data"}
                    or type(row["seq"]) is not int or row["seq"] != number
                    or type(row["observed_us"]) is not int or type(row["wall_utc_ns"]) is not int
                    or not isinstance(row["kind"], str) or not isinstance(row["data"], dict)):
                raise ValueError("invalid record")
            records.append(row)
            problems.extend(envelope_problems(row))
        except (ValueError, TypeError, KeyError):
            problems.append(f"malformed lifecycle raw line {number + 1}")
    if any(right["observed_us"] < left["observed_us"] for left, right in zip(records, records[1:])):
        problems.append("lifecycle journal monotonic order")
    return records, problems
