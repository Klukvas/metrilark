"""Golden export CSV files (4-06 S10): csv/golden/{no_filter,with_filter}/.

The files are written by the Rust export composer from the report answers of golden
cases 26 (no filter) and 39 (`path:is:/match`); the Rust test `export_matches_reports_golden`
holds them byte for byte to the composer. This check reads them independently of the Rust
code, against docs/contracts/README.md «Состав архива экспорта»:

* framing — UTF-8 BOM, CRLF after every record, the exact header of each file;
* cells — text quoted, with the `'` guard of csv_cells.py and no raw CR/LF; numbers bare
  JSON numbers; booleans `true`/`false`; dates `YYYY-MM-DD`; instants RFC 3339 with `Z`;
  null an empty field; a null value only with a reason, a reason only with a null;
* the file set and order the datasets of meta.csv select; meta keys in their order;
* series — every day of the period, eight metrics a day in dictionary order;
* breakdowns — five metrics a row and `time_on_page` in the rows of `path`, at most 1000 named rows, `(other)` last with an empty
  value; the counters (`pageviews`, `events`) of the rows and `(other)` sum to overview.csv,
  i.e. `(other)` = total − top.
"""
from __future__ import annotations

import copy
import re
from datetime import date, timedelta
from pathlib import Path
from typing import Callable

from .common import FIXTURES, NegativeCase, fail
from .csv_cells import TRIGGERS

GOLDEN = FIXTURES / "csv" / "golden"
CASES = ("no_filter", "with_filter")
BOM = b"\xef\xbb\xbf"
METRIC_COLUMNS = ("metric", "unit", "value", "numerator", "denominator", "estimate", "reason")
EXPORT_METRICS = ("visitors", "visits", "pageviews", "events", "server_events", "views_per_visit",
                  "bounce_rate", "visit_duration")
BREAKDOWN_METRICS = ("visitors", "visits", "pageviews", "events", "bounce_rate")
PATH_METRICS = BREAKDOWN_METRICS + ("time_on_page",)
GOAL_METRICS = ("goal_events", "conversion_rate")
COUNTERS = ("pageviews", "events")
BUILTIN_DIMENSIONS = ("path", "name", "referrer_host", "referrer_source", "utm_source", "utm_medium",
                      "utm_campaign", "utm_term", "utm_content", "entry_path", "exit_path", "browser",
                      "os", "device_type")
DATASETS = ("overview", "timeseries_day", "breakdowns", "goals")
BREAKDOWN_LIMIT = 1000

TEXT, NUMBER, BOOL, DATE, INSTANT = "text", "number", "bool", "date", "instant"
METRIC_TYPES = (TEXT, TEXT, NUMBER, NUMBER, NUMBER, BOOL, TEXT)
HEADERS: dict[str, tuple[tuple[str, ...], tuple[str, ...]]] = {
    "meta": (("key", "value"), (TEXT, TEXT)),
    "data_gaps": (("from", "to", "reason"), (INSTANT, INSTANT, TEXT)),
    "overview": (METRIC_COLUMNS, METRIC_TYPES),
    "timeseries_day": (("date", "incomplete") + METRIC_COLUMNS, (DATE, BOOL) + METRIC_TYPES),
    "breakdown": (("dimension_value", "is_other") + METRIC_COLUMNS, (TEXT, BOOL) + METRIC_TYPES),
    "goals": (("goal_id", "goal_name", "source_class") + METRIC_COLUMNS, (TEXT, TEXT, TEXT) + METRIC_TYPES),
}
NAME = re.compile(r"[a-z0-9_]+\.csv")
NUMBER_RE = re.compile(r"-?(0|[1-9][0-9]*)(\.[0-9]+)?([eE][+-]?[0-9]+)?")
DATE_RE = re.compile(r"[0-9]{4}-[0-9]{2}-[0-9]{2}")
INSTANT_RE = re.compile(r"[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}(\.[0-9]+)?Z")
META_HEAD = ("export_id", "project_id", "environment", "from", "to", "timezone")
META_TAIL = ("generated_at", "processed_until", "is_complete", "metrics_v")


