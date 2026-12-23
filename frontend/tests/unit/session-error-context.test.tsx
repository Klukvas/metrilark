// @vitest-environment jsdom
import { readFileSync } from "node:fs";
import path from "node:path";
import { Script } from "node:vm";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, render, screen, waitFor } from "@testing-library/react";
import * as React from "react";
import * as jsxRuntime from "react/jsx-runtime";
import ts from "typescript";
import { afterEach, describe, expect, it, vi } from "vitest";

import { HomeRedirect } from "@/app/home-redirect";
import { AccountShell } from "@/components/account/account-shell";
import * as states from "@/components/states";
import { createApiClient } from "@/lib/api/client";
import * as queries from "@/lib/queries";
import { CacheEpoch } from "@/lib/query/epoch";
import { ServicesContext, type AppServices } from "@/lib/services";
import * as watcher from "@/lib/session/session-watcher";

const navigation = vi.hoisted(() => ({ replace: vi.fn() }));
vi.mock("next/navigation", () => ({ useRouter: () => navigation }));

const clients: QueryClient[] = [];
afterEach(() => {
  cleanup();
  clients.forEach((client) => client.clear());
  clients.length = 0;
  vi.clearAllMocks();
});

async function renderUnavailable(element: React.ReactNode, alertCount: number): Promise<HTMLElement[]> {
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false, gcTime: 0 } } });
  clients.push(queryClient);
  const fetcher = vi.fn(() => Promise.resolve(Response.json(
    { code: "temporarily_unavailable", message: "internal dependency details" },
    { status: 503, headers: { "Retry-After": "300" } },
  )));
  const services: AppServices = {
    api: createApiClient(fetcher, "https://app.test/api"), queryClient,
    epoch: new CacheEpoch(), csrfTokenRef: { current: null }, loseAccess: vi.fn(),
  };
  render(<ServicesContext value={services}><QueryClientProvider client={queryClient}>{element}</QueryClientProvider></ServicesContext>);
  await waitFor(() => expect(screen.getAllByRole("alert")).toHaveLength(alertCount));
  expect(fetcher).toHaveBeenCalled();
  expect(queryClient.getQueryData(["session"])).toBeUndefined();
  expect(navigation.replace).not.toHaveBeenCalled();
  return screen.getAllByRole("alert");
}

function expectGeneralAlerts(alerts: HTMLElement[]): void {
  for (const alert of alerts) {
    expect(alert.textContent).toContain("Сервис временно недоступен");
    expect(alert.textContent).not.toContain("Отчёты временно недоступны.");
    expect(alert.textContent).not.toContain("internal dependency details");
  }
}

// Compile an isolated in-memory copy: mutation never writes frontend/src.
// The real query hooks, API error mapping and ErrorBlock remain in use.
function withoutGeneralContext<T>(relative: string, exportName: string): T {
  const filename = path.resolve(import.meta.dirname, "../../src", relative);
  const source = readFileSync(filename, "utf8");
  expect(source).toContain('context="general"');
  const compiled = ts.transpileModule(source.replaceAll('context="general"', ""), {
    compilerOptions: { module: ts.ModuleKind.CommonJS, jsx: ts.JsxEmit.ReactJSX }, fileName: filename,
  }).outputText;
  const modules: Readonly<Record<string, unknown>> = {
    react: React, "react/jsx-runtime": jsxRuntime,
    "next/navigation": { useRouter: () => navigation }, "next/link": { default: () => null },
    "@/components/states": states, "@/lib/queries": queries,
    "@/lib/session/session-watcher": watcher,
    "@/components/shell/app-shell": { AppShell: () => null },
    "@/components/shell/theme-switcher": { ThemeSwitcher: () => null },
  };
  const exports: Record<string, unknown> = {};
  const requireModule = (name: string): unknown => {
    if (!(name in modules)) throw new Error(`Unexpected mutation dependency ${name}`);
    return modules[name];
  };
  new Script(compiled, { filename }).runInNewContext({ require: requireModule, exports });
  return exports[exportName] as T;
}

describe("uncached getSession 503 uses general screen context", () => {
  it("HomeRedirect checks every alert, including SessionWatcher", async () => {
    expectGeneralAlerts(await renderUnavailable(<HomeRedirect />, 2));
  });

  it("AccountShell shows service unavailability before account content", async () => {
    expectGeneralAlerts(await renderUnavailable(<AccountShell theme="light"><p>Private account content</p></AccountShell>, 1));
    expect(screen.queryByText("Private account content")).toBeNull();
  });

  it("the HomeRedirect assertion rejects removal of context=general", async () => {
    const Mutant = withoutGeneralContext<typeof HomeRedirect>("app/home-redirect.tsx", "HomeRedirect");
    const alerts = await renderUnavailable(<Mutant />, 2);
    expect(() => expectGeneralAlerts(alerts)).toThrow();
    expect(alerts.some((alert) => alert.textContent?.includes("Отчёты временно недоступны."))).toBe(true);
  });

  it("the AccountShell assertion rejects removal of context=general", async () => {
    const Mutant = withoutGeneralContext<typeof AccountShell>("components/account/account-shell.tsx", "AccountShell");
    const alerts = await renderUnavailable(<Mutant theme="light"><p>Private account content</p></Mutant>, 1);
    expect(() => expectGeneralAlerts(alerts)).toThrow();
    expect(alerts[0]?.textContent).toContain("Отчёты временно недоступны.");
  });
});
