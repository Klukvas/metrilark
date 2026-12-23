#!/usr/bin/env python3
"""Step ch-backup (ticket 4-07 S1, S8): clickhouse_backup_2_8_3_on_26_8.

    python3 -I scripts/ci/stand_backup_checks.py --state-dir <staging-up.sh state>

On a fresh local staging stand, with its host processes stopped so nothing
writes ClickHouse meanwhile:

  1. no `engine_full` of metrilark.* holds a masked literal ('[masked]'),
     else the schema fingerprint would not see a change of that literal;
  2. head: the stand's own ClickHouse, seeded, is copied by the compose
     service `clickhouse-backup` as the real `backup` user (FREEZE of
     metrilark.*, tar | age, streamed PUT with a write-only S3 key, delete
     local), and scripts/backup/ch_restore_load.sh loads it into a clean
     ClickHouse: migrate --to N, fingerprint, restore --data, migrate to head.
     count() and sum(cityHash64(...)) match per table; the target's ledger
     holds only the rows its runner wrote. Since S8 the copy runs through
     scripts/backup/ch_backup_run.sh: manifests via `metrilark backup
     manifest` (cp_restore and failover logins), then the rotation. Before
     it a leftover is planted in shadow/: it is gone afterwards and
     clickhouse_backup_shadow_bytes reads 0; .done.json carries freeze_at,
     the ingest_checkpoint row, mapping_v and metrics_v;
  3. refusals before attach: a manifest whose version or fingerprint was
     changed, and a source that got an extra ALTER … MODIFY TTL, leave the
     target without a single row;
  4. v3 → v4: a scratch ClickHouse at migration 3 is copied by the same
     image and restored by a binary at head (migrate --to 3, data, forward).

Nothing printed carries a secret.
"""
from __future__ import annotations

import argparse
import importlib.util
import json
import os
import re
import secrets
import shutil
import subprocess
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
from collections.abc import Iterator, Mapping
from contextlib import contextmanager
from pathlib import Path
from types import ModuleType

ROOT = Path(__file__).resolve().parents[2]
BACKUP_SCRIPTS = ROOT / "scripts/backup"
DATABASE = "metrilark"
LEDGER = "_metrilark_ch_migrations"
IMAGE = "metrilark-ch-backup:2.8.3-age1.3.2"
SERVICE = "clickhouse-backup"
CLICKHOUSE_IMAGE = ("clickhouse/clickhouse-server:26.8"
                    "@sha256:d426d2f612e1e189c90f9a3f8dcd85a03c6851273833817a296bb327e63aa7a7")
# users.xml names every login's password; scratch servers reuse the stand's.
PASSWORD_ENV = {
    "METRILARK_DEV_CLICKHOUSE_MIGRATION_PASSWORD": "clickhouse-admin",
    "METRILARK_DEV_CLICKHOUSE_WORKER_PASSWORD": "clickhouse-worker",
    "METRILARK_DEV_CLICKHOUSE_BUILDER_PASSWORD": "clickhouse-builder",
    "METRILARK_DEV_CLICKHOUSE_QUERY_RO_PASSWORD": "clickhouse-query-ro",
    "METRILARK_DEV_CLICKHOUSE_MAINT_PASSWORD": "clickhouse-maint",
    "METRILARK_DEV_CLICKHOUSE_REPROCESS_PASSWORD": "clickhouse-reprocess",
    "METRILARK_DEV_CLICKHOUSE_BACKUP_PASSWORD": "clickhouse-backup",
}
# The hardening of the compose service, for the scratch source of the v3 case.
SIDECAR_FLAGS = ("--user", "101:101", "--read-only", "--tmpfs", "/tmp", "--cap-drop", "ALL",
                 "--security-opt", "no-new-privileges:true")
