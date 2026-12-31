// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import type * as Navigation from "next/navigation";
import type { ReactNode } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { ProjectManagement, ProjectRow } from "@/components/management/project-list";
import { ProjectSettings } from "@/components/management/project-settings";
import { ProjectTimezone } from "@/components/management/project-timezone";
import { StepUpProvider } from "@/lib/actions/step-up";
import { createApiClient } from "@/lib/api/client";
import { CacheEpoch } from "@/lib/query/epoch";
import { ServicesContext, type AppServices } from "@/lib/services";

import { settingsWithDomains, settingsWithoutDomains } from "../../fixtures/dto/project-settings";

const project = {
  id: "prj_fixture", organization_id: "org_fixture", primary_goal_id: null, deletion: null, name: "Очень длинное название проекта", timezone: "Asia/Tokyo",
  lifecycle_state: "active" as const, registry_hold: null, created_at: "2026-11-01T00:00:00Z",
};

// The settings tabs (4-13 S7) read the query; outside the App Router it is empty.
vi.mock("next/navigation", async (importOriginal) => ({ ...await importOriginal<typeof Navigation>(), useSearchParams: () => new URLSearchParams() }));

beforeEach(() => {
  // jsdom has no modal dialogs.
  HTMLDialogElement.prototype.showModal = function () { this.setAttribute("open", ""); };
  HTMLDialogElement.prototype.close = function () { this.removeAttribute("open"); };
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); });

function setup(children: ReactNode, { validationError = false, domainError = false } = {}) {
  const fetcher = vi.fn((request: Request) => {
    const pathname = new URL(request.url).pathname;
    if (request.method === "POST" && domainError) return Promise.resolve(Response.json({ code: "validation_failed", message: "Invalid domain", details: { fields: [{ path: "/domains/0", code: "domain_public_suffix" }] } }, { status: 422 }));
    if (request.method === "POST") return Promise.resolve(validationError
      ? Response.json({ code: "validation_failed", message: "Invalid timezone", details: { fields: [{ path: "/timezone", code: "timezone_unsupported" }] } }, { status: 422 })
      : Response.json(project, { status: 201 }));
    if (pathname.endsWith("/orgs")) return Promise.resolve(Response.json({ items: [{ id: "org_fixture", name: "Организация", role: "owner", lifecycle_state: "active", registry_hold: null }] }));
    // The settings screen also asks for the stage-2 settings (4-02 S10).
    if (pathname.endsWith("/settings")) return Promise.resolve(Response.json(settingsWithoutDomains, { headers: { ETag: `"${settingsWithoutDomains.config_version}"` } }));
    return Promise.resolve(Response.json({ items: pathname.endsWith("/projects") ? [project] : [] }));
  });
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const services: AppServices = { api: createApiClient(fetcher, "https://app.test/api"), queryClient, epoch: new CacheEpoch(), csrfTokenRef: { current: null }, loseAccess: vi.fn() };
  return { ...render(<ServicesContext value={services}><QueryClientProvider client={queryClient}><StepUpProvider>{children}</StepUpProvider></QueryClientProvider></ServicesContext>), fetcher };
}

function mockBrowserTimezone() {
  const resolved = new Intl.DateTimeFormat().resolvedOptions();
  vi.spyOn(Intl.DateTimeFormat.prototype, "resolvedOptions").mockReturnValue({ ...resolved, timeZone: "Asia/Tokyo" });
  vi.spyOn(Intl, "supportedValuesOf").mockReturnValue(["Asia/Tokyo", "Europe/Kyiv"]);
}

