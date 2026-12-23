import { gateBeforeDeadline, gateFailure, gateFailureProblem } from "../e2e-shared/gate-observation-deadline";
import { expect, test } from "@playwright/test";
import { createGateResponseObservation } from "../e2e-shared/gate-response-observation";
import { EventEmitter } from "node:events";
import type { BrowserContext } from "@playwright/test";
import { gateSidebarPrefetchEvidence, runGateTenantSession } from "../e2e-shared/gate-tenant-session";

process.env.PLAYWRIGHT_NO_COPY_PROMPT = "1";

// Native-event sessions: these fakes never route, so every response below
// takes the protocol-body path that the route handler replaces live.
function sessionEvents(): EventEmitter {
  return Object.assign(new EventEmitter(), { route: () => Promise.resolve(), unroute: () => Promise.resolve() });
}

// Pure offline tests. The fake models a protocol body discarded on navigation;
// no browser, page, request, network or app fixture is used.
function navigationResponse(body: string, status = 200, cache = "private, no-store", unavailable = false) {
  let navigated = false;
  return {
    navigate(): void { navigated = true; },
    response: {
      url: () => "https://app.metrilark.localhost/o/fixture/team?credential=withheld",
      status: () => status,
      headersArray: () => Promise.resolve([{ name: "content-type", value: "text/html" }, { name: "cache-control", value: cache }]),
      request: () => ({ headersArray: () => Promise.resolve([{ name: "purpose", value: "prefetch" }]) }),
      text: () => navigated || unavailable
        ? Promise.reject(new Error("Protocol error (Network.getResponseBody): No data found; credential withheld"))
        : Promise.resolve(body),
    },
  };
}

function sessionPrefetch(body: string) {
  const fake = navigationResponse(body);
  const request = { url: fake.response.url, method: () => "GET", resourceType: () => "fetch",
    headers: () => ({ purpose: "prefetch" }), headersArray: () => Promise.resolve([{ name: "purpose", value: "prefetch" }]) };
  return { request, response: { ...fake.response, request: () => request } };
}

function sessionApiResponse(path: string, text: () => Promise<string> = () => Promise.reject(new Error("protocol body unavailable"))) {
  const request = { url: () => `https://app.metrilark.localhost${path}`, method: () => "POST", headers: () => ({}),
    headersArray: () => Promise.resolve([]) };
  return { request, response: { url: request.url, status: () => 200, request: () => request, text,
    headersArray: () => Promise.resolve([{ name: "cache-control", value: "no-store" }, { name: "content-type", value: "application/json" }]) } };
}

test("stage1-gate: offline setup auth body lost after setup remains a nonfatal observation", async () => {
  const events = sessionEvents();
  let loseBody: () => void = () => { throw new Error("body read not started"); };
  const fake = sessionApiResponse("/api/auth/register/confirm", () => new Promise<string>((_resolve, reject) => {
    loseBody = () => reject(new Error("protocol body lost on navigation"));
  }));
  await runGateTenantSession(events as unknown as BrowserContext, "https://app.metrilark.localhost", () => {
    events.emit("request", fake.request);
    events.emit("response", fake.response);
    return Promise.resolve();
  }, async (_fixture, observation, traffic) => {
    // The response belongs to setup even when its protocol body settles later.
    loseBody();
    const responses = await observation.finish(["foreign-org"]);
    expect(responses).toHaveLength(1);
    expect(responses[0]).toMatchObject({ path: "/api/auth/register/confirm", requestId: 1, body: "unavailable",
      problems: [], bodyProblems: [], observations: ["SETUP auth: expected response body unavailable"] });
    // This is the same strict loop used by the live authorization gate.
    for (const response of responses) {
      expect(response.problems).toEqual([]);
      expect(response.bodyProblems).toEqual([]);
    }
    expect(traffic.map(({ path }) => path)).toEqual(["/api/auth/register/confirm"]);
  });
  expect(events.listenerCount("request")).toBe(0);
  expect(events.listenerCount("response")).toBe(0);
});

