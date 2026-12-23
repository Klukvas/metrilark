#!/usr/bin/env python3
"""ADR-0008 «Проверка до реализации», the part that runs locally on Garage.

1. pgBackRest 2.60.0 with PostgreSQL 18.6 does not copy the data of an
   UNLOGGED table, neither from the standby nor from the primary (canary).
   Controls that keep the search honest:
   * a canary in a logged table must be found in every backup;
   * a canary in an UNLOGGED column without SET STATISTICS 0 must show up in
     pg_statistic, and so in the backups: the leak ADR-0008 п. 5 guards against;
   * the salt column has SET STATISTICS 0 and must be found nowhere.
2. archive-push writes WAL to both repositories, and an unreachable repo2 does
   not stop archiving to repo1 — neither when repo2 refuses the connection nor
   when it never answers (its packets dropped). Then the queue: once the WAL
   waiting for repo2 exceeds archive-push-queue-max, pgBackRest drops it;
   segments already in repo1 must stay there (ADR-0008 п. 4).
   The gap is watched: scripts/backup/pg_archive_gap.py must report
   pgbackrest_repo_archive_gap{repo="1"} > 0 after the drop, and the
   runbook's full, taken once repo2 is back and the held WAL drained, must
   bring it back to 0 (4-07 S7).
   A hanging repo2 does stop repo1 after a few segments (5-03): the fix is
   the operator's detach, scripts/backup/pgbackrest_repo.sh run here as on
   main. After it the queue drains to repo1, a full to repo1 passes and the
   metrics say repo2 is detached, also with a leftover repo2-cipher-pass in
   conf.d. Attach while repo2 is still silent fails and rolls back (marker
   and metric stay); once repo2 answers, attach brings it back. Detaching
   repo1 while repo2 does not answer is refused. The keys sit in conf.d as in
   production, the repositories in pgbackrest.conf.
3. What Garage offers for the bucket checks (versioning, Object Lock,
   lifecycle). Garage v2.5.0 has neither versioning nor Object Lock, so the
   lock checks of ADR-0008 move to Hetzner Object Storage in 6-01; this step
   records the capabilities and starts failing the day Garage gains them, so
   the lock checks get written here instead.

pgBackRest talks S3 over TLS only, so each repository reaches Garage through a
Caddy TLS proxy; stopping the repo2 proxy makes repo2 unreachable.

Needs: Docker, the compose project from scripts/ci.sh (Garage up, buckets
pgbr-repo1 and pgbr-repo2 created by scripts/dev/garage-init.sh), boto3, and
METRILARK_DEV_S3_ACCESS_KEY_ID, METRILARK_DEV_S3_SECRET_KEY, METRILARK_DEV_S3_PORT,
COMPOSE_PROJECT_NAME in the environment.

Prints one line per finding and exits 1 if any expectation fails.
"""
from __future__ import annotations

import json
import os
import re
import secrets
import subprocess
import sys
import tempfile
import time
from pathlib import Path

import boto3
import botocore.exceptions

ROOT = Path(__file__).resolve().parents[2]
IMAGE = "metrilark-ci-pgbackrest:2.60.0"
CADDY_IMAGE = (
    "caddy:2.11.9-alpine@sha256:0bbb055bda6793c999bde78b1b5ce3e89f829fb031af2cf50056ea1246559fee"
)
BUCKETS = {1: "pgbr-repo1", 2: "pgbr-repo2"}
GAP_SCRIPT = ROOT / "scripts/backup/pg_archive_gap.py"
GAP_METRIC = re.compile(r'^pgbackrest_repo_archive_gap\{repo="(\d+)"\} (\d+)$', re.MULTILINE)
NOT_IMPLEMENTED = "NotImplemented"  # what Garage v2.5.0 answers, pinned
WAL_WAIT_SECONDS = 90
# A silent repo2 makes every push wait for io-timeout first (set low in
# cluster.sh so the run stays short), so repo1 gets the segment later.
SILENT_WAIT_SECONDS = 180
QUEUE_MAX = "48MiB"  # three 16 MiB segments
OVERFLOW_SEGMENTS = 6
LATE_PUSH_SECONDS = 30
# repo2 answers again: PostgreSQL retries the held segment after at most 60 s
# (its archiver's back-off), then the queue empties.
DRAIN_SECONDS = 120
# Detach (5-03): segments switched while repo2 is silent; more than the
# process-max + 1 window, so repo1 must stall before the last one.
STALL_SEGMENTS = 8
STALL_SECONDS = 45
REPO_TOOL = ROOT / "scripts/backup/pgbackrest_repo.sh"
REPO_STATE = "/pg/repo-state"
# Bounds handed to pgbackrest_repo.sh: the probe of the remaining repository
# (io-timeout is 10 s here), its check on attach, the wait for the queue.
PROBE_SECONDS = 20
CHECK_SECONDS = 90
DETACH_DRAIN_SECONDS = 120
# After the tool saw the queue drain: how long S3 may take to list it.
LIST_SECONDS = 30
SERIES = re.compile(r'^pgbackrest_repo_(archive_gap|archive_gap_unknown|archive_lag_segments|detached)'
                    r'\{repo="(\d+)"\} (\d+)$', re.MULTILINE)


