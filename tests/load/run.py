#!/usr/bin/env python3
"""5-02 load runner for the local staging stand (scripts/dev/staging-up.sh).

    python3 -I tests/load/run.py plan
    python3 -I tests/load/run.py setup --state-dir DIR
    METRILARK_K6_IMAGE=grafana/k6:2.3.0@sha256:<digest> python3 -I tests/load/run.py run --profile NAME \\
        --state-dir DIR [--out-root target/load] [--seed 502] [--ingest-url URL ...] [--login-url URL] \\
        [--allow-non-local --target-file FILE]

`setup` registers its own owners on the stand (at most three organizations
each: the API's per-user creation limit; setup_orgs.py lists every limiter it
meets and honours each Retry-After), creates the load organizations (paid via
the stand's fake checkout) with their projects and one trial organization for
the abuse profile, records each step in DIR/load/setup-progress.json (0600,
with the owners' passwords), writes DIR/load/targets.json (0600, admitted:
false) and waits until every one of their sites gets a 202, at most
admission.ADMISSION_BOUND_S (180 s) after the last payment; a second `setup`
continues where the first stopped. `run` refuses a target that is not admitted yet. `run`:

1. refuses any non-loopback target unless --allow-non-local AND --target-file
   (listing every URL) are both given, and a k6 image not pinned by digest;
2. checks free disk, that the stand lock names DIR, that every recorded stand
   process is the one that was started and the worker is not stopped, that
   ingest answers /readyz, that the Docker VM clock is within 5 s of the host
   and that the worker lags < 60 s (no earlier profile still draining);
3. takes the machine-wide CI lock (/tmp/metrilark-ci.lock, like scripts/ci.sh),
   so a load run and CI never overlap;
4. records environment facts, then runs k6 in Docker with the profile's
   --cpus, output to k6.log, killed past duration + 300 s, and samples process
   memory, container stats and the ingest/worker metrics every few seconds;
5. writes one directory per run (k6.log, summary.json, samples.jsonl,
   facts.json, verdict.json, verdict.md) and removes only what it created: its
   k6 container and its lock. worker_replay holds the stand worker with
   SIGSTOP and resumes it on every exit path; SIGTERM and SIGHUP run the same
   cleanup as a normal exit.

Exit codes of `run`: 0 PASS, 1 FAIL (a criterion missed while the environment
held; also a database container stopped, OOM-killed or restarted under the load),
2 harness error (no verdict), 3 refused before the start, 4 INVALID: the
environment went away (stand_health.py names the evidence: the Docker engine
refusing, or a database unreachable from the host and from ingest while its
container runs clean) or k6 was killed for memory (OOMKilled, SIGKILL before its
summary); k6 stops early, the verdict keeps the reason, the first failed probe,
the containers' state and what was measured. 5 DIAGNOSTIC: a PASS or FAIL on a
stand with raised journal limits (staging-up.sh --journal-resources), never a
profile's result; INVALID there stays 4, its console line still marked diagnostic.
"""
from __future__ import annotations

import argparse
import http.client
import importlib.util
import json
import os
import platform
import secrets
import signal
import subprocess
import sys
import time
import urllib.parse
import uuid
from collections.abc import Callable
from pathlib import Path
from types import ModuleType
from typing import Any

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
CI_LOCK = Path(os.environ.get("METRILARK_CI_LOCK", "/tmp/metrilark-ci.lock"))
STAND_LOCK = Path(os.environ.get("METRILARK_STAND_LOCK", "/tmp/metrilark-stand.lock"))
SAMPLE_SECONDS = 5.0
LIMITER_SAMPLE_EVERY = 12  # the instance count once a minute: one psql exec each time
DEADLINE_MARGIN_SECONDS = 300.0  # k6 setup, graceful stop and summary on top of the profile
PAID_PLAN = "paid_5m"
SUBSCRIPTION_WAIT_SECONDS = 120.0
TARGET_FIELDS = ("run", "organizations", "sites", "abuse_organization", "abuse_domain", "abuse_public_id")
DRAIN_POLL_SECONDS = 2.0
STACK_ROLES = ("API", "INGEST", "INGEST_B", "WORKER")
SAMPLER_ERRORS = (OSError, ValueError, RuntimeError, http.client.HTTPException, subprocess.SubprocessError)


def load(name: str, path: Path) -> ModuleType:
    if name not in sys.modules:
        spec = importlib.util.spec_from_file_location(name, path)
        if spec is None or spec.loader is None:
            raise RuntimeError(f"cannot load {path}")
        module = importlib.util.module_from_spec(spec)
        sys.modules[name] = module
        spec.loader.exec_module(module)
    return sys.modules[name]


guard = load("metrilark_load_guard", HERE / "guard.py")
traffic = load("metrilark_load_traffic", HERE / "traffic.py")
child = load("metrilark_load_process", HERE / "process.py")
peak = load("metrilark_load_peak", HERE / "peak.py")
admission = load("metrilark_load_admission", HERE / "admission.py")
setup_orgs = load("metrilark_load_setup_orgs", HERE / "setup_orgs.py")
stand_health = load("metrilark_load_stand_health", HERE / "stand_health.py")
generator = load("metrilark_load_generator", HERE / "generator.py")
run_files = load("metrilark_load_run_files", HERE / "run_files.py")
host_load = load("metrilark_load_host_load", HERE / "host_load.py")
wait_probe = load("metrilark_load_wait_probe", HERE / "wait_probe.py")
CONTAINER_LABEL, K6_MEMORY = generator.CONTAINER_LABEL, generator.K6_MEMORY
in_container, k6_command = generator.in_container, generator.k6_command


