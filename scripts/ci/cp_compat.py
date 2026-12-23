#!/usr/bin/env python3
"""Build first-parent N-1 in isolation and probe its business SQL on schema N."""
from __future__ import annotations

import argparse
import base64
import fcntl
import hashlib
import importlib.util
import json
import os
import re
import shutil
import socket
import subprocess
import sys
import tarfile
import tempfile
import time
import tomllib
import urllib.error
import urllib.request
from pathlib import Path
from types import ModuleType

ROOT = Path(__file__).resolve().parents[2]
COMPAT_EMAIL = "compat-reader@example.test"
COMPAT_USER_ID = "usr_" + "0" * 25 + "1"
COMPAT_SESSION_ID = "ses_" + "0" * 25 + "2"


def git(*arguments: str) -> str:
    return subprocess.check_output(["git", *arguments], cwd=ROOT, text=True).strip()


def baseline_ref(override: str | None) -> str:
    main = None
    for candidate in ("refs/heads/main", "refs/remotes/origin/main"):
        if subprocess.run(["git", "show-ref", "--verify", "--quiet", candidate], cwd=ROOT).returncode == 0:
            main = candidate
            break
    if main is None:
        raise ValueError("compat requires main or origin/main; no HEAD fallback")
    chain = git("rev-list", "--first-parent", main).splitlines()
    head = git("rev-parse", "HEAD")
    if override:
        baseline = git("rev-parse", "--verify", override + "^{commit}")
        if baseline not in chain:
            raise ValueError("CI_COMPAT_REF must be on main's first-parent chain")
        subprocess.run(["git", "merge-base", "--is-ancestor", baseline, head], cwd=ROOT, check=True)
    elif head in chain:
        merge = git("log", "--first-parent", "--merges", "-1", "--format=%H", head)
        if not merge:
            raise ValueError("main has no previous merge for compatibility baseline")
        baseline = git("rev-parse", merge + "^1")
    else:
        baseline = git("merge-base", head, main)
    if baseline == head:
        raise ValueError("compat baseline must be strictly older than HEAD")
    print(f"compat baseline: {baseline} (main={main})", flush=True)
    return baseline


# What the maintenance of a worker prints when no journal answers: each task
# once, at the step where its session is refused. Pinned by the process test
# `forward_only_maintenance_survives_an_unreachable_journal` of crates/worker.
ABSENT_JOURNAL = {"journal_cleanup": "acquire", "journal_lifecycle": "leader_ownership"}
FAILURE = re.compile(r"\b[a-z_]+_failed\b")
# A worker that created a leaf reached somebody's journal.
REACHED_JOURNAL = ("journal_lifecycle_leaf_created",)
# The ClickHouse URLs and the journal ledger login of this fixture; nothing listens here.
DEAD_ENDPOINT = ("127.0.0.1", 1)
# Control-plane logins of the N-1 worker; each logs every statement during its window.
WORKER_LOGINS = ("cp_janitor", "cp_collector", "ledger_writer")
# Server log lines of the owned control plane that mean a statement or a login failed.
CONTROL_PLANE_ERROR = re.compile(r"\[\d+\] (?:ERROR|FATAL|PANIC):")
# The exact shape the N-1 worker gives each of these lines. N-1 prints no cause
# (the ledger error is redacted), so any extra field such as a SQLSTATE or a
# reason is a line this rule does not describe.
_WARN = {"code", "level", "message", "target", "timestamp"}
CLICKHOUSE_KEYS_FAILED = ("registry_clickhouse_keys_failed", "metrilark_processing::registry_jobs", _WARN)
REGISTRY_JOBS_FAILED = ("registry_jobs_failed", "metrilark_worker::registry_jobs", _WARN)
# Allowed only when absent_backends_proven() holds for the worker window.
UNATTRIBUTED_ABSENT_BACKEND = (
    ("builder_job_failed", "metrilark_worker::builder", _WARN),
    ("ledger_cycle_failed", "metrilark_metering::ledger", _WARN | {"error"}),
)


# Since 4-08 S6 a worker gives the same report as a catalog line with exactly
# these keys; a SQLSTATE would be one more key.
_RUNTIME_STEP_FAILED = {"code", "journal_runtime_step", "journal_runtime_task", "level", "message",
                        "target", "timestamp"}


