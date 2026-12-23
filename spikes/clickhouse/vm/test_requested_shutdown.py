"""Installed handler and real serve/close/terminal flow; the guardian is a stub."""
from __future__ import annotations

import io
import json
import signal
import tempfile
import unittest
from pathlib import Path
from argparse import Namespace
from unittest.mock import Mock, patch

from vm.control import RUNTIME, Resources
from vm.guest import Guest
from vm.lifecycle import OwnerStopped, termination_signals, write_owned_json
from vm.process import OwnedQemu
from vm.serve import serve
from vm.supervisor import controller_request


class RecordingPipe(io.StringIO):
    sent = ""
    def close(self) -> None:
        self.sent=self.getvalue()
        super().close()


class RequestedShutdownTests(unittest.TestCase):
    def test_guardian_requested_shutdown_is_stopped_and_distinct_from_owner_eof(self) -> None:
        fault={"returncode":-signal.SIGKILL,"pid":4242}
        RUNTIME.mkdir(parents=True,exist_ok=True)
        with tempfile.TemporaryDirectory(prefix="unit-request-",dir=RUNTIME) as temporary:
            directory=Path(temporary)
            output=directory/"resources.json"
            write_owned_json(output,{"status":"STARTING"},directory.name,create=True)
            config={"directory":str(directory),"run_id":directory.name,"status_path":str(output)}
            with patch("vm.supervisor.cut_child",return_value=fault):
                result=controller_request(Mock(),config,json.dumps({"command":"shutdown"}))
            assert result is not None
            self.assertEqual(result["event"],"shutdown")
            self.assertEqual(result["cleanup"]["operation"],"requested_shutdown")
            self.assertEqual(json.loads(output.read_text())["status"],"STOPPED")
            terminal=json.loads((directory/"terminal.json").read_text())
            self.assertEqual(terminal["status"],"STOPPED")
            self.assertEqual(terminal["cleanup"]["returncode"],-signal.SIGKILL)

    def test_requested_signal_stop_records_real_cleanup_and_terminal_even_before_guest_creation(self) -> None:
        RUNTIME.mkdir(parents=True,exist_ok=True)
        with tempfile.TemporaryDirectory(prefix="unit-shutdown-",dir=RUNTIME) as temporary:
            for before_guest in (False,True):
                with self.subTest(before_guest=before_guest):
                    directory=Path(temporary)/str(before_guest)
                    directory.mkdir(mode=0o700)
                    output=directory/"resources.json"
                    write_owned_json(output,{"status":"STARTING"},directory.name,create=True)
                    process=OwnedQemu.__new__(OwnedQemu)
                    guardian=Mock()
                    pipe=RecordingPipe()
                    guardian.stdin=pipe
                    guardian.poll.return_value=None
                    guardian.wait.return_value=0
                    process.guardian=guardian
                    process.returncode=None
                    process.pid=4242
                    process.cleanup_outcome=None
                    process.started=True
                    guest=Guest.__new__(Guest)
                    guest.process=process
                    def stopped(*_args: object,**_kwargs: object) -> dict:
                        handler=signal.getsignal(signal.SIGTERM)
                        assert callable(handler)
                        handler(signal.SIGTERM,None)
                        raise AssertionError("installed handler did not interrupt")
                    cleanup={"status":"STOPPED","operation":"requested_shutdown","returncode":-signal.SIGKILL,
                             "termination":{"pid":4242,"returncode":-signal.SIGKILL}}
                    with (patch("vm.serve.require_gate"),
                          patch("vm.serve.prepare",side_effect=stopped if before_guest else None,return_value={"prepared":True}),
                          patch("vm.serve.Guest",return_value=guest) as constructor,
                          patch.object(guest,"boot"),patch.object(guest,"install",side_effect=stopped),
                          patch.object(guest,"verify_child"),
                          patch.object(process,"receive",return_value={"event":"shutdown","cleanup":cleanup}),
                          self.assertRaises(OwnerStopped) as caught):
                        with termination_signals():
                            serve(Namespace(parent_gate=None,http_port=None),Resources(4,16384,128,12288),output,directory)
                    self.assertEqual(caught.exception.signum,signal.SIGTERM)
                    metadata=json.loads(output.read_text())
                    self.assertEqual(metadata["status"],"STOPPED")
                    self.assertEqual(metadata["cleanup"]["status"],"NOT_STARTED" if before_guest else "STOPPED")
                    if before_guest:
                        constructor.assert_not_called()
                    else:
                        self.assertEqual(json.loads(pipe.sent),{"command":"shutdown"})
                        self.assertEqual(metadata["cleanup"]["operation"],"requested_shutdown")
                        guardian.wait.assert_called()
