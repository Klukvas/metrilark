#!/usr/bin/env python3
"""CI step infra-secrets (4-09 S2, finding S-9): no secret leaks through infra/.

Rules, each with a negative case in scripts/ci/tests/infra_secrets_test.py:
  1. files: in infra/ and deploy/secrets/ every file that holds secrets by
     its name (*.env, *.enc.*, *.tfvars, *.key, *.pem, *.age, *.p12) is a
     SOPS file (dotenv with sops_version and sops_mac, or YAML/JSON with a
     `sops` section); keys, PEM and tfvars files are refused outright;
  2. strings: no line there looks like a key: an age secret key, a PEM
     private key, an AWS-style key id, a 64-character token that is not a
     hex digest, or a password/secret/token assigned a quoted literal;
  3. gitignore: OpenTofu state, plans and provider dirs are ignored, the
     provider lock files are not;
  4. manifest: deploy/secrets/manifest.toml is well-formed, operator-only
     secrets never reach a node, and every database login has its secret:
     the LOGIN roles of migrations/postgres and migrations/journal and the
     ClickHouse users of config/clickhouse/users.xml, minus NO_SECRET_LOGINS;
     a LOGIN role's secret is never `pending` (4-08 P4);
     the worker's file secrets of decisions.md (4-06 S20/S21) are there.

    python3 -I scripts/ci/infra_secrets.py
"""

from __future__ import annotations

import re
import subprocess
import sys
import tomllib
import xml.etree.ElementTree as ElementTree
from collections.abc import Iterable, Iterator
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SCANNED_DIRS = ("infra", "deploy/secrets")
MANIFEST = "deploy/secrets/manifest.toml"

SECRET_FILE_NAME = re.compile(r"(\.env$|\.enc\.|\.tfvars$|\.tfvars\.json$|\.key$|\.pem$|\.age$|\.p12$)")
NEVER_IN_REPO = re.compile(r"(\.tfvars$|\.tfvars\.json$|\.key$|\.pem$|\.age$|\.p12$)")

