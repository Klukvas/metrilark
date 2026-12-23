// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { DeletingProjects } from "@/components/deletion/deleting-projects";
import { createApiClient } from "@/lib/api/client";
import type { components } from "@/lib/api/schema.gen";
import { utcDateTime } from "@/lib/billing/billing-format";
import { CacheEpoch } from "@/lib/query/epoch";
import { queryKeys } from "@/lib/query/keys";
import { ServicesContext, type AppServices } from "@/lib/services";

import { LIFECYCLE_ORG_ID, projectDeleting, projectListWith, projectOnHold } from "../../fixtures/dto/lifecycle";
import { mockProjectsByOrg } from "../../fixtures/dto/session";
import { expectNoAxeViolations } from "./support/axe";
import { plain } from "./support/plain-text";

type Project = components["schemas"]["Project"];
type ProjectList = components["schemas"]["ProjectList"];

/** The day before `purge_after` of the fixture (2026-11-18T08:00Z). */
const INSIDE_WINDOW = new Date("2026-11-12T10:00:00Z");
const PURGE_AFTER = "2026-11-18T08:00:00Z";
const CANCEL_UNTIL = plain(`Отменить удаление можно до ${utcDateTime(PURGE_AFTER)}.`);

/** `answer` is the one `listProjects` response; the render waits for the query to settle, not for a fixed time. */
async function view(answer: Response | null, cached?: ProjectList) {
  const fetchImpl = vi.fn((request: Request) => Promise.resolve(new URL(request.url).pathname.endsWith("/projects")
    ? (answer ?? Response.json({ items: [] })).clone()
    : Response.json({ code: "not_found", message: "No answer in this test" }, { status: 404 })));
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  if (cached !== undefined) queryClient.setQueryData(queryKeys.projects(LIFECYCLE_ORG_ID), cached);
  const services: AppServices = { api: createApiClient(fetchImpl, "https://app.test/api"), queryClient, epoch: new CacheEpoch(), csrfTokenRef: { current: null }, loseAccess: vi.fn() };
  const rendered = render(<ServicesContext value={services}><QueryClientProvider client={queryClient}><DeletingProjects organizationId={LIFECYCLE_ORG_ID} /></QueryClientProvider></ServicesContext>);
  await waitFor(() => { expect(fetchImpl).toHaveBeenCalled(); });
  await waitFor(() => { expect(queryClient.isFetching()).toBe(0); });
  return rendered;
}

const listOf = (project: Project): Response => Response.json(projectListWith(project));
const failure = (): Response => Response.json({ code: "internal_error", message: "Down" }, { status: 500 });

beforeEach(() => { vi.useFakeTimers({ toFake: ["Date"] }); vi.setSystemTime(INSIDE_WINDOW); });
afterEach(() => { cleanup(); vi.useRealTimers(); });

describe("DeletingProjects: a project in its cancel window stays reachable from the projects page", () => {
  it("deleting.scheduled before purge_after: name, the banner's date text, and the link to its settings", async () => {
    const { container } = await view(listOf(projectDeleting));
    expect(screen.getByRole("heading", { name: "Проекты в удалении" })).toBeTruthy();
    expect(screen.getByText(`Удаление запланировано. ${CANCEL_UNTIL}`)).toBeTruthy();
    const link = screen.getByRole("link", { name: `Настройки проекта: ${projectDeleting.name}` });
    expect(link.getAttribute("href")).toBe(`/o/${LIFECYCLE_ORG_ID}/p/${projectDeleting.id}/settings`);
    expect(link.className).toContain("[overflow-wrap:anywhere]");
    await expectNoAxeViolations(container);
  });

  it("an unfinished cancel adds the banner's retry text and keeps the link", async () => {
    const project: Project = { ...projectDeleting, deletion: { ...projectDeleting.deletion as NonNullable<Project["deletion"]>, cancel_pending_at: "2026-11-12T09:00:00Z" } };
    await view(listOf(project));
    expect(screen.getByText(`Удаление запланировано. ${CANCEL_UNTIL} Предыдущая отмена не завершена — повторите её.`)).toBeTruthy();
    expect(screen.getByRole("link", { name: /Настройки проекта/ })).toBeTruthy();
  });

  it("scheduled but past purge_after (the fence has not run yet): «Удаляется», no link", async () => {
    vi.setSystemTime(new Date("2026-11-18T09:00:00Z"));
    await view(listOf(projectDeleting));
    expect(screen.getByText("Удаляется. Отменить удаление уже нельзя.")).toBeTruthy();
    expect(screen.queryByRole("link")).toBeNull();
  });

  it.each(["deleting.fenced", "deleting.purging", "deleting.verifying"] as const)("%s: «Удаляется», no link and no cancel", async (state) => {
    await view(listOf({ ...projectDeleting, lifecycle_state: state, deletion: { ...projectDeleting.deletion as NonNullable<Project["deletion"]>, state } }));
    expect(screen.getByText("Удаляется. Отменить удаление уже нельзя.")).toBeTruthy();
    expect(screen.queryByRole("link")).toBeNull();
  });
});

describe("DeletingProjects: what it leaves out or says when it cannot read", () => {
  it("active projects only: nothing is added to the page", async () => {
    const { container } = await view(Response.json(mockProjectsByOrg[LIFECYCLE_ORG_ID] ?? { items: [] }));
    expect(container.textContent).toBe("");
  });

  it("a project that is both deleting and under registry hold is not listed here", async () => {
    const held: Project = { ...projectDeleting, registry_hold: projectOnHold.registry_hold };
    const { container } = await view(listOf(held));
    expect(container.textContent).toBe("");
  });

  it("a failed request with nothing cached says so, with a retry", async () => {
    await view(failure());
    expect((await screen.findByRole("alert")).textContent).toContain("Не удалось загрузить данные.");
    expect(screen.getByRole("button", { name: "Повторить" })).toBeTruthy();
  });

  it("a failed request with an earlier answer cached keeps showing the list", async () => {
    await view(failure(), projectListWith(projectDeleting));
    expect(screen.getByText(`Удаление запланировано. ${CANCEL_UNTIL}`)).toBeTruthy();
    expect(screen.queryByRole("alert")).toBeNull();
  });
});
