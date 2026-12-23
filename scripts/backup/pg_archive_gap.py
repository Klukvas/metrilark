#!/usr/bin/env python3
"""PITR gap and tail lag per pgBackRest repository (4-07 S7, 5-03; ADR-0008 п. 4, finding 1-12).

    pg_archive_gap.py --textfile <dir/pgbackrest.prom> [--stanza metrilark] [--database metrilark] [--exec PREFIX]

When the archive-push queue overflows, pgBackRest drops the queued WAL for
every repository: segments not pushed yet never reach repo1 either. Nothing
in `pgbackrest info` says so, so this counts, per repository, the WAL
segments missing between the start of its newest backup and the newest
segment PostgreSQL reported archived (or the repository's own newest one,
whichever is later: a hole at the repository's tail counts at once), and
writes

    pgbackrest_repo_archive_gap{repo="1"} <missing segments>

to a node_exporter textfile (written whole, then renamed). A repository that
cannot be read gets pgbackrest_repo_archive_gap_unknown{repo} 1 instead of a
number. `backup --repo=1 --type=full` (the runbook step) starts a new PITR
base after the gap and brings the count back to 0. The alert rule is 4-08.

The gap cannot see a repository that merely stands still. A second reading
asks PostgreSQL (psql through the same --exec prefix, superuser socket login
as scripts/backup/pg_backup.sh) which segments are due: pg_stat_archiver's
last_archived_wal and the `.ready` files of pg_ls_archive_statusdir(). Per
repository it writes how far the repository's newest segment is behind the
newest due one:

    pgbackrest_repo_archive_lag_segments{repo="1"} <segments>
    pgbackrest_repo_archive_lag_seconds{repo="1"}  <age of the oldest due segment the repository lacks>

and pgbackrest_repo_archive_lag_unknown{repo} 1 when PostgreSQL or the
repository could not be read. A segment stays `.ready` until the archive
command succeeded for every repository, so a hanging repo2 leaves the
segments beyond repo1's few pushed ones `.ready` and repo1's lag grows
(5-03). PostgreSQL is read before pgbackrest info, so a repository is never
reported behind a segment it received in between.

A repository the operator took out of the config (host/backup.sh
repo-detach, scripts/backup/pgbackrest_repo.sh; --detached-repo and
--detached-since from its marker) is not read and gets no gap or lag series,
only

    pgbackrest_repo_detached{repo="2"} 1
    pgbackrest_repo_detached_since_timestamp_seconds{repo="2"} <when>

pgbackrest_repo_detached is written for both repositories, 0 for one in use.

--exec is the prefix that runs pgbackrest and psql where they are configured
(empty on the node, `docker exec -u postgres <ctr>` on the stand).
"""
from __future__ import annotations

import argparse
import json
import os
import re
import shlex
import subprocess
import sys
from collections.abc import Iterable
from pathlib import Path
from typing import NamedTuple

# 16 MiB segments (the default, and the control plane's): 256 per log file.
SEGMENTS_PER_LOG = 0x100
WAL_FILE = re.compile(r"(?:^|/)([0-9A-F]{24})-[0-9a-f]{40}(?:\.[a-z0-9]+)?$")
SEGMENT_NAME = re.compile(r"[0-9A-F]{24}")
# The unit kills a pass after TimeoutStartSec=5min (300 s). Every external call
# has its own bound, so a repository that hangs (a silent repo2 is the very
# incident this metric is for) costs its bound and no more, and the file is
# still written. Worst case, all calls running to their bound:
#   psql 30 + repo1 (info 40 + listing 40) + repo2 (info 40 + listing 40) = 190 s,
# 110 s under the kill. Repositories are read one at a time, repo1 first.
PSQL_TIMEOUT = 30
INFO_TIMEOUT = 40
LISTING_TIMEOUT = 40
REPOSITORIES = (1, 2)
# 'archived' row: pg_stat_archiver.last_archived_wal; 'ready' rows: a segment
# PostgreSQL finished and has not seen archived yet, with its age in seconds.
ARCHIVER_SQL = (
    "SELECT 'archived', coalesce(last_archived_wal, ''), 0 FROM pg_stat_archiver "
    "UNION ALL SELECT 'ready', substr(name, 1, 24), floor(extract(epoch FROM now() - modification)) "
    "FROM pg_ls_archive_statusdir() WHERE name ~ '^[0-9A-F]{24}[.]ready$'"
)


class ArchiverState(NamedTuple):
    """What PostgreSQL says is due: last archived segment, and the waiting ones with their age."""

    last_archived: str | None
    ready_ages: dict[str, int]


