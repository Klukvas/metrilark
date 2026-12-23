// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { IntegrationScreen } from "@/app/o/[org]/p/[project]/integration/integration-screen";
import { StepUpProvider } from "@/lib/actions/step-up";
import { createApiClient } from "@/lib/api/client";
import type { components } from "@/lib/api/schema.gen";
import { ingestOriginFrom, type IngestOrigin } from "@/lib/integration/ingest-origin";
import { CacheEpoch } from "@/lib/query/epoch";
import { ServicesContext, type AppServices } from "@/lib/services";
import type { ReportState } from "@/lib/url/report-state";

import { mockEnvironments } from "../../fixtures/dto/auth-management";
import { productionServerToken } from "../../fixtures/dto/diagnostic-token";
import { diagnostics } from "../../fixtures/dto/diagnostics";
import { settingsWithDomains } from "../../fixtures/dto/project-settings";
import { MOCK_ORG_ID, mockProjectsByOrg, mockSession } from "../../fixtures/dto/session";

/**
 * The assembled connection screen (4-03 S7): one diagnostics query for the
 * whole screen, the blocks in the plan's order, the role from
 * `listOrganizations`, the domains' failure on the screen, and a missing
 * ingest origin that takes away only the snippets.
 */

vi.mock("@/components/shell/context-bar", () => ({
  ContextBar: ({ state, onChange, hasPeriod = true, hasCompare = true }: {
    readonly state: ReportState; readonly onChange: (next: ReportState) => void; readonly hasPeriod?: boolean; readonly hasCompare?: boolean;
  }) => <div>
    <button type="button" onClick={() => onChange({ ...state, environment: "staging" })}>Среда staging</button>
    {hasPeriod ? <span>Период</span> : null}
    {hasCompare ? <span>Сравнить с прошлым периодом</span> : null}
  </div>,
}));
vi.mock("@/lib/url/use-report-state", async () => {
  const { useState } = await import("react");
  const { DEFAULT_REPORT_STATE } = await import("@/lib/url/report-state");
  return {
    useReportState: () => {
      const [state, setState] = useState(DEFAULT_REPORT_STATE);
      const [stack, setStack] = useState<"js" | "nextjs" | "server">("js");
      return { state, stack, update: (next: ReportState, change?: { readonly stack?: "js" | "nextjs" | "server" }) => { setState(next); if (change?.stack) setStack(change.stack); } };
    },
  };
});

type Role = components["schemas"]["Role"];
type Answer = (request: Request) => Response | undefined;

const [PROJECT] = mockProjectsByOrg[MOCK_ORG_ID]?.items ?? [];
if (!PROJECT) throw new Error("The shared project is missing");
const INGEST = ingestOriginFrom({ METRILARK_INGEST_ORIGIN: "https://ingest.example.com" });
const notChecked = diagnostics.cases.find((item) => item.id === "diag-not-checked")?.response;
if (!notChecked) throw new Error("Missing diagnostics fixture");

function organizationsAs(role: Role) {
  return { items: mockSession.organizations.map((item) => (item.id === MOCK_ORG_ID ? { ...item, role } : item)) };
}

function setup({ role = "owner", ingestOrigin = INGEST, answer = () => undefined }: { role?: Role; ingestOrigin?: IngestOrigin | null; answer?: Answer } = {}) {
  const paths: string[] = [];
  const fetchImpl = (request: Request): Promise<Response> => {
    const url = new URL(request.url);
    paths.push(`${request.method} ${url.pathname.replace(/^\/api\/v1\/orgs\/[^/]+\/projects\/[^/]+/, "")}${url.search}`);
    const chosen = answer(request);
    if (chosen) return Promise.resolve(chosen);
    if (url.pathname === "/api/v1/orgs") return Promise.resolve(Response.json(organizationsAs(role)));
    if (url.pathname.endsWith("/projects")) return Promise.resolve(Response.json(mockProjectsByOrg[MOCK_ORG_ID]));
    if (url.pathname.endsWith("/environments")) return Promise.resolve(Response.json(mockEnvironments));
    if (url.pathname.endsWith("/settings")) return Promise.resolve(Response.json(settingsWithDomains, { headers: { ETag: "\"7\"" } }));
    if (url.pathname.endsWith("/diagnostics")) return Promise.resolve(Response.json({ ...notChecked, environment: url.searchParams.get("environment") ?? "production" }));
    if (url.pathname.endsWith("/diagnostics/token")) return Promise.resolve(Response.json(productionServerToken, { status: 201, headers: { "Cache-Control": "no-store" } }));
    return Promise.resolve(Response.json({ code: "not_found", message: "Нет." }, { status: 404 }));
  };
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const services: AppServices = { api: createApiClient(fetchImpl, "https://app.test/api"), queryClient, epoch: new CacheEpoch(), csrfTokenRef: { current: null }, loseAccess: vi.fn() };
  const wrapper = ({ children }: { readonly children: ReactNode }) => <ServicesContext value={services}><QueryClientProvider client={queryClient}><StepUpProvider>{children}</StepUpProvider></QueryClientProvider></ServicesContext>;
  render(<IntegrationScreen organizationId={MOCK_ORG_ID} projectId={PROJECT?.id ?? ""} ingestOrigin={ingestOrigin} />, { wrapper });
  return { paths };
}

