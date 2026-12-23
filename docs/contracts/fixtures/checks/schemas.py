"""JSON Schema validation against event.schema.json and api.openapi.yaml.

Two deviations of Python `jsonschema` from the JSON Schema / ECMA-262 semantics
that the Rust and TS validators follow are corrected here:

* `pattern`: Python `re.search` lets `$` match before a trailing newline, so
  `^[a-z0-9-]+$` accepted `order-1\\n`. Patterns are translated so that `$` is
  the absolute end (`\\Z`), `.` excludes all ECMA line terminators
  (`\\n`, `\\r`, U+2028, U+2029) and `\\d`/`\\w` are ASCII, as in ECMA-262
  without the `u` flag. Unanchored patterns keep search semantics (`^/` still
  means "starts with /"). Known residue: ECMA `\\s` also matches Unicode spaces,
  here it is ASCII only.
* `format: date-time` and `format: uri` are silently skipped by `jsonschema`
  unless optional packages are installed; stdlib checks are registered instead
  (RFC 3339 with field ranges, leap second allowed at any time of day; for `uri`
  only a scheme and no whitespace or control characters — a coarse check, not full RFC 3986).
"""
from __future__ import annotations

import json
import re
from dataclasses import dataclass
from datetime import date
from functools import lru_cache
from typing import Callable

from .common import CONTRACTS

Validate = Callable[[object], list[str]]
OPENAPI_ID = "urn:metrilark:openapi"
RFC3339 = re.compile(r"(\d{4})-(\d{2})-(\d{2})[Tt](\d{2}):(\d{2}):(\d{2})(?:\.\d+)?(?:[Zz]|[+-](\d{2}):(\d{2}))", re.ASCII)
ABSOLUTE_URI = re.compile(r"[A-Za-z][A-Za-z0-9+.\-]*:[^\s\x00-\x1f\x7f]*", re.ASCII)
ECMA_DOT = "[^\n\r\u2028\u2029]"


def ecma_to_python(pattern: str) -> str:
    """Translate an ECMA-262 regex so Python matches it the same way.

    Outside a character class `$` becomes `\\Z` and `.` excludes ECMA line
    terminators; escapes and classes are copied verbatim. ASCII semantics come
    from re.ASCII.
    """
    out: list[str] = []
    in_class = False
    index = 0
    while index < len(pattern):
        char = pattern[index]
        if char == "\\":
            out.append(pattern[index:index + 2])
            index += 2
            continue
        if char == "[" and not in_class:
            in_class = True
        elif char == "]" and in_class:
            in_class = False
        elif char == "$" and not in_class:
            char = r"\Z"
        elif char == "." and not in_class:
            char = ECMA_DOT
        out.append(char)
        index += 1
    return "".join(out)


@lru_cache(maxsize=None)
def compile_ecma(pattern: str) -> re.Pattern[str]:
    return re.compile(ecma_to_python(pattern), re.ASCII)


def is_rfc3339(value: object) -> bool:
    if not isinstance(value, str):
        return True  # format applies to strings only
    match = RFC3339.fullmatch(value)
    if not match:
        return False
    year, month, day, hour, minute, second = (int(part) for part in match.groups()[:6])
    offset_hour, offset_minute = (int(part) if part else 0 for part in match.groups()[6:])
    try:
        date(year, month, day)
    except ValueError:
        return False
    return hour < 24 and minute < 60 and second <= 60 and offset_hour < 24 and offset_minute < 60


def is_absolute_uri(value: object) -> bool:
    return not isinstance(value, str) or ABSOLUTE_URI.fullmatch(value) is not None


@dataclass(frozen=True)
class Schemas:
    event: Validate
    batch: Validate
    openapi: Callable[[str], Validate]  # component schema by name
    inline: Callable[[dict], Validate]  # a schema fragment taken from api.openapi.yaml
    document: dict  # parsed api.openapi.yaml


def _without_dialect(schema: dict) -> dict:
    return {key: value for key, value in schema.items() if key != "$schema"}


def _absolute_refs(node):
    """Point local `#/components/...` refs of an OpenAPI fragment at the registered document."""
    if isinstance(node, dict):
        return {key: (OPENAPI_ID + value if key == "$ref" and value.startswith("#/") else _absolute_refs(value))
                for key, value in node.items()}
    if isinstance(node, list):
        return [_absolute_refs(item) for item in node]
    return node


def load_schemas() -> Schemas | None:
    """Return validators, or None when jsonschema/pyyaml are not installed."""
    try:
        import jsonschema
        import yaml
        from referencing import Registry
        from referencing.jsonschema import DRAFT202012
    except ImportError:
        return None

    def ecma_pattern(validator, pattern, instance, schema):
        if validator.is_type(instance, "string") and not compile_ecma(pattern).search(instance):
            yield jsonschema.ValidationError(f"{instance!r} does not match {pattern!r}")

    base = jsonschema.Draft202012Validator
    validator_class = jsonschema.validators.extend(base, {"pattern": ecma_pattern})
    format_checker = jsonschema.FormatChecker()
    for name, check in base.FORMAT_CHECKER.checkers.items():
        format_checker.checkers[name] = check
    format_checker.checks("date-time")(is_rfc3339)
    format_checker.checks("uri")(is_absolute_uri)

    event_schema = json.loads((CONTRACTS / "event.schema.json").read_text(encoding="utf-8"))
    openapi = yaml.safe_load((CONTRACTS / "api.openapi.yaml").read_text(encoding="utf-8"))
    # Resources are registered WITHOUT `$schema`: jsonschema switches back to its stock
    # validator class whenever a `$ref` lands on a subschema that declares `$schema`,
    # which would silently drop the ECMA `pattern` semantics above.
    registry = Registry().with_resources([
        (event_schema["$id"], DRAFT202012.create_resource(_without_dialect(event_schema))),
        (OPENAPI_ID, DRAFT202012.create_resource(openapi)),
    ])
    component_names = set(openapi["components"]["schemas"])

    def make(schema: dict) -> Validate:
        validator = validator_class(schema, registry=registry, format_checker=format_checker)
        return lambda instance: [f"{'/'.join(map(str, error.absolute_path)) or '<root>'}: {error.message}"
                                 for error in validator.iter_errors(instance)]

    @lru_cache(maxsize=None)
    def component(name: str) -> Validate:
        if name not in component_names:
            raise KeyError(f"api.openapi.yaml has no component schema {name}")
        return make({"$ref": f"{OPENAPI_ID}#/components/schemas/{name}"})

    return Schemas(event=make({"$ref": event_schema["$id"]}),
                   batch=make({"$ref": event_schema["$id"] + "#/$defs/batch"}),
                   openapi=component,
                   inline=lambda fragment: make(_absolute_refs(fragment)),
                   document=openapi)
