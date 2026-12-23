#!/usr/bin/env python3
"""Step pg-backup (ticket 4-07 S7): pgBackRest on the local staging stand.

    python3 -I scripts/ci/stand_pg_backup_checks.py --state-dir <staging-up.sh state>

On a fresh stand with the light journal, its host processes stopped:

  1. provisioning: the values of config/pgbackrest/pgbackrest.conf.tmpl in a
     0700 directory (the stand's S3 key, fresh cipher passwords), the TLS
     proxy `pgbackrest-tls`, control-pg recreated with STAND_PGBACKREST_DIR so
     archiving is on, stanza-create;
  2. pg_backup_full_diff_and_archive_to_both_repos: scripts/backup/pg_backup.sh
     full puts the full in repo1 and repo2, diff in repo1 only, and a
     switched WAL segment reaches both repositories;
  3. the manifests of both runs through the real CLI (cp_restore and journal
     failover logins, the evidence bucket): .start and .done exist, .done
     lists only the copy's objects, their sha256 is that of the stored
     (encrypted) bytes, salt_excluded is true;
  4. the salt canary (D-6, K-19): after a restart the canary salt is on
     control-pg's disk, a restore of the full holds the logged canary and
     not the salt;
  5. pgbackrest_retention_by_time_14: the rendered configuration keeps fulls
     by time, and the oldest full in `info` is at most 22 days old. That no
     object version outlives 35 days is NOT_TESTED here: Garage has no
     versions (6-01).

Everything the check changed is put back: control-pg without archiving, the
proxy removed, the canaries deleted, the temporary role passwords cleared.
Nothing printed carries a secret.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import secrets
import shutil
import subprocess
import sys
import time
from collections.abc import Mapping
from datetime import datetime, timezone
from pathlib import Path
from types import ModuleType

ROOT = Path(__file__).resolve().parents[2]
COMMON_PATH = ROOT / "scripts/ci/stand_backup_checks.py"
STANZA = "metrilark"
DATABASE = "metrilark"
JOURNAL_DATABASE = "metrilark_journal"
REPO_BUCKETS = {1: "backups", 2: "backups-repo2"}
EVIDENCE = "evidence"
PROXY = "pgbackrest-tls"
OLDEST_FULL_DAYS = 22
WAL_WAIT_SECONDS = 180
HEALTH_WAIT_SECONDS = 120
CANARY_ROW = ("Etc/Canary", "1970-01-01")
RESTORE_DIR = "/tmp/pg-backup-check-restore"
# The CLI's PostgreSQL logins of `backup manifest done` and the published port each one dials.
LOGIN_PORTS = (("RESTORE_DB", "STAND_CONTROL_PG_PORT"), ("JOURNAL_FAILOVER_DB", "STAND_JOURNAL_PORT"))
FAILURE_TAIL = 600
# What `backup manifest done` prints when the journal refuses failover's login (crates/cli/src/backup_login.rs).
FAILOVER_LOGIN_REJECTED = "journal_failover_db_login_rejected"
# Lines of a container's log kept before it is recreated or restarted.
CONTAINER_LOG_LINES = 200


def common() -> ModuleType:
    """The helpers of the ClickHouse backup step (load, checked, write_secret)."""
    import importlib.util

    if "metrilark_stand_backup_checks" not in sys.modules:
        spec = importlib.util.spec_from_file_location("metrilark_stand_backup_checks", COMMON_PATH)
        if spec is None or spec.loader is None:
            raise RuntimeError(f"Cannot load {COMMON_PATH}")
        module = importlib.util.module_from_spec(spec)
        sys.modules["metrilark_stand_backup_checks"] = module
        spec.loader.exec_module(module)
    return sys.modules["metrilark_stand_backup_checks"]


# --- pure checks ---------------------------------------------------------------------

def backups_by_repo(info: list[dict]) -> dict[int, list[tuple[str, str]]]:
    """(type, label) of every backup, per repository."""
    found: dict[int, list[tuple[str, str]]] = {}
    for backup in info[0].get("backup", []):
        found.setdefault(backup["database"]["repo-key"], []).append((backup["type"], backup["label"]))
    return found


def archived_max(info: list[dict]) -> dict[int, str]:
    return {archive["database"]["repo-key"]: archive.get("max") or "" for archive in info[0].get("archive", [])}


def oldest_full_age_days(info: list[dict], now: float) -> float | None:
    starts = [backup["timestamp"]["start"] for backup in info[0].get("backup", []) if backup["type"] == "full"]
    return (now - min(starts)) / 86400 if starts else None


def manifest_problems(label: str, done: Mapping, prefix: str, digests: Mapping[str, str]) -> list[str]:
    """`digests`: sha256 recomputed from the bucket for some of the objects."""
    problems = []
    objects = done.get("objects", [])
    if not objects:
        problems.append(f"{label}: .done lists no objects")
    outside = [item["key"] for item in objects if not item["key"].startswith(prefix)]
    if outside:
        problems.append(f"{label}: .done lists objects outside {prefix}: {outside[:3]}")
    listed = {item["key"]: item["sha256"] for item in objects}
    problems += [f"{label}: sha256 of {key} differs from the stored bytes"
                 for key, digest in digests.items() if listed.get(key) != digest]
    if done.get("salt_excluded") is not True:
        problems.append(f"{label}: salt_excluded is not true")
    for field in ("label", "start_lsn", "stop_lsn", "timeline", "migration_version"):
        if field not in done.get("details", {}):
            problems.append(f"{label}: details lack {field}")
    for cursor in ("journal", "registry"):
        if cursor not in done.get("cursors", {}):
            problems.append(f"{label}: no {cursor} cursors")
    return problems


# --- the stand -----------------------------------------------------------------------

class Stand:
    def __init__(self, state_dir: Path) -> None:
        helpers = common()
        self.helpers = helpers
        self.module = helpers.load("metrilark_stand_services", ROOT / "scripts/dev/stand_services.py")
        self.services_file = state_dir / "services.env"
        # Beside compose.log: staging-up.sh keeps <state>/logs when the stand is removed.
        self.diagnostics = state_dir / "logs" / "containers"
        self.kept_logs = 0
        self.services = self.module.read_services(self.services_file)
        self.secrets = Path(self.services["STAND_SECRETS_DIR"])
        # The ch-backup step and the restore drill use this class for its logins
        # without calling provision(), so the directory is created with the object.
        self.work = state_dir / "pg-backup"
        self.work.mkdir(mode=0o700, parents=True, exist_ok=True)
        self.work.chmod(0o700)  # mkdir leaves an existing directory as it was
        self.binary = Path(self.services["STAND_BIN_DIR"]) / "metrilark"
        self.values = self.work / "values"

    def secret(self, name: str) -> str:
        return (self.secrets / name).read_text().strip()

    def compose(self, *args: str, env: Mapping[str, str] | None = None) -> str:
        return self.helpers.checked([*self.module.compose_command(self.services), *args], f"compose {args[0]}",
                                    env={**os.environ, **(env or {})}, cwd=ROOT)

    def container(self, service: str) -> str:
        return self.compose("ps", "-q", service).strip()

    def exec(self, service: str, *argv: str) -> str:
        return self.helpers.checked(["docker", "exec", "-u", "postgres", self.container(service), *argv],
                                    f"{service}: {argv[0]}")

    def sql(self, service: str, database: str, statement: str) -> str:
        return self.exec(service, "psql", "-X", "-At", "-v", "ON_ERROR_STOP=1", "-d", database, "-c", statement)

    def set_password(self, service: str, database: str, role: str, password: str) -> None:
        """ALTER ROLE ... PASSWORD with the literal kept out of the host's process list and the server log.

        The statement goes on stdin, not in the `docker exec` argv that `ps` shows. Inside the
        transaction statement logging is off even for a failure: the container log is saved for
        diagnostics (keep_container_log). Same as stand_secrets.py does."""
        statement = ("BEGIN;\nSET LOCAL log_statement = 'none';\nSET LOCAL log_min_error_statement = 'panic';\n"
                     f"ALTER ROLE {role} PASSWORD '{password}';\nCOMMIT;\n")
        self.helpers.checked(["docker", "exec", "-i", "-u", "postgres", self.container(service),
                              "psql", "-X", "-q", "-v", "ON_ERROR_STOP=1", "-d", database, "-f", "-"],
                             f"{service}: psql", input=statement)

    def pgbackrest(self, *args: str) -> str:
        return self.exec("control-pg", "pgbackrest", f"--stanza={STANZA}", *args)

    def info(self) -> list[dict]:
        return json.loads(self.pgbackrest("--output=json", "info"))

    def wait_healthy(self, service: str) -> None:
        deadline = time.monotonic() + HEALTH_WAIT_SECONDS
        while time.monotonic() < deadline:
            status = self.helpers.run(["docker", "inspect", "-f", "{{.State.Health.Status}}",
                                       self.container(service)]).stdout.strip()
            if status == "healthy":
                return
            time.sleep(2)
        raise RuntimeError(f"{service} did not become healthy")

    def provision(self) -> None:
        self.values.mkdir(mode=0o700, parents=True, exist_ok=True)
        pgdata = self.helpers.checked(["docker", "exec", self.container("control-pg"), "sh", "-c", 'echo "$PGDATA"'],
                                      "PGDATA").strip()
        values = {"stanza": STANZA, "pg_path": pgdata, "region": "garage", "verify_tls": "n",
                  "backup_standby": "n", "repo1_cipher_pass": secrets.token_hex(32),
                  "repo2_cipher_pass": secrets.token_hex(32)}
        for repo, bucket in REPO_BUCKETS.items():
            values |= {f"repo{repo}_endpoint": PROXY, f"repo{repo}_bucket": bucket,
                       f"repo{repo}_s3_key": self.secret("s3-access-key-id"),
                       f"repo{repo}_s3_key_secret": self.secret("s3-secret-key")}
        for name, value in values.items():
            self.helpers.write_secret(self.values, name, value)
        self.compose("--profile", "backup", "up", "-d", "--no-deps", PROXY)
        self.recreate_control_pg(self.values)
        self.pgbackrest("stanza-create")
        self.pgbackrest("check")

    def rediscover(self) -> None:
        """Docker picks a container's published loopback port at every start (`127.0.0.1::5432` in
        deploy/local-staging.yml), so a recreated or restarted container answers on a new one. Read the
        ports back into services.env, as `staging-up.sh start` does, so the CLI logins, the host processes
        and the later steps on this stand dial the container that runs now, not a closed port."""
        services = {**self.services, **self.module.discover(self.services)}
        self.module.write_services(self.services_file, services)
        self.services = services

    def keep_container_log(self, service: str, reason: str) -> Path | None:
        """The last lines of a container's log, saved before a recreate or restart: the server's own
        account of a refused login or a failed query is in the container that is about to go away.
        The same lines compose.log would hold; postgres logs no statements here (log_statement=none)."""
        container = self.container(service)
        if not container:
            return None
        result = self.helpers.run(["docker", "logs", "--timestamps", "--tail", str(CONTAINER_LOG_LINES), container])
        self.diagnostics.mkdir(mode=0o700, parents=True, exist_ok=True)
        self.kept_logs += 1
        path = self.diagnostics / f"{self.kept_logs:02d}-{service}-before-{reason}.log"
        # docker logs replays the container's stdout and stderr on its own two streams.
        path.write_text(f"# docker logs exit {result.returncode}\n{result.stdout}{result.stderr}")
        return path

    def recreate_control_pg(self, values: Path | None) -> None:
        env = {"STAND_PGBACKREST_DIR": str(values)} if values else {}
        self.keep_container_log("control-pg", "recreate")
        self.compose("up", "-d", "--no-deps", "--force-recreate", "control-pg", env=env)
        self.wait_healthy("control-pg")
        self.rediscover()

    def restart_control_pg(self) -> None:
        self.keep_container_log("control-pg", "restart")
        self.compose("restart", "control-pg")
        self.wait_healthy("control-pg")
        self.rediscover()

    def login_ports(self) -> dict[str, str]:
        """The CLI's port settings for the logins of `backup manifest done`, from the current services."""
        return {f"METRILARK__{section}__PORT": self.services[key] for section, key in LOGIN_PORTS}

    def unprovision(self) -> None:
        self.compose("--profile", "backup", "rm", "-s", "-f", PROXY)
        self.recreate_control_pg(None)

    def operator_logins(self) -> dict[str, str]:
        """The CLI's settings for `backup manifest`: temporary passwords for
        cp_restore and the journal's failover, cleared in `clear_logins`."""
        restore_password, failover_password = secrets.token_hex(24), secrets.token_hex(24)
        self.set_password("control-pg", DATABASE, "cp_restore", restore_password)
        self.set_password("journal-pg", JOURNAL_DATABASE, "failover", failover_password)
        self.helpers.write_secret(self.work, "cp-restore", restore_password)
        self.helpers.write_secret(self.work, "failover", failover_password)
        env = {key: value for key, value in os.environ.items() if not key.startswith("METRILARK__")}
        env |= {"METRILARK__ENV": "staging-local", "METRILARK_GIT_SHA": "0" * 40,
                "PG_EXEC": f"docker exec -u postgres {self.container('control-pg')}", "METRILARK": str(self.binary)}
        for section, bucket in (("BACKUP_EVIDENCE", EVIDENCE), ("BACKUP_SOURCE", REPO_BUCKETS[1])):
            env |= {f"METRILARK__{key}": value for key, value in self.module.garage(self.services, section,
                                                                                     bucket).items()}
        for section, database, password in (("RESTORE_DB", DATABASE, "cp-restore"),
                                            ("JOURNAL_FAILOVER_DB", JOURNAL_DATABASE, "failover")):
            env |= {f"METRILARK__{section}__HOST": "127.0.0.1", f"METRILARK__{section}__DATABASE": database,
                    f"METRILARK__{section}__PASSWORD_FILE": str(self.work / password)}
        return env | self.login_ports()

    def clear_logins(self) -> None:
        self.sql("control-pg", DATABASE, "ALTER ROLE cp_restore PASSWORD NULL")
        self.sql("journal-pg", JOURNAL_DATABASE, "ALTER ROLE failover PASSWORD NULL")

    def s3_get(self, bucket: str, key: str) -> bytes:
        config = self.work / "s3.curl"
        if not config.exists():
            self.helpers.write_secret(self.work, "s3.curl", 'user = "{}:{}"\n'.format(
                self.secret("s3-access-key-id"), self.secret("s3-secret-key")))
        result = subprocess.run(
            ["curl", "-fsS", "-K", str(config), "--aws-sigv4", "aws:amz:garage:s3",
             f"http://127.0.0.1:{self.services['STAND_GARAGE_PORT']}/{bucket}/{key}"],
            capture_output=True, timeout=300, check=False)
        if result.returncode:
            raise RuntimeError(f"S3 GET {bucket}/{key} failed ({result.returncode})")
        return result.stdout


