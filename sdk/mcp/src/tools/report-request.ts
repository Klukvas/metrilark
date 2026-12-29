import { resolvePeriod, todayIn, type Period } from "../period.js";
import type { ToolContext } from "./tool.js";

interface PeriodInput {
  readonly project_id: string;
  readonly from?: string | undefined;
  readonly to?: string | undefined;
  readonly timezone?: string | undefined;
}

/** Resolves the period in the report's timezone; asks for it only when needed. */
export async function reportPeriod(input: PeriodInput, context: ToolContext): Promise<Period> {
  let today = input.to;
  if (today === undefined) {
    today =
      input.timezone === undefined
        ? await context.today(input.project_id)
        : todayIn(input.timezone, context.now());
  }
  return resolvePeriod(input.from, input.to, today);
}

/** The contract's optional query parameters are omitted, never sent empty. */
export function defined<T extends object>(query: T): { [K in keyof T]: Exclude<T[K], undefined> } {
  const entries = Object.entries(query).filter(([, value]) => value !== undefined);
  return Object.fromEntries(entries) as { [K in keyof T]: Exclude<T[K], undefined> };
}
