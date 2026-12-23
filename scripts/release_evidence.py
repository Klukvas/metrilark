#!/usr/bin/env python3
"""The sops/ prefix of the evidence bucket (4-09 S15; ADR-0008 п. 7, D-7).

    sops decrypt … | release_evidence.py release --environment <env> --sha <sha> --state <file>
    sops decrypt … | release_evidence.py state --environment <env> --file <file>

`release` puts, under sops/<env>/releases/<UTC time>-<sha>/, the
environment's SOPS bundle as it is in git, a snapshot of the IaC at that
commit (git archive), the encrypted OpenTofu state and last index.json with
the sha256 of each. `state` puts one encrypted state under
sops/<env>/state/<UTC time>.sops.json; infra/state.sh calls it after a
command changed the state.

Nothing open leaves this machine: the bundle must be a SOPS dotenv, the
state a SOPS JSON whose every value is encrypted, and the snapshot may hold
no state and no plain env file. Stdin is the decrypted bundle, read only for
the evidence project's S3 keys; they go to curl --aws-sigv4 in a 0600
config file, never on an argv. The bucket keeps every object under the
Compliance lock for 400 days, so a key is written once, with Content-MD5.

--endpoint, --bucket and --region replace the values of the environment
(the stand's Garage in the live test).
"""
from __future__ import annotations

import argparse
import base64
import gzip
import hashlib
import importlib.util
import io
import json
import re
import subprocess
import sys
import tarfile
import tempfile
import tomllib
from collections.abc import Mapping, Sequence
from dataclasses import dataclass
from datetime import datetime, timezone
from pathlib import Path
from types import ModuleType

ROOT = Path(__file__).resolve().parents[1]
ENVIRONMENTS = ("staging", "production")
KEY_ID = "s3-evidence-access-key-id"
SECRET = "s3-evidence-secret-key"
# What a snapshot of the IaC holds: the code that builds the environment.
IAC_PATHS = ("infra", "deploy/main.yml", "deploy/secondary.yml", "deploy/images", "deploy/secrets/manifest.toml",
             ".sops.yaml")
OPEN_MEMBER = re.compile(r"(\.tfstate(\.backup)?|\.tfvars|(?<!\.enc)\.env|/secrets\.keys)$")
SHA = re.compile(r"[0-9a-f]{40}")
OBJECT_KEY = re.compile(r"sops/(staging|production)/(releases/[0-9TZ]{16}-[0-9a-f]{40}/[a-z.]+|state/[0-9TZ]{16}\.sops\.json)")
CREDENTIAL = re.compile(r"[A-Za-z0-9/+=_-]{8,128}")
SOPS_DOTENV_ENTRY = re.compile(r"(sops_[a-z0-9_]+=.*|[A-Za-z0-9_-]+=ENC\[AES256_GCM,.*\])")
TIMEOUT_S = 300


class EvidenceError(Exception):
    pass


def load_release_secrets() -> ModuleType:
    spec = importlib.util.spec_from_file_location("release_secrets", ROOT / "scripts/release_secrets.py")
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


RELEASE_SECRETS = load_release_secrets()


def stamp(moment: datetime) -> str:
    return moment.astimezone(timezone.utc).strftime("%Y%m%dT%H%M%SZ")


# --- what may leave the machine --------------------------------------------

def is_sops_dotenv(data: bytes) -> bool:
    lines = [line for line in data.decode(errors="replace").splitlines() if line.strip() and not line.startswith("#")]
    return (any(line.startswith("sops_mac=") for line in lines)
            and all(SOPS_DOTENV_ENTRY.fullmatch(line) for line in lines))


def open_values(node: object, path: str = "") -> list[str]:
    """Paths of the values SOPS left open; the sops metadata is its own."""
    if isinstance(node, dict):
        return [found for key, value in node.items() if not (path == "" and key == "sops")
                for found in open_values(value, f"{path}/{key}")]
    if isinstance(node, list):
        return [found for index, value in enumerate(node) for found in open_values(value, f"{path}/{index}")]
    # SOPS leaves null and the empty string as they are: they tell nothing.
    if node is None or isinstance(node, str) and (node == "" or node.startswith("ENC[")):
        return []
    return [path or "/"]


def check_sops_json(data: bytes) -> None:
    try:
        document = json.loads(data)
    except ValueError as error:
        raise EvidenceError(f"the state is not JSON: {error}") from error
    if not isinstance(document, dict) or not isinstance(document.get("sops"), dict) or "mac" not in document["sops"]:
        raise EvidenceError("the state is not a SOPS file: open state never leaves this machine")
    found = open_values(document)
    if found:
        raise EvidenceError(f"the state holds open values at {', '.join(found[:3])}")


def iac_snapshot(root: Path, sha: str) -> bytes:
    archive = subprocess.run(["git", "-C", str(root), "archive", "--format=tar", sha, "--", *IAC_PATHS],
                             capture_output=True, check=False, timeout=TIMEOUT_S)
    if archive.returncode:
        raise EvidenceError(f"git archive {sha}: {archive.stderr.decode(errors='replace').strip()}")
    with tarfile.open(fileobj=io.BytesIO(archive.stdout)) as tar:
        open_members = [member.name for member in tar.getmembers() if OPEN_MEMBER.search(member.name)]
    if open_members:
        raise EvidenceError(f"the IaC snapshot would hold {', '.join(open_members)}")
    return gzip.compress(archive.stdout, mtime=0)


