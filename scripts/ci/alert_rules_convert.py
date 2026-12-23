#!/usr/bin/env python3
"""Prometheus alerting rules -> Grafana-managed rules for file provisioning (4-08 D-1).

ADR-0009 has Grafana alerting without Alertmanager, while 4-08 tests the rules
with promtool, which reads only Prometheus rule files. The rule files under
ops/observability/rules/alerting/ stay the single source; this script writes
the Grafana provisioning file from them. The shape follows Grafana 13's own
Prometheus conversion (/api/convert/prometheus/config/v1/rules: instant query,
`is_number || is_nan || is_inf` math, threshold > 0, noDataState OK,
missing_series_evals_to_resolve 1), with two deliberate differences:
- no query offset (Grafana's import queries 1 min in the past), so an alert
  fires at the moment promtool expects it;
- execErrState Error: a failing Prometheus query raises DatasourceError
  instead of reading as "all clear".

    python3 scripts/ci/alert_rules_convert.py           # rewrite the file
    python3 scripts/ci/alert_rules_convert.py --check   # fail if out of date
"""

from __future__ import annotations

import argparse
import json
import re
import sys
import uuid
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parents[2]
RULES_DIR = ROOT / "ops/observability/rules/alerting"
OUTPUT = ROOT / "ops/observability/grafana/provisioning/alerting/rules.json"
FOLDER = "metrilark"
DATASOURCE_UID = "prometheus"
UID_NAMESPACE = uuid.uuid5(uuid.NAMESPACE_URL, "https://metrilark.invalid/alert-rules")
# Grafana's scheduler ticks every 10 s; a group interval must be a multiple of it.
SCHEDULER_TICK_SECONDS = 10
# Instant query lookback, same as Prometheus' default staleness window.
LOOKBACK_SECONDS = 600
ALLOWED_RULE_KEYS = {"alert", "expr", "for", "keep_firing_for", "labels", "annotations"}
ALLOWED_GROUP_KEYS = {"name", "interval", "rules"}
DURATION_PART = re.compile(r"(\d+)(ms|s|m|h|d|w|y)")
DURATION_SECONDS = {"ms": 0.001, "s": 1, "m": 60, "h": 3600, "d": 86400, "w": 604800, "y": 31536000}
EXPR_DATASOURCE = {"type": "__expr__", "uid": "__expr__"}


class RuleError(ValueError):
    """A rule file uses something the conversion cannot carry over faithfully."""


def duration_seconds(text: str) -> float:
    parts = DURATION_PART.findall(text)
    if not text or "".join(n + u for n, u in parts) != text:
        raise RuleError(f"not a Prometheus duration: {text!r}")
    return sum(int(n) * DURATION_SECONDS[u] for n, u in parts)


def load_groups(rules_dir: Path) -> list[tuple[str, dict]]:
    groups = []
    for path in sorted(rules_dir.glob("*.yml")):
        document = yaml.safe_load(path.read_text(encoding="utf-8")) or {}
        if set(document) != {"groups"}:
            raise RuleError(f"{path.name}: only a top-level `groups` key is allowed")
        groups.extend((path.name, group) for group in document["groups"])
    return groups


def check_group(file_name: str, group: dict) -> None:
    where = f"{file_name}: group {group.get('name')!r}"
    extra = set(group) - ALLOWED_GROUP_KEYS
    if extra:
        raise RuleError(f"{where}: unsupported keys {sorted(extra)}")
    interval = group.get("interval")
    if interval is None or duration_seconds(interval) % SCHEDULER_TICK_SECONDS:
        raise RuleError(f"{where}: interval must be set and a multiple of {SCHEDULER_TICK_SECONDS}s")
    for rule in group.get("rules") or []:
        name = rule.get("alert")
        if not name:
            raise RuleError(f"{where}: recording rules belong to Prometheus, not to rules/alerting/")
        extra = set(rule) - ALLOWED_RULE_KEYS
        if extra:
            raise RuleError(f"{where}: rule {name}: unsupported keys {sorted(extra)}")
        for key in ("for", "keep_firing_for"):
            if key in rule:
                duration_seconds(rule[key])
        for text in (rule.get("annotations") or {}).values():
            # Grafana's $value is the condition's value, not Prometheus' sample value.
            if "$value" in text:
                raise RuleError(f"{where}: rule {name}: $value differs in Grafana, use $labels only")


