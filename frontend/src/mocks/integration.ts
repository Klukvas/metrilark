import type { components } from "@/lib/api/schema.gen";
import { z } from "@/lib/validation";
import { mockEnvironments } from "../../fixtures/dto/auth-management";
import { diagnostics } from "../../fixtures/dto/diagnostics";
import { diagnosticTokenValueOf } from "../../fixtures/dto/diagnostic-token";
import { chosenErrorOf } from "./error-cases";
import { schemaFailure } from "./field-errors";
import { resolveProject, type MockProjectRoute } from "./project-route";
import { mockPublicId } from "./public-id";
import { countRequest } from "./reports";
import { referenceScenario } from "./scenario";
import { failure, response, writeState, type MockDiagnosticToken } from "./state";

/**
 * The connection screen's routes of the mock build (4-03 S1):
 * - `listEnvironments`, and `rotatePublicId`: a new public id in the API's
 *   format, the previous one valid for 24 h; a second rotation ends the
 *   earlier previous id at once (only one previous id lives);
 * - `createDiagnosticToken`: the environment's token value from
 *   `vectors/ids.json`, 15 minutes, `Cache-Control: no-store`; 20 per hour per
 *   project, then 429 `rate_limited` with `scope: project` and `Retry-After`
 *   until the oldest issue leaves the window;
 * - `getDiagnostics`: the case of `mlk_reference` — a status or a case id of
 *   `diagnostics.json` — with the live tokens of this environment in
 *   `active_checks`; `mlk_reference=error` is 503 as for the reports.
 * An error case of these operations (`mlk_report_error`) answers that
 * operation only. The clock is `Date.now()`, which Playwright's clock controls.
 * Every `getDiagnostics` is counted with the reports (`mlk_report_requests`),
 * so e2e sees the polling stop.
 */

type Schemas = components["schemas"];
type Diagnostics = Schemas["Diagnostics"];
type EnvironmentName = Schemas["EnvironmentName"];

const MINUTE_MS = 60_000;
const HOUR_MS = 60 * MINUTE_MS;
const TOKEN_TTL_MS = 15 * MINUTE_MS;
const PREVIOUS_ID_TTL_MS = 24 * HOUR_MS;
const TOKENS_PER_HOUR = 20;
const ENVIRONMENTS: readonly EnvironmentName[] = ["production", "staging"];

const ROUTE = /^\/v1\/orgs\/[^/]+\/projects\/[^/]+\/(?:environments(?:\/[^/]+\/rotate-public-id)?|diagnostics(?:\/token)?)$/;
const ROTATE = /^\/environments\/([^/]+)\/rotate-public-id$/;

const TOKEN_REQUEST = z.object({
  environment: z.enum(["production", "staging"]),
  source_class: z.enum(["public_browser", "trusted_server"]),
}).strict();

const isEnvironment = (value: string): value is EnvironmentName => ENVIRONMENTS.some((name) => name === value);
const iso = (time: number): string => new Date(time).toISOString();

/** 16 bytes that differ per rotation: an `m` marker byte, then the sequence. */
function rotationBytes(sequence: number): Uint8Array {
  const bytes = new Uint8Array(16);
  bytes[0] = 0x6d;
  new DataView(bytes.buffer).setUint32(12, sequence);
  return bytes;
}

function rotate({ state, project }: MockProjectRoute, name: string): Response {
  const environments = state.environments[project.id] ?? mockEnvironments;
  const environment = environments.items.find((item) => item.name === name);
  if (environment === undefined) return failure(404, "not_found");
  const sequence = state.sequence + 1;
  const rotated: Schemas["Environment"] = {
    ...environment,
    public_id: mockPublicId(environment.name, rotationBytes(sequence)),
    previous_public_id: { public_id: environment.public_id, valid_until: iso(Date.now() + PREVIOUS_ID_TTL_MS) },
  };
  const items = environments.items.map((item) => (item.name === name ? rotated : item));
  writeState({ ...state, sequence, environments: { ...state.environments, [project.id]: { items } } });
  return response(200, rotated);
}

