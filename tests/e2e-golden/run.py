#!/usr/bin/env python3
"""3-07 golden E2E: owned databases for the in-process chain of `e2e_golden`.

Owns a two-node journal (primary from journal-clock.Dockerfile, whose wall
clock the harness freezes; synchronous standby on plain postgres:18.6) and a
control-plane PostgreSQL, both migrated once and used as templates: every
golden case gets fresh journal and control-plane databases copied from them.
ClickHouse is an owned container of the compose image with the repository's
config/clickhouse files and throwaway passwords; the harness migrates it and
empties its tables between cases (the golden cases share project UUIDs).

Then runs the registered test of the api crate (test-hooks): the exact test
list and `N passed; 0 failed; 0 ignored; 0 filtered` are required. Containers
and the network are always removed.

  python3 -I tests/e2e-golden/run.py          the CI step
  python3 -I tests/e2e-golden/run.py --keep   leave the fixture up, print env
"""
from __future__ import annotations

import hashlib
import importlib.util
import os
import secrets
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
import uuid
from pathlib import Path
from types import ModuleType
from typing import Any

ROOT = Path(__file__).resolve().parents[2]
HERE = Path(__file__).resolve().parent
DOCKERFILE = HERE / "journal-clock.Dockerfile"
# Files the Dockerfile copies: part of the image tag like the Dockerfile itself.
IMAGE_SOURCES = (DOCKERFILE, HERE / "realwait.c")
IMAGE_REPOSITORY = "metrilark-ci-journal-clock"
EXPECTED_TESTS = frozenset({
    "e2e_golden::chain::golden_cases_through_the_real_chain",
})
CARGO = ["cargo", "test", "--locked", "-p", "metrilark-api", "--features", "test-hooks", "--bin", "api"]
FILTER = "e2e_golden::"
MIN_FREE_GIB = 10
# The compose image (docker-compose.dev.yml), pinned by digest.
CLICKHOUSE_IMAGE = ("clickhouse/clickhouse-server:26.8@sha256:"
                    "d426d2f612e1e189c90f9a3f8dcd85a03c6851273833817a296bb327e63aa7a7")
CLICKHOUSE_PASSWORDS = ("MIGRATION", "WORKER", "BUILDER", "QUERY_RO", "MAINT", "REPROCESS", "BACKUP")
# Stand only: TTL merges stay off across the restarts of 3-07 S5.
CLICKHOUSE_STAND_CONFIG = HERE / "clickhouse-ttl.xml"
# 3-07 S6: random streams from the reference model, a fixed seed and count.
PROPERTY_SEED = 30709
PROPERTY_COUNT = 8


def sibling(name: str) -> ModuleType:
    if name in sys.modules:
        return sys.modules[name]
    spec = importlib.util.spec_from_file_location(name, ROOT / "scripts/ci" / f"{name}.py")
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


def image() -> str:
    """Tag by the digest of the image sources: an edited source never reuses an old image."""
    digest = hashlib.sha256(b"".join(path.read_bytes() for path in IMAGE_SOURCES)).hexdigest()[:16]
    tag = f"{IMAGE_REPOSITORY}:{digest}"
    present = subprocess.run(["docker", "image", "inspect", tag], capture_output=True, text=True)
    if present.returncode:
        subprocess.run(["docker", "build", "-q", "-t", tag, "-f", str(DOCKERFILE), str(HERE)], check=True,
                       capture_output=True, text=True, timeout=900)
    return tag


def check_free_space() -> None:
    free = shutil.disk_usage("/").free / 2**30
    if free < MIN_FREE_GIB:
        raise RuntimeError(f"e2e-golden: {free:.1f} GiB free, below {MIN_FREE_GIB} GiB")


# A past frozen instant: the real clock is days ahead of it, as in the cases.
PROBE_CLOCK = "2026-11-12 11:00:00.000000500"
PROBE_JUMP = "2026-11-12 12:00:00.000000500"
PROBE_IDLE = """
SET idle_in_transaction_session_timeout = '1s';
BEGIN;
SELECT 1;
\\! {jump}sleep 3
SELECT 'idle transaction survived';
COMMIT;
"""


