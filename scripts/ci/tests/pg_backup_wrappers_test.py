"""Offline tests of the 4-07 S7 PostgreSQL backup wrappers (no Docker, no database).

The wrappers run against stub pgbackrest, psql, pg_dump and metrilark
commands that record their argv; the gap metric's arithmetic runs on a
captured `pgbackrest info` shape. The live half is
scripts/ci/stand_pg_backup_checks.py and the adr0008 step.
"""
from __future__ import annotations

import contextlib
import io
import json
import os
import runpy
import shutil
import subprocess
import sys
import tempfile
import types
import unittest
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[3]
BACKUP = ROOT / "scripts/backup"
TEMPLATE = ROOT / "config/pgbackrest/pgbackrest.conf.tmpl"
GAP = runpy.run_path(str(BACKUP / "pg_archive_gap.py"))
STAND = runpy.run_path(str(ROOT / "scripts/ci/stand_pg_backup_checks.py"))
LABEL = "20261216-043000F"
INFO = [{"backup": [{"label": LABEL, "lsn": {"start": "0/3000028", "stop": "0/3000100"},
                     "archive": {"start": "000000010000000000000003", "stop": "000000010000000000000003"},
                     "database": {"id": 1, "repo-key": 1}}]}]
# Each stub appends "<name> <argv...>" to $CALLS; pgbackrest answers info and version.
STUB = """#!/usr/bin/env bash
echo "$(basename "$0") $*" >> "$CALLS"
case "$(basename "$0") $*" in
  "pgbackrest version") echo "pgBackRest 2.60.0" ;;
  *"--output=json info"*) cat "$INFO" ;;
  "psql "*) echo 202612160003 ;;
  "pg_dump "*) echo dump-bytes ;;
  "metrilark backup manifest done "*) cp "${@: -1}" "$DETAILS_COPY" ;;
esac
"""


