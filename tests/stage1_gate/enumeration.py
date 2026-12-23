#!/usr/bin/env python3
"""PREPARED ONLY: F3 direct-API enumeration timing on its own disposable stack.

--help/--list are offline. Run only after the owner's load-resume signal.
No product cost/limiter changes; no retries or discarded 429/503 samples.
"""
from __future__ import annotations

import argparse
import http.client
import json
import random
import runpy
import shlex
import time
import uuid
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
OPERATIONS = {"login": ("/api/auth/login", 401), "register": ("/api/auth/register", 202),
              "recovery": ("/api/auth/recovery", 202)}
LIMITS = runpy.run_path(str(HERE / "enumeration_limits.py"))
STATS = runpy.run_path(str(HERE / "enumeration_statistics.py"))
statistics = STATS["statistics"]
ORDER_SEED = 120110


class InvalidRun(RuntimeError):
    """Only fixed diagnostic fields may cross the evidence boundary."""
    def __init__(self, reason: str, *, operation: str | None = None, status: int | None = None) -> None:
        super().__init__(f"invalid sample: {operation or 'run'} HTTP {status or 'n/a'} ({reason})")
        self.details: dict[str, Any] = {"reason": reason, "operation": operation, "http_status": status}


def invalid_result(error: Exception, plan: dict[str, Any]) -> dict[str, Any]:
    details = error.details if isinstance(error, InvalidRun) else {"reason": "stack-or-fixture", "error_type": type(error).__name__}
    return {"kind": "stage1-enumeration", "stage_verdict": None, "classification": "invalid-run",
            "invalid": details, "results": [], "budget_plan": plan}


def block_order(start: int, count: int, rng: random.Random) -> list[tuple[str, int]]:
    requests = [(kind, index) for index in range(start, start + count)
                for kind in ("existing", "nonexisting")]
    rng.shuffle(requests)
    return requests


def prefix(index: int) -> str:
    if not 0 <= index < 65536:
        raise ValueError("unique IPv4 prefix range exceeded")
    return f"10.{index // 256}.{index % 256}.1"


def address(tag: str, operation: str, phase: str, index: int, kind: str) -> str:
    return f"en-{tag}-{operation}-{phase}-{index}-{kind[0]}@example.test"


def seed(stack: Any, support: dict[str, Any], tag: str, samples: int, warmup: int,
         operations: tuple[str, ...] = tuple(OPERATIONS)) -> None:
    operations = LIMITS["validate_operations"](operations)
    # One real registration establishes a compatible pepper/hash; clone real columns in bulk.
    if stack.sql('SELECT count(*) FROM public."user";') != "0":
        raise RuntimeError("enumeration requires its own empty fresh-stack database")
    source = support["person"](stack, "enumeration-source", tag)
    source_id = support["fixture_uuid"](source.user_id)
    for operation in operations:
        for phase, count in (("warmup", warmup), ("measured", samples)):
            stack.sql(f"""WITH users AS (
              INSERT INTO public."user"(email,email_canonical)
              SELECT email,email FROM (
                SELECT 'en-{tag}-{operation}-{phase}-'||i||'-e@example.test' AS email
                FROM generate_series(0,{count - 1}) AS i) addresses RETURNING id
            ) INSERT INTO public.authenticator(user_id,kind,secret,pepper_kid)
              SELECT users.id,a.kind,a.secret,a.pepper_kid FROM users CROSS JOIN public.authenticator a
              WHERE a.user_id='{source_id}' AND a.kind='password';""")
    support["REDACTOR"].remember({"email": source.email})
    stack.wait_outbox_quiet()


def drain_budget(queued: int, poll_seconds: int) -> int:
    if queued < 0 or poll_seconds <= 0:
        raise ValueError("invalid outbox queue/poll calibration")
    return queued * poll_seconds + 60


