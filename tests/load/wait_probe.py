"""What the journal primary's backends wait on, sampled every 100 ms for the whole load run.

Diagnostic only: nothing here decides PASS, FAIL or INVALID, and a failed probe is a missing reading.

Design, and its cost on a one-CPU database:
- ONE session for the whole run: one `psql` inside the journal-pg container (the operator access the
  journal row count already uses, nothing new stored) runs SAMPLE_SQL under `\\watch i=0.1 c=N`, so
  the server re-runs one cheap query on the same connection; every pass reads shared-memory views
  only (pg_stat_activity of at most max_connections slots, pg_stat_replication, pg_stat_wal and the
  WAL rows of pg_stat_io) and returns one JSON line. About ten such reads a second is far below a
  percent of one core. N bounds the session by itself: it ends shortly after the deadline of the
  run even if every stop below failed;
- the session carries an application name made for this run; at the end the runner closes the
  client and then terminates any backend still holding that name, so no session outlives the run;
- per sample only aggregated counts leave the database: (backend class, state, wait event type,
  wait event) → count. The backend class is the backend type, or for a client backend whether it is
  a member of ingest_writer ("writer"), a superuser, or "other". No statement text, no pids, no
  client addresses or user names are selected (wait_probe_test asserts it on SAMPLE_SQL);
- the replication and WAL figures ride along in every pass but are kept every SNAPSHOT_EVERY_S.

What the samples mean (stalls, idle windows, WAL fsync latency) is wait_analysis.py.
"""
from __future__ import annotations

import importlib.util
import json
import math
import re
import subprocess
import sys
import threading
from collections.abc import Callable
from pathlib import Path
from typing import Any


def _load(name: str, file: str) -> Any:
    if name not in sys.modules:
        spec = importlib.util.spec_from_file_location(name, Path(__file__).resolve().parent / file)
        module = importlib.util.module_from_spec(spec)
        sys.modules[name] = module
        spec.loader.exec_module(module)
    return sys.modules[name]


analysis = _load("metrilark_load_wait_analysis", "wait_analysis.py")

SAMPLE_INTERVAL_S = 0.1
SNAPSHOT_EVERY_S = 3.0
STOP_WAIT_S = 5.0
WRITER_ROLE = "ingest_writer"
APPLICATION_PREFIX = "metrilark-load-waits-"
WAITS_FILE = "waits.jsonl"
APPLICATION = re.compile(r"[a-z0-9_.-]{1,40}")

SAMPLE_SQL = (
    "SELECT json_build_object("
    "'at', extract(epoch FROM clock_timestamp()), "
    "'a', (SELECT coalesce(json_agg(json_build_array(c.class, c.state, c.wait_event_type, c.wait_event, c.n)), "
    "'[]'::json) FROM (SELECT CASE WHEN s.backend_type <> 'client backend' THEN s.backend_type "
    "WHEN r.rolsuper THEN 'superuser' "
    f"WHEN pg_has_role(s.usesysid, '{WRITER_ROLE}', 'MEMBER') THEN 'writer' ELSE 'other' END AS class, "
    "s.state, s.wait_event_type, s.wait_event, count(*) AS n "
    "FROM pg_stat_activity s LEFT JOIN pg_roles r ON r.oid = s.usesysid "
    "WHERE s.pid <> pg_backend_pid() GROUP BY 1, 2, 3, 4) c), "
    "'r', (SELECT coalesce(json_agg(json_build_array(application_name, state, sync_state, "
    "extract(epoch FROM write_lag), extract(epoch FROM flush_lag), extract(epoch FROM replay_lag))), "
    "'[]'::json) FROM pg_stat_replication), "
    "'w', (SELECT json_build_array(wal_records, wal_bytes, wal_buffers_full) FROM pg_stat_wal), "
    "'io', (SELECT json_build_array(sum(writes), sum(write_time), sum(fsyncs), sum(fsync_time)) "
    "FROM pg_stat_io WHERE object = 'wal'))")


def application_name(run_name: str) -> str:
    """The session's name: this run's directory name, checked to be plain before it reaches SQL."""
    if not APPLICATION.fullmatch(run_name.lower()):
        raise ValueError(f"run name {run_name!r} is not a plain identifier")
    return f"{APPLICATION_PREFIX}{run_name.lower()}"


