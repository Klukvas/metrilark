"""Offline tests of the 4-07 S8 ClickHouse backup wrappers (no Docker, no stand).

ch_backup.sh runs against stub curl, clickhouse-backup and age with its data
directory in a temporary folder; ch_backup_run.sh against a stub sidecar and
CLI; the rotation is a pure function over fake dates.
"""
from __future__ import annotations

import json
import os
import runpy
import shutil
import subprocess
import sys
import tempfile
import unittest
from datetime import date, timedelta
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
BACKUP = ROOT / "scripts/backup"
ROTATE = runpy.run_path(str(BACKUP / "ch_rotate.py"))
CHECKS = runpy.run_path(str(ROOT / "scripts/ci/stand_backup_checks.py"))
CHECKPOINT = ('{"dataset_id":"00000000-0000-0000-0000-000000000001",'
              '"activation_id":"00000000-0000-0000-0000-000000000002","journal_epoch":1,'
              '"journal_txid":900,"journal_seq":41,"processed_until":"2026-12-16 03:29:59.000000"}')
# curl: a ClickHouse query answers by its text, an S3 PUT keeps the body.
CURL = """#!/bin/sh
case "$*" in
  *aws-sigv4*) echo "$*" > "$WORK/put-args"; cat > "$WORK/uploaded"; exit 0 ;;
esac
query="$(cat)"
case "$query" in
  *_metrilark_ch_migrations*) echo 4 ;;
  *ingest_checkpoint*) printf '%s\\n' "$CHECKPOINT" ;;
  *greatest*) echo 1 ;;
  *agg_day*) echo 1 ;;
  *) printf '%s\\n' "$FINGERPRINT" ;;
esac
"""
# clickhouse-backup create records what the copy saw: the leftover and the metric.
CLICKHOUSE_BACKUP = """#!/bin/sh
case "$1" in
  create)
    { ls "$CH_DATA/shadow"; echo "--"; cat "$CH_TEXTFILE_DIR/clickhouse_backup.prom"; } > "$WORK/at-create"
    mkdir -p "$CH_DATA/backup/${4}" "$CH_DATA/shadow/1"
    echo data > "$CH_DATA/backup/${4}/part" ;;
  delete) rm -rf "$CH_DATA/backup/${3}" ;;
  --version) echo "Version: 2.8.3" ;;
esac
"""
STUBS = {"curl": CURL, "clickhouse-backup": CLICKHOUSE_BACKUP, "age": "#!/bin/sh\ncat\n",
         "timeout": '#!/bin/sh\nshift\nexec "$@"\n'}


# The sidecar runs ch_backup.sh under busybox ash, which has `set -o pipefail`.
# `sh` is dash on Debian and Ubuntu (no pipefail) and bash on macOS, so the
# test names a shell with pipefail that every CI host has instead of `sh`.
SIDECAR_SHELL = ("bash", "--posix")


def metric(text: str) -> int:
    return int(next(line.split()[1] for line in text.splitlines() if line.startswith("clickhouse_backup_shadow_bytes ")))