def freeze(primary: str, at: str) -> None:
    sql = f"COPY (SELECT '{at}') TO '/var/lib/metrilark-clock/now'"
    subprocess.run(["docker", "exec", primary, "psql", "-X", "-q", "-h", "127.0.0.1", "-U", "postgres", "-c", sql],
                   check=True, capture_output=True, text=True, timeout=60)


def idle_transaction(primary: str, jump: str) -> subprocess.CompletedProcess[str]:
    script = PROBE_IDLE.format(jump=jump)
    return subprocess.run(["docker", "exec", "-i", primary, "psql", "-X", "-q", "-h", "127.0.0.1", "-U", "postgres",
                           "-v", "ON_ERROR_STOP=1", "-A", "-t"],
                          input=script, capture_output=True, text=True, timeout=60)


def check_clock_timeouts(primary: str) -> None:
    """Every timeout of the primary runs on the frozen clock (3-07 S4).

    Without realwait.so, PostgreSQL's SIGALRM handler read the real clock while
    the backend waited for its client and ended idle transactions after
    milliseconds. Three real seconds idle under a 1 s timeout must survive a
    frozen clock, and an hour's jump of that clock must end the transaction.
    """
    freeze(primary, PROBE_CLOCK)
    still = idle_transaction(primary, "")
    if still.returncode or "idle transaction survived" not in still.stdout:
        raise RuntimeError(f"journal clock: a frozen clock ended an idle transaction: {still.stderr.strip()[:400]}")
    freeze(primary, PROBE_CLOCK)
    jump = (f"psql -X -q -h 127.0.0.1 -U postgres -c "
            f"\"COPY (SELECT '{PROBE_JUMP}') TO '/var/lib/metrilark-clock/now'\"; ")
    jumped = idle_transaction(primary, jump)
    if jumped.returncode == 0 or "idle-in-transaction timeout" not in jumped.stderr:
        raise RuntimeError(f"journal clock: an hour's jump kept an idle transaction: {jumped.stdout.strip()[:400]}")
    freeze(primary, "+0")


def nodes_class(clock_image: str) -> type:
    e5 = sibling("journal_e5")
    e3 = sibling("journal_e3")

    class ClockNodes(e5.E5Nodes):  # type: ignore[misc, name-defined]
        """E5 primary + synchronous standby; only the primary runs on the harness clock."""

        def start_primary(self) -> None:
            # A frozen clock that jumps forward would end every walsender on
            # wal_sender_timeout; the standby then misses the worker's barrier.
            # JIT compilation under libfaketime spun at 100 % CPU without
            # interrupts (seen in the budget sampler's anomaly read).
            frozen = ("wal_sender_timeout=0", "jit=off")
            settings = [item for setting in (*e3.SERVER_SETTINGS, *frozen) for item in ("-c", setting)]
            e5.docker("run", "-d", "--name", self.primary, "--network", self.network, "--network-alias",
                      "journal-primary", "--cpus", "2", "--memory", "1g", "-p", "127.0.0.1::5432",
                      "-e", "POSTGRES_HOST_AUTH_METHOD=trust", "-e", f"POSTGRES_DB={e5.DATABASE}",
                      clock_image, *settings)
            e3.wait(lambda: e5.docker("exec", self.primary, "pg_isready", "-h", "127.0.0.1", "-U", "postgres",
                                      check=False).returncode == 0, "primary ready")
            self.port = int(e5.docker("port", self.primary, "5432").stdout.strip().splitlines()[0].rsplit(":", 1)[1])
            e5.docker("exec", self.primary, "bash", "-c",
                      "echo 'host replication postgres all trust' >> \"$PGDATA/pg_hba.conf\"")
            self.psql(f"SELECT pg_reload_conf(); SELECT pg_create_physical_replication_slot('{e5.SLOT}')", "postgres")
            check_clock_timeouts(self.primary)

    return ClockNodes


# Host ports probed for ClickHouse before giving up, and the docker errors
# that mean the probed port was taken in between.
PORT_ATTEMPTS = 5
PORT_TAKEN = ("port is already allocated", "address already in use")