def query_node(expr: str) -> dict:
    return {
        "refId": "query",
        "queryType": "prometheus",
        "relativeTimeRange": {"from": LOOKBACK_SECONDS, "to": 0},
        "datasourceUid": DATASOURCE_UID,
        "model": {
            "datasource": {"type": "prometheus", "uid": DATASOURCE_UID},
            "expr": expr,
            "instant": True,
            "range": False,
            "refId": "query",
        },
    }


def expression_nodes() -> list[dict]:
    # Every series the PromQL returns is an active alert, as in Prometheus.
    math = {
        "refId": "prometheus_math",
        "queryType": "math",
        "datasourceUid": "__expr__",
        "model": {
            "datasource": EXPR_DATASOURCE,
            "expression": "is_number($query) || is_nan($query) || is_inf($query)",
            "refId": "prometheus_math",
            "type": "math",
        },
    }
    threshold = {
        "refId": "threshold",
        "queryType": "threshold",
        "datasourceUid": "__expr__",
        "model": {
            "conditions": [{"evaluator": {"params": [0], "type": "gt"}}],
            "datasource": EXPR_DATASOURCE,
            "expression": "prometheus_math",
            "refId": "threshold",
            "type": "threshold",
        },
    }
    return [math, threshold]


def grafana_rule(group_name: str, rule: dict) -> dict:
    name = rule["alert"]
    return {
        "uid": str(uuid.uuid5(UID_NAMESPACE, f"{group_name}/{name}")),
        "title": name,
        "condition": "threshold",
        "data": [query_node(rule["expr"].strip()), *expression_nodes()],
        "noDataState": "OK",
        "execErrState": "Error",
        "for": rule.get("for", "0s"),
        "keepFiringFor": rule.get("keep_firing_for", "0s"),
        "missing_series_evals_to_resolve": 1,
        "labels": dict(rule.get("labels") or {}),
        "annotations": dict(rule.get("annotations") or {}),
        "isPaused": False,
    }


def provisioning(groups: list[tuple[str, dict]]) -> dict:
    names: set[str] = set()
    out = []
    for file_name, group in groups:
        check_group(file_name, group)
        if group["name"] in names:
            raise RuleError(f"{file_name}: group name {group['name']!r} is used twice")
        names.add(group["name"])
        out.append({
            "orgId": 1,
            "name": group["name"],
            "folder": FOLDER,
            "interval": group["interval"],
            "rules": [grafana_rule(group["name"], rule) for rule in group.get("rules") or []],
        })
    return {"apiVersion": 1, "groups": out}


def render(rules_dir: Path = RULES_DIR) -> str:
    return json.dumps(provisioning(load_groups(rules_dir)), indent=2, sort_keys=True, ensure_ascii=False) + "\n"


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--check", action="store_true", help="fail if the provisioning file is out of date")
    args = parser.parse_args()
    try:
        text = render()
    except RuleError as error:
        print(f"alert-rules convert: {error}", file=sys.stderr)
        return 1
    current = OUTPUT.read_text(encoding="utf-8") if OUTPUT.exists() else ""
    if args.check:
        if current != text:
            print(f"alert-rules convert: {OUTPUT.relative_to(ROOT)} is out of date; "
                  "run python3 scripts/ci/alert_rules_convert.py", file=sys.stderr)
            return 1
        return 0
    OUTPUT.write_text(text, encoding="utf-8")
    return 0


if __name__ == "__main__":
    sys.exit(main())
