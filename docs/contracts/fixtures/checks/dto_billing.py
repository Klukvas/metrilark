"""Billing DTO fixtures of 4-04 (dto/{plans,subscription,checkout,plan-change-preview,usage}.json).

The contract slice 4-04 S1 pins the Metrilark side of billing before any code:
every `SubscriptionState`, `Usage.window = null`, the `internal` plan, every
`Checkout` state and every refusal code of the billing operations. A billing
file has `screen: 4-04` and no file-level schema: the component follows from
`operation` and `status` (`RESPONSES`). Besides the response a case may carry
`body` (the request body of a mutation), `headers` (response headers) and
`context` — the stored facts the body is derived from (the subscription case a
change starts from, the stored checkout, the billing pause, the rate count).

What is recomputed (ADR-0004 пп. 2, 2а, 11; ADR-0007 п. 15; ADR-0008 пп. 1, 2;
the operation descriptions of api.openapi.yaml):
* the catalog policy of every plan, without `internal`;
* subscription labels: trial end, the right to ingest, `next_payment_at`,
  `auto_deletion_at` (the day-60 letter shifts it), `retention_reduces_at`;
* `Checkout`: URL only while `pending` (fake format), `error_code` only on
  `failed`, `expired` before the timer, the seven `createCheckout` situations
  in their documented order;
* plan change: kind, `effective_at`, retention, consequences, and that a
  refusal is one the situation allows (step-up only for upgrade and cancel);
* usage: window and plan, sums of `by_project`, the subscription block.
"""
from __future__ import annotations

import copy
import re
from datetime import datetime, timedelta, timezone
from functools import lru_cache
from typing import Callable

from .common import FIXTURES, NegativeCase, fail, load_json, parse_instant
from .dto_billing_usage import check_plan_policy, check_usage, catalog_plans
from .dto_common import check_request, check_typeids

BILLING_SCREEN = "4-04"
DTO_DIR = FIXTURES / "dto"
DAY = timedelta(days=1)
TRIAL_DAYS, PAST_DUE_DAYS, AUTO_DELETION_DAYS, LETTER_NOTICE_DAYS, RETENTION_GRACE_DAYS = 30, 14, 90, 30, 30
CHECKOUT_TTL = timedelta(hours=24)
FAKE_REF = re.compile(r"[A-Za-z0-9_-]{1,128}", re.ASCII)  # FakeProviderRef
MUTATIONS_PER_HOUR, PREVIEWS_PER_HOUR, RATE_WINDOW_SECONDS = 10, 30, 3600
NOT_MEMBER_MESSAGE = "Нет доступа к этой организации."
PAID_TERMS = {"kind": "paid", "aggregates": {"value": 25, "unit": "month"}, "raw": {"value": 13, "unit": "month"}}
UNPAID_TERMS = {"kind": "unpaid", "aggregates": {"value": 92, "unit": "day"}, "raw": {"value": 92, "unit": "day"}}

ROLE = {401: {"unauthorized"}, 403: {"not_member", "insufficient_role"}}
MUTATION_ERRORS = {**ROLE, 403: ROLE[403] | {"csrf_invalid"}, 400: {"invalid_payload"}, 413: {"payload_too_large"},
                   409: {"invalid_state", "organization_deleting"}, 422: {"validation_failed"}, 429: {"rate_limited"},
                   503: {"billing_restoring", "temporarily_unavailable"}}
# operation -> {status: component}; error codes per status. `previewPlanChange` has no billing_restoring.
RESPONSES = {
    "listPlans": ({200: "PlanList"}, {401: {"unauthorized"}}),
    "getUsage": ({200: "Usage"}, {**ROLE, 409: {"organization_deleting"}, 500: {"internal_error"},
                                  503: {"temporarily_unavailable"}}),
    "getSubscription": ({200: "Subscription"}, {**ROLE, 409: {"organization_deleting"}}),
    "getCheckout": ({200: "Checkout"}, {**ROLE, 404: {"not_found"}, 409: {"organization_deleting"}}),
    "createCheckout": ({201: "Checkout"}, MUTATION_ERRORS),
    "changePlan": ({202: "Subscription"}, {**MUTATION_ERRORS, 403: MUTATION_ERRORS[403] | {"reauth_required"}}),
    "previewPlanChange": ({200: "PlanChangePreview"},
                          {**ROLE, 404: {"not_found"}, 409: {"invalid_state", "organization_deleting"},
                           422: {"validation_failed"}, 429: {"rate_limited"}, 503: {"temporarily_unavailable"}}),
}
BODY_SCHEMAS = {"createCheckout": "CheckoutRequest", "changePlan": "PlanChangeRequest"}
CONTEXT_DEFAULTS = {"member": True, "role": "owner", "billing_write": False, "provider_available": True,
                    "mutations_last_hour": 0, "previews_last_hour": 0, "step_up": True, "live_pending": None}


