import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, join } from "node:path";
import { runInNewContext } from "node:vm";
import { expect, test, type Page } from "@playwright/test";
import { gateInvitationRole, gateProjectContent } from "../e2e-shared/gate-harness-actions";
import { completeGateStepUp, inviteGateAdmin } from "../e2e-shared/gate-authorization-fixtures";
import type { APIRequestContext } from "@playwright/test";
import { inspect } from "node:util";
import { EventEmitter } from "node:events";
import { gateResponseDuring, gateSafeUrl, withGateActionDiagnostics } from "../e2e-shared/gate-action-diagnostics";
import type { Response } from "@playwright/test";

process.env.PLAYWRIGHT_NO_COPY_PROMPT = "1";

// Use the installed, pinned Playwright selector engine, not a second label/text
// algorithm. jsdom supplies DOM only: no browser, fixture, layout or network.
function offlineDom(html: string): { page: Page; close(): void } {
  const require = createRequire(import.meta.url);
  const playwrightRequire = createRequire(createRequire(require.resolve("@playwright/test")).resolve("playwright"));
  const bundle = readFileSync(join(dirname(playwrightRequire.resolve("playwright-core/package.json")), "lib/coreBundle.js"), "utf8");
  const assignment = bundle.slice(bundle.indexOf("// packages/playwright-core/src/generated/injectedScriptSource.ts")).split("\n")
    .find((line) => line.trimStart().startsWith("source5 = "));
  if (!assignment) throw new Error("Pinned Playwright injected source changed; update offline DOM adapter");
  const source: unknown = runInNewContext(assignment.replace("source5 = ", "").replace(/;$/, ""));
  if (typeof source !== "string") throw new Error("Pinned Playwright injected source is invalid");
  type Engine = { parseSelector(selector: string): unknown; querySelectorAll(selector: unknown, root: Document): Element[] };
  type Dom = { window: { document: Document; eval(source: string): unknown; close(): void } };
  const { JSDOM } = require("jsdom") as { JSDOM: new (html: string, options: { runScripts: string }) => Dom };
  const dom = new JSDOM(html, { runScripts: "outside-only" });
  const exports = dom.window.eval(`(()=>{const module={exports:{}};${source};return module.exports;})()`) as {
    InjectedScript(): new (window: unknown, options: unknown) => Engine;
  };
  const EngineClass = exports.InjectedScript();
  const engine = new EngineClass(dom.window, { isUnderTest: true, sdkLanguage: "javascript", testIdAttributeName: "data-testid", browserName: "chromium", customEngines: [] });
  type Query = { selector: string; locator(selector: string): Query; getByRole(role: string, options?: { name?: string; exact?: boolean }): Query;
    getByText(text: string): Query; getByLabel(text: string): Query; filter(options: { has?: Query; hasText?: RegExp }): Query; count(): Promise<number> };
  const query = (selector: string): Query => {
    const append = (next: string) => query(selector ? `${selector} >> ${next}` : next);
    return { selector, locator: append,
      getByRole: (role, options) => append(`internal:role=${role}[include-hidden=true]${options?.name ? `[name=${JSON.stringify(options.name)}s]` : ""}`),
      getByText: (text) => append(`internal:text=${JSON.stringify(text)}s`),
      getByLabel: (text) => append(`internal:label=${JSON.stringify(text)}s`),
      filter: (options) => options.has ? append(`internal:has=${JSON.stringify(options.has.selector)}`)
        : append(`internal:has-text=${String(options.hasText)}`),
      count: () => Promise.resolve(engine.querySelectorAll(engine.parseSelector(selector), dom.window.document).length) };
  };
  return { page: query("") as unknown as Page, close: () => dom.window.close() };
}

test("stage1-gate: offline report identity is unique despite the current project switcher link", async () => {
  const dom = offlineDom('<main><button>Проект: Alpha</button><a href="/alpha">Alpha</a><div><p>Alpha</p><h1>Обзор проекта</h1></div></main>');
  try {
    expect(await gateProjectContent(dom.page, "Alpha").count()).toBe(1);
    expect(await gateProjectContent(dom.page, "Beta").count()).toBe(0);
  } finally { dom.close(); }
});

test("stage1-gate: offline admin invitation selects its form role with wrapped option labels", async () => {
  const source = readFileSync(new URL("../src/components/management/team-invitations.tsx", import.meta.url), "utf8");
  expect(source).toContain('<span>Роль приглашения</span><select');
  const dom = offlineDom('<form><label>Роль участника<select><option>Наблюдатель</option></select></label><button>Сохранить роль</button></form>'
    + '<form><label><span>Роль приглашения</span><select name="role"><option value="viewer">Наблюдатель</option><option value="admin">Администратор</option><option value="owner">Владелец</option></select></label><button>Отправить приглашение</button></form>');
  try {
    expect(await dom.page.getByLabel("Роль приглашения", { exact: true }).count()).toBe(0);
    expect(await gateInvitationRole(dom.page).count()).toBe(1);
  } finally { dom.close(); }
});