def stand_modules() -> tuple[ModuleType, ModuleType, ModuleType, ModuleType]:
    dev = ROOT / "scripts/dev"
    return (load("metrilark_stand_services", dev / "stand_services.py"),
            load("metrilark_stack_processes", dev / "stack_processes.py"),
            load("metrilark_stand_bootstrap", dev / "stand_bootstrap.py"),
            load("metrilark_portfolio_load", dev / "portfolio_load.py"))


def billing_module() -> ModuleType:
    return load("metrilark_stand_billing", ROOT / "scripts/ci/stand_billing.py")


def command(args: list[str], timeout: float = 60) -> str:
    result = subprocess.run(args, capture_output=True, text=True, timeout=timeout, check=False)
    return result.stdout.strip() if result.returncode == 0 else ""


# --- plan ------------------------------------------------------------------------

def plan(args: argparse.Namespace) -> int:
    document = guard.load_profiles(HERE / "profiles.json")
    for name, profile in document["profiles"].items():
        rates = ", ".join(f"{scenario} {guard.scenario_peak(spec):g}/s"
                          for scenario, spec in profile["scenarios"].items())
        print(f"{name}: {rates}, {profile['duration_s'] // 60} min, k6 --cpus {profile['k6_cpus']:g} "
              f"— {profile['source']}")
        print(f"  proves: {profile['proves']}; does not prove: {profile['does_not_prove']}")
        print(f"  METRILARK_K6_IMAGE={guard.EXPECTED_K6}@sha256:<digest> "
              f"python3 -I tests/load/run.py run --profile {name} --state-dir DIR")
    return 0


# --- setup -----------------------------------------------------------------------

def subscribed(api: Any, organization: str) -> bool:
    subscription = api.call("GET", f"/api/v1/orgs/{organization}/subscription", 200)
    return subscription.get("state") == "active" and subscription.get("plan_id") == PAID_PLAN


def paid_upgrade(api: Any, pacer: Any, services: dict[str, str], stand: ModuleType, processes: ModuleType,
                 organization: str) -> None:
    """Idempotent: a setup that stopped after the payment finds the subscription active."""
    if subscribed(api, organization):
        return
    billing = billing_module()
    checkout = pacer.call(api, f"checkout of {organization}", "POST",
                          f"/api/v1/orgs/{organization}/subscription/checkout", 201,
                          {"plan_id": PAID_PLAN}, {"Idempotency-Key": str(uuid.uuid4())})
    path = billing.checkout_page_path(str(checkout.get("url")), stand.fake_page_origin(services))
    if billing.Stand(services, stand, processes).press_pay(path) != 200:
        raise RuntimeError(f"the fake checkout page refused the payment for {organization}")
    deadline = time.monotonic() + SUBSCRIPTION_WAIT_SECONDS
    while time.monotonic() < deadline:
        if subscribed(api, organization):
            return
        time.sleep(1)
    raise RuntimeError(f"{organization}: {PAID_PLAN} not active after {SUBSCRIPTION_WAIT_SECONDS:.0f}s")


def create_project(api: Any, pacer: Any, bootstrap: ModuleType, organization: str, name: str, domain: str) -> str:
    project = bootstrap.type_id(pacer.call(api, f"project {name}", "POST", f"/api/v1/orgs/{organization}/projects",
                                           201, {"name": name, "timezone": "Etc/UTC", "domains": [domain]}), "prj")
    environments = api.call("GET", f"/api/v1/orgs/{organization}/projects/{project}/environments", 200)
    return bootstrap.production_public_id(environments)


def targets_path(state_dir: Path) -> Path:
    return state_dir / "load" / "targets.json"


def setup_command(state_dir: Path) -> str:
    return f"python3 -I tests/load/run.py setup --state-dir {state_dir}"


def target_public_ids(targets: dict[str, Any]) -> list[str]:
    return [site["public_id"] for site in targets["sites"]] + [targets["abuse_public_id"]]


def progress_path(state_dir: Path) -> Path:
    """Owners (with their passwords) and what setup has created so far; never copied into a run."""
    return state_dir / "load" / "setup-progress.json"


def create_targets(args: argparse.Namespace, services: dict[str, str], progress_file: Path) -> dict[str, Any]:
    """Everything but admission: the paid organizations, their sites and the trial abuse organization."""
    stand, processes, bootstrap, _ = stand_modules()
    pacer = setup_orgs.Pacer(say=lambda line: print(f"load setup: {line}"))
    mailpit = f"http://127.0.0.1:{services['STAND_MAILPIT_PORT']}"
    port = setup_orgs.Stand(
        connect=lambda: bootstrap.StandApi(processes, services["STAND_APP_HOST"], int(services["STAND_HTTPS_PORT"])),
        token=lambda email: bootstrap.wait_for_token(mailpit, email),
        pay=lambda api, organization: paid_upgrade(api, pacer, services, stand, processes, organization),
        project=lambda api, organization, name, domain: create_project(api, pacer, bootstrap, organization, name,
                                                                       domain),
        type_id=bootstrap.type_id)
    if progress_file.exists():
        progress = admission.read_document(progress_file, guard.Refused)
        print(f"load setup: continuing run {progress['run']} from {progress_file}")
    else:
        progress = setup_orgs.new_progress(args.organizations, args.sites)
    builder = setup_orgs.Builder(progress, lambda document: admission.save_private(progress_file, document), port, pacer)
    organizations = progress["organizations_wanted"]
    weights = traffic.site_weights(progress["sites_wanted"], organizations, traffic.DEFAULT_TOP_RATE_EPS)
    return builder.build(traffic.snake_owners(weights, organizations), traffic.site_domain)


