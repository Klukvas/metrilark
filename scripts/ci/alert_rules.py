#!/usr/bin/env python3
"""CI step alert-rules (4-08): the alerting rules of ops/observability are checked and tested.

1. Coverage, before anything runs: every alerting rule has at least one
   promtool case where it fires and one where it stays quiet; a rule built on
   absent()/absent_over_time() also fires in a case where its series never
   existed. Every rule file, recording rules included, is loaded by some test
   file. rules/recording/ holds recording rules only: Prometheus evaluates
   them, and an alert there would never reach Grafana.
2. `promtool check rules` (alerting and recording) and `promtool test rules`
   in the pinned Prometheus image (PROMETHEUS_IMAGE of
   scripts/ci/versions.sh), without network.
3. The Grafana provisioning file is in sync with the rules
   (scripts/ci/alert_rules_convert.py --check).

    python3 scripts/ci/alert_rules.py              # the step
    python3 scripts/ci/alert_rules.py --self-test  # mutations of the coverage check, no Docker
"""

from __future__ import annotations

import argparse
import copy
import re
import subprocess
import sys
from dataclasses import dataclass, field
from pathlib import Path

import yaml

sys.path.insert(0, str(Path(__file__).resolve().parent))
import alert_rules_convert as convert  # noqa: E402

ROOT = convert.ROOT
RULES_ROOT = ROOT / "ops/observability/rules"
RULE_DIRS = ("alerting", "recording")
TESTS_DIR = RULES_ROOT / "tests"
VERSIONS = ROOT / "scripts/ci/versions.sh"
SEVERITIES = {"alert", "page", "stop"}
ALERT_NAME = re.compile(r"^[a-z][a-z0-9_]*$")
ABSENT_CALL = re.compile(r"absent(?:_over_time)?\(\s*([a-zA-Z_:][a-zA-Z0-9_:]*)")


@dataclass
class Coverage:
    fires: bool = False
    quiet: bool = False
    fires_without_series: bool = False


@dataclass
class Suite:
    """Rule files and promtool test files, already parsed."""

    rules: dict[str, dict] = field(default_factory=dict)  # "alerting/<name>" -> document
    recording: dict[str, dict] = field(default_factory=dict)  # "recording/<name>" -> document
    tests: dict[str, dict] = field(default_factory=dict)  # file name -> document


def rule_paths() -> list[Path]:
    return [p for d in RULE_DIRS for p in sorted((RULES_ROOT / d).glob("*.yml"))]


def load_suite() -> Suite:
    suite = Suite()
    for path in rule_paths():
        target = suite.rules if path.parent.name == "alerting" else suite.recording
        target[f"{path.parent.name}/{path.name}"] = yaml.safe_load(path.read_text(encoding="utf-8"))
    for path in sorted(TESTS_DIR.glob("*_test.yml")):
        suite.tests[path.name] = yaml.safe_load(path.read_text(encoding="utf-8"))
    return suite


def alerting_rules(suite: Suite) -> dict[str, tuple[str, dict]]:
    found: dict[str, tuple[str, dict]] = {}
    for file_name, document in suite.rules.items():
        for group in document.get("groups") or []:
            for rule in group.get("rules") or []:
                if "alert" in rule:
                    found.setdefault(rule["alert"], (file_name, rule))
    return found


def series_names(test: dict) -> set[str]:
    names = set()
    for item in test.get("input_series") or []:
        match = re.match(r"\s*([a-zA-Z_:][a-zA-Z0-9_:]*)", item["series"])
        names.add(match.group(1) if match else "")
    return names


def coverage_of(suite: Suite, rules: dict[str, tuple[str, dict]]) -> dict[str, Coverage]:
    result = {name: Coverage() for name in rules}
    for document in suite.tests.values():
        for test in document.get("tests") or []:
            present = series_names(test)
            for case in test.get("alert_rule_test") or []:
                state = result.get(case["alertname"])
                if state is None:
                    continue
                if not case.get("exp_alerts"):
                    state.quiet = True
                    continue
                state.fires = True
                absent_of = set(ABSENT_CALL.findall(rules[case["alertname"]][1]["expr"]))
                if absent_of and not absent_of & present:
                    state.fires_without_series = True
    return result


