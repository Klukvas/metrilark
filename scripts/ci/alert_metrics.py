#!/usr/bin/env python3
"""CI step alert-metrics (4-08 D-3): a rule is built only on series that exist.

Every metric name in the expressions of ops/observability/rules/**/*.yml is
either
  (a) defined in crates/ by a `counter!`/`gauge!`/`histogram!` (or `describe_*!`)
      macro of the `metrics` crate; a histogram also gives `_bucket`, `_sum`,
      `_count`; or
  (b) allowed by the closed list ops/observability/exporters.json: name
      prefixes of the exporters of ADR-0009 and textfile-collector metrics, each
      with the script that writes it (the name must occur in that script), or
  (c) recorded by a recording rule of the same rule files.
The macro scan stays complete because a macro name must be a string literal or
an UPPER_CASE `const NAME: &str = "literal"`; any other first argument fails.
Test code (tests/ directories, tests.rs, *_tests.rs) does not define series.

    python3 scripts/ci/alert_metrics.py              # the step
    python3 scripts/ci/alert_metrics.py --self-test  # tokenizer cases and mutations, no Docker
"""

from __future__ import annotations

import argparse
import copy
import json
import re
import sys
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parents[2]
RULES_ROOT = ROOT / "ops/observability/rules"
EXPORTERS = ROOT / "ops/observability/exporters.json"
CRATES = ROOT / "crates"
HISTOGRAM_SUFFIXES = ("_bucket", "_sum", "_count")

PROMQL_WORDS = {
    "and", "or", "unless", "by", "without", "on", "ignoring", "group_left", "group_right",
    "bool", "offset", "inf", "nan", "start", "end", "atan2",
    "sum", "min", "max", "avg", "group", "stddev", "stdvar", "count", "count_values",
    "bottomk", "topk", "quantile", "limitk", "limit_ratio",
}
STRING = re.compile(r'"(?:[^"\\]|\\.)*"|\'(?:[^\'\\]|\\.)*\'|`[^`]*`')
LABEL_CLAUSE = re.compile(r"\b(?:by|without|on|ignoring|group_left|group_right)\s*\([^)]*\)")
IDENTIFIER = re.compile(r"(?<![\w:.])[a-zA-Z_:][a-zA-Z0-9_:]*(?!\w)(?!\s*\()")

MACRO = re.compile(
    r"(?<![\w!])(?:(?:::)?metrics::)?(counter|gauge|histogram|describe_counter|describe_gauge|describe_histogram)!\s*\(\s*"
)
LITERAL_ARGUMENT = re.compile(r'(?:r(#*)"(.*?)"\1|"((?:[^"\\]|\\.)*)")', re.S)
PATH_ARGUMENT = re.compile(r"((?:[A-Za-z_]\w*::)*)([A-Za-z_]\w*)\s*[,)]")
CONST_STR = re.compile(
    r'(?:pub(?:\([^)]*\))?\s+)?(?:const|static)\s+([A-Z][A-Z0-9_]*)\s*:\s*&(?:\'static\s+)?str\s*=\s*"([^"\\]*)"\s*;'
)
METRIC_NAME = re.compile(r"^[a-zA-Z_:][a-zA-Z0-9_:]*$")


def promql_metric_names(expression: str) -> set[str]:
    """Metric names of one PromQL expression, without functions, keywords and labels."""
    text = re.sub(r"#[^\n]*", " ", expression)
    text = STRING.sub('""', text)
    text = re.sub(r"\{[^{}]*\}", " ", text)
    text = re.sub(r"\[[^\]]*\]", " ", text)
    text = LABEL_CLAUSE.sub(" ", text)
    text = re.sub(r"\b(?:group_left|group_right)\b", " ", text)
    return {name for name in IDENTIFIER.findall(text) if name not in PROMQL_WORDS}


