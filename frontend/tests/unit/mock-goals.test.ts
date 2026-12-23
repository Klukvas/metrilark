// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it } from "vitest";

import type { components } from "@/lib/api/schema.gen";
import type { Report } from "@/lib/reports/types";
import { MOCK_CSRF_TOKEN, MOCK_ORG_ID } from "@/mocks/data";
import { REPORT_DATA_COOKIE, REPORT_ERROR_COOKIE } from "@/mocks/reports";
import { readState, writeState } from "@/mocks/state";
import { createMockFetch } from "@/mocks/transport";

import { eventBreakdown } from "../../fixtures/dto/event-breakdown";
import { contractFunnel, eightStepFunnel, funnelList, funnelReportOf } from "../../fixtures/dto/funnels";
import { browserEventGoal, browserPageviewGoal, goalList, hostileGoalList, serverEventGoal } from "../../fixtures/dto/goals-list";
import { goalsReport } from "../../fixtures/dto/goals-report-empty";
import { emptyPropertyKeys, propertyKeyRegistry } from "../../fixtures/dto/property-keys";

type Schemas = components["schemas"];

const initial = readState();
const fetchMock = createMockFetch();
const project = initial.projects[MOCK_ORG_ID]?.items[0];
if (!project) throw new Error("Shared project fixture missing");
const PROJECT_PATH = `/v1/orgs/${MOCK_ORG_ID}/projects/${project.id}`;
const PERIOD = "environment=production&from=2026-11-01&to=2026-11-07";

function request(method: string, path: string, body?: unknown, headers: Readonly<Record<string, string>> = {}): Promise<Response> {
  return fetchMock(new Request(`http://localhost/api${PROJECT_PATH}${path}`, {
    method, headers: { "Content-Type": "application/json", "X-CSRF-Token": MOCK_CSRF_TOKEN, ...headers },
    ...(body === undefined ? {} : { body: JSON.stringify(body) }),
  }));
}

const setCookie = (name: string, value: string) => { document.cookie = `${name}=${encodeURIComponent(value)}; path=/`; };
const clearCookie = (name: string) => { document.cookie = `${name}=; path=/; expires=Thu, 01 Jan 1970 00:00:00 GMT`; };

beforeEach(() => { sessionStorage.clear(); writeState(initial); });
afterEach(() => { clearCookie(REPORT_ERROR_COOKIE); clearCookie(REPORT_DATA_COOKIE); });

const fieldsOf = async (answer: Response) => ((await answer.json()) as Schemas["Error"]).details?.fields;

