import { describe, expect, it } from "vitest";

import { KNOWN_ERROR_CODES } from "@/lib/api/error-codes";
import { toApiError } from "@/lib/api/errors";

import { errors } from "../../fixtures/dto/errors";

const PERIOD = { from: "2026-08-13", to: "2026-11-10", max_days: 90 };

function errorOf(body: unknown) {
  return toApiError(422, body, KNOWN_ERROR_CODES);
}

describe("ErrorDetails reach ApiError", () => {
  it.each(errors.cases.filter((item) => item.response.details?.allowed_period !== undefined).map((item) => [item.id, item] as const))("%s keeps allowed_period", (_id, item) => {
    expect(toApiError(item.status, item.response, KNOWN_ERROR_CODES).details?.allowed_period).toEqual(item.response.details?.allowed_period);
  });

  it("keeps the scope of the report queue", () => {
    const queue = errors.cases.find((item) => item.id === "err-rate-limited-org");
    expect(queue).toBeDefined();
    if (queue !== undefined) expect(toApiError(queue.status, queue.response, KNOWN_ERROR_CODES).scope).toBe("organization");
  });

  it("keeps required_role, fields and organizations", () => {
    const error = toApiError(403, { code: "insufficient_role", message: "x", details: { required_role: "admin", fields: [{ path: "/a", code: "b" }], organizations: ["org_01j3tw4000e00800000000005h"] } }, KNOWN_ERROR_CODES);
    expect(error.details).toEqual({ required_role: "admin", fields: [{ path: "/a", code: "b" }], organizations: ["org_01j3tw4000e00800000000005h"] });
  });

  it("has no scope when the body has none", () => {
    expect(errorOf({ code: "raw_not_retained", message: "x" }).scope).toBeUndefined();
  });

  it("drops scope and details of an unknown code", () => {
    const error = toApiError(429, { code: "brand_new", message: "x", scope: "organization", details: { allowed_period: PERIOD } }, KNOWN_ERROR_CODES);
    expect(error.code).toBe("unknown");
    expect(error.scope).toBeUndefined();
    expect(error.details).toBeUndefined();
  });
});

describe("malformed details are dropped field by field", () => {
  it.each([
    ["from after to", { ...PERIOD, from: "2026-11-11" }],
    ["max_days 0", { ...PERIOD, max_days: 0 }],
    ["fractional max_days", { ...PERIOD, max_days: 1.5 }],
    ["not a date", { ...PERIOD, from: "yesterday" }],
    ["impossible date", { ...PERIOD, to: "2026-02-30" }],
    ["date-time", { ...PERIOD, to: "2026-11-10T00:00:00Z" }],
    ["missing max_days", { from: PERIOD.from, to: PERIOD.to }],
    ["string", "2026-08-13/2026-11-10"],
    ["null", null],
  ])("%s: allowed_period is dropped, the error stays", (_name, allowedPeriod) => {
    const error = errorOf({ code: "raw_not_retained", message: "Сократите период.", details: { allowed_period: allowedPeriod, fields: [{ path: "query.from", code: "x" }] } });
    expect(error.code).toBe("raw_not_retained");
    expect(error.message).toBe("Сократите период.");
    expect(error.details).toEqual({ fields: [{ path: "query.from", code: "x" }] });
  });

  it("accepts a one-day period", () => {
    expect(errorOf({ code: "range_too_large", message: "x", details: { allowed_period: { from: "2026-11-10", to: "2026-11-10", max_days: 1 } } }).details?.allowed_period).toEqual({ from: "2026-11-10", to: "2026-11-10", max_days: 1 });
  });

  it("drops an unknown role, a foreign scope and bad list items", () => {
    const error = toApiError(429, {
      code: "rate_limited", message: "x", scope: "galaxy",
      details: { required_role: "root", fields: [{ path: "/a", code: "b" }, { path: 1, code: "c" }, "x"], organizations: ["org_bad", "org_01j3tw4000e00800000000005h"] },
    }, KNOWN_ERROR_CODES);
    expect(error.scope).toBeUndefined();
    expect(error.details).toEqual({ fields: [{ path: "/a", code: "b" }], organizations: ["org_01j3tw4000e00800000000005h"] });
  });

  it("strips unexpected keys from a field", () => {
    expect(errorOf({ code: "validation_failed", message: "x", details: { fields: [{ path: "/a", code: "b", value: "<secret>" }] } }).details).toEqual({ fields: [{ path: "/a", code: "b" }] });
  });

  it.each([["array", []], ["string", "x"], ["number", 1]])("ignores details that are a %s", (_name, details) => {
    expect(errorOf({ code: "validation_failed", message: "x", details }).details).toBeUndefined();
  });
});
