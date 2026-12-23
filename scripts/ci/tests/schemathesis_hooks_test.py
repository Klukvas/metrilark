#!/usr/bin/env python3
"""Offline checks using the same Schemathesis venv as auth_ci.py; no API requests."""
from __future__ import annotations

import json
import os
import tomllib
import unittest
from pathlib import Path
from unittest.mock import patch

import requests
import schemathesis
from schemathesis.core.hooks import load_from_env
from schemathesis.hooks import GLOBAL_HOOK_DISPATCHER, HookContext

ROOT = Path(__file__).resolve().parents[3]
HOOKS = ROOT / "scripts/ci/schemathesis_hooks.py"
with patch.dict(os.environ, {"SCHEMATHESIS_HOOKS": str(HOOKS)}):
    load_from_env()


class TransportBodyFilterTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.schema = schemathesis.openapi.from_dict({
            "openapi": "3.1.0", "info": {"title": "Transport filter", "version": "1"},
            "paths": {
                "/" + name: {method: {
                    "operationId": name,
                    **({"requestBody": {"content": {"application/json": {"schema": {"type": "object"}}}}} if method == "post" else {}),
                    "responses": {"200": {"description": "ok"}},
                }}
                for name, method in [
                    ("login", "post"), ("confirmEmailChange", "post"),
                    ("lookupInvitation", "post"), ("updateProjectSettings", "post"),
                    ("listMySecurityEvents", "get"), ("ingestEvents", "post"),
                ]
            },
        })

    def accepts(self, name: str, body: object) -> bool:
        case = self.schema["/" + name]["post"].Case(body=body, media_type="application/json")
        context = HookContext(operation=case.operation)
        hooks = list(GLOBAL_HOOK_DISPATCHER.applicable("filter_case", context))
        self.assertEqual(len(hooks), 1, "file loader must register exactly one filter")
        return hooks[0](context, case)

    def test_json_byte_boundaries_for_both_budgets(self) -> None:
        for name, limit in [("login", 16_384), ("updateProjectSettings", 65_536)]:
            for prefix in ["", "é😀\n\"\\"]:
                for extra in [0, 1]:
                    with self.subTest(operation=name, unicode=bool(prefix), extra=extra):
                        empty = {"value": prefix}
                        overhead = len(requests.Request("POST", "http://fixture", json=empty).prepare().body)
                        body = {"value": prefix + "a" * (limit - overhead + extra)}
                        wire = requests.Request("POST", "http://fixture", json=body).prepare().body
                        self.assertEqual(len(wire), limit + extra)
                        self.assertEqual(self.accepts(name, body), extra == 0)

    def test_small_token_and_auth_bodies_are_kept(self) -> None:
        for name in ["login", "lookupInvitation", "confirmEmailChange"]:
            with self.subTest(operation=name):
                self.assertTrue(self.accepts(name, {"token": "A" * 43}))

    def test_get_without_body_is_kept(self) -> None:
        case = self.schema["/listMySecurityEvents"]["get"].Case()
        context = HookContext(operation=case.operation)
        hooks = list(GLOBAL_HOOK_DISPATCHER.applicable("filter_case", context))
        self.assertEqual(len(hooks), 1)
        self.assertTrue(hooks[0](context, case))

    def test_raw_bytes_and_json_null(self) -> None:
        self.assertTrue(self.accepts("login", None))
        for extra in [0, 1]:
            # Explicit raw JSON examples are passed as bytes by Schemathesis.
            body = json.dumps("a" * (16_384 - 2 + extra)).encode()
            self.assertEqual(self.accepts("login", body), extra == 0)

    def test_coverage_dispatch_drops_oversized_cases(self) -> None:
        from schemathesis.generation.drivers import _apply_filter_and_map_hooks

        operation = self.schema["/login"]["post"]
        context = HookContext(operation=operation)
        for size, accepted in [(16_384, True), (16_385, False)]:
            case = operation.Case(body=b" " * size, media_type="application/json")
            result = _apply_filter_and_map_hooks(case, [GLOBAL_HOOK_DISPATCHER], context)
            self.assertEqual(result is case, accepted)

    def test_413_is_not_an_expected_status(self) -> None:
        config = tomllib.loads((ROOT / "scripts/ci/schemathesis.toml").read_text())
        for operation in config["operations"]:
            if operation['include-operation-id-regex'] == '^ingestEvents$':
                self.assertIn(413, operation['checks']['positive_data_acceptance']['expected-statuses'])
            else:
                self.assertNotIn(413, operation["checks"]["positive_data_acceptance"]["expected-statuses"])


if __name__ == "__main__":
    unittest.main()