def setup(args: argparse.Namespace) -> int:
    stand, processes, _, portfolio = stand_modules()
    services, _ = check_stand(args.state_dir)
    values = portfolio.stand_values(args.state_dir)
    guard.check_targets([values["METRILARK_LIVE_BASE_URL"]], False, None)
    targets_file = targets_path(args.state_dir)
    targets = admission.pending(targets_file, TARGET_FIELDS, guard.Refused)
    if targets is None:
        targets_file.parent.mkdir(mode=0o700, exist_ok=True)
        targets = create_targets(args, services, progress_path(args.state_dir))
        admission.save_private(targets_file, targets)
    else:
        print(f"load setup: continuing the organizations of run {targets['run']} from {targets_file}")
    client = billing_module().Stand(services, stand, processes)
    admission.wait_all(client.post_event, target_public_ids(targets), targets["paid_at"],
                       say=lambda line: print(f"load setup: {line}"), counts=unavailable_counts(services))
    admission.save_private(targets_file, {**targets, "admitted": True})
    print(f"load setup: {len(targets['organizations'])} paid organizations ({PAID_PLAN}), {len(targets['sites'])} "
          f"sites, 1 trial abuse organization, every site admitted → {targets_file}")
    return 0


def read_targets(state_dir: Path) -> dict[str, Any]:
    path = targets_path(state_dir)
    if not path.exists():
        raise guard.Refused(f"no load targets: run {setup_command(state_dir)}")
    targets = admission.read_document(path, guard.Refused)
    admission.check_admitted(targets, path, setup_command(state_dir), guard.Refused)
    return targets


# --- the stand during a run ---------------------------------------------------------

def check_stand(state_dir: Path) -> tuple[dict[str, str], dict[str, str]]:
    stand, processes, bootstrap, _ = stand_modules()
    guard.check_stand_owner(STAND_LOCK, state_dir)
    services = stand.read_services(state_dir / "services.env")
    state = bootstrap.running_state(state_dir, processes)
    for role in processes.recorded_roles(state):
        pid, marker, started = processes.recorded_process(state, role)
        if not processes.is_ours(pid, marker, started):
            raise guard.Refused(f"stand process {role} (pid {pid}) is not the one the stand started")
    worker, _, _ = processes.recorded_process(state, "WORKER")
    guard.check_worker_running(command(["ps", "-o", "stat=", "-p", str(worker)]), worker)
    if processes.http_status(int(services["STAND_INGEST_OPS_PORT"]), "/readyz") != 200:
        raise guard.Refused("ingest /readyz is not 200: the stand is not ready")
    return services, state


def ingest_urls(services: dict[str, str]) -> list[str]:
    urls = [f"http://127.0.0.1:{services['STAND_INGEST_PORT']}"]
    if services.get("STAND_INGEST_REPLICAS") == "2":
        urls.append(f"http://127.0.0.1:{services['STAND_INGEST_B_PORT']}")
    return urls


def scrape(port: int) -> dict[Any, float]:
    connection = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
    try:
        connection.request("GET", "/metrics")
        response = connection.getresponse()
        return guard.parse_metrics(response.read().decode(errors="replace")) if response.status == 200 else {}
    except OSError:
        return {}
    finally:
        connection.close()


def metric_ports(services: dict[str, str]) -> dict[str, int]:
    ports = {"INGEST": int(services["STAND_INGEST_OPS_PORT"]), "WORKER": int(services["STAND_WORKER_OPS_PORT"])}
    if services.get("STAND_INGEST_REPLICAS") == "2":
        ports["INGEST_B"] = int(services["STAND_INGEST_B_OPS_PORT"])
    return ports


def unavailable_counts(services: dict[str, str],
                       read: Callable[[int], dict[Any, float]] = scrape) -> Callable[[], dict[str, dict[str, float]]]:
    """ingest_responses_total{status="503"} by reason, per ingest replica whose /metrics answered."""
    ports = {role: port for role, port in metric_ports(services).items() if role.startswith("INGEST")}

    def counts() -> dict[str, dict[str, float]]:
        replicas: dict[str, dict[str, float]] = {}
        for role, port in ports.items():
            sample = read(port)
            if not sample:
                continue
            totals: dict[str, float] = {}
            for (metric, series), value in sample.items():
                labels = dict(series)
                if metric == "ingest_responses_total" and labels.get("status") == "503":
                    reason = labels.get("reason", "")
                    totals[reason] = totals.get(reason, 0.0) + value
            replicas[role] = totals
        return replicas
    return counts


