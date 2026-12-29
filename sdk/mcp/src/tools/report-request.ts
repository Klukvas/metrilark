import { resolvePeriod, todayIn, type Period } from "../period.js";
import type { operations } from "../api/schema.gen.js";
import type { ToolContext } from "./tool.js";

export type Query<Operation extends keyof operations> = NonNullable<
  operations[Operation]["parameters"]["query"]
>;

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

/**
 * Drops unset parameters. `Q` is the operation's query type from the contract and
 * must be named at the call site, so a renamed or removed parameter fails the build.
 */
export function defined<Q extends object = never>(
  query: NoInfer<{ [K in keyof Q]: Q[K] | undefined }>,
): Q {
  const entries = Object.entries(query).filter(([, value]) => value !== undefined);
  return Object.fromEntries(entries) as Q;
}