class Check:
    def __init__(self) -> None:
        self.failures: list[str] = []

    def expect(self, ok: bool, message: str) -> None:
        print(f"  {'ok  ' if ok else 'FAIL'} {message}")
        if not ok:
            self.failures.append(message)


def run(*args: str, capture: bool = True) -> str:
    result = subprocess.run(args, check=False, capture_output=capture, text=True)
    if result.returncode != 0:
        # A failed pgBackRest step can leave stderr empty and its error on the
        # console (stdout): without the stdout tail the exit code is all we see.
        output = (result.stderr or "").strip() or (result.stdout or "").strip()[-2000:]
        raise RuntimeError(f"{' '.join(args[:4])}… exited {result.returncode}: {output}")
    return result.stdout if capture else ""


def env(name: str) -> str:
    value = os.environ.get(name, "")
    if not value:
        raise SystemExit(f"adr0008: {name} is not set")
    return value


class Lab:
    """The containers of one run; removed in `close` whatever happened."""

    def __init__(self, project: str) -> None:
        self.network = f"{project}_default"
        self.pg = f"{project}-pgbr"
        self.proxies = {1: f"{project}-s3a", 2: f"{project}-s3b"}

    def close(self) -> None:
        names = [self.pg, *self.proxies.values()]
        # -v: the postgres image declares a VOLUME; leave no anonymous volumes.
        subprocess.run(["docker", "rm", "-f", "-v", *names], check=False, capture_output=True)

    def start(self, key: str, secret: str) -> None:
        self.close()
        run("docker", "build", "-q", "-t", IMAGE, str(ROOT / "scripts/ci/pgbackrest"))
        for repo, name in self.proxies.items():
            alias = f"s3repo{repo}"
            run(
                "docker", "run", "-d", "--name", name, "--network", self.network,
                "--network-alias", alias, CADDY_IMAGE,
                "caddy", "reverse-proxy", "--from", f"https://{alias}",
                "--to", "http://garage:3900", "--internal-certs",
            )
        run(
            "docker", "run", "-d", "--name", self.pg, "--network", self.network,
            "-e", f"S3_KEY={key}", "-e", f"S3_SECRET={secret}",
            "-e", "REPO1_HOST=s3repo1", "-e", f"REPO1_BUCKET={BUCKETS[1]}",
            "-e", "REPO2_HOST=s3repo2", "-e", f"REPO2_BUCKET={BUCKETS[2]}",
            IMAGE,
        )
        for repo, name in self.proxies.items():
            if not wait_for(lambda name=name, repo=repo: self.proxy_ready(name, repo), 30):
                raise RuntimeError(f"TLS proxy {name} did not come up")

    def proxy_ready(self, name: str, repo: int) -> bool:
        """The proxy answers TLS with Garage behind it: any HTTP status line
        counts (Garage refuses the unsigned request). BusyBox wget exits 1 for
        every failure, so its status line is what tells them apart."""
        result = subprocess.run(
            ["docker", "exec", name, "sh", "-c", f"wget -S -O /dev/null https://s3repo{repo}/ 2>&1"],
            capture_output=True, check=False, text=True,
        )
        return "HTTP/1.1 " in result.stdout

    def step(self, *args: str, env: dict[str, str] | None = None) -> str:
        settings = [option for name, value in (env or {}).items() for option in ("-e", f"{name}={value}")]
        return run("docker", "exec", *settings, self.pg, "cluster.sh", *args)

    def stop_proxy(self, repo: int) -> None:
        run("docker", "stop", "-t", "1", self.proxies[repo])

    def start_proxy(self, repo: int) -> None:
        run("docker", "start", self.proxies[repo])
        if not wait_for(lambda: self.proxy_ready(self.proxies[repo], repo), 30):
            raise RuntimeError(f"TLS proxy {self.proxies[repo]} did not come back")

    def silence_proxy(self, repo: int) -> None:
        """Drop every packet to the proxy's TLS port: connections hang instead
        of being refused, like a provider that stopped answering. Runs
        iptables as root in the proxy's network namespace."""
        self.proxy_firewall(repo, "-I")

    def unsilence_proxy(self, repo: int) -> None:
        """Remove the DROP of silence_proxy: the provider answers again."""
        self.proxy_firewall(repo, "-D")

    def proxy_firewall(self, repo: int, action: str) -> None:
        run(
            "docker", "run", "--rm", "--user", "root", "--cap-add", "NET_ADMIN",
            "--network", f"container:{self.proxies[repo]}", "--entrypoint", "iptables", IMAGE,
            action, "INPUT", "-p", "tcp", "--dport", "443", "-j", "DROP",
        )