def release_objects(root: Path, environment: str, sha: str, state: bytes, moment: datetime) -> list[tuple[str, bytes]]:
    if environment not in ENVIRONMENTS or not SHA.fullmatch(sha):
        raise EvidenceError("a release needs staging or production and a full git sha")
    # The bundle as the commit has it: what the release decrypts.
    bundle_path = f"deploy/secrets/{environment}.enc.env"
    shown = subprocess.run(["git", "-C", str(root), "show", f"{sha}:{bundle_path}"], capture_output=True,
                           check=False, timeout=TIMEOUT_S)
    if shown.returncode:
        raise EvidenceError(f"{bundle_path} is not in {sha}")
    bundle = shown.stdout
    if not is_sops_dotenv(bundle):
        raise EvidenceError(f"{bundle_path} is not a SOPS dotenv")
    check_sops_json(state)
    prefix = f"sops/{environment}/releases/{stamp(moment)}-{sha}/"
    objects = [("bundle.enc.env", bundle), ("iac.tar.gz", iac_snapshot(root, sha)), ("state.sops.json", state)]
    index = {"environment": environment, "sha": sha, "at": stamp(moment),
             "objects": {name: hashlib.sha256(data).hexdigest() for name, data in objects}}
    return [(prefix + name, data) for name, data in objects] + [
        (prefix + "index.json", (json.dumps(index, indent=2, sort_keys=True) + "\n").encode())]


def state_object(environment: str, state: bytes, moment: datetime) -> tuple[str, bytes]:
    if environment not in ENVIRONMENTS:
        raise EvidenceError("state of staging or production only")
    check_sops_json(state)
    return f"sops/{environment}/state/{stamp(moment)}.sops.json", state


# --- the bucket ------------------------------------------------------------

@dataclass(frozen=True)
class Bucket:
    endpoint: str
    name: str
    region: str


def bucket_of(environment: str, overrides: argparse.Namespace) -> Bucket:
    values = tomllib.loads((ROOT / f"infra/envs/{environment}/values.toml").read_text())
    endpoint = overrides.endpoint or values["s3"]["evidence_endpoint"]
    if not re.fullmatch(r"https?://[A-Za-z0-9.:-]+", endpoint):
        raise EvidenceError(f"unexpected endpoint {endpoint!r}")
    return Bucket(endpoint, overrides.bucket or values["buckets"]["evidence"],
                  overrides.region or values["s3"]["evidence_region"])


def credentials(decrypted: Mapping[str, str]) -> tuple[str, str]:
    pair = (decrypted.get(KEY_ID, ""), decrypted.get(SECRET, ""))
    if not all(CREDENTIAL.fullmatch(part) for part in pair):
        raise EvidenceError(f"the bundle needs {KEY_ID} and {SECRET}")
    return pair


def put_all(bucket: Bucket, keys: tuple[str, str], objects: Sequence[tuple[str, bytes]]) -> None:
    with tempfile.TemporaryDirectory(prefix="metrilark-evidence-") as scratch:
        config = Path(scratch) / "s3.curl"
        config.touch(mode=0o600)
        config.write_text(f'user = "{keys[0]}:{keys[1]}"\n')
        body = Path(scratch) / "body"
        for key, data in objects:
            if not OBJECT_KEY.fullmatch(key):
                raise EvidenceError(f"refusing key {key}")
            body.write_bytes(data)
            digest = base64.b64encode(hashlib.md5(data, usedforsecurity=False).digest()).decode()
            result = subprocess.run(
                ["curl", "-fsS", "--max-time", str(TIMEOUT_S), "-o", "/dev/null", "-K", str(config),
                 "--aws-sigv4", f"aws:amz:{bucket.region}:s3", "-H", f"Content-MD5: {digest}",
                 "-H", "Content-Type: application/octet-stream", "-T", str(body),
                 f"{bucket.endpoint}/{bucket.name}/{key}"],
                capture_output=True, check=False, timeout=TIMEOUT_S + 10)
            if result.returncode:
                raise EvidenceError(f"PUT {key} failed ({result.returncode}): "
                                    f"{result.stderr.decode(errors='replace').strip()[-200:]}")
            print(f"release_evidence: {bucket.name}/{key} sha256 {hashlib.sha256(data).hexdigest()}")


def main(argv: Sequence[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    release = commands.add_parser("release")
    release.add_argument("--sha", required=True)
    release.add_argument("--state", required=True, type=Path)
    state = commands.add_parser("state")
    state.add_argument("--file", required=True, type=Path)
    for command in (release, state):
        command.add_argument("--environment", required=True, choices=ENVIRONMENTS)
        command.add_argument("--endpoint")
        command.add_argument("--bucket")
        command.add_argument("--region")
    arguments = parser.parse_args(argv)
    moment = datetime.now(timezone.utc)
    try:
        if arguments.command == "release":
            objects = release_objects(ROOT, arguments.environment, arguments.sha, arguments.state.read_bytes(), moment)
        else:
            objects = [state_object(arguments.environment, arguments.file.read_bytes(), moment)]
        decrypted = RELEASE_SECRETS.parse_dotenv(sys.stdin.read())
        put_all(bucket_of(arguments.environment, arguments), credentials(decrypted), objects)
    except (EvidenceError, RELEASE_SECRETS.SecretsError, OSError, KeyError, subprocess.SubprocessError) as error:
        print(f"release_evidence: {type(error).__name__}: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