test("stage1-gate: offline setup auth reads before navigation and scans bodies settling after setup", async () => {
  const events = sessionEvents();
  let navigated = false;
  let releaseBody: () => void = () => { throw new Error("body read not started"); };
  let releaseHeaders: () => void = () => { throw new Error("header read not started"); };
  const fake = sessionApiResponse("/api/auth/register/confirm", () => navigated
    ? Promise.reject(new Error("protocol body discarded on navigation"))
    : new Promise<string>((resolve) => { releaseBody = () => resolve("foreign-org"); }));
  const response = { ...fake.response, headersArray: () => new Promise<{ name: string; value: string }[]>((resolve) => {
    releaseHeaders = () => resolve([{ name: "cache-control", value: "no-store" }]);
  }) };
  await runGateTenantSession(events as unknown as BrowserContext, "https://app.metrilark.localhost", () => {
    events.emit("request", fake.request);
    events.emit("response", response);
    navigated = true;
    return Promise.resolve();
  }, async (_fixture, observation) => {
    releaseHeaders();
    releaseBody();
    const responses = await observation.finish(["foreign-org"]);
    expect(responses[0]).toMatchObject({ body: "captured", problems: [],
      bodyProblems: ["foreign tenant marker in response body"], observations: [] });
    expect(JSON.stringify(responses)).not.toContain("foreign-org");
  });
});

for (const path of ["/api/v1/orgs", "/api/v1/orgs/", "/api/v1/orgs/A/members", "/api/session", "/api/session/",
  "/api/me", "/api/me/profile", "/api/auth", "/api/authentication/login", "/api/auth-other/register/confirm", "/api/health",
  "/api/auth/register/confirm/../../../me", "/account", "/o/A/team"]) {
  test(`stage1-gate: offline setup body remains mandatory at ${path}`, async () => {
    const events = sessionEvents();
    const fake = sessionApiResponse(path);
    await runGateTenantSession(events as unknown as BrowserContext, "https://app.metrilark.localhost", () => {
      // Response-only seam tests the native body policy without inventing an
      // admitted tenant API request whose required route callback never ran.
      events.emit("response", fake.response);
      return Promise.resolve();
    }, async (_fixture, observation) => {
      const responses = await observation.finish();
      expect(responses).toHaveLength(1);
      expect(responses[0]).toMatchObject({ body: "unavailable", bodyProblems: ["expected response body unavailable"], observations: [] });
    });
  });
}

for (const contentType of ["text/html", "text/x-component"]) {
  test(`stage1-gate: offline setup cabinet ${contentType} body remains mandatory`, async () => {
    const events = sessionEvents();
    const fake = sessionApiResponse("/o/A/team");
    const response = { ...fake.response, headersArray: () => Promise.resolve([{ name: "cache-control", value: "private, no-store" },
      { name: "content-type", value: contentType }]) };
    await runGateTenantSession(events as unknown as BrowserContext, "https://app.metrilark.localhost", () => {
      events.emit("response", response);
      return Promise.resolve();
    }, async (_fixture, observation) => {
      const responses = await observation.finish();
      expect(responses[0]).toMatchObject({ kind: contentType === "text/html" ? "html" : "rsc", body: "unavailable",
        problems: [], bodyProblems: ["expected response body unavailable"], observations: [] });
    });
  });
}

test("stage1-gate: offline auth attack-phase bodies remain mandatory", async () => {
  const events = sessionEvents();
  const fake = sessionApiResponse("/api/auth/register/confirm");
  await runGateTenantSession(events as unknown as BrowserContext, "https://app.metrilark.localhost", () => {
    // Request starts during setup, but policy is fixed at the response event.
    events.emit("request", fake.request);
    return Promise.resolve();
  }, async (_fixture, observation) => {
    events.emit("response", fake.response);
    const responses = await observation.finish();
    expect(responses[0]).toMatchObject({ body: "unavailable", bodyProblems: ["expected response body unavailable"], observations: [] });
  });
});

test("stage1-gate: offline standalone auth response observer is strict by default", async () => {
  const observation = createGateResponseObservation([]);
  void observation.record(sessionApiResponse("/api/auth/register/confirm").response);
  expect((await observation.finish())[0]).toMatchObject({ body: "unavailable", bodyProblems: ["expected response body unavailable"], observations: [] });
});

