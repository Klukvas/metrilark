#!/usr/bin/env python3
"""Step ch-upgrade-smoke (ticket 4-11): the ClickHouse LTS upgrade and its rollback on a scratch server.

    python3 -I tests/upgrade/run.py --run-dir <dir>   the CI step
    python3 -I tests/upgrade/run.py --plan            print the images and the mode, start nothing

METRILARK_CH_UPGRADE_TARGET selects the target: a version tag (27.3) or a full
clickhouse/clickhouse-server:<tag>[@sha256:<digest>] reference. Unset, there is
no default guess: the step then runs the same-version restart round trip,
which proves the harness only, and says so.

In order, on one named volume, in containers named metrilark-ci-chup-<run>-*:

  1. CURRENT image (the pin of docker-compose.dev.yml) with the repository's
     config/clickhouse files; `metrilark migrate-clickhouse` creates the real
     schema; the tables are seeded as the ch-backup step seeds them
     (generateRandom, fixed seed); snapshot A: schema lines, rows and content
     checksum per table, the fixed report queries.
  2. Clean stop, then a cold copy of the volume: the pre-upgrade copy.
  3. TARGET image on the same volume; wait until healthy; `migrate-clickhouse`
     again (nothing to apply); snapshot B; A against B.
  4. Rollback, two ways. Informational: the CURRENT image on the upgraded
     volume (a downgrade in place; the runbook does not promise it). Compared:
     the CURRENT image on the pre-upgrade copy; snapshot C; A against C.

The copy of step 2 is a cold file copy of the data directory, not a
clickhouse-backup archive: the backup chain itself (FREEZE, age, S3, restore)
is proven by ch-backup and restore-drill, on one version. Containers and
volumes carry the label metrilark.ch-upgrade=<run> and are always removed.
Nothing here is a secret: the passwords are random per run, held in a 0600
env-file that is deleted at the end.
"""
from __future__ import annotations

import argparse
import importlib.util
import json
import os
import secrets
import shutil
import subprocess
import sys
import time
from collections.abc import Callable, Sequence
from dataclasses import dataclass
from pathlib import Path
from types import ModuleType

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import upgrade_plan as plan  # noqa: E402  (after the path: the harness is run with -I)

ROOT = plan.ROOT
PREFIX = "metrilark-ci-chup"
LABEL_KEY = "metrilark.ch-upgrade"
DATABASE = "metrilark"
DOCKER_TIMEOUT = 600
STOP_TIMEOUT = 120
HEALTH_SECONDS = 180
MIN_FREE_GIB = 10
PASSWORD_KINDS = ("MIGRATION", "WORKER", "BUILDER", "QUERY_RO", "MAINT", "REPROCESS", "BACKUP")
# The e2e-golden stand file: TTL merges stay off across restarts. The seeded
# dates lie far from the server clock and TTL would drop them between snapshots.
TTL_CONFIG = ROOT / "tests/e2e-golden/clickhouse-ttl.xml"
MIGRATED = "clickhouse migrations applied\n"

SCHEMA_SQL = (
    "SELECT line FROM ("
    " SELECT concat('column | ', table, ' | ', name, ' | ', type, ' | ', toString(position)) AS line"
    " FROM system.columns WHERE database = {db:String}"
    " UNION ALL"
    " SELECT concat('table | ', name, ' | ', engine, ' | ', sorting_key, ' | ', engine_full) AS line"
    " FROM system.tables WHERE database = {db:String}"
    ") ORDER BY line FORMAT TSV")
