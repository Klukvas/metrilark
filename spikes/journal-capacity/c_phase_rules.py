"""Решение оркестратора от 2026-11-14 (консилиум: архитектор, QA-скептик, оркестратор) по 8 шагам 2-10c, попытка 3. Ссылки — строки ADR-0001.

Общее правило (515, 525): round меряется непрерывно по monotonic от старта round до конца primary readback; всё внутри round, кроме ожиданий DETACH CONCURRENTLY (≤2×11 мин), идёт в short 3 мин. Шаг в окне due-anchor → старт round идёт в dispatch ≤1 мин (514), отсчёт dispatch от due-anchor (t+1h+W+1min), а не от запуска шага. Шаг в окне конец round → standby readback идёт в standby ≤1 мин (521), отсчёт от конца round. Подбюджеты не одалживают друг у друга: short, DETACH, round, standby и сумма W+89 проверяются каждый отдельно. Паузы, sleep, backoff между retries и накладные расходы инструментирования не вычитаются. Любой шаг, не перечисленный заранее, по умолчанию идёт в short 3 мин.

1. forward_create_attach — строже: forward DDL на родителях keytables между due-anchor и концом standby readback = FAIL (514; ATTACH конфликтует с DETACH CONCURRENTLY). Вне этого окна — вне бюджета. Ожидание за ним не вычитается.
2. preflight — вне бюджета при условии: отметка завершения раньше due-anchor, иначе остаток идёт в dispatch.
3. inventory — подготовка fixture/ACL/canary до due — вне бюджета; снимок путей до due — только черновик. Итоговый inventory для readbacks (OID, relfilenode, forks, segments) снимается/сверяется внутри round после последнего DETACH и до DROP; это catalog check в short 3 мин (515, 520). Расхождение с черновиком, неполный или пустой inventory — incident (523).
4. post_drop_canary_scans — скан начинается не раньше standby readback, пишет свою отметку, может только понизить итог: найденная canary = privacy incident/CLOSED (523). До скана никакого CHECKPOINT (528).
5. server_log — предложение v2 НЕ принято. Проверка логов gating (523). Лог primary о truncate/remove при COMMIT DROP → short 3 мин (515); лог standby после replay ≥ commit LSN → standby ≤1 мин (521); архивное копирование логов для evidence — вне бюджета; ошибка, найденная позже, всё равно incident.
6. clock_monitor — покрытие непрерывное: хост, VM primary и standby; длительности по monotonic, якоря по wall clock; разрыв выборки >1 с, шаг >50 мс или offset >1 с — не PASS (516, 526); минута reserve — не допуск (524).
7. checkpoint_telemetry — только чтение: без CHECKPOINT, без сброса статистики, без занятия cleanup slots. Readback 2 (tombstone st_size=0, st_blocks=0) остаётся внутри round, телеметрия его не заменяет.
8. evidence — сырые отметки append-only по ходу прогона, классификация считается только из них; если evidence записать не удалось — итог не PASS.

Дополнительно: проверка drain читателей перед первым DETACH (опрос pg_stat_activity) — catalog check в short 3 мин (516); оба свидетеля (SQL-обёртка и native stat с st_blocks) укладываются в те же окна (530); обе keytables — в одном round."""
from __future__ import annotations

from dataclasses import dataclass
from typing import Any

from c_clock_classifier import decision

MINUTE_US = 60_000_000
DECISION_SOURCE = "решение оркестратора 2026-11-14"


@dataclass(frozen=True)
class Rule:
    name: str
    minutes: int | None
    adr_line: int
    quote: str


RULES = (
    Rule("width", 60, 524, "W+60min width+1min guard+≤1min dispatch+≤25min global round+≤1min standby confirmation+1min clock reserve"),
    Rule("guard", 1, 513, "Leaf `[t,t+1h)` становится due только после `t+1h+W+1min`"),
    Rule("dispatch", 1, 514, "не позже чем через **1 мин** после due"),
    Rule("global_round", 25, 515, "один глобальный round ≤25 мин для обеих due leaves вместе"),
    Rule("detach_wait", 11, 515, "до `2×11min` на ожидания `DETACH … CONCURRENTLY`"),
    Rule("short", 3, 515, "**3 мин суммарно** на все catalog checks, `FINALIZE`, retries, `DROP`, COMMIT и verification"),
    Rule("primary_readback", None, 520, "Каталог и primary readback входят в общий round."),
    Rule("standby_confirmation", 1, 521, "**≤1 мин** после round"),
    Rule("clock_reserve", 1, 524, "Дополнительная минута — reserve, **не** разрешение clock skew сверх 1с."),
    Rule("reader_drain", None, 516, "**до первого DETACH** нужно положительно ограничить и drain все старые допустимые dedup lookups"),
    Rule("forward", None, 514, "Forward work ограничен и уступает ближайшему deadline"),
    Rule("tombstone_observation", None, 523, "Unlink нулевого tombstone не входит в privacy-границу и бюджет round"),
)

