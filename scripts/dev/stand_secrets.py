#!/usr/bin/env python3
"""Secrets of the local staging stand (ticket 4-14), one owner-only file each.

    python3 -I stand_secrets.py generate --dir <state>/secrets
    python3 -I stand_secrets.py verify --dir <state>/secrets
    python3 -I stand_secrets.py roles --dir <state>/secrets --container <control-pg>
    python3 -I stand_secrets.py journal-role --dir <state>/secrets --container <journal-pg>

`generate` writes fresh local test values for every name of
deploy/local-staging/secrets.keys (directory 0700, files 0600, never
overwritten). `roles` sets the passwords of the control-plane service logins
through psql's stdin inside the container, so no value reaches an argv.
`journal-role` sends only a SCRAM verifier for journal_operator, over stdin.
Nothing here prints a value; processes receive paths, never contents.
"""
from __future__ import annotations

import argparse
import base64
import hashlib
import hmac
import os
import re
import secrets
import stat
import subprocess
import sys
import tempfile
import uuid
from dataclasses import dataclass
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
MANIFEST = ROOT / "deploy/local-staging/secrets.keys"
NAME = re.compile(r"[a-z][a-z0-9-]{1,47}")
KINDS = frozenset({"hex", "raw", "gk"})
# Control-plane logins of the stand's services and the secret of each
# (crates: api cp_api, ingest cp_ingest, worker cp_janitor/cp_collector/
# ledger_writer, salt-rotator salt_rotator). The migrations create the roles.
CONTROL_ROLES = {
    "cp_api": "control-pg-cp-api",
    "cp_ingest": "control-pg-cp-ingest",
    "cp_janitor": "control-pg-cp-janitor",
    "cp_collector": "control-pg-cp-collector",
    "ledger_writer": "control-pg-ledger-writer",
    "salt_rotator": "control-pg-salt-rotator",
    "cp_deletion_runner": "control-pg-cp-deletion-runner",
}
CONTROL_DATABASE = "metrilark"


@dataclass(frozen=True)
class Entry:
    name: str
    kind: str
    size: int


def parse_manifest(text: str) -> tuple[Entry, ...]:
    entries: list[Entry] = []
    for number, line in enumerate(text.splitlines(), 1):
        fields = line.split("#", 1)[0].split()
        if not fields:
            continue
        if len(fields) < 3:
            raise ValueError(f"secrets.keys:{number}: expected `name kind bytes`")
        name, kind, size = fields[0], fields[1], fields[2]
        if not NAME.fullmatch(name) or kind not in KINDS or not size.isdecimal():
            raise ValueError(f"secrets.keys:{number}: invalid entry {name!r}")
        if kind == "gk" and size != "12":
            raise ValueError(f"secrets.keys:{number}: a Garage key id has 12 random bytes")
        if not 16 <= int(size) <= 64 and kind != "gk":
            raise ValueError(f"secrets.keys:{number}: {name} must have 16..64 random bytes")
        if any(entry.name == name for entry in entries):
            raise ValueError(f"secrets.keys:{number}: duplicate {name}")
        entries.append(Entry(name, kind, int(size)))
    if not entries:
        raise ValueError("secrets.keys: no entries")
    return tuple(entries)


def load_manifest(path: Path = MANIFEST) -> tuple[Entry, ...]:
    return parse_manifest(path.read_text())


def fresh_value(entry: Entry) -> bytes:
    if entry.kind == "raw":
        return secrets.token_bytes(entry.size)
    if entry.kind == "gk":
        # Garage's own key id format: GK followed by 24 hex digits.
        return ("GK" + secrets.token_hex(entry.size)).encode()
    return secrets.token_hex(entry.size).encode()


def expected_length(entry: Entry) -> int:
    return {"raw": entry.size, "hex": 2 * entry.size, "gk": 2 + 2 * entry.size}[entry.kind]


def prepare_directory(directory: Path) -> None:
    directory.mkdir(mode=0o700, parents=False, exist_ok=True)
    if any(directory.iterdir()):
        raise RuntimeError(f"{directory} is not empty; secrets are never overwritten")
    os.chmod(directory, 0o700)


def write_secret(path: Path, value: bytes) -> None:
    descriptor = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(descriptor, "wb") as sink:
        sink.write(value)