def _absent_journal_task(event: object) -> str | None:
    """The task of a refused-connection report of ABSENT_JOURNAL, in either shape."""
    if not isinstance(event, dict):
        return None
    if (event.get("event") == "journal_runtime_step_failed"
            and "sqlstate" in event and event["sqlstate"] is None):
        task, step = event.get("task"), event.get("step")
    elif (set(event) == _RUNTIME_STEP_FAILED and event.get("code") == "journal_runtime_step_failed"
            and event.get("level") == "ERROR"
            and event.get("target") == "metrilark_ingestion::journal_runtime::events"
            and event.get("message") == "journal task step failed"):
        task, step = event.get("journal_runtime_task"), event.get("journal_runtime_step")
    else:
        return None
    return task if task in ABSENT_JOURNAL and ABSENT_JOURNAL[task] == step else None


def _is_shaped(event: object, shape: tuple[str, str, set[str]]) -> bool:
    code, target, keys = shape
    return (isinstance(event, dict) and set(event) == keys and event.get("code") == code
            and event.get("level") == "WARN" and event.get("target") == target
            and event.get("error", "[redacted]") == "[redacted]")


def dead_endpoint_refuses() -> bool:
    """True when DEAD_ENDPOINT refuses a TCP connection, so no backend answers there."""
    try:
        with socket.create_connection(DEAD_ENDPOINT, timeout=2):
            return False
    except ConnectionRefusedError:
        return True
    except OSError:
        return False


def absent_backends_proven(refused_before: bool, refused_after: bool, control_plane_log: str) -> bool:
    """Every live login of the worker window answered without an error.

    The dead endpoint refused before and after the window, and the control
    plane, where cp_janitor, cp_collector and ledger_writer log every statement
    during the window, logged no ERROR, FATAL or PANIC.
    """
    return refused_before and refused_after and not CONTROL_PLANE_ERROR.search(control_plane_log)


def failure_events(log: str, name: str, absent_backends: bool = False) -> list[str]:
    """Lines with a `*_failed` code, except those an absent backend accounts for.

    This fixture has no journal (the journal probe is `run_journal`) and no
    ClickHouse. The maintenance of an N-1 worker therefore reports each of its
    two tasks once, as a refused connection: a known step and no SQLSTATE. Any
    other step or a SQLSTATE means the worker reached a database; a third line
    means the report is not "once"; and no other binary has a reason to print
    such a line.

    Since 3-02 and 3-03 the N-1 worker also has tasks that need ClickHouse or the
    journal and print no cause. `registry_clickhouse_keys_failed` is printed only
    when the ClickHouse property-key query fails, and `registry_jobs_failed` is
    accepted only on the line right after it: the same tick, caused by ClickHouse.
    `builder_job_failed` and `ledger_cycle_failed` carry no cause at all, so they
    are accepted only by elimination, when `absent_backends` is true (see
    absent_backends_proven): their only other backends are the control-plane
    logins, which then logged no error.

    Residual risk, accepted for gate 3-08: an N-1 client-side decode failure on a
    control-plane row raises no server ERROR and prints the same line, so it is
    not caught here. ClickHouse and journal SQL of the N-1 worker is not covered
    by this probe either; a fixture with ClickHouse and journal at schema N is the
    follow-up (compat variant B).
    """
    failures: list[str] = []
    seen: set[str] = set()
    previous: object = None
    for line in log.splitlines():
        try:
            event = json.loads(line)
        except ValueError:
            event = None
        after, previous = previous, event
        if any(marker in line for marker in REACHED_JOURNAL):
            failures.append(line)
            continue
        if not FAILURE.search(line):
            continue
        if name == "worker":
            task = _absent_journal_task(event)
            if task is not None and task not in seen:
                seen.add(task)
                continue
            if _is_shaped(event, CLICKHOUSE_KEYS_FAILED):
                continue
            if _is_shaped(event, REGISTRY_JOBS_FAILED) and _is_shaped(after, CLICKHOUSE_KEYS_FAILED):
                continue
            if absent_backends and any(_is_shaped(event, shape) for shape in UNATTRIBUTED_ABSENT_BACKEND):
                continue
        failures.append(line)
    return failures


