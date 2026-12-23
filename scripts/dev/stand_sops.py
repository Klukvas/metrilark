#!/usr/bin/env python3
"""The stand's secrets under SOPS/age (ticket 4-14 S5, decision D-11).

    python3 -I stand_sops.py init --recipient age1…    # .sops.yaml if absent, then the encrypted file
    python3 -I stand_sops.py load --dir <state>/secrets  # the owner's key -> one 0600 file per secret
    python3 -I stand_sops.py check                      # offline form of the committed file, no key
    python3 -I stand_sops.py roundtrip --work DIR       # staging-smoke: init + load on an ephemeral key

`init` encrypts fresh local test values (scripts/dev/stand_secrets.py, the
manifest deploy/local-staging/secrets.keys) for the stand's public age
recipient into deploy/secrets/staging-local.enc.env. `load` is
`staging-up.sh up --secrets sops`: it decrypts with the owner's key, taken
only from SOPS_AGE_KEY_FILE or ~/.config/sops/age/keys.txt, and writes the
same files as the `generated` mode. Plaintext exists only in pipes and in
this process's memory, never on disk, never printed. Values of `raw` kind are
base64 in the file, as dotenv holds text.
"""
from __future__ import annotations

import argparse
import base64
import binascii
import importlib.util
import os
import re
import subprocess
import sys
import tempfile
from collections.abc import Iterable, Mapping
from dataclasses import dataclass
from pathlib import Path
from types import ModuleType

ROOT = Path(__file__).resolve().parents[2]
CONFIG = ROOT / ".sops.yaml"
STAND_FILE = ROOT / "deploy/secrets/staging-local.enc.env"
VERSIONS = ROOT / "scripts/ci/versions.sh"
# The stand's rule names exactly its file, wherever sops is called from.
STAND_PATH_REGEX = r"(^|/)deploy/secrets/staging-local\.enc\.env$"
# Bech32 data characters; `age1pq1…` is the post-quantum (ML-KEM-768 + X25519) form.
RECIPIENT = re.compile(r"age1(?:pq1)?[qpzry9x8gf2tvdw0s3jn54khce6mua7l]{58,}")
ENCRYPTED = re.compile(r"ENC\[AES256_GCM,data:[A-Za-z0-9+/=]+,iv:[A-Za-z0-9+/=]+,tag:[A-Za-z0-9+/=]+,type:str\]")
AGE_RECIPIENT_KEY = re.compile(r"sops_age__list_[0-9]+__map_recipient")
# Key groups other than age would let someone else's key open the file.
FOREIGN_KEY_GROUP = re.compile(r"sops_(?!age__)[a-z_]+__list_[0-9]+__map_")
SOPS_TIMEOUT = 120
# Identity sources sops would also read; the stand uses only the key file.
OTHER_IDENTITY_VARIABLES = ("SOPS_AGE_KEY", "SOPS_AGE_KEY_CMD", "SOPS_AGE_SSH_PRIVATE_KEY_FILE",
                            "SOPS_AGE_SSH_PRIVATE_KEY_CMD")


@dataclass(frozen=True)
class Rule:
    path_regex: str
    recipients: tuple[str, ...]


def load_stand_secrets() -> ModuleType:
    name = "metrilark_stand_secrets"
    if name not in sys.modules:
        spec = importlib.util.spec_from_file_location(name, Path(__file__).with_name("stand_secrets.py"))
        if spec is None or spec.loader is None:
            raise RuntimeError("Cannot load stand_secrets.py next to stand_sops.py")
        module = importlib.util.module_from_spec(spec)
        sys.modules[name] = module
        try:
            spec.loader.exec_module(module)
        except BaseException:
            del sys.modules[name]
            raise
    return sys.modules[name]


def pinned_version(name: str, versions: Path = VERSIONS) -> str:
    match = re.search(rf'^{name}="([0-9.]+)"$', versions.read_text(), re.MULTILINE)
    if match is None:
        raise RuntimeError(f"{versions.name}: no {name}")
    return match.group(1)


def require_pinned(command: str, version_name: str) -> None:
    version = pinned_version(version_name)
    try:
        result = subprocess.run([command, "--version"], capture_output=True, text=True, timeout=30,
                                env={**os.environ, "SOPS_DISABLE_VERSION_CHECK": "1"}, check=False)
        have = (result.stdout.splitlines() or [""])[0]
    except OSError:
        have = ""
    if version not in have:
        raise RuntimeError(f"need {command} {version}, have {have or 'nothing'!r}; run scripts/ci/install-tools.sh "
                           "and put its directory (TOOLS_BIN of scripts/ci/versions.sh) first in PATH")


