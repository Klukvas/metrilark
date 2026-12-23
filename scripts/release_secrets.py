"""The secret files of one node, for scripts/release.sh (4-09 S14).

    sops -d … | python3 -I scripts/release_secrets.py tar --node main --render build/release/<env>
    cat generated.env issued.env placeholders | python3 -I scripts/release_secrets.py tar --node single --render releases/<sha>
    sops -d … | python3 -I scripts/release_secrets.py value <name>
    sops -d … | python3 -I scripts/release_secrets.py role-sql --cluster control|journal

`tar` reads the decrypted dotenv of deploy/secrets/<env>.enc.env on stdin and
writes to stdout a tar of the node's files for /etc/metrilark/secrets/: every
secret of deploy/secrets/manifest.toml listed for this node (never an
operator_only one), and, where the node's compose mounts it, ClickHouse's
clickhouse-password-hashes.xml with the SHA-256 of every password users.d
names (D-6), and pgbackrest-secrets.conf with pgBackRest's repository keys
and cipher passwords for control-pg's conf.d (S15b). Members are root's, 0400; host/apply.sh then hands each file to
its reader. A secret still `pending` an owner action may be absent; any
other absence fails. `value` prints one secret for a pipe (the migration
identities, which never reach a node's disk). `role-sql --cluster
control|journal` prints ALTER ROLE … PASSWORD with a SCRAM-SHA-256 verifier
for every login of that cluster the decrypted env holds: the migrations
create the logins without a password ("credentials are deployment"); the
servers get verifiers only.

`--node single` (stage 6, docs/plans/stage-6/single-host.md п. 5) is the
single host of scripts/deploy/host-deploy.sh: the manifest entries of node
main, the compose file <render>/single/compose.json (--render is the parent
directory of single/); a missing issued secret names the GitHub Environment
secret or variable that holds it.

Values are text, as dotenv holds; a value written `base64:<data>` is binary
(ingest-fingerprint's 32 random bytes) and is decoded. Plaintext exists only
in pipes and in this process's memory.
"""
from __future__ import annotations

import argparse
import base64
import binascii
import hashlib
import hmac
import io
import secrets
import json
import re
import sys
import tarfile
import tomllib
import xml.etree.ElementTree as ElementTree
from collections.abc import Mapping
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
MANIFEST = ROOT / "deploy/secrets/manifest.toml"
SECRETS_DIR = "/etc/metrilark/secrets/"
HASHES_FILE = "clickhouse-password-hashes.xml"
# pgBackRest's repository keys and cipher passwords (S15b): conf.d of
# control-pg, option name -> secret of the manifest.
PGBACKREST_FILE = "pgbackrest-secrets.conf"
PGBACKREST_OPTIONS = (
    ("repo1-s3-key", "s3-backup-access-key-id"),
    ("repo1-s3-key-secret", "s3-backup-secret-key"),
    ("repo1-cipher-pass", "pgbackrest-repo1-cipher"),
    ("repo2-s3-key", "s3-repo2-access-key-id"),
    ("repo2-s3-key-secret", "s3-repo2-secret-key"),
    ("repo2-cipher-pass", "pgbackrest-repo2-cipher"),
)
PLAIN_OPTION_VALUE = re.compile(r"[A-Za-z0-9._/:+=-]+")
USERS_D = "clickhouse/users.d/deployed.xml"
INCLUDE_NAME = re.compile(r"clickhouse_(?P<user>[a-z_]+)_password_sha256_hex")
BINARY_PREFIX = "base64:"
LOGIN = re.compile(r"[a-z_][a-z0-9_]{0,62}")
CLUSTERS = ("control", "journal")
SCRAM_ITERATIONS = 4096
SCRAM_SALT_BYTES = 16
FILE_MODE = 0o400
NODES = ("main", "secondary", "single")
# The render directory of a node and the manifest node whose entries it gets.
MANIFEST_NODE = {"main": "main", "secondary": "secondary", "single": "main"}
# Manifest name -> GitHub Environment name where upper case with `_` does not hold (single-host.md п. 5).
GITHUB_EXCEPTIONS = {
    "dns-acme-token": "HETZNER_DNS_TOKEN",
    "clickhouse-backup-age-recipient": "OWNER_RECOVERY_AGE_RECIPIENT",
}


