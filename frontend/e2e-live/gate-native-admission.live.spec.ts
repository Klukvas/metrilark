import { expect, test } from "@playwright/test";
import { gateSidebarPrefetchEvidence, runGateTenantSession } from "../e2e-shared/gate-tenant-session";
import { deferred, origin, routedContext } from "./gate-route-fake";

process.env.PLAYWRIGHT_NO_COPY_PROMPT = "1";

const turn = (): Promise<void> => new Promise((resolve) => setImmediate(resolve));

for (const foreign of [false, true]) {
  test(`stage1-gate: offline native slash redirect tail ${foreign ? "foreign" : "own"} response drains without a route`, async () => {
    const fake = routedContext();
    const body = deferred();
    await runGateTenantSession(fake.context, origin, () => Promise.resolve(), async (_fixture, observation, traffic) => {
      const root = fake.emitNativeRequest("/account/", { status: 308, location: "/account" });
      root.respond();
      const tail = fake.emitNativeRequest("/account", { bodyWait: body.promise, body: foreign ? "foreign-native" : "owned native" },
        "document", { redirectedFrom: root.request });
      const finish = observation.finish(["foreign-native"]);
      await turn();
      expect(fake.operations).not.toContain("unroute");
      tail.respond();
      await turn();
      expect(fake.operations).not.toContain("unroute");
      body.resolve();
      const responses = await finish;
      expect(responses).toMatchObject([{ requestId: traffic[0]?.requestId, path: "/account", body: "captured", problems: [],
        bodyProblems: foreign ? ["foreign tenant marker in response body"] : [] }]);
      expect(fake.fetched()).toBe(0);
      expect(fake.aborted).toEqual([]);
      expect(fake.nativeContinues()).toBe(0);
      expect(fake.hasRoute()).toBe(false);
      expect(fake.events.listenerCount("response")).toBe(0);
      expect(JSON.stringify(responses)).not.toMatch(/foreign-native|owned native/);
    });
  });
}

test("stage1-gate: offline missing native slash tail response fails without retaining interception", async () => {
  const fake = routedContext();
  await runGateTenantSession(fake.context, origin, () => Promise.resolve(), async (_fixture, observation) => {
    const root = fake.emitNativeRequest("/account/");
    fake.emitNativeRequest("/account", {}, "document", { redirectedFrom: root.request });
    expect(await observation.finish()).toMatchObject([{ path: "/account", body: "unavailable",
      problems: ["native tenant response not observed at cutoff"], bodyProblems: ["expected response body unavailable"] }]);
    expect(fake.operations).toEqual(["unroute"]);
    expect(fake.hasRoute()).toBe(false);
    expect(fake.fetched()).toBe(0);
  }, { timeoutMs: 20 });
});

for (const failure of ["headers", "body", "pending-body"] as const) {
  test(`stage1-gate: offline native tail ${failure} remains strict without a replacement fetch`, async () => {
    const fake = routedContext();
    await runGateTenantSession(fake.context, origin, () => Promise.resolve(), async (_fixture, observation) => {
      const root = fake.emitNativeRequest("/account/");
      const tail = fake.emitNativeRequest("/account", failure === "headers" ? { cache: "public" }
        : failure === "body" ? { bodyError: new Error("private credential details") } : { pending: "body" },
      "document", { redirectedFrom: root.request });
      tail.respond();
      const responses = await observation.finish();
      if (failure === "headers") expect(responses[0]?.problems).toEqual(["missing no-store", "public cache directive", "missing private"]);
      else expect(responses[0]?.bodyProblems).toContain(failure === "body" ? "expected response body unavailable"
        : "response body did not settle before observation deadline");
      expect(fake.fetched()).toBe(0);
      expect(fake.hasRoute()).toBe(false);
      expect(fake.aborted).toEqual([]);
      expect(JSON.stringify(responses)).not.toMatch(/private credential details|interception retained/);
    }, { timeoutMs: 25 });
  });
}

test("stage1-gate: offline native tracked redirect keeps its next hop after finish starts", async () => {
  const installing = deferred();
  const fake = routedContext({ routeWait: installing.promise });
  const session = runGateTenantSession(fake.context, origin, () => Promise.resolve(), async (_fixture, observation, traffic) => {
    const finish = observation.finish(["foreign-terminal"]);
    await turn();
    expect(fake.events.listenerCount("request")).toBe(1);
    const terminal = fake.emitNativeRequest("/account", { body: "foreign-terminal" }, "document", { redirectedFrom: first.request });
    terminal.respond();
    const responses = await finish;
    expect(responses.filter(({ status }) => status === 200)).toMatchObject([{ requestId: 1, body: "captured",
      bodyProblems: ["foreign tenant marker in response body"] }]);
    expect(traffic.map(({ requestId }) => requestId)).toEqual([1, 1]);
    expect(fake.fetched()).toBe(0);
    expect(fake.hasRoute()).toBe(false);
  });
  await fake.installationStarted.promise;
  const first = fake.emitNativeRequest("/account", { status: 307, location: "/account", body: "" });
  first.respond();
  installing.resolve();
  await session;
});

