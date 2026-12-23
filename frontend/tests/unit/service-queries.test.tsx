// @vitest-environment jsdom
import { focusManager, QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, render, renderHook, waitFor } from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { actionErrorText } from "@/lib/actions/messages";
import { StepUpProvider } from "@/lib/actions/step-up";
import { useAction } from "@/lib/actions/use-action";
import { createApiClient } from "@/lib/api/client";
import { ApiError } from "@/lib/api/errors";
import { useAuditEvents } from "@/lib/audit/audit-queries";
import { createExport, EXPORT_POLL_MS, exportFileHref, useExportJob, useExports } from "@/lib/exports/export-queries";
import { CacheEpoch } from "@/lib/query/epoch";
import { queryKeys } from "@/lib/query/keys";
import { REALTIME_POLL_MS, realtimeInterval, useRealtime } from "@/lib/reports/realtime-query";
import { createServices, ServicesContext, type AppServices } from "@/lib/services";
import type * as AccessLoss from "@/lib/session/access-loss";
import { approvePropertyKey, denyPropertyKey, PROPERTY_DELETION_POLL_MS, requestPropertyDeletion, usePropertyDeletion } from "@/lib/settings/property-registry";

import { auditFirstPage, auditLastPage } from "../../fixtures/dto/audit";
import { allErrorCases } from "../../fixtures/dto/errors";
import { createdExport, exportJobOf, exportsPage } from "../../fixtures/dto/exports";
import { propertyDeletionOf } from "../../fixtures/dto/property-deletions";
import { propertyKeyRegistry } from "../../fixtures/dto/property-keys";
import { realtimeWindow } from "../../fixtures/dto/realtime";
import { mockSession } from "../../fixtures/dto/session";

const navigation = vi.hoisted(() => vi.fn());
vi.mock("@/lib/session/access-loss", async (importOriginal) => {
  const actual = await importOriginal<typeof AccessLoss>();
  return { ...actual, handleAccessLoss: (reason: Parameters<typeof actual.handleAccessLoss>[0], deps: Parameters<typeof actual.handleAccessLoss>[1], options: Parameters<typeof actual.handleAccessLoss>[2]) => actual.handleAccessLoss(reason, { ...deps, navigate: navigation }, options) };
});

const ORG = mockSession.organizations[0]?.id ?? "missing-fixture";
const PROJECT = { organizationId: ORG, projectId: "prj_01j3tw4000e008000000000051" };
const SCOPE = { ...PROJECT, environment: "production" } as const;

interface Sent { readonly method: string; readonly path: string; readonly search: string }

/** `answer` decides per request; `/v1/orgs` answers with `role` for ORG. */
function setup(answer: (path: string, count: number) => Response, role: string | null = "owner") {
  const sent: Sent[] = [];
  const fetchImpl = vi.fn((request: Request) => {
    const url = new URL(request.url);
    const path = url.pathname.replace(/^\/api/, "");
    if (path === "/v1/orgs") {
      return role === null ? new Promise<Response>(() => undefined) : Promise.resolve(Response.json({ items: [{ ...mockSession.organizations[0], role }] }));
    }
    sent.push({ method: request.method, path, search: url.search });
    return Promise.resolve(answer(path, sent.filter((item) => item.path === path).length));
  });
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const services: AppServices = { api: createApiClient(fetchImpl, "https://app.test/api"), queryClient, epoch: new CacheEpoch(), csrfTokenRef: { current: null }, loseAccess: vi.fn() };
  const wrapper = ({ children }: { readonly children: ReactNode }) => (
    <ServicesContext value={services}><QueryClientProvider client={queryClient}><StepUpProvider>{children}</StepUpProvider></QueryClientProvider></ServicesContext>
  );
  return { sent, services, queryClient, wrapper };
}

const asJson = (body: unknown, status = 200, headers: Record<string, string> = {}) => Response.json(body, { status, headers });
function errorAnswer(id: string): Response {
  const found = allErrorCases.find((item) => item.id === id);
  if (found === undefined) throw new Error(`The error fixture ${id} is missing`);
  return asJson(found.response, found.status, found.headers);
}
const wait = (ms: number) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });

afterEach(() => { cleanup(); vi.useRealTimers(); navigation.mockClear(); vi.unstubAllGlobals(); focusManager.setFocused(undefined); });

