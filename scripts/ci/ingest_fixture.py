"""Owned disposable databases and two real ingest processes behind CI's Caddy.

Callers provision Caddy with ensure_services and build the edge test target,
then featureless workspace binaries. Importing this module has no side effects.
The borrowed Caddy is never stopped or reconfigured by this fixture.
"""
from __future__ import annotations

import hashlib
import importlib.util
import json
import math
import os
import re
import select
import socket
import subprocess
import sys
import tempfile
import time
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, contextmanager
from dataclasses import dataclass
from datetime import datetime, timezone
from pathlib import Path
from typing import Any, Iterator

_spec = importlib.util.spec_from_file_location("caddy_support", Path(__file__).with_name("caddy_support.py"))
assert _spec is not None and _spec.loader is not None
_support = sys.modules.get("caddy_support")
if _support is None:
    _support = importlib.util.module_from_spec(_spec)
    sys.modules["caddy_support"] = _support
    _spec.loader.exec_module(_support)

ROOT = _support.ROOT
Ports = _support.Ports
RealProcess = _support.RealProcess
request = _support.request
sibling = _support.sibling
wait_for = _support.wait_for


# Pinned by journal_pg/keys.rs::lock_hash_encoding_is_pinned.
def event_lock_hash(environment_id: str, event_id: str) -> int:
    encoded = b"e" + uuid.UUID(environment_id).bytes + (1).to_bytes(2, "big") + event_id.encode()
    return int.from_bytes(hashlib.sha256(encoded).digest()[:8], "big", signed=True)


