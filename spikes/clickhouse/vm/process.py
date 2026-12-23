"""Controller side of the private QEMU guardian pipe."""
from __future__ import annotations

import json
import select
import signal
import subprocess
import sys
from pathlib import Path
from typing import Callable

from vm.control import Blocked
from vm.lifecycle import write_owned_json, stop_safe_cleanup, raise_if_stopped, prefer_failure


class OwnedQemu:
    def __init__(self, directory: Path, config: dict,
                 *, on_created: Callable[[OwnedQemu],None] | None = None) -> None:
        raise_if_stopped()
        path = directory / f"supervisor-{config['boot_number']}.json"
        write_owned_json(path, config, config["run_id"], create=True)
        self.guardian: subprocess.Popen | None = None
        self.returncode: int | None = None
        self.fault: dict | None = None
        self.cleanup_outcome: dict | None = None
        self.started=False
        self.startup_attempted=False
        self.pid=0
        if on_created is not None:
            on_created(self)  # Retain ownership before spawn/initial-handshake interruption.
        try:
            self.startup_attempted=True
            self.guardian = subprocess.Popen(
                [sys.executable, str(Path(__file__).with_name("supervisor.py")), str(path)],
                cwd=directory, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                stderr=subprocess.DEVNULL, text=True, start_new_session=True)
            self.accept_started(self.receive())
        except BaseException as original:
            failure=original
            try:
                self.cleanup_outcome=self.shutdown()
            except BaseException as cleanup_error:
                self.cleanup_outcome={"status":"UNCONFIRMED","operation":"startup_shutdown",
                                      "error":str(cleanup_error)}
                failure=prefer_failure(failure,cleanup_error)
            try:
                with stop_safe_cleanup(reraise_latched=False):
                    self.owner_close()  # EOF is fallback only if requested shutdown was unconfirmed.
            except BaseException as close_error:
                self.cleanup_outcome={"status":"UNCONFIRMED","operation":"startup_owner_close",
                                      "error":str(close_error)}
                failure=prefer_failure(failure,close_error)
            raise failure

    def accept_started(self, initial: dict) -> None:
        if initial.get("event") != "started" or type(initial.get("pid")) is not int or initial["pid"] <= 0:
            raise Blocked(f"QEMU supervisor did not start: {initial}")
        self.pid=initial["pid"]
        self.started=True

    def receive(self) -> dict:
        assert self.guardian is not None
        assert self.guardian.stdout is not None
        readable, _, _ = select.select([self.guardian.stdout], [], [], 20)
        if not readable:
            raise Blocked("QEMU supervisor did not respond within 20s")
        line = self.guardian.stdout.readline()
        if not line:
            raise Blocked("QEMU supervisor exited without a terminal response")
        return json.loads(line)

    def poll(self) -> int | None:
        assert self.guardian is not None
        if self.guardian.poll() is None:
            return None
        if self.returncode is None:
            terminal = self.receive()
            self.returncode = terminal.get("returncode")
            if self.returncode is None:
                raise Blocked(f"QEMU supervisor stopped without known child state: {terminal}")
        return self.returncode

    def hard_cut(self) -> dict:
        raise_if_stopped()
        if self.poll() is not None:
            raise Blocked(f"INVALID_FAULT: child already exited ({self.returncode})")
        assert self.guardian is not None and self.guardian.stdin is not None
        self.guardian.stdin.write(json.dumps({"command": "cut"}) + "\n")
        self.guardian.stdin.flush()
        result = self.receive()
        self.guardian.wait(timeout=20)
        if result.get("event") != "cut":
            self.returncode = result.get("returncode")
            raise Blocked(f"INVALID_FAULT: {result}")
        self.fault = result["fault"]
        self.returncode = self.fault["returncode"]
        return self.fault

    def owner_close(self) -> None:
        if self.guardian is None:
            return
        if self.guardian.stdin is not None and not self.guardian.stdin.closed:
            self.guardian.stdin.close()
        self.guardian.wait(timeout=20)

    def shutdown(self) -> dict:
        """Requested cleanup of the owned child; permitted after admission stops."""
        if self.cleanup_outcome is not None:
            if self.cleanup_outcome.get("status") != "STOPPED":
                raise Blocked("owned startup cleanup remains unconfirmed: "+str(self.cleanup_outcome))
            return self.cleanup_outcome
        if self.guardian is None:
            if self.startup_attempted:
                raise Blocked("guardian launch attempted without a confirmed handle")
            return {"status":"NOT_STARTED","operation":"no_guardian_launch"}
        if self.started:
            code=self.poll()
            if code is not None:
                return {"status":"STOPPED","operation":"already_exited","returncode":code}
        elif self.guardian.poll() is not None:
            raise Blocked("guardian exited before startup shutdown could be requested")
        assert self.guardian.stdin is not None
        # The one started frame may be pending, consumed or already accepted.
        # Queue cleanup first; only an observed optional started frame warrants
        # another read. Never wait for a replacement started event.
        self.guardian.stdin.write(json.dumps({"command":"shutdown"})+"\n")
        self.guardian.stdin.flush()
        result={}
        for _message in range(2):
            result=self.receive()
            if result.get("event") == "started":
                if self.started:
                    raise Blocked("duplicate started event during requested shutdown")
                self.accept_started(result)
                continue
            break
        self.guardian.wait(timeout=20)
        cleanup=result.get("cleanup")
        if (result.get("event") != "shutdown" or not isinstance(cleanup,dict)
                or cleanup.get("status") != "STOPPED" or cleanup.get("operation") != "requested_shutdown"
                or cleanup.get("returncode") != -signal.SIGKILL):
            raise Blocked("owned requested shutdown was not confirmed: "+str(result))
        termination=cleanup.get("termination")
        if (not isinstance(termination,dict) or type(termination.get("pid")) is not int or termination["pid"] <= 0
                or termination.get("returncode") != -signal.SIGKILL
                or (self.started and termination["pid"] != self.pid)):
            raise Blocked("requested shutdown ACK does not identify the exact owned child")
        self.pid=termination["pid"]
        self.started=True
        self.returncode=cleanup["returncode"]
        self.cleanup_outcome=cleanup
        return cleanup