# --- cases ---------------------------------------------------------------------------

def backup(stand: Stand, env: Mapping[str, str], kind: str, backup_id: str) -> None:
    """pg_backup.sh with the logins' ports as they are now: a restart since `env` was built moves them.

    On failure both tails are printed: the CLI answers with a bare code on stderr (the login and its
    reason, such as `restore_db_unreachable`; no host or SQL), and only
    stdout shows how far the wrapper got (`manifest start written`, pgBackRest's lines)."""
    result = stand.helpers.run(["bash", str(ROOT / "scripts/backup/pg_backup.sh"), kind, backup_id],
                               env={**env, **stand.login_ports()})
    if result.returncode:
        raise RuntimeError(f"pg_backup.sh {kind} failed ({result.returncode}): "
                           f"stderr: {result.stderr.strip()[-FAILURE_TAIL:]!r}; "
                           f"stdout: {result.stdout.strip()[-FAILURE_TAIL:]!r}"
                           f"{operator_address_hint(stand, result.stderr)}")


def operator_address_hint(stand: Stand, stderr: str) -> str:
    """The check that the declared operator address is true: the journal admits failover only from it,
    so a refusal means the declaration and the address the journal saw differ. Nothing is corrected."""
    if FAILOVER_LOGIN_REJECTED not in stderr:
        return ""
    kept = stand.keep_container_log("journal-pg", "failover-login-rejected")
    declared = stand.services.get("STAND_JOURNAL_OPERATOR_IPV4") or "none"
    return (f"; the declared operator address ({declared}) does not match the address the journal saw - "
            f"see the journal log line `pg_hba.conf rejects connection for host ...` in {kept or 'compose.log'}")