@dataclass(frozen=True)
class IngestFixture:
    ports: Any
    tenants: dict[str, dict[str, str]]
    processes: tuple[Any, ...]
    nodes: Any
    cluster: Any
    environment: dict[str, str]
    browser_origin: str = "https://example.com"
    body_tenants: tuple[dict[str, str], ...] = ()

    @property
    def ingest_url(self) -> str:
        return f"https://{_support.INGEST}:{self.ports.https}"

    @property
    def server_key(self) -> str:
        return self.tenants["normal"]["backend_secret"]

    @property
    def public_id(self) -> str:
        return self.tenants["normal"]["public_id"]

    @property
    def deleting_key(self) -> str:
        return self.tenants["deleting"]["backend_secret"]

    @property
    def deleting_public_id(self) -> str:
        return self.tenants["deleting"]["public_id"]

    @property
    def paused_key(self) -> str:
        return self.tenants["paused"]["backend_secret"]

    def request(self, method: str, path: str, *, body: bytes = b"", headers: dict[str, str] | None = None) -> Any:
        return request(self.ports.https, _support.INGEST, method, path, body=body, headers=headers)

    def post(self, body: bytes, headers: dict[str, str] | None = None, path: str = "/v1/events") -> Any:
        normal = {"Content-Type": "application/json", "Authorization": f"Bearer {self.server_key}"}
        return self.request("POST", path, body=body, headers=normal if headers is None else headers)

    def post_upstream(self, port: int, body: bytes, *, key: str | None = None) -> Any:
        """Hit one real ingest process directly (no Caddy), for multi-process bursts."""
        secret = self.server_key if key is None else key
        return request(port, _support.INGEST, "POST", "/v1/events", tls=False, body=body,
                       headers={"Content-Type": "application/json", "Authorization": f"Bearer {secret}"},
                       timeout=10)

    def control_sql(self, sql: str, *, role: str = "postgres") -> str:
        database = sibling("ingest_real_path").DATABASE
        result = subprocess.run(
            self.cluster.command(role=role, database=database),
            input=sql, text=True, capture_output=True, timeout=35)
        if result.returncode:
            raise RuntimeError(f"ingest-fixture: control-plane SQL failed: {result.stderr.strip()}")
        return result.stdout.strip()

    def organization_id(self, public_id: str | None = None) -> str:
        value = public_id or self.public_id
        row = self.control_sql(
            "SELECT p.organization_id::text FROM public.public_identifier k "
            "JOIN public.environment e ON e.id=k.environment_id "
            "JOIN public.project p ON p.id=e.project_id "
            f"WHERE k.value='{value.replace(chr(39), chr(39)+chr(39))}'")
        if not row:
            raise RuntimeError("ingest-fixture: organization lookup failed")
        return str(uuid.UUID(row))

    def quota_usage_total(self, organization_id: str) -> int:
        total = self.nodes.psql(
            "SELECT COALESCE(sum(count),0)::text FROM journal.quota_usage "
            f"WHERE organization_id='{organization_id}'")
        return int(total or "0")

    def set_included_events(self, organization_id: str, included_events: int) -> None:
        # Fixture-only shrink of the disposable plan_version. Product migrations
        # keep trial.tolerance=4000 (ADR-0004 §2); stop = included_events at 100%.
        if included_events < 1:
            raise ValueError("included_events must be ≥ 1")
        self.control_sql(
            "UPDATE public.plan_version SET "
            f"included_events={int(included_events)}, limits_effective_at=now() - interval '1 second' "
            f"WHERE organization_id='{organization_id}'")

    def unpause_public(self, public_id: str) -> None:
        """Clear the operator pause on a seeded tenant (fixture SQL only)."""
        escaped = public_id.replace("'", "''")
        self.control_sql(
            "UPDATE public.environment SET ingest_paused_at=NULL, ingest_pause_reason=NULL, "
            "paused_by=NULL WHERE id=(SELECT environment_id FROM public.public_identifier "
            f"WHERE value='{escaped}')")

    def issue_diagnostic_tokens(self) -> dict[str, str]:
        """Plant issued diagnostic tokens for the normal tenant (3-06 S6 sdk-live).

        Returns plaintext tokens keyed by source_class. Hashes only go to SQL;
        token_hash is never selected back.
        """
        # Two CRC-valid production vectors distinct from the SDK negative
        # constant DIAGNOSTIC (mlk_prod_dt_hwx03h2y…), so issued-token
        # positives and unknown-token negatives stay independent (3-06 S6).
        tokens = {
            "trusted_server": "mlk_prod_dt_4gva3cp3tkjzc1rr54x4pq3dfrd9ckcg8",
            "public_browser": "mlk_prod_dt_24h36h2ncsvrh6daqf6dvvqz048tceyy8",
        }
        public_id = self.public_id.replace("'", "''")
        for source_class, token in tokens.items():
            digest = hashlib.sha256(token.encode()).hexdigest()
            self.control_sql(
                "INSERT INTO public.diagnostic_token("
                "project_id,environment_id,source_class,token_hash,expires_at,created_by"
                ") SELECT e.project_id,e.id,"
                f"'{source_class}',decode('{digest}','hex'),now()+interval '15 minutes',"
                "(SELECT id FROM public.\"user\" ORDER BY created_at LIMIT 1) "
                "FROM public.public_identifier k "
                "JOIN public.environment e ON e.id=k.environment_id "
                f"WHERE k.value='{public_id}' "
                "ON CONFLICT (token_hash) DO NOTHING"
            )
        return tokens

    def concurrent_quota_burst(self, *, stop_events: int = 20, burst_per_port: int = 80,
                              plan_cache_seconds: float = 65) -> dict[str, int]:
        """G2-05: synchronous burst through both live ingest processes for one org.

        Uses the seeded paused tenant after unpause: it has no prior accepted
        events, so a small stop is not already exhausted by readiness/SDK traffic.

        ADR-0004 §2 publishes trial overshoot ≤ 4000 beyond stop. For n_live=2 the
        derivation is org trial share 20×1.1/2 EPS and bucket 2400×1.1/2 over ≤90 s
        of peer lag ≈ 2420 < 4000; the gate asserts accepted ≤ stop + 4000.
        Refusals must be 429 quota_exceeded or contract 503 — not silent accepts.
        """
        # ADR-0004 §2 technical tolerance for trial; n_live=2 derivation above.
        trial_tolerance = 4_000
        public_id = self.tenants["paused"]["public_id"]
        key = self.tenants["paused"]["backend_secret"]
        organization = self.organization_id(public_id)
        self.unpause_public(public_id)
        self.set_included_events(organization, stop_events)
        # Plan cache TTL 60 s (ADR-0001 §13); both processes must reload limits.
        time.sleep(plan_cache_seconds)

        def open_under_stop() -> bool:
            answers = [self.post_upstream(port, event_body(), key=key)
                       for port in (self.ports.ingest, self.ports.ingest_b)]
            # One accept proves the pause is lifted and the cache is live; a
            # premature all-429 means the stop is already consumed or still paused.
            return any(answer.status == 202 for answer in answers)

        if not wait_for(open_under_stop, 20):
            raise RuntimeError("ingest-fixture: paused tenant must accept under the shrunk stop")

        usage_before = self.quota_usage_total(organization)
        ports = (self.ports.ingest, self.ports.ingest_b)
        bodies = [event_body() for _ in range(burst_per_port * len(ports))]

        def one(index: int) -> Any:
            return self.post_upstream(ports[index % len(ports)], bodies[index], key=key)

        with ThreadPoolExecutor(max_workers=min(32, len(bodies))) as pool:
            answers = list(pool.map(one, range(len(bodies))))

        def outcome(answer: Any) -> str:
            if answer.status == 202:
                status = answer.json().get("results", [{}])[0].get("status")
                if status in {"accepted", "duplicate"}:
                    return status
            if answer.status == 429 and answer.json().get("code") == "quota_exceeded":
                return "quota_exceeded"
            if answer.status == 503:
                return "unavailable"
            if answer.status == 429 and answer.json().get("code") == "rate_limited":
                # EPS bucket with n_live=2 can refuse a true burst before quota.
                # Contract check still requires the accepted sum ≤ stop + tolerance.
                return "rate_limited"
            return "other"

        tallies = {name: 0 for name in ("accepted", "duplicate", "quota_exceeded",
                                        "unavailable", "rate_limited", "other")}
        kinds = [outcome(answer) for answer in answers]
        for kind in kinds:
            tallies[kind] += 1
        if tallies["other"]:
            raise RuntimeError(f"ingest-fixture: quota burst saw {tallies['other']} non-contract responses")
        if tallies["accepted"] > stop_events + trial_tolerance:
            raise RuntimeError(
                f"ingest-fixture: accepted {tallies['accepted']} exceeds stop {stop_events} + "
                f"trial tolerance {trial_tolerance} (ADR-0004 §2, n_live=2)")
        if tallies["quota_exceeded"] + tallies["unavailable"] == 0:
            raise RuntimeError("ingest-fixture: burst must produce quota 429 or 503 refusals")

        # Kill one process and retry never-accepted bodies: usage must not jump by
        # a full second charge of that retry set (ADR-0004 «Конкурентные квоты»).
        killed = self.processes[1]
        killed.stop()
        usage_mid = self.quota_usage_total(organization)
        retry_bodies = [bodies[index] for index, kind in enumerate(kinds)
                        if kind not in {"accepted", "duplicate"}][:burst_per_port]
        for body in retry_bodies:
            self.post_upstream(ports[0], body, key=key)
        # Sampler may still publish the first wave; bound growth after the kill.
        if not wait_for(lambda: self.quota_usage_total(organization) >= usage_mid, 30):
            pass
        usage_after = self.quota_usage_total(organization)
        if usage_after - usage_before > stop_events + trial_tolerance:
            raise RuntimeError(
                f"ingest-fixture: total usage {usage_after - usage_before} exceeds "
                f"stop {stop_events} + tolerance {trial_tolerance} after peer kill")
        if usage_after - usage_mid > len(retry_bodies):
            raise RuntimeError(
                f"ingest-fixture: usage rose by {usage_after - usage_mid} after killing a peer; "
                f"expected no double charge of the {len(retry_bodies)} retries")
        return {
            "stop_events": stop_events,
            "trial_tolerance": trial_tolerance,
            "burst_total": len(answers),
            "accepted": tallies["accepted"],
            "duplicates": tallies["duplicate"],
            "quota_exceeded": tallies["quota_exceeded"],
            "unavailable": tallies["unavailable"],
            "rate_limited": tallies["rate_limited"],
            "usage_before": usage_before,
            "usage_mid": usage_mid,
            "usage_after": usage_after,
            "n_live": 2,
        }

    def caddy_logs(self) -> str:
        return _support.caddy_logs()

    def browser_tenant(self) -> tuple[str, str]:
        result = subprocess.run(
            self.cluster.command(database=sibling("ingest_real_path").DATABASE)
            + [f"--set=public_id={self.public_id}"],
            input="SELECT e.id,p.organization_id FROM public.public_identifier k "
            "JOIN public.environment e ON e.id=k.environment_id "
            "JOIN public.project p ON p.id=e.project_id WHERE k.value=:'public_id'",
            text=True, capture_output=True, timeout=10)
        if result.returncode:
            raise RuntimeError("sdk-live: normal browser tenant lookup failed")
        row = result.stdout.strip().split("\t")
        if len(row) != 2:
            raise RuntimeError("sdk-live: normal browser tenant must resolve once")
        return str(uuid.UUID(row[0])), str(uuid.UUID(row[1]))

    @contextmanager
    def browser_event_lock(self, event_id: str, *, timeout_seconds: float = 150) -> Iterator[None]:
        # The tracker supplies its real UUID before any network send.
        event_id = str(uuid.UUID(event_id))
        environment_id, _ = self.browser_tenant()
        lock_hash = event_lock_hash(environment_id, event_id)
        command = ["docker", "exec", "-i", self.nodes.primary, "psql", "-X", "-q", "-A", "-t",
                   "-h", "127.0.0.1", "-U", "postgres", "-d", sibling("journal_e3").DATABASE,
                   "-v", "ON_ERROR_STOP=1"]
        holder = subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                  stderr=subprocess.PIPE, text=True, bufsize=1)
        try:
            assert holder.stdin is not None and holder.stdout is not None
            # Cover the remaining phase deadline, including readiness/IPC stalls,
            # with a bounded fallback if the docker client loses its connection.
            idle_ms = math.ceil(timeout_seconds * 1000) + 15_000
            holder.stdin.write(f"BEGIN; SET LOCAL idle_in_transaction_session_timeout='{idle_ms}ms';\n"
                               f"DO $$ BEGIN PERFORM pg_advisory_xact_lock({lock_hash}); END $$;\n"
                               "SELECT pg_backend_pid();\n")
            holder.stdin.flush()
            # The PID is emitted only after PostgreSQL acquired the lock.
            deadline = time.monotonic() + 10
            pid = ""
            while not pid and time.monotonic() < deadline:
                if select.select([holder.stdout], [], [], 0.1)[0]:
                    pid = holder.stdout.readline().strip()
                if holder.poll() is not None:
                    break
            if not pid.isdecimal() or self.nodes.psql(
                f"SELECT EXISTS (SELECT FROM pg_locks WHERE pid={int(pid)} AND locktype='advisory' "
                f"AND granted AND objsubid=1 AND classid::bigint={(lock_hash >> 32) & 0xffffffff} "
                f"AND objid::bigint={lock_hash & 0xffffffff})") != "t":
                raise RuntimeError("sdk-live: event advisory lock ownership was not confirmed")
            yield
        finally:
            # EOF rolls the transaction back even when Playwright fails. Killing
            # docker's client alone could strand its backend until the timeout.
            if holder.stdin is not None:
                holder.stdin.close()
            try:
                holder.wait(timeout=10)
            except subprocess.TimeoutExpired:
                holder.kill()
                holder.wait(timeout=5)
            for stream in (holder.stdout, holder.stderr):
                if stream is not None:
                    stream.close()

    @contextmanager
    def browser_key_share(self) -> Iterator[None]:
        _, organization = self.browser_tenant()
        # Fixture accounting only: 225 * ceil(1_288_490_188 / 225) >= the
        # normal organization budget (1000 permille). No HTTP exhaustion load.
        # A precreated future leaf survives recent/closed-hour recounts during
        # this bounded test; the real sampler publishes and refreshes the cut.
        keys = (1_288_490_188 + 224) // 225
        hour = self.nodes.psql(
            "SELECT min(hour_utc)::text FROM journal.key_stats() WHERE kind=1 "
            "AND hour_utc >= date_trunc('hour',clock_timestamp(),'UTC') + interval '2 hours'")
        if not hour:
            raise RuntimeError("sdk-live: a precreated future key leaf is required")
        hour = datetime.fromisoformat(hour).isoformat()
        predicate = f"organization_id='{organization}' AND hour='{hour}'::timestamptz AND kind=1"
        if self.nodes.psql(f"SELECT EXISTS (SELECT FROM journal.key_usage WHERE {predicate})") != "f":
            raise RuntimeError("sdk-live: fixture key-share row already exists")
        try:
            # A failed docker exec can still have committed this INSERT.
            self.nodes.psql("INSERT INTO journal.key_usage(organization_id,hour,kind,keys) "
                            f"VALUES('{organization}','{hour}'::timestamptz,1,{keys})")
            def limited() -> bool:
                answers = [request(port, _support.INGEST, "POST", f"/v1/events?pid={self.public_id}",
                                   tls=False, headers={"Content-Type": "text/plain", "Origin": self.browser_origin},
                                   body=b'{"events":[{}]}', timeout=5)
                           for port in (self.ports.ingest, self.ports.ingest_b)]
                return all(answer.status == 429 and answer.json().get("code") == "rate_limited"
                           and answer.json().get("scope") == "organization"
                           and answer.headers.get("retry-after") == "60" for answer in answers)

            if not wait_for(limited, 25):
                raise RuntimeError("sdk-live: both upstreams must consume the organization key-share cut")
            yield
        finally:
            self.nodes.psql(f"DELETE FROM journal.key_usage WHERE {predicate} AND keys={keys}")

    def browser_event_race_count(self, port: int) -> int:
        total = 0
        answer = request(port, "localhost", "GET", "/metrics", tls=False, timeout=0.25)
        scrape = answer.body.decode()
        if answer.status != 200 or "# TYPE ingest_responses_total counter" not in scrape:
            raise RuntimeError("sdk-live: missing real ingest response counter")
        # This series is registered lazily on the first failure; absence is
        # zero, including on the upstream that did not receive this event.
        for line in scrape.splitlines():
            match = re.fullmatch(r"ingest_responses_total\{([^}]*)\}\s+(\S+)", line)
            if match is None or dict(re.findall(r'(\w+)="([^"]*)"', match[1])) != {
                "reason": "event_id_race", "status": "503"
            }:
                continue
            value = float(match[2])
            if not value.is_integer() or value < 0:
                raise RuntimeError("sdk-live: invalid event_id_race response counter")
            total += int(value)
        return total

    def journal_rows(self, event_ids: tuple[str, ...]) -> list[dict[str, Any]]:
        rows = self._rows_by_event_id("event", "event_id", event_ids)
        return [{**row, "decoded_payload": bytes.fromhex(row["payload"].removeprefix("\\x")).decode()} for row in rows]

    def business_key_rows(self, event_ids: tuple[str, ...]) -> list[dict[str, Any]]:
        return self._rows_by_event_id("dedup_business_key", "original_event_id", event_ids)

    def _rows_by_event_id(self, table: str, column: str, event_ids: tuple[str, ...]) -> list[dict[str, Any]]:
        if not event_ids:
            raise ValueError("journal readback requires this test's event ids")
        # Never plant the original search values in PostgreSQL diagnostic logs.
        values = ",".join("reverse('" + value[::-1].replace("'", "''") + "')" for value in event_ids)
        rows = json.loads(self.nodes.psql(
            f"SELECT coalesce(json_agg(row_to_json(e)), '[]'::json) FROM journal.{table} e "
            f"WHERE {column} IN ({values})"))
        if not isinstance(rows, list) or not all(isinstance(row, dict) for row in rows):
            raise RuntimeError("ingest-fixture: invalid journal readback")
        return rows


