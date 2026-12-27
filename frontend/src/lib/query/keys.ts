import type { QueryKey } from "@tanstack/react-query";

import type { Environment } from "@/lib/url/report-state";

/**
 * Query keys carry the full data scope (plan, «Карта экранов и контекст»):
 * organization, project, environment, then the operation and every parameter
 * sent to the API (period, timezone, comparison, metric, interval, filters).
 * Two scopes can never share a cache entry, and a whole organization is
 * dropped with one prefix.
 */

export interface ProjectScope {
  readonly organizationId: string;
  readonly projectId: string;
  readonly environment: Environment;
}

/** A project without an environment: goals, funnels, event names and settings belong to the whole project. */
export type ProjectRef = Omit<ProjectScope, "environment">;

export const queryKeys = {
  session: () => ["session"] as const,
  /** Whether `/` has a session to open; the answer is a flag, not the session. */
  sessionPresence: () => ["session-presence"] as const,
  organization: (organizationId: string) => ["org", organizationId] as const,
  projects: (organizationId: string) => ["org", organizationId, "projects"] as const,
  portfolio: (organizationId: string, environment: Environment, params: Readonly<Record<string, unknown>>) =>
    ["org", organizationId, "portfolio", "env", environment, params] as const,
  /** Every environment of one project: the prefix a project's deletion drops. */
  project: (organizationId: string, projectId: string) => ["org", organizationId, "project", projectId] as const,
  projectScope: (scope: ProjectScope) =>
    [...queryKeys.project(scope.organizationId, scope.projectId), "env", scope.environment] as const,
  report: (scope: ProjectScope, operation: string, params: Readonly<Record<string, unknown>>) =>
    [...queryKeys.projectScope(scope), operation, params] as const,
  /** The connection status of one environment (`getDiagnostics`), a report key without parameters. */
  diagnostics: (scope: ProjectScope) => [...queryKeys.projectScope(scope), "diagnostics", {}] as const,
  // Project-wide definitions live under the project prefix too, so a project's deletion drops them with its reports.
  goals: (project: ProjectRef) => [...queryKeys.project(project.organizationId, project.projectId), "goals"] as const,
  funnels: (project: ProjectRef) => [...queryKeys.project(project.organizationId, project.projectId), "funnels"] as const,
  funnel: (project: ProjectRef, funnelId: string) => [...queryKeys.project(project.organizationId, project.projectId), "funnel", funnelId] as const,
  eventNames: (project: ProjectRef) => [...queryKeys.project(project.organizationId, project.projectId), "event-names"] as const,
  projectSettings: (project: ProjectRef) => [...queryKeys.project(project.organizationId, project.projectId), "settings"] as const,
  /** Both environments of a project come in one list (`listEnvironments`), so the key has no environment. */
  environments: (project: ProjectRef) => [...queryKeys.project(project.organizationId, project.projectId), "environments"] as const,
  /** The property key registry is per environment (`listPropertyKeys?environment=`). */
  propertyKeys: (scope: ProjectScope) => [...queryKeys.projectScope(scope), "property-keys"] as const,
  /** The deletion resource (`get…Deletion`): under its entity's prefix, so dropping the entity drops it too. */
  organizationDeletion: (organizationId: string) => [...queryKeys.organization(organizationId), "deletion"] as const,
  projectDeletion: (organizationId: string, projectId: string) => [...queryKeys.project(organizationId, projectId), "deletion"] as const,
  // Billing (4-05) belongs to the organization: its prefix drops it with the organization.
  usage: (organizationId: string) => [...queryKeys.organization(organizationId), "usage"] as const,
  subscription: (organizationId: string) => [...queryKeys.organization(organizationId), "subscription"] as const,
  checkout: (organizationId: string, checkoutId: string) => [...queryKeys.organization(organizationId), "checkout", checkoutId] as const,
  planPreview: (organizationId: string, planId: string) => [...queryKeys.organization(organizationId), "plan-preview", planId] as const,
  /** The catalog is the same for every organization (`listPlans`, any signed-in user). */
  plans: () => ["plans"] as const,
  // 4-13 service screens. Exports and the audit belong to the organization (`listExports` lists its jobs of
  // every project), so losing the organization drops them; a key deletion belongs to its project.
  exports: (organizationId: string) => [...queryKeys.organization(organizationId), "exports"] as const,
  exportJob: (organizationId: string, exportId: string) => [...queryKeys.organization(organizationId), "export", exportId] as const,
  auditEvents: (organizationId: string) => [...queryKeys.organization(organizationId), "audit"] as const,
  /** The last 30 minutes of one environment (`getRealtimeReport`); no parameters, so one entry per scope. */
  realtime: (scope: ProjectScope) => [...queryKeys.projectScope(scope), "realtime"] as const,
  propertyDeletion: (project: ProjectRef, deletionId: string) =>
    [...queryKeys.project(project.organizationId, project.projectId), "property-deletion", deletionId] as const,
} as const;

/** Length of the scope prefix of a report key: org, id, project, id, env, name. */
const SCOPE_PREFIX_LENGTH = 6;

