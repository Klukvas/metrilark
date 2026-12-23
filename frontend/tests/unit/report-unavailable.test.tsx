// @vitest-environment jsdom
import { Blob as NodeBlob } from "node:buffer";

import { QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";

import { IntegrationScreen } from "@/app/o/[org]/p/[project]/integration/integration-screen";
import { StepUpProvider } from "@/lib/actions/step-up";
import { SessionWatcher } from "@/lib/session/session-watcher";
import { createServices, ServicesContext } from "@/lib/services";
import { mockEnvironments } from "../../fixtures/dto/auth-management";
import { settingsWithDomains } from "../../fixtures/dto/project-settings";
import { MOCK_ORG_ID, mockProjectsByOrg, mockSession } from "../../fixtures/dto/session";

/** The connection screen's other blocks (4-03 S7) answer, so only the diagnostics' state is under test. */
function otherBlocks(request: Request): Response {
  const pathname = new URL(request.url).pathname;
  if (pathname.endsWith("/environments")) return Response.json(mockEnvironments);
  if (pathname.endsWith("/settings")) return Response.json(settingsWithDomains, { headers: { ETag: "\"7\"" } });
  if (pathname === "/api/v1/orgs") return Response.json({ items: mockSession.organizations });
  return Response.json(mockProjectsByOrg[MOCK_ORG_ID]);
}

vi.mock("@/components/shell/context-bar", () => ({ ContextBar: () => null }));
vi.mock("@/lib/url/use-report-state", () => ({ useReportState: () => ({ state: { environment: "production" }, update: vi.fn() }) }));

afterEach(() => { cleanup(); vi.useRealTimers(); vi.unstubAllGlobals(); vi.restoreAllMocks(); });

it("keeps a real report loading throughout automatic GET retries, then shows a report error without empty data", async () => {
  vi.useFakeTimers();
  vi.spyOn(Math, "random").mockReturnValue(0);
  // Native Response consumes native Blob bodies; jsdom's Blob lacks that API.
  vi.stubGlobal("Blob", NodeBlob);
  const diagnostics = vi.fn(() => Promise.resolve(Response.json({ code: "temporarily_unavailable", message: "internal" }, { status: 503 })));
  const fetcher = vi.fn((request: Request) => new URL(request.url).pathname.endsWith("/diagnostics")
    ? diagnostics()
    : Promise.resolve(otherBlocks(request)));
  const services = createServices(fetcher, "https://app.test/api");
  const project = mockProjectsByOrg[MOCK_ORG_ID]?.items[0];
  if (!project) throw new Error("Missing project fixture");
  const view = render(<ServicesContext value={services}><QueryClientProvider client={services.queryClient}><StepUpProvider><IntegrationScreen organizationId={MOCK_ORG_ID} projectId={project.id} ingestOrigin={null} /></StepUpProvider></QueryClientProvider></ServicesContext>);
  const advance = async (milliseconds: number) => { await act(async () => { await vi.advanceTimersByTimeAsync(milliseconds); }); };
  const expectLoading = () => {
    expect(screen.getByRole("status", { name: "Загрузка диагностики" }).getAttribute("aria-busy")).toBe("true");
    expect(screen.queryByRole("alert")).toBeNull();
    expect(screen.queryByText(/Нет событий за 24 часа|Активных проверок нет|Состояние загружено|Пока ничего нет/)).toBeNull();
  };
  try {
    await advance(10);
    expect(diagnostics).toHaveBeenCalledTimes(1);
    expectLoading();
    for (const attempts of [2, 3]) {
      await advance(1_000);
      expect(diagnostics).toHaveBeenCalledTimes(attempts);
      expectLoading();
    }
    await advance(1_000);
    expect(diagnostics).toHaveBeenCalledTimes(4);
    // Query observers schedule their final render after the fetch promise settles.
    await advance(10);
    // The status block shows the shared report states (4-03 S5, `DataBlock`): a 503 without Retry-After is «Временно недоступно».
    expect(screen.getByRole("alert").textContent).toContain("Временно недоступно");
    expect(screen.getByRole("button", { name: "Повторить" })).toBeTruthy();
    expect(screen.queryByRole("status", { name: "Загрузка диагностики" })).toBeNull();
    expect(screen.queryByText(/Нет событий за 24 часа|Активных проверок нет|Состояние загружено|Пока ничего нет/)).toBeNull();
  } finally {
    view.unmount();
    services.queryClient.clear();
  }
});

it("shows a general session error even while mounted alongside a report screen", async () => {
  vi.useFakeTimers();
  vi.spyOn(Math, "random").mockReturnValue(0);
  vi.stubGlobal("Blob", NodeBlob);
  const fetcher = vi.fn((request: Request) => {
    const pathname = new URL(request.url).pathname;
    if (pathname.endsWith("/diagnostics")) return new Promise<Response>((_resolve, reject) => {
      request.signal.addEventListener("abort", () => reject(new DOMException("Aborted", "AbortError")), { once: true });
    });
    return Promise.resolve(pathname.endsWith("/session")
      ? Response.json({ code: "temporarily_unavailable", message: "internal" }, { status: 503 })
      : otherBlocks(request));
  });
  const services = createServices(fetcher, "https://app.test/api");
  const project = mockProjectsByOrg[MOCK_ORG_ID]?.items[0];
  if (!project) throw new Error("Missing project fixture");
  // Leave diagnostics pending: the session banner belongs to the session request,
  // even when the current screen is a report.
  const view = render(<ServicesContext value={services}><QueryClientProvider client={services.queryClient}><StepUpProvider><IntegrationScreen organizationId={MOCK_ORG_ID} projectId={project.id} ingestOrigin={null} /></StepUpProvider><SessionWatcher /></QueryClientProvider></ServicesContext>);
  try {
    await act(async () => { await vi.advanceTimersByTimeAsync(3_010); });
    await act(async () => { await vi.advanceTimersByTimeAsync(10); });
    expect(screen.getByRole("alert").textContent).toBe("Сервис временно недоступенПовторить");
    expect(screen.queryByText("Отчёты временно недоступны.")).toBeNull();
  } finally {
    view.unmount();
    services.queryClient.clear();
  }
});