def wal_problems(stand: Stand) -> list[str]:
    segment = stand.sql("control-pg", DATABASE, "SELECT pg_walfile_name(pg_switch_wal())").strip()
    deadline = time.monotonic() + WAL_WAIT_SECONDS
    while time.monotonic() < deadline:
        maxima = archived_max(stand.info())
        if all(maxima.get(repo, "") >= segment for repo in REPO_BUCKETS):
            return []
        time.sleep(5)
    return [f"archive: WAL {segment} did not reach both repositories within {WAL_WAIT_SECONDS} s ({maxima})"]


def manifest_case(stand: Stand, backup_id: str) -> list[str]:
    start = json.loads(stand.s3_get(EVIDENCE, f"manifests/pg/{backup_id}.start.json"))
    done = json.loads(stand.s3_get(EVIDENCE, f"manifests/pg/{backup_id}.done.json"))
    prefix = f"pg/backup/{STANZA}/{done['details']['label']}/"
    sample = sorted(done.get("objects", []), key=lambda item: item["size"])[-3:]
    digests = {item["key"]: hashlib.sha256(stand.s3_get(REPO_BUCKETS[1], item["key"])).hexdigest()
               for item in sample}
    problems = manifest_problems(backup_id, done, prefix, digests)
    if start.get("backup_id") != backup_id or done.get("started_at") != start.get("started_at"):
        problems.append(f"{backup_id}: .done does not carry the .start it completes")
    return problems


