#!/usr/bin/env python3
"""5-03 failure drills on the local staging stand (scripts/dev/staging-up.sh), one scenario per run.

    python3 -I tests/chaos/run.py list
    python3 -I tests/chaos/run.py setup --state-dir DIR
    python3 -I tests/chaos/run.py run --scenario NAME --state-dir DIR [--out-root target/chaos]

`setup` once per stand (setup_target.py): one paid organization, one project
and one backend key, written to DIR/chaos/target.json (0600). A drill with a
cold key issues a fresh one per run just before its fault.

`run` refuses (exit 3) unless the stand is positively the local staging stand
of DIR (stand.py), no earlier drill left a fault marker or a paused container,
the journal is not in degraded durability, every stand process is the one the
stand started and runs the build it started from, no k6 container of a load
run exists, `staging-up.sh operator-env` was written, the stand is healthy, and
the machine-wide CI lock is free. Then, under that lock: a fixed-rate sender
and a 1 s readiness poller start; after the warm-up the fault is applied,
held, and undone on every exit path (faults.FaultSession); the runner waits
for the stand to be healthy, measures how fast ClickHouse holds everything
accepted before the undo, keeps sending for the observation time, stops,
waits until ClickHouse holds every accepted id (the drain), then reads the
set of accepted ids in the journal and in events_raw FINAL.
Output: target/chaos/<scenario>--<time>/ (requests.jsonl, probes.jsonl,
facts.json, verdict.json, verdict.md); no secret goes there.

Exit: 0 PASS, 1 FAIL, 2 error (the stand did not come back: the exact
restore command is printed), 3 refused.
"""
from __future__ import annotations

import argparse
import http.client
import importlib.util
import json
import os
import secrets
import subprocess
import sys
import threading
import time
from collections.abc import Callable
from pathlib import Path
from types import ModuleType
from typing import Any

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
CI_LOCK = Path(os.environ.get("METRILARK_CI_LOCK", "/tmp/metrilark-ci.lock"))
PROBE_INTERVAL_S = 1.0
READ_ERRORS = (OSError, ValueError, RuntimeError, KeyError, http.client.HTTPException, subprocess.SubprocessError)


def load(name: str, path: Path) -> ModuleType:
    if name not in sys.modules:
        spec = importlib.util.spec_from_file_location(name, path)
        if spec is None or spec.loader is None:
            raise RuntimeError(f"cannot load {path}")
        module = importlib.util.module_from_spec(spec)
        sys.modules[name] = module
        spec.loader.exec_module(module)
    return sys.modules[name]


scenarios = load("metrilark_chaos_scenarios", HERE / "scenarios.py")
verdict = load("metrilark_chaos_verdict", HERE / "verdict.py")
faults = load("metrilark_chaos_faults", HERE / "faults.py")
sender = load("metrilark_chaos_sender", HERE / "sender.py")
stores = load("metrilark_chaos_stores", HERE / "stores.py")
stand_module = load("metrilark_chaos_stand", HERE / "stand.py")
setup_target = load("metrilark_chaos_setup_target", HERE / "setup_target.py")
child = load("metrilark_load_process", ROOT / "tests/load/process.py")


def reading(name: str, read: Callable[[], Any], missing: list[str]) -> Any:
    """One store reading; a failure is listed by name and stays None, never a pass.

    A polled read may fail many times before it succeeds: only the last reading
    of a name counts, so `missing` holds at most one note per name, and none once
    a later reading of that name succeeded."""
    prefix = f"{name}: "
    missing[:] = [note for note in missing if not note.startswith(prefix)]
    try:
        return read()
    except READ_ERRORS as error:
        missing.append(f"{prefix}{type(error).__name__}")
        return None


# --- list ----------------------------------------------------------------------------------

def expected_seconds(document: dict[str, Any], scenario: dict[str, Any]) -> int:
    defaults = document["defaults"]
    return int(defaults["warmup_s"] + scenario["fault"]["duration_s"] + scenario["observe_after_s"])


