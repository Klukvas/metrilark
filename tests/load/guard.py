"""Pure parts of the 5-02 load runner, tested offline (tests/load/*_test.py).

Target refusal, the profile schema, the machine-wide CI lock, Prometheus
text parsing and the verdict. Nothing here talks to the stand.
"""
from __future__ import annotations

import importlib.util
import json
import math
import os
import re
import shutil
import sys
import urllib.parse
from collections.abc import Callable, Mapping
from dataclasses import dataclass
from pathlib import Path
from typing import Any


def _load(name: str, file: str) -> Any:
    if name not in sys.modules:
        spec = importlib.util.spec_from_file_location(name, Path(__file__).resolve().parent / file)
        if spec is None or spec.loader is None:
            raise RuntimeError(f"cannot load tests/load/{file}")
        module = importlib.util.module_from_spec(spec)
        sys.modules[name] = module
        spec.loader.exec_module(module)
    return sys.modules[name]


windows = _load("metrilark_load_windows", "windows.py")
host_load = _load("metrilark_load_host_load", "host_load.py")
wait_analysis = _load("metrilark_load_wait_analysis", "wait_analysis.py")
EXPECTED_K6 = "grafana/k6:2.3.0"  # ADR-0009; the digest is resolved before the first run
CLOCK_SKEW_LIMIT_S = 5.0  # scripts/ci/lib.sh CLOCK_SKEW_LIMIT_SECONDS
LOOPBACK_HOSTS = frozenset({"localhost", "127.0.0.1", "::1"})
PROFILES_SCHEMA = "metrilark.load.profiles.v1"
SCRIPTS = frozenset({"ingest", "login"})
SCENARIO_KINDS = {"ingest": frozenset({"events", "abuse"}), "login": frozenset({"events", "login"})}
MIN_FREE_GIB = 10.0  # disk-hygiene floor for heavy work
MAX_K6_CPUS = 3.0  # of a ~5-CPU Docker VM (capacity.md): the rest is the stand's
GIB = 1024 ** 3
PID = re.compile(r"[1-9][0-9]{0,9}")


class Refused(RuntimeError):
    """The runner will not start: the message says why and what to change."""


# --- targets -----------------------------------------------------------------

def is_loopback(url: str) -> bool:
    parsed = urllib.parse.urlsplit(url)
    host = (parsed.hostname or "").lower()
    return (parsed.scheme in ("http", "https") and not parsed.username and not parsed.password
            and (host in LOOPBACK_HOSTS or host.endswith(".localhost")))


def allowed_targets(text: str) -> frozenset[str]:
    """One URL per line; blank lines and # comments ignored."""
    return frozenset(line.strip() for line in text.splitlines() if line.strip() and not line.lstrip().startswith("#"))


def check_targets(urls: list[str], allow_non_local: bool, target_file: Path | None) -> None:
    """Loopback targets pass. Any other needs --allow-non-local AND a target file that lists it."""
    if not urls:
        raise Refused("no target URL")
    remote = [url for url in urls if not is_loopback(url)]
    if not remote:
        return
    if not allow_non_local or target_file is None:
        raise Refused(f"refusing non-local target(s) {remote}: the harness targets the local stand; "
                      "a non-local run needs both --allow-non-local and --target-file listing each URL")
    try:
        listed = allowed_targets(target_file.read_text())
    except OSError as error:
        raise Refused(f"cannot read the target file {target_file}: {error}") from None
    missing = [url for url in remote if url not in listed]
    if missing:
        raise Refused(f"refusing {missing}: not listed in {target_file}")


def check_disk(path: Path, min_gib: float = MIN_FREE_GIB,
               usage: Callable[[Path], Any] = shutil.disk_usage) -> float:
    free = usage(path).free / GIB
    if free < min_gib:
        raise Refused(f"only {free:.1f} GiB free under {path}; need {min_gib:.0f} GiB")
    return free


def check_image(value: str | None) -> str:
    """The k6 image comes from METRILARK_K6_IMAGE only: no default, and pinned by digest."""
    if not value or not re.fullmatch(r"[a-z0-9][a-z0-9._/-]*(:[A-Za-z0-9._-]+)?@sha256:[0-9a-f]{64}", value):
        raise Refused(f"METRILARK_K6_IMAGE must be a digest-pinned reference, {EXPECTED_K6}@sha256:<64 hex>; "
                      "a bare tag can move (tests/load/README.md)")
    return value