def seed_canaries(stand: Stand) -> tuple[str, str]:
    salt, logged = secrets.token_hex(16), f"logged-canary-{secrets.token_hex(12)}"
    stand.sql("control-pg", DATABASE, "CREATE TABLE public.stand_backup_canary (v text); "
              f"INSERT INTO public.stand_backup_canary SELECT '{logged}' FROM generate_series(1, 50); "
              "INSERT INTO public.visitor_salt (timezone, local_date, salt) "
              f"VALUES ('{CANARY_ROW[0]}', '{CANARY_ROW[1]}', convert_to('{salt}', 'UTF8'))")
    # Only the shutdown checkpoint writes UNLOGGED buffers: restart so the
    # salt really sits in the files, else "absent from the copy" proves nothing.
    stand.restart_control_pg()
    return salt, logged


def drop_canaries(stand: Stand) -> None:
    stand.sql("control-pg", DATABASE, "DROP TABLE IF EXISTS public.stand_backup_canary; "
              f"DELETE FROM public.visitor_salt WHERE timezone = '{CANARY_ROW[0]}' AND local_date = '{CANARY_ROW[1]}'")


def files_with(stand: Stand, directory: str, needle: str) -> int:
    found = stand.exec("control-pg", "sh", "-c", f'grep -rlaF "$0" "$1" || true', needle, directory)
    return len(found.split())


