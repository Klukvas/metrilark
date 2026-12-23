// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, renderHook, waitFor } from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { createApiClient } from "@/lib/api/client";
import { createGoal, deleteGoal } from "@/lib/goals/goal-mutations";
import { CacheEpoch } from "@/lib/query/epoch";
import type { ProjectRef, ProjectScope } from "@/lib/query/keys";
import { useReport, type ReportParams } from "@/lib/reports/report-queries";
import { ServicesContext, type AppServices } from "@/lib/services";
import { parseGoalId } from "@/lib/url/ids";

import { browserEventGoal } from "../../fixtures/dto/goals-list";

/**
 * Н-8: the goals report on screen is refetched after a goal is created or
 * deleted, so «В проекте пока нет целей.» does not outlive the change.
 */

afterEach(() => { cleanup(); });

const PROJECT: ProjectRef = { organizationId: "org_01j3tw4000e00800000000005h", projectId: "prj_01j3tw4000e008000000000051" };
const SCOPE: ProjectScope = { ...PROJECT, environment: "production" };
const PARAMS: ReportParams = { range: { from: "2026-11-01", to: "2026-11-07" }, timezone: "Europe/Kyiv", compare: "none", filters: [], goal: null };
const goalId = parseGoalId(browserEventGoal.id);
if (!goalId) throw new Error("Fixture id must be a valid TypeID");

interface GoalsAnswer { rows: readonly { goal_id: string }[] }

/** `firstReadHeld`: the first report read answers what was true when it was asked, but only once this settles. */
function setup(answerOf: () => GoalsAnswer, firstReadHeld: Promise<void> = Promise.resolve()) {
  const reportReads = { count: 0 };
  const fetchImpl = vi.fn(async (request: Request) => {
    const { pathname } = new URL(request.url);
    if (request.method === "GET" && pathname.endsWith("/reports/goals")) {
      reportReads.count += 1;
      const answer = Response.json({ data: { goals: answerOf() } });
      if (reportReads.count === 1) await firstReadHeld;
      return answer;
    }
    if (request.method === "POST") return Response.json(browserEventGoal, { status: 201 });
    return new Response(null, { status: 204 });
  });
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false, staleTime: 30_000 } } });
  const services: AppServices = { api: createApiClient(fetchImpl, "https://app.test/api"), queryClient, epoch: new CacheEpoch(), csrfTokenRef: { current: null }, loseAccess: vi.fn() };
  const wrapper = ({ children }: { readonly children: ReactNode }) => <ServicesContext value={services}><QueryClientProvider client={queryClient}>{children}</QueryClientProvider></ServicesContext>;
  return { reportReads, services, wrapper };
}

const rowsOf = (data: unknown): number => {
  const goals = (data as { data?: { goals?: GoalsAnswer } } | undefined)?.data?.goals;
  return goals?.rows.length ?? -1;
};

describe("the goals report after a change of the goals", () => {
  it("createGoal: the mounted report is asked again and the empty answer is replaced", async () => {
    let rows: readonly { goal_id: string }[] = [];
    const { reportReads, services, wrapper } = setup(() => ({ rows }));
    const { result } = renderHook(() => useReport(SCOPE, { operation: "goals", params: PARAMS }), { wrapper });
    await waitFor(() => { expect(rowsOf(result.current.data)).toBe(0); });
    expect(reportReads.count).toBe(1);
    rows = [{ goal_id: browserEventGoal.id }];
    await createGoal(services, PROJECT, { name: browserEventGoal.name, match: browserEventGoal.match });
    await waitFor(() => { expect(rowsOf(result.current.data)).toBe(1); });
    expect(reportReads.count).toBe(2);
  });

  it("createGoal while the report's first read is in flight: that answer predates the goal, so the report is asked again", async () => {
    let rows: readonly { goal_id: string }[] = [];
    const firstRead = Promise.withResolvers<void>();
    const { reportReads, services, wrapper } = setup(() => ({ rows }), firstRead.promise);
    const invalidate = vi.spyOn(services.queryClient, "invalidateQueries");
    const { result } = renderHook(() => useReport(SCOPE, { operation: "goals", params: PARAMS }), { wrapper });
    await waitFor(() => { expect(reportReads.count).toBe(1); });
    rows = [{ goal_id: browserEventGoal.id }];
    const created = createGoal(services, PROJECT, { name: browserEventGoal.name, match: browserEventGoal.match });
    // The old answer lands only after the reports were marked stale, as in the live run.
    await waitFor(() => { expect(invalidate.mock.calls.some(([filters]) => typeof filters?.predicate === "function")).toBe(true); });
    firstRead.resolve();
    await created;
    await waitFor(() => { expect(rowsOf(result.current.data)).toBe(1); });
    expect(reportReads.count).toBe(2);
  });

  it("deleteGoal: the mounted report is asked again and the row goes", async () => {
    let rows: readonly { goal_id: string }[] = [{ goal_id: browserEventGoal.id }];
    const { reportReads, services, wrapper } = setup(() => ({ rows }));
    const { result } = renderHook(() => useReport(SCOPE, { operation: "goals", params: PARAMS }), { wrapper });
    await waitFor(() => { expect(rowsOf(result.current.data)).toBe(1); });
    rows = [];
    await deleteGoal(services, PROJECT, goalId);
    await waitFor(() => { expect(rowsOf(result.current.data)).toBe(0); });
    expect(reportReads.count).toBe(2);
  });
});
