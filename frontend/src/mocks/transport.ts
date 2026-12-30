import { alternateReports } from "../../fixtures/dto/alternate-reports";
import type { BaseFetch } from "@/lib/api/csrf-fetch";
import { CSRF_HEADER, isUnsafeMethod } from "@/lib/api/csrf-fetch";
import { MOCK_CSRF_TOKEN } from "@/mocks/data";
import { cookie, readState, writeState, failure, response } from "./state";
import { handleAudit } from "./audit";
import { handleAuth } from "./auth";
import { handleBilling } from "./billing";
import { handleExports } from "./exports";
import { handleGoogle } from "./google";
import { handleGoals } from "./goals";
import { handleIntegration } from "./integration";
import { handleManagement } from "./management";
import { handlePortfolio } from "./portfolio";
import { handlePropertyRegistry } from "./property-registry";
import { handleReadTokens } from "./read-tokens";
import { handleReports, withRegistryHold } from "./reports";
import { handleSettings } from "./settings";

import { timeseriesZero, timeseriesZeroBaseline, timeseriesGaps } from "../../fixtures/dto/timeseries-reference";
import { overviewReference, overviewZero, overviewIncomplete, overviewGaps } from "../../fixtures/dto/overview-reference";
import { partial_error } from "../../fixtures/dto/partial-error";
import { breakdownReference, breakdownZero, breakdownGaps } from "../../fixtures/dto/breakdown-reference";
import { referenceScenario } from "@/mocks/scenario";
import timeseriesFixture from "@fixtures/dto/timeseries.json";

/**
 * In-process stand-in for the Rust API, used only by the mock build
 * (`METRILARK_MOCK_API=1`). It answers what the shell reads today from the
 * contract fixtures and mirrors the access rules the shell depends on:
 * a foreign organization is 403 `not_member`, a foreign project 404
 * `not_found` (решение 0-14), an unsafe method without the CSRF token 403
 * `csrf_invalid` (ADR-0003 п. 2).
 */

/** Marker the bundle check looks for: it must never appear in a normal build. */
export const MOCK_TRANSPORT_MARKER = "metrilark-mock-transport";

interface FixtureCase {
  readonly operation: string;
  readonly status: number;
  readonly request: Readonly<Record<string, unknown>>;
  readonly response: unknown;
}

const json = (status: number, body: unknown): Response =>
  new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": "application/json", "X-Mock-Source": MOCK_TRANSPORT_MARKER },
  });

const error = (status: number, code: string, message: string): Response => json(status, { code, message });

function firstSuccess(cases: readonly FixtureCase[], environment: string | null): FixtureCase | undefined {
  return (
    cases.find((item) => item.status === 200 && item.request.environment === environment) ??
    cases.find((item) => item.status === 200)
  );
}

function withScope(response: unknown, organizationId: string, projectId: string, environment: string): unknown {
  if (typeof response !== "object" || response === null || !("scope" in response)) {
    return response;
  }
  return { ...response, scope: { organization_id: organizationId, project_id: projectId, environment } };
}

const ORG_PATH = /^\/api\/v1\/orgs\/([^/]+)(\/.*)?$/;
const PROJECT_PATH = /^\/projects\/([^/]+)(\/.*)?$/;

function handleProject(organizationId: string, rest: string, url: URL): Response {
  const match = PROJECT_PATH.exec(rest);
  if (match === null) {
    return error(404, "not_found", "Not found");
  }
  const projectId = match[1] ?? "";
  const projects = readState().projects[organizationId]?.items ?? [];
  if (!projects.some((project) => project.id === projectId)) {
    return error(404, "not_found", "Project not found");
  }
  const environment = url.searchParams.get("environment") ?? "production";
  const reportAnswer = handleReports({ organizationId, projectId, environment, rest: match[2] ?? "", url });
  if (reportAnswer !== null) return reportAnswer;
  const scenario = referenceScenario();
  if (scenario === "error") return error(503, "temporarily_unavailable", "Unavailable");
  const alternate = alternateReports.get(projectId);
  const alternateBlock = match[2] === "/reports/overview" ? "overview" : match[2] === "/reports/timeseries" ? "timeseries" : match[2] === "/reports/breakdown/path" ? "breakdown" : null;
  if (alternate && alternateBlock) return json(200, withScope(alternate[alternateBlock], organizationId, projectId, environment));
  if (match[2] === "/reports/overview") {
    const report = scenario === "partial" ? partial_error.cases[0]?.response : scenario === "zero" ? overviewZero : scenario === "incomplete" ? overviewIncomplete : scenario === "gaps" ? overviewGaps : overviewReference;
    return json(200, withScope(report, organizationId, projectId, environment));
  }
  if (match[2] === "/reports/breakdown/path") {
    // Beyond the transport's 10 s cap: the screen shows the block's own countdown, not a hidden repeat.
    if (scenario === "partial") return response(503, { code: "temporarily_unavailable", message: "Unavailable" }, { "Retry-After": "60" });
    return json(200, withScope(scenario === "zero" ? breakdownZero : scenario === "gaps" ? breakdownGaps : breakdownReference, organizationId, projectId, environment));
  }
  if (match[2] === "/reports/timeseries") {
    if (scenario === "standard" || scenario === "zero" || scenario === "partial") return json(200, withScope(scenario === "zero" ? timeseriesZero : timeseriesZeroBaseline, organizationId, projectId, environment));
    if (scenario === "gaps") return json(200, withScope(timeseriesGaps, organizationId, projectId, environment));
    const found = firstSuccess(timeseriesFixture.cases, environment);
    return found === undefined
      ? error(404, "not_found", "No fixture")
      : json(200, withScope(found.response, organizationId, projectId, environment));
  }
  return error(404, "not_found", "No mock for this route");
}

