// @vitest-environment jsdom
import { QueryClient, QueryClientProvider, type QueryKey } from "@tanstack/react-query";
import { cleanup, renderHook, waitFor } from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { createApiClient } from "@/lib/api/client";
import { ApiError } from "@/lib/api/errors";
import { createFunnel, createGoal, deleteFunnel, deleteGoal, renameGoal, setPrimaryGoal, updateFunnel } from "@/lib/goals/goal-mutations";
import { useEventNames, useFunnel, useFunnels, useGoals } from "@/lib/goals/goal-queries";
import { CacheEpoch } from "@/lib/query/epoch";
import { queryKeys, type ProjectRef, type ProjectScope } from "@/lib/query/keys";
import { reportQueryKey, type ReportParams } from "@/lib/reports/report-queries";
import { ServicesContext, type AppServices } from "@/lib/services";
import { parseFunnelId, parseGoalId } from "@/lib/url/ids";

import { contractFunnel, funnelList, threeStepFunnel } from "../../fixtures/dto/funnels";
import { browserEventGoal, goalList, serverEventGoal } from "../../fixtures/dto/goals-list";

afterEach(() => { cleanup(); });

const BASE_URL = "https://app.test/api";
const PROJECT: ProjectRef = { organizationId: "org_01j3tw4000e00800000000005h", projectId: "prj_01j3tw4000e008000000000051" };
const PRODUCTION: ProjectScope = { ...PROJECT, environment: "production" };
const STAGING: ProjectScope = { ...PROJECT, environment: "staging" };
const OTHER_PROJECT: ProjectRef = { ...PROJECT, projectId: "prj_01j3tw4000e008000000000052" };
const PROJECT_PATH = `/api/v1/orgs/${PROJECT.organizationId}/projects/${PROJECT.projectId}`;

const goalId = parseGoalId(browserEventGoal.id);
const otherGoalId = parseGoalId(serverEventGoal.id);
const funnelId = parseFunnelId(contractFunnel.id);
const otherFunnelId = parseFunnelId(threeStepFunnel.id);
if (!goalId || !otherGoalId || !funnelId || !otherFunnelId) throw new Error("Fixture ids must be valid TypeIDs");

const PARAMS: ReportParams = { range: { from: "2026-11-01", to: "2026-11-07" }, timezone: "Europe/Kyiv", compare: "none", filters: [], goal: null };

interface Sent {
  readonly method: string;
  readonly path: string;
  readonly body: unknown;
}

function setup(answer: (method: string, path: string) => Response = () => Response.json({})) {
  const sent: Sent[] = [];
  const fetchImpl = vi.fn(async (request: Request) => {
    const path = new URL(request.url).pathname;
    const text = await request.text();
    sent.push({ method: request.method, path, body: text === "" ? undefined : JSON.parse(text) });
    return answer(request.method, path);
  });
  return { sent, ...servicesFor(fetchImpl) };
}

function servicesFor(fetchImpl: (request: Request) => Promise<Response>) {
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const services: AppServices = { api: createApiClient(fetchImpl, BASE_URL), queryClient, epoch: new CacheEpoch(), csrfTokenRef: { current: null }, loseAccess: vi.fn() };
  const wrapper = ({ children }: { readonly children: ReactNode }) => <ServicesContext value={services}><QueryClientProvider client={queryClient}>{children}</QueryClientProvider></ServicesContext>;
  return { services, queryClient, wrapper };
}

/** Puts data under every key, so the test can see which ones a mutation marks stale or drops. */
function seed(queryClient: QueryClient, keys: Readonly<Record<string, QueryKey>>): void {
  for (const key of Object.values(keys)) queryClient.setQueryData(key, { seeded: true });
}

