"""The control-pg guard of scripts/release.sh (5, release data step).

    python3 -I scripts/release_control_plane_guard.py --stage preflight|data --wanted-image <ref>
        --wanted-hash <hash> --wanted-major <n> --container absent|present
        [--running '<ref>|<image id>|<hash>'] [--wanted-id <image id>] [--pgdata-major <n>]
        [--wanted-compose-hash <hash>] [--running-compose-hash <hash>]
        [--backup-unit <state>] [--backup-processes <n>] [--restart-control-plane]

The `data` step recreates control-pg on main when Compose's hash of its
service changes (any field: the image, a content tag of infra/render.py
CONTENT_TAGGED; the label of its mounted configuration; memory, port,
environment, healthcheck, volumes) or when the image behind its tag changes.
That stops the control plane for about 30 s and api requests fail. Ingest stays
ready while it holds records loaded within the stale-if-error horizon (360 s,
ADR-0001 §13, addendum of 2026-12-21) and serves cached public identifiers;
backend keys past their 60 s and keys it does not hold get 503 on /v1/events
(not verified on the stand). It is accepted only when the operator says so.

Compose's hash (`compose.sh config --hash control-pg` of the new node
directory against the container's com.docker.compose.config-hash label) exists
only on main after ship-node: stage data requires it and refuses when it cannot
be read; stage preflight has the image, its ID and the configuration label
only, and says that the data step compares the rest.

Prints on stdout what happens to control-pg: `first-install`, `unchanged` or
`restart`, and exits 0. Exit 1, the reason on stderr, when:
  - the release would recreate control-pg and --restart-control-plane is not given;
  - with the flag, a pgBackRest copy runs on main (its systemd unit is active or
    a backup/pg_backup.sh process exists), or that cannot be read;
  - the PostgreSQL major of the PGDATA differs from the release's image, even
    with the flag: no release upgrades PGDATA;
  - control-pg exists on main but its image, labels or PGDATA cannot be read.
No control-pg container on main is a first install, which is allowed.
"""
from __future__ import annotations

import argparse
import re
import sys
from dataclasses import dataclass

FLAG = "--restart-control-plane"
RUNBOOK = "docs/operations/runbooks/release-rollback.md"
BACKLOG = "docs/backlog/stage-5.md"
BACKUP_UNIT = "metrilark-backup-pg.service"
# systemctl is-active of a oneshot unit: activating while it runs.
UNIT_RUNNING = frozenset({"active", "activating", "deactivating", "reloading", "refreshing"})
UNIT_IDLE = frozenset({"inactive", "failed"})
# docker inspect prints this for a label the container does not carry.
NO_VALUE = "<no value>"
EFFECT = ("the control plane stops for about 30 s: api requests fail; ingest stays ready on records it "
          "loaded within 360 s and serves cached public identifiers, but answers 503 on /v1/events to "
          "backend keys older than 60 s and to keys it does not hold (ADR-0001 §13; not verified on the stand)")
COMPOSE_HASH = re.compile(r"[0-9a-f]{64}")
PREFLIGHT_SCOPE = (f"the preflight compares control-pg's image and mounted configuration only; Compose's own "
                   f"hash of its service (memory, port, environment, healthcheck, volumes) is compared on main "
                   f"at the start of step data, which refuses any other change without {FLAG}")


@dataclass(frozen=True)
class Running:
    image: str
    image_id: str
    config_hash: str


def valid_id(value: str) -> bool:
    return re.fullmatch(r"sha256:[0-9a-f]{64}", value) is not None


def parse_running(text: str) -> Running | None:
    parts = text.strip().split("|")
    if len(parts) != 3 or not parts[0] or not valid_id(parts[1]):
        return None
    label = "" if parts[2] == NO_VALUE else parts[2]
    return Running(parts[0], parts[1], label)


def backup_problem(unit: str, processes: str) -> str | None:
    """None when no copy runs, otherwise why the restart must wait."""
    unit, processes = unit.strip(), processes.strip()
    if unit not in UNIT_RUNNING | UNIT_IDLE or not processes.isdigit():
        return (f"whether a pgBackRest copy runs on main cannot be read ({BACKUP_UNIT}: {unit or '?'}, "
                f"pg_backup.sh processes: {processes or '?'}); refusing to restart control-pg")
    if unit in UNIT_RUNNING or int(processes) > 0:
        return (f"a pgBackRest copy runs on main ({BACKUP_UNIT} {unit}, {processes} backup/pg_backup.sh "
                f"processes): restarting control-pg would kill it. Release after it is done")
    return None


