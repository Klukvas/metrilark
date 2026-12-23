#!/usr/bin/env python3
"""CI step alert-runbooks (4-08 D-2, D-7): rules, the alert list and the runbooks agree.

Source of the list: docs/operations/README.md.
- The alert tables (first column «Id») give the id of every alert; the id is
  the `alert:` name of its rule.
- «Алерт → runbook» gives, per id, the runbook files (`file` or `file#anchor`).
- The runbooks list (columns «Runbook | Файл | … | Статус») gives the file
  `docs/operations/runbooks/<файл>.md` and, in «Статус», the owner ticket.

Checks:
 a. rule names and alert ids are the same set, each once;
 b. a rule with severity page or stop has `runbook_url` =
    docs/operations/runbooks/<файл>.md[#anchor], one of the runbooks the table
    names for its id, an existing file and an existing heading anchor;
 c. every runbook owned by 4-07 or 4-08 exists and has the sections
    «Признаки», «Проверить», «Действия», «Когда эскалировать».

Runs in the alert-metrics step of scripts/ci/steps.sh, check and self-test.
There is no allowlist of unwritten runbooks.

    python3 scripts/ci/alert_runbooks.py              # the check
    python3 scripts/ci/alert_runbooks.py --self-test  # mutations on a sample, no Docker
"""

from __future__ import annotations

import argparse
import re
import sys
from dataclasses import dataclass, field
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parents[2]
README = ROOT / "docs/operations/README.md"
RULES_ROOT = ROOT / "ops/observability/rules"
RUNBOOK_DIR = "docs/operations/runbooks"
PAGING_SEVERITIES = {"page", "stop"}
OWNERS_WITH_FILES = {"4-07", "4-08"}
REQUIRED_SECTIONS = ("Признаки", "Проверить", "Действия", "Когда эскалировать")
ALERT_ID = re.compile(r"^[a-z][a-z0-9_]*$")
CELL_SPLIT = re.compile(r"(?<!\\)\|")
BACKTICKED = re.compile(r"`([^`]+)`")
RUNBOOK_REF = re.compile(r"^([a-z0-9][a-z0-9-]*)(?:#(\S+))?$")


@dataclass
class Readme:
    alert_ids: list[str] = field(default_factory=list)
    runbook_refs: dict[str, list[tuple[str, str | None]]] = field(default_factory=dict)  # id -> (file, anchor)
    runbooks: dict[str, str] = field(default_factory=dict)  # file slug -> status cell
    errors: list[str] = field(default_factory=list)


def table_rows(lines: list[str], header_start: str) -> list[list[str]]:
    """Cells of the rows under every table whose header line starts with header_start."""
    rows: list[list[str]] = []
    inside = False
    for line in lines:
        if line.startswith(header_start):
            inside = True
        elif inside and line.startswith("|"):
            cells = [c.strip() for c in CELL_SPLIT.split(line.strip())[1:-1]]
            if cells and not set(cells[0]) <= {"-", " "}:
                rows.append(cells)
        else:
            inside = False
    return rows


def parse_readme(text: str) -> Readme:
    lines = text.split("\n")
    result = Readme()
    for cells in table_rows(lines, "| Id | Алерт |"):
        result.alert_ids += BACKTICKED.findall(cells[0])
    for cells in table_rows(lines, "| Алерт (тяжесть) | Id |"):
        refs = []
        for ref in BACKTICKED.findall(cells[2]):
            match = RUNBOOK_REF.match(ref)
            if match:
                refs.append((match.group(1), match.group(2)))
            else:
                result.errors.append(f"README: runbook reference `{ref}` is not `file` or `file#anchor`")
        for alert_id in BACKTICKED.findall(cells[1]):
            result.runbook_refs.setdefault(alert_id, []).extend(refs)
    for cells in table_rows(lines, "| Runbook | Файл |"):
        slug = BACKTICKED.findall(cells[1])
        if len(slug) != 1:
            result.errors.append(f"README: runbook {cells[0]!r} needs exactly one `file` in the «Файл» column")
        else:
            result.runbooks[slug[0]] = cells[-1]
    return result