def ingest_environment(nodes: Any, control_port: int, epoch: str, key: Path) -> dict[str, str]:
    env = sibling("ingest_real_path").environment(nodes.port, sibling("journal_e3").DATABASE, control_port)
    env = {**env, "METRILARK__INGEST__JOURNAL_EPOCH": epoch,
           "METRILARK__INGEST__FINGERPRINT_CURRENT_KID": "1",
           "METRILARK__INGEST__FINGERPRINT_KEY_FILE": str(key),
           # Match sdk/browser and sdk/server-ts VERSION / SDK_VERSION; older browser files stay published.
           "METRILARK__INGEST__SDK_RELEASES": '["browser/0.1.0","browser/0.2.0","browser/0.2.1","node/0.1.0"]',
           "METRILARK__JOURNAL_SAMPLER__VOLUME_BYTES": "1099511627776"}
    for section, port, user, database in (
        ("JOURNAL_DB", nodes.port, "ingest_writer", sibling("journal_e3").DATABASE),
        ("JOURNAL_SAMPLER_DB", nodes.port, "budget_sampler", sibling("journal_e3").DATABASE),
        ("CONTROL_DB", control_port, "cp_ingest", sibling("ingest_real_path").DATABASE),
    ):
        env.update({f"METRILARK__{section}__{name}": value for name, value in {
            "HOST": "127.0.0.1", "PORT": str(port), "USER": user, "DATABASE": database,
            "PASSWORD": "unused-trust", "MAX_CONNECTIONS": "4"}.items()})
    return env


