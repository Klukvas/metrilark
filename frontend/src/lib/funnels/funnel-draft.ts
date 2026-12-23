import type { components } from "@/lib/api/schema.gen";
import { eventNameError, goalNameError, pathError } from "@/lib/goals/goal-draft";

/**
 * A funnel as the editor holds it (4-02 S7, R6), checked against `FunnelInput`
 * before it is sent: a name like a goal's, 2–8 steps, each a page path, a
 * browser event or the condition of one of the project's goals, and a window.
 * A step taken from a server goal is sent as it is: the API refuses it at
 * `/steps/<i>/source_class` and the editor shows that at the step.
 */

type Schemas = components["schemas"];
export type Funnel = Schemas["Funnel"];
export type FunnelInput = Schemas["FunnelInput"];
export type FunnelPatch = Schemas["FunnelPatch"];
export type FunnelWindow = Schemas["FunnelWindow"];
type StepMatch = Schemas["StepMatch"];
type Goal = Schemas["Goal"];

export const FUNNEL_MIN_STEPS = 2;
export const FUNNEL_MAX_STEPS = 8;
export const DEFAULT_WINDOW: FunnelWindow = "visit";

export type StepKind = "pageview" | "event" | "goal";

export interface StepDraft {
  /** Stable across moves: React keys, focus after a move and the server's errors follow it. */
  readonly key: string;
  readonly kind: StepKind;
  readonly path: string;
  readonly eventName: string;
  readonly goalId: string;
}

export interface FunnelDraft {
  readonly name: string;
  readonly steps: readonly StepDraft[];
  readonly window: FunnelWindow;
}

/** A field of a step as the server names it in `details.fields`, without the leading `/`. */
export type StepField = "path" | "name" | "goal";
export const stepField = (index: number, field: StepField): string => `steps/${index}/${field}`;

export type FunnelDraftResult =
  | { readonly ok: true; readonly input: FunnelInput }
  | { readonly ok: false; readonly errors: Readonly<Record<string, string>> };

export const emptyStep = (key: string): StepDraft => ({ key, kind: "pageview", path: "", eventName: "", goalId: "" });

const stepOf = (match: StepMatch, key: string): StepDraft => match.type === "pageview"
  ? { ...emptyStep(key), path: match.path ?? "" }
  : { ...emptyStep(key), kind: "event", eventName: match.name ?? "" };

/** A new funnel starts with the two steps it needs at least; a saved one with its own. */
export function draftOf(funnel: Funnel | null, keyOf: (index: number) => string): FunnelDraft {
  if (funnel === null) return { name: "", steps: [emptyStep(keyOf(0)), emptyStep(keyOf(1))], window: DEFAULT_WINDOW };
  return { name: funnel.name, steps: funnel.steps.map((match, index) => stepOf(match, keyOf(index))), window: funnel.window };
}

/** The steps with the one at `index` moved by `offset`; out of range leaves them as they are. */
export function moveStep(steps: readonly StepDraft[], index: number, offset: -1 | 1): readonly StepDraft[] {
  const target = index + offset;
  const moved = steps[index];
  const other = steps[target];
  if (moved === undefined || other === undefined) return steps;
  return steps.map((step, position) => (position === index ? other : position === target ? moved : step));
}

/** A goal's condition as a step: an event keeps its source, so a server goal reaches the API as one. */
const goalMatch = (match: StepMatch): StepMatch => match.type === "pageview"
  ? { type: "pageview", path: match.path ?? "" }
  : { type: "event", name: match.name ?? "", source_class: match.source_class ?? "public_browser" };

type StepCheck = { readonly match: StepMatch } | { readonly field: string; readonly error: string };

function checkStep(step: StepDraft, index: number, goals: ReadonlyMap<string, Goal>): StepCheck {
  switch (step.kind) {
    case "pageview": {
      const error = pathError(step.path);
      return error === undefined ? { match: { type: "pageview", path: step.path } } : { field: stepField(index, "path"), error };
    }
    case "event": {
      const error = eventNameError(step.eventName);
      return error === undefined ? { match: { type: "event", name: step.eventName } } : { field: stepField(index, "name"), error };
    }
    case "goal": {
      const goal = goals.get(step.goalId);
      return goal === undefined ? { field: stepField(index, "goal"), error: "Выберите цель." } : { match: goalMatch(goal.match) };
    }
  }
}

export function funnelInputOf(draft: FunnelDraft, goals: ReadonlyMap<string, Goal>): FunnelDraftResult {
  const checks = draft.steps.map((step, index) => checkStep(step, index, goals));
  const nameError = goalNameError(draft.name);
  const errors = Object.fromEntries([
    ...(nameError === undefined ? [] : [["name", nameError] as const]),
    ...checks.flatMap((check) => ("error" in check ? [[check.field, check.error] as const] : [])),
  ]);
  if (Object.keys(errors).length > 0) return { ok: false, errors };
  const steps = checks.flatMap((check) => ("match" in check ? [check.match] : []));
  return { ok: true, input: { name: draft.name, steps, window: draft.window } };
}

/** The stored form of a step: an event names its source, which defaults to the browser. */
const canonical = (match: StepMatch): StepMatch => match.type === "pageview"
  ? { type: "pageview", path: match.path ?? "" }
  : { type: "event", name: match.name ?? "", source_class: match.source_class ?? "public_browser" };

const sameSteps = (left: readonly StepMatch[], right: readonly StepMatch[]): boolean =>
  JSON.stringify(left.map(canonical)) === JSON.stringify(right.map(canonical));

/** `updateFunnel` gets only what changed; an empty patch means there is nothing to save. */
export function funnelPatchOf(funnel: Funnel, input: FunnelInput): FunnelPatch {
  return {
    ...(input.name === funnel.name ? {} : { name: input.name }),
    ...(sameSteps(input.steps, funnel.steps) ? {} : { steps: input.steps }),
    ...(input.window === undefined || input.window === funnel.window ? {} : { window: input.window }),
  };
}

export const WINDOW_OPTIONS: readonly { readonly value: FunnelWindow; readonly label: string; readonly hint: string }[] = [
  { value: "visit", label: "Визит", hint: "Все шаги — в том же визите, что и первый." },
  { value: "1h", label: "1 час", hint: "Последний шаг — не позже чем через час после первого." },
  { value: "6h", label: "6 часов", hint: "Последний шаг — не позже чем через 6 часов после первого." },
  { value: "day", label: "День", hint: "Все шаги — в пределах одного дня посетителя." },
];

export const windowLabel = (window: FunnelWindow): string => WINDOW_OPTIONS.find((option) => option.value === window)?.label ?? window;