def list_scenarios(_: argparse.Namespace) -> int:
    document = scenarios.load(HERE / "scenarios.json")
    for name in document["run_order"]:
        scenario, fault = document["scenarios"][name], document["scenarios"][name]["fault"]
        needs = f", нужен --journal {scenario['requires']['journal']}" if scenario.get("requires") else ""
        print(f"{name}: {fault['action']} {fault['target']} {fault['duration_s']} с; ≈ {expected_seconds(document, scenario)} с "
              f"плюс готовность (до {document['defaults']['healthy_timeout_s']} с) и слив (до "
              f"{document['defaults']['drain_s']} с){needs}")
        print(f"  обещано: {scenario['promise']}")
        for invariant in scenario["invariants"]:
            source = invariant["source"]
            print(f"  - {invariant['kind']} [{source['basis']}: {source['ref']}]")
        print(f"  python3 -I tests/chaos/run.py run --scenario {name} --state-dir DIR")
    for name, entry in document.get("hosting_only", {}).items():
        print(f"только на хостинге — {name}: {entry['why']} ({entry['ref']})")
    return 0


def setup(args: argparse.Namespace) -> int:
    return setup_target.setup(args.state_dir, stand_module, faults.Refused)


# --- run: refusals ---------------------------------------------------------------------------

def restarted_roles(spec: dict[str, Any]) -> list[str]:
    """The host processes a fault kills and starts again; their binaries are checked first."""
    return {"kill_process": [spec.get("target")], "pause_container_cold_restart": [spec.get("process")]}.get(
        spec["action"], [])


def build_fault(spec: dict[str, Any], stand: Any) -> Any:
    if spec["action"] == "kill_process":
        return faults.KillProcess(spec["target"], scenarios.signal_number(spec["signal"]))
    name = stand.container(spec["target"])
    if spec["action"] == "pause_container_cold_restart":
        return faults.PauseWithColdRestart(name, spec["process"], scenarios.signal_number(spec["signal"]),
                                           spec["restart_after_s"])
    return faults.PauseContainer(name) if spec["action"] == "pause_container" else faults.RestartContainer(name)


def preflight(scenario: dict[str, Any], stand: Any) -> tuple[dict[str, Any], dict[str, Any]]:
    """Every refusal before anything is touched; returns the drill target and the binaries' identity."""
    load_run = stand_module.load_run()
    stand_module.check_journal_mode(stand.services, scenario.get("requires", {}).get("journal"))
    faults.check_no_marker(stand.state_dir)
    target = setup_target.read_target(stand.state_dir, faults.Refused)
    stand_module.check_not_paused(stand.paused())
    foreign = stand.processes_ours()
    if foreign:
        raise faults.Refused(f"stand process(es) {foreign} are not the ones the stand started; "
                             f"restore: {faults.stand_restart(stand.state_dir)}")
    worker, _, _ = stand_module.dev("processes").recorded_process(stand.state(), "WORKER")
    try:
        load_run.guard.check_worker_running(load_run.command(["ps", "-o", "stat=", "-p", str(worker)]), worker)
        load_run.guard.check_no_load_containers(load_run.load_containers())
    except load_run.guard.Refused as error:
        raise faults.Refused(str(error)) from None
    if not (stand.state_dir / "operator.env").exists():
        raise faults.Refused(f"no operator.env: run scripts/dev/staging-up.sh operator-env --state-dir {stand.state_dir}")
    stand_module.check_not_degraded(stand.services)
    binaries = stand_module.binaries_before(stand, restarted_roles(scenario["fault"]))
    problems = stand_module.wait_healthy(stand, 0)
    if problems:
        raise faults.Refused(f"the stand is not healthy before the drill: {problems}")
    return target, binaries


# --- run: the drill --------------------------------------------------------------------------

