#!/usr/bin/env python3
"""Independent pre-QEMU writer owner: pipe EOF stops/reaps its exact child."""
from __future__ import annotations

import hashlib
import json
import os
import re
import select
import subprocess
import sys
import time
from pathlib import Path
from typing import Callable

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from vm.control import RUNTIME, Blocked, owned_path
from vm.disk import MONITOR_HEADROOM, require_space
from vm.lifecycle import private_directory, write_owned_json


def owner_present() -> bool:
    readable, _, _ = select.select([sys.stdin], [], [], 0)
    return not readable  # The owner sends no commands; readable means EOF.


def execute_writer(argv: list[str], *, allocation: int, timeout: float,
                   owner_alive: Callable[[], bool] = owner_present) -> str:
    require_space(allocation, phase=f"guardian before {argv[0]}")
    if not owner_alive():
        raise Blocked("bootstrap owner pipe closed before writer start")
    child = subprocess.Popen(argv, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    started = time.monotonic()
    try:
        while True:
            try:
                output, errors = child.communicate(timeout=0.2)
                break
            except subprocess.TimeoutExpired:
                if not owner_alive():
                    raise Blocked("bootstrap owner pipe EOF; stop owned writer")
                require_space(MONITOR_HEADROOM, phase=f"guardian running {argv[0]}")
                if time.monotonic() - started >= timeout:
                    raise Blocked("owned writer operation timed out")
        if not owner_alive():
            raise Blocked("bootstrap owner pipe EOF before operation completion")
        require_space(MONITOR_HEADROOM, phase=f"guardian after {argv[0]}")
        if child.returncode:
            raise Blocked(f"owned writer failed ({child.returncode}): {errors[-1200:]}")
        return output
    finally:
        if child.poll() is None:
            child.kill()  # This unreaped Popen child cannot have its PID reused.
            child.wait(timeout=10)


def claim_paths(paths: list[str], directory: Path) -> list[Path]:
    claimed = [owned_path(Path(path), directory) for path in paths]
    if any(path.exists() or path.is_symlink() for path in claimed):
        raise Blocked("refusing a pre-existing bootstrap output claim")
    return claimed


def cleanup_claimed(paths: list[Path]) -> None:
    for path in paths:
        if path.exists() or path.is_symlink():
            if path.lstat().st_uid != os.getuid() or path.is_dir():
                raise Blocked("bootstrap cleanup output type/owner changed")
            path.unlink()  # Only names proven absent before this guardian's writer.


def remove_verified_container(name: str, run_id: str, image: str) -> None:
    inspected = subprocess.run(["docker", "inspect", name], capture_output=True, text=True, timeout=15, check=False)
    if inspected.returncode:
        if "No such object" in inspected.stderr or "No such container" in inspected.stderr:
            return
        raise Blocked("cannot verify extraction container absence for cleanup")
    records = json.loads(inspected.stdout)
    if len(records) != 1:
        raise Blocked("extraction cleanup found an ambiguous container")
    record = records[0]
    if (record["Config"]["Labels"].get("metrilark.spike.vm") != run_id
            or record["Name"] != "/" + name or record["Config"]["Image"] != image
            or not re.fullmatch(r"[0-9a-f]{64}", record["Id"])):
        raise Blocked("refusing extraction cleanup after container ownership mismatch")
    result = subprocess.run(["docker", "rm", "-v", record["Id"]], capture_output=True, text=True, timeout=15, check=False)
    if result.returncode:
        raise Blocked("verified extraction container cleanup failed")


def extract(config: dict, directory: Path) -> dict:
    from vm.bootstrap import IMAGE
    if config["image"] != IMAGE:
        raise Blocked("extraction must use the pinned local image")
    run_id = config["run_id"]
    name = f"metrilark-spike-clickhouse-300-extract-{run_id}"
    binary = owned_path(directory / "clickhouse", directory)
    claimed = claim_paths([str(binary)], directory)
    existed = subprocess.run(["docker", "inspect", name], capture_output=True, timeout=15, check=False)
    if existed.returncode == 0:
        raise Blocked("refusing a pre-existing extraction container name")
    container_claimed = False
    success = False
    try:
        execute_writer(["docker", "image", "inspect", IMAGE], allocation=0, timeout=30)
        container_claimed = True
        identifier = execute_writer(["docker", "create", "--name", name, "--label", f"metrilark.spike.vm={run_id}",
                                     "--network", "none", "--entrypoint", "/bin/true", IMAGE], allocation=0, timeout=30).strip()
        inspected = json.loads(execute_writer(["docker", "inspect", identifier], allocation=0, timeout=30))[0]
        if inspected["Config"]["Labels"].get("metrilark.spike.vm") != run_id:
            raise Blocked("extraction container label differs from this operation")
        image = json.loads(execute_writer(["docker", "image", "inspect", inspected["Image"]], allocation=0, timeout=30))[0]
        if image["Architecture"] != "arm64":
            raise Blocked("extraction requires the pinned arm64 image")
        execute_writer(["docker", "cp", f"{identifier}:/usr/bin/clickhouse", str(binary)],
                       allocation=config["allocation"], timeout=config["timeout"])
        with binary.open("rb") as source:
            digest = hashlib.file_digest(source, "sha256").hexdigest()
        if not owner_present():
            raise Blocked("bootstrap owner died before extracted binary acceptance")
        success = True
        return {"requested_image": IMAGE, "image_id": inspected["Image"],
                "architecture": image["Architecture"], "binary_sha256": digest}
    finally:
        try:
            if container_claimed:
                remove_verified_container(name, run_id, IMAGE)
        finally:
            if not success:
                cleanup_claimed(claimed)


def perform(config: dict, directory: Path) -> dict:
    if config["kind"] == "extract":
        return extract(config, directory)
    if config["kind"] == "download":
        return download_artifact(config, directory)
    if config["kind"] == "disk-image":
        return create_disk_transaction(config, directory)
    if config["kind"] != "command":
        raise Blocked("unknown bootstrap guardian operation")
    claimed = claim_paths(config["cleanup_paths"], directory)
    try:
        output = execute_writer(config["argv"], allocation=config["allocation"], timeout=config["timeout"])
        return {"stdout": output}
    except BaseException:
        cleanup_claimed(claimed)
        raise


def download_artifact(config: dict, directory: Path) -> dict:
    target = owned_path(Path(config["target"]), directory)
    if target.exists() or target.is_symlink():
        raise Blocked("refusing an existing download target")
    claimed = claim_paths([config["partial"]], directory)
    try:
        output = execute_writer([sys.executable, str(Path(__file__).with_name("download.py")), config["configuration_path"]],
                                allocation=1024**3, timeout=config["timeout"])
        return json.loads(output)
    except BaseException:
        cleanup_claimed(claimed)
        raise


def create_disk_transaction(config: dict, directory: Path) -> dict:
    from vm.bootstrap import QEMU_IMG
    disk = owned_path(directory / "guest.qcow2", directory)
    source = owned_path(Path(config["source"]), directory)
    if type(config["disk_gib"]) is not int or not 16 <= config["disk_gib"] <= 128:
        raise Blocked("disk transaction capacity is outside the bounded envelope")
    claimed = claim_paths([str(disk)], directory)
    committed = False
    try:
        source_info = json.loads(execute_writer([str(QEMU_IMG), "info", "--output=json", str(source)], allocation=0, timeout=30))
        execute_writer([str(QEMU_IMG), "convert", "-f", "qcow2", "-O", "qcow2", str(source), str(disk)],
                       allocation=int(source_info["virtual-size"]) + 512 * 1024**2, timeout=120)
        execute_writer([str(QEMU_IMG), "resize", str(disk), f"{config['disk_gib']}G"], allocation=256 * 1024**2, timeout=60)
        actual = json.loads(execute_writer([str(QEMU_IMG), "info", "--output=json", str(disk)], allocation=0, timeout=30))
        if actual.get("virtual-size") != config["disk_gib"] * 1024**3 or actual.get("backing-filename"):
            raise Blocked("converted/resized disk verification failed")
        if not owner_present():
            raise Blocked("bootstrap owner died before disk transaction commit")
        committed = True
        return {"image_info": actual, "transaction": "convert-resize-verify"}
    finally:
        if not committed:
            cleanup_claimed(claimed)


def main() -> None:
    configuration = Path(sys.argv[1])
    config = json.loads(configuration.read_text())
    config["configuration_path"] = str(configuration)
    directory = owned_path(Path(config["directory"]), RUNTIME)
    private_directory(directory)
    owned_path(configuration, directory)
    if not re.fullmatch(r"[0-9a-f]{32}", config["run_id"]) or directory.name != config["run_id"]:
        raise Blocked("writer guardian requires its private UUID runtime directory")
    try:
        result = {"status": "DONE", "result": perform(config, directory)}
    except BaseException as error:
        result = {"status": "BLOCKED", "error": str(error)}
    terminal = directory / f"writer-{config['operation_id']}.terminal.json"
    write_owned_json(terminal, result, config["run_id"], create=True)
    try:
        print(json.dumps(result), flush=True)
    except BrokenPipeError:
        pass  # Owner is gone; exact child/container/output cleanup already finished.


if __name__ == "__main__":
    main()
