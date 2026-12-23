// @vitest-environment jsdom
import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { SidebarNav } from "@/components/shell/sidebar-nav";

/** The project's sections in the sidebar mark where the user is (QA 4-01, minor 3). */

const ORG = "org_01j3tw4000e00800000000005h";
const PROJECT = "prj_01j3tw4000e008000000000051";
const BASE = `/o/${ORG}/p/${PROJECT}`;
const navigation = vi.hoisted(() => ({ pathname: "/", search: "" }));
vi.mock("next/navigation", () => ({
  usePathname: () => navigation.pathname,
  useParams: () => ({ project: PROJECT }),
  useSearchParams: () => new URLSearchParams(navigation.search),
}));
afterEach(cleanup);

const overviewLink = () => screen.getByRole("link", { name: "Обзор" });

describe("SidebarNav", () => {
  it("marks «Обзор» as the current page on the overview", () => {
    navigation.pathname = `${BASE}/overview`;
    render(<SidebarNav organizationId={ORG} />);
    expect(overviewLink().getAttribute("aria-current")).toBe("page");
  });

  it("marks «Обзор» as the current section on a detailed report, which is not that page", () => {
    navigation.pathname = `${BASE}/reports/browser`;
    render(<SidebarNav organizationId={ORG} />);
    expect(overviewLink().getAttribute("aria-current")).toBe("true");
    expect(overviewLink().className).toContain("border-selected-indicator");
    expect(screen.getByRole("link", { name: "Настройки и ключи" }).getAttribute("aria-current")).toBeNull();
  });

  it("links «События», «Цели» and «Воронки» to their screens, with no «скоро» left in the project section", () => {
    navigation.pathname = `${BASE}/overview`;
    render(<SidebarNav organizationId={ORG} />);
    expect(screen.getByRole("link", { name: "События" }).getAttribute("href")).toBe(`${BASE}/events`);
    expect(screen.getByRole("link", { name: "Цели" }).getAttribute("href")).toBe(`${BASE}/goals`);
    expect(screen.getByRole("link", { name: "Воронки" }).getAttribute("href")).toBe(`${BASE}/funnels`);
  });

  it("marks «Воронки» as the current section on a funnel's report and on the editor", () => {
    for (const pathname of [`${BASE}/funnels/fnl_01j3tw4000e008000000000099`, `${BASE}/funnels/new`]) {
      navigation.pathname = pathname;
      render(<SidebarNav organizationId={ORG} />);
      expect(screen.getByRole("link", { name: "Воронки" }).getAttribute("aria-current")).toBe("true");
      expect(overviewLink().getAttribute("aria-current")).toBeNull();
      cleanup();
    }
  });

  it("links «Потребление и подписка» to the usage, and the plan page is in its section; no «скоро» is left", () => {
    navigation.pathname = `/o/${ORG}/billing`;
    const { container } = render(<SidebarNav organizationId={ORG} />);
    const billing = () => screen.getByRole("link", { name: "Потребление и подписка" });
    expect(billing().getAttribute("href")).toBe(`/o/${ORG}/billing`);
    expect(billing().getAttribute("aria-current")).toBe("page");
    expect(container.textContent).not.toContain("скоро");
    expect(container.querySelector("[aria-disabled]")).toBeNull();
    cleanup();
    navigation.pathname = `/o/${ORG}/billing/plan`;
    render(<SidebarNav organizationId={ORG} />);
    expect(billing().getAttribute("aria-current")).toBe("true");
    expect(screen.getByRole("link", { name: "Настройки организации" }).getAttribute("aria-current")).toBeNull();
  });

  it("puts «Недавняя активность» right after «Обзор» and marks it on its page", () => {
    navigation.pathname = `${BASE}/realtime`;
    render(<SidebarNav organizationId={ORG} />);
    const projectLinks = screen.getAllByRole("link").map((link) => link.textContent);
    expect(projectLinks.indexOf("Недавняя активность")).toBe(projectLinks.indexOf("Обзор") + 1);
    const realtime = screen.getByRole("link", { name: "Недавняя активность" });
    expect(realtime.getAttribute("href")).toBe(`${BASE}/realtime`);
    expect(realtime.getAttribute("aria-current")).toBe("page");
    expect(overviewLink().getAttribute("aria-current")).toBeNull();
  });

  it("marks «Настройки и ключи» as the current section on the key registry and the export (4-13 R2)", () => {
    for (const tab of ["properties", "exports"]) {
      navigation.pathname = `${BASE}/settings/${tab}`;
      render(<SidebarNav organizationId={ORG} />);
      expect(screen.getByRole("link", { name: "Настройки и ключи" }).getAttribute("aria-current"), tab).toBe("true");
      expect(screen.getByRole("link", { name: "Настройки организации" }).getAttribute("aria-current"), tab).toBeNull();
      cleanup();
    }
  });

  it("marks «Настройки организации» as the current section on the audit journal; the journal has no item of its own", () => {
    navigation.pathname = `/o/${ORG}/settings/audit`;
    const { container } = render(<SidebarNav organizationId={ORG} />);
    expect(screen.getByRole("link", { name: "Настройки организации" }).getAttribute("aria-current")).toBe("true");
    expect(screen.getByRole("link", { name: "Настройки и ключи" }).getAttribute("aria-current")).toBeNull();
    expect(container.textContent).not.toContain("Журнал аудита");
  });

  it("carries the report context of the query to the funnels", () => {
    navigation.pathname = `${BASE}/overview`;
    navigation.search = "env=staging&period=7d";
    render(<SidebarNav organizationId={ORG} />);
    expect(screen.getByRole("link", { name: "Воронки" }).getAttribute("href")).toBe(`${BASE}/funnels?env=staging&period=7d`);
    navigation.search = "";
  });

  it("has no «Текущий проект» section, and no highlighted «Обзор», for a project that does not exist", () => {
    navigation.pathname = `${BASE}/overview`;
    render(<SidebarNav organizationId={ORG} isProjectMissing />);
    expect(screen.queryByRole("link", { name: "Обзор" })).toBeNull();
    expect(screen.queryByText("Текущий проект")).toBeNull();
    expect(screen.getByRole("link", { name: "Проекты" })).toBeTruthy();
  });
});
