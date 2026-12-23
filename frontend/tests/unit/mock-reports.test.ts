// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it } from "vitest";

import type { components } from "@/lib/api/schema.gen";
import type { Report } from "@/lib/reports/types";
import { MOCK_CSRF_TOKEN, MOCK_ORG_ID } from "@/mocks/data";
import { REGISTRY_HOLD_COOKIE, REPORT_DATA_COOKIE, REPORT_ERROR_COOKIE, REPORT_REQUESTS_KEY } from "@/mocks/reports";
import { readState } from "@/mocks/state";
import { createMockFetch } from "@/mocks/transport";
import rangeEstimateFixture from "@fixtures/dto/range-estimate.json";

import { HOSTILE_STRINGS } from "../../e2e-shared/hostile-strings";
import { breakdownByDimension } from "../../fixtures/dto/breakdown-dimensions";
import { dimensionList } from "../../fixtures/dto/dimensions";
import { allErrorCases, type ErrorCase } from "../../fixtures/dto/errors";
import { overviewReference } from "../../fixtures/dto/overview-reference";

type Schemas = components["schemas"];

const fetchMock = createMockFetch();
const project = readState().projects[MOCK_ORG_ID]?.items[0];
if (!project) throw new Error("Shared project fixture missing");
const PROJECT_PATH = `/v1/orgs/${MOCK_ORG_ID}/projects/${project.id}`;
const PERIOD = "environment=production&from=2026-11-01&to=2026-11-07";

const setCookie = (name: string, value: string) => { document.cookie = `${name}=${encodeURIComponent(value)}; path=/`; };
const clearCookie = (name: string) => { document.cookie = `${name}=; path=/; expires=Thu, 01 Jan 1970 00:00:00 GMT`; };
const get = (path: string) => fetchMock(new Request(`http://localhost/api${PROJECT_PATH}${path}`));

beforeEach(() => { sessionStorage.clear(); });
afterEach(() => { clearCookie(REPORT_ERROR_COOKIE); clearCookie(REPORT_DATA_COOKIE); clearCookie(REGISTRY_HOLD_COOKIE); });

const GOAL_PATH = "/goals/goal_01j3tw4000e008000000000061";
const FUNNEL_PATH = "/funnels/fnl_01j3tw4000e008000000001w01";

const ORG_PATH = `/v1/orgs/${MOCK_ORG_ID}`;
const EXPORT_PATH = `${ORG_PATH}/exports/exp_01jfdc0000e00800000000x004`;

/**
 * The 4-02 (S1), 4-03 (S1) and 4-13 (S2) operations answer their own cases at their own routes; a case for one of
 * them answers nothing else. A route under the project is relative to it, an organization's route starts with `/v1/`.
 */
const OWN_ROUTES: Readonly<Record<string, readonly [string, string]>> = {
  listGoals: ["GET", "/goals"], createGoal: ["POST", "/goals"], updateGoal: ["PATCH", GOAL_PATH], deleteGoal: ["DELETE", GOAL_PATH],
  listFunnels: ["GET", "/funnels"], createFunnel: ["POST", "/funnels"], getFunnel: ["GET", FUNNEL_PATH], updateFunnel: ["PATCH", FUNNEL_PATH], deleteFunnel: ["DELETE", FUNNEL_PATH],
  listEventNames: ["GET", "/event-names"], listPropertyKeys: ["GET", "/properties?environment=production"],
  getProjectSettings: ["GET", "/settings"], updateProjectSettings: ["PATCH", "/settings"], updateProject: ["PATCH", ""],
  listEnvironments: ["GET", "/environments"], rotatePublicId: ["POST", "/environments/production/rotate-public-id"],
  getDiagnostics: ["GET", "/diagnostics?environment=production"], createDiagnosticToken: ["POST", "/diagnostics/token"],
  createExport: ["POST", "/exports"], listExports: ["GET", `${ORG_PATH}/exports`], getExport: ["GET", EXPORT_PATH], downloadExport: ["GET", `${EXPORT_PATH}/file`],
  approvePropertyKey: ["POST", "/properties/referral_code/approve"], denyPropertyKey: ["POST", "/properties/plan/deny"],
  requestPropertyDeletion: ["POST", "/property-deletions"], getPropertyDeletion: ["GET", "/property-deletions/pdl_01j3tw4000e008000000000a01"],
  listAuditEvents: ["GET", `${ORG_PATH}/audit`], getRealtimeReport: ["GET", "/reports/realtime?environment=production"],
};

