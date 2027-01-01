// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { quietDestructiveButtonClass, rowActionButtonClass } from "@/components/controls";
import { GoalList } from "@/components/goals/goal-list";
import { StepUpProvider } from "@/lib/actions/step-up";
import { createApiClient } from "@/lib/api/client";
import { CacheEpoch } from "@/lib/query/epoch";
import { ServicesContext, type AppServices } from "@/lib/services";

import { browserEventGoal, goalList } from "../../fixtures/dto/goals-list";

/**
 * The actions of a goal row (D17): one compact row like a project's row, not a
 * stack of full-width buttons, with the accessible names unchanged.
 */

afterEach(cleanup);

const query = { data: goalList, error: null, isError: false, isFetching: false, isPlaceholderData: false, errorUpdatedAt: 0, refetch: () => Promise.resolve() };

function renderList(canManage = true) {
  const queryClient = new QueryClient();
  const services: AppServices = {
    api: createApiClient(vi.fn(() => Promise.reject(new Error("no request expected"))), "https://app.test/api"), queryClient,
    epoch: new CacheEpoch(), csrfTokenRef: { current: null }, loseAccess: vi.fn(),
  };
  render(<ServicesContext value={services}><QueryClientProvider client={queryClient}><StepUpProvider>
    <GoalList project={{ organizationId: "org_fixture", projectId: "prj_fixture" }} goals={query} primaryGoalId={browserEventGoal.id} canManage={canManage}
      onCreate={vi.fn()} onRename={vi.fn()} onDelete={vi.fn()} />
  </StepUpProvider></QueryClientProvider></ServicesContext>);
}

describe("goal row actions", () => {
  it("puts the primary choice, a compact rename and a quiet delete in one wrapping row", () => {
    renderList();
    const unset = screen.getByRole("button", { name: `Снять основную цель ${browserEventGoal.name}` });
    const rename = screen.getByRole("button", { name: `Переименовать цель ${browserEventGoal.name}` });
    const remove = screen.getByRole("button", { name: `Удалить цель ${browserEventGoal.name}` });
    expect(unset.className).toBe(rowActionButtonClass);
    expect(rename.className).toBe(rowActionButtonClass);
    expect(remove.className).toBe(quietDestructiveButtonClass);
    const row = rename.parentElement;
    expect(row).toBe(remove.parentElement);
    expect(row).toBe(unset.parentElement);
    expect(row?.className).toContain("flex-wrap");
    for (const button of [unset, rename, remove]) expect(button.className).not.toMatch(/\bw-full\b/);
  });

  it("keeps the names of every row's actions", () => {
    renderList();
    for (const goal of goalList.items) {
      expect(screen.getByRole("button", { name: `Переименовать цель ${goal.name}` })).toBeTruthy();
      expect(screen.getByRole("button", { name: `Удалить цель ${goal.name}` })).toBeTruthy();
    }
    expect(screen.getAllByRole("button", { name: /^Сделать основной цель / })).toHaveLength(1);
  });

  it("shows no actions to a viewer", () => {
    renderList(false);
    expect(screen.queryByRole("button", { name: /^Переименовать / })).toBeNull();
    expect(screen.queryByRole("button", { name: /^Удалить / })).toBeNull();
  });
});
