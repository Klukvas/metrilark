import type { components } from "@/lib/api/schema.gen";
import { z } from "@/lib/validation";
import { MOCK_NOW } from "../../fixtures/dto/auth-management";
import { hostileGoals } from "../../fixtures/dto/goals-list";
import { chosenErrorOf } from "./error-cases";
import { fieldFailure, schemaFailure } from "./field-errors";
import { resolveProject, type MockProjectRoute } from "./project-route";
import { REPORT_DATA_COOKIE } from "./reports";
import { cookie, failure, mockId, response, writeState, type MockState } from "./state";

/**
 * Goals and funnels of the mock build (4-02 S1): in-memory CRUD like
 * `management.ts`, with the API's refusals — 100 goals and 50 funnels per
 * project (409 `limit_exceeded`), a goal with an existing condition (409
 * `already_exists`), a server step of a funnel (422 at `/steps/<i>/source_class`,
 * the first broken step). Called from `transport.ts`; returns undefined for
 * any other route.
 */

type Schemas = components["schemas"];
type Goal = Schemas["Goal"];
type Funnel = Schemas["Funnel"];
type StepMatch = Schemas["StepMatch"];

export const GOAL_LIMIT = 100;
export const FUNNEL_LIMIT = 50;

const SOURCE_CLASS = z.enum(["public_browser", "trusted_server"]);
const STEP = z.discriminatedUnion("type", [
  z.object({ type: z.literal("pageview"), path: z.string().min(1).max(512).regex(/^\//), source_class: SOURCE_CLASS.optional() }),
  z.object({ type: z.literal("event"), name: z.string().min(1).max(120).regex(/^(?!pageview$)[A-Za-z0-9_.:-]+$/), source_class: SOURCE_CLASS.optional() }),
]);
const NAME = z.string().min(1).max(100);
const WINDOW = z.enum(["visit", "1h", "6h", "day"]);
const GOAL_INPUT = z.object({ name: NAME, match: STEP });
const NAME_PATCH = z.object({ name: NAME });
const FUNNEL_INPUT = z.object({ name: NAME, steps: z.array(STEP).min(2).max(8), window: WINDOW.default("visit") });
const FUNNEL_PATCH = FUNNEL_INPUT.partial().extend({ window: WINDOW.optional() });

const GOAL_ITEM = /^\/goals\/([^/]+)$/;
const FUNNEL_ITEM = /^\/funnels\/([^/]+)$/;

/** The stored form of a condition: an event names its source, which defaults to the browser. */
function canonicalMatch(match: z.infer<typeof STEP>): StepMatch {
  return match.type === "pageview" ? { type: "pageview", path: match.path } : { type: "event", name: match.name, source_class: match.source_class ?? "public_browser" };
}

/** Whether a stored condition is the same as a new canonical one. */
function sameMatch(stored: StepMatch, canonical: StepMatch): boolean {
  const parsed = STEP.safeParse(stored);
  return parsed.success && JSON.stringify(canonicalMatch(parsed.data)) === JSON.stringify(canonical);
}

/** Funnel steps are browser-only; a pageview carries no source at all. The first broken step is named. */
function serverStepFailure(steps: readonly z.infer<typeof STEP>[]): Response | null {
  const index = steps.findIndex((step) => step.source_class !== undefined && (step.type === "pageview" || step.source_class === "trusted_server"));
  return index < 0 ? null : fieldFailure([{ path: `/steps/${index}/source_class`, code: "invalid_format" }]);
}

const goalsOf = (state: MockState, projectId: string): readonly Goal[] => state.goals[projectId]?.items ?? [];
const funnelsOf = (state: MockState, projectId: string): readonly Funnel[] => state.funnels[projectId]?.items ?? [];

function saveGoals(state: MockState, projectId: string, items: readonly Goal[], extra: Partial<MockState> = {}): void {
  writeState({ ...state, ...extra, goals: { ...state.goals, [projectId]: { items: [...items] } } });
}

function saveFunnels(state: MockState, projectId: string, items: readonly Funnel[], sequence = state.sequence): void {
  writeState({ ...state, sequence, funnels: { ...state.funnels, [projectId]: { items: [...items] } } });
}

/** `updateProject` refuses a server goal and a goal of no project's list (OpenAPI `ProjectPatch.primary_goal_id`). */
export function primaryGoalRefusal(state: MockState, projectId: string, goalId: string | null): Response | null {
  if (goalId === null) return null;
  const goal = goalsOf(state, projectId).find((item) => item.id === goalId);
  if (goal === undefined) return fieldFailure([{ path: "/primary_goal_id", code: "not_found" }]);
  return goal.match.type === "event" && goal.match.source_class === "trusted_server" ? fieldFailure([{ path: "/primary_goal_id", code: "no_visitor_identity" }]) : null;
}

function createGoal({ state, project }: MockProjectRoute, body: unknown): Response {
  const parsed = GOAL_INPUT.safeParse(body);
  if (!parsed.success) return schemaFailure(parsed.error);
  const goals = goalsOf(state, project.id);
  const match = canonicalMatch(parsed.data.match);
  if (goals.some((goal) => sameMatch(goal.match, match))) return failure(409, "already_exists");
  if (goals.length >= GOAL_LIMIT) return failure(409, "limit_exceeded");
  const sequence = state.sequence + 1;
  const goal: Goal = { id: mockId("goal", sequence), name: parsed.data.name, match, created_at: MOCK_NOW };
  saveGoals(state, project.id, [...goals, goal], { sequence });
  return response(201, goal);
}

/** A deleted primary goal leaves the project without one, as `ON DELETE SET NULL` does. */
function deleteGoal({ state, organizationId, project }: MockProjectRoute, goal: Goal): Response {
  const projects = state.projects[organizationId]?.items ?? [];
  const cleared = projects.map((item) => (item.id === project.id && item.primary_goal_id === goal.id ? { ...item, primary_goal_id: null } : item));
  saveGoals(state, project.id, goalsOf(state, project.id).filter((item) => item.id !== goal.id), { projects: { ...state.projects, [organizationId]: { items: cleared } } });
  return response(204);
}

function goalRoute(method: string, route: MockProjectRoute, body: unknown): Response | undefined {
  const { state, project, tail } = route;
  if (tail === "/goals" && method === "GET") {
    const items = goalsOf(state, project.id);
    return chosenErrorOf("listGoals") ?? response(200, { items: cookie(REPORT_DATA_COOKIE) === "hostile" ? [...items, ...hostileGoals] : items });
  }
  if (tail === "/goals" && method === "POST") return chosenErrorOf("createGoal") ?? createGoal(route, body);
  const id = GOAL_ITEM.exec(tail)?.[1];
  if (id === undefined || !["PATCH", "DELETE"].includes(method)) return undefined;
  const chosen = chosenErrorOf(method === "PATCH" ? "updateGoal" : "deleteGoal");
  if (chosen !== null) return chosen;
  const goal = goalsOf(state, project.id).find((item) => item.id === id);
  if (goal === undefined) return failure(404, "not_found");
  if (method === "DELETE") return deleteGoal(route, goal);
  const parsed = NAME_PATCH.safeParse(body);
  if (!parsed.success) return schemaFailure(parsed.error);
  const renamed: Goal = { ...goal, name: parsed.data.name };
  saveGoals(state, project.id, goalsOf(state, project.id).map((item) => (item.id === goal.id ? renamed : item)));
  return response(200, renamed);
}

function createFunnel({ state, project }: MockProjectRoute, body: unknown): Response {
  const parsed = FUNNEL_INPUT.safeParse(body);
  if (!parsed.success) return schemaFailure(parsed.error);
  const refused = serverStepFailure(parsed.data.steps);
  if (refused !== null) return refused;
  const funnels = funnelsOf(state, project.id);
  if (funnels.length >= FUNNEL_LIMIT) return failure(409, "limit_exceeded");
  const sequence = state.sequence + 1;
  const funnel: Funnel = { id: mockId("fnl", sequence), name: parsed.data.name, steps: parsed.data.steps.map(canonicalMatch), window: parsed.data.window, created_at: MOCK_NOW, updated_at: MOCK_NOW };
  saveFunnels(state, project.id, [...funnels, funnel], sequence);
  return response(201, funnel);
}

function updateFunnel({ state, project }: MockProjectRoute, funnel: Funnel, body: unknown): Response {
  const parsed = FUNNEL_PATCH.safeParse(body);
  if (!parsed.success) return schemaFailure(parsed.error);
  const refused = serverStepFailure(parsed.data.steps ?? []);
  if (refused !== null) return refused;
  const { name, steps, window } = parsed.data;
  const updated: Funnel = {
    ...funnel, ...(name === undefined ? {} : { name }), ...(steps === undefined ? {} : { steps: steps.map(canonicalMatch) }), ...(window === undefined ? {} : { window }), updated_at: MOCK_NOW,
  };
  saveFunnels(state, project.id, funnelsOf(state, project.id).map((item) => (item.id === funnel.id ? updated : item)));
  return response(200, updated);
}

const FUNNEL_OPERATIONS: Readonly<Record<string, string>> = { GET: "getFunnel", PATCH: "updateFunnel", DELETE: "deleteFunnel" };

function funnelRoute(method: string, route: MockProjectRoute, body: unknown): Response | undefined {
  const { state, project, tail } = route;
  if (tail === "/funnels" && method === "GET") return chosenErrorOf("listFunnels") ?? response(200, { items: funnelsOf(state, project.id) });
  if (tail === "/funnels" && method === "POST") return chosenErrorOf("createFunnel") ?? createFunnel(route, body);
  const id = FUNNEL_ITEM.exec(tail)?.[1];
  const operation = FUNNEL_OPERATIONS[method];
  if (id === undefined || operation === undefined) return undefined;
  const chosen = chosenErrorOf(operation);
  if (chosen !== null) return chosen;
  const funnel = funnelsOf(state, project.id).find((item) => item.id === id);
  if (funnel === undefined) return failure(404, "not_found");
  if (method === "GET") return response(200, funnel);
  if (method === "PATCH") return updateFunnel(route, funnel, body);
  saveFunnels(state, project.id, funnelsOf(state, project.id).filter((item) => item.id !== funnel.id));
  return response(204);
}

export function handleGoals(method: string, path: string, body: unknown): Response | undefined {
  if (!/^\/v1\/orgs\/[^/]+\/projects\/[^/]+\/(?:goals|funnels)(?:\/|$)/.test(path)) return undefined;
  const route = resolveProject(path);
  if (route === null) return undefined;
  if (route instanceof Response) return route;
  return goalRoute(method, route, body) ?? funnelRoute(method, route, body);
}