class Prober:
    """Polls each /readyz once a second into rows {at, probe, status}."""

    def __init__(self, stand: Any) -> None:
        self.stand, self.rows, self.stopping = stand, [], threading.Event()
        self.thread = threading.Thread(target=self._loop, daemon=True)

    def _loop(self) -> None:
        while not self.stopping.is_set():
            for probe in stand_module.PROBE_PORTS:
                self.rows.append({"at": time.time(), "probe": probe, "status": self.stand.ready(probe)})
            self.stopping.wait(PROBE_INTERVAL_S)

    def start(self) -> None:
        self.thread.start()

    def stop(self) -> list[dict[str, Any]]:
        self.stopping.set()
        self.thread.join()
        return list(self.rows)


def in_clickhouse(stand: Any, organization: Any, ids: list[str], since: float, budget: float,
                  missing: list[str], label: str) -> float | None:
    """Seconds from `since` until events_raw FINAL holds every id in `ids`; None past the budget."""
    return stores.wait_for_ids(lambda: reading(label, lambda: stand_module.clickhouse_ids(
        stand.state_dir, organization, ids), missing), ids, since, budget)


def hold(seconds: float) -> None:
    time.sleep(max(0.0, seconds))


def make_sender(scenario: dict[str, Any], defaults: dict[str, Any], stand: Any, target: dict[str, Any]) -> Any:
    endpoint = stand_module.target_facts(stand.services)
    rates = {path: scenario["traffic"].get(f"{path}_eps", 0) for path in scenarios.PATHS}
    return sender.Sender(sender.Target(target["public_id"], target["domain"], endpoint["ingest_port"],
                                       endpoint["https_port"], endpoint["ingest_host"],
                                       target.get("backend_key", "")),
                         rates, defaults["client_timeout_s"], held=frozenset({"backend_cold"}))


def needs_cold_key(scenario: dict[str, Any]) -> bool:
    return scenario["traffic"].get("backend_cold_eps", 0) > 0


def fresh_cold_key(scenario: dict[str, Any], stand: Any, target: dict[str, Any], timeline: dict[str, float],
                   sign_in: Callable[[], tuple[Any, str]] | None = None) -> str | None:
    """Issued just before the fault, while the control plane answers; nothing is sent with it yet."""
    if not needs_cold_key(scenario):
        return None
    api, password = (sign_in or (lambda: setup_target.signed_in(stand, stand_module)))()
    secret = setup_target.issue_cold_key(api, password, target)
    timeline["cold_key_issued"] = time.time()
    return secret


def hold_fault(session: Any, scenario: dict[str, Any], traffic: Any, cold_key: str | None,
               wait: Callable[[float], None] = hold) -> None:
    """Inside the fault: the cold key sends from now until the undo, and a cold restart happens at its moment.

    The cold path stops before the undo on every way out: a request with that key
    after the store is back would put the key into ingest's cache."""
    if cold_key is not None:
        traffic.release("backend_cold", cold_key)
    try:
        fault = scenario["fault"]
        after = fault.get("restart_after_s")
        if after is None:
            wait(fault["duration_s"])
            return
        wait(after)
        session.midway()
        wait(fault["duration_s"] - after)
    finally:
        traffic.halt("backend_cold")


def refusal_counts(stand: Any, facts: dict[str, Any]) -> Callable[[], dict[str, dict[str, float]]]:
    """ingest_responses_total{status="503"} by reason per answering ingest replica; every replica is named."""
    load_run = stand_module.load_run()
    facts["refusal_replicas"] = sorted(role for role in load_run.metric_ports(stand.services) if role.startswith("INGEST"))
    return load_run.unavailable_counts(stand.services)