def coverage_errors(suite: Suite) -> list[str]:
    errors: list[str] = []
    rules = alerting_rules(suite)
    names_seen: set[str] = set()
    for document in suite.rules.values():
        for group in document.get("groups") or []:
            for rule in group.get("rules") or []:
                name = rule.get("alert", "")
                if name in names_seen:
                    errors.append(f"{name}: alert name used twice")
                names_seen.add(name)
                if not ALERT_NAME.match(name):
                    errors.append(f"{name!r}: alert name must be snake_case (id of its operations row)")
                if (rule.get("labels") or {}).get("severity") not in SEVERITIES:
                    errors.append(f"{name}: label severity must be one of {sorted(SEVERITIES)}")
    for file_name, document in suite.recording.items():
        for group in document.get("groups") or []:
            errors += [f"{file_name}: alert {r['alert']} belongs in rules/alerting/"
                       for r in group.get("rules") or [] if "record" not in r]
    # A rule file is named by its directory too: alerting/slo.yml and
    # recording/slo.yml are different files.
    loaded = {"/".join(Path(f).parts[-2:]) for doc in suite.tests.values() for f in doc.get("rule_files") or []}
    errors += [f"{f}: no test file loads it" for f in sorted((set(suite.rules) | set(suite.recording)) - loaded)]
    for name, state in coverage_of(suite, rules).items():
        if not state.fires:
            errors.append(f"{name}: no promtool case where it fires")
        if not state.quiet:
            errors.append(f"{name}: no promtool case where it stays quiet")
        if ABSENT_CALL.search(rules[name][1]["expr"]) and not state.fires_without_series:
            errors.append(f"{name}: no case where its series is absent from the start")
    return errors


def prometheus_image() -> str:
    match = re.search(r'^PROMETHEUS_IMAGE="([^"]+)"', VERSIONS.read_text(encoding="utf-8"), re.M)
    if not match:
        raise SystemExit("alert-rules: PROMETHEUS_IMAGE is missing from scripts/ci/versions.sh")
    return match.group(1)


def promtool(image: str, *args: str) -> None:
    command = [
        "docker", "run", "--rm", "--network", "none", "--read-only", "--tmpfs", "/tmp",
        "--mount", f"type=bind,source={RULES_ROOT},target=/rules,readonly",
        "--workdir", "/rules/tests", "--entrypoint", "promtool", image, *args,
    ]
    subprocess.run(command, check=True)


def run_step() -> int:
    errors = coverage_errors(load_suite())
    if errors:
        for error in errors:
            print(f"alert-rules: {error}", file=sys.stderr)
        return 1
    image = prometheus_image()
    rule_files = [f"/rules/{p.parent.name}/{p.name}" for p in rule_paths()]
    test_files = [p.name for p in sorted(TESTS_DIR.glob("*_test.yml"))]
    try:
        promtool(image, "check", "rules", *rule_files)
        promtool(image, "test", "rules", *test_files)
    except subprocess.CalledProcessError as error:
        print(f"alert-rules: promtool failed ({error.returncode})", file=sys.stderr)
        return 1
    return subprocess.run([sys.executable, "-I", str(Path(__file__).with_name("alert_rules_convert.py")), "--check"]).returncode