function issueToken({ state, project }: MockProjectRoute, body: unknown): Response {
  const parsed = TOKEN_REQUEST.safeParse(body);
  if (!parsed.success) return schemaFailure(parsed.error);
  const now = Date.now();
  const inWindow = (state.diagnosticTokens[project.id] ?? []).filter((token) => token.issued_at > now - HOUR_MS);
  const [oldest] = inWindow;
  if (inWindow.length >= TOKENS_PER_HOUR && oldest !== undefined) {
    const seconds = Math.min(3600, Math.max(1, Math.ceil((oldest.issued_at + HOUR_MS - now) / 1_000)));
    return response(429, { code: "rate_limited", message: "Mock request could not be completed", scope: "project" }, { "Retry-After": String(seconds) });
  }
  const issued: MockDiagnosticToken = { environment: parsed.data.environment, source_class: parsed.data.source_class, issued_at: now, expires_at: now + TOKEN_TTL_MS };
  writeState({ ...state, diagnosticTokens: { ...state.diagnosticTokens, [project.id]: [...inWindow, issued] } });
  const token: Schemas["DiagnosticToken"] = {
    token: diagnosticTokenValueOf(issued.environment), environment: issued.environment, source_class: issued.source_class, expires_at: iso(issued.expires_at), max_events: 10,
  };
  return response(201, token, { "Cache-Control": "no-store" });
}

/** The newest live token per source class replaces the fixture's check of that class. */
function activeChecks(fixture: Diagnostics["active_checks"], tokens: readonly MockDiagnosticToken[], environment: EnvironmentName): Diagnostics["active_checks"] {
  const now = Date.now();
  const live = new Map(tokens.filter((token) => token.environment === environment).map((token) => [token.source_class, token]));
  const issued = [...live.values()].filter((token) => token.expires_at > now).map((token) => ({ source_class: token.source_class, expires_at: iso(token.expires_at) }));
  return [...fixture.filter((check) => !issued.some((item) => item.source_class === check.source_class)), ...issued];
}

function readDiagnostics({ state, project }: MockProjectRoute, url: URL): Response {
  countRequest("getDiagnostics");
  const environment = url.searchParams.get("environment") ?? "production";
  if (!isEnvironment(environment)) return failure(422, "validation_failed");
  const chosen = chosenErrorOf("getDiagnostics");
  if (chosen !== null) return chosen;
  const scenario = referenceScenario();
  if (scenario === "error") return response(503, { code: "temporarily_unavailable", message: "Unavailable" });
  const found = diagnostics.cases.find((item) => item.id === scenario)
    ?? diagnostics.cases.find((item) => item.response.status === scenario)
    ?? diagnostics.cases.find((item) => item.response.status === "accepted");
  if (found === undefined) throw new Error("The shared diagnostics fixture has no accepted case");
  const tokens = state.diagnosticTokens[project.id] ?? [];
  return response(200, { ...found.response, environment, active_checks: activeChecks(found.response.active_checks, tokens, environment) });
}

export function handleIntegration(request: Request, path: string, body: unknown): Response | undefined {
  if (!ROUTE.test(path)) return undefined;
  const route = resolveProject(path);
  if (route === null) return undefined;
  if (route instanceof Response) return route;
  const { tail } = route;
  const rotation = ROTATE.exec(tail)?.[1];
  if (request.method === "GET" && tail === "/environments") {
    return chosenErrorOf("listEnvironments") ?? response(200, route.state.environments[route.project.id] ?? mockEnvironments);
  }
  if (request.method === "POST" && rotation !== undefined) return chosenErrorOf("rotatePublicId") ?? rotate(route, decodeURIComponent(rotation));
  if (request.method === "POST" && tail === "/diagnostics/token") return chosenErrorOf("createDiagnosticToken") ?? issueToken(route, body);
  if (request.method === "GET" && tail === "/diagnostics") return readDiagnostics(route, new URL(request.url));
  return undefined;
}