for (const action of ["invitation", "step-up"] as const) {
  test(`stage1-gate: offline ${action} retains original cause identity and useful safe diagnostics`, async () => {
    const privateValue = "synthetic-private-fragment";
    const nested = new Error(`private password ${privateValue}`);
    const original = new Error(`locator.fill: Timeout 15000ms exceeded; value=${privateValue}; user@example.test` , { cause: nested });
    original.name = "TimeoutError";
    original.stack = `TimeoutError: password=${privateValue}\n at helper (/private/secret/${privateValue}/gate-fixture.ts:42:7)\n at unknown (/private/${privateValue}.ts:3:9)`;
    Object.assign(original, { request: { headers: { cookie: privateValue } }, fragment: privateValue });
    const page = { goto: () => Promise.reject(original), url: () => `https://user@example.test/invite?token=${privateValue}#${privateValue}`,
      on: () => undefined, off: () => undefined,
      getByRole: () => ({ getByLabel: () => ({ fill: () => Promise.reject(original) }) }) } as unknown as Page;
    let caught: unknown;
    try {
      if (action === "invitation") await inviteGateAdmin(page, page, {} as APIRequestContext, { id: "org_fixture", path: "/o/org_fixture", name: "Fixture" }, "https://app.example.test");
      else await completeGateStepUp(page, privateValue);
    } catch (error) { caught = error; }
    expect(caught instanceof Error).toBe(true);
    const failure = caught as Error;
    // Boolean identity assertion avoids printing the deliberately unsafe input.
    expect(failure.cause === original).toBe(true);
    expect((failure.cause as Error).cause === nested).toBe(true);
    const serialized = JSON.stringify(failure, Object.getOwnPropertyNames(failure));
    const recursive = inspect(failure, { depth: 10, showHidden: true });
    for (const report of [String(failure), failure.stack ?? "", serialized, recursive]) {
      expect(report.includes(privateValue)).toBe(false);
      expect(report.includes("user@example.test")).toBe(false);
      expect(report.includes("?token=")).toBe(false);
    }
    expect(failure.message).toContain("step=");
    expect(failure.message).toContain("statuses=");
    expect(original.message).toContain("locator.fill");
    expect(original.stack).toContain("gate-fixture.ts:42:7");
  });
}

test("stage1-gate: offline HTTP failure reports safe step and status and cleans all response listeners", async () => {
  const events = new EventEmitter();
  const path = "/api/v1/orgs/org_fixture/invitations";
  const page = Object.assign(events, { url: () => "https://app.example.test/o/org_fixture/team?token=synthetic-query#synthetic-fragment" }) as unknown as Page;
  const response = { url: () => `https://app.example.test${path}?email=user@example.test`, status: () => 503,
    request: () => ({ method: () => "POST" }) } as Response;
  let failure: unknown;
  try {
    await withGateActionDiagnostics("admin invitation", [page], async (step) => step("submit invitation", async () => {
      const result = await gateResponseDuring(page, path, () => { events.emit("response", response); return Promise.resolve(); });
      expect(result.status()).toBe(201);
    }));
  } catch (error) { failure = error; }
  expect(failure instanceof Error).toBe(true);
  const message = (failure as Error).message;
  expect(message).toContain("step=submit invitation");
  expect(message).toContain('"status":503');
  expect(message).toContain("https:/o/org_fixture/team");
  for (const privatePart of ["synthetic-query", "synthetic-fragment", "user@example.test"]) expect(inspect(failure, { depth: 10 }).includes(privatePart)).toBe(false);
  expect(events.listenerCount("response")).toBe(0);
  const original = new Error("locator.click: action failed");
  let actionCause: unknown;
  try { await gateResponseDuring(page, path, () => Promise.reject(original)); } catch (error) { actionCause = error; }
  expect(actionCause === original).toBe(true);
  expect(events.listenerCount("response")).toBe(0);
  // Let any cancellation rejection settle; Playwright fails unhandled rejections.
  await new Promise((resolve) => setImmediate(resolve));
});

test("stage1-gate: offline diagnostic URLs exclude userinfo email and opaque route segments", () => {
  expect(gateSafeUrl("invalid URL")).toBe("URL unavailable");
  const safe = gateSafeUrl("https://user@example.test/o/org_fixture/team/private-fragment/user%40example.test?token=private-query#private-hash");
  expect(safe).toBe("https:/o/org_fixture/team/[redacted]/[redacted]");
});

for (const [path, finalStatus] of [["/api/v1/orgs/org_fixture/invitations", 201], ["/api/auth/reauth", 200]] as const) {
  test(`stage1-gate: offline ${path} observes the final response after the application's CSRF retry`, async () => {
    const events = new EventEmitter();
    const response = (status: number, code?: string) => ({ url: () => `https://app.example.test${path}`, status: () => status,
      request: () => ({ method: () => "POST" }), json: () => Promise.resolve({ code }) }) as Response;
    const result = await gateResponseDuring(events as unknown as Page, path, async () => {
      events.emit("response", response(403, "csrf_invalid"));
      await new Promise((resolve) => setImmediate(resolve));
      events.emit("response", response(finalStatus));
    });
    expect(result.status()).toBe(finalStatus);
    expect(events.listenerCount("response")).toBe(0);
  });
}

test("stage1-gate: offline terminal authorization failures remain visible after one CSRF retry", async () => {
  const events = new EventEmitter();
  const path = "/api/auth/reauth";
  const response = (code: string) => ({ url: () => `https://app.example.test${path}`, status: () => 403,
    request: () => ({ method: () => "POST" }), json: () => Promise.resolve({ code }) }) as Response;
  const terminal = response("invalid_credentials");
  const result = await gateResponseDuring(events as unknown as Page, path, async () => {
    events.emit("response", response("csrf_invalid"));
    await new Promise((resolve) => setImmediate(resolve));
    events.emit("response", terminal);
  });
  expect(result === terminal).toBe(true);
  expect(result.status()).toBe(403);
  expect(events.listenerCount("response")).toBe(0);
});