/** Range-estimate cases answer the estimate, the 4-02 and 4-03 operations their own routes; every other case answers the reports. */
function routeOf(item: ErrorCase): readonly [string, string] {
  if (item.operation === "getRangeEstimate") return ["GET", `/reports/range-estimate?${PERIOD}&report=overview`];
  return OWN_ROUTES[item.operation] ?? ["GET", `/reports/overview?${PERIOD}`];
}

const send = ([method, path]: readonly [string, string]) => fetchMock(new Request(`http://localhost/api${path.startsWith("/v1/") ? path : `${PROJECT_PATH}${path}`}`, {
  method, headers: { "Content-Type": "application/json", "X-CSRF-Token": MOCK_CSRF_TOKEN }, ...(method === "PATCH" || method === "POST" ? { body: "{}" } : {}),
}));

describe("mock report errors chosen by mlk_report_error", () => {
  it.each(allErrorCases.map((item) => [item.id, item] as const))("%s is answered with its status, body and headers", async (_id, item) => {
    setCookie(REPORT_ERROR_COOKIE, item.id);
    const answer = await send(routeOf(item));
    expect(answer.status).toBe(item.status);
    expect(await answer.json()).toEqual(item.response);
    for (const [name, value] of Object.entries(item.headers)) expect(answer.headers.get(name)).toBe(value);
  });

  it("a report case answers overview, series and any breakdown, but not the estimate", async () => {
    setCookie(REPORT_ERROR_COOKIE, "err-reports-restoring");
    for (const path of [`/reports/overview?${PERIOD}`, `/reports/timeseries?${PERIOD}&metric=pageviews`, `/reports/breakdown/path?${PERIOD}`, `/reports/breakdown/browser?${PERIOD}`]) {
      expect((await get(path)).status).toBe(503);
    }
    expect((await get(`/reports/range-estimate?${PERIOD}&report=overview`)).status).toBe(200);
  });

  it("asking for exactly the allowed_period gets data", async () => {
    const withPeriod = allErrorCases.filter((item) => item.response.details?.allowed_period !== undefined);
    expect(withPeriod.length).toBeGreaterThan(0);
    for (const item of withPeriod) {
      const allowed = item.response.details?.allowed_period;
      if (!allowed) throw new Error(`${item.id} lost its allowed_period`);
      setCookie(REPORT_ERROR_COOKIE, item.id);
      const answer = await get(`/reports/breakdown/browser?environment=production&from=${allowed.from}&to=${allowed.to}`);
      expect(answer.status).toBe(200);
      expect(((await answer.json()) as Report).period).toMatchObject({ from: allowed.from, to: allowed.to });
    }
  });

  it("counts every report request per operation for e2e", async () => {
    setCookie(REPORT_ERROR_COOKIE, "err-temporarily-unavailable");
    await get(`/reports/overview?${PERIOD}`);
    await get(`/reports/overview?${PERIOD}`);
    await get(`/dimensions?environment=production`);
    expect(JSON.parse(sessionStorage.getItem(REPORT_REQUESTS_KEY) ?? "{}")).toEqual({ getOverviewReport: 2, listDimensions: 1 });
  });
});