# Windows resolve allocations; every unlisted step is short work by default.
STEP_RULES = (
    ("width", "width", 524),
    ("last_read_guard", "guard", 516),
    ("dispatch_queue_previous_round", "dispatch", 514),
    ("reader_drain_retired_kid_cut", "short", 516),
    ("detach_event_wait", "detach_wait", 515),
    ("detach_business_wait", "detach_wait", 515),
    ("pending_catalog_checks", "short", 515),
    ("restart_finalize_lock_reacquire", "short", 515),
    ("finalize", "short", 515),
    ("retry_and_backoff", "short", 515),
    ("detached_negative_control", "short", 515),
    ("drop_commit_event", "short", 515),
    ("drop_commit_business", "short", 515),
    ("primary_catalog_native_sql_readback", "short", 520),
    ("bounded_forward_create_attach", "forward_prohibited_window", 514),
    ("standby_replay_catalog_native_sql_readback", "standby_confirmation", 521),
    ("clock_reserve", "clock_reserve", 524),
    ("natural_tombstone_observation", "tombstone_observation", 523),
    ("freeze_ci_resource_preflight", "pre_anchor_or_dispatch", 525),
    ("fixture_acl_inventory_canary_preparation", "pre_anchor_or_short", 530),
    ("post_drop_canary_scans", "post_standby_downgrade", 530),
    ("server_log_collection", "node_gating_window", 523),
    ("clock_monitor_start_end_and_ntp", "window_by_anchor", 524),
    ("checkpoint_telemetry_read", "window_by_anchor", 525),
    ("evidence_write_and_handoff", "window_by_anchor", 525),
)
HARNESS_STEPS = tuple(step for step, _, _ in STEP_RULES)
BOUND_TERMS = (("width", 60), ("guard", 1), ("dispatch", 1),
               ("global_round", 25), ("standby_confirmation", 1), ("clock_reserve", 1))


def check_plan(steps: tuple[str, ...]) -> dict[str, Any]:
    mapping = {step: phase for step, phase, _ in STEP_RULES}
    problems = ["duplicate harness step"] if len(set(steps)) != len(steps) else []
    return {**decision([], problems), "allocations": {step: mapping.get(step, "short") for step in steps}}


def check_phases(steps: tuple[str, ...], timing: dict[str, Any]) -> dict[str, Any]:
    """All durations use one host monotonic clock; no subtractable gaps."""
    incomplete = list(check_plan(steps)["incomplete"])
    failures: list[str] = []
    lists = {"leaf_deadlines_us", "detach_waits_us", "detach_starts_us", "detach_ends_us", "readers"}
    scalars = {"due_us", "round_start_us", "round_end_us", "standby_end_us", "round_deadline_us",
               "first_detach_us", "short_us", "drain_us", "inventory_us", "drop_us"}
    if not isinstance(timing, dict) or set(timing) != lists | scalars:
        return decision([], incomplete + ["unknown/missing phase timing field"])
    if (not all(type(timing[k]) is int for k in scalars)
            or not all(isinstance(timing[k], list) and len(timing[k]) == 2
                       and all(type(v) is int for v in timing[k]) for k in lists - {"readers"})):
        return decision([], incomplete + ["invalid phase timing values"])
    due, start, end, standby = (timing[k] for k in
                               ("due_us", "round_start_us", "round_end_us", "standby_end_us"))
    begins, ends, waits = (timing[k] for k in ("detach_starts_us", "detach_ends_us", "detach_waits_us"))
    anchors_valid = due <= start <= end <= standby
    if not anchors_valid:
        incomplete.append("invalid phase anchor order")
    intervals_valid = (start <= begins[0] <= ends[0] <= begins[1] <= ends[1] <= end
                       and timing["first_detach_us"] == begins[0]
                       and all(wait == right - left for left, right, wait in zip(begins, ends, waits))
                       and sum(waits) <= end - start)
    if not intervals_valid:
        incomplete.append("invalid DETACH intervals/accounting")
    if intervals_valid and timing["short_us"] != end - start - sum(waits):
        incomplete.append("unaccounted round time")
    if not start <= timing["drain_us"] <= begins[0]:
        incomplete.append("reader drain must be in round before first DETACH")
    if not ends[-1] <= timing["inventory_us"] <= timing["drop_us"] <= end:
        incomplete.append("final inventory must follow last DETACH and precede DROP")
    if timing["round_deadline_us"] != start + 25 * MINUTE_US:
        failures.append("original global deadline changed")
    if timing["leaf_deadlines_us"] != [start + 11 * MINUTE_US, start + 22 * MINUTE_US]:
        failures.append("original leaf deadlines changed")
    if anchors_valid:
        for condition, reason in (
            (start - due > MINUTE_US, "dispatch exceeds1min"),
            (end - start > 25 * MINUTE_US, "global round exceeds25min"),
            (standby - end > MINUTE_US, "standby confirmation exceeds1min"),
            (60 * MINUTE_US + MINUTE_US + standby - due + MINUTE_US > 89 * MINUTE_US,
             "healthy bound exceedsW+89min"),
        ):
            if condition:
                failures.append(reason)
    if intervals_valid:
        if any(wait > 11 * MINUTE_US for wait in waits):
            failures.append("DETACH wait exceeds11min")
        if any(right > deadline for right, deadline in zip(ends, timing["leaf_deadlines_us"])):
            failures.append("leaf absolute deadline exceeded including FINALIZE/restart")
        if end - start - sum(waits) > 3 * MINUTE_US:
            failures.append("short work exceeds3min")
    readers = timing["readers"]
    if not isinstance(readers, list) or not readers:
        incomplete.append("missing readers")
    else:
        for reader in readers:
            if (not isinstance(reader, dict) or set(reader) != {"received_us", "begin_us", "read_end_us"}
                    or not all(type(value) is int for value in reader.values())):
                incomplete.append("invalid reader evidence")
                continue
            received, begin, read = (reader[k] for k in ("received_us", "begin_us", "read_end_us"))
            if not received <= begin <= read <= timing["drain_us"] <= standby:
                incomplete.append("impossible received/BEGIN/READ/drain/readback order")
                continue
            # ADR 513/516 bound last READ inside the guard, not before its start.
            if (received > due - MINUTE_US or begin - received > 2_000_000
                    or read - begin > 8_000_000 or read + 1_000_000 > due):
                failures.append("last dedup READ guard bound not established")
    return decision(failures, incomplete)


