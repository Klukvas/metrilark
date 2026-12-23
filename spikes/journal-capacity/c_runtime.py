"""Candidate C evidence and extended-protocol helpers; never starts or seeds services."""
from __future__ import annotations

from datetime import datetime
import json
from pathlib import Path
import struct
import time
from typing import Any

from diagnose_c import BoundPg, array, ci_sample, microseconds, timestamp, walk
from runtime import ROOT, disk_guard, execute

OUTPUT = ROOT / "results/2-10c-stage1"
SCHEMA = "journal_c210"
HOUR = 3_600_000_000
MINUTE = 60_000_000


def now() -> int:
    return time.monotonic_ns() // 1000


def save(name: str, value: Any) -> Path:
    path = OUTPUT / (name + ".json")
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("x") as target:
        json.dump(value, target, indent=2, sort_keys=True)
        target.write("\n")
    return path


def gate(label: str) -> list[dict[str, Any]]:
    samples: list[dict[str, Any]] = []
    state = OUTPUT / "ci-wait-window.json"
    if not state.exists():
        save("ci-wait-window", {"started_monotonic_us": now(),
                                "deadline_monotonic_us": now() + 90 * MINUTE})
    deadline = json.loads(state.read_text())["deadline_monotonic_us"]
    while True:
        sample = ci_sample(label)
        samples.append(sample)
        if not sample["ci_count"]:
            break
        if now() >= deadline:
            save("ci-gates/timeout-" + str(now()), samples)
            raise TimeoutError("CI quiet wait exceeded original90min deadline")
        print(f"WIP | role=DEVELOPER | phase=verify | action=CI wait {sample['utc']} count={sample['ci_count']}", flush=True)
        time.sleep(30)
    save("ci-gates/" + str(now()), {"label": label, "samples": samples})
    disk_guard()
    return samples


def source(table: str, *, fixture: bool = False) -> str:
    if table not in ("event", "business"):
        raise ValueError("unknown key table")
    text = (ROOT / f"sql/{table}_c.sql").read_text()
    return text.replace("journal.", SCHEMA + ".") if fixture else text


def bounds(table: str, received: int) -> list[str]:
    return [timestamp(received - (96 if table == "event" else 168) * HOUR),
            timestamp(received + HOUR)]


def seed_base() -> int:
    saved = json.loads((ROOT / "results/stage1-20261113/seed-manifest.json").read_text())
    return microseconds(datetime.fromisoformat(saved["base_hour"]))


class NamedPg(BoundPg):
    """Named Parse/Bind exercises the same cached statement through >=6 executions."""

    @staticmethod
    def frame(tag: bytes, body: bytes) -> bytes:
        return tag + struct.pack("!I", len(body) + 4) + body

    def prepare(self, name: str, statement: str) -> None:
        body = name.encode() + b"\0" + statement.encode() + b"\0" + struct.pack("!H", 0)
        self.sock.sendall(self.frame(b"P", body) + self.frame(b"S", b""))
        result = self.receive()
        if result.get("errors") or result.get("eof"):
            raise RuntimeError(result)

    def prepared(self, name: str, parameters: list[str]) -> list[list[str]]:
        encoded = [value.encode() for value in parameters]
        body = b"\0" + name.encode() + b"\0" + struct.pack("!HH", 0, len(encoded))
        body += b"".join(struct.pack("!I", len(value)) + value for value in encoded)
        body += struct.pack("!H", 0)
        self.sock.sendall(self.frame(b"B", body) + self.frame(b"D", b"P\0")
                          + self.frame(b"E", bytes(5)) + self.frame(b"S", b""))
        result = self.receive()
        if result.get("errors") or result.get("eof"):
            raise RuntimeError(result)
        return result["rows"]


def settings(connection: BoundPg) -> dict[str, str]:
    return {name: str(connection.scalar("SHOW " + name))
            for name in ("jit", "plan_cache_mode", "TimeZone", "statement_timeout",
                         "transaction_timeout", "lock_timeout", "synchronous_commit")}


def require_writer(connection: BoundPg) -> dict[str, str]:
    observed = settings(connection)
    expected = dict(jit="off", plan_cache_mode="force_custom_plan", TimeZone="UTC",
                    statement_timeout="0", transaction_timeout="8s", lock_timeout="2s",
                    synchronous_commit="on")
    if observed != expected:
        raise RuntimeError(f"INCOMPLETE writer session: {observed}")
    return observed


def metrics(plan: dict[str, Any], leaves: int) -> dict[str, Any]:
    nodes = walk(plan["Plan"])
    represented = sum(node.get("Relation Name", "").startswith("dedup_") for node in nodes)
    removed = sum(node.get("Subplans Removed", 0) for node in nodes)
    assert plan.get("Settings", {}).get("jit") == "off" and "JIT" not in plan
    assert removed == 0, "runtime pruning cannot replace planning pruning"
    return {"represented_leaves": represented, "planning_pruned": leaves - represented,
            "subplans_removed": removed, "planning_ms": plan["Planning Time"],
            "execution_ms": plan["Execution Time"]}