class Field:
    """One field as written: quoted text or a bare token; `value` is decoded."""

    def __init__(self, quoted: bool, value: str):
        self.quoted, self.value = quoted, value


def parse(where: str, data: bytes) -> list[list[Field]] | None:
    if not data.startswith(BOM):
        fail(where, "no UTF-8 BOM")
        return None
    text = data[len(BOM):].decode("utf-8")
    if not text.endswith("\r\n"):
        fail(where, "the last record does not end with CRLF")
        return None
    rows: list[list[Field]] = []
    row: list[Field] = []
    i, end = 0, len(text) - 2
    while True:
        if text.startswith('"', i):
            j, value = i + 1, []
            while True:
                k = text.find('"', j)
                if k < 0:
                    fail(where, "an unterminated quoted field")
                    return None
                value.append(text[j:k])
                if text.startswith('""', k):
                    value.append('"')
                    j = k + 2
                    continue
                i = k + 1
                break
            row.append(Field(True, "".join(value)))
        else:
            m = re.compile(r"[^,\r\n\"]*").match(text, i)
            row.append(Field(False, m.group(0)))
            i = m.end()
        if i == end:
            rows.append(row)
            return rows
        if text.startswith(",", i):
            i += 1
        elif text.startswith("\r\n", i):
            rows.append(row)
            row, i = [], i + 2
        else:
            fail(where, f"record {len(rows)}: {text[i:i + 1]!r} after a field (LF without CR?)")
            return None


def check_cell(where: str, field: Field, kind: str) -> None:
    if kind == TEXT:
        if not field.quoted:
            if field.value:
                fail(where, f"text cell {field.value!r} is not quoted")
            return
        if "\r" in field.value or "\n" in field.value:
            fail(where, "text cell keeps a CR or LF")
        rest = field.value.lstrip(" ")
        if rest and rest[0] in TRIGGERS:
            fail(where, f"text cell {field.value!r} starts with a formula trigger without the ' guard")
        return
    if field.quoted:
        fail(where, f"{kind} cell {field.value!r} is quoted")
        return
    if field.value == "":
        return
    pattern = {NUMBER: NUMBER_RE, BOOL: re.compile("true|false"), DATE: DATE_RE, INSTANT: INSTANT_RE}[kind]
    if not pattern.fullmatch(field.value):
        fail(where, f"{kind} cell {field.value!r} is malformed")


def kind_of(name: str) -> str:
    return "breakdown" if name.startswith("breakdown_") else name.removesuffix(".csv")


def check_file(where: str, name: str, data: bytes) -> list[list[Field]] | None:
    rows = parse(where, data)
    if rows is None:
        return None
    columns, types = HEADERS[kind_of(name)]
    header = tuple(f.value if f.quoted else None for f in rows[0])
    if header != columns:
        fail(where, f"header {header} != {columns}")
        return None
    for index, row in enumerate(rows[1:], start=1):
        if len(row) != len(columns):
            fail(f"{where}:{index}", f"{len(row)} fields, header has {len(columns)}")
            return None
        for field, kind, column in zip(row, types, columns):
            check_cell(f"{where}:{index}:{column}", field, kind)
        if columns[-len(METRIC_COLUMNS):] == METRIC_COLUMNS:
            check_metric(f"{where}:{index}", row[-len(METRIC_COLUMNS):])
    return rows[1:]


def check_metric(where: str, cells: list[Field]) -> None:
    value, reason = cells[2].value, cells[6].value
    if not value and not reason:
        fail(where, "a null value without a reason")
    if value and reason:
        fail(where, "a value with a reason")


def values(rows: list[list[Field]], column: int) -> list[str]:
    return [row[column].value for row in rows]


def metric_groups(where: str, rows: list[list[Field]], lead: int, metrics: tuple[str, ...]) -> list[dict]:
    """Rows of `len(metrics)` records each: the lead cells and {metric: value}."""
    groups = []
    for start in range(0, len(rows), len(metrics)):
        chunk = rows[start:start + len(metrics)]
        names = tuple(row[lead].value for row in chunk)
        if names != metrics:
            fail(where, f"metrics {names} != {metrics}")
            return []
        if any([f.value for f in row[:lead]] != [f.value for f in chunk[0][:lead]] for row in chunk):
            fail(where, f"one row's metrics differ in their lead cells at record {start + 1}")
        groups.append({"lead": [f.value for f in chunk[0][:lead]],
                       "metrics": {row[lead].value: row[lead + 2].value for row in chunk}})
    return groups


