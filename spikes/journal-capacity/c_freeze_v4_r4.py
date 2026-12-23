"""Append-only v4-r4 preparation, including semantic attempt2 cleanup."""
from __future__ import annotations

import ast
from dataclasses import asdict
import hashlib
import json
from pathlib import Path
import subprocess
import time
from typing import Any

import c_attempt2_cleanup_r3 as cleanup
import c_freeze_v4 as previous
import c_phase_rules as phases
from c_runtime import NamedPg
from diagnose_c import COMPOSE, validate_saved_runtime
from freeze import RESOURCES, SEED, source_hashes
from runtime import ROOT, command, digest

OUTPUT = previous.OUTPUT
PREFIX = "freeze-v4-r4-"
MANIFEST = OUTPUT / "preparation-freeze-v4-r4.json"


def descriptors() -> dict[str, Any]:
    sources = source_hashes()
    decision = ast.get_docstring(ast.parse((ROOT / "c_physical_attempt3.py").read_text()), clean=False)
    if decision is None:
        raise ValueError("BLOCKED: orchestrator decision absent")
    binary = ROOT / "target/release/journal-spike"
    return {"adr_sha256": digest(ROOT.parents[1] / "docs/adr/0001-durable-ingestion-log.md"),
            "harness_steps": list(phases.HARNESS_STEPS),
            "phase_rules": json.loads(json.dumps([asdict(rule) for rule in phases.RULES])),
            "step_rules": json.loads(json.dumps(phases.STEP_RULES)),
            "bound_terms": json.loads(json.dumps(phases.BOUND_TERMS)),
            "orchestrator_decision_verbatim": decision,
            "orchestrator_decision_sha256": hashlib.sha256(decision.encode()).hexdigest(),
            "constants": json.loads(json.dumps({module.__name__: {key: value for key, value in vars(module).items()
                if key.isupper() and isinstance(value, (str, int, tuple, dict))}
                for module in (previous.monitor, previous.classifier)}, default=sorted)),
            "ntp": {"source": previous.monitor.SOURCE, "method": previous.monitor.METHOD,
                    "live_probe": "NOT_RUN; monitor starts only in explicitly authorized physical run"},
            "binary_path": str(binary.relative_to(ROOT)), "binary_sha256": digest(binary),
            "binary_build_command": previous.BUILD,
            "binary_build_inputs_sha256": {key: value for key, value in sources.items()
                if key.startswith("src/") or key in ("Cargo.toml", "Cargo.lock")},
            "resources": RESOURCES, "seed": SEED}


def readiness_blockers(live: dict[str, Any]) -> list[str]:
    blockers = [live["error"]] if live.get("error") else []
    for name in ("cleanup", "show", "binary_sessions", "fixtures", "full_seed", "verification", "historical_validation", "refusals"):
        if live.get(name, {}).get("status") != "PASS":
            blockers.append(name + ": " + json.dumps(live.get(name, {}).get("blockers", ["NOT_PASS"])))
    if not live.get("seed_metadata"):
        blockers.append("current seed metadata missing")
    if not live.get("stopped_volumes_preserved"):
        blockers.append("stopped preserved-volume proof missing")
    return blockers


def historical_validation() -> dict[str, Any]:
    baseline = json.loads((OUTPUT / (PREFIX + "baseline.json")).read_text())
    history = {}
    for name, expected in baseline["historical"].items():
        path = OUTPUT / (name + ".json")
        old = json.loads(path.read_text())
        history[name] = {"sha256": digest(path),
            "manifest_unchanged": digest(path) == expected["sha256"],
            "sha_file_matches": digest(path) == path.with_suffix(".sha256").read_text().split()[0],
            "file_hash_mismatches": [key for key, value in old["file_hashes"].items() if digest(ROOT / key) != value],
            "baseline_file_mismatches": [key for key, value in expected["files"].items() if digest(ROOT / key) != value]}
    source_mismatches = [key for key, value in baseline["preexisting_source_sha256"].items() if digest(ROOT / key) != value]
    passed = not source_mismatches and all(row["manifest_unchanged"] and row["sha_file_matches"]
        and not row["file_hash_mismatches"] and not row["baseline_file_mismatches"] for row in history.values())
    return {"status": "PASS" if passed else "FAIL", "historical": history,
            "preexisting_source_mismatches": source_mismatches}