def generate(directory: Path, entries: tuple[Entry, ...]) -> None:
    prepare_directory(directory)
    for entry in entries:
        write_secret(directory / entry.name, fresh_value(entry))


def verify(directory: Path, entries: tuple[Entry, ...]) -> None:
    """The directory holds exactly the manifest, owner-only, each of its length."""
    if stat.S_IMODE(directory.stat().st_mode) != 0o700:
        raise RuntimeError(f"{directory} must be 0700")
    present = {path.name for path in directory.iterdir()}
    wanted = {entry.name for entry in entries}
    if present != wanted:
        raise RuntimeError(f"secrets differ from the manifest: missing={sorted(wanted - present)} "
                           f"extra={sorted(present - wanted)}")
    for entry in entries:
        path = directory / entry.name
        if stat.S_IMODE(path.stat().st_mode) != 0o600:
            raise RuntimeError(f"{path} must be 0600")
        if len(path.read_bytes()) != expected_length(entry):
            raise RuntimeError(f"{path.name}: unexpected length")


def read_secret(directory: Path, name: str) -> str:
    return (directory / name).read_text()


def role_password_sql(directory: Path) -> str:
    statements = []
    for role, name in CONTROL_ROLES.items():
        value = read_secret(directory, name)
        if not re.fullmatch(r"[0-9a-f]{32,128}", value):
            raise RuntimeError(f"{name}: a control-plane password must be hex")
        statements.append(f"ALTER ROLE {role} PASSWORD '{value}';")
    return "\n".join(statements) + "\n"


def apply_role_passwords(directory: Path, container: str) -> None:
    if not re.fullmatch(r"[A-Za-z0-9_.-]+", container):
        raise RuntimeError(f"unexpected container name {container!r}")
    # Local socket inside the container (trust for the image's superuser);
    # log_statement=none keeps the statements out of the server log.
    result = subprocess.run(
        ["docker", "exec", "-i", container, "psql", "-X", "-q", "-U", "postgres",
         "-d", CONTROL_DATABASE, "-v", "ON_ERROR_STOP=1"],
        input=role_password_sql(directory), text=True, capture_output=True, timeout=60)
    if result.returncode:
        # psql echoes only the failing statement's position, never stdin; still keep it short.
        raise RuntimeError(f"control-plane role passwords failed: {result.stderr.strip()[:200]}")


def journal_verifier(directory: Path) -> str:
    return scram_verifier(read_secret(directory, "journal-operator"))


def scram_verifier(value: str) -> str:
    """PostgreSQL SCRAM-SHA-256 (RFC 7677). Hex passwords are already SASLprep-safe."""
    if not re.fullmatch(r"[0-9a-f]{64}", value):
        raise RuntimeError("expected 32 bytes as hex")
    salt = secrets.token_bytes(16)
    iterations = 4096
    salted = hashlib.pbkdf2_hmac("sha256", value.encode("ascii"), salt, iterations)
    stored = hashlib.sha256(hmac.digest(salted, b"Client Key", "sha256")).digest()
    server = hmac.digest(salted, b"Server Key", "sha256")

    def encode(raw: bytes) -> str:
        return base64.b64encode(raw).decode("ascii")

    return f"SCRAM-SHA-256${iterations}:{encode(salt)}${encode(stored)}:{encode(server)}"


def apply_journal_password(directory: Path, container: str) -> None:
    if not re.fullmatch(r"[A-Za-z0-9_.-]+", container):
        raise RuntimeError(f"unexpected container name {container!r}")
    # Post-migration only. No role activation or grants in the provisioning step.
    verifier = journal_verifier(directory)
    sql = ("BEGIN;\nSET LOCAL log_statement = 'none';\nSET LOCAL log_min_error_statement = 'panic';\n"
           "SET LOCAL log_min_duration_statement = -1;\nSET LOCAL synchronous_commit = 'on';\n"
           f"ALTER ROLE journal_operator PASSWORD '{verifier}';\nCOMMIT;\n")
    result = subprocess.run(
        ["docker", "exec", "-i", container, "psql", "-X", "-q", "-w", "-h", "/var/run/postgresql",
         "-U", "postgres", "-d", "metrilark_journal", "-v", "ON_ERROR_STOP=1"],
        input=sql, text=True, capture_output=True, timeout=60)
    if result.returncode:
        raise RuntimeError("journal_operator password setup failed")


