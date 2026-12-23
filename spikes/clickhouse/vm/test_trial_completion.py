"""Actual controller loops with mocked transport/faults; no guest is launched."""
from __future__ import annotations

import hashlib
import json
import signal
import tempfile
import unittest
import uuid
from pathlib import Path
from types import SimpleNamespace
from typing import Any
from unittest.mock import Mock, patch

import powercut
from harness import ROOT, Manifest
from vm.control import ACK_FAULT_BOUND_NS, RUNTIME, Blocked
from vm.facts import checkpoint, load_checkpoint
from vm.fixture import Row
from vm.lifecycle import OwnerStopped
from vm.recovery import verified_pair


def fixture_verified(_client: object,row: Row,directory: Path,*,proofs_out: list[Path],payload: bytes | None = None) -> bytes:
    directory.mkdir(parents=True,exist_ok=True)
    data=directory/f"{uuid.uuid4().hex}.rowbinary"
    body=row.payload if payload is None else payload
    data.write_bytes(body)
    identifier=uuid.uuid4().hex
    powercut.save(data.with_suffix(".json"),{"query_id":identifier,"status":200,
        "response_path":str(data.relative_to(ROOT)),"classification":"VERIFIED_QUERY_FINISH",
        "transport_complete":True,"body_bytes":len(body),"body_sha256":hashlib.sha256(body).hexdigest(),
        "completion":[{"query_id":identifier,"type":"QueryFinish","exception_code":0}]})
    proofs_out.extend([data,data.with_suffix(".json")])
    return body


def fixture_recovery(_client: object,_guest: object,receipts: list[dict],**kwargs: Any) -> dict:
    directory=kwargs["response_evidence"]
    reads=[]
    for receipt in receipts:
        paths: list[Path]=[]
        fixture_verified(_client,receipt["row"],directory,proofs_out=paths)
        reads.append(verified_pair(receipt["table"],receipt["id"],paths))
    return {"content_matches":True,"verified_reads":reads}


def fixture_sensitivity(directory: Path) -> None:
    if (directory/"powercut-negative-control-checkpoint.json").exists():
        return
    proof=directory/"sensitivity-fixture.json"
    proof.write_text('{"control_lost":true}\n')
    checkpoint(directory,"powercut-negative-control","PASS",
               {"verdict":"PASS","measurement_complete":True,"dirty_content_loss_observed":1},[proof])


