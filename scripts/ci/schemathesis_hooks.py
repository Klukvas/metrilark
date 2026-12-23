"""Keep generated control-API bodies within the Rust transport byte budget.

Oversized requests are covered by crates/api/src/http/body_tests.rs for every
registered body operation. They must not weaken positive_data_acceptance here.
"""
from __future__ import annotations

import re
from pathlib import Path

import requests
import schemathesis
from schemathesis.core import NotSet
from schemathesis.transport.serialization import serialize_json


def _rust_body_limits() -> tuple[frozenset[str], int, int]:
    """Read the constants and closed two-branch dispatch from operations::body_limit.

    The large branch names its operations in one `matches!` pattern.
    Fail on an unfamiliar dispatch instead of silently retaining an obsolete limit.
    """
    source = (Path(__file__).resolve().parents[2] / "crates/api/src/operations.rs").read_text()
    constants = {
        name: int(value.replace("_", ""))
        for name, value in re.findall(r"^const (\w+): usize = ([\d_]+);$", source, re.M)
    }
    dispatch = re.search(
        r'pub\(crate\) fn body_limit\(name: &str\) -> usize \{\s*'
        r'if matches!\(\s*name,\s*("[A-Za-z]+"(?:\s*\|\s*"[A-Za-z]+")*)\s*\) \{\s*(\w+)\s*\} '
        r'else \{\s*(\w+)\s*\}\s*\}',
        source,
    )
    if dispatch is None:
        raise RuntimeError("update Schemathesis transport filter for operations::body_limit")
    pattern, special, default = dispatch.groups()
    operations = frozenset(re.findall(r'"([A-Za-z]+)"', pattern))
    return operations, constants[special], constants[default]


LARGE_BODY_OPERATIONS, LARGE_BODY_LIMIT, DEFAULT_BODY_LIMIT = _rust_body_limits()


@schemathesis.hook
def filter_case(context: schemathesis.HookContext, case: schemathesis.Case) -> bool:
    # Unlike filter_body, filter_case also runs for coverage in 4.33.2
    # (generation/drivers.py), as well as fuzzing (generation/_hooks.py).
    if isinstance(case.body, NotSet) or case.media_type is None:
        return True
    operation = case.operation.schema.get_operation_id(case.operation)
    if operation == 'ingestEvents':
        source = (Path(__file__).resolve().parents[2] / 'crates/ingestion/src/validation.rs').read_text()
        match = re.search(r'pub const BODY_LIMIT: usize = ([\d_]+);', source)
        if match is None:
            raise RuntimeError('update Schemathesis ingest BODY_LIMIT filter')
        limit = int(match[1].replace('_', ''))
    else:
        limit = LARGE_BODY_LIMIT if operation in LARGE_BODY_OPERATIONS else DEFAULT_BODY_LIMIT
    # This is the JSON serializer used by Schemathesis RequestsTransport. Let
    # Requests encode it too, preserving its spaces, Unicode escaping, and null.
    payload = serialize_json(case.operation.schema.prepare_request_body(case))
    prepared = requests.PreparedRequest()
    prepared.prepare_headers(None)
    prepared.prepare_body(data=payload.get("data"), files=None, json=payload.get("json"))
    body = prepared.body or b""
    size = len(body.encode("utf-8")) if isinstance(body, str) else len(body)
    return size <= limit