for (const failure of ["response headers", "request headers", "cache"] as const) {
  test(`stage1-gate: offline setup auth body exception preserves strict ${failure} errors`, async () => {
    const events = sessionEvents();
    const fake = sessionApiResponse("/api/auth/register/confirm");
    const unavailable = () => Promise.reject(new Error("private protocol details"));
    const response = { ...fake.response,
      ...(failure === "response headers" ? { headersArray: unavailable } : {}),
      ...(failure === "request headers" ? { request: () => ({ ...fake.request, headersArray: unavailable }) } : {}),
      ...(failure === "cache" ? { headersArray: () => Promise.resolve([{ name: "cache-control", value: "public, s-maxage=60" }]) } : {}) };
    await runGateTenantSession(events as unknown as BrowserContext, "https://app.metrilark.localhost", () => {
      events.emit("response", response);
      return Promise.resolve();
    }, async (_fixture, observation) => {
      const responses = await observation.finish();
      expect(responses[0]).toMatchObject({ body: "unavailable", bodyProblems: [], observations: ["SETUP auth: expected response body unavailable"],
        problems: failure === "cache" ? ["missing no-store", "public cache directive", "shared cache lifetime"] : [`${failure} unavailable`] });
      expect(JSON.stringify(responses)).not.toContain("private protocol details");
    });
  });
}

test("stage1-gate: offline second same-path pending prefetch cannot borrow the first captured body", async () => {
  const events = sessionEvents();
  const first = sessionPrefetch("owned tenant");
  const second = sessionPrefetch("foreign-later");
  await runGateTenantSession(events as unknown as BrowserContext, "https://app.metrilark.localhost", () => Promise.resolve(), async (_fixture, observation, traffic) => {
    events.emit("request", first.request);
    events.emit("response", first.response);
    events.emit("request", second.request);
    const responses = await observation.finish(["foreign-later"]);
    // Freeze is allowed to reject pending evidence instead of waiting. A later
    // foreign response must never turn this incomplete window into a pass.
    events.emit("response", second.response);
    const evidence = gateSidebarPrefetchEvidence(new Set(["/o/fixture/team"]), traffic, responses);
    expect(evidence.status).toBe("INCOMPLETE_BODY");
    expect(evidence.requests).toBe(2);
    expect(evidence.capturedBodies).toBe(1);
    expect(evidence.missingBodyPaths).toEqual(["/o/fixture/team"]);
    expect(traffic.map((request) => request.requestId)).toEqual([1, 2]);
    expect(responses.map((response) => response.requestId)).toEqual([1]);
    expect(events.listenerCount("request")).toBe(0);
    expect(events.listenerCount("response")).toBe(0);
  });
});

test("stage1-gate: offline two captured same-path prefetches keep the second foreign body visible", async () => {
  const events = sessionEvents();
  const first = sessionPrefetch("owned tenant");
  const second = sessionPrefetch("foreign-later");
  await runGateTenantSession(events as unknown as BrowserContext, "https://app.metrilark.localhost", () => Promise.resolve(), async (_fixture, observation, traffic) => {
    events.emit("request", first.request);
    events.emit("response", first.response);
    events.emit("request", second.request);
    events.emit("response", second.response);
    const responses = await observation.finish(["foreign-later"]);
    const evidence = gateSidebarPrefetchEvidence(new Set(["/o/fixture/team"]), traffic, responses);
    expect(evidence.status).toBe("SEEN");
    expect(evidence.capturedBodies).toBe(2);
    expect(traffic.map((request) => request.requestId)).toEqual([1, 2]);
    expect(responses.map((response) => response.requestId)).toEqual([1, 2]);
    expect(responses.map((response) => response.bodyProblems)).toEqual([[], ["foreign tenant marker in response body"]]);
  });
});

test("stage1-gate: offline entire session captures viewport prefetch before fixture setup completes", async () => {
  const events = sessionEvents();
  const fake = navigationResponse("owned tenant");
  const request = { url: fake.response.url, method: () => "GET", resourceType: () => "fetch",
    headers: () => ({ "sec-purpose": "prefetch" }), headersArray: () => Promise.resolve([{ name: "sec-purpose", value: "prefetch" }]) };
  await runGateTenantSession(events as unknown as BrowserContext, "https://app.metrilark.localhost", async () => {
    events.emit("request", request);
    events.emit("response", { ...fake.response, request: () => request });
    fake.navigate();
    await new Promise((resolve) => setImmediate(resolve));
    return "fixture";
  }, async (_fixture, observation, traffic) => {
    const responses = await observation.finish();
    expect(responses.filter((response) => response.prefetch && response.body === "captured")).toHaveLength(1);
    expect(traffic).toEqual([{ requestId: 1, path: "/o/fixture/team", prefetch: true, rscRequest: false }]);
  });
  expect(events.listenerCount("response")).toBe(0);
});