def canary_problems(stand: Stand, salt: str, logged: str, label: str) -> list[str]:
    pgdata = (stand.values / "pg_path").read_text().strip()
    problems = []
    if not files_with(stand, f"{pgdata}/base", salt):
        problems.append("salt canary: not on control-pg's disk after the restart (control)")
    stand.exec("control-pg", "rm", "-rf", RESTORE_DIR)
    try:
        stand.pgbackrest("--repo=1", f"--set={label}", f"--pg1-path={RESTORE_DIR}", "restore")
        if not files_with(stand, RESTORE_DIR, logged):
            problems.append("salt canary: the logged canary is missing from the restored copy (control)")
        if files_with(stand, RESTORE_DIR, salt):
            problems.append("salt canary: the UNLOGGED salt is in the restored copy")
    finally:
        stand.exec("control-pg", "rm", "-rf", RESTORE_DIR)
    return problems


def repo_problems(stand: Stand) -> list[str]:
    found = backups_by_repo(stand.info())
    problems = []
    if [kind for kind, _ in found.get(1, [])] != ["full", "diff"]:
        problems.append(f"repo1 holds {found.get(1)}, expected the full and then the diff")
    if [kind for kind, _ in found.get(2, [])] != ["full"]:
        problems.append(f"repo2 holds {found.get(2)}, expected the full only")
    return problems