def freshness_lag(services: dict[str, str]) -> float | None:
    processed = guard.total(scrape(int(services["STAND_WORKER_OPS_PORT"])),
                            "processing_processed_until_timestamp_seconds")
    return time.time() - processed if processed > 0 else None


def role_pids(state: dict[str, str]) -> dict[str, int]:
    _, processes, _, _ = stand_modules()
    pids = {role: processes.recorded_process(state, role)[0] for role in STACK_ROLES}
    return {role: pid for role, pid in pids.items() if pid}


def reading(name: str, read: Callable[[], Any], missing: list[str]) -> Any:
    """One sampler reading; a failure is recorded by name instead of ending the run."""
    try:
        return read()
    except SAMPLER_ERRORS:
        missing.append(name)
        return None


def ps_sample(pid: int) -> dict[str, float]:
    fields = command(["ps", "-o", "rss=,%cpu=", "-p", str(pid)], timeout=10).split()
    if len(fields) != 2:
        raise RuntimeError(f"ps gave no reading for pid {pid}")
    return {"rss_mib": int(fields[0]) / 1024, "cpu_percent": float(fields[1].replace(",", "."))}


def process_sample(state: dict[str, str], missing: list[str]) -> dict[str, dict[str, float]]:
    sample = {}
    for role, pid in role_pids(state).items():
        value = reading(f"ps_{role}", lambda pid=pid: ps_sample(pid), missing)
        if value is not None:
            sample[role] = value
    return sample


def host_processes(state: dict[str, str], system: str | None = None) -> dict[str, Any]:
    """Top host processes and the CPU of other work (host_load.py); the stand's and our own pids excluded.
    A failed, empty or unsupported listing raises: the sampler records it as missing, not as a quiet host."""
    unsupported = host_load.process_support(platform.system() if system is None else system)
    if unsupported:
        raise RuntimeError(f"host process sample {unsupported}")
    listing = command(["ps", "-Ao", "pid=,pcpu=,comm=", "-r"], timeout=10)
    return host_load.process_reading(listing, {os.getpid(), *role_pids(state).values()})


def lifetime_peaks(state: dict[str, str]) -> dict[str, float | None]:
    return {role: peak.lifetime_peak_mib(pid) for role, pid in role_pids(state).items()}


def stats(names: list[str]) -> list[dict[str, str]]:
    output = command(["docker", "stats", "--no-stream", "--format", "{{json .}}", *names], timeout=30)
    return [json.loads(line) for line in output.splitlines() if line.startswith("{")]


def container_names(services: dict[str, str]) -> list[str]:
    project = services["STAND_PROJECT"]
    output = command(["docker", "ps", "--filter", f"label=com.docker.compose.project={project}",
                      "--format", "{{.Names}}"])
    return output.split()


def ingest_sum(metrics: dict[str, dict[Any, float]], name: str, **labels: str) -> float:
    return sum(guard.total(values, name, **labels) for role, values in metrics.items() if role.startswith("INGEST"))


def scrape_or_fail(port: int) -> dict[Any, float]:
    values = scrape(port)
    if not values:
        raise RuntimeError(f"no metrics from port {port}")
    return values


def ingest_counters(metrics: dict[str, dict[Any, float]], complete: bool) -> dict[str, float | None]:
    """Sums over every ingest instance; None when one instance was not read (a partial sum would lie)."""
    names = {"ingest_accepted_events": ("ingest_events_total", {"result": "accepted"}),
             "ingest_input_events": ("ingest_input_events_total", {}),
             # 0.2 is one of crates/server/src/metrics.rs DURATION_BUCKETS, the bucket the SLO names.
             "ingest_ack_le_200ms": ("ingest_ack_duration_seconds_bucket", {"le": "0.2"}),
             "ingest_ack_count": ("ingest_ack_duration_seconds_count", {})}
    return {key: ingest_sum(metrics, name, **labels) if complete else None
            for key, (name, labels) in names.items()}


def sample_once(services: dict[str, str], state: dict[str, str], worker_held: bool,
                generator_name: str = "") -> dict[str, Any]:
    """One tick. A reading that fails is listed in `missing` and left out; the run goes on."""
    missing: list[str] = []
    # A stopped worker accepts the connection but never answers: skip it.
    ports = {role: port for role, port in metric_ports(services).items() if not (worker_held and role == "WORKER")}
    read = {role: reading(f"metrics_{role}", lambda port=port: scrape_or_fail(port), missing)
            for role, port in ports.items()}
    metrics = {role: values for role, values in read.items() if values is not None}
    complete = all(values is not None for role, values in read.items() if role.startswith("INGEST"))
    processed = guard.total(metrics.get("WORKER", {}), "processing_processed_until_timestamp_seconds")
    now = time.time()
    return {"at": now, "processes": process_sample(state, missing),
            "containers": reading("docker_stats", lambda: stats(container_names(services)), missing) or [],
            # Its own read: the k6 container does not exist yet at the first tick, and must not blank the stand's.
            **({"generator": reading("generator_stats", lambda: stats([generator_name]), missing) or []}
               if generator_name else {}),
            "freshness_lag_s": now - processed if processed > 0 else None,
            **ingest_counters(metrics, complete), "missing": missing}


def journal_sql(services: dict[str, str], query: str) -> str:
    stand, _, _, _ = stand_modules()
    return subprocess.run([*stand.compose_command(services), "exec", "-T", "journal-pg", "psql", "-X", "-q",
                           "-At", "-U", "postgres", "-d", stand.JOURNAL_DATABASE, "-c", query],
                          check=True, capture_output=True, text=True, timeout=120).stdout.strip()


