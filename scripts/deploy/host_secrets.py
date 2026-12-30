"""Host-side files of a single-host release (stage 6, docs/plans/stage-6/single-host.md п. 5, п. 6).

    python3 -I host_secrets.py generate --store /etc/metrilark/store
    python3 -I host_secrets.py placeholders
    python3 -I host_secrets.py check-issued --store /etc/metrilark/store
    python3 -I host_secrets.py issued-names
    python3 -I host_secrets.py optional --store /etc/metrilark/store --secrets /etc/metrilark/secrets
    python3 -I host_secrets.py check-google --store /etc/metrilark/store --secrets /etc/metrilark/secrets
        --compose <single/compose.json>
    python3 -I host_secrets.py actor-config --kind readback|seed-sink --slot a|b
        --journal-root /srv/journal --incarnation <uuid> --database <name> --producer-uid <uid>

`generate` keeps every `source = "generated"` secret of node `main` and every
operator_only generated one in <store>/generated.env (root, 0600): values
already there are never changed, missing ones are added (64 hex digits; the
ingest fingerprint 32 random bytes written `base64:`), the file is replaced
through a temporary file and a rename. It prints the names it added on
stderr, never a value.

`placeholders` prints the dotenv of the secrets a single host keeps a
placeholder for (п. 5): `bounce-read-key` (the bounce provider is disabled and
never reads it) and the repo2 keys of pgBackRest (repo2 is detached). Their
values are fixed words, not secrets.

`check-issued` fails (exit 2) naming the GitHub secret or variable to set when
<store>/issued.env lacks a secret a third party issues. `issued-names` prints
those manifest names, one per line (the deploy gate holds the same list).

`optional` prints the dotenv of the issued secrets a release may lack
(OPTIONAL_ISSUED) and issued.env does not hold: the value already in the
secrets directory, else the fixed word. A delivered value stays because the
automatic rollback goes back to a release that may still need it.
`check-google` fails (exit 2) when compose.json switches the sign-in with
Google on and neither place holds its client secret: the API would not start.

`actor-config` prints the configuration of one slot actor (journal-readback or
seed-sink) for /etc/metrilark/slot_<x>/: the keys of
crates/ingestion/src/journal_readback/config.rs and of the seed sink's config.rs.

Plaintext exists only in this process, in pipes and in files 0600 root.
"""
from __future__ import annotations

import argparse
import base64
import json
import os
import re
import secrets
import sys
import tempfile
import tomllib
import uuid
from collections.abc import Mapping
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
MANIFEST = ROOT / "deploy/secrets/manifest.toml"
GENERATED_FILE = "generated.env"
ISSUED_FILE = "issued.env"
NODE = "main"
BINARY_PREFIX = "base64:"
# The one generated key that is binary (ADR-0005): 32 random bytes.
BINARY_SECRETS = frozenset({"ingest-fingerprint"})
RANDOM_BYTES = 32
FILE_MODE = 0o600
# Secrets of node main a single host does not obtain (п. 5): fixed words.
PLACEHOLDERS = {
    "bounce-read-key": "disabled",
    "s3-repo2-access-key-id": "unused-repo2-detached",
    "s3-repo2-secret-key": "unused-repo2-detached",
}
# Issued secrets a release may lack, and the word the reader's file holds then.
GOOGLE_SECRET = "google-oauth-client-secret"
OPTIONAL_ISSUED = {GOOGLE_SECRET: "disabled"}
GOOGLE_CLIENT_ID = "METRILARK__AUTH__GOOGLE__CLIENT_ID"
GOOGLE_OFF = "off"
# Manifest name -> GitHub Environment name, where the rule (upper case, `-` -> `_`) does not hold.
GITHUB_EXCEPTIONS = {
    "dns-acme-token": "DNS_ACME_TOKEN",
    "clickhouse-backup-age-recipient": "OWNER_RECOVERY_AGE_RECIPIENT",
}
NAME = re.compile(r"[a-z0-9]+(?:-[a-z0-9]+)*")
SLOTS = ("a", "b")
KINDS = ("readback", "seed-sink")
# The seed sink keeps at least 2 GiB free on the journal volume by itself; no override here.
DATABASE = re.compile(r"[a-z0-9_]+")


class HostSecretsError(ValueError):
    """The store or the request cannot be used as the release needs it."""


def load_manifest(path: Path = MANIFEST) -> list[dict]:
    return tomllib.loads(path.read_text())["secret"]