def check_failure_filter() -> None:
    """The filter must stay able to turn red; run before every probe."""
    def journal(task: str, step: str | None = None, sqlstate: str | None = None) -> str:
        return json.dumps({"event": "journal_runtime_step_failed", "level": "error", "task": task,
                           "step": step or ABSENT_JOURNAL.get(task, "connect"), "sqlstate": sqlstate})

    def catalog(task: str, step: str | None = None, **extra: str) -> str:
        return json.dumps({"timestamp": "2026-12-16T00:00:00Z", "level": "ERROR",
                           "target": "metrilark_ingestion::journal_runtime::events",
                           "code": "journal_runtime_step_failed", "journal_runtime_task": task,
                           "journal_runtime_step": step or ABSENT_JOURNAL.get(task, "connect"),
                           "message": "journal task step failed", **extra})

    absent = "\n".join([journal("journal_cleanup"), journal("journal_lifecycle")])
    logged = "\n".join([catalog("journal_cleanup"), catalog("journal_lifecycle")])
    samples = {
        ("worker", absent): 0,
        ("api", absent): 2,
        ("worker", absent + "\n" + journal("journal_lifecycle")): 1,
        ("worker", journal("journal_cleanup", sqlstate="42501")): 1,
        ("worker", journal("journal_lifecycle", step="meta")): 1,
        ("worker", journal("journal_lifecycle", step="journal_not_active")): 1,
        ("worker", journal("budget_sampler")): 1,
        ("worker", '{"event":"journal_runtime_step_failed","level":"error","task":null,"step":null,"sqlstate":null}'): 1,
        ("worker", '{"event":"journal_runtime_step_failed","level":"error","task":"journal_cleanup","step":"acquire"}'): 1,
        ("worker", '{"level":"WARN","code":"auth_janitor_failed","message":"auth janitor failed"}'): 1,
        ("worker", 'plain text with journal_runtime_step_failed "task":"journal_cleanup"'): 1,
        ("worker", '{"event":"journal_lifecycle_leaf_created","level":"info"}'): 1,
        ("worker", '{"level":"INFO","message":"listening"}'): 0,
        ("worker", logged): 0,
        ("api", logged): 2,
        ("worker", logged + "\n" + catalog("journal_cleanup")): 1,
        ("worker", journal("journal_cleanup") + "\n" + catalog("journal_cleanup")): 1,
        ("worker", catalog("journal_cleanup", sqlstate="42501")): 1,
        ("worker", catalog("journal_lifecycle", step="meta")): 1,
        ("worker", catalog("budget_sampler")): 1,
        ("worker", catalog("journal_cleanup", level="WARN")): 1,
        ("worker", catalog("journal_cleanup", target="metrilark_worker::main")): 1,
    }
    for (name, log), expected in samples.items():
        if len(failure_events(log, name)) != expected:
            raise AssertionError(f"compat failure filter is wrong for {name} on: {log}")

    def warn(shape: tuple[str, str, set[str]], **extra: str) -> str:
        code, target, keys = shape
        event = {"code": code, "level": "WARN", "message": code.replace("_", " "), "target": target,
                 "timestamp": "2026-12-10T00:00:00Z"}
        if "error" in keys:
            event["error"] = "[redacted]"
        return json.dumps(event | extra)

    keys, jobs = warn(CLICKHOUSE_KEYS_FAILED), warn(REGISTRY_JOBS_FAILED)
    builder, ledger = (warn(shape) for shape in UNATTRIBUTED_ABSENT_BACKEND)
    listening = '{"level":"INFO","message":"listening"}'
    absent_samples = {
        # (name, log, absent backends proven): failures
        ("worker", keys + "\n" + jobs, False): 0,
        ("worker", keys, False): 0,
        ("api", keys + "\n" + jobs, True): 2,
        ("worker", jobs, True): 1,
        ("worker", jobs + "\n" + keys, True): 1,
        ("worker", keys + "\n" + listening + "\n" + jobs, True): 1,
        ("worker", keys + "\n" + jobs + "\n" + jobs, True): 1,
        ("worker", keys + "\n" + warn(REGISTRY_JOBS_FAILED, sqlstate="42P01"), True): 1,
        ("worker", warn(CLICKHOUSE_KEYS_FAILED, reason="schema"), True): 1,
        ("worker", builder + "\n" + ledger, True): 0,
        # Not proven: the endpoint answered or the control plane logged an error.
        ("worker", builder, False): 1,
        ("worker", ledger, False): 1,
        # The same code with a cause is not the line the rule describes.
        ("worker", warn(UNATTRIBUTED_ABSENT_BACKEND[0], sqlstate="42501"), True): 1,
        ("worker", warn(UNATTRIBUTED_ABSENT_BACKEND[1], error="permission denied for table usage_ledger"), True): 1,
        ("worker", warn(UNATTRIBUTED_ABSENT_BACKEND[1], reason="decode"), True): 1,
        ("worker", json.dumps({**json.loads(builder), "level": "ERROR"}), True): 1,
    }
    for (name, log, proven), expected in absent_samples.items():
        if len(failure_events(log, name, proven)) != expected:
            raise AssertionError(f"compat absent-backend rule is wrong for {name} (proven={proven}) on: {log}")
    clean = "2026-12-10 00:00:00.000 UTC [77] LOG:  statement: /*cp:janitor_clock*/ SELECT now()"
    proofs = {
        (True, True, clean): True,
        (False, True, clean): False,
        (True, False, clean): False,
        (True, True, clean + "\n2026-12-10 00:00:00.001 UTC [78] ERROR:  column \"x\" does not exist"): False,
        (True, True, clean + "\n2026-12-10 00:00:00.001 UTC [78] FATAL:  role \"ledger_writer\" is not permitted to log in"): False,
        (True, True, clean + "\n2026-12-10 00:00:00.001 UTC [78] ERROR:  permission denied for table usage_ledger"): False,
    }
    for (before, after, pg_log), expected in proofs.items():
        if absent_backends_proven(before, after, pg_log) != expected:
            raise AssertionError(f"compat absent-backend proof is wrong for {(before, after)} on: {pg_log}")


