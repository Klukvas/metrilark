"""Tests of the single host's deploy gate (stage 6, docs/plans/stage-6/single-host.md п. 7):
scripts/deploy/deploy-gate.sh's grammar, issued file, bundle and release.json
checks, upload limits, the lock (busy exit 75, status never waiting) and the
detached run. No root, Docker or network: flock and setsid have stand-ins
doing the same system calls.
"""
from __future__ import annotations

import hashlib
import io
import json
import os
import re
import signal
import stat
import subprocess
import sys
import tarfile
import tempfile
import unittest
from pathlib import Path
from typing import Any

# The sibling suite holds the shared constants; this file also runs on its own
# (python3 -I <file>, python3 -m unittest <file>), where -I drops its directory.
sys.path.insert(0, str(Path(__file__).resolve().parent))
from host_deploy_test import CANARY, GATE, HOST_DEPLOY, ISSUED, SHA, TEST_PATH  # noqa: E402


def member(name: str, kind: bytes = tarfile.REGTYPE, size: int = 1, target: str = "") -> tarfile.TarInfo:
    info = tarfile.TarInfo(name)
    info.type, info.linkname, info.mode = kind, target, 0o644
    info.size = size if kind == tarfile.REGTYPE else 0
    return info


FLOCK_STUB = """#!/usr/bin/env python3
import fcntl, sys
arguments = sys.argv[1:]
blocking = "-n" not in arguments
descriptor = int([a for a in arguments if a != "-n"][0])
try:
    fcntl.flock(descriptor, fcntl.LOCK_EX | (0 if blocking else fcntl.LOCK_NB))
except BlockingIOError:
    sys.exit(1)
"""
# Like util-linux setsid when the caller leads its process group: it forks, so
# without -w it returns at once while the command still runs.
SETSID_STUB = """#!/usr/bin/env python3
import os, sys
arguments = sys.argv[1:]
wait = arguments[:1] == ["-w"]
command = arguments[1:] if wait else arguments
pid = os.fork()
if pid == 0:
    os.setsid()
    os.execvp(command[0], command)
if not wait:
    sys.exit(0)
_, status = os.waitpid(pid, 0)
sys.exit(os.waitstatus_to_exitcode(status) % 256)
"""


def stub_bin(directory: Path) -> str:
    """A PATH with flock and setsid stand-ins first."""
    directory.mkdir(parents=True, exist_ok=True)
    for name, text in (("flock", FLOCK_STUB), ("setsid", SETSID_STUB)):
        (directory / name).write_text(text)
        (directory / name).chmod(stat.S_IRWXU)
    return f"{directory}{os.pathsep}{TEST_PATH['PATH']}"