def refused_without_execution(result: dict[str, Any], *, physical: bool) -> bool:
    message = "explicit --execute-physical-attempt3 required" if physical else "BLOCKED"
    return (result["returncode"] == 2 and message in result["stdout"]
            and not result["performance_started_exists"]
            and not (ROOT / "results/2-10c-physical-attempt3").exists())


def save(name: str, value: Any) -> Path:
    path = OUTPUT / (name + ".json")
    with path.open("x") as target:
        json.dump(value, target, indent=2, sort_keys=True, ensure_ascii=False)
        target.write("\n")
    return path


class QuietWindow(previous.QuietWindow):
    def __init__(self) -> None:
        window = OUTPUT / (PREFIX + "ci-window.json")
        self.started_utc_ns = (json.loads(window.read_text())["started_utc_ns"]
                               if window.exists() else time.time_ns())
        if not window.exists():
            save(PREFIX + "ci-window", {"started_utc_ns": self.started_utc_ns})
        self.deadline = time.monotonic() + max(0, 4 * 3600 - (time.time_ns() - self.started_utc_ns) / 1e9)
        self.samples: list[dict[str, Any]] = []
        print(json.dumps({"quiet_window_start_utc_ns": self.started_utc_ns,
                          "deadline_utc_ns": self.started_utc_ns + 4 * 3600 * 10**9}), flush=True)


def preserved_stopped_runtime(before: list[dict[str, Any]],
                              after: list[dict[str, Any]]) -> bool:
    """Docker inspection may reorder Mounts; every mount field must still match."""
    def mounts(rows: list[dict[str, Any]]) -> dict[str, list[str]]:
        return {row["Id"]: sorted(json.dumps(mount, sort_keys=True) for mount in row["Mounts"])
                for row in rows}
    return (len(before) == len(after) == 3
            and len({row["Id"] for row in before}) == 3
            and len({row["Id"] for row in after}) == 3
            and all(not row["State"]["Running"] for row in after)
            and mounts(before) == mounts(after))


def collect(quiet: QuietWindow) -> dict[str, Any]:
    quiet.wait()
    ids = command(COMPOSE + ["ps", "-aq"]).split()
    before = json.loads(command(["docker", "inspect", *ids]))
    validate_saved_runtime(before)
    standby = next(row for row in before if row["Config"]["Labels"]["com.docker.compose.service"] == "standby")
    command(["docker", "cp", standby["Id"] + ":/var/lib/postgresql/18/docker/PG_VERSION", "-"])
    quiet.wait()
    evidence: dict[str, Any] = {"before": before}
    started = False
    try:
        started = True
        evidence["start_stdout"] = command(COMPOSE + ["start"], timeout=60)
        deadline = time.monotonic() + 60
        while True:
            try:
                with NamedPg() as admin:
                    admin.scalar("SELECT 1")
                break
            except (OSError, EOFError):
                if time.monotonic() >= deadline:
                    raise
                time.sleep(1)
        print("WIP | role=executor | phase=verify | action=semantic cleanup and preserved seed snapshots", flush=True)
        evidence["cleanup"] = cleanup.cleanup(quiet)
        save("attempt2-cleanup-r3", evidence["cleanup"])
        for name, check in (("show", previous.show_writers),
                            ("binary_sessions", previous.binary_sessions),
                            ("seed_metadata", previous.seed_metadata), ("fixtures", previous.fixtures)):
            quiet.wait()
            print("WIP | role=executor | phase=verify | action=" + name, flush=True)
            evidence[name] = check()
            save(PREFIX + name, evidence[name])
        tables = {table: previous.full_hash(table, order, quiet) for table, order in (
            ("dedup_event_key", "accepted_at,environment_id,source_class,event_id"),
            ("dedup_business_key", "accepted_at,environment_id,name,bk_tag,kid"))}
        combined = hashlib.sha256("".join(tables[key]["sha256"] for key in sorted(tables)).encode()).hexdigest()
        original = json.loads((ROOT / "results/stage1-20261113/seed-manifest.json").read_text())
        evidence["full_seed"] = {"status": "PASS" if combined == original["combined_sha256"] else "FAIL",
                                 "full_tables": tables, "combined_sha256": combined}
        save(PREFIX + "full-seed", evidence["full_seed"])
    except Exception as error:
        evidence["error"] = f"{type(error).__name__}: {error}"
    finally:
        if started:
            evidence["stop_stdout"] = command(COMPOSE + ["stop"], timeout=90)
        after = json.loads(command(["docker", "inspect", *ids]))
        evidence["after"] = after
        evidence["stopped_volumes_preserved"] = preserved_stopped_runtime(before, after)
    return evidence


