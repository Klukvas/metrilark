#!/usr/bin/env python3
"""Time zones whose date changes are on the 15-minute grid, and the allow-list.

ADR-0006 «Проверка» (decision 0-27): agg_15m needs one thing from a zone —
every UTC instant in 2020–2037 at which the local date changes is a multiple
of 15 minutes. Transitions inside one local date do not matter. The property
is checked against the tz data of all three runtimes that compute local dates:

* chrono-tz from Cargo.lock (ingestion, worker): the example
  `crates/ingestion/examples/tz_grid.rs`, release build;
* PostgreSQL 18.6: its system tzdata (`--with-system-tzdata`), read from the
  container's TZif files, and every transition found there cross-checked
  against what the server itself answers;
* ClickHouse 26.8: its embedded data, in 15-minute buckets — a bucket whose
  start and end fall on different local dates holds an off-grid date change.

The zones that pass in all three form the allow-list `config/timezones.allow`:
canonical names and aliases from `tzdata.zi` of the pinned `tzdata` package,
each alias mapped to its canonical zone. CI fails when the generated list
differs from the file; `--write` regenerates it. Each source has a control
that must be flagged (Monrovia kept −0:44:30 until 1972), so a broken reader
cannot pass.

Uses METRILARK__CLICKHOUSE__{URL,USER,PASSWORD} and the compose project of
scripts/ci.sh (control-pg). Usage: python -I scripts/ci/tzdata_offsets.py [--write]
"""
from __future__ import annotations

import base64
import difflib
import io
import json
import os
import re
import struct
import subprocess
import sys
import tarfile
import urllib.error
import urllib.parse
import urllib.request
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass
from datetime import datetime, timezone
from importlib import resources
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
ALLOW_LIST = ROOT / "config" / "timezones.allow"
COMPOSE = ["docker", "compose", "-f", str(ROOT / "docker-compose.dev.yml")]
START = int(datetime(2020, 1, 1, tzinfo=timezone.utc).timestamp())
END = int(datetime(2038, 1, 1, tzinfo=timezone.utc).timestamp())
CONTROL_ZONE = "Africa/Monrovia"
CONTROL_START = int(datetime(1960, 1, 1, tzinfo=timezone.utc).timestamp())
CONTROL_END = int(datetime(1974, 1, 1, tzinfo=timezone.utc).timestamp())
QUARTER_HOUR = 900
DAY = 86400
# tzdata's `factory` file: a placeholder for unconfigured systems, not a place.
NOT_A_PLACE = {"Factory"}
# Names go into SQL and into a space-separated file: refuse anything else.
ZONE_NAME = re.compile(r"[A-Za-z0-9_+\-]+(?:/[A-Za-z0-9_+\-]+)*")
VERSION_LINE = "#   "  # runtime versions in the header; not compared
SLIM_LIMIT = 5  # a few slim files are a quirk; more means the image changed

Transition = tuple[int, int, int]  # instant, offset before, offset after


@dataclass(frozen=True)
class Runtime:
    label: str
    names: frozenset[str]
    problems: dict[str, list[str]]  # zone -> off-grid date changes; [] passes


# ------------------------------------------------------------ the property