describe("mock goals", () => {
  it("lists the demo goals, and hostile names with mlk_report_data=hostile", async () => {
    expect(await (await request("GET", "/goals")).json()).toEqual(goalList);
    setCookie(REPORT_DATA_COOKIE, "hostile");
    expect(await (await request("GET", "/goals")).json()).toEqual(hostileGoalList);
  });

  it("creates, renames without touching the condition, and deletes", async () => {
    const created = await request("POST", "/goals", { name: "Подписка", match: { type: "event", name: "newsletter_subscribe" } });
    expect(created.status).toBe(201);
    const goal = await created.json() as Schemas["Goal"];
    expect(goal).toMatchObject({ name: "Подписка", match: { type: "event", name: "newsletter_subscribe" } });

    const renamed = await request("PATCH", `/goals/${goal.id}`, { name: "Рассылка", match: { type: "pageview", path: "/" } });
    expect(renamed.status).toBe(200);
    expect(await renamed.json()).toEqual({ ...goal, name: "Рассылка" });

    expect((await request("DELETE", `/goals/${goal.id}`)).status).toBe(204);
    expect(((await (await request("GET", "/goals")).json()) as Schemas["GoalList"]).items).toEqual(goalList.items);
    expect((await request("DELETE", `/goals/${goal.id}`)).status).toBe(404);
  });

  it("the same condition is already_exists, a browser source by default included", async () => {
    const answer = await request("POST", "/goals", { name: "Ещё регистрация", match: { type: "event", name: "signup" } });
    expect(answer.status).toBe(409);
    expect(await answer.json()).toMatchObject({ code: "already_exists" });
    const pageview = await request("POST", "/goals", { name: "Тарифы", match: browserPageviewGoal.match });
    expect(pageview.status).toBe(409);
  });

  it("the 101st goal is limit_exceeded", async () => {
    for (let index = goalList.items.length; index < 100; index += 1) {
      expect((await request("POST", "/goals", { name: `Цель ${index}`, match: { type: "pageview", path: `/page-${index}` } })).status).toBe(201);
    }
    const answer = await request("POST", "/goals", { name: "Лишняя", match: { type: "pageview", path: "/one-more" } });
    expect(answer.status).toBe(409);
    expect(await answer.json()).toMatchObject({ code: "limit_exceeded" });
  });

  it("an invalid goal is a field error", async () => {
    const answer = await request("POST", "/goals", { name: "", match: { type: "pageview", name: "signup" } });
    expect(answer.status).toBe(422);
    expect(await fieldsOf(answer)).toEqual(expect.arrayContaining([{ path: "/name", code: "required" }]));
  });

  it("deleting the primary goal clears it on the project", async () => {
    expect((await request("PATCH", "", { primary_goal_id: browserEventGoal.id })).status).toBe(200);
    expect((await request("DELETE", `/goals/${browserEventGoal.id}`)).status).toBe(204);
    const projects = await (await fetchMock(new Request(`http://localhost/api/v1/orgs/${MOCK_ORG_ID}/projects`))).json() as Schemas["ProjectList"];
    expect(projects.items.find((item) => item.id === project.id)?.primary_goal_id).toBeNull();
  });
});

describe("mock primary goal", () => {
  it.each([
    [serverEventGoal.id, "no_visitor_identity"],
    ["goal_01j3tw4000e008000000000063", "not_found"],
  ])("%s is refused with the field code %s", async (goalId, code) => {
    const answer = await request("PATCH", "", { primary_goal_id: goalId });
    expect(answer.status).toBe(422);
    expect(await fieldsOf(answer)).toEqual([{ path: "/primary_goal_id", code }]);
  });

  it("a browser goal becomes primary and null clears it", async () => {
    expect(await (await request("PATCH", "", { primary_goal_id: browserEventGoal.id })).json()).toMatchObject({ primary_goal_id: browserEventGoal.id });
    expect(await (await request("PATCH", "", { primary_goal_id: null })).json()).toMatchObject({ primary_goal_id: null });
  });
});

describe("mock funnels", () => {
  const steps = [{ type: "pageview", path: "/pricing" }, { type: "event", name: "signup" }];

  it("lists, reads, updates and deletes", async () => {
    expect(await (await request("GET", "/funnels")).json()).toEqual(funnelList);
    expect(await (await request("GET", `/funnels/${eightStepFunnel.id}`)).json()).toEqual(eightStepFunnel);
    const updated = await request("PATCH", `/funnels/${contractFunnel.id}`, { window: "day" });
    expect(await updated.json()).toMatchObject({ id: contractFunnel.id, window: "day", steps: contractFunnel.steps });
    expect((await request("DELETE", `/funnels/${contractFunnel.id}`)).status).toBe(204);
    expect((await request("GET", `/funnels/${contractFunnel.id}`)).status).toBe(404);
  });

  it("creates a funnel with the visit window by default", async () => {
    const answer = await request("POST", "/funnels", { name: "Новая", steps });
    expect(answer.status).toBe(201);
    expect(await answer.json()).toMatchObject({ name: "Новая", steps, window: "visit" });
  });

  it("a server step is a field error at that step, as the API answers", async () => {
    const answer = await request("POST", "/funnels", { name: "Покупка", steps: [steps[0], { type: "event", name: "invoice.paid", source_class: "trusted_server" }] });
    expect(answer.status).toBe(422);
    expect(await fieldsOf(answer)).toEqual([{ path: "/steps/1/source_class", code: "invalid_format" }]);
    const patched = await request("PATCH", `/funnels/${contractFunnel.id}`, { steps: [{ type: "event", name: "invoice.paid", source_class: "trusted_server" }, steps[1]] });
    expect(await fieldsOf(patched)).toEqual([{ path: "/steps/0/source_class", code: "invalid_format" }]);
  });

  it("the 51st funnel is limit_exceeded", async () => {
    for (let index = funnelList.items.length; index < 50; index += 1) {
      expect((await request("POST", "/funnels", { name: `Воронка ${index}`, steps })).status).toBe(201);
    }
    const answer = await request("POST", "/funnels", { name: "Лишняя", steps });
    expect(answer.status).toBe(409);
    expect(await answer.json()).toMatchObject({ code: "limit_exceeded" });
  });
});