def event_body(event_id: str | None = None) -> bytes:
    return json.dumps({"schema_version": 1, "event_id": event_id or f"edge-{uuid.uuid4().hex}",
                       "name": "purchase", "occurred_at": datetime.now(timezone.utc).isoformat(timespec="milliseconds")}).encode()



def preflight(ports: Any, bind: str) -> None:
    """Refuse occupied upstreams and absent Caddy before creating any resource."""
    for port in (ports.ingest, ports.ingest_ops, ports.ingest_b, ports.ingest_ops_b):
        try:
            with socket.socket() as probe:
                probe.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
                probe.bind((bind, port))
        except OSError as error:
            raise RuntimeError("ingest-fixture: an upstream port is already occupied") from error
    try:
        answer = request(ports.https, _support.INGEST, "OPTIONS", "/v1/events", timeout=5)
    except OSError as error:
        raise RuntimeError("ingest-fixture: provision CI Caddy before entering stack()") from error
    if answer.status != 204:
        raise RuntimeError("ingest-fixture: Caddy preflight did not return 204")


def validate_tenants(tenants: Any, *, body_budget: bool = False) -> dict[str, dict[str, str]]:
    names = {"normal", "paused", "deleting"} | ({f"body_{index}" for index in range(10)} if body_budget else set())
    if not isinstance(tenants, dict) or set(tenants) != names or any(
        not isinstance(tenant, dict) or set(tenant) != {"public_id", "backend_secret"}
        or not all(isinstance(value, str) and value for value in tenant.values())
        for tenant in tenants.values()
    ):
        raise RuntimeError("caddy-contract: invalid tenant seed schema")
    if any(len({tenant[field] for tenant in tenants.values()}) != len(tenants)
           for field in ("public_id", "backend_secret")):
        raise RuntimeError("caddy-contract: duplicate tenant fixture credentials")
    return tenants