def duplicates(values: list[str]) -> list[str]:
    return sorted({v for v in values if values.count(v) > 1})


def heading_slug(heading: str) -> str:
    """GitHub anchor of a heading."""
    text = re.sub(r"[^\w\s-]", "", heading.strip().lower())
    return re.sub(r"\s", "-", text)


def headings(markdown: str) -> list[tuple[int, str]]:
    found, in_fence = [], False
    for line in markdown.split("\n"):
        if line.startswith("```"):
            in_fence = not in_fence
        elif not in_fence:
            match = re.match(r"^(#{1,6})\s+(.*?)\s*#*$", line)
            if match:
                found.append((len(match.group(1)), match.group(2)))
    return found


def owner_of(status: str) -> str | None:
    match = re.search(r"\((\d-\d+)\b", status)
    return match.group(1) if match else None


def rules_by_name(documents: dict[str, dict]) -> tuple[dict[str, dict], list[str]]:
    rules: dict[str, dict] = {}
    names: list[str] = []
    for document in documents.values():
        for group in document.get("groups") or []:
            for rule in group.get("rules") or []:
                if "alert" in rule:
                    names.append(rule["alert"])
                    rules.setdefault(rule["alert"], rule)
    return rules, names


def id_errors(readme: Readme, rule_names: list[str]) -> list[str]:
    errors = [f"README: alert id {i} is listed twice" for i in duplicates(readme.alert_ids)]
    errors += [f"rules: alert name {n} is used twice" for n in duplicates(rule_names)]
    errors += [f"README: id {i} is not snake_case" for i in readme.alert_ids if not ALERT_ID.match(i)]
    errors += [f"rule {n}: no alert with this id in docs/operations/README.md" for n in sorted(set(rule_names) - set(readme.alert_ids))]
    errors += [f"alert {i}: no rule with this name" for i in sorted(set(readme.alert_ids) - set(rule_names))]
    return errors


def table_errors(readme: Readme) -> list[str]:
    errors = []
    for alert_id, refs in readme.runbook_refs.items():
        if alert_id not in readme.alert_ids:
            errors.append(f"«Алерт → runbook»: id {alert_id} is not in the alert tables")
        errors += [
            f"«Алерт → runbook»: {alert_id}: file {slug} is not in the runbooks list"
            for slug, _ in refs if slug not in readme.runbooks
        ]
    return errors


def runbook_url_errors(name: str, rule: dict, readme: Readme, files: dict[str, str]) -> list[str]:
    url = (rule.get("annotations") or {}).get("runbook_url", "")
    match = re.fullmatch(re.escape(RUNBOOK_DIR) + r"/([a-z0-9-]+)\.md(?:#(\S+))?", url)
    if not match:
        return [f"rule {name}: severity {rule['labels']['severity']} needs runbook_url {RUNBOOK_DIR}/<файл>.md[#anchor], got {url!r}"]
    slug, anchor = match.groups()
    allowed = readme.runbook_refs.get(name, [])
    if (slug, anchor) not in allowed and (slug, None) not in allowed:
        return [f"rule {name}: runbook_url {url} is not among the runbooks «Алерт → runbook» names for it: {allowed}"]
    return anchor_errors(f"rule {name}", slug, anchor, files)


def anchor_errors(who: str, slug: str, anchor: str | None, files: dict[str, str]) -> list[str]:
    text = files.get(slug)
    if text is None:
        return [f"{who}: {RUNBOOK_DIR}/{slug}.md does not exist"]
    if anchor and anchor not in {heading_slug(title) for _, title in headings(text)}:
        return [f"{who}: {RUNBOOK_DIR}/{slug}.md has no heading with anchor #{anchor}"]
    return []


