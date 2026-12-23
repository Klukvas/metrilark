"""The local staging stand as the drills see it: positive identification, exact
container names, host-process signals and restarts, readiness and store counts.

Identification is positive: the stand lock names this state directory, the
directory holds the stand id the stand wrote, the compose project is
`metrilark-stand-<id>`, and each container is found by its compose project
AND service labels and must carry `metrilark.stand=<id>`. Nothing is
addressed by a name pattern; `metrilark-ci-*`, `metrilark-dev_*` and any other
project never match. Host processes are the PIDs of the stand's stack.env,
checked by start time and command before any signal, and are started again
by `stand_services.start_service`, the function `staging-up.sh` uses.
"""
from __future__ import annotations

import hashlib
import http.client
import importlib.util
import os
import re
import subprocess
import sys
import time
import uuid
from collections.abc import Callable, Mapping, Sequence
from pathlib import Path
from types import ModuleType
from typing import Any

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
STAND_LOCK = Path(os.environ.get("METRILARK_STAND_LOCK", "/tmp/metrilark-stand.lock"))
STAND_LABEL = "metrilark.stand"
STAND_ID = re.compile(r"[0-9a-f]{12}")
BINARIES = {"WORKER": "worker", "INGEST": "ingest"}
PROBE_PORTS = {"ingest": "STAND_INGEST_OPS_PORT", "worker": "STAND_WORKER_OPS_PORT"}
KILL_WAIT_S = 15.0
DOCKER_TIMEOUT_S = 90


def load(name: str, path: Path) -> ModuleType:
    if name not in sys.modules:
        spec = importlib.util.spec_from_file_location(name, path)
        if spec is None or spec.loader is None:
            raise RuntimeError(f"cannot load {path}")
        module = importlib.util.module_from_spec(spec)
        sys.modules[name] = module
        spec.loader.exec_module(module)
    return sys.modules[name]


faults = load("metrilark_chaos_faults", HERE / "faults.py")
stores = load("metrilark_chaos_stores", HERE / "stores.py")


def dev(name: str) -> ModuleType:
    files = {"services": "stand_services.py", "processes": "stack_processes.py",
             "bootstrap": "stand_bootstrap.py", "portfolio": "portfolio_load.py"}
    return load({"services": "metrilark_stand_services", "processes": "metrilark_stack_processes",
                 "bootstrap": "metrilark_stand_bootstrap", "portfolio": "metrilark_portfolio_load"}[name],
                ROOT / "scripts/dev" / files[name])


def load_run() -> ModuleType:
    """tests/load/run.py: its journal helpers, setup steps and the k6 container check."""
    return load("metrilark_load_run", ROOT / "tests/load/run.py")


# --- identification (pure parts tested offline) ---------------------------------------------

def check_identity(services: Mapping[str, str], state_dir: Path, owned: str | None, stopped: bool) -> str:
    """The stand id, only if every fact names the same local staging stand in this directory."""
    stand_id = services.get("STAND_ID", "")
    if not STAND_ID.fullmatch(stand_id):
        raise faults.Refused(f"services.env names no stand id ({stand_id!r}): not a staging-up.sh stand")
    if services.get("STAND_PROJECT") != f"metrilark-stand-{stand_id}":
        raise faults.Refused(f"compose project {services.get('STAND_PROJECT')!r} is not metrilark-stand-{stand_id}")
    if owned is None or owned.strip() != stand_id:
        raise faults.Refused(f"{state_dir}/.metrilark-stand-owned does not name stand {stand_id}")
    if Path(services.get("STAND_STATE_DIR", "")).resolve() != state_dir.resolve():
        raise faults.Refused(f"services.env belongs to {services.get('STAND_STATE_DIR')}, not {state_dir}")
    if stopped:
        raise faults.Refused(f"the stand in {state_dir} is stopped; start it: scripts/dev/staging-up.sh start "
                             f"--state-dir {state_dir}")
    return stand_id


def pick_container(lines: Sequence[str], project: str, stand_id: str, service: str) -> str:
    """One `docker ps` line per container: name|stand label|state. Exactly one must be this stand's."""
    rows = [line.split("|") for line in lines if line.strip()]
    if len(rows) != 1 or len(rows[0]) != 3:
        raise faults.Refused(f"expected exactly one {service} container of {project}, found {len(rows)}")
    name, label, state = rows[0]
    if label != stand_id or not name.startswith(f"{project}-"):
        raise faults.Refused(f"container {name!r} does not carry {STAND_LABEL}={stand_id}")
    if state != "running":
        raise faults.Refused(f"{name} is {state}, not running: the stand is not healthy")
    return name


def check_not_paused(names: Sequence[str]) -> None:
    if names:
        raise faults.Refused(f"stand container(s) are paused, probably by an interrupted drill: {', '.join(names)}; "
                             f"resume them first: docker unpause {' '.join(names)}")