def rule_expressions(documents: dict[str, dict]) -> tuple[dict[str, set[str]], set[str]]:
    """Metric names used per rule, and the names recording rules define."""
    used: dict[str, set[str]] = {}
    recorded: set[str] = set()
    for file_name, document in documents.items():
        for group in document.get("groups") or []:
            for rule in group.get("rules") or []:
                label = rule.get("alert") or rule.get("record") or "?"
                # Recording rules may share a name (one per static label set):
                # every expression counts, not only the last one.
                used.setdefault(f"{file_name}:{label}", set()).update(promql_metric_names(str(rule.get("expr", ""))))
                if "record" in rule:
                    recorded.add(rule["record"])
    return used, recorded


def load_rule_documents() -> dict[str, dict]:
    documents: dict[str, dict] = {}
    for path in sorted(RULES_ROOT.rglob("*.yml")):
        document = yaml.safe_load(path.read_text(encoding="utf-8"))
        if isinstance(document, dict) and "groups" in document:  # promtool test files have none
            documents[str(path.relative_to(RULES_ROOT))] = document
    return documents


def is_test_source(path: str) -> bool:
    parts = Path(path).parts
    name = Path(path).name
    return "tests" in parts[:-1] or name == "tests.rs" or name.endswith("_tests.rs")


def line_of(text: str, offset: int) -> int:
    return text.count("\n", 0, offset) + 1


def strip_comment_lines(text: str) -> str:
    return "\n".join("" if line.lstrip().startswith("//") else line for line in text.split("\n"))


def scan_consts(sources: dict[str, str]) -> dict[str, dict[str, str]]:
    """const name -> {file -> literal}."""
    consts: dict[str, dict[str, str]] = {}
    for path, text in sources.items():
        for name, value in CONST_STR.findall(strip_comment_lines(text)):
            consts.setdefault(name, {})[path] = value
    return consts


def resolve_const(name: str, path: str, consts: dict[str, dict[str, str]]) -> set[str]:
    by_file = consts.get(name, {})
    if path in by_file:
        return {by_file[path]}
    return set(by_file.values())


def scan_macros(sources: dict[str, str]) -> tuple[dict[str, set[str]], list[str]]:
    """Metric name -> kinds that define it, plus errors for names the scan cannot read."""
    consts = scan_consts(sources)
    defined: dict[str, set[str]] = {}
    errors: list[str] = []
    for path, raw in sources.items():
        text = strip_comment_lines(raw)
        for macro in MACRO.finditer(text):
            kind = macro.group(1).removeprefix("describe_")
            rest = text[macro.end():]
            where = f"{path}:{line_of(text, macro.end())}"
            literal = LITERAL_ARGUMENT.match(rest)
            if literal:
                names = {literal.group(2) if literal.group(2) is not None else literal.group(3)}
            else:
                reference = PATH_ARGUMENT.match(rest)
                names = resolve_const(reference.group(2), path, consts) if reference else set()
                if not names or not reference or not reference.group(2).isupper():
                    errors.append(f"{where}: metric name of {macro.group(1)}! is neither a string literal nor an UPPER_CASE const &str")
                    continue
            for name in names:
                defined.setdefault(name, set()).add(kind)
    return defined, errors


def load_crate_sources() -> dict[str, str]:
    sources = {}
    for path in sorted(CRATES.rglob("*.rs")):
        relative = str(path.relative_to(ROOT))
        if not is_test_source(relative):
            sources[relative] = path.read_text(encoding="utf-8")
    return sources


def exporter_errors(config: object) -> list[str]:
    """Shape of exporters.json: closed keys, lists of strings."""
    if not isinstance(config, dict) or set(config) - {"_comment", "exporters", "textfile"}:
        return ["exporters.json: top-level keys must be _comment, exporters, textfile"]
    errors = []
    for name, entry in (config.get("exporters") or {}).items():
        if not isinstance(entry, dict) or set(entry) - {"prefixes", "names"} or not (entry.get("prefixes") or entry.get("names")):
            errors.append(f"exporters.json: exporter {name}: only non-empty prefixes and names are allowed")
            continue
        for value in [*entry.get("prefixes", []), *entry.get("names", [])]:
            if not isinstance(value, str) or not METRIC_NAME.match(value):
                errors.append(f"exporters.json: exporter {name}: {value!r} is not a metric name or prefix")
    for entry in config.get("textfile") or []:
        if not isinstance(entry, dict) or set(entry) != {"name", "script"}:
            errors.append(f"exporters.json: textfile entry {entry!r} must have exactly name and script")
    return errors


