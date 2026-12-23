import type { components } from "@/lib/api/schema.gen";

import { diagnostics } from "./diagnostics";

/**
 * The three token reasons of «Диагностика» (stage-4-screens.md). `expired` and
 * `exhausted` are contract cases (4-02/4-03 S0). `diagnostic_token_replaced`
 * never comes as the last check's reason — that token is always the newest —
 * yet it is in the closed `reason_code` list, so the screen must know it: the
 * local case is the expired one with that reason.
 */

type Diagnostics = components["schemas"]["Diagnostics"];

function contractCase(id: string): Diagnostics {
  const found = diagnostics.cases.find((item) => item.id === id);
  if (!found) throw new Error(`The shared diagnostics case ${id} is missing`);
  return found.response;
}

export const tokenExpired = contractCase("diag-rejected-token-expired");
export const tokenExhausted = contractCase("diag-rejected-token-exhausted");
export const tokenReplaced: Diagnostics = { ...tokenExpired, reason_code: "diagnostic_token_replaced" };

export const tokenReasonCases: readonly Diagnostics[] = [tokenExpired, tokenExhausted, tokenReplaced];