def allocate_step(name: str, begin: int, end: int, timing: dict[str, Any]) -> dict[str, int | str]:
    """Conservative window intersections. Pre/post work cannot donate to short."""
    due, start, finish, standby = (timing[k] for k in
                                 ("due_us", "round_start_us", "round_end_us", "standby_end_us"))
    return {"name": name,
            "dispatch_us": max(0, min(end, start) - max(begin, due)),
            "short_us": max(0, min(end, finish) - max(begin, start)),
            "standby_us": max(0, min(end, standby) - max(begin, finish)),
            "default_rule": "short"}


def check_steps(records: list[dict[str, Any]], timing: dict[str, Any]) -> dict[str, Any]:
    failures: list[str] = []
    incomplete: list[str] = []
    required = {"preflight", "final_inventory", "reader_drain", "primary_log", "standby_log", "post_drop_canary_scans"}
    seen = set()
    for record in records:
        if (not isinstance(record, dict) or not {"name", "start_us", "end_us", "ok"} <= set(record)
                or type(record["start_us"]) is not int or type(record["end_us"]) is not int
                or record["start_us"] > record["end_us"] or type(record["ok"]) is not bool):
            incomplete.append("invalid step evidence")
            continue
        name, begin, end = (record[k] for k in ("name", "start_us", "end_us"))
        seen.add(name)
        due, start, finish, standby = (timing[k] for k in
                                     ("due_us", "round_start_us", "round_end_us", "standby_end_us"))
        if not record["ok"]:
            failures.append("privacy incident/CLOSED: " + name)
        if name == "forward_create_attach" and begin <= standby and end >= due:
            failures.append("forward DDL in due..standby window")
        if name == "preflight" and end > start:
            incomplete.append("preflight not complete before round")
        if name == "reader_drain" and not start <= begin <= end <= timing["first_detach_us"]:
            incomplete.append("drain outside short window")
        if name == "final_inventory" and not timing["detach_ends_us"][-1] <= begin <= end <= timing["drop_us"]:
            incomplete.append("inventory outside short window")
        if name == "primary_log" and not timing["drop_us"] <= begin <= end <= finish:
            incomplete.append("primary log outside short window")
        if name == "standby_log" and (not finish <= begin <= end <= standby or record.get("replay_ge_commit") is not True):
            incomplete.append("standby log without replay or outside standby window")
        if name == "post_drop_canary_scans" and begin < standby:
            incomplete.append("canary scan before standby readback")
        if name in ("checkpoint", "reset_statistics", "telemetry_cleanup_slot"):
            failures.append("forbidden checkpoint/telemetry side effect")
        # Unlisted and instrumenting work is charged to short, never extra budget.
        if name not in required | {"forward_create_attach", "log_archive", "checkpoint_telemetry", "clock_monitor", "evidence"} and not start <= begin <= end <= finish:
            incomplete.append("unlisted step must fit short window: " + name)
        if name == "log_archive" and begin < standby:
            incomplete.append("archive copy before standby boundary")
    if required - seen:
        incomplete.append("missing gating steps: " + ", ".join(sorted(required - seen)))
    return decision(failures, incomplete)
