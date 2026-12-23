"""The 5-03 verdict: each invariant of a scenario against the facts of one run. Pure, tested offline.

Facts are what the runner measured:
  requests  one row per request: path, sent, done (host epoch s), outcome ("202", "503",
            "timeout", "connection_error"), accepted (202 and results[0].status == accepted),
            event_id, retry_after (the Retry-After header, or None)
  timeline  fault_start, fault_applied, midway_done, undo_start, undo_done, end (host epoch s)
  probes    one row per readiness poll: at, probe, status (HTTP code or "error")
  stores    journal / clickhouse: {"found_ids": the accepted ids found, "rows": rows of them}
  catch_up_s  seconds from undo_done until ClickHouse held every id accepted before it
  drain_s   seconds from the end of sending until ClickHouse held every accepted id
  degraded_rows  durability_log rows with mode degraded since the run began
  refusals_before / refusals_after  ingest_responses_total{status="503"} by reason, per ingest replica
            that answered, read before the traffic began and after it stopped
  refusal_replicas  every ingest replica of the stand

A reading that is missing (None) never passes: a check without evidence is FAIL.
"""
from __future__ import annotations

import json
import math
from collections.abc import Mapping, Sequence
from dataclasses import asdict, dataclass
from typing import Any

# docs/operations/README.md:54-56: response classes of the availability method.
GOOD_STATUSES = frozenset({"409"})
EXCLUDED_STATUSES = frozenset({"400", "401", "403", "404", "408", "410", "413", "415", "429", "499"})
# docs/operations/README.md:42: a minute counts on the server side only with ≥ 20 requests.
MINUTE_MIN_REQUESTS = 20
MINUTE_BAD_SHARE = 0.05


@dataclass(frozen=True)
class Check:
    name: str
    passed: bool
    detail: str
    source: str = ""


def outcome_class(outcome: str) -> str:
    """good, excluded or bad as the availability method counts it.

    Every 503 is bad here: the drill runs far below 600 EPS, the one case where
    a 503 (global ceiling) is excluded."""
    if outcome.startswith("2") or outcome in GOOD_STATUSES:
        return "good"
    if outcome in EXCLUDED_STATUSES:
        return "excluded"
    return "bad"


def on_path(facts: Mapping[str, Any], path: str) -> list[Mapping[str, Any]]:
    return sorted((row for row in facts.get("requests", []) if row["path"] == path), key=lambda row: row["sent"])


def accepted_ids(facts: Mapping[str, Any]) -> list[str]:
    return [row["event_id"] for row in facts.get("requests", []) if row["accepted"]]


def per_second(facts: Mapping[str, Any]) -> dict[str, dict[str, dict[str, int]]]:
    """Outcomes per path and whole second of sending: the evidence table of verdict.json."""
    table: dict[str, dict[str, dict[str, int]]] = {}
    for row in facts.get("requests", []):
        second = str(int(row["sent"]))
        cell = table.setdefault(row["path"], {}).setdefault(second, {})
        cell[row["outcome"]] = cell.get(row["outcome"], 0) + 1
    return table


def stable_recovery(rows: Sequence[Mapping[str, Any]], after: float) -> float | None:
    """Send time of the first accepted request from which every later one on the path is accepted."""
    recovered = None
    for row in rows:
        if row["accepted"]:
            if recovered is None and row["sent"] >= after:
                recovered = row["sent"]
        elif row["sent"] >= after or recovered is not None:
            recovered = None
    return recovered


