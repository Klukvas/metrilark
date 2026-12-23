#!/usr/bin/env python3
"""Keep a separate full-profile VM alive; every heavy action requires its parent gate."""
from __future__ import annotations

import argparse
import json
import shutil
import sys
import time
import uuid
from pathlib import Path

# Direct script invocation from the repository root, without a package install.
sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from harness import ROOT, Client, stamp
from powercut import ready
from vm.bootstrap import prepare
from vm.control import RUNTIME, Blocked, Resources, require_gate
from vm.guest import Guest
from vm.lifecycle import (OwnerStopped, metadata_target, private_directory,
                          termination_signals, write_owned_json, stop_safe_cleanup)


def write_json(path: Path, value: dict, run_id: str, *, create: bool = False) -> None:
    write_owned_json(path, value, run_id, create=create)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--parent-gate", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True,
                        help="resource metadata JSON inside vm/runtime; refreshed every 30 seconds")
    parser.add_argument("--memory-mib", type=int, default=16384)
    parser.add_argument("--cpus", type=int, default=4)
    parser.add_argument("--disk-gib", type=int, default=128)
    parser.add_argument("--clickhouse-memory-mib", type=int, default=12288)
    parser.add_argument("--http-port", type=int, help="optional fixed loopback port; default is an available random port")
    arguments = parser.parse_args()
    require_gate(arguments, "full-bootstrap")
    resources = Resources(arguments.cpus, arguments.memory_mib,
                          arguments.disk_gib, arguments.clickhouse_memory_mib)
    output = arguments.output.absolute()
    if output.exists() or output.is_symlink():
        raise Blocked("refusing to overwrite existing full VM resource metadata")
    output = metadata_target(output)
    directory = RUNTIME / uuid.uuid4().hex
    private_directory(directory)
    write_json(output, {"status": "STARTING", "directory": str(directory.relative_to(ROOT))},
               directory.name, create=True)
    with termination_signals():
        serve(arguments, resources, output, directory)


def serve(arguments: argparse.Namespace, resources: Resources, output: Path, directory: Path) -> None:
    require_gate(arguments, "full-bootstrap")
    guest = None
    try:
        bootstrap = prepare(directory, directory.name, resources)
        write_json(directory / "bootstrap.json", bootstrap, directory.name, create=True)
        guest = Guest(directory, directory.name, resources, http_port=arguments.http_port, status_path=output)
        guest.boot()
        guest.install(preserve_dirty_pages=False)
        client = Client(directory / "queries", port=guest.http_port, user="default")
        ready(client)
        version = client.scalar("SELECT version()")
        if version != "26.8.36.3":
            raise Blocked(f"guest ClickHouse differs from pinned version: {version}")
        server_uuid = client.scalar("SELECT toString(serverUUID())")
        uuid.UUID(server_uuid)
        boot_id = guest.boot_id()
        client.query("CREATE DATABASE spike_vm_identity")
        client.query("CREATE TABLE spike_vm_identity.binding (run_id String,boot_id String) ENGINE=Memory")
        client.query("INSERT INTO spike_vm_identity.binding VALUES ({run:String},{boot:String})",
                     params={"run": directory.name, "boot": boot_id})
        settings = client.rows("SELECT name,value FROM system.server_settings "
                               "WHERE name IN ('max_server_memory_usage','background_pool_size')")
        write_json(directory / "settings.json", {"version": version, "server_uuid": server_uuid,
                   "boot_id": boot_id, "settings": settings,
                   "query_logging_scope": "synthetic measurement only; full preflight must verify exact QueryFinish metrics before load",
                   "query_log_probe_owner": "full.probe_query_log"}, directory.name, create=True)
        filesystem = guest.ssh("findmnt -J -T /var/lib/clickhouse; lsblk -J -o NAME,SERIAL,FSTYPE,MOUNTPOINTS")
        write_json(directory / "filesystem.json", {"observed": filesystem}, directory.name, create=True)
        while True:
            actual = guest.collect_resources()
            identity = client.rows("SELECT run_id,boot_id FROM spike_vm_identity.binding")
            if (identity != [{"run_id": directory.name, "boot_id": boot_id}]
                    or actual["boot_id"] != boot_id
                    or client.scalar("SELECT toString(serverUUID())") != server_uuid
                    or client.scalar("SELECT version()") != version):
                raise Blocked("same-endpoint ClickHouse/guest runtime binding changed")
            if actual["cgroup_memory_max"] != resources.clickhouse_memory_mib * 1024**2:
                raise Blocked("actual ClickHouse service cgroup hard limit differs from requested budget")
            if actual["cpu_count"] != resources.cpus:
                raise Blocked("actual guest CPU count differs from requested resources")
            if shutil.disk_usage(ROOT).free < 10 * 1024**3:
                raise Blocked("host free disk fell below 10 GiB; stop full work before continuing")
            refreshed_at = stamp()
            metadata = {**actual, "updated_at": refreshed_at, "refreshed_at": refreshed_at, "status": "SERVING",
                        "server_uuid": server_uuid, "server_version": version,
                        "identity_table": "spike_vm_identity.binding",
                        "directory": str(directory.relative_to(ROOT)), "run_id": directory.name,
                        "evidence": [str((directory / name).relative_to(ROOT)) for name in
                                     ("bootstrap.json", "settings.json", "filesystem.json")],
                        "isolation": "separate full VM/disk; never reset during full measurements",
                        "resource_collection": "refreshed every 30s by owning serve process via Guest.collect_resources"}
            write_json(output, metadata, directory.name)
            print(f"WIP | role=developer | phase=verify | action=full VM serving port={guest.http_port} resources={output}", flush=True)
            time.sleep(30)
    except OwnerStopped as stopped:
        with stop_safe_cleanup():
            prior = json.loads(output.read_text())
            write_json(output, {**prior, "status": "STOPPING", "signal": stopped.signum}, directory.name)
        raise
    except Exception as error:
        write_json(output, {"status": "BLOCKED", "error": str(error),
                            "directory": str(directory.relative_to(ROOT))}, directory.name)
        raise
    finally:
        with stop_safe_cleanup():
            cleanup={"status":"NOT_STARTED","operation":"no_guest_created"}
            try:
                if guest is not None:
                    cleanup=guest.close()
            except Exception as error:
                write_json(output, {"status": "BLOCKED", "error": f"cleanup unconfirmed: {error}"}, directory.name)
                raise
            else:
                prior = json.loads(output.read_text())
                status = prior["status"] if prior.get("status") in {"BLOCKED", "EXITED", "OWNER_LOST"} else "STOPPED"
                write_json(output, {**prior, "status": status, "stopped_at": stamp(),"cleanup":cleanup}, directory.name)


if __name__ == "__main__":
    main()