class Repos:
    def __init__(self, port: str, key: str, secret: str) -> None:
        self.s3 = boto3.client(
            "s3", endpoint_url=f"http://127.0.0.1:{port}", region_name="garage",
            aws_access_key_id=key, aws_secret_access_key=secret,
        )

    def keys(self, repo: int, prefix: str) -> list[str]:
        found: list[str] = []
        token: dict[str, str] = {}
        while True:
            page = self.s3.list_objects_v2(Bucket=BUCKETS[repo], Prefix=prefix, **token)
            found += [item["Key"] for item in page.get("Contents", [])]
            if not page.get("IsTruncated"):
                return found
            token = {"ContinuationToken": page["NextContinuationToken"]}

    def empty(self) -> None:
        for repo, bucket in BUCKETS.items():
            for key in self.keys(repo, ""):
                self.s3.delete_object(Bucket=bucket, Key=key)

    def search(self, repo: int, prefix: str, needles: dict[str, bytes]) -> dict[str, list[str]]:
        hits: dict[str, list[str]] = {name: [] for name in needles}
        for key in self.keys(repo, prefix):
            body = self.s3.get_object(Bucket=BUCKETS[repo], Key=key)["Body"].read()
            for name, needle in needles.items():
                if needle in body:
                    hits[name].append(key.removeprefix(prefix))
        return hits

    def has_wal(self, repo: int, segment: str) -> bool:
        return any(segment in key for key in self.keys(repo, "pgbackrest/archive/ci/"))


def last_label(info_json: str) -> str:
    return json.loads(info_json)[0]["backup"][-1]["label"]


def check_unlogged(lab: Lab, repos: Repos, check: Check) -> None:
    salt = secrets.token_hex(32)
    stats_canary = f"stats-canary-{secrets.token_hex(12)}"
    logged_canary = f"logged-canary-{secrets.token_hex(12)}"
    lab.step("setup", salt, stats_canary, logged_canary)
    check.expect(lab.step("disk-has", salt).strip() != "0",
                 "salt is on the primary's disk in the searched form (control: the search could find it)")

    stats = dict(line.split("|", 1) for line in lab.step("stats").splitlines() if "|" in line)
    check.expect(stats_canary in stats.get("probe", ""), "pg_statistic holds the UNLOGGED column without SET STATISTICS 0 (control)")
    check.expect("salt" not in stats and "salt_hex" not in stats, "pg_statistic has no row for the salt columns (SET STATISTICS 0)")
    statistic_file = f"/{lab.step('statistic-filenode').strip()}"

    needles = {
        "salt": bytes.fromhex(salt),
        "salt_hex": salt.encode(),
        "stats": stats_canary.encode(),
        "logged": logged_canary.encode(),
    }
    for repo, source in ((1, "standby"), (2, "standby"), (1, "primary")):
        label = last_label(lab.step("backup", str(repo), source))
        hits = repos.search(repo, f"pgbackrest/backup/ci/{label}/", needles)
        where = f"repo{repo}, backup from {source} ({label})"
        check.expect(bool(hits["logged"]), f"{where}: logged canary found, the search works (control)")
        check.expect(any(path.endswith(statistic_file) for path in hits["stats"]),
                     f"{where}: statistics canary found in pg_statistic ({', '.join(hits['stats'][:3]) or 'nowhere'}) "
                     "— pg_statistic does reach copies")
        check.expect(not hits["salt"] and not hits["salt_hex"],
                     f"{where}: salt canary absent{'' if not (hits['salt'] or hits['salt_hex']) else ' — found in ' + ', '.join(hits['salt'] + hits['salt_hex'])}")
    for repo in (1, 2):
        archive = repos.search(repo, "pgbackrest/archive/ci/", {"salt": bytes.fromhex(salt), "salt_hex": salt.encode()})
        check.expect(not archive["salt"] and not archive["salt_hex"], f"repo{repo}: salt canary absent from the WAL archive")