def check_skew(host_epoch: float, database_epoch: float, limit: float = CLOCK_SKEW_LIMIT_S) -> float:
    """journal-pg runs in the Docker VM; its clock stamps accepted_at (scripts/ci/lib.sh check_clock_skew)."""
    skew = abs(host_epoch - database_epoch)
    if skew > limit:
        raise Refused(f"the Docker VM clock is {skew:.1f} s off the host clock (limit {limit:.0f} s); "
                      "restart Docker Desktop or resync its clock")
    return skew


def check_worker_running(stat: str, pid: int) -> None:
    """A load run that crashed while holding the worker leaves it stopped (ps state T)."""
    if stat.strip().startswith("T"):
        raise Refused(f"the stand worker (pid {pid}) is stopped, probably by an interrupted worker_replay; "
                      f"resume it first: kill -CONT {pid}")


def check_no_load_containers(names: list[str]) -> None:
    """A k6 container left by a killed runner may still be sending load: never start a second one."""
    if names:
        raise Refused(f"k6 container(s) of an earlier load run still exist: {', '.join(names)}; "
                      f"stop them first: docker rm -f {' '.join(names)}")


def check_fresh(lag_s: float | None, limit: float = 60.0) -> None:
    if lag_s is None or lag_s >= limit:
        raise Refused(f"the worker lags {lag_s} s behind (needs < {limit:.0f} s): a previous profile is still "
                      "draining; wait and retry")


# --- profiles ----------------------------------------------------------------

def scenario_seconds(spec: Mapping[str, Any]) -> int:
    if "stages" in spec:
        return sum(int(seconds) for seconds, _ in spec["stages"])
    return int(spec["duration_s"])


def scenario_peak(spec: Mapping[str, Any]) -> float:
    if "stages" in spec:
        return max(float(rate) for _, rate in spec["stages"])
    return float(spec["rate"])


def validate_profile(name: str, profile: Mapping[str, Any], budgets: Mapping[str, Any]) -> None:
    script = profile.get("script")
    if script not in SCRIPTS:
        raise ValueError(f"{name}: script must be one of {sorted(SCRIPTS)}")
    scenarios = profile.get("scenarios") or {}
    if not scenarios:
        raise ValueError(f"{name}: no scenarios")
    for scenario, spec in scenarios.items():
        if spec.get("kind") not in SCENARIO_KINDS[script]:
            raise ValueError(f"{name}.{scenario}: kind {spec.get('kind')!r} does not fit script {script}")
        if ("stages" in spec) == ("rate" in spec):
            raise ValueError(f"{name}.{scenario}: give either rate+duration_s or stages")
        if scenario_peak(spec) <= 0 or scenario_seconds(spec) <= 0:
            raise ValueError(f"{name}.{scenario}: rate and duration must be positive")
        if scenario not in profile.get("allowed_status", {}):
            raise ValueError(f"{name}.{scenario}: no allowed_status")
    if int(profile.get("duration_s", 0)) != max(scenario_seconds(spec) for spec in scenarios.values()):
        raise ValueError(f"{name}: duration_s differs from its longest scenario")
    if not profile.get("thresholds"):
        raise ValueError(f"{name}: thresholds encode the pass criteria and may not be empty")
    if not 0 < float(profile.get("k6_cpus", 0)) <= MAX_K6_CPUS:
        raise ValueError(f"{name}: k6_cpus must be in (0, {MAX_K6_CPUS}]: the generator shares the Docker VM")
    if not profile.get("proves") or not profile.get("does_not_prove"):
        raise ValueError(f"{name}: say what the profile proves and what it does not")
    roles = profile.get("runner", {}).get("rss_roles", [])
    unknown = [role for role in roles if role not in budgets]
    if unknown:
        raise ValueError(f"{name}: no RSS budget for {unknown}")


def load_profiles(path: Path) -> dict[str, Any]:
    document = json.loads(path.read_text())
    if document.get("schema") != PROFILES_SCHEMA:
        raise ValueError(f"{path}: schema must be {PROFILES_SCHEMA}")
    for name, profile in document["profiles"].items():
        validate_profile(name, profile, document["rss_budget_mib"])
    return document