describe("mock reads of the 4-02 screens", () => {
  it("answers event names, the property key registry per environment and a breakdown by name", async () => {
    expect(((await (await request("GET", "/event-names")).json()) as Schemas["EventNameList"]).items.length).toBeGreaterThan(0);
    expect(await (await request("GET", "/properties?environment=production")).json()).toEqual(propertyKeyRegistry);
    expect(await (await request("GET", "/properties?environment=staging")).json()).toEqual(emptyPropertyKeys);
    const byName = await (await request("GET", `/reports/breakdown/name?${PERIOD}`)).json() as Report;
    expect(byName.data).toEqual(eventBreakdown.data);
  });

  it("the goals report follows the list: a new goal gets a zero row, a renamed one its new name", async () => {
    const created = await (await request("POST", "/goals", { name: "Новая", match: { type: "event", name: "cta:click" } })).json() as Schemas["Goal"];
    await request("PATCH", `/goals/${browserEventGoal.id}`, { name: "Регистрация на сайте" });
    const rows = ((await (await request("GET", `/reports/goals?${PERIOD}`)).json()) as Report).data.goals?.rows ?? [];
    expect(rows.find((row) => row.goal_id === browserEventGoal.id)?.name).toBe("Регистрация на сайте");
    expect(rows.find((row) => row.goal_id === created.id)).toMatchObject({ name: "Новая", source_class: "public_browser" });
  });

  it("answers the goals report and the report of a known funnel only", async () => {
    const rows = ((await (await request("GET", `/reports/goals?${PERIOD}`)).json()) as Report).data.goals?.rows ?? [];
    // Every goal of the project is a row, as in the API: the fixture's numbers for the goals it knows, zero for the rest.
    expect(rows.map((row) => row.goal_id)).toEqual(goalList.items.map((goal) => goal.id));
    expect(rows.filter((row) => row.goal_id !== browserPageviewGoal.id)).toEqual(goalsReport.data.goals?.rows);
    const pageview = rows.find((row) => row.goal_id === browserPageviewGoal.id);
    expect(pageview?.source_class).toBe("public_browser");
    expect(pageview?.metrics.map((metric) => [metric.key, metric.value, metric.numerator ?? null])).toEqual([["conversion_rate", 0, 0], ["goal_events", 0, null]]);
    const funnel = await request("GET", `/reports/funnels/${eightStepFunnel.id}?${PERIOD}`);
    expect(((await funnel.json()) as Report).data).toEqual(funnelReportOf(eightStepFunnel).data);
    expect((await request("GET", `/reports/funnels/fnl_01j3tw4000e008000000001w99?${PERIOD}`)).status).toBe(404);
  });

  it("the goals report follows the reference scenario: no visits — zero events and no conversion; an error — 503", async () => {
    setCookie("mlk_reference", "zero");
    const rows = ((await (await request("GET", `/reports/goals?${PERIOD}`)).json()) as Report).data.goals?.rows ?? [];
    expect(rows.map((row) => row.goal_id)).toEqual(goalList.items.map((goal) => goal.id));
    for (const row of rows) {
      expect(row.metrics.find((metric) => metric.key === "goal_events")?.value).toBe(0);
      expect(row.metrics.find((metric) => metric.key === "conversion_rate")?.value).toBeNull();
    }
    setCookie("mlk_reference", "error");
    expect((await request("GET", `/reports/goals?${PERIOD}`)).status).toBe(503);
    clearCookie("mlk_reference");
  });

  it("the overview with a goal of the project adds its metrics; a goal it does not have is 404, as the API answers (R10)", async () => {
    const withGoal = (await (await request("GET", `/reports/overview?${PERIOD}&compare=previous_period&goal_id=${browserEventGoal.id}`)).json()) as Report;
    const known = goalsReport.data.goals?.rows.find((row) => row.goal_id === browserEventGoal.id);
    expect(withGoal.data.metrics?.filter((metric) => metric.key === "conversion_rate" || metric.key === "goal_events")).toEqual(known?.metrics);
    expect(withGoal.data.metrics?.find((metric) => metric.key === "visitors")).toBeDefined();
    expect(withGoal.scope.project_id).toBe(project.id);

    await request("DELETE", `/goals/${browserEventGoal.id}`);
    const gone = await request("GET", `/reports/overview?${PERIOD}&goal_id=${browserEventGoal.id}`);
    expect(gone.status).toBe(404);
    expect(await gone.json()).toMatchObject({ code: "not_found" });
  });
});

