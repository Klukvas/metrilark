"""Pure prototype policy on captured PostgreSQL suffix; real downstream is NOT_TESTED."""

from __future__ import annotations

import hashlib
import json
from typing import Any
from runtime import ROOT, save

SYNTHETIC_ENVIRONMENT = "00000000-0000-0000-0000-0000000000aa"


def cursor(row: list[str]) -> tuple[int, int]:
    return int(row[0]), int(row[1])


def accepted_identity(row: list[str]) -> tuple[str, int, str, str]:
    # Explicit synthetic mapping: PG marker supplies event_id; cursor is separate.
    return SYNTHETIC_ENVIRONMENT, 2, row[3], row[2]


def model_case(
    ch_checkpoint: tuple[int, int],
    ledger_checkpoint: tuple[int, int],
    suffix: list[list[str]],
    selected_cursor: tuple[int, int] | None = None,
) -> dict[str, Any]:
    assert suffix and [cursor(row) for row in suffix] == sorted(
        {cursor(row) for row in suffix}
    )
    chosen = (
        min(ch_checkpoint, ledger_checkpoint)
        if selected_cursor is None
        else selected_cursor
    )
    selected = [row for row in suffix if cursor(row) > chosen]
    expected = {accepted_identity(row) for row in suffix}
    consumers = []
    for name, checkpoint in (("CH", ch_checkpoint), ("ledger", ledger_checkpoint)):
        sink = {
            accepted_identity(row): row[3]
            for row in suffix
            if cursor(row) <= checkpoint
        }
        before = set(sink)
        additions = []
        for _ in range(2):
            old = set(sink)
            for row in selected:
                sink[accepted_identity(row)] = row[3]
            additions.append(len(set(sink) - old))
        assert set(sink) == expected, (
            name,
            "missing accepted identities",
            expected - set(sink),
        )
        assert additions[1] == 0
        consumers.append(
            {
                "consumer": name,
                "checkpoint": list(checkpoint),
                "opaque_prefix_count": 2,
                "captured_suffix_prefilled": len(before),
                "first_replay_added": additions[0],
                "second_replay_added": additions[1],
                "final_captured_identities": sorted([list(value) for value in sink]),
                "final_total_with_opaque_prefix": 2 + len(sink),
            }
        )
    assert [cursor(row) for row in selected] == [cursor(row) for row in suffix]
    return {
        "ch_checkpoint": [str(value) for value in ch_checkpoint],
        "ledger_checkpoint": [str(value) for value in ledger_checkpoint],
        "chosen": list(chosen),
        "replayed": selected,
        "consumers": consumers,
        "identity_definition": [
            "synthetic environment_id",
            "source_class2",
            "event_id=recorded marker",
            "recorded accepted_at",
        ],
        "cursor_definition": ["recorded txid", "recorded seq"],
    }


def derive(source: dict[str, Any]) -> list[dict[str, Any]]:
    cases = source["checkpoint_orderings"]
    assert len(cases) == 2 and cases[0]["replayed"] == cases[1]["replayed"]
    orders = [
        (
            tuple(map(int, case["ch_checkpoint"])),
            tuple(map(int, case["ledger_checkpoint"])),
        )
        for case in cases
    ]
    assert orders[0][0] != orders[0][1] and orders[1] == (orders[0][1], orders[0][0])
    assert {checkpoint[1] for checkpoint in orders[0]} == {2, 4}
    suffix = cases[0]["replayed"]
    assert [int(row[1]) for row in suffix] == [3, 4, 5, 6]
    results = []
    for case in cases:
        ch = tuple(map(int, case["ch_checkpoint"]))
        ledger = tuple(map(int, case["ledger_checkpoint"]))
        result = model_case(ch, ledger, suffix)
        expected = [4, 2] if ch < ledger else [2, 4]
        assert [
            consumer["first_replay_added"] for consumer in result["consumers"]
        ] == expected
        results.append(result)
    return results


def run() -> dict[str, Any]:
    path = ROOT / "evidence/promote.json"
    raw = path.read_bytes()
    source = json.loads(raw)
    return {
        "version": "180006",
        "kind": "prototype_policy",
        "execution": "pure offline re-evaluation of committed real PG suffix; no new database operation",
        "source_file": "evidence/promote.json",
        "source_sha256": hashlib.sha256(raw).hexdigest(),
        "identity_mapping": "environment/source explicitly synthetic; event_id=recorded marker; accepted_at unchanged; txid/seq only cursor",
        "opaque_prefix": "rows1/2 identity/timestamps unpublished, only prefix_count2 retained; never invented",
        "cases": derive(source),
        "downstream_integration": "NOT_TESTED",
        "integration_owner": "3-07",
        "outcome": "PASS",
    }


if __name__ == "__main__":
    result = run()
    save("promote-replay-policy", result)
    print("offline replay policy PASS; real downstream integration NOT_TESTED")
