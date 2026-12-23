import { expect, test } from "@playwright/test";
import { gateRequireSidebarPrefetchEvidence, gateSidebarPrefetchEvidence, runGateTenantSession } from "../e2e-shared/gate-tenant-session";

process.env.PLAYWRIGHT_NO_COPY_PROMPT = "1";

import { deferred, origin, paths, routedContext, type Outcome } from "./gate-route-fake";

async function collect<T>(work: Promise<T>, message: string): Promise<T> {
  let timer: ReturnType<typeof setTimeout> | undefined;
  return Promise.race([work, new Promise<never>((_resolve, reject) => {
    timer = setTimeout(() => reject(new Error(message)), 500);
  })]).finally(() => clearTimeout(timer));
}

test("stage1-gate: offline POST org 201 survives navigation losing the browser body", async () => {
  const fake = routedContext();
  const bytes = Buffer.from('{"id":"owned-org"}');
  await runGateTenantSession(fake.context, origin, async () => {
    await fake.dispatch("/api/v1/orgs", { status: 201, bodyBytes: bytes }, [], "fetch", { method: "POST", headers: [] });
  }, async (_fixture, observation, traffic) => {
    const responses = await observation.finish();
    expect(responses).toHaveLength(1);
    expect(responses[0]).toMatchObject({ path: "/api/v1/orgs", status: 201, body: "captured", problems: [], bodyProblems: [], observations: [] });
    expect(fake.fetched()).toBe(1);
    expect(fake.fulfilled[0]?.response === fake.fetchedResponses[0]).toBe(true);
    expect(fake.fulfilled[0]?.body === bytes).toBe(true);
    expect(fake.operations).toEqual(["body", "fulfill", "navigation", "unroute"]);
    expect(fake.nativeBodyReads()).toBe(0);
    expect(traffic).toEqual([{ path: "/api/v1/orgs", requestId: 1, rscRequest: false, prefetch: false }]);
  });
});

for (const method of ["GET", "POST", "PATCH", "PUT", "DELETE", "HEAD", "OPTIONS"]) {
  test(`stage1-gate: offline tenant API ${method} routes exact families with original query and request`, async () => {
    const fake = routedContext();
    const apiPaths = ["/api/v1/orgs", "/api/v1/orgs/", "/api/v1/orgs/owned/members", "/api/session", "/api/me", "/api/me/profile"];
    await runGateTenantSession(fake.context, origin, async () => {
      for (const path of apiPaths) await fake.dispatch(path, { body: "owned API" }, [], "fetch", { method, headers: [],
        url: `${origin}${path}?cursor=synthetic&cursor=second` });
    }, async (_fixture, observation, traffic) => {
      const responses = await observation.finish();
      expect(responses.map(({ path, body, problems, bodyProblems }) => ({ path, body, problems, bodyProblems })))
        .toEqual(apiPaths.map((path) => ({ path, body: "captured", problems: [], bodyProblems: [] })));
      expect(fake.fetched()).toBe(apiPaths.length);
      expect(fake.fetchedUrls).toEqual(apiPaths.map((path) => `${origin}${path}?cursor=synthetic&cursor=second`));
      expect(fake.requests.every((request) => request.method() === method)).toBe(true);
      expect(fake.fulfilled.every(({ response }, index) => response === fake.fetchedResponses[index])).toBe(true);
      expect(fake.nativeBodyReads()).toBe(0);
      expect(new Set(traffic.map(({ requestId }) => requestId)).size).toBe(apiPaths.length);
      expect(JSON.stringify(responses)).not.toMatch(/owned API|cursor/);
    });
  });
}

for (const url of [`${origin}/api/v1/orgsfoo`, `${origin}/api/me-other`, `${origin}/api/session-extra`, `${origin}/api/session/`,
  `http://app.metrilark.localhost/api/v1/orgs`, `https://other.test/api/v1/orgs`, `${origin}:8443/api/v1/orgs`]) {
  test(`stage1-gate: offline API routing excludes boundary ${url}`, async () => {
    const fake = routedContext();
    await runGateTenantSession(fake.context, origin, async () => {
      await fake.dispatch("/unused", { status: 201 }, [], "fetch", { method: "POST", headers: [{ name: "rsc", value: "1" }], url });
    }, async (_fixture, observation, traffic) => {
      const responses = await observation.finish();
      expect(fake.fetched()).toBe(0);
      expect(fake.fulfilled).toEqual([]);
      const sameOrigin = new URL(url).origin === origin;
      expect(traffic).toHaveLength(sameOrigin ? 1 : 0);
      expect(responses).toHaveLength(sameOrigin ? 1 : 0);
      if (sameOrigin) expect(responses[0]).toMatchObject({ body: "unavailable", bodyProblems: ["expected response body unavailable"] });
    });
  });
}

for (const method of ["GET", "POST"]) {
  for (const rsc of [false, true]) {
    test(`stage1-gate: offline AUTH ${method} RSC=${rsc} always stays native`, async () => {
      const fake = routedContext();
      await runGateTenantSession(fake.context, origin, async () => {
        await fake.dispatch("/api/auth/register/confirm", { status: 200 }, [], "fetch",
          { method, headers: rsc ? [{ name: "rsc", value: "1" }] : [] });
      }, async (_fixture, observation) => {
        expect(await observation.finish()).toMatchObject([{ body: "unavailable", problems: [], bodyProblems: [],
          observations: ["SETUP auth: expected response body unavailable"] }]);
        expect(fake.fetched()).toBe(0);
        expect(fake.nativeBodyReads()).toBe(1);
        expect(fake.fulfilled).toEqual([]);
      });
    });
  }
}

