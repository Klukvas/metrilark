import type { FilterOp } from "@/lib/reports/dimension-labels";

/**
 * URL filters (`<dimension>:<op>:<value>`, one expression each) as the chips
 * show them: one chip per `(dimension, op)` with all its values, like one
 * `AppliedFilter` of the API (metrics.md, «Фильтры», канонический порядок).
 * The URL list is already sorted, so grouping in its order keeps the chips in
 * the order of the canonical URL.
 */

export const MAX_FILTER_VALUE_BYTES = 512;

export interface FilterExpression {
  readonly dimension: string;
  readonly op: FilterOp;
  readonly value: string;
}

export interface FilterGroup {
  readonly dimension: string;
  readonly op: FilterOp;
  readonly values: readonly string[];
  /** Positions of the group's expressions in the URL list, as `filter_not_allowed` names them. */
  readonly indexes: readonly number[];
}

export interface FilterDraft {
  readonly dimension: string;
  readonly op: FilterOp;
  readonly values: readonly string[];
}

// `prop:<key>` takes two tokens; a key has no colons, built-in names neither.
const EXPRESSION = /^(prop:[a-z][a-z0-9_]{0,63}|[a-z_]+):(is|is_not|contains|not_contains):(.+)$/s;
const OPS: ReadonlySet<string> = new Set<FilterOp>(["is", "is_not", "contains", "not_contains"]);
const isFilterOp = (value: string): value is FilterOp => OPS.has(value);

export const utf8Length = (value: string): number => new TextEncoder().encode(value).length;

export function parseFilterExpression(raw: string): FilterExpression | null {
  const match = EXPRESSION.exec(raw);
  const [, dimension, op, value] = match ?? [];
  if (dimension === undefined || op === undefined || value === undefined || !isFilterOp(op)) return null;
  return { dimension, op, value };
}

export const filterExpression = (dimension: string, op: FilterOp, value: string): string => `${dimension}:${op}:${value}`;

export const groupKey = (group: Pick<FilterGroup, "dimension" | "op">): string => `${group.dimension}:${group.op}`;

/** Unique and sorted the way `parseReportState` sorts, so the URL is canonical at once. */
export const canonicalFilters = (filters: readonly string[]): readonly string[] => [...new Set(filters)].sort();

export function groupFilters(filters: readonly string[]): readonly FilterGroup[] {
  return filters.reduce<readonly FilterGroup[]>((groups, raw, index) => {
    const expression = parseFilterExpression(raw);
    if (expression === null) return groups;
    const key = groupKey(expression);
    const existing = groups.find((group) => groupKey(group) === key);
    if (existing === undefined) return [...groups, { dimension: expression.dimension, op: expression.op, values: [expression.value], indexes: [index] }];
    const merged: FilterGroup = { ...existing, values: [...existing.values, expression.value], indexes: [...existing.indexes, index] };
    return groups.map((group) => (group === existing ? merged : group));
  }, []);
}

/** The URL filters without the expressions of one chip. */
export function withoutGroup(filters: readonly string[], group: Pick<FilterGroup, "dimension" | "op">): readonly string[] {
  const key = groupKey(group);
  return filters.filter((raw) => {
    const expression = parseFilterExpression(raw);
    return expression === null || groupKey(expression) !== key;
  });
}

/**
 * The URL filters after the editor applied `draft` in place of `replaced` (null
 * for a new chip). A draft with the key of another chip joins its values.
 */
export function applyDraft(filters: readonly string[], replaced: FilterGroup | null, draft: FilterDraft): readonly string[] {
  const kept = replaced === null ? filters : withoutGroup(filters, replaced);
  return canonicalFilters([...kept, ...draft.values.map((value) => filterExpression(draft.dimension, draft.op, value))]);
}
