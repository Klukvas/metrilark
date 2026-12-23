import { expect, test } from "@playwright/test";
import { gateRequireSidebarPrefetchEvidence, gateSidebarPrefetchEvidence, runGateTenantSession } from "../e2e-shared/gate-tenant-session";
import { deferred, origin, routedContext } from "./gate-route-fake";

process.env.PLAYWRIGHT_NO_COPY_PROMPT = "1";

const turn = (): Promise<void> => new Promise((resolve) => setImmediate(resolve));

test("stage1-gate: offline delayed route fetch receives only the original admission budget", async () => {
  const fake = routedContext();
  const originalNow = Date.now;
  let clock = originalNow();
  Date.now = () => clock;
  try {
    await runGateTenantSession(fake.context, origin, () => Promise.resolve(), async (_fixture, observation) => {
      const pending = fake.emitRequest("/api/v1/orgs", {}, [], "fetch", { method: "POST", headers: [] });
      clock += 400;
      const finish = observation.finish();
      await pending.releaseRoute();
      expect((await finish)[0]).toMatchObject({ requestId: 1, body: "captured", problems: [], bodyProblems: [] });
      expect(fake.fetchTimeouts).toEqual([600]);
      expect(fake.nativeContinues()).toBe(0);
    }, { timeoutMs: 1_000 });
  } finally { Date.now = originalNow; }
});

test("stage1-gate: offline handler-first ordering never leaves a duplicate admission reservation", async () => {
  const fake = routedContext({ handlerFirst: true });
  await runGateTenantSession(fake.context, origin, async () => {
    await fake.dispatch("/o/owned/team");
  }, async (_fixture, observation, traffic) => {
    expect(await observation.finish()).toMatchObject([{ requestId: 1, body: "captured", problems: [], bodyProblems: [] }]);
    expect(traffic.map(({ requestId }) => requestId)).toEqual([1]);
    expect(fake.operations).toContain("unroute");
    expect(fake.hasRoute()).toBe(false);
  }, { timeoutMs: 30 });
});

for (const method of ["GET", "POST"]) for (const foreign of [false, true]) {
  test(`stage1-gate: offline admitted ${method} route after finish waits for ${foreign ? "foreign" : "own"} body`, async () => {
    const fake = routedContext();
    const body = deferred();
    const path = method === "POST" ? "/api/v1/orgs" : "/o/owned/team";
    await runGateTenantSession(fake.context, origin, () => Promise.resolve(), async (_fixture, observation, traffic) => {
      const pending = fake.emitRequest(path, { bodyWait: body.promise, body: foreign ? "foreign-marker" : "own body" }, [],
        method === "POST" ? "fetch" : "document", { method });
      const first = observation.finish(["foreign-marker"]);
      const second = observation.finish(["foreign-marker"]);
      await turn();
      expect(fake.operations).not.toContain("unroute");
      expect(fake.events.listenerCount("requestfailed")).toBe(1);
      const routed = pending.releaseRoute();
      await turn();
      expect(fake.fetched()).toBe(1);
      expect(fake.fulfilled).toHaveLength(0);
      expect(fake.operations).not.toContain("unroute");
      body.resolve();
      const [responses, concurrent] = await Promise.all([first, second]);
      await routed;
      expect(concurrent).toEqual(responses);
      expect(responses).toMatchObject([{ requestId: traffic[0]?.requestId, body: "captured", problems: [],
        bodyProblems: foreign ? ["foreign tenant marker in response body"] : [] }]);
      expect(fake.nativeContinues()).toBe(0);
      expect(fake.operations).not.toContain("fallback");
      expect(fake.operations.indexOf("fulfill")).toBeLessThan(fake.operations.indexOf("unroute"));
      expect(fake.events.listenerCount("requestfailed")).toBe(0);
      expect(JSON.stringify(responses)).not.toMatch(/foreign-marker|own body/);
    });
  });
}

