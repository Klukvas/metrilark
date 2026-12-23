"""Tests of scripts/release_evidence.py and infra/state.sh (4-09 S15): what
may reach sops/ of the evidence bucket, how it is put, and that the OpenTofu
state is open only inside one run. infra/state.sh runs with a stub
infra/tofu.sh, a stub curl and a throwaway age key; the SOPS cases need the
pinned sops and age (scripts/ci/install-tools.sh).
"""
from __future__ import annotations

import base64
import gzip
import hashlib
import importlib.util
import io
import json
import os
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import unittest
from datetime import datetime, timezone
from pathlib import Path
from types import ModuleType

ROOT = Path(__file__).resolve().parents[3]
TOOLS_BIN = Path(os.environ.get("METRILARK_TOOLS_BIN", Path.home() / ".local/share/metrilark/bin"))
TOOL_PATH = f"{TOOLS_BIN}{os.pathsep}{os.environ.get('PATH', '')}"
HAS_SOPS = all(shutil.which(tool, path=TOOL_PATH) for tool in ("sops", "age-keygen"))
MOMENT = datetime(2026, 12, 17, 3, 4, 5, tzinfo=timezone.utc)
SHA = "0123456789abcdef0123456789abcdef01234567"
KEY_ID, SECRET = "test-key-id-0001", "test-secret-0001-not-real"
STAND_BUNDLE = (ROOT / "deploy/secrets/staging-local.enc.env").read_bytes()


def load(name: str, path: str) -> ModuleType:
    sys.dont_write_bytecode = True
    spec = importlib.util.spec_from_file_location(name, ROOT / path)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


EVIDENCE = load("release_evidence_under_test", "scripts/release_evidence.py")
CURL_STUB = """#!/bin/sh
config=""; previous=""
for argument in "$@"; do
  [ "$previous" = "-K" ] && config="$argument"
  [ "$previous" = "-T" ] && body="$argument"
  previous="$argument"
done
{ echo "ARGS $*"; echo "MODE $(python3 -I -c 'import os, sys; print(format(os.stat(sys.argv[1]).st_mode & 0o777, "o"))' "$config")";
  echo "CONFIG $(cat "$config")"; echo "MD5 $(openssl md5 -binary "$body" | base64)"; } >> "$CURL_LOG"
"""


def git(directory: Path, *arguments: str) -> str:
    return subprocess.run(["git", "-C", str(directory), *arguments], capture_output=True, text=True,
                          check=True).stdout.strip()


def repository(scratch: Path, files: dict[str, bytes]) -> tuple[Path, str]:
    root = scratch / "repo"
    root.mkdir()
    git(root, "init", "-q")
    iac = {"infra/a.tf": b"", "deploy/main.yml": b"", "deploy/secondary.yml": b"", "deploy/images/build.sh": b"",
           "deploy/secrets/manifest.toml": b"", ".sops.yaml": b""}
    for name, data in {**iac, **files}.items():
        (root / name).parent.mkdir(parents=True, exist_ok=True)
        (root / name).write_bytes(data)
    git(root, "add", "-f", ".")
    git(root, "-c", "user.name=t", "-c", "user.email=t@example.invalid", "commit", "-qm", "t", "--no-verify")
    return root, git(root, "rev-parse", "HEAD")


def sops_state() -> bytes:
    return json.dumps({"version": "ENC[AES256_GCM,data:x,type:int]", "resources": ["ENC[AES256_GCM,data:y]"],
                       "sops": {"mac": "ENC[AES256_GCM,data:m]", "age": []}}).encode()