SEED_TABLES = ("events_raw", "visits", "quarantine", "agg_day", "agg_15m", "agg_dim_daily", "diag_daily")
SEED_ROWS = 300
ARCHES = {"aarch64": "arm64", "arm64": "arm64", "x86_64": "amd64", "amd64": "amd64"}
FINGERPRINT_MISMATCH = 3
COMMAND_TIMEOUT = 900
SHADOW = "/var/lib/clickhouse/shadow"
STALE = "stale-earlier-run"
STALE_BYTES = 65536
SHADOW_METRIC = re.compile(r"^clickhouse_backup_shadow_bytes (\d+)$", re.M)
CH_DETAILS = ("freeze_at", "clickhouse_migration_version", "schema_fingerprint", "ingest_checkpoint", "mapping_v",
              "metrics_v")


def load(name: str, path: Path) -> ModuleType:
    if name not in sys.modules:
        spec = importlib.util.spec_from_file_location(name, path)
        if spec is None or spec.loader is None:
            raise RuntimeError(f"Cannot load {path}")
        module = importlib.util.module_from_spec(spec)
        sys.modules[name] = module
        spec.loader.exec_module(module)
    return sys.modules[name]


# --- pure checks (offline-tested) ---------------------------------------------------

def build_args(versions: Mapping[str, str], machine: str) -> list[str]:
    """docker build arguments of the sidecar: every pin from versions.sh."""
    arch = ARCHES.get(machine)
    if arch is None:
        raise RuntimeError(f"no age release for Docker architecture {machine!r}")
    image = versions["CLICKHOUSE_BACKUP_IMAGE"]
    if not re.fullmatch(r"altinity/clickhouse-backup:[0-9.]+@sha256:[0-9a-f]{64}", image):
        raise RuntimeError("CLICKHOUSE_BACKUP_IMAGE must be the official image pinned by digest")
    pins = {"CLICKHOUSE_BACKUP_IMAGE": image, "AGE_VERSION": versions["AGE_VERSION"], "AGE_ARCH": arch,
            "AGE_SHA256": versions[f"AGE_SHA256_linux_{arch}"]}
    return [argument for key, value in pins.items() for argument in ("--build-arg", f"{key}={value}")]


def tampered(manifest: str, backup_id: str, **changes: object) -> str:
    """The same copy under another id, with some of its details changed."""
    values = json.loads(manifest)
    return json.dumps({**values, "backup_id": backup_id, "details": {**values["details"], **changes}})


def copy_migration_version(manifest: str) -> int:
    """The ClickHouse migration version a `.done.json` records (under `details`, 4-07 S7 writer)."""
    try:
        version = json.loads(manifest)["details"]["clickhouse_migration_version"]
    except (ValueError, KeyError, TypeError) as error:
        raise RuntimeError(f"the head manifest is malformed: {type(error).__name__}: {error}") from error
    if type(version) is not int or version < 1:
        raise RuntimeError(f"the head manifest records clickhouse_migration_version {version!r}, expected an integer ≥ 1")
    return version


def shadow_problems(metric_text: str, stale_left: bool, listing: str = "") -> list[str]:
    """backup_wrapper_cleans_stale_shadow_and_exports_metric, after a run."""
    problems = ["shadow: the leftover of an earlier run is still in shadow/"] if stale_left else []
    found = SHADOW_METRIC.findall(metric_text)
    if found != ["0"]:
        problems.append(f"shadow: clickhouse_backup_shadow_bytes is {found or 'missing'} after delete local, expected 0"
                        + (f"; shadow/ holds:\n{listing}" if listing else ""))
    return problems


def manifest_details_problems(done: Mapping[str, object]) -> list[str]:
    """ch_manifest_has_ingest_checkpoint: the ADR-0008 п. 10 fields of a ClickHouse copy."""
    details = done.get("details") or {}
    problems = [f"manifest: details lack {field}" for field in CH_DETAILS if field not in details]
    objects = done.get("objects") or []
    if len(objects) != 1 or not str(objects[0].get("key", "")).endswith(".tar.age"):
        problems.append(f"manifest: expected the one .tar.age object, got {objects}")
    if done.get("salt_excluded") is not True:
        problems.append("manifest: salt_excluded is not true")
    return problems