# --- the machine-wide CI lock (scripts/ci/lib.sh acquire_lock) ----------------

def pid_alive(pid: int) -> bool | None:
    """True alive, False proven dead, None unknown (EPERM and the like keep the lock)."""
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    except PermissionError:
        return True
    except OSError:
        return None
    return True


@dataclass
class CiLock:
    """mkdir lock with an atomically published PID, like scripts/ci/lib.sh.

    A live or unknown owner refuses; a proven-dead owner is reclaimed through
    the same `reap` directory, never by a recursive delete."""

    path: Path
    alive: Callable[[int], bool | None] = pid_alive
    held: bool = False

    def acquire(self) -> None:
        for _ in range(2):
            try:
                self.path.mkdir()
            except FileExistsError:
                self._reclaim_or_refuse()
                continue
            tmp = self.path / "pid.tmp"
            tmp.write_text(f"{os.getpid()}\n")
            tmp.replace(self.path / "pid")
            self.held = True
            return
        raise Refused(f"CI lock {self.path} is still taken after reclaiming a stale owner")

    def _reclaim_or_refuse(self) -> None:
        holder = self._owner()
        if holder is None:
            raise Refused(f"CI lock {self.path}: owner PID missing or invalid (maybe being published); "
                          "a CI run or another load run holds the machine")
        state = self.alive(holder)
        if state is not False:
            raise Refused(f"CI lock {self.path} held by pid {holder} (CI or another load run); "
                          "load must never run concurrently with CI")
        try:
            (self.path / "reap").mkdir()
        except FileExistsError:
            raise Refused(f"CI lock {self.path}: another contender is checking it") from None
        if self._owner() != holder:
            (self.path / "reap").rmdir()
            raise Refused(f"CI lock {self.path}: owner changed while checking")
        (self.path / "pid").unlink()
        (self.path / "reap").rmdir()
        self.path.rmdir()

    def _owner(self) -> int | None:
        try:
            text = (self.path / "pid").read_text().strip()
        except OSError:
            return None
        return int(text) if PID.fullmatch(text) else None

    def release(self) -> None:
        if not self.held:
            return
        if self._owner() == os.getpid():
            (self.path / "pid").unlink()
            self.path.rmdir()
        self.held = False

    def __enter__(self) -> "CiLock":
        self.acquire()
        return self

    def __exit__(self, *_: object) -> None:
        self.release()


def stand_owner(lock_dir: Path) -> str | None:
    try:
        return (lock_dir / "state").read_text().strip() or None
    except OSError:
        return None


def check_stand_owner(lock_dir: Path, state_dir: Path) -> None:
    owner = stand_owner(lock_dir)
    if owner is None or Path(owner).resolve() != state_dir.resolve():
        raise Refused(f"the stand lock {lock_dir} names {owner or 'no stand'}, not {state_dir}: "
                      "start the stand with scripts/dev/staging-up.sh first")


# --- Prometheus text ----------------------------------------------------------

SAMPLE = re.compile(r'^([a-zA-Z_:][a-zA-Z0-9_:]*)(\{([^}]*)\})?\s+(\S+)')
LABEL = re.compile(r'([a-zA-Z_][a-zA-Z0-9_]*)="((?:[^"\\]|\\.)*)"')

Series = tuple[str, frozenset[tuple[str, str]]]


def parse_metrics(text: str) -> dict[Series, float]:
    values: dict[Series, float] = {}
    for line in text.splitlines():
        match = SAMPLE.match(line)
        if not match or line.startswith("#"):
            continue
        labels = frozenset(LABEL.findall(match[3] or ""))
        try:
            values[(match[1], labels)] = float(match[4])
        except ValueError:
            continue
    return values


def total(values: Mapping[Series, float], name: str, **labels: str) -> float:
    wanted = set(labels.items())
    return sum(value for (metric, series), value in values.items() if metric == name and wanted <= series)


def unavailable_reasons(before: Mapping[Series, float], after: Mapping[Series, float]) -> dict[str, float]:
    reasons: dict[str, float] = {}
    for (metric, series), value in after.items():
        labels = dict(series)
        if metric == "ingest_responses_total" and labels.get("status") == "503":
            grown = value - before.get((metric, series), 0.0)
            if grown > 0:
                reasons[labels.get("reason", "")] = reasons.get(labels.get("reason", ""), 0.0) + grown
    return reasons


