"""Code-only 3-bis package launcher. Live dryrun requires a separate explicit flag.

This file never routes a dryrun to preserved stage1 resources. Its fresh child
process reapplies the same disposable bindings before importing FINALIZE.
"""
from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path
import re
import socket
import secrets
import subprocess
import sys
import time
from typing import Any, NoReturn

from c_dryrun_binding import bind, validate_profile
from c_clock_classifier import decision
from c_monitor_sidecar import CPU_LIMIT, MEMORY_BYTES, PYTHON_IMAGE, Sidecar
from c_preflight import POSTGRES_IMAGE
from runtime import ROOT

BASELINE = ROOT / "results/2-10c-stage1/preparation-freeze-v4-r4.json"
PACKAGE = ROOT / "results/2-10p-package"
LAUNCHER_CHANGES = {"c_clock_session.py", "c_physical_attempt3.py"}


def sha(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def write(path: Path, value: Any) -> None:
    with path.open("x") as output:
        json.dump(value, output, indent=2, sort_keys=True, ensure_ascii=False)
        output.write("\n")


def reconciliation() -> dict[str, Any]:
    baseline = json.loads(BASELINE.read_text())
    rows = []
    for category in ("source_sha256", "file_hashes"):
        for relative, old in baseline[category].items():
            path = ROOT / relative
            current = sha(path) if path.is_file() else None
            state = "equal" if current == old else "missing" if current is None else "changed"
            reason = ("unchanged frozen bytes" if state == "equal" else
                      "launcher transport/config seam only" if relative in LAUNCHER_CHANGES else
                      "local build/cache artifact absent; historical hash preserved" if current is None and (
                          relative.startswith("target/") or relative.startswith(".pytest_cache/")) else
                      "UNEXPECTED frozen file difference: owner decision required")
            rows.append({"category": category, "file": relative, "old_sha256": old,
                         "current_sha256": current, "comparison": state, "reason": reason})
    from freeze import source_hashes
    additions = [{"file": name, "current_sha256": value, "reason": "new launcher/preflight/tests package"}
                 for name, value in source_hashes().items() if name not in baseline["source_sha256"]]
    return {"evidence": False, "status": "NOT_EVIDENCE_CODE_RECONCILIATION", "baseline_sha256": sha(BASELINE),
            "files": rows, "new_files": additions,
            "counts": {state: sum(row["comparison"] == state for row in rows) for state in ("equal", "changed", "missing")}}


def profile(token: str, ports: list[int], image: str, run_number: int = 1) -> dict[str, Any]:
    project = "metrilark-210p-dryrun-" + token
    result = {"id": token, "project": project, "folder": str(ROOT / "results/2-10p-package" / f"dry-run-{run_number}"), "run_number": run_number,
              "ports": ports, "python_image": image, "evidence": False,
              "containers": {service: project + "-" + service for service in ("primary", "standby", "control")},
              "volumes": {service: project + "-" + service for service in (
                  "primary", "standby", "control", "preflight-monitors", "physical-monitors")},
              "network": project + "-network"}
    validate_profile(result)
    return result


def compose_text(config: dict[str, Any]) -> str:
    validate_profile(config)
    text = (ROOT / "compose.yml").read_text().replace("metrilark-spike-journal-210", config["project"])
    for old, new in zip((27432, 27433, 27434), config["ports"]):
        text = text.replace(str(old), str(new))
    text = text.replace("'./sql/", "'" + str(ROOT / "sql") + "/")
    for service in ("primary", "standby", "control"):
        text = text.replace(f"  {service}:\n    <<:", f"  {service}:\n    container_name: {config['containers'][service]}\n    <<:")
    text = text.replace("  primary:\n  standby:\n  control:\n", "".join(
        f"  {service}:\n    name: {config['volumes'][service]}\n    labels: {{ metrilark.attempt3bis: {config['project']} }}\n" for service in ("primary", "standby", "control")))
    text += f"networks:\n  default:\n    name: {config['network']}\n    labels: {{ metrilark.attempt3bis: {config['project']} }}\n"
    return text


def call(arguments: list[str], *, timeout: float = 30) -> str:
    try:
        return subprocess.run(arguments, check=True, capture_output=True, text=True, timeout=timeout).stdout
    except subprocess.CalledProcessError as error:
        raise RuntimeError(f"command failed ({error.returncode}): {arguments!r}; "
                           f"stdout={error.stdout!r}; stderr={error.stderr!r}") from error


def assert_unused(config: dict[str, Any]) -> None:
    """All collision checks precede the first Docker mutation, including volume setup."""
    from c_dryrun_cleanup import resources
    for kind, names in resources(config):
        for name in names:
            result = subprocess.run(["docker", kind, "inspect", name], capture_output=True, text=True, timeout=20)
            if result.returncode != 1 or not re.search(r"No such|not found", result.stderr, re.I):
                raise ValueError("resource already exists or inspect uncertain: " + name)
    for port in config["ports"]:
        with socket.socket() as probe:
            probe.bind(("127.0.0.1", port))


def sidecar(config: dict[str, Any], phase: str, uid: int = 65534, gid: int = 65534) -> Sidecar:
    return Sidecar(config["python_image"], config["project"], config["volumes"][phase + "-monitors"],
                   config["project"] + "-" + phase, uid, gid)


def prepare_output(config: dict[str, Any], phase: str, uid: int = 65534, gid: int = 65534) -> None:
    monitor = sidecar(config, phase, uid, gid)
    call(["docker", "volume", "create", "--label", "metrilark.attempt3bis=" + config["project"], monitor.output_volume])
    call(["docker", "run", "--rm", "--pull=never", "--name", config["project"] + "-init-" + phase,
          "--label", "metrilark.attempt3bis=" + config["project"], "--cpus=" + CPU_LIMIT,
          "--memory=" + str(MEMORY_BYTES), "--pids-limit=16", "--network=none", "--read-only",
          "--security-opt=no-new-privileges", "--mount", "type=volume,src=" + monitor.output_volume + ",dst=/output",
          monitor.image, "python3", "-B", "-c",
          "import os; os.chown('/output',int(__import__('sys').argv[1]),int(__import__('sys').argv[2])); os.chmod('/output',0o700)",
          str(uid), str(gid)])


def freeze(config: dict[str, Any], folder: Path, primary: str, standby: str, monitor: Sidecar) -> dict[str, Any]:
    """Always persist PREPARED_BLOCKED on a failed live preflight; never edit old seal."""
    import c_preflight
    from freeze import source_hashes
    from c_phase_rules import HARNESS_STEPS
    baseline = json.loads(BASELINE.read_text())
    probe_folder = folder / "preflight"
    probe_folder.mkdir()
    (probe_folder / "raw").mkdir()
    preflight = c_preflight.run(probe_folder, primary, standby, monitor)
    write(folder / "preflight.json", {**preflight, "evidence": False})
    reconcile = reconciliation()
    blockers = list(preflight["blockers"])
    blockers += [row["file"] + ": " + row["reason"] for row in reconcile["files"]
                 if row["reason"].startswith("UNEXPECTED")]
    binary = ROOT / baseline["binary_path"]
    if not binary.is_file():
        blockers.append("physical binary absent")
    current = source_hashes()
    files = {str(path.relative_to(ROOT)): sha(path) for path in (folder / "profile.json", folder / "seed-manifest.json", folder / "preflight.json")}
    if binary.is_file():
        files[baseline["binary_path"]] = sha(binary)
    manifest = {**baseline, "status": "PREPARED_BLOCKED" if blockers else "FROZEN_BEFORE_PHYSICAL_ATTEMPT3",
                "freeze_id": config["project"], "evidence": False, "blockers": blockers,
                "source_sha256": current, "file_hashes": files, "harness_steps": list(HARNESS_STEPS),
                "binary_sha256": files.get(baseline["binary_path"]), "frozen_utc_ns": time.time_ns(),
                "baseline_freeze_sha256": sha(BASELINE), "sidecar": monitor.__dict__,
                "physical_monitor_output_volume": config["volumes"]["physical-monitors"],
                "preflight_sha256": sha(folder / "preflight.json"), "profile_sha256": sha(folder / "profile.json"),
                "full_seed_sha256": json.loads((folder / "seed-manifest.json").read_text())["combined_sha256"]}
    write(folder / "freeze.json", manifest)
    return manifest


def mark_artifacts(folder: Path) -> None:
    write(folder / "NOT_EVIDENCE.json", {"evidence": False, "stage1_evidence": False,
          "description": "Every artifact in this disposable directory is NOT stage1 evidence, including immutable raw records",
          "files": {str(path.relative_to(folder)): {"evidence": False, "sha256": sha(path)}
                    for path in folder.rglob("*") if path.is_file()}})


def docker_snapshot() -> dict[str, Any]:
    """Global listings only: never inspect or exec a foreign container."""
    return {"evidence": False, "utc_ns": time.time_ns(),
            "containers": [json.loads(line) for line in call(["docker", "ps", "-a", "--no-trunc", "--format", "{{json .}}"]).splitlines()],
            "volumes": [json.loads(line) for line in call(["docker", "volume", "ls", "--format", "{{json .}}"]).splitlines()]}


def preserved_resources(before: dict[str, Any], after: dict[str, Any], project: str) -> dict[str, Any]:
    def containers(snapshot: dict[str, Any]) -> dict[str, Any]:
        return {row["Names"]: {"id": row["ID"], "state": row.get("State")}
                for row in snapshot["containers"] if not row["Names"].startswith(project + "-")}
    old, new = containers(before), containers(after)
    old_volumes = {row["Name"] for row in before["volumes"]}
    new_volumes = {row["Name"] for row in after["volumes"]}
    protected = {name for name in old_volumes if name.startswith("metrilark-spike-journal-210")}
    return {"evidence": False, "foreign_containers_unchanged": old == new,
            "foreign_container_changes": {name: {"before": old.get(name), "after": new.get(name)}
                                          for name in old.keys() | new.keys() if old.get(name) != new.get(name)},
            "protected_210_volumes_before": sorted(protected),
            "protected_210_volumes_after": sorted(name for name in new_volumes if name.startswith("metrilark-spike-journal-210")),
            "protected_210_volumes_unchanged": protected == {name for name in new_volumes if name.startswith("metrilark-spike-journal-210")},
            "preexisting_volumes_preserved": old_volumes <= new_volumes,
            "own_resources_remaining": [row["Names"] for row in after["containers"] if row["Names"].startswith(project + "-")]
                                      + [name for name in new_volumes if name.startswith(project + "-")]}


def cleanup_error(folder: Path, error: Exception, stage: str,
                  cleanup_result: dict[str, Any] | None) -> NoReturn:
    completed = cleanup_result is not None
    value: dict[str, Any] = {"status": "POST_CLEANUP_VERIFICATION_BLOCKED" if completed else "CLEANUP_BLOCKED",
             "evidence": False, "cleanup_completed": completed, "stage": stage,
             "error_type": type(error).__name__, "reason": str(error)}
    if completed:
        value = {**value, "cleanup_result": cleanup_result}
    else:
        value = {**value, "recovery": "explicit --cleanup-disposable --profile required"}
    index = 1
    while True:
        path = folder / f"cleanup-error-{index}.json"
        try:
            write(path, value)
            break
        except FileExistsError:
            index += 1
        except OSError as diagnostic_error:
            raise RuntimeError(f"{value['status']} at {stage}: {error}; "
                               f"diagnostic write failed: {diagnostic_error}") from error
    raise RuntimeError(f"{value['status']} at {stage}: {type(error).__name__}: {error}; "
                       f"diagnostic={path.name}") from error


def finish_cleanup(config: dict[str, Any], folder: Path, before: dict[str, Any]) -> None:
    from c_dryrun_cleanup import cleanup
    try:
        result = cleanup(config)
    except Exception as error:
        cleanup_error(folder, error, "cleanup", None)
    stage = "cleanup-result-write"
    try:
        write(folder / "cleanup.json", result)
        stage = "after-snapshot"
        after = docker_snapshot()
        stage = "after-snapshot-write"
        write(folder / "docker-after.json", after)
        stage = "preservation"
        preservation = preserved_resources(before, after, config["project"])
        stage = "preservation-write"
        write(folder / "preservation.json", preservation)
    except Exception as error:
        cleanup_error(folder, error, stage, result)


def _run(config: dict[str, Any]) -> int:
    """Future-only full disposable seed → preflight → freeze → original lifecycle."""
    validate_profile(config)
    Sidecar(config["python_image"], config["project"], config["volumes"]["preflight-monitors"], config["project"]).validate()
    from runtime import disk_guard
    disk_guard()
    # A resolved digest must already be local; this launcher never pulls implicitly.
    call(["docker", "image", "inspect", config["python_image"]])
    call(["docker", "image", "inspect", POSTGRES_IMAGE])
    protected = reconciliation()
    if any(row["reason"].startswith("UNEXPECTED") for row in protected["files"]):
        raise ValueError("PREPARED_BLOCKED unexpected frozen file difference")
    assert_unused(config)
    folder = Path(config["folder"])
    with bind(config, folder / "profile.json"):
        import runtime
        import wire
        import seed
        import c_equivalence
        import c_runtime
        import c_physical_attempt3 as attempt
        before = docker_snapshot()
        write(folder / "docker-before.json", before)
        mutated = False
        try:
            c_runtime.gate("dryrun-before-create")
            write(folder / "ownership.json", {"evidence": False, "project": config["project"],
                  "all_exact_resources_verified_absent_before_mutation": True,
                  "scope": "only exact names in profile; inspect every ownership label before cleanup"})
            mutated = True
            call(runtime.COMPOSE + ["up", "--pull", "never", "-d", "primary", "control"], timeout=90)
            deadline = time.monotonic() + 90
            while True:
                try:
                    with wire.Pg() as admin:
                        admin.scalar("SELECT 1")
                    break
                except (OSError, EOFError):
                    if time.monotonic() >= deadline:
                        raise
                    time.sleep(1)
            call(runtime.COMPOSE + ["up", "--pull", "never", "-d", "standby"], timeout=90)
            runtime.sql("ALTER SYSTEM SET synchronous_standby_names='FIRST 1 (journal_standby)'")
            runtime.sql("SELECT pg_reload_conf()")
            runtime.wait_sync()
            runtime.sql("ALTER ROLE ingest_writer SET jit=off; ALTER ROLE ingest_writer SET timezone='UTC'")
            print("WIP | role=DEV | phase=verify | action=disposable full seed", flush=True)
            seed.run()
            with c_runtime.NamedPg() as admin:
                c_equivalence.fixture(admin)
            ids = {service: runtime.owned(service) for service in ("primary", "standby", "control")}
            for phase in ("preflight", "physical"):
                prepare_output(config, phase)
            print("WIP | role=DEV | phase=verify | action=three-domain preflight and new dryrun seal", flush=True)
            manifest = freeze(config, folder, ids["primary"], ids["standby"], sidecar(config, "preflight"))
            expected_sha = sha(folder / "freeze.json")
            with (folder / "freeze.sha256").open("x") as seal:
                seal.write(expected_sha + "  freeze.json\n")
            if manifest["status"] == "PREPARED_BLOCKED":
                return 2
            errors = attempt.verify_freeze(folder / "freeze.json", expected_sha)
            if errors:
                raise ValueError(errors)
            print("WIP | role=DEV | phase=verify | action=complete original lifecycle NOT_EVIDENCE", flush=True)
            result = attempt.execute_physical(folder, ids["primary"], sidecar_config=sidecar(config, "physical"))
            if attempt.verify_freeze(folder / "freeze.json", expected_sha):
                result = {**result, **decision(result["failures"], [*result["incomplete"], "freeze changed during execution"])}
            write(folder / "attempt3bis-result.json", {**result, "evidence": False, "stage1_evidence": False})
            return 0 if result["status"] == "PASS" else 2
        except Exception as error:
            persist_blocked(folder, str(error))
            return 2
        finally:
            if mutated:
                finish_cleanup(config, folder, before)


def persist_blocked(folder: Path, reason: str) -> None:
    value = {"status": "PREPARED_BLOCKED", "evidence": False, "execution": "NOT_RUN_OR_STOPPED",
             "blockers": [reason], "baseline_freeze_sha256": sha(BASELINE)}
    if not (folder / "freeze.json").exists():
        write(folder / "freeze.json", value)
    filename = "launcher-cleanup-blocked.json" if (folder / "launcher-blocked.json").exists() else "launcher-blocked.json"
    write(folder / filename, value)


def run(config: dict[str, Any]) -> int:
    validate_profile(config)
    folder = Path(config["folder"])
    folder.mkdir(parents=True, exist_ok=False)
    write(folder / "profile.json", config)
    (folder / "compose.yml").write_text(compose_text(config))
    (folder / "raw").mkdir()
    try:
        return _run(config)
    except Exception as error:
        persist_blocked(folder, str(error))
        print(json.dumps({"status": "PREPARED_BLOCKED", "evidence": False, "reason": str(error)}))
        return 2
    finally:
        mark_artifacts(folder)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--id", default=None)
    parser.add_argument("--dry-run-number", type=int, choices=(1, 2, 3), default=1)
    parser.add_argument("--ports", type=int, nargs=3, default=[38432, 38433, 38434])
    parser.add_argument("--python-image", default=PYTHON_IMAGE)
    parser.add_argument("--execute-disposable-dry-run", action="store_true")
    parser.add_argument("--cleanup-disposable", action="store_true")
    parser.add_argument("--finalize-child", type=Path)
    parser.add_argument("--profile", type=Path)
    evidence = parser.add_mutually_exclusive_group()
    evidence.add_argument("--prepare-evidence-freeze", action="store_true")
    evidence.add_argument("--execute-evidence-physical", action="store_true")
    parser.add_argument("--freeze", type=Path)
    parser.add_argument("--freeze-sha256")
    args = parser.parse_args(argv)
    if args.prepare_evidence_freeze or args.execute_evidence_physical:
        if (args.execute_disposable_dry_run or args.cleanup_disposable or args.finalize_child or args.profile
                or args.id or args.ports != [38432, 38433, 38434] or args.python_image != PYTHON_IMAGE
                or args.dry_run_number != 1):
            parser.error("evidence and disposable operations cannot be combined")
        from c_evidence3bis import prepare, execute
        if args.prepare_evidence_freeze:
            if args.freeze or args.freeze_sha256:
                parser.error("preparation captures its own new seal exactly once")
            return prepare()
        if args.freeze is None or args.freeze_sha256 is None:
            parser.error("physical execution requires --freeze and --freeze-sha256")
        return execute(args.freeze, args.freeze_sha256)
    if args.cleanup_disposable:
        if args.profile is None:
            raise ValueError("cleanup requires explicit disposable profile")
        from c_dryrun_cleanup import cleanup
        print(json.dumps(cleanup(json.loads(args.profile.read_text()))))
        return 0
    if args.finalize_child:
        if args.profile is None:
            raise ValueError("finalize child requires disposable profile")
        config = json.loads(args.profile.read_text())
        validate_profile(config)
        if args.profile.resolve() != Path(config["folder"]) / "profile.json" or args.finalize_child.resolve().parent != Path(config["folder"]):
            raise ValueError("foreign finalize state/profile")
        with bind(config, args.profile):
            import c_finalize
            previous = sys.argv
            try:
                sys.argv = [str(ROOT / "c_finalize.py"), str(args.finalize_child)]
                c_finalize.main()
            finally:
                sys.argv = previous
        return 0
    if not args.execute_disposable_dry_run:
        print(json.dumps({"status": "BLOCKED", "evidence": False, "execution": "NOT_RUN",
                          "reason": "explicit evidence preparation/physical or disposable dry-run flag required"}))
        return 2
    try:
        return run(profile(args.id or secrets.token_hex(6), args.ports, args.python_image, args.dry_run_number))
    except (OSError, ValueError) as error:
        print(json.dumps({"status": "PREPARED_BLOCKED", "evidence": False, "reason": str(error)}))
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
