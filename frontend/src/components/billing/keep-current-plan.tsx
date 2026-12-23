"use client";

import { PlanChangeDialog, type PlanChangeChoice } from "./plan-change-dialog";

/**
 * «Оставить текущий тариф» while a downgrade is scheduled (4-05 S5): the
 * preview of the current plan (`kind: resume`) and `changePlan` with the
 * current `plan_id`. The server asks no password for it and the client does
 * not ask one either; should the server ever answer 403 `reauth_required`,
 * `useAction` handles it like any other action. The subscription view's
 * button (S4 `onKeepCurrent`) opens it; S8 wires the two.
 */

export const KEEP_CURRENT_LABEL = "Оставить текущий тариф";

export const keepCurrentChoice = (currentPlanId: string): PlanChangeChoice => ({ planId: currentPlanId, title: `${KEEP_CURRENT_LABEL}?`, confirmLabel: KEEP_CURRENT_LABEL });

export function KeepCurrentPlanDialog({ organizationId, currentPlanId, onClose }: { readonly organizationId: string; readonly currentPlanId: string; readonly onClose: () => void }) {
  return <PlanChangeDialog organizationId={organizationId} {...keepCurrentChoice(currentPlanId)} onClose={onClose} />;
}