for (const [method, path, status] of [["POST", "/api/v1/orgs", 201], ["DELETE", "/api/me", 204], ["PATCH", "/api/me/profile", 403]] as const) {
  test(`stage1-gate: offline API ${status} preserves response identity bytes and repeated Set-Cookie`, async () => {
    const fake = routedContext();
    const bytes = status === 204 ? Buffer.alloc(0) : Buffer.from([0, 255, 10, 123, 125]);
    const responseHeaders = [{ name: "cache-control", value: "no-store" },
      { name: "set-cookie", value: status === 204 ? "__Host-mlk_session=; Max-Age=0; Path=/; Secure; HttpOnly"
        : "__Host-mlk_session=synthetic; Path=/; Secure; HttpOnly" },
      { name: "set-cookie", value: "synthetic_clear=; Max-Age=0; Path=/; Secure" }];
    await runGateTenantSession(fake.context, origin, async () => {
      await fake.dispatch(path, { status, bodyBytes: bytes, responseHeaders }, [], "fetch", { method, headers: [] });
    }, async (_fixture, observation) => {
      expect(await observation.finish()).toMatchObject([{ status, kind: "api", body: "captured", problems: [], bodyProblems: [] }]);
      expect(fake.fetched()).toBe(1);
      const fulfilled = fake.fulfilled[0];
      expect(fulfilled?.response === fake.fetchedResponses[0]).toBe(true);
      expect(fulfilled?.body === bytes).toBe(true);
      expect(Object.keys(fulfilled ?? {}).sort()).toEqual(["body", "response"]);
      expect(fulfilled?.response.status()).toBe(status);
      expect(fulfilled?.response.headersArray()).toEqual(responseHeaders);
      expect(fake.nativeBodyReads()).toBe(0);
    });
  });
}

for (const failure of ["fetch", "body", "missing", "pending-fetch", "pending-body", "pending-fulfill", "pending-abort"] as const) {
  test(`stage1-gate: offline tenant API ${failure} fails closed without retry or optional setup body`, async () => {
    const fake = routedContext();
    const privateError = new Error("synthetic private protocol credential");
    const outcome: Outcome = failure === "fetch" ? { fetchError: privateError } : failure === "body" ? { bodyError: privateError }
      : failure === "missing" ? { missingBody: true } : { pending: failure.slice(8) as "fetch" | "body" | "fulfill" | "abort",
        ...(failure === "pending-abort" ? { fetchError: privateError } : {}) };
    await collect(runGateTenantSession(fake.context, origin, async () => {
      await fake.dispatch("/api/v1/orgs", outcome, [], "fetch", { method: "POST", headers: [] });
    }, async (_fixture, observation) => {
      const responses = await observation.finish();
      expect(responses.find(({ body }) => body === "unavailable")).toMatchObject({ body: "unavailable", problems: [expect.stringMatching(/^routed fetch failed \(phase=(fetch|body|redirect|fulfill|deadline), class=[a-z-]+\)$/)],
        bodyProblems: ["expected response body unavailable"], observations: [] });
      expect(fake.fetched()).toBe(1);
      expect(fake.fulfilled).toEqual([]);
      expect(JSON.stringify(responses)).not.toMatch(/synthetic|protocol|credential/);
    }, { timeoutMs: 10 }), "API failure did not settle");
    expect(fake.aborted).toEqual(["failed"]);
  });
}

test("stage1-gate: offline fetched API bodies remain strict for foreign markers and cache errors without duplicate native observations", async () => {
  const fake = routedContext();
  await runGateTenantSession(fake.context, origin, async () => {
    for (let index = 0; index < 2; index += 1) await fake.dispatch("/api/v1/orgs", { status: 201, body: "foreign-org", cache: "public" }, [], "fetch",
      { method: "POST", headers: [] });
  }, async (_fixture, observation, traffic) => {
    const responses = await observation.finish(["foreign-org"]);
    expect(responses).toHaveLength(2);
    expect(responses.map(({ requestId }) => requestId)).toEqual([1, 2]);
    expect(traffic.map(({ requestId }) => requestId)).toEqual([1, 2]);
    for (const response of responses) expect(response).toMatchObject({ kind: "api", body: "captured", observations: [],
      problems: ["missing no-store", "public cache directive"], bodyProblems: ["foreign tenant marker in response body"] });
    expect(fake.nativeBodyReads()).toBe(0);
    expect(fake.fetched()).toBe(2);
    expect(JSON.stringify({ responses, traffic })).not.toMatch(/foreign-org|set-cookie|synthetic|_rsc/);
  });
});

test("stage1-gate: offline API redirect fulfills the original 3xx once and observes the actual native tail", async () => {
  const fake = routedContext();
  await runGateTenantSession(fake.context, origin, async () => {
    await fake.dispatch("/api/v1/orgs", { status: 307, location: "/api/me?cursor=synthetic", body: "owned redirect" },
      [{ status: 403, body: "foreign-tail", cache: "public" }], "fetch", { method: "POST", headers: [] });
  }, async (_fixture, observation, traffic) => {
    const responses = await observation.finish(["foreign-tail"]);
    expect(responses).toHaveLength(2);
    expect(responses[0]).toMatchObject({ status: 307, kind: "api", body: "captured", requestId: 1, problems: [] });
    expect(responses[1]).toMatchObject({ status: 403, path: "/api/me", requestId: 1, rscRequest: false,
      problems: ["missing no-store", "public cache directive"], bodyProblems: ["foreign tenant marker in response body"] });
    expect(fake.fetched()).toBe(1);
    expect(fake.fulfilled.map(({ response }) => response.status())).toEqual([307]);
    expect(fake.nativeBodyReads()).toBe(0);
    expect(traffic.map(({ path, requestId }) => ({ path, requestId }))).toEqual([
      { path: "/api/v1/orgs", requestId: 1 }, { path: "/api/me", requestId: 1 }]);
    expect(JSON.stringify({ responses, traffic })).not.toMatch(/foreign-tail|synthetic|cursor/);
  });
});

