"""The 5-03 scenario file (scenarios.json): schema and validation. Pure, tested offline."""
from __future__ import annotations

import json
import re
import signal
from collections.abc import Mapping
from pathlib import Path
from typing import Any

SCHEMA = "metrilark.chaos.scenarios.v1"
# How a fault is done, and what it may target. Containers are compose services of
# the stand; processes are host roles of stack.env that the stand starts itself.
TARGETS = {
    "kill_process": frozenset({"WORKER", "INGEST"}),
    "pause_container": frozenset({"clickhouse", "journal-pg", "journal-pg-standby", "control-pg", "garage"}),
    "restart_container": frozenset({"caddy"}),
    # control-pg paused, then the ingest process killed and started again inside the pause:
    # a process that never read the control plane (ADR-0001 §13 cold start).
    "pause_container_cold_restart": frozenset({"control-pg"}),
}
COLD_PROCESSES = frozenset({"INGEST"})
SIGNALS = frozenset({"SIGKILL", "SIGTERM"})
# direct and caddy send browser events by public ID; backend sends trusted_server events with a
# backend key used all along; backend_cold uses a second key only from the moment the fault holds.
PATHS = frozenset({"direct", "caddy", "backend", "backend_cold"})
KEY_PATHS = frozenset({"backend", "backend_cold"})
STORES = frozenset({"journal", "clickhouse"})
PROBES = frozenset({"ingest", "worker"})
DURING = frozenset({"ready", "not_ready", "observe"})
ANCHORS = frozenset({"undo", "fault_start"})
WINDOW_STARTS = frozenset({"fault_applied", "midway_done"})
OUTCOME = re.compile(r"[1-5][0-9][0-9]|timeout|connection_error")
BASES = frozenset({"из документа", "из кода", "выбрано для теста"})
# The base seconds of the Retry-After classes (docs/adr/0002-event-time-and-dedup.md:229-230,
# crates/ingestion/src/retry.rs:14-31); the verdict turns each into its inclusive range.
RETRY_CLASSES = frozenset({1, 5, 15})
REF = re.compile(r"[A-Za-z0-9_./-]+:[1-9][0-9]*")
# A light, fixed rate: the drill is about the fault, not about load (5-02 owns load).
MAX_EPS = 20.0
MAX_DURATION_S = 600
# ADR-0001:845: hot cache records refresh in the background from age 45 s. A warm-up shorter than
# that has every warm key read by ingest less than 45 s before the pause, with continuous traffic.
WARM_HORIZON_S = 45
# Each invariant kind and the parameters it needs.
INVARIANTS: dict[str, tuple[str, ...]] = {
    "all_accepted": ("path", "min_share"),
    "no_loss": ("stores",),
    "no_duplicates": ("stores",),
    "catch_up_within": ("budget_s",),
    "readiness": ("probe", "during_fault"),
    "errors_only_during_fault": ("path", "anchor", "grace_s"),
    "allowed_outcomes": ("path", "outcomes"),
    "retry_after_on_503": ("path", "classes"),
    "retry_after_matches_reasons": (),
    "outcomes_in_window": ("path", "outcomes", "from_s"),
    "readiness_window": ("probe", "expect", "start", "skip_s"),
    "response_time_max": ("path", "max_s"),
    "recovers_within": ("path", "budget_s"),
    "bad_minutes_match": ("path", "tolerance_min"),
    "degraded_entered": (),
}


def positive(value: Any) -> bool:
    return isinstance(value, (int, float)) and not isinstance(value, bool) and value > 0


def validate_source(where: str, source: Any) -> None:
    """Every number names where it comes from, and says honestly which kind of source it is."""
    if not isinstance(source, Mapping):
        raise ValueError(f"{where}: no source")
    if source.get("basis") not in BASES:
        raise ValueError(f"{where}: basis must be one of {sorted(BASES)}")
    if not REF.fullmatch(str(source.get("ref", ""))):
        raise ValueError(f"{where}: ref must be file:line")
    if not str(source.get("why", "")).strip():
        raise ValueError(f"{where}: say why")