def masked_engine_problems(rows: Mapping[str, str]) -> list[str]:
    return [f"{table}: engine_full holds a masked literal; the schema fingerprint would not see it change"
            for table, engine in sorted(rows.items()) if "[masked]" in engine]


def table_problems(label: str, source: Mapping[str, str], restored: Mapping[str, str]) -> list[str]:
    problems = [f"{label}: {table} missing after restore" for table in sorted(set(source) - set(restored))]
    problems += [f"{label}: {table} is {restored[table]} after restore, {source[table]} in the copy"
                 for table in sorted(set(source) & set(restored)) if source[table] != restored[table]]
    if not any(value.split("\t", 1)[0] != "0" for value in source.values()):
        problems.append(f"{label}: the source had no rows; the comparison would be vacuous")
    return problems


def ledger_problems(label: str, rows: list[tuple[int, str]], expected: Mapping[int, str]) -> list[str]:
    """Without FINAL: a row from the copy would be a second row for its version."""
    if sorted(rows) != sorted(expected.items()):
        return [f"{label}: the ledger holds {len(rows)} rows {sorted(v for v, _ in rows)}, "
                f"expected exactly the runner's {sorted(expected)}"]
    return []


def refusal_problems(label: str, status: int, expected: int | None, rows: int) -> list[str]:
    problems = []
    if status == 0 or (expected is not None and status != expected):
        problems.append(f"{label}: restore exited {status}, expected a refusal"
                        + (f" ({expected})" if expected is not None else ""))
    if rows:
        problems.append(f"{label}: {rows} rows attached although restore refused")
    return problems


# --- ClickHouse over HTTP ------------------------------------------------------------

class ClickHouse:
    def __init__(self, port: int, user: str, password: str) -> None:
        self.port, self.user, self.password = port, user, password

    def request(self, sql: str, params: Mapping[str, str] | None = None,
                database: str | None = None) -> urllib.request.Request:
        """The HTTP request of a query; `database` selects the default database (unset: the user's default)."""
        fields = {f"param_{key}": value for key, value in (params or {}).items()}
        if database:
            fields["database"] = database
        return urllib.request.Request(
            f"http://127.0.0.1:{self.port}/?{urllib.parse.urlencode(fields)}", data=sql.encode(), method="POST",
            headers={"X-ClickHouse-User": self.user, "X-ClickHouse-Key": self.password})

    def query(self, sql: str, params: Mapping[str, str] | None = None, database: str | None = None) -> str:
        request = self.request(sql, params, database)
        try:
            with urllib.request.urlopen(request, timeout=120) as response:
                return response.read().decode()
        except urllib.error.HTTPError as error:
            raise RuntimeError(f"ClickHouse {error.code}: {error.read()[:300]!r}") from None

    def tables(self) -> list[str]:
        return self.query("SELECT name FROM system.tables WHERE database = {db:String} AND name != {ledger:String} "
                          "ORDER BY name", {"db": DATABASE, "ledger": LEDGER}).split()

    def columns(self, table: str) -> list[str]:
        return self.query("SELECT name FROM system.columns WHERE database = {db:String} AND table = {t:String} "
                          "ORDER BY position", {"db": DATABASE, "t": table}).split()

    def stats(self, columns: Mapping[str, list[str]]) -> dict[str, str]:
        """count() and sum(cityHash64) over the given columns of each table."""
        result = {}
        for table, names in columns.items():
            hashed = ", ".join(f"`{name}`" for name in names)
            result[table] = self.query(f"SELECT count(), ifNull(sum(cityHash64({hashed})), 0) "
                                       f"FROM {DATABASE}.`{table}` FORMAT TSV").strip()
        return result

    def rows(self) -> int:
        return sum(int(self.query(f"SELECT count() FROM {DATABASE}.`{table}`")) for table in self.tables())

    def ledger(self) -> list[tuple[int, str]]:
        text = self.query(f"SELECT version, checksum FROM {DATABASE}.{LEDGER} FORMAT TSV")
        return [(int(version), checksum) for version, checksum in (line.split("\t") for line in text.splitlines())]

    def seed(self, tables: tuple[str, ...]) -> None:
        for table in tables:
            rows = self.query("SELECT name, type FROM system.columns WHERE database = {db:String} "
                              "AND table = {t:String} AND default_kind NOT IN ('MATERIALIZED', 'ALIAS') "
                              "ORDER BY position FORMAT TSVRaw", {"db": DATABASE, "t": table}).splitlines()
            names = [row.split("\t", 1)[0] for row in rows]
            structure = ", ".join(f"`{name}` {kind}" for name, kind in (row.split("\t", 1) for row in rows))
            self.query(f"INSERT INTO {DATABASE}.`{table}` ({', '.join(f'`{n}`' for n in names)}) "
                       f"SELECT * FROM generateRandom({{s:String}}, 7, 16, 4) LIMIT {SEED_ROWS} "
                       "SETTINGS max_partitions_per_insert_block = 0", {"s": structure})