class ClickHouse:
    """Owned ClickHouse 26.8 with the product users.xml/server.xml; removed on close."""

    def __init__(self) -> None:
        self.name = f"metrilark-e2e-golden-ch-{uuid.uuid4().hex[:12]}"
        self.passwords = {kind: secrets.token_hex(16) for kind in CLICKHOUSE_PASSWORDS}
        self.port = 0

    def start(self) -> None:
        # A fixed host port: an ephemeral one may change when S5 restarts the
        # container. The probed port is free only until the probe closes, so a
        # port taken in between fails `docker run` and the next one is tried.
        for attempt in range(1, PORT_ATTEMPTS + 1):
            with socket.socket() as probe:
                probe.bind(("127.0.0.1", 0))
                self.port = probe.getsockname()[1]
            try:
                self.run_container()
                break
            except subprocess.CalledProcessError as error:
                taken = any(text in (error.stderr or "") for text in PORT_TAKEN)
                if not taken or attempt == PORT_ATTEMPTS:
                    raise
                subprocess.run(["docker", "rm", "-f", "-v", self.name], check=True, capture_output=True,
                               text=True, timeout=120)
                print(f"e2e-golden: ClickHouse port {self.port} was taken, attempt {attempt + 1}", flush=True)
        deadline = time.monotonic() + 120
        while not self.ready():
            if time.monotonic() > deadline:
                raise RuntimeError("e2e-golden: ClickHouse did not create its database within 120 s")
            time.sleep(1)

    def run_container(self) -> None:
        env = [item for kind, value in self.passwords.items()
               for item in ("-e", f"METRILARK_DEV_CLICKHOUSE_{kind}_PASSWORD={value}")]
        subprocess.run(["docker", "run", "-d", "--name", self.name, "--cpus", "2", "--memory", "3g",
                        "-p", f"127.0.0.1:{self.port}:8123", "--ulimit", "nofile=262144:262144",
                        "-e", "CLICKHOUSE_SKIP_USER_SETUP=1", "-e", "CLICKHOUSE_USER=metrilark",
                        "-e", f"CLICKHOUSE_PASSWORD={self.passwords['MIGRATION']}", "-e", "CLICKHOUSE_DB=metrilark",
                        "-e", "CLICKHOUSE_DEFAULT_ACCESS_MANAGEMENT=0", *env,
                        "-v", f"{ROOT / 'config/clickhouse/server.xml'}:/etc/clickhouse-server/config.d/metrilark.xml:ro",
                        "-v", f"{ROOT / 'config/clickhouse/users.xml'}:/etc/clickhouse-server/users.xml:ro",
                        "-v", f"{CLICKHOUSE_STAND_CONFIG}:/etc/clickhouse-server/config.d/e2e-ttl.xml:ro",
                        CLICKHOUSE_IMAGE], check=True, capture_output=True, text=True, timeout=600)

    def ready(self) -> bool:
        request = urllib.request.Request(
            f"http://127.0.0.1:{self.port}/?query=SELECT%20count()%20FROM%20system.databases%20WHERE%20name%3D%27metrilark%27",
            headers={"X-ClickHouse-User": "metrilark", "X-ClickHouse-Key": self.passwords["MIGRATION"]})
        try:
            with urllib.request.urlopen(request, timeout=2) as response:
                return response.read().strip() == b"1"
        except (urllib.error.URLError, OSError):
            return False

    def environment(self) -> dict[str, str]:
        url = f"http://127.0.0.1:{self.port}"
        return {
            "METRILARK__CLICKHOUSE__URL": url, "METRILARK__CLICKHOUSE__DATABASE": "metrilark",
            "METRILARK__CLICKHOUSE__USER": "metrilark", "METRILARK__CLICKHOUSE__PASSWORD": self.passwords["MIGRATION"],
            "METRILARK_DEV_CLICKHOUSE_WORKER_PASSWORD": self.passwords["WORKER"],
            "METRILARK_DEV_CLICKHOUSE_BUILDER_PASSWORD": self.passwords["BUILDER"],
            "METRILARK_DEV_CLICKHOUSE_QUERY_RO_PASSWORD": self.passwords["QUERY_RO"],
            "METRILARK_E2E_CLICKHOUSE_CONTAINER": self.name,
        }

    def close(self) -> None:
        subprocess.run(["docker", "rm", "-f", "-v", self.name], capture_output=True, text=True, check=False)


