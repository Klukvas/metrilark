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

import argparse
from datetime import datetime, timezone
import hashlib
import json
from pathlib import Path
import re
import subprocess
import time
from typing import Any

from c_attempt3_evidence import Journal, read_journal
from c_attempt3_validation import check_causality, check_drain, check_catalog, check_canaries, check_witness_windows, check_reader_roster, check_wall_anchors
from c_clock_classifier import DOMAINS, classify_clocks, decision
from c_clock_session import ClockSession
from c_phase_rules import HARNESS_STEPS, check_phases, check_plan, check_steps
from freeze import source_hashes
from runtime import PROJECT, ROOT, owned

ADR = ROOT.parents[1] / "docs/adr/0001-durable-ingestion-log.md"


def sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def verify_freeze(path: Path, expected_hash: str) -> list[str]:
    """Verify externally supplied sealed physical freeze; never create/update it."""
    try:
        if len(expected_hash) != 64 or sha256(path) != expected_hash:
            return ["freeze SHA-256 mismatch"]
        manifest = json.loads(path.read_text())
        if (manifest.get("schema_version") != 4
                or manifest.get("status") != "FROZEN_BEFORE_PHYSICAL_ATTEMPT3"
                or manifest.get("purpose") != "C_PHYSICAL_ATTEMPT3"
                or manifest.get("source_sha256") != source_hashes()
                or manifest.get("adr_sha256") != sha256(ADR)
                or manifest.get("harness_steps") != list(HARNESS_STEPS)):
            return ["physical freeze purpose/source/ADR/phase plan mismatch"]
        files = manifest.get("file_hashes", {})
        binary_path, binary_hash = manifest.get("binary_path"), manifest.get("binary_sha256")
        if (binary_path != "target/release/journal-spike"
                or not isinstance(binary_hash, str) or re.fullmatch(r"[0-9a-f]{64}", binary_hash) is None
                or not files or files.get(binary_path) != binary_hash):
            return ["physical freeze binary/evidence hashes missing"]
        for relative, expected in files.items():
            if Path(relative).is_absolute() or ".." in Path(relative).parts or sha256(ROOT / relative) != expected:
                return ["physical freeze binary/evidence changed: " + relative]
    except (OSError, ValueError, TypeError, AttributeError):
        return ["missing/invalid physical freeze"]
    return []


def docker_preflight() -> str:
    """Read-only, future-run-only checks. Require absence of ALL CI containers."""
    listing = subprocess.run(["docker", "ps", "-a", "--format", "{{json .}}"],
                             check=True, capture_output=True, text=True, timeout=10)
    containers = [json.loads(line) for line in listing.stdout.splitlines()]
    if any("metrilark-ci" in json.dumps(row) for row in containers):
        raise RuntimeError("INCOMPLETE metrilark-ci container exists")
    listing = subprocess.run(["docker", "ps", "-q", "--filter",
                              f"label=com.docker.compose.project={PROJECT}",
                              "--filter", "label=com.docker.compose.service=primary"],
                             check=True, capture_output=True, text=True, timeout=10)
    ids = listing.stdout.split()
    if len(ids) != 1:
        raise RuntimeError("INCOMPLETE exactly one existing running primary required")
    inspected = subprocess.run(["docker", "inspect", ids[0]], check=True,
                               capture_output=True, text=True, timeout=10)
    info = json.loads(inspected.stdout)[0]
    labels = info["Config"]["Labels"]
    if (not info["State"]["Running"] or labels.get("com.docker.compose.project") != PROJECT
            or labels.get("com.docker.compose.service") != "primary"
            or labels.get("metrilark.spike.owner") != "journal-210"):
        raise RuntimeError("INCOMPLETE primary identity mismatch")
    return info["Id"]


def one_mark(records: list[dict[str, Any]], kind: str) -> dict[str, Any]:
    rows = [row["data"] for row in records if row["kind"] == kind]
    if len(rows) != 1:
        raise ValueError("missing/duplicate raw mark: " + kind)
    return rows[0]


