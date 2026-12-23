import { describe, expect, it } from "vitest";

import { unwrap } from "@/lib/api/client";
import { ApiError } from "@/lib/api/errors";
import { classifyBlockFailure, classifyReportFailure, type ReportFailure } from "@/lib/reports/report-failure";
import { StaleEpochError } from "@/lib/query/epoch";

import { allErrorCases, comparisonServerError, errors, futureComparisonError, type ErrorCase } from "../../fixtures/dto/errors";
import { partial_error } from "../../fixtures/dto/partial-error";

const RECEIVED_AT = Date.parse("2026-11-11T10:00:00Z");
const ONLINE = { receivedAt: RECEIVED_AT, isOnline: true };

/** The same path as a real answer: openapi-fetch result → `unwrap` → ApiError. */
function apiErrorOf(status: number, body: unknown, headers: Readonly<Record<string, string>> = {}): ApiError {
  try {
    unwrap({ error: body, response: new Response(null, { status, headers }) });
  } catch (error) {
    if (error instanceof ApiError) return error;
    throw error;
  }
  throw new Error(`status ${status} did not fail`);
}

function classifyCase(item: ErrorCase): ReportFailure {
  return classifyReportFailure(apiErrorOf(item.status, item.response, item.headers), ONLINE);
}

const EXPECTED: Readonly<Record<string, ReportFailure>> = {
  "err-range-too-large": { kind: "period_unavailable", code: "range_too_large", allowedPeriod: { from: "2026-10-08", to: "2026-11-10", max_days: 34 } },
  "err-filter-not-allowed": { kind: "filter_not_allowed", filterIndex: 0 },
  "err-rate-limited-org": { kind: "queued", retryAt: RECEIVED_AT + 5_000 },
  "err-not-member": { kind: "access_lost", isHandledByShell: true },
  "err-raw-not-retained": { kind: "period_unavailable", code: "raw_not_retained", allowedPeriod: { from: "2025-11-15", to: "2025-11-30", max_days: 16 } },
  "err-raw-not-retained-whole-period": { kind: "period_unavailable", code: "raw_not_retained", allowedPeriod: null },
  "err-history-not-retained": { kind: "period_unavailable", code: "history_not_retained", allowedPeriod: { from: "2025-11-15", to: "2025-11-30", max_days: 16 } },
  // A field rule of another screen is not a report state: generic error.
  "err-primary-goal-server": { kind: "unknown" },
  "err-insufficient-role-primary-goal": { kind: "forbidden", requiredRole: "admin" },
  "err-internal-error": { kind: "server_error" },
  "err-temporarily-unavailable": { kind: "unavailable", retryAt: RECEIVED_AT + 2_000 },
  "err-reports-restoring": { kind: "restoring", retryAt: RECEIVED_AT + 30_000 },
  "err-range-estimate-unavailable": { kind: "unavailable", retryAt: RECEIVED_AT + 5_000 },
  "err-project-deleting": { kind: "deleting", entity: "project", needsEntityReread: true },
  "err-organization-deleting": { kind: "deleting", entity: "organization", needsEntityReread: true },
  "err-period-in-future": { kind: "period_in_future" },
  "err-history-not-retained-whole-period": { kind: "period_unavailable", code: "history_not_retained", allowedPeriod: null },
  "err-raw-not-retained-overview-filters": { kind: "period_unavailable", code: "raw_not_retained", allowedPeriod: { from: "2026-08-13", to: "2026-11-10", max_days: 90 } },
  "err-range-too-large-timeseries-hour": { kind: "period_unavailable", code: "range_too_large", allowedPeriod: { from: "2026-10-28", to: "2026-11-10", max_days: 14 } },
  // 4-02/4-03 S0: refusals of the new screens; a write refusal is not a report state (generic error).
  "err-portfolio-period-in-future": { kind: "period_in_future" },
  "err-portfolio-filter-not-allowed": { kind: "unknown" },
  "err-portfolio-unavailable": { kind: "unavailable", retryAt: RECEIVED_AT + 1_000 },
  "err-goals-report-queued": { kind: "queued", retryAt: RECEIVED_AT + 5_000 },
  "err-funnel-report-restoring": { kind: "restoring", retryAt: RECEIVED_AT + 1_000 },
  "err-report-goal-not-found": { kind: "not_found" },
  "err-create-goal-exists": { kind: "unknown" },
  "err-create-goal-limit": { kind: "unknown" },
  "err-create-funnel-server-step": { kind: "unknown" },
  "err-create-funnel-limit": { kind: "unknown" },
  "err-goal-insufficient-role": { kind: "forbidden", requiredRole: "admin" },
  "err-settings-version-conflict": { kind: "unknown" },
  "err-settings-precondition-required": { kind: "unknown" },
  "err-settings-domain-public-suffix": { kind: "unknown" },
  "err-update-project-timezone-restoring": { kind: "restoring", retryAt: RECEIVED_AT + 1_000 },
  "err-diagnostics-restoring": { kind: "restoring", retryAt: RECEIVED_AT + 1_000 },
  "err-diagnostics-unavailable": { kind: "unavailable", retryAt: RECEIVED_AT + 1_000 },
  "err-diagnostics-project-deleting": { kind: "deleting", entity: "project", needsEntityReread: true },
  "err-diagnostics-not-member": { kind: "access_lost", isHandledByShell: true },
  "err-diag-token-rate-limited": { kind: "rate_limited", retryAt: RECEIVED_AT + 1_800_000 },
  "err-diag-token-restoring": { kind: "restoring", retryAt: RECEIVED_AT + 1_000 },
  "err-diag-token-insufficient-role": { kind: "forbidden", requiredRole: "admin" },
  "err-diag-token-project-deleting": { kind: "deleting", entity: "project", needsEntityReread: true },
  "err-diagnostics-internal-error": { kind: "server_error" },
  // 4-02 S0 (4eadb40e7): 503 without PostgreSQL on the definitions and settings — the same «temporarily unavailable».
  "err-goals-unavailable": { kind: "unavailable", retryAt: RECEIVED_AT + 1_000 },
  "err-create-goal-unavailable": { kind: "unavailable", retryAt: RECEIVED_AT + 1_000 },
  "err-funnel-unavailable": { kind: "unavailable", retryAt: RECEIVED_AT + 1_000 },
  "err-event-names-unavailable": { kind: "unavailable", retryAt: RECEIVED_AT + 1_000 },
  "err-settings-unavailable": { kind: "unavailable", retryAt: RECEIVED_AT + 1_000 },
  // 4-13 S1: refusals of the service screens. Writes and downloads are not report states: their screens
  // read them through useAction; here only the shared «API answer → state» mapping is pinned.
  "err-export-two-running": { kind: "queued", retryAt: RECEIVED_AT + 60_000 },
  "err-export-daily-limit": { kind: "queued", retryAt: RECEIVED_AT + 5_400_000 },
  "err-export-restoring": { kind: "restoring", retryAt: RECEIVED_AT + 30_000 },
  "err-export-not-found": { kind: "not_found" },
  "err-export-not-ready": { kind: "unknown" },
  "err-export-expired": { kind: "unknown" },
  // A `user`-scope 429 is the report cap now. The export download screens never
  // call the report classifier (they read this error themselves), so the corpus
  // case only pins what the report classifier does with the scope.
  "err-export-download-streams": { kind: "queued", retryAt: RECEIVED_AT + 60_000 },
  "err-property-deny-insufficient-role": { kind: "forbidden", requiredRole: "admin" },
  "err-property-approve-deleted": { kind: "unknown" },
  "err-property-deletion-reauth": { kind: "unknown" },
  "err-property-deletion-rate-limited": { kind: "unknown" },
  "err-audit-insufficient-role": { kind: "forbidden", requiredRole: "owner" },
  "err-realtime-restoring": { kind: "restoring", retryAt: RECEIVED_AT + 30_000 },
  "local-temporarily-unavailable-long-wait": { kind: "unavailable", retryAt: RECEIVED_AT + 15_000 },
};