class ContentTests(unittest.TestCase):
    def test_the_stand_bundle_is_a_sops_dotenv_and_plain_text_is_not(self) -> None:
        self.assertTrue(EVIDENCE.is_sops_dotenv(STAND_BUNDLE))
        self.assertFalse(EVIDENCE.is_sops_dotenv(b"control-pg-admin=open\nsops_mac=ENC[AES256_GCM,data:m]\n"))
        self.assertFalse(EVIDENCE.is_sops_dotenv(b"a=ENC[AES256_GCM,data:x]\n"))

    def test_an_open_state_is_refused(self) -> None:
        EVIDENCE.check_sops_json(sops_state())
        with self.assertRaisesRegex(EVIDENCE.EvidenceError, "not a SOPS file"):
            EVIDENCE.check_sops_json(b'{"version": 4, "resources": []}')
        half = json.loads(sops_state())
        half["resources"].append({"token": "open"})
        with self.assertRaisesRegex(EVIDENCE.EvidenceError, "open values at /resources/1/token"):
            EVIDENCE.check_sops_json(json.dumps(half).encode())

    def test_the_iac_snapshot_holds_the_code_and_nothing_open(self) -> None:
        snapshot = EVIDENCE.iac_snapshot(ROOT, "HEAD")
        self.assertEqual(snapshot, EVIDENCE.iac_snapshot(ROOT, "HEAD"))
        names = tarfile.open(fileobj=io.BytesIO(gzip.decompress(snapshot))).getnames()
        self.assertIn("infra/render.py", names)
        self.assertIn("deploy/secrets/manifest.toml", names)
        self.assertFalse([name for name in names if name.startswith(("deploy/local-staging", "crates/"))])

    def test_a_committed_state_or_env_file_stops_the_snapshot(self) -> None:
        for name in ("infra/envs/staging/terraform.tfstate", "infra/hosts/.env", "infra/x.tfvars"):
            with self.subTest(name=name), tempfile.TemporaryDirectory() as scratch:
                root, sha = repository(Path(scratch), {"infra/a.tf": b"", name: b"{}"})
                with self.assertRaisesRegex(EVIDENCE.EvidenceError, "would hold"):
                    EVIDENCE.iac_snapshot(root, sha)

    def test_release_objects_and_their_index(self) -> None:
        with tempfile.TemporaryDirectory() as scratch:
            root, sha = repository(Path(scratch), {"infra/a.tf": b"x", "deploy/secrets/staging.enc.env": STAND_BUNDLE})
            objects = EVIDENCE.release_objects(root, "staging", sha, sops_state(), MOMENT)
        prefix = f"sops/staging/releases/20261217T030405Z-{sha}/"
        self.assertEqual([key for key, _ in objects], [prefix + name for name in
                                                       ("bundle.enc.env", "iac.tar.gz", "state.sops.json", "index.json")])
        index = json.loads(objects[-1][1])
        self.assertEqual(index["objects"], {key.removeprefix(prefix): hashlib.sha256(data).hexdigest()
                                            for key, data in objects[:-1]})
        self.assertEqual(objects[0][1], STAND_BUNDLE)

    def test_a_release_without_a_sops_bundle_is_refused(self) -> None:
        for files, message in (({"infra/a.tf": b""}, "is not in"),
                               ({"deploy/secrets/staging.enc.env": b"a=b\n"}, "not a SOPS dotenv")):
            with self.subTest(message=message), tempfile.TemporaryDirectory() as scratch:
                root, sha = repository(Path(scratch), files)
                with self.assertRaisesRegex(EVIDENCE.EvidenceError, message):
                    EVIDENCE.release_objects(root, "staging", sha, sops_state(), MOMENT)


class BucketTests(unittest.TestCase):
    def put(self, objects: list[tuple[str, bytes]]) -> list[str]:
        with tempfile.TemporaryDirectory() as scratch:
            stub = Path(scratch) / "curl"
            stub.write_text(CURL_STUB)
            stub.chmod(0o700)
            log = Path(scratch) / "curl.log"
            saved = dict(os.environ)
            os.environ.update(PATH=f"{scratch}{os.pathsep}{saved['PATH']}", CURL_LOG=str(log))
            try:
                EVIDENCE.put_all(EVIDENCE.Bucket("http://127.0.0.1:3900", "evidence", "garage"), (KEY_ID, SECRET),
                                 objects)
            finally:
                os.environ.clear()
                os.environ.update(saved)
            return log.read_text().splitlines() if log.exists() else []

    def test_put_signs_with_keys_from_a_0600_file_and_sends_content_md5(self) -> None:
        data = b"ENC[state]"
        key = "sops/staging/state/20261217T030405Z.sops.json"
        lines = self.put([(key, data)])
        args = next(line for line in lines if line.startswith("ARGS "))
        self.assertIn(f"http://127.0.0.1:3900/evidence/{key}", args)
        self.assertIn("--aws-sigv4 aws:amz:garage:s3", args)
        self.assertNotIn(SECRET, args)
        self.assertIn("MODE 600", lines)
        self.assertIn(f'CONFIG user = "{KEY_ID}:{SECRET}"', lines)
        self.assertIn(f"MD5 {base64.b64encode(hashlib.md5(data).digest()).decode()}", lines)

    def test_a_key_outside_sops_is_refused_before_any_request(self) -> None:
        with self.assertRaisesRegex(EVIDENCE.EvidenceError, "refusing key"):
            self.put([("manifests/pg/x.json", b"{}")])

    def test_credentials_come_from_the_bundle_and_stay_plain_tokens(self) -> None:
        self.assertEqual(EVIDENCE.credentials({EVIDENCE.KEY_ID: KEY_ID, EVIDENCE.SECRET: SECRET}), (KEY_ID, SECRET))
        for broken in ({}, {EVIDENCE.KEY_ID: KEY_ID, EVIDENCE.SECRET: 'x"\nurl = "http://elsewhere'}):
            with self.subTest(broken=broken), self.assertRaises(EVIDENCE.EvidenceError):
                EVIDENCE.credentials(broken)