class SecretsError(ValueError):
    """A release that cannot write the node's secrets as the manifest says."""


def parse_dotenv(text: str) -> dict[str, str]:
    values: dict[str, str] = {}
    for number, line in enumerate(text.splitlines(), 1):
        if not line.strip() or line.lstrip().startswith("#"):
            continue
        name, separator, value = line.partition("=")
        if not separator or not name:
            raise SecretsError(f"decrypted env line {number}: expected name=value")
        values[name] = value
    return values


def decode(name: str, text: str) -> bytes:
    if not text.startswith(BINARY_PREFIX):
        return text.encode()
    try:
        return base64.b64decode(text.removeprefix(BINARY_PREFIX), validate=True)
    except binascii.Error as error:
        raise SecretsError(f"{name}: not base64 after {BINARY_PREFIX}") from error


def load_manifest(path: Path = MANIFEST) -> list[dict]:
    return tomllib.loads(path.read_text())["secret"]


def node_entries(manifest: list[dict], node: str) -> list[dict]:
    listed = MANIFEST_NODE.get(node, node)
    return [entry for entry in manifest if listed in entry.get("nodes", []) and not entry.get("operator_only")]


def github_name(name: str) -> str:
    return GITHUB_EXCEPTIONS.get(name, name.upper().replace("-", "_"))


def absent(entry: dict, node: str) -> str:
    """Why a secret of the node is missing, and on the single host where to set it."""
    name = entry["name"]
    if node == "single" and entry.get("source") == "issued":
        return (f"{name}: listed for {node} but absent from issued.env; set {github_name(name)} in the GitHub "
                f"Environment `production` and run the release again")
    return f"{name}: listed for {node} but absent from the decrypted env"


def mounts(render: Path, node: str, file: str) -> bool:
    compose = json.loads((render / node / "compose.json").read_text())
    return any(f"{SECRETS_DIR}{file}" in str(volume)
               for service in compose.get("services", {}).values() for volume in service.get("volumes") or [])


def pgbackrest_conf(values: Mapping[str, str]) -> bytes:
    """conf.d/secrets.conf of control-pg; a value pgBackRest cannot hold
    as a plain option stops it, as scripts/backup/pgbackrest_conf.sh does."""
    lines = ["[global]"]
    for option, name in PGBACKREST_OPTIONS:
        value = values.get(name, "")
        if not PLAIN_OPTION_VALUE.fullmatch(value):
            raise SecretsError(f"{name}: missing or not a plain pgBackRest option value")
        lines.append(f"{option}={value}")
    return ("\n".join(lines) + "\n").encode()


def hash_users(render: Path, node: str) -> list[str]:
    """The ClickHouse users whose hash the node needs: none unless its compose
    mounts the hashes file, then every include users.d names."""
    if not mounts(render, node, HASHES_FILE):
        return []
    users = []
    for element in ElementTree.parse(render / node / USERS_D).iter("password_sha256_hex"):
        match = INCLUDE_NAME.fullmatch(element.get("incl", ""))
        if match is None:
            raise SecretsError(f"{USERS_D}: unexpected include {element.get('incl')!r}")
        users.append(match.group("user"))
    return users


def hashes_xml(users: list[str], manifest: list[dict], values: Mapping[str, str]) -> bytes:
    by_role = {entry.get("role"): entry["name"] for entry in manifest}
    root = ElementTree.Element("clickhouse")
    for user in users:
        name = by_role.get(f"clickhouse:{user}")
        if name is None or name not in values:
            raise SecretsError(f"ClickHouse user {user}: no password in the manifest and the decrypted env")
        element = ElementTree.SubElement(root, f"clickhouse_{user}_password_sha256_hex")
        element.text = hashlib.sha256(decode(name, values[name])).hexdigest()
    return ElementTree.tostring(root) + b"\n"