def free_port() -> int:
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


def runtime_env(env: dict[str, str], name: str, port: int, public: int, defaults: dict) -> dict[str, str]:
    # No inherited product settings: N-1 uses deny_unknown_fields and cannot
    # consume configuration sections added by HEAD or another CI service.
    settings = {
        "ENV": "test",
        "CONTROL_DB__HOST": "127.0.0.1",
        "CONTROL_DB__PORT": env["METRILARK__CONTROL_DB__PORT"],
        "CONTROL_DB__DATABASE": "metrilark",
        "CONTROL_DB__USER": "cp_api" if name == "api" else "cp_janitor",
        "CONTROL_DB__PASSWORD": "owned-fixture-only",
        "CONTROL_DB__MAX_CONNECTIONS": "2",
        "JOURNAL_DB__HOST": "127.0.0.1",
        "JOURNAL_DB__PORT": "1",
        "JOURNAL_DB__USER": "cp_api" if name == "api" else "cp_janitor",
        "JOURNAL_DB__DATABASE": "metrilark",
        "JOURNAL_DB__PASSWORD": "owned-fixture-only",
        "CLICKHOUSE__URL": "http://127.0.0.1:1",
        "CLICKHOUSE__PASSWORD": "owned-fixture-only",
        f"{name.upper()}__OPS_LISTEN_ADDR": f"127.0.0.1:{port}",
    }
    if name == "api":
        settings |= {
            "API__LISTEN_ADDR": f"127.0.0.1:{public}",
            "AUTH__ORIGIN": f"http://127.0.0.1:{public}",
            "AUTH__MASTER_KID": "1",
            "AUTH__MASTER__VALUE": "fake-test-master-key-32-characters-minimum",
            "AUTH__PEPPER_KID": "1",
            "AUTH__PEPPER__VALUE": "fake-test-pepper-key-32-characters-minimum",
            "AUTH__SUPPRESSION_KEY__VALUE": "fake-test-suppression-key-32-characters",
            "AUTH__SMTP__HOST": "127.0.0.1",
            "AUTH__SMTP__PORT": "1025",
            "AUTH__SMTP__FROM": "robot@example.test",
            "AUTH__SMTP__STARTTLS": "false",
        }
        # This section became mandatory in 1-05. Earlier binaries reject it.
        if "lifecycle_copy" in defaults:
            settings |= {
                "LIFECYCLE_COPY__ENDPOINT": "http://127.0.0.1:1",
                "LIFECYCLE_COPY__BUCKET": "owned-compat-fixture",
                "LIFECYCLE_COPY__REGION": "garage",
                "LIFECYCLE_COPY__ACCESS_KEY_ID__VALUE": "owned-fixture-only",
                "LIFECYCLE_COPY__SECRET_ACCESS_KEY__VALUE": "owned-fixture-only",
            }
        # 3-04 S2: the api builds its query_ro client at start; no report is read here.
        if "clickhouse_query" in defaults:
            settings |= {
                "CLICKHOUSE_QUERY__URL": "http://127.0.0.1:1",
                "CLICKHOUSE_QUERY__PASSWORD": "owned-fixture-only",
            }
    # 4-06 S11b/S20: the api and the worker build their exports client at
    # start; the bucket is unreachable, so no export job or object pass runs.
    if "exports" in defaults:
        settings |= {
            "EXPORTS__ENDPOINT": "http://127.0.0.1:1",
            "EXPORTS__BUCKET": "owned-compat-fixture",
            "EXPORTS__REGION": "garage",
            "EXPORTS__ACCESS_KEY_ID__VALUE": "owned-fixture-only",
            "EXPORTS__SECRET_ACCESS_KEY__VALUE": "owned-fixture-only",
        }
    # 4-06 S21: the worker's deletion runner builds its pool, its `maint`
    # client and the lifecycle/ copy client at start. All three stay
    # unreachable here: the runner waits for ClickHouse and never ticks.
    if name == "worker" and "deletion_runner_db" in defaults:
        settings |= {
            "DELETION_RUNNER_DB__PORT": "1",
            "DELETION_RUNNER_DB__PASSWORD": "owned-fixture-only",
        }
    if name == "worker" and "clickhouse_maint" in defaults:
        settings |= {
            "CLICKHOUSE_MAINT__URL": "http://127.0.0.1:1",
            "CLICKHOUSE_MAINT__PASSWORD": "owned-fixture-only",
        }
    if name == "worker" and "lifecycle_copy" in defaults:
        settings |= {
            "LIFECYCLE_COPY__ENDPOINT": "http://127.0.0.1:1",
            "LIFECYCLE_COPY__BUCKET": "owned-compat-fixture",
            "LIFECYCLE_COPY__REGION": "garage",
            "LIFECYCLE_COPY__ACCESS_KEY_ID__VALUE": "owned-fixture-only",
            "LIFECYCLE_COPY__SECRET_ACCESS_KEY__VALUE": "owned-fixture-only",
        }
    # The worker runs the journal maintenance from 2-30 on and refuses to start
    # without its mode. Earlier binaries do not know these sections.
    if "journal_maint" in defaults:
        settings |= {"JOURNAL_MAINT__ROUNDS": "forward_only"}
        for section in ("JOURNAL_SAMPLER_DB", "JOURNAL_MAINT_DB", "JOURNAL_MAINT_STANDBY_DB"):
            settings |= {f"{section}__PORT": "1", f"{section}__PASSWORD": "owned-fixture-only"}
    # 3-02 S1: journal consumer section; earlier binaries reject unknown sections.
    if "journal_worker_db" in defaults:
        settings |= {
            "JOURNAL_WORKER_DB__HOST": "127.0.0.1",
            "JOURNAL_WORKER_DB__PORT": "1",
            "JOURNAL_WORKER_DB__USER": "worker_reader",
            "JOURNAL_WORKER_DB__DATABASE": "metrilark_journal",
            "JOURNAL_WORKER_DB__PASSWORD": "owned-fixture-only",
        }
    # Night retention (3-01) and registry jobs (3-02) under cp_collector, a LOGIN on
    # schema N: its N-1 SQL runs on the owned control plane like cp_janitor's.
    # Earlier binaries reject unknown sections.
    if "collector_db" in defaults:
        settings |= {
            "COLLECTOR_DB__HOST": "127.0.0.1",
            "COLLECTOR_DB__PORT": env["METRILARK__CONTROL_DB__PORT"],
            "COLLECTOR_DB__USER": "cp_collector",
            "COLLECTOR_DB__DATABASE": "metrilark",
            "COLLECTOR_DB__PASSWORD": "owned-fixture-only",
        }
    # 3-02 S7 day builder and 3-03 S3 ledger: the worker opens these at start.
    # ClickHouse and the journal stay absent here (run_journal owns the journal);
    # ledger_writer is a LOGIN on schema N and runs its N-1 SQL on the control plane.
    if name == "worker" and "clickhouse_builder" in defaults:
        settings |= {
            "CLICKHOUSE_BUILDER__URL": "http://127.0.0.1:1",
            "CLICKHOUSE_BUILDER__PASSWORD": "owned-fixture-only",
        }
    if name == "worker" and "ledger_db" in defaults:
        settings |= {
            "LEDGER_DB__HOST": "127.0.0.1",
            "LEDGER_DB__PORT": env["METRILARK__CONTROL_DB__PORT"],
            "LEDGER_DB__USER": "ledger_writer",
            "LEDGER_DB__DATABASE": "metrilark",
            "LEDGER_DB__PASSWORD": "owned-fixture-only",
            "JOURNAL_LEDGER_DB__PORT": "1",
            "JOURNAL_LEDGER_DB__PASSWORD": "owned-fixture-only",
        }
    return {
        **{key: value for key, value in env.items() if not key.startswith("METRILARK__")},
        **{"METRILARK__" + key: value for key, value in settings.items()},
        "TOKIO_WORKER_THREADS": "1",
        "RUST_LOG": "info",
    }


