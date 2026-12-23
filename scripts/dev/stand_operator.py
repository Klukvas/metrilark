#!/usr/bin/env python3
"""Reader and superuser access to the local staging stand for its operator (ticket 4-14 S7).

    python3 -I stand_operator.py write --services-file DIR/services.env

Writes DIR/operator.env (0600, beside secrets/, never inside it) and prints
its path; `scripts/dev/staging-up.sh operator-env` calls it. Restore drills
(4-07) and runbooks (4-08) source it:

    set -a; . "$(scripts/dev/staging-up.sh operator-env --state-dir DIR)"; set +a

It holds what no service of the stand may have (finding B2-5): the ClickHouse
admin login `metrilark`, the control-plane superuser over loopback TCP, and
the journal superuser, reached through its socket inside the container:

    COMPOSE_PROFILES="$METRILARK_OPERATOR_COMPOSE_PROFILES" docker compose \\
      -p "$METRILARK_OPERATOR_COMPOSE_PROJECT" -f "$METRILARK_OPERATOR_COMPOSE_FILE" \\
      -f "$METRILARK_OPERATOR_COMPOSE_JOURNAL_FILE" --env-file "$METRILARK_OPERATOR_COMPOSE_ENV_FILE" \\
      exec journal-pg psql -U postgres -d metrilark_journal

For routine readback use METRILARK_OPERATOR_JOURNAL_READER_{HOST,PORT,
STANDBY_PORT,DATABASE,USER,PASSWORD}. The journal only admits the caller
from the single STAND_JOURNAL_OPERATOR_IPV4 configured at stand creation.

The journal file and the profiles (`journal` for `up --journal full`) are
the stand's own (4-14 S6), as staging-up.sh uses them.

Every name starts with METRILARK_OPERATOR_, which stand_services.py never
passes to a process, so an operator shell that sourced the file can still
run `staging-up.sh start`. Container ports change on every `start`: write
the file again after it.
"""
from __future__ import annotations

import argparse
import importlib.util
import os
import re
import shlex
import sys
from collections.abc import Mapping
from pathlib import Path
from types import ModuleType

FILE_NAME = "operator.env"
PREFIX = "METRILARK_OPERATOR_"
NAME = re.compile(r"METRILARK_OPERATOR_[A-Z0-9_]+")
SUPERUSER = "postgres"
CLICKHOUSE_ADMIN = "metrilark"
# Operator secret file -> the variable that carries its value.
SECRETS = {
    "control-pg-admin": "CONTROL_PG_PASSWORD",
    "journal-admin": "JOURNAL_PG_PASSWORD",
    "journal-operator": "JOURNAL_READER_PASSWORD",
    "clickhouse-admin": "CLICKHOUSE_PASSWORD",
}


def load_services() -> ModuleType:
    """The instance live_stack.py shares, if loaded."""
    name = "metrilark_stand_services"
    if name not in sys.modules:
        spec = importlib.util.spec_from_file_location(name, Path(__file__).with_name("stand_services.py"))
        if spec is None or spec.loader is None:
            raise RuntimeError("Cannot load stand_services.py next to stand_operator.py")
        module = importlib.util.module_from_spec(spec)
        sys.modules[name] = module
        try:
            spec.loader.exec_module(module)
        except BaseException:
            del sys.modules[name]
            raise
    return sys.modules[name]