def node_files(manifest: list[dict], values: Mapping[str, str], node: str, users: list[str],
               pgbackrest: bool = False) -> dict[str, bytes]:
    files: dict[str, bytes] = {}
    for entry in node_entries(manifest, node):
        name = entry["name"]
        if name in values:
            files[name] = decode(name, values[name])
        elif not entry.get("pending"):
            raise SecretsError(absent(entry, node))
    if users:
        files[HASHES_FILE] = hashes_xml(users, manifest, values)
    if pgbackrest:
        files[PGBACKREST_FILE] = pgbackrest_conf(values)
    return files


def scram_verifier(password: str, salt: bytes | None = None) -> str:
    """PostgreSQL's SCRAM-SHA-256 verifier (RFC 5802/7677). Only printable
    ASCII is accepted, so SASLprep leaves the password unchanged."""
    if not password.isascii() or not password.isprintable():
        raise SecretsError("a database password must be printable ASCII")
    salt = salt if salt is not None else secrets.token_bytes(SCRAM_SALT_BYTES)
    salted = hashlib.pbkdf2_hmac("sha256", password.encode(), salt, SCRAM_ITERATIONS)
    client_key = hmac.digest(salted, b"Client Key", "sha256")
    stored_key = hashlib.sha256(client_key).digest()
    server_key = hmac.digest(salted, b"Server Key", "sha256")
    encode = lambda raw: base64.b64encode(raw).decode()  # noqa: E731
    return f"SCRAM-SHA-256${SCRAM_ITERATIONS}:{encode(salt)}${encode(stored_key)}:{encode(server_key)}"


def role_sql(manifest: list[dict], values: Mapping[str, str], cluster: str) -> str:
    statements = []
    for entry in manifest:
        owner, _, login = str(entry.get("role", "")).partition(":")
        if owner != cluster:
            continue
        if not LOGIN.fullmatch(login):
            raise SecretsError(f"{entry['name']}: unexpected login {login!r}")
        if entry["name"] not in values:
            if entry.get("pending"):
                continue
            raise SecretsError(f"{entry['name']}: the {cluster} login {login} has no password in the decrypted env")
        verifier = scram_verifier(values[entry["name"]])
        statements.append(f"ALTER ROLE {login} PASSWORD '{verifier}';")
    return "".join(f"{statement}\n" for statement in statements)


def tar_of(files: Mapping[str, bytes]) -> bytes:
    buffer = io.BytesIO()
    with tarfile.open(fileobj=buffer, mode="w", format=tarfile.PAX_FORMAT) as archive:
        for name, content in sorted(files.items()):
            member = tarfile.TarInfo(name)
            member.size, member.mode, member.uid, member.gid = len(content), FILE_MODE, 0, 0
            archive.addfile(member, io.BytesIO(content))
    return buffer.getvalue()


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    tar = commands.add_parser("tar")
    tar.add_argument("--node", required=True, choices=NODES)
    tar.add_argument("--render", required=True, type=Path,
                     help="build/release/<env> of this release; on the single host releases/<sha>, the parent of single/")
    commands.add_parser("value").add_argument("name")
    commands.add_parser("role-sql").add_argument("--cluster", required=True, choices=CLUSTERS)
    arguments = parser.parse_args(argv)
    manifest = load_manifest()
    try:
        values = parse_dotenv(sys.stdin.read())
        if arguments.command == "role-sql":
            sys.stdout.write(role_sql(manifest, values, arguments.cluster))
            return 0
        if arguments.command == "value":
            if arguments.name not in values:
                raise SecretsError(f"{arguments.name}: absent from the decrypted env")
            sys.stdout.buffer.write(decode(arguments.name, values[arguments.name]))
            return 0
        users = hash_users(arguments.render, arguments.node)
        pgbackrest = mounts(arguments.render, arguments.node, PGBACKREST_FILE)
        sys.stdout.buffer.write(tar_of(node_files(manifest, values, arguments.node, users, pgbackrest)))
    except SecretsError as error:
        print(f"release_secrets: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
