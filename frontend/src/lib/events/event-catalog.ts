import type { components } from "@/lib/api/schema.gen";

/**
 * What the events screen says about one name beside its numbers (4-02 S5):
 * its source from the name registry (`listEventNames`, the dominant class over
 * 7 days in both environments) and the goals that count it (`listGoals`,
 * joined on the client). While a list is missing nothing is claimed: a name
 * is «not in the registry» only when the registry was read.
 */

type Schemas = components["schemas"];
type EventName = Schemas["EventName"];
type Goal = Schemas["Goal"];
export type SourceClass = EventName["source_class"];

export const PAGEVIEW_EVENT = "pageview";

export type EventSource =
  | { readonly kind: "pageview" }
  | { readonly kind: "registered"; readonly sourceClass: SourceClass }
  | { readonly kind: "unregistered" }
  | { readonly kind: "unknown" };

/** `names` is undefined while the registry is loading or failed. */
export function eventSourceOf(name: string, names: readonly EventName[] | undefined): EventSource {
  if (name === PAGEVIEW_EVENT) return { kind: "pageview" };
  if (names === undefined) return { kind: "unknown" };
  const found = names.find((item) => item.name === name);
  return found === undefined ? { kind: "unregistered" } : { kind: "registered", sourceClass: found.source_class };
}

/**
 * Goals that count this name: an event goal by `match.name`; the reserved
 * `pageview` is what every pageview goal counts. Undefined while the goals are
 * loading or failed.
 */
export function relatedGoalsOf(name: string, goals: readonly Goal[] | undefined): readonly Goal[] | undefined {
  if (goals === undefined) return undefined;
  return goals.filter((goal) => (name === PAGEVIEW_EVENT ? goal.match.type === "pageview" : goal.match.type === "event" && goal.match.name === name));
}