class Stubs:
    def __init__(self, directory: Path) -> None:
        self.directory, self.calls = directory, directory / "calls"
        bin_dir = directory / "bin"
        bin_dir.mkdir()
        for name in ("pgbackrest", "psql", "pg_dump", "metrilark"):
            (bin_dir / name).write_text(STUB)
            (bin_dir / name).chmod(0o755)
        (directory / "info.json").write_text(json.dumps(INFO))
        # The running interpreter, not /usr/bin/python3 (an installer prompt on macOS).
        self.env = {"PATH": f"{bin_dir}:{Path(sys.executable).parent}:/usr/bin:/bin", "CALLS": str(self.calls), "INFO": str(directory / "info.json"),
                    "DETAILS_COPY": str(directory / "details.json"), "METRILARK_GIT_SHA": "0123abcd",
                    "HOME": str(directory)}

    def run(self, script: str, *args: str, **env: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(["bash", str(BACKUP / script), *args], env={**self.env, **env}, text=True,
                              capture_output=True, cwd=self.directory, check=False, timeout=60)

    def lines(self) -> list[str]:
        return self.calls.read_text().splitlines() if self.calls.exists() else []


class WrapperCase(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.tmp)
        self.stubs = Stubs(self.tmp)


class PgBackupTest(WrapperCase):
    def test_pg_backup_full_diff_and_archive_to_both_repos(self) -> None:
        full = self.stubs.run("pg_backup.sh", "full", "20261216-full")
        self.assertEqual(full.returncode, 0, full.stderr)
        calls = self.stubs.lines()
        steps = [line for line in calls if " backup" in line or "manifest" in line]
        self.assertTrue(steps[0].startswith("metrilark backup manifest start --store pg --id 20261216-full"))
        self.assertEqual(steps[1], "pgbackrest --stanza=metrilark --repo=1 --type=full backup")
        self.assertEqual(steps[2], "pgbackrest --stanza=metrilark --repo=2 --type=full backup")
        self.assertTrue(steps[3].startswith(f"metrilark backup manifest done --store pg --id 20261216-full "
                                            f"--objects-prefix pg/backup/metrilark/{LABEL}/ --details "))
        details = json.loads((self.tmp / "details.json").read_text())
        self.assertEqual(details, {"label": LABEL, "start_lsn": "0/3000028", "stop_lsn": "0/3000100",
                                   "timeline": 1, "migration_version": 202612160003})

        self.stubs.calls.unlink()
        diff = self.stubs.run("pg_backup.sh", "diff", "20261217-diff")
        self.assertEqual(diff.returncode, 0, diff.stderr)
        backups = [line for line in self.stubs.lines() if line.endswith(" backup")]
        self.assertEqual(backups, ["pgbackrest --stanza=metrilark --repo=1 --type=diff backup"],
                         "a diff goes to repo1 only; repo2 keeps WAL and the weekly full")

    def test_operator_done_leaves_a_record_instead_of_done(self) -> None:
        pending = self.tmp / "pending"
        pending.mkdir()
        result = self.stubs.run("pg_backup.sh", "full", "20261216-0430", MANIFEST_DONE="operator",
                                PENDING_DIR=str(pending))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertFalse(any("manifest done" in line for line in self.stubs.lines()))
        self.assertTrue(any("manifest start" in line for line in self.stubs.lines()))
        record = json.loads((pending / "pg-20261216-0430.json").read_text())
        self.assertEqual((record["store"], record["id"], record["objects_prefix"]),
                         ("pg", "20261216-0430", f"pg/backup/metrilark/{LABEL}/"))
        self.assertEqual(record["details"]["label"], LABEL)

    def test_operator_done_without_a_pending_directory_copies_nothing(self) -> None:
        result = self.stubs.run("pg_backup.sh", "full", "x", MANIFEST_DONE="operator")
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(self.stubs.lines(), [])

    def test_refusals_before_any_copy(self) -> None:
        for args, env in ((("incr", "x"), {}), (("full", "Bad_Id"), {}), (("full", "x"), {"METRILARK_GIT_SHA": ""}),
                          (("full", "x"), {"STANZA": "metrilark-journal"})):
            result = self.stubs.run("pg_backup.sh", *args, **env)
            self.assertNotEqual(result.returncode, 0, args)
            self.assertEqual(self.stubs.lines(), [], f"{args}: nothing may run before the refusal")

    def backups(self) -> list[str]:
        return [line for line in self.stubs.lines() if line.endswith(" backup")]

    def test_a_detached_repo2_gets_no_full_and_the_record_says_so(self) -> None:
        pending = self.tmp / "pending"
        pending.mkdir()
        result = self.stubs.run("pg_backup.sh", "full", "20261220-0430", MANIFEST_DONE="operator",
                                PENDING_DIR=str(pending), DETACHED_REPO="2")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.backups(), ["pgbackrest --stanza=metrilark --repo=1 --type=full backup"])
        self.assertIn("repo2 is DETACHED", result.stderr)
        record = json.loads((pending / "pg-20261220-0430.json").read_text())
        self.assertEqual(record["skipped_repos"], ["repo2"])
        self.assertEqual(record["details"]["label"], LABEL)

        self.stubs.calls.unlink()
        diff = self.stubs.run("pg_backup.sh", "diff", "20261221-0430", MANIFEST_DONE="operator",
                              PENDING_DIR=str(pending), DETACHED_REPO="2")
        self.assertEqual(diff.returncode, 0, diff.stderr)
        self.assertNotIn("skipped_repos", json.loads((pending / "pg-20261221-0430.json").read_text()),
                         "a diff never goes to repo2: nothing was skipped")

    def test_a_detached_repo2_still_writes_done_for_repo1_and_says_so(self) -> None:
        log = self.tmp / "single-repository-copies.log"
        result = self.stubs.run("pg_backup.sh", "full", "20261220-full", DETACHED_REPO="2", SKIPPED_LOG=str(log))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(any("manifest done" in line for line in self.stubs.lines()))
        self.assertIn("stands for repo1's copy only", result.stderr)
        self.assertRegex(log.read_text(), rf"^id=20261220-full label={LABEL} skipped=repo2 at=\d+\n$",
                         "the host keeps which copies missed a repository: .done.json cannot say it")
        self.stubs.run("pg_backup.sh", "full", "20261221-full", SKIPPED_LOG=str(log))
        self.assertEqual(len(log.read_text().splitlines()), 1, "a copy in both repositories is not logged")

    def test_a_detached_repo1_copies_to_repo2_and_records_nothing(self) -> None:
        pending = self.tmp / "pending"
        pending.mkdir()
        result = self.stubs.run("pg_backup.sh", "diff", "20261220-0430", MANIFEST_DONE="operator",
                                PENDING_DIR=str(pending), DETACHED_REPO="1")
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(self.backups(), ["pgbackrest --stanza=metrilark --repo=2 --type=diff backup"])
        self.assertIn("repo1 is detached", result.stderr)
        self.assertEqual(list(pending.iterdir()), [])

    def test_an_odd_detached_repo_is_refused_before_any_copy(self) -> None:
        result = self.stubs.run("pg_backup.sh", "full", "x", DETACHED_REPO="3")
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(self.stubs.lines(), [])

    def test_failed_backup_leaves_no_done(self) -> None:
        failing = self.tmp / "bin/pgbackrest"
        failing.write_text(STUB.replace('case "$(basename', '[[ "$*" == *" backup" ]] && exit 1\ncase "$(basename'))
        result = self.stubs.run("pg_backup.sh", "full", "20261216-full")
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse(any("manifest done" in line for line in self.stubs.lines()))


class PgDumpTest(WrapperCase):
    def test_pg_dump_wrapper_passes_no_unlogged_table_data(self) -> None:
        out = self.tmp / "control.dump"
        result = self.stubs.run("pg_dump.sh", str(out))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.stubs.lines(), ["pg_dump --format=custom --no-unlogged-table-data --dbname=metrilark"])
        self.assertEqual(out.read_text(), "dump-bytes\n")
        self.assertEqual(out.stat().st_mode & 0o777, 0o600)

    def test_no_option_can_be_added(self) -> None:
        for args in (("--include-unlogged", "x"), ("-f",), ()):
            self.assertNotEqual(self.stubs.run("pg_dump.sh", *args).returncode, 0, args)
        self.assertEqual(self.stubs.lines(), [])


