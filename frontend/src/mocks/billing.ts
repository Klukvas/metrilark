import type { components } from "@/lib/api/schema.gen";
import { MOCK_PROVIDER_ORIGIN } from "@/lib/billing/provider-origins";
import { z } from "@/lib/validation";

import { billingCase, planCatalog, previewOf, subscriptionOf, usageOf } from "../../fixtures/dto/billing";
import { withRoleOverride } from "./roles";
import { cookie, failure, mockId, readState, response, writeState, type MockBilling, type MockCheckout, type MockState } from "./state";

/**
 * Billing routes of the mock build (4-05 S2), on the 4-04 DTO cases:
 * - `mlk_billing_seed=<getSubscription case id>` — the subscription an
 *   organization starts from (default `sub-trialing`); a live checkout in the
 *   case's context comes with it. Changing the seed resets that organization;
 * - `mlk_billing_case=<id>[,<id>…]` — each case answers its operation exactly
 *   as in the fixture (states, 403, 409, 422, 429, 503 with `Retry-After`);
 * - `mlk_checkout_outcome=payment_failed|provider_error|expired` — a polled
 *   checkout settles so instead of `completed`, and the subscription is back
 *   in its state before the checkout (QA 4-05 M2);
 * - otherwise the mock follows the 4-04 rules the screens depend on:
 *   `Idempotency-Key` replays, one live `pending` checkout per organization
 *   (the same plan returns it, another plan expires it), `getCheckout`
 *   settles a checkout on the second poll, `changePlan` asks for the
 *   password on an upgrade and a cancel, and usage follows the state.
 * The clock is `Date.now()`, which Playwright's clock controls.
 */

type Schemas = components["schemas"];
type Subscription = Schemas["Subscription"];

export const BILLING_SEED_COOKIE = "mlk_billing_seed";
export const BILLING_CASE_COOKIE = "mlk_billing_case";
export const CHECKOUT_OUTCOME_COOKIE = "mlk_checkout_outcome";
const DEFAULT_SEED = "sub-trialing";
const QUOTA_STOPPED_COOKIE = "mlk_quota_stopped";
/** `getCheckout` answers `pending` this many times, then settles — the webhook «arrived». */
export const CONFIRM_AFTER_POLLS = 2;