SAMPLE = Suite(
    rules={"alerting/sample.yml": {"groups": [{"name": "g", "interval": "30s", "rules": [
        {"alert": "flush_stale", "expr": "time() - flush_ts > 180", "labels": {"severity": "alert"}},
        {"alert": "flush_absent", "expr": "absent(flush_ts)", "labels": {"severity": "page"}},
    ]}]}},
    recording={"recording/sample.yml": {"groups": [{"name": "r", "interval": "1m", "rules": [
        {"record": "flush:age", "expr": "time() - flush_ts"},
    ]}]}},
    tests={"sample_test.yml": {"rule_files": ["../recording/sample.yml", "../alerting/sample.yml"], "tests": [
        {"input_series": [{"series": "flush_ts{instance='a'}", "values": "0x10"}], "alert_rule_test": [
            {"alertname": "flush_stale", "exp_alerts": [{"exp_labels": {}}]},
            {"alertname": "flush_absent", "exp_alerts": []},
        ]},
        {"input_series": [], "alert_rule_test": [
            {"alertname": "flush_stale", "exp_alerts": []},
            {"alertname": "flush_absent", "exp_alerts": [{"exp_labels": {}}]},
        ]},
    ]}},
)


def mutated(change) -> Suite:
    suite = copy.deepcopy(SAMPLE)
    change(suite)
    return suite


def cases(suite: Suite, test: int) -> list[dict]:
    return suite.tests["sample_test.yml"]["tests"][test]["alert_rule_test"]


MUTATIONS = {
    "no firing case": lambda s: cases(s, 0).pop(0),
    "no quiet case": lambda s: cases(s, 1).pop(0),
    "absent rule fires only with its series present": lambda s: (
        s.tests["sample_test.yml"]["tests"][1]["input_series"].append({"series": "flush_ts", "values": "_x10"})),
    "rule file loaded by no test": lambda s: s.tests["sample_test.yml"].update(rule_files=["../recording/sample.yml"]),
    # Both sample files are sample.yml: loading one must not count for the other.
    "recording file loaded by no test": lambda s: s.tests["sample_test.yml"].update(
        rule_files=["../alerting/sample.yml"]),
    "alert in a recording file": lambda s: s.recording["recording/sample.yml"]["groups"][0]["rules"].append(
        {"alert": "flush_hidden", "expr": "flush:age > 180", "labels": {"severity": "alert"}}),
    "unknown severity": lambda s: s.rules["alerting/sample.yml"]["groups"][0]["rules"][0].update(
        labels={"severity": "critical"}),
    "name not snake_case": lambda s: s.rules["alerting/sample.yml"]["groups"][0]["rules"][0].update(alert="FlushStale"),
    "duplicate name": lambda s: s.rules["alerting/sample.yml"]["groups"][0]["rules"].append(
        dict(s.rules["alerting/sample.yml"]["groups"][0]["rules"][0])),
}


def convert_mutations() -> list[str]:
    """Group shapes the conversion must refuse rather than translate loosely."""
    failures = []
    base = SAMPLE.rules["alerting/sample.yml"]["groups"][0]
    refused = {
        "interval off the 10 s tick": dict(base, interval="15s"),
        "recording rule among alerts": dict(base, rules=[{"record": "x", "expr": "1"}]),
        "unsupported group key": dict(base, query_offset="1m"),
        "$value in an annotation": dict(base, rules=[{"alert": "a", "expr": "1", "annotations": {"s": "{{ $value }}"}}]),
    }
    for label, group in refused.items():
        try:
            convert.check_group("self-test.yml", group)
        except convert.RuleError:
            continue
        failures.append(f"convert accepted: {label}")
    return failures


def self_test() -> int:
    failures = []
    if coverage_errors(SAMPLE):
        failures.append(f"clean sample rejected: {coverage_errors(SAMPLE)}")
    for label, change in MUTATIONS.items():
        if not coverage_errors(mutated(change)):
            failures.append(f"mutation not caught: {label}")
    failures += convert_mutations()
    for failure in failures:
        print(f"alert-rules self-test: {failure}", file=sys.stderr)
    total = len(MUTATIONS) + 4
    print(f"alert-rules self-test: {total - len(failures)}/{total} mutations caught")
    return 1 if failures else 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--self-test", action="store_true")
    args = parser.parse_args()
    return self_test() if args.self_test else run_step()


if __name__ == "__main__":
    sys.exit(main())