describe("mock settings", () => {
  it("answers the ETag and requires it back", async () => {
    const read = await request("GET", "/settings");
    const etag = read.headers.get("ETag");
    const settings = await read.json() as Schemas["ProjectSettings"];
    expect(etag).toBe(`"${settings.config_version}"`);

    const missing = await request("PATCH", "/settings", { domains: ["example.com"] });
    expect(missing.status).toBe(428);
    expect(await missing.json()).toMatchObject({ code: "precondition_required" });

    const saved = await request("PATCH", "/settings", { domains: ["WWW.Example.com"] }, { "If-Match": etag ?? "" });
    expect(saved.status).toBe(200);
    expect(saved.headers.get("ETag")).toBe(`"${settings.config_version + 1}"`);
    expect(await saved.json()).toMatchObject({ domains: ["example.com"], config_version: settings.config_version + 1 });

    const stale = await request("PATCH", "/settings", { domains: [] }, { "If-Match": etag ?? "" });
    expect(stale.status).toBe(412);
    expect(await stale.json()).toMatchObject({ code: "version_conflict" });
  });

  it.each([
    ["co.uk", "domain_public_suffix"],
    ["localhost", "domain_single_label"],
    ["exa mple.com", "invalid_format"],
  ])("domain %s is refused with %s at its index", async (domain, code) => {
    const answer = await request("PATCH", "/settings", { domains: ["example.com", domain] }, { "If-Match": "\"1\"" });
    expect(answer.status).toBe(422);
    expect(await fieldsOf(answer)).toEqual([{ path: "/domains/1", code }]);
  });
});

describe("mock errors of the 4-02 operations", () => {
  it("a case answers its own operation, not the neighbouring reads or the reports", async () => {
    setCookie(REPORT_ERROR_COOKIE, "err-create-goal-exists");
    expect((await request("POST", "/goals", { name: "Новая", match: { type: "pageview", path: "/new" } })).status).toBe(409);
    expect((await request("GET", "/goals")).status).toBe(200);
    expect((await request("GET", `/reports/overview?${PERIOD}`)).status).toBe(200);
  });

  it("a report case answers the goals and funnel reports as well", async () => {
    setCookie(REPORT_ERROR_COOKIE, "err-funnel-report-restoring");
    expect((await request("GET", `/reports/funnels/${contractFunnel.id}?${PERIOD}`)).status).toBe(503);
    expect((await request("GET", `/reports/goals?${PERIOD}`)).status).toBe(503);
    expect((await request("GET", "/funnels")).status).toBe(200);
  });
});