def refusal(arguments: list[str]) -> dict[str, Any]:
    result = subprocess.run(arguments, capture_output=True, text=True, timeout=30)
    return {"command": arguments, "returncode": result.returncode,
            "stdout": result.stdout, "stderr": result.stderr,
            "performance_started_exists": (ROOT / "results/PERFORMANCE_STARTED.json").exists()}


def seal(live: dict[str, Any]) -> dict[str, Any]:
    old = json.loads(previous.MANIFEST.read_text())
    sources = source_hashes()
    blockers = readiness_blockers(live)
    static = json.loads((OUTPUT / (PREFIX + "plan-static.json")).read_text())
    if sources != static["source_sha256"]:
        blockers.append("source/config changed after pre-container static freeze")
    current = descriptors()
    if current != static["descriptors"] or any(old.get(key) != value for key, value in current.items()):
        blockers.append("current immutable descriptors differ from historical or pre-container freeze")
    files = {str(path.relative_to(ROOT)): digest(path) for path in OUTPUT.glob(PREFIX + "*.json")}
    files[str((OUTPUT / "attempt2-cleanup-r3.json").relative_to(ROOT))] = digest(OUTPUT / "attempt2-cleanup-r3.json")
    files[old["binary_path"]] = digest(ROOT / old["binary_path"])
    manifest = {**old, **current, "freeze_id": "journal210-C-stage1-20261114-v4-r4",
                "frozen_utc_ns": time.time_ns(), "blockers": blockers,
                "status": "PREPARED_BLOCKED" if blockers else "FROZEN_BEFORE_PHYSICAL_ATTEMPT3",
                "source_sha256": sources, "file_hashes": files,
                "full_seed_sha256": live.get("full_seed", {}).get("combined_sha256"),
                "historical_v4_sha256": digest(previous.MANIFEST),
                "historical_v4_r2_sha256": digest(OUTPUT / "preparation-freeze-v4-r2.json"),
                "historical_v4_r3_sha256": digest(OUTPUT / "preparation-freeze-v4-r3.json"),
                "cleanup_evidence": "results/2-10c-stage1/attempt2-cleanup-r3.json"}
    # The candidate has the exact bytes the final seal will publish. Exercise
    # the real no-flag launcher against that hash before publishing readiness.
    candidate = save(PREFIX + "candidate", manifest)
    candidate_sha = digest(candidate)
    probe = refusal(["python3", "-B", str(ROOT / "c_physical_attempt3.py"),
                     "--freeze", str(candidate), "--freeze-sha256", candidate_sha])
    from c_physical_attempt3 import verify_freeze
    validation_errors = verify_freeze(candidate, candidate_sha) if not blockers else []
    valid = refused_without_execution(probe, physical=True) and not validation_errors
    save(PREFIX + "candidate-validation", {"status": "PASS" if valid else "FAIL",
         "candidate_sha256": candidate_sha, "physical_no_flag": probe,
         "verify_freeze_errors": validation_errors})
    if not valid:
        blockers = [*blockers, "exact candidate no-flag/verify_freeze validation failed"]
        manifest = {**manifest, "status": "PREPARED_BLOCKED", "blockers": blockers}
    save(MANIFEST.stem, manifest)
    sha = digest(MANIFEST)
    with MANIFEST.with_suffix(".sha256").open("x") as target:
        target.write(sha + "  " + MANIFEST.name + "\n")
    return {"status": manifest["status"], "sealed_sha256": sha, "blockers": blockers}