def start_wait_probe(services: dict[str, str], run_dir: Path, seconds: float) -> Any:
    """One psql session on journal-pg for the whole run (wait_probe.py); diagnostic only."""
    def command() -> tuple[list[str], str]:
        stand, _, _, _ = stand_modules()
        application = wait_probe.application_name(run_dir.name)
        compose = stand.compose_command(services)
        return wait_probe.psql_command(compose, stand.JOURNAL_DATABASE, application), application
    return wait_probe.Probe(command, run_dir, seconds).start()


def journal_epoch(services: dict[str, str]) -> float:
    """journal-pg's clock: it stamps accepted_at, and it runs in the Docker VM."""
    before = time.time()
    database = float(journal_sql(services, "SELECT extract(epoch FROM clock_timestamp())"))
    guard.check_skew((before + time.time()) / 2, database)
    return database


def limiter_instances(services: dict[str, str]) -> int | None:
    """n_live the limiter divides by (journal.budget_snapshot, global row)."""
    value = journal_sql(services, "SELECT n_live FROM journal.budget_snapshot WHERE scope = 'global'")
    return int(value) if value.isdigit() else None


def journal_rows(services: dict[str, str], organizations: list[str], since_epoch: float) -> tuple[int, int]:
    """Rows and distinct dedup keys of the run (journal.dedup_event_key's key: environment_id,
    source_class, event_id; migrations/journal/202611160001_journal_schema.up.sql:211-222)."""
    _, _, _, portfolio = stand_modules()
    ids = ",".join(f"'{portfolio.typeid_uuid(organization)}'" for organization in organizations)
    # ids are parsed UUIDs and since_epoch a float: nothing external reaches the text.
    output = journal_sql(services, "SELECT count(*), count(DISTINCT (environment_id, source_class, event_id)) "
                                   f"FROM journal.event WHERE organization_id IN ({ids}) "
                                   f"AND accepted_at >= to_timestamp({since_epoch:.6f})")
    rows, distinct = output.split("|")
    return int(rows), int(distinct)


def clickhouse_rows(state_dir: Path, organizations: list[str]) -> int:
    _, _, _, portfolio = stand_modules()
    operator = portfolio.read_env_file((state_dir / "operator.env").read_text(), "METRILARK_OPERATOR_")
    url = operator["METRILARK_OPERATOR_CLICKHOUSE_URL"]
    portfolio.require_loopback(url)
    ids = "[" + ",".join(f"'{portfolio.typeid_uuid(organization)}'" for organization in organizations) + "]"
    query = urllib.parse.urlencode({"database": operator["METRILARK_OPERATOR_CLICKHOUSE_DATABASE"], "param_orgs": ids})
    parsed = urllib.parse.urlsplit(url)
    connection = http.client.HTTPConnection(parsed.hostname, parsed.port or 8123, timeout=60)
    try:
        connection.request("POST", f"/?{query}",
                           body=b"SELECT uniqExact(event_id) FROM events_raw WHERE organization_id IN {orgs:Array(UUID)}",
                           headers={"X-ClickHouse-User": operator["METRILARK_OPERATOR_CLICKHOUSE_USER"],
                                    "X-ClickHouse-Key": operator["METRILARK_OPERATOR_CLICKHOUSE_PASSWORD"]})
        response = connection.getresponse()
        body = response.read().decode()
    finally:
        connection.close()
    if response.status != 200:
        raise RuntimeError(f"ClickHouse count: HTTP {response.status}")
    return int(body.strip())


# --- environment facts ----------------------------------------------------------------

def environment_probe(services: dict[str, str], baseline: dict[str, int | None]) -> Callable[[], Any]:
    return lambda: stand_health.probe_once(services, baseline)


def environment_facts(image: str, services: dict[str, str]) -> dict[str, Any]:
    darwin = platform.system() == "Darwin"
    return {
        "os": platform.platform(),
        "cpu_model": command(["sysctl", "-n", "machdep.cpu.brand_string"]) if darwin else platform.processor(),
        "cpu_cores": os.cpu_count(),
        "ram_bytes": command(["sysctl", "-n", "hw.memsize"]) if darwin else command(["awk", "/MemTotal/{print $2*1024}", "/proc/meminfo"]),
        **stand_health.docker_vm(command(["docker", "info", "--format", "{{.NCPU}} cpus, {{.MemTotal}} bytes, server {{.ServerVersion}}"])),
        # The harness's own commit. The stand records no build commit (staging-up.sh writes none to
        # services.env or stack.env), so stand_commit stays empty: the operator notes the build.
        "commit": command(["git", "-C", str(ROOT), "rev-parse", "HEAD"]),
        "worktree_dirty": bool(command(["git", "-C", str(ROOT), "status", "--porcelain"])),
        "stand_commit": None,
        "k6_image": image,
        "k6_image_id": command(["docker", "image", "inspect", "--format", "{{.Id}} {{.RepoDigests}}", image]),
        "stand_images": command(["docker", "ps", "--filter", f"label=com.docker.compose.project={services['STAND_PROJECT']}",
                                 "--format", "{{.Names}} {{.Image}}"]).splitlines(),
        "ingest_replicas": services.get("STAND_INGEST_REPLICAS", "1"),
        "journal": services.get("STAND_JOURNAL"), "journal_resources": services.get("STAND_JOURNAL_RESOURCES", ""),
    }