const ROUTE = /^\/v1\/orgs\/([^/]+)\/(usage|keep-data|subscription|subscription\/checkout|subscription\/checkouts\/([^/]+)|subscription\/change-preview|subscription\/change)$/;
const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[1-8][0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/i;
const PLAN_REQUEST = z.object({ plan_id: z.string().min(1) }).strict();

const USAGE_BY_STATE: Readonly<Record<Schemas["SubscriptionState"], string>> = {
  none: "usage-no-window", trialing: "usage-trial", pending: "usage-pending-checkout", active: "usage-paid",
  past_due: "usage-past-due", canceled: "usage-canceled", internal: "usage-internal",
};

/** Usage follows the state; a live checkout over stopped intake (`sub-pending-stored`) keeps what the subscription says about intake. */
function usageFollowing(subscription: Schemas["Subscription"]): Schemas["Usage"] {
  const usage = usageOf(USAGE_BY_STATE[subscription.state]);
  const withIntake = subscription.state !== "pending" || subscription.ingest_allowed
    ? usage
    : { ...usage, subscription: { ...usage.subscription, ingest_allowed: false } };
  // `mlk_quota_stopped=1`: the plan's volume is used up whatever the state says.
  return cookie(QUOTA_STOPPED_COOKIE) === "1" ? { ...withIntake, stop_state: { ...withIntake.stop_state, stopped: true } } : withIntake;
}

const iso = () => new Date(Date.now()).toISOString();
const answer = (id: string): Response => {
  const item = billingCase(id);
  return response(item.status, item.response, item.headers);
};

function chosenCase(operation: string): Response | null {
  const ids = decodeURIComponent(cookie(BILLING_CASE_COOKIE) ?? "").split(",").filter((id) => id !== "");
  const id = ids.find((candidate) => billingCase(candidate).operation === operation);
  return id === undefined ? null : answer(id);
}

function seeded(seed: string): MockBilling {
  const live = billingCase(seed).context.live_checkout as { readonly id: string; readonly plan_id: string } | undefined;
  const checkouts: MockCheckout[] = live === undefined ? [] : [{
    id: live.id, plan_id: live.plan_id, state: "pending", url: `${MOCK_PROVIDER_ORIGIN}/checkout/fcs_${live.id.slice(4)}`,
    created_at: iso(), error_code: null, polls: 0,
  }];
  const subscription = subscriptionOf(seed);
  // A seeded live checkout was paid from the trial its fixture carries.
  const former: Subscription | undefined = live === undefined ? undefined : { ...subscription, state: "trialing", plan_id: "trial" };
  return { seed, subscription, checkouts, payments: {}, ...(former === undefined ? {} : { former }) };
}

type Settled = Pick<MockCheckout, "state" | "error_code">;

/** How a polled checkout settles: `completed`, or the outcome `mlk_checkout_outcome` chose. */
function settledOutcome(): Settled {
  switch (cookie(CHECKOUT_OUTCOME_COOKIE)) {
    case "payment_failed": return { state: "failed", error_code: "payment_failed" };
    case "provider_error": return { state: "failed", error_code: "provider_error" };
    case "expired": return { state: "expired", error_code: null };
    default: return { state: "completed", error_code: null };
  }
}

function billingOf(state: MockState, organizationId: string): MockBilling {
  const seed = decodeURIComponent(cookie(BILLING_SEED_COOKIE) ?? DEFAULT_SEED);
  const current = state.billing[organizationId];
  return current?.seed === seed ? current : seeded(seed);
}

function save(state: MockState, organizationId: string, billing: MockBilling): void {
  writeState({ ...state, billing: { ...state.billing, [organizationId]: billing } });
}

/** «Сохранить данные» through the cancel of a scheduled automatic deletion (`DELETE …/deletion`, ADR-0004 п. 2а). */
export function withDataKept(state: MockState, organizationId: string): MockState {
  const billing = billingOf(state, organizationId);
  return { ...state, billing: { ...state.billing, [organizationId]: { ...billing, subscription: { ...billing.subscription, data_kept_at: iso() } } } };
}

const livePending = (billing: MockBilling) => billing.checkouts.find((item) => item.state === "pending");
const publicCheckout = (checkout: MockCheckout): Schemas["Checkout"] => ({
  id: checkout.id, state: checkout.state, url: checkout.url ?? null, plan_id: checkout.plan_id, created_at: checkout.created_at, error_code: checkout.error_code ?? null,
});
const selfServePlan = (planId: string) => planCatalog.items.find((plan) => plan.id === planId && plan.self_serve && plan.id !== "trial");

type ChangeKind = Schemas["PlanChangePreview"]["kind"] | "keep";

/** What `planId` would do to this subscription, or the fixture case that refuses it. */
function changeOf(subscription: Subscription, planId: string): { readonly kind: ChangeKind } | { readonly refusal: "invalid_state" | "not_allowed" } {
  if (subscription.state === "past_due") return planId === "cancel" ? { kind: "cancel" } : { refusal: "invalid_state" };
  if (subscription.state !== "active") return { refusal: "invalid_state" };
  if (planId === "cancel") return { kind: "cancel" };
  if (planId === "resume") return subscription.cancel_at_period_end ? { kind: "resume" } : { refusal: "invalid_state" };
  if (planId === subscription.plan_id) {
    if (subscription.scheduled_plan_id !== null && subscription.scheduled_plan_id !== undefined) return { kind: "keep" };
    return subscription.cancel_at_period_end ? { kind: "resume" } : { refusal: "invalid_state" };
  }
  const target = selfServePlan(planId);
  const current = planCatalog.items.find((plan) => plan.id === subscription.plan_id);
  if (target === undefined || current === undefined) return { refusal: "not_allowed" };
  return { kind: target.included_events > current.included_events ? "upgrade" : "downgrade" };
}

function applied(subscription: Subscription, kind: ChangeKind, planId: string): Subscription {
  switch (kind) {
    case "upgrade": return { ...subscription, plan_id: planId, scheduled_plan_id: null };
    case "downgrade": return { ...subscription, scheduled_plan_id: planId };
    case "cancel": return { ...subscription, cancel_at_period_end: true, next_payment_at: null };
    case "resume": case "keep": return { ...subscription, cancel_at_period_end: false, scheduled_plan_id: null, next_payment_at: subscription.current_period_end ?? null };
  }
}

function preview(subscription: Subscription, planId: string): Response {
  const change = changeOf(subscription, planId);
  if ("refusal" in change) return answer(change.refusal === "invalid_state" ? "preview-invalid-state" : "preview-not-allowed");
  const id = change.kind === "keep" ? "preview-keep-current-plan" : `preview-${change.kind}`;
  return response(200, { ...previewOf(id), plan_id: planId } satisfies Schemas["PlanChangePreview"]);
}

/** The `Idempotency-Key` header: a refusal, or a replay of the first answer to it. */
function paymentReplay(request: Request, billing: MockBilling, body: unknown): { readonly key: string } | { readonly answer: Response } {
  const key = request.headers.get("Idempotency-Key");
  const field = (code: string) => failure(422, "validation_failed", { fields: [{ path: "header.Idempotency-Key", code }] });
  if (key === null) return { answer: field("required") };
  if (!UUID.test(key)) return { answer: field("invalid_format") };
  const first = billing.payments[key];
  if (first === undefined) return { key };
  return { answer: first.body === JSON.stringify(body) ? response(first.status, first.response) : field("reused") };
}

const remember = (billing: MockBilling, key: string, body: unknown, status: number, result: unknown): MockBilling =>
  ({ ...billing, payments: { ...billing.payments, [key]: { body: JSON.stringify(body), status, response: result } } });

function createCheckout(state: MockState, organizationId: string, billing: MockBilling, request: Request, body: unknown): Response {
  const replay = paymentReplay(request, billing, body);
  if ("answer" in replay) return replay.answer;
  const parsed = PLAN_REQUEST.safeParse(body);
  if (!parsed.success || selfServePlan(parsed.data.plan_id) === undefined) return answer("create-not-allowed");
  const planId = parsed.data.plan_id;
  const live = livePending(billing);
  if (live?.plan_id === planId) return response(201, publicCheckout(live));
  if (["active", "past_due"].includes(billing.subscription.state) || (billing.subscription.state === "pending" && live === undefined)) return answer("create-invalid-state");
  const sequence = state.sequence + 1;
  const created: MockCheckout = {
    id: mockId("chk", sequence), plan_id: planId, state: "pending", url: `${MOCK_PROVIDER_ORIGIN}/checkout/fcs_${sequence}`,
    created_at: iso(), error_code: null, polls: 0,
  };
  const checkouts = [...billing.checkouts.map((item) => (item.state === "pending" ? { ...item, state: "expired" as const, url: null } : item)), created];
  const former = billing.subscription.state === "pending" ? billing.former : billing.subscription;
  const next = remember({ ...billing, checkouts, subscription: { ...billing.subscription, state: "pending", plan_id: planId }, ...(former === undefined ? {} : { former }) }, replay.key, body, 201, publicCheckout(created));
  writeState({ ...state, sequence, billing: { ...state.billing, [organizationId]: next } });
  return response(201, publicCheckout(created));
}

/** Completed starts the plan; failed or expired ends the derived `pending` (`createCheckout`). */
function subscriptionAfter(billing: MockBilling, checkout: MockCheckout): Subscription {
  if (checkout.state === "completed") return { ...subscriptionOf("sub-active"), plan_id: checkout.plan_id };
  if (checkout.state === "pending") return billing.subscription;
  return billing.former ?? billing.subscription;
}

function readCheckout(state: MockState, organizationId: string, billing: MockBilling, checkoutId: string): Response {
  const found = billing.checkouts.find((item) => item.id === checkoutId);
  if (found === undefined) return answer("checkout-not-found");
  if (found.state !== "pending") return response(200, publicCheckout(found));
  const polled: MockCheckout = found.polls + 1 >= CONFIRM_AFTER_POLLS ? { ...found, ...settledOutcome(), url: null, polls: found.polls + 1 } : { ...found, polls: found.polls + 1 };
  const subscription = subscriptionAfter(billing, polled);
  save(state, organizationId, { ...billing, subscription, checkouts: billing.checkouts.map((item) => (item.id === checkoutId ? polled : item)) });
  return response(200, publicCheckout(polled));
}

function changePlan(state: MockState, organizationId: string, billing: MockBilling, request: Request, body: unknown): Response {
  const replay = paymentReplay(request, billing, body);
  if ("answer" in replay) return replay.answer;
  const parsed = PLAN_REQUEST.safeParse(body);
  if (!parsed.success) return answer("change-not-allowed");
  const change = changeOf(billing.subscription, parsed.data.plan_id);
  if ("refusal" in change) return answer(change.refusal === "invalid_state" ? "change-invalid-state-no-subscription" : "change-not-allowed");
  if (change.kind === "upgrade" && !state.reauthenticated) return answer("change-upgrade-reauth-required");
  if (change.kind === "cancel" && !state.reauthenticated) return answer("change-cancel-reauth-required");
  const subscription = applied(billing.subscription, change.kind, parsed.data.plan_id);
  // An upgrade answers with the subscription as it was: the plan changes when the provider confirms (D-14).
  const result = change.kind === "upgrade" ? billing.subscription : subscription;
  save(state, organizationId, remember({ ...billing, subscription }, replay.key, body, 202, result));
  return response(202, result);
}

const OPERATIONS: readonly { readonly method: string; readonly rest: RegExp; readonly operation: string }[] = [
  { method: "GET", rest: /^usage$/, operation: "getUsage" },
  { method: "POST", rest: /^keep-data$/, operation: "keepOrganizationData" },
  { method: "GET", rest: /^subscription$/, operation: "getSubscription" },
  { method: "POST", rest: /^subscription\/checkout$/, operation: "createCheckout" },
  { method: "GET", rest: /^subscription\/checkouts\/[^/]+$/, operation: "getCheckout" },
  { method: "GET", rest: /^subscription\/change-preview$/, operation: "previewPlanChange" },
  { method: "POST", rest: /^subscription\/change$/, operation: "changePlan" },
];

export function handleBilling(request: Request, path: string, body: unknown): Response | null {
  if (path === "/v1/plans" && request.method === "GET") return chosenCase("listPlans") ?? response(200, planCatalog);
  const match = ROUTE.exec(path);
  if (match === null) return null;
  const [, organizationId = "", rest = "", checkoutId = ""] = match;
  const operation = OPERATIONS.find((item) => item.method === request.method && item.rest.test(rest))?.operation;
  if (operation === undefined) return failure(405, "method_not_allowed");
  const state = readState();
  const organization = withRoleOverride(state.session.organizations).find((item) => item.id === organizationId);
  if (organization === undefined) return failure(403, "not_member");
  const fixed = chosenCase(operation);
  if (fixed !== null) return fixed;
  if (operation !== "getUsage" && organization.role !== "owner") return failure(403, "insufficient_role", { required_role: "owner" });
  const billing = billingOf(state, organizationId);
  switch (operation) {
    case "getUsage": return response(200, usageFollowing(billing.subscription));
    case "getSubscription": return response(200, billing.subscription);
    case "keepOrganizationData": {
      if (organization.lifecycle_state !== "active") return failure(409, "organization_deleting");
      const subscription = { ...billing.subscription, data_kept_at: iso() };
      save(state, organizationId, { ...billing, subscription });
      return response(200, subscription);
    }
    case "createCheckout": return createCheckout(state, organizationId, billing, request, body);
    case "getCheckout": return readCheckout(state, organizationId, billing, checkoutId);
    case "previewPlanChange": return preview(billing.subscription, new URL(request.url).searchParams.get("plan_id") ?? "");
    default: return changePlan(state, organizationId, billing, request, body);
  }
}