def drive(name: str, scenario: dict[str, Any], document: dict[str, Any], stand: Any, target: dict[str, Any],
          binaries: dict[str, Any], facts: dict[str, Any]) -> list[str]:
    """Traffic, fault, undo, recovery, drain. Fills `facts`; returns health problems left after the undo."""
    defaults = document["defaults"]
    organization = stand_module.organization_uuid(target["organization"])
    facts["journal_start_epoch"] = stand_module.journal_clock(stand.services)
    traffic, prober, problems = make_sender(scenario, defaults, stand, target), Prober(stand), ["not undone"]
    session = faults.FaultSession(build_fault(scenario["fault"], stand), stand_module.StandOps(stand, binaries),
                                  stand.state_dir, name)
    timeline = facts["timeline"]
    refusals = refusal_counts(stand, facts)
    # Read before the first request and after the last answer, so every 503 the sender sees is counted between.
    facts["refusals_before"] = reading("ingest refusals before", refusals, facts["missing"])
    traffic.start()
    prober.start()
    try:
        timeline["traffic_start"] = time.time()
        hold(defaults["warmup_s"])
        cold_key = fresh_cold_key(scenario, stand, target, timeline)
        try:
            with session:
                hold_fault(session, scenario, traffic, cold_key)
        finally:
            timeline.update(session.timeline)
        problems = stand_module.wait_healthy(stand, defaults["healthy_timeout_s"])
        if not problems:
            timeline["healthy_at"] = time.time()
            observe_until = time.time() + scenario["observe_after_s"]
            budget = max([spec["budget_s"] for spec in scenario["invariants"] if spec["kind"] == "catch_up_within"]
                         or [defaults["healthy_timeout_s"]])
            before_undo = [row["event_id"] for row in traffic.snapshot()
                           if row["accepted"] and row["sent"] <= timeline["undo_done"]]
            facts["catch_up_s"] = in_clickhouse(stand, organization, before_undo, timeline["undo_done"], budget,
                                                facts["missing"], "clickhouse catch-up")
            hold(observe_until - time.time())
    finally:
        facts["requests"] = traffic.stop()
        facts["probes"] = prober.stop()
        timeline["end"] = time.time()
        facts["refusals_after"] = reading("ingest refusals after", refusals, facts["missing"])
    if not problems:
        # Events accepted in the last seconds are still on their way to ClickHouse (freshness SLO 60 s).
        facts["drain_s"] = in_clickhouse(stand, organization, verdict.accepted_ids(facts), timeline["end"],
                                         defaults["drain_s"], facts["missing"], "clickhouse drain")
    return problems


def count_stores(scenario: dict[str, Any], stand: Any, target: dict[str, Any], facts: dict[str, Any]) -> None:
    ids = verdict.accepted_ids(facts)
    organization = stand_module.organization_uuid(target["organization"])
    missing = facts["missing"]
    facts["stores"] = {
        "journal": reading("journal", lambda: stand_module.journal_ids(
            stand.services, organization, facts["journal_start_epoch"], ids), missing),
        "clickhouse": reading("clickhouse", lambda: stand_module.clickhouse_ids(
            stand.state_dir, organization, ids), missing)}
    if any(spec["kind"] == "degraded_entered" for spec in scenario["invariants"]):
        facts["degraded_rows"] = reading("durability_log", lambda: stores.degraded_rows(
            stand_module.journal_sql(stand.services), facts["journal_start_epoch"]), missing)


def write_evidence(run_dir: Path, name: str, scenario: dict[str, Any], facts: dict[str, Any]) -> bool:
    with (run_dir / "requests.jsonl").open("x") as sink:
        sink.writelines(json.dumps(row) + "\n" for row in facts.get("requests", []))
    with (run_dir / "probes.jsonl").open("x") as sink:
        sink.writelines(json.dumps(row) + "\n" for row in facts.get("probes", []))
    stored = {key: value for key, value in facts.items() if key not in ("requests", "probes")}
    stored["per_second"] = verdict.per_second(facts)
    (run_dir / "facts.json").write_text(json.dumps(stored, indent=1, default=str) + "\n")
    checks = verdict.evaluate(scenario, facts)
    (run_dir / "verdict.json").write_text(json.dumps(verdict.as_json(name, checks), indent=1, ensure_ascii=False) + "\n")
    (run_dir / "verdict.md").write_text(verdict.render(name, scenario, checks, facts["timeline"]))
    return verdict.passed(checks)


