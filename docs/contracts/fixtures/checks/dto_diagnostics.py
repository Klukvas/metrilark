"""DTO checks of connection diagnostics and range estimates.

Diagnostics: `context.state` is the ingestion-side truth (diagnostics record,
the latest `ingest_outcome_flush.flushed_at`, last check token). The state is checked for internal consistency,
the status is recomputed from it by the first-match order of `Diagnostics.status`,
`last_accepted_at`, `processed_until` and `counters` must echo it (and be unknown
under `check_unavailable`, as are `checked_at`, `active_checks` and `next_steps`);
`next_steps` are exactly the table of `Diagnostics.next_steps` by status,
`source_class` of the last check and `reason_code`. Range estimate: ADR-0006 п. 7.
"""
from __future__ import annotations

from datetime import datetime, timedelta

from .common import fail, parse_instant
from .dto_common import instant_or_none
from .dto_portfolio import QUIET_LIMIT, waits_processing
from .dto_reports import check_retention_limits

READ_LIMIT_MS = 2000
FLUSH_LIMIT = timedelta(seconds=180)  # no ingestion instance flushed outcomes for 3 min (decision 0-27, N-01)
TOKEN_TTL = timedelta(minutes=15)
HOUR = timedelta(hours=1)
BROWSER_ONLY_STEPS = {"check_csp", "check_adblock", "check_spa_mode"}
SERVER_ONLY_STEPS = {"check_backend_key"}
# Diagnostics.next_steps, in the order of the table.
STATUS_STEPS = {"not_checked": ["retry_check"], "no_traffic": ["check_environment", "retry_check"],
                "processing_delayed": ["wait_processing"], "accepted": [], "check_unavailable": []}
NOT_DETECTED_STEPS = {"public_browser": ["check_environment", "check_csp", "check_adblock", "check_spa_mode", "retry_check"],
                      "trusted_server": ["check_backend_key", "check_environment", "retry_check"]}
REJECTED_STEPS = {"hostname_not_allowed": ["check_domain", "retry_check"],
                  "diagnostic_token_mismatch": ["check_environment", "retry_check"]}
RANGE_REQUIRED_PARAM = {"timeseries": "metric", "breakdown": "dimension", "funnel": "funnel_id"}


def outcome_flush_stale(flushed_at: str | None, now: datetime) -> bool:
    """`max(ingest_outcome_flush.flushed_at) < now − 180 s`; no flush at all is stale too."""
    return flushed_at is None or parse_instant(flushed_at) < now - FLUSH_LIMIT


def expected_diagnostics_status(state: dict, now: datetime) -> str:
    """The first matching condition of Diagnostics.status wins."""
    check = state.get("last_check")
    outcome = check["outcome"] if check else None
    fresh_check = not state["accepted_after_last_check"]
    if state["storage_read_ms"] > READ_LIMIT_MS or outcome_flush_stale(state["ingest_outcome_flushed_at"], now):
        return "check_unavailable"
    if (outcome == "rejected" and fresh_check) or (
            check is None and state["rejected_1h"] > 0 and state["accepted_1h"] == 0):
        return "rejected"
    last = instant_or_none(state["last_accepted_at"])
    processed = instant_or_none(state["processed_until"])
    if waits_processing(last, processed, now):
        return "processing_delayed"
    check_is_recent = check is not None and now - parse_instant(check["issued_at"]) <= QUIET_LIMIT
    if (outcome == "accepted" and check_is_recent) or state["accepted_24h"] > 0:
        return "accepted"
    if outcome == "expired" and fresh_check:
        return "not_detected"
    if state["ever_accepted"] and state["accepted_24h"] == 0:
        return "no_traffic"
    return "not_checked"


def check_state(where: str, state: dict, now: datetime) -> None:
    """The fixture state must be possible: counters and timestamps agree with each other."""
    last = instant_or_none(state["last_accepted_at"])
    processed = instant_or_none(state["processed_until"])
    if state["ever_accepted"] != (last is not None):
        fail(where, f"state.ever_accepted must be {last is not None} (last_accepted_at)")
    recent_day, recent_hour = bool(last and now - last <= QUIET_LIMIT), bool(last and now - last <= HOUR)
    if (state["accepted_24h"] > 0) != recent_day or (state["accepted_1h"] > 0 and not recent_hour):
        fail(where, "state.accepted_24h/accepted_1h disagree with last_accepted_at")
    if state["accepted_1h"] > state["accepted_24h"]:
        fail(where, "state.accepted_1h exceeds accepted_24h")
    if state["rejected_1h"] > sum(state["counters"].get("rejected_by_code", {}).values()):
        fail(where, "state.rejected_1h exceeds the 24 h rejections in counters")
    if processed and processed > now:
        fail(where, "state.processed_until is in the future")
    flushed = instant_or_none(state["ingest_outcome_flushed_at"])
    if flushed and flushed > now:
        fail(where, "state.ingest_outcome_flushed_at is in the future")
    check_state_token(where, state, last, now)


