"""Common-finish boundary regressions with real manifest persistence, no engines."""
from __future__ import annotations

import json
import signal
import os
import tempfile
import unittest
from pathlib import Path
from typing import Any
from unittest.mock import Mock, patch

import powercut
from harness import Manifest
from vm.control import PROFILE_IDS, RUNTIME, Blocked
from vm.facts import checkpoint, load_checkpoint, resolve_result
from vm.lifecycle import OwnerStopped


class FinishProtocolTests(unittest.TestCase):
    def setUp(self) -> None:
        RUNTIME.mkdir(parents=True, exist_ok=True)
        self.temporary = tempfile.TemporaryDirectory(prefix="unit-finish-", dir=RUNTIME)
        self.directory = Path(self.temporary.name)

    def tearDown(self) -> None:
        self.temporary.cleanup()

    def proof(self, directory: Path) -> Path:
        path = directory / "specific-proof.json"
        path.write_text('{"verified":true}\n')
        return path

    def profile_cut(self, cut: str, *, stopped: bool = False) -> tuple[Manifest, BaseException | None, Mock, list[str]]:
        directory = self.directory / cut
        directory.mkdir()
        manifest = Manifest(directory / "output")
        evidence = manifest.directory / "powercut"
        evidence.mkdir()
        guest_directory = directory / "guest"
        guest_directory.mkdir()
        guest = Mock(http_port=19001)
        guest.verify_owned.return_value = {"verified": True}
        guest.boot_id.return_value = "synthetic-boot"
        guest.ssh.return_value = "synthetic-kernel"
        client = Mock()
        client.scalar.return_value = "26.8.36.3"
        client.rows.return_value = [{"verified": True}]
        events: list[str] = []
        positive_started = False
        def commit(identifier: str, status: str) -> dict:
            proof = evidence / f"{identifier}-proof.json"
            proof.write_text(json.dumps({"specific_proof":71,"identifier":identifier})+"\n")
            observed = {"verdict": status, "measurement_complete": True, "proof_id": 71,
                        "claim_not_validated": status == "MEASURED_UNQUANTIFIED"}
            checkpoint(evidence, identifier, status, observed, [proof])
            return observed
        def negative(*_args: object) -> dict:
            if cut == "zero-controls":
                return {"verdict":"BLOCKED","blocker":"3/3 controls persisted; sensitivity unproven",
                        "dirty_content_loss_observed":0,"cycles":[{"dirty_content_lost":False}]*3}
            return commit("powercut-negative-control", "PASS")
        def positive(*_args: object, **_kwargs: object) -> dict:
            nonlocal positive_started
            positive_started = True
            if cut == "incomplete":
                raise Blocked("incomplete positive trial")
            observed = commit("fsync-powercut", "PASS" if cut.startswith("positive-pass-") else "REFUTED")
            if stopped:
                raise OwnerStopped(signal.SIGTERM)
            return observed
        def throughput(*_args: object, **_kwargs: object) -> dict:
            if cut == "missing-checkpoint":
                (evidence/"powercut-negative-control-checkpoint.json").unlink()
            if cut.startswith("positive-pass-"):
                prior=load_checkpoint(evidence,"powercut-negative-control")
                assert prior is not None
                path=powercut.ROOT/prior["proofs"][0]["path"]
                if cut.endswith("loss"):
                    path.unlink()
                else:
                    path.write_bytes(b"corrupt sensitivity proof")
            if cut == "corrupt-prior":
                prior=load_checkpoint(evidence,"powercut-negative-control")
                assert prior is not None
                (powercut.ROOT/prior["proofs"][0]["path"]).write_bytes(b"corrupted during later normal action")
            if cut.startswith("evidence-symlink") or cut == "manifest-symlink":
                observed=commit("fsync-throughput","MEASURED_UNQUANTIFIED")
                foreign_manifest=Manifest(directory/"foreign")
                foreign=foreign_manifest.directory/"powercut"
                foreign.mkdir()
                for identifier,status in (("powercut-negative-control","PASS"),("fsync-powercut","PASS"),
                                          ("fsync-throughput","MEASURED_UNQUANTIFIED")):
                    proof=foreign/(identifier+".proof.json")
                    proof.write_text(json.dumps({"foreign":identifier}))
                    checkpoint(foreign,identifier,status,{"measurement_complete":True,"claim_not_validated":True},[proof])
                    powercut.publish_result(foreign_manifest,identifier,foreign)
                original_root=manifest.directory if cut == "manifest-symlink" else evidence
                original={str(path.relative_to(original_root)):path.read_bytes() for path in original_root.rglob("*") if path.is_file()}
                foreign_before={str(path.relative_to(foreign.parent)):path.read_bytes() for path in foreign.parent.rglob("*") if path.is_file()}
                preserved=original_root.with_name("preserved-original")
                original_root.rename(preserved)
                original_root.symlink_to(foreign.parent if cut == "manifest-symlink" else foreign,target_is_directory=True)
                self.symlink_case: dict[str,Any]={"original":original,"preserved":preserved,"foreign":foreign,
                                                "foreign_root":foreign.parent,"foreign_before":foreign_before}
                if cut.endswith("stop"):
                    stop=OwnerStopped(signal.SIGTERM)
                    self.symlink_case["stop"]=stop
                    raise stop
                return observed
            return commit("fsync-throughput", "MEASURED_UNQUANTIFIED")
        real_save, real_terminal, real_manifest_save = powercut.save, powercut.write_owned_json, manifest.save
        def save(path: Path, value: object) -> None:
            events.append(path.name)
            if (cut == "sidecar" and path.name == "fsync-powercut.json") or (
                    cut == "terminal-sidecar" and path.name == "owner-terminal.json"):
                raise OSError(cut + " persistent write failure")
            real_save(path, value)
        def terminal(path: Path, value: dict, run_id: str, **kwargs: object) -> None:
            events.append("terminal:" + value["status"])
            if value["status"] != "STARTING" and cut in {"terminal", "stop-terminal"}:
                if cut == "stop-terminal":
                    raise OwnerStopped(signal.SIGINT)
                raise OSError("terminal persistent write failure")
            real_terminal(path, value, run_id, create=bool(kwargs.get("create", False)))
        def manifest_save() -> None:
            events.append("manifest-save")
            if (cut == "manifest" and positive_started) or (cut == "final-save" and guest.close.called):
                raise OSError(cut + " persistent write failure")
            if cut == "stop-final-save" and guest.close.called:
                raise OwnerStopped(signal.SIGINT)
            real_manifest_save()
        def close() -> None:
            events.append("close")
            if cut == "close":
                raise OSError("close failed")
            if cut == "stop-close":
                raise OwnerStopped(signal.SIGINT)
        guest.close.side_effect = close
        failure: BaseException | None = None
        with (patch("powercut.prepare", return_value={"prepared": True}), patch("powercut.Guest", return_value=guest),
              patch("powercut.Client", return_value=client), patch("powercut.ready"), patch("powercut.create", return_value={}),
              patch("powercut.establish_provisioning_barrier"), patch("powercut.negative", side_effect=negative),
              patch("powercut.positive", side_effect=positive), patch("powercut.throughput", side_effect=throughput),
              patch("powercut.save", side_effect=save), patch("powercut.write_owned_json", side_effect=terminal),
              patch.object(manifest, "save", side_effect=manifest_save)):
            try:
                powercut.execute_profile(manifest, guest_directory, evidence)
            except BaseException as error:
                failure = error
        return manifest, failure, guest, events

    def test_initial_critical_proof_failures_are_ineligible(self) -> None:
        for index, seam in enumerate(("atomic_new", "hashlib.sha256", "os.fsync", "os.link", "os.replace")):
            with self.subTest(seam=seam):
                directory = self.directory / str(index)
                directory.mkdir()
                proof = self.proof(directory)
                with patch("vm.facts." + seam, side_effect=OSError("critical IO")), self.assertRaises(OSError):
                    checkpoint(directory, "fsync-throughput", "REFUTED", {"measurement_complete": True}, [proof])
                self.assertIsNone(load_checkpoint(directory, "fsync-throughput"))

    def test_postreplace_error_reloads_committed_fact_and_still_surfaces_infra_failure(self) -> None:
        manifest = Manifest(self.directory / "output")
        proof = self.proof(self.directory)
        real_replace = os.replace
        def replace(source: Path, target: Path) -> None:
            real_replace(source, target)
            raise OSError("after successful replace")
        def action() -> dict:
            with patch("vm.facts.os.replace", side_effect=replace):
                checkpoint(self.directory, "fsync-throughput", "REFUTED",
                           {"measurement_complete": True, "missed_slots": 120}, [proof])
            return {"verdict": "PASS"}
        with self.assertRaisesRegex(OSError, "after successful replace"):
            powercut.record_experiment(manifest, "fsync-throughput", action, self.directory)
        saved = json.loads(manifest.path.read_text())["results"]["fsync-throughput"]
        self.assertEqual(saved["status"], "REFUTED")
        self.assertEqual(saved["observed"]["missed_slots"], 120)

    def test_partial_refutation_can_enrich_to_complete_but_failed_enrichment_keeps_prior(self) -> None:
        proof = self.proof(self.directory)
        partial = {"measurement_complete": False, "completed_blocks": [0]}
        checkpoint(self.directory, "fsync-throughput", "REFUTED", partial, [proof])
        with patch("vm.facts.os.replace", side_effect=OSError("enrichment IO")), self.assertRaises(OSError):
            checkpoint(self.directory, "fsync-throughput", "REFUTED", {"measurement_complete": True}, [proof])
        self.assertEqual(resolve_result(self.directory, "fsync-throughput")[1], partial)
        checkpoint(self.directory, "fsync-throughput", "REFUTED", {"measurement_complete": True, "blocks": 4}, [proof])
        self.assertTrue(resolve_result(self.directory, "fsync-throughput")[1]["measurement_complete"])

    def test_persistent_sidecar_failure_still_publishes_fact_and_all_remaining_ids(self) -> None:
        manifest, failure, guest, events = self.profile_cut("sidecar")
        self.assertIsInstance(failure, powercut.PublicationFailure)
        self.assertEqual(set(manifest.results), set(PROFILE_IDS))
        saved = json.loads(manifest.path.read_text())["results"]
        self.assertEqual(saved["fsync-powercut"]["status"], "REFUTED")
        self.assertEqual(saved["fsync-throughput"]["status"], "BLOCKED")
        self.assertEqual(saved["fsync-powercut"]["observed"]["proof_id"], 71)
        guest.close.assert_called_once()
        self.assertEqual(events[-1], "manifest-save")

    def test_real_manifest_ram_before_save_failure_is_not_persisted_authority(self) -> None:
        manifest, failure, _guest, events = self.profile_cut("manifest")
        self.assertIsInstance(failure, powercut.PublicationFailure)
        self.assertEqual(set(manifest.results), set(PROFILE_IDS))
        saved = json.loads(manifest.path.read_text())["results"]
        self.assertNotIn("fsync-powercut", saved)
        status, observed, _ = resolve_result(manifest.directory / "powercut", "fsync-powercut")
        self.assertEqual(status, "REFUTED")
        self.assertEqual(observed["proof_id"], 71)
        self.assertEqual(events[-1], "manifest-save")

    def test_sticky_first_stop_survives_all_secondary_finish_failures(self) -> None:
        for cut in ("close", "terminal", "terminal-sidecar", "manifest", "final-save", "stop-close", "stop-terminal", "stop-final-save"):
            with self.subTest(cut=cut):
                manifest, failure, guest, events = self.profile_cut(cut, stopped=True)
                self.assertIsInstance(failure, OwnerStopped)
                assert isinstance(failure, OwnerStopped)
                self.assertEqual(failure.signum, signal.SIGTERM)
                self.assertEqual(set(manifest.results), set(PROFILE_IDS))
                self.assertEqual(resolve_result(manifest.directory / "powercut", "fsync-powercut")[0], "REFUTED")
                guest.close.assert_called_once()
                self.assertIn("owner-terminal.json", events)
                self.assertEqual(events[-1], "manifest-save")

    def test_first_stop_during_final_terminal_write_updates_remaining_control_metadata(self) -> None:
        manifest,failure,_guest,_events=self.profile_cut("stop-terminal")
        self.assertIsInstance(failure,OwnerStopped)
        assert isinstance(failure,OwnerStopped)
        self.assertEqual(failure.signum,signal.SIGINT)
        sidecar=json.loads((manifest.directory/"powercut/owner-terminal.json").read_text())
        self.assertTrue(sidecar["owner_interrupted"])
        self.assertEqual(sidecar["signal"],signal.SIGINT)
        saved=json.loads(manifest.path.read_text())
        self.assertEqual(saved["vm_control"]["signal"],signal.SIGINT)
        self.assertTrue(saved["vm_control"]["owner_interrupted"])

    def test_normal_finish_revalidates_old_published_proofs_and_keeps_healthy_siblings(self) -> None:
        manifest,failure,_guest,_events=self.profile_cut("corrupt-prior")
        self.assertIsInstance(failure,powercut.PublicationFailure)
        saved=json.loads(manifest.path.read_text())["results"]
        self.assertEqual(saved["powercut-negative-control"]["status"],"BLOCKED")
        self.assertTrue(saved["powercut-negative-control"]["observed"]["checkpoint_unverifiable"])
        self.assertEqual(saved["fsync-powercut"]["status"],"REFUTED")
        self.assertEqual(saved["fsync-throughput"]["status"],"MEASURED_UNQUANTIFIED")

    def test_outer_finish_keeps_zero_control_candidate_diagnostics(self) -> None:
        manifest,failure,_guest,_events=self.profile_cut("zero-controls")
        self.assertIsInstance(failure,Blocked)
        saved=json.loads(manifest.path.read_text())["results"]["powercut-negative-control"]
        self.assertEqual(saved["status"],"BLOCKED")
        candidate=saved["observed"]["diagnostics"]["inconclusive_result"]
        self.assertEqual(candidate["dirty_content_loss_observed"],0)
        self.assertEqual(len(candidate["cycles"]),3)
        sidecar=json.loads((manifest.directory/"powercut/powercut-negative-control.json").read_text())
        self.assertEqual(sidecar["diagnostics"]["inconclusive_result"],candidate)
        self.assertIsNone(load_checkpoint(manifest.directory/"powercut","powercut-negative-control"))

    def test_positive_pass_revalidates_sensitivity_dependency_after_later_proof_damage(self) -> None:
        for damage in ("loss","corruption"):
            with self.subTest(damage=damage):
                manifest,failure,_guest,_events=self.profile_cut("positive-pass-"+damage)
                self.assertIsInstance(failure,powercut.PublicationFailure)
                saved=json.loads(manifest.path.read_text())["results"]
                self.assertEqual(saved["powercut-negative-control"]["status"],"BLOCKED")
                self.assertEqual(saved["fsync-powercut"]["status"],"BLOCKED")
                self.assertEqual(saved["fsync-throughput"]["status"],"MEASURED_UNQUANTIFIED")

    def test_missing_required_checkpoint_at_normal_finish_is_nonzero_after_all_publications(self) -> None:
        manifest,failure,_guest,_events=self.profile_cut("missing-checkpoint")
        self.assertIsInstance(failure,powercut.PublicationFailure)
        saved=json.loads(manifest.path.read_text())["results"]
        self.assertEqual(saved["powercut-negative-control"]["status"],"BLOCKED")
        self.assertEqual(saved["fsync-powercut"]["status"],"REFUTED")
        self.assertEqual(saved["fsync-throughput"]["status"],"MEASURED_UNQUANTIFIED")

    def test_replaced_whole_evidence_directory_blocks_all_projections_without_foreign_writes(self) -> None:
        for stopped in (False,True):
            with self.subTest(stopped=stopped):
                manifest,failure,_guest,_events=self.profile_cut("evidence-symlink-stop" if stopped else "evidence-symlink")
                case=self.symlink_case
                self.assertIsNotNone(failure)
                if stopped:
                    self.assertIs(failure,case["stop"])
                with self.subTest(property="A manifest"):
                    saved=json.loads(manifest.path.read_text())["results"]
                    self.assertEqual(set(saved),set(PROFILE_IDS))
                    self.assertTrue(all(item["status"] == "BLOCKED" for item in saved.values()))
                with self.subTest(property="B untouched"):
                    foreign=case["foreign"]
                    self.assertEqual({str(path.relative_to(foreign.parent)):path.read_bytes() for path in foreign.parent.rglob("*") if path.is_file()},case["foreign_before"])
                preserved=case["preserved"]
                self.assertEqual({str(path.relative_to(preserved)):path.read_bytes() for path in preserved.rglob("*") if path.is_file()},case["original"])

    def test_replaced_manifest_directory_fails_closed_without_foreign_record_or_finalsave(self) -> None:
        _manifest,failure,_guest,_events=self.profile_cut("manifest-symlink")
        self.assertIsNotNone(failure)
        case=self.symlink_case
        foreign=case["foreign_root"]
        self.assertEqual({str(path.relative_to(foreign)):path.read_bytes() for path in foreign.rglob("*") if path.is_file()},case["foreign_before"])
        preserved=case["preserved"]
        self.assertEqual({str(path.relative_to(preserved)):path.read_bytes() for path in preserved.rglob("*") if path.is_file()},case["original"])

    def test_incomplete_is_nonzero_but_completed_scientific_refutation_is_normal(self) -> None:
        manifest, failure, _guest, _events = self.profile_cut("incomplete")
        self.assertIsInstance(failure, Blocked)
        self.assertEqual(manifest.results["fsync-powercut"]["status"], "BLOCKED")
        self.assertEqual(manifest.results["fsync-throughput"]["status"], "BLOCKED")
        completed, failure, _guest, _events = self.profile_cut("completed")
        self.assertIsNone(failure)
        self.assertEqual(completed.results["fsync-powercut"]["status"], "REFUTED")

    def test_one_checkpoint_resolution_failure_does_not_skip_other_identifiers(self) -> None:
        manifest = Manifest(self.directory / "output")
        actual_resolve = powercut.resolve_result
        def resolve(directory: Path, identifier: str, **kwargs: Any) -> tuple:
            if identifier == PROFILE_IDS[0]:
                raise OSError("first checkpoint unreadable")
            return actual_resolve(directory, identifier, **kwargs)
        with patch("powercut.resolve_result", side_effect=resolve), self.assertRaises(powercut.PublicationFailure):
            powercut.reconcile_remaining(manifest, self.directory, Blocked("unfinished"))
        self.assertEqual(set(manifest.results), set(PROFILE_IDS[1:]))
        self.assertTrue(all(item["status"] == "BLOCKED" for item in manifest.results.values()))

    def test_definitive_worker_proof_precedes_optional_damage_log(self) -> None:
        with patch("powercut.append_receipt", side_effect=OSError("optional log failed")), self.assertRaises(powercut.Refuted):
            powercut.adjudicate_worker_damage("detached_part", {"table": "events_raw", "name": "part"},
                                             self.directory, baseline_uncertain=False)
        status, observed, _ = resolve_result(self.directory, "fsync-powercut")
        self.assertEqual(status, "REFUTED")
        self.assertEqual(observed["proof"]["name"], "part")

    def test_complete_fact_cannot_be_replaced_by_partial_same_status_or_other_verdict(self) -> None:
        for status in ("PASS", "MEASURED_UNQUANTIFIED", "REFUTED"):
            with self.subTest(status=status):
                directory = self.directory / status
                directory.mkdir()
                proof = self.proof(directory)
                observation = {"verdict": status, "measurement_complete": True, "slots": 120,
                               "claim_not_validated": status == "MEASURED_UNQUANTIFIED"}
                checkpoint(directory, "fsync-throughput", status, observation, [proof])
                original = (directory / "fsync-throughput-checkpoint.json").read_bytes()
                for candidate in ("REFUTED", "PASS", "MEASURED_UNQUANTIFIED"):
                    checkpoint(directory, "fsync-throughput", candidate, {"measurement_complete": False}, [proof])
                    self.assertEqual((directory / "fsync-throughput-checkpoint.json").read_bytes(), original)

    def test_normal_return_and_ram_only_manifest_never_establish_a_fact(self) -> None:
        manifest = Manifest(self.directory / "output")
        manifest.results["fsync-powercut"] = {"status": "REFUTED"}
        with self.assertRaises(Blocked):
            powercut.record_experiment(manifest, "fsync-powercut", lambda: {"verdict": "PASS"}, self.directory)
        self.assertEqual(manifest.results["fsync-powercut"]["status"], "BLOCKED")

    def test_stop_outlives_secondary_terminal_sidecar_failure_and_final_save_is_attempted(self) -> None:
        manifest = Manifest(self.directory / "output")
        evidence = manifest.directory / "powercut"
        evidence.mkdir()
        guest_directory = self.directory / "guest"
        guest_directory.mkdir()
        guest = Mock(http_port=19001)
        client = Mock()
        client.scalar.return_value = "26.8.36.3"
        client.rows.return_value = [{"schema": "verified"}]
        guest.verify_owned.return_value = {"verified": True}
        guest.ssh.return_value = "synthetic"
        guest.boot_id.return_value = "synthetic-boot"
        def negative(*_args: object) -> dict:
            observed = {"verdict": "PASS", "measurement_complete": True}
            checkpoint(evidence, "powercut-negative-control", "PASS", observed, [self.proof(evidence)])
            return observed
        def stopped(*_args: object, **_kwargs: object) -> None:
            checkpoint(evidence, "fsync-powercut", "REFUTED", {"verified_loss": 71, "measurement_complete": True},
                       [self.proof(evidence)])
            raise OwnerStopped(signal.SIGTERM)
        real_save = powercut.save
        def save(path: Path, value: object) -> None:
            if path.name == "owner-terminal.json":
                raise OSError("terminal sidecar unavailable")
            real_save(path, value)
        with (patch("powercut.prepare", return_value={"prepared": True}), patch("powercut.Guest", return_value=guest),
              patch("powercut.Client", return_value=client), patch("powercut.ready"), patch("powercut.create", return_value={}),
              patch("powercut.establish_provisioning_barrier"), patch("powercut.negative", side_effect=negative),
              patch("powercut.positive", side_effect=stopped), patch("powercut.save", side_effect=save),
              patch.object(manifest, "save", wraps=manifest.save) as final_save):
            with self.assertRaises(OwnerStopped) as caught:
                powercut.execute_profile(manifest, guest_directory, evidence)
        self.assertEqual(caught.exception.signum, signal.SIGTERM)
        self.assertGreaterEqual(final_save.call_count, 4)
        guest.close.assert_called_once()
        fact = load_checkpoint(evidence, "fsync-powercut")
        assert fact is not None
        self.assertEqual(fact["observed"]["verified_loss"], 71)
        saved = json.loads(manifest.path.read_text())
        self.assertEqual(saved["results"]["fsync-powercut"]["status"], "REFUTED")
