import type { components } from "@/lib/api/schema.gen";
import { utf8Length } from "@/lib/reports/filter-groups";

/**
 * A goal as the create form holds it, checked against `GoalInput` before it
 * is sent (OpenAPI `GoalInput`, `StepMatch`): the name 1–100 characters, a
 * page path from `/` up to 512 bytes, an event name in the ingestion format
 * except the reserved `pageview`. The server checks the same and its field
 * errors still land at the same fields.
 */

type Schemas = components["schemas"];
export type GoalInput = Schemas["GoalInput"];
export type StepMatch = Schemas["StepMatch"];
export type SourceClass = NonNullable<StepMatch["source_class"]>;
export type GoalKind = StepMatch["type"];

export const GOAL_NAME_MAX = 100;
export const GOAL_PATH_MAX_BYTES = 512;
const EVENT_NAME = /^(?!pageview$)[A-Za-z0-9_.:-]{1,120}$/;
const RESERVED_EVENT = "pageview";

export interface GoalDraft {
  readonly name: string;
  readonly kind: GoalKind;
  readonly path: string;
  readonly eventName: string;
  readonly sourceClass: SourceClass;
}

/** Fields named as the server names them in `details.fields` (without the leading `/`). */
export type GoalField = "name" | "match/path" | "match/name";

export type GoalDraftResult =
  | { readonly ok: true; readonly input: GoalInput }
  | { readonly ok: false; readonly errors: Readonly<Partial<Record<GoalField, string>>> };

export const EMPTY_DRAFT: GoalDraft = { name: "", kind: "pageview", path: "", eventName: "", sourceClass: "public_browser" };

export function goalNameError(name: string): string | undefined {
  if (name.trim() === "") return "Заполните поле.";
  return [...name].length > GOAL_NAME_MAX ? `Название — не длиннее ${GOAL_NAME_MAX} символов.` : undefined;
}

export function pathError(path: string): string | undefined {
  if (!path.startsWith("/")) return "Путь начинается с «/», например /pricing.";
  return utf8Length(path) > GOAL_PATH_MAX_BYTES ? `Путь — не длиннее ${GOAL_PATH_MAX_BYTES} байт.` : undefined;
}

export function eventNameError(name: string): string | undefined {
  if (name === RESERVED_EVENT) return "pageview — зарезервированное имя. Для просмотров выберите «Просмотр страницы».";
  return EVENT_NAME.test(name) ? undefined : "Имя события — латинские буквы, цифры и символы _ . : -, до 120 знаков.";
}

function matchOf(draft: GoalDraft): StepMatch {
  return draft.kind === "pageview" ? { type: "pageview", path: draft.path } : { type: "event", name: draft.eventName, source_class: draft.sourceClass };
}

export function goalInputOf(draft: GoalDraft): GoalDraftResult {
  const checks: readonly (readonly [GoalField, string | undefined])[] = [
    ["name", goalNameError(draft.name)],
    draft.kind === "pageview" ? ["match/path", pathError(draft.path)] : ["match/name", eventNameError(draft.eventName)],
  ];
  const errors = Object.fromEntries(checks.filter((check): check is readonly [GoalField, string] => check[1] !== undefined));
  return Object.keys(errors).length > 0 ? { ok: false, errors } : { ok: true, input: { name: draft.name, match: matchOf(draft) } };
}

/** A goal that counts visitors: a pageview or a browser event. Only such a goal can be primary. */
export const isBrowserGoal = (match: StepMatch): boolean => match.type === "pageview" || match.source_class !== "trusted_server";
