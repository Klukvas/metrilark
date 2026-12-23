"""Is the environment still there? The evidence that makes a load run INVALID rather than FAIL.

The first steady_500 attempt (docs/reviews/performance.md) lost the Docker
Desktop VM's network bridge 80 s in: the host processes lost both databases,
ingest answered 503 for 28 minutes, and the runner could only crash at its
final `docker compose` step. Such a run says nothing about the product, so it
gets its own outcome, INVALID (exit code 4), from positive evidence only. An
outage the product's own load could have caused stays the product's.

Each probe reads:
- Docker: `docker version`. A refusal or an error (non-zero exit: connection
  refused, an API error) is the engine gone. A plain timeout is not: a VM
  saturated by the load can answer slowly while ingest still serves. A timeout
  counts only when a database is silent too (below), and even then the
  database's container is inspected: a starved VM may have killed it.
- Each database the stand's processes use (journal_db, control_db): silent
  when ingest's /readyz fails its check AND the host gets no answer to a
  PostgreSQL SSLRequest on its port (/readyz alone also fails when the
  product exhausts its own pool while the database answers).
- For a silent database while Docker answers: `docker inspect` of its
  container. Running, not OOM-killed and with the restart count it had when
  the run started means the network path is down: INVALID evidence. Not
  running, OOM-killed or restarted means the database died under the load:
  a sizing finding, verdict FAIL with the reason «database died under load».
  Without a start baseline the restart count is not used. Docker slow and no
  container state either: INVALID, the reason saying so for a human to re-judge.

LOST_AFTER consecutive probes with evidence end the run early (k6 stopped);
any «died» probe among them makes it FAIL, otherwise INVALID. A Docker step
after k6 that fails is judged by LOST_AFTER probes made right after it;
without such evidence the error is the harness's (exit code 2).
"""
from __future__ import annotations

import json
import socket
import struct
import subprocess
import time
import urllib.error
import urllib.request
from collections.abc import Callable
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, TypeVar

EXIT_INVALID = 4
EXIT_FAIL = 1
DOCKER_TIMEOUT_S = 10.0
DATABASE_TIMEOUT_S = 3.0
READYZ_TIMEOUT_S = 5.0
LOST_AFTER = 3
CONFIRM_EVERY_S = 5.0
DOCKER_OK, DOCKER_REFUSED, DOCKER_TIMEOUT = "answers", "refused", "timeout"
# readyz check → (services.env port key, compose service of its container)
DATABASES = {"journal_db": ("STAND_JOURNAL_PORT", "journal-pg"), "control_db": ("STAND_CONTROL_PG_PORT", "control-pg")}
SSL_REQUEST = struct.pack("!ii", 8, 80877103)  # PostgreSQL answers b"S" or b"N" before any login
ENGINE_GONE = "not obtainable: the Docker engine does not answer"
VM_MEMORY_NOTE = ("the runner sees only the Docker VM's CPU count and total memory (docker info); memory inside the "
                  "VM (database containers, Docker Desktop's own processes such as vpnkit-bridge) is not visible to it")
STEP_ERRORS = (OSError, ValueError, RuntimeError, subprocess.SubprocessError)

T = TypeVar("T")


class RunStopped(Exception):
    """The run ended early on evidence; `status` says whose failure it was."""
    status = "INVALID"
    exit_code = EXIT_INVALID
    meaning = ""  # a subclass that knows more says it; else MEANING[status]

    def __init__(self, reason: str, first_failed_at: float, evidence: list[str],
                 containers: dict[str, Any] | None = None) -> None:
        super().__init__(reason)
        self.reason, self.first_failed_at, self.evidence = reason, first_failed_at, evidence
        self.containers = containers or {}


class EnvironmentLost(RunStopped):
    """INVALID: the environment went away; the run says nothing about the product."""


class DatabaseDied(RunStopped):
    """FAIL: a database container stopped, was OOM-killed or restarted under the product's load."""
    status = "FAIL"
    exit_code = EXIT_FAIL


class GeneratorDied(RunStopped):
    """INVALID: k6 itself was killed; what it sent before says nothing about the product."""
    meaning = ("the load generator died, not the product; no product verdict comes from this run: repeat it once "
               "the generator fits its memory limit")


# 128 + SIGKILL: what `docker run` returns when the kernel's OOM killer (the container's limit or the
# whole Docker VM) took k6. k6 itself exits 99 when a threshold fails and writes its summary first.
KILLED_EXIT = 137