def drain_outbox(stack: Any, poll_seconds: int) -> None:
    """Untimed bounded drain, sized from the current queue and calibrated poll period."""
    query = "SELECT count(*) FROM public.notification_outbox WHERE state IN ('pending','deferred','sending');"
    queued = int(stack.sql(query))
    deadline = time.monotonic() + drain_budget(queued, poll_seconds)
    progress_at = time.monotonic()
    while queued:
        now = time.monotonic()
        if now >= deadline:
            raise InvalidRun("outbox-drain")
        if now - progress_at >= 25:
            print("WIP | role=developer | phase=verify | action=enumeration untimed outbox drain", flush=True)
            progress_at = now
        time.sleep(poll_seconds)
        queued = int(stack.sql(query))


def sample(connection: http.client.HTTPConnection, origin: str, operation: str, email: str, ip: str) -> float:
    path, expected = OPERATIONS[operation]
    body = json.dumps({"email": email, **({"password": "enumeration-wrong-password"} if operation == "login" else {})}).encode()
    headers = {"Origin": origin, "Content-Type": "application/json", "X-Forwarded-For": ip,
               "User-Agent": "stage1-enumeration", "Connection": "keep-alive"}
    started = time.perf_counter()
    try:
        connection.request("POST", path, body=body, headers=headers)
        response = connection.getresponse()
        raw = response.read()
    except (OSError, http.client.HTTPException) as error:
        raise InvalidRun("transport", operation=operation) from error
    elapsed = (time.perf_counter() - started) * 1000
    # Validation and pacing are deliberately outside the measured interval.
    if response.status != expected:
        raise InvalidRun("http-status", operation=operation, status=response.status)
    if operation == "login":
        try:
            payload = json.loads(raw)
        except (ValueError, UnicodeError) as error:
            raise InvalidRun("response-json", operation=operation, status=response.status) from error
        if not isinstance(payload, dict) or payload.get("code") != "invalid_credentials":
            raise InvalidRun("login-code", operation=operation, status=response.status)
        time.sleep(0.07)  # AFTER completion: verification completions cannot bunch at >15/s.
    if "no-store" not in (response.getheader("Cache-Control") or ""):
        raise InvalidRun("cache", operation=operation, status=response.status)
    return elapsed


def acquire(stack: Any, connection: http.client.HTTPConnection, tag: str, operation: str,
            run: str, count: int, warmup: int, request_index: int,
            rng: random.Random, completed: dict[str, Any]) -> tuple[dict[str, Any], int]:
    values = {kind: [0.0] * count for kind in ("existing", "nonexisting")}
    raw: list[dict[str, Any]] = []
    progress_at = time.monotonic()
    for phase, size in (("warmup", warmup), ("measured", count)):
        address_phase = phase if run == "e2e" else f"{run}-{phase}"
        completed[phase] = {kind: 0 for kind in values}
        for start in range(0, size, STATS["BLOCK_SIZE"]):
            for kind, index in block_order(start, min(STATS["BLOCK_SIZE"], size - start), rng):
                elapsed = sample(connection, stack.origin, operation,
                                 address(tag, operation, address_phase, index, kind), prefix(request_index))
                request_index += 1
                completed[phase][kind] += 1
                if phase == "measured":
                    values[kind][index] = elapsed
                    raw.append({"block_id": start // STATS["BLOCK_SIZE"], "pair_index": index,
                                "class": kind, "elapsed_ms": elapsed, "acquisition_order": len(raw)})
            if time.monotonic() - progress_at >= 25 or start + STATS["BLOCK_SIZE"] >= size:
                print(f"WIP | role=developer | phase=verify | action=enumeration {operation} {run} {phase} pairs={min(start + 10, size)}", flush=True)
                progress_at = time.monotonic()
    row = {"operation": operation, "run": run, "class_mapping": {
        "existing": "existing" if run == "e2e" else "nonexisting", "nonexisting": "nonexisting"},
        **statistics(values["existing"], values["nonexisting"], minimum=1000 if run == "e2e" else 200),
        "samples": raw}
    return row, request_index


