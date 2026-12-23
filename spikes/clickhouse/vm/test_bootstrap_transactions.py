"""Bootstrap ownership transaction tests; all network and image tools are mocked."""
from __future__ import annotations

import hashlib
import io
import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from vm.control import RUNTIME, Blocked
from vm.download import download
from vm.writer import create_disk_transaction, download_artifact


class BootstrapTransactionTests(unittest.TestCase):
    def setUp(self) -> None:
        RUNTIME.mkdir(parents=True, exist_ok=True)
        self.temporary = tempfile.TemporaryDirectory(prefix="unit-transaction-", dir=RUNTIME)
        self.directory = Path(self.temporary.name)

    def tearDown(self) -> None:
        self.temporary.cleanup()

    def test_download_guardian_cleans_only_claimed_partial_and_preserves_existing_files(self) -> None:
        target = self.directory / "image.img"
        partial = self.directory / "image.img.partial"
        config = {"target":str(target),"partial":str(partial),"configuration_path":"owned-config","timeout":5}
        def interrupted(*_args: object, **_kwargs: object) -> str:
            partial.write_bytes(b"own partial")
            raise Blocked("owner EOF during download")
        with patch("vm.writer.execute_writer", side_effect=interrupted), self.assertRaises(Blocked):
            download_artifact(config, self.directory)
        self.assertFalse(partial.exists())
        partial.write_bytes(b"pre-existing foreign partial")
        with patch("vm.writer.execute_writer") as execute, self.assertRaises(Blocked):
            download_artifact(config, self.directory)
        execute.assert_not_called()
        self.assertEqual(partial.read_bytes(), b"pre-existing foreign partial")

    def test_download_commit_is_checksum_verified_no_replace_and_keeps_complete_artifact(self) -> None:
        content = b"small simulated official artifact"
        digest = hashlib.sha256(content).hexdigest()
        artifact = "noble-server-cloudimg-arm64.img"
        target = self.directory / artifact
        partial = self.directory / (artifact + ".partial")
        config = {"directory":str(self.directory),"artifact":artifact,"sha256":digest,
                  "target":str(target),"partial":str(partial)}
        with (patch("vm.download.ARTIFACTS", {artifact:digest}),
              patch("vm.download.urllib.request.urlopen", return_value=io.BytesIO(content)) as network,
              patch("vm.download.require_space")):
            observed = download(config)
        self.assertEqual(network.call_count, 1)
        self.assertEqual(observed["sha256"], digest)
        self.assertEqual(target.read_bytes(), content)
        self.assertFalse(partial.exists())
        with (patch("vm.download.ARTIFACTS", {artifact:digest}),
              patch("vm.download.urllib.request.urlopen") as network, self.assertRaises(Blocked)):
            download(config)
        network.assert_not_called()
        self.assertEqual(target.read_bytes(), content)

    def test_convert_resize_is_one_owned_transaction_with_abort_cleanup_and_no_preexisting_delete(self) -> None:
        source = self.directory / "source.img"
        source.write_bytes(b"source")
        disk = self.directory / "guest.qcow2"
        config = {"source":str(source),"disk_gib":16}
        def interrupted(argv: list[str], **_kwargs: object) -> str:
            if argv[1] == "info":
                return json.dumps({"virtual-size":1024})
            if argv[1] == "convert":
                disk.write_bytes(b"new uncertain converted disk")
                return ""
            raise Blocked("owner EOF during resize")
        with patch("vm.writer.execute_writer", side_effect=interrupted), self.assertRaises(Blocked):
            create_disk_transaction(config, self.directory)
        self.assertFalse(disk.exists())
        disk.write_bytes(b"pre-existing disk must survive")
        with patch("vm.writer.execute_writer") as execute, self.assertRaises(Blocked):
            create_disk_transaction(config, self.directory)
        execute.assert_not_called()
        self.assertEqual(disk.read_bytes(), b"pre-existing disk must survive")
        disk.unlink()  # This test created the sentinel above.
        def complete(argv: list[str], **_kwargs: object) -> str:
            if argv[1] == "info":
                return json.dumps({"virtual-size":16*1024**3 if argv[-1] == str(disk) else 1024})
            if argv[1] == "convert":
                disk.write_bytes(b"complete verified transaction")
            return ""
        with patch("vm.writer.execute_writer", side_effect=complete), patch("vm.writer.owner_present", return_value=True):
            observed = create_disk_transaction(config, self.directory)
        self.assertEqual(observed["transaction"], "convert-resize-verify")
        self.assertEqual(disk.read_bytes(), b"complete verified transaction")