def textfile_errors(config: dict, scripts: dict[str, str | None]) -> list[str]:
    errors = []
    for entry in config.get("textfile") or []:
        text = scripts.get(entry["script"])
        if text is None:
            errors.append(f"exporters.json: textfile {entry['name']}: script {entry['script']} does not exist")
        elif entry["name"] not in text:
            errors.append(f"exporters.json: textfile {entry['name']} does not occur in {entry['script']}")
    return errors


def known_in_code(name: str, defined: dict[str, set[str]]) -> bool:
    if name in defined:
        return True
    return any(
        name.endswith(suffix) and "histogram" in defined.get(name[: -len(suffix)], set())
        for suffix in HISTOGRAM_SUFFIXES
    )


def known_in_exporters(name: str, config: dict) -> bool:
    for entry in (config.get("exporters") or {}).values():
        if name in entry.get("names", []) or any(name.startswith(p) for p in entry.get("prefixes", [])):
            return True
    return any(name == entry["name"] for entry in config.get("textfile") or [])


def metric_errors(
    used: dict[str, set[str]],
    recorded: set[str],
    defined: dict[str, set[str]],
    config: dict,
) -> list[str]:
    errors = []
    for rule, names in sorted(used.items()):
        for name in sorted(names):
            if name in recorded or known_in_code(name, defined) or known_in_exporters(name, config):
                continue
            errors.append(f"{rule}: metric {name} is neither defined by a metrics macro in crates/ nor listed in exporters.json")
    return errors


def read_script(relative: str) -> str | None:
    path = ROOT / relative
    return path.read_text(encoding="utf-8") if path.is_file() else None


def run_step() -> int:
    config = json.loads(EXPORTERS.read_text(encoding="utf-8"))
    errors = exporter_errors(config)
    if not errors:
        errors += textfile_errors(config, {e["script"]: read_script(e["script"]) for e in config.get("textfile") or []})
    used, recorded = rule_expressions(load_rule_documents())
    defined, scan_errors = scan_macros(load_crate_sources())
    errors += scan_errors + metric_errors(used, recorded, defined, config)
    for error in errors:
        print(f"alert-metrics: {error}", file=sys.stderr)
    if errors:
        return 1
    print(f"alert-metrics: {len(used)} rules, {len(defined)} metrics defined in crates/")
    return 0


TOKENIZER_CASES = {
    'up{job="ingest"} == 1': {"up"},
    "(time() - ingest_report_last_success_timestamp > 180) and on (instance) (up == 1)": {"ingest_report_last_success_timestamp", "up"},
    "sum by (instance, job) (rate(http_requests_total{code=~\"5..\"}[5m])) > 0.05": {"http_requests_total"},
    "histogram_quantile(0.99, sum without (le) (rate(latency_seconds_bucket[10m])))": {"latency_seconds_bucket"},
    "a_total / ignoring(code) group_left(team) b_total": {"a_total", "b_total"},
    "absent(flush_ts) or absent_over_time(other_ts[1h])": {"flush_ts", "other_ts"},
    "max_over_time(job:recorded:rate5m[1h:5m] offset 1d) > 1e3": {"job:recorded:rate5m"},
    'count({__name__=~"x_.*", job="a"}) < 2  # comment_metric': set(),
    'label_replace(m_one, "dst", "$1", "src", "(.*)") > bool 0': {"m_one"},
}

SAMPLE_SOURCES = {
    "crates/a/src/lib.rs": (
        'const QUEUE: &str = "queue_depth";\n'
        'fn f() {\n'
        '    metrics::gauge!("flush_ts").set(1.0);\n'
        '    metrics::counter!(QUEUE).increment(1);\n'
        '    metrics::histogram!(\n        "latency_seconds",\n        "k" => "v"\n    ).record(1.0);\n'
        '    // metrics::counter!("only_in_comment").increment(1);\n'
        '}\n'
    ),
}
SAMPLE_CONFIG = {
    "exporters": {"prometheus": {"names": ["up"], "prefixes": ["scrape_"]}},
    "textfile": [{"name": "backup_age_seconds", "script": "scripts/backup/x.sh"}],
}
SAMPLE_SCRIPTS: dict[str, str | None] = {"scripts/backup/x.sh": "echo backup_age_seconds 1"}
SAMPLE_USED = {
    "r.yml:a": {"flush_ts", "queue_depth", "up"},
    "r.yml:b": {"latency_seconds_bucket", "latency_seconds_count", "scrape_duration_seconds", "backup_age_seconds", "rec:one"},
}
SAMPLE_RECORDED = {"rec:one"}