def git_output(argv: list[str]) -> str:
    """"" when git is missing or fails: a fact left empty, never a reason to stop a drill."""
    try:
        result = subprocess.run(["git", "-C", str(ROOT), *argv], capture_output=True, text=True, timeout=30,
                                check=False)
    except (OSError, subprocess.SubprocessError):
        return ""
    return result.stdout.strip() if result.returncode == 0 else ""


def build_facts(git: Callable[[list[str]], str] = git_output) -> dict[str, Any]:
    """The commit this harness runs from. The stand records no build commit (staging-up.sh writes none to
    services.env or stack.env): its build is identified only by the binaries' size, mtime and hash."""
    return {"harness_commit": git(["rev-parse", "HEAD"]) or None,
            "harness_dirty": bool(git(["status", "--porcelain"])), "stand_commit": None}


def run(args: argparse.Namespace) -> int:
    document = scenarios.load(HERE / "scenarios.json")
    scenario = document["scenarios"].get(args.scenario)
    if scenario is None:
        raise faults.Refused(f"unknown scenario {args.scenario}; see: python3 -I tests/chaos/run.py list")
    stand = stand_module.Stand(args.state_dir)
    target, binaries = preflight(scenario, stand)
    args.out_root.mkdir(parents=True, exist_ok=True)
    run_dir = args.out_root / f"{args.scenario}--{time.strftime('%Y%m%dT%H%M%SZ', time.gmtime())}-{secrets.token_hex(2)}"
    facts: dict[str, Any] = {"scenario": args.scenario, "stand": stand_module.target_facts(stand.services),
                             "binaries": binaries, "build": build_facts(), "timeline": {}, "missing": [], "stores": {},
                             "catch_up_s": None, "drain_s": None}
    with stand_module.load_run().guard.CiLock(CI_LOCK):
        run_dir.mkdir()
        print(f"chaos {args.scenario}: {scenario['fault']['action']} {scenario['fault']['target']}, "
              f"≈ {expected_seconds(document, scenario)} s → {run_dir}")
        try:
            problems = drive(args.scenario, scenario, document, stand, target, binaries, facts)
            if not problems:
                count_stores(scenario, stand, target, facts)
        finally:
            facts.setdefault("requests", [])
            passed = write_evidence(run_dir, args.scenario, scenario, facts)
    if problems:
        print(f"chaos {args.scenario}: the stand did not come back: {problems}; restore it: "
              f"{faults.stand_restart(stand.state_dir)}", file=sys.stderr)
        return 2
    print(f"chaos {args.scenario}: {'PASS' if passed else 'FAIL'} → {run_dir}")
    return 0 if passed else 1


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("list")
    setup_command = commands.add_parser("setup")
    setup_command.add_argument("--state-dir", required=True, type=Path)
    run_command = commands.add_parser("run")
    run_command.add_argument("--scenario", required=True)
    run_command.add_argument("--state-dir", required=True, type=Path)
    run_command.add_argument("--out-root", type=Path, default=ROOT / "target/chaos")
    args = parser.parse_args(argv)
    handlers = {"list": list_scenarios, "setup": setup, "run": run}
    previous = child.install_exit_signals()
    guard = stand_module.load_run().guard
    try:
        return handlers[args.command](args)
    except (faults.Refused, guard.Refused) as error:
        print(f"chaos: refused: {error}", file=sys.stderr)
        return 3
    except faults.UndoFailed as error:
        print(f"chaos: {error}", file=sys.stderr)
        return 2
    except READ_ERRORS as error:
        print(f"chaos: {error}", file=sys.stderr)
        return 2
    finally:
        child.restore_signals(previous)


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
