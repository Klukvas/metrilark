#!/usr/bin/env python3
"""Own the bounded auth integration fixture; never adopt a developer service."""
from __future__ import annotations

import argparse
import contextlib
import os
import runpy
import socket
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
import uuid
from pathlib import Path
from typing import Any, Iterator

ROOT = Path(__file__).resolve().parents[2]
API_PASSWORD_MIN_TESTS = {
    "passwords::timing_tests::": 4,
    "passwords::persistence_tests::": 5,
    "authz::http_tests::": 1,
    "reports::http_tests::": 38,
    "reports::isolation_tests::": 2,
    "passwords::recovery_tests::": 9,
    "passwords::registration_tests::": 3,
    "passwords::registration_timing_tests::": 1,
    "passwords::recovery_timing_tests::": 1,
    "passwords::login_failure_metric_tests::": 1,
    "projects::goals_http_tests::": 6,
    "projects::event_names_http_tests::": 4,
    "projects::property_keys_http_tests::": 2,
    "tenancy::usage_http_tests::": 8,
    "tenancy::usage_acceptance_tests::": 2,
    "billing::http_tests::": 4,
    "billing::webhook_tests::": 16,
    "billing::checkout_tests::": 12,
    "billing::change_tests::": 14,
    "billing::timer_tests::": 5,
    "billing::outbox_tests::": 4,
    "billing::reconcile_tests::": 7,
    "exports::http_tests::": 7,
    "exports::job_tests::": 7,
    "exports::source_tests::": 8,
    "exports::download_tests::": 6,
    "exports::janitor_tests::": 5,
    "google::http_tests::": 32,
}
API_TEST_FILTERS = [
    "passwords::",
    "authz::http_tests::",
    "reports::http_tests::",
    "reports::isolation_tests::",
    "projects::goals_http_tests::",
    "projects::event_names_http_tests::",
    "projects::property_keys_http_tests::",
    "tenancy::usage_http_tests::",
    "tenancy::usage_acceptance_tests::",
    "billing::http_tests::",
    "billing::webhook_tests::",
    "billing::checkout_tests::",
    "billing::change_tests::",
    "billing::timer_tests::",
    "billing::outbox_tests::",
    "billing::reconcile_tests::",
    "exports::http_tests::",
    "exports::job_tests::",
    "exports::source_tests::",
    "exports::download_tests::",
    "exports::janitor_tests::",
    "google::http_tests::",
]
# The `fake` provider's signing key in schemathesis mode, shared by the API
# and fake-provider like the stand's; a fixture value, never a real secret.
FAKE_SIGNING_KEY = "fake-test-billing-signing-key-32-characters"
FAKE_WEBHOOK_PATH = "/api/v1/billing/webhooks/fake"


def port() -> int:
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


def stop(child: subprocess.Popen[bytes]) -> None:
    if child.poll() is None:
        child.terminate()
        try:
            child.wait(timeout=12)
        except subprocess.TimeoutExpired:
            child.kill()
            child.wait(timeout=5)


def wait_ready(child: subprocess.Popen[bytes], url: str, what: str, budget: float) -> None:
    """Polls `url` until it answers 200; the child is stopped if it never does."""
    deadline = time.monotonic() + budget
    while True:
        if child.poll() is not None:
            raise AssertionError(f"owned {what} exited before binding")
        try:
            with urllib.request.urlopen(url, timeout=1) as response:
                if response.status == 200:
                    return
        except (OSError, urllib.error.URLError):
            pass
        if time.monotonic() >= deadline:
            stop(child)
            raise AssertionError(f"owned {what} did not bind")
        time.sleep(0.1)