describe("project timezone", () => {
  it("keeps SSR output stable without reading the server timezone", () => {
    const timezone = vi.spyOn(Intl, "DateTimeFormat");
    const suggestions = vi.spyOn(Intl, "supportedValuesOf");
    const html = renderToStaticMarkup(<ProjectTimezone />);
    expect(html).toContain('value=""');
    expect(timezone).not.toHaveBeenCalled();
    expect(suggestions).not.toHaveBeenCalled();
  });

  it("uses the browser timezone after hydration, suggests zones, and allows manual input", () => {
    mockBrowserTimezone();
    render(<form><ProjectTimezone /></form>);
    const input = screen.getByLabelText<HTMLInputElement>("Часовой пояс");
    expect(input.value).toBe("Asia/Tokyo");
    const list = document.getElementById(input.getAttribute("list") ?? "");
    expect(list?.querySelector('option[value="Europe/Kyiv"]')).not.toBeNull();
    fireEvent.change(input, { target: { value: "America/New_York" } });
    expect(input.value).toBe("America/New_York");
    input.form?.reset();
    expect(input.value).toBe("Asia/Tokyo");
  });

  it("offers the canonical name of a zone the browser still reports under its old one", () => {
    const resolved = new Intl.DateTimeFormat().resolvedOptions();
    vi.spyOn(Intl.DateTimeFormat.prototype, "resolvedOptions").mockReturnValue({ ...resolved, timeZone: "Europe/Kiev" });
    render(<form><ProjectTimezone /></form>);
    expect(screen.getByLabelText<HTMLInputElement>("Часовой пояс").value).toBe("Europe/Kyiv");
  });

  it("retains editable UTC when timezone lookup and optional suggestions are unavailable", () => {
    vi.spyOn(Intl, "DateTimeFormat").mockImplementation(() => { throw new RangeError("Timezone unavailable"); });
    vi.spyOn(Intl, "supportedValuesOf").mockImplementation(() => { throw new RangeError("Suggestions unavailable"); });
    render(<ProjectTimezone />);
    const input = screen.getByLabelText<HTMLInputElement>("Часовой пояс");
    expect(input.value).toBe("Etc/UTC");
    fireEvent.change(input, { target: { value: "Europe/Kyiv" } });
    expect(input.value).toBe("Europe/Kyiv");
  });

  it("keeps manual input available without the optional suggestions API", () => {
    mockBrowserTimezone();
    Object.defineProperty(Intl, "supportedValuesOf", { configurable: true, value: undefined });
    render(<ProjectTimezone />);
    expect(screen.getByLabelText<HTMLInputElement>("Часовой пояс").value).toBe("Asia/Tokyo");
  });

  it("retains unsupported manual input and exposes the server validation error", async () => {
    mockBrowserTimezone();
    setup(<ProjectManagement organizationId="org_fixture" />, { validationError: true });
    const timezone = await screen.findByLabelText<HTMLInputElement>("Часовой пояс");
    fireEvent.change(screen.getByRole("textbox", { name: "Название проекта" }), { target: { value: "Новый проект" } });
    fireEvent.change(timezone, { target: { value: "Invalid/Timezone" } });
    fireEvent.click(screen.getByRole("button", { name: "Создать проект" }));
    await screen.findByText("Этот часовой пояс пока не поддерживается.");
    expect(timezone.value).toBe("Invalid/Timezone");
    expect(timezone.getAttribute("aria-invalid")).toBe("true");
  });

  it("submits an overridden timezone and restores the browser default after creation", async () => {
    mockBrowserTimezone();
    const { fetcher } = setup(<ProjectManagement organizationId="org_fixture" />);
    const timezone = await screen.findByLabelText<HTMLInputElement>("Часовой пояс");
    fireEvent.change(screen.getByRole("textbox", { name: "Название проекта" }), { target: { value: "Новый проект" } });
    fireEvent.change(timezone, { target: { value: "Europe/Kyiv" } });
    fireEvent.click(screen.getByRole("button", { name: "Создать проект" }));
    await waitFor(() => expect(timezone.value).toBe("Asia/Tokyo"));
    const request = fetcher.mock.calls.find(([request]) => request.method === "POST")?.[0];
    expect(request).toBeDefined();
    expect(await request?.json()).toEqual({ name: "Новый проект", timezone: "Europe/Kyiv" });
  });
});

describe("project and domain → connection (4-03 S6)", () => {
  async function createProject(domain: string) {
    mockBrowserTimezone();
    await screen.findByLabelText("Часовой пояс");
    fireEvent.change(screen.getByRole("textbox", { name: "Название проекта" }), { target: { value: "Новый проект" } });
    fireEvent.change(screen.getByRole("textbox", { name: "Домен сайта (необязательно)" }), { target: { value: domain } });
    fireEvent.click(screen.getByRole("button", { name: "Создать проект" }));
  }

  it("sends the site's domain with the new project", async () => {
    mockBrowserTimezone();
    const { fetcher } = setup(<ProjectManagement organizationId="org_fixture" />);
    await createProject("  example.com ");
    await waitFor(() => expect(fetcher.mock.calls.some(([request]) => request.method === "POST")).toBe(true));
    const request = fetcher.mock.calls.find(([request]) => request.method === "POST")?.[0];
    expect(await request?.json()).toEqual({ name: "Новый проект", timezone: "Asia/Tokyo", domains: ["example.com"] });
  });

  it("shows the domain's field error and keeps what was typed", async () => {
    mockBrowserTimezone();
    setup(<ProjectManagement organizationId="org_fixture" />, { domainError: true });
    await createProject("co.uk");
    await screen.findByText("Это публичный суффикс, а не домен сайта. Укажите домен целиком, например example.co.uk.");
    const field = screen.getByRole<HTMLInputElement>("textbox", { name: "Домен сайта (необязательно)" });
    expect(field.value).toBe("co.uk");
    expect(field.getAttribute("aria-invalid")).toBe("true");
    expect(screen.queryByRole("link", { name: "Подключить сайт" })).toBeNull();
  });

  it("after creation leads to connecting the new project", async () => {
    mockBrowserTimezone();
    setup(<ProjectManagement organizationId="org_fixture" />);
    await createProject("");
    const link = await screen.findByRole("link", { name: "Подключить сайт" });
    expect(link.getAttribute("href")).toBe("/o/org_fixture/p/prj_fixture/integration");
    expect(link.closest("[role=status]")?.textContent).toContain(`Проект «${project.name}» создан.`);
  });

  it("links every project in the list to its connection, but not the settings page to itself", async () => {
    setup(<ul><ProjectRow organizationId="org_fixture" project={project} canManage onChange={() => Promise.resolve()} /></ul>);
    expect(screen.getByRole("link", { name: "Подключение" }).getAttribute("href")).toBe("/o/org_fixture/p/prj_fixture/integration");
    cleanup();
    setup(<ProjectSettings organizationId="org_fixture" projectId="prj_fixture" />);
    await screen.findByRole("textbox", { name: `Название проекта ${project.name}` });
    expect(screen.queryByRole("link", { name: "Подключение" })).toBeNull();
  });

  it("is reachable for a viewer, who creates nothing", () => {
    setup(<ul><ProjectRow organizationId="org_fixture" project={project} canManage={false} onChange={() => Promise.resolve()} /></ul>);
    expect(screen.getByRole("link", { name: "Подключение" })).toBeTruthy();
  });
});