# --- run ---------------------------------------------------------------------------------

def load_containers() -> list[str]:
    """Every container of any load run; an error here stops the run rather than passing as «none»."""
    output = subprocess.run(["docker", "ps", "-a", "--filter", f"label={CONTAINER_LABEL}", "--format", "{{.Names}}"],
                            check=True, capture_output=True, text=True, timeout=60).stdout
    return output.split()


def k6_container(name: str) -> dict[str, Any] | None:
    """Status and OOMKilled of the finished k6 container, read before it is removed; None when unknown."""
    return stand_health.container_state(name)


def remove_container(name: str) -> None:
    """Runs in a `finally`: with Docker gone it reports and returns, so the reason the run ended is kept."""
    try:
        if command(["docker", "ps", "-a", "--filter", f"label={CONTAINER_LABEL}={name}", "--format", "{{.Names}}"]) == name:
            subprocess.run(["docker", "rm", "-f", name], capture_output=True, timeout=60, check=False)
    except (OSError, subprocess.SubprocessError) as error:
        print(f"load: could not remove the k6 container {name} ({error}); remove it with docker rm -f {name}",
              file=sys.stderr)


def hold_worker(state: dict[str, str], stop: bool) -> None:
    _, processes, _, _ = stand_modules()
    pid, marker, started = processes.recorded_process(state, "WORKER")
    if not processes.is_ours(pid, marker, started):
        raise RuntimeError("the stand worker is not the recorded process; not signalling it")
    os.kill(pid, signal.SIGSTOP if stop else signal.SIGCONT)


def resume_worker(state: dict[str, str], state_dir: Path, organizations: list[str]) -> tuple[int, float]:
    """SIGCONT, with the ClickHouse rows and the clock taken at that moment (the worker is still stopped)."""
    rows = clickhouse_rows(state_dir, organizations)
    hold_worker(state, stop=False)
    return rows, time.monotonic()


def drain(state_dir: Path, organizations: list[str], resumed: tuple[int, float], expected: int,
          timeout: float) -> float | None:
    """Events per second the worker writes into events_raw from SIGCONT until rows ≥ expected."""
    rows_at_resume, resumed_at = resumed
    rows = clickhouse_rows(state_dir, organizations)
    while rows < expected and time.monotonic() - resumed_at < timeout:
        time.sleep(DRAIN_POLL_SECONDS)
        rows = clickhouse_rows(state_dir, organizations)
    if rows < expected:
        return None
    return guard.windows.drain_rate(rows_at_resume, resumed_at, rows, time.monotonic())


class Sampler:
    """Writes one samples.jsonl row per tick; no reading failure ends the run.

    A failed tick still writes a row with its time and what is missing, so the
    verdict sees the gap instead of a shorter, healthier-looking series."""

    def __init__(self, sink: Any, sample: Callable[[], dict[str, Any]], limiter: Callable[[], int | None],
                 watch: Any = None, host: Callable[[], dict[str, Any]] | None = None) -> None:
        self.sink, self.sample, self.limiter, self.watch, self.ticks = sink, sample, limiter, watch, 0
        self.host, self.host_read_at = host, None

    def tick(self) -> None:
        missing: list[str] = []
        row = reading("sample", self.sample, missing) or {"at": time.time(), "processes": {}, "missing": []}
        row = {**row, "missing": [*row.get("missing", []), *missing]}
        if self.ticks % LIMITER_SAMPLE_EVERY == LIMITER_SAMPLE_EVERY - 1:
            gaps: list[str] = []
            row = {**row, "limiter_instances": reading("limiter_instances", self.limiter, gaps),
                   "missing": [*row["missing"], *gaps]}
        row = {**row, **(reading("host_load", host_load.load_reading, row["missing"]) or {})}
        if self.host is not None and host_load.reading_due(self.host_read_at, time.monotonic()):
            self.host_read_at = time.monotonic()
            row = {**row, "host": reading("host_processes", self.host, row["missing"])}
        probe = self.watch.observe() if self.watch is not None else None
        if probe is not None:
            row = {**row, **{key: value for key, value in (
                ("environment_failures", list(probe.failures)), ("database_died", list(probe.died)),
                ("environment_notes", list(probe.notes)), ("database_containers", probe.containers)) if value}}
        self.ticks += 1
        self.sink.write(json.dumps(row) + "\n")
        self.sink.flush()
        lost = self.watch.lost() if self.watch is not None else None
        if lost is not None:
            raise lost  # stops k6: run_with_deadline kills its child on the way out


def run_k6(argv: list[str], context: dict[str, Any], deadline_s: float, worker_held: bool) -> int | str:
    services, state, run_dir = context["services"], context["state"], context["run_dir"]
    with (run_dir / "samples.jsonl").open("x") as sink:
        sampler = Sampler(sink, lambda: sample_once(services, state, worker_held, context["container"]),
                          lambda: limiter_instances(services), stand_health.Watch(context["probe"]),
                          lambda: host_processes(state))
        code = child.run_with_deadline(argv, run_dir / "k6.log", deadline_s, sampler.tick, SAMPLE_SECONDS)
        # The final counters, after k6 has stopped sending: closes the last SLO window.
        sampler.tick()
        return code


