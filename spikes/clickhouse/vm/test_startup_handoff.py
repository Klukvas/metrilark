"""A stop in the initial handshake, with real boot/protocol/terminal methods."""
from __future__ import annotations

import contextvars
import io
import json
import signal
import tempfile
import unittest
import uuid
from argparse import Namespace
from pathlib import Path
from typing import Any
from unittest.mock import Mock, patch

from vm.control import RUNTIME, Resources
from vm.guest import Guest
from vm.lifecycle import OwnerStopped, termination_signals, write_owned_json
from vm.process import OwnedQemu
from vm.serve import serve
from vm.supervisor import controller_request


class StartupHandoffTests(unittest.TestCase):
    def test_initial_started_wait_stop_keeps_owned_handle_and_confirms_requested_cleanup(self) -> None:
        self.run_handoff("pending")

    def test_consumed_or_accepted_start_frame_does_not_require_a_second_started_event(self) -> None:
        for boundary in ("before-parse","before-accept","accepted"):
            with self.subTest(boundary=boundary):
                self.run_handoff(boundary)

    def run_handoff(self,boundary: str) -> None:
        RUNTIME.mkdir(parents=True,exist_ok=True)
        with tempfile.TemporaryDirectory(prefix="unit-startup-",dir=RUNTIME) as temporary:
            directory=Path(temporary)/uuid.uuid4().hex
            directory.mkdir(mode=0o700)
            output=directory/"resources.json"
            write_owned_json(output,{"status":"STARTING"},directory.name,create=True)
            child=Mock(pid=4242,returncode=None)
            child.poll.side_effect=lambda:child.returncode
            child.kill.side_effect=lambda:setattr(child,"returncode",-signal.SIGKILL)
            child.wait.return_value=-signal.SIGKILL
            guardian=Mock()
            guardian.poll.return_value=None
            guardian.wait.return_value=0
            responses: list[dict]=[{"event":"started","pid":child.pid}]
            config: dict={}
            requests: list[str]=[]
            class Pipe(io.StringIO):
                processed=False
                def flush(self) -> None:
                    request=self.getvalue().strip()
                    if request and not self.processed:
                        requests.append(request)
                        result=contextvars.Context().run(controller_request,child,config,request)
                        assert result is not None
                        responses.append(result)
                        self.processed=True
                def close(self) -> None:
                    if not self.processed:
                        contextvars.Context().run(controller_request,child,config,"")
                    super().close()
            pipe=Pipe()
            guardian.stdin=pipe
            def spawned(argv: list[str],**_kwargs: object) -> Mock:
                config.update(json.loads(Path(argv[-1]).read_text()))
                child.args=config["argv"]
                return guardian
            stopped=False
            def stop() -> None:
                nonlocal stopped
                stopped=True
                handler=signal.getsignal(signal.SIGTERM)
                assert callable(handler)
                handler(signal.SIGTERM,None)
            class Output:
                def readline(self) -> str:
                    if boundary == "pending" and not stopped:
                        stop()
                    return json.dumps(responses.pop(0))+"\n" if responses else ""
            guardian.stdout=Output()
            real_loads=json.loads
            started_line=json.dumps({"event":"started","pid":child.pid})+"\n"
            def loads(value: Any,*args: Any,**kwargs: Any) -> Any:
                if boundary == "before-parse" and value == started_line and not stopped:
                    stop()  # Real receive already consumed readline; parsing has not started.
                return real_loads(value,*args,**kwargs)
            real_accept=OwnedQemu.accept_started
            def accept(process: OwnedQemu,message: dict) -> None:
                if boundary == "before-accept" and not stopped:
                    stop()  # Real receive parsed and consumed the only started frame.
                real_accept(process,message)
                if boundary == "accepted" and not stopped:
                    stop()
            guest=Guest.__new__(Guest)
            guest.directory=directory
            guest.run_id=directory.name
            guest.resources=Resources(4,16384,128,12288)
            guest.status_path=output
            guest.name="metrilark-300-"+directory.name
            guest.disk=directory/"guest.qcow2"
            guest.qmp_socket=directory/"qmp.sock"
            guest.http_port=19001
            guest.ssh_port=19002
            guest.process=None
            guest.boot_number=0
            with (patch("vm.serve.require_gate"),patch("vm.serve.prepare",return_value={"prepared":True}),
                  patch("vm.serve.Guest",return_value=guest),patch("vm.guest.require_space"),
                  patch("vm.process.subprocess.Popen",side_effect=spawned),
                  patch("vm.process.select.select",side_effect=lambda *_args:([guardian.stdout],[],[])),
                  patch("vm.process.json.loads",side_effect=loads),patch.object(OwnedQemu,"accept_started",new=accept),
                  self.assertRaises(OwnerStopped) as caught):
                with termination_signals():
                    serve(Namespace(parent_gate=None,http_port=None),guest.resources,output,directory)
            self.assertEqual(caught.exception.signum,signal.SIGTERM)
            self.assertEqual(json.loads(output.read_text())["status"],"STOPPED")
            self.assertEqual(json.loads(output.read_text())["cleanup"]["operation"],"requested_shutdown")
            self.assertEqual(json.loads((directory/"terminal.json").read_text())["status"],"STOPPED")
            self.assertEqual([json.loads(item) for item in requests],[{"command":"shutdown"}])
            self.assertIsNotNone(guest.process)
            child.kill.assert_called_once()
            child.wait.assert_called_once()
            guardian.wait.assert_called()