def paging_errors(rules: dict[str, dict], readme: Readme, files: dict[str, str]) -> list[str]:
    errors = []
    for name, rule in sorted(rules.items()):
        if (rule.get("labels") or {}).get("severity") in PAGING_SEVERITIES:
            errors += runbook_url_errors(name, rule, readme, files)
    return errors


def runbook_file_errors(readme: Readme, files: dict[str, str]) -> list[str]:
    errors = []
    for slug, status in sorted(readme.runbooks.items()):
        if owner_of(status) not in OWNERS_WITH_FILES:
            continue
        text = files.get(slug)
        if text is None:
            errors.append(f"runbook {slug}: {RUNBOOK_DIR}/{slug}.md does not exist")
            continue
        titles = {title for level, title in headings(text) if level == 2}
        errors += [f"runbook {slug}: section «{s}» is missing" for s in REQUIRED_SECTIONS if s not in titles]
    for slug, refs in readme.runbook_refs.items():
        for ref_slug, anchor in refs:
            if anchor and ref_slug in files:
                errors += anchor_errors(f"«Алерт → runbook» {slug}", ref_slug, anchor, files)
    return errors


def all_errors(readme_text: str, documents: dict[str, dict], files: dict[str, str]) -> list[str]:
    readme = parse_readme(readme_text)
    rules, names = rules_by_name(documents)
    return (
        readme.errors + id_errors(readme, names) + table_errors(readme)
        + paging_errors(rules, readme, files) + runbook_file_errors(readme, files)
    )


def load_documents() -> dict[str, dict]:
    documents = {}
    for path in sorted((RULES_ROOT / "alerting").glob("*.yml")):
        documents[path.name] = yaml.safe_load(path.read_text(encoding="utf-8"))
    return documents


def load_runbook_files() -> dict[str, str]:
    directory = ROOT / RUNBOOK_DIR
    return {p.stem: p.read_text(encoding="utf-8") for p in sorted(directory.glob("*.md"))} if directory.is_dir() else {}


def run_check() -> int:
    errors = all_errors(README.read_text(encoding="utf-8"), load_documents(), load_runbook_files())
    for error in errors:
        print(f"alert-runbooks: {error}", file=sys.stderr)
    if not errors:
        print("alert-runbooks: rules, alert list and runbooks agree")
    return 1 if errors else 0


SAMPLE_README = """\
| Id | Алерт | Условие | Тяжесть | Источник |
| --- | --- | --- | --- | --- |
| `flush_stale` | Сброс | старше 180 с | алерт | x |
| `store_down` | Хранилище | недоступно | пейджинг | x |
| `lag_alert` (алерт), `lag_page` (пейджинг) | Лаг | см. условие | см. условие | x |

| Алерт (тяжесть) | Id | Runbook (`файл` или `файл#якорь`) |
| --- | --- | --- |
| Хранилище (пейджинг) | `store_down` | `store-recovery#что-делать` |
| Лаг (пейджинг) | `lag_page` | `store-recovery`; `lag-recovery` |

| Runbook | Файл | Триггер | Статус |
| --- | --- | --- | --- |
| Восстановление хранилища | `store-recovery` | сбой | TBD (4-08; ADR-0008) |
| Лаг | `lag-recovery` | лаг \\| пауза | TBD (4-07) |
| Старый | `legacy` | давно | done (3-13) |
"""
SECTIONS = "## Признаки\nx\n## Проверить\nx\n## Действия\n### Что делать\nx\n## Когда эскалировать\nx\n"
SAMPLE_FILES = {"store-recovery": SECTIONS, "lag-recovery": SECTIONS}