def date_change_problems(first_offset: int, changes: list[Transition], start: int, end: int) -> list[str]:
    """Off-grid UTC instants in [start, end) at which the local date changes.
    Within one offset the date changes at local midnights, 86400·k − offset,
    on the grid exactly when the offset is; at a transition it changes when
    the local dates just before and at the instant differ."""
    problems = []
    begin, offset = start, first_offset
    for stop, after in [(at, after) for at, _, after in changes] + [(end, None)]:
        # A midnight exactly at a transition is the transition's business.
        local = begin + offset
        has_midnight = (begin == start and local % DAY == 0) or (local // DAY + 1) * DAY - offset < stop
        if has_midnight and offset % QUARTER_HOUR:
            problems.append(f"midnight under offset {offset}s from {begin}")
        if after is not None:
            if (stop - 1 + offset) // DAY != (stop + after) // DAY and stop % QUARTER_HOUR:
                problems.append(f"date changes at transition {stop}")
            begin, offset = stop, after
    return problems


def property_controls() -> list[str]:
    """The transition branch, which no real zone uses in 2020–2037, on
    synthetic ranges: an off-grid jump across midnight is flagged, one inside
    a date and an off-grid offset without a midnight are not."""
    hour = 3600
    cases = [
        (bool(date_change_problems(0, [(DAY - hour + 30, 0, hour)], 0, 3 * DAY)), "forward jump across midnight"),
        (bool(date_change_problems(hour, [(DAY - hour + 1830, hour, 0)], 0, 3 * DAY)), "backward jump across midnight"),
        (not date_change_problems(0, [(2 * hour + 30, 0, hour)], 0, 3 * DAY), "off-grid jump within one date"),
        (not date_change_problems(0, [(2 * hour, 0, -2670), (20 * hour, -2670, 0)], 0, DAY), "off-grid offset without a midnight"),
    ]
    return [f"control failed: {name} misjudged" for ok, name in cases if not ok]


# ------------------------------------------------------------ canonical names

def canonical_names() -> tuple[str, set[str], dict[str, str]]:
    """IANA release, canonical zones and alias -> canonical, from tzdata.zi."""
    import tzdata  # pinned in scripts/ci/requirements.txt

    text = resources.files("tzdata").joinpath("zoneinfo", "tzdata.zi").read_text(encoding="utf-8")
    zones, links = set(), {}
    for line in text.splitlines():
        fields = line.split()
        if fields[:1] == ["Z"]:
            zones.add(fields[1])
        elif fields[:1] == ["L"]:
            links[fields[2]] = fields[1]
    odd = sorted(name for name in zones | set(links) if not ZONE_NAME.fullmatch(name))
    if odd:
        raise SystemExit(f"tz grid: unexpected characters in zone names {odd[:5]}")
    return tzdata.IANA_VERSION, zones - NOT_A_PLACE, {a: t for a, t in links.items() if t not in NOT_A_PLACE}


# ------------------------------------------------------------ chrono-tz

def chrono_tz() -> Runtime:
    lock = (ROOT / "Cargo.lock").read_text(encoding="utf-8")
    marker = 'name = "chrono-tz"\nversion = "'
    if marker not in lock:
        raise SystemExit("tz grid: chrono-tz is not in Cargo.lock")
    version = lock.split(marker, 1)[1].split('"', 1)[0]
    result = subprocess.run(
        ["cargo", "run", "--quiet", "--locked", "--release", "-p", "metrilark-ingestion", "--example", "tz_grid"],
        cwd=ROOT, capture_output=True, text=True, check=False,
    )
    if result.returncode:
        raise SystemExit(f"tz grid: the chrono-tz check failed: {result.stderr.strip()}")
    report = json.loads(result.stdout)
    zones = report["zones"]
    return Runtime(f"chrono-tz {version} (IANA {report['iana']})", frozenset(zones), zones)


# ------------------------------------------------------------ PostgreSQL

def tzif_changes(data: bytes, start: int, end: int) -> tuple[int, list[Transition]]:
    """Offset at `start` and the offset changes in (start, end) of a TZif file
    (v2+ body). The file must list every transition up to `end` in its table
    ("fat"); a "slim" file leaves them to the POSIX footer, which is refused
    rather than half-read."""
    if data[:4] != b"TZif" or data[4:5] < b"2":
        raise ValueError("not a TZif v2+ file")
    isut, isstd, leap, times, types, chars = struct.unpack(">6l", data[20:44])
    body = data[44 + times * 5 + types * 6 + chars + leap * 8 + isstd + isut:]
    isut, isstd, leap, times, types, chars = struct.unpack(">6l", body[20:44])
    position = 44
    instants = struct.unpack(f">{times}q", body[position:position + times * 8])
    position += times * 8
    indices = body[position:position + times]
    position += times
    offsets = [struct.unpack(">l", body[position + i * 6: position + i * 6 + 4])[0] for i in range(types)]
    position += types * 6 + chars + leap * 12 + isstd + isut
    footer = body[position:].strip(b"\n").decode()
    if "," in footer and (not instants or instants[-1] < end - 366 * DAY):
        raise ValueError(f"slim TZif: DST rules only in the footer {footer!r}")

    timeline = [(moment, offsets[index]) for moment, index in zip(instants, indices)]
    before = [offset for moment, offset in timeline if moment <= start]
    current = before[-1] if before else offsets[0]
    first, changes = current, []
    for moment, offset in timeline:
        if start < moment < end and offset != current:
            changes.append((moment, current, offset))
            current = offset
    return first, changes


def psql(sql: str) -> str:
    database = os.environ.get("METRILARK__CONTROL_DB__DATABASE", "metrilark")
    result = subprocess.run(
        [*COMPOSE, "exec", "-T", "control-pg", "psql", "-X", "-q", "-At", "-F", "\t",
         "-v", "ON_ERROR_STOP=1", "-U", "metrilark", "-d", database],
        input=sql, capture_output=True, text=True, check=False,
    )
    if result.returncode:
        raise SystemExit(f"tz grid: psql failed: {result.stderr.strip()[:300]}")
    return result.stdout


def postgres(names: set[str]) -> tuple[Runtime, list[str]]:
    version = psql("SHOW server_version;").strip()
    known = set(psql("SELECT name FROM pg_timezone_names;").split())
    tzdir = psql("SELECT setting FROM pg_config WHERE name = 'CONFIGURE';")
    source = tzdir.split("--with-system-tzdata=", 1)[1].split("'", 1)[0] if "--with-system-tzdata=" in tzdir else ""
    if not source:
        raise SystemExit("tz grid: PostgreSQL is not built with --with-system-tzdata; read its own timezone/ directory")
    archive = subprocess.run(
        [*COMPOSE, "exec", "-T", "control-pg", "tar", "-C", source, "-chf", "-",
         "--exclude=./posix", "--exclude=./right", "."],
        capture_output=True, check=False,
    )
    if archive.returncode:
        raise SystemExit(f"tz grid: cannot read {source}: {archive.stderr.decode().strip()[:300]}")
    files = {}
    # Debian ships aliases as hard links; tar keeps them as link members.
    with tarfile.open(fileobj=io.BytesIO(archive.stdout)) as tar:
        for member in tar.getmembers():
            name = member.name.removeprefix("./")
            if (member.isfile() or member.islnk()) and (name in names or name == CONTROL_ZONE or name == "tzdata.zi"):
                files[name] = tar.extractfile(member).read()  # type: ignore[union-attr]
    release = files.get("tzdata.zi", b"").split(b"\n", 1)[0].decode().removeprefix("# version ").strip()

    failures = []
    control = date_change_problems(*tzif_changes(files[CONTROL_ZONE], CONTROL_START, CONTROL_END), CONTROL_START, CONTROL_END)
    if not control:
        failures.append("control failed: the TZif reader misses Monrovia's −0:44:30 midnights before 1972")
    problems, probes = {}, []
    for name in sorted(names & known & files.keys()):
        try:
            first, changes = tzif_changes(files[name], START, END)
        except ValueError as error:
            problems[name] = [str(error)]
            continue
        problems[name] = date_change_problems(first, changes, START, END)
        probes.append((name, START, first))
        probes += [(name, at - 1, before) for at, before, _ in changes]
        probes += [(name, at, after) for at, _, after in changes]
    slim = [name for name, found in problems.items() if found and found[0].startswith("slim TZif")]
    if len(slim) > SLIM_LIMIT:
        failures.append(f"{len(slim)} slim TZif files ({', '.join(slim[:5])}…): the PostgreSQL image no longer ships "
                        "fat files; expand the POSIX footer instead of dropping these zones")
    for name, wrong in cross_check(probes).items():
        problems[name] = [*problems[name], f"the server answers another offset at {', '.join(wrong[:3])}"]
    if not cross_check([("Europe/Berlin", START, 0)]):
        failures.append("control failed: the server cross-check misses a wrong offset for Europe/Berlin")
    label = f"PostgreSQL {version} (system tzdata {release or 'unknown'})"
    return Runtime(label, frozenset(problems), problems), failures


def cross_check(probes: list[tuple[str, int, int]]) -> dict[str, list[str]]:
    """Zones whose files and server disagree, with the instants: the server
    must answer what its files say at START and on both sides of every
    transition. A name that is also a timezone abbreviation (CET, EET, MET,
    WET) disagrees: `AT TIME ZONE` reads it as the abbreviation's fixed
    offset, so such a name must not reach PostgreSQL as a project timezone."""
    rows = ",".join(f"('{name}',{moment},{offset})" for name, moment, offset in probes)
    offset = "extract(epoch FROM (to_timestamp(t) AT TIME ZONE z) - (to_timestamp(t) AT TIME ZONE 'UTC'))::int"
    sql = f"SELECT z, t FROM (VALUES {rows}) AS p(z, t, o) WHERE {offset} <> o ORDER BY z, t;"
    wrong: dict[str, list[str]] = {}
    for line in psql(sql).splitlines():
        if line:
            name, moment = line.split("\t")
            wrong.setdefault(name, []).append(moment)
    if len(probes) > 1:
        print(f"  PostgreSQL server checked against its tz files at {len(probes)} instants")
    return wrong


# ------------------------------------------------------------ ClickHouse

def clickhouse(query: str, params: dict[str, str]) -> str:
    url = os.environ.get("METRILARK__CLICKHOUSE__URL", "http://127.0.0.1:8123")
    user = os.environ.get("METRILARK__CLICKHOUSE__USER", "metrilark")
    password = os.environ["METRILARK__CLICKHOUSE__PASSWORD"]
    query_string = urllib.parse.urlencode({f"param_{k}": v for k, v in params.items()})
    request = urllib.request.Request(f"{url}/?{query_string}", data=query.encode(), method="POST")
    token = base64.b64encode(f"{user}:{password}".encode()).decode()
    request.add_header("Authorization", f"Basic {token}")
    try:
        with urllib.request.urlopen(request, timeout=60) as response:
            return response.read().decode().strip()
    except urllib.error.HTTPError as error:
        raise RuntimeError(f"ClickHouse {error.code}: {error.read().decode()[:300]}") from error


def clickhouse_date_changes(zone: str, since: int, until: int) -> list[str]:
    """15-minute buckets with an off-grid date change inside: the local dates
    of the bucket's first and last second differ."""
    row = clickhouse(
        "SELECT count(), min(toUnixTimestamp(t)) FROM ("
        " SELECT toDateTime({since:UInt32}, 'UTC') + number * 900 AS t"
        " FROM numbers({quarters:UInt32})"
        " WHERE toDate(toTimeZone(t, {zone:String})) != toDate(toTimeZone(t + 899, {zone:String}))"
        ") FORMAT TSV",
        {"zone": zone, "since": str(since), "quarters": str((until - since) // QUARTER_HOUR)},
    )
    count, first = row.split("\t")
    return [f"{count} bucket(s) with a date change inside, the first at {first}"] if int(count) else []


def clickhouse_runtime(names: set[str]) -> tuple[Runtime, list[str]]:
    version = clickhouse("SELECT version()", {})
    known = set(clickhouse("SELECT time_zone FROM system.time_zones", {}).split("\n"))
    failures = []
    if not clickhouse_date_changes(CONTROL_ZONE, 0, 2 * 366 * DAY):
        failures.append("control failed: the ClickHouse query misses Monrovia's −0:44:30 midnights in 1970–1971")
    zones = sorted(names & known)
    with ThreadPoolExecutor(max_workers=8) as pool:
        results = list(pool.map(lambda zone: clickhouse_date_changes(zone, START, END), zones))
    problems = dict(zip(zones, results))
    return Runtime(f"ClickHouse {version}", frozenset(problems), problems), failures


# ------------------------------------------------------------ allow-list

def allow_list(zones: set[str], links: dict[str, str], runtimes: list[Runtime]) -> tuple[dict[str, str], list[str]]:
    """name -> canonical for every name that exists and passes everywhere, and
    why each canonical zone left out was left out."""
    def verdict(name: str) -> str:
        reasons = []
        for runtime in runtimes:
            if name not in runtime.names:
                reasons.append(f"missing in {runtime.label.split(' (')[0]}")
            elif runtime.problems[name]:
                reasons.append(f"{runtime.label.split(' (')[0]}: {'; '.join(runtime.problems[name])}")
        return ", ".join(reasons)

    allowed, dropped = {}, []
    for zone in sorted(zones):
        reason = verdict(zone)
        if reason:
            dropped.append(f"{zone}: {reason}")
        else:
            allowed[zone] = zone
    for alias, target in sorted(links.items()):
        if target not in allowed:
            continue
        reason = verdict(alias)
        if reason:
            dropped.append(f"{alias} (alias of {target}): {reason}")
        else:
            allowed[alias] = target
    return allowed, dropped


def render(allowed: dict[str, str], dropped: list[str], runtimes: list[Runtime], release: str) -> str:
    lines = [
        "# Time zones accepted for a project, its timezone_next and a report or export",
        "# timezone (ADR-0006 «Проверка», decision 0-27). Anything else: 422.",
        "# Generated by `scripts/ci/tzdata_offsets.py --write`; CI fails when this file",
        "# differs from what the runtimes give, header included — except the version lines",
        "# below, which record the last --write: a version bump with the same result",
        "# passes. Do not edit by hand.",
        "#",
        "# A zone is here when every UTC instant in 2020–2037 at which its local date",
        "# changes is a multiple of 15 minutes in all of:",
        *[f"{VERSION_LINE}{runtime.label}" for runtime in runtimes],
        f"# Names and aliases: tzdata.zi of the Python package tzdata (IANA {release}).",
        "# Format: UTF-8; a line starting with # is a comment, an empty line is ignored;",
        "# every other line is <name><one space><canonical name>, sorted by name in",
        "# byte order. A canonical zone maps to itself; an alias maps to its zone.",
        "#",
        *[f"# not allowed — {line}" for line in dropped],
        "",
        *[f"{name} {allowed[name]}" for name in sorted(allowed)],
    ]
    return "\n".join(lines) + "\n"


def compared(text: str) -> list[str]:
    return [line for line in text.splitlines() if not line.startswith(VERSION_LINE) and "tzdata (IANA" not in line]


def zone_lines(text: str) -> list[str]:
    return [line for line in text.splitlines() if line and not line.startswith("#")]


def main() -> int:
    release, zones, links = canonical_names()
    names = zones | set(links)
    failures = property_controls()
    print("tz grid: chrono-tz")
    runtimes = [chrono_tz()]
    print("tz grid: PostgreSQL")
    runtime, problems = postgres(names)
    runtimes.append(runtime)
    failures += problems
    print("tz grid: ClickHouse")
    runtime, problems = clickhouse_runtime(names)
    runtimes.append(runtime)
    failures += problems

    allowed, dropped = allow_list(zones, links, runtimes)
    for runtime in runtimes:
        bad = sum(1 for name in names & runtime.names if runtime.problems[name])
        print(f"  {runtime.label}: {len(names & runtime.names)} of {len(names)} names known, {bad} off the grid")
    for line in dropped:
        print(f"  not allowed — {line}")
    canonical = sum(1 for name, target in allowed.items() if name == target)
    print(f"  allow-list: {canonical} canonical zones, {len(allowed) - canonical} aliases")

    text = render(allowed, dropped, runtimes, release)
    if "--write" in sys.argv[1:]:
        ALLOW_LIST.write_text(text, encoding="utf-8")
        print(f"  wrote {ALLOW_LIST.relative_to(ROOT)}")
    else:
        current = ALLOW_LIST.read_text(encoding="utf-8") if ALLOW_LIST.exists() else ""
        if compared(current) != compared(text):
            diff = [line for line in difflib.unified_diff(compared(current), compared(text), lineterm="", n=0)
                    if line[:1] in "+-" and not line.startswith(("+++", "---"))]
            failures.append(
                f"{ALLOW_LIST.relative_to(ROOT)} is out of date ({len(diff)} line(s) differ: {'; '.join(diff[:6])}); "
                "run `scripts/ci/tzdata_offsets.py --write` with the CI services up and review the diff"
            )
    for failure in failures:
        print(f"tz grid: {failure}", file=sys.stderr)
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