function stateOf(queryClient: QueryClient, keys: Readonly<Record<string, QueryKey>>): Record<string, "fresh" | "invalidated" | "removed"> {
  return Object.fromEntries(Object.entries(keys).map(([name, key]) => {
    const state = queryClient.getQueryState(key);
    return [name, state === undefined ? "removed" : state.isInvalidated ? "invalidated" : "fresh"];
  }));
}

const goalKeys = () => ({
  goals: queryKeys.goals(PROJECT),
  goalsReportProduction: reportQueryKey(PRODUCTION, { operation: "goals", params: PARAMS }),
  goalsReportStaging: reportQueryKey(STAGING, { operation: "goals", params: PARAMS }),
  overviewWithGoal: reportQueryKey(PRODUCTION, { operation: "overview", params: { ...PARAMS, goal: goalId } }),
  seriesWithGoalStaging: reportQueryKey(STAGING, { operation: "timeseries", params: { ...PARAMS, goal: goalId, metric: "conversion_rate", interval: "day" } }),
  overviewWithOtherGoal: reportQueryKey(PRODUCTION, { operation: "overview", params: { ...PARAMS, goal: otherGoalId } }),
  overviewWithoutGoal: reportQueryKey(PRODUCTION, { operation: "overview", params: PARAMS }),
  projects: queryKeys.projects(PROJECT.organizationId),
  portfolio: queryKeys.portfolio(PROJECT.organizationId, "production", { from: "2026-11-01", to: "2026-11-07" }),
  funnels: queryKeys.funnels(PROJECT),
  otherProjectGoals: queryKeys.goals(OTHER_PROJECT),
});

const funnelKeys = () => ({
  funnels: queryKeys.funnels(PROJECT),
  funnel: queryKeys.funnel(PROJECT, funnelId),
  otherFunnel: queryKeys.funnel(PROJECT, otherFunnelId),
  reportProduction: reportQueryKey(PRODUCTION, { operation: "funnel", params: { ...PARAMS, funnelId } }),
  reportStaging: reportQueryKey(STAGING, { operation: "funnel", params: { ...PARAMS, funnelId } }),
  otherFunnelReport: reportQueryKey(PRODUCTION, { operation: "funnel", params: { ...PARAMS, funnelId: otherFunnelId } }),
  goals: queryKeys.goals(PROJECT),
  overviewWithoutGoal: reportQueryKey(PRODUCTION, { operation: "overview", params: PARAMS }),
});

describe("goal and funnel query keys", () => {
  it("belong to the project, not to an environment, and a project's prefix drops them", () => {
    const projectPrefix = queryKeys.project(PROJECT.organizationId, PROJECT.projectId);
    const keys = [queryKeys.goals(PROJECT), queryKeys.funnels(PROJECT), queryKeys.funnel(PROJECT, funnelId), queryKeys.eventNames(PROJECT), queryKeys.projectSettings(PROJECT)];
    for (const key of keys) {
      expect(key.slice(0, projectPrefix.length)).toEqual(projectPrefix);
      expect(key).not.toContain("env");
    }
    expect(new Set(keys.map((key) => JSON.stringify(key))).size).toBe(keys.length);
    expect(queryKeys.goals(OTHER_PROJECT)).not.toEqual(queryKeys.goals(PROJECT));
  });

  it("keeps property keys per environment", () => {
    expect(queryKeys.propertyKeys(PRODUCTION)).toEqual([...queryKeys.projectScope(PRODUCTION), "property-keys"]);
    expect(queryKeys.propertyKeys(STAGING)).not.toEqual(queryKeys.propertyKeys(PRODUCTION));
  });
});

