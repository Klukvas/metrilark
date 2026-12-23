"""Audit named backup deletion without treating ClickHouse's counter as a data part."""

from __future__ import annotations

import json
import re
from pathlib import Path
from typing import Any

from harness import command, container


def verify_deleted(name: str, evidence: Path) -> dict[str, Any]:
    if not re.fullmatch(r"spike300-[0-9a-f]{32}", name):
        raise ValueError("not an owned synthetic backup name")
    if (evidence / "delete-physical-audit.json").exists():
        raise FileExistsError(
            "preserve existing physical audit; choose fresh evidence output"
        )
    source = container("backup-src")
    records = []

    def execute(arguments: list[str]) -> str:
        result = command(["docker", "exec", source, *arguments], text=True)
        records.append(
            {
                "argv": ["docker", "exec", source, *arguments],
                "exit_code": result.returncode,
                "stdout": result.stdout,
                "stderr": result.stderr,
            }
        )
        (evidence / "delete-audit-attempt.json").write_text(
            json.dumps(records, indent=2) + "\n"
        )
        result.check_returncode()
        return result.stdout.strip()

    execute(["test", "!", "-e", f"/var/lib/clickhouse/backup/{name}"])
    files = execute(["find", "/var/lib/clickhouse/shadow", "-type", "f"]).splitlines()
    listing = execute(["find", "/var/lib/clickhouse/shadow", "-print"])
    entries = []
    for path in listing.splitlines():
        metadata = execute(["stat", "-c", "%F\t%h\t%s", path])
        kind, links, size = metadata.split("\t", 2)
        entries.append(
            {"type": kind, "nlink": int(links), "size": int(size), "path": path}
        )
    counter = "/var/lib/clickhouse/shadow/increment.txt"
    data_files = [path for path in files if path != counter]
    assert not data_files, f"shadow data hardlinks remain: {data_files}"
    assert all(
        item["type"] == "directory" or item["path"] == counter for item in entries
    ), "unexpected shadow entry"
    control = None
    if counter in files:
        links = execute(["stat", "-c", "%h", counter])
        text = execute(["cat", counter])
        assert links == "1" and text.isdecimal(), "unexpected shadow control file"
        control = {
            "path": counter,
            "hardlink_count": 1,
            "numeric_counter": text,
            "not_a_data_part": True,
        }
    observed = {
        "backup_name": name,
        "named_backup_absent": True,
        "shadow_data_files": data_files,
        "shadow_control": control,
        "commands": records,
        "all_shadow_entries": entries,
    }
    (evidence / "delete-physical-audit.json").write_text(
        json.dumps(observed, indent=2) + "\n"
    )
    return observed