def bad_minutes(rows: Sequence[Mapping[str, Any]]) -> int:
    minutes: dict[int, list[str]] = {}
    for row in rows:
        minutes.setdefault(int(row["sent"] // 60), []).append(outcome_class(row["outcome"]))
    bad = 0
    for classes in minutes.values():
        counted = [item for item in classes if item != "excluded"]
        if len(counted) >= MINUTE_MIN_REQUESTS and counted.count("bad") / len(counted) > MINUTE_BAD_SHARE:
            bad += 1
    return bad


def missing(name: str, what: str, source: str) -> Check:
    return Check(name, False, f"не измерено: {what}", source)


# --- the invariants ---------------------------------------------------------------------

def all_accepted(spec: Mapping[str, Any], facts: Mapping[str, Any], source: str) -> Check:
    rows = on_path(facts, spec["path"])
    name = f"{spec['path']}: принято ≥ {spec['min_share']:.0%} запросов"
    if not rows:
        return missing(name, "запросов нет", source)
    share = sum(row["accepted"] for row in rows) / len(rows)
    others = sorted({row["outcome"] for row in rows if not row["accepted"]})
    return Check(name, share >= spec["min_share"], f"{share:.2%} из {len(rows)}; прочие исходы {others}", source)


def store_check(store: str, reading: Any, expected: set[str], duplicates: bool, source: str,
                drain: str) -> Check:
    name = f"{store}: {'нет дублей' if duplicates else 'нет потерь'} среди {len(expected)} подтверждённых"
    if not isinstance(reading, Mapping) or reading.get("found_ids") is None or reading.get("rows") is None:
        return missing(name, f"нет чтения {store}", source)
    if not expected:
        return missing(name, "ни одного подтверждённого события", source)
    found = set(reading["found_ids"]) & expected
    if duplicates:
        return Check(name, reading["rows"] == len(set(reading["found_ids"])),
                     f"строк {reading['rows']}, разных event_id {len(set(reading['found_ids']))}", source)
    lost = sorted(expected - found)
    shown = f"; нет, например: {', '.join(lost[:3])}" if lost else ""
    return Check(name, not lost, f"найдено {len(found)} из {len(expected)}{shown}{drain}", source)


def store_checks(spec: Mapping[str, Any], facts: Mapping[str, Any], source: str, duplicates: bool) -> list[Check]:
    """By the set of event ids: a matching count could hide one id lost and another doubled."""
    expected = set(accepted_ids(facts))
    drain_s = facts.get("drain_s")
    drain = "" if duplicates else (f"; ClickHouse дождался за {drain_s:.1f} с после конца отправки"
                                   if drain_s is not None else "; ClickHouse не дождался всех за срок слива")
    return [store_check(store, (facts.get("stores") or {}).get(store), expected, duplicates, source,
                        drain if store == "clickhouse" else "")
            for store in spec["stores"]]


def catch_up_within(spec: Mapping[str, Any], facts: Mapping[str, Any], source: str) -> Check:
    name = f"всё подтверждённое в ClickHouse ≤ {spec['budget_s']} с после снятия отказа"
    value = facts.get("catch_up_s")
    if value is None:
        return missing(name, "ClickHouse не догнал или не читался", source)
    return Check(name, value <= spec["budget_s"], f"{value:.1f} с", source)


def readiness(spec: Mapping[str, Any], facts: Mapping[str, Any], source: str) -> Check:
    timeline = facts.get("timeline", {})
    start, undo = timeline.get("fault_start"), timeline.get("undo_done")
    probe, during = spec["probe"], spec["during_fault"]
    name = f"/readyz {probe} во время отказа: {during}"
    if start is None or undo is None:
        return missing(name, "нет отметок отказа", source)
    rows = [row for row in facts.get("probes", []) if row["probe"] == probe]
    inside = [row["status"] for row in rows if start <= row["at"] <= undo]
    last = rows[-1]["status"] if rows else None
    if not inside or last is None:
        return missing(name, "нет опросов в окне отказа", source)
    ready_at_end = last == 200
    not_ready_seen = any(status != 200 for status in inside)
    detail = f"в окне {len(inside)} опросов, не 200: {sum(status != 200 for status in inside)}; в конце {last}"
    passed = ready_at_end and {"ready": not not_ready_seen, "not_ready": not_ready_seen, "observe": True}[during]
    return Check(name, passed, detail, source)


def window_end(spec: Mapping[str, Any], timeline: Mapping[str, Any]) -> float | None:
    anchor = timeline.get("undo_done" if spec["anchor"] == "undo" else "fault_start")
    return None if anchor is None else anchor + spec["grace_s"]


def errors_only_during_fault(spec: Mapping[str, Any], facts: Mapping[str, Any], source: str) -> Check:
    timeline = facts.get("timeline", {})
    name = f"{spec['path']}: ошибки только от начала отказа до {spec['anchor']} + {spec['grace_s']} с"
    start, end = timeline.get("fault_start"), window_end(spec, timeline)
    rows = on_path(facts, spec["path"])
    if start is None or end is None or not rows:
        return missing(name, "нет отметок отказа или запросов", source)
    # A request counts as inside when it was in flight at any moment of the window:
    # one sent just before the fault and cut by it is the fault's error.
    outside = [row for row in rows if not row["accepted"] and (row["done"] < start or row["sent"] > end)]
    after = [row for row in rows if row["sent"] > end]
    if not after:
        return missing(name, "после окна не было запросов, восстановление не видно", source)
    shown = ", ".join(f"{row['outcome']}@{row['sent'] - start:+.1f}s" for row in outside[:5])
    return Check(name, not outside, f"вне окна {len(outside)} ошибок {shown}".rstrip(), source)


def allowed_outcomes(spec: Mapping[str, Any], facts: Mapping[str, Any], source: str) -> Check:
    rows = on_path(facts, spec["path"])
    allowed = {str(item) for item in spec["outcomes"]}
    name = f"{spec['path']}: исходы только {sorted(allowed)}"
    if not rows:
        return missing(name, "запросов нет", source)
    seen: dict[str, int] = {}
    for row in rows:
        seen[row["outcome"]] = seen.get(row["outcome"], 0) + 1
    other = {key: value for key, value in seen.items() if key not in allowed}
    return Check(name, not other, f"исходы {json.dumps(seen, sort_keys=True)}", source)


def retry_after_bounds(base: int) -> tuple[int, int]:
    """Inclusive whole seconds a class may send: 1 s without jitter, otherwise base ± 20 % rounded inwards,
    [ceil(0.8 N), floor(1.2 N)], as crates/ingestion/src/retry.rs:33-41 does (5 → 4..6, 15 → 12..18)."""
    return (base, base) if base == 1 else (-(-base * 4 // 5), base * 6 // 5)


def retry_after_fits(value: Any, classes: Sequence[int]) -> bool:
    text = str(value).strip() if value is not None else ""
    if not text.isdigit():
        return False
    return any(low <= int(text) <= high for low, high in map(retry_after_bounds, classes))


def retry_after_on_503(spec: Mapping[str, Any], facts: Mapping[str, Any], source: str) -> Check:
    rows = [row for row in on_path(facts, spec["path"]) if row["outcome"] == "503"]
    ranges = ", ".join(f"{low}..{high}" for low, high in map(retry_after_bounds, spec["classes"]))
    name = f"{spec['path']}: у каждого 503 есть Retry-After в {ranges}"
    if not rows:
        return missing(name, "ни одного 503: отказ не дошёл до ответа", source)
    wrong = [row.get("retry_after") for row in rows if not retry_after_fits(row.get("retry_after"), spec["classes"])]
    return Check(name, not wrong, f"503: {len(rows)}, без нужного Retry-After: {len(wrong)} {sorted(set(map(str, wrong)))[:3]}",
                 source)


# The class of each 503 `reason` label of ingest_responses_total: one table, kept equal to
# crates/ingestion/src/journal/unavailable.rs (class() and code()) by reason_class_test.py.
# That file implements the Retry-After table of docs/adr/0002-event-time-and-dedup.md:229-231.
REASON_CLASSES: dict[str, int] = {
    **dict.fromkeys(("event_id_race", "business_key_race", "lsn_barrier"), 1),
    **dict.fromkeys((
        "global_ceiling", "load_shed", "body_budget", "admission_grant_missing", "crash_recovery", "no_primary",
        "replica_wait", "pool_exhausted", "begin_deadline", "ack_deadline", "commit_unknown", "role_timeout",
        "ddl_lock_timeout", "salt_store", "dedup_key_store", "session_invariant", "backend_key_ttl_expired",
        "plan_cache_missing", "stale_if_error_public_id", "stale_if_error_plan", "cache_miss_timeout",
        "cache_miss_error", "project_snapshot", "diagnostic_lookup", "diagnostic_reserve", "failed_lookup_limit",
        "public_id_lookup_limit", "invalid_write_input"), 5),
    **dict.fromkeys((
        "journal_full", "organization_journal_share", "side_staging_pool", "organization_side_share", "key_budget",
        "volume_low", "budget_snapshot_stale", "budget_snapshot_missing", "seed_pending",
        "horizon_stalled_quota_stop", "horizon_stalled_all", "admission_closed", "restore_incomplete",
        "seq_range_exhausted", "cloned_slot_id", "unknown_lineage", "standby_ahead", "receipt_mismatch",
        "authority_inconsistent", "partition_missing", "plan_version_missing", "cp_snapshot_inconsistent",
        "registry_reconcile"), 15),
}


def answer_class(value: Any) -> int | None:
    """The class whose range holds this Retry-After; the ranges 1, 4..6 and 12..18 do not overlap."""
    return next((base for base in sorted(set(REASON_CLASSES.values())) if retry_after_fits(value, [base])), None)


def unchanged_replicas(before: Mapping[str, Any], after: Mapping[str, Any]) -> list[str]:
    """Replicas read before and after whose counters did not go down: a counter that fell means the
    process started again, and its growth over the run is then unknown."""
    return sorted(role for role in before.keys() & after.keys()
                  if all(after[role].get(reason, 0.0) >= value for reason, value in before[role].items()))


def reasons_grown(before: Mapping[str, Any], after: Mapping[str, Any], replicas: Sequence[str]) -> dict[str, float]:
    grown: dict[str, float] = {}
    for role in replicas:
        for reason, value in after[role].items():
            if value > before[role].get(reason, 0.0):
                grown[reason] = grown.get(reason, 0.0) + value - before[role].get(reason, 0.0)
    return grown


def retry_after_matches_reasons(_: Mapping[str, Any], facts: Mapping[str, Any], source: str) -> Check:
    """Every 503 the sender saw is counted once in ingest_responses_total{status="503", reason} of the
    replica that answered, between the reading before the traffic began and the one after it stopped.
    Other clients only add to the counters, so for each class N what can be proven is

        503 answers of class N seen by the sender <= growth of the reasons of class N

    over all paths together. A 503 of Caddy itself carries no Retry-After and no ingest reason, so it is
    in neither side. Summed over a subset of the replicas the right side only shrinks: a pass is still
    proof, a failure is proof only when every ingest replica of the stand was read both times."""
    name = "Retry-After каждого 503 — класс его причины: ответов класса N не больше роста причин класса N"
    before, after = facts.get("refusals_before"), facts.get("refusals_after")
    if not isinstance(before, Mapping) or not isinstance(after, Mapping):
        return missing(name, "счётчики ingest_responses_total{status=503} не сняты до и после трафика", source)
    replicas = unchanged_replicas(before, after)
    if not replicas:
        return missing(name, "ни одна реплика ingest не прочитана и до, и после без перезапуска", source)
    grown = reasons_grown(before, after, replicas)
    unknown = sorted(reason for reason in grown if reason not in REASON_CLASSES)
    if unknown:
        return missing(name, f"причины без класса в таблице: {unknown}", source)
    allowed: dict[int, float] = {}
    for reason, value in grown.items():
        allowed[REASON_CLASSES[reason]] = allowed.get(REASON_CLASSES[reason], 0.0) + value
    seen: dict[int, int] = {}
    for row in facts.get("requests", []):
        base = answer_class(row.get("retry_after")) if row["outcome"] == "503" else None
        if base is not None:
            seen[base] = seen.get(base, 0) + 1
    over = {base: count for base, count in seen.items() if count > allowed.get(base, 0.0)}
    by_class = {base: int(value) for base, value in sorted(allowed.items())}
    by_reason = json.dumps({reason: int(value) for reason, value in sorted(grown.items())})
    detail = (f"ответы по классам {dict(sorted(seen.items()))}; рост причин по классам {by_class} "
              f"({by_reason}); реплики {replicas}")
    every = facts.get("refusal_replicas")
    if over and (not isinstance(every, list) or not set(every) <= set(replicas)):
        return missing(name, f"ответов больше роста в классах {sorted(over)}, но прочитаны не все реплики "
                             f"{every}: {detail}", source)
    return Check(name, not over, detail, source)


def outcomes_in_window(spec: Mapping[str, Any], facts: Mapping[str, Any], source: str) -> Check:
    """Requests sent from fault_start + from_s and answered before the undo began: only these outcomes."""
    timeline = facts.get("timeline", {})
    start, end = timeline.get("fault_start"), timeline.get("undo_start")
    allowed = {str(item) for item in spec["outcomes"]}
    name = f"{spec['path']}: с {spec['from_s']} с отказа до снятия только {sorted(allowed)}"
    if start is None or end is None:
        return missing(name, "нет отметок отказа", source)
    rows = [row for row in on_path(facts, spec["path"]) if row["sent"] >= start + spec["from_s"] and row["done"] <= end]
    if not rows:
        return missing(name, "в окне нет ни одного завершённого запроса", source)
    seen: dict[str, int] = {}
    for row in rows:
        seen[row["outcome"]] = seen.get(row["outcome"], 0) + 1
    return Check(name, set(seen) <= allowed, f"в окне {json.dumps(seen, sort_keys=True)}", source)


def readiness_window(spec: Mapping[str, Any], facts: Mapping[str, Any], source: str) -> Check:
    """Every poll from a timeline mark (+ skip_s) until the undo began is ready / not ready; ready at the end."""
    timeline = facts.get("timeline", {})
    begin, end = timeline.get(spec["start"]), timeline.get("undo_start")
    name = f"/readyz {spec['probe']} от {spec['start']} до снятия: {spec['expect']}"
    if begin is None or end is None:
        return missing(name, f"нет отметки {spec['start']} или снятия", source)
    rows = [row for row in facts.get("probes", []) if row["probe"] == spec["probe"]]
    inside = [row["status"] for row in rows if begin + spec["skip_s"] <= row["at"] <= end]
    if len(inside) < 3 or not rows:
        return missing(name, f"в окне {len(inside)} опросов, нужно хотя бы 3", source)
    wrong = sum((status == 200) != (spec["expect"] == "ready") for status in inside)
    last = rows[-1]["status"]
    return Check(name, wrong == 0 and last == 200, f"в окне {len(inside)} опросов, не так: {wrong}; в конце {last}",
                 source)


def response_time_max(spec: Mapping[str, Any], facts: Mapping[str, Any], source: str) -> Check:
    rows = on_path(facts, spec["path"])
    name = f"{spec['path']}: каждый ответ ≤ {spec['max_s']} с, без таймаутов"
    if not rows:
        return missing(name, "запросов нет", source)
    slowest = max(row["done"] - row["sent"] for row in rows)
    timeouts = sum(row["outcome"] == "timeout" for row in rows)
    return Check(name, slowest <= spec["max_s"] and timeouts == 0,
                 f"самый долгий {slowest:.1f} с, таймаутов {timeouts}", source)


def recovers_within(spec: Mapping[str, Any], facts: Mapping[str, Any], source: str) -> Check:
    undo = facts.get("timeline", {}).get("undo_done")
    name = f"{spec['path']}: устойчиво 202 ≤ {spec['budget_s']} с после снятия отказа"
    if undo is None:
        return missing(name, "нет отметки снятия", source)
    recovered = stable_recovery(on_path(facts, spec["path"]), undo)
    if recovered is None:
        return missing(name, "устойчивого 202 после снятия нет", source)
    return Check(name, recovered - undo <= spec["budget_s"], f"{recovered - undo:.1f} с", source)


def bad_minutes_match(spec: Mapping[str, Any], facts: Mapping[str, Any], source: str) -> Check:
    start = facts.get("timeline", {}).get("fault_start")
    rows = on_path(facts, spec["path"])
    name = f"{spec['path']}: плохие минуты = интервал отказа ± {spec['tolerance_min']} мин"
    if start is None or not rows:
        return missing(name, "нет отметок или запросов", source)
    recovered = stable_recovery(rows, start)
    if recovered is None:
        return missing(name, "устойчивого 202 после отказа нет", source)
    expected = math.ceil((recovered - start) / 60) if recovered > start else 0
    counted = bad_minutes(rows)
    return Check(name, abs(counted - expected) <= spec["tolerance_min"],
                 f"плохих минут {counted}, интервал {recovered - start:.1f} с ≈ {expected} мин", source)


def degraded_entered(_: Mapping[str, Any], facts: Mapping[str, Any], source: str) -> Check:
    rows = facts.get("degraded_rows")
    name = "durability_log: вход в деградацию записан"
    if rows is None:
        return missing(name, "durability_log не читался", source)
    return Check(name, rows >= 1, f"строк degraded: {rows}", source)


def evaluate_one(spec: Mapping[str, Any], facts: Mapping[str, Any]) -> list[Check]:
    source = f"{spec['source']['basis']}: {spec['source']['ref']}"
    kind = spec["kind"]
    if kind in ("no_loss", "no_duplicates"):
        return store_checks(spec, facts, source, duplicates=kind == "no_duplicates")
    single = {"all_accepted": all_accepted, "catch_up_within": catch_up_within, "readiness": readiness,
              "errors_only_during_fault": errors_only_during_fault, "allowed_outcomes": allowed_outcomes,
              "retry_after_on_503": retry_after_on_503, "response_time_max": response_time_max,
              "retry_after_matches_reasons": retry_after_matches_reasons,
              "outcomes_in_window": outcomes_in_window, "readiness_window": readiness_window,
              "recovers_within": recovers_within, "bad_minutes_match": bad_minutes_match,
              "degraded_entered": degraded_entered}
    return [single[kind](spec, facts, source)]


def evaluate(scenario: Mapping[str, Any], facts: Mapping[str, Any]) -> list[Check]:
    checks = [Check("отказ сделан и снят", facts.get("timeline", {}).get("undo_done") is not None,
                    json.dumps(facts.get("timeline", {}), sort_keys=True))]
    for spec in scenario["invariants"]:
        checks += evaluate_one(spec, facts)
    return checks


def passed(checks: Sequence[Check]) -> bool:
    return bool(checks) and all(check.passed for check in checks)


def render(name: str, scenario: Mapping[str, Any], checks: Sequence[Check], timeline: Mapping[str, Any]) -> str:
    start = timeline.get("fault_start")
    marks = ", ".join(f"{key} {value - start:+.1f} с" for key, value in timeline.items()
                      if isinstance(value, (int, float)) and start is not None)
    lines = [f"# {name}: {'PASS' if passed(checks) else 'FAIL'}", "",
             f"- Обещание: {scenario['promise']}",
             f"- Отказ: {scenario['fault']['action']} {scenario['fault']['target']}, {scenario['fault']['duration_s']} с",
             f"- Хронология от начала отказа: {marks or 'нет'}",
             f"- Не доказывает: {scenario['does_not_prove']}", ""]
    lines += [f"- {'ok  ' if check.passed else 'FAIL'} {check.name} — {check.detail}"
              + (f" ({check.source})" if check.source else "") for check in checks]
    return "\n".join(lines) + "\n"


def as_json(name: str, checks: Sequence[Check]) -> dict[str, Any]:
    return {"scenario": name, "status": "PASS" if passed(checks) else "FAIL",
            "checks": [asdict(check) for check in checks]}