def generator_died(exit_code: Any, container: dict[str, Any] | None, has_summary: bool,
                   ended_at: float) -> GeneratorDied | None:
    """The run ends INVALID when k6 was OOM-killed (docker inspect), or killed by SIGKILL before it
    wrote a summary: an OOM in the VM outside the container's limit leaves OOMKilled false. Any
    other exit, a failed threshold included, stays with the verdict."""
    oom_killed = bool(container and container.get("oom_killed"))
    if not oom_killed and not (exit_code == KILLED_EXIT and not has_summary):
        return None
    how = "docker inspect: OOMKilled" if oom_killed else f"exit {KILLED_EXIT} (SIGKILL) without a k6 summary"
    evidence = [f"k6 exit {exit_code}", f"k6 container: {container if container else 'not inspectable'}",
                f"summary.json {'written' if has_summary else 'missing'}"]
    return GeneratorDied(f"load generator ran out of memory ({how})", ended_at, evidence)


@dataclass(frozen=True)
class Probe:
    at: float
    failures: tuple[str, ...]  # evidence that the environment is gone
    died: tuple[str, ...] = ()  # evidence that a database died under the load
    notes: tuple[str, ...] = ()  # read, but not evidence (a lone Docker timeout)
    containers: dict[str, Any] = field(default_factory=dict)  # docker inspect of silent databases


def docker_state(run: Callable[..., Any] = subprocess.run) -> tuple[str, str]:
    """(DOCKER_OK | DOCKER_REFUSED | DOCKER_TIMEOUT, detail) of `docker version`."""
    try:
        result = run(["docker", "version", "--format", "{{.Server.Version}}"], capture_output=True, text=True,
                     timeout=DOCKER_TIMEOUT_S, check=False)
    except subprocess.TimeoutExpired:
        return DOCKER_TIMEOUT, f"`docker version` gave no answer in {DOCKER_TIMEOUT_S:.0f} s"
    except OSError as error:
        return DOCKER_REFUSED, f"`docker version` could not start ({error})"
    if result.returncode != 0 or not result.stdout.strip():
        detail = (result.stderr or "").strip().splitlines()[-1:] or ["no server version"]
        return DOCKER_REFUSED, f"`docker version` failed ({detail[0][:160]})"
    return DOCKER_OK, result.stdout.strip()


def database_answers(port: int, timeout: float = DATABASE_TIMEOUT_S) -> bool:
    """A PostgreSQL SSLRequest from the host: any server answers one byte, no credentials needed."""
    try:
        with socket.create_connection(("127.0.0.1", port), timeout=timeout) as connection:
            connection.settimeout(timeout)
            connection.sendall(SSL_REQUEST)
            return connection.recv(1) in (b"S", b"N")
    except OSError:
        return False


def readyz_checks(port: int) -> dict[str, str] | None:
    """ingest's /readyz checks by name; None when it gives no readable report."""
    try:
        with urllib.request.urlopen(f"http://127.0.0.1:{port}/readyz", timeout=READYZ_TIMEOUT_S) as response:
            body = response.read()
    except urllib.error.HTTPError as error:  # 503 still carries the report
        with error:
            body = error.read()
    except (OSError, ValueError):
        return None
    try:
        checks = json.loads(body).get("checks")
    except (ValueError, AttributeError):
        return None
    return {str(name): str(status) for name, status in checks.items()} if isinstance(checks, dict) else None


def container_state(name: str, run: Callable[..., Any] = subprocess.run) -> dict[str, Any] | None:
    """State, OOMKilled and RestartCount of a container; None when docker inspect gives none."""
    try:
        result = run(["docker", "inspect", "--format", "{{.State.Status}} {{.State.OOMKilled}} {{.RestartCount}}",
                      name], capture_output=True, text=True, timeout=DOCKER_TIMEOUT_S, check=False)
    except (OSError, subprocess.SubprocessError):
        return None
    fields = result.stdout.split() if result.returncode == 0 else []
    if len(fields) != 3 or not fields[2].isdigit():
        return None
    return {"status": fields[0], "oom_killed": fields[1] == "true", "restart_count": int(fields[2])}


def container_name(services: dict[str, str], service: str) -> str:
    """Compose v2 names the first replica <project>-<service>-1."""
    return f"{services['STAND_PROJECT']}-{service}-1"


@dataclass(frozen=True)
class Probes:
    """The machine seams; offline tests pass fakes."""
    docker: Callable[[], tuple[str, str]] = docker_state
    database: Callable[[int], bool] = database_answers
    readyz: Callable[[int], dict[str, str] | None] = readyz_checks
    inspect: Callable[[str], dict[str, Any] | None] = container_state
    clock: Callable[[], float] = time.time