def request_status(url: str, cookie: str | None = None) -> int:
    request = urllib.request.Request(url, headers={"Cookie": cookie} if cookie else {})
    try:
        with urllib.request.urlopen(request, timeout=2) as response:
            return response.status
    except urllib.error.HTTPError as error:
        return error.code


def request_json(url: str, cookie: str) -> tuple[int, object]:
    request = urllib.request.Request(url, headers={"Cookie": cookie})
    try:
        with urllib.request.urlopen(request, timeout=2) as response:
            return response.status, json.load(response)
    except urllib.error.HTTPError as error:
        return error.code, None


def seed_session(pg) -> str:
    entropy = bytes([23]) * 32
    # N-1 RawToken::session_digest hashes decoded entropy with SHA-256 (ADR-0003 §5).
    # The master key derives CSRF keys, not id_hash; no HKDF/HMAC replica is needed.
    session_hash = hashlib.sha256(entropy).hexdigest()
    pg.run("""
        BEGIN;
        INSERT INTO public."user" (id,email,email_canonical,name,authz_version)
        VALUES ('00000000-0000-0000-0000-000000000001',
                :'compat_email',:'compat_email','Compat reader',7);
        INSERT INTO public.auth_session
            (id_hash,public_id,user_id,idle_expires_at,absolute_expires_at,
             reauth_at,amr,device_label)
        VALUES (decode(:'session_hash','hex'),
                '00000000-0000-0000-0000-000000000002',
                '00000000-0000-0000-0000-000000000001',
                now()+interval '7 days',now()+interval '30 days',
                to_timestamp(0),ARRAY['password'],'Compat fixture');
        COMMIT;
    """, variables={"compat_email": COMPAT_EMAIL, "session_hash": session_hash})
    return "__Host-mlk_session=" + base64.urlsafe_b64encode(entropy).decode().rstrip("=")


