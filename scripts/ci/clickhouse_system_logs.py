#!/usr/bin/env python3
"""Every ClickHouse system log table is switched off or has a bounded retention.

`config/clickhouse/server.xml` is mounted by dev, the stand and the deployed
nodes alike. The 26.8 image enables a dozen system log tables; those without a
TTL grow until the disk is full (`metric_log` alone by 0.1-0.5 GB a day).
Rules for the top-level `*_log` sections of that file:

* a section is known (KNOWN_LOGS: the sections of the image's own config.xml
  plus tables its code creates without one). A new name is a decision: add it
  to KNOWN_LOGS, and to CREATED_BY_IMAGE if the image creates its table;
* it is either `remove="1"` or carries `<ttl>event_date + INTERVAL n DAY
  DELETE</ttl>` with n <= MAX_TTL_DAYS, `<partition_by>toDate(event_date)`
  and `ttl_only_drop_parts=1` (a monthly partition would drop only after the
  whole month expired);
* every table the image creates has such a section: leaving it out keeps the
  image's default, which for most of them has no TTL.

The ClickHouse documentation does not list these names in one place; the list
was taken from the pinned image (`/etc/clickhouse-server/config.xml` and
`system.tables` after `SYSTEM FLUSH LOGS`). Offline: no ClickHouse needed.
"""
from __future__ import annotations

import re
import sys
import xml.etree.ElementTree as ElementTree
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SERVER = ROOT / "config" / "clickhouse" / "server.xml"

MAX_TTL_DAYS = 30

# Sections of the image's config.xml, commented ones too.
KNOWN_LOGS = frozenset({
    "aggregated_zookeeper_log", "asynchronous_insert_log", "asynchronous_metric_log",
    "background_schedule_pool_log", "backup_log", "blob_storage_log", "crash_log",
    "delta_lake_metadata_log", "error_log", "iceberg_metadata_log",
    "instrumentation_trace_log", "metric_log", "opentelemetry_span_log", "part_log",
    "processors_profile_log", "query_log", "query_metric_log", "query_thread_log",
    "query_views_log", "s3queue_log", "session_log", "text_log", "trace_log",
    "zookeeper_connection_log", "zookeeper_log",
})

# Tables the image creates with the product configuration when the section is
# left out (system.tables after SYSTEM FLUSH LOGS). user_query_log is a view
# over query_log without storage of its own.
CREATED_BY_IMAGE = frozenset({
    "aggregated_zookeeper_log", "asynchronous_insert_log", "asynchronous_metric_log",
    "background_schedule_pool_log", "backup_log", "blob_storage_log", "crash_log",
    "delta_lake_metadata_log", "error_log", "iceberg_metadata_log", "metric_log",
    "part_log", "processors_profile_log", "query_log", "query_metric_log",
    "query_views_log", "s3queue_log", "trace_log", "zookeeper_connection_log",
})

# Other files the server merges over server.xml (config.d mounts of the deploy,
# the stand and the test stands). A log section in any of them would win
# unchecked, so none may carry one. Globs are relative to the repository root;
# infra/sizes arrives with another branch and is read where it exists.
OVERLAY_GLOBS = (
    "infra/templates/main/clickhouse/config.d/*",
    "deploy/local-staging/*.xml",
    "deploy/local-staging/*.yaml",
    "deploy/local-staging/*.yml",
    "infra/sizes/*/clickhouse/config.d/*",
    "tests/e2e-golden/clickhouse-ttl.xml",
    "crates/worker/tests/deletion_e2e_live/clickhouse_fast_parts.xml",
)
LOG_ELEMENT = re.compile(r"<\s*[A-Za-z_]+_log[\s/>]")

# The server reads `.yaml`/`.yml` files from the same directories. No YAML
# parser is available to this check (standard library only), so a YAML overlay
# is refused on any mention of a log section or a substitution attribute, in any
# quoting (`'@incl'`, `"metric_log"`), and on any backslash escape that could
# spell such a name without writing it.
YAML_SUFFIXES = (".yaml", ".yml")
YAML_FORBIDDEN_TEXT = re.compile(r"_log\b|\b(?:incl|from_env|from_zk|include_from)\b|\\", re.IGNORECASE)

# Attributes that make the server take a value from elsewhere than this text.
SUBSTITUTION_ATTRIBUTES = ("incl", "from_env", "from_zk")
SUBSTITUTION_TEXT = re.compile(r"\b(?:incl|from_env|from_zk)\s*=|<\s*include_from[\s/>]", re.IGNORECASE)

