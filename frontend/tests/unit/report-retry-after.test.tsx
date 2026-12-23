// @vitest-environment jsdom
import { act, cleanup, render, renderHook, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { FailureView } from "@/components/reports/failure-view";
import { AUTO_RETRY_CYCLES, useRetryAfter, type AutoRetryPolicy, type RetryAfterOptions } from "@/lib/reports/use-retry-after";

import { expectNoAxeViolations } from "./support/axe";

const START = Date.parse("2026-11-11T10:00:00Z");
let visibility: DocumentVisibilityState = "visible";

beforeEach(() => {
  vi.useFakeTimers({ now: START });
  visibility = "visible";
  Object.defineProperty(document, "visibilityState", { configurable: true, get: () => visibility });
});
afterEach(() => { cleanup(); vi.useRealTimers(); });

const advance = async (milliseconds: number) => { await act(async () => { await vi.advanceTimersByTimeAsync(milliseconds); }); };
/** The countdown re-arms its timer after each render, so the clock moves one rendered second at a time. */
const advanceSeconds = async (seconds: number) => { for (let second = 0; second < seconds; second += 1) await advance(1_000); };

function setVisibility(state: DocumentVisibilityState) {
  act(() => {
    visibility = state;
    document.dispatchEvent(new Event("visibilitychange"));
  });
}

function renderRetry(policy: AutoRetryPolicy, retryAt = START + 2_000) {
  const onRetry = vi.fn();
  const hook = renderHook((options: RetryAfterOptions) => useRetryAfter(options), { initialProps: { retryAt, onRetry, policy, isRetrying: false } });
  return { onRetry, hook };
}

describe("useRetryAfter", () => {
  it("sends no request before retryAt and exactly one after it", async () => {
    const { onRetry } = renderRetry("limited");
    await advance(1_999);
    expect(onRetry).not.toHaveBeenCalled();
    await advance(1);
    expect(onRetry).toHaveBeenCalledTimes(1);
    await advance(60_000);
    expect(onRetry).toHaveBeenCalledTimes(1);
  });

  it("repeats a temporary failure for at most three cycles, then waits for the button", async () => {
    const { onRetry, hook } = renderRetry("limited");
    for (let cycle = 1; cycle <= AUTO_RETRY_CYCLES; cycle += 1) {
      await advance(2_000);
      expect(onRetry).toHaveBeenCalledTimes(cycle);
      // The repeat failed again: a new error brings a new Retry-After.
      hook.rerender({ retryAt: Date.now() + 2_000, onRetry, policy: "limited", isRetrying: false });
    }
    expect(hook.result.current.willAutoRetry).toBe(false);
    await advanceSeconds(10);
    expect(onRetry).toHaveBeenCalledTimes(AUTO_RETRY_CYCLES);
    expect(hook.result.current.canRetry).toBe(true);
    act(() => hook.result.current.retry());
    expect(onRetry).toHaveBeenCalledTimes(AUTO_RETRY_CYCLES + 1);
  });

  it("schedules nothing while a repeat is in flight", async () => {
    const { onRetry, hook } = renderRetry("limited");
    hook.rerender({ retryAt: START + 2_000, onRetry, policy: "limited", isRetrying: true });
    await advance(5_000);
    expect(onRetry).not.toHaveBeenCalled();
    expect(hook.result.current.canRetry).toBe(false);
  });

  it("repeats reports_restoring only while the tab is visible", async () => {
    const { onRetry } = renderRetry("while_visible", START + 30_000);
    setVisibility("hidden");
    await advance(60_000);
    expect(onRetry).not.toHaveBeenCalled();
    setVisibility("visible");
    await advance(0);
    expect(onRetry).toHaveBeenCalledTimes(1);
    setVisibility("hidden");
    setVisibility("visible");
    await advance(0);
    expect(onRetry).toHaveBeenCalledTimes(1);
  });

  it("never repeats by itself without a policy, and ignores the button before retryAt", async () => {
    const { onRetry, hook } = renderRetry("none", START + 5_000);
    expect(hook.result.current.secondsLeft).toBe(5);
    act(() => hook.result.current.retry());
    expect(onRetry).not.toHaveBeenCalled();
    await advanceSeconds(5);
    expect(onRetry).not.toHaveBeenCalled();
    expect(hook.result.current).toMatchObject({ secondsLeft: 0, canRetry: true });
    act(() => hook.result.current.retry());
    expect(onRetry).toHaveBeenCalledTimes(1);
  });

  it("keeps counting while the clock stands still, so a clock that jumps past retryAt is seen", async () => {
    // A frozen clock (a test clock, a suspended machine) must not stop the countdown for good.
    const now = vi.spyOn(Date, "now").mockReturnValue(START);
    const { hook } = renderRetry("none", START + 5_000);
    await advance(3_000);
    expect(hook.result.current).toMatchObject({ secondsLeft: 5, canRetry: false });
    now.mockReturnValue(START + 6_000);
    await advance(1_000);
    expect(hook.result.current).toMatchObject({ secondsLeft: 0, canRetry: true });
  });
});

describe("FailureView countdown", () => {
  it.each([
    [{ kind: "restoring", retryAt: START + 120_000 } as const, "Повторим автоматически через 2 мин"],
    [{ kind: "rate_limited", retryAt: START + 90_000 } as const, "Повторить можно через 2 мин"],
    [{ kind: "queued", retryAt: START + 3_600_000 } as const, "Повторить можно через 1 ч 00 мин"],
  ])("a long wait of %o reads in minutes or hours, not seconds", (failure, text) => {
    const view = render(<FailureView failure={failure} onRetry={vi.fn()} isRetrying={false} />);
    expect(view.container.querySelector("[aria-live='polite']")?.textContent).toBe(text);
  });

  it("counts down in a polite live region and keeps «Повторить» unavailable until retryAt", async () => {
    const onRetry = vi.fn();
    const view = render(<FailureView failure={{ kind: "unavailable", retryAt: START + 2_000 }} onRetry={onRetry} isRetrying={false} />);
    const live = view.container.querySelector("[aria-live='polite']");
    expect(live?.textContent).toBe("Повторим автоматически через 2 с");
    expect(screen.getByRole("button", { name: "Повторить" }).hasAttribute("disabled")).toBe(true);
    await advance(1_000);
    expect(live?.textContent).toBe("Повторим автоматически через 1 с");
    await advance(1_000);
    expect(onRetry).toHaveBeenCalledTimes(1);
    view.rerender(<FailureView failure={{ kind: "unavailable", retryAt: START + 2_000 }} onRetry={onRetry} isRetrying />);
    expect(live?.textContent).toBe("Повторяем запрос…");
    vi.useRealTimers();
    await expectNoAxeViolations(view.container);
  });
});