test("stage1-gate: offline later same-path API request at cutoff cannot borrow a captured body", async () => {
  const fake = routedContext();
  await runGateTenantSession(fake.context, origin, async () => {
    await fake.dispatch("/api/v1/orgs", { status: 201, body: "owned API" }, [], "fetch", { method: "POST", headers: [] });
  }, async (_fixture, observation, traffic) => {
    const later = fake.dispatch("/api/v1/orgs", { pending: "body" }, [], "fetch", { method: "POST", headers: [] });
    const responses = await collect(observation.finish(), "API cutoff did not settle");
    await later;
    expect(responses.map(({ requestId, body }) => ({ requestId, body }))).toEqual([
      { requestId: 1, body: "captured" }, { requestId: 2, body: "unavailable" }]);
    expect(responses[1]).toMatchObject({ problems: [expect.stringMatching(/^routed fetch failed \(phase=(fetch|body|redirect|fulfill|deadline), class=[a-z-]+\)$/)], observations: [],
      bodyProblems: ["expected response body unavailable"] });
    expect(traffic.map(({ requestId }) => requestId)).toEqual([1, 2]);
    expect(fake.fetched()).toBe(2);
    expect(fake.fulfilled).toHaveLength(1);
    expect(fake.aborted).toEqual(["failed"]);
    expect(fake.events.listenerCount("request")).toBe(0);
    expect(fake.events.listenerCount("response")).toBe(0);
  }, { timeoutMs: 10 });
});

test("stage1-gate: offline routed seven sidebar prefetch bodies survive pending Chromium protocol bodies", async () => {
  const fake = routedContext();
  await runGateTenantSession(fake.context, origin, async () => {
    for (const path of paths) await fake.dispatch(path);
  }, async (_fixture, observation, traffic) => {
    const responses = await collect(observation.finish(), "seven own sidebar requests observed but response-body collection never settled");
    expect(gateSidebarPrefetchEvidence(new Set(paths), traffic, responses)).toMatchObject({ status: "SEEN", requests: 7, capturedBodies: 7, missingBodyPaths: [] });
    expect(() => gateRequireSidebarPrefetchEvidence(gateSidebarPrefetchEvidence(new Set(paths), traffic, responses))).not.toThrow();
    expect(responses.map((response) => response.problems)).toEqual(paths.map(() => []));
    expect(fake.fetched()).toBe(7);
    expect(fake.fulfilled.map(({ body }) => body.toString())).toEqual(paths.map(() => "owned tenant"));
  });
  expect(fake.hasRoute()).toBe(false);
});

test("stage1-gate: offline routed prefetch carrying a foreign marker fails the body scan", async () => {
  const fake = routedContext();
  await runGateTenantSession(fake.context, origin, async () => {
    await fake.dispatch("/o/owned/team", { body: "tenant data: foreign-org" });
  }, async (_fixture, observation) => {
    const responses = await collect(observation.finish(["foreign-org"]), "routed body collection never settled");
    expect(responses.map((response) => response.bodyProblems)).toEqual([["foreign tenant marker in response body"]]);
    expect(JSON.stringify(responses)).not.toContain("foreign-org");
  });
});

test("stage1-gate: offline routed fetch timeout is an explicit failed observation, never a pass or a hang", async () => {
  const fake = routedContext();
  await runGateTenantSession(fake.context, origin, async () => {
    await fake.dispatch("/o/owned/team", { fetchError: new Error("Timeout 30000ms exceeded; credential withheld") });
  }, async (_fixture, observation, traffic) => {
    const responses = await collect(observation.finish(), "failed routed fetch never settled");
    expect(responses.map((response) => response.problems)).toEqual([[expect.stringMatching(/^routed fetch failed \(phase=(fetch|body|redirect|fulfill|deadline), class=[a-z-]+\)$/)]]);
    expect(gateSidebarPrefetchEvidence(new Set(["/o/owned/team"]), traffic, responses)).toMatchObject({ status: "INCOMPLETE_BODY", missingBodyPaths: ["/o/owned/team"] });
    expect(JSON.stringify(responses)).not.toMatch(/credential|withheld|30000/);
  });
  expect(fake.aborted).toEqual(["failed"]);
  expect(fake.fulfilled).toEqual([]);
});

