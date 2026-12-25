// @vitest-environment jsdom
import { act, cleanup, renderHook } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { RECHECK_INTERVAL_MS, lastDayChange, msUntilNextDay, useProjectToday } from "@/lib/time/project-today";

afterEach(() => { cleanup(); vi.useRealTimers(); });

const KYIV = "Europe/Kyiv";
const HOUR_MS = 3_600_000;

describe("msUntilNextDay", () => {
  it("counts to the zone's midnight, not the browser's", () => {
    // 21:59:50 UTC is 23:59:50 in Kyiv, 10:59:50 on the 16th in Auckland, 13:59:50 in Los Angeles.
    const now = new Date("2026-12-15T21:59:50Z");
    expect(msUntilNextDay(KYIV, now)).toBe(10_000);
    expect(msUntilNextDay("Etc/UTC", now)).toBe(2 * HOUR_MS + 10_000);
    expect(msUntilNextDay("Pacific/Auckland", now)).toBe(13 * HOUR_MS + 10_000);
    expect(msUntilNextDay("America/Los_Angeles", now)).toBe(10 * HOUR_MS + 10_000);
  });

  it("knows a 23-hour and a 25-hour day: the clocks go forward and back inside the day", () => {
    // Kyiv, 29 March 2026: 00:00 EET is 22:00Z the day before and 00:00 EEST of the 30th is 21:00Z.
    expect(msUntilNextDay(KYIV, new Date("2026-03-28T22:00:00Z"))).toBe(23 * HOUR_MS);
    expect(msUntilNextDay(KYIV, new Date("2026-03-28T22:30:00Z"))).toBe(22.5 * HOUR_MS);
    // 25 October 2026: 00:00 EEST is 21:00Z on the 24th and the next midnight 00:00 EET is 22:00Z on the 25th.
    expect(msUntilNextDay(KYIV, new Date("2026-10-24T21:00:00Z"))).toBe(25 * HOUR_MS);
  });

  it("is exact to the millisecond", () => {
    expect(msUntilNextDay(KYIV, new Date("2026-12-15T21:59:59.999Z"))).toBe(1);
  });
});

