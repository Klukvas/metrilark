"""Prepare the separate backup experiment after explicit parent resource GO.

Removes only this spike's recorded failed restore containers/volumes. Original
source data and the failed source backup remain intact. Never run during HOLD.
"""

from __future__ import annotations

import argparse
import json
import os
import time
from pathlib import Path
from typing import Any

from harness import COMPOSE, PROJECT, ROOT, Client, command, container, stamp
from vm.control import require_gate


def prepare(gate: Path, output: Path) -> None:
    require_gate(argparse.Namespace(parent_gate=gate), "backup")
    if not output.resolve().is_relative_to(ROOT):
        raise ValueError("output outside spike")
    if output.exists() and any(output.iterdir()):
        raise FileExistsError("refusing existing preparation evidence")
    output.mkdir(parents=True, exist_ok=True)
    baseline_config = ROOT / "runtime/source-config/config.d/spike.xml"
    if baseline_config.is_file():
        (output / "original-backup-source-server.xml").write_bytes(
            baseline_config.read_bytes()
        )
    records: list[dict[str, Any]] = []
    source = container()
    own = [source]
    for service in ["backup-src", "restore", "backup-restore"]:
        own.append(container(service))
    inspected = json.loads(command(["docker", "inspect", *own], text=True).stdout)
    failed_restore = ROOT / "results/backup/backup/restore.json"
    if failed_restore.is_file():
        expected_tool_id = json.loads(failed_restore.read_text())["command"][2]
        if container("backup-restore") != expected_tool_id:
            raise RuntimeError(
                "failed restore tool ID changed; refuse cleanup without a new owned resource manifest"
            )
    (output / "cleanup-intent.json").write_text(
        json.dumps(
            {
                "at": stamp(),
                "parent_gate": json.loads(gate.read_text()),
                "owned_container_inspect": inspected,
                "preserve_source": source,
                "remove_services_only": ["restore", "backup-restore"],
                "remove_volumes_only": [
                    f"{PROJECT}_restored",
                    f"{PROJECT}_restored-config",
                ],
            },
            indent=2,
        )
        + "\n"
    )
    paused = [item["Id"] for item in inspected if item["State"]["Paused"]]
    if paused:
        command(["docker", "unpause", *paused], text=True).check_returncode()
    client = Client(output / "queries")
    for role in [
        "query_ro",
        "worker",
        "builder",
        "maint",
        "maint_candidate",
        "backup_reader",
    ]:
        client.query(f"ALTER USER {role} SETTINGS log_queries=0 CONST")
    client.query(
        "ALTER USER worker SETTINGS log_queries=0 CONST,receive_timeout=60,send_timeout=60,async_insert=0"
    )
    role_settings = {
        role: Client(output / "queries", user=role).rows(
            "SELECT name,value,readonly FROM system.settings WHERE name IN ('log_queries','readonly')"
        )
        for role in [
            "query_ro",
            "worker",
            "builder",
            "maint",
            "maint_candidate",
            "backup_reader",
        ]
    }
    (output / "role-settings-observed.json").write_text(
        json.dumps(role_settings, indent=2) + "\n"
    )
    assert all(
        any(row["name"] == "log_queries" and row["value"] == "0" for row in rows)
        for rows in role_settings.values()
    )
    # Exact IDs are verified by container(); no global compose down or prune.
    removed = [container("restore"), container("backup-restore")]
    command(["docker", "stop", *removed], text=True).check_returncode()
    command(["docker", "rm", *removed], text=True).check_returncode()
    for volume in [f"{PROJECT}_restored", f"{PROJECT}_restored-config"]:
        data = json.loads(
            command(["docker", "volume", "inspect", volume], text=True).stdout
        )[0]
        assert data["Labels"]["com.docker.compose.project"] == PROJECT
        command(["docker", "volume", "rm", volume], text=True).check_returncode()
        records.append({"removed_owned_volume": data})
    environment = {
        **os.environ,
        "SPIKE_SERVER_CONFIG": str(ROOT / "config/server-backup-candidate.xml"),
    }
    recreated = command(
        COMPOSE + ["up", "-d", "--force-recreate", "ch"], env=environment, text=True
    )
    recreated.check_returncode()
    for attempt in range(30):
        try:
            client.scalar("SELECT 1")
            break
        except Exception:
            if attempt == 29:
                raise
            time.sleep(1)
    ddl = client.scalar("SHOW CREATE TABLE spike_full_syntax.events_raw")
    assert "'[masked]'" not in ddl and "public_browser" in ddl
    (output / "preparation.json").write_text(
        json.dumps(
            {
                "at": stamp(),
                "parent_gate": json.loads(gate.read_text()),
                "previous_source_id": source,
                "candidate_source_id": container(),
                "removed_owned_containers": removed,
                "removed_volumes": records,
                "role_settings": role_settings,
                "unmasked_ddl_control": ddl,
                "candidate_configuration": "config/server-backup-candidate.xml",
                "product_decision_adopted": False,
            },
            indent=2,
        )
        + "\n"
    )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--parent-gate", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    arguments = parser.parse_args()
    prepare(arguments.parent_gate, arguments.output)