describe("goal and funnel reads", () => {
  it.each([
    ["useGoals", () => useGoals(PROJECT), "/goals", goalList],
    ["useFunnels", () => useFunnels(PROJECT), "/funnels", funnelList],
    ["useFunnel", () => useFunnel(PROJECT, funnelId), `/funnels/${funnelId}`, contractFunnel],
    ["useEventNames", () => useEventNames(PROJECT), "/event-names", { items: [] }],
  ] as const)("%s reads its project route", async (_name, hook, route, body) => {
    const { sent, wrapper } = setup(() => Response.json(body));
    const { result } = renderHook(() => hook(), { wrapper });
    await waitFor(() => expect(result.current.data).toEqual(body));
    expect(sent).toEqual([{ method: "GET", path: `${PROJECT_PATH}${route}`, body: undefined }]);
  });

  it("an answer from a cleared cache generation never reaches the screen", async () => {
    let release: (response: Response) => void = () => undefined;
    const { services, wrapper } = servicesFor(() => new Promise<Response>((resolve) => { release = resolve; }));
    const { result } = renderHook(() => useGoals(PROJECT), { wrapper });
    await waitFor(() => expect(result.current.fetchStatus).toBe("fetching"));
    services.epoch.advance();
    release(Response.json(goalList));
    await waitFor(() => expect(result.current.isError).toBe(true));
    expect(result.current.data).toBeUndefined();
  });
});

describe("goal mutations invalidate what they change", () => {
  it("createGoal posts the input and refreshes the goal list, the goal reports, projects and the portfolio", async () => {
    const { sent, services, queryClient } = setup(() => Response.json(browserEventGoal, { status: 201 }));
    const keys = goalKeys();
    seed(queryClient, keys);
    const input = { name: browserEventGoal.name, match: browserEventGoal.match };
    await expect(createGoal(services, PROJECT, input)).resolves.toEqual(browserEventGoal);
    expect(sent).toEqual([{ method: "POST", path: `${PROJECT_PATH}/goals`, body: input }]);
    expect(stateOf(queryClient, keys)).toEqual({
      goals: "invalidated", goalsReportProduction: "invalidated", goalsReportStaging: "invalidated",
      overviewWithGoal: "fresh", seriesWithGoalStaging: "fresh", overviewWithOtherGoal: "fresh", overviewWithoutGoal: "fresh",
      projects: "invalidated", portfolio: "invalidated", funnels: "fresh", otherProjectGoals: "fresh",
    });
  });

  it("renameGoal patches only the name and refreshes the goal's own reports", async () => {
    const { sent, services, queryClient } = setup(() => Response.json({ ...browserEventGoal, name: "Новое имя" }));
    const keys = goalKeys();
    seed(queryClient, keys);
    await renameGoal(services, PROJECT, goalId, "Новое имя");
    expect(sent).toEqual([{ method: "PATCH", path: `${PROJECT_PATH}/goals/${goalId}`, body: { name: "Новое имя" } }]);
    expect(stateOf(queryClient, keys)).toMatchObject({
      goals: "invalidated", goalsReportProduction: "invalidated", goalsReportStaging: "invalidated",
      overviewWithGoal: "invalidated", seriesWithGoalStaging: "invalidated", overviewWithOtherGoal: "fresh", overviewWithoutGoal: "fresh",
    });
  });

  it("deleteGoal drops every report of that goal in every environment and refreshes the rest", async () => {
    const { sent, services, queryClient } = setup(() => new Response(null, { status: 204 }));
    const keys = goalKeys();
    seed(queryClient, keys);
    await deleteGoal(services, PROJECT, goalId);
    expect(sent).toEqual([{ method: "DELETE", path: `${PROJECT_PATH}/goals/${goalId}`, body: undefined }]);
    expect(stateOf(queryClient, keys)).toEqual({
      goals: "invalidated", goalsReportProduction: "invalidated", goalsReportStaging: "invalidated",
      overviewWithGoal: "removed", seriesWithGoalStaging: "removed", overviewWithOtherGoal: "fresh", overviewWithoutGoal: "fresh",
      // The server clears a deleted primary goal (`ON DELETE SET NULL`): the portfolio and projects change.
      projects: "invalidated", portfolio: "invalidated", funnels: "fresh", otherProjectGoals: "fresh",
    });
  });

  it("setPrimaryGoal patches the project and refreshes projects and the portfolio", async () => {
    const { sent, services, queryClient } = setup(() => Response.json({}));
    const keys = goalKeys();
    seed(queryClient, keys);
    await setPrimaryGoal(services, PROJECT, goalId);
    await setPrimaryGoal(services, PROJECT, null);
    expect(sent).toEqual([
      { method: "PATCH", path: PROJECT_PATH, body: { primary_goal_id: goalId } },
      { method: "PATCH", path: PROJECT_PATH, body: { primary_goal_id: null } },
    ]);
    expect(stateOf(queryClient, keys)).toMatchObject({ projects: "invalidated", portfolio: "invalidated", goals: "fresh", overviewWithGoal: "fresh" });
  });

  it("a failed mutation throws the contract error and changes nothing in the cache", async () => {
    const { services, queryClient } = setup(() => Response.json({ code: "already_exists", message: "x" }, { status: 409 }));
    const keys = goalKeys();
    seed(queryClient, keys);
    await expect(createGoal(services, PROJECT, { name: "x", match: { type: "pageview", path: "/" } })).rejects.toMatchObject({ status: 409, code: "already_exists" });
    await expect(createGoal(services, PROJECT, { name: "x", match: { type: "pageview", path: "/" } })).rejects.toBeInstanceOf(ApiError);
    expect(Object.values(stateOf(queryClient, keys)).every((state) => state === "fresh")).toBe(true);
  });
});