def grown_counters(before: Mapping[Series, float], after: Mapping[Series, float],
                   prefix: str, suffix: str) -> dict[str, float]:
    """Counters named prefix…suffix that grew during the run, keyed by `name{labels}`."""
    grown = {}
    for (metric, series), value in after.items():
        if metric.startswith(prefix) and metric.endswith(suffix):
            delta = value - before.get((metric, series), 0.0)
            if delta > 0:
                labels = ",".join(f'{key}="{label}"' for key, label in sorted(series))
                grown[f"{metric}{{{labels}}}"] = delta
    return grown


def percentile(samples: list[float], fraction: float) -> float | None:
    if not samples:
        return None
    ordered = sorted(samples)
    return ordered[max(0, math.ceil(fraction * len(ordered)) - 1)]


# --- verdict -------------------------------------------------------------------

@dataclass(frozen=True)
class Check:
    name: str
    passed: bool
    detail: str


def k6_thresholds(summary: Mapping[str, Any]) -> list[Check]:
    checks = []
    for metric, body in sorted(summary.get("metrics", {}).items()):
        for expression, result in sorted((body.get("thresholds") or {}).items()):
            passed = bool(result.get("ok")) if isinstance(result, dict) else bool(result)
            checks.append(Check(f"k6 {metric} {expression}", passed, "threshold"))
    return checks


def counter(summary: Mapping[str, Any], metric: str) -> float:
    """A k6 counter's count; a metric that never got a sample is absent and counts 0."""
    values = summary.get("metrics", {}).get(metric, {}).get("values", {})
    return float(values.get("count", 0.0))


def rate_checks(profile: Mapping[str, Any], summary: Mapping[str, Any],
                plan: Mapping[str, Any] | None = None) -> list[Check]:
    """An open-model run proves nothing if k6 could not start the offered requests. When the generator's
    VUs were capped below what the rate wanted, a shortfall is said to be the generator's."""
    dropped = counter(summary, "dropped_iterations")
    limited = dropped > 0 and isinstance(plan, Mapping) and plan.get("capped")
    note = f" — generator-limited: capped at {plan['cap']} VUs" if limited and plan else ""
    checks = [Check("k6 dropped_iterations = 0", dropped == 0, f"{dropped:.0f} dropped{note}")]
    for scenario, spec in profile["scenarios"].items():
        expected = windows.scenario_requests(spec)
        sent = counter(summary, f"http_reqs{{scenario:{scenario}}}")
        checks.append(Check(f"{scenario}: requests ≥ 99 % of offered", sent >= 0.99 * expected,
                            f"{sent:.0f} of {expected:.0f}"))
    return checks


def run_peak(sampled: float | None, lifetime: tuple[float | None, float | None] | None) -> float | None:
    """The memory peak of this run.

    The OS lifetime peak catches spikes between `ps` samples, but it counts
    from the process start: only growth during the run is this run's peak.
    Without growth the run stayed under the earlier peak, and the samples
    are the best evidence left."""
    before, after = lifetime or (None, None)
    if before is not None and after is not None and after > before:
        return max(after, sampled or 0.0)
    return sampled


def rss_checks(roles: list[str], budgets: Mapping[str, float], facts: Mapping[str, Any]) -> list[Check]:
    checks = []
    for role in roles:
        sampled = facts.get("rss_peak_mib", {}).get(role)
        lifetime = facts.get("lifetime_peak_mib", {}).get(role)
        if sampled is None and role == "INGEST_B" and not facts.get("has_ingest_b"):
            continue
        peak, limit = run_peak(sampled, lifetime), float(budgets[role])
        # The lifetime peak is phys_footprint on macOS (VmHWM on Linux), not RSS: usually
        # ≥ RSS for these processes, so comparing it with the RSS budget is conservative.
        checks.append(Check(f"memory {role} ≤ {limit:.0f} MiB (RSS samples; lifetime peak: macOS footprint)",
                            peak is not None and peak <= limit,
                            f"run peak {peak}, sampled RSS {sampled}, lifetime peak before/after {lifetime} MiB"))
    return checks