class TailLag(NamedTuple):
    segments: int
    seconds: int


def segment_number(name: str) -> tuple[int, int]:
    """(timeline, position) of a WAL file name."""
    return int(name[:8], 16), int(name[8:16], 16) * SEGMENTS_PER_LOG + int(name[16:24], 16)


def missing_segments(start: str, newest: str, archived: Iterable[str]) -> int:
    """Segments of the newest one's timeline missing from start to newest."""
    timeline, last = segment_number(newest)
    start_timeline, first = segment_number(start)
    if start_timeline != timeline:
        first = min((segment_number(name)[1] for name in archived if segment_number(name)[0] == timeline),
                    default=last)
    present = {position for tl, position in map(segment_number, archived) if tl == timeline}
    return sum(1 for position in range(first, last + 1) if position not in present)


def current_archives(info: list[dict]) -> dict[int, dict]:
    """The newest archive (the running cluster's) of every repository."""
    current: dict[int, dict] = {}
    for archive in info[0].get("archive", []):
        repo = archive["database"]["repo-key"]
        if repo not in current or archive["database"]["id"] > current[repo]["database"]["id"]:
            current[repo] = archive
    return current


def later_segment(first: str | None, second: str | None) -> str | None:
    """The later of two segment names (timeline first, then position); None counts as absent."""
    named = [name for name in (first, second) if name is not None]
    return max(named, key=segment_number, default=None)


def repo_gaps(info: list[dict], listings: dict[int, list[str] | None],
              last_archived: str | None = None) -> dict[int, int | None]:
    """The gap of every repository in `info`; None when it cannot be told.

    The checked range ends at the later of the repository's newest segment and
    `last_archived` (PostgreSQL counts a segment the queue dropped as archived),
    so a hole at the repository's tail is a gap before the next segment arrives.
    """
    stanza = info[0]
    gaps: dict[int, int | None] = {repo["key"]: None for repo in stanza.get("repo", [])}
    for repo, archive in current_archives(info).items():
        backups = [b for b in stanza.get("backup", [])
                   if b["database"]["repo-key"] == repo and b["database"]["id"] == archive["database"]["id"]]
        newest, files = archive.get("max"), listings.get(repo)
        if newest is None or files is None:
            continue
        start = max((b["archive"]["start"] for b in backups), default=archive["min"])
        gaps[repo] = missing_segments(start, later_segment(newest, last_archived), files)
    return gaps


def newest_due(state: ArchiverState) -> str | None:
    """The newest segment PostgreSQL has archived or is waiting to archive."""
    return later_segment(state.last_archived, max(state.ready_ages, key=segment_number, default=None))


def tail_lag(repo_newest: str | None, state: ArchiverState) -> TailLag:
    """How far a repository's newest segment is behind what PostgreSQL has due.

    segments: positions from the repository's newest segment to the newest due
    one, at least 1 when the due segment is on a later timeline than the
    repository's; 0 when the repository is level or ahead. seconds: age of the
    oldest waiting segment the repository does not hold yet (0 when none waits,
    for example when a dropped segment is already counted archived).
    A repository without any segment is behind every segment due.
    """
    newest = newest_due(state)
    if newest is None:
        return TailLag(0, 0)
    if repo_newest is None:
        due = {name for name in (state.last_archived, *state.ready_ages) if name is not None}
        return TailLag(len(due), max(state.ready_ages.values(), default=0))
    behind = [age for name, age in state.ready_ages.items() if segment_number(name) > segment_number(repo_newest)]
    repo_key, due_key = segment_number(repo_newest), segment_number(newest)
    if due_key <= repo_key:
        return TailLag(0, 0)
    return TailLag(max(1, due_key[1] - repo_key[1]), max(behind, default=0))


def repo_tail_lags(info: list[dict], state: ArchiverState | None) -> dict[int, TailLag | None]:
    """The tail lag of every repository in `info`; None when PostgreSQL or the repository could not be read."""
    lags: dict[int, TailLag | None] = {repo["key"]: None for repo in info[0].get("repo", [])}
    if state is None:
        return lags
    for repo, archive in current_archives(info).items():
        lags[repo] = tail_lag(archive.get("max"), state)
    return lags


def parse_archiver_state(output: str) -> ArchiverState:
    """The rows of ARCHIVER_SQL (`psql -At -F '|'`); ValueError on anything else."""
    last_archived: str | None = None
    ready: dict[str, int] = {}
    for line in output.splitlines():
        kind, name, age = line.split("|")
        if kind == "archived":
            # A .history or .partial name is not a segment: the repository's own newest one decides then.
            last_archived = name if SEGMENT_NAME.fullmatch(name) else None
        elif kind == "ready" and SEGMENT_NAME.fullmatch(name):
            ready[name] = max(0, int(float(age)))
        else:
            raise ValueError(f"unexpected row {line!r}")
    return ArchiverState(last_archived, ready)