function isParams(value: unknown): value is Readonly<Record<string, unknown>> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function sameExceptFilters(previous: unknown, next: unknown): boolean {
  if (!isParams(previous) || !isParams(next)) {
    return false;
  }
  const keys = new Set([...Object.keys(previous), ...Object.keys(next)]);
  keys.delete("filters");
  return [...keys].every((key) => JSON.stringify(previous[key]) === JSON.stringify(next[key]));
}

/** The operation and parameters of a report key of any environment, or null for any other key. */
export function reportKeyParts(key: QueryKey): { readonly operation: unknown; readonly params: Readonly<Record<string, unknown>> } | null {
  const params = key[SCOPE_PREFIX_LENGTH + 1];
  if (key.length !== SCOPE_PREFIX_LENGTH + 2 || key[0] !== "org" || key[2] !== "project" || key[4] !== "env" || !isParams(params)) return null;
  return { operation: key[SCOPE_PREFIX_LENGTH], params };
}

/**
 * Whether only the filters differ between two report keys: same
 * organization, project, environment, operation, period, timezone and
 * comparison. Only then may the previous result stay on screen while the new
 * one loads (plan); any other change shows a loading state.
 */
export function differsOnlyInFilters(previous: QueryKey | undefined, next: QueryKey): boolean {
  if (previous === undefined || previous.length !== SCOPE_PREFIX_LENGTH + 2 || next.length !== SCOPE_PREFIX_LENGTH + 2) {
    return false;
  }
  for (let index = 0; index <= SCOPE_PREFIX_LENGTH; index += 1) {
    if (previous[index] !== next[index]) {
      return false;
    }
  }
  return sameExceptFilters(previous[SCOPE_PREFIX_LENGTH + 1], next[SCOPE_PREFIX_LENGTH + 1]);
}

const DAY_MS = 86_400_000;

function daysBetween(from: unknown, to: unknown): number | null {
  if (typeof from !== "string" || typeof to !== "string") return null;
  const difference = Date.parse(`${to}T00:00:00Z`) - Date.parse(`${from}T00:00:00Z`);
  return Number.isNaN(difference) ? null : Math.round(difference / DAY_MS);
}

/**
 * Whether the two report keys are the same report whose dates only moved with the
 * calendar: everything but `from` and `to` is equal, both ends moved by the same
 * number of days, and the end went from the day that has just ended to the day
 * that has just begun (`change`). Only then may the previous result stay on screen
 * while the new dates load; a period the user picks never matches, because it does
 * not end exactly on the day that changed.
 */
export function differsOnlyInRolledDay(previous: QueryKey | undefined, next: QueryKey, change: { readonly from: string; readonly to: string }): boolean {
  if (previous === undefined || previous.length !== SCOPE_PREFIX_LENGTH + 2 || next.length !== SCOPE_PREFIX_LENGTH + 2) return false;
  for (let index = 0; index <= SCOPE_PREFIX_LENGTH; index += 1) {
    if (previous[index] !== next[index]) return false;
  }
  return paramsDifferOnlyInRolledDay(previous[SCOPE_PREFIX_LENGTH + 1], next[SCOPE_PREFIX_LENGTH + 1], change);
}

const PORTFOLIO_PREFIX_LENGTH = 5;

/**
 * The portfolio's counterpart of `differsOnlyInRolledDay`: the same organisation
 * and environment (every element before the params), a preset on both sides, and
 * params that differ only in the dates the changed day moved.
 */
export function portfolioKeyDiffersOnlyInRolledDay(previous: QueryKey | undefined, next: QueryKey, change: { readonly from: string; readonly to: string }): boolean {
  if (previous === undefined || previous.length !== PORTFOLIO_PREFIX_LENGTH + 1 || next.length !== PORTFOLIO_PREFIX_LENGTH + 1) return false;
  for (let index = 0; index < PORTFOLIO_PREFIX_LENGTH; index += 1) {
    if (previous[index] !== next[index]) return false;
  }
  const params = next[PORTFOLIO_PREFIX_LENGTH];
  // Chosen dates never roll: only a preset's parameters can match.
  if (!isParams(params) || params.isPreset !== true) return false;
  return paramsDifferOnlyInRolledDay(previous[PORTFOLIO_PREFIX_LENGTH], params, change);
}

/** The same rule on the parameter objects alone: only `from` and `to` differ, both moved by the day that changed. */
export function paramsDifferOnlyInRolledDay(before: unknown, after: unknown, change: { readonly from: string; readonly to: string }): boolean {
  if (!isParams(before) || !isParams(after) || before.to !== change.from || after.to !== change.to) return false;
  const endMoved = daysBetween(before.to, after.to);
  if (endMoved === null || endMoved !== daysBetween(before.from, after.from)) return false;
  const keys = new Set([...Object.keys(before), ...Object.keys(after)]);
  keys.delete("from");
  keys.delete("to");
  return [...keys].every((key) => JSON.stringify(before[key]) === JSON.stringify(after[key]));
}