describe("project settings context", () => {
  it("a project in the list is one compact row: name, zone, links and two small actions, no form of its own", () => {
    setup(<ul><ProjectRow organizationId="org_fixture" project={project} canManage onChange={() => Promise.resolve()} /></ul>);
    expect(screen.getByRole("link", { name: "Настройки проекта" }).getAttribute("href")).toBe("/o/org_fixture/p/prj_fixture/settings");
    expect(screen.getByRole("heading", { name: project.name })).toBeDefined();
    expect(screen.getByText(project.timezone)).toBeDefined();
    expect(screen.queryByRole("textbox")).toBeNull();
    expect(screen.getByRole("button", { name: `Переименовать проект «${project.name}»` })).toBeDefined();
    expect(screen.getByRole("button", { name: `Удалить проект «${project.name}»` })).toBeDefined();
  });

  it("a viewer's row has no rename and no delete", () => {
    setup(<ul><ProjectRow organizationId="org_fixture" project={project} canManage={false} onChange={() => Promise.resolve()} /></ul>);
    expect(screen.queryByRole("button")).toBeNull();
  });

  it("rename opens a dialog with the name focused; «Отмена» leaves without a request", async () => {
    const { fetcher } = setup(<ul><ProjectRow organizationId="org_fixture" project={project} canManage onChange={() => Promise.resolve()} /></ul>);
    fireEvent.click(screen.getByRole("button", { name: `Переименовать проект «${project.name}»` }));
    const field = await screen.findByRole("textbox", { name: `Название проекта ${project.name}` });
    expect(document.activeElement).toBe(field);
    fireEvent.click(screen.getByRole("button", { name: "Отмена" }));
    await waitFor(() => expect(screen.queryByRole("textbox")).toBeNull());
    expect(fetcher.mock.calls.filter(([request]) => request.method === "PATCH")).toHaveLength(0);
  });

  it("rename saves through PATCH, reads the lists again and closes the dialog", async () => {
    const onChange = vi.fn(() => Promise.resolve());
    const { fetcher } = setup(<ul><ProjectRow organizationId="org_fixture" project={project} canManage onChange={onChange} /></ul>);
    fireEvent.click(screen.getByRole("button", { name: `Переименовать проект «${project.name}»` }));
    fireEvent.change(await screen.findByRole("textbox", { name: `Название проекта ${project.name}` }), { target: { value: "Короткое" } });
    fireEvent.click(screen.getByRole("button", { name: "Сохранить" }));
    await waitFor(() => expect(screen.queryByRole("textbox")).toBeNull());
    const request = fetcher.mock.calls.find(([candidate]) => candidate.method === "PATCH")?.[0];
    expect(await request?.json()).toEqual({ name: "Короткое" });
    expect(onChange).toHaveBeenCalledTimes(1);
  });

  it("delete still goes through the deletion dialog and its confirmation button", async () => {
    setup(<ul><ProjectRow organizationId="org_fixture" project={project} canManage onChange={() => Promise.resolve()} /></ul>);
    fireEvent.click(screen.getByRole("button", { name: `Удалить проект «${project.name}»` }));
    expect(await screen.findByRole("dialog", { name: `Удалить проект «${project.name}»?` })).toBeDefined();
    expect(screen.getByRole("button", { name: "Подтвердить удаление проекта" })).toBeDefined();
  });

  it("omits the redundant self-link on the settings page", async () => {
    setup(<ProjectSettings organizationId="org_fixture" projectId="prj_fixture" />);
    await screen.findByRole("textbox", { name: `Название проекта ${project.name}` });
    expect(screen.queryByRole("link", { name: "Настройки проекта" })).toBeNull();
    expect(screen.getByRole("heading", { name: "Серверные ключи" })).toBeDefined();
  });

  it("puts the stage-2 settings — domains and timezone — above the environments and keys (4-02 S10)", async () => {
    setup(<ProjectSettings organizationId="org_fixture" projectId="prj_fixture" />);
    await screen.findByRole("heading", { name: "Серверные ключи" });
    const order = screen.getAllByRole("heading", { level: 2 }).map((heading) => heading.textContent);
    expect(order.indexOf("Домены")).toBeGreaterThan(-1);
    expect(order.indexOf("Домены")).toBeLessThan(order.indexOf("Часовой пояс"));
    expect(order.indexOf("Часовой пояс")).toBeLessThan(order.indexOf("Среды"));
    expect(screen.getByText("Сейчас: Asia/Tokyo.")).toBeTruthy();
  });
});