def phase_timing(records: list[dict[str, Any]]) -> dict[str, Any]:
    """Contemporaneous raw marks are authoritative; never use final native timing."""
    state = one_mark(records, "round_start")
    end = one_mark(records, "round_end")["end_us"]
    detaches = [row["data"] for row in records if row["kind"] == "detach"]
    if len(detaches) != 2 or len({row["leaf"] for row in detaches}) != 2:
        raise ValueError("missing/duplicate leaf DETACH marks")
    steps = [row["data"] for row in records if row["kind"] == "step"]
    def step(name: str) -> dict[str, Any]:
        rows = [row for row in steps if row.get("name") == name]
        if len(rows) != 1:
            raise ValueError("missing/duplicate step: " + name)
        return rows[0]
    if check_reader_roster(records):
        raise ValueError("incomplete reader admission roster")
    readers = [row["data"] for row in records if row["kind"] == "reader_read"]
    if not readers or len({row["writer"] for row in readers}) != len(readers):
        raise ValueError("missing/duplicate reader marks")
    starts = [row["start_us"] for row in detaches]
    waits = [row["wait_us"] for row in detaches]
    # Restart/FINALIZE has its own original leaf deadline, outside excluded waits.
    for row, deadline in zip(detaches, state["leaf_deadlines_us"]):
        if not row["end_us"] <= row["completed_us"]:
            raise ValueError("invalid raw leaf completion/deadline")
    return {"due_us": one_mark(records, "due_anchor")["due_us"],
            "round_start_us": state["start_us"], "round_end_us": end,
            "round_deadline_us": state["deadline_us"], "leaf_deadlines_us": state["leaf_deadlines_us"],
            "detach_waits_us": waits, "detach_starts_us": starts,
            "detach_ends_us": [row["end_us"] for row in detaches], "first_detach_us": starts[0],
            "readers": [{key: row[key] for key in ("received_us", "begin_us", "read_end_us")} for row in readers],
            "drain_us": step("reader_drain")["end_us"],
            "inventory_us": step("final_inventory")["end_us"],
            "drop_us": one_mark(records, "drop_start")["start_us"],
            "standby_end_us": one_mark(records, "standby_end")["end_us"],
            "short_us": end - state["start_us"] - sum(waits)}


LOG_PATTERN = re.compile(r"(?:WARNING|ERROR|FATAL).*\b(?:truncate|truncating|remove|removing|unlink|unlinking)\b", re.I)


def collect_log(folder: Path, node: str, identifier: str, since_ns: int, label: str) -> dict[str, Any]:
    since = datetime.fromtimestamp(since_ns / 1e9, timezone.utc).isoformat()
    captured = subprocess.run(["docker", "logs", "--since", since, identifier],
                              capture_output=True, text=True, timeout=10)
    body = captured.stdout + captured.stderr
    filename = f"{node}-server-{label}.log"
    with (folder / "raw" / filename).open("x") as target:
        target.write(body)
        target.flush()
    if captured.returncode:
        raise RuntimeError("INCOMPLETE log collection: " + node)
    return {"ok": not any(LOG_PATTERN.search(line) for line in body.splitlines()),
            "raw_file": filename, "since_utc": since}


def collect_logs(folder: Path, primary: str, since_ns: int) -> list[str]:
    """Late archive can only downgrade; gating copies were read in their windows."""
    failures = []
    for node, identifier in (("primary", primary), ("standby", owned("standby"))):
        if not collect_log(folder, node, identifier, since_ns, "archive")["ok"]:
            failures.append("privacy incident/CLOSED: late truncate/remove log warning: " + node)
    return failures