def resolve_targets(args: argparse.Namespace) -> tuple[list[str], str]:
    """Explicit --ingest-url/--login-url, else the stand's own ports from services.env.

    Logins go straight to the API (it trusts X-Forwarded-For from 127.0.0.1),
    not through Caddy, so the synthetic client prefixes reach its limiter."""
    if args.ingest_url and args.login_url:
        return list(args.ingest_url), args.login_url
    stand, _, _, _ = stand_modules()
    services = stand.read_services(args.state_dir / "services.env")
    login = f"http://127.0.0.1:{services['STAND_API_PORT']}/api/auth/login"
    return list(args.ingest_url) or ingest_urls(services), args.login_url or login


def merged_reasons(before: dict[str, Any], after: dict[str, Any]) -> dict[str, float]:
    reasons: dict[str, float] = {}
    for role in after:
        if role.startswith("INGEST"):
            for reason, grown in guard.unavailable_reasons(before.get(role, {}), after[role]).items():
                reasons[reason] = reasons.get(reason, 0.0) + grown
    return reasons


def drive_k6(args: argparse.Namespace, profile: dict[str, Any], context: dict[str, Any],
             facts: dict[str, Any]) -> tuple[int, float] | None:
    """Runs k6; for worker_replay holds the worker and returns the resume point. Every exit resumes it."""
    runner, services, state = profile["runner"], context["services"], context["state"]
    held, resumed = False, None
    try:
        if runner.get("hold_worker_s"):
            held = True  # set first: a signal right after SIGSTOP must still resume
            hold_worker(state, stop=True)
        argv = k6_command(context["container"], context["image"], profile["k6_cpus"], args.profile,
                          profile["script"], context["run_dir"], context["urls"],
                          (in_container(context["login_url"]), context["login_origin"]),
                          [services["STAND_APP_HOST"]], facts.get("generator_vus") or generator.vu_plan(profile))
        facts["k6_exit"] = run_k6(argv, context, profile["duration_s"] + DEADLINE_MARGIN_SECONDS, held)
        facts["k6_ended_at"] = time.time()
        facts["k6_container"] = k6_container(context["container"])
        if held:
            resumed = stand_health.docker_step(
                "ClickHouse rows at the worker's resume",
                lambda: resume_worker(state, args.state_dir, context["targets"]["organizations"]),
                context["probe"])
            held = False
    finally:
        if held:
            hold_worker(state, stop=False)
        remove_container(context["container"])
    return resumed


def load_run(args: argparse.Namespace, profile: dict[str, Any], context: dict[str, Any],
             facts: dict[str, Any]) -> dict[str, Any]:
    """Runs k6 under the CI lock; fills and returns the facts the verdict reads (an INVALID verdict
    reads what was filled before the environment went away)."""
    services, state, targets, run_dir = context["services"], context["state"], context["targets"], context["run_dir"]
    runner = profile["runner"]
    probe = context["probe"]
    facts.update({"profile": args.profile, "seed": args.seed, "environment": context["environment"],
                  "k6_cpus": profile["k6_cpus"], "generator_vus": generator.vu_plan(profile),
                  "ingest_targets": len(context["urls"]), "shape_order": traffic.order_facts(run_dir / "shape.json"),
                  "has_ingest_b": services.get("STAND_INGEST_REPLICAS") == "2"})
    guard.check_fresh(freshness_lag(services))
    facts["host_load"] = {"start": host_load.load_reading(),
                          "process_sample": host_load.process_support(platform.system())}
    start_epoch = stand_health.docker_step("journal clock", lambda: journal_epoch(services), probe)
    facts["started_journal_epoch"] = start_epoch
    before = {role: scrape(port) for role, port in metric_ports(services).items()}
    peaks_before = lifetime_peaks(state)
    ch_before = stand_health.docker_step(
        "ClickHouse rows before the run", lambda: clickhouse_rows(args.state_dir, targets["organizations"]),
        probe) if runner.get("drain_eps_min") else 0
    waits = start_wait_probe(services, run_dir, profile["duration_s"] + DEADLINE_MARGIN_SECONDS)
    try:
        resumed = drive_k6(args, profile, context, facts)
    finally:
        facts["journal_waits"] = waits.stop(lambda sql: journal_sql(services, sql))
    after = {role: scrape(port) for role, port in metric_ports(services).items()}
    peaks_after = lifetime_peaks(state)
    facts["lifetime_peak_mib"] = {role: (peaks_before.get(role), peaks_after.get(role)) for role in peaks_after}
    facts["unavailable_reasons"] = merged_reasons(before, after)
    # Evidence for the handed-over 2-03 analyses (docs/reviews/performance.md), not a pass criterion.
    facts["budget_sampler_failures"] = {
        role: guard.grown_counters(before.get(role, {}), values, "budget_sampler_", "_failures_total")
        for role, values in after.items() if role.startswith("INGEST")}
    summary_path = run_dir / "summary.json"
    facts["summary"] = json.loads(summary_path.read_text()) if summary_path.exists() else {}
    facts["rows"] = run_files.read_samples(run_dir / "samples.jsonl")
    facts.update(run_files.summarize_samples(facts["rows"]))
    facts["generator_memory_peak_mib"] = generator.memory_peak_mib(facts["rows"], context["container"])
    windows = host_load.stall_readings(wait_probe.analysis.stall_windows(facts["journal_waits"]), facts["rows"])
    facts["host_load"] = {**facts["host_load"], "end": host_load.load_reading(), "stall_readings": windows}
    if runner.get("journal_check"):
        facts["journal_rows"], facts["journal_distinct_keys"] = stand_health.docker_step(
            "journal rows", lambda: journal_rows(services, targets["organizations"], start_epoch), probe)
    if resumed is not None:
        facts["drain_eps"] = stand_health.docker_step(
            "drain", lambda: drain(args.state_dir, targets["organizations"], resumed,
                                   ch_before + facts.get("journal_rows", 0), runner["drain_timeout_s"]), probe)
    # Read after the journal count, so the record says how much reached the stand before k6 died.
    died = stand_health.generator_died(facts.get("k6_exit"), facts.get("k6_container"), summary_path.exists(),
                                       facts.get("k6_ended_at", time.time()))
    if died is not None:
        raise died
    return facts