def wait_for(predicate, seconds: int) -> bool:
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        if predicate():
            return True
        time.sleep(2)
    return predicate()


def archiver(lab: Lab) -> tuple[int, str, int]:
    """archived_count, last_archived_wal, failed_count of pg_stat_archiver."""
    archived, last, failed, _ = (lab.step("archiver").strip().split("|") + ["", "", "", ""])[:4]
    return int(archived or 0), last, int(failed or 0)


def waiting(lab: Lab) -> int:
    """WAL segments PostgreSQL still holds for the archiver (.ready files)."""
    return int(lab.step("ready-count").strip() or 0)


def check_held(lab: Lab, check: Check, case: str, segment: str, failed_before: int, seconds: int) -> None:
    """While a repo fails, PostgreSQL counts the push as failed and keeps the
    segment in pg_wal even though repo1 has it (archive-async reports a push
    as failed while any repo fails). Alerts and the pg_wal budget rely on it."""
    counted = wait_for(lambda: archiver(lab)[2] > failed_before, seconds)
    _, last, failed = archiver(lab)
    check.expect(counted and last < segment, f"{case}: PostgreSQL counts the push as failed "
                 f"(failed_count {failed_before} -> {failed}, last_archived={last or '-'})")
    held = lab.step("wal-status", segment).strip()
    check.expect(held == "ready", f"{case}: pg_wal keeps {segment} as .ready ({held}; {waiting(lab)} waiting)")


def check_wal(lab: Lab, repos: Repos, check: Check) -> None:
    segment = lab.step("switch-wal", "2").split()[-1]
    both = wait_for(lambda: repos.has_wal(1, segment) and repos.has_wal(2, segment), WAL_WAIT_SECONDS)
    check.expect(both, f"WAL {segment} archived to repo1 and repo2")

    _, _, failed_before = archiver(lab)
    lab.stop_proxy(2)
    segment = lab.step("switch-wal", "3").split()[-1]
    in_repo1 = wait_for(lambda: repos.has_wal(1, segment), WAL_WAIT_SECONDS)
    check.expect(in_repo1, f"repo2 refuses: WAL {segment} still reaches repo1 within {WAL_WAIT_SECONDS} s")
    check.expect(not repos.has_wal(2, segment), "repo2 refuses: the segment is missing there, so the outage was real (control)")
    check_held(lab, check, "repo2 refuses", segment, failed_before, WAL_WAIT_SECONDS)

    lab.start_proxy(2)
    caught_up = wait_for(lambda: repos.has_wal(2, segment) and archiver(lab)[1] >= segment and waiting(lab) == 0,
                         WAL_WAIT_SECONDS)
    check.expect(caught_up, f"repo2 back: the held segments reach repo2, last_archived moves to {segment}, "
                 f"pg_wal lets them go ({waiting(lab)} waiting)")


def check_silent_repo(lab: Lab, repos: Repos, check: Check) -> str:
    """repo2 drops every packet. Returns the segment it was checked with."""
    lab.silence_proxy(2)
    probe = lab.step("tcp-probe", "s3repo2", "443").strip()
    check.expect(probe == "timeout", f"repo2 silent: a TCP connect hangs instead of being refused ({probe}) (control)")
    _, _, failed_before = archiver(lab)
    segment = lab.step("switch-wal", "2").split()[-1]
    in_repo1 = wait_for(lambda: repos.has_wal(1, segment), SILENT_WAIT_SECONDS)
    check.expect(in_repo1, f"repo2 silent: WAL {segment} still reaches repo1 within {SILENT_WAIT_SECONDS} s")
    check.expect(not repos.has_wal(2, segment), "repo2 silent: the segment is missing there (control)")
    check_held(lab, check, "repo2 silent, like a refusal", segment, failed_before, SILENT_WAIT_SECONDS)
    return segment