def changes(running: Running, image: str, config_hash: str, wanted_id: str) -> list[str]:
    found = []
    if running.image != image:
        found.append(f"image {running.image} -> {image}")
    elif running.image_id != wanted_id:
        found.append(f"image {image}: the container runs {running.image_id}, the tag on main is now {wanted_id}")
    if running.config_hash != config_hash:
        found.append(f"configuration {running.config_hash or '(no label)'} -> {config_hash}")
    return found


def compose_change(args: argparse.Namespace) -> tuple[str | None, str | None]:
    """(the change of Compose's hash, refusal); stage preflight has no hash to compare."""
    if args.stage == "preflight":
        return None, None
    wanted, running = args.wanted_compose_hash.strip(), args.running_compose_hash.strip()
    if not (COMPOSE_HASH.fullmatch(wanted) and COMPOSE_HASH.fullmatch(running)):
        return None, (f"Compose's hash of control-pg cannot be read on main (node directory: {wanted or '?'}, "
                      f"container: {running or '?'}); refusing, the data step would decide blind")
    if wanted == running:
        return None, None
    return (f"its Compose service {running[:12]} -> {wanted[:12]} (memory, port, environment, healthcheck, "
            f"volumes, image or labels)"), None


def verdict(args: argparse.Namespace) -> tuple[str | None, str | None, str | None]:
    """(stdout word, announcement for stderr, refusal); a refusal leaves the word None."""
    if not (args.wanted_image.strip() and args.wanted_hash.strip() and args.wanted_major.strip().isdigit()):
        return None, None, "the release's control-pg image, configuration hash or PostgreSQL major is empty"
    if args.container == "absent":
        return "first-install", None, None
    running = parse_running(args.running)
    if running is None:
        return None, None, ("main has a control-pg container but its image or labels cannot be read; "
                            "refusing to release. Check it by hand")
    pgdata = args.pgdata_major.strip()
    if not pgdata.isdigit():
        return None, None, "main has a control-pg container but its PGDATA's PG_VERSION cannot be read; refusing"
    if pgdata != args.wanted_major.strip():
        return None, None, (f"control-pg's PGDATA is PostgreSQL {pgdata}, the release's image is PostgreSQL "
                            f"{args.wanted_major.strip()}: no release upgrades PGDATA (pg_upgrade or a dump and "
                            f"restore), and the procedure is not written yet ({BACKLOG}, «Мажорное обновление "
                            f"control-pg»). Refused even with {FLAG}")
    if running.image == args.wanted_image and not valid_id(args.wanted_id.strip()):
        return None, None, "the release's control-pg image cannot be inspected on main, so its ID cannot be compared"
    found = changes(running, args.wanted_image, args.wanted_hash, args.wanted_id.strip())
    compose, refusal = compose_change(args)
    if refusal:
        return None, None, refusal
    found += [compose] if compose else []
    if not found:
        return "unchanged", PREFLIGHT_SCOPE if args.stage == "preflight" else None, None
    what = "; ".join(found)
    if not args.restart_control_plane:
        return None, None, (f"the release recreates control-pg on main ({what}): {EFFECT}. "
                            f"To accept it, run again with {FLAG} ({RUNBOOK})")
    problem = backup_problem(args.backup_unit, args.backup_processes)
    if problem:
        return None, None, problem
    return "restart", f"control-pg on main restarts in step data ({what}): {EFFECT}", None


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--stage", required=True, choices=("preflight", "data"))
    parser.add_argument("--wanted-compose-hash", default="")
    parser.add_argument("--running-compose-hash", default="")
    parser.add_argument("--wanted-image", required=True)
    parser.add_argument("--wanted-hash", required=True)
    parser.add_argument("--wanted-major", required=True)
    parser.add_argument("--container", required=True, choices=("absent", "present"))
    parser.add_argument("--running", default="")
    parser.add_argument("--wanted-id", default="")
    parser.add_argument("--pgdata-major", default="")
    parser.add_argument("--backup-unit", default="")
    parser.add_argument("--backup-processes", default="")
    parser.add_argument(FLAG, dest="restart_control_plane", action="store_true")
    word, announcement, refusal = verdict(parser.parse_args(argv))
    if refusal:
        print(f"release.sh: {refusal}", file=sys.stderr)
        return 1
    if announcement:
        print(f"release.sh: {announcement}", file=sys.stderr)
    print(word)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
