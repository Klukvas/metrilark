import { describe, expect, it } from "vitest";

import { registryRange } from "@/lib/settings/property-texts";
import { exportPeriod } from "@/lib/exports/export-texts";
import {
  dayOfInstant, formatClock, formatDate, formatDateTime, formatDateTimeRange, formatDay, formatDayRange, formatShortDate, formatShortDateTime,
  formatShortDay, formatShortDayRange, lastDayOfWindow, zoneLabel,
} from "@/lib/time/format";

/** «~» stands for U+00A0 so the expectations show where a line may not break. */
const nb = (text: string): string => text.replaceAll("~", "\u00A0");

describe("single dates", () => {
  it("writes a calendar day without «г.» and never moves it", () => {
    expect(formatDay("2026-11-01")).toBe(nb("1~нояб.~2026"));
    expect(formatShortDay("2026-11-01")).toBe(nb("1~нояб."));
  });

  it("writes an instant in the zone asked for", () => {
    expect(formatDate("2026-11-01T02:30:00Z", "UTC")).toBe(nb("1~нояб.~2026"));
    expect(formatDate("2026-11-01T02:30:00Z", "America/Los_Angeles")).toBe(nb("31~окт.~2026"));
    expect(formatShortDate("2026-11-01T02:30:00Z", "America/Los_Angeles")).toBe(nb("31~окт."));
    expect(dayOfInstant("2026-11-01T02:30:00Z", "America/Los_Angeles")).toBe("2026-10-31");
  });

  it("adds the date's clock with two-digit hours, and the zone only on request", () => {
    expect(formatDateTime("2026-12-15T09:00:00Z", "UTC")).toBe(nb("15~дек.~2026, 09:00"));
    expect(formatDateTime("2026-12-15T09:00:00Z", "UTC", { withZone: true })).toBe(nb("15~дек.~2026, 09:00~UTC"));
    expect(formatDateTime("2026-12-15T09:00:00Z", "Europe/Warsaw", { withZone: true })).toBe(nb("15~дек.~2026, 10:00~Europe/Warsaw"));
    expect(formatShortDateTime("2026-11-01T14:30:00Z", "UTC")).toBe(nb("1~нояб., 14:30"));
    expect(formatClock("2026-11-01T14:30:00Z", "UTC")).toBe("14:30");
  });

  it("names the universal zone «UTC» however it is spelled", () => {
    expect(zoneLabel("UTC")).toBe("UTC");
    expect(zoneLabel("Etc/UTC")).toBe("UTC");
    expect(zoneLabel("Europe/Kyiv")).toBe("Europe/Kyiv");
  });
});

describe("zones, daylight saving and the year boundary", () => {
  it("follows the offset before and after the spring change in Los Angeles", () => {
    expect(formatClock("2026-03-08T09:59:00Z", "America/Los_Angeles")).toBe("01:59");
    expect(formatClock("2026-03-08T10:00:00Z", "America/Los_Angeles")).toBe("03:00");
  });

  it("tells the repeated autumn hour apart only by the offset, not by a wrong date", () => {
    expect(formatDateTime("2026-11-01T08:30:00Z", "America/Los_Angeles")).toBe(nb("1~нояб.~2026, 01:30"));
    expect(formatDateTime("2026-11-01T09:30:00Z", "America/Los_Angeles")).toBe(nb("1~нояб.~2026, 01:30"));
    expect(formatClock("2026-11-01T10:30:00Z", "America/Los_Angeles")).toBe("02:30");
  });

  it("rolls the year in the zone, not in UTC", () => {
    expect(formatDateTime("2026-12-31T23:30:00Z", "UTC")).toBe(nb("31~дек.~2026, 23:30"));
    expect(formatDateTime("2026-12-31T23:30:00Z", "Europe/Warsaw")).toBe(nb("1~янв.~2027, 00:30"));
    expect(formatDateTime("2027-01-01T03:00:00Z", "America/Los_Angeles")).toBe(nb("31~дек.~2026, 19:00"));
  });
});