def check_queue_overflow(lab: Lab, repos: Repos, check: Check, silent_segment: str) -> list[str]:
    """repo2 still silent: shrink the queue, overflow it, and see what is left.

    pgBackRest drops the queued WAL for every repository, not only for the
    failing one: segments it had not pushed yet never reach repo1, so an
    overflow is a PITR gap in repo1 as well (finding of 1-12 for ADR-0008
    п. 4). Segments pushed to repo1 before the drop stay. The check pins the
    gap, so a pgBackRest that starts keeping repo1 whole shows up. Returns the
    segments missing from repo1."""
    before = set(repos.keys(1, "pgbackrest/archive/ci/"))
    check.expect(any(silent_segment in key for key in before),
                 f"queue: repo1 holds {silent_segment} from the silent case before the overflow (control)")
    lab.step("set-option", "archive-push-queue-max", QUEUE_MAX)
    segment = lab.step("switch-wal", str(OVERFLOW_SEGMENTS)).split()[-1]
    drained = wait_for(lambda: archiver(lab)[1] >= segment and waiting(lab) == 0, SILENT_WAIT_SECONDS)
    _, last, _ = archiver(lab)
    check.expect(drained, f"queue over {QUEUE_MAX}: pgBackRest drops the WAL and reports success, "
                 f"PostgreSQL moves on (last_archived={last or '-'}, {waiting(lab)} waiting)")
    dropped = list(dict.fromkeys(re.findall(r"dropped WAL file '([0-9A-F]{24})'", lab.step("dropped-log"))))
    check.expect(bool(dropped), f"queue over the max: pgBackRest logs the drop ({len(dropped)} segment(s): {', '.join(dropped)})")
    after = set(repos.keys(1, "pgbackrest/archive/ci/"))
    check.expect(before <= after, f"queue over the max: all {len(before)} WAL file(s) already in repo1 are still there")
    # Nothing left to push: PostgreSQL marked each dropped segment done, so no
    # later push can bring it to repo1; the wait covers a push in flight.
    pending = [name for name in dropped if lab.step("wal-status", name).strip() == "ready"]
    check.expect(not pending, f"queue over the max: no dropped segment is still waiting in pg_wal ({pending or 'none'})")
    wait_for(lambda: all(repos.has_wal(1, name) for name in dropped), LATE_PUSH_SECONDS)
    kept = [name for name in dropped if repos.has_wal(1, name)]
    lost = [name for name in dropped if name not in kept]
    print(f"  note dropped and already in repo1 (pushed before the drop): {', '.join(kept) or 'none'}")
    check.expect(bool(lost), f"queue over the max: segments dropped before their push never reach repo1 — a PITR gap "
                 f"in repo1, not only in repo2 ({len(lost)} missing: {', '.join(lost) or 'none'})")
    return lost


def archive_gaps(lab: Lab, textfile: Path) -> dict[int, int]:
    """pgbackrest_repo_archive_gap per repository, as the textfile has it."""
    run(sys.executable, "-I", str(GAP_SCRIPT), "--textfile", str(textfile), "--stanza", "ci",
        "--exec", f"docker exec {lab.pg}")
    return {int(repo): int(gap) for repo, gap in GAP_METRIC.findall(textfile.read_text())}


def check_gap_metric(lab: Lab, repos: Repos, check: Check, lost: list[str]) -> None:
    """pitr_gap_repo1_metric_after_queue_drop (4-07 S7): the drop shows up as
    a gap after repo1's newest backup, and the runbook's new base in repo1
    leaves nothing missing after it.

    The metric counts the segments missing below repo1's newest archived one.
    Right after the drop the hole is repo1's tail, so the metric sees it once
    the next segment lands in repo1: on a live primary within archive_timeout
    (60 s), here after one switch, still with repo2 silent as in production.

    The new base follows the runbook: repo2 back first, the held WAL drained,
    then the full that pg_backup.sh takes (repo1, then repo2). With repo2
    silent a repo1 backup did not finish in two runs (exit 82 at a 20 s and at
    a 1800 s archive-timeout: PostgreSQL's archiver stayed on the failed
    segment and the backup's stop segment never reached repo1), so the lab
    does not take one then. Every wait is bounded."""
    segment = lab.step("switch-wal", "1").split()[-1]
    arrived = wait_for(lambda: repos.has_wal(1, segment), SILENT_WAIT_SECONDS)
    check.expect(arrived, f"gap metric: WAL {segment} after the drop reaches repo1 while repo2 is silent (control)")
    with tempfile.TemporaryDirectory() as directory:
        textfile = Path(directory) / "pgbackrest.prom"
        before = archive_gaps(lab, textfile).get(1)
        check.expect(bool(before) and before == len(lost),
                     f'gap metric: pgbackrest_repo_archive_gap{{repo="1"}} = {before} after the drop '
                     f"(must be > 0 and equal the {len(lost)} segment(s) missing from repo1)")
        lab.unsilence_proxy(2)
        lab.step("set-option", "archive-push-queue-max", "1GiB")
        drained = wait_for(lambda: archiver(lab)[1] >= segment and waiting(lab) == 0, DRAIN_SECONDS)
        _, last, _ = archiver(lab)
        check.expect(drained, f"gap metric: repo2 answers again, the held WAL drains within {DRAIN_SECONDS} s "
                     f"(last_archived={last or '-'}, {waiting(lab)} waiting)")
        labels = {repo: backup_label(lab, repo) for repo in (1, 2)}
        check.expect(all(label.endswith("F") for label in labels.values()),
                     f"gap metric: the runbook's full goes to repo1 and repo2 once repo2 is back "
                     f"(repo1 {labels[1]}, repo2 {labels[2]})")
        after = archive_gaps(lab, textfile).get(1)
        check.expect(after == 0, f'gap metric: the new full brings repo1 back to 0 ({after})')