describe("useAuditEvents: owner only", () => {
  it("an owner pages from the first page to the last", async () => {
    const { sent, wrapper } = setup((_path, count) => asJson(count === 1 ? auditFirstPage : auditLastPage));
    const { result } = renderHook(() => useAuditEvents(ORG), { wrapper });
    await waitFor(() => expect(result.current.query.data?.pages).toHaveLength(1));
    expect(result.current.isOwner).toBe(true);
    await act(async () => { await result.current.query.fetchNextPage(); });
    expect(sent.map((item) => item.search)).toEqual(["?limit=50", `?limit=50&cursor=${auditFirstPage.next_cursor ?? ""}`]);
    await waitFor(() => expect(result.current.query.data?.pages).toHaveLength(2));
    expect(result.current.query.hasNextPage).toBe(false);
  });

  it.each(["admin", "viewer"])("an %s sends no listAuditEvents", async (role) => {
    const { sent, wrapper } = setup(() => asJson(auditFirstPage), role);
    const { result } = renderHook(() => useAuditEvents(ORG), { wrapper });
    await waitFor(() => expect(result.current.isOwner).toBe(false));
    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 20)); });
    expect(sent).toEqual([]);
  });

  it("nothing is read while the role is unknown", async () => {
    const { sent, wrapper } = setup(() => asJson(auditFirstPage), null);
    const { result } = renderHook(() => useAuditEvents(ORG), { wrapper });
    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 20)); });
    expect(result.current.isOwner).toBeNull();
    expect(sent).toEqual([]);
  });
});

describe("service reads and a revoked membership", () => {
  class SilentChannel { onmessage = null; postMessage() { /* other tabs are not part of this test */ } close() { /* nothing to release */ } }
  beforeEach(() => { vi.stubGlobal("BroadcastChannel", SilentChannel); });

  function Exports() {
    useExports(ORG);
    return null;
  }

  it("403 not_member drops the organization's exports and audit and leaves for the organization picker", async () => {
    const services = createServices(() => Promise.resolve(asJson({ code: "not_member", message: "Not a member" }, 403)), "https://app.test/api");
    services.queryClient.setQueryData(["session"], mockSession);
    services.queryClient.setQueryData(queryKeys.exportJob(ORG, createdExport.id), createdExport);
    services.queryClient.setQueryData(queryKeys.auditEvents(ORG), { pages: [auditFirstPage], pageParams: [null] });
    render(<ServicesContext value={services}><QueryClientProvider client={services.queryClient}><Exports /></QueryClientProvider></ServicesContext>);
    await waitFor(() => expect(navigation).toHaveBeenCalledWith("/"));
    expect(services.queryClient.getQueryData(queryKeys.exports(ORG))).toBeUndefined();
    expect(services.queryClient.getQueryData(queryKeys.exportJob(ORG, createdExport.id))).toBeUndefined();
    expect(services.queryClient.getQueryData(queryKeys.auditEvents(ORG))).toBeUndefined();
    services.queryClient.clear();
  });
});