class TrialCompletionTests(unittest.TestCase):
    def setUp(self) -> None:
        RUNTIME.mkdir(parents=True, exist_ok=True)
        self.temporary = tempfile.TemporaryDirectory(prefix="unit-trial-", dir=RUNTIME)
        self.directory = Path(self.temporary.name)

    def tearDown(self) -> None:
        self.temporary.cleanup()

    def setup_trial(self) -> tuple[Manifest, Path, Mock, Mock]:
        manifest = Manifest(self.directory / "output")
        evidence = manifest.directory / "powercut"
        evidence.mkdir()
        powercut.save(evidence / "test-validity-policy.json", {"ack_to_fault_bound_ns": ACK_FAULT_BOUND_NS})
        fixture_sensitivity(evidence)
        guest = Mock(run_id="a" * 32)
        guest.boot_id.return_value = "boot-before"
        guest.verify_owned.return_value = {"verified": True}
        guest.hard_cut.return_value = self.fault(10)
        client = Mock()
        def query(sql: str,**kwargs: Any) -> SimpleNamespace:
            return SimpleNamespace(status=200,data=b"expected" if sql.startswith("SELECT") else b"",
                ack_monotonic_ns=100,query_id=kwargs.get("query_id","synthetic-ack"))
        def rows(sql: str,**kwargs: Any) -> list[dict]:
            if "system.query_log" in sql:
                return [{"query_id":kwargs["params"]["id"],"type":"QueryFinish","exception_code":0}]
            if "system.parts" in sql:
                return [{"name":"part","active":1,"rows":1,"bytes_on_disk":10}]
            if sql.startswith("CHECK TABLE"):
                return [{"result":1}]
            return []
        client.query.side_effect=query
        client.rows.side_effect=rows
        guest.ssh.return_value=json.dumps({"verified_base_paths":["/var/lib/clickhouse/store/aaa/aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa"],
                                          "broken_paths":[],"errors":[]})
        return manifest, evidence, guest, client

    @staticmethod
    def fault(elapsed: int) -> dict:
        return {"signal":"SIGKILL","returncode":-signal.SIGKILL,"kill_call_before_monotonic_ns":101,
                "kill_call_after_monotonic_ns":102,"confirmed_dead_monotonic_ns":100+elapsed}

    @staticmethod
    def prepare(_client: object, _columns: object, table: str, identifier: int, *_args: object) -> Row:
        return Row(table,identifier,str(20300101+identifier),b"expected",("event_id",),{"day":"2030-01-02"})

    def test_final_positive_progress_closed_stdout_or_stop_keeps_completed_fact(self) -> None:
        original = self.directory
        for stopped in (False, True):
            with self.subTest(stopped=stopped):
                self.directory = original / str(stopped)
                self.directory.mkdir()
                manifest,evidence,guest,client = self.setup_trial()
                def printed(message: str, **_kwargs: object) -> None:
                    if "powercut 15/15" in message:
                        if stopped:
                            raise OwnerStopped(signal.SIGTERM)
                        raise BrokenPipeError("stdout closed")
                with (patch("powercut.prepare_row",side_effect=self.prepare),patch("powercut.effective_guards",return_value=[]),
                      patch("powercut.reboot",return_value="boot-after"),patch("powercut.ttl_window",return_value={}),
                      patch("powercut.worker_data_paths",return_value=["/var/lib/clickhouse/store/aaa/aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa"]),
                      patch("builtins.print",side_effect=printed)):
                    if stopped:
                        with self.assertRaises(OwnerStopped):
                            powercut.record_experiment(manifest,"fsync-powercut",
                                lambda:powercut.positive(client,guest,evidence,{},sensitivity_proven=True),evidence)
                    else:
                        powercut.record_experiment(manifest,"fsync-powercut",
                            lambda:powercut.positive(client,guest,evidence,{},sensitivity_proven=True),evidence)
                self.assertEqual(guest.hard_cut.call_count,15)
                fact=load_checkpoint(evidence,"fsync-powercut")
                assert fact is not None
                self.assertEqual(fact["status"],"PASS")
                self.assertTrue(fact["observed"]["measurement_complete"])
                self.assertEqual(fact["observed"]["valid_cycles"],15)
                self.assertEqual(json.loads(manifest.path.read_text())["results"]["fsync-powercut"]["status"],"PASS")
        self.directory = original

    def test_old_invalid_anomaly_cannot_hide_fresh_timely_ack_loss(self) -> None:
        manifest,evidence,guest,client = self.setup_trial()
        guest.hard_cut.side_effect=[self.fault(ACK_FAULT_BOUND_NS+1),self.fault(10)]
        actual_recovery=powercut.recovery
        def verified(_client: object,row: Row,directory: Path,*,proofs_out: list[Path]) -> bytes:
            data=directory/"missing.rowbinary"
            data.write_bytes(b"")
            metadata=data.with_suffix(".json")
            powercut.save(metadata,{"query_id":"fresh-missing","status":200,"response_path":str(data.relative_to(ROOT)),
                "classification":"VERIFIED_QUERY_FINISH","transport_complete":True,"body_bytes":0,
                "body_sha256":hashlib.sha256(b"").hexdigest(),
                "completion":[{"query_id":"fresh-missing","type":"QueryFinish","exception_code":0}]})
            self.assertEqual(row.identifier,6)
            proofs_out.extend([data,metadata])
            return b""
        def recover(_client: object,_guest: object,receipts: list[dict],**kwargs: Any) -> dict:
            if kwargs.get("raw_evidence") is not None:
                raise Blocked("old invalid fault has uncertain damage")
            self.assertEqual([receipt["id"] for receipt in receipts],[6,7,8,9,10])
            self.assertFalse(kwargs["baseline_uncertain"])
            self.assertTrue(kwargs["health_baseline_uncertain"])
            return actual_recovery(client,guest,receipts,**kwargs)
        with (patch("powercut.prepare_row",side_effect=self.prepare),patch("powercut.effective_guards",return_value=[]),
              patch("powercut.reboot",return_value="boot-after"),patch("powercut.recovery",side_effect=recover),
              patch("powercut.ttl_window",return_value={}),patch("powercut.verified_rowbinary",side_effect=verified),
              patch("builtins.print")):
            powercut.record_experiment(manifest,"fsync-powercut",
                lambda:powercut.positive(client,guest,evidence,{},sensitivity_proven=True),evidence)
        saved=json.loads(manifest.path.read_text())["results"]["fsync-powercut"]
        self.assertEqual(saved["status"],"REFUTED")
        self.assertEqual(saved["observed"]["id"],6)
        self.assertEqual(saved["observed"]["kind"],"verified_ack_content_loss")
        self.assertEqual(guest.hard_cut.call_count,2)

    def test_positive_cannot_seal_zero_recovery_pairs(self) -> None:
        manifest,evidence,guest,client=self.setup_trial()
        with (patch("powercut.prepare_row",side_effect=self.prepare),patch("powercut.effective_guards",return_value=[]),
              patch("powercut.reboot",return_value="boot-after"),patch("powercut.recovery",return_value={"content_matches":True}),
              patch("builtins.print"),self.assertRaises(Blocked)):
            powercut.record_experiment(manifest,"fsync-powercut",
                lambda:powercut.positive(client,guest,evidence,{},sensitivity_proven=True),evidence)
        self.assertIsNone(load_checkpoint(evidence,"fsync-powercut"))
        self.assertEqual(json.loads(manifest.path.read_text())["results"]["fsync-powercut"]["status"],"BLOCKED")
        self.assertEqual(guest.hard_cut.call_count,1)

    def test_real_last_recovery_commits_before_optional_unrelated_probe_stop(self) -> None:
        manifest,evidence,guest,client=self.setup_trial()
        actual_rows=client.rows.side_effect
        stop=OwnerStopped(signal.SIGTERM)
        def rows(sql: str,**kwargs: Any) -> list[dict]:
            if "database!='powercut'" in sql:
                self.assertEqual(guest.hard_cut.call_count,15)
                fact=load_checkpoint(evidence,"fsync-powercut")
                assert fact is not None
                self.assertTrue(fact["observed"]["measurement_complete"])
                raise stop
            return actual_rows(sql,**kwargs)
        client.rows.side_effect=rows
        with (patch("powercut.prepare_row",side_effect=self.prepare),patch("powercut.effective_guards",return_value=[]),
              patch("powercut.reboot",return_value="boot-after"),patch("powercut.ttl_window",return_value={}),
              patch("powercut.worker_data_paths",return_value=["/var/lib/clickhouse/store/aaa/aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa"]),
              patch("builtins.print"),self.assertRaises(OwnerStopped) as caught):
            powercut.record_experiment(manifest,"fsync-powercut",
                lambda:powercut.positive(client,guest,evidence,{},sensitivity_proven=True),evidence)
        self.assertIs(caught.exception,stop)
        self.assertEqual(json.loads(manifest.path.read_text())["results"]["fsync-powercut"]["status"],"PASS")
        fact=load_checkpoint(evidence,"fsync-powercut")
        assert fact is not None
        self.assertEqual(len(fact["proofs"]),1204)  # Four baseline artifacts + 600 exact read/completion pairs.

    def test_real_recovery_missing_completion_member_cannot_seal_positive(self) -> None:
        manifest,evidence,guest,client=self.setup_trial()
        real_verified=powercut.verified_rowbinary
        def verified(*args: Any,proofs_out: list[Path]) -> bytes:
            data=real_verified(*args,proofs_out=proofs_out)
            proofs_out[1].unlink()  # Actual producer completed; required member subsequently disappeared.
            return data
        with (patch("powercut.prepare_row",side_effect=self.prepare),patch("powercut.effective_guards",return_value=[]),
              patch("powercut.reboot",return_value="boot-after"),patch("powercut.ttl_window",return_value={}),
              patch("powercut.worker_data_paths",return_value=["/var/lib/clickhouse/store/aaa/aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa"]),
              patch("powercut.verified_rowbinary",side_effect=verified),patch("builtins.print"),self.assertRaises(OSError)):
            powercut.record_experiment(manifest,"fsync-powercut",
                lambda:powercut.positive(client,guest,evidence,{},sensitivity_proven=True),evidence)
        self.assertIsNone(load_checkpoint(evidence,"fsync-powercut"))
        self.assertEqual(json.loads(manifest.path.read_text())["results"]["fsync-powercut"]["status"],"BLOCKED")

    def test_retained_nonempty_read_cannot_change_before_final_positive_seal(self) -> None:
        manifest,evidence,guest,client=self.setup_trial()
        retained: list[Path]=[]
        actual_pair=powercut.verified_pair
        def pair(table: str,identifier: int,paths: list[Path]) -> dict:
            if not retained:
                retained.append(paths[0])
            return actual_pair(table,identifier,paths)
        cuts=0
        def cut(**_kwargs: object) -> dict:
            nonlocal cuts
            cuts+=1
            if cuts == 15:
                retained[0].write_bytes(b"changed after verified read")
            return self.fault(10)
        guest.hard_cut.side_effect=cut
        with (patch("powercut.prepare_row",side_effect=self.prepare),patch("powercut.effective_guards",return_value=[]),
              patch("powercut.reboot",return_value="boot-after"),patch("powercut.ttl_window",return_value={}),
              patch("powercut.worker_data_paths",return_value=["/var/lib/clickhouse/store/aaa/aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa"]),
              patch("powercut.verified_pair",side_effect=pair),patch("builtins.print"),self.assertRaises(Blocked)):
            powercut.record_experiment(manifest,"fsync-powercut",
                lambda:powercut.positive(client,guest,evidence,{},sensitivity_proven=True),evidence)
        self.assertIsNone(load_checkpoint(evidence,"fsync-powercut"))
        self.assertEqual(json.loads(manifest.path.read_text())["results"]["fsync-powercut"]["status"],"BLOCKED")
