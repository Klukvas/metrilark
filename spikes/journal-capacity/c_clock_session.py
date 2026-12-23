"""Controller for frozen host monitor and explicitly configured VM sidecars."""
from __future__ import annotations

import json
from pathlib import Path
import subprocess
import sys
import threading

from c_clock_classifier import DOMAINS
from c_monitor_sidecar import Sidecar, namespace_errors, postgres_identity
from runtime import owned
from typing import Any


class ClockSession:
    def __init__(self, folder: Path, primary: str, standby: str | None = None, *,
                 sidecar_config: Sidecar | None = None) -> None:
        self.sidecar_config = sidecar_config
        self.namespace_proofs: dict[str, Any] = {}
        self.postgres_identities: dict[str, Any] = {}
        self.folder = folder
        self.primary = primary
        self.standby = standby
        self.write_failures: list[str] = []
        self.processes: dict[str, Any] = {}
        self.readers: list[threading.Thread] = []
        self.files: list[Any] = []
        self.ready = {node: threading.Event() for node in DOMAINS}

    def _copy(self, node: str, process: Any, target: Any) -> None:
        try:
            for line in process.stdout:
                try:
                    record = json.loads(line)
                except ValueError:
                    target.write(line)
                    target.flush()
                    continue  # Preserve subsequent raw records as well as this bad line.
                if isinstance(record, dict) and set(record) == {"launcher_namespace"}:
                    self.namespace_proofs[node] = record["launcher_namespace"]
                    self.write_failures.extend(node + ": " + error for error in namespace_errors(
                        record["launcher_namespace"], self.postgres_identities.get(node, {})))
                    continue
                target.write(line)
                target.flush()
                if (isinstance(record, dict) and record.get("type") == "reference"
                        and record.get("kind") == "start"):
                    self.ready[node].set()
        except (OSError, ValueError, AttributeError) as error:
            self.write_failures.append(f"{node}: raw evidence write/read failure: {error}")

    def start(self) -> None:
        source = Path(__file__).with_name("c_clock_monitor.py")
        for node in DOMAINS:
            if node == "host":
                arguments = [sys.executable, "-B", "-u", str(source), "host"]
            elif self.sidecar_config is not None:
                target = self.primary if node == "vm_primary" else self.standby or owned("standby")
                self.postgres_identities[node] = postgres_identity(target)
                arguments = self.sidecar_config.arguments(node, target)
            else:
                raise RuntimeError("PREPARED_BLOCKED explicit pinned monitor sidecar config required")
            raw = (self.folder / "raw" / f"clock-{node}.jsonl").open("x")
            errors = (self.folder / "raw" / f"clock-{node}.stderr").open("x")
            self.files.extend((raw, errors))
            process = subprocess.Popen(arguments, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                       stderr=errors, text=True, bufsize=1)
            self.processes[node] = process
            reader = threading.Thread(target=self._copy, args=(node, process, raw), daemon=True)
            reader.start()
            self.readers.append(reader)
        if not all(ready.wait(10) for ready in self.ready.values()):
            raise RuntimeError("INCOMPLETE monitor start/reference unavailable")

    def finish(self) -> dict[str, list[dict[str, Any]]]:
        for process in self.processes.values():
            try:
                process.stdin.write("STOP\n")
                process.stdin.flush()
                process.stdin.close()
            except (BrokenPipeError, OSError):
                pass  # Exit code and missing end record preserve this failure.
        failures = []
        for node, process in self.processes.items():
            try:
                process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=5)
                failures.append(node)
            if process.returncode:
                failures.append(node)
        for reader in self.readers:
            reader.join(timeout=5)
        for stream in self.files:
            stream.close()
        records = {}
        for node in DOMAINS:
            path = self.folder / "raw" / f"clock-{node}.jsonl"
            rows = []
            try:
                lines = path.read_text().splitlines()
            except OSError:
                lines = []
                rows = [{"type": "error", "message": "missing/malformed raw monitor"}]
            for number, line in enumerate(lines, 1):
                try:
                    rows.append(json.loads(line))
                except ValueError:
                    rows.append({"type": "error", "message": f"malformed raw line {number}"})
            if any(reader.is_alive() for reader in self.readers):
                rows += [{"type": "error", "message": "raw reader failed to finish"}]
            if self.write_failures:
                rows += [{"type": "error", "message": message} for message in self.write_failures]
            if node in failures:
                rows += [{"type": "error", "message": "monitor exit failure/timeout"}]
            records[node] = rows
        return records