def run_binaries(directory: Path, env: dict[str, str], defaults: dict, pg, cookie: str) -> None:
    for name in ("api", "worker"):
        port, public = free_port(), free_port()
        before_logs = ""
        refused_before = False
        if name == "worker":
            refused_before = dead_endpoint_refuses()
            before_logs = pg.logs()
            for login in WORKER_LOGINS:
                pg.run(f"ALTER ROLE {login} SET log_statement='all'")
        # A file drains both streams continuously, even on verbose startup errors.
        with tempfile.TemporaryFile() as output:
            process = subprocess.Popen([str(directory / name)], cwd=directory, env=runtime_env(env, name, port, public, defaults), stdout=output, stderr=subprocess.STDOUT)
            try:
                deadline = time.monotonic() + 25
                while True:
                    if process.poll() is not None:
                        raise RuntimeError(f"N-1 {name} exited before health probe")
                    try:
                        if request_status(f"http://127.0.0.1:{port}/healthz") == 200:
                            break
                    except (urllib.error.URLError, TimeoutError):
                        pass
                    if time.monotonic() > deadline:
                        raise RuntimeError(f"N-1 {name} did not bind in 25 s")
                    time.sleep(0.2)
                if name == "api":
                    status, body = request_json(f"http://127.0.0.1:{public}/api/me", cookie)
                    if status != 200:
                        raise AssertionError(f"N-1 api GET /api/me expected 200, got {status}; SQL compatibility failed")
                    if not isinstance(body, dict) or any(body.get(key) != value for key, value in {
                        "id": COMPAT_USER_ID, "email": COMPAT_EMAIL, "name": "Compat reader",
                    }.items()):
                        raise AssertionError("N-1 /api/me did not decode the seeded user")
                    # /me is a User response; session fields belong to /api/session.
                    status, body = request_json(f"http://127.0.0.1:{public}/api/session", cookie)
                    if status != 200 or not isinstance(body, dict):
                        raise AssertionError(f"N-1 api GET /api/session expected 200 with object, got {status}")
                    session = body.get("session")
                    user = body.get("user")
                    if (not isinstance(session, dict) or session.get("id") != COMPAT_SESSION_ID
                            or not isinstance(user, dict) or user.get("id") != COMPAT_USER_ID
                            or user.get("email") != COMPAT_EMAIL or body.get("authz_version") != 7
                            or body.get("organizations") != []):
                        raise AssertionError("N-1 /api/session did not decode the seeded session")
                    print("compat api: cp_api seeded user/session -> /api/me + /api/session 200, body PASS", flush=True)
                else:
                    # Tokio's interval ticks immediately; keep the process alive
                    # through the first tick and allow bounded SQL timeouts to log.
                    time.sleep(7)
                    if process.poll() is not None:
                        raise RuntimeError("N-1 worker exited during first tick")
                    observed = pg.logs()[len(before_logs):]
                    marker = "/*cp:janitor_expired_requests*/"
                    if "/*cp:janitor_clock*/" not in observed or marker not in observed or "COMMIT" not in observed.split(marker, 1)[1]:
                        raise AssertionError("N-1 worker first janitor SQL transaction was not observed")
            finally:
                if process.poll() is None:
                    process.terminate()
                try:
                    process.wait(timeout=15)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait(timeout=5)
                absent_backends = False
                if name == "worker":
                    for login in WORKER_LOGINS:
                        pg.run(f"ALTER ROLE {login} RESET log_statement")
                    window = pg.logs()[len(before_logs):]
                    errors = [line for line in window.splitlines() if CONTROL_PLANE_ERROR.search(line)]
                    if errors:
                        raise AssertionError(f"N-1 worker window logged control-plane errors: {errors[-5:]}")
                    absent_backends = absent_backends_proven(refused_before, dead_endpoint_refuses(), window)
                output.seek(0)
                log = output.read().decode(errors="replace")
                failures = failure_events(log, name, absent_backends)
                if failures:
                    raise AssertionError(f"N-1 {name} emitted a failure event: {failures[-5:]}")
                if name == "worker":
                    print("compat worker: dead endpoint refused before and after, control plane logged no "
                          "ERROR/FATAL; absent-backend lines accepted PASS", flush=True)
            print(f"compat {name}: business SQL under actual LOGIN, no *_failed PASS", flush=True)