def _setup(stack: ExitStack, ports: Any, bind: str, *, body_budget: bool = False) -> IngestFixture:
    e3, real_path = sibling("journal_e3"), sibling("ingest_real_path")
    (ROOT / "target").mkdir(exist_ok=True)
    directory = Path(stack.enter_context(tempfile.TemporaryDirectory(prefix="caddy-contract-", dir=ROOT / "target")))
    # cargo test --features test-hooks may replace target/debug/ingest.
    # Hold the plain executable built by step_caddy before seeding tenants.
    plain = directory / "ingest"
    os.link(Path(os.environ["CI_BIN_DIR"]) / "ingest", plain)
    nodes = stack.enter_context(e3.TwoNode())
    e3.migrate(nodes)
    cluster = real_path.control_plane()
    stack.callback(cluster.close)
    key = directory / "fingerprint"
    key.touch(mode=0o600)
    key.write_bytes(b"\x02" * 32)
    env = ingest_environment(nodes, cluster.port,
                             nodes.psql("SELECT epoch FROM journal.journal_meta WHERE phase='active'"), key)
    tenants_file = directory / "tenants.json"
    seed = subprocess.run(["cargo", "test", "--locked", "-p", "metrilark-ingest", "--features", "test-hooks",
                           "--test", "edge", "--", "--ignored", "--exact", "seed_tenants_for_the_caddy_contract"],
                          cwd=ROOT, env={**env, "METRILARK_EDGE_TENANTS_FILE": str(tenants_file),
                                         "METRILARK_EDGE_BODY_TENANTS": "1" if body_budget else "0"},
                          capture_output=True, text=True, timeout=1800)
    if seed.returncode or real_path.parse_summary(seed.stdout) != (1, 0, 0, 0):
        raise RuntimeError("caddy-contract: tenant seed failed or did not run exactly one test")
    if tenants_file.stat().st_mode & 0o077:
        raise RuntimeError("caddy-contract: tenant credentials must be owner-only")
    tenants = validate_tenants(json.loads(tenants_file.read_text()), body_budget=body_budget)
    # sdk_seen_report only upserts versions present in sdk_release (second gate).
    cluster_db = sibling("ingest_real_path").DATABASE
    seed_releases = subprocess.run(
        cluster.command(role="postgres", database=cluster_db),
        input=(
            "INSERT INTO public.sdk_release(sdk_name,major,minor,patch,released_at) VALUES "
            "('browser',0,1,0,now()),('browser',0,2,0,now()),('browser',0,2,1,now()),('node',0,1,0,now()) ON CONFLICT DO NOTHING"
        ),
        text=True, capture_output=True, timeout=35)
    if seed_releases.returncode:
        raise RuntimeError(
            f"ingest-fixture: sdk_release seed failed: {seed_releases.stderr.strip()}")
    body_tenants = tuple(tenants[f"body_{index}"] for index in range(10)) if body_budget else ()
    processes = []
    for public_port, ops_port in ((ports.ingest, ports.ingest_ops), (ports.ingest_b, ports.ingest_ops_b)):
        process = RealProcess("ingest", {**env, "METRILARK__INGEST__LISTEN_ADDR": f"{bind}:{public_port}",
                              "METRILARK__INGEST__OPS_LISTEN_ADDR": f"{bind}:{ops_port}",
                              "METRILARK__JOURNAL_SAMPLER__INSTANCE_ID": f"edge-{uuid.uuid4().hex}"}, plain)
        processes.append(process)
        stack.callback(process.stop)
    return IngestFixture(ports, tenants, tuple(processes), nodes, cluster, env,
                         body_tenants=body_tenants)