def execute(args: argparse.Namespace, document: dict[str, Any], profile: dict[str, Any]) -> int:
    urls, login_url = resolve_targets(args)
    guard.check_targets([*urls, login_url], args.allow_non_local, args.target_file)
    image = guard.check_image(os.environ.get("METRILARK_K6_IMAGE"))
    services, state = check_stand(args.state_dir)
    guard.check_no_load_containers(load_containers())
    targets = read_targets(args.state_dir)
    args.out_root.mkdir(parents=True, exist_ok=True)
    guard.check_disk(args.out_root)
    environment = environment_facts(image, services)
    print(f"load {args.profile}: Docker VM {environment['docker_vm'] or 'unknown'}; "
          f"k6 --cpus {profile['k6_cpus']:g}; up to {profile['duration_s'] + DEADLINE_MARGIN_SECONDS:.0f} s")
    suffix = f"{time.strftime('%Y%m%dT%H%M%SZ', time.gmtime())}-{secrets.token_hex(2)}"
    run_dir = args.out_root / f"{args.profile}--{suffix}"
    context = {"services": services, "state": state, "targets": targets, "run_dir": run_dir, "image": image,
               "environment": environment, "urls": urls, "login_url": login_url,
               "login_origin": f"https://{services['STAND_APP_HOST']}:{services['STAND_HTTPS_PORT']}",
               "container": f"metrilark-load-{suffix.lower()}"}
    baseline = stand_health.restart_baseline(services)
    context = {**context, "probe": environment_probe(services, baseline)}
    facts: dict[str, Any] = {"database_restart_baseline": stand_health.baseline_facts(baseline)}
    with guard.CiLock(CI_LOCK):
        run_files.prepare_run_dir(args, targets, run_dir)
        try:
            load_run(args, profile, context, facts)
        except stand_health.RunStopped as stopped:
            stand_health.write_stopped(args.profile, run_dir, facts, stopped)
            print(f"load {args.profile}: {guard.console_status(stopped.status, environment)}, stopped early "
                  f"({stopped.reason}) → {run_dir}")
            return guard.exit_code(stopped.exit_code, environment)
    passed = run_files.write_verdict(args, run_dir, facts, guard.evaluate(profile, document, facts))
    print(f"load {args.profile}: {guard.console_status('PASS' if passed else 'FAIL', environment)} → {run_dir}")
    return guard.exit_code(0 if passed else 1, environment)


def run(args: argparse.Namespace) -> int:
    document = guard.load_profiles(HERE / "profiles.json")
    profile = document["profiles"].get(args.profile)
    if profile is None:
        raise guard.Refused(f"unknown profile {args.profile}; see: python3 -I tests/load/run.py plan")
    if args.allow_non_local != (args.target_file is not None):
        raise guard.Refused("--allow-non-local and --target-file go together")
    return execute(args, document, profile)


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("plan")
    setup_command = commands.add_parser("setup")
    setup_command.add_argument("--state-dir", required=True, type=Path)
    setup_command.add_argument("--sites", type=int, default=traffic.DEFAULT_SITES)
    setup_command.add_argument("--organizations", type=int, default=traffic.DEFAULT_ORGANIZATIONS)
    run_command = commands.add_parser("run")
    run_command.add_argument("--profile", required=True)
    run_command.add_argument("--state-dir", required=True, type=Path)
    run_command.add_argument("--out-root", type=Path, default=ROOT / "target/load")
    run_command.add_argument("--seed", type=int, default=502)
    run_command.add_argument("--ingest-url", action="append", default=[])
    run_command.add_argument("--login-url")
    run_command.add_argument("--allow-non-local", action="store_true")
    run_command.add_argument("--target-file", type=Path)
    args = parser.parse_args(argv)
    handlers = {"plan": plan, "setup": setup, "run": run}
    previous = child.install_exit_signals()
    try:
        return handlers[args.command](args)
    except guard.Refused as error:
        print(f"load: refused: {error}", file=sys.stderr)
        return 3
    except (OSError, KeyError, ValueError, RuntimeError, http.client.HTTPException,
            subprocess.SubprocessError) as error:
        print(f"load: {error}", file=sys.stderr)
        return 2
    finally:
        child.restore_signals(previous)


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
