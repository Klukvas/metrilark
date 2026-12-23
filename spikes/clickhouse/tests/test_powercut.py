"""Small controller safety tests: no QEMU process, network, or database is started."""
from __future__ import annotations

import hashlib
import io
import json
import ast
import argparse
import os
import signal
import socket
import stat
import struct
import subprocess
import sys
import tempfile
import time
import unittest
import uuid
import xml.etree.ElementTree as ET
from datetime import date
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock, patch
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

import powercut
from harness import ROOT, TransportError
from vm.control import (RUNTIME, Blocked, Refuted, Resources, append_receipt,
                        ACK_FAULT_BOUND_NS, compare_receipts, fault_is_timely,
                        owned_path, percentile95, require_gate, row_binary,
                        scheduled_coverage, validate_identity)
from vm.fixture import Row, effective_fsync, expressions, prepare_row, ttl_window, worker_ddl
from vm.guest import Guest
from vm.lifecycle import OwnerStopped, termination_signals, write_owned_json
from vm.supervisor import controller_request, cut_child, secure_qmp
from vm.negative_control import write_and_verify
from vm.recovery import verified_rowbinary, worker_broken_script, validate_table_check
from vm.disk import BOOTSTRAP_HEADROOM, DISK_FLOOR, require_space
from vm.bootstrap import prepare
import vm.serve as serve_module
from vm.writer import execute_writer, remove_verified_container
from vm.test_bootstrap_transactions import BootstrapTransactionTests as BootstrapTransactionTests
from vm.test_measurement_facts import MeasurementFactTests as MeasurementFactTests
from vm.test_publication import PublicationTests as PublicationTests
from vm.test_finish_protocol import FinishProtocolTests as FinishProtocolTests
from vm.test_trial_completion import TrialCompletionTests as TrialCompletionTests, fixture_verified, fixture_recovery, fixture_sensitivity
from vm.test_evidence_boundaries import EvidenceBoundaryTests as EvidenceBoundaryTests
from vm.test_requested_shutdown import RequestedShutdownTests as RequestedShutdownTests
from vm.test_startup_handoff import StartupHandoffTests as StartupHandoffTests
from vm.facts import checkpoint, load_checkpoint