test("stage1-gate: offline RSC redirect chain captures actual browser bodies and final cache headers", async () => {
  const fake = routedContext();
  await runGateTenantSession(fake.context, origin, () => Promise.resolve(), async (_fixture, observation, traffic) => {
    await fake.dispatch("/o/owned/team", { status: 307, location: "/o/owned/settings?_rsc=next", body: "foreign-hop" },
      [{ status: 302, location: "/account?_rsc=final", body: "owned redirect" }, { body: "foreign-final", cache: "public" }]);
    const responses = await collect(observation.finish(["foreign-hop", "foreign-final"]), "redirect collection never settled");
    expect(responses).toHaveLength(3);
    expect(gateSidebarPrefetchEvidence(new Set(["/o/owned/team"]), traffic, responses)).toMatchObject({ status: "INCOMPLETE_BODY", capturedBodies: 0, missingBodyPaths: ["/o/owned/team"] });
    expect(responses.filter(({ bodyProblems }) => bodyProblems.includes("foreign tenant marker in response body"))).toHaveLength(2);
    expect(responses.find(({ status }) => status === 200)).toMatchObject({ path: "/account", kind: "rsc",
      problems: ["missing no-store", "public cache directive", "missing private"] });
    expect(fake.fetchedUrls).toEqual([`${origin}/o/owned/team?_rsc=withheld`]);
    expect(fake.fulfilled.map(({ response, body }) => [response.status(), body.toString()])).toEqual([[307, "foreign-hop"]]);
    expect(JSON.stringify(responses)).not.toMatch(/foreign-hop|foreign-final|_rsc/);
  });
});

for (const [scenario, outcome, tail] of [
  ["404 HTML", { status: 404, contentType: "text/html" }, []],
  ["200 HTML", { status: 200, contentType: "text/html" }, []],
  ["redirect to API 500", { status: 302, location: "/api/v1/status", body: "" }, [{ status: 500, contentType: "application/json" }]],
  ["200 RSC with public cache", { status: 200, cache: "public" }, []],
] as const) {
  test(`stage1-gate: offline original RSC prefetch rejects ${scenario} as final body evidence`, async () => {
    const fake = routedContext();
    await runGateTenantSession(fake.context, origin, async () => {
      await fake.dispatch("/o/owned/team", outcome, tail);
    }, async (_fixture, observation, traffic) => {
      const responses = await observation.finish();
      expect(traffic[0]?.rscRequest).toBe(true);
      expect(gateSidebarPrefetchEvidence(new Set(["/o/owned/team"]), traffic, responses)).toMatchObject({ status: "INCOMPLETE_BODY",
        requests: 1, capturedBodies: 0, missingBodyPaths: ["/o/owned/team"] });
      expect(responses.some(({ body }) => body === "captured")).toBe(true);
      expect(() => gateRequireSidebarPrefetchEvidence(gateSidebarPrefetchEvidence(new Set(["/o/owned/team"]), traffic, responses))).toThrow("INCOMPLETE FAIL");
    });
  });
}

test("stage1-gate: offline valid redirected 200 RSC outside sidebar keeps the original request identity", async () => {
  const fake = routedContext();
  await runGateTenantSession(fake.context, origin, async () => {
    await fake.dispatch("/o/owned/team", { status: 302, location: "/account?_rsc=next", body: "" }, [{ body: "owned RSC final" }]);
  }, async (_fixture, observation, traffic) => {
    const responses = await observation.finish();
    expect(gateSidebarPrefetchEvidence(new Set(["/o/owned/team"]), traffic, responses)).toMatchObject({ status: "SEEN",
      requests: 1, capturedBodies: 1, missingBodyPaths: [] });
    expect(responses.find(({ status }) => status === 200)).toMatchObject({ path: "/account", requestId: traffic[0]?.requestId,
      kind: "rsc", rscRequest: true, problems: [], bodyProblems: [] });
  });
});

test("stage1-gate: offline no actual prefetch over the full session remains qualified NONE", async () => {
  const fake = routedContext();
  await runGateTenantSession(fake.context, origin, () => Promise.resolve(), async (_fixture, observation, traffic) => {
    const evidence = gateSidebarPrefetchEvidence(new Set(paths), traffic, await observation.finish());
    expect(evidence).toMatchObject({ status: "NONE_OBSERVED", requests: 0, capturedBodies: 0, missingBodyPaths: [] });
    expect(evidence.qualification).toContain("does not prove prefetch-body isolation");
  });
});

for (const location of ["https://foreign.test/o/owned/team", "https://user:password@app.metrilark.localhost/account", "http://[invalid", ""]) {
  test(`stage1-gate: offline invalid RSC redirect target ${location ? "is rejected " + location.slice(0, 12) : "missing"}`, async () => {
    const fake = routedContext();
    await runGateTenantSession(fake.context, origin, async () => {
      await fake.dispatch("/o/owned/team", { status: 307, location, body: "foreign-hop", cache: "public" });
    }, async (_fixture, observation, traffic) => {
      const responses = await observation.finish(["foreign-hop"]);
      expect(responses.some(({ problems }) => problems.some((problem) => problem.startsWith("routed fetch failed (")))).toBe(true);
      expect(responses.some(({ bodyProblems }) => bodyProblems.includes("foreign tenant marker in response body"))).toBe(true);
      expect(responses.some(({ problems }) => problems.includes("public cache directive"))).toBe(true);
      expect(fake.fetched()).toBe(1);
      expect(fake.fulfilled).toEqual([]);
      expect(fake.aborted).toEqual(["failed"]);
      expect(gateSidebarPrefetchEvidence(new Set(["/o/owned/team"]), traffic, responses).status).toBe("INCOMPLETE_BODY");
      expect(JSON.stringify(responses)).not.toMatch(/password|foreign\.test|invalid|foreign-hop/);
    });
  });
}

