"""Tests of 4-09 S15c: main's copy timers (infra/hosts/backup.sh), the
operator's .done.json (scripts/backup_done.sh) and rule backup-schedule of
infra-policy, with stubs for docker, ssh and the CLI.
"""
from __future__ import annotations

import importlib.util
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path
from types import ModuleType

ROOT = Path(__file__).resolve().parents[3]
SHA = "0123456789abcdef0123456789abcdef01234567"
UNITS = ROOT / "infra/templates/main/host/etc/systemd/system"
PATH = f"{Path(sys.executable).parent}:/usr/bin:/bin"
LOG_STUB = '#!/bin/sh\necho "$(basename "$0") $*" >> "$CALLS"\n'


def load(name: str, path: str) -> ModuleType:
    sys.dont_write_bytecode = True
    spec = importlib.util.spec_from_file_location(name, ROOT / path)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


RULES = load("infra_backup_rules_for_timers", "scripts/ci/infra_backup_rules.py")
VALUES = {"images.ch_backup": f"metrilark-ch-backup:{SHA}", "s3.backup_endpoint": "https://fsn1.example",
          "buckets.ch": "m-ch", "buckets.pg": "m-pg", "buckets.evidence": "m-evidence",
          "pgbackrest.repo1_host": "fsn1.example"}
BACKUP_ENV = ('ENVIRONMENT="staging"\nSTANZA="metrilark"\nEVIDENCE_ENDPOINT="https://nbg1.example"\n'
              'EVIDENCE_BUCKET="m-evidence"\nEVIDENCE_REGION="nbg1"\nBACKUP_ENDPOINT="https://fsn1.example"\n'
              'BACKUP_REGION="fsn1"\nPG_BUCKET="m-pg"\nCH_BUCKET="m-ch"\n')


def host_tools() -> dict[str, Path]:
    """Each runnable tool of /usr/bin and /bin once, by name.

    With a merged /usr, /bin is the same directory as /usr/bin, and a host
    whose toolchains were removed (a CI runner freeing disk) keeps dangling
    links to them; neither may decide what the test sees.
    """
    tools: dict[str, Path] = {}
    for directory in dict.fromkeys(Path(path).resolve() for path in ("/usr/bin", "/bin")):
        for tool in sorted(directory.iterdir()):
            if tool.name not in tools and tool.is_file() and os.access(tool, os.X_OK):
                tools[tool.name] = tool
    return tools


def units() -> dict[str, str]:
    return {f"{RULES.UNITS}/{path.name.removesuffix('.tmpl')}":
            path.read_text().replace("${METRILARK_HOST_DEPLOY_DIR}", "/opt/metrilark")
            for path in UNITS.glob("metrilark-backup-*.tmpl")}


SIDECAR = {"clickhouse-backup": {"image": VALUES["images.ch_backup"], "profiles": ["backup"],
                                 "environment": {"CH_S3_BUCKET_URL": "https://fsn1.example/m-ch"}}}


class ScheduleTests(unittest.TestCase):
    def test_the_templates_pass_on_main_and_nothing_runs_on_the_secondary(self) -> None:
        files = {**units(), "host/backup.env": BACKUP_ENV}
        self.assertEqual(RULES.check_schedule("x", "main", files, SIDECAR, VALUES), [])
        self.assertEqual(RULES.check_schedule("x", "secondary", {}, {}, VALUES), [])

    def test_another_time_or_a_lost_run_is_refused(self) -> None:
        for old, new in (("04:30:00 UTC", "05:30:00 UTC"), ("Persistent=true", "Persistent=false")):
            with self.subTest(new=new):
                files = {path: text.replace(old, new) if path.endswith("pg.timer") else text
                         for path, text in units().items()}
                self.assertEqual(len(RULES.check_timers("x", "main", files)), 1)

    def test_a_service_running_another_store_is_refused(self) -> None:
        files = {path: text.replace("backup.sh ch", "backup.sh pg") for path, text in units().items()}
        self.assertIn("must run host/backup.sh ch", RULES.check_timers("x", "main", files)[0])

    def test_timers_on_the_secondary_are_refused(self) -> None:
        self.assertIn("run on main", RULES.check_timers("x", "secondary", units())[0])

    def test_a_sidecar_that_starts_with_up_or_writes_elsewhere_is_refused(self) -> None:
        service = SIDECAR["clickhouse-backup"]
        self.assertIn("profiles", RULES.check_sidecar("x", {"clickhouse-backup": {**service, "profiles": []}},
                                                      VALUES)[0])
        exports = {**service, "environment": {"CH_S3_BUCKET_URL": "https://fsn1.example/m-exports"}}
        self.assertIn("not bucket m-ch", RULES.check_sidecar("x", {"clickhouse-backup": exports}, VALUES)[0])

    def test_backup_env_and_repo1_follow_the_values(self) -> None:
        self.assertIn("PG_BUCKET", RULES.check_backup_env("x", BACKUP_ENV.replace('"m-pg"', '"m-exports"'), VALUES)[0])
        moved = {**VALUES, "pgbackrest.repo1_host": "nbg1.example"}
        self.assertIn("backup project", RULES.check_backup_env("x", BACKUP_ENV, moved)[0])