def retention_problems(stand: Stand) -> list[str]:
    conf = stand.exec("control-pg", "cat", "/etc/pgbackrest/pgbackrest.conf")
    problems = [f"retention: {line} missing from the rendered configuration"
                for line in ("repo1-retention-full-type=time", "repo1-retention-full=14",
                             "repo1-retention-history=14", "repo2-retention-full-type=time", "repo2-retention-full=14")
                if line not in conf.splitlines()]
    age = oldest_full_age_days(stand.info(), datetime.now(timezone.utc).timestamp())
    if age is None or age > OLDEST_FULL_DAYS:
        problems.append(f"retention: the oldest full is {age} days old, expected ≤ {OLDEST_FULL_DAYS}")
    print("pg-backup: every object version ≤ 35 days NOT_TESTED: Garage keeps no versions (6-01)")
    return problems


def run_cases(stand: Stand, env: Mapping[str, str]) -> list[str]:
    salt, logged = seed_canaries(stand)
    try:
        backup(stand, env, "full", "check-full")
        backup(stand, env, "diff", "check-diff")
        label = backups_by_repo(stand.info())[1][0][1]
        problems = repo_problems(stand) + wal_problems(stand)
        problems += manifest_case(stand, "check-full") + manifest_case(stand, "check-diff")
        problems += canary_problems(stand, salt, logged, label)
        return problems + retention_problems(stand)
    finally:
        drop_canaries(stand)


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--state-dir", required=True, type=Path)
    args = parser.parse_args(argv)
    stand = Stand(args.state_dir.resolve())
    stand.helpers.stop_host_processes(args.state_dir)
    problems: list[str] = []
    try:
        stand.provision()
        env = stand.operator_logins()
        try:
            problems = run_cases(stand, env)
        finally:
            stand.clear_logins()
    except (OSError, RuntimeError, ValueError, KeyError) as error:
        problems.append(f"{type(error).__name__}: {error}")
    finally:
        stand.unprovision()
        shutil.rmtree(stand.work, ignore_errors=True)
    for problem in problems:
        print(f"pg-backup: {stand.helpers.mask_secrets(problem)}", file=sys.stderr)
    print(f"pg-backup: pg_backup_full_diff_and_archive_to_both_repos {'failed' if problems else 'passed'}")
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
