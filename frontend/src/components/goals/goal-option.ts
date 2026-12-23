import { visibleDataString } from "@/components/data/data-text";
import type { components } from "@/lib/api/schema.gen";
import { isBrowserGoal } from "@/lib/goals/goal-draft";

/**
 * A goal as an `<option>`, which holds plain text only: hidden characters of
 * the name show as their marks, as `DataText` shows them elsewhere, and a
 * server goal says so.
 */
export function goalOptionLabel(goal: components["schemas"]["Goal"]): string {
  const name = visibleDataString(goal.name);
  return isBrowserGoal(goal.match) ? name : `${name} · сервер`;
}