# ------------------------------------------------------------------ dotenv

def encode_dotenv(entries: Iterable, values: Mapping[str, bytes]) -> bytes:
    lines = []
    for entry in entries:
        value = values[entry.name]
        text = base64.b64encode(value).decode() if entry.kind == "raw" else value.decode("ascii")
        lines.append(f"{entry.name}={text}\n")
    return "".join(lines).encode()


def decode_value(entry, text: str, stand: ModuleType) -> bytes:
    if entry.kind == "raw":
        try:
            value = base64.b64decode(text, validate=True)
        except binascii.Error as error:
            raise ValueError(f"{entry.name}: not base64") from error
    else:
        value = text.encode("ascii")
        pattern = r"GK[0-9a-f]+" if entry.kind == "gk" else r"[0-9a-f]+"
        if not re.fullmatch(pattern, text):
            raise ValueError(f"{entry.name}: unexpected characters for kind {entry.kind}")
    if len(value) != stand.expected_length(entry):
        raise ValueError(f"{entry.name}: unexpected length")
    return value


def decode_dotenv(data: bytes, entries: tuple, stand: ModuleType) -> dict[str, bytes]:
    """Decrypted dotenv -> values; the names are exactly the manifest's."""
    by_name = {entry.name: entry for entry in entries}
    values: dict[str, bytes] = {}
    for number, line in enumerate(data.decode("ascii").splitlines(), 1):
        if not line or line.startswith("#"):
            continue
        name, separator, text = line.partition("=")
        if not separator or name not in by_name:
            raise ValueError(f"line {number}: {name!r} is not a manifest name")
        if name in values:
            raise ValueError(f"line {number}: duplicate {name}")
        values[name] = decode_value(by_name[name], text, stand)
    missing = sorted(set(by_name) - set(values))
    if missing:
        raise ValueError(f"missing from the file: {missing}")
    return values


# ------------------------------------------------------------- .sops.yaml

def render_config(recipient: str) -> str:
    return ("# SOPS creation rules (4-14 S5). The stand's file has its own age recipient,\n"
            "# a key pair of the owner's apart from staging and production (4-09).\n"
            "creation_rules:\n"
            f"  - path_regex: '{STAND_PATH_REGEX}'\n"
            f"    age: '{recipient}'\n")


def unquote(value: str) -> str:
    value = value.strip()
    if len(value) >= 2 and value[0] == value[-1] == "'":
        return value[1:-1].replace("''", "'")
    return value


def parse_config(text: str) -> tuple[Rule, ...]:
    """The subset of .sops.yaml this repository writes: rules of path_regex and age."""
    rules: list[dict[str, str]] = []
    started = False
    for number, raw in enumerate(text.splitlines(), 1):
        line = raw.split(" #", 1)[0].rstrip() if not raw.lstrip().startswith("#") else ""
        if not line:
            continue
        if line == "creation_rules:":
            started = True
            continue
        item = re.fullmatch(r"  (- |  )([a-z_]+): (.+)", line)
        if not started or item is None or (item.group(1) == "  " and not rules):
            raise ValueError(f".sops.yaml:{number}: unsupported line")
        if item.group(1) == "- ":
            rules.append({})
        key = item.group(2)
        if key in rules[-1] or key not in ("path_regex", "age"):
            raise ValueError(f".sops.yaml:{number}: unsupported or repeated key {key}")
        rules[-1][key] = unquote(item.group(3))
    parsed = []
    for rule in rules:
        if set(rule) != {"path_regex", "age"}:
            raise ValueError(".sops.yaml: every rule needs path_regex and age")
        recipients = tuple(part.strip() for part in rule["age"].split(","))
        parsed.append(Rule(rule["path_regex"], recipients))
    if not parsed:
        raise ValueError(".sops.yaml: no creation rules")
    return tuple(parsed)


def stand_rule(rules: tuple[Rule, ...]) -> Rule:
    matching = [rule for rule in rules if rule.path_regex == STAND_PATH_REGEX]
    if len(matching) != 1:
        raise ValueError(f".sops.yaml: expected one rule with path_regex {STAND_PATH_REGEX}")
    rule = matching[0]
    if len(rule.recipients) != 1 or not RECIPIENT.fullmatch(rule.recipients[0]):
        raise ValueError(".sops.yaml: the stand's rule names exactly one age recipient")
    return rule


# ------------------------------------------------------- encrypted file form