for (const foreign of [false, true]) {
  test(`stage1-gate: offline request during route installation captures ${foreign ? "foreign" : "own"} native response`, async () => {
    const installing = deferred();
    const fake = routedContext({ routeWait: installing.promise });
    const body = deferred();
    const session = runGateTenantSession(fake.context, origin, () => Promise.resolve(), async (_fixture, observation) => {
      const finish = observation.finish(["foreign-install"]);
      await turn();
      expect(fake.operations).not.toContain("unroute");
      native.respond();
      await turn();
      expect(fake.operations).not.toContain("unroute");
      body.resolve();
      expect(await finish).toMatchObject([{ requestId: 1, body: "captured", problems: [],
        bodyProblems: foreign ? ["foreign tenant marker in response body"] : [] }]);
      expect(fake.hasRoute()).toBe(false);
      expect(fake.fetched()).toBe(0);
    });
    await fake.installationStarted.promise;
    expect(fake.hasRoute()).toBe(false);
    const native = fake.emitNativeRequest("/account", { bodyWait: body.promise, body: foreign ? "foreign-install" : "own install" });
    installing.resolve();
    await session;
  });
}

test("stage1-gate: offline missing response from installation request fails without an unrouted reservation", async () => {
  const installing = deferred();
  const fake = routedContext({ routeWait: installing.promise });
  const session = runGateTenantSession(fake.context, origin, () => Promise.resolve(), async (_fixture, observation) => {
    expect(await observation.finish()).toMatchObject([{ body: "unavailable", problems: ["native tenant response not observed at cutoff"] }]);
    expect(fake.hasRoute()).toBe(false);
    expect(fake.operations).toEqual(["unroute"]);
  }, { timeoutMs: 25 });
  await fake.installationStarted.promise;
  fake.emitNativeRequest("/api/v1/orgs", {}, "fetch", { method: "POST" });
  installing.resolve();
  await session;
});

test("stage1-gate: offline handler active during installation transfers native expectation into routed capture", async () => {
  const installing = deferred();
  const fake = routedContext({ routeWait: installing.promise, routeActiveDuringInstall: true });
  const session = runGateTenantSession(fake.context, origin, () => Promise.resolve(), async (_fixture, observation) => {
    expect(await observation.finish()).toMatchObject([{ body: "captured", problems: [], bodyProblems: [] }]);
    expect(fake.fetched()).toBe(1);
    expect(fake.hasRoute()).toBe(false);
    expect(fake.nativeContinues()).toBe(0);
  }, { timeoutMs: 100 });
  await fake.installationStarted.promise;
  await fake.emitRequest("/account", { body: "owned routed" }, [], "document", { headers: [] }).releaseRoute();
  installing.resolve();
  await session;
});

test("stage1-gate: offline native cancellation is nonfatal and supplies no prefetch body proof", async () => {
  const fake = routedContext();
  await runGateTenantSession(fake.context, origin, () => Promise.resolve(), async (_fixture, observation, traffic) => {
    const root = fake.emitNativeRequest("/account/", {}, "fetch", {
      headers: [{ name: "rsc", value: "1" }, { name: "next-router-prefetch", value: "1" }] });
    const native = fake.emitNativeRequest("/account", {}, "fetch", { redirectedFrom: root.request,
      headers: [{ name: "rsc", value: "1" }, { name: "next-router-prefetch", value: "1" }] });
    const finish = observation.finish();
    native.fail();
    const responses = await finish;
    expect(responses).toMatchObject([{ body: "cancelled-before-route", problems: [], bodyProblems: [] }]);
    expect(gateSidebarPrefetchEvidence(new Set(["/account"]), traffic, responses)).toMatchObject({ status: "NONE_OBSERVED", requests: 1, capturedBodies: 0 });
    expect(fake.hasRoute()).toBe(false);
    expect(fake.fetched()).toBe(0);
  });
});

test("stage1-gate: offline native redirect tail body inherits the original root deadline", async () => {
  const fake = routedContext();
  const originalNow = Date.now;
  let clock = originalNow();
  Date.now = () => clock;
  try {
    await runGateTenantSession(fake.context, origin, () => Promise.resolve(), async (_fixture, observation) => {
      const root = fake.emitNativeRequest("/account/");
      clock += 600;
      const tail = fake.emitNativeRequest("/account", { body: "too late" }, "document", { redirectedFrom: root.request });
      const finish = observation.finish();
      clock += 401;
      tail.respond();
      expect((await finish)[0]?.bodyProblems).toContain("response body did not settle before observation deadline");
      expect(fake.fetched()).toBe(0);
      expect(fake.hasRoute()).toBe(false);
    }, { timeoutMs: 1_000 });
  } finally { Date.now = originalNow; }
});