def at(text: str | None) -> datetime | None:
    return None if text is None else parse_instant(text)


def iso(moment: datetime) -> str:
    return moment.astimezone(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def same_instant(left: str | None, right: datetime | None) -> bool:
    return at(left) == right


@lru_cache(maxsize=None)
def subscription_cases() -> dict[str, dict]:
    """getSubscription cases of subscription.json by id: the state a change or a preview starts from."""
    return {case["id"]: case for case in load_json(DTO_DIR / "subscription.json")["cases"]
            if case["operation"] == "getSubscription" and case["status"] == 200}


# --- subscription --------------------------------------------------------------

def expected_auto_deletion(sub: dict, warned: datetime | None) -> datetime | None:
    """ADR-0004 п. 2а: max(base + 90 d, letter + 30 d) when the day-60 letter of this cycle went out, else base + 90 d."""
    if sub["ingest_allowed"] or sub["unpaid_since"] is None:
        return None
    base = max(filter(None, (at(sub["unpaid_since"]), at(sub["data_kept_at"]))))
    if warned is not None and warned >= base:
        return max(base + AUTO_DELETION_DAYS * DAY, warned + LETTER_NOTICE_DAYS * DAY)
    return base + AUTO_DELETION_DAYS * DAY


def check_state_labels(where: str, sub: dict, now: datetime, context: dict) -> None:
    state, stops = sub["state"], at(sub["ingest_stops_at"])
    live = context.get("live_checkout")
    if state == "pending" and live and sub["plan_id"] != live["plan_id"]:
        fail(where, "pending from a live checkout shows the plan_id of that checkout")
    if state != "pending" and live:
        fail(where, "a live pending checkout makes the shown state pending")
    if state == "trialing" and (sub["plan_id"] != "trial" or stops != at(sub["trial_ends_at"]) or not now < stops):
        fail(where, "trialing: plan_id trial and ingestion until trial_ends_at")
    if state == "past_due" and stops != at(sub["past_due_since"]) + PAST_DUE_DAYS * DAY:
        fail(where, "past_due: ingest_stops_at = past_due_since + 14 d")
    if state == "active" and sub["cancel_at_period_end"] and stops != at(sub["current_period_end"]):
        fail(where, "active with cancel_at_period_end: ingest_stops_at = current_period_end")
    if state == "active" and not sub["cancel_at_period_end"] and stops is not None:
        fail(where, "active without cancel_at_period_end has no ingest_stops_at")
    if state == "internal" and (sub["plan_id"] != "internal" or stops or sub["unpaid_since"] or sub["trial_started_at"]):
        fail(where, "internal: plan internal, no trial, no stop and never unpaid_since")
    if state == "none" and sub["plan_id"] is not None:
        fail(where, "none has no plan_id")


def check_subscription(where: str, sub: dict, now: datetime, context: dict) -> None:
    started = at(sub["trial_started_at"])
    if at(sub["trial_ends_at"]) != (started + TRIAL_DAYS * DAY if started else None):
        fail(where, "trial_ends_at = trial_started_at + 30 d")
    stops = at(sub["ingest_stops_at"])
    allowed = sub["state"] == "internal" or (sub["state"] not in ("none", "canceled") and (stops is None or now < stops))
    if sub["state"] == "pending" and "live_checkout" not in context:
        allowed = stops is not None and now < stops  # a stored pending keeps the labels of the previous state
    if sub["ingest_allowed"] != allowed:
        fail(where, f"ingest_allowed must be {allowed} for {sub['state']} at {iso(now)}")
    check_state_labels(where, sub, now, context)
    paying = sub["state"] == "active" and not sub["cancel_at_period_end"]
    if sub["next_payment_at"] != (sub["current_period_end"] if paying else None):
        fail(where, "next_payment_at = current_period_end only for active without cancel_at_period_end (D-7b)")
    scheduled = sub["scheduled_plan_id"]
    if scheduled is not None and (not paying or scheduled == sub["plan_id"]):
        fail(where, "scheduled_plan_id only on an active, not cancelled subscription and unlike plan_id")
    expected = expected_auto_deletion(sub, at(context.get("autodelete_warned_at")))
    if at(sub["auto_deletion_at"]) != expected:
        fail(where, f"auto_deletion_at must be {expected and iso(expected)} (base + 90 d, the day-60 letter + 30 d)")
    reduces = sub["retention_reduces_at"]
    if reduces is not None and (sub["unpaid_since"] is None or at(reduces) != at(sub["unpaid_since"]) + RETENTION_GRACE_DAYS * DAY):
        fail(where, "retention_reduces_at = unpaid_since + 30 d")


# --- checkout ------------------------------------------------------------------

def check_checkout_body(where: str, checkout: dict, origin: str) -> None:
    pending = checkout["state"] == "pending"
    if pending != (checkout["url"] is not None):
        fail(where, "Checkout.url only while pending, null after the terminal state")
    if (checkout["state"] == "failed") != (checkout["error_code"] is not None):
        fail(where, "Checkout.error_code only on failed (closed list), null otherwise")
    url = checkout["url"]
    if url is not None:
        prefix = f"{origin}/checkout/"
        if not origin.startswith("https://") or not url.startswith(prefix) or not FAKE_REF.fullmatch(url[len(prefix):]):
            fail(where, "fake Checkout.url is <https origin of fake-provider>/checkout/<checkout_ref>")


def expected_checkout(context: dict, plan_id: str, now: datetime) -> tuple[int, str]:
    """createCheckout situations in the documented order (api.openapi.yaml, after authorization)."""
    if not context["member"]:
        return 403, "not_member"
    if context["role"] != "owner":
        return 403, "insufficient_role"
    if context["billing_write"]:
        return 503, "billing_restoring"
    # trial is self-serve as a sign-up, never as a purchase (4-04 S1 Q-trial).
    if plan_id not in catalog_plans(self_serve_only=True) or plan_id == "trial":
        return 422, "validation_failed"
    live = context["live_pending"]
    live = live if live and parse_instant(live["expires_at"]) > now else None
    if live and live["plan_id"] == plan_id:
        return 201, "same"
    if context.get("billing_state") in ("active", "past_due", "pending"):
        return 409, "invalid_state"
    if context["mutations_last_hour"] >= MUTATIONS_PER_HOUR:
        return 429, "rate_limited"
    if not context["provider_available"]:
        return 503, "temporarily_unavailable"
    return 201, "replace" if live else "new"


def check_create_checkout(where: str, case: dict, context: dict, now: datetime) -> None:
    status, outcome = expected_checkout(context, case["body"]["plan_id"], now)
    code = case["response"].get("code")  # None on 201: the outcome is then checked against the body below
    if case["status"] != status or (status != 201 and code != outcome):
        fail(where, f"createCheckout situation gives {status} {outcome}, the case has {case['status']} {code}")
        return
    if status != 201:
        return
    response, live = case["response"], context["live_pending"]
    if outcome == "same":
        if {key: live[key] for key in response} != response:
            fail(where, "the live pending checkout of the same plan is returned as is")
        return
    if response["state"] != "pending" or response["plan_id"] != case["body"]["plan_id"] or not same_instant(response["created_at"], now):
        fail(where, "a new checkout is pending, of the requested plan, created now")
    if live and response["id"] == live["id"]:
        fail(where, "a replaced or expired live checkout is not returned again")


def check_get_checkout(where: str, case: dict, context: dict, now: datetime) -> None:
    stored, response = context["stored"], case["response"]
    created, expires = at(response["created_at"]), at(stored["expires_at"])
    if expires > created + CHECKOUT_TTL or created > now:
        fail(where, "expires_at ≤ created_at + 24 h and created_at ≤ now")
    expected = "expired" if stored["state"] == "pending" and expires <= now else stored["state"]
    if response["state"] != expected:
        fail(where, f"getCheckout must be {expected}: a pending checkout past expires_at is expired before the timer")
    if case["request"]["checkout_id"] != response["id"]:
        fail(where, "getCheckout returns the requested checkout")


def check_checkout(where: str, case: dict, context: dict) -> None:
    now = parse_instant(case["request"]["now"])
    check_checkout_body(where, case["response"], context["fake_provider_origin"])
    if case["operation"] == "createCheckout":
        check_create_checkout(where, case, context, now)
    else:
        check_get_checkout(where, case, context, now)


# --- plan change ---------------------------------------------------------------

def change_situation(sub: dict, target: str, now: datetime) -> tuple[str | None, set[str]]:
    """(kind, refusals) of changePlan/previewPlanChange for `target` from the subscription `sub`."""
    catalog = catalog_plans(self_serve_only=True)
    # trial is self-serve as a sign-up, never as a change (4-04 S1 Q-trial), like createCheckout.
    if target not in ("cancel", "resume") and (target not in catalog or target == "trial"):
        return None, {"validation_failed"}
    if sub["state"] not in ("active", "past_due"):
        return None, {"invalid_state"}
    if target == "cancel":
        return "cancel", set()
    if target == "resume":
        live_period = sub["current_period_end"] is not None and now < parse_instant(sub["current_period_end"])
        return ("resume", set()) if sub["cancel_at_period_end"] and live_period else (None, {"invalid_state"})
    if sub["state"] == "past_due" or sub["cancel_at_period_end"]:
        return None, {"invalid_state"}
    if target == sub["plan_id"]:
        return ("resume", set()) if sub["scheduled_plan_id"] else (None, {"invalid_state"})
    raised = catalog[target]["included_events"] > catalog[sub["plan_id"]]["included_events"]
    return ("upgrade" if raised else "downgrade"), set()


def applicable_refusals(case: dict, context: dict, kind: str | None, refusals: set[str]) -> set[str]:
    found = set(refusals)
    if not context["member"]:
        found.add("not_member")
    if context["role"] != "owner":
        found.add("insufficient_role")
    if not context["provider_available"]:
        found.add("temporarily_unavailable")
    if case["operation"] == "changePlan":
        if context["billing_write"]:
            found.add("billing_restoring")
        if context["mutations_last_hour"] >= MUTATIONS_PER_HOUR:
            found.add("rate_limited")
        if kind in ("upgrade", "cancel") and not context["step_up"]:
            found.add("reauth_required")
    elif context["previews_last_hour"] >= PREVIEWS_PER_HOUR:
        found.add("rate_limited")
    return found


def next_month(now: datetime) -> datetime:
    return datetime(now.year + now.month // 12, now.month % 12 + 1, 1, tzinfo=timezone.utc)


def check_preview(where: str, preview: dict, sub: dict, kind: str, target: str, now: datetime) -> None:
    if preview["plan_id"] != target or preview["kind"] != kind:
        fail(where, f"preview of {target} is kind {kind} and echoes plan_id")
    effective = {"upgrade": now, "resume": now, "downgrade": next_month(now),
                 "cancel": at(sub["current_period_end"])}[kind]
    if at(preview["effective_at"]) != effective:
        fail(where, f"{kind}: effective_at must be {iso(effective)}")
    after, changes_at = (UNPAID_TERMS, at(sub["current_period_end"]) + RETENTION_GRACE_DAYS * DAY) if kind == "cancel" else (PAID_TERMS, None)
    if preview["retention"] != {"current": PAID_TERMS, "after": after, "changes_at": changes_at and iso(changes_at)}:
        fail(where, f"{kind}: retention current paid, after {after['kind']}, changes_at {changes_at and iso(changes_at)}")
    needed = {"upgrade": {"stop_point_raised_now"}, "downgrade": {"stop_point_lowered_next_window"},
              "cancel": {"access_ends_at_period_end", "retention_reduced"}, "resume": set()}[kind]
    consequences = set(preview["consequences"])
    if not needed <= consequences or (kind == "resume" and consequences) or len(consequences) != len(preview["consequences"]):
        fail(where, f"{kind}: consequences must include {sorted(needed)} once each (resume: none)")


def check_plan_change(where: str, case: dict, context: dict) -> None:
    sub = subscription_cases().get(context.get("subscription"), {}).get("response")
    if sub is None:
        fail(where, "context.subscription must name a getSubscription case of subscription.json")
        return
    now = parse_instant(case["request"]["now"])
    target = case["body"]["plan_id"] if case["operation"] == "changePlan" else case["request"]["plan_id"]
    kind, refusals = change_situation(sub, target, now)
    allowed = applicable_refusals(case, context, kind, refusals)
    code = case["response"].get("code") if case["status"] >= 400 else None
    if code is None and allowed:
        # A refused change has no kind: its body is not checked further.
        fail(where, f"{target} from {context['subscription']} is refused ({sorted(allowed)}), not {case['status']}")
        return
    if code is not None:
        if code not in allowed:
            fail(where, f"{code} is not applicable to {target} from {context['subscription']} (applicable: {sorted(allowed)})")
        return
    if case["operation"] == "previewPlanChange":
        check_preview(where, case["response"], sub, kind, target, now)
        return
    # 202 answers with the current subscription; only cancelling a scheduled downgrade changes it at once.
    expected = {**sub, "scheduled_plan_id": None} if kind == "resume" and target == sub["plan_id"] else sub
    if kind == "downgrade" and target != sub["scheduled_plan_id"]:
        fail(where, "a new downgrade has no fixed 202 body in the contract; fixtures cover the repeated one only")
    elif kind == "resume" and target == "resume":
        fail(where, "resume has no fixed 202 body in the contract")
    elif case["response"] != expected:
        fail(where, "changePlan 202 returns the current subscription (scheduled_plan_id null after keeping the plan)")


# --- errors and headers --------------------------------------------------------

def check_retry_after(where: str, case: dict, context: dict, now: datetime) -> None:
    retry = case.get("headers", {}).get("Retry-After")
    code = case["response"].get("code")
    if case["status"] in (429, 503) and not (isinstance(retry, str) and retry.isdigit()):
        fail(where, f"{case['status']} {code} needs an integer Retry-After header")
        return
    if case["status"] == 503 and not 1 <= int(retry) <= 300:
        fail(where, "503 Retry-After is 1…300 s")
    if case["status"] == 429:
        if case["response"].get("scope") != "organization" or not 1 <= int(retry) <= RATE_WINDOW_SECONDS:
            fail(where, "billing rate_limited: scope organization, Retry-After 1…3600 s")
        oldest = at(context.get("oldest_mutation_at"))
        if oldest is not None and int(retry) != RATE_WINDOW_SECONDS - int((now - oldest).total_seconds()):
            fail(where, "billing rate_limited: Retry-After is the time until the oldest mutation leaves the hour")


def check_error(where: str, case: dict, context: dict) -> None:
    error, operation, status = case["response"], case["operation"], case["status"]
    if error["code"] not in RESPONSES[operation][1].get(status, set()):
        fail(where, f"{operation} does not document {status} {error['code']}")
        return
    now = parse_instant(case["request"]["now"])
    check_retry_after(where, case, context, now)
    details = error.get("details")
    if error["code"] == "not_member" and (details or error["message"] != NOT_MEMBER_MESSAGE):
        fail(where, "not_member: the contract message and no details")
    if error["code"] == "insufficient_role" and details != {"required_role": "owner"}:
        fail(where, "insufficient_role: details.required_role owner (x-required-role of billing)")
    if error["code"] == "validation_failed":
        path = "query.plan_id" if operation == "previewPlanChange" else "/plan_id"
        if details != {"fields": [{"path": path, "code": "not_allowed"}]}:
            fail(where, f"plan outside the self-serve catalog: validation_failed {path} not_allowed")
    if operation == "createCheckout":
        check_create_checkout(where, case, context, now)
    elif operation in ("changePlan", "previewPlanChange"):
        check_plan_change(where, case, context)


# --- documents -----------------------------------------------------------------

def check_body(where: str, case: dict, schemas) -> None:
    expected = BODY_SCHEMAS.get(case["operation"])
    if (expected is None) != ("body" not in case):
        fail(where, f"{case['operation']} {'takes' if expected else 'takes no'} request body")
    elif expected and schemas is not None:
        for error in schemas.openapi(expected)(case["body"]):
            fail(where, f"body: {error}")


def declared_statuses(schemas, operation: str) -> set[int] | None:
    if schemas is None:
        return None
    for item in schemas.document["paths"].values():
        for method in item.values():
            if isinstance(method, dict) and method.get("operationId") == operation:
                return {int(status) for status in method["responses"]}
    return set()


def check_response(where: str, case: dict, context: dict) -> None:
    operation, response = case["operation"], case["response"]
    if case["status"] >= 400:
        check_error(where, case, context)
    elif operation == "listPlans":
        check_plan_policy(where, response["items"])
    elif operation == "getUsage":
        check_usage(where, response, parse_instant(case["request"]["now"]))
    elif operation == "getSubscription":
        check_subscription(where, response, parse_instant(case["request"]["now"]), context)
    elif operation in ("getCheckout", "createCheckout"):
        check_checkout(where, case, context)
    else:
        check_plan_change(where, case, context)


def check_billing_doc(where: str, doc: dict, schemas) -> None:
    seen: set[str] = set()
    for case in doc["cases"]:
        here = f"{where}#{case.get('id')}"
        if case.get("id") in seen or not case.get("title"):
            fail(here, "case id must be unique and the case needs a title")
        seen = seen | {case.get("id")}
        operation, status = case.get("operation"), case.get("status")
        if operation not in RESPONSES:
            fail(here, f"unknown billing operation {operation}")
            continue
        schema = RESPONSES[operation][0].get(status, "Error" if isinstance(status, int) and status >= 400 else None)
        declared = declared_statuses(schemas, operation)
        if schema is None or (declared is not None and status not in declared):
            fail(here, f"{operation} does not document status {status}")
            continue
        schema_errors = schemas.openapi(schema)(case["response"]) if schemas else []
        for error in schema_errors:
            fail(here, error)
        check_typeids(here, case["response"])
        check_request(here, case, schemas)
        check_body(here, case, schemas)
        if not schema_errors:
            check_response(here, case, {**CONTEXT_DEFAULTS, **doc.get("context", {}), **case.get("context", {})})


# --- self-test -----------------------------------------------------------------

def _mutated(file_name: str, case_id: str, mutate: Callable[[dict], None]) -> Callable[[object], None]:
    def run(schemas) -> None:
        doc = copy.deepcopy(load_json(DTO_DIR / file_name))
        mutate(next(case for case in doc["cases"] if case["id"] == case_id))
        check_billing_doc(f"selftest:dto/{file_name}", doc, schemas)
    return run


def _set(*path, value) -> Callable[[dict], None]:
    def mutate(case: dict) -> None:
        node = case
        for key in path[:-1]:
            node = node[key]
        node[path[-1]] = value
    return mutate


def _url_after_terminal(case: dict) -> None:
    case["response"]["url"] = "https://fake-provider.metrilark.localhost/checkout/fcs_after_completion"


def _error_code_on_pending(case: dict) -> None:
    case["response"]["error_code"] = "provider_error"


def _internal_in_catalog(case: dict) -> None:
    case["response"]["items"].append({**case["response"]["items"][1], "id": "internal", "name": "internal"})


def _late_letter_ignored(case: dict) -> None:
    case["response"]["auto_deletion_at"] = "2026-12-19T00:00:00Z"


def _reauth_for_keeping_plan(case: dict) -> None:
    case["status"], case["response"] = 403, {"code": "reauth_required", "message": "Request could not be completed"}


def _counts_not_summed(case: dict) -> None:
    case["response"]["counts"]["billable"] += 1


def _downgrade_to_trial(case: dict) -> None:
    case["request"]["plan_id"] = case["response"]["plan_id"] = "trial"


def negative_cases() -> list[NegativeCase]:
    return [
        NegativeCase("billing: Checkout.url after the terminal state",
                     _mutated("checkout.json", "checkout-completed", _url_after_terminal), expect="url only while pending"),
        NegativeCase("billing: error_code on a pending checkout",
                     _mutated("checkout.json", "checkout-pending", _error_code_on_pending), expect="error_code only on failed"),
        NegativeCase("billing: pending past expires_at returned as pending",
                     _mutated("checkout.json", "checkout-expired-before-timer", _set("response", "state", value="pending")),
                     expect="getCheckout must be expired"),
        NegativeCase("billing: live pending of the same plan replaced by a new checkout",
                     _mutated("checkout.json", "create-same-plan-live", _set("response", "id", value="chk_01jfdc0000e00800000000c0c3")),
                     expect="returned as is"),
        NegativeCase("billing: validation before the billing_write pause",
                     _mutated("checkout.json", "create-billing-restoring", _set("context", "billing_write", value=False)),
                     expect="createCheckout situation gives 422"),
        NegativeCase("billing: trial bought through a checkout",
                     _mutated("checkout.json", "create-new", _set("body", "plan_id", value="trial")),
                     expect="createCheckout situation gives 422"),
        NegativeCase("billing: a stored active subscription gets a new checkout",
                     _mutated("checkout.json", "create-new", _set("context", value={"billing_state": "active"})),
                     expect="createCheckout situation gives 409"),
        NegativeCase("billing: internal plan in the catalog",
                     _mutated("plans.json", "plans-catalog", _internal_in_catalog), expect="internal"),
        NegativeCase("billing: paid stop point at 100 %",
                     _mutated("plans.json", "plans-catalog", _set("response", "items", 2, "stop_point_events", value=1_000_000)),
                     expect="stop_point_events"),
        NegativeCase("billing: a late day-60 letter does not shift auto-deletion",
                     _mutated("subscription.json", "sub-canceled", _late_letter_ignored), expect="auto_deletion_at"),
        NegativeCase("billing: next payment while cancelling at period end",
                     _mutated("subscription.json", "sub-active-cancel-at-period-end",
                              _set("response", "next_payment_at", value="2027-01-05T00:00:00Z")), expect="next_payment_at"),
        NegativeCase("billing: pending from a live checkout keeps the trial plan",
                     _mutated("subscription.json", "sub-pending-live-checkout", _set("response", "plan_id", value="trial")),
                     expect="plan_id of that checkout"),
        NegativeCase("billing: a plan change to trial",
                     _mutated("plan-change-preview.json", "preview-downgrade", _downgrade_to_trial),
                     expect="is refused (['validation_failed'])"),
        NegativeCase("billing: step-up demanded for keeping the current plan",
                     _mutated("subscription.json", "change-keep-current-plan", _reauth_for_keeping_plan),
                     expect="reauth_required is not applicable"),
        NegativeCase("billing: preview answers billing_restoring",
                     _mutated("plan-change-preview.json", "preview-provider-unavailable",
                              _set("response", "code", value="billing_restoring")), expect="does not document 503 billing_restoring"),
        NegativeCase("billing: downgrade effective now",
                     _mutated("plan-change-preview.json", "preview-downgrade",
                              _set("response", "effective_at", value="2026-12-15T10:00:00Z")), expect="effective_at"),
        NegativeCase("billing: cancel retention without the 30-day grace",
                     _mutated("plan-change-preview.json", "preview-cancel",
                              _set("response", "retention", "changes_at", value="2027-01-05T00:00:00Z")), expect="retention"),
        NegativeCase("billing: usage counts are not the sum of by_project",
                     _mutated("usage.json", "usage-paid", _counts_not_summed), expect="sum of by_project"),
        NegativeCase("billing: credits without a window",
                     _mutated("usage.json", "usage-no-window", _set("response", "credits", value=1000)), expect="credits 0"),
        NegativeCase("billing: rate_limited Retry-After beyond the hour",
                     _mutated("subscription.json", "change-rate-limited", _set("headers", "Retry-After", value="7200")),
                     expect="Retry-After 1…3600"),
        NegativeCase("billing: insufficient_role without required_role",
                     _mutated("checkout.json", "create-insufficient-role", _set("response", "details", value={})),
                     expect="required_role owner"),
    ]
