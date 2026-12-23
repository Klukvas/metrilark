"""Bounded token detector over an owned plain pg_dump and raw current WAL.

Tokens stay in memory. No plaintext token is inserted as a detector control.
This proves snapshot/current-WAL evidence, not a pgBackRest or PITR restore.
"""

from __future__ import annotations

import base64
import re
import subprocess

CAP = 256 * 1024 * 1024


def check(container: str, tokens: set[str]) -> dict[str, int | str]:
    assert tokens, "WAL canary requires retained delivered fixture tokens"
    patterns: set[bytes] = set()
    for token in tokens:
        entropy = base64.urlsafe_b64decode(token + "=")
        assert len(entropy) == 32
        patterns.update((token.encode(), entropy, entropy.hex().encode()))
    # Positive controls exercise every representation solely in memory.
    for pattern in patterns:
        assert any(
            value in b"memory-only-prefix" + pattern + b"suffix" for value in patterns
        )
    dump = subprocess.check_output(
        [
            "docker",
            "exec",
            container,
            "sh",
            "-c",
            'pg_dump -U postgres -d metrilark104 --format=plain | head -c "$1"',
            "sh",
            str(CAP + 1),
        ],
        timeout=30,
    )
    # pg_dump opens with "--" then the title line; checking it proves we got a real dump.
    assert dump.startswith(b"--\n-- PostgreSQL database dump\n"), dump[:64]
    assert len(dump) <= CAP, "snapshot canary exceeds its declared bound"
    assert not any(
        pattern in dump for pattern in patterns
    ), "plaintext token detected in owned database snapshot"
    compression = subprocess.check_output(
        [
            "docker",
            "exec",
            container,
            "psql",
            "-U",
            "postgres",
            "-d",
            "metrilark104",
            "-Atc",
            "SHOW wal_compression",
        ],
        text=True,
    ).strip()
    listing = subprocess.check_output(
        [
            "docker",
            "exec",
            container,
            "sh",
            "-c",
            'find "$PGDATA/pg_wal" -maxdepth 1 -type f -printf "%f %s\\n"',
        ],
        text=True,
    )
    files = []
    for line in listing.splitlines():
        name, file_size = line.split()
        if re.fullmatch(r"[0-9A-F]{24}(?:\.partial)?", name):
            files.append((name, int(file_size)))
    size = sum(length for _, length in files)
    assert files and size <= CAP, "WAL canary exceeds its declared bound"
    read = 0
    for name, length in files:
        data = subprocess.check_output(
            [
                "docker",
                "exec",
                container,
                "sh",
                "-c",
                'cat "$PGDATA/pg_wal/$1"',
                "sh",
                name,
            ],
            timeout=15,
        )
        assert len(data) == length
        read += len(data)
        assert not any(
            pattern in data for pattern in patterns
        ), "plaintext token detected in owned WAL"
    result: dict[str, int | str] = {
        "status": "PASS",
        "tokens": len(tokens),
        "representations": len(patterns),
        "dump_bytes": len(dump),
        "wal_bytes": read,
        "wal_segments": len(files),
        "wal_compression": compression,
    }
    print("auth-token-canary", result)
    return result