def sampler_gaps(rows: list[Mapping[str, Any]]) -> Check:
    """Readings the sampler missed are reported, never silently counted as good.

    The rule: a check fails when ALL of its readings are missing (no RSS
    sample, no limiter reading) and an SLO or ceiling window with no reading
    at its edge is judged bad. Single gaps only thin the evidence; their count
    is listed here for the reader."""
    missing: dict[str, int] = {}
    for row in rows:
        for name in row.get("missing", []):
            missing[name] = missing.get(name, 0) + 1
    detail = f"{len(rows)} ticks; missing readings {json.dumps(missing, sort_keys=True) if missing else 'none'}"
    return Check("sampler readings (informational)", True, detail)


def generator_checks(facts: Mapping[str, Any]) -> list[Check]:
    """What the generator was allowed and what it used: never a pass criterion, always shown."""
    plan = facts.get("generator_vus")
    if isinstance(plan, Mapping):
        parts = [f"{name}: pre-allocated {entry['pre_allocated_vus']}, max {entry['max_vus']}"
                 + (f" (uncapped {entry['uncapped_max_vus']})" if entry["max_vus"] < entry["uncapped_max_vus"] else "")
                 for name, entry in sorted(plan["scenarios"].items())]
        why = (f"{plan['vu_budget_mib']} MiB per VU + {plan['base_mib']} MiB ≤ {plan['memory_mib']} MiB; "
               + ("below the uncapped maximum, a shortfall is the generator's" if plan["capped"] else "nothing reduced"))
        vus = Check(f"generator capped at {plan['cap']} VUs (informational)", True, f"{'; '.join(parts)}; {why}")
    else:
        vus = Check("generator VUs (informational)", True, "not recorded")
    peak = facts.get("generator_memory_peak_mib")
    memory = Check("generator memory peak (informational)", True,
                   f"{peak:.0f} MiB (docker stats every 5 s)" if isinstance(peak, (int, float)) else "not sampled")
    return [vus, memory]


NON_DEFAULT_STAND = "stand journal resources: non-default"
DIAGNOSTIC_TAG = "diagnostic: non-default stand"
# The exit code of a PASS or FAIL on a stand with raised journal limits: no wrapper may read it as a
# pass (0) or a failure (1) of the standard profile. INVALID keeps 4: it says nothing about any stand.
DIAGNOSTIC_EXIT = 5
VERDICT_EXITS = (0, 1)


def diagnostic_stand(environment: Mapping[str, Any]) -> bool:
    return bool(environment.get("journal_resources"))


def console_status(status: str, environment: Mapping[str, Any]) -> str:
    return f"{status} ({DIAGNOSTIC_TAG})" if diagnostic_stand(environment) else status


def exit_code(code: int, environment: Mapping[str, Any]) -> int:
    return DIAGNOSTIC_EXIT if code in VERDICT_EXITS and diagnostic_stand(environment) else code


def stand_checks(facts: Mapping[str, Any]) -> list[Check]:
    """Never a pass criterion, always shown: a diagnostic run on raised journal limits
    (staging-up.sh up --journal-resources) and the send order the run used."""
    environment = facts.get("environment") or {}
    resources, mode = environment.get("journal_resources"), environment.get("journal") or "unrecorded"
    if resources:
        stand = Check(f"{NON_DEFAULT_STAND} {resources} on the {mode} journal (informational)", True,
                      "a diagnostic run, not the profile's result: the journal database limits were raised "
                      "for this stand only")
    else:
        source = f"deploy/local-staging.journal-{mode}.yml" if mode in ("light", "full") else "journal mode not recorded"
        stand = Check(f"stand journal: {mode}, committed limits (informational)", True, source)
    order = facts.get("shape_order")
    if isinstance(order, Mapping) and isinstance(order.get("order_clustering"), Mapping):
        parts = [f"{window} requests: ≤ {entry['max_same_organization']} of one organization, "
                 f"{entry['share_over_organization_bodies']:.2%} of windows over 25"
                 for window, entry in sorted(order["order_clustering"].items(), key=lambda item: int(item[0]))]
        shown = f"seed {order.get('order_seed')}; " + "; ".join(parts)
    else:
        shown = "not recorded"
    return [stand, Check("send order clustering (informational)", True, shown)]