# --- the stand -----------------------------------------------------------------------

def run(argv: list[str], **kwargs: object) -> subprocess.CompletedProcess[str]:
    return subprocess.run(argv, text=True, capture_output=True, timeout=COMMAND_TIMEOUT, **kwargs)


def mask_secrets(text: str) -> str:
    """A role password literal masked (one rule, in restore_drill_logic.py)."""
    return load("restore_drill_logic", ROOT / "scripts/ci/restore_drill_logic.py").mask_secrets(text)


def checked(argv: list[str], what: str, **kwargs: object) -> str:
    result = run(argv, **kwargs)
    if result.returncode:
        # Masked before the cut: a cut can keep the end of a role password without its `PASSWORD '`.
        raise RuntimeError(f"{what} failed ({result.returncode}): "
                           f"{mask_secrets(result.stderr or result.stdout)[-600:]}")
    return result.stdout


def stop_host_processes(state_dir: Path) -> None:
    """Nothing may write ClickHouse between a copy and its comparison."""
    processes = load("metrilark_stack_processes", ROOT / "scripts/dev/stack_processes.py")
    smoke = load("metrilark_staging_smoke", ROOT / "scripts/ci/staging_smoke.py")
    stack = smoke.read_env_file(state_dir / "live/stack.env")
    for role in processes.recorded_roles(stack):
        processes.stop_process(*processes.recorded_process(stack, role))


def build_image() -> None:
    names = ("CLICKHOUSE_BACKUP_IMAGE", "AGE_VERSION", "AGE_SHA256_linux_arm64", "AGE_SHA256_linux_amd64")
    script = 'source scripts/ci/versions.sh; for name in "$@"; do printf "%s=%s\\n" "$name" "${!name}"; done'
    text = checked(["bash", "-c", script, "versions", *names], "versions.sh", cwd=ROOT)
    versions = dict(line.split("=", 1) for line in text.splitlines())
    machine = checked(["docker", "info", "--format", "{{.Architecture}}"], "docker info").strip()
    checked(["docker", "build", "-q", "-t", IMAGE, *build_args(versions, machine),
             str(ROOT / "deploy/local-staging/clickhouse-backup")], "sidecar image build")


def write_secret(directory: Path, name: str, value: str) -> None:
    path = directory / name
    path.write_text(value)
    path.chmod(0o600)