def authenticated_ready(fixture: IngestFixture) -> None:
    seen: set[int] = set()

    def ready() -> bool:
        for index, process in enumerate(fixture.processes):
            code = process.child.poll()
            if code is not None:
                # ingest logs through the redacting subscriber, so its tail is safe to print.
                tail = "".join(process.lines[-20:])
                raise RuntimeError(f"ingest-fixture: ingest {index} exited with {code} before authenticated readiness:\n{tail}")
        answer = fixture.post(event_body())
        request_id = answer.headers.get("x-request-id", "")
        if answer.status == 202 and request_id:
            wait_for(lambda: any(process.logged(request_id) for process in fixture.processes), 5)
            seen.update(index for index, process in enumerate(fixture.processes) if process.logged(request_id))
        return len(seen) == 2

    if not wait_for(ready, 90):
        raise RuntimeError("ingest-fixture: both real ingest instances must return authenticated 202")


@contextmanager
def stack(ports: Any = None, bind: str | None = None, *, ready: bool = True,
          body_budget: bool = False) -> Iterator[IngestFixture]:
    ports = ports or Ports()
    bind = bind or os.environ.get("CI_BIND", "127.0.0.1")
    preflight(ports, bind)
    with ExitStack() as resources:
        fixture = _setup(resources, ports, bind, body_budget=body_budget)
        if ready:
            authenticated_ready(fixture)
        yield fixture