def start_api(binary: Path, env: dict[str, str], ops: int) -> subprocess.Popen[bytes]:
    child = subprocess.Popen([str(binary)], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    wait_ready(child, f"http://127.0.0.1:{ops}/healthz", "auth API", 15)
    return child


def without_metrilark_settings() -> dict[str, str]:
    """The inherited environment minus `METRILARK__*`: a process here gets only
    the settings this fixture gives it."""
    return {k: v for k, v in os.environ.items() if not k.startswith("METRILARK__")}


@contextlib.contextmanager
def fake_provider(binary: Path, webhook_url: str) -> Iterator[str]:
    """The `fake-provider` process (4-04 S5) as the 4-14 stand starts it: its
    own `FAKE_PROVIDER__*` settings and the shared signing key; yields its origin."""
    listen = f"127.0.0.1:{port()}"
    env = {
        **without_metrilark_settings(),
        "METRILARK__FAKE_PROVIDER__LISTEN": listen,
        "METRILARK__FAKE_PROVIDER__WEBHOOK_URL": webhook_url,
        "METRILARK__BILLING__FAKE__SIGNING_KEY__VALUE": FAKE_SIGNING_KEY,
    }
    child = subprocess.Popen([str(binary)], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        wait_ready(child, f"http://{listen}/readyz", "fake-provider", 30)
        yield f"http://{listen}"
    finally:
        stop(child)


@contextlib.contextmanager
def mailpit() -> Iterator[tuple[str, int, int]]:
    name = "metrilark-auth-mail-" + uuid.uuid4().hex[:12]
    subprocess.run(
        [
            "docker",
            "run",
            "--name",
            name,
            "--cpus",
            "0.25",
            "--memory",
            "96m",
            "-d",
            "-p",
            "127.0.0.1::1025",
            "-p",
            "127.0.0.1::8025",
            "axllent/mailpit:v1.29.2",
        ],
        check=True,
        capture_output=True,
    )
    try:
        ports = [
            int(
                subprocess.check_output(["docker", "port", name, str(p)], text=True)
                .strip()
                .rsplit(":", 1)[1]
            )
            for p in (1025, 8025)
        ]
        yield name, ports[0], ports[1]
    finally:
        subprocess.run(["docker", "rm", "-f", name], check=True, capture_output=True)


def run_api_password_tests(integration: dict[str, str]) -> None:
    required = {
        "passwords::tests::login_rotates_only_the_presented_same_user_cookie_through_dispatch",
        "passwords::tests::login_and_reauth_succeed_and_log_only_a_code_when_rehash_fails",
        "passwords::tests::invalid_confirm_tokens_never_call_argon2_or_rate_limit_a_shared_ip",
    }
    command = [
        "cargo", "test", "--locked", "-p", "metrilark-api", "--features", "test-hooks",
        "--bin", "api",
    ]
    listing = subprocess.run(
        [*command, "--", *API_TEST_FILTERS, "--ignored", "--list"],
        cwd=ROOT, env=integration, check=True, text=True, capture_output=True,
    )
    require_tests = runpy.run_path(str(Path(__file__).with_name("log_canary.py")))["require_tests"]
    require_tests(listing.stdout, required)
    selected = {
        line.removesuffix(": test")
        for line in listing.stdout.splitlines() if line.endswith(": test")
    }
    ordinary = {name for name in selected if name.startswith("passwords::tests::")}
    if ordinary != required:
        raise RuntimeError(f"auth-ci: unexpected API password tests: {sorted(ordinary - required)}")
    for prefix, minimum in API_PASSWORD_MIN_TESTS.items():
        count = sum(name.startswith(prefix) for name in selected)
        if count < minimum:
            raise RuntimeError(f"auth-ci: {prefix} collected {count} tests, expected >= {minimum}")
        print(f"auth-ci: {prefix} collected {count} tests (minimum {minimum}) PASS")
    subprocess.run(
        [*command, "--", *API_TEST_FILTERS, "--ignored", "--test-threads=1"],
        cwd=ROOT, env=integration, check=True,
    )


def run_storage_mail_queue_tests(integration: dict[str, str]) -> None:
    required = {
        "mail::queue::tests::email_change_tokens_and_retry_share_deadline_and_expire_before_smtp",
        "mail::queue::tests::expired_email_change_initial_and_retry_claims_never_mint_or_dial_smtp",
    }
    command = [
        "cargo", "test", "--locked", "-p", "metrilark-storage", "--features", "test-hooks",
        "--lib", "mail::queue::tests::",
    ]
    listing = subprocess.run(
        [*command, "--", "--ignored", "--list"],
        cwd=ROOT, env=integration, check=True, text=True, capture_output=True,
    )
    require_tests = runpy.run_path(str(Path(__file__).with_name("log_canary.py")))["require_tests"]
    require_tests(listing.stdout, required)
    selected = {
        line.removesuffix(": test")
        for line in listing.stdout.splitlines() if line.endswith(": test")
    }
    if selected != required:
        raise RuntimeError(f"auth-ci: unexpected storage mail queue tests: {sorted(selected - required)}")
    subprocess.run(
        [*command, "--", "--ignored", "--test-threads=1"],
        cwd=ROOT, env=integration, check=True,
    )


def run_schemathesis(st: str, origin: str, harness: Any, fuzzed: list[str]) -> None:
    regex = "^(" + "|".join(fuzzed) + ")$"
    subprocess.run(
        [
            st,
            "--config-file",
            str(Path(__file__).with_name("schemathesis.toml")),
            "run",
            str(ROOT / "docs/contracts/api.openapi.yaml"),
            "--url",
            origin + "/api",
            "--include-operation-id-regex",
            regex,
            "--header",
            "Origin: " + origin,
            "--header",
            "X-CSRF-Token: " + harness.csrf,
            "--max-examples",
            "20",
            # Local exploration only: CI uses the seed pinned in schemathesis.toml.
            *(
                ["--seed", os.environ["METRILARK_ST_SEED"]]
                if os.environ.get("METRILARK_ST_SEED")
                else []
            ),
        ],
        env={
            **os.environ,
            "METRILARK_ST_SESSION": harness.cookie.split("=", 1)[1],
            "SCHEMATHESIS_HOOKS": str(Path(__file__).with_name("schemathesis_hooks.py").resolve()),
        },
        check=True,
    )


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--mode",
        choices=["functional", "get-safety", "response-schemas", "schemathesis"],
        required=True,
    )
    parser.add_argument("--st")
    args = parser.parse_args()
    inventory = runpy.run_path(str(Path(__file__).with_name("auth_inventory.py")))[
        "check"
    ]()
    postgres = runpy.run_path(str(Path(__file__).with_name("cp_postgres.py")))[
        "Postgres"
    ]
    http = runpy.run_path(str(Path(__file__).with_name("auth_http.py")))
    google = runpy.run_path(str(Path(__file__).with_name("google_contract.py")))
    tenancy = runpy.run_path(str(Path(__file__).with_name("tenancy_http.py")))
    tenancy_operations = tenancy["inventory"]()
    projects = runpy.run_path(str(Path(__file__).with_name("projects_http.py")))
    project_operations = projects["inventory"]()
    project_deletions = runpy.run_path(str(Path(__file__).with_name("project_deletion_http.py")))
    project_operations += project_deletions["inventory"]()
    billing = runpy.run_path(str(Path(__file__).with_name("billing_http.py")))
    billing_operations = billing["inventory"]()
    exports = runpy.run_path(str(Path(__file__).with_name("exports_http.py")))
    export_operations = exports["inventory"]()
    read_tokens = runpy.run_path(str(Path(__file__).with_name("read_tokens_http.py")))
    read_token_operations = read_tokens["inventory"]()
    # The fuzzer reaches createCheckout's provider path (4-04 S8): a release
    # build has no provider and answers it 503 by design (D-11), which ST101
    # rightly calls a server error. Schemathesis mode therefore builds the API
    # with the fake adapter and the fake-provider process the stand runs.
    with_provider = args.mode == "schemathesis"
    subprocess.run(
        ["cargo", "build", "--locked", "-p", "metrilark-api", "--bin", "api",
         *(["--features", "fake-providers"] if with_provider else [])],
        cwd=ROOT,
        check=True,
    )
    if with_provider:
        subprocess.run(
            ["cargo", "build", "--locked", "-p", "metrilark-testkit", "--features", "fake-provider",
             "--bin", "fake-provider"],
            cwd=ROOT,
            check=True,
        )
    target = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target"))
    copy = runpy.run_path(str(Path(__file__).with_name("garage_fixture.py")))
    with postgres() as pg, mailpit() as (_, smtp, mail_http), copy["garage"]() as garage:
        pg.run("CREATE DATABASE metrilark104")
        for migration in sorted((ROOT / "migrations/postgres").glob("*.up.sql")):
            subprocess.run(
                pg.command(database="metrilark104") + ["-1"],
                input=migration.read_text(),
                text=True,
                check=True,
                capture_output=True,
            )
        integration = {
            **os.environ,
            "METRILARK_AUTH_TEST_PG_PORT": str(pg.port),
            "METRILARK_AUTH_TEST_PG_DATABASE": "metrilark104",
            "METRILARK_AUTH_TEST_SMTP_PORT": str(smtp),
            "METRILARK_COPY_TEST_ENDPOINT": garage.endpoint,
            "METRILARK_COPY_TEST_BUCKET": garage.bucket,
            "METRILARK_COPY_TEST_KEY_ID": garage.key_id,
            "METRILARK_COPY_TEST_SECRET": garage.secret,
        }
        # These private queue tests leave only cancelled letters. Run them before
        # the integration suites, whose mail cases require an isolated queue.
        run_storage_mail_queue_tests(integration)
        # Auth first: its mail cases expect the queue to hold only their letters.
        for suite in ("auth_persistence", "tenancy_persistence", "projects_persistence", "backend_keys_persistence", "read_tokens_persistence", "project_deletion", "diagnostic_tokens_persistence", "diagnostics_persistence", "diagnostics_cleanup_persistence"):
            subprocess.run(
                [
                    "cargo",
                    "test",
                    "--locked",
                    "-p",
                    "metrilark-storage",
                    "--features",
                    "test-hooks",
                    "--test",
                    suite,
                    "--",
                    "--ignored",
                    "--test-threads=1",
                ],
                cwd=ROOT,
                env=integration,
                check=True,
            )
        with tempfile.TemporaryDirectory(prefix="metrilark-google-") as scratch:
            answers = Path(scratch) / "answers.jsonl"
            run_api_password_tests({**integration, "METRILARK_GOOGLE_ANSWERS": str(answers)})
            google["check"](answers)
        copy["check_bucket"](garage, pg.name, "metrilark104")
        # The storage suites leave hundreds of fixture letters in this shared
        # database; the worker sends 10 a second oldest first, so the HTTP
        # harness would wait past its 35 s budget behind them. They are cancelled
        # before the API starts: the HTTP cases only expect their own letters.
        subprocess.run(
            pg.command(database="metrilark104"),
            input="UPDATE public.notification_outbox SET state='cancelled'"
            " WHERE state IN ('pending','deferred','sending');",
            text=True,
            check=True,
            capture_output=True,
        )
        public, ops = port(), port()
        origin = f"http://127.0.0.1:{public}"
        settings = {
            "ENV": "test",
            "API__LISTEN_ADDR": f"127.0.0.1:{public}",
            "API__OPS_LISTEN_ADDR": f"127.0.0.1:{ops}",
            "CONTROL_DB__HOST": "127.0.0.1",
            "CONTROL_DB__PORT": str(pg.port),
            "CONTROL_DB__DATABASE": "metrilark104",
            "CONTROL_DB__USER": "cp_api",
            "CONTROL_DB__PASSWORD": "owned-fixture-only",
            "CLICKHOUSE__URL": "http://127.0.0.1:1",
            "CLICKHOUSE__PASSWORD": "owned-fixture-only",
            # Report path (3-04): API builds a query_ro client at start; dead URL is enough for auth HTTP.
            "CLICKHOUSE_QUERY__URL": "http://127.0.0.1:1",
            "CLICKHOUSE_QUERY__PASSWORD": "owned-fixture-only",
            "AUTH__ORIGIN": origin,
            # Lets the harness put lockout checks on their own address via X-Forwarded-For.
            "AUTH__TRUSTED_PROXIES": '["127.0.0.1"]',
            "AUTH__MASTER_KID": "1",
            "AUTH__MASTER__VALUE": "fake-test-master-key-32-characters-minimum",
            "AUTH__PEPPER_KID": "1",
            "AUTH__PEPPER__VALUE": "fake-test-pepper-key-32-characters-minimum",
            "AUTH__SUPPRESSION_KEY__VALUE": "fake-test-suppression-key-32-characters",
            "AUTH__SMTP__HOST": "127.0.0.1",
            "AUTH__SMTP__PORT": str(smtp),
            "AUTH__SMTP__FROM": "robot@example.test",
            "AUTH__SMTP__STARTTLS": "false",
            "LIFECYCLE_COPY__ENDPOINT": garage.endpoint,
            "LIFECYCLE_COPY__BUCKET": garage.bucket,
            "LIFECYCLE_COPY__REGION": garage.region,
            "LIFECYCLE_COPY__ACCESS_KEY_ID__VALUE": garage.key_id,
            "LIFECYCLE_COPY__SECRET_ACCESS_KEY__VALUE": garage.secret,
            # The exports bucket is unreachable: the API's export jobs wait for
            # its check, and exports_http.py moves the jobs it creates itself.
            "EXPORTS__ENDPOINT": "http://127.0.0.1:1",
            "EXPORTS__BUCKET": "exports",
            "EXPORTS__REGION": "garage",
            "EXPORTS__ACCESS_KEY_ID__VALUE": "GKfakefakefakefakefakefake",
            "EXPORTS__SECRET_ACCESS_KEY__VALUE": "fake-test-exports-secret",
        }
        if with_provider:
            # A fake-providers build refuses to start without the signing key.
            settings["BILLING__FAKE__SIGNING_KEY__VALUE"] = FAKE_SIGNING_KEY
        env = {
            **without_metrilark_settings(),
            **{"METRILARK__" + key: value for key, value in settings.items()},
        }
        api = target / "debug/api"
        child = start_api(api, env, ops)
        try:
            harness = http["Harness"](
                origin,
                f"http://127.0.0.1:{mail_http}",
                args.mode in ("functional", "response-schemas", "schemathesis"),
            )
            http["run"](harness, pg.name)
            runpy.run_path(str(Path(__file__).with_name("auth_wal_canary.py")))[
                "check"
            ](pg.name, harness.tokens)
            invitation_tokens = tenancy["run"](
                origin,
                f"http://127.0.0.1:{mail_http}",
                args.mode in ("functional", "response-schemas", "schemathesis"),
                pg.name,
                garage.name,
            )
            projects["run"](origin, f"http://127.0.0.1:{mail_http}", args.mode in ("functional", "response-schemas", "schemathesis"), pg.name)
            project_deletions["run"](origin, f"http://127.0.0.1:{mail_http}", args.mode in ("functional", "response-schemas", "schemathesis"), pg.name, garage.name)
            billing["run"](origin, f"http://127.0.0.1:{mail_http}", args.mode in ("functional", "response-schemas", "schemathesis"), pg.name)
            exports["run"](origin, f"http://127.0.0.1:{mail_http}", args.mode in ("functional", "response-schemas", "schemathesis"), pg.name)
            read_tokens["run"](origin, f"http://127.0.0.1:{mail_http}", args.mode in ("functional", "response-schemas", "schemathesis"), pg.name)
            copy["check_bucket"](garage, pg.name, "metrilark104")
            # Invitation tokens, like auth ones, must never reach the database,
            # its WAL or a dump in the open (ADR-0003 п. 9).
            runpy.run_path(str(Path(__file__).with_name("auth_wal_canary.py")))[
                "check"
            ](pg.name, invitation_tokens)
            if args.mode == "schemathesis":
                assert args.st
                # logout and revokeMySession would end the session the fuzzer runs on,
                # and deleteMe would delete its account; the HTTP harnesses above
                # cover all three (tenancy_deletion_http.py for deleteMe).
                fuzzed = [
                    op["operationId"]
                    for op in inventory
                    if op["operationId"] not in ("logout", "revokeMySession")
                ] + tenancy_operations + project_operations + billing_operations + export_operations + read_token_operations
                # The harnesses above check the provider-less answers (billing_http.py:
                # 503 temporarily_unavailable, webhook 404); the fuzzer runs against
                # the same database with `fake` listed. Sessions live in Postgres,
                # so the harness's cookie and CSRF token survive the restart.
                with fake_provider(target / "debug/fake-provider", origin + FAKE_WEBHOOK_PATH) as fake:
                    stop(child)
                    child = start_api(api, {
                        **env,
                        "METRILARK__BILLING__PROVIDERS": '["fake"]',
                        "METRILARK__BILLING__FAKE__URL": fake,
                    }, ops)
                    run_schemathesis(args.st, origin, harness, fuzzed)
        finally:
            stop(child)
    if args.mode in ("response-schemas", "schemathesis"):
        interpreter = str(Path(args.st).with_name("python")) if args.mode == "schemathesis" else sys.executable
        subprocess.run([interpreter, "-I", str(Path(__file__).with_name("ingest_schemas.py")),
                        "--mode", args.mode], cwd=ROOT, check=True)



if __name__ == "__main__":
    main()