class NodeScriptTests(unittest.TestCase):
    """infra/hosts/backup.sh sourced in a node directory of its own."""

    def setUp(self) -> None:
        self.work = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.work)
        node = self.node = self.work / "node"
        (node / "host").mkdir(parents=True)
        (node / "backup").mkdir()
        shutil.copy2(ROOT / "infra/hosts/backup.sh", node / "host/backup.sh")
        shutil.copy2(ROOT / "scripts/backup/pg_archive_gap.py", node / "backup/pg_archive_gap.py")
        shutil.copy2(ROOT / "scripts/backup/pgbackrest_repo.sh", node / "backup/pgbackrest_repo.sh")
        (node / "host/backup.env").write_text(BACKUP_ENV + f'TEXTFILE_DIR="{self.work}/textfile"\n'
                                              f'CH_TEXTFILE_DIR="{self.work}/sidecar"\n')
        self.write_compose(f"metrilark-app:{SHA}")
        (node / "backup/pg_backup.sh").write_text(
            'echo "pg_backup $* $MANIFEST_DONE $PENDING_DIR $METRILARK skipped_log=$SKIPPED_LOG detached=$DETACHED_REPO" >> "$CALLS"\n')
        for name in ("textfile", "sidecar", "state", "bin"):
            (self.work / name).mkdir()
        for name in ("docker", "date"):
            (self.work / "bin" / name).write_text(LOG_STUB + ('[ "$1" = -u ] && echo "${DAY:-3}"\n'
                                                              if name == "date" else "exit 1\n"))
            (self.work / "bin" / name).chmod(0o755)

    def write_compose(self, image: str) -> None:
        (self.node / "compose.json").write_text(json.dumps({"services": {"worker": {"image": image}}}))

    def run_function(self, call: str, **env: str) -> subprocess.CompletedProcess[str]:
        script = (f'source "{self.node}/host/backup.sh"; STATE="{self.work}/state"; PENDING="$STATE/pending"; '
                  f'SECRETS=/etc/metrilark/secrets; {call}')
        return subprocess.run(["bash", "-c", script], capture_output=True, text=True, timeout=60, check=False,
                              env={"PATH": f"{self.work / 'bin'}:{PATH}", "CALLS": str(self.work / "calls"), **env})

    def calls(self) -> list[str]:
        path = self.work / "calls"
        return path.read_text().splitlines() if path.exists() else []

    def test_cli_reads_four_keys_with_read_search_only_and_the_store_bucket(self) -> None:
        self.run_function("cli ch backup manifest start --store ch")
        docker = next(line for line in self.calls() if line.startswith("docker "))
        self.assertIn("--user 0:0 --cap-drop ALL --cap-add DAC_READ_SEARCH", docker)
        self.assertIn("--read-only", docker)
        self.assertEqual(docker.count(":ro "), 4)
        self.assertIn("METRILARK__BACKUP_SOURCE__BUCKET=m-ch", docker)
        self.assertTrue(docker.endswith(f"metrilark-app:{SHA} backup manifest start --store ch"), docker)

    def test_pg_is_full_on_sunday_and_diff_otherwise_with_operator_done(self) -> None:
        self.assertEqual(self.run_function("pg", DAY="7").returncode, 0)
        self.assertEqual(self.run_function("pg", DAY="3").returncode, 0)
        runs = [line for line in self.calls() if line.startswith("pg_backup ")]
        self.assertEqual([line.split()[1] for line in runs], ["full", "diff"])
        self.assertIn(f"operator {self.work}/state/pending bash {self.node}/host/backup.sh cli pg", runs[0])
        self.assertTrue((self.work / "state/last-success-pg").is_file())

    def write_marker(self, repo: str = "2") -> None:
        (self.work / "state/pgbackrest-detached").write_text(f"repo={repo}\nsince=1797000000\nby=op\nreason=test\n")

    def test_pg_tells_the_wrapper_which_repository_is_detached(self) -> None:
        self.assertEqual(self.run_function("pg", DAY="7").returncode, 0)
        self.write_marker()
        result = self.run_function("pg", DAY="7")
        self.assertEqual(result.returncode, 0, result.stderr)
        runs = [line for line in self.calls() if line.startswith("pg_backup ")]
        self.assertEqual([line.split()[-2:] for line in runs],
                         [[f"skipped_log={self.work}/state/single-repository-copies.log", "detached="],
                          [f"skipped_log={self.work}/state/single-repository-copies.log", "detached=2"]])

    def test_metrics_hand_the_detached_repository_to_the_gap_script(self) -> None:
        (self.node / "backup/pg_archive_gap.py").write_text(
            'import os, sys\nopen(os.environ["CALLS"], "a").write("gap " + " ".join(sys.argv[1:]) + "\\n")\n')
        self.run_function("metrics")
        self.write_marker()
        self.run_function("metrics")
        gaps = [line for line in self.calls() if line.startswith("gap ")]
        self.assertNotIn("--detached-repo", gaps[0])
        self.assertTrue(gaps[1].endswith("--detached-repo 2 --detached-since 1797000000"), gaps[1])

    def test_repo_commands_reach_the_shared_script_with_the_host_paths(self) -> None:
        result = self.run_function("repo_tool detached; echo \"conf=$HOST_PGBACKREST_CONF render=$RENDERED_PGBACKREST_CONF\"")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.strip(), "conf=/etc/metrilark/pgbackrest/pgbackrest.conf "
                                                f"render={self.node}/pgbackrest/pgbackrest.conf")
        self.write_marker("1")
        self.assertEqual(self.run_function("detached_repo").stdout.strip(), "1")

    def test_a_worker_image_without_a_release_stops_the_copy(self) -> None:
        self.write_compose("metrilark-app:unreleased")
        result = self.run_function("pg")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("names no release", result.stderr)
        self.assertFalse(any(line.startswith("pg_backup ") for line in self.calls()))

    def test_metrics_count_waiting_copies_even_when_the_gap_is_unreadable(self) -> None:
        pending = self.work / "state/pending"
        pending.mkdir()
        old = pending / "pg-20261215-0430.json"
        old.write_text("{}")
        os.utime(old, (time.time() - 30 * 3600,) * 2)
        (pending / "pg-20261216-0430.json").write_text("{}")
        (self.work / "state/last-success-ch").write_text("1797000000\n")
        (self.work / "sidecar/clickhouse_backup.prom").write_text("clickhouse_backup_shadow_bytes 0\n")
        result = self.run_function("metrics")
        self.assertNotEqual(result.returncode, 0, "the archive gap could not be read")
        text = (self.work / "textfile/backup_copies.prom").read_text()
        self.assertIn('metrilark_backup_done_pending{store="pg"} 2', text)
        age = int(next(line.split()[1] for line in text.splitlines()
                       if line.startswith('metrilark_backup_done_pending_oldest_age_seconds{store="pg"}')))
        self.assertGreaterEqual(age, 30 * 3600 - 60)
        self.assertIn('metrilark_backup_done_pending_oldest_age_seconds{store="ch"} 0', text)
        self.assertIn('metrilark_backup_last_success_timestamp_seconds{store="ch"} 1797000000', text)
        self.assertEqual(oct((self.work / "textfile/backup_copies.prom").stat().st_mode & 0o777), "0o644")
        self.assertTrue((self.work / "textfile/clickhouse_backup.prom").is_file())

    def test_sidecar_textfile_is_published_readable_with_the_source_mtime(self) -> None:
        source, target = self.work / "sidecar/clickhouse_backup.prom", self.work / "textfile/clickhouse_backup.prom"
        self.assertEqual(self.run_function("publish_sidecar_textfile").returncode, 0, "no source is not an error")
        self.assertFalse(target.exists())
        source.write_text("clickhouse_backup_shadow_bytes 0\n")
        source.chmod(0o600)
        old = time.time() - 3 * 3600
        os.utime(source, (old, old))
        self.assertEqual(self.run_function("publish_sidecar_textfile").returncode, 0)
        self.assertEqual(target.read_text(), source.read_text())
        self.assertEqual(target.stat().st_mode & 0o777, 0o644)
        self.assertAlmostEqual(target.stat().st_mtime, old, delta=2, msg="a frozen source must look stale")
        self.assertEqual(sorted(p.name for p in (self.work / "textfile").iterdir()), ["clickhouse_backup.prom"])

    def stub_control_pg(self, queue: str, config: str, queue_status: int = 0) -> None:
        """A docker that answers the two `docker exec` reads of the archive queue."""
        (self.work / "bin/docker").write_text(
            '#!/bin/sh\necho "docker $*" >> "$CALLS"\n'
            f'case "$*" in\n  *"sh -c"*) echo "{queue}"; exit {queue_status} ;;\n'
            f'  *sed*) printf "%s" "{config}"; exit 0 ;;\nesac\nexit 1\n')

    def test_metrics_publish_the_archive_queue_and_its_cap_from_the_pgbackrest_config(self) -> None:
        self.stub_control_pg("2147483648", "8GiB\n")
        self.run_function("metrics")
        path = self.work / "textfile/pgbackrest_archive_queue.prom"
        text = path.read_text()
        self.assertIn("pgbackrest_archive_push_queue_bytes 2147483648\n", text)
        self.assertIn(f"pgbackrest_archive_push_queue_max_bytes {8 * 1024**3}\n", text)
        self.assertEqual(oct(path.stat().st_mode & 0o777), "0o644")
        self.assertFalse(list((self.work / "textfile").glob(".pgbackrest_archive_queue*")))
        calls = " ".join(self.calls())
        self.assertIn("docker exec -u 999 metrilark-control-pg-1 sh -c", calls)
        self.assertIn("/var/spool/pgbackrest/archive/metrilark/out", calls)
        self.assertIn("/etc/pgbackrest/pgbackrest.conf", calls)

    def test_a_lower_cap_in_the_config_is_followed(self) -> None:
        self.stub_control_pg("4096", "512MiB\n")
        self.run_function("metrics")
        text = (self.work / "textfile/pgbackrest_archive_queue.prom").read_text()
        self.assertIn(f"pgbackrest_archive_push_queue_max_bytes {512 * 1024**2}\n", text)

    def test_an_unreadable_queue_or_cap_writes_nothing_and_fails_the_run(self) -> None:
        for queue, config, queue_status in (("1", "", 0), ("not a number", "8GiB", 0), ("1", "8 parsecs", 0),
                                            ("1", "8GiB", 1)):
            with self.subTest(queue=queue, config=config, queue_status=queue_status):
                self.stub_control_pg(queue, config, queue_status)
                result = self.run_function("metrics")
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("archive queue metrics failed", result.stderr)
                self.assertFalse((self.work / "textfile/pgbackrest_archive_queue.prom").exists())
                self.assertTrue((self.work / "textfile/backup_copies.prom").is_file(), "the other copies still publish")