test("stage1-gate: offline RSC redirect loops stop after three transitions", async () => {
  const fake = routedContext();
  const redirect = { status: 307, location: "/o/owned/team", body: "owned redirect" };
  await runGateTenantSession(fake.context, origin, async () => {
    await fake.dispatch("/o/owned/team", redirect, [redirect, redirect, redirect]);
  }, async (_fixture, observation) => {
    const responses = await observation.finish();
    expect(fake.fetched()).toBe(1);
    expect(fake.fulfilled.map(({ response }) => response.status())).toEqual([307]);
    expect(responses.filter(({ status }) => status === 307)).toHaveLength(4);
    expect(responses.some(({ problems }) => problems.some((problem) => problem.startsWith("routed fetch failed (")))).toBe(true);
  });
});

test("stage1-gate: offline document redirect preserves navigation and observes its actual native tail outside tenant routes", async () => {
  const fake = routedContext();
  await runGateTenantSession(fake.context, origin, async () => {
    await fake.dispatch("/o/owned/team", { status: 307, location: "/sign-in", body: "document redirect" }, [], "document");
    const request = { url: () => `${origin}/sign-in`, headers: () => ({}), redirectedFrom: () => fake.requests[0],
      headersArray: () => Promise.resolve([]) };
    fake.events.emit("request", request);
    fake.events.emit("response", { url: request.url, status: () => 200, request: () => request,
      headersArray: () => Promise.resolve([{ name: "content-type", value: "text/html" }, { name: "cache-control", value: "public" }]),
      text: () => Promise.resolve("foreign-tail") });
  }, async (_fixture, observation) => {
    const responses = await observation.finish(["foreign-tail"]);
    expect(fake.fetched()).toBe(1);
    expect(fake.fulfilled.map(({ response, body }) => [response.status(), body.toString()])).toEqual([[307, "document redirect"]]);
    expect(responses.find(({ path }) => path === "/sign-in")).toMatchObject({ status: 200, body: "captured",
      bodyProblems: ["foreign tenant marker in response body"], problems: ["missing no-store", "public cache directive", "missing private"] });
  });
});

test("stage1-gate: offline a document redirect fulfilled after the cutoff cannot lose its required native tail", async () => {
  const fake = routedContext();
  await runGateTenantSession(fake.context, origin, () => Promise.resolve(), async (_fixture, observation) => {
    const dispatch = fake.dispatch("/o/owned/team", { status: 307, location: "/sign-in", body: "document redirect" }, [], "document");
    const responses = await collect(observation.finish(), "document cutoff collection never settled");
    await dispatch;
    expect(responses.some(({ problems }) => problems.some((problem) => problem.startsWith("document redirect tail not observed at cutoff")))).toBe(true);
    expect(responses.find(({ status }) => status === 307)?.body).toBe("captured");
    expect(fake.fetched()).toBe(1);
    expect(fake.fulfilled[0]?.response.status()).toBe(307);
  }, { timeoutMs: 10 });
});

for (const pending of ["fetch", "body", "fulfill", "abort"] as const) {
  test(`stage1-gate: offline pending routed ${pending} is bounded and fails closed`, async () => {
    const fake = routedContext();
    await collect(runGateTenantSession(fake.context, origin, async () => {
      await fake.dispatch("/o/owned/team", { pending, ...(pending === "abort" ? { fetchError: new Error("credential withheld") } : {}) });
    }, async (_fixture, observation, traffic) => {
      const responses = await observation.finish();
      expect(responses.some(({ problems }) => problems.some((problem) => problem.startsWith("routed fetch failed (")))).toBe(true);
      expect(gateSidebarPrefetchEvidence(new Set(["/o/owned/team"]), traffic, responses).status).toBe("INCOMPLETE_BODY");
      expect(fake.fulfilled).toEqual([]);
      expect(JSON.stringify(responses)).not.toMatch(/credential|withheld/);
    }, { timeoutMs: 10 }), `pending ${pending} never settled`);
    expect(fake.aborted).toEqual(["failed"]);
    expect(fake.hasRoute()).toBe(pending === "abort");
  });
}

test("stage1-gate: offline fulfill rejection cannot leave a successful body observation", async () => {
  const fake = routedContext();
  await runGateTenantSession(fake.context, origin, async () => {
    await fake.dispatch("/o/owned/team", { body: "owned", fulfillError: new Error("credential withheld") });
  }, async (_fixture, observation) => {
    const responses = await observation.finish();
    expect(responses.find(({ body }) => body === "captured")?.body).toBe("captured");
    expect(responses.find(({ body }) => body === "unavailable")?.problems).toEqual([expect.stringMatching(/^routed fetch failed \(phase=(fetch|body|redirect|fulfill|deadline), class=[a-z-]+\)$/)]);
    expect(JSON.stringify(responses)).not.toMatch(/credential|withheld/);
  });
  expect(fake.aborted).toEqual(["failed"]);
});

test("stage1-gate: offline pending unroute is bounded and removes listeners", async () => {
  const fake = routedContext({ unroutePending: true });
  await expect(collect(runGateTenantSession(fake.context, origin, () => Promise.resolve(), async (_fixture, observation) => {
    await observation.finish();
  }, { timeoutMs: 10 }), "pending unroute never settled")).rejects.toThrow("gate route cleanup failed or timed out");
  expect(fake.events.listenerCount("request")).toBe(0);
  expect(fake.events.listenerCount("response")).toBe(0);
});