describe("exports", () => {
  it("useExports pages by next_cursor", async () => {
    const first = { ...exportsPage, next_cursor: "cursor-2" };
    const { sent, wrapper } = setup((_path, count) => asJson(count === 1 ? first : exportsPage));
    const { result } = renderHook(() => useExports(ORG), { wrapper });
    await waitFor(() => expect(result.current.data?.pages).toHaveLength(1));
    expect(result.current.hasNextPage).toBe(true);
    await act(async () => { await result.current.fetchNextPage(); });
    expect(sent.map((item) => item.search)).toEqual(["?limit=20", "?limit=20&cursor=cursor-2"]);
    await waitFor(() => expect(result.current.data?.pages).toHaveLength(2));
    expect(result.current.hasNextPage).toBe(exportsPage.next_cursor !== null);
  });

  describe("useExportJob", () => {
    beforeEach(() => { vi.useFakeTimers({ shouldAdvanceTime: true }); });
    const queued = exportJobOf("export-queued");
    const steps = [queued, { ...queued, state: "running" as const }, { ...exportJobOf("export-ready"), id: queued.id }];
    const polls = (sent: readonly Sent[]) => sent.filter((item) => item.path.endsWith(queued.id)).length;

    it("polls every 10 s while the job runs and stops when it settles", async () => {
      const { sent, wrapper } = setup((_path, count) => asJson(steps[Math.min(count, steps.length) - 1]));
      const { result } = renderHook(() => useExportJob(ORG, queued.id), { wrapper });
      await waitFor(() => expect(result.current.data?.state).toBe("queued"));
      await wait(EXPORT_POLL_MS * 2);
      await waitFor(() => expect(result.current.data?.state).toBe("ready"));
      const settled = polls(sent);
      await wait(EXPORT_POLL_MS * 5);
      expect(polls(sent)).toBe(settled);
    });

    it("does not poll a hidden tab", async () => {
      const { sent, wrapper } = setup(() => asJson(queued));
      const { result } = renderHook(() => useExportJob(ORG, queued.id), { wrapper });
      await waitFor(() => expect(result.current.data?.state).toBe("queued"));
      act(() => { focusManager.setFocused(false); });
      const hiddenAt = polls(sent);
      await wait(EXPORT_POLL_MS * 3);
      expect(polls(sent)).toBe(hiddenAt);
    });

    it("asks nothing without a job", async () => {
      const { sent, wrapper } = setup(() => asJson(queued));
      renderHook(() => useExportJob(ORG, null), { wrapper });
      await wait(EXPORT_POLL_MS);
      expect(sent).toEqual([]);
    });
  });

  it("createExport stores the job and reads the list again", async () => {
    const { sent, services, queryClient } = setup(() => asJson(createdExport, 202));
    queryClient.setQueryData(queryKeys.exports(ORG), { pages: [exportsPage], pageParams: [null] });
    await expect(createExport(services, PROJECT, createdExport.request)).resolves.toEqual(createdExport);
    expect(sent[0]).toMatchObject({ method: "POST", path: `/v1/orgs/${ORG}/projects/${PROJECT.projectId}/exports` });
    expect(queryClient.getQueryData(queryKeys.exportJob(ORG, createdExport.id))).toEqual(createdExport);
    expect(queryClient.getQueryState(queryKeys.exports(ORG))?.isInvalidated).toBe(true);
  });

  it("the organization's limit goes through useAction: a cooldown and the reason", async () => {
    const { services, wrapper } = setup(() => errorAnswer("err-export-two-running"));
    const { result } = renderHook(() => useAction(), { wrapper });
    await act(async () => { await result.current.run(async () => { await createExport(services, PROJECT, createdExport.request); }); });
    expect(result.current.error).toBeInstanceOf(ApiError);
    expect(result.current.remaining).toBeGreaterThan(0);
    expect(actionErrorText(result.current.error, "createExport")).toBe("Лимит экспортов организации: не больше 2 идущих одновременно и 20 за сутки. Повторите позже.");
  });

  it("the file is a link to the API, not a fetch", () => {
    expect(exportFileHref(ORG, "exp_01jfdc0000e00800000000x004")).toBe(`/api/v1/orgs/${ORG}/exports/exp_01jfdc0000e00800000000x004/file`);
  });
});

