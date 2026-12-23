"""Truncated HTTP bodies retain bounded protocol proof, never a success ACK."""

from __future__ import annotations

import base64
import http.client
import json
import sys
import tempfile
import unittest
import urllib.error
from array import array
from email.message import Message
from pathlib import Path
from unittest.mock import MagicMock, patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from harness import Client, ROOT, TRANSPORT_EVIDENCE_LIMIT, TransportError, digest  # noqa: E402


class TransportEvidence(unittest.TestCase):
    def setUp(self) -> None:
        (ROOT / "runtime").mkdir(exist_ok=True)
        self.temporary = tempfile.TemporaryDirectory(dir=ROOT / "runtime")
        self.directory = Path(self.temporary.name)
        self.client = Client(self.directory)

    def tearDown(self) -> None:
        self.temporary.cleanup()

    def response(self, partial: bytes) -> MagicMock:
        response = MagicMock()
        response.status = 200
        response.read.side_effect = http.client.IncompleteRead(
            partial, len(partial) + 10
        )
        context = MagicMock()
        context.__enter__.return_value = response
        return context

    def test_partial_body_preserves_preassigned_identity_and_no_ack(self) -> None:
        partial = b"\x01\x00partial-rowbinary"
        with (
            patch(
                "harness.urllib.request.urlopen", return_value=self.response(partial)
            ),
            self.assertRaises(TransportError) as raised,
        ):
            self.client.query(
                "SELECT 1 FORMAT RowBinary", query_id="transport-preassigned"
            )
        failure = raised.exception
        self.assertEqual("transport-preassigned", failure.query_id)
        self.assertEqual(200, failure.status)
        self.assertEqual(partial, failure.partial_data)
        self.assertIsNone(failure.ack_monotonic_ns)
        proof = json.loads(failure.evidence_path.read_text())
        self.assertEqual(failure.query_id, proof["query_id"])
        self.assertEqual(partial, base64.b64decode(proof["partial_data_base64"]))
        self.assertEqual(digest(partial), proof["partial_data_sha256"])
        self.assertFalse(proof["transport_complete"])
        self.assertEqual("PROTOCOL_INCONCLUSIVE", proof["classification"])
        self.assertIsNone(proof["ack_monotonic_ns"])
        self.assertNotIn("response_base64", proof)

    def test_partial_capture_is_bounded_and_generated_identity_survives(self) -> None:
        partial = b"x" * (TRANSPORT_EVIDENCE_LIMIT + 100)
        with (
            patch(
                "harness.urllib.request.urlopen", return_value=self.response(partial)
            ),
            self.assertRaises(TransportError) as raised,
        ):
            self.client.query("SELECT 1")
        failure = raised.exception
        self.assertTrue(failure.query_id.startswith("spike300-"))
        self.assertEqual(TRANSPORT_EVIDENCE_LIMIT, len(failure.partial_data))
        self.assertTrue(failure.partial_truncated)
        proof = json.loads(failure.evidence_path.read_text())
        self.assertEqual(len(partial), proof["partial_available_bytes"])
        self.assertEqual(TRANSPORT_EVIDENCE_LIMIT, proof["partial_captured_bytes"])

    def test_error_response_truncation_preserves_header_status(self) -> None:
        error = urllib.error.HTTPError(
            "http://127.0.0.1", 503, "synthetic", Message(), None
        )
        with (
            patch("harness.urllib.request.urlopen", side_effect=error),
            patch.object(
                error, "read", side_effect=http.client.IncompleteRead(b"failed", 20)
            ),
            self.assertRaises(TransportError) as raised,
        ):
            self.client.query("SELECT 1", query_id="transport-http-error", check=False)
        self.assertEqual(503, raised.exception.status)
        self.assertEqual(b"failed", raised.exception.partial_data)
        self.assertIsNone(raised.exception.ack_monotonic_ns)
        self.assertTrue(raised.exception.evidence_path.is_file())

    def test_cap_counts_bytes_for_wide_partial_buffer(self) -> None:
        partial = array("I", [42]) * (TRANSPORT_EVIDENCE_LIMIT // 4 + 10)
        error = http.client.IncompleteRead(memoryview(partial), 10)
        context = self.response(b"")
        context.__enter__.return_value.read.side_effect = error
        with (
            patch("harness.urllib.request.urlopen", return_value=context),
            self.assertRaises(TransportError) as raised,
        ):
            self.client.query("SELECT 1", query_id="transport-wide-buffer")
        self.assertEqual(TRANSPORT_EVIDENCE_LIMIT, len(raised.exception.partial_data))
        proof = json.loads(raised.exception.evidence_path.read_text())
        self.assertEqual(
            len(partial) * partial.itemsize, proof["partial_available_bytes"]
        )

    def test_connection_failure_has_identity_without_fabricated_bytes(self) -> None:
        with (
            patch(
                "harness.urllib.request.urlopen",
                side_effect=urllib.error.URLError("synthetic refused"),
            ),
            self.assertRaises(TransportError) as raised,
        ):
            self.client.query("SELECT 1", query_id="transport-unopened")
        self.assertIsNone(raised.exception.status)
        self.assertEqual(b"", raised.exception.partial_data)
        proof = json.loads(raised.exception.evidence_path.read_text())
        self.assertEqual(0, proof["partial_available_bytes"])
        self.assertIsNone(proof["ack_monotonic_ns"])

    def test_complete_response_keeps_normal_reply(self) -> None:
        context = self.response(b"")
        context.__enter__.return_value.read.side_effect = None
        context.__enter__.return_value.read.return_value = b"1\n"
        with patch("harness.urllib.request.urlopen", return_value=context):
            reply = self.client.query("SELECT 1", query_id="transport-complete")
        self.assertEqual("1", reply.text)
        self.assertIsNotNone(reply.ack_monotonic_ns)
        self.assertNotIn(
            "classification",
            json.loads((self.directory / "transport-complete.json").read_text()),
        )

    def test_evidence_disk_failure_still_carries_request_identity(self) -> None:
        with (
            patch(
                "harness.urllib.request.urlopen", return_value=self.response(b"partial")
            ),
            patch.object(Path, "write_text", side_effect=PermissionError("synthetic")),
            self.assertRaises(TransportError) as raised,
        ):
            self.client.query("SELECT 1", query_id="transport-proof-disk-error")
        failure = raised.exception
        self.assertEqual("transport-proof-disk-error", failure.query_id)
        self.assertEqual(b"partial", failure.partial_data)
        self.assertEqual("PermissionError", failure.evidence_write_error)
        self.assertIsNone(failure.ack_monotonic_ns)
        self.assertFalse(failure.evidence_path.exists())


if __name__ == "__main__":
    unittest.main()