test("stage1-gate: offline live prefetch oracle fails NONE after safe observation attachment", async () => {
  const fake = routedContext();
  await runGateTenantSession(fake.context, origin, () => Promise.resolve(), async (_fixture, observation, traffic) => {
    const evidence = gateSidebarPrefetchEvidence(new Set(paths), traffic, await observation.finish());
    const attachment = JSON.stringify(evidence);
    expect(attachment).toContain("NONE_OBSERVED");
    expect(() => gateRequireSidebarPrefetchEvidence(evidence)).toThrow("INCOMPLETE FAIL");
  });
});

test("stage1-gate: offline actual fulfilled RSC redirect preserves browser URL and Next retry eligibility", async () => {
  const fake = routedContext({ browserFollow: true });
  await runGateTenantSession(fake.context, origin, async () => {
    await fake.dispatch("/o/owned/team", { status: 307, location: "/account?_rsc=next", body: "" }, [{ body: "actual browser body" }]);
  }, async (_fixture, observation) => {
    await observation.finish();
    expect(fake.browserResults).toEqual([{ url: `${origin}/account?_rsc=next`, redirected: true, retryEligible: true }]);
    expect(fake.fulfilled.map(({ response }) => response.status())).toEqual([307]);
    expect(fake.fetched()).toBe(1);
  });
});

for (const resourceType of ["fetch", "document"]) {
  test(`stage1-gate: offline ${resourceType} native redirect body unavailable fails without a replacement fetch`, async () => {
    const fake = routedContext();
    await runGateTenantSession(fake.context, origin, async () => {
      await fake.dispatch("/o/owned/team", { status: 307, location: "/account?_rsc=next", body: "" }, [{ pending: "body" }], resourceType);
    }, async (_fixture, observation, traffic) => {
      const responses = await collect(observation.finish(), "native body never settled");
      expect(fake.fetched()).toBe(1);
      expect(responses.find(({ status }) => status === 200)?.bodyProblems).toContain("response body did not settle before observation deadline");
      const evidence = gateSidebarPrefetchEvidence(new Set(paths), traffic, responses);
      expect(evidence.status).toBe("INCOMPLETE_BODY");
      expect(() => gateRequireSidebarPrefetchEvidence(evidence)).toThrow("INCOMPLETE FAIL");
    }, { timeoutMs: 10 });
  });
}

test("stage1-gate: offline native redirect correlates by chain despite missing tail intent and isolates concurrent same-path request", async () => {
  const fake = routedContext({ stripTailIntent: true });
  await runGateTenantSession(fake.context, origin, async () => {
    await fake.dispatch("/o/owned/team", { status: 307, location: "/account?_rsc=next", body: "" }, [{ body: "actual browser body" }]);
  }, async (_fixture, observation, traffic) => {
    const later = fake.dispatch("/o/owned/team", { pending: "fetch" });
    const responses = await collect(observation.finish(), "later request never settled");
    await later;
    expect(traffic).toHaveLength(3);
    expect(traffic[1]).toMatchObject({ path: "/account", requestId: traffic[0]?.requestId, prefetch: true, rscRequest: true });
    expect(traffic[0]?.requestId === traffic[2]?.requestId).toBe(false);
    expect(responses.find(({ status }) => status === 200)).toMatchObject({ requestId: traffic[0]?.requestId, rscRequest: false, prefetch: false });
    expect(gateSidebarPrefetchEvidence(new Set(paths), traffic, responses)).toMatchObject({ status: "INCOMPLETE_BODY", requests: 3,
      capturedBodies: 1, missingBodyPaths: ["/o/owned/team"] });
  }, { timeoutMs: 10 });
});

test("stage1-gate: offline native hop without RSC cannot borrow root normalization cache exemption", async () => {
  const fake = routedContext({ stripTailIntent: true });
  await runGateTenantSession(fake.context, origin, async () => {
    await fake.dispatch("/o/owned/team", { status: 302, location: "/account?x=1", body: "" },
      [{ status: 307, location: "/account?x=1&_rsc=new", body: "", contentType: "", omitCache: true },
        { body: "actual private RSC final" }]);
  }, async (_fixture, observation, traffic) => {
    const responses = await observation.finish();
    expect(responses.find(({ status }) => status === 307)).toMatchObject({ path: "/account", rscRequest: false,
      problems: ["missing no-store", "missing private"], body: "redirect-body-unavailable", bodyProblems: [] });
    expect(traffic).toHaveLength(3);
    expect(traffic.every(({ requestId, rscRequest, prefetch }) => requestId === traffic[0]?.requestId && rscRequest && prefetch)).toBe(true);
    expect(responses.find(({ status }) => status === 200)).toMatchObject({ requestId: traffic[0]?.requestId, kind: "rsc", rscRequest: false });
    const evidence = gateSidebarPrefetchEvidence(new Set(["/o/owned/team"]), traffic, responses);
    expect(evidence).toMatchObject({ status: "INCOMPLETE_BODY", capturedBodies: 0, missingBodyPaths: ["/o/owned/team"] });
    expect(() => gateRequireSidebarPrefetchEvidence(evidence)).toThrow("INCOMPLETE FAIL");
    expect(fake.fetchedUrls).toEqual([`${origin}/o/owned/team?_rsc=withheld`]);
    expect(fake.fulfilled.map(({ response }) => response.status())).toEqual([302]);
    expect(fake.browserResults).toEqual([{ url: `${origin}/account?x=1&_rsc=new`, redirected: true, retryEligible: true }]);
    expect(JSON.stringify({ responses, evidence, traffic })).not.toMatch(/actual private RSC final|_rsc|x=1/);
  });
});