def check_state_token(where: str, state: dict, last: datetime | None, now: datetime) -> None:
    check = state["last_check"]
    after = bool(check and last and last > parse_instant(check["issued_at"]))
    if state["accepted_after_last_check"] != after:
        fail(where, f"state.accepted_after_last_check must be {after}")
    if check is None:
        return
    issued, expires = parse_instant(check["issued_at"]), parse_instant(check["expires_at"])
    if expires - issued != TOKEN_TTL:
        fail(where, "state.last_check lives 15 min")
    is_live = expires > now
    if (check["outcome"] == "pending" and not is_live) or (check["outcome"] == "expired" and is_live):
        fail(where, f"state.last_check outcome {check['outcome']} disagrees with expires_at")
    if (check["outcome"] == "rejected") != (check.get("reason_code") is not None):
        fail(where, "state.last_check has a reason_code exactly when rejected")
    check_token_reason(where, check.get("reason_code"), is_live)


def check_token_reason(where: str, reason: str | None, is_live: bool) -> None:
    """The last check is the newest token of the environment: issuing a newer one of its source_class is what
    replaces a token, so a replaced token is never the last check. An expired token is refused only after
    its expires_at (4-03 S0)."""
    if reason == "diagnostic_token_replaced":
        fail(where, "diagnostic_token_replaced is never the last check: the token that replaced it is newer")
    if reason == "diagnostic_token_expired" and is_live:
        fail(where, "diagnostic_token_expired needs a last check whose expires_at has passed")


def check_state_echo(where: str, response: dict, state: dict) -> None:
    """Ingestion-side fields come from the state; unreadable storage leaves them unknown."""
    known = response["status"] != "check_unavailable"
    for field in ("last_accepted_at", "processed_until", "counters"):
        expected = state[field] if known else ({} if field == "counters" else None)
        if response[field] != expected:
            fail(where, f"{field} must be {expected} from the state")
    expected_sdk = state.get("sdk_versions", []) if known else []
    if response.get("sdk_versions", []) != expected_sdk:
        fail(where, f"sdk_versions must be {expected_sdk} from the state")


def expected_next_steps(status: str, source: str | None, reason: str | None) -> list[str]:
    if status == "not_detected":
        return NOT_DETECTED_STEPS[source]
    if status == "rejected":
        return REJECTED_STEPS.get(reason, ["retry_check"])
    return STATUS_STEPS[status]


def check_next_steps(where: str, response: dict, check: dict | None) -> None:
    status, steps = response["status"], response["next_steps"]
    if len(set(steps)) != len(steps):
        fail(where, "next_steps has duplicates")
    source = check["source_class"] if check else None
    if status == "not_detected" and source is None:
        fail(where, "not_detected needs a last check")
    else:
        expected = expected_next_steps(status, source, response.get("reason_code"))
        if steps != expected:
            fail(where, f"{status}: next_steps must be {expected} (Diagnostics.next_steps)")
    if source != "public_browser" and BROWSER_ONLY_STEPS & set(steps):
        fail(where, f"{source or 'no check'}: {sorted(BROWSER_ONLY_STEPS & set(steps))} are browser-only steps")
    if source != "trusted_server" and SERVER_ONLY_STEPS & set(steps):
        fail(where, f"{source or 'no check'}: check_backend_key is a server-only step")
    if status in ("not_checked", "not_detected", "no_traffic") and "retry_check" not in steps:
        fail(where, f"{status}: next_steps must offer retry_check")
    reason = response.get("reason_code") or ""
    if reason == "hostname_not_allowed" and "check_domain" not in steps:
        fail(where, "hostname_not_allowed: next_steps must offer check_domain")
    if reason.startswith("diagnostic_token_") and "retry_check" not in steps:
        fail(where, "rejected token: next_steps must offer retry_check")


def check_active_checks(where: str, response: dict, check: dict | None, now: datetime) -> None:
    active = response["active_checks"]
    sources = [item["source_class"] for item in active]
    if len(set(sources)) != len(sources):
        fail(where, "at most one active check per source_class")
    for item in active:
        if not now < parse_instant(item["expires_at"]) <= now + TOKEN_TTL:
            fail(where, f"active check {item['source_class']}: expires_at must be within the next 15 min")
    if response["status"] == "check_unavailable":
        if active:
            fail(where, "check_unavailable: active_checks must be empty (unknown)")
        return
    check_active_against_last(where, active, check, now)


