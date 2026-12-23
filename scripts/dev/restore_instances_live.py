"""Disposable Compose and Docker responses for the Rust recovery observation test."""

import json
import re
import secrets
import subprocess
import sys
from contextlib import ExitStack

IMAGE = "postgres:18.6-bookworm"


def output(*args: str, stdin: str | None = None) -> str:
    return subprocess.check_output(args, text=True, input=stdin, timeout=20)


def main() -> None:
    if sys.argv[2:] != ["ps", "--all", "--format", "{{.Service}} {{.State}} {{.ID}}"]:
        raise ValueError("the fixture supports the fixed Compose listing only")
    host = output("docker", "context", "inspect", "--format", "{{.Endpoints.docker.Host}}").strip()
    if not host.startswith("unix:///"):
        raise RuntimeError("local Docker socket required")
    docker = ["docker", "--host", host]
    project = "restore-test-" + secrets.token_hex(12)
    services = ("journal-pg-a", "worker")
    config = json.dumps({"services": {name: {"image": IMAGE} for name in services}})
    inspect = sys.argv[1]
    ids = []

    def node(name: str) -> str:
        labels = {"project": project, "service": name, "oneoff": "False",
                  "container-number": "1", "config-hash": "test"}
        options = [f"--label=com.docker.compose.{k}={v}" for k, v in labels.items()]
        cid = output(
            *docker, "run", "-d", "--pull=never", "--network=none", "--read-only",
            "--tmpfs=/var/lib/postgresql:rw,nosuid,nodev,size=8m", *options,
            "--entrypoint=/bin/sleep", IMAGE, "120",
        ).strip()
        if not re.fullmatch("[0-9a-f]{64}", cid):
            raise RuntimeError("missing container id")
        return cid

    def snapshot() -> list[str]:
        listing = output(
            *docker, "compose", "--project-name", project, "--file", "-",
            *sys.argv[2:],
            stdin=config,
        )
        if sorted(row.split()[-1] for row in listing.splitlines()) != sorted(ids):
            raise RuntimeError("unexpected project contents")
        details = output(*docker, "container", "inspect", "--format", inspect, "--", *ids)
        if details.count(f" {project} ") != len(ids):
            raise RuntimeError("wrong project")
        # Only the test's random project label is normalized for the production parser.
        return [listing, details.replace(f" {project} ", " metrilark ")]

    with ExitStack() as stack:
        for name in services:
            cid = node(name)
            stack.callback(output, *docker, "rm", "--force", "--volumes", cid)
            ids.append(cid)
        worker = ids[1]
        output(*docker, "pause", worker)
        try:
            paused = snapshot()
        finally:
            output(*docker, "unpause", worker)
        output(*docker, "stop", "--time=1", worker)
        first = snapshot()
        repeated = snapshot()
        output(*docker, "start", worker)
        output(*docker, "stop", "--time=1", worker)
        restarted = snapshot()
        output(*docker, "update", "--restart=unless-stopped", worker)
        automatic = snapshot()
        print(json.dumps([paused, first, repeated, restarted, automatic]))


if __name__ == "__main__":
    main()
