"""Canary «Данные» for ClickHouse raw, staging raw and quarantine (gate 3-08 M1).

privacy.md: the `sdk` parameter, the URL query and fragment, userinfo, the
referrer path and dropped properties never reach the journal, raw or
quarantine. The journal part runs in privacy_canary.check_ingest; this module
carries the same canary events on into ClickHouse.

* The real `worker` binary (the plain build a deployment runs) is started on
  the ingest fixture's own journal pair and control plane, with compose
  ClickHouse under its own `worker` role and a stream of its own. It processes
  whatever the canary sent through Caddy and ingest.
* Production events land in events_raw, the diagnostic event in
  events_raw_staging. Real ingest output always maps, so one journal twin of a
  canary row is made unmappable: its cleaned payload is copied as is, except
  `config_version` one past UInt32. The worker stores that payload in
  quarantine — the same bytes ingest left, nothing else.
* Positive controls keep the check from going vacuous again: each table must
  hold exactly its canary event ids, and the leak search must find the
  retained control property in every one of those rows.

Searches pass needles reversed, as in privacy_canary.py, so a search never
plants a raw value in the logs it is about to read.
"""
from __future__ import annotations

import importlib.util
import os
import re
import sys
import uuid
from contextlib import contextmanager
from dataclasses import dataclass
from pathlib import Path
from types import ModuleType
from typing import Any, Callable, Iterator

# Real worker: startup, the 2 s cycle, flush and the synchronous barrier.
ARRIVAL_SECONDS = 120
# One past UInt32: the mapping refuses it (ConfigVersionRange) while the
# payload still decodes, which is what lets the worker write a quarantine row.
UNMAPPABLE_CONFIG_VERSION = 2**32
# Lines of a worker that stopped on its own shown in the CI log.
EXIT_TAIL_LINES = 20
EVENT_ID = re.compile(r"[A-Za-z0-9._-]{16,64}")
# The whole row as text, literal and percent-decoded, like decoded_text().
ROW_MATCHES = ("(position(toString(tuple(*)), reverse({r:String})) > 0 "
               "OR position(decodeURLComponent(toString(tuple(*))), reverse({r:String})) > 0)")
TWIN_SQL = """
INSERT INTO journal.event (accepted_at, organization_id, project_id, environment_id, env_kind, source_class,
  bill_class, event_id, generation, analytic_date, tariff_rules_version, schema_version, cleaner_version,
  payload_format, batch_index, record_bytes, late, clock_skew, has_business_key, payload)
SELECT original.accepted_at, original.organization_id, original.project_id, original.environment_id,
  original.env_kind, original.source_class, original.bill_class, '{twin}', original.generation,
  original.analytic_date, original.tariff_rules_version, original.schema_version, original.cleaner_version,
  original.payload_format, original.batch_index, octet_length(twin.payload) + 120, original.late,
  original.clock_skew, original.has_business_key, twin.payload
FROM journal.event original
CROSS JOIN LATERAL (SELECT convert_to(jsonb_set(convert_from(original.payload, 'UTF8')::jsonb,
  '{{config_version}}', '{version}'::jsonb)::text, 'UTF8') AS payload) twin
WHERE original.event_id = reverse('{reversed_source}')
RETURNING event_id
"""

Query = Callable[..., str]


def sibling(name: str) -> ModuleType:
    if name in sys.modules:
        return sys.modules[name]
    spec = importlib.util.spec_from_file_location(name, Path(__file__).with_name(f"{name}.py"))
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


@dataclass(frozen=True)
class Lanes:
    """Canary event ids each ClickHouse table must hold, and nothing else."""

    events_raw: tuple[str, ...]
    events_raw_staging: tuple[str, ...]
    quarantine: tuple[str, ...]

    def expected(self) -> dict[str, frozenset[str]]:
        return {"events_raw": frozenset(self.events_raw),
                "events_raw_staging": frozenset(self.events_raw_staging),
                "quarantine": frozenset(self.quarantine)}

    def all_ids(self) -> tuple[str, ...]:
        return self.events_raw + self.events_raw_staging + self.quarantine


