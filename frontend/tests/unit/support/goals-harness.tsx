import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { render } from "@testing-library/react";
import eventNamesInput from "@fixtures/dto/event-names.json";
import organizationsInput from "@fixtures/dto/organizations.json";
import type { ReactNode } from "react";
import { vi } from "vitest";

import { GoalsScreen } from "@/app/o/[org]/p/[project]/goals/goals-screen";
import { createApiClient } from "@/lib/api/client";
import type { components } from "@/lib/api/schema.gen";
import { CacheEpoch } from "@/lib/query/epoch";
import { StepUpProvider } from "@/lib/actions/step-up";
import { ServicesContext, type AppServices } from "@/lib/services";

import { dimensionList } from "../../../fixtures/dto/dimensions";
import { allErrorCases } from "../../../fixtures/dto/errors";
import { goalList } from "../../../fixtures/dto/goals-list";
import { goalsReport } from "../../../fixtures/dto/goals-report-empty";
import { LIFECYCLE_ORG_ID, LIFECYCLE_PROJECT_ID } from "../../../fixtures/dto/lifecycle";
import { mockProjectsByOrg, mockSession } from "../../../fixtures/dto/session";

/**
 * The goals screen (4-02 S6) on a recorded fetch: every request with its method
 * and body, answers from the shared fixtures unless a test chooses its own.
 */

type Schemas = components["schemas"];
type Role = Schemas["Role"];

// jsdom has no modal dialogs; the open attribute is what the tests look at.
HTMLDialogElement.prototype.showModal = function showModal() { this.setAttribute("open", ""); };
HTMLDialogElement.prototype.close = function close() { this.removeAttribute("open"); };

export const ORG = LIFECYCLE_ORG_ID;
export const PROJECT = LIFECYCLE_PROJECT_ID;

export type Answer = { readonly status: number; readonly body: unknown; readonly headers?: Readonly<Record<string, string>> } | "pending";

export interface RecordedRequest {
  readonly method: string;
  /** The path after `/projects/<id>` (`goals`, `goals/<id>`, `reports/goals`), `project` for the project itself, or `projects`, `orgs`, `session`. */
  readonly route: string;
  readonly url: URL;
  readonly body: unknown;
  readonly headers: Headers;
}

export const ok = (body: unknown): Answer => ({ status: 200, body });

export function errorOf(id: string, headers: Readonly<Record<string, string>> = {}): Answer {
  const found = allErrorCases.find((item) => item.id === id);
  if (!found) throw new Error(`Missing error case ${id}`);
  return { status: found.status, body: found.response, headers: { ...found.headers, ...headers } };
}

/** A 422 of the contract with field errors at these paths. */
export const fieldFailure = (fields: readonly { readonly path: string; readonly code: string }[]): Answer =>
  ({ status: 422, body: { code: "validation_failed", message: "Проверьте поля.", details: { fields } } });

function routeOf(target: URL): string {
  const path = target.pathname.replace(/^\/api\/v1/, "");
  if (path === "/session") return "session";
  if (path === "/orgs") return "orgs";
  if (path.endsWith("/projects")) return "projects";
  const inProject = /\/projects\/[^/]+(?:\/(.+))?$/.exec(path);
  if (inProject) return inProject[1] ?? "project";
  return path;
}

function organizationsWith(role: Role): Schemas["OrganizationSummaryList"] {
  const list = organizationsInput.cases.find((item) => item.id === "organizations-current")?.response as Schemas["OrganizationSummaryList"] | undefined;
  if (!list) throw new Error("The shared organizations fixture is missing");
  return { ...list, items: list.items.map((item) => (item.id === ORG ? { ...item, role } : item)) };
}

export function projectsWith(primaryGoalId: string | null): Schemas["ProjectList"] {
  const list = mockProjectsByOrg[ORG];
  if (!list) throw new Error("The shared project list is missing");
  return { ...list, items: list.items.map((item) => (item.id === PROJECT ? { ...item, primary_goal_id: primaryGoalId } : item)) };
}