describe("ranges", () => {
  it("writes one day once", () => {
    expect(formatDayRange("2026-11-01", "2026-11-01")).toBe(nb("1~нояб.~2026"));
    expect(formatShortDayRange("2026-11-01", "2026-11-01")).toBe(nb("1~нояб."));
  });

  it("shares the month and the year inside a month", () => {
    expect(formatDayRange("2026-11-01", "2026-11-07")).toBe(nb("1–7~нояб.~2026"));
    expect(formatShortDayRange("2026-11-01", "2026-11-07")).toBe(nb("1–7~нояб."));
  });

  it("shares the year across months", () => {
    expect(formatDayRange("2026-10-28", "2026-11-03")).toBe(nb("28~окт.~– 3~нояб.~2026"));
    expect(formatShortDayRange("2026-10-28", "2026-11-03")).toBe(nb("28~окт.~– 3~нояб."));
  });

  it("keeps both years across a year boundary, even in the short style", () => {
    expect(formatDayRange("2026-12-28", "2027-01-03")).toBe(nb("28~дек.~2026~– 3~янв.~2027"));
    expect(formatShortDayRange("2026-12-28", "2027-01-03")).toBe(nb("28~дек.~2026~– 3~янв.~2027"));
  });

  it("states the zone once at the end of an instant range", () => {
    expect(formatDateTimeRange("2026-11-01T10:00:00Z", "2026-12-01T10:00:00Z", "UTC", { withZone: true })).toBe(nb("1~нояб.~2026, 10:00~– 1~дек.~2026, 10:00~UTC"));
  });

  it("finds the last day of a window whose end is exclusive", () => {
    expect(lastDayOfWindow("2026-11-01T00:00:00Z", "2026-12-01T00:00:00Z", "UTC")).toBe("2026-11-30");
    expect(lastDayOfWindow("2026-12-01T00:00:00Z", "2027-01-01T00:00:00Z", "UTC")).toBe("2026-12-31");
  });
});

describe("no break inside a date", () => {
  it("leaves a regular space only after the date-clock comma and after a range dash", () => {
    const written = [
      formatDay("2026-11-01"), formatDateTime("2026-12-15T09:00:00Z", "UTC", { withZone: true }),
      formatDayRange("2026-12-28", "2027-01-03"), formatDateTimeRange("2026-11-01T10:00:00Z", "2026-12-01T10:00:00Z", "UTC", { withZone: true }),
    ];
    for (const text of written) expect(text.replaceAll("– ", "").replaceAll(", ", "")).not.toContain(" ");
  });

  it("uses one dash for every range, spaced only between whole dates", () => {
    expect(formatDateTimeRange("2026-11-01T10:00:00Z", "2026-11-02T10:00:00Z", "UTC")).toBe(nb("1~нояб.~2026, 10:00~– 2~нояб.~2026, 10:00"));
    expect(formatDayRange("2026-11-01", "2026-11-07")).not.toContain("—");
  });
});

describe("bad input", () => {
  it("prints a dash and never throws for a missing or invalid value", () => {
    expect(formatDay(null)).toBe("—");
    expect(formatDay("not-a-day")).toBe("—");
    expect(formatShortDay(undefined)).toBe("—");
    expect(formatDate("garbage", "UTC")).toBe("—");
    expect(formatClock("", "UTC")).toBe("—");
    expect(formatDateTime(null, "UTC", { withZone: true })).toBe("—");
    expect(formatShortDateTime("x", "UTC")).toBe("—");
    expect(formatDate("2026-11-01T00:00:00Z", "Not/AZone")).toBe("—");
    expect(formatDayRange("bad", "2026-11-01")).toBe(nb("—~– 1~нояб.~2026"));
    expect(formatDayRange(null, null)).toBe("—");
    expect(dayOfInstant("garbage", "UTC")).toBe("");
    expect(lastDayOfWindow("garbage", "garbage", "UTC")).toBe("");
  });
});

describe("registry and export periods", () => {
  it("write a one-day period once and a missing end as a dash", () => {
    expect(registryRange("2026-11-10", "2026-11-10")).toBe(nb("10~нояб.~2026"));
    expect(registryRange("2026-10-28", "2026-11-10")).toBe(nb("28~окт.~– 10~нояб.~2026"));
    expect(registryRange(null, null)).toBe("—");
    expect(exportPeriod("2026-11-01", "2026-11-30")).toBe(nb("1–30~нояб.~2026"));
    expect(exportPeriod("2026-11-10", "2026-11-10")).toBe(nb("10~нояб.~2026"));
  });
});