class ControllerTests(unittest.TestCase):
    def setUp(self) -> None:
        RUNTIME.mkdir(parents=True, exist_ok=True)
        self.temporary = tempfile.TemporaryDirectory(prefix="unit-", dir=RUNTIME)
        self.directory = Path(self.temporary.name)

    def tearDown(self) -> None:
        self.temporary.cleanup()

    def test_direct_profile_call_cannot_boot_without_exact_parent_gate(self) -> None:
        manifest = Mock(directory=self.directory, results={})
        with patch("powercut.prepare") as prepare, self.assertRaises(Blocked):
            powercut.run(SimpleNamespace(parent_gate=None), manifest)
        prepare.assert_not_called()
        manifest.record.assert_not_called()

    def test_gate_is_profile_specific_and_boolean_exact(self) -> None:
        gate = self.directory / "gate.json"
        for document in ({"ticket": "3-00", "profile": "full", "authorized": True},
                         {"ticket": "3-00", "profile": "powercut", "authorized": "true"},
                         {"ticket": "3-00", "profile": "powercut", "authorized": 1},
                         {"ticket": "3-00", "profile": "powercut", "authorized": True, "extra": 1}):
            gate.write_text(json.dumps(document))
            with self.assertRaises(Blocked):
                require_gate(SimpleNamespace(parent_gate=gate))
        gate.write_text(json.dumps({"ticket": "3-00", "profile": "powercut", "authorized": True}))
        require_gate(SimpleNamespace(parent_gate=gate))
        gate.write_text(json.dumps({"ticket": "3-00", "profile": "backup", "authorized": True}))
        require_gate(SimpleNamespace(parent_gate=gate), "backup")
        with self.assertRaises(Blocked):
            require_gate(SimpleNamespace(parent_gate=gate), "full")
        gate.write_text(json.dumps({"ticket":"3-00","profile":"full-scrub-tiny","authorized":True}))
        require_gate(SimpleNamespace(parent_gate=gate),"full-scrub-tiny")
        for profile in ("full","full-bootstrap","powercut","backup"):
            with self.assertRaises(Blocked):
                require_gate(SimpleNamespace(parent_gate=gate),profile)

    def test_owned_paths_reject_escape_and_symlink(self) -> None:
        with self.assertRaises(Blocked):
            owned_path(self.directory / ".." / "foreign.qcow2", self.directory)
        (self.directory / "escape").symlink_to(ROOT)
        with self.assertRaises(Blocked):
            owned_path(self.directory / "escape" / "foreign.qcow2", self.directory)

    def test_kill_identity_rejects_other_pid_or_guest(self) -> None:
        run_id = "a" * 32
        name = f"metrilark-300-{run_id}"
        disk = self.directory / "guest.qcow2"
        argv = f"qemu-system-aarch64 -name {name} -drive file={disk}"
        validate_identity(name, run_id, disk, self.directory, argv, 123, 123)
        for actual_pid, command in ((124, argv), (123, "qemu-system-aarch64 unrelated"),
                                    (123, f"unrelated -name {name} {disk}")):
            with self.assertRaises(Blocked):
                validate_identity(name, run_id, disk, self.directory, command, 123, actual_pid)

    def test_recovery_requires_every_acknowledged_row_and_exact_content(self) -> None:
        first = row_binary(1, b"first")
        second = row_binary(2, b"second")
        receipts = [{"table": "events_raw", "id": identifier,
                     "row_binary_sha256": hashlib.sha256(binary).hexdigest()}
                    for identifier, binary in ((1, first), (2, second))]
        recovered = {("events_raw", 1): first, ("events_raw", 2): second}
        self.assertEqual(compare_receipts(receipts, recovered)["acknowledged_rows_checked"], 2)
        for invalid in ({("events_raw", 1): first},
                        {**recovered, ("events_raw", 2): row_binary(2, b"changed")},
                        {**recovered, ("events_raw", 2): second + second}):
            with self.assertRaises(Refuted):
                compare_receipts(receipts, invalid)
        with self.assertRaises(Blocked):
            compare_receipts([], {})

    def test_refuted_result_is_not_overwritten_by_later_success(self) -> None:
        proof = self.directory / "verified.json"
        proof.write_text('{"verified_loss":true}\n')
        checkpoint(self.directory, "fsync-powercut", "REFUTED", {"loss":1,"measurement_complete":True}, [proof])
        manifest = Mock(results={}, directory=self.directory)
        action = Mock(return_value={"success": True})
        powercut.record_experiment(manifest, "fsync-powercut", action, self.directory)
        action.assert_not_called()
        self.assertEqual(manifest.record.call_args.args[1], "REFUTED")

    def test_receipt_survives_reopen_and_row_binary_uses_varint(self) -> None:
        path = self.directory / "receipts.jsonl"
        append_receipt(path, {"id": 7, "status": 200})
        append_receipt(path, {"id": 8, "status": 200})
        self.assertEqual([json.loads(line)["id"] for line in path.read_text().splitlines()], [7, 8])
        encoded = row_binary(42, b"x" * 300)
        self.assertEqual(encoded[:10], struct.pack("<Q", 42) + b"\xac\x02")

    def test_resource_envelope_and_percentile_reject_invalid_inputs(self) -> None:
        Resources(4, 16384, 128, 12288)
        for parameters in ((5, 16384, 128, 12288), (4, 32768, 128, 12288),
                           (4, 16384, 256, 12288), (4, 16384, 128, 16384)):
            with self.assertRaises(Blocked):
                Resources(*parameters)
        self.assertEqual(percentile95(list(range(1, 101))), 95)
        for samples in ([], [float("nan")], [-1.0]):
            with self.assertRaises(ValueError):
                percentile95(samples)

    def test_repeated_direct_output_refuses_before_any_write(self) -> None:
        manifest_path = self.directory / "manifest.json"
        original = b'{"status":"REFUTED","sentinel":"preserve-exact-bytes"}\n'
        manifest_path.write_bytes(original)
        manifest = Mock(directory=self.directory, results={})
        before = set(self.directory.iterdir())
        with self.assertRaises(Blocked), patch("powercut.prepare") as prepare:
            powercut.run(SimpleNamespace(parent_gate=None), manifest)
        prepare.assert_not_called()
        manifest.record.assert_not_called()
        self.assertEqual(manifest_path.read_bytes(), original)
        self.assertEqual(set(self.directory.iterdir()), before)

    def positive_fixture(self, *, overdue: bool = False, sensitive: bool = True) -> tuple[dict | None, list[str], Mock]:
        if sensitive:
            fixture_sensitivity(self.directory)
        (self.directory / "test-validity-policy.json").write_text('{"declared_before_boot":true}\n')
        events = []
        row = Row("events_raw", 1, "20300101", b"complete-server-row-binary", ("event_id",),
                  {"event": "synthetic", "day": "2030-01-01"})
        client = Mock()
        client.rows.return_value = []
        def query(*_args: object, **_kwargs: object) -> SimpleNamespace:
            events.append("insert")
            return SimpleNamespace(ack_monotonic_ns=1_000_000, query_id="ack", status=200, data=b"")
        client.query.side_effect = query
        guest = Mock(run_id="a" * 32)
        guest.boot_id.return_value = "boot-before"
        guest.verify_owned.return_value = {}
        elapsed = ACK_FAULT_BOUND_NS + 1 if overdue else 10_000
        def cut(**_kwargs: object) -> dict:
            events.append("cut")
            return {"signal": "SIGKILL", "returncode": -signal.SIGKILL, "issued_monotonic_ns": 1_001_000,
                    "kill_call_before_monotonic_ns": 1_001_000, "kill_call_after_monotonic_ns": 1_002_000,
                    "confirmed_dead_monotonic_ns": 1_000_000 + elapsed}
        guest.hard_cut.side_effect = cut
        def receipt(_path: Path, value: dict) -> None:
            if value.get("type") == "insert_ack":
                events.append("receipt")
            append_receipt(_path, value)
        with (patch("powercut.TABLES", ("events_raw",)), patch("powercut.REPETITIONS", 1),
              patch("powercut.prepare_row", return_value=row), patch("powercut.effective_guards", return_value=[]),
              patch("powercut.reboot", return_value="boot-after"), patch("powercut.recovery", side_effect=fixture_recovery),
              patch("powercut.append_receipt", side_effect=receipt), patch("builtins.print")):
            if overdue:
                with self.assertRaises(Blocked):
                    powercut.positive(client, guest, self.directory, {}, sensitivity_proven=sensitive)
                observation = None
            else:
                observation = powercut.positive(client, guest, self.directory, {}, sensitivity_proven=sensitive)
        return observation, events, guest

    def test_target_ack_has_no_post_ack_query_and_validity_is_bounded(self) -> None:
        observation, events, _ = self.positive_fixture()
        assert observation is not None
        self.assertEqual(events, ["insert", "receipt", "cut"])
        self.assertEqual(observation["verdict"], "PASS")
        _, _, guest = self.positive_fixture(overdue=True)
        self.assertEqual(guest.hard_cut.call_count, powercut.MAX_FAULT_ATTEMPTS)

    def test_negative_sensitivity_failure_is_blocked_on_first_publication(self) -> None:
        observation, _, _ = self.positive_fixture(sensitive=False)
        manifest = Mock(results={}, directory=self.directory)
        with self.assertRaises(Blocked):
            powercut.record_experiment(manifest, "fsync-powercut", lambda: observation, self.directory)
        manifest.record.assert_called_once()
        self.assertEqual(manifest.record.call_args.args[1], "BLOCKED")

    def test_every_cadence_slot_is_checked_even_if_last_insert_catches_up(self) -> None:
        result = scheduled_coverage([
            {"scheduled_monotonic": 0.0, "started_monotonic": 0.0, "finished_monotonic": 0.8},
            {"scheduled_monotonic": 0.5, "started_monotonic": 0.8, "finished_monotonic": 0.9},
        ])
        self.assertFalse(result["scheduled_coverage"])
        self.assertEqual(result["missed_slot_indices"], [0])
        skipped = scheduled_coverage([
            {"scheduled_monotonic": 0.0, "started_monotonic": 0.0, "finished_monotonic": 0.8},
            {"scheduled_monotonic": 0.5, "started_monotonic": None, "finished_monotonic": None, "skipped": True},
        ])
        self.assertEqual(skipped["missed_slot_indices"], [0, 1])
        self.assertLess(skipped["average_inserts_per_second"], 2)

    def test_natural_exit_race_is_not_a_successful_sigkill_fault(self) -> None:
        run_id = "a" * 32
        disk = self.directory / "guest.qcow2"
        config = {"name": f"metrilark-300-{run_id}", "run_id": run_id,
                  "disk": str(disk), "directory": str(self.directory)}
        child = Mock(pid=123, args=["qemu-system-aarch64", config["name"], str(disk)])
        child.poll.return_value = None
        child.returncode = 0
        with self.assertRaises(Blocked):
            cut_child(child, config)
        with self.assertRaises(Blocked):
            fault_is_timely(1, {"issued_monotonic_ns": 2, "signal": "SIGKILL", "returncode": 0})

    def test_owner_pipe_eof_cuts_exact_child_and_marks_owner_lost(self) -> None:
        child, config = Mock(), {"run_id": "a" * 32}
        with (patch("vm.supervisor.cut_child", return_value={"pid": 123}) as cut,
              patch("vm.supervisor.terminal") as terminal):
            self.assertIsNone(controller_request(child, config, ""))
        cut.assert_called_once_with(child, config)
        self.assertEqual(terminal.call_args.args[1], "OWNER_LOST")

    def test_sigterm_raises_cleanup_signal_and_restores_handlers(self) -> None:
        handlers: dict[int, Any] = {}
        def install(number: int, handler: object) -> object:
            previous = handlers.get(number, "original")
            handlers[number] = handler
            return previous
        with patch("vm.lifecycle.signal.signal", side_effect=install):
            with self.assertRaises(OwnerStopped):
                with termination_signals():
                    handlers[signal.SIGTERM](signal.SIGTERM, None)
        self.assertEqual(handlers[signal.SIGTERM], "original")

    def test_atomic_metadata_ignores_predictable_pending_symlink_and_refuses_target_symlink(self) -> None:
        run_id = "a" * 32
        outside = self.directory / "outside-candidate.txt"
        outside.write_bytes(b"untouched")
        private = self.directory / "metadata"
        private.mkdir(mode=0o700)
        target = private / "resources.json"
        pending = target.with_suffix(".pending")
        pending.symlink_to(outside)
        write_owned_json(target, {"status": "STARTING"}, run_id, create=True)
        write_owned_json(target, {"status": "SERVING"}, run_id)
        self.assertEqual(outside.read_bytes(), b"untouched")
        self.assertTrue(pending.is_symlink())
        escaped = private / "escaped.json"
        escaped.symlink_to(outside)
        with self.assertRaises(Blocked):
            write_owned_json(escaped, {"status": "SERVING"}, run_id)
        self.assertEqual(outside.read_bytes(), b"untouched")

    def test_terminal_metadata_cannot_be_resurrected_by_a_stale_refresh(self) -> None:
        path = self.directory / "resources.json"
        run_id = "a" * 32
        write_owned_json(path, {"status": "SERVING"}, run_id, create=True)
        write_owned_json(path, {"status": "OWNER_LOST"}, run_id)
        before = path.read_bytes()
        with self.assertRaises(Blocked):
            write_owned_json(path, {"status": "SERVING"}, run_id)
        self.assertEqual(path.read_bytes(), before)

    def test_qmp_uses_private_relative_unix_socket_for_long_worktree_paths(self) -> None:
        guest = Guest.__new__(Guest)
        guest.directory = self.directory
        guest.qmp_socket = self.directory / "qmp.sock"
        attributes = SimpleNamespace(st_mode=stat.S_IFSOCK | 0o600, st_uid=__import__("os").getuid())
        with patch("pathlib.Path.lstat", return_value=attributes), patch("vm.guest.socket.socket") as socket:
            connection = socket.return_value.__enter__.return_value
            stream = connection.makefile.return_value.__enter__.return_value
            stream.readline.side_effect = [b'{"QMP":{}}\n', b'{"id":"qmp_capabilities","return":{}}\n',
                                           b'{"id":"query-name","return":{"name":"owned"}}\n']
            self.assertEqual(guest.qmp("query-name"), {"name": "owned"})
            connection.connect.assert_called_once_with("qmp.sock")

    def test_worker_fixture_uses_actual_schemas_and_covers_complex_columns(self) -> None:
        statements = worker_ddl()
        self.assertEqual(set(statements), set(powercut.TABLES))
        self.assertIn("PARTITION BY analytic_date", statements["events_raw"])
        self.assertIn("visitor_id Nullable(UInt64)", statements["events_raw"])
        self.assertIn("Map(LowCardinality(String),String)", statements["events_raw"])
        self.assertIn("ORDER BY (stream,written_at)", statements["ingest_checkpoint"])
        self.assertIn("payload String", statements["quarantine"])
        self.assertTrue({"properties", "redacted_keys", "removed_keys", "visitor_id", "written_at"} <= expressions().keys())

    def test_expired_fixture_or_clock_jump_blocks_loss_classification(self) -> None:
        client = Mock()
        client.scalar.return_value = "2030-01-02"
        self.assertTrue(ttl_window(client, [{"fixture_day": "2030-01-01"}])["future_storage_fixtures"])
        client.scalar.return_value = "2030-01-08"
        with self.assertRaises(Blocked):
            ttl_window(client, [{"fixture_day": "2030-01-01"}])

    def test_complete_typed_row_is_serialized_and_isolated_before_any_insert(self) -> None:
        client = Mock()
        client.query.return_value.data = b"full-native-row-binary-including-map-and-nullable"
        client.scalar.side_effect = ["1", "0"]
        columns: dict[str, tuple[tuple[str, str], ...]] = {"events_raw": (("event_id", "String"),
                                  ("properties", "Map(LowCardinality(String),String)"),
                                  ("visitor_id", "Nullable(UInt64)"),
                                  ("accepted_at", "DateTime64(6,'UTC')"))}
        row = prepare_row(client, columns, "events_raw", 1, "a" * 32, date(2030, 1, 1))
        self.assertEqual(row.partition_id, "20300102")
        self.assertEqual(row.payload, client.query.return_value.data)
        self.assertEqual(row.columns, tuple(name for name, _ in columns["events_raw"]))
        self.assertIn("Map(LowCardinality(String),String)", client.query.call_args.args[0])
        self.assertTrue(client.query.call_args.args[0].startswith("SELECT "))
        self.assertIn("event_id,properties,visitor_id,accepted_at", row.select)
        with self.assertRaises(Blocked):
            prepare_row(client, {"events_raw": (("future_unknown_column", "String"),)},
                        "events_raw", 2, "a" * 32, date(2030, 1, 1))

    def test_http200_late_exception_is_not_an_ack_and_never_issues_a_fault(self) -> None:
        row = Row("events_raw", 1, "20300102", b"expected", ("event_id",), {"day": "2030-01-02"})
        client = Mock()
        client.query.return_value = SimpleNamespace(status=200, data=b"Code: 241. late exception\n",
                                                    ack_monotonic_ns=100, query_id="late")
        guest = Mock()
        with self.assertRaises(Blocked):
            powercut.insert_ack(client, row, guest, self.directory / "ack.jsonl", "boot", 0, "events_raw")
        guest.hard_cut.assert_not_called()
        self.assertFalse((self.directory / "ack.jsonl").exists())
        protocol = json.loads((self.directory / "protocol-inconclusive.jsonl").read_text())
        self.assertFalse(protocol["fault_issued"])
        self.assertEqual((ROOT / protocol["response_path"]).read_bytes(), client.query.return_value.data)
        self.assertEqual(client.query.call_args.kwargs["settings"]["wait_end_of_query"], 1)
        client.query.return_value = SimpleNamespace(status=200, data=b"", ack_monotonic_ns=101, query_id="complete")
        self.assertIs(powercut.synchronous_insert(client, row, self.directory), client.query.return_value)

    def test_fault_bound_uses_death_confirmation_upper_bound(self) -> None:
        ack = 100
        fault = {"signal": "SIGKILL", "returncode": -signal.SIGKILL,
                 "kill_call_before_monotonic_ns": ack + 1, "kill_call_after_monotonic_ns": ack + 2,
                 "confirmed_dead_monotonic_ns": ack + ACK_FAULT_BOUND_NS + 1}
        self.assertFalse(fault_is_timely(ack, fault))
        fault["confirmed_dead_monotonic_ns"] = ack + ACK_FAULT_BOUND_NS
        self.assertTrue(fault_is_timely(ack, fault))

    def test_invalid_fault_anomaly_is_separate_and_cannot_contaminate_valid_ack_set(self) -> None:
        client = Mock()
        client.query.return_value = SimpleNamespace(status=200, data=b"", ack_monotonic_ns=100, query_id="ack")
        guest = Mock(run_id="a" * 32)
        guest.boot_id.return_value = "boot"
        guest.verify_owned.return_value = {}
        def fault(elapsed: int) -> dict:
            return {"signal": "SIGKILL", "returncode": -signal.SIGKILL,
                    "kill_call_before_monotonic_ns": 101, "kill_call_after_monotonic_ns": 102,
                    "confirmed_dead_monotonic_ns": 100 + elapsed}
        guest.hard_cut.side_effect = [fault(ACK_FAULT_BOUND_NS + 1), fault(10)]
        def prepare(_client: object, _columns: object, table: str, identifier: int, *_args: object) -> Row:
            return Row(table, identifier, f"2030010{identifier}", b"expected", ("event_id",), {"day": "2030-01-02"})
        def recover(_client: object, _guest: object, receipts: list[dict], **kwargs: object) -> dict:
            if kwargs.get("raw_evidence") is not None:
                raise Refuted("diagnostic loss after an INVALID_OVERDUE injection")
            self.assertEqual([receipt["id"] for receipt in receipts], [2])
            self.assertFalse(kwargs["baseline_uncertain"])
            self.assertTrue(kwargs["health_baseline_uncertain"])
            return fixture_recovery(_client,_guest,receipts,**kwargs)
        with (patch("powercut.TABLES", ("events_raw",)), patch("powercut.REPETITIONS", 1),
              patch("powercut.prepare_row", side_effect=prepare), patch("powercut.effective_guards", return_value=[]),
              patch("powercut.reboot", return_value="changed"), patch("powercut.recovery", side_effect=recover),
              patch("builtins.print")):
            result = powercut.positive(client, guest, self.directory, {}, sensitivity_proven=True)
        self.assertEqual(result["verdict"], "BLOCKED")
        self.assertTrue(result["invalid_attempt_anomaly"])
        diagnostics = list(self.directory.glob("invalid-attempt-*/diagnostic.json"))
        self.assertEqual(len(diagnostics), 1)
        self.assertFalse(json.loads(diagnostics[0].read_text())["official_refutation"])

    def test_real_private_unix_socket_mode_is_secured_without_launching_qemu(self) -> None:
        previous = os.open(".", os.O_RDONLY)
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as listener:
            try:
                os.chdir(self.directory)
                listener.bind("qmp.sock")
            finally:
                os.fchdir(previous)
                os.close(previous)
            path = self.directory / "qmp.sock"
            path.chmod(0o700)
            before = path.lstat()
            secure_qmp(self.directory, Mock())
            after = path.lstat()
            self.assertEqual((before.st_dev, before.st_ino), (after.st_dev, after.st_ino))
            self.assertEqual(stat.S_IMODE(after.st_mode), 0o600)

    def test_abba_readback_requires_both_actual_fsync_settings_on_every_table(self) -> None:
        client = Mock()
        tables = [{"name": table, "create_table_query": "SETTINGS fsync_after_insert=0,fsync_part_directory=0"}
                  for table in powercut.TABLES]
        client.rows.return_value = tables
        self.assertEqual(len(effective_fsync(client, 0)), 5)
        with self.assertRaises(Blocked):
            effective_fsync(client, 1)
        client.rows.return_value = [*tables[:-1], {**tables[-1], "create_table_query": "SETTINGS fsync_after_insert=0,fsync_part_directory=1"}]
        with self.assertRaises(Blocked):
            effective_fsync(client, 0)

    def test_dirty_control_completes_short_writes_and_reads_full_guest_visible_content(self) -> None:
        class Partial(io.BytesIO):
            def write(self, data: Any) -> int:
                return super().write(data[:7])
            def flush(self) -> None:
                raise AssertionError("dirty control must not flush")
        content = b"deterministic dirty control" * 20
        observed = write_and_verify(Partial(), content)
        self.assertEqual(observed["written_bytes"], len(content))
        self.assertGreater(observed["write_calls"], 1)
        self.assertEqual(observed["guest_visible_sha256"], hashlib.sha256(content).hexdigest())
        stuck = Mock()
        stuck.write.return_value = 0
        with self.assertRaises(RuntimeError):
            write_and_verify(stuck, content)

    def test_native_measurement_config_explicitly_enables_query_log(self) -> None:
        script = (ROOT / "vm" / "setup.sh").read_text()
        server = script.split("config.xml <<'XML'\n", 1)[1].split("\nXML", 1)[0]
        users = script.split("users.xml <<'XML'\n", 1)[1].split("\nXML", 1)[0]
        self.assertEqual(ET.fromstring(server).findtext("query_log/table"), "query_log")
        self.assertEqual(ET.fromstring(users).findtext("profiles/default/log_queries"), "1")

    def test_qmp_actual_virtual_capacity_cannot_be_replaced_by_configured_size(self) -> None:
        guest = Guest.__new__(Guest)
        guest.name = "owned"
        guest.disk = (self.directory / "guest.qcow2").resolve()
        guest.resources = Resources(4, 16384, 128, 12288)
        guest.argv = []
        guest.process = Mock(pid=123)
        guest.process.guardian.pid = 456
        def qmp(operation: str) -> object:
            if operation == "query-name":
                return {"name": "owned"}
            return [{"device": "system", "inserted": {"file": str(guest.disk),
                     "cache": {"no-flush": False, "writeback": True},
                     "image": {"virtual-size": 16 * 1024**3}}}]
        with patch.object(guest,"verify_child"), patch.object(guest,"qmp",side_effect=qmp), self.assertRaises(Blocked):
            guest.verify_owned()

    def test_bootstrap_gate_is_distinct_and_cross_use_writes_nothing(self) -> None:
        gate = self.directory / "gate.json"
        output = self.directory / "must-not-exist.json"
        for profile in ("full", "powercut", "backup", "full-scrub-tiny"):
            gate.write_text(json.dumps({"ticket": "3-00", "profile": profile, "authorized": True}))
            with (patch("sys.argv", ["serve.py", "--parent-gate", str(gate), "--output", str(output)]),
                  patch("vm.serve.metadata_target") as target, self.assertRaises(Blocked)):
                serve_module.main()
            target.assert_not_called()
            self.assertFalse(output.exists())
            with patch("vm.serve.prepare") as prepare_vm, self.assertRaises(Blocked):
                serve_module.serve(argparse.Namespace(parent_gate=gate), Resources(4,16384,128,12288), output, self.directory)
            prepare_vm.assert_not_called()
        gate.write_text(json.dumps({"ticket": "3-00", "profile": "full-bootstrap", "authorized": True}))
        require_gate(SimpleNamespace(parent_gate=gate), "full-bootstrap")
        for scope in ("full", "powercut", "backup"):
            with self.assertRaises(Blocked):
                require_gate(SimpleNamespace(parent_gate=gate), scope)
        manifest = Mock(directory=self.directory, results={})
        with patch("powercut.prepare") as bootstrap, self.assertRaises(Blocked):
            powercut.run(SimpleNamespace(parent_gate=gate), manifest)
        bootstrap.assert_not_called()
        manifest.record.assert_not_called()

    def test_direct_output_outside_spike_is_rejected_before_any_record_or_mkdir(self) -> None:
        manifest = Mock(directory=ROOT.parent, results={})
        with (patch("pathlib.Path.mkdir") as mkdir, patch("powercut.prepare") as bootstrap,
              self.assertRaises(Blocked)):
            powercut.run(SimpleNamespace(parent_gate=None), manifest)
        mkdir.assert_not_called()
        bootstrap.assert_not_called()
        manifest.record.assert_not_called()

    def test_bootstrap_headroom_refuses_allocation_before_fetch_or_launch(self) -> None:
        with patch("vm.disk.shutil.disk_usage", return_value=SimpleNamespace(free=DISK_FLOOR+BOOTSTRAP_HEADROOM-1)):
            with self.assertRaises(Blocked):
                require_space(BOOTSTRAP_HEADROOM, phase="test")
        with patch("vm.bootstrap.require_space", side_effect=Blocked("floor")), patch("vm.bootstrap.fetch_artifacts") as fetch:
            with self.assertRaises(Blocked):
                prepare(self.directory, "a"*32)
        fetch.assert_not_called()
        guest = Guest.__new__(Guest)
        with patch("vm.guest.require_space", side_effect=Blocked("floor")), patch("vm.guest.OwnedQemu") as launch:
            with self.assertRaises(Blocked):
                guest.boot()
        launch.assert_not_called()

    def test_falling_disk_monitor_kills_only_its_exact_owned_writer(self) -> None:
        child = Mock()
        child.poll.return_value = None
        child.communicate.side_effect = __import__("subprocess").TimeoutExpired("owned-writer", 0.5)
        with (patch("vm.writer.subprocess.Popen", return_value=child) as start,
              patch("vm.writer.require_space", side_effect=[DISK_FLOOR+100, Blocked("floor crossed")])):
            with self.assertRaises(Blocked):
                execute_writer(["owned-writer"], allocation=100, timeout=10, owner_alive=lambda: True)
        start.assert_called_once()
        child.kill.assert_called_once_with()
        child.wait.assert_called_once_with(timeout=10)

    def test_provisioning_sync_barrier_verifies_all_files_before_dirty_phase(self) -> None:
        client = Mock()
        client.rows.return_value = [{"name": table, "metadata_path": f"/var/lib/clickhouse/metadata/powercut/{table}.sql",
                                     "create_table_query": "actual DDL"} for table in powercut.TABLES]
        client.query.return_value = SimpleNamespace(status=200, data=b"")
        guest = Mock(provisioned=False)
        def barrier(script: str, **_kwargs: object) -> str:
            self.assertIn("os.sync()", script)
            files = ast.literal_eval(script.split("files=", 1)[1].splitlines()[0])
            self.assertIn("/usr/local/bin/clickhouse", files)
            self.assertIn("/home/spike/negative-control", files)
            return json.dumps({"barrier": "guest-os.sync", "verified_files": {path: {"bytes":1,"sha256":"synthetic"} for path in files}})
        guest.ssh.side_effect = barrier
        with self.assertRaises(Blocked):
            powercut.negative(client, guest, self.directory)
        guest.ssh.assert_not_called()
        powercut.establish_provisioning_barrier(client, guest, self.directory)
        self.assertIs(guest.provisioned, True)
        self.assertTrue((self.directory / "provisioning-barrier.json").exists())

    def test_recovery_late_exception_is_protocol_inconclusive_and_binary_code_text_is_legal(self) -> None:
        row = Row("events_raw", 1, "20300102", b"Code: legitimate binary content", ("event_id",), {})
        client = Mock()
        client.query.side_effect = [SimpleNamespace(status=200, data=b"Code: late exception", query_id="read"),
                                    SimpleNamespace(status=200, data=b"")]
        client.rows.return_value = [{"query_id":"read","type":"ExceptionWhileProcessing","exception_code":241}]
        with self.assertRaises(Blocked):
            verified_rowbinary(client, row, self.directory / "bad")
        self.assertEqual(next((self.directory / "bad").glob("*.rowbinary")).read_bytes(), b"Code: late exception")
        self.assertEqual(client.query.call_args_list[0].kwargs["settings"]["wait_end_of_query"], 1)
        client.query.side_effect = [SimpleNamespace(status=200, data=row.payload, query_id="good"),
                                    SimpleNamespace(status=200, data=b"")]
        client.rows.return_value = [{"query_id":"good","type":"QueryFinish","exception_code":0}]
        self.assertEqual(verified_rowbinary(client, row, self.directory / "good"), row.payload)

    def test_verified_early_loss_is_adjudicated_before_a_later_read_can_error(self) -> None:
        row = Row("events_raw", 1, "20300102", b"expected", ("event_id",), {})
        receipt = {"table":"events_raw","id":1,"row":row,"row_binary_sha256":hashlib.sha256(row.payload).hexdigest()}
        def verified(_client: object, _row: Row, directory: Path, *, proofs_out: list[Path]) -> bytes:
            return fixture_verified(_client,_row,directory,proofs_out=proofs_out,payload=b"verified-corruption")
        with (patch("powercut.ttl_window", return_value={}),
              patch("powercut.verified_rowbinary", side_effect=verified) as read):
            with self.assertRaises(Refuted):
                powercut.recovery(Mock(), Mock(), [receipt, {**receipt,"id":2}], response_evidence=self.directory)
        self.assertEqual(read.call_count, 1)

    def test_unrelated_system_broken_parts_do_not_refute_intact_worker_content(self) -> None:
        row = Row("events_raw", 1, "20300102", b"expected", ("event_id",), {})
        receipt = {"table":"events_raw","id":1,"row":row,"partition_id":"20300102",
                   "row_binary_sha256":hashlib.sha256(row.payload).hexdigest()}
        def rows(sql: str, **_kwargs: object) -> list[dict]:
            if "system.parts" in sql:
                return [{"name":"20300102_1_1_0","active":1,"rows":1,"bytes_on_disk":100}]
            if sql.startswith("CHECK TABLE"):
                return [{"result":1}]
            if "database!='powercut'" in sql:
                return [{"database":"system","table":"query_log","name":"broken_system","reason":"broken"}]
            return []
        client = Mock()
        client.rows.side_effect = rows
        guest = Mock()
        scoped_path = "/var/lib/clickhouse/store/aaa/aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa"
        guest.ssh.return_value = json.dumps({"verified_base_paths":[scoped_path],"broken_paths":[]})
        with (patch("powercut.ttl_window", return_value={}), patch("powercut.effective_guards", return_value=[]),
              patch("powercut.verified_rowbinary", side_effect=fixture_verified),
              patch("powercut.worker_data_paths", return_value=[scoped_path])):
            result = powercut.recovery(client, guest, [receipt], response_evidence=self.directory)
        self.assertTrue(result["content_matches"])
        self.assertFalse(powercut.unrelated_damage(client)["worker_fsync_verdict_affected"])
        self.assertIn(scoped_path, guest.ssh.call_args.args[0])
        self.assertNotIn("find /var/lib/clickhouse/store", guest.ssh.call_args.args[0])

    def test_expired_dispatch_slot_never_sends_a_request(self) -> None:
        row = Row("events_raw", 1, "20300102", b"expected", ("event_id",), {})
        client = Mock()
        with patch("powercut.time.monotonic", return_value=10.5), self.assertRaises(powercut.ExpiredSlot):
            powercut.synchronous_insert(client, row, self.directory, deadline=10.5)
        client.query.assert_not_called()

    def test_check_table_requires_explicit_known_positive_results(self) -> None:
        cases: list[list[dict[str,Any]]] = [[], [{}], [{"result":None}], [{"result":"unknown"}], [{"result":True}]]
        for invalid in cases:
            with self.assertRaises(Blocked):
                validate_table_check("events_raw", invalid, baseline_uncertain=False)
        validate_table_check("events_raw", [{"result":1}], baseline_uncertain=False)
        with self.assertRaises(Refuted):
            validate_table_check("events_raw", [{"result":0}], baseline_uncertain=False)
        with self.assertRaises(Blocked):
            validate_table_check("events_raw", [{"result":0}], baseline_uncertain=True)

    def test_worker_path_probe_rejects_a_missing_directory_instead_of_empty_glob(self) -> None:
        missing = str(self.directory / "missing-worker")
        script = worker_broken_script([missing]).split("\n", 1)[1].rsplit("\nPY", 1)[0]
        result = subprocess.run([sys.executable,"-c",script],capture_output=True,text=True,timeout=5,check=False)
        self.assertEqual(result.returncode, 0)
        observed=json.loads(result.stdout)
        self.assertEqual(observed["verified_base_paths"],[])
        self.assertIn("worker data directory is missing",observed["errors"][0]["error"])
        existing = self.directory / "worker"
        existing.mkdir()
        script = worker_broken_script([str(existing)]).split("\n",1)[1].rsplit("\nPY",1)[0]
        result = subprocess.run([sys.executable,"-c",script],capture_output=True,text=True,timeout=5,check=False)
        self.assertEqual(result.returncode, 0)
        self.assertEqual(json.loads(result.stdout),{"verified_base_paths":[str(existing)],"broken_paths":[],"errors":[]})

    def test_all_skipped_abba_preserves_raw_zero_rate_null_percentiles_and_block_resources(self) -> None:
        client = Mock()
        guest = Mock(run_id="a"*32)
        guest.verify_owned.return_value = {}
        resources = {"memory_bytes":3*1024**3,"cpu_count":2,"cgroup_memory_max":1536*1024**2,
                     "observed_host_load_average":[1.0,1.0,1.0]}
        guest.collect_resources.return_value = resources
        row = Row("events_raw",1,"20300102",b"expected",("event_id",),{})
        with (patch("powercut.prepare_row",return_value=row),patch("powercut.effective_fsync",return_value=[{"verified":"five tables"}]),
              patch("powercut.time.monotonic",return_value=0.0),patch("powercut.time.sleep"),
              patch("powercut.synchronous_insert",side_effect=powercut.ExpiredSlot(100.0)) as insert,
              patch("builtins.print")):
            observed = powercut.throughput(client,guest,self.directory,{})
        self.assertEqual(insert.call_count,120)
        self.assertEqual(guest.collect_resources.call_count,8)
        self.assertEqual(observed["verdict"],"REFUTED")
        self.assertIsNone(observed["p95_on_off_ratio"])
        self.assertIsNone(observed["metrics"]["1"]["p95_http_seconds"])
        self.assertTrue(all(block["average_inserts_per_second"]==0 for block in observed["cadence_blocks"]))
        self.assertTrue(all(block["resources_before"]==resources and block["resources_after"]==resources
                            for block in observed["cadence_blocks"]))
        raw=json.loads((self.directory/"throughput-raw.json").read_text())
        self.assertEqual(len(raw),120)
        self.assertTrue(all(sample["skipped"] for sample in raw))

    def test_truncated_recovery_keeps_preassigned_identity_partial_bytes_and_transport_proof(self) -> None:
        row=Row("events_raw",1,"20300102",b"expected",("event_id",),{})
        transport_path=self.directory/"transport-proof.json"
        transport_path.write_text('{"classification":"PROTOCOL_INCONCLUSIVE"}\n')
        client=Mock()
        def fail(*_args: object,**kwargs: object) -> object:
            raise TransportError(str(kwargs["query_id"]),b"partial-binary",200,transport_path,False)
        client.query.side_effect=fail
        with self.assertRaises(Blocked):
            verified_rowbinary(client,row,self.directory/"recovery")
        record=json.loads(next((self.directory/"recovery").glob("*.json")).read_text())
        self.assertEqual(record["classification"],"PROTOCOL_INCONCLUSIVE")
        self.assertFalse(record["transport_complete"])
        self.assertEqual(record["query_id"],client.query.call_args.kwargs["query_id"])
        self.assertEqual(ROOT/record["transport_evidence_path"],transport_path)
        self.assertEqual(next((self.directory/"recovery").glob("*.rowbinary")).read_bytes(),b"partial-binary")
        client.rows.assert_not_called()

    def test_extraction_cleanup_refuses_foreign_labels_and_uses_only_verified_exact_id(self) -> None:
        run_id="a"*32
        name=f"metrilark-spike-clickhouse-300-extract-{run_id}"
        image="pinned-image"
        record: dict[str,Any]={"Id":"b"*64,"Name":"/"+name,"Config":{"Image":image,"Labels":{"metrilark.spike.vm":"foreign"}}}
        with patch("vm.writer.subprocess.run",return_value=SimpleNamespace(returncode=0,stdout=json.dumps([record]))) as command:
            with self.assertRaises(Blocked):
                remove_verified_container(name,run_id,image)
        self.assertEqual(command.call_count,1)
        record["Config"]["Labels"]["metrilark.spike.vm"]=run_id
        with patch("vm.writer.subprocess.run",side_effect=[SimpleNamespace(returncode=0,stdout=json.dumps([record])),
                                                          SimpleNamespace(returncode=0)]) as command:
            remove_verified_container(name,run_id,image)
        self.assertEqual(command.call_args_list[1].args[0],["docker","rm","-v","b"*64])

    def test_independent_writer_guardian_owner_eof_stops_tiny_python_child_and_removes_its_partial(self) -> None:
        directory=self.directory/uuid.uuid4().hex
        directory.mkdir(mode=0o700)
        partial=directory/"partial.bin"
        operation=uuid.uuid4().hex
        code=f"from pathlib import Path; import time; Path({str(partial)!r}).write_bytes(b'owned'); time.sleep(3)"
        config={"directory":str(directory),"run_id":directory.name,"operation_id":operation,"kind":"command",
                "argv":[sys.executable,"-c",code],"allocation":0,"timeout":5,"cleanup_paths":[str(partial)]}
        config_path=directory/"operation.json"
        write_owned_json(config_path,config,directory.name,create=True)
        guardian=subprocess.Popen([sys.executable,str(ROOT/"vm"/"writer.py"),str(config_path)],stdin=subprocess.PIPE,
                                  stdout=subprocess.PIPE,stderr=subprocess.PIPE,text=True,start_new_session=True)
        try:
            deadline=time.monotonic()+5
            while not partial.exists() and guardian.poll() is None and time.monotonic()<deadline:
                time.sleep(0.01)
            self.assertTrue(partial.exists(),"tiny owned writer never started")
            assert guardian.stdin is not None
            guardian.stdin.close()
            guardian.wait(timeout=5)
            assert guardian.stdout is not None
            result=json.loads(guardian.stdout.readline())
            self.assertEqual(result["status"],"BLOCKED")
            self.assertIn("owner pipe EOF",result["error"])
            self.assertFalse(partial.exists())
        finally:
            if guardian.stdin is not None and not guardian.stdin.closed:
                guardian.stdin.close()
            guardian.wait(timeout=5)
            for stream in (guardian.stdout,guardian.stderr):
                if stream is not None:
                    stream.close()

    def test_definitive_worker_damage_is_persisted_before_a_later_check_can_fail(self) -> None:
        row=Row("events_raw",1,"20300102",b"expected",("event_id",),{})
        receipt={"table":"events_raw","id":1,"row":row,"partition_id":"20300102",
                 "row_binary_sha256":hashlib.sha256(row.payload).hexdigest()}
        base="/var/lib/clickhouse/store/aaa/aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa"
        detached={"database":"powercut","table":"events_raw","name":"20300102_1_1_0","reason":"broken"}
        for kind in ("detached","broken"):
            for uncertain in (False,True):
                calls=[]
                def rows(sql: str,**_kwargs: object) -> list[dict]:
                    calls.append(sql)
                    if "system.parts" in sql:
                        return [{"name":"20300102_1_1_0","active":1,"rows":1,"bytes_on_disk":100}]
                    if "system.detached_parts" in sql:
                        return [detached] if kind=="detached" else []
                    if sql.startswith("CHECK TABLE"):
                        raise Blocked("later CHECK transport or empty response")
                    return []
                client=Mock()
                client.rows.side_effect=rows
                guest=Mock()
                path=base+"/detached/broken_20300102_1_1_0"
                guest.ssh.return_value=json.dumps({"verified_base_paths":[base],"broken_paths":[path],"errors":[]})
                evidence=self.directory/f"{kind}-{uncertain}"
                with (patch("powercut.ttl_window",return_value={}),patch("powercut.effective_guards",return_value=[]),
                      patch("powercut.verified_rowbinary",side_effect=fixture_verified),
                      patch("powercut.worker_data_paths",return_value=[base])):
                    with self.assertRaises(Blocked if uncertain else Refuted):
                        powercut.recovery(client,guest,[receipt],baseline_uncertain=uncertain,response_evidence=evidence)
                self.assertFalse(any(sql.startswith("CHECK TABLE") for sql in calls))
                if uncertain:
                    proof=json.loads((evidence/"worker-damage.jsonl").read_text())
                else:
                    fact=load_checkpoint(evidence,"fsync-powercut")
                    assert fact is not None
                    proof=json.loads((ROOT/fact["proofs"][0]["path"]).read_text())
                self.assertEqual(proof["baseline_uncertain"],uncertain)
                self.assertEqual(proof["classification"],"INCONCLUSIVE_INVALID_BASELINE" if uncertain else "VERIFIED_WORKER_DAMAGE")
                if kind=="detached":
                    self.assertEqual(proof["proof"],detached)
                else:
                    self.assertEqual(proof["proof"],{"path":path,"verified_worker_paths":[base]})

if __name__ == "__main__":
    unittest.main()
