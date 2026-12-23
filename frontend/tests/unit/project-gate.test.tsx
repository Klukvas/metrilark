// @vitest-environment jsdom
import { QueryClientProvider } from "@tanstack/react-query";
import { cleanup, render, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";

import { ProjectGate } from "@/components/shell/project-gate";
import { createServices, ServicesContext } from "@/lib/services";

import { expectNoAxeViolations } from "./support/axe";

const ORG = "org_01j3tw4000e00800000000005h";
const KNOWN = "prj_01j3tw4000e008000000000051";
const MISSING = "prj_01j3tw4000e0080000000000zz";

const project = (id: string) => ({ id, name: "Блог", timezone: "Europe/Kyiv", lifecycle_state: "active", registry_hold: null, deletion: null });

function renderGate(projectId: string, answer: () => Response | Promise<Response>, cached?: { readonly items: readonly unknown[] }) {
  const fetcher = vi.fn((request: Request) => request.url.includes("/projects") ? Promise.resolve(answer()) : Promise.resolve(Response.json({})));
  const services = createServices(fetcher, "https://app.test/api");
  if (cached !== undefined) services.queryClient.setQueryData(["org", ORG, "projects"], cached, { updatedAt: 1 });
  const view = render(<ServicesContext value={services}><QueryClientProvider client={services.queryClient}>
    <ProjectGate organizationId={ORG} projectId={projectId}><p>Экран проекта</p></ProjectGate>
  </QueryClientProvider></ServicesContext>);
  return { ...view, fetcher };
}

afterEach(cleanup);

it("shows the screen of a project that is in the list", async () => {
  renderGate(KNOWN, () => Response.json({ items: [project(KNOWN)] }));
  expect(await screen.findByText("Экран проекта")).toBeTruthy();
});

it("a project that is not in the list settles on «Проект не найден» with links back, and its screen never mounts", async () => {
  const { container } = renderGate(MISSING, () => Response.json({ items: [project(KNOWN)] }));
  expect(await screen.findByRole("heading", { level: 1, name: "Проект не найден" })).toBeTruthy();
  expect(screen.queryByText("Экран проекта")).toBeNull();
  expect(screen.getByRole("link", { name: "К списку проектов" }).getAttribute("href")).toBe(`/o/${ORG}/projects`);
  expect(screen.getByRole("link", { name: "Управление проектами" }).getAttribute("href")).toBe(`/o/${ORG}/manage-projects`);
  await expectNoAxeViolations(container);
});

it("a list that failed does not hide the screen: it has its own error state", async () => {
  renderGate(KNOWN, () => Response.json({ code: "internal_error", message: "x" }, { status: 500 }));
  await waitFor(() => expect(screen.getByText("Экран проекта")).toBeTruthy());
});

it("a list cached before the project was created is read again before «не найден»", async () => {
  const { fetcher } = renderGate(KNOWN, () => Response.json({ items: [project(KNOWN)] }), { items: [] });
  expect(await screen.findByText("Экран проекта")).toBeTruthy();
  expect(screen.queryByRole("heading", { name: "Проект не найден" })).toBeNull();
  expect(fetcher).toHaveBeenCalledTimes(1);
});