test("stage1-gate: offline foreign markers discovered after capture still scan early response bodies", async () => {
  const observation = createGateResponseObservation([]);
  const fake = navigationResponse("foreign-later");
  void observation.record(fake.response);
  fake.navigate();
  await new Promise((resolve) => setImmediate(resolve));
  // Marker IDs are not known when the initial fixture navigation hydrates.
  const responses = await observation.finish(["foreign-later"]);
  expect(responses[0]?.bodyProblems).toEqual(["foreign tenant marker in response body"]);
  expect(JSON.stringify(responses)).not.toContain("foreign-later");
});

test("stage1-gate: offline NONE explicitly qualifies missing prefetch proof and never masks a missing body", async () => {
  const paths = new Set(["/o/fixture/team"]);
  const none = gateSidebarPrefetchEvidence(paths, [], []);
  expect(none.status).toBe("NONE_OBSERVED");
  expect(none.qualification).toContain("does not prove prefetch-body isolation");
  expect(gateSidebarPrefetchEvidence(paths, [{ path: "/o/fixture/team", prefetch: true }], []).status).toBe("INCOMPLETE_BODY");
  const observation = createGateResponseObservation([]);
  void observation.record(navigationResponse("owned").response);
  expect(gateSidebarPrefetchEvidence(paths, [], await observation.finish()).status).toBe("SEEN");
});

test("stage1-gate: offline response-only RSC prefetch error retains original intent and cannot become NONE", async () => {
  const observation = createGateResponseObservation([]);
  const fake = navigationResponse("error payload");
  void observation.record({ ...fake.response, headersArray: () => Promise.resolve([{ name: "content-type", value: "application/json" },
    { name: "cache-control", value: "private, no-store" }]), request: () => ({ headersArray: () => Promise.resolve([
    { name: "rsc", value: "1" }, { name: "next-router-prefetch", value: "1" }]) }) });
  const responses = await observation.finish();
  expect(responses[0]).toMatchObject({ kind: null, prefetch: true, rscRequest: true, body: "captured" });
  expect(gateSidebarPrefetchEvidence(new Set(["/o/fixture/team"]), [], responses)).toMatchObject({ status: "INCOMPLETE_BODY",
    capturedBodies: 0, missingBodyPaths: ["/o/fixture/team"] });
});

test("stage1-gate: offline entire-session listeners stop on setup failure and before final collection", async () => {
  const events = sessionEvents();
  await expect(runGateTenantSession(events as unknown as BrowserContext, "https://app.metrilark.localhost", () => Promise.reject(new Error("fixture setup failed")), () => Promise.resolve())).rejects.toThrow("fixture setup failed");
  expect(events.listenerCount("request")).toBe(0);
  expect(events.listenerCount("response")).toBe(0);
  await runGateTenantSession(events as unknown as BrowserContext, "https://app.metrilark.localhost", () => Promise.resolve(), async (_fixture, observation) => {
    await observation.finish();
    expect(events.listenerCount("response")).toBe(0);
    events.emit("response", navigationResponse("foreign-later").response);
    expect(await observation.finish(["foreign-later"])).toEqual([]);
  });
});

test("stage1-gate: offline response capture preserves the body before navigation", async () => {
  const observation = createGateResponseObservation("foreign-fixture");
  const fake = navigationResponse("owned tenant");
  void observation.record(fake.response);
  fake.navigate();
  const [response] = await observation.finish();
  expect(response?.bodyProblems).toEqual([]);
  expect(response?.body).toBe("captured");
  expect(response?.prefetch).toBe(true);
  expect(response?.problems).toEqual([]);
});

test("stage1-gate: offline response capture still detects a foreign body after navigation", async () => {
  for (const marker of ["foreign-fixture", "foreign-org", "foreign-owner@example.test"]) {
    const observation = createGateResponseObservation(["foreign-fixture", "foreign-org", "foreign-owner@example.test"]);
    const fake = navigationResponse(`tenant data: ${marker}`);
    void observation.record(fake.response);
    fake.navigate();
    const [captured] = await observation.finish();
    expect(captured?.bodyProblems).toEqual(["foreign tenant marker in response body"]);
    expect(JSON.stringify(captured)).not.toContain(marker);
  }
});