describe("property registry", () => {
  const settings = { config_version: 2 };

  function seed(queryClient: QueryClient) {
    queryClient.setQueryData(queryKeys.propertyKeys(SCOPE), propertyKeyRegistry);
    queryClient.setQueryData(queryKeys.propertyKeys({ ...PROJECT, environment: "staging" }), propertyKeyRegistry);
    queryClient.setQueryData(queryKeys.projectSettings(PROJECT), { settings, etag: "\"2\"" });
  }
  const invalidated = (queryClient: QueryClient) => [
    queryClient.getQueryState(queryKeys.propertyKeys(SCOPE))?.isInvalidated,
    queryClient.getQueryState(queryKeys.propertyKeys({ ...PROJECT, environment: "staging" }))?.isInvalidated,
    queryClient.getQueryState(queryKeys.projectSettings(PROJECT))?.isInvalidated,
  ];

  it.each([["approve", approvePropertyKey], ["deny", denyPropertyKey]] as const)("%s reads the registry of both environments and the settings again", async (action, change) => {
    const { sent, services, queryClient } = setup(() => asJson(settings));
    seed(queryClient);
    await change(services, PROJECT, "referral_code");
    expect(sent).toEqual([{ method: "POST", path: `/v1/orgs/${ORG}/projects/${PROJECT.projectId}/properties/referral_code/${action}`, search: "" }]);
    expect(invalidated(queryClient)).toEqual([true, true, true]);
  });

  it("requestPropertyDeletion stores the operation and reads the registry, reports and dimensions again", async () => {
    const created = propertyDeletionOf("property-deletion-created");
    const { sent, services, queryClient } = setup(() => asJson(created, 202));
    seed(queryClient);
    const breakdown = queryKeys.report({ ...PROJECT, environment: "staging" }, "breakdown", { dimension: "prop:coupon" });
    const dimensions = queryKeys.report(SCOPE, "dimensions", {});
    queryClient.setQueryData(breakdown, { rows: [] });
    queryClient.setQueryData(dimensions, { items: [] });
    queryClient.setQueryData(queryKeys.goals(PROJECT), { items: [] });
    await expect(requestPropertyDeletion(services, PROJECT, created.keys)).resolves.toEqual(created);
    expect(sent[0]).toMatchObject({ method: "POST", path: `/v1/orgs/${ORG}/projects/${PROJECT.projectId}/property-deletions` });
    expect(queryClient.getQueryData(queryKeys.propertyDeletion(PROJECT, created.id))).toEqual(created);
    expect(invalidated(queryClient)).toEqual([true, true, true]);
    expect([breakdown, dimensions].map((key) => queryClient.getQueryState(key)?.isInvalidated)).toEqual([true, true]);
    expect(queryClient.getQueryState(queryKeys.goals(PROJECT))?.isInvalidated).toBe(false);
  });

  it("polls a deletion every 10 s until completed", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const steps = ["property-deletion-created", "property-deletion-purging", "property-deletion-verifying", "property-deletion-completed"].map(propertyDeletionOf);
    const id = steps[0]?.id ?? "";
    const { sent, wrapper } = setup((_path, count) => asJson({ ...steps[Math.min(count, steps.length) - 1], id }));
    const { result } = renderHook(() => usePropertyDeletion(PROJECT, id), { wrapper });
    await waitFor(() => expect(result.current.data?.state).toBe("hidden"));
    await wait(PROPERTY_DELETION_POLL_MS * 3);
    await waitFor(() => expect(result.current.data?.state).toBe("completed"));
    const settled = sent.length;
    await wait(PROPERTY_DELETION_POLL_MS * 5);
    expect(sent).toHaveLength(settled);
  });
});

describe("useRealtime", () => {
  it("keeps the last answer on screen when a refresh fails", async () => {
    const { wrapper } = setup((_path, count) => (count === 1 ? asJson(realtimeWindow) : errorAnswer("err-realtime-restoring")));
    // Read `error` while rendering: react-query re-renders only for the fields a render used.
    const { result } = renderHook(() => { const { data, error, refetch } = useRealtime(SCOPE); return { data, error, refetch }; }, { wrapper });
    await waitFor(() => expect(result.current.data).toEqual(realtimeWindow));
    await act(async () => { await result.current.refetch(); });
    await waitFor(() => expect(result.current.error).toBeInstanceOf(ApiError));
    expect(result.current.data).toEqual(realtimeWindow);
  });

  it("reads every minute, later when Retry-After says so", () => {
    expect(realtimeInterval(null)).toBe(REALTIME_POLL_MS);
    expect(realtimeInterval(new ApiError(503, "reports_restoring", "restoring", { retryAfterMs: 30_000 }))).toBe(REALTIME_POLL_MS);
    expect(realtimeInterval(new ApiError(503, "reports_restoring", "restoring", { retryAfterMs: 120_000 }))).toBe(120_000);
  });

  it("polls every minute and not in a hidden tab", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const { sent, wrapper } = setup(() => asJson(realtimeWindow));
    const { result } = renderHook(() => useRealtime(SCOPE), { wrapper });
    await waitFor(() => expect(result.current.data).toEqual(realtimeWindow));
    expect(sent[0]?.search).toBe("?environment=production");
    await wait(REALTIME_POLL_MS);
    await waitFor(() => expect(sent).toHaveLength(2));
    act(() => { focusManager.setFocused(false); });
    await wait(REALTIME_POLL_MS * 3);
    expect(sent).toHaveLength(2);
  });
});