class Sandbox:
    def __init__(self, work: Path) -> None:
        self.work = work
        stubs = work / "bin"
        stubs.mkdir()
        for name, body in STUBS.items():
            (stubs / name).write_text(body)
            (stubs / name).chmod(0o755)
        for name in ("data/shadow", "data/backup", "secrets", "textfile"):
            (work / name).mkdir(parents=True)
        for name in ("clickhouse-password", "s3-key-id", "s3-secret", "age-recipient"):
            (work / "secrets" / name).write_text("x\n")
        self.env = {"PATH": f"{stubs}:{Path(sys.executable).parent}:/usr/bin:/bin", "WORK": str(work),
                    "CH_DATA": str(work / "data"), "CH_SECRETS": str(work / "secrets"),
                    "CH_TEXTFILE_DIR": str(work / "textfile"), "MIN_FREE_KB": "1",
                    "CHECKPOINT": CHECKPOINT, "FINGERPRINT": "ab" * 32}

    def backup(self, backup_id: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run([*SIDECAR_SHELL, str(BACKUP / "ch_backup.sh"), backup_id], env=self.env,
                              text=True, capture_output=True, timeout=60, check=False)


class ShadowTest(unittest.TestCase):
    def setUp(self) -> None:
        self.work = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.work)
        self.box = Sandbox(self.work)

    def test_backup_wrapper_cleans_stale_shadow_and_exports_metric(self) -> None:
        stale = self.work / "data/shadow/stale-run"
        stale.mkdir()
        (stale / "leftover").write_bytes(b"\0" * 65536)
        (stale / "second").write_bytes(b"\0" * 1000)
        # What clickhouse-backup keeps in shadow/ by itself is not a leftover.
        (self.work / "data/shadow/increment.txt").write_text("7\n")
        expected = 65536 + 1000
        result = self.box.backup("ch-20261216")
        self.assertEqual(result.returncode, 0, result.stderr)
        seen, published = (self.work / "at-create").read_text().split("--\n")
        self.assertEqual(seen.split(), ["increment.txt"], "the leftover is removed before FREEZE")
        self.assertEqual(metric(published), expected, "the metric is the leftover found at the start")
        self.assertGreater(expected, 0)
        final = (self.work / "textfile/clickhouse_backup.prom").read_text()
        self.assertEqual(metric(final), 0, "0 once delete local has run")
        self.assertEqual((self.work / "textfile/clickhouse_backup.prom").stat().st_mode & 0o777, 0o644,
                         "node_exporter runs as another uid")
        self.assertEqual(sorted(p.name for p in (self.work / "textfile").iterdir()), ["clickhouse_backup.prom"])
        self.assertEqual([p.name for p in (self.work / "data/shadow").iterdir()], ["increment.txt"])

    def test_a_node_that_never_froze_anything_has_no_shadow_and_reads_zero(self) -> None:
        shutil.rmtree(self.work / "data/shadow")
        result = self.box.backup("ch-20261216")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(metric((self.work / "textfile/clickhouse_backup.prom").read_text()), 0)

    @unittest.skipIf(os.geteuid() == 0, "root can remove from a read-only directory")
    def test_leftovers_that_cannot_be_removed_are_said_but_do_not_fail_the_backup(self) -> None:
        (self.work / "data/shadow/stale-run").mkdir()
        (self.work / "data/shadow").chmod(0o500)
        self.addCleanup((self.work / "data/shadow").chmod, 0o700)
        result = self.box.backup("ch-20261216")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(f"ch_backup: could not remove the leftovers of {self.work}/data/shadow", result.stderr)

    def test_empty_directories_and_the_increment_counter_read_zero(self) -> None:
        (self.work / "data/shadow/increment.txt").write_text("7\n")
        (self.work / "data/shadow/a/b").mkdir(parents=True)
        # clear_local runs before the metric, so publish through the same code path with the tree it leaves.
        result = self.box.backup("ch-20261216")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(metric((self.work / "textfile/clickhouse_backup.prom").read_text()), 0)

    @unittest.skipIf(os.geteuid() == 0, "root can write a read-only directory")
    def test_unwritable_textfile_directory_is_reported_but_never_fails_the_backup(self) -> None:
        (self.work / "textfile").chmod(0o500)
        self.addCleanup((self.work / "textfile").chmod, 0o700)
        result = self.box.backup("ch-20261216")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(f"ch_backup: {self.work}/textfile not writable, clickhouse_backup_shadow_bytes not published",
                      result.stderr)

    def test_absent_textfile_directory_is_silent(self) -> None:
        shutil.rmtree(self.work / "textfile")
        result = self.box.backup("ch-20261216")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNotIn("not writable", result.stderr)

    def test_ch_manifest_has_ingest_checkpoint(self) -> None:
        result = self.box.backup("ch-20261216")
        self.assertEqual(result.returncode, 0, result.stderr)
        last = result.stdout.splitlines()[-1]
        self.assertTrue(last.startswith("details {"), last)
        details = json.loads(last.removeprefix("details "))
        self.assertEqual(set(details), set(CHECKS["CH_DETAILS"]))
        self.assertEqual(details["ingest_checkpoint"]["journal_txid"], 900)
        self.assertEqual((details["clickhouse_migration_version"], details["mapping_v"], details["metrics_v"]),
                         (4, 1, 1))
        self.assertEqual((self.work / "uploaded").read_text().count("part"), 1, "the tar went up through age")

    def test_the_stand_bucket_by_default_and_the_node_bucket_when_named(self) -> None:
        self.assertEqual(self.box.backup("ch-20261216").returncode, 0)
        args = (self.work / "put-args").read_text()
        self.assertIn("aws:amz:garage:s3", args)
        self.assertIn("http://garage:3900/backups/ch/ch-20261216.tar.age", args)
        self.box.env.update(CH_S3_BUCKET_URL="https://fsn1.example/m-ch", CH_S3_REGION="fsn1")
        self.assertEqual(self.box.backup("ch-20261217").returncode, 0)
        args = (self.work / "put-args").read_text()
        self.assertIn("aws:amz:fsn1:s3", args)
        self.assertIn("https://fsn1.example/m-ch/ch/ch-20261217.tar.age", args)

    def test_without_textfile_directory_the_copy_still_runs(self) -> None:
        shutil.rmtree(self.work / "textfile")
        result = self.box.backup("ch-20261216")
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_empty_checkpoint_is_null(self) -> None:
        self.box.env["CHECKPOINT"] = ""
        result = self.box.backup("ch-20261216")
        self.assertEqual(json.loads(result.stdout.splitlines()[-1].removeprefix("details "))["ingest_checkpoint"],
                         None)