# The report queries: the engines and functions the schema and the reports use
# (FINAL on ReplacingMergeTree, Map functions, tz conversion, uniq*, argMax).
REPORT_QUERIES: tuple[tuple[str, str], ...] = (
    ("raw_final_totals", "SELECT count(), uniqExact(event_id), sumIf(batch_index, late), max(ver) "
                         f"FROM {DATABASE}.events_raw FINAL"),
    ("staging_final_totals", f"SELECT count(), max(ver) FROM {DATABASE}.events_raw_staging FINAL"),
    ("raw_hourly", "SELECT toStartOfHour(accepted_at) AS h, count() "
                   f"FROM {DATABASE}.events_raw GROUP BY h ORDER BY h LIMIT 50"),
    ("raw_property_keys", "SELECT arrayJoin(mapKeys(properties)) AS k, count() "
                          f"FROM {DATABASE}.events_raw GROUP BY k ORDER BY k LIMIT 50"),
    ("raw_filtered_map", "SELECT sum(length(mapKeys(mapFilter((k, v) -> k != '', properties)))) "
                         f"FROM {DATABASE}.events_raw"),
    ("raw_latest_path", f"SELECT argMax(path, ver) FROM {DATABASE}.events_raw"),
    ("raw_zone_range", "SELECT min(toTimeZone(accepted_at, 'Europe/Berlin')), "
                       f"max(toTimeZone(accepted_at, 'Europe/Berlin')) FROM {DATABASE}.events_raw"),
    ("raw_visitors", f"SELECT uniq(visitor_id), uniqExact(visitor_id) FROM {DATABASE}.events_raw"),
    # The other table families, so the comparison does not rest on events_raw alone.
    ("visits_totals", "SELECT count(), sum(events), sum(pageviews), sumIf(duration_us, is_bounce), "
                      f"uniqExact(visitor_id) FROM {DATABASE}.visits"),
    ("visits_paths", f"SELECT arrayJoin(paths) AS p, count() FROM {DATABASE}.visits GROUP BY p ORDER BY p LIMIT 50"),
    ("agg_day_totals", f"SELECT count(), sum(visitors), sum(pageviews), max(built_at) FROM {DATABASE}.agg_day"),
    ("quarantine_final", f"SELECT count(), uniqExact(event_id), max(ver) FROM {DATABASE}.quarantine FINAL"),
)


def load(name: str, path: Path) -> ModuleType:
    if name not in sys.modules:
        spec = importlib.util.spec_from_file_location(name, path)
        if spec is None or spec.loader is None:
            raise RuntimeError(f"Cannot load {path}")
        module = importlib.util.module_from_spec(spec)
        sys.modules[name] = module
        spec.loader.exec_module(module)
    return sys.modules[name]


def docker(*args: str, check: bool = True, timeout: int = DOCKER_TIMEOUT) -> subprocess.CompletedProcess[str]:
    result = subprocess.run(["docker", *args], capture_output=True, text=True, timeout=timeout)
    if check and result.returncode:
        raise RuntimeError(f"docker {args[0]} failed ({result.returncode}): {(result.stderr or result.stdout).strip()[-600:]}")
    return result


Docker = Callable[..., "subprocess.CompletedProcess[str]"]


@dataclass(frozen=True)
class Server:
    role: str
    name: str
    image: str
    client: object  # stand_backup_checks.ClickHouse