// Advancing 10-22.5 fake hours fires the 60 s recheck of every mounted zone
// hundreds of times, each formatting dates with Intl: CPU work, no real waiting,
// that has passed the 5 s default on a loaded runner.
describe("useProjectToday", { timeout: 20_000 }, () => {
  it("is today in the project's zone and changes exactly at that zone's midnight", () => {
    vi.useFakeTimers({ now: new Date("2026-12-15T21:59:50Z") });
    const { result } = renderHook(() => useProjectToday(KYIV));
    expect(result.current).toBe("2026-12-15");
    act(() => { vi.advanceTimersByTime(9_999); });
    expect(result.current).toBe("2026-12-15");
    act(() => { vi.advanceTimersByTime(1); });
    expect(result.current).toBe("2026-12-16");
    expect(lastDayChange(KYIV)).toEqual({ from: "2026-12-15", to: "2026-12-16" });
  });

  it("follows each zone's own midnight whatever zone the browser is in", () => {
    vi.useFakeTimers({ now: new Date("2026-12-15T21:59:50Z") });
    const kyiv = renderHook(() => useProjectToday(KYIV));
    const losAngeles = renderHook(() => useProjectToday("America/Los_Angeles"));
    const auckland = renderHook(() => useProjectToday("Pacific/Auckland"));
    expect([kyiv.result.current, losAngeles.result.current, auckland.result.current]).toEqual(["2026-12-15", "2026-12-15", "2026-12-16"]);
    act(() => { vi.advanceTimersByTime(10_000); });
    expect([kyiv.result.current, losAngeles.result.current, auckland.result.current]).toEqual(["2026-12-16", "2026-12-15", "2026-12-16"]);
    act(() => { vi.advanceTimersByTime(10 * HOUR_MS); });
    expect(losAngeles.result.current).toBe("2026-12-16");
  });

  it("crosses a 23-hour day at the zone's midnight, an hour sooner than a wall-clock estimate would", () => {
    vi.useFakeTimers({ now: new Date("2026-03-28T22:30:00Z") });
    const { result } = renderHook(() => useProjectToday(KYIV));
    expect(result.current).toBe("2026-03-29");
    act(() => { vi.advanceTimersByTime(22.5 * HOUR_MS - 1); });
    expect(result.current).toBe("2026-03-29");
    act(() => { vi.advanceTimersByTime(1); });
    expect(result.current).toBe("2026-03-30");
  });

  it("every reader of a zone changes in the same render, so a header and a block never disagree", () => {
    vi.useFakeTimers({ now: new Date("2026-12-15T21:59:50Z") });
    const seen: string[] = [];
    const { result } = renderHook(() => {
      const header = useProjectToday(KYIV);
      const block = useProjectToday(KYIV);
      seen.push(`${header}|${block}`);
      return [header, block] as const;
    });
    act(() => { vi.advanceTimersByTime(10_000); });
    expect(result.current).toEqual(["2026-12-16", "2026-12-16"]);
    expect(seen.every((pair) => pair.split("|")[0] === pair.split("|")[1])).toBe(true);
  });

  it("looks again when the page is back: a sleeping machine or a hidden tab does not wake its timers on time", () => {
    vi.useFakeTimers({ now: new Date("2026-12-15T21:00:00Z") });
    const { result } = renderHook(() => useProjectToday(KYIV));
    expect(result.current).toBe("2026-12-15");
    // The clock jumps over midnight without a timer firing.
    vi.setSystemTime(new Date("2026-12-16T09:00:00Z"));
    expect(result.current).toBe("2026-12-15");
    act(() => { document.dispatchEvent(new Event("visibilitychange")); });
    expect(result.current).toBe("2026-12-16");
    vi.setSystemTime(new Date("2026-12-17T09:00:00Z"));
    act(() => { window.dispatchEvent(new Event("focus")); });
    expect(result.current).toBe("2026-12-17");
  });

  it("keeps one timer per zone, however many readers, and none after the last unmounts", () => {
    vi.useFakeTimers({ now: new Date("2026-12-15T12:00:00Z") });
    const first = renderHook(() => useProjectToday(KYIV));
    const second = renderHook(() => useProjectToday(KYIV));
    expect(vi.getTimerCount()).toBe(2);
    first.unmount();
    expect(vi.getTimerCount()).toBe(2);
    second.unmount();
    expect(vi.getTimerCount()).toBe(0);
    expect(lastDayChange(KYIV)).toBeNull();
  });

  it("a change of zone moves to the new zone's day", () => {
    vi.useFakeTimers({ now: new Date("2026-12-15T21:59:50Z") });
    const { result, rerender } = renderHook(({ zone }) => useProjectToday(zone), { initialProps: { zone: KYIV } });
    expect(result.current).toBe("2026-12-15");
    rerender({ zone: "Pacific/Auckland" });
    expect(result.current).toBe("2026-12-16");
    expect(vi.getTimerCount()).toBe(2);
  });
});

describe("a machine that sleeps through midnight", () => {
  it("rolls within one recheck interval when no event and no timer fire", () => {
    vi.useFakeTimers({ now: new Date("2026-12-15T20:00:00Z") });
    const { result } = renderHook(() => useProjectToday(KYIV));
    expect(result.current).toBe("2026-12-15");
    // The wall clock jumps past Kyiv midnight; the midnight timer has not fired.
    vi.setSystemTime(new Date("2026-12-15T23:30:00Z"));
    act(() => { vi.advanceTimersByTime(RECHECK_INTERVAL_MS); });
    expect(result.current).toBe("2026-12-16");
  });

  it("rechecks on pageshow", () => {
    vi.useFakeTimers({ now: new Date("2026-12-15T20:00:00Z") });
    const { result } = renderHook(() => useProjectToday(KYIV));
    vi.setSystemTime(new Date("2026-12-15T23:30:00Z"));
    act(() => { window.dispatchEvent(new Event("pageshow")); });
    expect(result.current).toBe("2026-12-16");
  });

  it("does not notify again while the day stays the same", () => {
    vi.useFakeTimers({ now: new Date("2026-12-15T10:00:00Z") });
    let renders = 0;
    renderHook(() => { renders += 1; return useProjectToday(KYIV); });
    const before = renders;
    act(() => { vi.advanceTimersByTime(5 * RECHECK_INTERVAL_MS); });
    act(() => { window.dispatchEvent(new Event("pageshow")); });
    expect(renders).toBe(before);
  });

  it("leaves no interval or listener after the last reader unmounts", () => {
    vi.useFakeTimers({ now: new Date("2026-12-15T10:00:00Z") });
    const { unmount } = renderHook(() => useProjectToday(KYIV));
    expect(vi.getTimerCount()).toBe(2);
    unmount();
    expect(vi.getTimerCount()).toBe(0);
  });
});