test("stage1-gate: offline stripped native headers retain the root requirement for a final RSC representation", async () => {
  const fake = routedContext({ stripTailIntent: true });
  await runGateTenantSession(fake.context, origin, async () => {
    await fake.dispatch("/o/owned/team", { status: 302, location: "/account?x=1", body: "" },
      [{ body: "private HTML login", contentType: "text/html" }]);
  }, async (_fixture, observation, traffic) => {
    const responses = await observation.finish();
    expect(responses.find(({ status }) => status === 200)).toMatchObject({ kind: "html", rscRequest: false, prefetch: false,
      problems: [], bodyProblems: [] });
    expect(traffic[1]).toMatchObject({ requestId: traffic[0]?.requestId, rscRequest: true, prefetch: true });
    const evidence = gateSidebarPrefetchEvidence(new Set(["/o/owned/team"]), traffic, responses);
    expect(evidence).toMatchObject({ status: "INCOMPLETE_BODY", capturedBodies: 0 });
    expect(() => gateRequireSidebarPrefetchEvidence(evidence)).toThrow("INCOMPLETE FAIL");
  });
});

test("stage1-gate: offline RSC redirect at cutoff cannot pass without its actual native tail", async () => {
  const fake = routedContext({ browserFollow: false });
  await runGateTenantSession(fake.context, origin, () => Promise.resolve(), async (_fixture, observation, traffic) => {
    const dispatch = fake.dispatch("/o/owned/team", { status: 307, location: "/account?_rsc=next", body: "" }, [{ body: "unobserved tail" }]);
    const responses = await collect(observation.finish(), "RSC cutoff never settled");
    await dispatch;
    const evidence = gateSidebarPrefetchEvidence(new Set(paths), traffic, responses);
    expect(responses.some(({ problems }) => problems.some((problem) => problem.startsWith("document redirect tail not observed at cutoff")))).toBe(true);
    expect(evidence).toMatchObject({ status: "INCOMPLETE_BODY", capturedBodies: 0 });
    expect(() => gateRequireSidebarPrefetchEvidence(evidence)).toThrow("INCOMPLETE FAIL");
    expect(fake.fetched()).toBe(1);
  }, { timeoutMs: 10 });
});

for (const cache of ["public, max-age=3600", "private, no-store, s-maxage=30"]) {
  test(`stage1-gate: offline typeless normalization redirect rejects shared cache ${cache}`, async () => {
    const fake = routedContext();
    await runGateTenantSession(fake.context, origin, async () => {
      await fake.dispatch("/o/owned/team", { status: 307, location: "/o/owned/team?_rsc=next", body: "", contentType: "", cache },
        [{ body: "actual browser body" }]);
    }, async (_fixture, observation, traffic) => {
      const responses = await observation.finish();
      expect(() => gateRequireSidebarPrefetchEvidence(gateSidebarPrefetchEvidence(new Set(paths), traffic, responses))).toThrow("INCOMPLETE FAIL");
    });
  });
}

for (const normalization of [true, false]) {
  test(`stage1-gate: offline actual bare RSC redirect without cache is ${normalization ? "exact normalization" : "a failing generic redirect"}`, async () => {
    const fake = routedContext();
    await runGateTenantSession(fake.context, origin, async () => {
      await fake.dispatch("/o/owned/team", { status: 307, location: normalization ? "/o/owned/team?_rsc" : "/account?_rsc",
        body: "", contentType: "", omitCache: true }, [{ body: "actual browser body" }]);
    }, async (_fixture, observation, traffic) => {
      const evidence = gateSidebarPrefetchEvidence(new Set(paths), traffic, await observation.finish());
      if (normalization) {
        expect(evidence).toMatchObject({ status: "SEEN", capturedBodies: 1 });
        expect(() => gateRequireSidebarPrefetchEvidence(evidence)).not.toThrow();
      } else expect(() => gateRequireSidebarPrefetchEvidence(evidence)).toThrow("INCOMPLETE FAIL");
    });
  });
}

test("stage1-gate: offline native tenant redirect cannot hide forbidden foreign traffic behind harmless private RSC", async () => {
  const fake = routedContext();
  const foreignPath = "/o/foreign/team";
  await runGateTenantSession(fake.context, origin, async () => {
    await fake.dispatch("/o/owned/team", { status: 307, location: `${foreignPath}?_rsc=next`, body: "" },
      [{ body: "harmless private RSC", cache: "private, no-store" }]);
  }, async (_fixture, observation, traffic) => {
    const responses = await observation.finish();
    expect(responses.every(({ problems, bodyProblems }) => problems.length === 0 && bodyProblems.length === 0)).toBe(true);
    expect(gateSidebarPrefetchEvidence(new Set(["/o/owned/team"]), traffic, responses)).toMatchObject({ status: "SEEN", capturedBodies: 1 });
    const forbidden = traffic.filter(({ path }) => path === "/o/foreign" || path.startsWith("/o/foreign/"));
    expect(forbidden).toHaveLength(1);
    expect(forbidden[0]).toMatchObject({ path: foreignPath, requestId: traffic[0]?.requestId, prefetch: true, rscRequest: true });
    // The live forbidden-tenant assertion must fail even when every byte and
    // cache header passes its independent oracle.
    expect(() => expect(forbidden).toEqual([])).toThrow();
  });
});