def number(text: str) -> float:
    return float(text) if text else 0.0


def check_meta(where: str, rows: list[list[Field]]) -> tuple[list[str], date, date] | None:
    keys = values(rows, 0)
    middle = [k for k in keys if k in ("filter", "dataset")]
    expected = list(META_HEAD) + sorted(middle, key=lambda k: k != "filter") + list(META_TAIL)
    if keys != expected:
        fail(where, f"meta keys {keys}")
        return None
    meta = dict(zip(keys, values(rows, 1)))
    datasets = [v for k, v in zip(keys, values(rows, 1)) if k == "dataset"]
    if not datasets or sorted(set(datasets), key=DATASETS.index) != datasets:
        fail(where, f"datasets {datasets} not unique in the contract's order")
    for key in ("generated_at", "processed_until"):
        if meta[key] and not INSTANT_RE.fullmatch(meta[key]):
            fail(where, f"{key} {meta[key]!r}")
    if meta["is_complete"] not in ("true", "false"):
        fail(where, f"is_complete {meta['is_complete']!r}")
    try:
        start, stop = date.fromisoformat(meta["from"]), date.fromisoformat(meta["to"])
    except ValueError:
        fail(where, "from/to are not dates")
        return None
    return datasets, start, stop


def expected_names(datasets: list[str], files: dict[str, bytes]) -> list[str]:
    names = ["meta.csv", "data_gaps.csv"]
    for dataset in datasets:
        if dataset == "breakdowns":
            names += [f"breakdown_{d}.csv" for d in BUILTIN_DIMENSIONS]
            names += sorted(n for n in files if n.startswith("breakdown_prop_"))
        else:
            names.append(f"{dataset}.csv")
    return names


def check_case(where: str, files: dict[str, bytes]) -> int:
    for name in files:
        if not NAME.fullmatch(name):
            fail(f"{where}/{name}", "file name outside [a-z0-9_]+.csv")
    if "meta.csv" not in files:
        fail(where, "no meta.csv")
        return 0
    parsed = {name: check_file(f"{where}/{name}", name, data) for name, data in files.items()
              if NAME.fullmatch(name) and kind_of(name) in HEADERS}
    meta = parsed.get("meta.csv") and check_meta(f"{where}/meta.csv", parsed["meta.csv"])
    if not meta:
        return 0
    datasets, start, stop = meta
    names = expected_names(datasets, files)
    if sorted(names) != sorted(files):
        fail(where, f"file set {sorted(files)} != {sorted(names)}")
    gaps = parsed.get("data_gaps.csv") or []
    if values(gaps, 0) != sorted(values(gaps, 0)):
        fail(f"{where}/data_gaps.csv", "gaps not ordered by from")
    totals = check_overview(f"{where}/overview.csv", parsed.get("overview.csv"))
    check_series(f"{where}/timeseries_day.csv", parsed.get("timeseries_day.csv"), start, stop)
    for name in (n for n in names if n.startswith("breakdown_")):
        metrics = PATH_METRICS if name == "breakdown_path.csv" else BREAKDOWN_METRICS
        check_breakdown(f"{where}/{name}", parsed.get(name), totals, metrics)
    if parsed.get("goals.csv"):
        metric_groups(f"{where}/goals.csv", parsed["goals.csv"], 3, GOAL_METRICS)
    return len(files)


def check_overview(where: str, rows: list[list[Field]] | None) -> dict[str, float] | None:
    if rows is None:
        return None
    if tuple(values(rows, 0)) != EXPORT_METRICS:
        fail(where, f"metrics {values(rows, 0)}")
        return None
    return {row[0].value: number(row[2].value) for row in rows}