PGBACKREST_CONF = """# rendered
[global]
repo1-type=s3
repo1-s3-bucket=m-pg
repo1-path=/pg

# repo2: the second provider
repo2-type=s3
repo2-s3-bucket=m-repo2
repo2-path=/pg

archive-async=y
archive-push-queue-max=8GiB

[metrilark]
pg1-path=/var/lib/postgresql/data
"""
# pgbackrest: repo-ls prints LISTING and PROBE_ERROR and fails with PROBE_FAIL, check
# fails with CHECK_FAIL, stanza-upgrade with UPGRADE_FAIL; psql: the archiver state.
TOOL_STUBS = {
    "pgbackrest": '#!/bin/sh\necho "pgbackrest $*" >> "$CALLS"\n'
                  'case "$*" in *repo-ls*) printf "%s" "$LISTING"; printf "%s" "$PROBE_ERROR" >&2; [ -z "$PROBE_FAIL" ] ;;'
                  ' *" check") [ -z "$CHECK_FAIL" ] ;;'
                  ' *stanza-upgrade) [ -z "$UPGRADE_FAIL" ] ;; esac\n',
    "psql": '#!/bin/sh\necho "${ARCHIVER:-0 000000010000000000000009}"\n',
    "timeout": '#!/bin/sh\necho "timeout $1" >> "$CALLS"\nshift\nexec "$@"\n',
    # util-linux `flock -w SECONDS FD` and `flock -n FD` (macOS has none): locks
    # the descriptor the script holds, so the lock outlives this process like
    # the real one.
    "flock": f"""#!{sys.executable} -I
import fcntl, sys, time
if sys.argv[1] == "-n":
    seconds, descriptor = 0.0, int(sys.argv[2])
elif sys.argv[1] == "-w":
    seconds, descriptor = float(sys.argv[2]), int(sys.argv[3])
else:
    sys.exit(f"flock stub: unexpected {{sys.argv[1:]}}")
deadline = time.monotonic() + seconds
while True:
    try:
        fcntl.flock(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB)
        sys.exit(0)
    except BlockingIOError:
        if time.monotonic() >= deadline:
            sys.exit(1)
        time.sleep(0.05)
""",
}