def repo_tool(lab: Lab, *args: str) -> subprocess.CompletedProcess[str]:
    """scripts/backup/pgbackrest_repo.sh in the lab container, as host/backup.sh runs it on main:
    the same script, with the config, the marker and PostgreSQL all in the container. The
    config is a file in the directory pgBackRest reads, as the directory mount on main: the
    tool's rename reaches the reader at once."""
    settings = {"CONF": "/etc/pgbackrest/pgbackrest.conf", "STATE_DIR": REPO_STATE, "STANZA": "ci",
                "DATABASE": "postgres", "PGHOST": "/var/run/postgresql", "PGPORT": "5432", "BY": "adr0008",
                "PROBE_SECONDS": str(PROBE_SECONDS), "CHECK_SECONDS": str(CHECK_SECONDS),
                "DRAIN_SECONDS": str(DETACH_DRAIN_SECONDS), "LANG": "C.UTF-8"}
    options = [option for name, value in settings.items() for option in ("-e", f"{name}={value}")]
    with REPO_TOOL.open() as script:
        return subprocess.run(["docker", "exec", "-i", *options, lab.pg, "bash", "-s", "--", *args], stdin=script,
                              capture_output=True, text=True, check=False,
                              timeout=PROBE_SECONDS + CHECK_SECONDS + DETACH_DRAIN_SECONDS + 60)


def tool_output(result: subprocess.CompletedProcess[str]) -> str:
    return " | ".join(line for line in (result.stdout + result.stderr).splitlines() if line.strip())[-600:]


def host_metrics(lab: Lab, textfile: Path) -> tuple[list[str], dict[str, dict[int, int]]]:
    """The marker and every per-repository series of pg_archive_gap.py, read
    as host/backup.sh metrics reads them: the marker names the detached
    repository to the script. Name -> repo -> value; PostgreSQL read too."""
    marker = repo_tool(lab, "detached").stdout.split()
    detached = ["--detached-repo", marker[0], "--detached-since", marker[1]] if len(marker) == 2 else []
    run(sys.executable, "-I", str(GAP_SCRIPT), "--textfile", str(textfile), "--stanza", "ci", "--database", "postgres",
        "--exec", f"docker exec {lab.pg}", *detached)
    found: dict[str, dict[int, int]] = {}
    for name, repo, value in SERIES.findall(textfile.read_text()):
        found.setdefault(name, {})[int(repo)] = int(value)
    return marker, found