test("stage1-gate: offline requestfailed before route is nonfatal without borrowing same-path body evidence", async () => {
  const fake = routedContext();
  await runGateTenantSession(fake.context, origin, async () => {
    await fake.dispatch("/o/owned/team");
  }, async (_fixture, observation, traffic) => {
    const pending = fake.emitRequest("/o/owned/team", { fetchError: new Error("private credential failureText") });
    const finish = observation.finish();
    await turn();
    expect(fake.events.listenerCount("requestfailed")).toBe(1);
    pending.fail();
    const responses = await finish;
    expect(responses).toMatchObject([{ requestId: 1, body: "captured" }, { requestId: 2, body: "cancelled-before-route",
      problems: [], bodyProblems: [], observations: ["admitted tenant request cancelled before route"] }]);
    const evidence = gateSidebarPrefetchEvidence(new Set(["/o/owned/team"]), traffic, responses);
    expect(evidence).toMatchObject({ status: "SEEN", requests: 2, capturedBodies: 1, missingBodyPaths: [] });
    expect(() => gateRequireSidebarPrefetchEvidence(evidence)).not.toThrow();
    // A late protocol route callback for the terminal cancellation is aborted.
    await pending.releaseRoute();
    expect(fake.aborted).toEqual(["failed"]);
    expect(fake.fetched()).toBe(1);
    expect(fake.operations).not.toContain("fallback");
    expect(fake.nativeContinues()).toBe(0);
    expect(JSON.stringify(responses)).not.toMatch(/private|credential|failureText/);
  });
});

test("stage1-gate: offline cancelled-only prefetch is NONE and forbidden tenant traffic remains visible", async () => {
  const fake = routedContext();
  await runGateTenantSession(fake.context, origin, () => Promise.resolve(), async (_fixture, observation, traffic) => {
    const path = "/o/foreign/team";
    const pending = fake.emitRequest(path);
    pending.fail();
    const responses = await observation.finish();
    const evidence = gateSidebarPrefetchEvidence(new Set([path]), traffic, responses);
    expect(evidence).toMatchObject({ status: "NONE_OBSERVED", requests: 1, capturedBodies: 0, missingBodyPaths: [] });
    expect(evidence.qualification).toContain("requests cancelled before a final response");
    expect(() => gateRequireSidebarPrefetchEvidence(evidence)).toThrow("INCOMPLETE FAIL");
    expect(traffic.filter((entry) => entry.path.startsWith("/o/foreign/"))).toMatchObject([{ requestId: 1, path }]);
    expect(responses[0]).toMatchObject({ body: "cancelled-before-route", problems: [], bodyProblems: [] });
    expect(fake.fetched()).toBe(0);
    expect(fake.events.listenerCount("requestfailed")).toBe(0);
  });
});

test("stage1-gate: offline cancelled same-path ID cannot excuse another request's failed body", async () => {
  const fake = routedContext();
  await runGateTenantSession(fake.context, origin, () => Promise.resolve(), async (_fixture, observation, traffic) => {
    const cancelled = fake.emitRequest("/o/owned/team");
    const failed = fake.emitRequest("/o/owned/team", { bodyError: new Error("private body details") });
    cancelled.fail();
    const finish = observation.finish();
    await failed.releaseRoute();
    const responses = await finish;
    expect(responses.find(({ requestId }) => requestId === 1)).toMatchObject({ body: "cancelled-before-route", bodyProblems: [] });
    expect(responses.find(({ requestId }) => requestId === 2)).toMatchObject({ body: "unavailable",
      bodyProblems: ["expected response body unavailable"] });
    expect(gateSidebarPrefetchEvidence(new Set(["/o/owned/team"]), traffic, responses)).toMatchObject({ status: "INCOMPLETE_BODY",
      requests: 2, capturedBodies: 0, missingBodyPaths: ["/o/owned/team"] });
    expect(fake.nativeContinues()).toBe(0);
    expect(JSON.stringify(responses)).not.toContain("private body details");
  });
});