test("stage1-gate: offline expected body unavailable fails with safe diagnostics", async () => {
  const observation = createGateResponseObservation("foreign-fixture");
  void observation.record(navigationResponse("", 200, "private, no-store", true).response);
  const responses = await observation.finish();
  expect(responses[0]?.body).toBe("unavailable");
  expect(responses[0]?.bodyProblems).toEqual(["expected response body unavailable"]);
  expect(JSON.stringify(responses)).not.toMatch(/credential|Protocol|Network|getResponseBody|withheld/);
});

for (const status of [204, 205, 304, 301, 302, 303, 307, 308]) {
  test(`stage1-gate: offline HTTP ${status} permits its explicit empty body and still checks headers`, async () => {
    const observation = createGateResponseObservation("foreign-fixture");
    void observation.record(navigationResponse("", status, "public", true).response);
    const [response] = await observation.finish();
    expect(response?.body).toBe([204, 205, 304].includes(status) ? "empty-status" : "redirect-body-unavailable");
    expect(response?.bodyProblems).toEqual([]);
    expect(response?.problems).toEqual(["missing no-store", "public cache directive", "missing private"]);
  });
}

test("stage1-gate: offline readable redirect body still detects foreign data", async () => {
  const observation = createGateResponseObservation("foreign-fixture");
  void observation.record(navigationResponse("foreign-fixture", 302).response);
  const [response] = await observation.finish();
  expect(response?.body).toBe("captured");
  expect(response?.bodyProblems).toEqual(["foreign tenant marker in response body"]);
});

test("stage1-gate: offline other 3xx responses cannot silently lose their expected body", async () => {
  const observation = createGateResponseObservation("foreign-fixture");
  void observation.record(navigationResponse("", 300, "private, no-store", true).response);
  expect((await observation.finish())[0]?.bodyProblems).toEqual(["expected response body unavailable"]);
});

test("stage1-gate: offline header capture failures are handled immediately with safe diagnostics", async () => {
  const observation = createGateResponseObservation("foreign-fixture");
  const fake = navigationResponse("owned tenant");
  const unavailable = () => Promise.reject(new Error("credential withheld; raw protocol error"));
  void observation.record({ ...fake.response, headersArray: unavailable, request: () => ({ headersArray: unavailable }) });
  // Allow rejected header reads to settle before finish, as browser interaction does.
  await new Promise((resolve) => setImmediate(resolve));
  const responses = await observation.finish();
  expect(responses[0]?.problems).toEqual(["response headers unavailable", "request headers unavailable"]);
  expect(responses[0]?.body).toBe("captured");
  expect(JSON.stringify(responses)).not.toMatch(/credential|protocol|withheld/);
});

test("stage1-gate: offline unexpected request header rejection preserves the body with safe diagnostics", async () => {
  const observation = createGateResponseObservation("foreign-fixture");
  const fake = navigationResponse("owned tenant");
  void observation.record({ ...fake.response, request: () => { throw new Error("credential withheld; raw protocol error"); } });
  await new Promise((resolve) => setImmediate(resolve));
  const responses = await observation.finish();
  expect(responses[0]?.problems).toEqual(["request headers unavailable"]);
  expect(responses[0]?.bodyProblems).toEqual([]);
  expect(JSON.stringify(responses)).not.toMatch(/credential|protocol|withheld/);
});

test("stage1-gate: offline pending protocol body and headers settle as failed evidence within the observation budget", async () => {
  const observation = createGateResponseObservation([], 10);
  const fake = navigationResponse("owned tenant");
  void observation.record({ ...fake.response, text: () => new Promise<string>(() => {}),
    headersArray: () => new Promise(() => {}), request: () => ({ headersArray: () => new Promise(() => {}) }) });
  const [response] = await observation.finish();
  expect(response?.body).toBe("unavailable");
  expect(response?.problems).toEqual(["response headers unavailable", "request headers unavailable"]);
  expect(response?.bodyProblems).toEqual(["response body did not settle before observation deadline"]);
});

