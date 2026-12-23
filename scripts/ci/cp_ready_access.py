"""Bounded sensitive-access classifier for the six ready stage-1 bodies.

This inspects explicit UPDATE/SELECT/PERFORM references and trigger NEW/OLD
fields. Source fingerprints independently close unsupported PL/pgSQL shapes;
new body owners must extend this classifier and its corpus before activation.
"""

from __future__ import annotations

import re

TRIGGER_TABLES = {"notification_outbox_terminal_guard": "notification_outbox"}


def actual_access(name: str, source: str, policy: dict) -> set[str]:
    clean = re.sub(r"--[^\n]*|/\*.*?\*/", " ", source, flags=re.S)
    clean = re.sub(r"'(?:[^']|'')*'", "'literal'", clean).lower()
    result: set[str] = set()
    for match in re.finditer(r"\b(select|perform|update|insert|delete)\b[^;]*;", clean):
        statement, operation = match.group(), match.group(1)
        bindings = {}
        for table, alias in re.findall(
            r"\b(?:from|join|update|into)\s+public\.(\w+)(?:\s+(\w+))?", statement
        ):
            bindings[table] = table
            if alias and alias not in {"set", "where", "values", "order"}:
                bindings[alias] = table
        tables = set(bindings.values())
        for key in policy["sensitive_reads"]:
            table, column = key.split(".")
            if table not in tables:
                continue
            writes = []
            if operation == "update":
                set_at = statement.index("set") + 3
                end = re.search(r"\b(where|returning)\b", statement[set_at:])
                set_end = set_at + end.start() if end else len(statement)
                for assignment in re.finditer(
                    rf"\b{column}\s*=\s*([^,;]+)", statement[set_at:set_end]
                ):
                    start = set_at + assignment.start()
                    rhs = assignment.group(1).strip()
                    result.add(
                        f"{key}:" + ("write_null" if rhs == "null" else "write_value")
                    )
                    writes.append((start, start + len(column)))
            if operation == "insert":
                # 3-03 S4: ordinary-seal mint inserts explicit certificate columns.
                # Require a column list; only listed columns of the INSERT target
                # are write_value. The rest of the statement (SELECT/VALUES/
                # WHERE/ON CONFLICT/RETURNING) is still scanned for reads below.
                insert = re.search(
                    r"\binsert\s+into\s+public\.(\w+)\s*\(([^)]*)\)", statement
                )
                if insert is None:
                    raise ValueError(
                        f"sensitive INSERT requires explicit column list: {name}/{key}"
                    )
                if table == insert.group(1):
                    column_list = insert.group(2)
                    list_at = insert.start(2)
                    for listed in re.finditer(rf"\b{column}\b", column_list):
                        result.add(f"{key}:write_value")
                        start = list_at + listed.start()
                        writes.append((start, start + len(column)))
            for occurrence in re.finditer(rf"(?:(\w+)\.)?\b{column}\b", statement):
                qualifier = occurrence.group(1)
                if qualifier and bindings.get(qualifier) != table:
                    continue
                position = occurrence.end() - len(column)
                if any(start <= position < end for start, end in writes):
                    continue
                prefix = statement[:position]
                if re.search(r"\breturning\b", prefix):
                    kind = "read_returning"
                elif re.search(r"\bwhere\b", prefix):
                    kind = "read_predicate"
                elif operation == "update":
                    kind = "read_set_expression"
                else:
                    kind = "read_projection"
                result.add(f"{key}:{kind}")
    table = TRIGGER_TABLES.get(name)
    if table:
        for key in policy["sensitive_reads"]:
            if not key.startswith(table + "."):
                continue
            column = key.split(".")[1]
            for occurrence in re.finditer(rf"\b(new|old)\.{column}\b", clean):
                suffix = clean[occurrence.end() :]
                if occurrence.group(1) == "new" and re.match(
                    r"\s*:=\s*null\s*;", suffix
                ):
                    kind = "write_null"
                elif occurrence.group(1) == "new" and re.match(r"\s*:=", suffix):
                    kind = "write_value"
                else:
                    kind = "read_trigger"
                result.add(f"{key}:{kind}")
    return result


def check(name: str, source: str, inventory: dict, policy: dict) -> None:
    expected = inventory["sensitive_access"]
    actual = actual_access(name, source, policy)
    if len(expected) != len(set(expected)) or actual != set(expected):
        raise ValueError(
            f"ready sensitive access mismatch {name}: actual={sorted(actual)} expected={expected}"
        )


def self_test() -> None:
    """Negatives: INSERT column-list must not hide reads in the same statement."""
    policy = {
        "sensitive_reads": {
            "ledger_cursor.ordinary_certificate_id": [],
            "ledger_ordinary_seal.proof_version": [],
        }
    }
    insert_select = (
        "INSERT INTO public.ledger_ordinary_seal (proof_version) "
        "SELECT 1 FROM public.ledger_cursor c "
        "WHERE c.ordinary_certificate_id IS NOT NULL;"
    )
    actual = actual_access("probe_insert_select", insert_select, policy)
    if actual != {
        "ledger_ordinary_seal.proof_version:write_value",
        "ledger_cursor.ordinary_certificate_id:read_predicate",
    }:
        raise AssertionError(f"INSERT…SELECT read misclassified: {sorted(actual)}")
    insert_values = (
        "INSERT INTO public.ledger_ordinary_seal (proof_version) "
        "VALUES ((SELECT c.ordinary_certificate_id FROM public.ledger_cursor c LIMIT 1));"
    )
    actual = actual_access("probe_insert_values", insert_values, policy)
    if actual != {
        "ledger_ordinary_seal.proof_version:write_value",
        "ledger_cursor.ordinary_certificate_id:read_projection",
    }:
        raise AssertionError(f"INSERT…VALUES subquery read misclassified: {sorted(actual)}")
    truncated = {
        "sensitive_access": ["ledger_ordinary_seal.proof_version:write_value"]
    }
    try:
        check("probe_insert_select", insert_select, truncated, policy)
    except ValueError:
        pass
    else:
        raise AssertionError(
            "truncated inventory accepted INSERT…SELECT sensitive read"
        )
    try:
        check("probe_insert_values", insert_values, truncated, policy)
    except ValueError:
        pass
    else:
        raise AssertionError(
            "truncated inventory accepted INSERT…VALUES sensitive read"
        )
    try:
        actual_access(
            "probe_no_list",
            "INSERT INTO public.ledger_ordinary_seal VALUES (1);",
            policy,
        )
    except ValueError as error:
        if "explicit column list" not in str(error):
            raise AssertionError(error) from error
    else:
        raise AssertionError("INSERT without column list was accepted")
    print(
        "cp-ready-access-self-test: INSERT…SELECT/VALUES read negatives + no-list PASS"
    )