def generated_names(manifest: list[dict]) -> list[str]:
    """Generated secrets the single host keeps: node main's and the operator_only ones."""
    return [entry["name"] for entry in manifest if entry.get("source") == "generated"
            and (NODE in entry.get("nodes", []) or entry.get("operator_only"))]


def issued_names(manifest: list[dict]) -> list[str]:
    """Secrets of node main a third party issues, without the placeholders and the optional ones."""
    return [entry["name"] for entry in manifest if entry.get("source") == "issued"
            and NODE in entry.get("nodes", []) and not entry.get("operator_only")
            and entry["name"] not in PLACEHOLDERS and entry["name"] not in OPTIONAL_ISSUED]


def github_name(name: str) -> str:
    return GITHUB_EXCEPTIONS.get(name, name.upper().replace("-", "_"))


def parse_dotenv(text: str) -> dict[str, str]:
    values: dict[str, str] = {}
    for number, line in enumerate(text.splitlines(), 1):
        if not line.strip() or line.lstrip().startswith("#"):
            continue
        name, separator, value = line.partition("=")
        if not separator or not NAME.fullmatch(name):
            raise HostSecretsError(f"line {number}: expected <manifest-name>=<value>")
        if name in values:
            raise HostSecretsError(f"line {number}: {name} appears twice")
        values[name] = value
    return values


def fresh_value(name: str) -> str:
    if name in BINARY_SECRETS:
        return BINARY_PREFIX + base64.b64encode(secrets.token_bytes(RANDOM_BYTES)).decode()
    return secrets.token_hex(RANDOM_BYTES)


def completed(current: Mapping[str, str], names: list[str]) -> tuple[dict[str, str], list[str]]:
    """The store with every missing name added; existing values never change."""
    added = [name for name in names if name not in current]
    values = {**current, **{name: fresh_value(name) for name in added}}
    return values, added


def dotenv_text(values: Mapping[str, str]) -> str:
    return "".join(f"{name}={value}\n" for name, value in sorted(values.items()))


def write_private(path: Path, text: str) -> None:
    """0600 through a temporary file in the same directory and a rename."""
    descriptor, temporary = tempfile.mkstemp(prefix=f".{path.name}.", dir=path.parent)
    try:
        os.fchmod(descriptor, FILE_MODE)
        with os.fdopen(descriptor, "w") as handle:
            handle.write(text)
            handle.flush()
            os.fsync(handle.fileno())
        os.replace(temporary, path)
    except BaseException:
        Path(temporary).unlink(missing_ok=True)
        raise


def generate(store: Path, manifest: list[dict]) -> list[str]:
    path = store / GENERATED_FILE
    current = parse_dotenv(path.read_text()) if path.exists() else {}
    values, added = completed(current, generated_names(manifest))
    if added:
        write_private(path, dotenv_text(values))
    return added


def issued_values(store: Path) -> dict[str, str]:
    path = store / ISSUED_FILE
    return parse_dotenv(path.read_text()) if path.exists() else {}


def missing_issued(store: Path, manifest: list[dict]) -> list[str]:
    present = issued_values(store)
    return [name for name in issued_names(manifest) if not present.get(name)]


def delivered_value(secrets_dir: Path, name: str) -> str:
    """What an earlier release put into the reader's file; empty when there is none."""
    path = secrets_dir / name
    value = path.read_text() if path.exists() else ""
    if value and not value.isprintable():
        raise HostSecretsError(f"{path} is not one printable line")
    return value


def optional_values(store: Path, secrets_dir: Path) -> dict[str, str]:
    """The optional secrets issued.env does not hold: the delivered value, else the fixed word."""
    present = issued_values(store)
    return {name: delivered_value(secrets_dir, name) or word
            for name, word in OPTIONAL_ISSUED.items() if not present.get(name)}


def google_lacks_secret(store: Path, secrets_dir: Path, compose: Path) -> bool:
    try:
        client_id = json.loads(compose.read_text())["services"]["api"]["environment"][GOOGLE_CLIENT_ID]
    except (ValueError, KeyError, TypeError) as error:
        raise HostSecretsError(f"{compose} does not give the api service {GOOGLE_CLIENT_ID}") from error
    if client_id == GOOGLE_OFF:
        return False
    return optional_values(store, secrets_dir).get(GOOGLE_SECRET) == OPTIONAL_ISSUED[GOOGLE_SECRET]