class JournalTest(WrapperCase):
    def test_journal_not_in_backup_targets(self) -> None:
        self.assertNotEqual(self.stubs.run("pg_dump.sh", "x", PGDATABASE="metrilark_journal").returncode, 0)
        self.assertNotEqual(self.stubs.run("pg_dump.sh", "x", PGHOST="journal-pg").returncode, 0)
        self.assertNotEqual(self.stubs.run("pg_backup.sh", "full", "x", STANZA="journal").returncode, 0)
        self.assertEqual(self.stubs.lines(), [])
        for path in (BACKUP / "pg_backup.sh", BACKUP / "pg_dump.sh", BACKUP / "pg_archive_gap.py", TEMPLATE):
            for line in path.read_text().splitlines():
                if "journal" in line:
                    self.assertTrue("never copied" in line or "journal is never" in line or "*journal*" in line,
                                    f"{path.name}: {line.strip()}")
        compose = (ROOT / "deploy/local-staging.yml").read_text()
        services = compose.split("\nservices:\n", 1)[1]
        archived = [block.split(":", 1)[0].strip() for block in services.split("\n  ")
                    if "pgbackrest" in block and not block.startswith(" ")]
        self.assertTrue(all(not name.startswith("journal") for name in archived), archived)
        for name in ("local-staging.journal-light.yml", "local-staging.journal-full.yml"):
            self.assertNotIn("pgbackrest", (ROOT / "deploy" / name).read_text(), name)


class TemplateTest(WrapperCase):
    VALUES = {"stanza": "metrilark", "pg_path": "/var/lib/postgresql/18/docker", "region": "garage",
              "repo1_endpoint": "pgbackrest-tls", "repo1_bucket": "backups", "repo2_endpoint": "pgbackrest-tls",
              "repo2_bucket": "backups-repo2", "repo1_s3_key": "GK00", "repo1_s3_key_secret": "aa",
              "repo2_s3_key": "GK00", "repo2_s3_key_secret": "aa", "repo1_cipher_pass": "c1",
              "repo2_cipher_pass": "c2", "verify_tls": "n", "backup_standby": "n"}

    def render(self, values: dict[str, str]) -> subprocess.CompletedProcess[str]:
        directory = self.tmp / "values"
        shutil.rmtree(directory, ignore_errors=True)
        directory.mkdir()
        for name, value in values.items():
            (directory / name).write_text(value + "\n")
        return subprocess.run(["bash", str(BACKUP / "pgbackrest_conf.sh"), str(TEMPLATE), str(directory),
                               str(self.tmp / "out.conf")], text=True, capture_output=True, check=False, timeout=60)

    def test_pgbackrest_retention_by_time_14(self) -> None:
        result = self.render(self.VALUES)
        self.assertEqual(result.returncode, 0, result.stderr)
        options = dict(line.split("=", 1) for line in (self.tmp / "out.conf").read_text().splitlines()
                       if "=" in line and not line.startswith("#"))
        for key, value in {"repo1-retention-full-type": "time", "repo1-retention-full": "14",
                           "repo1-retention-history": "14", "repo2-retention-full-type": "time",
                           "repo2-retention-full": "14", "repo1-cipher-type": "aes-256-cbc",
                           "repo2-cipher-type": "aes-256-cbc", "archive-copy": "y", "archive-async": "y",
                           "compress-type": "zst", "archive-push-queue-max": "8GiB", "repo1-path": "/pg",
                           "repo2-s3-bucket": "backups-repo2", "backup-standby": "n"}.items():
            self.assertEqual(options.get(key), value, key)
        self.assertNotIn("@", (self.tmp / "out.conf").read_text())
        self.assertEqual((self.tmp / "out.conf").stat().st_mode & 0o777, 0o600)

    def test_missing_or_odd_value_renders_nothing(self) -> None:
        without = {k: v for k, v in self.VALUES.items() if k != "repo2_cipher_pass"}
        self.assertNotEqual(self.render(without).returncode, 0)
        self.assertNotEqual(self.render({**self.VALUES, "repo1_bucket": "a b"}).returncode, 0)
        self.assertFalse((self.tmp / "out.conf").exists())


class GapScriptTest(WrapperCase):
    def run_gap(self) -> subprocess.CompletedProcess[str]:
        info = [{"repo": [{"key": 1}],
                 "archive": [{"database": {"id": 1, "repo-key": 1}, "id": "18-1", "min": "000000010000000000000001",
                              "max": "000000010000000000000003"}], "backup": []}]
        (self.tmp / "info.json").write_text(json.dumps(info))
        (self.tmp / "bin/pgbackrest").write_text(STUB.replace('  "psql "*)', '  *" repo-ls "*) echo "[]" ;;\n  "psql "*)'))
        return subprocess.run([sys.executable, "-I", str(BACKUP / "pg_archive_gap.py"), "--textfile",
                               str(self.tmp / "pgbackrest.prom")], env=self.stubs.env, text=True,
                              capture_output=True, check=False, timeout=60)

    def test_unreadable_postgres_leaves_the_gap_and_marks_the_lag_unknown(self) -> None:
        # The stub psql answers a migration number, not the archiver rows.
        result = self.run_gap()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("archiver state unreadable", result.stderr)
        text = (self.tmp / "pgbackrest.prom").read_text()
        self.assertIn('pgbackrest_repo_archive_gap{repo="1"} 3\n', text, "the repo-ls stub lists nothing: segments 1..3 are all missing")
        self.assertIn('pgbackrest_repo_archive_lag_unknown{repo="1"} 1\n', text)
        self.assertNotIn("archive_lag_seconds{", text)
        psql = [line for line in self.stubs.lines() if line.startswith("psql ")]
        self.assertEqual(len(psql), 1)
        self.assertIn("pg_ls_archive_statusdir()", psql[0])
        self.assertLess(self.stubs.lines().index(psql[0]), next(i for i, line in enumerate(self.stubs.lines()) if "info" in line),
                        "PostgreSQL is read before pgbackrest info")


