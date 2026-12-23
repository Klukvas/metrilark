#!/usr/bin/env python3
"""Own/reap QEMU and kill that exact child if the controller's private pipe closes."""
from __future__ import annotations

import json
import os
import select
import signal
import stat
import subprocess
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from harness import stamp
from vm.bootstrap import QEMU
from vm.control import RUNTIME, Blocked, owned_path, validate_identity
from vm.lifecycle import private_directory, write_owned_json
from vm.disk import RUNTIME_HEADROOM, require_space


def emit(value: dict) -> None:
    sys.stdout.write(json.dumps(value) + "\n")
    sys.stdout.flush()


def cut_child(child: subprocess.Popen, config: dict) -> dict:
    if child.poll() is not None:
        raise Blocked(f"INVALID_FAULT: QEMU exited naturally before cut ({child.returncode})")
    # This exact unreaped Popen child cannot have its PID reused. Its argv/name/disk
    # were validated at spawn and QMP/ps are checked by the controller before ACK.
    arguments = child.args
    if not isinstance(arguments, (list, tuple)) or not all(isinstance(argument, str) for argument in arguments):
        raise Blocked("owned QEMU child argv is not the expected explicit string argument list")
    validate_identity(config["name"], config["run_id"], Path(config["disk"]),
                      Path(config["directory"]), " ".join(str(argument) for argument in arguments), child.pid, child.pid)
    issued = time.monotonic_ns()
    child.kill()
    returned = time.monotonic_ns()
    child.wait(timeout=10)
    confirmed = time.monotonic_ns()
    if child.returncode != -signal.SIGKILL:
        raise Blocked(f"INVALID_FAULT: expected SIGKILL death, observed returncode={child.returncode}")
    return {"signal": "SIGKILL", "pid": child.pid, "issued_monotonic_ns": issued,
            "kill_call_before_monotonic_ns": issued, "kill_call_after_monotonic_ns": returned,
            "confirmed_dead_monotonic_ns": confirmed, "returncode": child.returncode}


def secure_qmp(directory: Path, child: subprocess.Popen) -> None:
    path = directory / "qmp.sock"
    deadline = time.monotonic() + 10
    while not path.exists():
        require_space(RUNTIME_HEADROOM, phase="waiting for private QMP bootstrap")
        if child.poll() is not None or time.monotonic() >= deadline:
            raise Blocked("private QEMU did not create its Unix QMP socket")
        time.sleep(0.01)
    descriptor = os.open(directory, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        before = os.stat("qmp.sock", dir_fd=descriptor, follow_symlinks=False)
        if not stat.S_ISSOCK(before.st_mode) or before.st_uid != os.getuid():
            raise Blocked("QMP socket type/owner mismatch before securing permissions")
        os.chmod("qmp.sock", 0o600, dir_fd=descriptor, follow_symlinks=False)
        after = os.stat("qmp.sock", dir_fd=descriptor, follow_symlinks=False)
        if ((before.st_dev, before.st_ino) != (after.st_dev, after.st_ino)
                or not stat.S_ISSOCK(after.st_mode) or after.st_uid != os.getuid()
                or stat.S_IMODE(after.st_mode) != 0o600):
            raise Blocked("QMP socket changed while securing permissions")
    finally:
        os.close(descriptor)


def terminal(config: dict, status: str, **extra: object) -> None:
    value = {"status": status, "updated_at": stamp(), "guardian_pid": os.getpid(), **extra}
    path = Path(config["directory"]) / "terminal.json"
    write_owned_json(path, value, config["run_id"], create=not path.exists())
    if config.get("status_path"):
        status_path = Path(config["status_path"])
        prior = json.loads(status_path.read_text())
        public_status = "BLOCKED" if prior.get("status") == "BLOCKED" and status == "STOPPED" else status
        write_owned_json(status_path, {**prior, **value, "status": public_status}, config["run_id"])


def controller_request(child: subprocess.Popen, config: dict, request: str) -> dict | None:
    command=json.loads(request) if request else None
    if command not in (None,{"command":"cut"},{"command":"shutdown"}):
        raise Blocked("unknown private supervisor request")
    fault = cut_child(child, config)
    if not request:
        terminal(config, "OWNER_LOST", fault=fault)
        return None
    if command == {"command":"shutdown"}:
        cleanup={"status":"STOPPED","operation":"requested_shutdown","returncode":fault["returncode"],
                 "termination":fault}
        terminal(config,"STOPPED",cleanup=cleanup)
        return {"event":"shutdown","cleanup":cleanup}
    terminal(config, "STOPPED", fault=fault)
    return {"event": "cut", "fault": fault}


def main() -> None:
    configuration = Path(sys.argv[1])
    config = json.loads(configuration.read_text())
    directory = owned_path(Path(config["directory"]), RUNTIME)
    private_directory(directory)
    owned_path(configuration, directory)
    owned_path(Path(config["log"]), directory)
    if config["argv"][0] != str(QEMU) or Path(config["disk"]) != directory / "guest.qcow2":
        raise Blocked("supervisor QEMU ownership configuration is invalid")
    child = None
    try:
        require_space(RUNTIME_HEADROOM, phase="guardian pre-launch allocation guard")
        with Path(config["log"]).open("ab") as output:
            child = subprocess.Popen(config["argv"], cwd=directory, stdin=subprocess.DEVNULL,
                                     stdout=output, stderr=subprocess.STDOUT, umask=0o077)
        secure_qmp(directory, child)
        emit({"event": "started", "pid": child.pid})
        checked_disk_at = time.monotonic()
        while True:
            if time.monotonic() - checked_disk_at >= 1:
                require_space(RUNTIME_HEADROOM, phase="owned VM live allocation monitor")
                checked_disk_at = time.monotonic()
            if child.poll() is not None:
                terminal(config, "EXITED", returncode=child.returncode)
                emit({"event": "exited", "returncode": child.returncode})
                return
            readable, _, _ = select.select([sys.stdin], [], [], 0.1)
            if not readable:
                continue
            request = sys.stdin.readline()
            result = controller_request(child, config, request)
            if result is not None:
                emit(result)
            return
    except BaseException as error:
        if child is not None and child.poll() is None:
            cut_child(child, config)
        terminal(config, "BLOCKED", error=str(error))
        emit({"event": "invalid", "error": str(error),
              "returncode": child.returncode if child is not None else None})


if __name__ == "__main__":
    # Parent SIGTERM is delivered through the pipe lifetime, not to this new session.
    main()