def validate_fault(name: str, fault: Any) -> None:
    if not isinstance(fault, Mapping) or fault.get("action") not in TARGETS:
        raise ValueError(f"{name}: fault.action must be one of {sorted(TARGETS)}")
    if fault.get("target") not in TARGETS[fault["action"]]:
        raise ValueError(f"{name}: {fault['action']} cannot target {fault.get('target')!r}")
    if fault["action"] in ("kill_process", "pause_container_cold_restart") and fault.get("signal") not in SIGNALS:
        raise ValueError(f"{name}: {fault['action']} needs signal in {sorted(SIGNALS)}")
    duration = fault.get("duration_s")
    if fault["action"] == "pause_container_cold_restart":
        after = fault.get("restart_after_s")
        if fault.get("process") not in COLD_PROCESSES:
            raise ValueError(f"{name}: the cold restart may only touch {sorted(COLD_PROCESSES)}")
        if not isinstance(after, int) or isinstance(after, bool) or not isinstance(duration, int) \
                or not 0 < after < duration:
            raise ValueError(f"{name}: restart_after_s must be a whole number of seconds inside the pause")
    restart = fault["action"] == "restart_container"
    if not isinstance(duration, int) or isinstance(duration, bool) or not (
            0 <= duration <= MAX_DURATION_S if restart else 0 < duration <= MAX_DURATION_S):
        raise ValueError(f"{name}: fault.duration_s must be an integer in (0, {MAX_DURATION_S}]")


def validate_traffic(name: str, traffic: Any) -> None:
    if not isinstance(traffic, Mapping):
        raise ValueError(f"{name}: no traffic")
    unknown = set(traffic) - {f"{path}_eps" for path in PATHS}
    if unknown:
        raise ValueError(f"{name}: unknown traffic {sorted(unknown)}")
    rates = list(traffic.values())
    if any(not isinstance(rate, (int, float)) or rate < 0 for rate in rates) or sum(rates) > MAX_EPS:
        raise ValueError(f"{name}: traffic rates must be non-negative and together at most {MAX_EPS:g} EPS")
    if not positive(traffic.get("direct_eps", 0)):
        raise ValueError(f"{name}: the direct sender is the evidence of loss and must run")


def validate_invariant(where: str, invariant: Any, traffic: Mapping[str, Any]) -> None:
    kind = invariant.get("kind") if isinstance(invariant, Mapping) else None
    if kind not in INVARIANTS:
        raise ValueError(f"{where}: unknown invariant kind {kind!r}")
    missing = [key for key in INVARIANTS[kind] if key not in invariant]
    if missing:
        raise ValueError(f"{where} {kind}: missing {missing}")
    validate_source(f"{where} {kind}", invariant.get("source"))
    if "path" in invariant:
        if invariant["path"] not in PATHS or not positive(traffic.get(f"{invariant['path']}_eps", 0)):
            raise ValueError(f"{where} {kind}: path {invariant['path']!r} has no traffic")
    if kind == "readiness_window" and (invariant["probe"] not in PROBES or invariant["expect"] not in DURING - {"observe"}
                                       or invariant["start"] not in WINDOW_STARTS):
        raise ValueError(f"{where} readiness_window: probe, expect ready|not_ready, start in {sorted(WINDOW_STARTS)}")
    if "value" in invariant:
        raise ValueError(f"{where} {kind}: one Retry-After value is not checked, the server jitters it: name classes")
    classes = invariant.get("classes")
    if "classes" in invariant and (not isinstance(classes, list) or not classes
                                   or any(isinstance(base, bool) or base not in RETRY_CLASSES for base in classes)):
        raise ValueError(f"{where} {kind}: classes are Retry-After class bases from {sorted(RETRY_CLASSES)}")
    for key in ("budget_s", "max_s", "min_share"):
        if key in invariant and not positive(invariant[key]):
            raise ValueError(f"{where} {kind}: {key} must be positive")
    if "min_share" in invariant and invariant["min_share"] > 1:
        raise ValueError(f"{where} {kind}: min_share is a share, at most 1")
    for key in ("grace_s", "tolerance_min", "from_s", "skip_s"):
        if key in invariant and (not isinstance(invariant[key], (int, float)) or invariant[key] < 0):
            raise ValueError(f"{where} {kind}: {key} must not be negative")
    if "stores" in invariant and (not invariant["stores"] or not set(invariant["stores"]) <= STORES):
        raise ValueError(f"{where} {kind}: stores must be a non-empty subset of {sorted(STORES)}")
    if kind == "readiness" and (invariant["probe"] not in PROBES or invariant["during_fault"] not in DURING):
        raise ValueError(f"{where} readiness: probe in {sorted(PROBES)}, during_fault in {sorted(DURING)}")
    if "anchor" in invariant and invariant["anchor"] not in ANCHORS:
        raise ValueError(f"{where} {kind}: anchor must be one of {sorted(ANCHORS)}")
    if kind in ("allowed_outcomes", "outcomes_in_window") and (not invariant["outcomes"]
                                       or not all(OUTCOME.fullmatch(str(item)) for item in invariant["outcomes"])):
        raise ValueError(f"{where} allowed_outcomes: HTTP codes, timeout or connection_error")