describe("mock report data", () => {
  it("without a chosen error the reference overview is unchanged", async () => {
    const answer = await get(`/reports/overview?${PERIOD}`);
    expect(answer.status).toBe(200);
    expect(((await answer.json()) as Report).data).toEqual(overviewReference.data);
  });

  it("breaks down by every fixture dimension, with the referrer_source null row", async () => {
    for (const [dimension, report] of breakdownByDimension) {
      if (dimension === "path") continue;
      const answer = await get(`/reports/breakdown/${encodeURIComponent(dimension)}?${PERIOD}`);
      expect(answer.status).toBe(200);
      const body = (await answer.json()) as Report;
      expect(body.data.breakdown?.rows).toEqual(report.data.breakdown?.rows);
      expect(body.scope.project_id).toBe(project.id);
    }
    const sources = (await (await get(`/reports/breakdown/referrer_source?${PERIOD}`)).json()) as Report;
    expect(sources.data.breakdown?.rows.some((row) => row.value === null)).toBe(true);
  });

  it("a known dimension without data is an empty answer; an unknown one is refused", async () => {
    const empty = (await (await get(`/reports/breakdown/utm_term?${PERIOD}`)).json()) as Report;
    expect(empty.data.breakdown).toMatchObject({ dimension: "utm_term", scope: "visit", rows: [], other: null });
    expect((await get(`/reports/breakdown/email?${PERIOD}`)).status).toBe(404);
  });

  it("applies search to named values and limit", async () => {
    const found = (await (await get(`/reports/breakdown/referrer_source?${PERIOD}&search=GIT`)).json()) as Report;
    expect(found.data.breakdown?.rows.map((row) => row.value)).toEqual(["GitHub"]);
    const limited = (await (await get(`/reports/breakdown/browser?${PERIOD}&limit=2`)).json()) as Report;
    expect(limited.data.breakdown).toMatchObject({ limit: 2, truncated: true });
    expect(limited.data.breakdown?.rows).toHaveLength(2);
  });

  it("serves hostile values for every free-text dimension with mlk_report_data=hostile", async () => {
    setCookie(REPORT_DATA_COOKIE, "hostile");
    for (const dimension of ["path", "utm_campaign", "referrer_source", "prop:plan"]) {
      const body = (await (await get(`/reports/breakdown/${encodeURIComponent(dimension)}?${PERIOD}`)).json()) as Report;
      expect(body.data.breakdown?.rows.map((row) => row.value)).toEqual(HOSTILE_STRINGS.map((hostile) => hostile.value));
    }
  });

  it("listDimensions answers the local DimensionList", async () => {
    const body = (await (await get("/dimensions?environment=production")).json()) as Schemas["DimensionList"];
    expect(body).toEqual(dimensionList);
    expect(body.items.find((item) => item.dimension === "prop:session_hash")).toMatchObject({ filterable: false, reason: "excluded" });
  });

  it("getRangeEstimate answers the matching case of range-estimate.json, otherwise allowed", async () => {
    for (const item of rangeEstimateFixture.cases) {
      const query = new URLSearchParams({ environment: "production", from: item.request.from, to: item.request.to, report: item.request.report });
      expect(await (await get(`/reports/range-estimate?${query.toString()}`)).json()).toEqual(item.response);
    }
    expect(await (await get(`/reports/range-estimate?${PERIOD}&report=timeseries`)).json()).toEqual({ report: "timeseries", route: "aggregates", allowed: true });
  });
});

describe("mock registry hold chosen by mlk_registry_hold", () => {
  const read = async (path: string): Promise<unknown> => (await fetchMock(new Request(`http://localhost/api${path}`))).json();

  it("without the cookie no project and no organization is held", async () => {
    const projects = (await read(`/v1/orgs/${MOCK_ORG_ID}/projects`)) as Schemas["ProjectList"];
    expect(projects.items.every((item) => item.registry_hold === null)).toBe(true);
    const session = (await read("/session")) as Schemas["CurrentSession"];
    expect(session.organizations.every((item) => item.registry_hold === null)).toBe(true);
  });

  it("holds exactly the project or organization it names", async () => {
    setCookie(REGISTRY_HOLD_COOKIE, project.id);
    const projects = (await read(`/v1/orgs/${MOCK_ORG_ID}/projects`)) as Schemas["ProjectList"];
    expect(projects.items.filter((item) => item.registry_hold !== null).map((item) => item.id)).toEqual([project.id]);

    setCookie(REGISTRY_HOLD_COOKIE, MOCK_ORG_ID);
    const session = (await read("/session")) as Schemas["CurrentSession"];
    expect(session.organizations.filter((item) => item.registry_hold !== null).map((item) => item.id)).toEqual([MOCK_ORG_ID]);
  });
});