class Detached(NamedTuple):
    """The repository out of the config, and since when (Unix seconds)."""

    repo: int
    since: int


def detached_lines(detached: Detached | None) -> list[str]:
    lines = ["# HELP pgbackrest_repo_detached 1 while the repository is taken out of the pgBackRest config (repo-detach).",
             "# TYPE pgbackrest_repo_detached gauge"]
    lines += [f'pgbackrest_repo_detached{{repo="{repo}"}} {int(detached is not None and detached.repo == repo)}'
              for repo in REPOSITORIES]
    if detached is not None:
        lines += ["# HELP pgbackrest_repo_detached_since_timestamp_seconds When the repository was detached.",
                  "# TYPE pgbackrest_repo_detached_since_timestamp_seconds gauge",
                  f'pgbackrest_repo_detached_since_timestamp_seconds{{repo="{detached.repo}"}} {detached.since}']
    return lines


def prometheus(gaps: dict[int, int | None], lags: dict[int, TailLag | None] | None = None,
               detached: Detached | None = None) -> str:
    lines = ["# HELP pgbackrest_repo_archive_gap WAL segments missing after the newest backup's start.",
             "# TYPE pgbackrest_repo_archive_gap gauge"]
    lines += [f'pgbackrest_repo_archive_gap{{repo="{repo}"}} {gap}'
              for repo, gap in sorted(gaps.items()) if gap is not None]
    lines += ["# HELP pgbackrest_repo_archive_gap_unknown 1 when the repository could not be read.",
              "# TYPE pgbackrest_repo_archive_gap_unknown gauge"]
    lines += [f'pgbackrest_repo_archive_gap_unknown{{repo="{repo}"}} {int(gap is None)}'
              for repo, gap in sorted(gaps.items())]
    if lags is not None:
        lines += ["# HELP pgbackrest_repo_archive_lag_segments WAL segments PostgreSQL has due beyond the repository's newest one.",
                  "# TYPE pgbackrest_repo_archive_lag_segments gauge"]
        lines += [f'pgbackrest_repo_archive_lag_segments{{repo="{repo}"}} {lag.segments}'
                  for repo, lag in sorted(lags.items()) if lag is not None]
        lines += ["# HELP pgbackrest_repo_archive_lag_seconds Age of the oldest waiting segment the repository does not hold.",
                  "# TYPE pgbackrest_repo_archive_lag_seconds gauge"]
        lines += [f'pgbackrest_repo_archive_lag_seconds{{repo="{repo}"}} {lag.seconds}'
                  for repo, lag in sorted(lags.items()) if lag is not None]
        lines += ["# HELP pgbackrest_repo_archive_lag_unknown 1 when the tail lag could not be told (PostgreSQL or the repository unreadable).",
                  "# TYPE pgbackrest_repo_archive_lag_unknown gauge"]
        lines += [f'pgbackrest_repo_archive_lag_unknown{{repo="{repo}"}} {int(lag is None)}'
                  for repo, lag in sorted(lags.items())]
    lines += detached_lines(detached)
    return "\n".join(lines) + "\n"


def pgbackrest(prefix: list[str], stanza: str, timeout: int, *args: str) -> subprocess.CompletedProcess[str] | None:
    """One pgbackrest call; None when it ran past `timeout` or could not start."""
    try:
        return subprocess.run([*prefix, "pgbackrest", f"--stanza={stanza}", *args], text=True,
                              capture_output=True, timeout=timeout, check=False)
    except (OSError, subprocess.TimeoutExpired) as error:
        print(f"pg_archive_gap: pgbackrest {' '.join(args)}: {error}", file=sys.stderr)
        return None


def listing(prefix: list[str], stanza: str, repo: int, archive_id: str) -> list[str] | None:
    result = pgbackrest(prefix, stanza, LISTING_TIMEOUT, f"--repo={repo}", "--output=json", "--recurse", "repo-ls",
                        f"archive/{stanza}/{archive_id}")
    if result is None or result.returncode:
        return None
    try:
        return sorted({match.group(1) for key in json.loads(result.stdout)
                       if (match := WAL_FILE.search(key))})
    except ValueError:
        return None