test("stage1-gate: offline missing POST route expires at admission deadline and retains interception without replay", async () => {
  const fake = routedContext();
  await runGateTenantSession(fake.context, origin, () => Promise.resolve(), async (_fixture, observation, traffic) => {
    const pending = fake.emitRequest("/api/v1/orgs", {}, [], "fetch", { method: "POST", headers: [] });
    const responses = await observation.finish();
    expect(responses.find(({ requestId }) => requestId === traffic[0]?.requestId)).toMatchObject({ body: "unavailable",
      problems: ["admitted tenant request was not routed"], bodyProblems: ["expected response body unavailable"] });
    expect(responses.some(({ problems }) => problems.includes("gate route cleanup failed: abort unconfirmed; interception retained"))).toBe(true);
    expect(fake.hasRoute()).toBe(true);
    expect(fake.operations).not.toContain("unroute");
    // The route cannot obtain a fresh deadline or execute this POST after expiry.
    await pending.releaseRoute();
    expect(fake.aborted).toEqual(["failed"]);
    expect(fake.fetched()).toBe(0);
    expect(fake.fulfilled).toHaveLength(0);
    expect(fake.nativeContinues()).toBe(0);
    expect(fake.operations).not.toContain("fallback");
  }, { timeoutMs: 15 });
});

test("stage1-gate: offline independent same-path reservations cannot cover each other's missing route", async () => {
  const fake = routedContext();
  await runGateTenantSession(fake.context, origin, () => Promise.resolve(), async (_fixture, observation, traffic) => {
    const first = fake.emitRequest("/o/owned/team");
    const second = fake.emitRequest("/o/owned/team");
    const finish = observation.finish();
    await first.releaseRoute();
    const responses = await finish;
    expect(traffic.map(({ requestId }) => requestId)).toEqual([1, 2]);
    expect(responses.find(({ requestId }) => requestId === 1)).toMatchObject({ body: "captured" });
    expect(responses.find(({ requestId }) => requestId === 2)).toMatchObject({ body: "unavailable",
      problems: ["admitted tenant request was not routed"] });
    expect(gateSidebarPrefetchEvidence(new Set(["/o/owned/team"]), traffic, responses)).toMatchObject({ status: "INCOMPLETE_BODY",
      requests: 2, capturedBodies: 1, missingBodyPaths: ["/o/owned/team"] });
    await second.releaseRoute();
    expect(fake.fetched()).toBe(1);
    expect(fake.nativeContinues()).toBe(0);
  }, { timeoutMs: 30 });
});

for (const path of ["/register", "/api/auth/register/confirm", "/sign-in", "/o/owned/team"]) {
  test(`stage1-gate: offline native ${path} never reserves an ineligible route`, async () => {
    const fake = routedContext();
    await runGateTenantSession(fake.context, origin, () => Promise.resolve(), async (_fixture, observation, traffic) => {
      fake.emitRequest(path, {}, [], path === "/o/owned/team" ? "fetch" : "document", { headers: [] });
      const responses = await observation.finish();
      expect(responses).toEqual([]);
      expect(traffic).toHaveLength(1);
      expect(fake.operations).toEqual(["unroute", ...(path === "/o/owned/team" ? ["native-continue"] : [])]);
      expect(fake.fetched()).toBe(0);
      expect(fake.hasRoute()).toBe(false);
    }, { timeoutMs: 15 });
  });
}

test("stage1-gate: offline requestfailed after route claim keeps ordinary routed failures strict", async () => {
  const fake = routedContext();
  const body = deferred();
  await runGateTenantSession(fake.context, origin, () => Promise.resolve(), async (_fixture, observation) => {
    const pending = fake.emitRequest("/o/owned/team", { bodyWait: body.promise });
    const routed = pending.releaseRoute();
    await turn();
    pending.fail();
    body.resolve();
    await routed;
    const responses = await observation.finish();
    expect(responses.some(({ body }) => body === "cancelled-before-route")).toBe(false);
    expect(responses.some(({ problems }) => problems.includes("routed fetch failed (phase=fulfill, class=route-already-handled)"))).toBe(true);
    expect(fake.fetched()).toBe(1);
    expect(fake.aborted).toEqual(["failed"]);
  });
});