def psql_command(compose: list[str], database: str, application: str) -> list[str]:
    return [*compose, "exec", "-T", "-e", f"PGAPPNAME={application}", "journal-pg",
            "psql", "-X", "-q", "-At", "-U", "postgres", "-d", database]


def terminate_sql(application: str) -> str:
    """The backstop at the end of the run: no backend of the probe outlives it."""
    return ("SELECT count(pg_terminate_backend(pid)) FROM pg_stat_activity "
            f"WHERE application_name = '{application}'")


def watch_script(seconds: float) -> str:
    count = max(1, math.ceil(seconds / SAMPLE_INTERVAL_S))
    return f"{SAMPLE_SQL} \\watch i={SAMPLE_INTERVAL_S:g} c={count}\n"


def parse_line(line: str) -> dict[str, Any] | None:
    """One \\watch line; anything else (a blank separator, a notice) is skipped."""
    text = line.strip()
    if not text.startswith("{"):
        return None
    try:
        sample = json.loads(text)
    except ValueError:
        return None
    if not isinstance(sample, dict) or not isinstance(sample.get("at"), (int, float)):
        return None
    return sample


class Probe:
    """The one session of the run; every failure becomes a `missing` entry, never an exception."""

    def __init__(self, command: Callable[[], tuple[list[str], str]], run_dir: Path, seconds: float,
                 popen: Callable[..., Any] = subprocess.Popen) -> None:
        """`command` gives the psql argv and the session's application name; it runs inside start(), so
        a set-up failure (stand modules, an unusable run name) is a missing reading like any other."""
        self.command, self.path, self.seconds, self.popen = command, run_dir / WAITS_FILE, seconds, popen
        self.application: str | None = None
        self.samples: list[Any] = []
        self.replication: list[Any] = []
        self.io: list[tuple[float, Any]] = []
        self.missing: list[str] = []
        self.process: Any = None
        self.reader: threading.Thread | None = None
        self.stopping = False

    def start(self) -> Probe:
        try:
            argv, self.application = self.command()
            self.process = self.popen(argv, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                      stderr=subprocess.DEVNULL, text=True)
            self.process.stdin.write(watch_script(self.seconds))
            self.process.stdin.close()
        except Exception as error:  # noqa: BLE001 — diagnostic only: no set-up failure may end the run
            self.missing.append(f"probe did not start ({type(error).__name__})")
            return self
        self.reader = threading.Thread(target=self.read, name="journal-wait-probe", daemon=True)
        self.reader.start()
        return self

    def read(self) -> None:
        last_kept = -math.inf
        try:
            with self.path.open("a") as sink:
                for line in self.process.stdout:
                    sample = parse_line(line)
                    if sample is None:
                        continue
                    if sample["at"] - last_kept >= SNAPSHOT_EVERY_S:
                        last_kept = sample["at"]
                        self.replication.append(sample.get("r") or [])
                        self.io.append((float(sample["at"]), sample.get("io")))
                    else:
                        sample = {"at": sample["at"], "a": sample.get("a") or []}
                    sink.write(json.dumps(sample, separators=(",", ":")) + "\n")
                    self.samples.append(analysis.sample_of(sample))
        except (OSError, ValueError) as error:
            self.missing.append(f"probe output failed ({type(error).__name__})")

    def stop(self, sql: Callable[[str], Any] | None = None) -> dict[str, Any]:
        """Ends the session; `sql` (another connection) then terminates any backend left with our name."""
        self.stopping = True
        if self.process is not None:
            code = self.process.poll()
            if code is not None:
                self.missing.append(f"probe session ended before the run did (exit {code})")
            else:
                self.process.terminate()
                try:
                    self.process.wait(timeout=STOP_WAIT_S)
                except subprocess.TimeoutExpired:
                    self.process.kill()
                    self.process.wait(timeout=STOP_WAIT_S)
        if self.reader is not None:
            self.reader.join(timeout=STOP_WAIT_S)
        if sql is not None and self.process is not None and self.application is not None:
            try:
                sql(terminate_sql(self.application))
            except (OSError, ValueError, RuntimeError, subprocess.SubprocessError) as error:
                self.missing.append(f"leftover session check failed ({type(error).__name__})")
        if self.process is not None and not self.samples:
            self.missing.append("no samples")
        return analysis.summarize(self.samples, self.missing, self.replication, self.io)
