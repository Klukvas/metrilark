#!/usr/bin/env python3
"""Finite R1 regression controls; native checks require an owned PG fixture."""
from __future__ import annotations

import argparse
import copy
import json
from pathlib import Path
import runpy
from unittest.mock import patch

SOURCE = runpy.run_path(str(Path(__file__).with_name("cp_source_checks.py")))
POLICY = SOURCE["policy_module"]
AUTH = SOURCE["auth_queries"]


def source_regressions() -> None:
    SOURCE["run"]()
    policy, manifest = POLICY.load()
    schema, grants = POLICY.columns(manifest), POLICY.expand(policy, manifest)
    AUTH.self_test()
    failures = []
    path = POLICY.ROOT / "scripts/ci/cp_ready_inventory.json"
    original_read = Path.read_text
    inventory = json.loads(original_read(path))
    for label in ("dropped", "mislabelled"):
        modified = copy.deepcopy(inventory)
        access = modified["functions"]["registration_request_expire"][
            "sensitive_access"
        ]
        if label == "dropped":
            access.pop()
        else:
            access[0] = access[0].replace("write_null", "read_projection")

        def read(candidate: Path, *args, **kwargs) -> str:
            return (
                json.dumps(modified)
                if candidate == path
                else original_read(candidate, *args, **kwargs)
            )

        with patch.object(Path, "read_text", read):
            try:
                SOURCE["run"]()
            except (ValueError, AssertionError):
                continue
        failures.append("inventory_" + label)
    if failures:
        raise AssertionError("R1 regressions accepted: " + ", ".join(failures))
    ready = SOURCE["ready_access"]
    bodies = (
        POLICY.ROOT / "migrations/postgres/202611130002_cp_functions.up.sql"
    ).read_text()
    import re

    body = next(
        body
        for name, body in re.findall(
            r"CREATE FUNCTION public\.(\w+)\(.*?AS \$function\$(.*?)\$function\$;",
            bodies,
            re.S,
        )
        if name == "registration_request_expire"
    )
    changed_body = body.replace("recipient=NULL", "recipient=recipient")
    try:
        ready.check(
            "registration_request_expire",
            changed_body,
            inventory["functions"]["registration_request_expire"],
            policy,
        )
    except ValueError:
        pass
    else:
        raise AssertionError(
            "ready-body SET RHS sensitive read was misclassified as NULL write"
        )
    print(
        "cp-r1-source: auth SQL self-tests + dropped/mislabelled access inventory PASS"
    )
    r2_regressions()


def r2_regressions() -> None:
    failures = []
    path = POLICY.ROOT / "crates/storage/src/postgres.rs"
    original = Path.read_text
    mutations = [
        'use sqlx::query as q; fn harmless(pool: &sqlx::PgPool) { let _ = q("SELECT 2").execute(pool); }',
        'use sqlx::*; fn harmless(pool: &sqlx::PgPool) { let _ = query("SELECT 2").execute(pool); }',
        'use sqlx as db; fn harmless() { let _ = db::query("SELECT 2"); }',
        "fn harmless() { let _ = sqlx::query; }",
        'fn harmless() { let _ = sqlx::raw_sql("SELECT 2"); }',
        'fn harmless() { let _ = sqlx::query("SELECT 1".trim()); }',
        'extern crate sqlx as db; fn harmless() { let _ = db::query("SELECT 2"); }',
        'extern crate other as sqlx; fn harmless() { let _ = sqlx::query("SELECT 1"); }',
    ]
    for added in mutations:

        def read(candidate: Path, *args, **kwargs) -> str:
            value = original(candidate, *args, **kwargs)
            return value + "\n" + added + "\n" if candidate == path else value

        with patch.object(Path, "read_text", read):
            try:
                SOURCE["run"]()
            except ValueError as error:
                assert "SQLx" in str(error), error
            else:
                failures.append("SQLx boundary mutation: " + added)
    assert not failures, "R2 regressions accepted: " + "; ".join(failures)
    print(
        f"cp-r2-source: {len(mutations)} SQLx source-boundary negatives PASS"
    )
    r3_regressions()


def r3_regressions() -> None:
    path = POLICY.ROOT / "crates/storage/src/postgres.rs"
    original = Path.read_text
    chars = [
        r"""let _quote = '"';""",
        r"""let _quote = b'"';""",
        r"""let _quote = '\"';""",
        r"""let _quote = b'\"';""",
    ]
    failures = []
    for literal in chars:
        added = (
            "\nfn harmless(pool: &sqlx::PgPool) { "
            + literal
            + ' let _ = sqlx::query("SELECT 2").execute(pool); }\n'
        )

        def read(candidate: Path, *args, **kwargs) -> str:
            value = original(candidate, *args, **kwargs)
            return value + added if candidate == path else value

        with patch.object(Path, "read_text", read):
            try:
                SOURCE["run"]()
            except (ValueError, AssertionError):
                pass
            else:
                failures.append(literal)
    assert not failures, "R3 character literals hid third SQLx query: " + repr(failures)
    positive = (
        "\nfn lifetime<'a>(value: &'a str) -> &'a str { 'label: loop { break 'label; } value }\nfn chars() { "
        + " ".join(chars)
        + r""" let _slash='\\'; let _single='\''; let _byte=b'\x22'; }"""
    )

    def read_positive(candidate: Path, *args, **kwargs) -> str:
        value = original(candidate, *args, **kwargs)
        return value + positive if candidate == path else value

    with patch.object(Path, "read_text", read_positive):
        SOURCE["run"]()
    print(
        f"cp-r3-source: {len(chars)} char/byte/escaped-char third-query negatives + lifetime/label positive PASS"
    )


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.parse_args()
    source_regressions()


if __name__ == "__main__":
    main()