def check_active_against_last(where: str, active: list[dict], check: dict | None, now: datetime) -> None:
    """Every token lives 15 min and the last check is the newest one, never replaced: it is listed exactly while
    it is live, and no older token outlives it (4-03 S0)."""
    if check is None:
        if active:
            fail(where, "no last check: no token can be active")
        return
    expires = parse_instant(check["expires_at"])
    listed = {"source_class": check["source_class"], "expires_at": check["expires_at"]}
    if expires > now and listed not in active:
        fail(where, "a live last check must be listed in active_checks with its expires_at")
    if expires <= now and active:
        fail(where, "an expired last check leaves no active check: every older token expired before it")
    if any(parse_instant(item["expires_at"]) > expires for item in active):
        fail(where, "an active check expires no later than the last check (the newest token)")


def check_hourly_reason(where: str, response: dict, state: dict) -> None:
    """Without a last check, reason_code is the most frequent refusal of the last hour; ingestion counts a token
    refusal as diagnostic_token_invalid, which reason_code skips, so no diagnostic_token_* reason comes from here."""
    reason = response.get("reason_code")
    if response["status"] != "rejected" or state.get("last_check") is not None or reason is None:
        return
    hourly = state.get("rejected_by_code_1h", state["counters"].get("rejected_by_code", {}))
    counts = {code: count for code, count in hourly.items() if code != "diagnostic_token_invalid"}
    if reason.startswith("diagnostic_token_"):
        fail(where, f"{reason} comes only from the last check's token, not from the hourly refusals")
    elif counts.get(reason, 0) != max(counts.values(), default=0) or reason not in counts:
        fail(where, f"reason_code {reason} must be the most frequent refusal of the last hour")


def check_diagnostics(where: str, case: dict, context: dict) -> None:
    response, now = case["response"], parse_instant(case["request"]["now"])
    state = context["state"]
    check = state.get("last_check")
    check_state(where, state, now)
    check_state_echo(where, response, state)
    expected = expected_diagnostics_status(state, now)
    if response["status"] != expected:
        fail(where, f"status {response['status']} != {expected} by the status order")
    if response["environment"] != case["request"]["environment"]:
        fail(where, "environment must echo the request")
    if (response["reason_code"] is not None) != (response["status"] == "rejected"):
        fail(where, "reason_code is set exactly for rejected")
    if check and response["status"] == "rejected" and check.get("reason_code") != response["reason_code"]:
        fail(where, "reason_code must be the reason of the last check")
    known = response["status"] != "check_unavailable"
    expected_checked_at = check["issued_at"] if check and known else None
    if response["checked_at"] != expected_checked_at:
        fail(where, f"checked_at must be {expected_checked_at} (issue time of the last check)")
    check_hourly_reason(where, response, state)
    check_next_steps(where, response, check)
    check_active_checks(where, response, check, now)


def expected_route(request: dict) -> str | None:
    """Only the unambiguous rows of the ADR-0006 п. 7 routing table."""
    filters = request.get("filter", [])
    if any(item.startswith("prop:") for item in filters) or request["report"] == "funnel":
        return "raw"
    if request["report"] == "timeseries" and request.get("metric") == "visitors" and request.get("interval") == "hour":
        return "raw"
    if not filters and request["report"] in ("overview", "goals") and request.get("timezone") is None:
        return "aggregates"
    return None


def check_range_estimate(where: str, case: dict, context: dict) -> None:
    estimate, request = case["response"], case["request"]
    if estimate["report"] != request["report"]:
        fail(where, "report must echo the request")
    required = RANGE_REQUIRED_PARAM.get(request["report"])
    if required and required not in request:
        fail(where, f"report={request['report']} requires {required}")
    route = expected_route(request)
    if route and estimate["route"] != route:
        fail(where, f"route must be {route}")
    if estimate["route"] == "aggregates" and not estimate["allowed"] and estimate.get("limit_reason") != "history_not_retained":
        fail(where, "the aggregates route can only be refused by history_not_retained: the raw-row budget does not apply")
    if estimate["allowed"]:
        if "allowed_period" in estimate or "limit_reason" in estimate:
            fail(where, "allowed_period and limit_reason only when allowed is false")
    elif "limit_reason" not in estimate:
        fail(where, "allowed is false: limit_reason names the limit the report would return")
    else:
        check_retention_limits(where, estimate["limit_reason"], estimate.get("allowed_period"), request, context)
