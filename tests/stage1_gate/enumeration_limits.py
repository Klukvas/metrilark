"""Fail closed when the source budgets/cost change: recalibrate before timing."""
from __future__ import annotations

import math
import re
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
# These are reviewable source anchors, not test-only overrides of product settings.
ANCHORS = {
    "crates/identity/src/rate.rs": (
        r"NonZeroU32::new\(15\)", r"take_window\(&state.entries, key, now, 10, 50\)",
        r"take_window\(&state.entries, key, now, usize::MAX, 5\)",
        r"entry.failures >= 3", r"global_blocked_until = self.origin.elapsed\(\) \+ Duration::from_secs\(1\)",
        r"const HOUR: Duration = Duration::from_secs\(3600\)",
        r"Duration::from_secs\(600\)", r"ip.octets\(\)\[\.\.3\]", r"ip.octets\(\)\[\.\.6\]"),
    "crates/identity/src/password.rs": (r"Params::new\(19456, 2, 1, None\)",),
    "crates/storage/src/auth/credentials.rs": (
        r"failed_streak=least\(failed_streak\+1,100\)", r"row.failed_streak >= 100"),
    "crates/storage/src/auth/requests.rs": (
        r'address_budget\(&mut tx, mac, "anonymous", 10\)',
        r'address_budget\(&mut tx, mac, "recovery", u32::MAX\)', r"hour.len\(\) >= 3",
        r"Duration::hours\(1\)", r"Duration::days\(1\)",
        r"state NOT IN \('cancelled','failed'\)",
        r'"recovery" => r.kind == "recovery"',
        r'"registration" \| "registration.exists"'),
    "crates/api/src/passwords.rs": (r"app.rates.check_login\(ip, &email\)", r"app.rates.record_failure\(&email\)"),
    "crates/api/src/operations.rs": (r"app.rates.check_mail\(ip\)",),
    "crates/api/src/main.rs": (r"interval\(Duration::from_secs\(1\)\)", r"report_mail\(mail.poll\(\).await\)"),
    "crates/storage/src/mail/mod.rs": (
        r"Semaphore::new\(1\)", r"times.len\(\) >= 100", r"at.elapsed\(\) >= Duration::from_secs\(3600\)",
        r"SENDER_PAUSE: Duration = Duration::from_secs\(60\)"),
    "crates/storage/src/mail/queue.rs": (r"LIMIT 10", r"return Ok\(result\)", r"row.attempts >= 5", r"Duration::hours\(24\)",
                                             r"\[0, 60, 360, 2160, 23760\]"),
    "scripts/dev/live_stack.py": (r'''"AUTH__TRUSTED_PROXIES": '\["127.0.0.1"\]' ''',),
}


def calibrate(root: Path = ROOT, sources: dict[str, str] | None = None) -> dict[str, object]:
    for name, patterns in ANCHORS.items():
        source = sources[name] if sources is not None else (root / name).read_text()
        for pattern in patterns:
            if re.search(pattern.strip(), source) is None:
                raise ValueError(f"enumeration calibration drift: {name}; review budgets/cost before running")
    return {"global_login_failures_per_second": 15, "global_block_seconds": 1,
            "prefix_login_10minutes": 10, "prefix_login_hour": 50, "prefix_mail_hour": 5,
            "backoff_starts_at_failure": 3, "password_disables_at_failure": 100,
            "address_mail_hour": 3, "address_registration_day": 10,
            "address_recovery_day": "u32::MAX (hourly cap applies)",
            "ipv4_prefix_bits": 24, "ipv6_prefix_bits": 48,
            "argon2id": {"m": 19456, "t": 2, "p": 1},
            "mail_worker_connections": 1, "mail_poll_seconds": 1, "mail_candidate_batch": 10,
            "suppression_writes_hour": 100, "smtp_sender_pause_seconds": 60,
            "mail_max_attempts": 5, "mail_retry_seconds": [0, 60, 360, 2160, 23760]}


ALL_OPERATIONS = ("login", "register", "recovery")


def validate_operations(operations: tuple[str, ...]) -> tuple[str, ...]:
    if not operations or any(operation not in ALL_OPERATIONS for operation in operations):
        raise ValueError("operations must be a nonempty comma-separated subset of login,register,recovery; no empty entries")
    if len(set(operations)) != len(operations):
        raise ValueError("operations must not contain duplicates")
    return operations


