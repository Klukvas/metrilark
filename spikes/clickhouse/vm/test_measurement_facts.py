"""Completion/failure monotonicity: pure facts and mocked ABBA, never an engine run."""
from __future__ import annotations

import json
import signal
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock, patch

import powercut
from vm.control import RUNTIME, Blocked
from vm.facts import checkpoint, load_checkpoint
from vm.fixture import Row
from vm.lifecycle import OwnerStopped


class MeasurementFactTests(unittest.TestCase):
    def setUp(self) -> None:
        RUNTIME.mkdir(parents=True, exist_ok=True)
        self.temporary = tempfile.TemporaryDirectory(prefix="unit-facts-", dir=RUNTIME)
        self.directory = Path(self.temporary.name)

    def tearDown(self) -> None:
        self.temporary.cleanup()

    def run_mocked(self, *, skipped: bool, restore_failure: bool = False,
                   settings_failure_block: int | None = None,
                   final_progress_error: BaseException | None = None,
                   omit_proof: str | None = None) -> tuple[Mock, dict]:
        client = Mock()
        command_count = 0
        def query(*_args: object, **_kwargs: object) -> None:
            nonlocal command_count
            command_count += 1
            if restore_failure and command_count > 20:
                raise RuntimeError("final restore disconnected")
        client.query.side_effect = query
        guest = Mock(run_id="a" * 32)
        guest.verify_owned.side_effect = RuntimeError("redundant ninth ownership probe must not occur")
        guest.collect_resources.return_value = {
            "memory_bytes":3*1024**3, "cpu_count":2, "cgroup_memory_max":1536*1024**2,
            "observed_host_load_average":[1.0,1.0,1.0]}
        clock = SimpleNamespace(now=0.0)
        def sleep(delay: float) -> None:
            clock.now += delay
        def insert(*_args: object, **_kwargs: object) -> SimpleNamespace:
            if skipped:
                clock.now += 1.0
                raise powercut.ExpiredSlot(clock.now)
            clock.now += 0.01
            return SimpleNamespace(query_id="synthetic-complete",wall_seconds=0.01)
        settings_count = 0
        def settings(*_args: object, **_kwargs: object) -> list:
            nonlocal settings_count
            current = settings_count
            settings_count += 1
            if current == settings_failure_block:
                raise RuntimeError("measurement fsync readback unavailable")
            return [{"table": table, "fsync": _args[1]} for table in powercut.TABLES]
        row = Row("events_raw",1,"20300102",b"expected",("event_id",),{})
        manifest = Mock(results={},directory=self.directory)
        def printed(message: str, **_kwargs: object) -> None:
            if "block 4/4" in message and final_progress_error is not None:
                raise final_progress_error
        real_save,real_immutable=powercut.save,powercut.immutable_json
        def save(path: Path,value: object) -> None:
            if path.name != omit_proof:
                real_save(path,value)
        def immutable(path: Path,value: object) -> None:
            if path.name != omit_proof:
                real_immutable(path,value)
        with (patch("powercut.prepare_row",return_value=row), patch("powercut.effective_fsync",side_effect=settings),
              patch("powercut.time.monotonic",side_effect=lambda:clock.now), patch("powercut.time.sleep",side_effect=sleep),
              patch("powercut.synchronous_insert",side_effect=insert), patch("builtins.print",side_effect=printed),
              patch("powercut.save",side_effect=save),patch("powercut.immutable_json",side_effect=immutable)):
            if omit_proof is not None:
                with self.assertRaises(Blocked):
                    powercut.record_experiment(manifest,"fsync-throughput",
                        lambda:powercut.throughput(client,guest,self.directory,{}),self.directory)
            elif settings_failure_block is not None or restore_failure:
                expected = "measurement fsync readback unavailable" if settings_failure_block is not None else "post-measurement cleanup incomplete"
                with self.assertRaisesRegex(RuntimeError,expected):
                    powercut.record_experiment(manifest,"fsync-throughput",
                        lambda:powercut.throughput(client,guest,self.directory,{}),self.directory)
            else:
                powercut.record_experiment(manifest,"fsync-throughput",
                    lambda:powercut.throughput(client,guest,self.directory,{}),self.directory)
        return manifest, manifest.record.call_args.args[3]

    def test_completed_refutation_survives_failed_final_restore_with_exact_observation(self) -> None:
        manifest, observed = self.run_mocked(skipped=True,restore_failure=True)
        self.assertEqual(manifest.record.call_args.args[1],"REFUTED")
        self.assertTrue(observed["measurement_complete"])
        self.assertEqual(len(observed["cadence_blocks"]),4)
        self.assertEqual(observed["diagnostics"]["cleanup"]["status"],"ERROR")
        self.assertIn("final restore disconnected",observed["diagnostics"]["cleanup"]["error"])
        self.assertEqual(json.loads((self.directory/"throughput-cleanup.json").read_text())["status"],"ERROR")

    def test_complete_unquantified_measurement_keeps_truthful_separate_cleanup_error(self) -> None:
        manifest, observed = self.run_mocked(skipped=False,restore_failure=True)
        self.assertEqual(manifest.record.call_args.args[1],"MEASURED_UNQUANTIFIED")
        self.assertTrue(observed["measurement_complete"])
        self.assertTrue(observed["claim_not_validated"])
        self.assertEqual(observed["cadence_verdict"],"PASS")
        self.assertIsNotNone(observed["metrics"]["1"]["p95_http_seconds"])
        self.assertEqual(observed["diagnostics"]["cleanup"]["status"],"ERROR")

    def test_validation_failure_during_measurement_without_prior_fact_is_still_blocked(self) -> None:
        manifest, observed = self.run_mocked(skipped=False,settings_failure_block=0)
        self.assertEqual(manifest.record.call_args.args[1],"BLOCKED")
        self.assertIn("measurement fsync readback unavailable",observed["error"])
        self.assertFalse((self.directory/"throughput-summary.json").exists())

    def test_verified_refuted_block_survives_later_measurement_stage_failure(self) -> None:
        manifest, observed = self.run_mocked(skipped=True,settings_failure_block=1)
        self.assertEqual(manifest.record.call_args.args[1],"REFUTED")
        self.assertFalse(observed["measurement_complete"])
        self.assertEqual(len(observed["completed_blocks"]),1)
        self.assertEqual(observed["subsequent_execution"]["status"],"BLOCKED")
        self.assertTrue(observed["subsequent_execution"]["prior_verified_fact_preserved"])

    def test_known_fact_is_monotonic_and_a_stop_is_recorded_then_reraised(self) -> None:
        proof = self.directory/"verified-proof.json"
        proof.write_text('{"verified":true}\n')
        original = {"verdict":"REFUTED","measurement_complete":False,"fact":"verified criterion failure"}
        checkpoint(self.directory,"fsync-throughput","REFUTED",original,[proof])
        prior_bytes = (self.directory/"fsync-throughput-checkpoint.json").read_bytes()
        with patch("vm.facts.os.replace",side_effect=OSError("later checkpoint commit failed")),self.assertRaises(OSError):
            checkpoint(self.directory,"fsync-throughput","REFUTED",{**original,"measurement_complete":True,"fact":"later update"},[proof])
        self.assertEqual((self.directory/"fsync-throughput-checkpoint.json").read_bytes(),prior_bytes)
        manifest = Mock(results={},directory=self.directory)
        def stopped() -> None:
            raise OwnerStopped(signal.SIGTERM)
        with self.assertRaises(OwnerStopped):
            powercut.record_experiment(manifest,"fsync-throughput",stopped,self.directory)
        self.assertEqual(manifest.record.call_args.args[1],"REFUTED")
        self.assertEqual(manifest.record.call_args.args[3]["fact"],original["fact"])
        later = Mock(results={},directory=self.directory)
        with self.assertRaises(Blocked):
            powercut.record_experiment(later,"fsync-throughput",
                lambda:{"verdict":"MEASURED_UNQUANTIFIED","claim_not_validated":True},self.directory)
        self.assertEqual(later.record.call_args.args[1],"REFUTED")

    def test_checkpoint_cannot_claim_a_fact_without_observed_proof(self) -> None:
        for observed, proofs in (({},[]),({"verdict":"REFUTED"},[]),
                                 ({"verdict":"REFUTED"},[self.directory/"missing.json"])):
            with self.assertRaises(Blocked):
                checkpoint(self.directory,"fsync-throughput","REFUTED",observed,proofs)

    def test_closed_stdout_cannot_weaken_either_completed_abba_outcome(self) -> None:
        original = self.directory
        for skipped in (False, True):
            with self.subTest(skipped=skipped):
                self.directory = original / str(skipped)
                self.directory.mkdir()
                manifest, observed = self.run_mocked(skipped=skipped,final_progress_error=BrokenPipeError("stdout closed"))
                self.assertEqual(manifest.record.call_args.args[1], "REFUTED" if skipped else "MEASURED_UNQUANTIFIED")
                self.assertTrue(observed["measurement_complete"])
        self.directory = original

    def test_stop_at_last_abba_progress_preserves_completion_and_propagates(self) -> None:
        original = self.directory
        for skipped in (False, True):
            with self.subTest(skipped=skipped):
                self.directory = original / str(skipped)
                self.directory.mkdir()
                with self.assertRaises(OwnerStopped):
                    self.run_mocked(skipped=skipped,final_progress_error=OwnerStopped(signal.SIGTERM))
                fact = load_checkpoint(self.directory,"fsync-throughput")
                assert fact is not None
                self.assertTrue(fact["observed"]["measurement_complete"])
                self.assertEqual(fact["status"],"REFUTED" if skipped else "MEASURED_UNQUANTIFIED")
        self.directory = original

    def test_each_required_abba_proof_class_is_explicit_and_cannot_be_omitted(self) -> None:
        original=self.directory
        names=("throughput-raw-block-3.json","throughput-block-3.json","throughput-settings-block-3.json",
               "throughput-resources-before-3.json","throughput-resources-after-3.json")
        for index,name in enumerate(names):
            with self.subTest(name=name):
                self.directory=original/str(index)
                self.directory.mkdir()
                manifest,_observed=self.run_mocked(skipped=False,omit_proof=name)
                self.assertEqual(manifest.record.call_args.args[1],"BLOCKED")
                self.assertIsNone(load_checkpoint(self.directory,"fsync-throughput"))
        self.directory=original

    def test_abba_seals_known_indices_without_a_directory_scan(self) -> None:
        with patch("pathlib.Path.glob",side_effect=OSError("directory scan unavailable")) as scan:
            manifest,_observed=self.run_mocked(skipped=False)
        scan.assert_not_called()
        self.assertEqual(manifest.record.call_args.args[1],"MEASURED_UNQUANTIFIED")
        fact=load_checkpoint(self.directory,"fsync-throughput")
        assert fact is not None
        self.assertEqual(len(fact["proofs"]),21)