def sample_errors(
    sources: dict[str, str] | None = None,
    config: dict | None = None,
    scripts: dict[str, str | None] | None = None,
    used: dict[str, set[str]] | None = None,
) -> list[str]:
    config = SAMPLE_CONFIG if config is None else config
    defined, scan = scan_macros(SAMPLE_SOURCES if sources is None else sources)
    errors = exporter_errors(config) + textfile_errors(config, SAMPLE_SCRIPTS if scripts is None else scripts)
    return errors + scan + metric_errors(SAMPLE_USED if used is None else used, SAMPLE_RECORDED, defined, config)


def with_config(change) -> dict:
    config = copy.deepcopy(SAMPLE_CONFIG)
    change(config)
    return config


MUTATIONS = {
    "metric missing from crates and exporters": lambda: sample_errors(used={**SAMPLE_USED, "r.yml:c": {"ghost_metric"}}),
    "metric only in a comment": lambda: sample_errors(used={"r.yml:c": {"only_in_comment"}}),
    "histogram suffix on a gauge": lambda: sample_errors(used={"r.yml:c": {"flush_ts_bucket"}}),
    "non-literal metric name": lambda: sample_errors(sources={"crates/a/src/lib.rs": "fn f(n: &str) { metrics::counter!(n).increment(1); }"}),
    "const that is not a literal": lambda: sample_errors(sources={"crates/a/src/lib.rs": "fn f() { metrics::gauge!(UNKNOWN_CONST).set(1.0); }"}),
    "format! as a metric name": lambda: sample_errors(sources={"crates/a/src/lib.rs": 'fn f() { metrics::counter!(format!("x_{}", 1)).increment(1); }'}),
    "textfile name absent from its script": lambda: sample_errors(scripts={"scripts/backup/x.sh": "echo other 1"}),
    "textfile script missing": lambda: sample_errors(scripts={}),
    "unknown key in exporters.json": lambda: sample_errors(config=with_config(lambda c: c.update(extra=1))),
    "exporter without prefixes": lambda: sample_errors(config=with_config(lambda c: c["exporters"].update(bad={"prefixes": []}))),
    "textfile entry with a stray key": lambda: sample_errors(config=with_config(lambda c: c["textfile"][0].update(owner="x"))),
    "unknown metric in the first of two rules with one record name": lambda: sample_errors(used=rule_expressions(
        {"r.yml": {"groups": [{"name": "g", "rules": [
            {"record": "rec:two", "labels": {"k": "a"}, "expr": "ghost_metric"},
            {"record": "rec:two", "labels": {"k": "b"}, "expr": "flush_ts"},
        ]}]}})[0]),
}


def self_test() -> int:
    failures = []
    if sample_errors():
        failures.append(f"clean sample rejected: {sample_errors()}")
    for expression, expected in TOKENIZER_CASES.items():
        found = promql_metric_names(expression)
        if found != expected:
            failures.append(f"tokenizer: {expression!r} gave {sorted(found)}, expected {sorted(expected)}")
    for label, run in MUTATIONS.items():
        if not run():
            failures.append(f"mutation not caught: {label}")
    for failure in failures:
        print(f"alert-metrics self-test: {failure}", file=sys.stderr)
    total = len(MUTATIONS) + len(TOKENIZER_CASES)
    print(f"alert-metrics self-test: {total - len(failures)}/{total} checks passed ({len(MUTATIONS)} mutations, {len(TOKENIZER_CASES)} tokenizer cases)")
    return 1 if failures else 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--self-test", action="store_true")
    args = parser.parse_args()
    return self_test() if args.self_test else run_step()


if __name__ == "__main__":
    sys.exit(main())