def sibling(name: str) -> ModuleType:
    if name in sys.modules:
        return sys.modules[name]
    spec = importlib.util.spec_from_file_location(name, Path(__file__).with_name(f"{name}.py"))
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


def run_journal(source: Path, target: Path) -> None:
    """N-1 `ingest` and `worker` on a journal and control plane migrated by HEAD.

    The binaries are N-1: `ingest` is the one `cargo test` builds from the N-1
    source, and the worker is that source's plain binary. Both embed that
    tree's `config/default.toml`, so the rollback is the binary and its
    configuration together. The harness is HEAD's stack test. N-1's copy posts
    the first event before the quota grid exists, so a slow sampler looks like
    a schema break. Only these two processes can bring the empty journal to an
    HTTP 202, so a journal migration N-1 cannot write to turns this red.
    """
    stack, e5, real_path = sibling("ingest_stack"), sibling("journal_e5"), sibling("ingest_real_path")
    compiled = (source / "crates/core/src/config.rs").read_text()
    if 'include_str!("../../../config/default.toml")' not in compiled or not (source / "config/default.toml").is_file():
        raise AssertionError("N-1 configuration is not compiled into the archived binary; refusing a split rollback")
    harness = source / "crates/ingest/tests/stack/main.rs"
    harness.write_bytes((ROOT / "crates/ingest/tests/stack/main.rs").read_bytes())
    if b"current_quota_cells" not in harness.read_bytes():
        raise AssertionError("stack harness lost the quota-grid wait; refusing a racy compatibility probe")
    worker = target / "debug/worker"
    # This cargo accepts `--target-dir` on the test subcommand, after its own
    # args and before the harness `--`.
    command = [*stack.CARGO, "--target-dir", str(target)]
    with e5.E5Nodes() as nodes:
        e5.migrate(nodes)
        sibling("journal_e3").wait(
            lambda: nodes.psql("SELECT count(*) FROM journal.journal_meta", container=nodes.standby) == "1",
            "standby replayed the bootstrap")
        cluster = real_path.control_plane()
        try:
            if digest(worker) == digest(ROOT / "target/debug/worker"):
                raise AssertionError("rollback ran the HEAD worker")
            timeout = cluster.run("SELECT rolconfig::text FROM pg_roles WHERE rolname='cp_ingest'")
            if "statement_timeout=1s" not in timeout.replace(" ", ""):
                raise AssertionError(f"cp_ingest is missing statement_timeout from 202611270001: {timeout}")
            env = {**stack.environment(nodes, e5.DATABASE, cluster.port, worker), "CARGO_BUILD_JOBS": "1"}
            listing = subprocess.run([*command, "--", "--ignored", "--list"], cwd=source, env=env, text=True,
                                     capture_output=True, timeout=1800, check=True)
            names = {line.removesuffix(": test") for line in listing.stdout.splitlines() if line.endswith(": test")}
            if not names:
                raise AssertionError("N-1 stack test target registers no test; refusing false-green compatibility")
            result = subprocess.run([*command, "--", "--ignored", "--test-threads=1"], cwd=source, env=env,
                                    text=True, capture_output=True, timeout=1800)
            sys.stdout.write(result.stdout[-12000:])
            sys.stderr.write(result.stderr[-6000:])
            summary = real_path.parse_summary(result.stdout)
            if result.returncode or summary != (len(names), 0, 0, 0):
                raise AssertionError(f"N-1 ingest/worker on journal migrations N failed: exit={result.returncode} summary={summary}")
        finally:
            cluster.close()
    print(f"compat ingest+journal: N-1 stack test {summary[0]}/{len(names)} on journal and control-plane migrations N PASS",
          flush=True)
    print("compat rollback: N-1 binaries embed the archived configuration; cp_ingest statement_timeout=1s on schema N PASS",
          flush=True)