def check_detach(lab: Lab, repos: Repos, check: Check, textfile: Path) -> None:
    """The decision of 5-03: a hanging repository is taken out of the config by
    the operator (host/backup.sh repo-detach). Runs
    scripts/backup/pgbackrest_repo.sh itself, not a copy of its logic. Starts
    with both repositories healthy and a full in each (check_gap_metric).
    Every wait is bounded."""
    lab.silence_proxy(2)
    segments = lab.step("switch-wal", str(STALL_SEGMENTS)).split()
    wait_for(lambda: repos.has_wal(1, segments[0]), STALL_SECONDS)
    time.sleep(STALL_SECONDS // 3)
    arrived = [name for name in segments if repos.has_wal(1, name)]
    check.expect(len(arrived) < len(segments),
                 f"detach: repo2 silent, {len(segments)} segments switched: repo1 stalls before the last "
                 f"({len(arrived)} of {len(segments)} arrived)")

    refused = repo_tool(lab, "detach", "1", "adr0008 refusal case")
    still = lab.step("repos-configured").split()
    check.expect(refused.returncode != 0 and "did not answer" in refused.stderr and still == ["1", "2"],
                 f"detach: repo1 is refused while repo2 does not answer, the config keeps both "
                 f"(exit {refused.returncode}, {still}): {tool_output(refused)}")

    # The tool itself waits (bounded) for the queue and fails if it does not
    # drain; the lab then gives S3 a short while to list what arrived.
    detached = repo_tool(lab, "detach", "2", "adr0008: repo2 молчит")
    configured = lab.step("repos-configured").split()
    check.expect(detached.returncode == 0 and configured == ["1"] and "drained to repo1" in detached.stdout,
                 f"detach: repo2 taken out and the queue drained to repo1 within {DETACH_DRAIN_SECONDS} s "
                 f"(exit {detached.returncode}, config {configured}): {tool_output(detached)}")
    lab.step("stray-cipher-pass", "on")
    drained = wait_for(lambda: all(repos.has_wal(1, name) for name in segments) and waiting(lab) == 0, LIST_SECONDS)
    check.expect(drained, f"detach: all {len(segments)} segments are in repo1 and pg_wal holds nothing back "
                 f"({waiting(lab)} waiting)")
    label = backup_label(lab, 1)
    check.expect(label.endswith("F"), f"detach: backup --repo=1 --type=full passes while repo2 is silent and its "
                 f"repo2-cipher-pass is left in conf.d ({label})")
    marker, metrics = host_metrics(lab, textfile)
    gap, lag = metrics.get("archive_gap", {}).get(1), metrics.get("archive_lag_segments", {}).get(1)
    check.expect(marker[:1] == ["2"] and metrics.get("detached") == {1: 0, 2: 1} and gap == 0
                 and lag is not None and lag <= 1 and 2 not in metrics.get("archive_gap_unknown", {}),
                 f"detach: metrics say repo2 detached, repo1 gap {gap} and tail lag {lag} segment(s), "
                 f"nothing read from repo2 (marker {marker}, {metrics})")
    lab.step("stray-cipher-pass", "off")


def check_attach(lab: Lab, repos: Repos, check: Check, textfile: Path) -> None:
    """repo-attach: refused and rolled back while repo2 is still silent, then
    back once it answers; a full to repo2 and a new segment in both."""
    early = repo_tool(lab, "attach", "2")
    configured = lab.step("repos-configured").split()
    marker, metrics = host_metrics(lab, textfile)
    check.expect(early.returncode != 0 and "stays detached" in early.stderr and configured == ["1"]
                 and marker[:1] == ["2"] and metrics.get("detached") == {1: 0, 2: 1},
                 f"attach: refused while repo2 is silent, rolled back, still marked and reported detached "
                 f"(exit {early.returncode}, config {configured}, marker {marker}, {metrics.get('detached')}): "
                 f"{tool_output(early)}")

    lab.unsilence_proxy(2)
    # The refused attach made the archiver fail against repo2, and PostgreSQL
    # then backs off before its next try. The second attach's check waits for
    # a fresh segment, so it must not start inside that back-off: a segment
    # switched now and archived proves the archiver is pushing again.
    probe = lab.step("switch-wal", "1").split()[-1]
    resumed = wait_for(lambda: archiver(lab)[1] >= probe and waiting(lab) == 0, DRAIN_SECONDS)
    check.expect(resumed, f"attach: after the refusal the archiver pushes again ({probe}) and nothing waits "
                 f"within {DRAIN_SECONDS} s (last_archived={archiver(lab)[1] or '-'}, {waiting(lab)} waiting)")
    attached = repo_tool(lab, "attach", "2")
    configured = lab.step("repos-configured").split()
    check.expect(attached.returncode == 0 and configured == ["1", "2"] and "full backup to repo2" in attached.stdout,
                 f"attach: repo2 back, check of both passes, the operator is told to take a full "
                 f"(exit {attached.returncode}, config {configured}): {tool_output(attached)}")
    label = backup_label(lab, 2)
    check.expect(label.endswith("F"), f"attach: the full to repo2 passes ({label})")
    segment = lab.step("switch-wal", "1").split()[-1]
    both = wait_for(lambda: repos.has_wal(1, segment) and repos.has_wal(2, segment), WAL_WAIT_SECONDS)
    check.expect(both, f"attach: WAL {segment} reaches repo1 and repo2 again")
    marker, metrics = host_metrics(lab, textfile)
    check.expect(marker == [] and metrics.get("detached") == {1: 0, 2: 0},
                 f"attach: no marker, pgbackrest_repo_detached 0 for both (marker {marker}, {metrics.get('detached')})")


def check_detach_attach(lab: Lab, repos: Repos, check: Check) -> None:
    started = time.monotonic()
    with tempfile.TemporaryDirectory() as directory:
        textfile = Path(directory) / "pgbackrest.prom"
        check_detach(lab, repos, check, textfile)
        check_attach(lab, repos, check, textfile)
    print(f"  note detach and attach took {time.monotonic() - started:.0f} s")


def backup_label(lab: Lab, repo: int) -> str:
    """The label of a new full from the primary, or why it failed."""
    try:
        return last_label(lab.step("backup", str(repo), "primary"))
    except (RuntimeError, ValueError) as error:
        return f"failed: {error}"


def s3_status(call) -> str:
    try:
        call()
    except botocore.exceptions.ClientError as error:
        return error.response["Error"].get("Code", "error")
    return "ok"


def check_garage(repos: Repos, check: Check) -> None:
    bucket = BUCKETS[1]
    versioning = s3_status(lambda: repos.s3.put_bucket_versioning(
        Bucket=bucket, VersioningConfiguration={"Status": "Enabled"}))
    lock = s3_status(lambda: repos.s3.put_object_lock_configuration(Bucket=bucket, ObjectLockConfiguration={
        "ObjectLockEnabled": "Enabled", "Rule": {"DefaultRetention": {"Mode": "COMPLIANCE", "Days": 1}}}))
    key = f"lock-probe-{secrets.token_hex(4)}"
    retained = s3_status(lambda: repos.s3.put_object(
        Bucket=bucket, Key=key, Body=b"probe", ObjectLockMode="COMPLIANCE",
        ObjectLockRetainUntilDate="2099-01-01T00:00:00Z"))
    deleted = s3_status(lambda: repos.s3.delete_object(Bucket=bucket, Key=key))
    print(f"  note Garage: versioning {versioning}, Object Lock configuration {lock}, "
          f"PutObject with COMPLIANCE retention {retained}, delete of that object {deleted}")
    check.expect(versioning == NOT_IMPLEMENTED and lock == NOT_IMPLEMENTED,
                 f"Garage answers {NOT_IMPLEMENTED} to versioning and Object Lock: the lock checks stay in 6-01 "
                 "(another answer means either Garage gained them — write the lock checks here — or the call is wrong)")
    if retained == "ok" and deleted == "ok":
        print("  note Garage accepts ObjectLockMode on PutObject and ignores it: the object was deletable. "
              "Code must never take a successful PutObject as proof of a lock.")


def main() -> int:
    project = env("COMPOSE_PROJECT_NAME")
    key, secret = env("METRILARK_DEV_S3_ACCESS_KEY_ID"), env("METRILARK_DEV_S3_SECRET_KEY")
    repos = Repos(env("METRILARK_DEV_S3_PORT"), key, secret)
    lab = Lab(project)
    check = Check()
    try:
        repos.empty()
        lab.start(key, secret)
        print("ADR-0008: UNLOGGED data and pgBackRest 2.60.0 / PostgreSQL 18.6")
        check_unlogged(lab, repos, check)
        print("ADR-0008: WAL to two repositories")
        check_wal(lab, repos, check)
        print("ADR-0008: repo2 that never answers")
        silent_segment = check_silent_repo(lab, repos, check)
        print("ADR-0008: archive-push-queue-max overflow while repo2 is silent")
        lost = check_queue_overflow(lab, repos, check, silent_segment)
        print("ADR-0008: the PITR gap metric after the drop (4-07 S7)")
        check_gap_metric(lab, repos, check, lost)
        print("ADR-0008: repo2 hangs, the operator detaches and attaches it (5-03)")
        check_detach_attach(lab, repos, check)
        print("ADR-0008: Garage bucket capabilities")
        check_garage(repos, check)
    finally:
        lab.close()
    if check.failures:
        print(f"ADR-0008 checks: {len(check.failures)} failed", file=sys.stderr)
        return 1
    print("ADR-0008 checks: all passed")
    return 0


if __name__ == "__main__":
    sys.exit(main())