TTL_FORM = re.compile(r"event_date \+ INTERVAL (\d+) DAY DELETE")


def check_section(section: ElementTree.Element) -> list[str]:
    name = section.tag
    problems: list[str] = []
    for element in section.iter():
        for attribute in SUBSTITUTION_ATTRIBUTES:
            if attribute in element.attrib:
                problems.append(f"{name}: {attribute}= on <{element.tag}> is refused: the value must be readable here")
    if section.get("remove") == "1":
        return problems
    for tag in sorted({child.tag for child in section if [c.tag for c in section].count(child.tag) > 1}):
        problems.append(f"{name}: <{tag}> appears more than once")
    ttl = (section.findtext("ttl") or "").strip()
    match = TTL_FORM.fullmatch(ttl)
    if match is None:
        problems.append(f"{name}: neither remove=\"1\" nor <ttl>event_date + INTERVAL n DAY DELETE</ttl> (got {ttl!r})")
    elif not 0 < int(match.group(1)) <= MAX_TTL_DAYS:
        problems.append(f"{name}: TTL of {match.group(1)} days is outside 1..{MAX_TTL_DAYS}")
    if (section.findtext("partition_by") or "").strip() != "toDate(event_date)":
        problems.append(f"{name}: <partition_by> must be toDate(event_date), or whole parts never drop")
    # Any other setting could stop TTL from running (merge_with_ttl_timeout,
    # max_number_of_merges_with_ttl_in_pool=0, ...), so this is the whole list.
    # findtext reads only the text before a first child element, so the whole text is joined and a child
    # (`ttl_only_drop_parts=1<x/>, merge_with_ttl_timeout=1`) is refused outright.
    settings_element = section.find("settings")
    settings_text = "".join(settings_element.itertext()) if settings_element is not None else ""
    settings = [part.strip().lower() for part in settings_text.split(",")]
    if settings != ["ttl_only_drop_parts=1"] or (settings_element is not None and len(settings_element) > 0):
        problems.append(f"{name}: <settings> must be exactly ttl_only_drop_parts=1 and nothing else")
    for tag in ("engine", "include_from"):
        if section.find(tag) is not None:
            problems.append(f"{name}: <{tag}> is refused: retention is set by <ttl> alone")
    return problems


def check_text(text: str) -> list[str]:
    root = ElementTree.fromstring(text)
    tags = [child.tag for child in root]
    problems = [
        f"{tag}: appears {tags.count(tag)} times at the root; the server may use either copy"
        for tag in sorted({tag for tag in tags if tags.count(tag) > 1})
    ]
    if root.find("include_from") is not None:
        problems.append("include_from: refused, an included file is not checked here")
    sections = {child.tag: child for child in root if child.tag.endswith("_log")}
    problems += [
        f"{name}: unknown system log section; classify it in KNOWN_LOGS (and CREATED_BY_IMAGE)"
        for name in sorted(set(sections) - KNOWN_LOGS)
    ]
    problems += [
        f"{name}: the image creates this table and server.xml has no section for it"
        for name in sorted(CREATED_BY_IMAGE - set(sections))
    ]
    for name in sorted(set(sections) & KNOWN_LOGS):
        problems += check_section(sections[name])
    return problems


def check_overlays(root: Path) -> list[str]:
    problems = []
    for pattern in OVERLAY_GLOBS:
        for path in sorted(root.glob(pattern)):
            if not path.is_file():
                continue
            text = path.read_text()
            if path.suffix.lower() in YAML_SUFFIXES:
                if YAML_FORBIDDEN_TEXT.search(text):
                    problems.append(
                        f"{path.relative_to(root)}: a YAML overlay may not mention a *_log section, "
                        "incl, from_env, from_zk, include_from or a backslash escape (it is not parsed here)"
                    )
                continue
            if LOG_ELEMENT.search(text):
                problems.append(f"{path.relative_to(root)}: a *_log section here would override server.xml unchecked")
            if SUBSTITUTION_TEXT.search(text):
                problems.append(f"{path.relative_to(root)}: incl=, from_env=, from_zk= and include_from are refused in overlays")
    return problems


def main() -> int:
    problems = check_text(SERVER.read_text()) + check_overlays(ROOT)
    for problem in problems:
        print(f"clickhouse-system-logs: {problem}", file=sys.stderr)
    if problems:
        return 1
    print(f"clickhouse-system-logs: {len(CREATED_BY_IMAGE)} tables off or bounded PASS")
    return 0


if __name__ == "__main__":
    sys.exit(main())