const settle = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 30)); });
const statusHeading = () => screen.findByRole("heading", { name: "Проверок ещё не было" });

beforeEach(() => { vi.spyOn(window, "open").mockReturnValue(null); });
afterEach(() => { cleanup(); vi.restoreAllMocks(); });

describe("IntegrationScreen", () => {
  it("shows status, install steps and the check in order, asking the diagnostics once", async () => {
    const { paths } = setup();
    await statusHeading();
    await screen.findByTestId("snippet-code");
    await settle();
    const headings = screen.getAllByRole("heading", { level: 2 }).map((item) => item.textContent ?? "");
    const order = ["Проверок ещё не было", "Как подключить события", "Проверка подключения"].map((name) => headings.findIndex((text) => text.startsWith(name)));
    expect(order.every((index) => index >= 0)).toBe(true);
    expect(order).toEqual(order.toSorted((left, right) => left - right));
    expect(paths.filter((path) => path.startsWith("GET /diagnostics"))).toEqual(["GET /diagnostics?environment=production"]);
    expect(screen.queryByText(/появятся после публикации SDK/)).toBeNull();
  });

  it("offers neither a period nor a comparison: the screen has its own 24 hours; the environment stays", async () => {
    setup();
    await statusHeading();
    // The bar itself is stubbed here; context-bar.test.tsx shows what these flags hide.
    expect(screen.queryByText("Период")).toBeNull();
    expect(screen.queryByText("Сравнить с прошлым периодом")).toBeNull();
    expect(screen.getByRole("button", { name: "Среда staging" })).toBeTruthy();
  });

  it("a viewer reads the status and the code but neither issues a token nor rotates the id", async () => {
    setup({ role: "viewer" });
    await statusHeading();
    await screen.findByText("Проверку запускает администратор.");
    expect(screen.queryByRole("button", { name: /токен/ })).toBeNull();
    expect(screen.queryByRole("button", { name: "Сменить публичный идентификатор" })).toBeNull();
  });

  it("an owner may issue a token and rotate the id", async () => {
    setup();
    await screen.findByRole("button", { name: "Выдать токен для сервера" });
    await screen.findByRole("button", { name: "Сменить публичный идентификатор" });
  });

  it("without the ingest origin only the code is unavailable: status and check stay", async () => {
    setup({ ingestOrigin: null });
    await statusHeading();
    await screen.findByText(/Адрес приёма событий не настроен/);
    expect(screen.queryByTestId("snippet-code")).toBeNull();
    expect(await screen.findByRole("button", { name: "Выдать токен для сервера" })).toBeTruthy();
  });

  it("a failed domains read is shown on the screen with a repeat; the rest keeps working", async () => {
    let failing = true;
    setup({ answer: (request) => (failing && new URL(request.url).pathname.endsWith("/settings") ? Response.json({ code: "internal_error", message: "x" }, { status: 500 }) : undefined) });
    await statusHeading();
    const check = screen.getByRole("region", { name: "Проверка подключения" });
    const alert = await within(check).findByRole("alert");
    expect(alert.textContent).toMatch(/Не удалось загрузить домены проекта/);
    failing = false;
    fireEvent.click(within(alert).getByRole("button", { name: "Повторить" }));
    expect(await within(check).findByRole("button", { name: /токен и открыть сайт/ })).toBeTruthy();
  });

  it("a new environment drops the shown server token and asks that environment's diagnostics", async () => {
    const { paths } = setup();
    fireEvent.click(await screen.findByRole("button", { name: "Выдать токен для сервера" }));
    await screen.findByLabelText("Токен для сервера");
    fireEvent.click(screen.getByRole("button", { name: "Среда staging" }));
    await waitFor(() => expect(screen.queryByLabelText("Токен для сервера")).toBeNull());
    expect(document.body.innerHTML).not.toContain(productionServerToken.token);
    await waitFor(() => expect(paths).toContain("GET /diagnostics?environment=staging"));
  });

  it("the stack radio group switches the instruction", async () => {
    setup();
    await screen.findByTestId("snippet-code");
    fireEvent.click(screen.getByRole("radio", { name: "Сервер (Node)" }));
    await waitFor(() => expect(screen.getByRole("radio", { name: "Сервер (Node)" }).getAttribute("aria-checked")).toBe("true"));
    expect(screen.getByTestId("snippet-code").textContent).toMatch(/ingest\.example\.com/);
  });
});