class Stand:
    def __init__(self, state_dir: Path) -> None:
        self.module = load("metrilark_stand_services", ROOT / "scripts/dev/stand_services.py")
        self.services = self.module.read_services(state_dir / "services.env")
        self.secrets = Path(self.services["STAND_SECRETS_DIR"])
        self.work = state_dir / "backup"
        self.network = f"{self.services['STAND_PROJECT']}_backup"
        self.binary = Path(self.services["STAND_BIN_DIR"]) / "metrilark"
        self.admin = self.secret("clickhouse-admin")
        # The CLI's settings for `backup manifest` (S8): set by main().
        self.manifest_env: dict[str, str] = {}

    def secret(self, name: str) -> str:
        return (self.secrets / name).read_text().strip()

    def compose(self, *args: str, env: Mapping[str, str] | None = None) -> str:
        return checked([*self.module.compose_command(self.services), *args], f"compose {args[0]}",
                       env={**os.environ, **(env or {})}, cwd=ROOT)

    def directory(self, name: str) -> Path:
        path = self.work / name
        path.mkdir(mode=0o700, parents=True, exist_ok=True)
        return path

    def textfile(self) -> Path:
        """node_exporter's textfile directory, written by the sidecar (uid 101, all capabilities dropped).

        Not 0700 like the secret directories: ch_backup.sh skips the metric silently when it cannot write
        here. It holds metrics only, no secrets."""
        path = self.directory("textfile")
        path.chmod(0o777)
        return path

    def provision(self) -> tuple[Path, Path]:
        """writer: what the sidecar gets; reader: the operator's side of a restore."""
        writer, reader = self.directory("writer"), self.directory("reader")
        key_id, secret = f"GK{secrets.token_hex(12)}", secrets.token_hex(32)
        garage = ["exec", "-T", "-e", "RUST_LOG=warn", "garage", "/garage"]
        self.compose(*garage, "key", "import", "--yes", "-n", "backup-writer", key_id, secret)
        # Manifests go through `metrilark backup manifest` (S8): the sidecar
        # writes backups/ only.
        self.compose(*garage, "bucket", "allow", "--write", "backups", "--key", key_id)
        keypair = checked(["docker", "run", "--rm", "--entrypoint", "age-keygen", IMAGE], "age-keygen")
        identity = next(line for line in keypair.splitlines() if line.startswith("AGE-SECRET-KEY-"))
        recipient = keypair.split("# public key: ", 1)[1].split()[0]
        write_secret(writer, "clickhouse-password", self.secret("clickhouse-backup"))
        write_secret(writer, "s3-key-id", key_id)
        write_secret(writer, "s3-secret", secret)
        write_secret(writer, "age-recipient", recipient + "\n")
        write_secret(reader, "clickhouse-password", self.admin)
        write_secret(reader, "s3-key-id", self.secret("s3-access-key-id"))
        write_secret(reader, "s3-secret", self.secret("s3-secret-key"))
        write_secret(reader, "age-identity", identity + "\n")
        return writer, reader

    def source(self) -> ClickHouse:
        return ClickHouse(int(self.services["STAND_CLICKHOUSE_PORT"]), "metrilark", self.admin)

    def run_wrapper(self, sidecar: list[str], backup_id: str, env: Mapping[str, str]) -> None:
        """ch_backup_run.sh: manifests through the CLI around the sidecar's copy."""
        if any(not part or any(char.isspace() for char in part) for part in sidecar):
            raise RuntimeError("SIDECAR is split on whitespace; a path with a space cannot be passed")
        checked(["bash", str(BACKUP_SCRIPTS / "ch_backup_run.sh"), backup_id], f"backup {backup_id}",
                env={**self.manifest_env, **env, "SIDECAR": " ".join(sidecar)}, cwd=ROOT)

    def backup_stand(self, writer: Path, backup_id: str) -> None:
        sidecar = [*self.module.compose_command(self.services), "--profile", "backup", "run", "--rm", "--no-deps",
                   SERVICE]
        self.run_wrapper(sidecar, backup_id, {"STAND_CH_BACKUP_IMAGE": IMAGE, "STAND_BACKUP_SECRETS_DIR": str(writer),
                                              "STAND_TEXTFILE_DIR": str(self.textfile())})

    def backup_scratch(self, writer: Path, container: str, backup_id: str) -> None:
        sidecar = ["docker", "run", "--rm", "--network", self.network, *SIDECAR_FLAGS, "--volumes-from", container,
                   "-v", f"{BACKUP_SCRIPTS}:/opt/metrilark-backup:ro", "-v", f"{writer}:/run/backup:ro",
                   "-e", f"CH_HOST={container}", "--entrypoint", "/opt/metrilark-backup/ch_backup.sh", IMAGE]
        self.run_wrapper(sidecar, backup_id, {})

    def plant_stale_shadow(self) -> None:
        """A leftover of a failed run, as the clickhouse uid on the data volume."""
        container = self.compose("ps", "-q", "clickhouse").strip()
        checked(["docker", "exec", "-u", "clickhouse", container, "sh", "-c",
                 f"mkdir -p {SHADOW}/{STALE} && head -c {STALE_BYTES} /dev/zero > {SHADOW}/{STALE}/leftover"],
                "stale shadow")

    def shadow_listing(self) -> str:
        """What shadow/ holds, with sizes, for the failure message (at most 20 lines)."""
        container = self.compose("ps", "-q", "clickhouse").strip()
        result = run(["docker", "exec", container, "sh", "-c",
                      f"find {SHADOW} -exec ls -ld {{}} \\; | head -n 20"])
        return (result.stdout or result.stderr).strip()

    def stale_shadow_left(self) -> bool:
        container = self.compose("ps", "-q", "clickhouse").strip()
        return run(["docker", "exec", container, "test", "-e", f"{SHADOW}/{STALE}"]).returncode == 0

    def s3(self, reader: Path, method: str, key: str, body: str = "") -> str:
        script = ('printf "user = \\"%s:%s\\"\\n" "$(cat /run/s3/s3-key-id)" "$(cat /run/s3/s3-secret)" > /tmp/c; '
                  'curl -fsS -K /tmp/c --aws-sigv4 "aws:amz:garage:s3" -X "$0" '
                  '$([ "$0" = PUT ] && echo "-T -") "http://garage:3900/$1"')
        return checked(["docker", "run", "--rm", "-i", "--network", self.network, *SIDECAR_FLAGS,
                        "-v", f"{reader}:/run/s3:ro", "--entrypoint", "sh", IMAGE, "-c", script, method, key],
                       f"S3 {method} {key}", input=body)

    def migrate(self, port: int, *args: str) -> None:
        env = {key: value for key, value in os.environ.items() if not key.startswith("METRILARK__")}
        env.update(METRILARK__CLICKHOUSE__URL=f"http://127.0.0.1:{port}", METRILARK__CLICKHOUSE__USER="metrilark",
                   METRILARK__CLICKHOUSE__DATABASE=DATABASE,
                   METRILARK__CLICKHOUSE__PASSWORD_FILE=str(self.secrets / "clickhouse-admin"))
        checked([str(self.binary), "migrate-clickhouse", *args], "migrate-clickhouse", env=env)

    @contextmanager
    def scratch(self, name: str) -> Iterator[tuple[str, ClickHouse]]:
        """A clean ClickHouse 26.8 with the repository's config on the backup network."""
        container = f"{self.services['STAND_PROJECT']}-{name}"
        env_file = self.directory("scratch") / f"{name}.env"
        # As the stand's clickhouse service: the image's entrypoint creates the
        # database as the admin, without which the runner's first request fails.
        env_file.write_text("".join(f"{key}={self.secret(secret)}\n" for key, secret in PASSWORD_ENV.items())
                            + f"CLICKHOUSE_PASSWORD={self.admin}\n")
        env_file.chmod(0o600)
        try:
            checked(["docker", "run", "-d", "--rm", "--name", container, "--network", self.network,
                     "--label", f"metrilark.stand={self.services['STAND_ID']}", "--memory", "1g", "--cpus", "1",
                     "--env-file", str(env_file), "-e", "CLICKHOUSE_SKIP_USER_SETUP=1", "-e", "CLICKHOUSE_USER=metrilark",
                     "-e", f"CLICKHOUSE_DB={DATABASE}",
                     "-e", "CLICKHOUSE_DEFAULT_ACCESS_MANAGEMENT=0", "-p", "127.0.0.1::8123",
                     "-v", f"{ROOT}/config/clickhouse/server.xml:/etc/clickhouse-server/config.d/metrilark.xml:ro",
                     "-v", f"{ROOT}/deploy/local-staging/clickhouse-memory.xml:"
                           "/etc/clickhouse-server/config.d/zz-stand-memory.xml:ro",
                     "-v", f"{ROOT}/config/clickhouse/users.xml:/etc/clickhouse-server/users.xml:ro",
                     CLICKHOUSE_IMAGE], f"scratch ClickHouse {name}")
        finally:
            env_file.unlink()
        try:
            port = int(checked(["docker", "port", container, "8123"], "docker port").split(":")[-1])
            clickhouse = ClickHouse(port, "metrilark", self.admin)
            deadline = time.monotonic() + 90
            while True:
                try:
                    clickhouse.query("SELECT 1")
                    break
                except (OSError, RuntimeError):
                    if time.monotonic() > deadline:
                        raise
                    time.sleep(1)
            yield container, clickhouse
        finally:
            run(["docker", "stop", "-t", "10", container])

    def restore(self, reader: Path, backup_id: str, container: str, port: int) -> subprocess.CompletedProcess[str]:
        return run([str(BACKUP_SCRIPTS / "ch_restore_load.sh"), "--backup-id", backup_id, "--target", container,
                    "--target-port", str(port), "--network", self.network, "--image", IMAGE,
                    "--bin", str(self.binary), "--secrets", str(reader)])


