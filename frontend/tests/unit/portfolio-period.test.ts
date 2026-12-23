import { afterEach, describe, expect, it, vi } from "vitest";

import { portfolioModel } from "@/lib/reports/portfolio";
import { browserTimezone, portfolioRange, previousDay, projectDayState } from "@/lib/reports/portfolio-period";
import type { Period } from "@/lib/url/report-state";

import { PRESET_NOW, tokyoAndLosAngeles } from "../../fixtures/dto/portfolio-timezones";

/**
 * Portfolio presets across timezones (4-02 S3, card «Пресеты портфеля между
 * timezone»): a preset is counted on the browser's calendar, and every project
 * then reads those dates in its own timezone.
 */

const TODAY: Period = { kind: "preset", preset: "today" };
const WEEK: Period = { kind: "preset", preset: "7d" };
const at = (moment: string) => new Date(moment);

afterEach(() => { vi.unstubAllEnvs(); });

describe("browserTimezone", () => {
  it("is the zone the browser resolves", () => {
    vi.stubEnv("TZ", "Asia/Tokyo");
    expect(browserTimezone()).toBe("Asia/Tokyo");
  });

  it("falls back to Etc/UTC when Intl cannot name a zone", () => {
    vi.spyOn(Intl, "DateTimeFormat").mockImplementation(() => { throw new RangeError("no ICU"); });
    expect(browserTimezone()).toBe("Etc/UTC");
  });

  it("falls back to Etc/UTC when the resolved zone is empty", () => {
    vi.spyOn(Intl.DateTimeFormat.prototype, "resolvedOptions").mockReturnValue({ timeZone: "" } as Intl.ResolvedDateTimeFormatOptions);
    expect(browserTimezone()).toBe("Etc/UTC");
  });
});

describe("portfolioRange", () => {
  it("counts «Сегодня» on the browser's calendar, not on a project's", () => {
    expect(portfolioRange(TODAY, "Europe/Kyiv", at(PRESET_NOW))).toEqual({ from: "2026-11-12", to: "2026-11-12" });
    expect(portfolioRange(TODAY, "America/Los_Angeles", at(PRESET_NOW))).toEqual({ from: "2026-11-11", to: "2026-11-11" });
  });

  it("turns the day exactly at the browser's midnight", () => {
    // Kyiv is UTC+2 in November.
    expect(portfolioRange(TODAY, "Europe/Kyiv", at("2026-11-11T21:59:59Z"))).toEqual({ from: "2026-11-11", to: "2026-11-11" });
    expect(portfolioRange(TODAY, "Europe/Kyiv", at("2026-11-11T22:00:00Z"))).toEqual({ from: "2026-11-12", to: "2026-11-12" });
  });

  it("follows the browser's daylight saving time", () => {
    // 2026-03-29: Kyiv moves from UTC+2 to UTC+3; a fixed +2 would still say the 29th.
    expect(portfolioRange(TODAY, "Europe/Kyiv", at("2026-03-29T21:30:00Z"))).toEqual({ from: "2026-03-30", to: "2026-03-30" });
    // 2026-10-25: back to UTC+2; a fixed +3 would already say the 26th.
    expect(portfolioRange(WEEK, "Europe/Kyiv", at("2026-10-25T21:30:00Z"))).toEqual({ from: "2026-10-19", to: "2026-10-25" });
  });

  it("counts «7 дней» back from the browser's today", () => {
    expect(portfolioRange(WEEK, "Europe/Kyiv", at(PRESET_NOW))).toEqual({ from: "2026-11-06", to: "2026-11-12" });
    expect(portfolioRange(WEEK, "America/Los_Angeles", at(PRESET_NOW))).toEqual({ from: "2026-11-05", to: "2026-11-11" });
  });

  it("keeps chosen dates as they are in any timezone", () => {
    const custom: Period = { kind: "custom", from: "2026-11-01", to: "2026-11-07" };
    for (const timeZone of ["Pacific/Kiritimati", "Etc/UTC", "Pacific/Pago_Pago"]) {
      expect(portfolioRange(custom, timeZone, at(PRESET_NOW))).toEqual({ from: "2026-11-01", to: "2026-11-07" });
    }
  });
});

describe("projectDayState", () => {
  const preset = { from: "2026-11-12", to: "2026-11-12" };

  it("is under way where the project's today is the last day", () => {
    expect(projectDayState("Asia/Tokyo", preset, at(PRESET_NOW))).toBe("in_progress");
  });

  it("has not started where the project's today is before `from`", () => {
    expect(projectDayState("America/Los_Angeles", preset, at(PRESET_NOW))).toBe("not_started");
  });

  it("is closed once the project's today is past `to`", () => {
    expect(projectDayState("Asia/Tokyo", { from: "2026-11-01", to: "2026-11-07" }, at(PRESET_NOW))).toBe("closed");
  });

  it("is under way while chosen dates reach past the project's today", () => {
    expect(projectDayState("Asia/Tokyo", { from: "2026-11-01", to: "2026-11-30" }, at(PRESET_NOW))).toBe("in_progress");
  });

  it("turns at the project's own midnight", () => {
    // Tokyo is UTC+9: its 12th starts at 15:00Z of the 11th.
    expect(projectDayState("Asia/Tokyo", preset, at("2026-11-11T14:59:59Z"))).toBe("not_started");
    expect(projectDayState("Asia/Tokyo", preset, at("2026-11-11T15:00:00Z"))).toBe("in_progress");
  });
});

describe("previousDay", () => {
  it("is the one day before `from`", () => {
    expect(previousDay({ from: "2026-11-12", to: "2026-11-12" })).toEqual({ from: "2026-11-11", to: "2026-11-11" });
  });

  it("crosses a month and a year", () => {
    expect(previousDay({ from: "2026-03-01", to: "2026-03-01" })).toEqual({ from: "2026-02-28", to: "2026-02-28" });
    expect(previousDay({ from: "2027-01-01", to: "2027-01-01" })).toEqual({ from: "2026-12-31", to: "2026-12-31" });
  });
});

describe("portfolioModel", () => {
  it("shows no numbers for a project whose day has not started", () => {
    const model = portfolioModel(tokyoAndLosAngeles, null, at(PRESET_NOW));
    expect(model.rows.map((row) => [row.project.timezone, row.dayState, row.metrics === null])).toEqual([
      ["Asia/Tokyo", "in_progress", false],
      ["America/Los_Angeles", "not_started", true],
    ]);
  });

  it("is incomplete while a day is under way or the data is not fully processed", () => {
    const closed = { ...tokyoAndLosAngeles, period: { ...tokyoAndLosAngeles.period, is_current_interval_incomplete: false } };
    expect(portfolioModel(tokyoAndLosAngeles, null, at(PRESET_NOW)).isIncomplete).toBe(true);
    expect(portfolioModel(closed, null, at(PRESET_NOW)).isIncomplete).toBe(false);
    expect(portfolioModel({ ...closed, freshness: { ...closed.freshness, is_complete: false } }, null, at(PRESET_NOW)).isIncomplete).toBe(true);
  });

  it("takes the period the answer is for, and the shift that led to it", () => {
    const model = portfolioModel(tokyoAndLosAngeles, "2026-11-13", at(PRESET_NOW));
    expect(model.range).toEqual({ from: "2026-11-12", to: "2026-11-12" });
    expect(model.shiftedFrom).toBe("2026-11-13");
  });
});