def repo_info(prefix: list[str], stanza: str, repo: int) -> dict | None:
    """The stanza as `pgbackrest info` shows it for one repository; None when it did not answer."""
    result = pgbackrest(prefix, stanza, INFO_TIMEOUT, "--output=json", "info", f"--repo={repo}")
    if result is None:
        return None
    # info exits non-zero when a repository fails and still prints what it could read.
    try:
        info = json.loads(result.stdout or "[]")
    except ValueError:
        return None
    return info[0] if info else None


def merge_repo_stanzas(stanzas: dict[int, dict | None]) -> list[dict]:
    """One `info`-shaped document from the per-repository ones; an unanswered repository stays listed, without data."""
    merged: dict[str, list] = {"repo": [], "archive": [], "backup": []}
    for repo, stanza in sorted(stanzas.items()):
        merged["repo"].append({"key": repo})
        if stanza is not None:
            merged["archive"] += [a for a in stanza.get("archive", []) if a["database"]["repo-key"] == repo]
            merged["backup"] += [b for b in stanza.get("backup", []) if b["database"]["repo-key"] == repo]
    return [merged]


def read_repositories(prefix: list[str], stanza: str, repositories: tuple[int, ...] = REPOSITORIES,
                      ) -> tuple[list[dict], dict[int, list[str] | None], bool]:
    """info and the archive listing of each repository on its own, repo1 first.

    Returns the merged info, the listings, and whether any repository answered.
    """
    stanzas: dict[int, dict | None] = {}
    listings: dict[int, list[str] | None] = {}
    for repo in repositories:
        stanzas[repo] = repo_info(prefix, stanza, repo)
        archive = current_archives(merge_repo_stanzas({repo: stanzas[repo]})).get(repo)
        listings[repo] = listing(prefix, stanza, repo, archive["id"]) if archive else None
    return merge_repo_stanzas(stanzas), listings, any(s is not None for s in stanzas.values())


def write_textfile(path: Path, text: str) -> None:
    partial = path.with_name(path.name + ".partial")
    partial.write_text(text)
    partial.chmod(0o644)  # the unit's umask must not hide the file from node_exporter
    os.replace(partial, path)


def archiver_state(prefix: list[str], database: str) -> ArchiverState | None:
    """PostgreSQL's due segments, or None (reported on stderr) when it cannot be read."""
    command = [*prefix, "psql", "-X", "-At", "-F", "|", "-v", "ON_ERROR_STOP=1", "-d", database, "-c", ARCHIVER_SQL]
    try:
        result = subprocess.run(command, text=True, capture_output=True, timeout=PSQL_TIMEOUT, check=False)
        if result.returncode:
            raise ValueError(f"psql exited {result.returncode}: {result.stderr.strip()}")
        return parse_archiver_state(result.stdout)
    except (OSError, subprocess.TimeoutExpired, ValueError) as error:
        print(f"pg_archive_gap: PostgreSQL archiver state unreadable: {error}", file=sys.stderr)
        return None


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--textfile", required=True, type=Path)
    parser.add_argument("--stanza", default="metrilark")
    parser.add_argument("--database", default="metrilark")
    parser.add_argument("--exec", dest="prefix", default="")
    parser.add_argument("--detached-repo", type=int, choices=REPOSITORIES)
    parser.add_argument("--detached-since", type=int, default=0)
    args = parser.parse_args(argv)
    if not re.fullmatch(r"[a-z][a-z0-9-]*", args.stanza):
        parser.error("bad stanza")
    if not re.fullmatch(r"[a-z][a-z0-9_]*", args.database):
        parser.error("bad database")
    if args.detached_since < 0:
        parser.error("--detached-since is Unix seconds")
    detached = Detached(args.detached_repo, args.detached_since) if args.detached_repo else None
    repositories = tuple(repo for repo in REPOSITORIES if detached is None or repo != detached.repo)
    prefix = shlex.split(args.prefix)
    # Before `info`: a repository can only be ahead of this reading, never behind a segment it received since.
    state = archiver_state(prefix, args.database)
    info, listings, any_repository_answered = read_repositories(prefix, args.stanza, repositories)
    if state is None and not any_repository_answered:
        print("pg_archive_gap: neither PostgreSQL nor any repository answered", file=sys.stderr)
        return 1
    gaps = repo_gaps(info, listings, state.last_archived if state else None)
    lags = repo_tail_lags(info, state)
    write_textfile(args.textfile, prometheus(gaps, lags, detached))
    print(" ".join(f"repo{repo}={'unknown' if gap is None else gap}" for repo, gap in sorted(gaps.items())),
          "lag", " ".join(f"repo{repo}={'unknown' if lag is None else f'{lag.segments}seg/{lag.seconds}s'}"
                          for repo, lag in sorted(lags.items())),
          f"detached=repo{detached.repo}" if detached else "detached=none")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