def classify_raw(folder: Path, monitors: dict[str, Any], problems: list[str]) -> dict[str, Any]:
    records, errors = read_journal(folder / "raw" / "lifecycle.jsonl")
    wall_problems = check_wall_anchors(records, monitors)
    incomplete = (problems + errors + check_causality(records)
                  + check_reader_roster(records) + wall_problems)
    native_rows = [row["data"] for row in records if row["kind"] == "native_result"]
    native = native_rows[0] if len(native_rows) == 1 else {}
    if len(native_rows) != 1:
        incomplete.append("missing/duplicate raw native result")
    steps = [row["data"] for row in records if row["kind"] == "step"]
    try:
        received = [row["data"]["actual_received_utc_ns"] for row in records if row["kind"] == "reader_read"]
        standby = one_mark(records, "standby_end")["actual_readback_utc_ns"]
    except (KeyError, TypeError, ValueError):
        received, standby = [], 0
    # Contradictory wall anchors cannot establish an observed coverage breach.
    # Monitor-local threshold failures remain authoritative and still yield FAIL.
    clocks = classify_clocks(monitors, [] if wall_problems else received,
                             0 if wall_problems else standby)
    timing: dict[str, Any] = {}
    try:
        timing = phase_timing(records)
        phases = check_phases(HARNESS_STEPS, timing)
        step_result = check_steps(steps, timing)
    except (KeyError, TypeError, ValueError):
        phases = decision([], ["missing native phase evidence"])
        step_result = decision([], ["missing step windows"])
    raw_failures = []
    try:
        state = one_mark(records, "round_start")
        detaches = [row["data"] for row in records if row["kind"] == "detach"]
        for detach, deadline in zip(detaches, state["leaf_deadlines_us"]):
            if detach["completed_us"] > deadline:
                raw_failures.append("original leaf deadline exceeded including FINALIZE/restart")
        commits = [row["data"] for row in records if row["kind"] == "drop_commit"]
        primary_gate = next(step for step in steps if step["name"] == "primary_log")
        standby_gate = next(step for step in steps if step["name"] == "standby_log")
        if (len(commits) != 2 or {row["leaf"] for row in commits} != {row["leaf"] for row in detaches}
                or any(not timing["drop_us"] <= row["committed_us"] <= primary_gate["start_us"] for row in commits)):
            incomplete.append("missing/contradictory raw DROP COMMIT marks")
        replay = one_mark(records, "standby_replay")
        def lsn(value: str) -> int:
            high, low = value.split("/")
            return int(high, 16) * 2**32 + int(low, 16)
        if (lsn(replay["replay"][0][0]) < lsn(replay["fence_lsn"])
                or replay["replay"][0][1] != "true"
                or not timing["round_end_us"] <= replay["observed_us"] <= standby_gate["start_us"]):
            incomplete.append("standby log/readback lacks raw replay >= commit LSN")
    except (KeyError, TypeError, ValueError, StopIteration, IndexError):
        incomplete.append("missing/invalid raw COMMIT/replay/deadline evidence")
    log_failures = []
    for label in ("gate", "archive"):
        for node in ("primary", "standby"):
            try:
                body = (folder / "raw" / f"{node}-server-{label}.log").read_text()
                if any(LOG_PATTERN.search(line) for line in body.splitlines()):
                    log_failures.append(f"privacy incident/CLOSED: raw {node} {label} truncate/remove warning")
            except OSError:
                incomplete.append(f"missing raw {node} {label} log")
    for step in steps:
        if step.get("name") in ("primary_log", "standby_log"):
            try:
                filename = step["evidence"]["raw_file"]
                if filename not in ("primary-server-gate.log", "standby-server-gate.log"):
                    raise ValueError("invalid log path")
                body = (folder / "raw" / filename).read_text()
                if any(LOG_PATTERN.search(line) for line in body.splitlines()):
                    log_failures.append("privacy incident/CLOSED: raw truncate/remove log warning")
            except (KeyError, OSError, ValueError):
                incomplete.append("missing raw gating log")
    # Missing final snapshots never erase incidents already persisted as steps.
    failures = raw_failures + log_failures + ["privacy incident/CLOSED: " + str(step.get("name"))
                               for step in steps if step.get("ok") is False]
    def absorb(summary: dict[str, Any]) -> None:
        failures.extend(summary["failures"])
        incomplete.extend(summary["incomplete"])

    try:
        absorb(check_drain(next(step for step in steps if step["name"] == "reader_drain")))
    except (KeyError, TypeError, StopIteration):
        incomplete.append("missing/invalid raw drain evidence")
    try:
        scan = next(step for step in steps if step["name"] == "post_drop_canary_scans")
        absorb(check_canaries(one_mark(records, "expected_canaries"), scan))
    except (KeyError, TypeError, ValueError, StopIteration):
        incomplete.append("missing/invalid raw canary evidence")
    try:
        import c_readback
        inventory = next(step for step in steps if step["name"] == "final_inventory")
        objects = inventory["objects"]
        if not c_readback.same_inventory(inventory["draft"], objects):
            failures.append("privacy incident/CLOSED: raw final inventory mismatch/empty/incomplete")
    except (KeyError, TypeError, ValueError, StopIteration):
        objects = []
        incomplete.append("missing/invalid raw inventory")
    for kind, standby_node in (("round_end", False), ("standby_end", True)):
        try:
            row = one_mark(records, kind)
            catalog = check_catalog(row["catalog"], objects)
            absorb(catalog)
            lower = (one_mark(records, "standby_replay")["observed_us"] if standby_node else
                     max(mark["data"]["committed_us"] for mark in records if mark["kind"] == "drop_commit"))
            incomplete += check_witness_windows(row, lower, row["end_us"], "standby" if standby_node else "primary")
            if objects:
                readback = c_readback.classify(objects, row["native"], row["sql"], catalog["gone"], standby=standby_node)
                # Raw counts/owners determine catalog failure; missing data alone
                # is INCOMPLETE and cannot erase independent observed incidents.
                failures += [reason for reason in readback["reasons"] if reason != "catalog objects remain"]
                incomplete += readback["incomplete"]
        except (KeyError, TypeError, ValueError, IndexError):
            incomplete.append("missing/invalid raw readback: " + kind)
    for summary in (clocks, phases, step_result):
        failures += summary["failures"]
        incomplete += summary["incomplete"]
    return {**decision(failures, incomplete), "clock_summary": clocks, "phase_summary": phases,
            "step_summary": step_result, "timed_load_allowed": False,
            "native_status": native.get("status", "NOT_RUN")}