TOFU_STUB = """#!/bin/sh
# infra/tofu.sh <env> <command> -state=<file> ...: apply writes a state with
# an open value; broken-apply writes one and fails, as a partial apply does.
state="${3#-state=}"
case "$2" in
  apply) printf '{"version":4,"serial":%s,"resources":[{"token":"open-token-value"}]}' "${4:-1}" > "$state" ;;
  broken-apply) printf '{"version":4,"serial":9,"resources":[]}' > "$state"; exit 3 ;;
  show) cat "$3" >/dev/null ;;
esac
"""


@unittest.skipUnless(HAS_SOPS, "needs the pinned sops and age-keygen")
class StateTests(unittest.TestCase):
    def setUp(self) -> None:
        self.scratch = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.scratch)
        root = self.root = self.scratch / "repo"
        for name in ("infra/state.sh", "scripts/release_evidence.py", "scripts/release_secrets.py"):
            (root / name).parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(ROOT / name, root / name)
        (root / "infra/tofu.sh").write_text(TOFU_STUB)
        (root / "infra/tofu.sh").chmod(0o700)
        key = self.scratch / "age.key"
        subprocess.run(["age-keygen", "-o", str(key)], capture_output=True, check=True, env={"PATH": TOOL_PATH})
        self.recipient = next(line.split(": ")[1] for line in key.read_text().splitlines() if "public key" in line)
        self.write_values(self.recipient)
        (self.scratch / "bin").mkdir()
        (self.scratch / "bin/curl").write_text(CURL_STUB)
        (self.scratch / "bin/curl").chmod(0o700)
        (self.scratch / "tmp").mkdir()
        self.env = {"PATH": f"{self.scratch / 'bin'}{os.pathsep}{TOOL_PATH}", "HOME": str(self.scratch),
                    "SOPS_AGE_KEY_FILE": str(key), "METRILARK_STATE_DIR": str(self.scratch / "state"),
                    "TMPDIR": str(self.scratch / "tmp"), "CURL_LOG": str(self.scratch / "curl.log")}
        plain = self.scratch / "bundle.env"
        plain.write_text(f"{EVIDENCE.KEY_ID}={KEY_ID}\n{EVIDENCE.SECRET}={SECRET}\n")
        bundle = self.sops("encrypt", "--age", self.recipient, "--input-type", "dotenv", "--output-type", "dotenv",
                           str(plain))
        plain.unlink()
        (root / "deploy/secrets").mkdir(parents=True)
        (root / "deploy/secrets/staging.enc.env").write_bytes(bundle)

    def write_values(self, recipients: str) -> None:
        values = self.root / "infra/envs/staging/values.toml"
        values.parent.mkdir(parents=True, exist_ok=True)
        values.write_text(f'[age]\nrecipients = "{recipients}"\n[buckets]\nevidence = "evidence"\n'
                          '[s3]\nevidence_endpoint = "http://127.0.0.1:3900"\nevidence_region = "garage"\n')

    def sops(self, *arguments: str) -> bytes:
        return subprocess.run(["sops", *arguments], capture_output=True, check=True, env=self.env,
                              cwd=self.scratch).stdout

    def state(self, *arguments: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(["bash", str(self.root / "infra/state.sh"), "staging", *arguments], capture_output=True,
                              text=True, env=self.env, check=False, timeout=120)

    @property
    def encrypted(self) -> Path:
        return self.scratch / "state/staging.tfstate.sops.json"

    def puts(self) -> list[str]:
        log = self.scratch / "curl.log"
        return [line for line in log.read_text().splitlines() if line.startswith("ARGS ")] if log.exists() else []

    def assert_nothing_open(self) -> None:
        self.assertEqual(list((self.scratch / "tmp").iterdir()), [])
        stored = self.encrypted.read_bytes()
        self.assertNotIn(b"open-token-value", stored)
        EVIDENCE.check_sops_json(stored)

    def test_no_state_without_initial(self) -> None:
        result = self.state("plan")
        self.assertEqual(result.returncode, 2)
        self.assertIn("fetch the latest sops/staging/state/", result.stderr)
        self.assertEqual(list((self.scratch / "tmp").iterdir()), [])

    def test_a_changed_state_is_kept_encrypted_and_put_under_sops(self) -> None:
        self.assertEqual(self.state("apply", "--initial").returncode, 0)
        self.assert_nothing_open()
        self.assertIn(b"open-token-value", self.sops("decrypt", "--input-type", "json", "--output-type", "json",
                                                     str(self.encrypted)))
        self.assertRegex(self.puts()[0], r"/evidence/sops/staging/state/\d{8}T\d{6}Z\.sops\.json$")

    def test_an_unchanged_state_is_neither_rewritten_nor_put(self) -> None:
        self.state("apply", "--initial")
        before = self.encrypted.read_bytes()
        self.assertEqual(self.state("show").returncode, 0)
        self.assertEqual(self.encrypted.read_bytes(), before)
        self.assertEqual(len(self.puts()), 1)

    def test_a_failed_command_that_changed_the_state_keeps_it(self) -> None:
        self.state("apply", "--initial")
        result = self.state("broken-apply")
        self.assertEqual(result.returncode, 3)
        self.assertIn(b'"serial": 9', self.sops("decrypt", "--input-type", "json", "--output-type", "json",
                                                str(self.encrypted)))
        self.assertEqual(len(self.puts()), 2)
        self.assert_nothing_open()

    def test_placeholder_recipients_keep_nothing(self) -> None:
        self.write_values("age1placeholder-staging-recipient-k1")
        result = self.state("apply", "--initial")
        self.assertEqual(result.returncode, 2)
        self.assertIn("no SOPS recipients", result.stderr)
        self.assertFalse(self.encrypted.exists())
        self.assertEqual(list((self.scratch / "tmp").iterdir()), [])

    def test_initial_over_an_existing_state_is_refused(self) -> None:
        self.state("apply", "--initial")
        self.assertIn("--initial, but", self.state("apply", "--initial").stderr)

    def test_the_state_never_lives_in_the_repository(self) -> None:
        self.env["METRILARK_STATE_DIR"] = str(self.root / "build")
        self.assertIn("inside the repository", self.state("path").stderr)


LIVE = {name: os.environ.get(f"METRILARK_LIVE_EVIDENCE_{name}", "") for name in
        ("ENDPOINT", "BUCKET", "REGION", "KEY_ID_FILE", "SECRET_FILE")}


@unittest.skipUnless(all(LIVE.values()) and HAS_SOPS,
                     "live: METRILARK_LIVE_EVIDENCE_{ENDPOINT,BUCKET,REGION,KEY_ID_FILE,SECRET_FILE} of the stand's Garage")
class LiveGarageTests(unittest.TestCase):
    """On the stand's Garage: the release objects appear byte for byte, and
    nothing under sops/ is an open state. The Compliance lock itself is
    checked on the real bucket in 6-01."""

    def curl(self, config: Path, url: str) -> bytes:
        return subprocess.run(["curl", "-fsS", "--max-time", "60", "-K", str(config), "--aws-sigv4",
                               f"aws:amz:{LIVE['REGION']}:s3", url], capture_output=True, check=True).stdout

    def test_release_objects_reach_sops_and_none_is_open(self) -> None:
        keys = (Path(LIVE["KEY_ID_FILE"]).read_text().strip(), Path(LIVE["SECRET_FILE"]).read_text().strip())
        bucket = EVIDENCE.Bucket(LIVE["ENDPOINT"].rstrip("/"), LIVE["BUCKET"], LIVE["REGION"])
        with tempfile.TemporaryDirectory() as scratch:
            key = Path(scratch) / "age.key"
            subprocess.run(["age-keygen", "-o", str(key)], capture_output=True, check=True, env={"PATH": TOOL_PATH})
            recipient = next(line.split(": ")[1] for line in key.read_text().splitlines() if "public key" in line)
            plain = Path(scratch) / "terraform.tfstate"
            plain.write_text('{"version": 4, "resources": [{"token": "open-token-value"}]}')
            state = subprocess.run(["sops", "--config", "/dev/null", "encrypt", "--age", recipient, "--input-type",
                                    "json", "--output-type", "json", str(plain)], capture_output=True, check=True,
                                   env={"PATH": TOOL_PATH}).stdout
            plain.unlink()
            root, sha = repository(Path(scratch), {"deploy/secrets/staging.enc.env": STAND_BUNDLE})
            objects = EVIDENCE.release_objects(root, "staging", sha, state, datetime.now(timezone.utc))
            EVIDENCE.put_all(bucket, keys, objects)
            config = Path(scratch) / "s3.curl"
            config.touch(mode=0o600)
            config.write_text(f'user = "{keys[0]}:{keys[1]}"\n')
            for object_key, data in objects:
                self.assertEqual(self.curl(config, f"{bucket.endpoint}/{bucket.name}/{object_key}"), data, object_key)
            listing = self.curl(config, f"{bucket.endpoint}/{bucket.name}?list-type=2&prefix=sops/").decode()
        stored = re.findall(r"<Key>([^<]+)</Key>", listing)
        self.assertTrue(set(key for key, _ in objects) <= set(stored))
        self.assertFalse([key for key in stored if EVIDENCE.OPEN_MEMBER.search(key)])
        self.assertNotIn(b"open-token-value", b"".join(data for _, data in objects))


if __name__ == "__main__":
    unittest.main()