describe("classifyReportFailure on errors.json", () => {
  it("has an expected state for every contract and local case", () => {
    expect(Object.keys(EXPECTED).sort()).toEqual(allErrorCases.map((item) => item.id).sort());
  });

  it.each(allErrorCases.map((item) => [item.id, item] as const))("%s", (id, item) => {
    expect(classifyCase(item)).toEqual(EXPECTED[id]);
  });

  it("tells a deleting entity apart from registry hold only by re-reading it (D6)", () => {
    // A 409 of a write (already_exists, limit_exceeded) is not a deletion; every deletion 409 asks to re-read.
    const deleting = errors.cases.filter((item) => item.status === 409 && item.response.code.endsWith("_deleting")).map(classifyCase);
    expect(deleting.length).toBeGreaterThan(0);
    expect(deleting.every((failure) => failure.kind === "deleting" && failure.needsEntityReread)).toBe(true);
  });
});

describe("classifyReportFailure edge cases", () => {
  it.each([
    [422, { code: "brand_new_rule", message: "x" }],
    [409, { code: "future_conflict", message: "x" }],
    [503, { code: "future_outage", message: "x" }],
    [422, { code: "invalid_query", message: "x", details: { fields: [{ path: "query.limit", code: "out_of_range" }] } }],
  ] as const)("%s %o is a generic error", (status, body) => {
    expect(classifyReportFailure(apiErrorOf(status, body), ONLINE)).toEqual({ kind: "unknown" });
  });

  it("treats any other 5xx as a server error", () => {
    expect(classifyReportFailure(apiErrorOf(502, null), ONLINE)).toEqual({ kind: "server_error" });
  });

  it.each(["from_after_to", "period_too_long"] as const)("%s at query.from is an invalid period", (code) => {
    const error = apiErrorOf(422, { code: "validation_failed", message: "x", details: { fields: [{ path: "query.from", code }] } });
    expect(classifyReportFailure(error, ONLINE)).toEqual({ kind: "period_invalid", fieldCode: code });
  });

  it("does not read period_in_future from another field", () => {
    const error = apiErrorOf(422, { code: "validation_failed", message: "x", details: { fields: [{ path: "query.to", code: "period_in_future" }] } });
    expect(classifyReportFailure(error, ONLINE)).toEqual({ kind: "unknown" });
  });

  it("keeps filter_not_allowed without a filter path", () => {
    expect(classifyReportFailure(apiErrorOf(422, { code: "filter_not_allowed", message: "x" }), ONLINE)).toEqual({ kind: "filter_not_allowed", filterIndex: null });
  });

  it("finds the filter index past other fields", () => {
    const error = apiErrorOf(422, { code: "filter_not_allowed", message: "x", details: { fields: [{ path: "query.dimension", code: "x" }, { path: "query.filter[3]", code: "not_allowed" }] } });
    expect(classifyReportFailure(error, ONLINE)).toEqual({ kind: "filter_not_allowed", filterIndex: 3 });
  });

  it("does not offer a button for a malformed allowed_period", () => {
    const error = apiErrorOf(422, { code: "raw_not_retained", message: "x", details: { allowed_period: { from: "2026-11-10", to: "2026-08-13", max_days: 90 } } });
    expect(classifyReportFailure(error, ONLINE)).toEqual({ kind: "period_unavailable", code: "raw_not_retained", allowedPeriod: null });
  });

  it("forbids without a role hint", () => {
    expect(classifyReportFailure(apiErrorOf(403, { code: "insufficient_role", message: "x" }), ONLINE)).toEqual({ kind: "forbidden", requiredRole: null });
  });

  it("leaves a foreign link's not_member to the screen", () => {
    const error = new ApiError(403, "not_member", "x", { wasOrganizationMember: false });
    expect(classifyReportFailure(error, ONLINE)).toEqual({ kind: "access_lost", isHandledByShell: false });
  });

  it("lets the shell end the session on 401", () => {
    expect(classifyReportFailure(apiErrorOf(401, { code: "unauthorized", message: "x" }), ONLINE)).toEqual({ kind: "access_lost", isHandledByShell: true });
  });

  it("queues a 429 of the user's own report cap like the organization's queue", () => {
    const error = apiErrorOf(429, { code: "rate_limited", message: "x", scope: "user" }, { "Retry-After": "5" });
    expect(classifyReportFailure(error, ONLINE)).toEqual({ kind: "queued", retryAt: RECEIVED_AT + 5_000 });
  });

  it("keeps a 429 of another scope final", () => {
    const error = apiErrorOf(429, { code: "rate_limited", message: "x", scope: "ip_prefix" }, { "Retry-After": "5" });
    expect(classifyReportFailure(error, ONLINE)).toEqual({ kind: "rate_limited", retryAt: RECEIVED_AT + 5_000 });
  });

  it("treats 429 without the organization scope as a plain limit", () => {
    const error = apiErrorOf(429, { code: "rate_limited", message: "x" }, { "Retry-After": "7" });
    expect(classifyReportFailure(error, ONLINE)).toEqual({ kind: "rate_limited", retryAt: RECEIVED_AT + 7_000 });
  });

  it("anchors retryAt to the arrival of the error, not to the render", () => {
    const error = apiErrorOf(503, { code: "reports_restoring", message: "x" }, { "Retry-After": "30" });
    expect(classifyReportFailure(error, { receivedAt: 1_000, isOnline: true })).toEqual({ kind: "restoring", retryAt: 31_000 });
  });

  it("is offline only when the network is gone", () => {
    expect(classifyReportFailure(new TypeError("Failed to fetch"), { receivedAt: RECEIVED_AT, isOnline: false })).toEqual({ kind: "offline" });
    expect(classifyReportFailure(new TypeError("x is undefined"), ONLINE)).toEqual({ kind: "unknown" });
    expect(classifyReportFailure(new StaleEpochError(), ONLINE)).toEqual({ kind: "unknown" });
  });
});

describe("classifyBlockFailure", () => {
  it("keeps the fixture's comparison failure retryable", () => {
    const [error] = partial_error.cases.flatMap((item) => item.response.errors ?? []);
    expect(error).toBeDefined();
    if (error !== undefined) expect(classifyBlockFailure(error)).toEqual({ block: "comparison", reason: "temporary" });
  });

  it("names a server failure of the comparison side and keeps it to that side (4-01 S0b)", () => {
    expect(classifyBlockFailure(comparisonServerError)).toEqual({ block: "comparison", reason: "server_error" });
  });

  it("keeps an unknown code of a comparison side to that side", () => {
    expect(classifyBlockFailure(futureComparisonError)).toEqual({ block: "comparison", reason: "side_unavailable" });
  });

  it("explains a comparison period past retention without retry", () => {
    expect(classifyBlockFailure({ code: "history_not_retained", block: "comparison" })).toEqual({ block: "comparison", reason: "period_not_retained" });
  });

  it("keeps a block-less entry", () => {
    expect(classifyBlockFailure({ code: "temporarily_unavailable" })).toEqual({ block: null, reason: "temporary" });
  });
});