def main() -> None:
    quiet = QuietWindow()
    old_plan = json.loads((OUTPUT / "freeze-v4-plan-static.json").read_text())
    protected = old_plan["protected_sources_sha256"]
    if any(digest(ROOT / key) != value for key, value in protected.items()):
        raise RuntimeError("BLOCKED: protected sources changed")
    current = descriptors()
    historical = json.loads(previous.MANIFEST.read_text())
    if any(historical.get(key) != value for key, value in current.items()):
        raise RuntimeError("BLOCKED: immutable descriptors changed before startup")
    verification = json.loads((OUTPUT / (PREFIX + "verification.json")).read_text())
    if verification.get("status") != "PASS" or verification.get("source_sha256") != source_hashes():
        raise RuntimeError("BLOCKED: current source verification missing or stale")
    static = {**old_plan, "source_sha256": source_hashes(), "utc_ns": time.time_ns(),
              "status": "STATIC_FROZEN_BEFORE_CONTAINER_CHECKS",
              "descriptors": current,
              "harness_steps": list(phases.HARNESS_STEPS),
              "rules": [asdict(rule) for rule in phases.RULES]}
    save(PREFIX + "plan-static", static)
    try:
        live = collect(quiet)
    except Exception as error:
        live = {"error": f"{type(error).__name__}: {error}"}
    save(PREFIX + "ci-gates", quiet.samples)
    if not (OUTPUT / "attempt2-cleanup-r3.json").exists():
        save("attempt2-cleanup-r3", {"status": "NOT_RUN", "drop_statements": [],
                                  "blockers": [live.get("error", "startup failed")]})
    physical = refusal(["python3", "-B", str(ROOT / "c_physical_attempt3.py"),
                        "--freeze", str(MANIFEST), "--freeze-sha256", "0" * 64])
    save(PREFIX + "physical-refusal", physical)
    if not refused_without_execution(physical, physical=True):
        live = {**live, "error": "physical execute-flag refusal verification failed"}
    stage2 = refusal(["python3", "-B", str(ROOT / "run_frozen.py"), "C"])
    save(PREFIX + "stage2-refusal", stage2)
    if not refused_without_execution(stage2, physical=False):
        live = {**live, "error": "stage2 refusal verification failed"}
    history = historical_validation()
    save(PREFIX + "historical-validation", history)
    live = {**live, "verification": verification, "historical_validation": history,
            "refusals": {"status": "PASS" if refused_without_execution(physical, physical=True)
                         and refused_without_execution(stage2, physical=False) else "FAIL"}}
    save(PREFIX + "runtime", live)
    sealed = seal(live)
    print(json.dumps(sealed), flush=True)
    actual = refusal(["python3", "-B", str(ROOT / "c_physical_attempt3.py"),
                      "--freeze", str(MANIFEST), "--freeze-sha256", sealed["sealed_sha256"]])
    manifest = json.loads(MANIFEST.read_text())
    mismatches = [name for name, expected in manifest["file_hashes"].items()
                  if digest(ROOT / name) != expected]
    historical = {}
    for name in ("preparation-freeze-v4", "preparation-freeze-v4-r2", "preparation-freeze-v4-r3"):
        path = OUTPUT / (name + ".json")
        old = json.loads(path.read_text())
        historical[name] = {"sha256": digest(path),
            "sha_file_matches": digest(path) == path.with_suffix(".sha256").read_text().split()[0],
            "file_hash_mismatches": [key for key, expected in old["file_hashes"].items()
                                      if digest(ROOT / key) != expected]}
    postseal = {
        "sealed_sha256": sealed["sealed_sha256"], "manifest_sha_matches": digest(MANIFEST) == sealed["sealed_sha256"],
        "source_hashes_equal": source_hashes() == manifest["source_sha256"],
        "file_hash_mismatches": mismatches, "historical": historical,
        "physical_no_execute_flag": actual,
        "physical_no_flag_refused": actual["returncode"] == 2 and "explicit --execute-physical-attempt3 required" in actual["stdout"],
        "stage2_refused": stage2["returncode"] == 2,
        "physical_output_directory_exists": (ROOT / "results/2-10c-physical-attempt3").exists(),
        "performance_started_exists": actual["performance_started_exists"],
        "historical_revalidation": historical_validation()}
    passed = (postseal["manifest_sha_matches"] and postseal["source_hashes_equal"]
              and not mismatches and refused_without_execution(actual, physical=True)
              and postseal["historical_revalidation"]["status"] == "PASS")
    save(PREFIX + "postseal-validation", {**postseal, "status": "PASS" if passed else "FAIL"})
    if not passed:
        raise RuntimeError("BLOCKED: postseal validation failed; freeze must not be used")


if __name__ == "__main__":
    main()