def checked_id(event_id: str) -> str:
    if not EVENT_ID.fullmatch(event_id):
        raise ValueError("privacy-canary: canary event ids are generated, never free text")
    return event_id


def id_array(event_ids: tuple[str, ...] | frozenset[str]) -> str:
    return "[" + ",".join(f"'{checked_id(event_id)}'" for event_id in sorted(event_ids)) + "]"


def worker_environment(fixture: Any, stream: str, standby_port: int) -> dict[str, str]:
    """Deployment logins of `worker` on the fixture's databases (config/default.toml roles)."""
    password = os.environ.get("METRILARK_DEV_CLICKHOUSE_WORKER_PASSWORD", "")
    if not password:
        raise RuntimeError("privacy-canary: METRILARK_DEV_CLICKHOUSE_WORKER_PASSWORD is required for the worker role")
    journal = sibling("journal_e3").DATABASE
    control = sibling("ingest_real_path").DATABASE
    sections = {
        "JOURNAL_WORKER_DB": (fixture.nodes.port, "worker_reader", journal),
        "JOURNAL_LEDGER_DB": (fixture.nodes.port, "ledger_journal", journal),
        "JOURNAL_MAINT_DB": (fixture.nodes.port, "journal_maint", journal),
        "JOURNAL_MAINT_STANDBY_DB": (standby_port, "journal_maint", journal),
        "CONTROL_DB": (fixture.cluster.port, "cp_janitor", control),
        "COLLECTOR_DB": (fixture.cluster.port, "cp_collector", control),
        "LEDGER_DB": (fixture.cluster.port, "ledger_writer", control),
        # 4-06 S21: the deletion runner's login; never the default 5432, which
        # on a developer machine can be somebody else's server.
        "DELETION_RUNNER_DB": (fixture.cluster.port, "cp_deletion_runner", control),
    }
    env = {f"METRILARK__{section}__{key}": value
           for section, (port, user, database) in sections.items()
           for key, value in {"HOST": "127.0.0.1", "PORT": str(port), "USER": user,
                              "DATABASE": database, "PASSWORD": "unused-trust"}.items()}
    return {**env, "METRILARK__CLICKHOUSE__USER": "worker", "METRILARK__CLICKHOUSE__PASSWORD": password,
            "METRILARK__PROCESSING__STREAM": stream, "METRILARK__WORKER__OPS_LISTEN_ADDR": "127.0.0.1:0",
            # The http buckets below are accepted only in an explicit
            # development or test environment; unset ENV refuses them.
            "METRILARK__ENV": "test",
            # 4-06 S20: the janitor's exports client is built at start and
            # reached only in the nightly window; this bucket never answers.
            "METRILARK__EXPORTS__ENDPOINT": "http://127.0.0.1:1", "METRILARK__EXPORTS__BUCKET": "exports",
            "METRILARK__EXPORTS__REGION": "garage", "METRILARK__EXPORTS__ACCESS_KEY_ID__VALUE": "unused-fixture",
            "METRILARK__EXPORTS__SECRET_ACCESS_KEY__VALUE": "unused-fixture",
            # 4-06 S21: the runner builds its lifecycle/ copy client at start;
            # with no deletion request it never writes, and this bucket never answers.
            "METRILARK__LIFECYCLE_COPY__ENDPOINT": "http://127.0.0.1:1",
            "METRILARK__LIFECYCLE_COPY__BUCKET": "evidence", "METRILARK__LIFECYCLE_COPY__REGION": "garage",
            "METRILARK__LIFECYCLE_COPY__ACCESS_KEY_ID__VALUE": "unused-fixture",
            "METRILARK__LIFECYCLE_COPY__SECRET_ACCESS_KEY__VALUE": "unused-fixture"}


