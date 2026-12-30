#!/usr/bin/env python3
"""Real answers of the Google sign-in against docs/contracts/api.openapi.yaml.

The API that auth_http.py talks to has Google switched off, and the released
binary knows only Google's own addresses, so the flow answers there with 404 or
503 alone. The live Rust suite crates/api/src/google/http_tests runs it against
a loopback stand-in and records every answer as one JSON line; here each one is
held to its operation by the same check, and every documented status, outcome
and refusal has to be among them.
"""
from __future__ import annotations

import argparse
import json
import runpy
from pathlib import Path
from typing import Any

OPERATIONS = {"getAuthMethods", "startGoogle", "completeGoogle", "getMySignInMethods", "disconnectGoogle"}
OUTCOMES = {"signed_in", "confirmation_sent", "linked", "reauthenticated"}
# One status may stand for several refusals; each has its own words in the contract.
REFUSALS = {
    ("startGoogle", 403, "reauth_required"),
    ("startGoogle", 409, "password_required"),
    ("completeGoogle", 403, "reauth_required"),
    ("completeGoogle", 409, "google_account_conflict"),
    ("completeGoogle", 409, "password_required"),
    ("completeGoogle", 422, "google_sign_in_failed"),
    ("completeGoogle", 422, "validation_failed"),
    ("disconnectGoogle", 403, "reauth_required"),
    ("disconnectGoogle", 409, "password_required"),
}


def documented(operations: dict[tuple[str, str], Any]) -> set[tuple[str, int]]:
    return {
        (op["operationId"], int(status))
        for op in operations.values() if op["operationId"] in OPERATIONS
        for status in op["responses"]
    }


def check(answers: Path) -> None:
    http = runpy.run_path(str(Path(__file__).with_name("auth_http.py")))
    harness = http["Harness"]("http://127.0.0.1", "", True)
    statuses: set[tuple[str, int]] = set()
    refusals: set[tuple[str, int, str]] = set()
    outcomes: set[str] = set()
    lines = answers.read_text().splitlines()
    for line in lines:
        answer = json.loads(line)
        operation = harness.operations[(answer["method"], answer["path"])]["operationId"]
        status = answer["status"]
        body = harness.check_answer(
            answer["method"], answer["path"], operation, status,
            [(name, value) for name, value in answer["headers"]], answer["body"].encode(),
        )
        statuses.add((operation, status))
        if status >= 400:
            refusals.add((operation, status, body["code"]))
        elif operation == "completeGoogle":
            outcomes.add(body["outcome"])
    expected = documented(harness.operations)
    assert {operation for operation, _ in expected} == OPERATIONS
    assert statuses == expected, f"documented but never answered: {sorted(expected - statuses)}"
    assert refusals >= REFUSALS, f"refusals never answered: {sorted(REFUSALS - refusals)}"
    assert outcomes == OUTCOMES, f"outcomes never answered: {sorted(OUTCOMES - outcomes)}"
    print(f"google-contract: {len(lines)} answers, {len(statuses)} documented statuses of {len(OPERATIONS)} operations PASS")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("answers", type=Path)
    check(parser.parse_args().answers)