def sample_documents() -> dict[str, dict]:
    def rule(name: str, severity: str, url: str | None) -> dict:
        annotations = {"runbook_url": url} if url else {}
        return {"alert": name, "expr": "up == 0", "labels": {"severity": severity}, "annotations": annotations}

    base = f"{RUNBOOK_DIR}/"
    return {"s.yml": {"groups": [{"name": "g", "rules": [
        rule("flush_stale", "alert", None),
        rule("store_down", "page", base + "store-recovery.md#что-делать"),
        rule("lag_alert", "alert", None),
        rule("lag_page", "page", base + "lag-recovery.md"),
    ]}]}}


def mutated_rules(change) -> dict[str, dict]:
    documents = sample_documents()
    change(documents["s.yml"]["groups"][0]["rules"])
    return documents


def replaced(old: str, new: str) -> str:
    assert old in SAMPLE_README, old
    return SAMPLE_README.replace(old, new, 1)


def without_file(name: str) -> dict[str, str]:
    return {k: v for k, v in SAMPLE_FILES.items() if k != name}


def mutation_cases() -> dict[str, list[str]]:
    docs, files, text = sample_documents(), SAMPLE_FILES, SAMPLE_README
    return {
        "extra rule without an alert id": all_errors(text, mutated_rules(lambda r: r.append(dict(r[0], alert="extra_rule"))), files),
        "alert id without a rule": all_errors(text, mutated_rules(lambda r: r.pop(0)), files),
        "rule name used twice": all_errors(text, mutated_rules(lambda r: r.append(dict(r[0]))), files),
        "alert id listed twice": all_errors(replaced("| `store_down` | Хранилище", "| `flush_stale` | Хранилище"), docs, files),
        "id not snake_case": all_errors(replaced("`store_down` | Хранилище", "`StoreDown` | Хранилище"), docs, files),
        "paging rule without runbook_url": all_errors(text, mutated_rules(lambda r: r[3]["annotations"].clear()), files),
        "runbook_url outside runbooks directory": all_errors(text, mutated_rules(lambda r: r[3]["annotations"].update(runbook_url="docs/x.md")), files),
        "runbook_url to a runbook the table does not name": all_errors(text, mutated_rules(lambda r: r[1]["annotations"].update(runbook_url=f"{RUNBOOK_DIR}/lag-recovery.md")), files),
        "broken anchor": all_errors(text, mutated_rules(lambda r: r[1]["annotations"].update(runbook_url=f"{RUNBOOK_DIR}/store-recovery.md#нет-такого")), files),
        "anchor in the table missing from the file": all_errors(replaced("`store-recovery#что-делать`", "`store-recovery#нет-такого`"), docs, files),
        "runbook file missing": all_errors(text, docs, without_file("store-recovery")),
        "runbook without a section": all_errors(text, docs, {**files, "lag-recovery": SECTIONS.replace("## Когда эскалировать", "## Иное")}),
        "section demoted to level 3": all_errors(text, docs, {**files, "lag-recovery": SECTIONS.replace("## Проверить", "### Проверить")}),
        "table names an unknown id": all_errors(replaced("| `store_down` | `store-recovery#", "| `ghost` | `store-recovery#"), docs, files),
        "table names a file outside the list": all_errors(replaced("`lag-recovery` |", "`nope` |"), docs, files),
        "runbook row without a file": all_errors(replaced("| `lag-recovery` | лаг", "| lag | лаг"), docs, files),
    }


def self_test() -> int:
    failures = []
    clean = all_errors(SAMPLE_README, sample_documents(), SAMPLE_FILES)
    if clean:
        failures.append(f"clean sample rejected: {clean}")
    cases = mutation_cases()
    failures += [f"mutation not caught: {label}" for label, errors in cases.items() if not errors]
    for failure in failures:
        print(f"alert-runbooks self-test: {failure}", file=sys.stderr)
    print(f"alert-runbooks self-test: {len(cases) - sum(1 for f in failures if f.startswith('mutation'))}/{len(cases)} mutations caught")
    return 1 if failures else 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--self-test", action="store_true")
    args = parser.parse_args()
    return self_test() if args.self_test else run_check()


if __name__ == "__main__":
    sys.exit(main())