KEY_PATTERNS = (
    ("age secret key", re.compile(r"AGE-SECRET-KEY-")),
    ("PEM private key", re.compile(r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----")),
    ("AWS-style key id", re.compile(r"(?<![A-Z0-9])(?:AKIA|ASIA)[0-9A-Z]{16}(?![A-Z0-9])")),
)
TOKEN_64 = re.compile(r"(?<![A-Za-z0-9])[A-Za-z0-9]{64}(?![A-Za-z0-9])")
HEX_DIGEST = re.compile(r"[0-9a-f]{64}")
ASSIGNED_SECRET = re.compile(
    r"(?i)\b[\w-]*(?:password|passwd|secret|token|api_key|apikey|access_key)[\w-]*\s*[:=]\s*"
    r"([\"'])(?P<value>[^\"'\s]{8,})\1")
# SOPS ciphertext and its metadata are not plaintext keys.
SOPS_CIPHERTEXT = re.compile(r"ENC\[[^\]]*\]")

IGNORED_PATHS = ("infra/envs/staging/terraform.tfstate", "infra/envs/production/terraform.tfstate.backup",
                 "infra/probe/probe.tfplan", "infra/envs/staging/.terraform/providers/x",
                 "build/infra/plans/staging.json")
TRACKED_PATHS = ("infra/envs/staging/.terraform.lock.hcl",)

KINDS = frozenset({"password", "key", "s3-key-id", "s3-secret", "token", "age-recipient"})
SOURCES = frozenset({"generated", "issued"})
NODES = frozenset({"main", "secondary"})
SERVICES = frozenset({"api", "ingest", "worker", "salt-rotator", "journal-guard", "control-pg", "journal-pg",
                      "clickhouse", "clickhouse-backup", "pgbackrest", "postgres-exporter-control",
                      "postgres-exporter-journal", "grafana", "caddy"})
HASH_SERVICES = frozenset({"clickhouse"})
FIELDS = frozenset({"name", "kind", "role", "source", "nodes", "services", "hash_for", "operator_only",
                    "pending", "ref"})
NAME = re.compile(r"[a-z][a-z0-9-]{1,47}")
ROLE = re.compile(r"(control|journal|clickhouse):[a-z_]+")
# LOGIN roles that deliberately have no deployed secret, with the reason.
NO_SECRET_LOGINS = {
    "control:cp_readonly": "read-only SELECT role, no deployed consumer yet (4-09 plan)",
    "clickhouse:default": "disabled default user, no password and no network",
}
# decisions.md (4-06 S20/S21 pre-prod check): the worker reads these from files.
WORKER_FILE_SECRETS = ("control-pg-cp-deletion-runner", "clickhouse-maint", "s3-exports-access-key-id",
                       "s3-exports-secret-key", "s3-evidence-access-key-id", "s3-evidence-secret-key")


def relative(root: Path, path: Path) -> str:
    return path.relative_to(root).as_posix()


def scanned_files(root: Path) -> Iterator[Path]:
    for directory in SCANNED_DIRS:
        base = root / directory
        if base.is_dir():
            yield from sorted(path for path in base.rglob("*")
                              if path.is_file() and ".terraform" not in path.parts)


def is_sops_file(path: Path, text: str) -> bool:
    if path.suffix in (".yaml", ".yml"):
        return re.search(r"^sops:\s*$", text, re.M) is not None
    if path.suffix == ".json":
        return '"sops"' in text and '"mac"' in text
    lines = text.splitlines()
    return any(line.startswith("sops_version=") for line in lines) and \
        any(line.startswith("sops_mac=ENC[") for line in lines)


def check_secret_files(root: Path) -> list[str]:
    problems = []
    for path in scanned_files(root):
        if not SECRET_FILE_NAME.search(path.name):
            continue
        name = relative(root, path)
        if NEVER_IN_REPO.search(path.name):
            problems.append(f"{name}: key, certificate or tfvars files never live in the repository")
            continue
        text = path.read_text(errors="replace")
        if not is_sops_file(path, text):
            problems.append(f"{name}: a secrets file without SOPS metadata")
    return problems


def plaintext_lines(text: str) -> Iterator[tuple[int, str]]:
    for number, line in enumerate(text.splitlines(), 1):
        if line.startswith("sops_"):
            continue
        yield number, SOPS_CIPHERTEXT.sub("ENC[]", line)


def key_like(line: str) -> str | None:
    for label, pattern in KEY_PATTERNS:
        if pattern.search(line):
            return label
    for token in TOKEN_64.findall(line):
        if not HEX_DIGEST.fullmatch(token) and len(set(token)) > 1:
            return "64-character token"
    for match in ASSIGNED_SECRET.finditer(line):
        value = match.group("value")
        if not value.startswith("$") and "placeholder" not in value.lower():
            return "secret assigned a literal"
    return None


def check_key_strings(root: Path) -> list[str]:
    problems = []
    for path in scanned_files(root):
        try:
            text = path.read_text()
        except UnicodeDecodeError:
            problems.append(f"{relative(root, path)}: binary file in a scanned directory")
            continue
        for number, line in plaintext_lines(text):
            label = key_like(line)
            if label:
                problems.append(f"{relative(root, path)}:{number}: looks like a key ({label})")
    return problems


def check_gitignore(root: Path) -> list[str]:
    def ignored(paths: Iterable[str]) -> set[str]:
        result = subprocess.run(["git", "check-ignore", "--no-index", *paths], cwd=root,
                                capture_output=True, text=True, check=False)
        if result.returncode not in (0, 1):
            raise RuntimeError(f"git check-ignore failed: {result.stderr.strip()}")
        return set(result.stdout.split())

    problems = [f".gitignore does not cover {path}" for path in IGNORED_PATHS
                if path not in ignored(IGNORED_PATHS)]
    problems += [f".gitignore hides {path}, which must be committed" for path in ignored(TRACKED_PATHS)]
    return problems


def entry_problems(entry: dict) -> list[str]:
    name = entry.get("name", "?")
    problems = [f"{name}: unknown field {field}" for field in sorted(set(entry) - FIELDS)]
    if not NAME.fullmatch(str(name)):
        problems.append(f"{name}: name is not kebab-case")
    if entry.get("kind") not in KINDS:
        problems.append(f"{name}: kind {entry.get('kind')!r} is not one of {sorted(KINDS)}")
    if entry.get("source") not in SOURCES:
        problems.append(f"{name}: source {entry.get('source')!r} is not one of {sorted(SOURCES)}")
    if "role" in entry and not ROLE.fullmatch(entry["role"]):
        problems.append(f"{name}: role {entry['role']!r} is not cluster:login")
    if not set(entry.get("hash_for", [])) <= HASH_SERVICES:
        problems.append(f"{name}: hash_for may name only {sorted(HASH_SERVICES)}")
    if not entry.get("ref"):
        problems.append(f"{name}: no ref")
    nodes, services = entry.get("nodes", []), entry.get("services", [])
    if entry.get("operator_only", False):
        if nodes or services:
            problems.append(f"{name}: operator-only secret written to a node or read by a service")
    else:
        if not nodes or not set(nodes) <= NODES:
            problems.append(f"{name}: nodes must be a non-empty subset of {sorted(NODES)}")
        if not services or not set(services) <= SERVICES:
            problems.append(f"{name}: services must be a non-empty subset of the known services")
    return problems


def login_roles(root: Path) -> set[str]:
    """LOGIN roles after all up migrations, as cluster:role."""
    statement = re.compile(r"\b(?:CREATE|ALTER)\s+ROLE\s+(\w+)\b([^;]*)", re.I)
    roles: set[str] = set()
    for cluster, directory in (("control", "migrations/postgres"), ("journal", "migrations/journal")):
        state: dict[str, bool] = {}
        for path in sorted((root / directory).glob("*.up.sql")):
            for role, attributes in statement.findall(path.read_text()):
                if re.search(r"\bNOLOGIN\b", attributes, re.I):
                    state[role] = False
                elif re.search(r"\bLOGIN\b", attributes, re.I):
                    state[role] = True
        roles |= {f"{cluster}:{role}" for role, login in state.items() if login}
    users = ElementTree.parse(root / "config/clickhouse/users.xml").getroot().find("users")
    if users is None:
        raise RuntimeError("config/clickhouse/users.xml has no <users>")
    roles |= {f"clickhouse:{user.tag}" for user in users}
    return roles


def check_manifest(root: Path, manifest: dict | None = None) -> list[str]:
    if manifest is None:
        manifest = tomllib.loads((root / MANIFEST).read_text())
    entries = manifest.get("secret", [])
    problems = [problem for entry in entries for problem in entry_problems(entry)]
    names = [entry.get("name") for entry in entries]
    problems += [f"{name}: listed twice" for name in sorted({n for n in names if names.count(n) > 1})]

    by_role = {entry["role"]: entry for entry in entries if "role" in entry}
    logins = login_roles(root)
    for role in sorted(logins - set(by_role) - set(NO_SECRET_LOGINS)):
        problems.append(f"{role}: a LOGIN role without a secret in {MANIFEST}")
    for role, entry in sorted(by_role.items()):
        if role not in logins and not entry.get("pending"):
            problems.append(f"{entry['name']}: role {role} is not a LOGIN role and no pending action is named")
        # 4-08 P4: release skips a pending secret, so a LOGIN marked pending
        # would deploy without the password its consumer needs.
        if role in logins and entry.get("pending"):
            problems.append(f"{entry['name']}: role {role} is a LOGIN role and must not stay pending")

    by_name = {entry.get("name"): entry for entry in entries}
    for name in WORKER_FILE_SECRETS:
        entry = by_name.get(name)
        if entry is None or "worker" not in entry.get("services", []):
            problems.append(f"{name}: the worker must read it from a file (decisions.md, 4-06 S20/S21)")
    return problems


def run(root: Path) -> list[str]:
    return [*check_secret_files(root), *check_key_strings(root), *check_gitignore(root), *check_manifest(root)]


def main() -> int:
    problems = run(ROOT)
    for problem in problems:
        print(f"infra-secrets: {problem}", file=sys.stderr)
    if problems:
        return 1
    entries = tomllib.loads((ROOT / MANIFEST).read_text())["secret"]
    print(f"infra-secrets: {len(list(scanned_files(ROOT)))} files clean, {len(entries)} manifest secrets, "
          "every LOGIN role covered")
    return 0


if __name__ == "__main__":
    sys.exit(main())
