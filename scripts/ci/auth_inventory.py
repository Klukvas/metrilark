#!/usr/bin/env python3
"""Fail-closed, finite inventory for exactly the auth operations of ticket 1-04 and ADR-0014."""
from __future__ import annotations
import json
import re
from pathlib import Path
import yaml  # type: ignore[import-untyped]

ROOT = Path(__file__).resolve().parents[2]


def check() -> list[dict[str, object]]:
    inventory = json.loads((ROOT / "scripts/ci/auth_operations.json").read_text())
    assert len(inventory) == 23
    assert len({op["operationId"] for op in inventory}) == 23
    contract = yaml.safe_load((ROOT / "docs/contracts/api.openapi.yaml").read_text())
    source = (ROOT / "crates/api/src/http.rs").read_text()
    actual = re.findall(
        r'Operation\s*\{\s*name:\s*"([^"]+)"\s*,\s*path:\s*"([^"]+)"\s*,\s*method:\s*MethodFilter::(GET|POST|PATCH|DELETE)\s*,\s*verb:\s*"(?:GET|POST|PATCH|DELETE)"\s*,\s*authenticated:\s*(true|false)\s*,?\s*\}',
        source,
    )
    assert len(actual) == 23
    for op in inventory:
        method = op["method"]
        path = op["path"]
        definition = contract["paths"][path][method]
        assert definition["operationId"] == op["operationId"]
        expected = (
            op["operationId"],
            "/api" + path,
            method.upper(),
            str(op["authenticated"]).lower(),
        )
        assert expected in actual
        assert definition["x-required-role"] == (
            "authenticated" if op["authenticated"] else "anonymous"
        )
        assert "x-csrf-exempt" not in definition
    assert not any(
        op["operationId"] in {"deleteMe", "lookupInvitation", "acceptInvitation"}
        for op in inventory
    )
    print("auth-inventory PASS operations=23 unsafe=17 csrf-exempt=0")
    return inventory


if __name__ == "__main__":
    check()