class RepoToolTests(unittest.TestCase):
    """scripts/backup/pgbackrest_repo.sh against a config directory and stub pgbackrest/psql (5-03)."""

    def setUp(self) -> None:
        self.work = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.work)
        # As on main: the effective config in a directory control-pg mounts,
        # the release's render elsewhere.
        (self.work / "etc").mkdir()
        self.conf = self.work / "etc/pgbackrest.conf"
        self.conf.write_text(PGBACKREST_CONF)
        self.rendered = self.work / "release.conf"
        self.rendered.write_text(PGBACKREST_CONF)
        self.state = self.work / "state"
        self.full = self.state / "pgbackrest.conf.full"
        (self.work / "bin").mkdir()
        for name, body in TOOL_STUBS.items():
            (self.work / "bin" / name).write_text(body)
            (self.work / "bin" / name).chmod(0o755)

    def tool(self, *args: str, **env: str) -> subprocess.CompletedProcess[str]:
        settings = {"PATH": f"{self.work / 'bin'}:{PATH}", "CALLS": str(self.work / "calls"), "CONF": str(self.conf),
                    "LIVE_CONF": str(self.conf), "STATE_DIR": str(self.state), "BY": "operator",
                    "DRAIN_SECONDS": "1", "LOCK_SECONDS": "1", "LC_ALL": "C.UTF-8", **env}
        return subprocess.run(["bash", str(ROOT / "scripts/backup/pgbackrest_repo.sh"), *args], capture_output=True,
                              text=True, timeout=60, check=False, env=settings)

    def calls(self) -> list[str]:
        path = self.work / "calls"
        return path.read_text().splitlines() if path.exists() else []

    def marker(self) -> dict[str, str]:
        path = self.state / "pgbackrest-detached"
        return dict(line.split("=", 1) for line in path.read_text().splitlines()) if path.exists() else {}

    def detach(self, repo: str = "2", **env: str) -> subprocess.CompletedProcess[str]:
        return self.tool("detach", repo, "repo2 hangs since 03:10", **env)

    def test_detach_renames_a_config_without_that_repository_and_marks_it(self) -> None:
        result = self.detach()
        self.assertEqual(result.returncode, 0, result.stderr)
        text = self.conf.read_text()
        self.assertNotIn("repo2-", text)
        self.assertIn("repo1-s3-bucket=m-pg\n", text)
        self.assertIn("[metrilark]\npg1-path=/var/lib/postgresql/data\n", text)
        self.assertEqual(sorted(path.name for path in self.conf.parent.iterdir()), ["pgbackrest.conf"],
                         "the temp file was renamed over the config, nothing left beside it")
        self.assertEqual(oct(self.conf.stat().st_mode & 0o777), "0o644")
        self.assertEqual(self.full.read_text(), PGBACKREST_CONF)
        marker = self.marker()
        self.assertEqual((marker["repo"], marker["by"], marker["reason"]), ("2", "operator", "repo2 hangs since 03:10"))
        self.assertRegex(marker["since"], r"^\d{10}$")
        self.assertEqual(oct((self.state / "pgbackrest-detached").stat().st_mode & 0o777), "0o600")
        self.assertIn("pgbackrest --stanza=metrilark --repo=1 repo-ls archive/metrilark", self.calls())
        self.assertIn("archive queue drained to repo1", result.stdout)
        self.assertEqual(self.tool("detached").stdout.strip(), f"2 {marker['since']}")

    def test_detach_is_idempotent(self) -> None:
        self.assertEqual(self.detach().returncode, 0)
        text, marker = self.conf.read_text(), self.marker()
        again = self.detach()
        self.assertEqual(again.returncode, 0, again.stderr)
        self.assertIn("already detached", again.stdout)
        self.assertEqual((self.conf.read_text(), self.marker()), (text, marker))

    def test_an_empty_or_truncated_config_is_rebuilt_from_the_saved_one(self) -> None:
        self.assertEqual(self.detach().returncode, 0)
        stripped = self.conf.read_text()
        for broken in ("", stripped[: len(stripped) // 2]):
            for command in (("detach", "2", "again"), ("reapply", str(self.rendered))):
                with self.subTest(broken=broken, command=command[0]):
                    self.conf.write_text(broken)
                    result = self.tool(*command)
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assertEqual(self.conf.read_text(), stripped)
                    self.assertNotIn("nothing changed", result.stdout)
        self.conf.write_text("")
        attached = self.tool("attach", "2")
        self.assertEqual(attached.returncode, 0, attached.stderr)
        self.assertEqual(self.conf.read_text(), PGBACKREST_CONF)

    def test_the_saved_config_never_loses_the_detached_repository(self) -> None:
        self.assertEqual(self.detach().returncode, 0)
        self.full.unlink()
        result = self.detach()
        self.assertNotEqual(result.returncode, 0, "the stripped config must not become the saved full one")
        self.assertIn("not a complete config", result.stderr)
        self.assertFalse(self.full.exists())
        half = self.work / "half.conf"
        half.write_text(PGBACKREST_CONF.replace("repo2-", "x-"))
        refused = self.tool("reapply", str(half))
        self.assertNotEqual(refused.returncode, 0)
        self.assertFalse(self.full.exists())

    def test_a_held_lock_stops_a_second_writer(self) -> None:
        import fcntl
        self.state.mkdir()
        with open(self.state / "pgbackrest-repo.lock", "a") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            for args in (("detach", "2", "race"), ("attach", "2"), ("reapply", str(self.rendered))):
                with self.subTest(command=args[0]):
                    result = self.tool(*args)
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn("holds", result.stderr)
            self.assertEqual((self.conf.read_text(), self.marker()), (PGBACKREST_CONF, {}))
        self.assertEqual(self.detach().returncode, 0, "free again once the holder is gone")

    def test_idle_refuses_while_the_lock_is_held(self) -> None:
        self.assertEqual(self.tool("idle").returncode, 0, "no lock file yet: nothing runs")
        import fcntl
        self.state.mkdir()
        with open(self.state / "pgbackrest-repo.lock", "a") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            busy = self.tool("idle")
            self.assertNotEqual(busy.returncode, 0)
            self.assertIn("release after it is done", busy.stderr)
        free = self.tool("idle")
        self.assertEqual(free.returncode, 0, free.stderr)
        self.assertEqual((self.conf.read_text(), self.marker()), (PGBACKREST_CONF, {}))

    def test_a_release_asks_idle_before_it_swaps_the_release_directory(self) -> None:
        release = (ROOT / "scripts/release.sh").read_text()
        activate = release[release.index("activate() {"):]
        activate = activate[:activate.index("\n}\n")]
        idle = activate.index("host/backup.sh repo-idle")
        self.assertLess(idle, activate.index("mv $dir $dir.old"))
        self.assertLess(idle, activate.index("bash $dir/host/apply.sh"))
        self.assertIn("repo-idle) repo_tool idle ;;", (ROOT / "infra/hosts/backup.sh").read_text())

    def test_a_missing_flock_or_iconv_is_named_and_changes_nothing(self) -> None:
        # Every system tool but the one left out, so its absence is the only change.
        system = self.work / "system"
        system.mkdir()
        for name in ("flock", "iconv"):
            with self.subTest(missing=name):
                for entry in system.iterdir():
                    entry.unlink()
                for tool_name, tool in host_tools().items():
                    if tool_name != name:
                        (system / tool_name).symlink_to(tool)
                stubs = self.work / f"stubs-{name}"
                shutil.copytree(self.work / "bin", stubs)
                (stubs / name).unlink(missing_ok=True)
                # Not the interpreter's directory: a distribution's python3 lives
                # in /usr/bin beside the tool left out (the stubs name it by path).
                result = self.tool("detach", "2", "repo2 молчит", PATH=f"{stubs}:{system}")
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(f"{name} is not installed", result.stderr)
                self.assertNotIn("holds", result.stderr)
                self.assertEqual((self.conf.read_text(), self.marker()), (PGBACKREST_CONF, {}))

    def test_never_detach_when_the_other_repository_does_not_answer(self) -> None:
        refused = self.detach("1", PROBE_FAIL="1")
        self.assertNotEqual(refused.returncode, 0)
        self.assertIn("repo2 did not answer", refused.stderr)
        self.assertEqual((self.conf.read_text(), self.marker(), self.full.exists()), (PGBACKREST_CONF, {}, False))
        self.assertEqual(self.detach().returncode, 0)
        both = self.detach("1")
        self.assertNotEqual(both.returncode, 0)
        self.assertIn("never take out both", both.stderr)
        self.assertEqual(self.marker()["repo"], "2")

    def test_refusals_change_nothing(self) -> None:
        for args in (("detach", "3", "why"), ("detach", "2"), ("detach", "2", " \n "), ("attach", "x"),
                     ("attach", "2", "--force"), ("nonsense",)):
            with self.subTest(args=args):
                self.assertNotEqual(self.tool(*args).returncode, 0)
                self.assertEqual((self.conf.read_text(), self.marker()), (PGBACKREST_CONF, {}))
        self.conf.write_text(PGBACKREST_CONF.replace("repo1-", "x-"))
        self.assertIn("not a complete config", self.detach().stderr)

    def test_a_cyrillic_reason_is_kept_and_cannot_forge_a_field(self) -> None:
        result = self.tool("detach", "2", "repo2 молчит с 03:10,\nrepo=1 тикет #42")
        self.assertEqual(result.returncode, 0, result.stderr)
        marker = self.marker()
        self.assertEqual(marker["reason"], "repo2 молчит с 03:10,repo=1 тикет #42")
        self.assertEqual(marker["repo"], "2")
        self.assertEqual(self.tool("detach", "2", "всё").returncode, 0, "an all-Cyrillic reason is a reason")

    def test_a_config_the_database_does_not_read_is_reported_not_hidden(self) -> None:
        old = self.work / "old.conf"
        old.write_text(PGBACKREST_CONF)
        result = self.detach(LIVE_CONF=str(old))
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("restarts the primary and is the owner's decision", result.stderr)
        self.assertNotIn("force-recreate", result.stderr)

    def test_attach_restores_the_full_config_after_its_check(self) -> None:
        self.assertEqual(self.detach().returncode, 0)
        result = self.tool("attach", "2")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.conf.read_text(), PGBACKREST_CONF)
        self.assertIn("pgbackrest --stanza=metrilark check", self.calls(), "check of both repositories")
        self.assertIn("full backup to repo2", result.stdout)
        self.assertIn("pgbackrest --stanza=metrilark verify", result.stdout,
                      "verify of every repository: --repo is proven in 2.60 only for backup, info and repo-ls")
        self.assertNotIn("--repo=2 check", "\n".join(self.calls()), "2.60 check has no --repo ([031])")
        self.assertEqual((self.marker(), self.tool("detached").stdout), ({}, ""))
        self.assertFalse(self.full.exists())
        again = self.tool("attach", "2")
        self.assertEqual(again.returncode, 0, again.stderr)
        self.assertIn("is attached; nothing changed", again.stdout)

    def test_a_failed_check_keeps_the_repository_detached(self) -> None:
        self.assertEqual(self.detach().returncode, 0)
        stripped = self.conf.read_text()
        result = self.tool("attach", "2", CHECK_FAIL="1")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("stays detached", result.stderr)
        self.assertIn("attach 2 --stanza-upgrade", result.stderr)
        self.assertEqual(self.conf.read_text(), stripped)
        self.assertEqual(self.marker()["repo"], "2")
        self.assertNotEqual(self.tool("attach", "1").returncode, 0, "repo1 is not the detached one")

    def test_stanza_upgrade_runs_with_the_repository_back_and_undoes_on_failure(self) -> None:
        self.assertEqual(self.detach().returncode, 0)
        stripped = self.conf.read_text()
        failed = self.tool("attach", "2", "--stanza-upgrade", UPGRADE_FAIL="1")
        self.assertNotEqual(failed.returncode, 0)
        self.assertIn("stanza-upgrade failed: repo2 stays detached", failed.stderr)
        self.assertEqual((self.conf.read_text(), self.marker()["repo"]), (stripped, "2"))
        result = self.tool("attach", "2", "--stanza-upgrade")
        self.assertEqual(result.returncode, 0, result.stderr)
        runs = [line for line in self.calls() if line.startswith("pgbackrest") and "repo-ls" not in line]
        self.assertEqual(runs[-2:], ["pgbackrest --stanza=metrilark stanza-upgrade", "pgbackrest --stanza=metrilark check"])
        self.assertEqual((self.conf.read_text(), self.marker()), (PGBACKREST_CONF, {}))

    def test_a_release_installs_its_render_and_keeps_a_detached_repository_out(self) -> None:
        release = PGBACKREST_CONF.replace("8GiB", "4GiB")
        self.rendered.write_text(release)
        self.assertEqual(self.tool("reapply", str(self.rendered)).returncode, 0)
        self.assertEqual(self.conf.read_text(), release, "nothing detached: the render as it is")
        self.assertEqual(self.detach().returncode, 0)
        self.rendered.write_text(PGBACKREST_CONF)
        result = self.tool("reapply", str(self.rendered))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("stays detached", result.stdout)
        self.assertNotIn("repo2-", self.conf.read_text())
        self.assertIn("archive-push-queue-max=8GiB", self.conf.read_text())
        self.assertEqual(self.full.read_text(), PGBACKREST_CONF, "attach restores this release's file")
        self.assertEqual(self.tool("attach", "2").returncode, 0)
        self.assertEqual(self.conf.read_text(), PGBACKREST_CONF)

    def test_an_undrained_queue_fails_after_the_detach(self) -> None:
        result = self.detach(ARCHIVER="4 000000010000000000000009")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("did NOT drain within 1 s", result.stderr)
        self.assertEqual(self.marker()["repo"], "2", "the detach itself is done")
        self.assertNotIn("repo2-", self.conf.read_text())

    def test_before_the_first_stanza_the_queue_is_not_waited_for(self) -> None:
        # A segment queued before stanza-create can never drain: waiting would fail a first install.
        result = self.detach(ARCHIVER="2 -", LISTING="")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("holds no stanza yet", result.stdout)
        self.assertNotIn("archive queue", result.stdout)
        self.assertEqual(self.marker()["repo"], "2")

    def test_a_queue_is_still_waited_for_once_a_stanza_or_an_archive_exists(self) -> None:
        cases = {"a stanza, nothing archived yet": ("2 -", "18-1\narchive.info\narchive.info.copy\n"),
                 "no archive.info, segments archived before": ("2 000000010000000000000009", "")}
        for case, (archiver, listing) in cases.items():
            with self.subTest(case=case):
                (self.state / "pgbackrest-detached").unlink(missing_ok=True)
                self.conf.write_text(PGBACKREST_CONF)
                result = self.detach(ARCHIVER=archiver, LISTING=listing)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("did NOT drain", result.stderr)

    def secrets(self, text: str) -> None:
        (self.work / "etc/conf.d").mkdir(exist_ok=True)
        (self.work / "etc/conf.d/secrets.conf").write_text(text)

    def test_a_failed_probe_shows_pgbackrest_error_without_the_keys(self) -> None:
        values = ["KEYID-canary-1", "SECRET/canary+2=", "CIPHER-canary-3"]
        self.secrets(f"[global]\nrepo1-s3-key={values[0]}\nrepo1-s3-key-secret={values[1]}\n"
                     f"repo1-cipher-pass={values[2]}\n")
        error = ("ERROR: [039]: HTTP request failed with 403 (Forbidden):\n"
                 f"<AWSAccessKeyId>{values[0]}</AWSAccessKeyId>\nsecret {values[1]} here\n{values[2]}\n"
                 "::add-mask::x\nlast line without newline")
        result = self.detach(PROBE_FAIL="1", PROBE_ERROR=error)
        self.assertNotEqual(result.returncode, 0)
        output = result.stdout + result.stderr
        for value in values:
            self.assertNotIn(value, output)
        self.assertIn("pgbackrest_repo: | ERROR: [039]: HTTP request failed with 403 (Forbidden):\n", result.stderr)
        self.assertIn("pgbackrest_repo: | last line without newline\n", result.stderr)
        self.assertEqual(output.count("line withheld"), 3)
        self.assertNotRegex(output, r"(?m)^\s*::")
        self.assertIn("repo1 did not answer", result.stderr)
        self.assertEqual((self.conf.read_text(), self.marker()), (PGBACKREST_CONF, {}))

    def test_a_long_probe_error_is_cut(self) -> None:
        self.secrets("repo1-s3-key=KEYID-canary-1\n")
        result = self.detach(PROBE_FAIL="1", PROBE_ERROR="".join(f"line-{number:03d}\n" for number in range(1, 101)))
        self.assertEqual(result.stderr.count("pgbackrest_repo: | "), 40)
        self.assertIn("line-001", result.stderr)

    def test_an_error_that_cannot_be_checked_for_keys_is_withheld(self) -> None:
        for case in ("no key configured", "a secrets file that cannot be read"):
            with self.subTest(case=case):
                if case != "no key configured":
                    self.secrets("repo1-s3-key=KEYID-canary-1\n")
                    (self.work / "etc/conf.d/secrets.conf").chmod(0)
                    if os.geteuid() == 0:
                        continue
                result = self.detach(PROBE_FAIL="1", PROBE_ERROR="ERROR: provider-text-canary\n")
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("message is withheld", result.stderr)
                self.assertNotIn("provider-text-canary", result.stdout + result.stderr)


SSH_STUB = """#!/bin/sh
# ssh -n -o BatchMode=yes <host> <command>: the command runs on $REMOTE.
shift 4
echo "ssh $*" >> "$CALLS"
cd "$REMOTE" && sh -c "$(echo "$1" | sed "s|/var/lib/metrilark/backups/pending|$REMOTE|g")"
"""
CLI_STUB = """#!/bin/sh
echo "metrilark $* bucket=$METRILARK__BACKUP_SOURCE__BUCKET" >> "$CALLS"
[ -z "$FAIL_DONE" ]
"""


class OperatorDoneTests(unittest.TestCase):
    def setUp(self) -> None:
        self.work = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.work)
        root = self.work / "repo"
        (root / "scripts").mkdir(parents=True)
        (root / "infra/envs/staging").mkdir(parents=True)
        shutil.copy2(ROOT / "scripts/backup_done.sh", root / "scripts/backup_done.sh")
        shutil.copy2(ROOT / "infra/envs/staging/values.toml", root / "infra/envs/staging/values.toml")
        self.script = root / "scripts/backup_done.sh"
        self.remote = self.work / "pending"
        self.remote.mkdir()
        (self.work / "bin").mkdir()
        for name, body in (("ssh", SSH_STUB), ("metrilark", CLI_STUB)):
            (self.work / "bin" / name).write_text(body)
            (self.work / "bin" / name).chmod(0o755)
        for store, backup_id, prefix in (("ch", "20261216-0330", "ch/20261216-0330.tar.age"),
                                         ("pg", "20261215-0430", "pg/backup/metrilark/L/")):
            (self.remote / f"{store}-{backup_id}.json").write_text(json.dumps(
                {"store": store, "id": backup_id, "objects_prefix": prefix, "details": {"label": "L"}}))
        self.env = {"PATH": f"{self.work / 'bin'}:{PATH}", "CALLS": str(self.work / "calls"),
                    "REMOTE": str(self.remote), "METRILARK__ENV": "staging", "METRILARK__BACKUP_EVIDENCE__BUCKET": "e",
                    "METRILARK__BACKUP_SOURCE__ENDPOINT": "https://fsn1.example",
                    "METRILARK__RESTORE_DB__PASSWORD_FILE": "/x", "METRILARK__JOURNAL_FAILOVER_DB__PASSWORD_FILE": "/y"}

    def run_done(self, *args: str, **env: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(["bash", str(self.script), "staging", *args], capture_output=True, text=True,
                              timeout=60, check=False, env={**self.env, **env})

    def cli_calls(self) -> list[str]:
        path = self.work / "calls"
        return [line for line in path.read_text().splitlines() if line.startswith("metrilark ")] if path.exists() else []

    def test_oldest_first_with_the_store_bucket_then_the_record_goes(self) -> None:
        result = self.run_done()
        self.assertEqual(result.returncode, 0, result.stderr)
        calls = self.cli_calls()
        self.assertTrue(calls[0].startswith("metrilark backup manifest done --store pg --id 20261215-0430 "
                                            "--objects-prefix pg/backup/metrilark/L/ --details "), calls)
        self.assertTrue(calls[0].endswith("bucket=metrilark-staging-pg"))
        self.assertTrue(calls[1].endswith("bucket=metrilark-staging-ch"))
        self.assertEqual(list(self.remote.iterdir()), [])

    def test_a_failed_done_keeps_its_record_and_stops(self) -> None:
        result = self.run_done(FAIL_DONE="1")
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(len(self.cli_calls()), 1)
        self.assertEqual(len(list(self.remote.iterdir())), 2)

    def test_dry_run_changes_nothing_and_needs_no_logins(self) -> None:
        env = {key: value for key, value in self.env.items() if not key.startswith("METRILARK__")}
        result = subprocess.run(["bash", str(self.script), "staging", "--dry-run"], capture_output=True, text=True,
                                timeout=60, check=False, env=env)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.count("would write"), 2)
        self.assertEqual((self.cli_calls(), len(list(self.remote.iterdir()))), ([], 2))

    def test_a_copy_that_skipped_a_detached_repository_is_named(self) -> None:
        record = self.remote / "pg-20261215-0430.json"
        record.write_text(json.dumps({**json.loads(record.read_text()), "skipped_repos": ["repo2"]}))
        result = self.run_done("--dry-run")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("pg 20261215-0430: NO copy in repo2", result.stderr)
        self.assertEqual(result.stderr.count("NO copy"), 1, "the ClickHouse record skipped nothing")

    def test_missing_logins_or_a_mismatched_record_stop_it(self) -> None:
        self.assertIn("METRILARK__RESTORE_DB__PASSWORD_FILE is not set",
                      self.run_done(METRILARK__RESTORE_DB__PASSWORD_FILE="").stderr)
        (self.remote / "pg-20261214-0430.json").write_text(json.dumps(
            {"store": "ch", "id": "20261214-0430", "objects_prefix": "x", "details": {}}))
        self.assertIn("holds store ch", self.run_done().stderr)


if __name__ == "__main__":
    unittest.main()