def restart_baseline(services: dict[str, str], probes: Probes = Probes()) -> dict[str, int | None]:
    """Each database container's restart count when the run starts."""
    counts = {}
    for _, service in DATABASES.values():
        state = probes.inspect(container_name(services, service)) if "STAND_PROJECT" in services else None
        counts[service] = state["restart_count"] if state else None
    return counts


def baseline_facts(baseline: dict[str, int | None]) -> dict[str, int | str]:
    """For facts.json: each database container's restart count before k6, or why it is missing."""
    return {service: count if count is not None else "unavailable" for service, count in baseline.items()}


def died(state: dict[str, Any], baseline: int | None) -> bool:
    """Without a baseline a restart count says nothing (it may predate the run): only State and OOMKilled."""
    restarted = baseline is not None and state["restart_count"] > baseline
    return state["status"] != "running" or state["oom_killed"] or restarted


def silent_databases(services: dict[str, str], probes: Probes) -> list[tuple[str, str]]:
    """(check, description) of each database ingest fails AND the host cannot reach."""
    checks = probes.readyz(int(services["STAND_INGEST_OPS_PORT"])) or {}
    silent = []
    for name, (port_key, _) in DATABASES.items():
        status = checks.get(name)
        if status in (None, "ok") or port_key not in services:
            continue
        if not probes.database(int(services[port_key])):
            silent.append((name, f"{name}: ingest /readyz says {status!r} and the host gets no answer to a "
                                 f"PostgreSQL SSLRequest on its port {services[port_key]}"))
    return silent


def probe_once(services: dict[str, str], baseline: dict[str, int | None] | None = None,
               probes: Probes = Probes()) -> Probe:
    at = probes.clock()
    docker, detail = probes.docker()
    silent = silent_databases(services, probes)
    failures: list[str] = []
    died_now: list[str] = []
    notes: list[str] = []
    containers: dict[str, Any] = {}
    if docker == DOCKER_REFUSED:
        failures.append(f"docker engine refused: {detail}")
    elif docker == DOCKER_TIMEOUT and not silent:
        notes.append(f"docker timed out: {detail}; not counted, no database corroborates it")
    slow = f"docker timed out ({detail}); " if docker == DOCKER_TIMEOUT else ""
    for name, description in silent:
        service = DATABASES[name][1]
        if docker == DOCKER_REFUSED:
            containers[service] = ENGINE_GONE
            failures.append(description)
            continue
        # Also when Docker is slow: a VM starved by the load may have OOM-killed the database itself.
        state = probes.inspect(container_name(services, service))
        if state is None and slow:
            containers[service] = "not obtainable: docker inspect gave no state while Docker is slow"
            failures.append(f"Docker slow and the database silent, container state unknown: {slow}{description}")
            continue
        if state is None:
            containers[service] = "not obtainable: docker inspect gave no state"
            notes.append(f"{description}; container state unknown, not counted")
            continue
        start = (baseline or {}).get(service)
        containers[service] = {**state, "restart_count_at_start": start if start is not None else "unavailable"}
        if died(state, start):
            died_now.append(f"{slow}{description}; container {service}: {state['status']}, OOMKilled "
                            f"{state['oom_killed']}, restarts {start} → {state['restart_count']}")
        else:
            unchanged = "restarts unchanged" if start is not None else "restart baseline unavailable"
            failures.append(f"{slow}{description}; container {service} running, not OOM-killed, {unchanged}: "
                            f"the network path is down, not the database")
    return Probe(at, tuple(failures), tuple(died_now), tuple(notes), containers)


@dataclass
class Watch:
    """Consecutive probes with evidence; LOST_AFTER of them in a row end the run."""
    probe: Callable[[], Probe]
    needed: int = LOST_AFTER
    streak: list[Probe] = field(default_factory=list)

    def observe(self) -> Probe:
        result = self.probe()
        self.streak = [*self.streak, result] if result.failures or result.died else []
        return result

    def lost(self) -> RunStopped | None:
        if len(self.streak) < self.needed:
            return None
        first = self.streak[0]
        containers = {service: state for probe in self.streak for service, state in probe.containers.items()}
        died_lines = [f"{utc(probe.at)} {line}" for probe in self.streak for line in probe.died]
        if died_lines:
            return DatabaseDied(f"database died under load: {died_lines[0].split(' ', 1)[1]}", first.at,
                                died_lines, containers)
        evidence = [f"{utc(probe.at)} {failure}" for probe in self.streak for failure in probe.failures]
        return EnvironmentLost(f"{self.needed} probes in a row failed: {'; '.join(first.failures)}", first.at,
                               evidence, containers)