def migrate_template(nodes: Any) -> str:
    """Journal migrations only: each case bootstraps its own copy on its own clock."""
    e5 = sibling("journal_e5")
    env = {**os.environ, **{f"METRILARK__JOURNAL_MIGRATION_DB__{key}": value for key, value in {
        "HOST": "127.0.0.1", "PORT": str(nodes.port), "USER": "postgres", "DATABASE": e5.DATABASE,
        "PASSWORD": "throwaway-ci", "MAX_CONNECTIONS": "2"}.items()}}
    result = subprocess.run([str(ROOT / "target/debug/metrilark"), "migrate-journal"], cwd=ROOT, env=env, text=True,
                            capture_output=True, timeout=300)
    if (result.returncode, result.stdout) != (0, "journal migrations applied\n"):
        raise RuntimeError(f"e2e-golden: migrate-journal failed: {result.stderr.strip()[:2000]}")
    applied = nodes.psql("SELECT count(*) FROM _sqlx_migrations WHERE success")
    expected = len(list((ROOT / "migrations/journal").glob("*.up.sql")))
    if applied != str(expected):
        raise RuntimeError(f"e2e-golden: {applied} of {expected} journal migrations applied")
    return e5.DATABASE


def property_cases(directory: Path) -> dict[str, str]:
    """3-07 S6: golden-format cases and their expectations from the reference model, in a subprocess."""
    result = subprocess.run([sys.executable, "-I", str(HERE / "property.py"), "--seed", str(PROPERTY_SEED),
                             "--count", str(PROPERTY_COUNT), "--out", str(directory)], cwd=ROOT, text=True,
                            capture_output=True, timeout=600)
    sys.stdout.write(result.stdout)
    written = sorted(directory.glob("p*.json"))
    if result.returncode or len(written) != PROPERTY_COUNT:
        sys.stderr.write(result.stderr[-4000:])
        raise RuntimeError(f"e2e-golden: property cases: exit={result.returncode}, {len(written)} of {PROPERTY_COUNT}")
    return {"METRILARK_E2E_PROPERTY_DIR": str(directory), "METRILARK_E2E_PROPERTY_SEED": str(PROPERTY_SEED),
            "METRILARK_E2E_PROPERTY_COUNT": str(PROPERTY_COUNT)}


def environment(nodes: Any, journal_template: str, control_port: int, clickhouse: ClickHouse) -> dict[str, str]:
    real_path = sibling("ingest_real_path")
    env = {key: value for key, value in os.environ.items()
           if key != "CARGO_TARGET_DIR" and not key.startswith(("METRILARK__", "METRILARK_DEV_", "METRILARK_E2E_"))}
    return {**env, **clickhouse.environment(), "SQLX_OFFLINE": "true",
            "METRILARK_E2E_JOURNAL_URL": f"postgres://postgres@127.0.0.1:{nodes.port}/postgres",
            "METRILARK_E2E_JOURNAL_TEMPLATE": journal_template,
            "METRILARK_E2E_CONTROL_URL": f"postgres://postgres@127.0.0.1:{control_port}/postgres",
            "METRILARK_E2E_CONTROL_TEMPLATE": real_path.DATABASE}


def selected_tests(env: dict[str, str]) -> set[str]:
    listing = subprocess.run([*CARGO, "--", FILTER, "--ignored", "--list"], cwd=ROOT, env=env, text=True,
                             capture_output=True, timeout=3600, check=True)
    names = {line.removesuffix(": test") for line in listing.stdout.splitlines() if line.endswith(": test")}
    if names != EXPECTED_TESTS:
        raise RuntimeError(f"e2e-golden: registered tests differ: missing={sorted(EXPECTED_TESTS - names)} "
                           f"extra={sorted(names - EXPECTED_TESTS)}")
    return names