def execute_physical(folder: Path, primary: str, *, sidecar_config: Any = None) -> dict[str, Any]:
    import c_lifecycle
    import c_runtime

    original_output = (c_runtime.OUTPUT, c_lifecycle.OUTPUT)
    c_runtime.OUTPUT, c_lifecycle.OUTPUT = folder, folder
    session = (ClockSession(folder, primary) if sidecar_config is None else
               ClockSession(folder, primary, sidecar_config=sidecar_config))
    journal = None
    problems: list[str] = []
    started_ns = time.time_ns()
    archive_failures: list[str] = []
    try:
        journal = Journal(folder)
        session.start()
        journal.emit("runner_start", {"started_utc_ns": time.time_ns()})
        # Native return values are not used by the classifier. All evidence must
        # have reached the append-only journal during the operation itself.
        c_lifecycle.run(continuous_clock=True, emit=journal.emit,
                        log_gate=lambda node, replay: collect_log(
                            folder, node, primary if node == "primary" else owned("standby"), started_ns, "gate"))
        archive_start = time.monotonic_ns() // 1000
        archive_failures = collect_logs(folder, primary, started_ns)
        journal.emit("step", {"name": "log_archive", "start_us": archive_start,
                              "end_us": time.monotonic_ns() // 1000, "ok": not archive_failures})
    except Exception as error:
        problems.append(f"physical/monitor/evidence failure: {type(error).__name__}: {error}")
    finally:
        try:
            monitors = session.finish()
        except Exception as error:
            monitors = {domain: [] for domain in DOMAINS}
            problems.append(f"monitor shutdown failure: {type(error).__name__}: {error}")
        try:
            if journal is not None:
                journal.close()
                if journal.failed:
                    problems.append("raw evidence write failure")
        except OSError:
            problems.append("raw evidence close failure")
        c_runtime.OUTPUT, c_lifecycle.OUTPUT = original_output
    result = classify_raw(folder, monitors, problems)
    return {**result, **decision(result["failures"] + archive_failures, result["incomplete"]),
            "monitor_namespace_proofs": getattr(session, "namespace_proofs", {})}


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--freeze", type=Path, required=True)
    parser.add_argument("--freeze-sha256", required=True)
    parser.add_argument("--execute-physical-attempt3", action="store_true")
    args = parser.parse_args(argv)
    problems = verify_freeze(args.freeze, args.freeze_sha256)
    if not args.execute_physical_attempt3:
        problems.append("explicit --execute-physical-attempt3 required")
    if problems:
        print(json.dumps({"status": "BLOCKED", "problems": problems}))
        return 2
    plan = check_plan(HARNESS_STEPS)
    if plan["status"] != "PASS":
        print(json.dumps({**plan, "execution": "NOT_RUN", "timed_load_allowed": False}))
        return 2
    folder = ROOT / "results/2-10c-physical-attempt3"
    try:
        primary = docker_preflight()
        # Recheck immediately before starting monitors, not only at CLI entry.
        if verify_freeze(args.freeze, args.freeze_sha256):
            print(json.dumps({"status": "BLOCKED", "problems": ["freeze changed during preflight"]}))
            return 2
        folder.mkdir(exist_ok=False)
        (folder / "raw").mkdir()
        result = execute_physical(folder, primary)
        if verify_freeze(args.freeze, args.freeze_sha256):
            result = {**result, **decision(result["failures"], result["incomplete"]
                                          + ["freeze changed during execution"])}
    except Exception as error:
        print(json.dumps({"status": "INCOMPLETE", "execution_error": str(error)}))
        return 2
    result = {**result, "freeze_sha256": args.freeze_sha256,
              "raw_sha256": {p.name: sha256(p) for p in (folder / "raw").iterdir()}}
    with (folder / "attempt3-result.json").open("x") as target:
        json.dump(result, target, indent=2)
        target.write("\n")
    print(json.dumps(result))
    return 0 if result["status"] == "PASS" else 2


if __name__ == "__main__":
    raise SystemExit(main())