# 503 reasons that can answer a request whose rows were already committed (ADR-0001 §7: at-least-once;
# an SDK retries with the same event id, k6 does not retry). The server labels a 503 with its reason
# only: whether rows were written (journal_pg::Persistence) reaches no metric (the only 503 counter is
# ingest_responses_total{status,reason}, crates/ingestion/src/http/response.rs:362). So no exact count of
# rows committed without ACK exists; the allowance is every 503 of these reasons, one row each, because
# k6 sends one event per body (tests/load/k6/lib.js:228). It is an upper bound: some of these 503s wrote
# nothing (no inserts, or a failure before COMMIT).
COMMITTED_WITHOUT_ACK_REASONS = {
    # The standby did not flush L in time after a COMMIT; with inserts, committed without ACK
    # (crates/ingestion/src/journal_pg/attempt.rs:310-315, 373-376; journal_pg/error.rs:69-72, 188).
    "lsn_barrier": "standby flush LSN late after COMMIT",
    # A driver or server failure during the barrier after a COMMIT with inserts (attempt.rs:358-367,
    # error.rs:76-79, 190), or no synchronous standby after a COMMIT with inserts (attempt.rs:334,
    # error.rs:73-75, 189).
    "replica_wait": "barrier failed or standby LSN unavailable after COMMIT",
    # The ACK bound passed after COMMIT (attempt.rs:466-480, 373-378) or while COMMIT was in flight,
    # outcome unknown (attempt.rs:291-294).
    "ack_deadline": "ACK bound passed after or during COMMIT",
    # COMMIT failed or the connection ended with COMMIT in flight: outcome unknown
    # (journal_pg/error.rs:45-47, 178, 206-210).
    "commit_unknown": "COMMIT outcome unknown",
}


def journal_check(journal: float | None, accepted: float, reasons: Mapping[str, float]) -> Check:
    """Every accepted event is in the journal, and any extra row is one the server may have committed
    before answering 503. Fewer rows than accepted events is a lost acknowledged event: always FAIL."""
    counted = {reason: reasons.get(reason, 0.0) for reason in COMMITTED_WITHOUT_ACK_REASONS
               if reasons.get(reason, 0.0) > 0}
    allowance = sum(counted.values())
    shown = ", ".join(f"{reason} {value:.0f}" for reason, value in sorted(counted.items())) or "none"
    detail = (f"journal {journal}, k6 accepted {accepted:.0f}, possibly committed without ACK {allowance:.0f} "
              f"({shown}; upper bound: 503s of these reasons, one event per body; the server does not count "
              "rows by persistence)")
    if journal is None:
        passed = False
    elif journal < accepted:
        passed, detail = False, f"{detail}; {accepted - journal:.0f} accepted event(s) missing from the journal"
    else:
        passed = journal <= accepted + allowance
    return Check("journal rows in [k6 accepted, k6 accepted + 503s after a possible commit]", passed, detail)


def journal_duplicates_check(rows: float | None, distinct: float | None) -> Check:
    """A key written twice is a double write, whatever the 503 allowance above would let through."""
    passed = rows is not None and distinct is not None and rows == distinct
    duplicates = f"{rows - distinct:.0f}" if rows is not None and distinct is not None else "unknown"
    return Check("journal has no duplicate event keys (environment, source class, event id)", passed,
                 f"rows {rows}, distinct keys {distinct}, duplicates {duplicates}")


HOST_BUSY = "host busy"


def host_check(facts: Mapping[str, Any]) -> Check:
    """Informational only: other work on the host never turns a PASS into a FAIL or back."""
    busy, detail = host_load.summary(facts.get("rows", []), facts.get("host_load"))
    if busy:
        return Check(f"{HOST_BUSY}: other work above {host_load.BUSY_CORES:g} cores over "
                     f"{host_load.BUSY_WINDOW_S:.0f} s (informational)", True, detail)
    return Check("host load (informational)", True, detail)


