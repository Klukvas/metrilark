"""Real nested cleanup and projection boundaries, using only private tiny files."""
from __future__ import annotations

import json
import hashlib
import os
import signal
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock, patch

import powercut
from harness import ROOT, Manifest
from vm.control import RUNTIME, Blocked
from vm.facts import checkpoint, load_checkpoint, immutable_json
from vm.fixture import Row
from vm.guest import Guest
from vm.lifecycle import OwnerStopped, termination_signals, write_owned_json
from vm.process import OwnedQemu
from vm.recovery import verified_rowbinary
from vm.recovery import verified_pair
from vm.test_trial_completion import fixture_verified, fixture_sensitivity


class EvidenceBoundaryTests(unittest.TestCase):
    def setUp(self) -> None:
        RUNTIME.mkdir(parents=True, exist_ok=True)
        self.temporary = tempfile.TemporaryDirectory(prefix="unit-boundary-", dir=RUNTIME)
        self.directory = Path(self.temporary.name)

    def tearDown(self) -> None:
        self.temporary.cleanup()

    def test_real_recovery_stop_survives_metadata_io_after_select_or_flush(self) -> None:
        row = Row("events_raw",1,"20300102",b"expected",("event_id",),{})
        for phase in ("select","flush"):
            with self.subTest(phase=phase):
                client = Mock()
                stop = OwnerStopped(signal.SIGTERM)
                client.query.side_effect = ([stop] if phase == "select" else
                    [SimpleNamespace(status=200,data=row.payload,query_id="q"),stop])
                with patch("vm.recovery.write_evidence_text",side_effect=OSError("metadata IO")), self.assertRaises(OwnerStopped) as caught:
                    verified_rowbinary(client,row,self.directory/phase)
                self.assertIs(caught.exception,stop)

    def test_nested_guest_close_and_constructor_keep_original_stop(self) -> None:
        stop = OwnerStopped(signal.SIGTERM)
        guest = Guest.__new__(Guest)
        guest.process = Mock()
        guest.process.started=True
        guest.process.cleanup_outcome=None
        guest.process.poll.return_value = None
        guest.process.owner_close.side_effect = OSError("owner pipe IO")
        with patch.object(guest,"verify_child",side_effect=stop), self.assertRaises(OwnerStopped) as caught:
            guest.close()
        self.assertIs(caught.exception,stop)
        with (patch("vm.process.write_owned_json"),patch("vm.process.subprocess.Popen"),
              patch.object(OwnedQemu,"receive",side_effect=stop),
              patch.object(OwnedQemu,"owner_close",side_effect=OSError("constructor cleanup")),
              self.assertRaises(OwnerStopped) as caught):
            OwnedQemu(self.directory,{"boot_number":1,"run_id":"a"*32})
        self.assertIs(caught.exception,stop)

    def test_previously_published_fact_becomes_explicit_unverifiable_projection(self) -> None:
        for status,damage in (("PASS","corrupt"),("PASS","remove"),("REFUTED","corrupt"),("REFUTED","remove")):
            with self.subTest(status=status,damage=damage):
                directory = self.directory/f"{status}-{damage}"
                directory.mkdir()
                manifest=Manifest(directory/"output")
                evidence=manifest.directory/"powercut"
                evidence.mkdir()
                proof=evidence/"proof.json"
                proof.write_text('{"verified":true}\n')
                if status == "PASS":
                    fixture_sensitivity(evidence)
                checkpoint(evidence,"fsync-powercut",status,{"measurement_complete":True},[proof])
                powercut.publish_result(manifest,"fsync-powercut",evidence)
                fact=load_checkpoint(evidence,"fsync-powercut")
                assert fact is not None
                original=(evidence/"fsync-powercut-checkpoint.json").read_bytes()
                immutable=ROOT/fact["proofs"][0]["path"]
                if damage == "corrupt":
                    immutable.write_bytes(b"corrupt")
                else:
                    immutable.unlink()
                action=Mock()
                with self.assertRaises(Blocked):
                    powercut.record_experiment(manifest,"fsync-powercut",action,evidence)
                action.assert_not_called()
                self.assertEqual(json.loads(manifest.path.read_text())["results"]["fsync-powercut"]["status"],"BLOCKED")
                with self.assertRaises(powercut.PublicationFailure):
                    powercut.reconcile_remaining(manifest,evidence,Blocked("proof no longer verifiable"))
                saved=json.loads(manifest.path.read_text())["results"]
                self.assertEqual(saved["fsync-powercut"]["status"],"BLOCKED")
                self.assertTrue(saved["fsync-powercut"]["observed"]["checkpoint_unverifiable"])
                self.assertTrue(json.loads((evidence/"fsync-powercut.json").read_text())["checkpoint_unverifiable"])
                self.assertEqual((evidence/"fsync-powercut-checkpoint.json").read_bytes(),original)
                self.assertEqual(len(saved),3)

    def test_inconclusive_return_retains_actual_blocker_without_scientific_authority(self) -> None:
        manifest=Manifest(self.directory/"output")
        returned={"verdict":"BLOCKED","blocker":"3/3 unsynced controls persisted; sensitivity unproven",
                  "cycles":[{"dirty_content_lost":False}]*3,"dirty_content_loss_observed":0}
        with self.assertRaises(Blocked):
            powercut.record_experiment(manifest,"powercut-negative-control",lambda:returned,self.directory)
        saved=json.loads(manifest.path.read_text())["results"]["powercut-negative-control"]
        self.assertEqual(saved["blocker"],returned["blocker"])
        self.assertEqual(saved["observed"]["diagnostics"]["inconclusive_result"],returned)
        self.assertIsNone(load_checkpoint(self.directory,"powercut-negative-control"))

    def test_first_signal_latch_forbids_insert_and_cut_after_a_masked_nested_error(self) -> None:
        client=Mock()
        manifest=Manifest(self.directory/"output")
        action=Mock()
        guest=Guest.__new__(Guest)
        guest.process=Mock()
        row=Row("events_raw",1,"20300102",b"expected",("event_id",),{})
        with self.assertRaises(OwnerStopped) as caught:
            with termination_signals():
                handler=signal.getsignal(signal.SIGTERM)
                assert callable(handler)
                try:
                    try:
                        handler(signal.SIGTERM,None)
                    except OwnerStopped:
                        raise OSError("nested layer masked stop")
                except OSError:
                    pass
                with self.assertRaises(OwnerStopped):
                    powercut.synchronous_insert(client,row,self.directory)
                with self.assertRaises(OwnerStopped):
                    guest.hard_cut(verified=True)
                with self.assertRaises(OwnerStopped):
                    OwnedQemu.__new__(OwnedQemu).hard_cut()
                with self.assertRaises(OwnerStopped):
                    powercut.record_experiment(manifest,"fsync-powercut",action,self.directory)
        self.assertEqual(caught.exception.signum,signal.SIGTERM)
        client.query.assert_not_called()
        guest.process.hard_cut.assert_not_called()
        action.assert_not_called()

    def test_completion_digest_is_pinned_and_original_sources_may_change_after_sealing(self) -> None:
        row=Row("events_raw",1,"20300102",b"expected",("event_id",),{})
        for sealed in (False,True):
            with self.subTest(sealed=sealed):
                directory=self.directory/str(sealed)
                directory.mkdir()
                paths: list[Path]=[]
                fixture_verified(Mock(),row,directory,proofs_out=paths)
                binding=verified_pair(row.table,row.identifier,paths)
                digests={binding["response_path"]:binding["body_sha256"],binding["metadata_path"]:binding["completion_sha256"]}
                observed={"measurement_complete":True,"verified_row":1}
                fixture_sensitivity(directory)
                if sealed:
                    checkpoint(directory,"fsync-powercut","PASS",observed,paths,proof_digests=digests)
                metadata=json.loads(paths[1].read_text())
                metadata["later_annotation"]="metadata remained valid but bytes changed"
                paths[1].write_text(json.dumps(metadata))
                if sealed:
                    paths[0].write_bytes(b"later source mutation")
                    self.assertIsNotNone(load_checkpoint(directory,"fsync-powercut"))
                else:
                    with self.assertRaises(Blocked):
                        checkpoint(directory,"fsync-powercut","PASS",observed,paths,proof_digests=digests)
                    self.assertIsNone(load_checkpoint(directory,"fsync-powercut"))

    def test_pass_requires_verified_sensitivity_but_refutation_has_no_dependency(self) -> None:
        proof=self.directory/"durability-proof.json"
        proof.write_text('{"verified_observation":true}\n')
        with self.assertRaises(Blocked):
            checkpoint(self.directory,"fsync-powercut","PASS",{"measurement_complete":True},[proof])
        self.assertIsNone(load_checkpoint(self.directory,"fsync-powercut"))
        checkpoint(self.directory,"fsync-powercut","REFUTED",{"measurement_complete":True,"lost_row":1},[proof])
        fact=load_checkpoint(self.directory,"fsync-powercut")
        assert fact is not None
        self.assertEqual(fact["status"],"REFUTED")
        self.assertEqual(fact["dependencies"],[])

    def test_intact_foreign_negative_checkpoint_cannot_substitute_for_this_run(self) -> None:
        manifests=[]
        evidence_paths=[]
        for run in ("A","B"):
            manifest=Manifest(self.directory/run)
            evidence=manifest.directory/"powercut"
            evidence.mkdir()
            for identifier,status in (("powercut-negative-control","PASS"),("fsync-powercut","PASS"),
                                      ("fsync-throughput","MEASURED_UNQUANTIFIED")):
                proof=evidence/(identifier+"-source.json")
                proof.write_text(json.dumps({"run":run,"identifier":identifier}))
                checkpoint(evidence,identifier,status,{"measurement_complete":True,"claim_not_validated":True,"run":run},[proof])
                powercut.publish_result(manifest,identifier,evidence)
            manifests.append(manifest)
            evidence_paths.append(evidence)
        a,b=evidence_paths
        b_before={str(path.relative_to(b.parent)):path.read_bytes() for path in b.parent.rglob("*") if path.is_file()}
        a_positive=(a/"fsync-powercut-checkpoint.json").read_bytes()
        foreign=(b/"powercut-negative-control-checkpoint.json").read_bytes()
        (a/"powercut-negative-control-checkpoint.json").write_bytes(foreign)
        with self.assertRaises(powercut.PublicationFailure):
            powercut.reconcile_remaining(manifests[0],a)
        saved=json.loads(manifests[0].path.read_text())["results"]
        self.assertEqual(saved["powercut-negative-control"]["status"],"BLOCKED")
        self.assertEqual(saved["fsync-powercut"]["status"],"BLOCKED")
        self.assertEqual(saved["fsync-throughput"]["status"],"MEASURED_UNQUANTIFIED")
        self.assertEqual((a/"powercut-negative-control-checkpoint.json").read_bytes(),foreign)
        self.assertEqual((a/"fsync-powercut-checkpoint.json").read_bytes(),a_positive)
        self.assertEqual({str(path.relative_to(b.parent)):path.read_bytes() for path in b.parent.rglob("*") if path.is_file()},b_before)

    def test_positive_dependency_pins_exact_verified_canonical_bytes(self) -> None:
        manifest=Manifest(self.directory/"output")
        evidence=manifest.directory/"powercut"
        evidence.mkdir()
        fixture_sensitivity(evidence)
        proof=evidence/"positive-proof.json"
        proof.write_text('{"rows_survived":true}\n')
        fact=checkpoint(evidence,"fsync-powercut","PASS",{"measurement_complete":True},[proof])
        positive_before=(evidence/"fsync-powercut-checkpoint.json").read_bytes()
        negative_path=evidence/"powercut-negative-control-checkpoint.json"
        original=negative_path.read_bytes()
        self.assertEqual(fact["dependencies"][0]["sha256"],hashlib.sha256(original).hexdigest())
        self.assertFalse(Path(fact["evidence_directory"]).is_absolute())
        self.assertFalse(Path(fact["immutable_store"]).is_absolute())
        self.assertFalse(Path(fact["dependencies"][0]["checkpoint"]).is_absolute())
        changed=json.loads(original)
        changed["observed"]["new_annotation"]="valid same-run checkpoint, different bytes"
        negative_path.write_text(json.dumps(changed))
        negative=load_checkpoint(evidence,"powercut-negative-control")
        assert negative is not None
        self.assertEqual(negative["status"],"PASS")
        with self.assertRaises(Blocked):
            load_checkpoint(evidence,"fsync-powercut")
        self.assertEqual((evidence/"fsync-powercut-checkpoint.json").read_bytes(),positive_before)

    def test_canonical_proofs_and_sources_reject_symlink_or_foreign_store_targets(self) -> None:
        a,b,c=(self.directory/name for name in ("A","B","C"))
        for directory in (a,b,c):
            directory.mkdir()
        fixture_sensitivity(a)
        fixture_sensitivity(b)
        fact=load_checkpoint(a,"powercut-negative-control")
        other=load_checkpoint(b,"powercut-negative-control")
        assert fact is not None and other is not None
        owned=ROOT/fact["proofs"][0]["path"]
        foreign=ROOT/other["proofs"][0]["path"]
        original=owned.read_bytes()
        owned.unlink()
        owned.symlink_to(foreign)
        with self.assertRaises(Blocked):
            load_checkpoint(a,"powercut-negative-control")
        owned.unlink()
        owned.write_bytes(original)
        canonical=a/"powercut-negative-control-checkpoint.json"
        canonical.unlink()
        canonical.symlink_to(b/"powercut-negative-control-checkpoint.json")
        with self.assertRaises(Blocked):
            load_checkpoint(a,"powercut-negative-control")
        with self.assertRaises(Blocked):
            checkpoint(a,"fsync-throughput","REFUTED",{"measurement_complete":True},[b/"sensitivity-fixture.json"])
        (c/"immutable-facts").symlink_to(b/"immutable-facts",target_is_directory=True)
        proof=c/"source.json"
        proof.write_text('{"own":true}\n')
        with self.assertRaises(Blocked):
            checkpoint(c,"fsync-throughput","REFUTED",{"measurement_complete":True},[proof])
        self.assertEqual(foreign.read_bytes(),original)
        fifo=a/"not-a-regular-proof"
        os.mkfifo(fifo)
        with self.assertRaises(Blocked):
            checkpoint(a,"fsync-throughput","REFUTED",{"measurement_complete":True},[fifo])

    def test_raw_error_receipt_and_immutable_projection_entrypoints_reject_foreign_ancestor(self) -> None:
        foreign=self.directory/"foreign"
        foreign.mkdir()
        marker=foreign/"marker.json"
        marker.write_text('{"unchanged":true}\n')
        alias=self.directory/"alias"
        alias.symlink_to(foreign,target_is_directory=True)
        before={str(path.relative_to(foreign)):path.read_bytes() for path in foreign.rglob("*") if path.is_file()}
        row=Row("events_raw",1,"20300102",b"expected",("event_id",),{})
        client=Mock()
        client.query.return_value=SimpleNamespace(status=200,data=b"late exception",query_id="q",ack_monotonic_ns=1)
        actions=(lambda:powercut.save(alias/"sidecar.json",{"error":"inconclusive"}),
                 lambda:powercut.append_receipt(alias/"receipt.jsonl",{"event":"not-an-ACK"}),
                 lambda:immutable_json(alias/"immutable.json",{"observed":True}),
                 lambda:powercut.synchronous_insert(client,row,alias),
                 lambda:verified_rowbinary(client,row,alias/"recovery"),
                 lambda:write_owned_json(alias/"terminal.json",{"status":"BLOCKED"},"unit",create=True))
        for index,action in enumerate(actions):
            with self.subTest(entrypoint=index),self.assertRaises(Blocked):
                action()
        self.assertEqual({str(path.relative_to(foreign)):path.read_bytes() for path in foreign.rglob("*") if path.is_file()},before)