test("stage1-gate: offline a pending routed capture has its own observation deadline", async () => {
  const observation = createGateResponseObservation([], 10);
  observation.recordFetched(new Promise(() => {}), "/o/fixture/team", 1);
  const [response] = await observation.finish();
  expect(response?.requestId).toBe(1);
  expect(response?.problems).toEqual(["routed fetch failed (phase=deadline, class=unknown)"]);
  expect(response?.bodyProblems).toEqual(["expected response body unavailable"]);
});

for (const channel of ["native-unavailable", "fetched"] as const) {
  for (const scenario of ["empty", "cookie", "nonempty", "document"] as const) {
    test(`stage1-gate: offline ${channel} Next 307 ${scenario} control is independent of Content-Type`, async () => {
      const observation = createGateResponseObservation(["foreign-normalization"]);
      const url = "https://app.metrilark.localhost/o/fixture/team?_rsc=old";
      const path = "/o/fixture/team";
      const responseHeaders = [{ name: "location", value: `${path}?_rsc=normalized` },
        ...(scenario !== "nonempty" ? [{ name: "content-length", value: "0" }] : []),
        ...(scenario === "cookie" ? [{ name: "set-cookie", value: "__Host-mlk_session=synthetic; Path=/; Secure" }] : [])];
      const requestHeaders = scenario === "document" ? [] : [{ name: "rsc", value: "1" }];
      const text = scenario === "nonempty" ? "foreign-normalization" : scenario === "document" ? "legitimate document redirect body" : "";
      if (channel === "fetched") observation.recordFetched(Promise.resolve({ url, path, status: 307, responseHeaders, requestHeaders, text }), path);
      else void observation.record({ url: () => url, status: () => 307, headersArray: () => Promise.resolve(responseHeaders),
        request: () => ({ headersArray: () => Promise.resolve(requestHeaders) }), text: () => Promise.reject(new Error("redirect body unavailable")) });
      const [response] = await observation.finish();
      expect(response?.kind).toBeNull();
      expect(response?.problems).toEqual(scenario === "cookie" ? ["session Set-Cookie on Next response"]
        : scenario === "nonempty" || scenario === "document" ? ["missing no-store", "missing private"] : []);
      expect(response?.body).toBe(channel === "fetched" ? "captured" : "redirect-body-unavailable");
      expect(response?.bodyProblems).toEqual(scenario === "nonempty" && channel === "fetched"
        ? ["nonempty Next RSC normalization redirect body", "foreign tenant marker in response body"] : []);
      expect(JSON.stringify(response)).not.toMatch(/synthetic|_rsc|foreign-normalization/);
    });
  }
}

for (const [message, code, failureClass] of [
  ["Route is already handled! private token", "", "route-already-handled"],
  ["APIResponse has been disposed private token", "", "response-disposed"],
  ["Request context disposed. private token", "", "context-closed"],
  ["Target page, context or browser has been closed private token", "", "context-closed"],
  ["socket hang up private token", "", "transport"],
  ["opaque private token", "ECONNRESET", "transport"],
  ["opaque private token", "", "unknown"],
] as const) {
  test(`stage1-gate: offline routed rejection emits only safe fetch/${failureClass} classification ${code || message.slice(0, 12)}`, async () => {
    const observation = createGateResponseObservation([]);
    observation.recordFetched(Promise.reject(Object.assign(new Error(message), { code })), "/account", 7);
    const responses = await observation.finish();
    expect(responses[0]).toMatchObject({ requestId: 7, problems: [`routed fetch failed (phase=fetch, class=${failureClass})`] });
    expect(JSON.stringify(responses)).not.toMatch(/private token|ECONNRESET|socket|APIResponse|handled!/);
  });
}

for (const phase of ["fetch", "body", "redirect", "fulfill"] as const) {
  test(`stage1-gate: offline ${phase} failure retains its safe phase through routed collection`, async () => {
    const observation = createGateResponseObservation([]);
    observation.recordFetched(gateBeforeDeadline(() => Promise.reject(new Error("network synthetic secret")), Date.now() + 500, phase), "/account", 8);
    const responses = await observation.finish();
    expect(responses[0]?.problems).toEqual([`routed fetch failed (phase=${phase}, class=transport)`]);
    expect(gateFailureProblem(gateFailure(new Error("raw secret"), phase), "fetch"))
      .toBe(`routed fetch failed (phase=${phase}, class=unknown)`);
    expect(JSON.stringify(responses)).not.toMatch(/synthetic|secret|network/);
  });
}
