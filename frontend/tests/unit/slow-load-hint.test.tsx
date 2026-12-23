// @vitest-environment jsdom
import { act, cleanup, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import RouteError from "@/app/error";
import { ReportSkeleton, SLOW_LOAD_TEXT } from "@/components/reports/loading";
import { exportDay } from "@/lib/exports/export-texts";
import { SLOW_LOAD_AFTER_MS } from "@/lib/time/use-slow-load";

import { expectNoAxeViolations } from "./support/axe";

beforeEach(() => { vi.useFakeTimers(); });
afterEach(() => { cleanup(); vi.useRealTimers(); });

describe("ReportSkeleton on a slow load (QA D-15)", () => {
  it("says nothing at first, then a polite «still loading» line; the skeleton stays", async () => {
    const { container } = render(<ReportSkeleton kind="diagnostics" label="Загрузка журнала аудита" />);
    const hint = container.querySelector("[aria-live=polite]");
    expect(hint?.textContent).toBe("");
    act(() => { vi.advanceTimersByTime(SLOW_LOAD_AFTER_MS - 1); });
    expect(hint?.textContent).toBe("");
    act(() => { vi.advanceTimersByTime(1); });
    expect(hint?.textContent).toBe(SLOW_LOAD_TEXT);
    expect(screen.getByRole("status", { name: "Загрузка журнала аудита" }).getAttribute("aria-busy")).toBe("true");
    vi.useRealTimers();
    await expectNoAxeViolations(container);
  });

  it("reserves the line from the start: no layout shift and no animation", () => {
    const { container } = render(<ReportSkeleton kind="chart" label="Загрузка" />);
    const hint = container.querySelector("[aria-live=polite]");
    expect(hint?.className).toContain("min-h-5");
    expect(hint?.className).not.toMatch(/animate-/u);
  });

  it("stops the timer when the skeleton goes away", () => {
    const { unmount } = render(<ReportSkeleton kind="chart" label="Загрузка" />);
    unmount();
    expect(vi.getTimerCount()).toBe(0);
  });
});

describe("texts (QA D-14)", () => {
  it("a request period is written like the other dates of the screen", () => {
    expect(exportDay("2026-11-19")).toBe("19\u00A0нояб.\u00A02026");
    expect(exportDay("2026-12-19")).toBe("19\u00A0дек.\u00A02026");
  });

  it("the error page offers a code only when there is one", () => {
    const reset = vi.fn();
    const withCode = Object.assign(new Error("x"), { digest: "abc123" });
    const { container, rerender } = render(<RouteError error={withCode} reset={reset} />);
    expect(container.textContent).toContain("сообщите код: abc123.");
    rerender(<RouteError error={new Error("x")} reset={reset} />);
    expect(container.textContent).toContain("Попробуйте ещё раз.");
    expect(container.textContent).not.toMatch(/код|нет/u);
  });
});