def budget_plan(samples: int, warmup: int, aa_runs: int = 3, aa_samples: int = 200,
                operations: tuple[str, ...] = ALL_OPERATIONS) -> dict[str, object]:
    operations = validate_operations(operations)
    if samples < 1000 or aa_runs < 3 or aa_samples < 200 or warmup < 1:
        raise ValueError("E2E N >=1000, A/A >=3 runs of N >=200/class, and separate warmup required")
    if samples % 10 or aa_samples % 10:
        raise ValueError("measured sample counts must be multiples of the 10/class acquisition block")
    per_class = samples + warmup + aa_runs * (aa_samples + warmup)
    total = 2 * len(operations) * per_class
    if total > 65536:
        raise ValueError("workload exceeds the unique private IPv4 /24 fixture range")
    login_requests = 2 * per_class if "login" in operations else 0
    # A poll scans <=10 candidates but returns after ONE delivery.  The worker
    # ticks once/sec; counting batch=10 as throughput would underbudget by 10x.
    e2e_registration = 2 * (samples + warmup) if "register" in operations else 0
    e2e_recovery = samples + warmup if "recovery" in operations else 0
    e2e_mail = e2e_registration + e2e_recovery
    aa_mail = 2 * aa_runs * (aa_samples + warmup) if "register" in operations else 0
    mail = 1 + e2e_mail + aa_mail  # one source registration
    drains = len(operations) * (aa_runs + 1)
    login_seconds = [login_requests * (.2 + .07), login_requests * (.46 + .07)]
    other_seconds = [(total - login_requests) * .003, (total - login_requests) * .005]
    drain_bound = mail + 60 * drains
    bootstrap = [10 * drains / 4, 60 * drains / 4]
    runtime = [login_seconds[0] + other_seconds[0] + mail + bootstrap[0],
               login_seconds[1] + other_seconds[1] + mail + bootstrap[1]]
    return {"operations": len(operations), "selected_operations": list(operations),
            "classes": 2, "measured_per_operation_class": samples,
            "warmup_per_operation_class_per_run": warmup, "aa_runs": aa_runs,
            "aa_measured_per_operation_class": aa_samples, "aa_both_classes": "nonexisting",
            "aa_requests": 2 * len(operations) * aa_runs * (aa_samples + warmup),
            "e2e_requests": 2 * len(operations) * (samples + warmup), "total_requests": total,
            "existing_users": len(operations) * (samples + warmup), "source_users": 1,
            "outbox_drains": drains,
            "unique_addresses": total, "unique_ipv4_24_prefixes": total,
            "requests_per_address": 1,
            "requests_per_prefix": 1, "failures_per_existing_user": int("login" in operations),
            "login_completion_spacing_seconds": 0.07, "login_requests": login_requests,
            "expected_mail_rows": {"source": 1, "aa_registration": aa_mail,
                                   "e2e_registration": e2e_registration, "e2e_recovery": e2e_recovery,
                                   "e2e_registration_recovery": e2e_mail, "total": mail},
            "runtime_estimate_seconds": {"login_with_spacing": login_seconds,
                                         "other_http": other_seconds, "mail_service_at_one_per_tick": mail,
                                         "outbox_deadline_allowance": drain_bound,
                                         "bootstrap_planning_allowance": bootstrap, "total": runtime},
            "runtime_estimate_kind": "conservative additive planning bounds, not measured; delivery overlaps HTTP",
            "over_30_minutes": runtime[0] > 1800,
            "required_idle_window": f"about {math.ceil(runtime[0] / 60)}-{math.ceil(runtime[1] / 60)} minutes; "
                                    "longer if retries or slow infrastructure",
            "mail_worker": "unchanged; one delivery/1s poll; drain between every operation/run",
            "constraints": "15 login failures/s + 1s block; /24 login 10/10min,50/h; mail5/h; "
                           "address backoff3, disable100, mail3/h, registration10/day; all fixtures one-use; "
                           "suppression100/h, sender pause60s, retries0/60/360/2160/23760s unchanged"}