def lock_is_free(path: Path) -> bool:
    import fcntl
    with open(path, "a") as handle:
        try:
            fcntl.flock(handle.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            return False
        fcntl.flock(handle.fileno(), fcntl.LOCK_UN)
        return True


# sshd starts the forced command with every signal at its default action. A test
# run started under nohup, or as a background job of a script, inherits SIGHUP
# (or SIGINT/SIGQUIT) ignored, and an ignored signal survives exec: the gate
# would then ignore the dropped session's SIGHUP. Every gate a test starts gets
# the defaults back first.
DEFAULT_SIGNALS = (signal.SIGHUP, signal.SIGINT, signal.SIGQUIT, signal.SIGTERM, signal.SIGPIPE)


def default_signals() -> None:
    """preexec_fn (safe here: the tests start no threads): the dispositions sshd gives the gate."""
    for number in DEFAULT_SIGNALS:
        signal.signal(number, signal.SIG_DFL)


def run_gate(arguments: list[str], **options: Any) -> subprocess.CompletedProcess[Any]:
    return subprocess.run(arguments, preexec_fn=default_signals, **options)


def popen_gate(arguments: list[str], **options: Any) -> subprocess.Popen[bytes]:
    return subprocess.Popen(arguments, preexec_fn=default_signals, **options)


def gate_ok(arguments: list[str]) -> str:
    return run_gate(arguments, capture_output=True, text=True, timeout=30, check=True, env=TEST_PATH).stdout


def gate(function: str, *arguments: str, stdin: str = "") -> subprocess.CompletedProcess[str]:
    """One function of the sourced gate, with the test's PATH back."""
    script = f'test_path="$PATH"; source "$1"; PATH="$test_path"; shift; {function} "$@"'
    return run_gate(["bash", "-c", script, "t", str(GATE), *arguments], input=stdin, capture_output=True,
                    text=True, timeout=30, check=False, env=TEST_PATH)


INJECTIONS = ("", " ", "status ", " status", "status  x", "deploy  " + SHA, "deploy " + SHA + "; id",
              "deploy $(id)", "deploy `id`", "deploy " + SHA + "\nstatus", "deploy " + SHA + " && id",
              "upload ../" + SHA, "upload ..", "deploy -" + SHA[1:], "-status", "--dry-run " + SHA,
              "deploy " + SHA + " --dry-run", "rollback " + SHA + " --restart-control-plane", "deploy " + SHA.upper(),
              "deploy " + SHA[:39], "deploy " + SHA + "0", "shell", "sh -c id", "upload", "deploy", "issued x",
              "status status", "deploy " + SHA + " x y", "x" * 129, "deploy\t" + SHA, "deploy " + SHA + "|id",
              "deploy /" + SHA, "DEPLOY " + SHA, "status\x00", "status\r")


class GateParseTests(unittest.TestCase):
    def test_the_grammar(self) -> None:
        accepted = {"status": "status", "issued": "issued", f"upload {SHA}": f"upload {SHA}",
                    f"deploy {SHA}": f"deploy {SHA}", f"rollback {SHA}": f"rollback {SHA}",
                    f"deploy {SHA} --restart-control-plane": f"deploy {SHA} --restart-control-plane"}
        for request, parsed in accepted.items():
            with self.subTest(request=request):
                result = gate("parse_request", request)
                self.assertEqual((result.returncode, result.stdout), (0, parsed + "\n"))

    def test_everything_else_is_refused(self) -> None:
        for request in INJECTIONS:
            if "\x00" in request:
                continue
            with self.subTest(request=request[:60]):
                self.assertNotEqual(gate("parse_request", request).returncode, 0)

    def test_the_gate_refuses_with_one_fixed_line_and_echoes_nothing(self) -> None:
        for request in INJECTIONS:
            if "\x00" in request:
                continue
            with self.subTest(request=request[:60]):
                result = run_gate(["bash", str(GATE)], input="secret-stdin", capture_output=True, text=True,
                                  timeout=30, check=False, env={**TEST_PATH, "SSH_ORIGINAL_COMMAND": request})
                self.assertEqual((result.returncode, result.stdout, result.stderr),
                                 (1, "", "deploy-gate: request refused\n"))

    def test_an_argument_to_the_gate_is_refused(self) -> None:
        result = run_gate(["bash", str(GATE), "status"], capture_output=True, text=True, timeout=30,
                          check=False, env={**TEST_PATH, "SSH_ORIGINAL_COMMAND": "status"})
        self.assertEqual((result.returncode, result.stdout, result.stderr), (1, "", "deploy-gate: request refused\n"))

    def test_the_gate_parses_without_eval_or_a_shell(self) -> None:
        code = "\n".join(line.split("#", 1)[0] for line in GATE.read_text().splitlines())
        self.assertIsNone(re.search(r"\beval\b|\bsh -c\b|bash -c", code))
        for needed in ("set -f", "unset SSH_ORIGINAL_COMMAND", "umask 077", "env -i", "flock -n"):
            self.assertIn(needed, code)

    def test_status_prints_the_recorded_current_and_kept(self) -> None:
        with tempfile.TemporaryDirectory() as scratch:
            releases = Path(scratch) / "releases"
            (releases / SHA / "single").mkdir(parents=True)
            (releases / ("f" * 40)).mkdir()
            (releases / ".incoming-x").mkdir()
            current = Path(scratch) / "current"
            # /opt/metrilark already points at a release a deploy is still trying: status does not say so.
            link = Path(scratch) / "deployed"
            link.symlink_to(releases / ("f" * 40) / "single")
            script = ('test_path="$PATH"; source "$1"; PATH="$test_path"; RELEASES="$2"; DEPLOY_DIR="$3"; '
                      'CURRENT_FILE="$4"; status')
            arguments = ["bash", "-c", script, "t", str(GATE), str(releases.resolve()), str(link), str(current)]
            self.assertEqual(gate_ok(arguments).splitlines(), ["current=none", f"kept={SHA}", f"kept={'f' * 40}"])
            current.write_text(SHA + "\n")
            self.assertEqual(gate_ok(arguments).splitlines()[0], f"current={SHA}")
            current.write_text("not a sha\n")
            self.assertEqual(gate_ok(arguments).splitlines()[0], "current=none")


class GateIssuedTests(unittest.TestCase):
    def full(self, **changes: str) -> str:
        values = {name: f"value-{index}" for index, name in enumerate(ISSUED)} | changes
        return "".join(f"{name}={value}\n" for name, value in values.items())

    def test_a_complete_file_passes_unchanged(self) -> None:
        text = self.full(**{"smtp-password": "a b=c:d"})
        result = gate("issued_text", text)
        self.assertEqual(result.returncode, 0)
        self.assertEqual(sorted(result.stdout.splitlines()), sorted(text.splitlines()))

    def test_an_optional_name_may_come_once_or_not_at_all(self) -> None:
        optional = "google-oauth-client-secret"
        self.assertNotIn(optional, ISSUED)
        result = gate("issued_text", self.full() + f"{optional}=value-g\n")
        self.assertEqual(result.returncode, 0)
        self.assertIn(f"{optional}=value-g", result.stdout.splitlines())
        for label, lines in {"twice": f"{optional}=a\n{optional}=b\n", "empty": f"{optional}=\n"}.items():
            with self.subTest(case=label):
                self.assertNotEqual(gate("issued_text", self.full() + lines).returncode, 0)

    def test_unknown_duplicate_missing_or_odd_lines_are_refused(self) -> None:
        cases = {"unknown": self.full() + "auth-pepper=x\n", "placeholder": self.full() + "bounce-read-key=x\n",
                 "duplicate": self.full() + f"{ISSUED[0]}=again\n", "missing": self.full().split("\n", 1)[1],
                 "control": self.full(**{"smtp-password": "a\rb"}), "empty": self.full(**{"smtp-password": ""}),
                 "long": self.full(**{"smtp-password": "x" * 4097}), "no separator": self.full() + "junk\n",
                 "upper case": self.full() + "SMTP_PASSWORD=x\n"}
        for label, text in cases.items():
            with self.subTest(case=label):
                result = gate("issued_text", text)
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(result.stdout, "")


def tar_bytes(members: list[tarfile.TarInfo], contents: dict[str, bytes] | None = None) -> bytes:
    buffer = io.BytesIO()
    with tarfile.open(fileobj=buffer, mode="w") as archive:
        for info in members:
            data = (contents or {}).get(info.name, b"x" * info.size)
            archive.addfile(info, io.BytesIO(data) if info.isfile() else None)
    return buffer.getvalue()


class GateBundleTests(unittest.TestCase):
    def run_snippet(self, snippet: str, *arguments: str, stdin: bytes = b"") -> int:
        script = f'test_path="$PATH"; source "$1"; PATH="$test_path"; shift; python3 -I -c "${snippet}" "$@"'
        return run_gate(["bash", "-c", script, "t", str(GATE), *arguments], input=stdin, capture_output=True,
                        timeout=30, check=False, env=TEST_PATH).returncode

    def check_tar(self, members: list[tarfile.TarInfo]) -> tuple[int, Path]:
        target = Path(self.enterContext(tempfile.TemporaryDirectory())) / "tree"
        target.mkdir()
        return self.run_snippet("VALIDATE_TAR", str(target), "1000", stdin=tar_bytes(members)), target

    def test_plain_files_and_directories_are_extracted(self) -> None:
        status, target = self.check_tar([member(".", tarfile.DIRTYPE), member("./single", tarfile.DIRTYPE),
                                         member("./single/compose.json"), member("./release.json")])
        self.assertEqual(status, 0)
        self.assertTrue((target / "single/compose.json").is_file())

    def test_links_absolute_dotdot_devices_and_oversize_are_refused(self) -> None:
        cases = {"symlink": [member("a", tarfile.SYMTYPE, target="/etc/passwd")],
                 "hardlink": [member("a"), member("b", tarfile.LNKTYPE, target="a")],
                 "absolute": [member("/etc/cron.d/x")], "dotdot": [member("single/../../x")],
                 "device": [member("dev", tarfile.CHRTYPE)], "fifo": [member("p", tarfile.FIFOTYPE)],
                 "oversize": [member("big", size=1001)], "control": [member("a\nb")]}
        for label, members in cases.items():
            with self.subTest(case=label):
                status, target = self.check_tar(members)
                self.assertNotEqual(status, 0)
                # Members before the bad one may be out already: upload() discards the whole new
                # directory (GateUploadTests); the bad member itself never is.
                extracted = [p.relative_to(target).as_posix() for p in target.rglob("*")]
                self.assertEqual([p for p in extracted if p != "a" or label != "hardlink"], [])

    def test_a_refused_upload_leaves_no_partial_tree(self) -> None:
        scratch = Path(self.enterContext(tempfile.TemporaryDirectory()))
        releases = scratch / "releases"
        releases.mkdir()
        data = subprocess.run(["zstd", "-q", "-c"], input=tar_bytes([member("a"), member("b", tarfile.LNKTYPE,
                              target="a")]), capture_output=True, check=True, timeout=30).stdout
        script = ('test_path="$PATH"; source "$1"; PATH="$test_path"; RELEASES="$2"; upload "$3"')
        result = run_gate(["bash", "-c", script, "t", str(GATE), str(releases), SHA], input=data,
                          capture_output=True, timeout=30, check=False, env=gate_env(scratch))
        self.assertEqual(result.returncode, 2)
        self.assertEqual(list(releases.iterdir()), [])

    def tree(self, files: dict[str, bytes], listed: dict[str, str] | None = None, sha: str = SHA) -> Path:
        tree = Path(self.enterContext(tempfile.TemporaryDirectory()))
        for name, content in files.items():
            (tree / name).parent.mkdir(parents=True, exist_ok=True)
            (tree / name).write_bytes(content)
        digests = {name: hashlib.sha256(content).hexdigest() for name, content in files.items()}
        release = {"sha": sha, "profile": "single", "files": digests if listed is None else listed}
        (tree / "release.json").write_text(json.dumps(release))
        return tree

    def verify(self, tree: Path) -> tuple[int, int]:
        """Both checks: the gate's at upload and host-deploy.sh's preflight."""
        host = subprocess.run(["bash", "-c", 'source "$1"; python3 -I -c "$VERIFY_RELEASE" "$2" "$3"', "t",
                               str(HOST_DEPLOY), str(tree), SHA], capture_output=True, text=True, timeout=30,
                              check=False, env=TEST_PATH).returncode
        return self.run_snippet("VERIFY_RELEASE", str(tree), SHA), host

    def test_release_json_with_every_digest_passes(self) -> None:
        self.assertEqual(self.verify(self.tree({"single/compose.json": b"{}", "images.lock": b"x\n"})), (0, 0))

    def test_a_changed_missing_extra_file_or_wrong_sha_is_refused(self) -> None:
        files = {"single/compose.json": b"{}", "images.lock": b"x\n"}
        changed = self.tree(files)
        (changed / "images.lock").write_bytes(b"y\n")
        extra = self.tree(files)
        (extra / "single/extra.sh").write_bytes(b"x")
        missing = self.tree(files)
        (missing / "images.lock").unlink()
        cases = {"changed": changed, "extra": extra, "missing": missing, "wrong sha": self.tree(files, sha="f" * 40),
                 "no digests": self.tree(files, listed={})}
        for label, tree in cases.items():
            with self.subTest(case=label):
                gate_status, host_status = self.verify(tree)
                self.assertNotEqual(gate_status, 0)
                self.assertNotEqual(host_status, 0)


def gate_env(scratch: Path) -> dict[str, str]:
    return {"PATH": stub_bin(scratch / "bin")}


GATE_DISPATCH = ('test_path="$PATH"; source "$1"; PATH="$test_path"; LOCK="$2"; RELEASES="$3"; LOG_DIR="$4"; '
                 'CURRENT_FILE="$5"; STORE="$6"; ISSUED_FILE="$6/issued.env"; shift 6; dispatch "$@"')


class GateLockTests(unittest.TestCase):
    def setUp(self) -> None:
        self.scratch = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.lock = self.scratch / "gate.lock"
        self.releases = self.scratch / "releases"
        self.releases.mkdir()
        self.logs = self.scratch / "logs"
        self.current = self.scratch / "current"
        self.store = self.scratch / "store"
        self.store.mkdir()
        (self.store / "issued.env").write_text(f"smtp-password={CANARY}\n")
        self.env = gate_env(self.scratch)

    def dispatch(self, *request: str, stdin: bytes = b"") -> subprocess.CompletedProcess[bytes]:
        arguments = [str(self.lock), str(self.releases), str(self.logs), str(self.current), str(self.store)]
        return run_gate(["bash", "-c", GATE_DISPATCH, "t", str(GATE), *arguments, *request], input=stdin,
                        capture_output=True, timeout=30, check=False, env=self.env)

    def hold_lock(self):  # type: ignore[no-untyped-def]
        import fcntl
        handle = open(self.lock, "a")
        fcntl.flock(handle.fileno(), fcntl.LOCK_EX)
        self.addCleanup(handle.close)
        return handle

    def test_every_changing_verb_exits_75_while_the_lock_is_held_and_changes_nothing(self) -> None:
        self.hold_lock()
        before = sorted(str(p) for p in self.scratch.rglob("*"))
        for request in (("deploy", SHA, ""), ("deploy", SHA, "--restart-control-plane"), ("rollback", SHA, ""),
                        ("upload", SHA, ""), ("issued", "", "")):
            with self.subTest(request=request):
                result = self.dispatch(*request, stdin=b"smtp-password=other\n")
                self.assertEqual(result.returncode, 75, result.stderr)
                self.assertIn(b"busy", result.stderr)
        self.assertEqual(sorted(str(p) for p in self.scratch.rglob("*")), before)
        self.assertIn(CANARY, (self.store / "issued.env").read_text())

    def test_status_answers_at_once_while_the_lock_is_held_and_shows_no_secret(self) -> None:
        self.hold_lock()
        self.current.write_text(f"{SHA}\n")
        (self.releases / SHA).mkdir()
        result = self.dispatch("status", "", "")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.decode().splitlines(), [f"current={SHA}", f"kept={SHA}"])
        self.assertNotIn(CANARY.encode(), result.stdout + result.stderr)