describe("project row domain line", () => {
  type Settings = typeof settingsWithDomains;
  /** Answers only `getProjectSettings`: with these settings, an error status, or never (still loading). */
  function renderRow({ canManage = true, settings, status = 200, pending = false }: { canManage?: boolean; settings?: Settings; status?: number; pending?: boolean }) {
    const fetcher = vi.fn((request: Request) => {
      if (pending) return new Promise<Response>(() => undefined);
      if (!new URL(request.url).pathname.endsWith("/settings")) return Promise.reject(new Error(`Unexpected ${request.url}`));
      if (status !== 200) return Promise.resolve(Response.json({ code: "forbidden", message: "Forbidden" }, { status }));
      return Promise.resolve(Response.json(settings, { headers: { ETag: `"${settings?.config_version ?? 1}"` } }));
    });
    const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    const services: AppServices = { api: createApiClient(fetcher, "https://app.test/api"), queryClient, epoch: new CacheEpoch(), csrfTokenRef: { current: null }, loseAccess: vi.fn() };
    render(<ServicesContext value={services}><QueryClientProvider client={queryClient}><StepUpProvider>
      <ul><ProjectRow organizationId="org_fixture" project={project} canManage={canManage} onChange={() => Promise.resolve()} /></ul>
    </StepUpProvider></QueryClientProvider></ServicesContext>);
    return fetcher;
  }

  it("shows the first domain, how many more, and the time zone, from the settings GET", async () => {
    const fetcher = renderRow({ settings: settingsWithDomains });
    expect(await screen.findByText("example.com и ещё 1 · Asia/Tokyo")).toBeTruthy();
    expect(fetcher).toHaveBeenCalledTimes(1);
    expect(new URL(fetcher.mock.calls[0]?.[0].url ?? "").pathname).toMatch(/\/v1\/orgs\/org_fixture\/projects\/prj_fixture\/settings$/);
  });

  it("shows one domain alone and three as «и ещё 2»", async () => {
    renderRow({ settings: { ...settingsWithDomains, domains: ["example.com"] } });
    expect(await screen.findByText("example.com · Asia/Tokyo")).toBeTruthy();
    cleanup();
    renderRow({ settings: { ...settingsWithDomains, domains: ["example.com", "a.example.com", "b.example.com"] } });
    expect(await screen.findByText("example.com и ещё 2 · Asia/Tokyo")).toBeTruthy();
  });

  it("shows only the time zone with no domain, while loading and on an error", async () => {
    const fetcher = renderRow({ settings: settingsWithoutDomains });
    await waitFor(() => expect(fetcher).toHaveBeenCalled());
    await waitFor(() => expect(screen.getByText("Asia/Tokyo")).toBeTruthy());
    expect(screen.queryByText(/·/)).toBeNull();
    cleanup();
    renderRow({ pending: true });
    expect(screen.getByText("Asia/Tokyo")).toBeTruthy();
    cleanup();
    const failing = renderRow({ status: 403 });
    await waitFor(() => expect(failing).toHaveBeenCalled());
    expect(screen.getByText("Asia/Tokyo")).toBeTruthy();
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("does not read the settings for a role that cannot manage projects", () => {
    const fetcher = renderRow({ canManage: false, settings: settingsWithDomains });
    expect(screen.getByText("Asia/Tokyo")).toBeTruthy();
    expect(fetcher).not.toHaveBeenCalled();
  });
});