export const eventNames = eventNamesInput.cases.find((item) => item.id === "event-names-top")?.response as Schemas["EventNameList"] | undefined;

export interface SetupOptions {
  readonly role?: Role;
  readonly primaryGoalId?: string | null;
  /** An answer for `METHOD route`, e.g. `POST goals`; undefined — the default. */
  readonly answer?: (request: RecordedRequest) => Answer | undefined;
}

function defaultAnswer(request: RecordedRequest, options: SetupOptions): Answer {
  const shell = shellAnswer(request, options.role, options.primaryGoalId ?? null);
  if (shell !== undefined) return shell;
  switch (`${request.method} ${request.route}`) {
    case "GET event-names": return ok(eventNames);
    case "GET goals": return ok(goalList);
    case "GET reports/goals": return ok(goalsReport);
    case "GET reports/range-estimate": return ok({ report: "goals", route: "aggregates", allowed: true });
    case "POST goals": return { status: 201, body: { ...goalList.items[0], id: "goal_01j3tw4000e0080000000000n1" } };
    case "PATCH project": return ok(projectsWith(null).items.find((item) => item.id === PROJECT));
    default:
      if (request.method === "PATCH" && request.route.startsWith("goals/")) return ok(goalList.items[0]);
      if (request.method === "DELETE" && request.route.startsWith("goals/")) return { status: 204, body: null };
      return { status: 404, body: { code: "not_found", message: "Нет такого пути." } };
  }
}

/** A recorded fetch behind the app's services: every request with its method and body, answered by `answerOf`. */
export function recordingServices(answerOf: (request: RecordedRequest) => Answer) {
  const requests: RecordedRequest[] = [];
  const fetchImpl = async (request: Request): Promise<Response> => {
    const url = new URL(request.url);
    const text = request.method === "GET" || request.method === "DELETE" ? "" : await request.text();
    const recorded: RecordedRequest = { method: request.method, route: routeOf(url), url, body: text === "" ? undefined : JSON.parse(text) as unknown, headers: request.headers };
    requests.push(recorded);
    const chosen = answerOf(recorded);
    if (chosen === "pending") return new Promise(() => undefined);
    const body = chosen.status === 204 ? null : JSON.stringify(chosen.body);
    return new Response(body, { status: chosen.status, headers: { "Content-Type": "application/json", ...chosen.headers } });
  };
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const services: AppServices = { api: createApiClient(fetchImpl, "https://app.test/api"), queryClient, epoch: new CacheEpoch(), csrfTokenRef: { current: null }, loseAccess: vi.fn() };
  const wrapper = ({ children }: { readonly children: ReactNode }) => <ServicesContext value={services}><QueryClientProvider client={queryClient}><StepUpProvider><main>{children}</main></StepUpProvider></QueryClientProvider></ServicesContext>;
  const sent = (method: string, route: string | RegExp) => requests.filter((item) => item.method === method && (typeof route === "string" ? item.route === route : route.test(item.route)));
  return { requests, sent, wrapper, queryClient, services };
}

/** The answers every project screen needs: session, organizations with this role, projects, dimensions. */
export function shellAnswer(request: RecordedRequest, role: Role = "owner", primaryGoalId: string | null = null): Answer | undefined {
  switch (`${request.method} ${request.route}`) {
    case "GET session": return ok(mockSession);
    case "GET orgs": return ok(organizationsWith(role));
    case "GET projects": return ok(projectsWith(primaryGoalId));
    case "GET dimensions": return ok(dimensionList);
    default: return undefined;
  }
}

export function setupGoals(options: SetupOptions = {}) {
  const recording = recordingServices((request) => options.answer?.(request) ?? defaultAnswer(request, options));
  const view = render(<GoalsScreen organizationId={ORG} projectId={PROJECT} />, { wrapper: recording.wrapper });
  return { ...recording, view };
}