function handleOrganization(organizationId: string, rest: string, url: URL): Response {
  if (!readState().session.organizations.some((organization) => organization.id === organizationId)) {
    return error(403, "not_member", "Not a member of this organization");
  }
  if (rest === "/projects") {
    return json(200, readState().projects[organizationId] ?? { items: [] });
  }
  if (rest === "/reports/portfolio") return handlePortfolio(organizationId, url);
  return handleProject(organizationId, rest, url);
}

/**
 * `mlk_mock_session=none` in the page's cookies makes every call answer 401,
 * as without a session; the e2e gate uses it to check the signed-out paths.
 */
function isSignedOut(): boolean {
  return typeof document !== "undefined" && /(?:^|;\s*)mlk_mock_session=none(?:;|$)/.test(document.cookie);
}

/**
 * `mlk_mock_removed=1` in the page's cookies: the person has just been removed
 * from every organization, as an open tab finds out — the session answer lists
 * none under a new `authz_version`, an organization request is 403 `not_member`.
 */
function isRemovedFromOrganizations(): boolean {
  return cookie("mlk_mock_removed") === "1";
}

function removedAnswer(method: string, path: string, isOrganizationRequest: boolean): Response | null {
  if (isOrganizationRequest) return error(403, "not_member", "Not a member of this organization");
  if (method !== "GET") return null;
  if (path === "/session") {
    const { session } = readState();
    return response(200, { ...session, authz_version: session.authz_version + 1, organizations: [] });
  }
  return path === "/v1/orgs" ? response(200, { items: [] }) : null;
}

async function route(request: Request): Promise<Response> {
  const url = new URL(request.url);
  const path = url.pathname.replace(/^\/api/, "");
  const publicAuth = path.startsWith("/auth/") && !["/auth/logout", "/auth/reauth"].includes(path);
  if (isSignedOut() && !publicAuth) return failure(401, "unauthorized");
  if (isUnsafeMethod(request.method) && !publicAuth && request.headers.get(CSRF_HEADER) !== MOCK_CSRF_TOKEN) return failure(403, "csrf_invalid");
  let body: unknown;
  if (request.body !== null) {
    try { body = await request.json(); } catch { return failure(400, "invalid_json"); }
  }
  const scenario = cookie("mlk_auth_scenario");
  if (isUnsafeMethod(request.method) && path !== "/auth/reauth") {
    const state = readState();
    const key = `${request.method} ${path}`;
    const attempt = state.attempts[key] ?? 0;
    writeState({ ...state, attempts: { ...state.attempts, [key]: attempt + 1 } });
    if (scenario === "insufficient_role") return failure(403, "insufficient_role");
    if (scenario === "reauth_required" && !state.reauthenticated) return failure(403, "reauth_required");
    if (scenario === "unavailable_once" && attempt === 0) return response(503, { code: "temporarily_unavailable", message: "Try again later" }, { "Retry-After": "1" });
    if (scenario === "slow") await new Promise((resolve) => setTimeout(resolve, 500));
  }
  const orgMatch = ORG_PATH.exec(url.pathname);
  const removed = isRemovedFromOrganizations() ? removedAnswer(request.method, path, orgMatch !== null) : null;
  if (removed !== null) return removed;
  if (request.method === "GET" && path === "/session") {
    const { session } = readState();
    return response(200, { ...session, organizations: withRegistryHold(session.organizations) });
  }
  const handled = handleGoogle(request.method, path, body) ?? handleAuth(request.method, path, body) ?? handleGoals(request.method, path, body) ?? handleIntegration(request, path, body) ?? handleSettings(request, path, body) ?? handleBilling(request, path, body)
    ?? handleExports(request, path, body) ?? handlePropertyRegistry(request, path, body) ?? handleAudit(request, path) ?? handleReadTokens(request.method, path, body) ?? handleManagement(request.method, path, body);
  if (handled) return handled;
  if (request.method === "GET" && orgMatch !== null) return handleOrganization(orgMatch[1] ?? "", orgMatch[2] ?? "", url);
  return error(404, "not_found", "No mock for this route");
}

export function createMockFetch(): BaseFetch { return route; }
