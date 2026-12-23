#!/usr/bin/env python3
"""Rotation of the ClickHouse copies (4-07 S8; ADR-0008 п. 6).

    ch_rotate.py [--dry-run]

Keeps, under ch/ of the backup bucket, one copy of each of the 7 newest
days and of the 2 newest Sundays before them — the greatest key of the day,
so ids are `<YYYYMMDD>-<HHMM>` — and deletes every other dated copy. The oldest kept copy is then ≤ 21 days old, inside the 35-day
limit of ADR-0007. Only keys `ch/<YYYYMMDD>[-suffix].tar.age` are dated; any
other key is never touched. Manifests in the evidence bucket stay.

The bucket comes from METRILARK__BACKUP_SOURCE__{ENDPOINT,BUCKET,REGION,
ACCESS_KEY_ID__FILE,SECRET_ACCESS_KEY__FILE}, the same settings
`metrilark backup manifest` reads; requests go through curl --aws-sigv4 with
the keys in a 0600 config file, never on an argv.
"""
from __future__ import annotations

import argparse
import os
import re
import subprocess
import sys
import tempfile
import urllib.parse
import xml.etree.ElementTree as ElementTree
from collections.abc import Iterable, Mapping
from datetime import date
from pathlib import Path

PREFIX = "ch/"
DAILY = 7
WEEKLY = 2
SUNDAY = 6
DATED = re.compile(r"ch/(\d{4})(\d{2})(\d{2})(?:-[a-z0-9-]+)?\.tar\.age")
S3_NS = "{http://s3.amazonaws.com/doc/2006-03-01/}"
SETTINGS = "METRILARK__BACKUP_SOURCE__"
TIMEOUT = 120


def copy_date(key: str) -> date | None:
    match = DATED.fullmatch(key)
    if not match:
        return None
    try:
        return date(*map(int, match.groups()))
    except ValueError:
        return None


def expired(keys: Iterable[str]) -> list[str]:
    """Dated keys outside 7 daily + 2 weekly (Sunday) copies, sorted."""
    by_day: dict[date, list[str]] = {}
    for key in keys:
        day = copy_date(key)
        if day is not None:
            by_day.setdefault(day, []).append(key)
    days = sorted(by_day, reverse=True)
    kept_days = set(days[:DAILY]) | set([day for day in days[DAILY:] if day.weekday() == SUNDAY][:WEEKLY])
    kept = {max(by_day[day]) for day in kept_days}
    return sorted(key for group in by_day.values() for key in group if key not in kept)


class Bucket:
    def __init__(self, env: Mapping[str, str], config: Path) -> None:
        def value(name: str) -> str:
            text = env.get(SETTINGS + name, "").strip()
            if not text:
                raise SystemExit(f"ch_rotate: {SETTINGS}{name} is not set")
            return text

        self.endpoint = value("ENDPOINT").rstrip("/")
        self.bucket = value("BUCKET")
        self.region = value("REGION")
        key_id = Path(value("ACCESS_KEY_ID__FILE")).read_text().strip()
        secret = Path(value("SECRET_ACCESS_KEY__FILE")).read_text().strip()
        config.write_text(f'user = "{key_id}:{secret}"\n')
        config.chmod(0o600)
        self.config = config

    def curl(self, *args: str) -> bytes:
        result = subprocess.run(["curl", "-fsS", "--max-time", str(TIMEOUT), "-K", str(self.config),
                                 "--aws-sigv4", f"aws:amz:{self.region}:s3", *args],
                                capture_output=True, timeout=TIMEOUT + 10, check=False)
        if result.returncode:
            raise RuntimeError(f"S3 request failed ({result.returncode})")
        return result.stdout

    def keys(self) -> list[str]:
        found: list[str] = []
        token = ""
        while True:
            query = {"list-type": "2", "prefix": PREFIX} | ({"continuation-token": token} if token else {})
            root = ElementTree.fromstring(self.curl(f"{self.endpoint}/{self.bucket}?{urllib.parse.urlencode(query)}"))
            found += [item.findtext(f"{S3_NS}Key") or "" for item in root.iter(f"{S3_NS}Contents")]
            if root.findtext(f"{S3_NS}IsTruncated") != "true":
                return found
            token = root.findtext(f"{S3_NS}NextContinuationToken") or ""
            if not token:
                raise RuntimeError("truncated listing without a continuation token")

    def delete(self, key: str) -> None:
        self.curl("-X", "DELETE", f"{self.endpoint}/{self.bucket}/{urllib.parse.quote(key)}")


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--dry-run", action="store_true")
    args = parser.parse_args(argv)
    with tempfile.TemporaryDirectory() as directory:
        bucket = Bucket(os.environ, Path(directory) / "s3.curl")
        doomed = expired(bucket.keys())
        for key in doomed:
            if not args.dry_run:
                bucket.delete(key)
    verb = "would delete" if args.dry_run else "deleted"
    print(f"ch_rotate: {verb} {len(doomed)} copies: {', '.join(doomed) or 'none'}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