describe("funnel mutations invalidate what they change", () => {
  it("createFunnel refreshes only the funnel list", async () => {
    const { sent, services, queryClient } = setup(() => Response.json(contractFunnel, { status: 201 }));
    const keys = funnelKeys();
    seed(queryClient, keys);
    const input = { name: contractFunnel.name, steps: contractFunnel.steps, window: contractFunnel.window };
    await expect(createFunnel(services, PROJECT, input)).resolves.toEqual(contractFunnel);
    expect(sent).toEqual([{ method: "POST", path: `${PROJECT_PATH}/funnels`, body: input }]);
    expect(stateOf(queryClient, keys)).toEqual({
      funnels: "invalidated", funnel: "fresh", otherFunnel: "fresh", reportProduction: "fresh", reportStaging: "fresh", otherFunnelReport: "fresh", goals: "fresh", overviewWithoutGoal: "fresh",
    });
  });

  it("updateFunnel refreshes the list, the funnel and its reports in every environment", async () => {
    const { sent, services, queryClient } = setup(() => Response.json(contractFunnel));
    const keys = funnelKeys();
    seed(queryClient, keys);
    await updateFunnel(services, PROJECT, funnelId, { window: "day" });
    expect(sent).toEqual([{ method: "PATCH", path: `${PROJECT_PATH}/funnels/${funnelId}`, body: { window: "day" } }]);
    expect(stateOf(queryClient, keys)).toEqual({
      funnels: "invalidated", funnel: "invalidated", otherFunnel: "fresh", reportProduction: "invalidated", reportStaging: "invalidated", otherFunnelReport: "fresh", goals: "fresh", overviewWithoutGoal: "fresh",
    });
  });

  it("deleteFunnel drops the funnel and its reports and refreshes the list", async () => {
    const { sent, services, queryClient } = setup(() => new Response(null, { status: 204 }));
    const keys = funnelKeys();
    seed(queryClient, keys);
    await deleteFunnel(services, PROJECT, funnelId);
    expect(sent).toEqual([{ method: "DELETE", path: `${PROJECT_PATH}/funnels/${funnelId}`, body: undefined }]);
    expect(stateOf(queryClient, keys)).toEqual({
      funnels: "invalidated", funnel: "removed", otherFunnel: "fresh", reportProduction: "removed", reportStaging: "removed", otherFunnelReport: "fresh", goals: "fresh", overviewWithoutGoal: "fresh",
    });
  });
});