def file_fields(text: str) -> tuple[dict[str, str], dict[str, str]]:
    """Encrypted dotenv -> (secret values, sops metadata)."""
    values: dict[str, str] = {}
    metadata: dict[str, str] = {}
    for number, line in enumerate(text.splitlines(), 1):
        if not line or line.startswith("#"):
            continue
        name, separator, value = line.partition("=")
        if not separator:
            raise ValueError(f"line {number}: not NAME=value")
        target = metadata if name.startswith("sops_") else values
        if name in target:
            raise ValueError(f"line {number}: duplicate {name}")
        target[name] = value
    return values, metadata


def file_recipients(metadata: Mapping[str, str]) -> set[str]:
    return {value for name, value in metadata.items() if AGE_RECIPIENT_KEY.fullmatch(name)}


def check_text(text: str, rule: Rule, names: Iterable[str], others: Iterable[str]) -> None:
    """Names == manifest, every value encrypted, only the stand's recipient, used nowhere else."""
    values, metadata = file_fields(text)
    wanted = set(names)
    if set(values) != wanted:
        raise ValueError(f"names differ from the manifest: missing={sorted(wanted - set(values))} "
                         f"extra={sorted(set(values) - wanted)}")
    plain = sorted(name for name, value in values.items() if not ENCRYPTED.fullmatch(value))
    if plain:
        raise ValueError(f"not encrypted by sops: {plain}")
    if "sops_mac" not in metadata or not ENCRYPTED.fullmatch(metadata["sops_mac"]):
        raise ValueError("no encrypted sops_mac")
    foreign = sorted(name for name in metadata if FOREIGN_KEY_GROUP.match(name))
    if foreign:
        raise ValueError(f"key groups other than age: {foreign}")
    if file_recipients(metadata) != set(rule.recipients):
        raise ValueError("the file's age recipients differ from the stand's rule in .sops.yaml")
    shared = set(rule.recipients) & set(others)
    if shared:
        raise ValueError("the stand's recipient is also a recipient of another rule or file")


def other_recipients(rules: tuple[Rule, ...], secrets_dir: Path, own: Path) -> set[str]:
    recipients = {recipient for rule in rules if rule.path_regex != STAND_PATH_REGEX for recipient in rule.recipients}
    if secrets_dir.is_dir():
        for path in sorted(secrets_dir.iterdir()):
            if path.resolve() != own.resolve() and path.is_file() and ".enc." in path.name:
                recipients |= file_recipients(file_fields(path.read_text())[1])
    return recipients


def check(config: Path = CONFIG, file: Path = STAND_FILE, text: str | None = None) -> int:
    stand = load_stand_secrets()
    rules = parse_config(config.read_text())
    entries = stand.load_manifest()
    check_text(file.read_text() if text is None else text, stand_rule(rules),
               (entry.name for entry in entries), other_recipients(rules, file.parent, file))
    return len(entries)


# ------------------------------------------------------------------- sops

def run_sops(arguments: list[str], env: Mapping[str, str], stdin: bytes | None = None) -> bytes:
    result = subprocess.run(["sops", *arguments], input=stdin, capture_output=True, env=dict(env),
                            timeout=SOPS_TIMEOUT, check=False)
    if result.returncode:
        # sops reports keys and paths, never the plaintext; keep it short anyway.
        message = result.stderr.decode(errors="replace").strip().splitlines()
        verb = next((word for word in arguments if word in ("encrypt", "decrypt")), "call")
        raise RuntimeError(f"sops {verb} failed: {(message or ['no message'])[-1][:300]}")
    return result.stdout


def sops_env(base: Mapping[str, str], **overrides: str) -> dict[str, str]:
    env = {name: value for name, value in base.items() if name not in OTHER_IDENTITY_VARIABLES}
    env["SOPS_DISABLE_VERSION_CHECK"] = "1"
    env.update(overrides)
    return env


def owner_env(base: Mapping[str, str]) -> dict[str, str]:
    """sops reads SOPS_AGE_KEY_FILE and the keys.txt of XDG_CONFIG_HOME; pin the latter to ~/.config."""
    home = Path(base.get("HOME") or Path.home())
    env = sops_env(base, XDG_CONFIG_HOME=str(home / ".config"))
    if "SOPS_AGE_KEY_FILE" not in env and not (home / ".config/sops/age/keys.txt").is_file():
        raise RuntimeError("no age key: set SOPS_AGE_KEY_FILE or put it in ~/.config/sops/age/keys.txt")
    return env


