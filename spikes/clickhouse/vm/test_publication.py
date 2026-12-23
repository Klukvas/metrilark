"""Fault injection at the profile boundary; no guest or engine process is started."""
from __future__ import annotations

import hashlib
import json
import signal
import tempfile
import unittest
from pathlib import Path
from unittest.mock import Mock, patch

import powercut
from harness import ROOT
from vm.control import PROFILE_IDS, RUNTIME, Blocked, Refuted
from vm.facts import checkpoint, immutable_json, load_checkpoint, refute
from vm.lifecycle import OwnerStopped
from vm.fixture import Row


class PublicationTests(unittest.TestCase):
    def setUp(self) -> None:
        RUNTIME.mkdir(parents=True, exist_ok=True)
        self.temporary = tempfile.TemporaryDirectory(prefix="unit-publication-", dir=RUNTIME)
        self.directory = Path(self.temporary.name)

    def tearDown(self) -> None:
        self.temporary.cleanup()

    def profile(self, *, stopped: bool) -> Mock:
        guest_directory = self.directory / "guest"
        guest_directory.mkdir()
        evidence = self.directory / "powercut"
        evidence.mkdir()
        guest = Mock(http_port=19001)
        guest.verify_owned.return_value = {"verified": True}
        guest.boot_id.return_value = "synthetic-boot"
        guest.ssh.return_value = "synthetic-kernel"
        client = Mock()
        client.scalar.return_value = "26.8.36.3"
        client.rows.return_value = [{"verified": True}]
        results: dict = {}
        manifest = Mock(directory=self.directory, results=results, metadata={})
        attempts = 0
        def record(identifier: str, status: str, _expected: str, observed: dict, **_kwargs: object) -> None:
            nonlocal attempts
            if identifier == "fsync-powercut":
                attempts += 1
                if not stopped and attempts <= 2:
                    raise OSError("publication unavailable twice")
            results[identifier] = {"status": status, "observed": observed}
        manifest.record.side_effect = record
        def negative(*_args: object) -> dict:
            powercut.save(evidence / "negative-cycles.json", [{"dirty_content_lost": True}])
            observed = {"verdict": "PASS", "dirty_content_loss_observed": 1, "measurement_complete": True}
            checkpoint(evidence, "powercut-negative-control", "PASS", observed, [evidence / "negative-cycles.json"])
            return observed
        def positive(*_args: object, **_kwargs: object) -> dict:
            proof = evidence / "exact-counterexample.json"
            immutable_json(proof, {"verified_worker_row_missing": True, "id": 71})
            refute(evidence, "fsync-powercut", {"verdict": "REFUTED", "id": 71}, [proof])
        original_save = powercut.save
        interrupted = False
        def save(path: Path, value: object) -> None:
            nonlocal interrupted
            if stopped and path.name == "fsync-powercut.json" and not interrupted:
                interrupted = True
                raise OwnerStopped(signal.SIGTERM)
            original_save(path, value)
        with (patch("powercut.prepare", return_value={"prepared": True}), patch("powercut.Guest", return_value=guest),
              patch("powercut.Client", return_value=client), patch("powercut.ready"),
              patch("powercut.create", return_value={}), patch("powercut.establish_provisioning_barrier"),
              patch("powercut.negative", side_effect=negative), patch("powercut.positive", side_effect=positive),
              patch("powercut.throughput") as throughput, patch("powercut.save", side_effect=save)):
            with self.assertRaises(OwnerStopped if stopped else powercut.PublicationFailure):
                powercut.execute_profile(manifest, guest_directory, evidence)
        throughput.assert_not_called()
        self.assertEqual(set(results), set(PROFILE_IDS))
        self.assertEqual(results["fsync-powercut"]["status"], "REFUTED")
        self.assertEqual(results["fsync-powercut"]["observed"]["id"], 71)
        self.assertEqual(results["fsync-throughput"]["status"], "BLOCKED")
        fact = load_checkpoint(evidence, "fsync-powercut")
        assert fact is not None
        self.assertEqual(json.loads((ROOT / fact["proofs"][0]["path"]).read_text())["id"], 71)
        guest.close.assert_called_once()
        return manifest

    def test_profile_publication_failures_reconcile_committed_counterexample(self) -> None:
        self.profile(stopped=False)

    def test_profile_stop_after_fact_commit_reconciles_before_unfinished_results(self) -> None:
        self.profile(stopped=True)

    def test_initial_counterexample_commit_failure_remains_inconclusive(self) -> None:
        proof = self.directory / "proof.json"
        proof.write_text('{"verified":true}\n')
        with patch("vm.facts.atomic_new", side_effect=OSError("proof disk unavailable")), self.assertRaises(Blocked):
            refute(self.directory, "fsync-powercut", {"verdict": "REFUTED", "id": 3}, [proof])
        self.assertIsNone(load_checkpoint(self.directory, "fsync-powercut"))

    def test_checkpoint_proof_bytes_survive_later_source_rewrites_and_reject_empty_json(self) -> None:
        proof = self.directory / "raw.json"
        proof.write_text('{"verified":true}\n')
        checkpoint(self.directory, "fsync-throughput", "REFUTED", {"missed_slots": 1}, [proof])
        fact = load_checkpoint(self.directory, "fsync-throughput")
        assert fact is not None
        immutable = ROOT / fact["proofs"][0]["path"]
        prior = immutable.read_bytes()
        proof.write_text('{"later_block":2}\n')
        self.assertIsNotNone(load_checkpoint(self.directory, "fsync-throughput"))
        self.assertEqual(immutable.read_bytes(), prior)
        empty = self.directory / "empty.json"
        empty.write_bytes(b"")
        with self.assertRaises((Blocked, ValueError)):
            checkpoint(self.directory, "fsync-powercut", "REFUTED", {"bad": True}, [empty])
        immutable.write_bytes(b"tampered")
        with self.assertRaises(Blocked):
            load_checkpoint(self.directory, "fsync-throughput")

    def test_empty_rowbinary_requires_matching_nonempty_verified_completion(self) -> None:
        data = self.directory / "empty.rowbinary"
        data.write_bytes(b"")
        metadata = self.directory / "empty.json"
        metadata.write_text(json.dumps({"query_id": "q", "status":200, "response_path": str(data.relative_to(ROOT)),
            "classification": "VERIFIED_QUERY_FINISH", "transport_complete": True, "body_bytes": 0,
            "body_sha256": hashlib.sha256(b"").hexdigest(),
            "completion": [{"query_id": "q", "type": "QueryFinish", "exception_code": 0}]}))
        checkpoint(self.directory, "fsync-powercut", "REFUTED", {"missing_id": 9}, [data, metadata])
        fact = load_checkpoint(self.directory, "fsync-powercut")
        assert fact is not None
        self.assertEqual(fact["proofs"][0]["bytes"], 0)

    def test_negative_check_commits_specific_proof_before_later_checks(self) -> None:
        base = "/var/lib/clickhouse/store/aaa/aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa"
        client = Mock()
        def rows(sql: str, **_kwargs: object) -> list[dict]:
            if sql.startswith("CHECK TABLE"):
                return [{"result": 0}]
            return []
        client.rows.side_effect = rows
        guest = Mock()
        guest.ssh.return_value = json.dumps({"verified_base_paths": [base], "broken_paths": [], "errors": []})
        with (patch("powercut.ttl_window", return_value={}), patch("powercut.effective_guards", return_value=[]),
              patch("powercut.worker_data_paths", return_value=[base]), self.assertRaises(Refuted)):
            powercut.recovery(client, guest, [], response_evidence=self.directory)
        fact = load_checkpoint(self.directory, "fsync-powercut")
        assert fact is not None
        self.assertEqual(fact["observed"]["kind"], "negative_worker_check")
        self.assertEqual(fact["observed"]["rows"], [{"result": 0}])
        self.assertEqual(sum(call.args[0].startswith("CHECK TABLE") for call in client.rows.call_args_list), 1)

    def test_uncertain_baseline_content_loss_never_commits_official_refutation(self) -> None:
        row = Row("events_raw", 1, "20300102", b"expected", ("event_id",), {})
        receipt = {"table": row.table, "id": row.identifier, "row": row,
                   "row_binary_sha256": hashlib.sha256(row.payload).hexdigest()}
        with (patch("powercut.ttl_window", return_value={}),
              patch("powercut.verified_rowbinary", return_value=b"different"), self.assertRaises(Blocked)):
            powercut.recovery(Mock(), Mock(), [receipt], baseline_uncertain=True, response_evidence=self.directory)
        self.assertIsNone(load_checkpoint(self.directory, "fsync-powercut"))
