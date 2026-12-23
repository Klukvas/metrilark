"""The ClickHouse image guard of scripts/release.sh (4-11).

    python3 -I scripts/release_clickhouse_guard.py --wanted <ref> --container absent|present --running <ref>

A normal release must not change the ClickHouse server: its `data` step runs
`compose up --wait` on every data service before `migrate-clickhouse` and
while the workers still run, and `--rollback` has no data step, so it would not
bring an older image back. A version change goes through
docs/operations/runbooks/clickhouse-lts.md only.

Exit 0: the release may go on. Exit 1, the reason on stderr:
  - the running image differs from the release's (the full reference is
    compared, digest included; a different spelling of the same image
    passes when the image IDs are equal);
  - a ClickHouse container exists on main but its image cannot be read.
No container on main is a first install, which is allowed.
"""
from __future__ import annotations

import argparse
import sys

RUNBOOK = "docs/operations/runbooks/clickhouse-lts.md"


def valid_id(value: str) -> bool:
    return value.startswith("sha256:") and len(value) > len("sha256:")


def verdict(wanted: str, container: str, running: str, running_id: str = "", wanted_id: str = "") -> str | None:
    """None to go on, otherwise the refusal.

    The strings are compared first. When they differ, the same image under another spelling is told by its
    ID: the running container's `.Image` against `docker image inspect <wanted>` on main."""
    wanted, running = wanted.strip(), running.strip()
    running_id, wanted_id = running_id.strip(), wanted_id.strip()
    if not wanted:
        return "the release's ClickHouse image (images.clickhouse of values.toml) is empty"
    if container == "absent":
        return None
    if container != "present":
        return f"unknown container state {container!r}"
    if not running or running == "?":
        return (f"main has a ClickHouse container but its image cannot be read; refusing to release. "
                f"Check it by hand; a version change goes through {RUNBOOK} only")
    if running != wanted and valid_id(running_id) and running_id == wanted_id:
        return None
    if running != wanted:
        why = ("; the release's image is not on main or cannot be inspected there, so the IDs cannot be compared"
               if not valid_id(wanted_id) else "")
        return (f"the release changes the ClickHouse image: running {running}, release {wanted}. "
                f"A normal release does not change the server: use {RUNBOOK}, the only supported path"
                f"{why}")
    return None


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--wanted", required=True)
    parser.add_argument("--container", required=True, choices=("absent", "present"))
    parser.add_argument("--running", default="")
    parser.add_argument("--running-id", default="")
    parser.add_argument("--wanted-id", default="")
    args = parser.parse_args(argv)
    problem = verdict(args.wanted, args.container, args.running, args.running_id, args.wanted_id)
    if problem:
        print(f"release.sh: {problem}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
