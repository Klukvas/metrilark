#!/usr/bin/env python3
"""Run isolated spike profiles. Heavy profiles require an explicit parent gate file."""

from __future__ import annotations

import argparse
import json
import platform
import time
from pathlib import Path

import functional
from harness import REQUIRED, ROOT, Client, Manifest, command, container, digest
from vm.control import Blocked, require_gate


def metadata(client: Client) -> dict:
    inspected = command(["docker", "inspect", container()], text=True)
    inspected.check_returncode()
    image = json.loads(inspected.stdout)[0]
    return {
        "image_requested": image["Config"]["Image"],
        "image_id": image["Image"],
        "container_id": image["Id"],
        "host_platform": platform.platform(),
        "resources": {key: image["HostConfig"][key] for key in ["Memory", "NanoCpus"]},
        "version": client.scalar("SELECT version()"),
        "build_options": client.rows(
            "SELECT name,value FROM system.build_options WHERE name IN ('VERSION_DESCRIBE','VERSION_GITHASH')"
        ),
        "settings": client.rows(
            "SELECT name,value,changed FROM system.settings WHERE name IN "
            "('async_insert','max_threads','use_query_cache','log_formatted_queries')"
        ),
        "merge_tree_settings": client.rows(
            "SELECT name,value FROM system.merge_tree_settings WHERE name IN "
            "('number_of_mutations_to_delay','number_of_mutations_to_throw','old_parts_lifetime',"
            "'fsync_after_insert','fsync_part_directory','finished_mutations_to_keep')"
        ),
        "configuration_sha256": {
            str(path.relative_to(ROOT)): digest(path.read_bytes())
            for path in sorted((ROOT / "config").glob("*"))
        },
    }


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--profile", choices=["functional", "full", "powercut"], default="functional"
    )
    parser.add_argument("--output", type=Path, default=ROOT / "results" / "functional")
    parser.add_argument("--parent-gate", type=Path)
    parser.add_argument("--only", nargs="*")
    parser.add_argument("--full-port", type=int, default=18300)
    parser.add_argument("--full-user", default="default")
    parser.add_argument("--full-database", default="spike_full")
    parser.add_argument("--full-monthly-rows", type=int, default=15000000)
    parser.add_argument("--full-warmups", type=int, default=5)
    parser.add_argument("--full-samples", type=int, default=100)
    parser.add_argument("--full-part-cycles", type=int, default=300)
    parser.add_argument("--full-resources", type=Path)
    arguments = parser.parse_args()
    output = arguments.output.resolve()
    if not output.is_relative_to(ROOT):
        parser.error("output must stay within this spike")
    if arguments.profile != "functional":
        try:
            require_gate(arguments, arguments.profile)
        except Blocked as error:
            parser.error(str(error))
    manifest = Manifest(output)
    if arguments.profile != "functional":
        if arguments.profile == "full":
            import full

            full.run(arguments, manifest)
        else:
            import powercut

            powercut.run(arguments, manifest)
        return
    client = Client(output / "queries")
    for attempt in range(30):
        try:
            client.scalar("SELECT 1")
            break
        except Exception:
            if attempt == 29:
                raise
            time.sleep(1)
    manifest.metadata.update(metadata(client))
    functional.run(client, manifest, arguments.only)
    try:
        import security

        security.run(client, manifest, arguments.only)
    except ImportError as error:
        manifest.metadata["security_module_pending"] = str(error)
    for identifier, profile in REQUIRED.items():
        if identifier not in manifest.results:
            manifest.record(
                identifier,
                "NOT_RUN_PARENT_GATE" if profile != "functional" else "BLOCKED",
                "execute required experiment",
                None,
                blocker="parent heavy execution gate"
                if profile != "functional"
                else "experiment not yet implemented/run",
            )
    manifest.save()
    print(
        f"manifest: {manifest.path}; overall PARTIAL unless all required tests PASS",
        flush=True,
    )


if __name__ == "__main__":
    main()