def execute(stack: Any, support: dict[str, Any], samples: int, warmup: int,
            aa_runs: int = 3, aa_samples: int = 200,
            operations: tuple[str, ...] = tuple(OPERATIONS)) -> dict[str, Any]:
    plan = LIMITS["budget_plan"](samples, warmup, aa_runs, aa_samples, operations)
    try:
        calibration = LIMITS["calibrate"]()
    except ValueError as error:
        raise InvalidRun("calibration") from error
    tag = uuid.uuid4().hex[:12]
    seed(stack, support, tag, samples, warmup, operations)
    port = int(stack.state["METRILARK_LIVE_API_PORT"])
    connection = http.client.HTTPConnection("127.0.0.1", port, timeout=35)
    rows: list[dict[str, Any]] = []
    aa: list[dict[str, Any]] = []
    completed: dict[str, Any] = {}
    request_index = 0
    rng = random.Random(ORDER_SEED)
    try:
        for run, count in [(f"aa{index + 1}", aa_samples) for index in range(aa_runs)] + [("e2e", samples)]:
            completed[run] = {}
            for operation in operations:
                completed[run][operation] = {}
                row, request_index = acquire(stack, connection, tag, operation, run, count, warmup,
                                             request_index, rng, completed[run][operation])
                (rows if run == "e2e" else aa).append(row)
                drain_outbox(stack, calibration["mail_poll_seconds"])
        for row in rows:
            diagnostics = STATS["aa_diagnostics"]([item for item in aa if item["operation"] == row["operation"]])
            row["ab_classification"] = row["classification"]
            row.update(diagnostics)
            row["classification"] = STATS["combine_classification"](row["ab_classification"], bool(row["aa_bias_runs"]))
            row["classification_reason"] = "A/A bias" if row["aa_bias_runs"] else "E2E CI"
            if row["ab_classification"] == "fail" and not row["aa_bias_runs"]:
                row["candidate_finding"] = {"kind": "product", "what": "F3/F5 enumeration CI lower bound above p50/p95 tolerance",
                                            "where": "API auth operation; fresh independent review required"}
    except InvalidRun as error:
        error.details = {**error.details, "completed_counts": completed}
        raise
    finally:
        connection.close()
    overall = "fail" if any(row["classification"] == "fail" for row in rows) else (
        "pass" if all(row["classification"] == "pass" for row in rows) else "inconclusive")
    return {"kind": "stage1-enumeration", "stage_verdict": None, "units": "milliseconds", "classification": overall,
            "operations": list(operations),
            "quantile_method": "Harrell-Davis, exact regularized-incomplete-beta weights",
            "acquisition": {"seed": ORDER_SEED, "block_size_per_class": STATS["BLOCK_SIZE"],
                            "order": "balanced classes shuffled within each block", "warmup_discarded": True},
            "calibration": calibration, "budget_plan": plan, "warmup_in_statistics": False,
            "aa_calibration_status": "biased" if any(row["aa_bias_runs"] for row in rows) else (
                "pass" if all(row["aa_calibration_status"] == "pass" for row in rows) else "inconclusive"),
            "aa_results": aa, "results": rows}