def confirmed_loss(probe: Callable[[], Probe], sleep: Callable[[float], None] = time.sleep) -> Watch:
    """LOST_AFTER probes CONFIRM_EVERY_S apart, stopping at the first without evidence."""
    watch = Watch(probe)
    for index in range(LOST_AFTER):
        if index:
            sleep(CONFIRM_EVERY_S)
        result = watch.observe()
        if not (result.failures or result.died):
            break
    return watch


def docker_step(name: str, step: Callable[[], T], probe: Callable[[], Probe],
                sleep: Callable[[float], None] = time.sleep) -> T:
    """A step that needs Docker: on failure, INVALID or FAIL when the probes confirm why, else re-raised."""
    try:
        return step()
    except STEP_ERRORS as error:
        stopped = confirmed_loss(probe, sleep).lost()
        if stopped is None:
            raise
        raise type(stopped)(f"{name} failed ({type(error).__name__}: {str(error)[:200]}) and {stopped.reason}",
                            stopped.first_failed_at, stopped.evidence, stopped.containers) from error


def docker_vm(info: str) -> dict[str, Any]:
    """`docker info` ("5 cpus, 10697711616 bytes, server …"): CPU and memory of the VM, and what the
    runner cannot see inside it."""
    fields = info.split()
    numbers = [int(word) for word in fields[:3:2] if word.isdigit()]
    cpus, memory = numbers if len(numbers) == 2 else (None, None)
    return {"docker_vm": info, "docker_vm_cpus": cpus, "docker_vm_memory_bytes": memory,
            "docker_vm_memory_note": VM_MEMORY_NOTE}


def utc(epoch: float) -> str:
    return time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(epoch))


def measured_before(rows: list[dict[str, Any]], first_failed_at: float, summary: dict[str, Any]) -> dict[str, Any]:
    """What the run measured before the first probe with evidence: sampler rows, k6's summary."""
    held = [row for row in rows if row["at"] < first_failed_at
            and not row.get("environment_failures") and not row.get("database_died")]
    counters = ("ingest_accepted_events", "ingest_input_events", "freshness_lag_s")
    last = held[-1] if held else {}
    peaks: dict[str, float] = {}
    for row in held:
        for role, values in row.get("processes", {}).items():
            peaks[role] = max(peaks.get(role, 0.0), values["rss_mib"])
    metrics = summary.get("metrics", {})
    k6 = {name: metrics[name].get("values", metrics[name]) for name in
          ("http_reqs", "accepted_requests", "refused_unavailable", "dropped_iterations") if name in metrics}
    return {"samples": len(held), "seconds": round(last["at"] - held[0]["at"], 1) if held else 0.0,
            "last_sample_at": utc(last["at"]) if held else None,
            **{key: last.get(key) for key in counters}, "rss_peak_mib": peaks,
            "k6_summary": k6 or "none: k6 was stopped before writing it"}


MEANING = {"INVALID": "the environment went away; the run says nothing about the product: repeat it on a fresh "
                      "Docker engine",
           "FAIL": "a database died under the product's load: a sizing finding of the product"}


def write_stopped(profile: str, run_dir: Path, facts: dict[str, Any], stopped: RunStopped) -> None:
    """verdict.json/verdict.md/facts.json of a run that ended early on evidence (INVALID or FAIL)."""
    summary_path = run_dir / "summary.json"
    summary = json.loads(summary_path.read_text()) if summary_path.exists() else {}
    rows = [json.loads(line) for line in (run_dir / "samples.jsonl").read_text().splitlines() if line] \
        if (run_dir / "samples.jsonl").exists() else []
    before = measured_before(rows, stopped.first_failed_at, summary)
    verdict = {"profile": profile, "status": stopped.status, "reason": stopped.reason,
               "first_failed_probe_at": utc(stopped.first_failed_at),
               "first_failed_probe_epoch": stopped.first_failed_at, "evidence": stopped.evidence,
               "database_containers": stopped.containers or "no database was silent", "measured_before": before,
               "meaning": stopped.meaning or MEANING[stopped.status]}
    stored = {key: value for key, value in facts.items() if key != "rows"}
    (run_dir / "facts.json").write_text(json.dumps({**stored, "stopped": verdict}, indent=1, default=str) + "\n")
    (run_dir / "verdict.json").write_text(json.dumps(verdict, indent=1, default=str) + "\n")
    lines = [f"# {profile}: {stopped.status}", "", f"{verdict['meaning'].capitalize()}.", "",
             f"- reason: {stopped.reason}", f"- first failed probe: {utc(stopped.first_failed_at)}",
             *(f"- evidence: {line}" for line in stopped.evidence),
             f"- database containers: {json.dumps(verdict['database_containers'], default=str)}",
             f"- measured before it: {json.dumps(before, default=str)}", ""]
    (run_dir / "verdict.md").write_text("\n".join(lines))