def digest(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def migrate(pg) -> None:
    result = subprocess.run([str(ROOT / "target/debug/metrilark"), "migrate"], cwd=ROOT, env=pg.env(), capture_output=True, text=True, timeout=30)
    if result.returncode or result.stdout != "control-plane migrations applied\n" or result.stderr:
        raise AssertionError(f"HEAD migrate failed: {result.returncode}, {result.stdout}, {result.stderr}")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--evidence-only", action="store_true", help="resolve and validate N-1 only (no build/services)")
    parser.add_argument("--container")
    args = parser.parse_args()
    check_failure_filter()
    baseline = baseline_ref(os.environ.get("CI_COMPAT_REF"))
    if args.evidence_only:
        return
    base = ROOT / "target/ci"
    base.mkdir(parents=True, exist_ok=True)
    # Standalone compatibility invocations share caches; hold this lock through
    # build and probes so cleanup cannot remove another invocation's source.
    with (base / "compat.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        run_compat(args, baseline)


def run_compat(args: argparse.Namespace, baseline: str) -> None:
    spec = importlib.util.spec_from_file_location("cp_postgres", ROOT / "scripts/ci/cp_postgres.py")
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    before = {name: digest(ROOT / "target/debug" / name) for name in ("api", "ingest", "worker", "metrilark")}
    base = ROOT / "target/ci"
    work = base / f"compat-{baseline[:12]}"
    base.mkdir(parents=True, exist_ok=True)
    for old in base.glob("compat-*"):
        if old != work and re.fullmatch(r"compat-[0-9a-f]{12}", old.name) and old.is_dir() and not old.is_symlink():
            shutil.rmtree(old)
    source, target = work / "source", work / "build"
    if source.exists():
        shutil.rmtree(source)
    source.mkdir(parents=True)
    try:
        archive = subprocess.Popen(["git", "archive", baseline], cwd=ROOT, stdout=subprocess.PIPE)
        assert archive.stdout is not None
        with tarfile.open(fileobj=archive.stdout, mode="r|*") as stream:
            stream.extractall(source, filter="data")
        if archive.wait():
            raise RuntimeError("git archive failed")
        build_env = {key: value for key, value in os.environ.items() if key != "CARGO_TARGET_DIR"}
        subprocess.run(["cargo", "build", "--locked", "--target-dir", str(target), "--bins", "-p", "metrilark-api", "-p", "metrilark-worker", "-p", "metrilark-ingest"], cwd=source, env={**build_env, "CARGO_BUILD_JOBS": "1"}, check=True)
        for name in ("api", "worker", "ingest"):
            previous = digest(target / "debug" / name)
            if previous == before[name]:
                raise AssertionError(f"N-1 {name} equals HEAD binary; refusing false-green compatibility")
            print(f"compat {name} binary sha256 N-1={previous} HEAD={before[name]} distinct PASS", flush=True)
        defaults = tomllib.loads((source / "config/default.toml").read_text())
        with module.Postgres(args.container) as pg:
            migrate(pg)
            cookie = seed_session(pg)
            run_binaries(target / "debug", pg.env(), defaults, pg, cookie)
            # Negative control on every run: a probe that cannot turn red proves nothing.
            # The exact session snapshot used by /me joins registry_hold.
            columns = "registry_seq,kind,organization_id,project_id,user_id,up_to_generation,key_name,held_at,confirmed_at,voided_at"
            pg.run(f"REVOKE SELECT ({columns}) ON public.registry_hold FROM cp_api; REVOKE SELECT ON public.registry_hold FROM cp_api")
            try:
                try:
                    run_binaries(target / "debug", pg.env(), defaults, pg, cookie)
                except AssertionError as error:
                    if "GET /api/me expected 200, got 503" not in str(error):
                        raise
                    print("compat negative: revoked registry_hold SELECT -> /api/me 503 RED detected PASS", flush=True)
                else:
                    raise AssertionError("compat negative control was falsely green")
            finally:
                pg.run(f"GRANT SELECT ({columns}) ON public.registry_hold TO cp_api")
        run_journal(source, target)
    finally:
        after = {name: digest(ROOT / "target/debug" / name) for name in before}
        if before != after:
            raise AssertionError("N-1 build/run changed HEAD binaries in target/debug")
        print("compat HEAD binary sha256 unchanged PASS", flush=True)


if __name__ == "__main__":
    main()