def operator_values(services: Mapping[str, str], stand: ModuleType) -> dict[str, str]:
    state_dir = Path(services["STAND_STATE_DIR"])
    secrets_dir = Path(services["STAND_SECRETS_DIR"])
    values = {
        "STAND_ID": services["STAND_ID"],
        "COMPOSE_PROJECT": services["STAND_PROJECT"],
        "COMPOSE_FILE": str(stand.compose_files(services)[0]),
        "COMPOSE_JOURNAL_FILE": str(stand.compose_files(services)[1]),
        "COMPOSE_PROFILES": ",".join(stand.compose_profiles(services)),
        "COMPOSE_ENV_FILE": str(state_dir / "compose.env"),
        "CONTROL_PG_HOST": "127.0.0.1",
        "CONTROL_PG_PORT": services["STAND_CONTROL_PG_PORT"],
        "CONTROL_PG_USER": SUPERUSER,
        "CONTROL_PG_DATABASE": stand.CONTROL_DATABASE,
        "JOURNAL_PG_SERVICE": "journal-pg",
        "JOURNAL_PG_STANDBY_SERVICE": "journal-pg-standby",
        "JOURNAL_PG_USER": SUPERUSER,
        "JOURNAL_PG_DATABASE": stand.JOURNAL_DATABASE,
        "CLICKHOUSE_URL": f"http://127.0.0.1:{services['STAND_CLICKHOUSE_PORT']}",
        "CLICKHOUSE_USER": CLICKHOUSE_ADMIN,
        "CLICKHOUSE_DATABASE": stand.CLICKHOUSE_DATABASE,
        # A hint only: nothing reads this name. For a stand whose object store keeps no versions, the operator
        # must export METRILARK__RESTORE_VERIFY__SINGLE_VERSION_STAND=true themselves before `restore verify`
        # (staging and production reject that key). scripts/ci/restore_drill_session.py sets it in its own
        # CLI environment; a hand-run runbook does not.
        "RESTORE_VERIFY_SINGLE_VERSION_STAND": "true",
    }
    # Stands created before S16 have neither this setting nor a reader login.
    reader = "STAND_JOURNAL_OPERATOR_IPV4" in services
    if reader:
        values.update({
            "JOURNAL_READER_HOST": "127.0.0.1",
            "JOURNAL_READER_PORT": services["STAND_JOURNAL_PORT"],
            "JOURNAL_READER_STANDBY_PORT": services["STAND_JOURNAL_STANDBY_PORT"],
            "JOURNAL_READER_USER": "journal_operator",
            "JOURNAL_READER_DATABASE": stand.JOURNAL_DATABASE,
        })
    for secret, key in SECRETS.items():
        if secret == "journal-operator" and not reader:
            continue
        if secret not in stand.OPERATOR_SECRETS:
            raise RuntimeError(f"{secret} is not an operator secret of stand_services.py")
        value = (secrets_dir / secret).read_text()
        pattern = r"[0-9a-f]{64}" if secret == "journal-operator" else r"[0-9a-f]{32,128}"
        if not re.fullmatch(pattern, value):
            raise RuntimeError(f"{secret}: expected a generated hex secret")
        values[key] = value
    return {f"{PREFIX}{key}": value for key, value in values.items()}


def render(values: Mapping[str, str]) -> str:
    header = ("# Reader and superuser access to the local staging stand (4-14 S7): restore drills and\n"
              "# runbooks only. Never give it to a service. Written by staging-up.sh operator-env.\n")
    for key in values:
        if not NAME.fullmatch(key):
            raise RuntimeError(f"invalid operator key {key!r}")
    return header + "".join(f"{key}={shlex.quote(value)}\n" for key, value in values.items())


def parse(text: str) -> dict[str, str]:
    """The values of an operator.env, for the check that no process has them."""
    values = {}
    for line in text.splitlines():
        if not line or line.startswith("#"):
            continue
        key, separator, raw = line.partition("=")
        tokens = shlex.split(raw)
        if not separator or not NAME.fullmatch(key) or len(tokens) != 1:
            raise RuntimeError(f"invalid operator.env line for {key or '<empty>'}")
        values[key] = tokens[0]
    return values


def write(services: Mapping[str, str], stand: ModuleType) -> Path:
    state_dir = Path(services["STAND_STATE_DIR"])
    target = state_dir / FILE_NAME
    temporary = target.with_suffix(".tmp")
    temporary.unlink(missing_ok=True)
    with open(temporary, "x", opener=lambda name, flags: os.open(name, flags, 0o600)) as sink:
        sink.write(render(operator_values(services, stand)))
    temporary.replace(target)
    return target


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    command = commands.add_parser("write")
    command.add_argument("--services-file", required=True, type=Path)
    args = parser.parse_args(argv)
    try:
        stand = load_services()
        print(write(stand.read_services(args.services_file), stand))
    except (OSError, KeyError, RuntimeError) as error:
        print(f"stand_operator: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
