// @vitest-environment jsdom
import { focusManager, QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, renderHook } from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { createApiClient } from "@/lib/api/client";
import type { components } from "@/lib/api/schema.gen";
import {
  ACTIVE_CHECK_INTERVAL_MS, diagnosticsPollInterval, IDLE_INTERVAL_MS, POLLING_WINDOW_MS,
} from "@/lib/integration/diagnostics-polling";
import { CacheEpoch } from "@/lib/query/epoch";
import { queryKeys, type ProjectScope } from "@/lib/query/keys";
import { useDiagnostics } from "@/lib/queries";
import { ServicesContext, type AppServices } from "@/lib/services";

import { diagnostics } from "../../fixtures/dto/diagnostics";

type Diagnostics = components["schemas"]["Diagnostics"];

const SCOPE: ProjectScope = { organizationId: "org_01j3tw4000e00800000000005h", projectId: "prj_01j3tw4000e008000000000051", environment: "production" };
const SECOND = 1_000;
const MINUTE = 60 * SECOND;

function fixture(id: string): Diagnostics {
  const found = diagnostics.cases.find((item) => item.id === id);
  if (!found) throw new Error(`Missing ${id}`);
  return found.response;
}

const idle = fixture("diag-accepted-with-sdk-versions");
const otherStatus = fixture("diag-no-traffic");
const withActiveChecks = fixture("diag-accepted-with-active-checks");

beforeEach(() => { vi.useFakeTimers(); });
afterEach(() => { cleanup(); focusManager.setFocused(undefined); vi.useRealTimers(); });

/** Every request answers `current.answer`, which a test may swap between polls. */
function setup(initial: Diagnostics) {
  const current = { answer: initial };
  const fetchImpl = vi.fn(() => Promise.resolve(Response.json(current.answer)));
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const services: AppServices = { api: createApiClient(fetchImpl, "https://app.test/api"), queryClient, epoch: new CacheEpoch(), csrfTokenRef: { current: null }, loseAccess: vi.fn() };
  const wrapper = ({ children }: { readonly children: ReactNode }) => <ServicesContext value={services}><QueryClientProvider client={queryClient}>{children}</QueryClientProvider></ServicesContext>;
  const hook = renderHook(() => useDiagnostics(SCOPE, true), { wrapper });
  const advance = async (milliseconds: number) => { await act(async () => { await vi.advanceTimersByTimeAsync(milliseconds); }); };
  return { current, fetchImpl, queryClient, hook, advance };
}

describe("diagnosticsPollInterval", () => {
  it("is 5 s while a check is active and 30 s otherwise", () => {
    expect(diagnosticsPollInterval(withActiveChecks)).toBe(ACTIVE_CHECK_INTERVAL_MS);
    expect(diagnosticsPollInterval(idle)).toBe(IDLE_INTERVAL_MS);
    expect(diagnosticsPollInterval(undefined)).toBe(IDLE_INTERVAL_MS);
    expect([ACTIVE_CHECK_INTERVAL_MS, IDLE_INTERVAL_MS, POLLING_WINDOW_MS]).toEqual([5 * SECOND, 30 * SECOND, 10 * MINUTE]);
  });
});

describe("useDiagnostics polling", () => {
  it("asks every 5 s while a check is active", async () => {
    const { fetchImpl, advance } = setup(withActiveChecks);
    await advance(10);
    expect(fetchImpl).toHaveBeenCalledTimes(1);
    await advance(5 * SECOND);
    expect(fetchImpl).toHaveBeenCalledTimes(2);
    await advance(5 * SECOND);
    expect(fetchImpl).toHaveBeenCalledTimes(3);
  });

  it("asks every 30 s without an active check", async () => {
    const { fetchImpl, advance } = setup(idle);
    await advance(10);
    await advance(29 * SECOND);
    expect(fetchImpl).toHaveBeenCalledTimes(1);
    await advance(SECOND);
    expect(fetchImpl).toHaveBeenCalledTimes(2);
  });

  it("stops 10 minutes after the last status change and says so", async () => {
    const { fetchImpl, hook, advance } = setup(idle);
    await advance(10);
    await advance(9 * MINUTE + 50 * SECOND);
    expect(hook.result.current.polling.stopped).toBe(false);
    await advance(20 * SECOND);
    expect(hook.result.current.polling.stopped).toBe(true);
    const asked = fetchImpl.mock.calls.length;
    await advance(30 * MINUTE);
    expect(fetchImpl).toHaveBeenCalledTimes(asked);
  });

  it("a status change starts the 10 minutes again", async () => {
    const { current, fetchImpl, hook, advance } = setup(idle);
    await advance(10);
    await advance(8 * MINUTE);
    current.answer = otherStatus;
    await advance(30 * SECOND);
    expect(hook.result.current.query.data?.status).toBe("no_traffic");
    await advance(9 * MINUTE);
    expect(hook.result.current.polling.stopped).toBe(false);
    const asked = fetchImpl.mock.calls.length;
    await advance(30 * SECOND);
    expect(fetchImpl.mock.calls.length).toBeGreaterThan(asked);
    await advance(MINUTE);
    expect(hook.result.current.polling.stopped).toBe(true);
  });

  it("«Проверить ещё раз» asks at once and polls for another 10 minutes", async () => {
    const { fetchImpl, hook, advance } = setup(idle);
    await advance(10);
    await advance(11 * MINUTE);
    expect(hook.result.current.polling.stopped).toBe(true);
    const asked = fetchImpl.mock.calls.length;
    act(() => { hook.result.current.polling.restart(); });
    await advance(10);
    expect(hook.result.current.polling.stopped).toBe(false);
    expect(fetchImpl).toHaveBeenCalledTimes(asked + 1);
    await advance(30 * SECOND);
    expect(fetchImpl).toHaveBeenCalledTimes(asked + 2);
    await advance(10 * MINUTE);
    expect(hook.result.current.polling.stopped).toBe(true);
  });

  it("a new active check (a token was issued) resumes a stopped poll at 5 s", async () => {
    const { current, fetchImpl, queryClient, hook, advance } = setup(idle);
    await advance(10);
    await advance(11 * MINUTE);
    expect(hook.result.current.polling.stopped).toBe(true);
    current.answer = { ...idle, active_checks: [{ source_class: "public_browser", expires_at: "2026-11-11T10:15:00Z" }] };
    await act(async () => { await queryClient.invalidateQueries({ queryKey: queryKeys.diagnostics(SCOPE) }); });
    // The observers hear of the new answer on react-query's next tick.
    await advance(10);
    expect(hook.result.current.polling.stopped).toBe(false);
    const asked = fetchImpl.mock.calls.length;
    await advance(5 * SECOND);
    expect(fetchImpl).toHaveBeenCalledTimes(asked + 1);
  });

  it("does not poll a hidden tab", async () => {
    const { fetchImpl, advance } = setup(withActiveChecks);
    await advance(10);
    focusManager.setFocused(false);
    await advance(MINUTE);
    expect(fetchImpl).toHaveBeenCalledTimes(1);
  });
});