# --- cases ---------------------------------------------------------------------------

def restored_problems(label: str, stand: Stand, reader: Path, backup_id: str, source: ClickHouse,
                      columns: Mapping[str, list[str]], target: str, clickhouse: ClickHouse) -> list[str]:
    result = stand.restore(reader, backup_id, target, clickhouse.port)
    if result.returncode:
        return [f"{label}: restore failed ({result.returncode}): {result.stderr[-600:]}"]
    expected = dict(stand.source().ledger())
    problems = table_problems(label, source.stats(columns), clickhouse.stats(columns))
    problems += ledger_problems(label, clickhouse.ledger(), expected)
    print(f"ch-backup: {label}: {len(columns)} tables match after restore, ledger {len(expected)} runner rows")
    return problems


def head_case(stand: Stand, writer: Path, reader: Path) -> list[str]:
    source = stand.source()
    engines = dict(line.split("\t", 1) for line in source.query(
        "SELECT name, engine_full FROM system.tables WHERE database = {db:String} FORMAT TSVRaw",
        {"db": DATABASE}).splitlines())
    problems = masked_engine_problems(engines)
    source.seed(SEED_TABLES)
    stand.plant_stale_shadow()
    stand.backup_stand(writer, "head")
    metric = stand.textfile() / "clickhouse_backup.prom"
    metric_text = metric.read_text() if metric.exists() else ""
    listing = "" if SHADOW_METRIC.findall(metric_text) == ["0"] else stand.shadow_listing()
    problems += shadow_problems(metric_text, stand.stale_shadow_left(), listing)
    problems += manifest_details_problems(json.loads(stand.s3(reader, "GET", "evidence/manifests/ch/head.done.json")))
    columns = {table: source.columns(table) for table in source.tables()}
    with stand.scratch("restore-head") as (target, clickhouse):
        problems += restored_problems("head", stand, reader, "head", source, columns, target, clickhouse)
    return problems