class GapPassBoundTest(unittest.TestCase):
    """Each repository is read on its own and every call is bounded (the unit kills a pass after 300 s)."""

    SEG = staticmethod("0000000100000000000000{:02X}".format)
    ARCHIVER_ROWS = "archived|000000010000000000000004|0\n" + "".join(
        f"ready|0000000100000000000000{n:02X}|{60 * (0x0D - n)}\n" for n in range(5, 0x0D))
    NEWEST = {1: 7, 2: 4}

    def run_pass(self, outcomes: dict[str, str], *args: str) -> tuple[int, str | None, list[int], list[str]]:
        """outcomes: psql, info1, info2, ls1, ls2 -> "ok" or "timeout"; returns code, file text, timeouts, commands."""
        timeouts: list[int] = []
        commands: list[str] = []

        def fake(command: list[str], **kwargs: object) -> subprocess.CompletedProcess[str]:
            text = " ".join(command)
            timeouts.append(kwargs["timeout"])
            commands.append(text)
            repo = 2 if "--repo=2" in text else 1
            key = "psql" if "psql" in text else ("ls" if "repo-ls" in text else "info") + str(repo)
            if outcomes.get(key, "ok") == "timeout":
                raise subprocess.TimeoutExpired(command, kwargs["timeout"])
            if key == "psql":
                out = self.ARCHIVER_ROWS
            elif key.startswith("ls"):
                out = json.dumps([f"{self.SEG(n)}-{'a' * 40}.zst" for n in range(1, self.NEWEST[repo] + 1)])
            else:
                out = json.dumps([{"repo": [{"key": repo}], "backup": [],
                                   "archive": [{"database": {"id": 1, "repo-key": repo}, "id": "18-1",
                                                "min": self.SEG(1), "max": self.SEG(self.NEWEST[repo])}]}])
            return subprocess.CompletedProcess(command, 0, out, "")

        with tempfile.TemporaryDirectory() as directory:
            target = Path(directory) / "pgbackrest.prom"
            with mock.patch.object(subprocess, "run", fake), contextlib.redirect_stderr(io.StringIO()):
                code = GAP["main"](["--textfile", str(target), *args])
            return code, target.read_text() if target.exists() else None, timeouts, commands

    def test_healthy_pass_reads_repo1_first_and_asks_for_each_repository(self) -> None:
        code, text, _, commands = self.run_pass({})
        self.assertEqual(code, 0)
        infos = [c for c in commands if " info " in c]
        self.assertEqual([c.split()[-1] for c in infos], ["--repo=1", "--repo=2"])
        self.assertLess(commands.index(infos[0]), commands.index(infos[1]))
        self.assertIn('pgbackrest_repo_archive_lag_segments{repo="1"} 5\n', text)
        self.assertIn('pgbackrest_repo_archive_lag_segments{repo="2"} 8\n', text)
        self.assertIn('pgbackrest_repo_archive_gap_unknown{repo="2"} 0\n', text)

    def test_silent_repo2_leaves_repo1_numbers(self) -> None:
        for broken in ("info2", "ls2"):
            code, text, _, _ = self.run_pass({broken: "timeout"})
            self.assertEqual(code, 0, broken)
            self.assertIn('pgbackrest_repo_archive_lag_segments{repo="1"} 5\n', text, broken)
            self.assertIn('pgbackrest_repo_archive_lag_seconds{repo="1"} 300\n', text, broken)
            self.assertIn('pgbackrest_repo_archive_gap{repo="1"} 0\n', text, broken)
            self.assertIn('pgbackrest_repo_archive_lag_unknown{repo="1"} 0\n', text, broken)
            self.assertIn('pgbackrest_repo_archive_gap_unknown{repo="2"} 1\n', text, broken)
            # The tail lag needs only info; a listing that timed out leaves it known.
            lag_unknown = int(broken == "info2")
            self.assertIn(f'pgbackrest_repo_archive_lag_unknown{{repo="2"}} {lag_unknown}\n', text, broken)
            self.assertEqual('lag_segments{repo="2"}' in text, broken == "ls2", broken)

    def test_silent_repo1_leaves_repo2_numbers(self) -> None:
        code, text, _, _ = self.run_pass({"info1": "timeout"})
        self.assertEqual(code, 0)
        self.assertIn('pgbackrest_repo_archive_lag_segments{repo="2"} 8\n', text)
        self.assertIn('pgbackrest_repo_archive_lag_unknown{repo="2"} 0\n', text)
        self.assertIn('pgbackrest_repo_archive_lag_unknown{repo="1"} 1\n', text)
        self.assertIn('pgbackrest_repo_archive_gap_unknown{repo="1"} 1\n', text)
        self.assertNotIn('lag_segments{repo="1"}', text)

    def test_both_repositories_silent_still_writes_the_unknowns(self) -> None:
        code, text, _, _ = self.run_pass({"info1": "timeout", "info2": "timeout"})
        self.assertEqual(code, 0)
        for name in ("gap_unknown", "lag_unknown"):
            for repo in (1, 2):
                self.assertIn(f'pgbackrest_repo_archive_{name}{{repo="{repo}"}} 1\n', text)
        self.assertNotIn("archive_gap{", text)
        self.assertNotIn("lag_segments{", text)

    def test_a_detached_repository_is_reported_and_never_read(self) -> None:
        code, text, _, commands = self.run_pass({"info2": "timeout"}, "--detached-repo", "2",
                                                "--detached-since", "1797000000")
        self.assertEqual(code, 0)
        self.assertFalse(any("--repo=2" in command for command in commands), commands)
        self.assertIn('pgbackrest_repo_detached{repo="1"} 0\n', text)
        self.assertIn('pgbackrest_repo_detached{repo="2"} 1\n', text)
        self.assertIn('pgbackrest_repo_detached_since_timestamp_seconds{repo="2"} 1797000000\n', text)
        self.assertNotIn('{repo="2"} ', text.replace('pgbackrest_repo_detached{repo="2"} 1', "")
                         .replace('pgbackrest_repo_detached_since_timestamp_seconds{repo="2"} 1797000000', ""),
                         "no gap, lag or unknown series for the detached repository")
        self.assertIn('pgbackrest_repo_archive_lag_segments{repo="1"} 5\n', text)

    def test_nothing_detached_writes_zero_for_both(self) -> None:
        _, text, _, _ = self.run_pass({})
        self.assertIn('pgbackrest_repo_detached{repo="1"} 0\n', text)
        self.assertIn('pgbackrest_repo_detached{repo="2"} 0\n', text)
        self.assertNotIn("detached_since", text)

    def test_nothing_answering_writes_no_file(self) -> None:
        code, text, _, _ = self.run_pass({"psql": "timeout", "info1": "timeout", "info2": "timeout"})
        self.assertEqual(code, 1)
        self.assertIsNone(text)

    def test_worst_case_pass_stays_well_under_the_unit_limit(self) -> None:
        # Every call that can run does, and each runs to its bound.
        _, text, timeouts, _ = self.run_pass({"psql": "timeout", "ls1": "timeout", "ls2": "timeout"})
        self.assertIsNotNone(text)
        self.assertEqual(len(timeouts), 5, "psql, two infos, two listings")
        self.assertLessEqual(sum(timeouts), 190)
        self.assertLess(sum(timeouts), 300 - 60, "a margin under TimeoutStartSec=5min")


