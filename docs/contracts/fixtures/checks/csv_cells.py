"""CSV export cells (ADR-0008 п. 7 «CSV», threat model: CSV injection).

Reference encoding of one cell, independent of the export code of ticket 4-06:

* text cell — `'` is prepended when, after leading spaces (U+0020), the value starts
  with `= + - @`, TAB, CR, LF or the full-width `＝ ＋ － ＠`; then every CR and LF
  inside becomes a space; then the value is put in double quotes with `"` doubled
  (RFC 4180). The trigger is looked up on the value as received, so a leading line
  break still earns the prefix even though it turns into a space;
* number column built by the server — written as the JSON number, unquoted and
  untouched: a negative number stays a number.

File framing (UTF-8 BOM, CRLF, header row, zip names) is fixed in docs/contracts/README.md,
«Состав архива экспорта»; the golden CSV files of 4-06 S10 check it.

Mutation self-check (4-06 S1): besides broken fixtures, the self-test feeds the fixtures
to deliberately wrong encoders (`MUTANTS`) — a negative number escaped as text, the
full-width triggers missed, the leading spaces not skipped, line breaks kept, the trigger
looked up after line breaks became spaces. Each must disagree with at least one case,
so the fixtures cannot shrink to a set a broken encoder would pass.
"""
from __future__ import annotations

import copy
import json

from typing import Callable

from .common import FIXTURES, NegativeCase, fail, load_json

TRIGGERS = frozenset("=+-@\t\r\n＝＋－＠")
FULLWIDTH = frozenset("＝＋－＠")
CSV_FILE = FIXTURES / "csv" / "cells.json"


def text_cell(value: str) -> str:
    rest = value.lstrip(" ")
    guarded = "'" + value if rest and rest[0] in TRIGGERS else value
    flat = guarded.replace("\r", " ").replace("\n", " ")
    return '"' + flat.replace('"', '""') + '"'


def number_cell(value: int | float) -> str:
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        raise TypeError("a number column holds JSON numbers only")
    return json.dumps(value)


Encoder = Callable[[str], str]
NumberEncoder = Callable[[int | float], str]


def check_doc(where: str, doc: dict, text: Encoder = text_cell, number: NumberEncoder = number_cell) -> None:
    seen: set[str] = set()
    for case in doc["cases"]:
        here = f"{where}#{case['id']}"
        if case["id"] in seen:
            fail(here, "duplicate case id")
        seen.add(case["id"])
        try:
            cell = text(case["input"]) if case["column"] == "text" else number(case["input"])
        except (TypeError, AttributeError) as error:
            fail(here, f"input does not fit column {case['column']}: {error}")
            continue
        if cell != case["expected"]:
            fail(here, f"cell {cell!r} != expected {case['expected']!r}")
    triggers = {case["input"].lstrip(" ")[0] for case in doc["cases"]
                if case["column"] == "text" and case["input"].lstrip(" ")}
    for char in sorted(TRIGGERS - triggers):
        fail(where, f"no case starts with the trigger {char!r}")
    if not any(case["column"] == "number" and case["input"] < 0 for case in doc["cases"]):
        fail(where, "no case with a negative number in a number column")


def check(schemas) -> int:
    doc = load_json(CSV_FILE)
    check_doc("csv/cells.json", doc)
    return len(doc["cases"])


def _quoted(value: str) -> str:
    return '"' + value.replace('"', '""') + '"'


def _numeric_prefixed(value: int | float) -> str:
    """Treats a server number like text: a negative count becomes `"'-3"`."""
    cell = number_cell(value)
    return _quoted("'" + cell) if cell.startswith("-") else cell


def _fullwidth_missed(value: str) -> str:
    rest = value.lstrip(" ")
    guarded = "'" + value if rest and rest[0] in TRIGGERS - FULLWIDTH else value
    return _quoted(guarded.replace("\r", " ").replace("\n", " "))


def _leading_spaces_ignored(value: str) -> str:
    guarded = "'" + value if value and value[0] in TRIGGERS else value
    return _quoted(guarded.replace("\r", " ").replace("\n", " "))


def _line_breaks_kept(value: str) -> str:
    rest = value.lstrip(" ")
    return _quoted("'" + value if rest and rest[0] in TRIGGERS else value)


def _trigger_after_flatten(value: str) -> str:
    return text_cell(value.replace("\r", " ").replace("\n", " "))


MUTANTS: tuple[tuple[str, Encoder, NumberEncoder], ...] = (
    ("negative number escaped as text", text_cell, _numeric_prefixed),
    ("full-width triggers missed", _fullwidth_missed, number_cell),
    ("leading spaces not skipped", _leading_spaces_ignored, number_cell),
    ("inner CR and LF kept", _line_breaks_kept, number_cell),
    ("trigger looked up after CR/LF became spaces", _trigger_after_flatten, number_cell),
)


def _mutant(text: Encoder, number: NumberEncoder) -> Callable[[object], None]:
    def run(schemas) -> None:
        check_doc("selftest:csv/cells.json", load_json(CSV_FILE), text, number)
    return run


def negative_cases() -> list[NegativeCase]:
    def unguarded(schemas) -> None:
        doc = copy.deepcopy(load_json(CSV_FILE))
        case = next(c for c in doc["cases"] if c["id"] == "trigger-equals")
        case["expected"] = case["expected"].replace("'", "", 1)
        check_doc("selftest:csv/cells.json", doc)

    def negative_as_text(schemas) -> None:
        doc = copy.deepcopy(load_json(CSV_FILE))
        case = next(c for c in doc["cases"] if c["id"] == "number-negative-int")
        case["expected"] = "\"'-3\""
        check_doc("selftest:csv/cells.json", doc)

    return [NegativeCase("csv: formula cell without the ' prefix", unguarded, expect="trigger-equals"),
            NegativeCase("csv: negative number escaped as text", negative_as_text, expect="number-negative-int"),
            *(NegativeCase(f"csv: mutant encoder, {name}", _mutant(text, number), expect="!= expected")
              for name, text, number in MUTANTS)]