def provision_probe(directory: Path, container: str, cli: Path, port: int) -> None:
    """Fresh local stand only. No operator password in any service or manifest."""
    if not re.fullmatch(r"[a-f0-9]{12,64}", container) or not 1 <= port <= 65535:
        raise RuntimeError("invalid stand database")
    target = directory / "probe-public-id"
    if target.exists():
        raise RuntimeError("stand probe already provisioned")

    def sql(statement: str) -> str:
        result = subprocess.run(
            ["docker", "exec", "-i", container, "psql", "-XqAt", "-U", "postgres",
             "-d", CONTROL_DATABASE, "-v", "ON_ERROR_STOP=1"], input=statement,
            text=True, capture_output=True, timeout=30)
        if result.returncode:
            raise RuntimeError("stand probe bootstrap failed")
        return result.stdout.strip()

    with tempfile.TemporaryDirectory(dir=directory) as tmp:
        password = Path(tmp) / "operator"
        value = secrets.token_hex(32)
        write_secret(password, value.encode("ascii"))
        verifier = scram_verifier(value)
        # Refuse to replace an existing password. Bound its lifetime even on SIGKILL.
        owner = sql(f"""BEGIN;
SET LOCAL log_statement = 'none';
SET LOCAL log_min_error_statement = 'panic';
SET LOCAL log_min_duration_statement = -1;
DO $$ BEGIN
 IF EXISTS (SELECT FROM pg_authid WHERE rolname='cp_operator_cli' AND rolpassword IS NOT NULL)
 THEN RAISE EXCEPTION 'operator already configured'; END IF;
 EXECUTE format('ALTER ROLE cp_operator_cli PASSWORD %L VALID UNTIL %L',
                '{verifier}', now() + interval '2 minutes');
END $$;
SET LOCAL ROLE cp_owner;
INSERT INTO public.user(email,email_canonical) VALUES ('slo@example.test','slo@example.test') RETURNING id;
COMMIT;
""")
        try:
            env = {k: v for k, v in os.environ.items() if not k.startswith(("METRILARK__", "METRILARK_OPERATOR_"))}
            env.update(METRILARK__OPERATOR_DB__HOST="127.0.0.1", METRILARK__OPERATOR_DB__PORT=str(port),
                       METRILARK__OPERATOR_DB__DATABASE=CONTROL_DATABASE,
                       METRILARK__OPERATOR_DB__PASSWORD_FILE=str(password))
            result = subprocess.run([str(cli), "org", "internal-create", "--owner", str(uuid.UUID(owner))],
                                    env=env, text=True, capture_output=True, timeout=60)
        finally:
            sql("ALTER ROLE cp_operator_cli PASSWORD NULL VALID UNTIL 'infinity';")
        match = re.search(r" public_id=(mlk_prod_pk_[0-9a-z]{33})$", result.stdout.strip())
        if result.returncode or not match:
            raise RuntimeError("internal probe creation failed")
        write_secret(target, (match.group(1) + "\n").encode("ascii"))


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    for name in ("generate", "verify", "roles", "journal-role"):
        command = commands.add_parser(name)
        command.add_argument("--dir", required=True, type=Path)
        command.add_argument("--manifest", type=Path, default=MANIFEST)
        if name in ("roles", "journal-role"):
            command.add_argument("--container", required=True)
    probe = commands.add_parser("probe")
    probe.add_argument("--dir", required=True, type=Path)
    probe.add_argument("--container", required=True)
    probe.add_argument("--cli", required=True, type=Path)
    probe.add_argument("--port", required=True, type=int)
    args = parser.parse_args(argv)
    try:
        if args.command == "probe":
            provision_probe(args.dir, args.container, args.cli, args.port)
            return 0
        entries = load_manifest(args.manifest)
        if args.command == "generate":
            generate(args.dir, entries)
            print(f"stand secrets: {len(entries)} generated in {args.dir}")
        elif args.command == "verify":
            verify(args.dir, entries)
        elif args.command == "journal-role":
            apply_journal_password(args.dir, args.container)
            print("stand secrets: journal_operator password set")
        else:
            apply_role_passwords(args.dir, args.container)
            print(f"stand secrets: {len(CONTROL_ROLES)} control-plane login passwords set")
    except (OSError, ValueError, RuntimeError, subprocess.SubprocessError) as error:
        print(f"stand_secrets: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