def parse_operations(value: str) -> tuple[str, ...]:
    try:
        return LIMITS["validate_operations"](tuple(part.strip() for part in value.split(",")))
    except ValueError as error:
        raise argparse.ArgumentTypeError(str(error)) from error


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--state-dir", type=Path)
    parser.add_argument("--output-dir", type=Path)
    parser.add_argument("--samples", type=int, default=1000)
    parser.add_argument("--warmup", type=int, default=10)
    parser.add_argument("--aa-runs", type=int, default=3)
    parser.add_argument("--aa-samples", type=int, default=200)
    parser.add_argument("--operations", type=parse_operations, default=tuple(OPERATIONS),
                        help="comma-separated subset of login,register,recovery (default: all three)")
    parser.add_argument("--list", action="store_true")
    args = parser.parse_args()
    try:
        plan = LIMITS["budget_plan"](args.samples, args.warmup, args.aa_runs, args.aa_samples, args.operations)
        calibration = LIMITS["calibrate"]()
    except ValueError as error:
        parser.error(str(error))
    if args.list:
        print(json.dumps({"operations": {name: OPERATIONS[name] for name in args.operations},
                          "budget_plan": plan, "calibration": calibration,
                          "prepared_only": True, "fresh_stack_required": True}, indent=2))
        return 0
    if not args.state_dir or not args.output_dir:
        parser.error("--state-dir and --output-dir are required for execution")
    print("enumeration startup time plan: " + json.dumps(plan), flush=True)
    command = "python3 -I tests/stage1_gate/enumeration.py " + shlex.join([
        "--state-dir", str(args.state_dir), "--output-dir", str(args.output_dir),
        "--samples", str(args.samples), "--warmup", str(args.warmup),
        "--aa-runs", str(args.aa_runs), "--aa-samples", str(args.aa_samples),
        "--operations", ",".join(args.operations)])
    support = runpy.run_path(str(HERE / "support.py"))
    try:
        result = execute(support["Stack"](args.state_dir), support, args.samples, args.warmup,
                         args.aa_runs, args.aa_samples, args.operations)
    except Exception as error:
        # Never serialize body, fixture address, cookie, hash, SQL stderr or exception text.
        result = invalid_result(error, plan)
        print("enumeration invalid-run: " + json.dumps(result["invalid"]), flush=True)
    result["command"] = command
    args.output_dir.mkdir(parents=True, exist_ok=True)
    (args.output_dir / "enumeration-results.json").write_text(json.dumps(result, indent=2) + "\n")
    table = ["operations: " + ",".join(args.operations),
             "time plan: " + json.dumps(plan["runtime_estimate_seconds"]),
             "run operation | N class A/B | p50 A/B | p95 A/B | p99 A/B | classification",
             "A/A: both classes nonexisting; E2E: A existing, B nonexisting; signed shifts A-B.",
             "CI95 pointwise; absolute intervals are the image of signed percentile intervals."]
    for row in result.get("aa_results", []) + result["results"]:
        table.append(f"{row['run']} {row['operation']} | {row['existing']['N']}/{row['nonexisting']['N']} | " +
                     " | ".join(f"{row['existing']['p' + str(q)]:.3f}/{row['nonexisting']['p' + str(q)]:.3f}" for q in (50, 95, 99)) +
                     f" | {row['classification'].upper()}")
        for quantile, shift in row["shifts"].items():
            table.append(f"  {quantile} signed delta={shift['signed_delta_ms']:.3f} CI95={shift['signed_ci95_ms']} "
                         f"abs delta={shift['absolute_delta_ms']:.3f} CI95={shift['absolute_ci95_ms']}")
        if "ab_classification" in row:
            table.append(f"  AB={row['ab_classification'].upper()} AA calibration={row['aa_calibration_status'].upper()} "
                         f"reason={row['classification_reason']} AA statuses={json.dumps(row['aa_classifications'])} "
                         f"bias runs={row['aa_bias_runs']} warnings={row['aa_warnings']}")
    if "invalid" in result:
        table.append("invalid-run: " + json.dumps(result["invalid"]))
    table.append("overall: " + result["classification"].upper())
    table.append("command: " + command)
    (args.output_dir / "enumeration-results.txt").write_text("\n".join(table) + "\n")
    print("\n".join(table), flush=True)
    return 1 if result.get("classification") == "invalid-run" or any(row["classification"] != "pass" for row in result["results"]) else 0


if __name__ == "__main__":
    raise SystemExit(main())