def check_journal_mode(services: Mapping[str, str], required: str | None) -> None:
    """Every drill runs on a stand with the committed journal limits: a drill's numbers on raised ones
    (staging-up.sh up --journal-resources, a load diagnostic) would stand for nothing."""
    resources = services.get("STAND_JOURNAL_RESOURCES")
    if resources:
        raise faults.Refused(f"this stand runs with non-default journal resources ({resources}), a load "
                             "diagnostic; drills need the committed limits: bring the stand up without "
                             "--journal-resources")
    mode = services.get("STAND_JOURNAL", "light")
    if required and mode != required:
        raise faults.Refused(f"this drill needs a stand with --journal {required}; this one has {mode}")


# --- the live stand -------------------------------------------------------------------------

def docker_lines(args: list[str]) -> list[str]:
    result = subprocess.run(["docker", *args], capture_output=True, text=True, timeout=DOCKER_TIMEOUT_S, check=True)
    return result.stdout.splitlines()


class Stand:
    """One identified stand: services, stack.env state and the container of each compose service."""

    def __init__(self, state_dir: Path) -> None:
        guard = load_run().guard
        self.state_dir = state_dir.resolve()
        try:
            guard.check_stand_owner(STAND_LOCK, self.state_dir)
        except guard.Refused as error:
            raise faults.Refused(str(error)) from None
        self.services = dev("services").read_services(self.state_dir / "services.env")
        owned_file = self.state_dir / ".metrilark-stand-owned"
        owned = owned_file.read_text() if owned_file.exists() else None
        self.stand_id = check_identity(self.services, self.state_dir, owned, (self.state_dir / ".stopped").exists())
        self.project = self.services["STAND_PROJECT"]

    def container(self, service: str) -> str:
        lines = docker_lines(["ps", "-a", "--filter", f"label=com.docker.compose.project={self.project}",
                              "--filter", f"label=com.docker.compose.service={service}",
                              "--format", '{{.Names}}|{{.Label "' + STAND_LABEL + '"}}|{{.State}}'])
        return pick_container(lines, self.project, self.stand_id, service)

    def paused(self) -> list[str]:
        return docker_lines(["ps", "--filter", f"label={STAND_LABEL}={self.stand_id}", "--filter", "status=paused",
                             "--format", "{{.Names}}"])

    def state(self) -> dict[str, str]:
        return dev("bootstrap").running_state(self.state_dir, dev("processes"))

    def processes_ours(self) -> list[str]:
        """Roles whose recorded PID is not the process the stand started (empty when all are)."""
        processes, state = dev("processes"), self.state()
        return [role for role in processes.recorded_roles(state)
                if not processes.is_ours(*processes.recorded_process(state, role))]

    def ready(self, probe: str) -> int | str:
        try:
            return int(dev("processes").http_status(int(self.services[PROBE_PORTS[probe]]), "/readyz"))
        except (OSError, http.client.HTTPException):
            return "error"


def binary_identity(path: Path) -> dict[str, Any]:
    status = path.stat()
    digest = hashlib.sha256()
    with path.open("rb") as source:
        for block in iter(lambda: source.read(1 << 20), b""):
            digest.update(block)
    return {"path": str(path), "size": status.st_size, "mtime": status.st_mtime, "sha256": digest.hexdigest()}


def check_binary_not_newer(role: str, mtime: float, started: str) -> None:
    """The build in STAND_BIN_DIR is shared: one rebuilt after the process started is not its binary."""
    try:
        started_at = time.mktime(time.strptime(started, "%a %b %d %H:%M:%S %Y"))
    except ValueError:
        raise faults.Refused(f"{role}: cannot read the process start time {started!r}") from None
    # ps gives whole seconds: one second of slack for a build finished in the start second.
    if mtime > started_at + 1:
        raise faults.Refused(f"{role}: {BINARIES[role]} changed after the process started; a restart would run "
                             f"another build. Restart the stand first: scripts/dev/staging-up.sh stop and start")


def binaries_before(stand: "Stand", roles: Sequence[str]) -> dict[str, dict[str, Any]]:
    """Each role's binary must be the build its running process started from; its identity is kept
    so that the restart after the fault runs the same file."""
    processes, state, found = dev("processes"), stand.state(), {}
    for role in roles:
        identity = binary_identity(Path(stand.services["STAND_BIN_DIR"]) / BINARIES[role])
        _, _, started = processes.recorded_process(state, role)
        check_binary_not_newer(role, identity["mtime"], started)
        found[role] = identity
    return found


def check_binary_unchanged(role: str, expected: Mapping[str, Any], actual: Mapping[str, Any]) -> None:
    if dict(expected) != dict(actual):
        raise RuntimeError(f"{role}: the binary changed during the drill ({expected} → {actual}); not restarting it")