def check_series(where: str, rows: list[list[Field]] | None, start: date, stop: date) -> None:
    if rows is None:
        return
    days = [(start + timedelta(days=n)).isoformat() for n in range((stop - start).days + 1)]
    groups = metric_groups(where, rows, 2, EXPORT_METRICS)
    if [g["lead"][0] for g in groups] != days:
        fail(where, f"dates {[g['lead'][0] for g in groups]} do not cover {days[0]}…{days[-1]}")


def check_breakdown(where: str, rows: list[list[Field]] | None, totals: dict[str, float] | None,
                    metrics: tuple[str, ...]) -> None:
    if rows is None:
        return
    groups = metric_groups(where, rows, 2, metrics)
    others = [g for g in groups if g["lead"][1] == "true"]
    named = [g for g in groups if g["lead"][1] == "false"]
    if len(others) > 1 or (others and groups[-1] is not others[0]):
        fail(where, "(other) is not a single last row")
    if others and others[0]["lead"][0] != "":
        fail(where, "(other) has a dimension value")
    if len(named) > BREAKDOWN_LIMIT:
        fail(where, f"{len(named)} named rows over the top {BREAKDOWN_LIMIT}")
    if totals is None:
        return
    for counter in COUNTERS:
        top = sum(number(g["metrics"][counter]) for g in named)
        other = sum(number(g["metrics"][counter]) for g in others)
        if top + other != totals[counter]:
            fail(where, f"{counter}: rows {top} + (other) {other} != overview {totals[counter]}")


def load_case(case: str) -> dict[str, bytes]:
    root: Path = GOLDEN / case
    return {path.name: path.read_bytes() for path in sorted(root.iterdir())} if root.is_dir() else {}


def check(schemas) -> int:
    count = 0
    for case in CASES:
        files = load_case(case)
        if not files:
            fail(f"csv/golden/{case}", "no golden files")
            continue
        count += check_case(f"csv/golden/{case}", files)
    return count


def _mutated(case: str, name: str, change: Callable[[bytes], bytes]) -> Callable[[object], None]:
    def run(schemas) -> None:
        files = copy.deepcopy(load_case(case))
        files[name] = change(files[name])
        check_case(f"selftest:csv/golden/{case}", files)
    return run


def _replace(old: bytes, new: bytes) -> Callable[[bytes], bytes]:
    def change(data: bytes) -> bytes:
        if old not in data:
            raise ValueError(f"{old!r} not in the golden file")
        return data.replace(old, new, 1)
    return change


def negative_cases() -> list[NegativeCase]:
    def dropped(schemas) -> None:
        files = copy.deepcopy(load_case("no_filter"))
        del files["breakdown_os.csv"]
        check_case("selftest:csv/golden/no_filter", files)

    return [
        NegativeCase("csv golden: (other) does not close the sum",
                     _mutated("no_filter", "breakdown_path.csv",
                              _replace(b'"/Done",false,"pageviews","count",2,', b'"/Done",false,"pageviews","count",3,')),
                     expect="!= overview"),
        NegativeCase("csv golden: no BOM", _mutated("with_filter", "overview.csv", lambda d: d[len(BOM):]),
                     expect="BOM"),
        NegativeCase("csv golden: LF records", _mutated("with_filter", "goals.csv",
                                                        lambda d: d.replace(b"\r\n", b"\n")),
                     expect="CRLF"),
        NegativeCase("csv golden: header order", _mutated("no_filter", "overview.csv",
                                                          _replace(b'"numerator","denominator"',
                                                                   b'"denominator","numerator"')),
                     expect="header"),
        NegativeCase("csv golden: quoted number", _mutated("no_filter", "overview.csv",
                                                           _replace(b'"visits","count",2,', b'"visits","count","2",')),
                     expect="is quoted"),
        NegativeCase("csv golden: unguarded formula", _mutated("with_filter", "breakdown_path.csv",
                                                               _replace(b'"/match"', b'"=match"')),
                     expect="without the ' guard"),
        NegativeCase("csv golden: null without its reason",
                     _mutated("no_filter", "goals.csv", _replace(b',"no_visitor_identity"', b",")),
                     expect="without a reason"),
        NegativeCase("csv golden: a breakdown file missing", dropped, expect="file set"),
    ]