class Fixture:
    """What one run creates, and its removal; nothing else is ever touched."""

    def __init__(self, run_id: str, run_dir: Path, runner: Docker = docker) -> None:
        self.run_id, self.run_dir, self.docker = run_id, run_dir, runner
        self.label = f"{LABEL_KEY}={run_id}"
        self.containers: list[str] = []
        self.volumes: list[str] = []
        self.env_file = run_dir / "clickhouse.env"
        self.password = ""

    def name(self, role: str) -> str:
        return f"{PREFIX}-{self.run_id}-{role}"

    def write_env_file(self) -> None:
        passwords = {kind: secrets.token_hex(16) for kind in PASSWORD_KINDS}
        self.password = passwords["MIGRATION"]
        lines = [f"METRILARK_DEV_CLICKHOUSE_{kind}_PASSWORD={value}" for kind, value in passwords.items()]
        lines += [f"CLICKHOUSE_PASSWORD={self.password}", "CLICKHOUSE_USER=metrilark", f"CLICKHOUSE_DB={DATABASE}",
                  "CLICKHOUSE_SKIP_USER_SETUP=1", "CLICKHOUSE_DEFAULT_ACCESS_MANAGEMENT=0"]
        descriptor = os.open(self.env_file, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        with os.fdopen(descriptor, "w") as handle:
            handle.write("\n".join(lines) + "\n")

    def volume(self, role: str) -> str:
        name = self.name(role)
        self.volumes.append(name)
        self.docker("volume", "create", "--label", self.label, name)
        return name

    def copy_volume(self, image: str, source: str, target: str) -> None:
        name = self.name("copy")
        self.containers.append(name)
        self.docker("run", "--rm", "--pull=never", "--name", name, "--label", self.label, "--user", "0",
                    "--entrypoint", "cp", "-v", f"{source}:/from:ro", "-v", f"{target}:/to", image,
                    "-a", "/from/.", "/to/")

    def start(self, role: str, image: str, volume: str) -> Server:
        clickhouse = load("stand_backup_checks", ROOT / "scripts/ci/stand_backup_checks.py")
        name = self.name(role)
        self.containers.append(name)
        self.docker("run", "-d", "--pull=never", "--name", name, "--label", self.label, "--cpus", "2",
                    "--memory", "2g", "--ulimit", "nofile=262144:262144", "-p", "127.0.0.1::8123",
                    "--env-file", str(self.env_file), "-v", f"{volume}:/var/lib/clickhouse",
                    "-v", f"{ROOT / 'config/clickhouse/server.xml'}:/etc/clickhouse-server/config.d/metrilark.xml:ro",
                    "-v", f"{TTL_CONFIG}:/etc/clickhouse-server/config.d/zz-upgrade-ttl.xml:ro",
                    "-v", f"{ROOT / 'config/clickhouse/users.xml'}:/etc/clickhouse-server/users.xml:ro", image)
        port = int(self.docker("port", name, "8123/tcp").stdout.strip().splitlines()[0].rsplit(":", 1)[1])
        return Server(role, name, image, clickhouse.ClickHouse(port, "metrilark", self.password))

    def running(self, server: Server) -> bool:
        result = self.docker("inspect", "-f", "{{.State.Running}}", server.name, check=False)
        return result.returncode == 0 and result.stdout.strip() == "true"

    def save_logs(self, server: Server) -> None:
        result = self.docker("logs", server.name, check=False)
        logs = self.run_dir / "logs"
        logs.mkdir(exist_ok=True)
        (logs / f"{server.role}.log").write_text(result.stdout + result.stderr)

    def stop(self, server: Server) -> None:
        self.docker("stop", "-t", str(STOP_TIMEOUT), server.name, timeout=STOP_TIMEOUT + 60)
        self.save_logs(server)

    def stop_quietly(self, server: Server) -> None:
        """Stops a container whatever state it is in; a failure here is for cleanup() to report."""
        self.docker("stop", "-t", str(STOP_TIMEOUT), server.name, check=False, timeout=STOP_TIMEOUT + 60)
        self.save_logs(server)

    def cleanup(self) -> list[str]:
        """Removes only what this run created; then looks for anything its label still finds."""
        problems = []
        for name in self.containers:
            if self.docker("rm", "-f", "-v", name, check=False).returncode and self.exists("container", name):
                problems.append(f"cleanup: container {name} was not removed")
        for name in self.volumes:
            if self.docker("volume", "rm", "-f", name, check=False).returncode and self.exists("volume", name):
                problems.append(f"cleanup: volume {name} was not removed")
        leftovers = self.docker("ps", "-aq", "--filter", f"label={self.label}", check=False).stdout.split()
        leftovers += self.docker("volume", "ls", "-q", "--filter", f"label={self.label}", check=False).stdout.split()
        if leftovers:
            problems.append(f"cleanup: {len(leftovers)} labelled object(s) left: {' '.join(leftovers)}")
        return problems

    def exists(self, kind: str, name: str) -> bool:
        args = ("inspect", name) if kind == "container" else ("volume", "inspect", name)
        return self.docker(*args, check=False).returncode == 0


def foreign_leftovers(runner: Docker = docker) -> list[str]:
    """Objects of ANY run under the label key: a crashed earlier run. Reported, never deleted here."""
    containers = runner("ps", "-a", "--filter", f"label={LABEL_KEY}", "--format", "{{.Names}}", check=False).stdout.split()
    volumes = runner("volume", "ls", "--filter", f"label={LABEL_KEY}", "--format", "{{.Name}}", check=False).stdout.split()
    if not containers and not volumes:
        return []
    command = " && ".join(part for part in (f"docker rm -f -v {' '.join(containers)}" if containers else "",
                                            f"docker volume rm {' '.join(volumes)}" if volumes else "") if part)
    return [f"objects of an earlier run are left (containers: {containers or 'none'}, volumes: {volumes or 'none'}); "
            f"refusing to start. If no run is in progress, remove them: {command}"]


# --- the server ----------------------------------------------------------------------

def wait_healthy(fixture: Fixture, server: Server, expected_tables: int | None) -> None:
    """The HTTP port answers and, when known, every table of the schema is loaded."""
    deadline = time.monotonic() + HEALTH_SECONDS
    while True:
        if not fixture.running(server):
            fixture.save_logs(server)
            raise RuntimeError(f"{server.role}: the container stopped before it was healthy (see logs/{server.role}.log)")
        try:
            server.client.query("SELECT 1")  # type: ignore[attr-defined]
            if expected_tables is None:
                return
            count = int(server.client.query("SELECT count() FROM system.tables WHERE database = {db:String}",  # type: ignore[attr-defined]
                                            {"db": DATABASE}))
            if count == expected_tables:
                return
        except (OSError, RuntimeError, ValueError):
            pass
        if time.monotonic() > deadline:
            fixture.save_logs(server)
            raise RuntimeError(f"{server.role}: not healthy within {HEALTH_SECONDS} s (see logs/{server.role}.log)")
        time.sleep(1)


def migrate(fixture: Fixture, server: Server) -> None:
    binary = ROOT / "target/debug/metrilark"
    if not binary.exists():
        raise RuntimeError(f"{binary} is missing: the step builds it with cargo build -p metrilark-cli --locked")
    env = {key: value for key, value in os.environ.items() if not key.startswith("METRILARK__")}
    env.update(METRILARK__CLICKHOUSE__URL=f"http://127.0.0.1:{server.client.port}",  # type: ignore[attr-defined]
               METRILARK__CLICKHOUSE__USER="metrilark", METRILARK__CLICKHOUSE__DATABASE=DATABASE,
               METRILARK__CLICKHOUSE__PASSWORD=fixture.password)
    result = subprocess.run([str(binary), "migrate-clickhouse"], capture_output=True, text=True, env=env,
                            timeout=300, cwd=ROOT)
    if (result.returncode, result.stdout) != (0, MIGRATED):
        raise RuntimeError(f"{server.role}: migrate-clickhouse exit {result.returncode}: "
                           f"{(result.stderr or result.stdout).strip()[-400:]}")


def capture(server: Server) -> plan.Snapshot:
    client = server.client
    params = {"db": DATABASE}
    names = client.query("SELECT name FROM system.tables WHERE database = {db:String} ORDER BY name",  # type: ignore[attr-defined]
                         params).split()
    columns = {name: client.columns(name) for name in names}  # type: ignore[attr-defined]
    tables = client.stats(columns)  # type: ignore[attr-defined]
    queries = {name: client.query(sql + " FORMAT TSV").strip() for name, sql in REPORT_QUERIES}  # type: ignore[attr-defined]
    return plan.Snapshot(
        version=client.query("SELECT version()").strip(),  # type: ignore[attr-defined]
        schema=tuple(client.query(SCHEMA_SQL, params).splitlines()),  # type: ignore[attr-defined]
        tables=tables, queries=queries,
        detached_parts=int(client.query("SELECT count() FROM system.detached_parts WHERE database = {db:String}",  # type: ignore[attr-defined]
                                        params)))


def save_snapshot(run_dir: Path, label: str, snapshot: plan.Snapshot) -> None:
    (run_dir / f"snapshot-{label}.json").write_text(json.dumps(snapshot.as_dict(), indent=2, sort_keys=True))


# --- the phases ----------------------------------------------------------------------

def check_version(server: Server, snapshot: plan.Snapshot) -> list[str]:
    if plan.version_matches(server.image, snapshot.version):
        return []
    return [f"{server.role}: the server reports {snapshot.version}, the image {server.image} promises its tag"]


def preflight(images: Sequence[str]) -> list[str]:
    """Never pulled by the step: a missing image is a message with the command to run."""
    problems = []
    for image in dict.fromkeys(images):
        if docker("image", "inspect", "--format", "{{.Id}}", image, check=False).returncode:
            problems.append(f"image {image} is not present locally; the step never pulls: docker pull {image}")
    return problems


def upgrade_and_rollback(fixture: Fixture, current: str, target: plan.Target) -> list[str]:
    """Phases 1 to 4 of the module docstring; the problems found."""
    problems: list[str] = []
    data = fixture.volume("data")
    backup = fixture.volume("preupgrade")

    old = fixture.start("current", current, data)
    wait_healthy(fixture, old, None)
    migrate(fixture, old)
    old.client.seed(load("stand_backup_checks", ROOT / "scripts/ci/stand_backup_checks.py").SEED_TABLES)  # type: ignore[attr-defined]
    before = capture(old)
    save_snapshot(fixture.run_dir, "a-current", before)
    seed = load("stand_backup_checks", ROOT / "scripts/ci/stand_backup_checks.py")
    problems += check_version(old, before) + plan.snapshot_problems("current", before)
    problems += plan.seed_problems("current", before, seed.SEED_TABLES, seed.SEED_ROWS)
    print(f"ch-upgrade-smoke: seeded {len(before.tables)} tables on {before.version}", flush=True)
    fixture.stop(old)
    fixture.copy_volume(current, data, backup)
    print("ch-upgrade-smoke: pre-upgrade copy of the data volume taken", flush=True)

    new = fixture.start("target", target.image, data)
    wait_healthy(fixture, new, len(before.tables))
    migrate(fixture, new)
    after = capture(new)
    save_snapshot(fixture.run_dir, "b-target", after)
    differences = plan.compare("upgrade", before, after)
    problems += check_version(new, after) + differences
    print(f"ch-upgrade-smoke: {before.version} -> {after.version}: {len(differences)} differences", flush=True)
    fixture.stop(new)

    inplace_note(fixture, current, data, before)
    restored = fixture.start("rollback", current, backup)
    wait_healthy(fixture, restored, len(before.tables))
    migrate(fixture, restored)
    back = capture(restored)
    save_snapshot(fixture.run_dir, "c-rollback", back)
    problems += check_version(restored, back) + plan.compare("rollback from the pre-upgrade copy", before, back)
    print(f"ch-upgrade-smoke: rollback on {back.version} from the pre-upgrade copy compared", flush=True)
    fixture.stop(restored)
    return problems


def inplace_note(fixture: Fixture, current: str, data: str, before: plan.Snapshot) -> None:
    """Informational only: the CURRENT image on the upgraded volume. Never a problem."""
    server: Server | None = None
    try:
        server = fixture.start("downgrade-in-place", current, data)
        wait_healthy(fixture, server, len(before.tables))
        differences = plan.compare("downgrade in place", before, capture(server))
        verdict = "started and every comparison held" if not differences else "started, but: " + "; ".join(differences)
    except (OSError, RuntimeError, subprocess.SubprocessError, ValueError) as error:
        verdict = f"did not come up: {error}"
    finally:
        # Two 2 GB servers must never run side by side on a shared Docker VM.
        if server is not None:
            fixture.stop_quietly(server)
    print(f"ch-upgrade-smoke: downgrade in place (information, not a check): {verdict}", flush=True)


def check_free_space() -> None:
    free = shutil.disk_usage("/").free / 2**30
    if free < MIN_FREE_GIB:
        raise RuntimeError(f"{free:.1f} GiB free on the host's / (the Docker VM disk is not measured), "
                           f"below {MIN_FREE_GIB} GiB")


def print_plan(current: str, target: plan.Target) -> None:
    print(f"ch-upgrade-smoke: current {current}")
    print(f"ch-upgrade-smoke: target  {target.image}")
    print(f"ch-upgrade-smoke: {target.note or 'target differs from current: upgrade and rollback are compared'}")


def run(run_dir: Path) -> int:
    current = plan.current_image((ROOT / plan.CURRENT_IMAGE_SOURCE).read_text())
    target = plan.resolve_target(os.environ.get(plan.TARGET_VARIABLE), current)
    print_plan(current, target)
    if docker("info", check=False).returncode:
        print("ch-upgrade-smoke needs Docker running; start Docker and retry", file=sys.stderr)
        return 1
    problems = foreign_leftovers() + preflight([current, target.image])
    if not problems:
        check_free_space()
        run_id = secrets.token_hex(4)
        directory = run_dir / run_id
        directory.mkdir(parents=True)
        print(f"ch-upgrade-smoke: run {run_id}, logs and snapshots in {directory}", flush=True)
        fixture = Fixture(run_id, directory)
        try:
            fixture.write_env_file()
            problems += upgrade_and_rollback(fixture, current, target)
        except (OSError, RuntimeError, subprocess.SubprocessError, ValueError, KeyError) as error:
            problems.append(f"{type(error).__name__}: {error}")
        finally:
            fixture.env_file.unlink(missing_ok=True)
            problems += fixture.cleanup()
    for problem in problems:
        print(f"ch-upgrade-smoke: {problem}", file=sys.stderr)
    if target.note:
        print(f"ch-upgrade-smoke: {target.note}")
    print(f"ch-upgrade-smoke: {'failed' if problems else 'passed'}")
    return 1 if problems else 0


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--run-dir", type=Path, help="where this run's directory is created")
    parser.add_argument("--plan", action="store_true", help="print the images and the mode, start nothing")
    args = parser.parse_args(argv)
    try:
        if args.plan:
            current = plan.current_image((ROOT / plan.CURRENT_IMAGE_SOURCE).read_text())
            print_plan(current, plan.resolve_target(os.environ.get(plan.TARGET_VARIABLE), current))
            return 0
        if args.run_dir is None:
            parser.error("--run-dir is required")
        return run(args.run_dir.resolve())
    except (OSError, RuntimeError, ValueError) as error:
        print(f"ch-upgrade-smoke: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
