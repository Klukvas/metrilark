"""Owned throwaway Garage node with the `evidence` bucket of the lifecycle/ copy.

The same image and config as docker-compose.dev.yml (ADR-0009: Garage, not
MinIO); a fresh container, random secrets and its own volumes, removed at exit.
"""

from __future__ import annotations

import contextlib
import json
import re
import secrets
import subprocess
import time
import uuid
from dataclasses import dataclass
from pathlib import Path
from typing import Iterator

ROOT = Path(__file__).resolve().parents[2]
IMAGE = "dxflrs/garage:v2.5.0@sha256:677e5b758e4425a325b811c425c026bf35a4bf42f7ddbaa773de3f4fd779a5a5"
BUCKET = "evidence"
REGION = "garage"


@dataclass(frozen=True)
class Garage:
    name: str
    port: int
    key_id: str
    secret: str
    bucket: str = BUCKET
    region: str = REGION

    @property
    def endpoint(self) -> str:
        return f"http://127.0.0.1:{self.port}"

    def client(self):  # type: ignore[no-untyped-def]
        import boto3  # type: ignore[import-untyped]

        return boto3.client(
            "s3",
            endpoint_url=self.endpoint,
            region_name=self.region,
            aws_access_key_id=self.key_id,
            aws_secret_access_key=self.secret,
        )


def _garage(name: str, *args: str) -> str:
    return subprocess.run(
        ["docker", "exec", "-e", "RUST_LOG=warn", name, "/garage", *args],
        check=True,
        capture_output=True,
        text=True,
        timeout=30,
    ).stdout


def _wait(name: str) -> None:
    deadline = time.monotonic() + 30
    while subprocess.run(
        ["docker", "exec", name, "/garage", "status"], capture_output=True
    ).returncode:
        if time.monotonic() > deadline:
            raise RuntimeError("owned Garage did not start")
        time.sleep(0.3)


@contextlib.contextmanager
def garage() -> Iterator[Garage]:
    name = "metrilark-copy-garage-" + uuid.uuid4().hex[:12]
    subprocess.run(
        [
            "docker", "run", "--name", name, "--cpus", "0.5", "--memory", "256m", "-d",
            "-p", "127.0.0.1::3900",
            "-e", "GARAGE_RPC_SECRET=" + secrets.token_hex(32),
            "-e", "GARAGE_ADMIN_TOKEN=" + secrets.token_hex(32),
            "-v", f"{ROOT / 'config/garage/garage.toml'}:/etc/garage.toml:ro",
            IMAGE,
        ],
        check=True,
        capture_output=True,
    )
    try:
        _wait(name)
        node = _garage(name, "node", "id", "-q").strip().split("@", 1)[0]
        _garage(name, "layout", "assign", "-z", "dev", "-c", "1G", node)
        _garage(name, "layout", "apply", "--version", "1")
        key_id, secret = "GK" + secrets.token_hex(12), secrets.token_hex(32)
        _garage(name, "key", "import", "--yes", "-n", "metrilark-copy", key_id, secret)
        _garage(name, "bucket", "create", BUCKET)
        _garage(name, "bucket", "allow", "--read", "--write", "--owner", BUCKET, "--key", key_id)
        published = subprocess.check_output(["docker", "port", name, "3900"], text=True)
        port = int(published.strip().splitlines()[0].rsplit(":", 1)[1])
        yield Garage(name, port, key_id, secret)
    finally:
        subprocess.run(["docker", "rm", "-f", "-v", name], check=True, capture_output=True)


def _sql(container: str, database: str, statement: str) -> str:
    return subprocess.check_output(
        ["docker", "exec", container, "psql", "-U", "postgres", "-d", database, "-Atc", statement],
        text=True,
    ).strip()


# What a `lifecycle/` object may say: identifiers, the event and its time only.
BODY_KEYS = {"lifecycle_seq", "deletion_job_id", "target", "event", "at"}
KEY = re.compile(r"lifecycle/(\d+)-([0-9a-f-]{36})-(scheduled|cancelled|deleted)\.json")


def check_bucket(store: Garage, container: str, database: str) -> int:
    """Every object of `lifecycle/` matches a committed lifecycle_event and
    carries no personal data; returns how many there are."""
    s3 = store.client()
    keys = [o["Key"] for o in s3.list_objects_v2(Bucket=store.bucket, Prefix="lifecycle/").get("Contents", [])]
    assert keys, "no lifecycle/ object written"
    unapplied = 0
    for key in keys:
        match = KEY.fullmatch(key)
        assert match, key
        seq, job, event = match.groups()
        body = json.loads(s3.get_object(Bucket=store.bucket, Key=key)["Body"].read())
        assert set(body) == BODY_KEYS and set(body["target"]) == {"kind", "id"}, body
        assert (body["lifecycle_seq"], body["deletion_job_id"], body["event"]) == (int(seq), job, event)
        assert "@" not in json.dumps(body), "no addresses in the copy"
        row = _sql(container, database, f"SELECT deletion_job_id||'|'||event||'|'||target_id FROM public.lifecycle_event WHERE lifecycle_seq={int(seq)}")
        if not row:
            # PUT landed, COMMIT did not (a paused Garage answered after the
            # timeout): the runner of 4-06 applies such a cancel from the copy.
            assert event == "cancelled", key
            assert _sql(container, database, f"SELECT count(*) FROM public.deletion_job WHERE id='{job}'") == "1", key
            unapplied += 1
            continue
        assert row == f"{job}|{event}|{body['target']['id']}", (key, row)
    print(f"lifecycle-copy PASS objects={len(keys)} unapplied={unapplied} on Garage")
    return len(keys)
