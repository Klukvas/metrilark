"""Pure logic of the ClickHouse upgrade smoke (ticket 4-11): which images, how two snapshots compare.

No Docker and no network here, so tests/upgrade/upgrade_plan_test.py runs it offline.
"""
from __future__ import annotations

import re
from collections.abc import Mapping
from dataclasses import dataclass
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
# The compose file of the CI services is the one place this harness reads the
# current image from; the other pins (infra values, local stand, runners)
# are checked against each other elsewhere (journal_schema.py, images_test).
CURRENT_IMAGE_SOURCE = "docker-compose.dev.yml"
REPOSITORY = "clickhouse/clickhouse-server"
TARGET_VARIABLE = "METRILARK_CH_UPGRADE_TARGET"
TARGET_NOT_SET = "целевая версия не задана — проверен только перезапуск на текущей версии"
TARGET_EQUALS_CURRENT = "целевая версия совпадает с текущей — проверен только перезапуск на текущей версии"

COMPOSE_IMAGE = re.compile(
    r"^\s*image:\s*(" + re.escape(REPOSITORY) + r":[0-9][0-9.]*@sha256:[0-9a-f]{64})\s*$", re.M)
TAG = r"[0-9]+\.[0-9]+(?:\.[0-9]+){0,2}"
BARE_TAG = re.compile(TAG)
FULL_REFERENCE = re.compile(re.escape(REPOSITORY) + r":(" + TAG + r")(?:@sha256:[0-9a-f]{64})?")


@dataclass(frozen=True)
class Target:
    """The image the volume is started on after the current one."""
    image: str
    same_version: bool
    note: str | None  # printed when only a restart round trip is proven

    @property
    def tag(self) -> str:
        return image_tag(self.image)


def image_tag(image: str) -> str:
    match = FULL_REFERENCE.fullmatch(image)
    if match is None:
        raise ValueError(f"not a ClickHouse server image reference: {image!r}")
    return match.group(1)


def version_matches(image: str, reported: str) -> bool:
    """`SELECT version()` of a server started from `image` (tag 26.8 reports 26.8.x.y)."""
    tag = image_tag(image)
    return reported == tag or reported.startswith(tag + ".")


def current_image(compose_text: str) -> str:
    found = set(COMPOSE_IMAGE.findall(compose_text))
    if len(found) != 1:
        raise ValueError(f"{CURRENT_IMAGE_SOURCE}: expected exactly one distinct pinned {REPOSITORY} image, "
                         f"found {sorted(found)}")
    return found.pop()


def resolve_target(value: str | None, current: str) -> Target:
    """The target from the one variable. There is no default guess of a version."""
    if value is None or value == "":
        return Target(current, True, TARGET_NOT_SET)
    if BARE_TAG.fullmatch(value):
        image = f"{REPOSITORY}:{value}"
    elif FULL_REFERENCE.fullmatch(value):
        image = value
    else:
        raise ValueError(f"{TARGET_VARIABLE}={value!r}: expected a version tag such as 27.3 or a full "
                         f"{REPOSITORY}:<tag>[@sha256:<digest>] reference")
    if image_tag(image) == image_tag(current):
        return Target(image, True, TARGET_EQUALS_CURRENT)
    return Target(image, False, None)


# --- snapshots ------------------------------------------------------------------------

@dataclass(frozen=True)
class Snapshot:
    version: str
    schema: tuple[str, ...]          # one line per column and per table, sorted
    tables: Mapping[str, str]        # table -> "<rows>\t<content checksum>"
    queries: Mapping[str, str]       # report query name -> result
    detached_parts: int

    def as_dict(self) -> dict[str, object]:
        return {"version": self.version, "schema": list(self.schema), "tables": dict(self.tables),
                "queries": dict(self.queries), "detached_parts": self.detached_parts}


def compare(label: str, before: Snapshot, after: Snapshot) -> list[str]:
    """Everything that differs between two snapshots, each problem naming its table, query or line.

    `version` is not compared: it is expected to differ."""
    problems: list[str] = []
    problems += [f"{label}: schema line missing after: {line}" for line in sorted(set(before.schema) - set(after.schema))]
    problems += [f"{label}: schema line new after: {line}" for line in sorted(set(after.schema) - set(before.schema))]
    problems += [f"{label}: table {name} is missing after" for name in sorted(set(before.tables) - set(after.tables))]
    problems += [f"{label}: table {name} is new after" for name in sorted(set(after.tables) - set(before.tables))]
    for name in sorted(set(before.tables) & set(after.tables)):
        rows_before, _, sum_before = before.tables[name].partition("\t")
        rows_after, _, sum_after = after.tables[name].partition("\t")
        if rows_before != rows_after:
            problems.append(f"{label}: table {name} has {rows_after} rows after, {rows_before} before")
        elif sum_before != sum_after:
            problems.append(f"{label}: table {name} content checksum changed ({sum_before} -> {sum_after})")
    problems += [f"{label}: report query {name} is missing after" for name in sorted(set(before.queries) - set(after.queries))]
    for name in sorted(set(before.queries) & set(after.queries)):
        if before.queries[name] != after.queries[name]:
            problems.append(f"{label}: report query {name} returns {after.queries[name]!r} after, "
                            f"{before.queries[name]!r} before")
    problems += snapshot_problems(f"{label} (after)", after)
    problems += snapshot_problems(f"{label} (before)", before)
    return problems


def snapshot_problems(label: str, snapshot: Snapshot) -> list[str]:
    """Faults a snapshot has on its own, whatever it is compared to."""
    problems = []
    if not any(value.split("\t", 1)[0] != "0" for value in snapshot.tables.values()):
        problems.append(f"{label}: no table holds a row; the comparison would be vacuous")
    if snapshot.detached_parts:
        problems.append(f"{label}: {snapshot.detached_parts} detached parts in the database")
    return problems


def seed_problems(label: str, snapshot: Snapshot, seeded: tuple[str, ...], rows: int) -> list[str]:
    """After seeding, every seeded table holds exactly `rows` rows (unfiltered count), not only one of them."""
    problems = []
    for table in seeded:
        if table not in snapshot.tables:
            problems.append(f"{label}: seeded table {table} is missing from the snapshot")
            continue
        found = snapshot.tables[table].split("\t", 1)[0]
        if found != str(rows):
            problems.append(f"{label}: seeded table {table} holds {found} rows, expected exactly {rows}")
    return problems