def offline_tests(env: dict[str, str]) -> None:
    """Pure planning/manifest tests of the harness (no database), never ignored."""
    result = subprocess.run([*CARGO, "--", "e2e_golden::offline::"], cwd=ROOT, env=env, text=True,
                            capture_output=True, timeout=3600)
    sys.stdout.write(result.stdout[-6000:])
    summary = sibling("ingest_real_path").parse_summary(result.stdout)
    if result.returncode or summary is None or summary[0] < 1 or summary[1:3] != (0, 0):
        sys.stderr.write(result.stderr[-4000:])
        raise RuntimeError(f"e2e-golden: offline harness tests failed: exit={result.returncode} summary={summary}")


def build() -> None:
    env = {key: value for key, value in os.environ.items() if key != "CARGO_TARGET_DIR"}
    env["SQLX_OFFLINE"] = "true"
    subprocess.run(["cargo", "build", "--locked", "-p", "metrilark-cli", "--bin", "metrilark"], cwd=ROOT, env=env,
                   check=True)


def run(keep: bool) -> int:
    check_free_space()
    build()
    clock_image = image()
    e3 = sibling("journal_e3")
    real_path = sibling("ingest_real_path")
    nodes = nodes_class(clock_image)()
    nodes.__enter__()
    cluster = None
    clickhouse: ClickHouse | None = ClickHouse()
    properties: Path | None = Path(tempfile.mkdtemp(prefix="metrilark-e2e-property-"))
    try:
        clickhouse.start()
        template = migrate_template(nodes)
        e3.wait(lambda: nodes.psql("SELECT count(*) FROM _sqlx_migrations", container=nodes.standby) != "0",
                "standby replayed the migrations")
        cluster = real_path.control_plane()
        env = environment(nodes, template, cluster.port, clickhouse)
        env.update(property_cases(properties))
        if keep:
            exports = " ".join(f"{key}={env[key]}" for key in env if key.startswith(("METRILARK_E2E_", "METRILARK__", "METRILARK_DEV_")))
            print(f"export {exports}\n# cleanup: docker rm -f -v {clickhouse.name} {cluster.name} {nodes.standby} "
                  f"{nodes.primary}; docker network rm {nodes.network}", flush=True)
            print(f"# property cases: rm -r {properties}", flush=True)
            nodes, cluster, clickhouse, properties = None, None, None, None
            return 0
        offline_tests(env)
        names = selected_tests(env)
        result = subprocess.run([*CARGO, "--", FILTER, "--ignored", "--test-threads=1", "--nocapture"], cwd=ROOT,
                                env=env, text=True, capture_output=True, timeout=7200)
        sys.stdout.write(result.stdout[-40000:])
        verdicts = [line for line in result.stderr.splitlines() if line.startswith("e2e-golden: ")]
        sys.stdout.write("\n".join(verdicts) + "\n")
        summary = real_path.parse_summary(result.stdout)
        if result.returncode or summary is None or summary[:3] != (len(names), 0, 0):
            sys.stderr.write(result.stderr[-40000:])
            raise RuntimeError(f"e2e-golden: cargo test failed or incomplete: exit={result.returncode} summary={summary}")
        totals = [line for line in verdicts if line.endswith("failed (every report compared)")]
        if len(totals) != 1:
            raise RuntimeError("e2e-golden: the harness printed no comparison totals")
    finally:
        if properties is not None:
            shutil.rmtree(properties, ignore_errors=True)
        if clickhouse is not None:
            clickhouse.close()
        if cluster is not None:
            cluster.close()
        if nodes is not None:
            nodes.close()
    print(f"e2e-golden: golden cases through ingestion HTTP → journal → worker → ClickHouse → query API, "
          f"{summary[0]}/{len(names)} PASS; {totals[0].removeprefix('e2e-golden: ')}", flush=True)
    return 0


def main(argv: list[str]) -> int:
    if argv not in ([], ["--keep"]):
        raise SystemExit("usage: run.py [--keep]")
    try:
        return run(keep=argv == ["--keep"])
    except (OSError, RuntimeError, subprocess.SubprocessError) as error:
        print(f"e2e-golden: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