# The stand-in finishes only once the test has created {go}: a test that checks
# the run has NOT ended yet creates it after those checks, so no machine load
# can let the run reach its end first. Without {go} it gives up after 60 s
# (exit 9, no marker) so a failing test leaves no process behind.
STAND_IN = """#!/usr/bin/env bash
echo "step preflight: stand-in $*"
for _ in $(seq 1 600); do
  if [ -e "{go}" ]; then
    echo done > "{marker}"
    echo "result: failed step=api exit=4"
    exit 4
  fi
  sleep 0.1
done
echo "result: the test never let the stand-in finish"
exit 9
"""


class GateDetachedTests(unittest.TestCase):
    def setUp(self) -> None:
        self.scratch = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.lock = self.scratch / "gate.lock"
        self.releases = self.scratch / "releases"
        self.logs = self.scratch / "logs"
        self.marker = self.scratch / "finished"
        self.go = self.scratch / "go"
        self.env = gate_env(self.scratch)

    def stand_in(self, *, released: bool) -> None:
        script = self.releases / SHA / "scripts/deploy/host-deploy.sh"
        script.parent.mkdir(parents=True)
        script.write_text(STAND_IN.format(go=self.go, marker=self.marker))
        if released:
            self.go.touch()

    def command(self, verb: str, log_limit: int | None = None) -> list[str]:
        arguments = [str(self.lock), str(self.releases), str(self.logs), str(self.scratch / "current"),
                     str(self.scratch / "store")]
        dispatch = GATE_DISPATCH if log_limit is None else GATE_DISPATCH.replace(
            "dispatch", f"LOG_LIMIT={log_limit} dispatch")
        return ["bash", "-c", dispatch, "t", str(GATE), *arguments, verb, SHA, ""]

    def test_a_log_stops_at_its_cap_and_the_run_still_finishes(self) -> None:
        script = self.releases / SHA / "scripts/deploy/host-deploy.sh"
        script.parent.mkdir(parents=True)
        script.write_text(f'for i in $(seq 1 2000); do echo "line $i of noise"; done\necho done > "{self.marker}"\n'
                          "exit 3\n")
        result = run_gate(self.command("deploy", log_limit=1000), capture_output=True, text=True, timeout=30,
                          check=False, env=self.env)
        self.assertEqual(result.returncode, 3, result.stderr)
        self.assertTrue(self.marker.exists())
        log = next(self.logs.iterdir()).read_bytes()
        self.assertLess(len(log), 1200)
        self.assertTrue(log.endswith(b"deploy-gate: log truncated at 1000 bytes; the run goes on, see status\n"))
        self.assertTrue(result.stdout.startswith("line 1 of noise\n"))

    def test_a_follower_survives_a_copy_that_head_cut_short(self) -> None:
        log, ended = self.scratch / "run.log", self.scratch / "ended"
        log.write_text("line\n")
        ended.touch()
        result = gate("head() { cat >/dev/null; return 141; }; follow_log", str(log), str(ended))
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_a_connected_session_sees_the_log_and_gets_the_exit_code(self) -> None:
        self.stand_in(released=True)
        result = run_gate(self.command("deploy"), capture_output=True, text=True, timeout=30, check=False,
                          env=self.env)
        self.assertEqual(result.returncode, 4, result.stderr)
        self.assertEqual(result.stdout.splitlines(),
                         [f"step preflight: stand-in {SHA} {SHA}".replace(f"{SHA} {SHA}", SHA),
                          "result: failed step=api exit=4"])
        logs = list(self.logs.iterdir())
        self.assertEqual(len(logs), 1)
        self.assertEqual(stat.S_IMODE(logs[0].stat().st_mode), 0o600)

    def test_the_run_survives_a_dropped_session_and_holds_the_lock_until_it_ends(self) -> None:
        import time
        self.stand_in(released=False)
        gate = popen_gate(self.command("rollback"), stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                          env=self.env, start_new_session=True)
        assert gate.stdout is not None
        first = gate.stdout.readline().decode()
        self.assertTrue(first.startswith("step preflight: stand-in --rollback"), first)
        os.killpg(gate.pid, signal.SIGHUP)
        gate.stdout.close()
        gate.wait(timeout=10)
        # The stand-in waits for self.go, which does not exist yet: the run cannot have ended,
        # so a free lock here means the gate let it go before the run's end.
        self.assertFalse(self.marker.exists())
        self.assertFalse(lock_is_free(self.lock))
        self.go.touch()
        deadline = time.monotonic() + 20
        while not self.marker.exists() and time.monotonic() < deadline:
            time.sleep(0.2)
        self.assertTrue(self.marker.exists(), "the detached run did not finish")
        deadline = time.monotonic() + 10
        while not lock_is_free(self.lock) and time.monotonic() < deadline:
            time.sleep(0.2)
        self.assertTrue(lock_is_free(self.lock))
        log = next(self.logs.iterdir()).read_text()
        self.assertIn("result: failed step=api exit=4", log)


