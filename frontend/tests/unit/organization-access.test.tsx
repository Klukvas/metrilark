// @vitest-environment jsdom
import { QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";

import { ErrorBlock } from "@/components/states";
import { OrganizationSettings } from "@/components/management/organization-settings";
import { StepUpProvider } from "@/lib/actions/step-up";
import { useAction } from "@/lib/actions/use-action";
import { unwrap } from "@/lib/api/client";
import { guardEpoch, StaleEpochError } from "@/lib/query/epoch";
import { useProjects } from "@/lib/queries";
import { createServices, ServicesContext, useServices, type AppServices } from "@/lib/services";
import { SESSION_CHANNEL } from "@/lib/session/broadcast";
import type * as AccessLoss from "@/lib/session/access-loss";
import { SessionWatcher } from "@/lib/session/session-watcher";
import { mockSession } from "../../fixtures/dto/session";

const navigation = vi.hoisted(() => vi.fn());
vi.mock("@/lib/session/access-loss", async (importOriginal) => {
  const actual = await importOriginal<typeof AccessLoss>();
  return { ...actual, handleAccessLoss: (reason: Parameters<typeof actual.handleAccessLoss>[0], deps: Parameters<typeof actual.handleAccessLoss>[1], options: Parameters<typeof actual.handleAccessLoss>[2]) => actual.handleAccessLoss(reason, { ...deps, navigate: navigation }, options) };
});

const OWN = mockSession.organizations[0]?.id ?? "missing-fixture";
const FOREIGN = "org_01j3tw4000e008000000000099";
const notices = vi.fn();
const channels = new Set<TestChannel>();
class TestChannel {
  onmessage: ((event: MessageEvent<unknown>) => void) | null = null;
  constructor(readonly name: string) { channels.add(this); }
  postMessage(data: unknown) {
    notices(data);
    for (const channel of channels) {
      if (channel !== this && channel.name === this.name) channel.onmessage?.(new MessageEvent("message", { data }));
    }
  }
  close() { channels.delete(this); }
}

const servicesToClear: AppServices[] = [];
function tab(fetcher: (request: Request) => Promise<Response> = () => Promise.resolve(Response.json(mockSession)), seedSession = true) {
  const services = createServices(fetcher, "https://app.test/api");
  servicesToClear.push(services);
  if (seedSession) services.queryClient.setQueryData(["session"], mockSession);
  return services;
}
function Tab({ services, children }: { readonly services: AppServices; readonly children: ReactNode }) {
  return <ServicesContext value={services}><QueryClientProvider client={services.queryClient}><StepUpProvider>{children}</StepUpProvider></QueryClientProvider></ServicesContext>;
}
function Projects({ organizationId }: { readonly organizationId: string }) {
  const query = useProjects(organizationId);
  return query.isError ? <ErrorBlock error={query.error} context="general" onRetry={() => void query.refetch()} /> : null;
}
function Mutation({ organizationId }: { readonly organizationId: string }) {
  const action = useAction();
  const { api } = useServices();
  return <><button onClick={() => void action.run(async () => { unwrap(await api.PATCH("/v1/orgs/{org_id}", { params: { path: { org_id: organizationId } }, body: { name: "Draft" } })); })}>Save</button>{action.error ? <ErrorBlock error={action.error} onRetry={() => undefined} /> : null}</>;
}
const denied = () => Promise.resolve(Response.json({ code: "not_member", message: "Not a member" }, { status: 403 }));

beforeEach(() => { vi.stubGlobal("BroadcastChannel", TestChannel); navigation.mockClear(); notices.mockClear(); });
afterEach(() => {
  cleanup();
  window.history.replaceState(null, "", "/");
  servicesToClear.forEach((services) => services.queryClient.clear());
  servicesToClear.length = 0;
  channels.clear();
  vi.unstubAllGlobals();
});

it.each(["query", "action", "mutation-cache"])("keeps a foreign organization %s denial local and preserves the other tab's draft", async (kind) => {
  const other = tab();
  other.queryClient.setQueryData(["private-draft"], { name: "Unfinished" });
  render(<Tab services={other}><SessionWatcher /><input aria-label="Draft" defaultValue="" /></Tab>);
  fireEvent.change(screen.getByRole("textbox", { name: "Draft" }), { target: { value: "Unsaved input" } });
  await waitFor(() => expect([...channels].some((channel) => channel.name === SESSION_CHANNEL)).toBe(true));
  const external = tab(denied);
  if (kind === "query") render(<Tab services={external}><Projects organizationId={FOREIGN} /></Tab>);
  else if (kind === "action") {
    render(<Tab services={external}><Mutation organizationId={FOREIGN} /></Tab>);
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
  } else {
    const mutation = external.queryClient.getMutationCache().build(external.queryClient, { mutationFn: async () => unwrap(await external.api.PATCH("/v1/orgs/{org_id}", { params: { path: { org_id: FOREIGN } }, body: { name: "Draft" } })) });
    await act(async () => { await expect(mutation.execute(undefined)).rejects.toMatchObject({ code: "not_member" }); });
  }
  if (kind !== "mutation-cache") await waitFor(() => expect(screen.getByRole("status").textContent).toContain("Нет доступа к этой организации"));
  expect(notices).not.toHaveBeenCalled();
  expect(navigation).not.toHaveBeenCalled();
  expect(screen.getByRole<HTMLInputElement>("textbox", { name: "Draft" }).value).toBe("Unsaved input");
  expect(other.queryClient.getQueryData(["private-draft"])).toEqual({ name: "Unfinished" });
  expect(other.epoch.current()).toBe(0);
  expect(external.epoch.current()).toBe(0);
});

it.each(["query", "action"])("broadcasts a %s denial after membership was confirmed in the current session", async (kind) => {
  const current = tab(denied);
  if (kind === "query") render(<Tab services={current}><Projects organizationId={OWN} /></Tab>);
  else {
    render(<Tab services={current}><Mutation organizationId={OWN} /></Tab>);
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
  }
  await waitFor(() => expect(notices).toHaveBeenCalledWith({ type: "access_changed" }));
  expect(notices).toHaveBeenCalledTimes(1);
  expect(current.epoch.current()).toBe(1);
  expect(navigation).toHaveBeenCalledWith("/");
});

it("retains confirmed session membership after a newer session removes it and its cache is evicted", async () => {
  const current = tab(denied);
  current.queryClient.setQueryData(["session"], { ...mockSession, organizations: [] });
  current.queryClient.removeQueries({ queryKey: ["session"] });
  await expect(current.queryClient.fetchQuery({ queryKey: ["org", OWN, "projects"], queryFn: async () => unwrap(await current.api.GET("/v1/orgs/{org_id}/projects", { params: { path: { org_id: OWN } } })) })).rejects.toMatchObject({ code: "not_member" });
  await waitFor(() => expect(notices).toHaveBeenCalledWith({ type: "access_changed" }));
  expect(current.epoch.current()).toBe(1);
});

it("uses a successful organization request as membership evidence even without session cache", async () => {
  let revoked = false;
  const current = tab(() => revoked ? denied() : Promise.resolve(Response.json({ items: [] })));
  current.queryClient.removeQueries({ queryKey: ["session"] });
  unwrap(await current.api.GET("/v1/orgs/{org_id}/projects", { params: { path: { org_id: FOREIGN } } }));
  revoked = true;
  await expect(current.queryClient.fetchQuery({ queryKey: ["org", FOREIGN, "projects"], queryFn: async () => unwrap(await current.api.GET("/v1/orgs/{org_id}/projects", { params: { path: { org_id: FOREIGN } } })) })).rejects.toMatchObject({ code: "not_member" });
  await waitFor(() => expect(notices).toHaveBeenCalledWith({ type: "access_changed" }));
});

it("handles revocation on settings PATCH after only the organization list confirmed membership", async () => {
  const fetcher = vi.fn((request: Request) => request.method === "GET"
    ? Promise.resolve(Response.json({ items: mockSession.organizations })) : denied());
  const current = tab(fetcher, false);
  current.queryClient.setQueryData(["private-draft"], "private data");
  render(<Tab services={current}><OrganizationSettings organizationId={OWN} /></Tab>);
  await screen.findByRole("button", { name: "Сохранить название" });
  expect(current.queryClient.getQueryData(["session"])).toBeUndefined();
  expect(fetcher.mock.calls.map(([request]) => new URL(request.url).pathname)).toEqual(["/api/v1/orgs"]);
  fireEvent.click(screen.getByRole("button", { name: "Сохранить название" }));
  await waitFor(() => expect(navigation).toHaveBeenCalledWith("/"));
  expect(fetcher.mock.calls.some(([request]) => request.method === "PATCH")).toBe(true);
  expect(notices).toHaveBeenCalledExactlyOnceWith({ type: "access_changed" });
  expect(current.queryClient.getQueryData(["private-draft"])).toBeUndefined();
  expect(current.queryClient.getQueryData(["organizations"])).toBeUndefined();
  expect(current.epoch.current()).toBe(1);
});

it.each(["scoped", "session", "organizations"])("reconsiders a suppressed denial when an earlier successful %s request arrives and never caches its data", async (source) => {
  let finish: (response: Response) => void = () => undefined;
  const fetcher = vi.fn((request: Request) => request.method === "GET"
    ? new Promise<Response>((resolve) => { finish = resolve; }) : denied());
  const current = tab(fetcher, false);
  current.queryClient.setQueryData(["private-draft"], "private data");
  const cachedResults: unknown[] = [];
  const key = source === "scoped" ? ["org", OWN, "projects"] : [source];
  current.queryClient.getQueryCache().subscribe(() => {
    const data = current.queryClient.getQueryData(key);
    if (data !== undefined) cachedResults.push(data);
  });
  const requestA = current.queryClient.fetchQuery({ queryKey: key, queryFn: guardEpoch(current.epoch, async (signal) => {
    if (source === "session") return unwrap(await current.api.GET("/session", { signal }));
    if (source === "organizations") return unwrap(await current.api.GET("/v1/orgs", { signal }));
    return unwrap(await current.api.GET("/v1/orgs/{org_id}/projects", { params: { path: { org_id: OWN } }, signal }));
  }),
  });
  // Attach before resolving A so both failure and success are observed safely.
  const outcomeA = requestA.then((data) => ({ data }), (error: unknown) => ({ error }));
  expect(fetcher).toHaveBeenCalledTimes(1);
  const requestB = current.queryClient.getMutationCache().build(current.queryClient, { mutationFn: async () =>
    unwrap(await current.api.PATCH("/v1/orgs/{org_id}", { params: { path: { org_id: OWN } }, body: { name: "Revoked" } })),
  });
  await expect(requestB.execute(undefined)).rejects.toMatchObject({ code: "not_member", wasOrganizationMember: false });
  expect(notices).not.toHaveBeenCalled();
  expect(navigation).not.toHaveBeenCalled();
  expect(current.queryClient.getQueryData(["session"])).toBeUndefined();
  finish(Response.json(source === "session" ? mockSession : source === "organizations"
    ? { items: mockSession.organizations } : { items: [{ id: "private-project" }] }));
  expect(await outcomeA).toHaveProperty("error");
  await waitFor(() => expect(navigation).toHaveBeenCalledWith("/"));
  expect(cachedResults).toEqual([]);
  expect(current.queryClient.getQueryData(key)).toBeUndefined();
  expect(current.queryClient.getQueryCache().getAll()).toHaveLength(0);
  expect(notices).toHaveBeenCalledExactlyOnceWith({ type: "access_changed" });
  expect(current.epoch.current()).toBeGreaterThan(0);
});

it.each(["scoped", "session", "organizations"])("keeps restored %s membership when a pre-denial success arrives later", async (source) => {
  let finish: (response: Response) => void = () => undefined;
  const restoredData = source === "session" ? mockSession : source === "organizations"
    ? { items: mockSession.organizations } : { items: [{ id: "restored-project" }] };
  const staleData = source === "session" ? { ...mockSession, csrf_token: "before-denial" } : source === "organizations"
    ? { items: mockSession.organizations.map((organization) => ({ ...organization, name: "Before denial" })) }
    : { items: [{ id: "stale-project" }] };
  const fetcher = vi.fn((request: Request) => {
    if (request.method !== "GET") return denied();
    return Promise.resolve(Response.json(restoredData));
  });
  const current = tab(fetcher, false);
  current.queryClient.setQueryData(["private-draft"], "private data");
  const read = async (signal: AbortSignal) => {
    if (source === "session") return unwrap(await current.api.GET("/session", { signal }));
    if (source === "organizations") return unwrap(await current.api.GET("/v1/orgs", { signal }));
    return unwrap(await current.api.GET("/v1/orgs/{org_id}/projects", { params: { path: { org_id: OWN } }, signal }));
  };
  const keyA = ["before-denial", source];
  const keyC = source === "scoped" ? ["org", OWN, "projects"] : [source];
  const cachedResults: unknown[] = [];
  current.queryClient.getQueryCache().subscribe(() => {
    const data = current.queryClient.getQueryData(keyA);
    if (data !== undefined) cachedResults.push(data);
  });
  // Hold only A at the transport boundary; C uses the same real API path.
  fetcher.mockImplementationOnce(() => new Promise<Response>((resolve) => { finish = resolve; }));
  const requestA = current.queryClient.fetchQuery({ queryKey: keyA, queryFn: guardEpoch(current.epoch, read) });
  const outcomeA = requestA.then((data) => ({ data }), (error: unknown) => ({ error }));
  expect(fetcher).toHaveBeenCalledTimes(1);
  const requestB = current.queryClient.getMutationCache().build(current.queryClient, { mutationFn: async () =>
    unwrap(await current.api.PATCH("/v1/orgs/{org_id}", { params: { path: { org_id: OWN } }, body: { name: "Revoked" } })),
  });
  await expect(requestB.execute(undefined)).rejects.toMatchObject({ code: "not_member", wasOrganizationMember: false });
  expect(current.epoch.current()).toBe(0);
  expect(notices).not.toHaveBeenCalled();
  expect(navigation).not.toHaveBeenCalled();
  await expect(current.queryClient.fetchQuery({ queryKey: keyC, queryFn: guardEpoch(current.epoch, read) })).resolves.toEqual(restoredData);
  const resultA = await act(async () => {
    finish(Response.json(staleData));
    return await outcomeA;
  });
  expect(resultA).toHaveProperty("error");
  expect(fetcher).toHaveBeenCalledTimes(3);
  expect(cachedResults).toEqual([]);
  expect(current.queryClient.getQueryData(keyA)).toBeUndefined();
  expect(current.queryClient.getQueryData(keyC)).toEqual(restoredData);
  expect(current.queryClient.getQueryData(["private-draft"])).toBe("private data");
  expect(current.epoch.current()).toBe(0);
  expect(notices).not.toHaveBeenCalled();
  expect(navigation).not.toHaveBeenCalled();
  expect(resultA).toHaveProperty("error", expect.any(StaleEpochError));
});

it("retains organization-list cache evidence without ever seeding the session", async () => {
  const current = tab(denied, false);
  current.queryClient.setQueryData(["organizations"], { items: mockSession.organizations });
  current.queryClient.removeQueries({ queryKey: ["organizations"] });
  const mutation = current.queryClient.getMutationCache().build(current.queryClient, { mutationFn: async () =>
    unwrap(await current.api.PATCH("/v1/orgs/{org_id}", { params: { path: { org_id: OWN } }, body: { name: "Revoked" } })),
  });
  await expect(mutation.execute(undefined)).rejects.toMatchObject({ code: "not_member", wasOrganizationMember: true });
  await waitFor(() => expect(navigation).toHaveBeenCalledWith("/"));
  expect(notices).toHaveBeenCalledExactlyOnceWith({ type: "access_changed" });
  expect(current.queryClient.getQueryData(["session"])).toBeUndefined();
});

it("rejects a scoped success consumed after a denial even when the cache query starts in the new epoch", async () => {
  let revoked = false;
  const current = tab(() => revoked ? denied() : Promise.resolve(Response.json({ items: [{ id: "private-project" }] })), false);
  const responseA = await current.api.GET("/v1/orgs/{org_id}/projects", { params: { path: { org_id: OWN } } });
  revoked = true;
  const mutation = current.queryClient.getMutationCache().build(current.queryClient, { mutationFn: async () =>
    unwrap(await current.api.PATCH("/v1/orgs/{org_id}", { params: { path: { org_id: OWN } }, body: { name: "Revoked" } })),
  });
  await expect(mutation.execute(undefined)).rejects.toMatchObject({ code: "not_member" });
  await waitFor(() => expect(navigation).toHaveBeenCalledWith("/"));
  const key = ["org", OWN, "projects"];
  await expect(current.queryClient.fetchQuery({ queryKey: key, queryFn: guardEpoch(current.epoch, () => Promise.resolve(unwrap(responseA))) })).rejects.toBeInstanceOf(StaleEpochError);
  expect(current.queryClient.getQueryData(key)).toBeUndefined();
  expect(notices).toHaveBeenCalledExactlyOnceWith({ type: "access_changed" });
});

it.each([OWN, FOREIGN])("classifies a late action by its requested organization %s after unmount and navigation", async (organizationId) => {
  let finish: (response: Response) => void = () => undefined;
  const current = tab(() => new Promise<Response>((resolve) => { finish = resolve; }));
  const view = render(<Tab services={current}><Mutation organizationId={organizationId} /></Tab>);
  fireEvent.click(screen.getByRole("button", { name: "Save" }));
  view.unmount();
  window.history.replaceState(null, "", `/o/${organizationId === OWN ? FOREIGN : OWN}/projects`);
  await act(async () => { finish(await denied()); });
  if (organizationId === OWN) await waitFor(() => expect(notices).toHaveBeenCalledWith({ type: "access_changed" }));
  else {
    expect(notices).not.toHaveBeenCalled();
    expect(navigation).not.toHaveBeenCalled();
    expect(current.epoch.current()).toBe(0);
  }
});

it("follows a real revocation notice in another tab without echoing it", async () => {
  const other = tab();
  other.queryClient.setQueryData(["private-draft"], "cached data");
  render(<Tab services={other}><SessionWatcher /></Tab>);
  const current = tab(denied);
  render(<Tab services={current}><Projects organizationId={OWN} /></Tab>);
  await waitFor(() => expect(navigation).toHaveBeenCalledTimes(2));
  expect(notices).toHaveBeenCalledExactlyOnceWith({ type: "access_changed" });
  expect(other.epoch.current()).toBe(1);
  expect(other.queryClient.getQueryData(["private-draft"])).toBeUndefined();
});

/* Deferred Playwright regression (do not run while slot C holds the gate):
 * 1. In one browser context open tab A at /o/<own-org>/settings. Fill
 *    "Название организации" without saving. Observe BroadcastChannel posts
 *    on "metrilark-session" in both tabs before application scripts start.
 * 2. Open tab B at /o/<foreign-org>/team, returning 403 not_member for its
 *    scoped reads, while /session keeps the same authz_version and memberships.
 *    Assert B shows "Нет доступа к этой организации", no access_changed was
 *    posted, A's URL and the unsaved field value both remain unchanged.
 * 3. Reload B into the own organization and wait for a successful scoped read
 *    and /session. Revoke membership (or intercept its next scoped request
 *    with 403 not_member), then submit or refetch in B. Assert exactly one
 *    access_changed post and full navigation to / in both tabs. A real changed
 *    authz_version must still trigger the existing access-loss behavior.
 */