class RunTest(unittest.TestCase):
    SIDECAR = """#!/bin/sh
echo "sidecar $*" >> "$WORK/calls"
if [ "$1" = version ]; then echo 2.8.3; exit 0; fi
[ -n "$FAIL_COPY" ] && exit 1
echo "ch_backup: progress"
echo 'details {"freeze_at":"2026-12-16T03:30:00Z"}'
"""
    CLI = """#!/bin/sh
echo "metrilark $*" >> "$WORK/calls"
case "$3" in done) cat "${11}" >> "$WORK/calls" ;; esac
"""

    def run_wrapper(self, **env: str) -> tuple[subprocess.CompletedProcess[str], list[str]]:
        with tempfile.TemporaryDirectory() as directory:
            work = Path(directory)
            for name, body in (("sidecar", self.SIDECAR), ("metrilark", self.CLI)):
                (work / name).write_text(body)
                (work / name).chmod(0o755)
            result = subprocess.run(
                ["bash", str(BACKUP / "ch_backup_run.sh"), "ch-20261216"], text=True, capture_output=True,
                timeout=60, check=False,
                env={"PATH": f"{Path(sys.executable).parent}:/usr/bin:/bin", "WORK": str(work),
                     "SIDECAR": str(work / "sidecar"), "METRILARK": str(work / "metrilark"),
                     "METRILARK_GIT_SHA": "0123abcd", "CH_ROTATE": "0", **env})
            calls = (work / "calls").read_text().splitlines() if (work / "calls").exists() else []
        return result, calls

    def test_manifests_wrap_the_copy(self) -> None:
        result, calls = self.run_wrapper()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(calls, [
            "sidecar version",
            "metrilark backup manifest start --store ch --id ch-20261216 --tool clickhouse-backup "
            "--tool-version 2.8.3 --git-sha 0123abcd",
            "sidecar ch-20261216",
            "metrilark backup manifest done --store ch --id ch-20261216 --objects-prefix ch/ch-20261216.tar.age "
            f"--details {calls[3].rsplit(' ', 1)[-1]}",
            '{"freeze_at":"2026-12-16T03:30:00Z"}',
        ])

    def test_operator_done_leaves_a_record_instead_of_done(self) -> None:
        with tempfile.TemporaryDirectory() as pending:
            result, calls = self.run_wrapper(MANIFEST_DONE="operator", PENDING_DIR=pending)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertFalse(any("manifest done" in line for line in calls))
            record = json.loads((Path(pending) / "ch-ch-20261216.json").read_text())
        self.assertEqual(record, {"store": "ch", "id": "ch-20261216", "objects_prefix": "ch/ch-20261216.tar.age",
                                  "details": {"freeze_at": "2026-12-16T03:30:00Z"}})

    def test_failed_copy_writes_no_done(self) -> None:
        result, calls = self.run_wrapper(FAIL_COPY="1")
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse(any("manifest done" in line for line in calls))


class RotationTest(unittest.TestCase):
    def test_ch_backup_rotation_7_daily_2_weekly(self) -> None:
        today = date(2026, 12, 16)  # a Wednesday
        keys = [f"ch/{(today - timedelta(days=n)).strftime('%Y%m%d')}.tar.age" for n in range(40)]
        kept = sorted(set(keys) - set(ROTATE["expired"](keys)))
        self.assertEqual(kept, ["ch/20261129.tar.age", "ch/20261206.tar.age"]
                         + [f"ch/202612{day}.tar.age" for day in range(10, 17)])
        oldest = date(2026, 11, 29)
        self.assertEqual(oldest.weekday(), 6)
        self.assertLessEqual((today - oldest).days, 21, "inside the ≤ 21-day rotation of ADR-0008")

    def test_only_dated_keys_and_newest_of_a_day(self) -> None:
        keys = ["ch/head.tar.age", "ch/20261216-0330.tar.age", "ch/20261216-0412.tar.age", "ch/20261399.tar.age",
                "ch/20261215.tar.age.partial"]
        self.assertEqual(ROTATE["expired"](keys), ["ch/20261216-0330.tar.age"])
        self.assertEqual(ROTATE["expired"]([]), [])

    def test_stand_check_verdicts(self) -> None:
        shadow = CHECKS["shadow_problems"]
        self.assertEqual(shadow("clickhouse_backup_shadow_bytes 0\n", False), [])
        self.assertEqual(len(shadow("clickhouse_backup_shadow_bytes 4096\n", True)), 2)
        self.assertIn("-rw 1 increment.txt", shadow("clickhouse_backup_shadow_bytes 8192\n", False, "-rw 1 increment.txt")[0])
        self.assertEqual(len(shadow("", False)), 1)
        details = dict.fromkeys(CHECKS["CH_DETAILS"], 1)
        done = {"details": details, "objects": [{"key": "ch/head.tar.age"}], "salt_excluded": True}
        self.assertEqual(CHECKS["manifest_details_problems"](done), [])
        self.assertEqual(len(CHECKS["manifest_details_problems"]({**done, "details": {}})), 6)


if __name__ == "__main__":
    unittest.main()
