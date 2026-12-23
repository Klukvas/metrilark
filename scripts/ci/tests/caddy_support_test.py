"""Address detection in Caddy log text (2-34)."""
from __future__ import annotations

import importlib.util
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
spec = importlib.util.spec_from_file_location("caddy_support", ROOT / "scripts/ci/caddy_support.py")
assert spec and spec.loader
support = importlib.util.module_from_spec(spec)
sys.modules["caddy_support"] = support
spec.loader.exec_module(support)


class HasAddressTests(unittest.TestCase):
    def test_finds_addresses_in_prose_ports_brackets_and_json_arrays(self) -> None:
        for text in ("dial 10.2.3.4:443.", "from [2001:db8::1]:8443", '{"X-Forwarded-For":["10.2.3.4"]}',
                     '["2001:db8::2"]', "peer ::1"):
            with self.subTest(text=text):
                self.assertTrue(support.has_address(text))

    def test_ignores_versions_ids_and_masked_addresses(self) -> None:
        for text in ("caddy v2.11.9", '{"id":"01a22c43-d814"}', "from <addr>: EOF", '["text/plain"]'):
            with self.subTest(text=text):
                self.assertFalse(support.has_address(text))


if __name__ == "__main__":
    unittest.main()