def actor_config(kind: str, slot: str, journal_root: str, incarnation: str, database: str,
                 producer_uid: int) -> str:
    """One slot actor's file: absolute paths of the slot's own directory only."""
    if slot not in SLOTS or kind not in KINDS:
        raise HostSecretsError(f"unknown actor {kind} for slot {slot}")
    if not journal_root.startswith("/") or ".." in journal_root.split("/") or journal_root.endswith("/"):
        raise HostSecretsError(f"journal root {journal_root!r} is not a plain absolute path")
    slot_dir = f"{journal_root}/slot_{slot}"
    if kind == "seed-sink":
        if producer_uid <= 0:
            raise HostSecretsError("the producer uid must be a positive number")
        return f"# metrilark-seed-sink, slot {slot} (host-deploy)\nroot={slot_dir}/seeds\nproducer_uid={producer_uid}\n"
    try:
        node_incarnation = str(uuid.UUID(incarnation))
    except ValueError as error:
        raise HostSecretsError("the node incarnation is not a UUID") from error
    if not DATABASE.fullmatch(database):
        raise HostSecretsError(f"database {database!r} is not a plain name")
    return (f"# metrilark-journal-readback, slot {slot} (host-deploy)\n"
            f"pgdata={slot_dir}/pgdata\nnode_slot=slot_{slot}\nnode_incarnation={node_incarnation}\n"
            f"receipts_dir={slot_dir}/receipts\nsocket_dir={slot_dir}/run\ndatabase={database}\n")


def parser() -> argparse.ArgumentParser:
    root = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = root.add_subparsers(dest="command", required=True)
    commands.add_parser("generate").add_argument("--store", required=True, type=Path)
    commands.add_parser("placeholders")
    commands.add_parser("check-issued").add_argument("--store", required=True, type=Path)
    commands.add_parser("issued-names")
    optional = commands.add_parser("optional")
    google = commands.add_parser("check-google")
    google.add_argument("--compose", required=True, type=Path)
    for command in (optional, google):
        command.add_argument("--store", required=True, type=Path)
        command.add_argument("--secrets", required=True, type=Path)
    actor = commands.add_parser("actor-config")
    actor.add_argument("--kind", required=True, choices=KINDS)
    actor.add_argument("--slot", required=True, choices=SLOTS)
    actor.add_argument("--journal-root", required=True)
    actor.add_argument("--incarnation", default="")
    actor.add_argument("--database", default="")
    actor.add_argument("--producer-uid", type=int, default=0)
    return root


def run(arguments: argparse.Namespace, manifest: list[dict]) -> int:
    if arguments.command == "generate":
        added = generate(arguments.store, manifest)
        print(f"host_secrets: {len(added)} generated value(s) added: {' '.join(added) or 'none'}", file=sys.stderr)
    elif arguments.command == "placeholders":
        sys.stdout.write(dotenv_text(PLACEHOLDERS))
    elif arguments.command == "issued-names":
        sys.stdout.write("".join(f"{name}\n" for name in issued_names(manifest)))
    elif arguments.command == "optional":
        sys.stdout.write(dotenv_text(optional_values(arguments.store, arguments.secrets)))
    elif arguments.command == "check-google":
        if google_lacks_secret(arguments.store, arguments.secrets, arguments.compose):
            print(f"host_secrets: this release has a Google client id but the host has no {GOOGLE_SECRET} "
                  f"(GitHub: {github_name(GOOGLE_SECRET)}); set both secrets in the GitHub Environment "
                  "`production`, or neither, and release a new commit", file=sys.stderr)
            return 2
    elif arguments.command == "check-issued":
        missing = missing_issued(arguments.store, manifest)
        if missing:
            wanted = ", ".join(f"{name} (GitHub: {github_name(name)})" for name in missing)
            print(f"host_secrets: issued secrets missing from {arguments.store / ISSUED_FILE}: {wanted}; "
                  "set them in the GitHub Environment `production` and run the release again", file=sys.stderr)
            return 2
    else:
        sys.stdout.write(actor_config(arguments.kind, arguments.slot, arguments.journal_root,
                                      arguments.incarnation, arguments.database, arguments.producer_uid))
    return 0


def main(argv: list[str]) -> int:
    arguments = parser().parse_args(argv)
    try:
        return run(arguments, load_manifest())
    except (HostSecretsError, OSError) as error:
        print(f"host_secrets: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