def refusal_case(stand: Stand, writer: Path, reader: Path) -> list[str]:
    source = stand.source()
    manifest = stand.s3(reader, "GET", "evidence/manifests/ch/head.done.json")
    version = copy_migration_version(manifest)
    for backup_id, changes in (("tampered-version", {"clickhouse_migration_version": version - 1}),
                               ("tampered-fingerprint", {"schema_fingerprint": "0" * 64}),
                               ("tampered-ahead", {"clickhouse_migration_version": version + 1})):
        stand.s3(reader, "PUT", f"evidence/manifests/ch/{backup_id}.done.json", tampered(manifest, backup_id, **changes))
    source.query(f"ALTER TABLE {DATABASE}.events_raw MODIFY TTL analytic_date + toIntervalMonth(14)")
    try:
        stand.backup_stand(writer, "extra-ttl")
    finally:
        source.query(f"ALTER TABLE {DATABASE}.events_raw MODIFY TTL analytic_date + toIntervalMonth(13)")
    problems = []
    for backup_id, expected in (("tampered-version", FINGERPRINT_MISMATCH), ("tampered-fingerprint",
                                FINGERPRINT_MISMATCH), ("tampered-ahead", None), ("extra-ttl", FINGERPRINT_MISMATCH)):
        with stand.scratch(f"refuse-{backup_id}") as (target, clickhouse):
            result = stand.restore(reader, backup_id, target, clickhouse.port)
            problems += refusal_problems(backup_id, result.returncode, expected, clickhouse.rows())
            if backup_id == "tampered-ahead" and "clickhouse_migration_target_ahead" not in result.stderr:
                problems.append("tampered-ahead: refused without clickhouse_migration_target_ahead")
            print(f"ch-backup: {backup_id}: restore refused with {result.returncode}, nothing attached")
    return problems