def init(recipient: str, config: Path = CONFIG, output: Path = STAND_FILE,
         env: Mapping[str, str] | None = None) -> int:
    if not RECIPIENT.fullmatch(recipient):
        raise ValueError("expected a public age recipient (age1… or age1pq1…)")
    if output.exists():
        raise RuntimeError(f"{output} exists; remove it first to re-encrypt with fresh values")
    if config.exists():
        if stand_rule(parse_config(config.read_text())).recipients != (recipient,):
            raise RuntimeError(f"{config} names another recipient for the stand; edit it first")
    else:
        config.write_text(render_config(recipient))
    stand = load_stand_secrets()
    entries = stand.load_manifest()
    plaintext = encode_dotenv(entries, {entry.name: stand.fresh_value(entry) for entry in entries})
    encrypted = run_sops(["--config", str(config), "encrypt", "--filename-override", str(output),
                          "--input-type", "dotenv", "--output-type", "dotenv", "/dev/stdin"],
                         sops_env(os.environ if env is None else env), stdin=plaintext).decode()
    check(config, output, text=encrypted)
    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile("w", dir=output.parent, prefix=".enc-", delete=False) as sink:
        sink.write(encrypted)
    os.chmod(sink.name, 0o644)
    os.replace(sink.name, output)
    return len(entries)


def load(directory: Path, file: Path = STAND_FILE, env: Mapping[str, str] | None = None) -> int:
    stand = load_stand_secrets()
    entries = stand.load_manifest()
    if not file.is_file():
        raise RuntimeError(f"{file} does not exist; the owner creates it with staging-up.sh secrets-init")
    plaintext = run_sops(["decrypt", "--input-type", "dotenv", "--output-type", "dotenv", str(file)],
                         owner_env(os.environ) if env is None else env)
    values = decode_dotenv(plaintext, entries, stand)
    stand.prepare_directory(directory)
    for entry in entries:
        stand.write_secret(directory / entry.name, values[entry.name])
    stand.verify(directory, entries)
    return len(entries)


def ephemeral_key(path: Path) -> str:
    require_pinned("age-keygen", "AGE_VERSION")
    subprocess.run(["age-keygen", "-pq", "-o", str(path)], capture_output=True, timeout=30, check=True)
    result = subprocess.run(["age-keygen", "-y", str(path)], capture_output=True, text=True, timeout=30, check=True)
    return result.stdout.strip()


def roundtrip(work: Path) -> int:
    """init and load of the owner's mode, on a key made here; a stranger's key opens nothing."""
    require_pinned("sops", "SOPS_VERSION")
    if not work.is_dir() or any(work.iterdir()):
        raise RuntimeError(f"{work} must be an empty directory")
    recipient = ephemeral_key(work / "age-key.txt")
    ephemeral_key(work / "stranger-key.txt")
    # No HOME, XDG or ssh key of the machine's user takes part.
    isolated = {"PATH": os.environ.get("PATH", ""), "HOME": str(work), "XDG_CONFIG_HOME": str(work / "xdg")}
    output = work / "deploy/secrets/staging-local.enc.env"
    output.parent.mkdir(parents=True)
    count = init(recipient, work / ".sops.yaml", output, isolated)
    try:
        load(work / "stranger-secrets", output, sops_env(isolated, SOPS_AGE_KEY_FILE=str(work / "stranger-key.txt")))
    except RuntimeError:
        pass
    else:
        raise RuntimeError("a key that is not the recipient decrypted the file")
    if (work / "stranger-secrets").exists():
        raise RuntimeError("a refused decryption left secrets behind")
    load(work / "secrets", output, sops_env(isolated, SOPS_AGE_KEY_FILE=str(work / "age-key.txt")))
    return count


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("init").add_argument("--recipient", required=True)
    commands.add_parser("load").add_argument("--dir", required=True, type=Path)
    commands.add_parser("check")
    commands.add_parser("roundtrip").add_argument("--work", required=True, type=Path)
    args = parser.parse_args(argv)
    try:
        if args.command == "init":
            require_pinned("sops", "SOPS_VERSION")
            count = init(args.recipient)
            print(f"stand sops: {count} fresh test values encrypted into {STAND_FILE.relative_to(ROOT)}")
        elif args.command == "load":
            require_pinned("sops", "SOPS_VERSION")
            count = load(args.dir)
            print(f"stand sops: {count} secrets decrypted into {args.dir}")
        elif args.command == "check":
            print(f"stand sops: {STAND_FILE.relative_to(ROOT)} holds {check()} encrypted secrets")
        else:
            count = roundtrip(args.work)
            print(f"stand sops: ephemeral age key round trip of {count} secrets passed")
    except (OSError, ValueError, RuntimeError, subprocess.SubprocessError) as error:
        print(f"stand_sops: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