class StandOps:
    """faults.Ops on the real stand. `binaries` holds each role's binary identity taken before the drill."""

    def __init__(self, stand: Stand, binaries: Mapping[str, Mapping[str, Any]] | None = None) -> None:
        self.stand = stand
        self.binaries = dict(binaries or {})

    def binary(self, role: str) -> Path:
        path = Path(self.stand.services["STAND_BIN_DIR"]) / BINARIES[role]
        expected = self.binaries.get(role)
        if expected is None:
            raise RuntimeError(f"{role}: no binary identity was taken before the drill; not restarting it")
        check_binary_unchanged(role, expected, binary_identity(path))
        return path

    def docker(self, args: list[str]) -> str:
        result = subprocess.run(["docker", *args], capture_output=True, text=True, timeout=DOCKER_TIMEOUT_S)
        if result.returncode:
            raise RuntimeError(f"docker {' '.join(args)} failed: {result.stderr.strip()}")
        return result.stdout

    def signal_role(self, role: str, signum: int) -> None:
        processes, state = dev("processes"), self.stand.state()
        pid, marker, started = processes.recorded_process(state, role)
        if not processes.is_ours(pid, marker, started):
            raise RuntimeError(f"{role} (pid {pid}) is not the process the stand started; not signalling it")
        os.kill(pid, signum)
        deadline = time.monotonic() + KILL_WAIT_S
        while processes.is_ours(pid, marker, started):
            if time.monotonic() > deadline:
                raise RuntimeError(f"{role} (pid {pid}) still runs {KILL_WAIT_S:.0f} s after signal {signum}")
            time.sleep(0.2)

    def restart_role(self, role: str) -> None:
        """As the stand starts it: stand_services.start_service with the stand's build, settings and log."""
        processes, state = dev("processes"), self.stand.state()
        if processes.is_ours(*processes.recorded_process(state, role)):
            return  # still the stand's own process: nothing to start
        dev("services").start_service(processes, role, self.binary(role), self.stand.services, state,
                                      self.stand.state_dir / "live/logs")

    def start_role_unready(self, role: str) -> None:
        """start_service without the wait for readiness: the same build, settings, log and stack.env
        record, for a process that is expected to stay unready while a store is paused."""
        processes, state, stand_services = dev("processes"), self.stand.state(), dev("services")
        services, binary = self.stand.services, self.binary(role)
        probe_name, _ = stand_services.readiness(role)
        values = {f"METRILARK_LIVE_{probe_name}_PORT": services[f"STAND_{probe_name}_PORT"]}
        if role in ("API", "INGEST", "INGEST_B"):
            values[f"METRILARK_LIVE_{role}_PORT"] = services[f"STAND_{role}_PORT"]
        log = self.stand.state_dir / "live/logs" / f"{role.lower().replace('_', '-')}.log"
        env = stand_services.process_env(stand_services.settings_for(role, services), os.environ)
        processes.start_process([str(binary)], env, Path(services["STAND_REPO"]), log, state, role, str(binary),
                                **values)


def wait_healthy(stand: Stand, timeout: float) -> list[str]:
    """Problems still present after `timeout`; empty when the stand is whole again."""
    deadline = time.monotonic() + timeout
    while True:
        problems = [f"{probe} /readyz {status}" for probe in PROBE_PORTS
                    if (status := stand.ready(probe)) != 200]
        problems += [f"paused: {name}" for name in stand.paused()]
        problems += [f"process {role} is not the stand's" for role in stand.processes_ours()]
        if not problems or time.monotonic() > deadline:
            return problems
        time.sleep(2)


# --- store reads (after the fault is undone) --------------------------------------------------

def journal_sql(services: Mapping[str, str]) -> Callable[[str], str]:
    return lambda query: load_run().journal_sql(dict(services), query)


def journal_ids(services: Mapping[str, str], organization: uuid.UUID, since_epoch: float,
                ids: Sequence[str]) -> dict[str, Any]:
    return stores.journal_ids(journal_sql(services), organization, since_epoch, ids)


def clickhouse_ids(state_dir: Path, organization: uuid.UUID, ids: Sequence[str]) -> dict[str, Any]:
    return stores.clickhouse_ids(dev("portfolio"), state_dir, organization, ids)


def check_not_degraded(services: Mapping[str, str]) -> None:
    try:
        stores.check_not_degraded(stores.last_durability(journal_sql(services)))
    except stores.Degraded as error:
        raise faults.Refused(str(error)) from None


def journal_clock(services: Mapping[str, str]) -> float:
    return float(load_run().journal_epoch(services))


def organization_uuid(organization: str) -> uuid.UUID:
    return dev("portfolio").typeid_uuid(organization)


def target_facts(services: Mapping[str, str]) -> dict[str, Any]:
    return {"ingest_port": int(services["STAND_INGEST_PORT"]), "https_port": int(services["STAND_HTTPS_PORT"]),
            "ingest_host": services["STAND_INGEST_HOST"], "journal": services.get("STAND_JOURNAL", "light"),
            "ingest_replicas": services.get("STAND_INGEST_REPLICAS", "1")}