for (const method of ["GET", "POST"]) for (const stage of ["fetch", "body"] as const) {
  test(`stage1-gate: offline stop drains deferred ${method} ${stage} before default unroute`, async () => {
    const fake = routedContext();
    const hold = deferred();
    await runGateTenantSession(fake.context, origin, () => Promise.resolve(), async (_fixture, observation, traffic) => {
      const dispatched = fake.dispatch("/api/v1/orgs", { [stage === "fetch" ? "fetchWait" : "bodyWait"]: hold.promise }, [], "fetch", { method, headers: [] });
      const first = observation.finish();
      const second = observation.finish();
      await new Promise((resolve) => setImmediate(resolve));
      expect(fake.operations).not.toContain("unroute");
      await fake.dispatch("/api/v1/orgs", { body: "post-stop foreign" }, [], "fetch", { method: "POST", headers: [] });
      expect(fake.operations).toContain("fallback");
      hold.resolve();
      const [responses, concurrent] = await Promise.all([first, second]);
      await dispatched;
      expect(concurrent).toEqual(responses);
      expect(responses).toMatchObject([{ requestId: 1, body: "captured", problems: [], bodyProblems: [] }]);
      expect(traffic).toHaveLength(1);
      expect(fake.fetched()).toBe(1);
      expect(fake.nativeContinues()).toBe(0);
      expect(fake.fulfilled).toHaveLength(1);
      expect(fake.operations.filter((operation) => operation === "unroute")).toHaveLength(1);
      expect(fake.operations.indexOf("fulfill")).toBeLessThan(fake.operations.indexOf("unroute"));
    });
  });
}

test("stage1-gate: offline disposed fulfill preserves foreign bytes and cache failure even when abort cannot confirm", async () => {
  const fake = routedContext();
  await runGateTenantSession(fake.context, origin, async () => {
    await fake.dispatch("/api/v1/orgs", { body: "foreign-retained", cache: "public", fulfillError: new Error("Route is already handled! private credential"),
      abortError: new Error("Request context disposed. private credential") }, [], "fetch", { method: "POST", headers: [] });
  }, async (_fixture, observation) => {
    const responses = await observation.finish(["foreign-retained"]);
    expect(responses.find(({ body }) => body === "captured")).toMatchObject({ requestId: 1, body: "captured", problems: ["missing no-store", "public cache directive"],
      bodyProblems: ["foreign tenant marker in response body"] });
    expect(responses.find(({ problems }) => problems.includes("routed fetch failed (phase=fulfill, class=route-already-handled)")))
      .toMatchObject({ requestId: 1, body: "unavailable" });
    expect(responses.some(({ problems }) => problems.includes("gate route cleanup failed: abort unconfirmed; interception retained"))).toBe(true);
    expect(JSON.stringify(responses)).not.toMatch(/foreign-retained|credential|disposed|handled!/);
    expect(fake.fetched()).toBe(1);
    expect(fake.nativeContinues()).toBe(0);
    expect(fake.operations).not.toContain("unroute");
  });
  expect(fake.hasRoute()).toBe(true);
});

test("stage1-gate: offline exhausted POST deadline retains an unconfirmed abort without native duplicate", async () => {
  const fake = routedContext();
  await collect(runGateTenantSession(fake.context, origin, () => Promise.resolve(), async (_fixture, observation) => {
    const dispatch = fake.dispatch("/api/v1/orgs", { pending: "abort", bodyWait: new Promise(() => {}) }, [], "fetch", { method: "POST", headers: [] });
    const responses = await observation.finish();
    await dispatch;
    expect(responses.some(({ problems }) => problems.includes("routed fetch failed (phase=deadline, class=unknown)"))).toBe(true);
    expect(responses.some(({ problems }) => problems.includes("gate route cleanup failed: abort unconfirmed; interception retained"))).toBe(true);
    expect(fake.aborted).toEqual(["failed"]);
    expect(fake.fetched()).toBe(1);
    expect(fake.nativeContinues()).toBe(0);
    expect(fake.operations).not.toContain("unroute");
  }, { timeoutMs: 10 }), "expired POST cleanup hung");
});

for (const finalBody of ["captured", "pending"] as const) {
  test(`stage1-gate: offline draining redirect tail ${finalBody} uses its original deadline`, async () => {
    const fake = routedContext();
    const tail = deferred();
    await runGateTenantSession(fake.context, origin, () => Promise.resolve(), async (_fixture, observation, traffic) => {
      await fake.dispatch("/o/owned/team", { status: 307, location: "/account", body: "" },
        [{ tailWait: tail.promise, ...(finalBody === "pending" ? { pending: "body" as const } : { body: "foreign-tail" }) }]);
      const finish = observation.finish(["foreign-tail"]);
      await new Promise((resolve) => setImmediate(resolve));
      expect(fake.events.listenerCount("request")).toBe(1);
      expect(fake.events.listenerCount("response")).toBe(1);
      tail.resolve();
      const responses = await collect(finish, "tail did not drain");
      expect(traffic.map(({ requestId }) => requestId)).toEqual([1, 1]);
      if (finalBody === "captured") expect(responses.find(({ path }) => path === "/account"))
        .toMatchObject({ requestId: 1, body: "captured", bodyProblems: ["foreign tenant marker in response body"] });
      else expect(responses.some(({ bodyProblems, problems }) => bodyProblems.length || problems.length)).toBe(true);
      expect(fake.fetched()).toBe(1);
      expect(fake.nativeContinues()).toBe(0);
      expect(fake.events.listenerCount("response")).toBe(0);
    }, { timeoutMs: 30 });
  });
}
