import type { components } from "@/lib/api/schema.gen";

import { HOSTILE_STRINGS } from "../../e2e-shared/hostile-strings";

/**
 * `listGoals` of the demo project (4-02 S1, G5: the contract corpus has no
 * GoalList). The two goals of `goals.json` keep their ids and names, so the goal
 * report and the list agree; a browser pageview goal completes the three kinds.
 * The hostile list names one goal after each shared hostile string (S-7).
 */

type Goal = components["schemas"]["Goal"];
type GoalList = components["schemas"]["GoalList"];

const CREATED_AT = "2026-10-20T08:00:00Z";

export const browserEventGoal: Goal = {
  id: "goal_01j3tw4000e008000000000061", name: "Регистрация", match: { type: "event", name: "signup", source_class: "public_browser" }, created_at: CREATED_AT,
};
export const serverEventGoal: Goal = {
  id: "goal_01j3tw4000e008000000000062", name: "Оплата заказа (подтверждено сервером)", match: { type: "event", name: "invoice.paid", source_class: "trusted_server" }, created_at: CREATED_AT,
};
export const browserPageviewGoal: Goal = {
  id: "goal_01j3tw4000e008000000000064", name: "Открыл тарифы", match: { type: "pageview", path: "/pricing" }, created_at: CREATED_AT,
};

export const goalList: GoalList = { items: [browserEventGoal, serverEventGoal, browserPageviewGoal] };

export const hostileGoals: readonly Goal[] = HOSTILE_STRINGS.map((hostile, index): Goal => ({
  id: `goal_01j3tw4000e0080000000000h${index + 1}`, name: hostile.value, match: { type: "event", name: `hostile_${index + 1}`, source_class: "public_browser" }, created_at: CREATED_AT,
}));

export const hostileGoalList: GoalList = { items: [...goalList.items, ...hostileGoals] };