def v3_case(stand: Stand, writer: Path, reader: Path) -> list[str]:
    with stand.scratch("source-v3") as (source_name, source):
        stand.migrate(source.port, "--to", "3")
        source.seed(SEED_TABLES)
        stand.backup_scratch(writer, source_name, "from-v3")
        columns = {table: source.columns(table) for table in source.tables()}
        with stand.scratch("restore-v3") as (target, clickhouse):
            problems = restored_problems("v3->head", stand, reader, "from-v3", source, columns, target, clickhouse)
            added = "pageview_visitor_days" in clickhouse.columns("agg_dim_daily")
            if not added:
                problems.append("v3->head: the forward migration did not run after the data was attached")
    return problems


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--state-dir", required=True, type=Path)
    args = parser.parse_args(argv)
    stand = Stand(args.state_dir.resolve())
    stop_host_processes(args.state_dir)
    build_image()
    # cp_restore and journal failover logins of `backup manifest done` (S8),
    # as the PostgreSQL step provisions them; cleared below.
    logins = load("metrilark_stand_pg_backup_checks", ROOT / "scripts/ci/stand_pg_backup_checks.py").Stand(
        args.state_dir.resolve())
    problems: list[str] = []
    try:
        writer, reader = stand.provision()
        stand.manifest_env = logins.operator_logins()
        # The refusals reuse the head copy; v3 stands alone.
        for cases in ((head_case, refusal_case), (v3_case,)):
            for case in cases:
                try:
                    problems += case(stand, writer, reader)
                except (OSError, RuntimeError, subprocess.SubprocessError, KeyError, ValueError, TypeError) as error:
                    problems.append(f"{case.__name__}: {type(error).__name__}: {error}")
                    break
    except (OSError, RuntimeError, subprocess.SubprocessError) as error:
        problems.append(f"setup: {error}")
    finally:
        try:
            # Setting NULL on a role that never got a password is a no-op.
            logins.clear_logins()
        except (OSError, RuntimeError, subprocess.SubprocessError) as error:
            problems.append(f"cleanup: the temporary logins were not cleared: {error}")
        shutil.rmtree(logins.work, ignore_errors=True)
        shutil.rmtree(stand.work, ignore_errors=True)
    for problem in problems:
        print(f"ch-backup: {problem}", file=sys.stderr)
    print(f"ch-backup: clickhouse_backup_2_8_3_on_26_8 {'failed' if problems else 'passed'}")
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
