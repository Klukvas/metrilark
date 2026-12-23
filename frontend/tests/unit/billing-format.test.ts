import { describe, expect, it } from "vitest";

import { utcDate, utcDateTime, windowText } from "@/lib/billing/billing-format";
import { effectiveText, retentionText } from "@/lib/billing/plan-change-text";

import { billingCases, previewOf } from "../../fixtures/dto/billing";

/** Billing times are UTC and say so (QA 4-05 m5): a local reading would move a month boundary. */

describe("billing dates", () => {
  it("a date carries the UTC label, as a time does", () => {
    expect(utcDate("2027-01-01T00:00:00Z")).toBe("1\u00A0янв.\u00A02027\u00A0(UTC)");
    expect(utcDate("2026-12-31T23:30:00Z")).toBe("31\u00A0дек.\u00A02026\u00A0(UTC)");
    expect(utcDateTime("2026-12-15T09:59:00Z")).toMatch(/\u00A0UTC$/u);
  });

  it("a calendar month window names UTC once", () => {
    const text = windowText({ kind: "calendar_month", start: "2026-12-01T00:00:00Z", end: "2027-01-01T00:00:00Z" });
    expect(text).toBe("1–31\u00A0дек.\u00A02026\u00A0(UTC)");
  });
});

describe("plan change texts", () => {
  const previews = billingCases.filter((item) => item.operation === "previewPlanChange" && item.status === 200).map((item) => item.id);
  it.each(previews)("%s: no double period after a date (QA 4-05 m6)", (id) => {
    const preview = previewOf(id);
    expect(`${effectiveText(preview)}. ${retentionText(preview.retention)}.`).not.toMatch(/г\.\./u);
  });
});