def validate_scenario(name: str, scenario: Mapping[str, Any]) -> None:
    validate_fault(name, scenario.get("fault"))
    validate_traffic(name, scenario.get("traffic"))
    for key in ("promise", "proves", "does_not_prove", "laptop_limits"):
        if not str(scenario.get(key, "")).strip():
            raise ValueError(f"{name}: {key} must be said")
    if not isinstance(scenario.get("observe_after_s"), int) or scenario["observe_after_s"] <= 0:
        raise ValueError(f"{name}: observe_after_s must be a positive integer")
    requires = scenario.get("requires", {})
    if set(requires) - {"journal"} or requires.get("journal", "light") not in ("light", "full"):
        raise ValueError(f"{name}: requires may name only journal light|full")
    invariants = scenario.get("invariants") or []
    for index, invariant in enumerate(invariants):
        validate_invariant(f"{name}.invariants[{index}]", invariant, scenario["traffic"])
    kinds = {invariant["kind"] for invariant in invariants}
    if not {"no_loss", "no_duplicates"} <= kinds:
        raise ValueError(f"{name}: every drill checks no_loss and no_duplicates")
    validate_reason_tie(name, scenario["fault"], kinds)


def restarts_ingest(fault: Mapping[str, Any]) -> bool:
    return (fault["action"] == "kill_process" and fault.get("target") == "INGEST") or (
        fault["action"] == "pause_container_cold_restart" and fault.get("process") == "INGEST")


def validate_reason_tie(name: str, fault: Mapping[str, Any], kinds: set[str]) -> None:
    """A range of Retry-After classes alone lets a 503 carry the wrong class for its reason; the tie to
    the per-reason counters closes that, and it needs counters that run through the whole drill."""
    if "retry_after_on_503" in kinds and "retry_after_matches_reasons" not in kinds:
        raise ValueError(f"{name}: retry_after_on_503 needs retry_after_matches_reasons beside it")
    if "retry_after_matches_reasons" in kinds and restarts_ingest(fault):
        raise ValueError(f"{name}: retry_after_matches_reasons cannot be judged when the fault restarts ingest: "
                         "its counters start again from zero")


def validate_document(document: Mapping[str, Any]) -> None:
    if document.get("schema") != SCHEMA:
        raise ValueError(f"schema must be {SCHEMA}")
    defaults = document.get("defaults", {})
    for key in ("warmup_s", "client_timeout_s", "healthy_timeout_s", "drain_s"):
        if not positive(defaults.get(key)):
            raise ValueError(f"defaults.{key} must be positive")
    if not document.get("scenarios"):
        raise ValueError("no scenarios")
    if any(needs_keys(scenario) for scenario in document["scenarios"].values()) \
            and defaults["warmup_s"] >= WARM_HORIZON_S:
        raise ValueError(f"defaults.warmup_s must stay under {WARM_HORIZON_S} s: every warm key is read inside it")
    order = document.get("run_order", [])
    if sorted(order) != sorted(document["scenarios"]):
        raise ValueError("run_order must name every scenario exactly once")
    for name, scenario in document["scenarios"].items():
        if not re.fullmatch(r"[a-z][a-z0-9_]{2,40}", name):
            raise ValueError(f"{name!r}: scenario names are snake_case")
        validate_scenario(name, scenario)
    for name, entry in document.get("hosting_only", {}).items():
        if not str(entry.get("why", "")).strip() or not REF.fullmatch(str(entry.get("ref", ""))):
            raise ValueError(f"hosting_only.{name}: why and ref (file:line) are required")


def load(path: Path) -> dict[str, Any]:
    document = json.loads(path.read_text())
    validate_document(document)
    return document


def needs_keys(scenario: Mapping[str, Any]) -> bool:
    return any(scenario["traffic"].get(f"{path}_eps", 0) > 0 for path in KEY_PATHS)


def signal_number(name: str) -> int:
    return int(getattr(signal, name))