def bundle(files: dict[str, bytes], sha: str = SHA) -> bytes:
    """A zstd tar.zst bundle as bundle.sh makes it: members relative, release.json with every digest."""
    digests = {name: hashlib.sha256(content).hexdigest() for name, content in files.items()}
    contents = {**files, "release.json": json.dumps({"sha": sha, "files": digests}).encode()}
    members = [member(name, size=len(content)) for name, content in contents.items()]
    raw = tar_bytes(members, contents)
    return subprocess.run(["zstd", "-q", "-c"], input=raw, capture_output=True, check=True, timeout=30).stdout


class GateUploadTests(unittest.TestCase):
    def setUp(self) -> None:
        self.scratch = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.releases = self.scratch / "releases"
        self.releases.mkdir()
        self.bin = self.scratch / "bin"
        self.env = gate_env(self.scratch)

    def upload(self, data: bytes, limits: str = "", free_kib: int | None = None) -> subprocess.CompletedProcess[bytes]:
        if free_kib is not None:
            (self.bin / "df").write_text(f"#!/bin/sh\necho 'Filesystem 1024-blocks Used Available'\n"
                                         f"echo 'x 1 1 {free_kib}'\n")
            (self.bin / "df").chmod(stat.S_IRWXU)
        script = ('test_path="$PATH"; source "$1"; PATH="$test_path"; RELEASES="$2"; DEPLOY_DIR=/nonexistent; '
                  f'CURRENT_FILE=/nonexistent; {limits} upload "$3"')
        return run_gate(["bash", "-c", script, "t", str(GATE), str(self.releases), SHA], input=data,
                        capture_output=True, timeout=60, check=False, env=self.env)

    def test_the_limits_are_small(self) -> None:
        values = gate_ok(["bash", "-c", 'source "$1"; echo "$UPLOAD_LIMIT $UNPACKED_LIMIT"', "t", str(GATE)]).split()
        self.assertEqual(values, [str(256 * 1024 * 1024), str(1024 * 1024 * 1024)])

    def test_a_bundle_is_unpacked_in_place_without_leftovers(self) -> None:
        (self.releases / ".incoming-stale.abc").mkdir()
        result = self.upload(bundle({"single/compose.json": b"{}\n", "images.lock": b"x\n"}))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(sorted(p.name for p in self.releases.iterdir()), [SHA])
        self.assertEqual((self.releases / SHA / "single/compose.json").read_bytes(), b"{}\n")

    def test_oversize_streams_are_refused_and_leave_nothing(self) -> None:
        files = {"single/compose.json": b"0" * 200_000}
        for label, limits in (("compressed", "UPLOAD_LIMIT=100;"), ("unpacked", "UNPACKED_LIMIT=100000;")):
            with self.subTest(limit=label):
                result = self.upload(bundle(files), limits)
                self.assertEqual(result.returncode, 2, result.stderr)
                self.assertEqual(list(self.releases.iterdir()), [])

    def test_too_little_free_space_is_refused_before_reading(self) -> None:
        result = self.upload(bundle({"a": b"1"}), free_kib=1024)
        self.assertEqual(result.returncode, 2)
        self.assertIn(b"MiB free", result.stderr)
        self.assertEqual(list(self.releases.iterdir()), [])
        self.assertEqual(self.upload(bundle({"a": b"1"}), free_kib=4 * 1024 * 1024).returncode, 0)

    def test_a_changed_file_is_refused(self) -> None:
        raw = bundle({"a": b"1"})
        digests_wrong = subprocess.run(["zstd", "-q", "-c"], check=True, capture_output=True, timeout=30, input=tar_bytes(
            [member("a", size=1), member("release.json", size=len(json.dumps({"sha": SHA, "files": {"a": "0" * 64}})))],
            {"a": b"1", "release.json": json.dumps({"sha": SHA, "files": {"a": "0" * 64}}).encode()})).stdout
        self.assertEqual(self.upload(raw).returncode, 0)
        self.assertEqual(self.upload(digests_wrong).returncode, 2)


if __name__ == "__main__":
    unittest.main()
