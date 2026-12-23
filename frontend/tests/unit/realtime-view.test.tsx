// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { RealtimeView } from "@/components/realtime/realtime-view";
import { createApiClient } from "@/lib/api/client";
import { CacheEpoch } from "@/lib/query/epoch";
import type { RealtimeReport } from "@/lib/reports/realtime-format";
import { REALTIME_POLL_MS } from "@/lib/reports/realtime-query";
import { ServicesContext, type AppServices } from "@/lib/services";

import { HOSTILE_MARKUP_SELECTOR, HOSTILE_STRINGS } from "../../e2e-shared/hostile-strings";
import { allErrorCases } from "../../fixtures/dto/errors";
import { realtimeNoWatermark, realtimeWindow } from "../../fixtures/dto/realtime";
import { mockSession } from "../../fixtures/dto/session";
import { expectNoAxeViolations } from "./support/axe";

const ORG = mockSession.organizations[0]?.id ?? "missing-fixture";
const SCOPE = { organizationId: ORG, projectId: realtimeWindow.scope.project_id, environment: "production" } as const;
const TIMEZONE = "UTC";

interface Sent { readonly path: string; readonly search: string }

function setup(answer: (count: number) => Response) {
  const sent: Sent[] = [];
  const fetchImpl = vi.fn((request: Request) => {
    const url = new URL(request.url);
    sent.push({ path: url.pathname.replace(/^\/api/, ""), search: url.search });
    return Promise.resolve(answer(sent.length));
  });
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const services: AppServices = { api: createApiClient(fetchImpl, "https://app.test/api"), queryClient, epoch: new CacheEpoch(), csrfTokenRef: { current: null }, loseAccess: vi.fn() };
  const view = () => render(<ServicesContext value={services}><QueryClientProvider client={queryClient}><RealtimeView scope={SCOPE} timezone={TIMEZONE} /></QueryClientProvider></ServicesContext>);
  return { sent, view };
}

function errorAnswer(id: string): Response {
  const found = allErrorCases.find((item) => item.id === id);
  if (found === undefined) throw new Error(`The error fixture ${id} is missing`);
  return Response.json(found.response, { status: found.status, headers: found.headers });
}

afterEach(() => { cleanup(); vi.useRealTimers(); });

describe("RealtimeView", () => {
  it("realtime-window: 30 minutes, the window, the lag and the tops", async () => {
    const { sent, view } = setup(() => Response.json(realtimeWindow));
    const { container } = view();
    expect(await screen.findByRole("img", { name: /Просмотры по минутам с 11:49 до 12:18/u })).toBeTruthy();
    expect(screen.getByRole("status").textContent).toBe("Обновлено 12:20");
    expect(container.textContent).toContain("Окно 11:49–12:19 · данные отстают на 1 мин.");
    const rows = within(screen.getByRole("table", { name: "Просмотры по минутам" })).getAllByRole("row");
    expect(rows).toHaveLength(realtimeWindow.minutes.length + 1);
    const total = realtimeWindow.minutes.reduce((sum, minute) => sum + (minute.pageviews ?? 0), 0);
    expect(container.textContent).toContain(`${total} просмотров`);
    for (const page of realtimeWindow.pages) expect(screen.getAllByText(page.path).length).toBeGreaterThan(0);
    expect(sent[0]).toEqual({ path: `/v1/orgs/${ORG}/projects/${SCOPE.projectId}/reports/realtime`, search: "?environment=production" });
    await expectNoAxeViolations(container);
  });

  it("D-8: the bars use the chart-1 token, which tokens.test.ts holds at 3:1 on every background in both themes", async () => {
    const { view } = setup(() => Response.json(realtimeWindow));
    view();
    const chart = await screen.findByRole("img", { name: /Просмотры по минутам/u });
    expect(chart.getAttribute("class")).toContain("text-chart-1");
    expect(chart.getAttribute("class")).not.toContain("text-primary");
  });

  it("realtime-no-watermark: «Данных пока нет», no chart", async () => {
    const { view } = setup(() => Response.json(realtimeNoWatermark));
    view();
    expect(await screen.findByText("Данных пока нет: первые события ещё обрабатываются. Экран обновится сам.")).toBeTruthy();
    expect(screen.queryByRole("img")).toBeNull();
  });

  it("a minute under a data gap is «Данные недоступны», not zero", async () => {
    const minutes = realtimeWindow.minutes.map((minute, index) => (index === 3 ? { minute: minute.minute, pageviews: null, reason: "data_unavailable" as const } : minute));
    const gap = { from: minutes[3]?.minute ?? "", to: minutes[4]?.minute ?? "", reason: "restore_backup_older_than_replay" as const };
    const { view } = setup(() => Response.json({ ...realtimeWindow, minutes, data_gaps: [gap] } satisfies RealtimeReport));
    const { container } = view();
    expect(await screen.findByRole("img", { name: /1 мин\. без данных/u })).toBeTruthy();
    expect(within(screen.getByRole("row", { name: /11:52/u })).getByText("Данные недоступны")).toBeTruthy();
    expect(container.textContent).toContain("Данные недоступны с 11:52 до 11:53");
  });

  it("503 reports_restoring: the restore, not an empty screen", async () => {
    const { view } = setup(() => errorAnswer("err-realtime-restoring"));
    view();
    expect(await screen.findByText(/Отчёты восстанавливаются после сбоя/u)).toBeTruthy();
    expect(screen.queryByRole("img")).toBeNull();
  });

  it("429 of the report queue: a wait, not zero", async () => {
    const { view } = setup(() => Response.json({ code: "rate_limited", message: "later", scope: "organization" }, { status: 429, headers: { "Retry-After": "120" } }));
    view();
    expect(await screen.findByRole("button", { name: /Повторить/u })).toBeTruthy();
    expect(screen.queryByText(/просмотров/u)).toBeNull();
  });

  it("a refresh keeps focus where it was and the environment it had", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const later = { ...realtimeWindow, generated_at: "2026-11-11T12:21:00Z" };
    const { sent, view } = setup((count) => Response.json(count === 1 ? realtimeWindow : later));
    view();
    const summary = await screen.findByText("Таблица по минутам");
    fireEvent.click(summary);
    summary.focus();
    await act(async () => { await vi.advanceTimersByTimeAsync(REALTIME_POLL_MS); });
    await waitFor(() => expect(screen.getByRole("status").textContent).toBe("Обновлено 12:21"));
    expect(document.activeElement).toBe(summary);
    expect(summary.closest("details")?.open).toBe(true);
    expect(sent.map((item) => item.search)).toEqual(["?environment=production", "?environment=production"]);
  });

  it("hostile paths and sources are text", async () => {
    const pages = HOSTILE_STRINGS.map((item, index) => ({ path: item.value, pageviews: 10 - index }));
    const sources = [...HOSTILE_STRINGS.map((item, index) => ({ referrer_source: item.value, pageviews: 10 - index })), { referrer_source: null, pageviews: 1 }];
    const { view } = setup(() => Response.json({ ...realtimeWindow, pages, sources } satisfies RealtimeReport));
    const { container } = view();
    await screen.findByText("Страницы");
    for (const item of HOSTILE_STRINGS) expect(container.textContent?.split(item.visible).length).toBe(3);
    expect(container.querySelector(HOSTILE_MARKUP_SELECTOR)).toBeNull();
    expect(container.querySelector("a")).toBeNull();
    expect(screen.getByText("Прямые заходы")).toBeTruthy();
  });
});
