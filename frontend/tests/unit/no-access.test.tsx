// @vitest-environment jsdom
import { QueryClientProvider } from "@tanstack/react-query";
import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, expect, it } from "vitest";

import { NoAccess } from "@/components/shell/no-access";
import { createServices, ServicesContext } from "@/lib/services";
import { isOrganizationPath } from "@/lib/session/lost-organization";

import { mockSession } from "../../fixtures/dto/session";
import { expectNoAxeViolations } from "./support/axe";

const OTHER = mockSession.organizations[0];

function renderScreen(organizations: readonly NonNullable<typeof OTHER>[]) {
  const services = createServices(() => Promise.resolve(Response.json({ ...mockSession, organizations })), "https://app.test/api");
  return render(<ServicesContext value={services}><QueryClientProvider client={services.queryClient}><NoAccess /></QueryClientProvider></ServicesContext>);
}

afterEach(cleanup);

it("says what happened without naming the organization, leads first to the person's other organizations, and offers a new one second", async () => {
  const { container } = renderScreen(OTHER === undefined ? [] : [OTHER]);
  expect(screen.getByRole("heading", { level: 1, name: "Нет доступа к организации" })).toBeTruthy();
  expect(screen.getByText(/У вас больше нет доступа к этой организации/u)).toBeTruthy();
  expect(screen.getByText(/попросите владельца организации добавить вас снова/u)).toBeTruthy();
  const other = await screen.findByRole("link", { name: OTHER?.name ?? "" });
  expect(other.className).toMatch(/bg-primary/u);
  expect(screen.getByRole("link", { name: "Создать организацию" }).className).not.toMatch(/bg-primary/u);
  expect(screen.getByText("Metrilark")).toBeTruthy();
  await expectNoAxeViolations(container);
});

it("with no other organization, creating one is the main action", async () => {
  renderScreen([]);
  expect((await screen.findByRole("link", { name: "Создать организацию" })).className).toMatch(/bg-primary/u);
});

it("only a valid organization address counts as a lost organization", () => {
  expect(isOrganizationPath("/o/org_01j3tw4000e00800000000009z/team")).toBe(true);
  expect(isOrganizationPath("/o/not-an-id/team")).toBe(false);
  expect(isOrganizationPath("/account")).toBe(false);
});