def ceiling_checks(runner: Mapping[str, Any], document: Mapping[str, Any], facts: Mapping[str, Any]) -> list[Check]:
    """The ceiling must hold near its documented value, not merely below some cap."""
    targets, n_live = facts.get("ingest_targets", 1), facts.get("n_live")
    checks = [Check("limiter n_live = ingest instances under load", n_live == targets,
                    f"n_live {n_live}, instances {targets}")]
    expected = float(document["global_ceiling_eps"])
    low, high = runner["ceiling_floor"] * expected, expected * (1 + runner["ceiling_tolerance"])
    rates = windows.ceiling_rates(facts.get("rows", []), runner["ceiling_settle_s"], runner["ceiling_window_s"])
    inside = bool(rates) and all(rate is not None and low <= rate <= high for rate in rates)
    shown = ", ".join("unmeasured" if rate is None else f"{rate:.1f}" for rate in rates)
    checks.append(Check(f"accepted per {runner['ceiling_window_s']} s window in [{low:.0f}, {high:.0f}] EPS",
                        inside, shown or "no full window"))
    return checks


def evaluate(profile: Mapping[str, Any], document: Mapping[str, Any], facts: Mapping[str, Any]) -> list[Check]:
    """Pass/fail of one run: k6 thresholds plus the runner's own criteria."""
    runner = profile.get("runner", {})
    summary = facts.get("summary") or {}
    checks = [Check("k6 exit code", facts.get("k6_exit") == 0, f"exit {facts.get('k6_exit')}")]
    checks += k6_thresholds(summary) or [Check("k6 summary", False, "no thresholds in summary.json")]
    checks += rate_checks(profile, summary, facts.get("generator_vus"))
    checks += generator_checks(facts)
    checks += stand_checks(facts)
    checks += rss_checks(runner.get("rss_roles", []), document["rss_budget_mib"], facts)
    rows = facts.get("rows", [])
    checks.append(sampler_gaps(rows))
    checks.append(host_check(facts))
    if "journal_waits" in facts:
        checks.append(Check("journal waits (informational)", True, wait_analysis.detail(facts["journal_waits"])))
    if runner.get("slo_windows"):
        ack = windows.ack_slo(rows, runner.get("slo_eps_tolerance", 0.0))
        checks.append(Check("SLO latency per 5-min window (le=\"0.2\")", ack.passed, ack.detail))
    if runner.get("freshness"):
        fresh = windows.freshness_slo(rows)
        checks.append(Check("SLO freshness per 5-min window", fresh.passed, fresh.detail))
    if runner.get("journal_check"):
        checks.append(journal_check(facts.get("journal_rows"), counter(summary, "accepted_events"),
                                    facts.get("unavailable_reasons", {})))
        checks.append(journal_duplicates_check(facts.get("journal_rows"), facts.get("journal_distinct_keys")))
    if "ceiling_window_s" in runner:
        checks += ceiling_checks(runner, document, facts)
    reasons = facts.get("unavailable_reasons", {})
    if "unavailable_reasons_allowed" in runner:
        other = {key: value for key, value in reasons.items() if key not in runner["unavailable_reasons_allowed"]}
        checks.append(Check("503 only for the allowed reasons", not other, json.dumps(reasons, sort_keys=True)))
    for reason in runner.get("unavailable_reasons_required", []):
        checks.append(Check(f"503 {reason} seen", reasons.get(reason, 0) > 0, json.dumps(reasons, sort_keys=True)))
    if "drain_eps_min" in runner:
        drain = facts.get("drain_eps")
        checks.append(Check(f"worker drain ≥ {runner['drain_eps_min']} EPS",
                            drain is not None and drain >= runner["drain_eps_min"], f"drain {drain}"))
    return checks


def is_diagnostic(checks: list[Check]) -> bool:
    return any(check.name.startswith(NON_DEFAULT_STAND) for check in checks)


def render_verdict(profile_name: str, checks: list[Check]) -> str:
    passed = all(check.passed for check in checks)
    title = f"{profile_name} ({DIAGNOSTIC_TAG})" if is_diagnostic(checks) else profile_name
    lines = [f"# {title}: {'PASS' if passed else 'FAIL'}", ""]
    if any(check.name.startswith(HOST_BUSY) for check in checks):
        lines += ["Other work on the host used more than the allowed CPU during this run (see «host busy»): "
                  "its numbers are not clean capacity evidence. The status above is unchanged by it.", ""]
    lines += [f"- {'ok  ' if check.passed else 'FAIL'} {check.name} — {check.detail}" for check in checks]
    return "\n".join(lines) + "\n"