def standby_port(nodes: Any) -> int:
    published = sibling("journal_e3").docker("port", nodes.standby, "5432").stdout.strip().splitlines()
    if not published:
        raise RuntimeError("privacy-canary: the journal standby publishes no loopback port")
    return int(published[0].rsplit(":", 1)[1])


def plant_quarantine_twin(nodes: Any, source_event_id: str) -> str:
    """A journal copy of a real canary row that the worker must quarantine."""
    twin = checked_id(f"privacy-quarantine-{uuid.uuid4().hex}")
    created = nodes.psql(TWIN_SQL.format(twin=twin, version=UNMAPPABLE_CONFIG_VERSION,
                                         reversed_source=checked_id(source_event_id)[::-1]))
    if created != twin:
        raise RuntimeError("privacy-canary: the quarantine twin needs exactly one real canary journal row")
    return twin


def early_exit_report(returncode: int | None, lines: list[str], *, output_is_clean: bool) -> list[str]:
    """What the CI log shows of a worker that stopped before the cycle ended:
    its exit code, and the tail of its output only once the leak search over
    that output found nothing."""
    if returncode is None:
        return []
    report = [f"worker exited with code {returncode} before the canary cycle ended"]
    if output_is_clean:
        report += [f"  worker| {line.rstrip()}" for line in lines[-EXIT_TAIL_LINES:]]
    else:
        report.append("  worker output withheld: the leak search found raw classes in it")
    return report


@contextmanager
def worker_cycle(fixture: Any) -> Iterator[Any]:
    """The real worker on the fixture; stopped (SIGTERM, then SIGKILL) on exit."""
    env = worker_environment(fixture, f"privacy-canary-{uuid.uuid4().hex}", standby_port(fixture.nodes))
    process = sibling("caddy_support").RealProcess("worker", env)
    try:
        yield process
    finally:
        process.stop()


def arrived(query: Query, table: str, event_ids: tuple[str, ...]) -> frozenset[str]:
    found = query(f"SELECT DISTINCT event_id FROM {table} WHERE has({{ids:Array(String)}}, event_id)",
                  {"ids": id_array(event_ids)})
    return frozenset(line for line in found.split("\n") if line)


def matching_ids(query: Query, table: str, reversed_needle: str,
                 event_ids: frozenset[str] | None = None) -> int:
    """Distinct rows whose text holds the needle; the whole table when no ids are given."""
    scope, params = "", {"r": reversed_needle}
    if event_ids is not None:
        scope, params = " AND has({ids:Array(String)}, event_id)", {**params, "ids": id_array(event_ids)}
    return int(query(f"SELECT uniqExact(event_id) FROM {table} WHERE {ROW_MATCHES}{scope}", params) or "0")


def lanes_complete(query: Query, lanes: Lanes) -> bool:
    return all(expected <= arrived(query, table, lanes.all_ids()) for table, expected in lanes.expected().items())


def check_raw_and_quarantine(results: Any, query: Query, lanes: Lanes, reversed_needles: dict[str, str],
                             control: str, *, alive: Callable[[], bool], seconds: float = ARRIVAL_SECONDS) -> None:
    """Every table proves arrival and a working search before its absence result counts."""
    print("ClickHouse raw, staging raw and quarantine (real worker cycle)")
    wait_for = sibling("caddy_support").wait_for
    wait_for(lambda: not alive() or lanes_complete(query, lanes), seconds)
    results.check(alive(), "worker: still running after the canary cycle")
    for table, expected in lanes.expected().items():
        results.check(bool(expected) and arrived(query, table, lanes.all_ids()) == expected,
                      f"{table}: exactly its canary rows arrived (positive control)")
        results.check(bool(expected) and matching_ids(query, table, control[::-1], expected) == len(expected),
                      f"{table}: retained control found in every canary row, the search works")
        hits = [label for label, reverse in reversed_needles.items() if matching_ids(query, table, reverse)]
        results.check(not hits, f"{table}: raw classes absent ({', '.join(hits) if hits else 'none'})")