class GapTest(unittest.TestCase):
    def test_missing_segments(self) -> None:
        missing = GAP["missing_segments"]
        names = [f"0000000100000000000000{n:02X}" for n in (3, 4, 5, 8, 9)]
        self.assertEqual(missing(names[0], names[-1], names), 2)
        self.assertEqual(missing(names[3], names[-1], names), 0, "a backup after the gap starts a whole archive")
        across = ["0000000100000000000000FF", "000000010000000100000000"]
        self.assertEqual(missing(across[0], across[1], across), 0, "segment FF is followed by the next log file")

    def test_tail_hole_counts_once_the_next_segment_arrives(self) -> None:
        # A queue drop leaves the hole at repo1's tail: the newest archived
        # segment is the one before it, so nothing is missing yet (adr0008
        # switches one more segment before reading the metric).
        missing = GAP["missing_segments"]
        before = [f"0000000100000000000000{n:02X}" for n in range(0x0C, 0x12)]
        self.assertEqual(missing(before[0], before[-1], before), 0)
        after = [*before, "000000010000000000000018"]
        self.assertEqual(missing(after[0], after[-1], after), 6, "segments 12..17 are missing")

    def test_pitr_gap_repo1_metric_after_queue_drop(self) -> None:
        def info(start: str) -> list[dict]:
            return [{"repo": [{"key": 1}, {"key": 2}],
                     "archive": [{"database": {"id": 1, "repo-key": 1}, "id": "18-1",
                                  "min": "000000010000000000000001", "max": "00000001000000000000000A"},
                                 {"database": {"id": 1, "repo-key": 2}, "id": "18-1",
                                  "min": "000000010000000000000001", "max": "000000010000000000000004"}],
                     "backup": [{"database": {"id": 1, "repo-key": 1}, "archive": {"start": start}}]}]
        repo1 = [f"0000000100000000000000{n:02X}" for n in (1, 2, 3, 4, 5, 9, 10)]
        gaps = GAP["repo_gaps"](info("000000010000000000000002"), {1: repo1, 2: None})
        self.assertEqual(gaps, {1: 3, 2: None})
        text = GAP["prometheus"](gaps)
        self.assertIn('pgbackrest_repo_archive_gap{repo="1"} 3\n', text)
        self.assertNotIn('pgbackrest_repo_archive_gap{repo="2"}', text)
        self.assertIn('pgbackrest_repo_archive_gap_unknown{repo="2"} 1\n', text)
        # The runbook's backup --repo=1 --type=full starts after the dropped segments.
        after = GAP["repo_gaps"](info("000000010000000000000009"), {1: repo1, 2: None})
        self.assertEqual(after[1], 0)

    def test_tail_hole_is_a_gap_at_once_when_postgres_counts_the_dropped_segments_archived(self) -> None:
        # The queue dropped 12..17 and PostgreSQL reports 17 archived; repo1 ends at 11.
        gap, tl = GAP["repo_gaps"], "0000000100000000000000{:02X}"
        info = [{"repo": [{"key": 1}],
                 "archive": [{"database": {"id": 1, "repo-key": 1}, "id": "18-1", "min": tl.format(1), "max": tl.format(0x11)}],
                 "backup": []}]
        files = [tl.format(n) for n in range(1, 0x12)]
        self.assertEqual(gap(info, {1: files}), {1: 0}, "without PostgreSQL's reading the tail hole is invisible")
        self.assertEqual(gap(info, {1: files}, tl.format(0x17)), {1: 6})
        self.assertEqual(gap(info, {1: files}, tl.format(0x10)), {1: 0}, "a repository ahead of last_archived_wal has no gap")
        self.assertEqual(gap(info, {1: files}, None), {1: 0})

    def test_archiver_state_is_read_from_the_psql_rows(self) -> None:
        parse = GAP["parse_archiver_state"]
        rows = "archived|000000010000000000000004|0\nready|000000010000000000000005|130\nready|000000010000000000000006|70\n"
        state = parse(rows)
        self.assertEqual(state.last_archived, "000000010000000000000004")
        self.assertEqual(state.ready_ages, {"000000010000000000000005": 130, "000000010000000000000006": 70})
        self.assertEqual(parse("archived||0\n"), GAP["ArchiverState"](None, {}), "nothing archived yet")
        self.assertIsNone(parse("archived|00000002.history|0\n").last_archived, "a history file is not a segment")
        self.assertEqual(parse("archived|000000010000000000000004|0\nready|000000010000000000000005|-3\n").ready_ages,
                         {"000000010000000000000005": 0}, "a clock step never gives a negative age")
        for bad in ("garbage\n", "ready|xyz|1\n", "archived|000000010000000000000004\n"):
            with self.assertRaises(ValueError, msg=bad):
                parse(bad)

    def test_tail_lag_ahead_equal_and_behind(self) -> None:
        lag, state = GAP["tail_lag"], GAP["ArchiverState"]
        seg = "0000000100000000000000{:02X}".format
        idle = state(seg(9), {})
        self.assertEqual(tuple(lag(seg(9), idle)), (0, 0), "level")
        self.assertEqual(tuple(lag(seg(0x0B), idle)), (0, 0), "ahead")
        self.assertEqual(tuple(lag(seg(7), idle)), (2, 0), "behind a dropped segment PostgreSQL counts archived: no .ready, no age")
        waiting = state(seg(4), {seg(5): 400, seg(6): 340, seg(7): 280, seg(8): 220})
        self.assertEqual(tuple(lag(seg(7), waiting)), (1, 220), "repo1 took 05-07 of the window, 08 waits since 220 s")
        self.assertEqual(tuple(lag(seg(4), waiting)), (4, 400), "repo2 stopped at 04: 05..08 wait, the oldest for 400 s")
        self.assertEqual(tuple(lag(seg(8), waiting)), (0, 0), "a repository with everything due is level")

    def test_tail_lag_without_due_segments_or_repository_segments(self) -> None:
        lag, state = GAP["tail_lag"], GAP["ArchiverState"]
        self.assertEqual(tuple(lag("000000010000000000000009", state(None, {}))), (0, 0), "a quiet new database")
        self.assertEqual(tuple(lag(None, state(None, {}))), (0, 0), "nothing due, nothing in the repository")
        self.assertEqual(tuple(lag(None, state("000000010000000000000003", {"000000010000000000000004": 90}))), (2, 90),
                         "an empty repository is behind every due segment")

    def test_tail_lag_across_the_ff_boundary_and_the_timeline_switch(self) -> None:
        lag, state = GAP["tail_lag"], GAP["ArchiverState"]
        across = state("0000000100000000000000FE", {"0000000100000000000000FF": 50, "000000010000000100000000": 20})
        self.assertEqual(tuple(lag("0000000100000000000000FE", across)), (2, 50), "FF and the next log file's 00 are due")
        self.assertEqual(tuple(lag("000000010000000100000000", across)), (0, 0))
        switched = state("000000010000000000000008", {"000000020000000000000008": 45})
        self.assertEqual(tuple(lag("000000010000000000000008", switched)), (1, 45),
                         "the first segment of the new timeline is due: at least 1 although its position is not later")
        self.assertEqual(tuple(lag("000000020000000000000008", state("000000010000000000000009", {}))), (0, 0),
                         "a repository already on the later timeline is not behind an older one")

    def test_hanging_repo2_shows_repo1_falling_behind(self) -> None:
        info = [{"repo": [{"key": 1}, {"key": 2}],
                 "archive": [{"database": {"id": 1, "repo-key": 1}, "id": "18-1", "min": "000000010000000000000001",
                              "max": "000000010000000000000007"},
                             {"database": {"id": 1, "repo-key": 2}, "id": "18-1", "min": "000000010000000000000001",
                              "max": "000000010000000000000004"}]}]
        waiting = {f"0000000100000000000000{n:02X}": 60 * (0x0D - n) for n in range(5, 0x0D)}
        state = GAP["ArchiverState"]("000000010000000000000004", waiting)
        lags = GAP["repo_tail_lags"](info, state)
        self.assertEqual((tuple(lags[1]), tuple(lags[2])), ((5, 300), (8, 480)))
        self.assertEqual(GAP["repo_tail_lags"](info, None), {1: None, 2: None})

    def test_lag_metrics_in_the_textfile(self) -> None:
        lag = GAP["TailLag"]
        text = GAP["prometheus"]({1: 0, 2: None}, {1: lag(1, 220), 2: None})
        self.assertIn('pgbackrest_repo_archive_lag_segments{repo="1"} 1\n', text)
        self.assertIn('pgbackrest_repo_archive_lag_seconds{repo="1"} 220\n', text)
        self.assertIn('pgbackrest_repo_archive_lag_unknown{repo="1"} 0\n', text)
        self.assertIn('pgbackrest_repo_archive_lag_unknown{repo="2"} 1\n', text)
        self.assertNotIn('pgbackrest_repo_archive_lag_seconds{repo="2"}', text)
        self.assertNotIn("archive_lag", GAP["prometheus"]({1: 0}), "without PostgreSQL's reading the gap file is as before")

    def test_textfile_is_replaced_whole(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "pgbackrest.prom"
            GAP["write_textfile"](path, "a 1\n")
            GAP["write_textfile"](path, "a 2\n")
            self.assertEqual(path.read_text(), "a 2\n")
            self.assertEqual(path.stat().st_mode & 0o777, 0o644)
            self.assertEqual(os.listdir(directory), ["pgbackrest.prom"])


class StandCheckTest(unittest.TestCase):
    def test_work_directory_exists_without_provision(self) -> None:
        # ch-backup and the restore drill call operator_logins() on a fresh Stand.
        with tempfile.TemporaryDirectory() as directory:
            state = Path(directory)
            (state / "services.env").write_text(f"STAND_SECRETS_DIR={state}/secrets\nSTAND_BIN_DIR={state}/bin\n")
            (state / "pg-backup").mkdir(mode=0o755)
            (state / "pg-backup").chmod(0o755)
            stand = STAND["Stand"](state)
            self.assertEqual(stand.work.stat().st_mode & 0o777, 0o700, "an existing wider directory is tightened")
            stand.helpers.write_secret(stand.work, "cp-restore", "x")
            self.assertEqual((stand.work / "cp-restore").stat().st_mode & 0o777, 0o600)

    def test_logins_follow_the_port_of_a_recreated_or_restarted_control_pg(self) -> None:
        # Docker publishes `127.0.0.1::5432` on a new port at every start: the restore drill's pg-backup
        # part dialled the port of the container provision() had replaced and `manifest done` said db_error
        # (since then the CLI names the login: restore_db_unreachable).
        with tempfile.TemporaryDirectory() as directory:
            state = Path(directory)
            (state / "services.env").write_text(f"STAND_SECRETS_DIR={state}/secrets\nSTAND_BIN_DIR={state}/bin\n"
                                                "STAND_CONTROL_PG_PORT=1111\nSTAND_JOURNAL_PORT=2222\n")
            stand = STAND["Stand"](state)
            published = iter(("3333", "4444"))
            stand.module = types.SimpleNamespace(
                discover=lambda services: {"STAND_CONTROL_PG_PORT": next(published),
                                           "STAND_JOURNAL_PORT": services["STAND_JOURNAL_PORT"]},
                write_services=stand.module.write_services, read_services=stand.module.read_services)
            stand.compose = lambda *args, env=None: ""
            stand.wait_healthy = lambda service: None
            stand.recreate_control_pg(None)
            self.assertEqual(stand.login_ports(), {"METRILARK__RESTORE_DB__PORT": "3333",
                                                   "METRILARK__JOURNAL_FAILOVER_DB__PORT": "2222"})
            self.assertEqual(stand.module.read_services(state / "services.env")["STAND_CONTROL_PG_PORT"], "3333")
            stale = {"METRILARK__RESTORE_DB__PORT": "3333", "KEEP": "1"}
            stand.restart_control_pg()
            calls: list[dict[str, str]] = []
            stand.helpers = types.SimpleNamespace(
                run=lambda argv, env: calls.append(env) or subprocess.CompletedProcess(argv, 1, "manifest start written\n",
                                                                                       "restore_db_unreachable\n"))
            with self.assertRaises(RuntimeError) as failure:
                STAND["backup"](stand, stale, "full", "check-full")
            self.assertEqual(calls[0]["METRILARK__RESTORE_DB__PORT"], "4444")
            self.assertEqual(calls[0]["KEEP"], "1")
            self.assertEqual(stale["METRILARK__RESTORE_DB__PORT"], "3333", "the caller's environment is not changed")
            self.assertIn("restore_db_unreachable", str(failure.exception))
            self.assertIn("manifest start written", str(failure.exception))

    def test_a_container_log_is_kept_before_its_container_is_recreated(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            state = Path(directory)
            (state / "services.env").write_text(f"STAND_SECRETS_DIR={state}/secrets\nSTAND_BIN_DIR={state}/bin\n"
                                                "STAND_CONTROL_PG_PORT=1111\nSTAND_JOURNAL_PORT=2222\n")
            stand = STAND["Stand"](state)
            order: list[str] = []
            stand.container = lambda service: "abc123"
            stand.helpers = types.SimpleNamespace(run=lambda argv: order.append(argv[1]) or subprocess.CompletedProcess(
                argv, 0, "", "FATAL:  password authentication failed for user \"cp_restore\"\n"))
            stand.compose = lambda *args, env=None: order.append(args[0]) or ""
            stand.wait_healthy = lambda service: None
            stand.rediscover = lambda: None
            stand.recreate_control_pg(None)
            stand.restart_control_pg()
            self.assertEqual(order, ["logs", "up", "logs", "restart"], "the log is read before the container goes")
            kept = sorted(path.name for path in (state / "logs/containers").iterdir())
            self.assertEqual(kept, ["01-control-pg-before-recreate.log", "02-control-pg-before-restart.log"])
            self.assertIn("password authentication failed",
                          (state / "logs/containers" / kept[0]).read_text())

    def test_a_temporary_password_reaches_neither_the_process_list_nor_the_server_log(self) -> None:
        # The container log is kept for diagnostics; a failing ALTER ROLE would be logged with its literal.
        # An argv literal is readable by every user of the host through `ps`.
        with tempfile.TemporaryDirectory() as directory:
            state = Path(directory)
            (state / "services.env").write_text(f"STAND_SECRETS_DIR={state}/secrets\nSTAND_BIN_DIR={state}/bin\n"
                                                "STAND_CONTROL_PG_PORT=1111\nSTAND_JOURNAL_PORT=2222\n")
            stand = STAND["Stand"](state)
            calls: list[tuple[list[str], str]] = []
            stand.container = lambda service: "abc123"
            stand.helpers = types.SimpleNamespace(
                checked=lambda argv, what, input: calls.append((argv, input)) or "")
            stand.set_password("journal-pg", "metrilark_journal", "failover", "0123abcd")
            argv, statement = calls[0]
            self.assertNotIn("0123abcd", " ".join(argv), "the host's process list never shows the password")
            self.assertEqual(argv[:3], ["docker", "exec", "-i"])
            self.assertEqual(argv[-2:], ["-f", "-"])
            quiet = statement.index("SET LOCAL log_min_error_statement = 'panic'")
            self.assertLess(statement.index("SET LOCAL log_statement = 'none'"), quiet)
            self.assertLess(quiet, statement.index("ALTER ROLE failover PASSWORD '0123abcd'"))
            self.assertTrue(statement.startswith("BEGIN;") and statement.endswith("COMMIT;\n"))
        # A failed command's tail is masked before it is cut (stand_backup_checks.checked).
        helpers = STAND["common"]()
        long_tail = "PASSWORD '" + "k" * 40 + "' " + "x" * 590
        with self.assertRaises(RuntimeError) as failure:
            helpers.checked([sys.executable, "-c", f"import sys; sys.stderr.write({long_tail!r}); sys.exit(1)"],
                            "psql")
        self.assertNotIn("k" * 10, str(failure.exception))
        # Every temporary password of the pg-backup check and the drill goes through set_password.
        for name in ("stand_pg_backup_checks.py", "restore_drill_session.py"):
            text = (ROOT / "scripts/ci" / name).read_text()
            self.assertEqual(text.count("PASSWORD '"), 1 if name.startswith("stand") else 0, name)

    def test_a_refused_failover_login_says_the_declared_operator_address_is_wrong(self) -> None:
        # The full drill stand declares the operator address; the journal admits failover only from it.
        with tempfile.TemporaryDirectory() as directory:
            state = Path(directory)
            (state / "services.env").write_text(f"STAND_SECRETS_DIR={state}/secrets\nSTAND_BIN_DIR={state}/bin\n"
                                                "STAND_CONTROL_PG_PORT=1111\nSTAND_JOURNAL_PORT=2222\n"
                                                "STAND_JOURNAL_OPERATOR_IPV4=10.247.81.1\n")
            stand = STAND["Stand"](state)
            stand.container = lambda service: "abc123"
            answers = {"bash": (1, "manifest start written\n", "journal_failover_db_login_rejected\n"),
                       "docker": (0, "", 'FATAL:  pg_hba.conf rejects connection for host "10.247.81.9"\n')}
            stand.helpers = types.SimpleNamespace(
                run=lambda argv, env=None: subprocess.CompletedProcess(argv, *answers[argv[0]]))
            with self.assertRaises(RuntimeError) as failure:
                STAND["backup"](stand, {}, "full", "check-full")
            message = str(failure.exception)
            self.assertIn("declared operator address (10.247.81.1) does not match the address the journal saw",
                          message)
            kept = state / "logs/containers/01-journal-pg-before-failover-login-rejected.log"
            self.assertIn(str(kept), message)
            self.assertIn("rejects connection for host", kept.read_text())
            answers["bash"] = (1, "", "journal_failover_db_unreachable\n")
            with self.assertRaises(RuntimeError) as other:
                STAND["backup"](stand, {}, "full", "check-full")
            self.assertNotIn("operator address", str(other.exception), "only a refused failover login names it")

    def test_manifest_problems(self) -> None:
        prefix = f"pg/backup/metrilark/{LABEL}/"
        done = {"objects": [{"key": prefix + "backup.manifest", "sha256": "ab", "size": 1}], "salt_excluded": True,
                "details": dict.fromkeys(("label", "start_lsn", "stop_lsn", "timeline", "migration_version"), 1),
                "cursors": {"journal": {}, "registry": {}}}
        problems = STAND["manifest_problems"]
        self.assertEqual(problems("x", done, prefix, {prefix + "backup.manifest": "ab"}), [])
        self.assertEqual(len(problems("x", done, prefix, {prefix + "backup.manifest": "cd"})), 1)
        self.assertEqual(len(problems("x", {**done, "salt_excluded": False}, prefix, {})), 1)
        self.assertEqual(len(problems("x", done, "pg/backup/metrilark/other/", {})), 1)

    def test_backups_by_repo_and_oldest_full(self) -> None:
        info = [{"backup": [{"type": "full", "label": "f", "database": {"repo-key": 1}, "timestamp": {"start": 0}},
                            {"type": "diff", "label": "d", "database": {"repo-key": 1}, "timestamp": {"start": 10}},
                            {"type": "full", "label": "f2", "database": {"repo-key": 2}, "timestamp": {"start": 5}}]}]
        self.assertEqual(STAND["backups_by_repo"](info), {1: [("full", "f"), ("diff", "d")], 2: [("full", "f2")]})
        self.assertEqual(STAND["oldest_full_age_days"](info, 86400 * 23), 23)


if __name__ == "__main__":
    unittest.main()
