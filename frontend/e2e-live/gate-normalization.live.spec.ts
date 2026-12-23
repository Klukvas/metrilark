import { expect, test } from "@playwright/test";
import { createGateResponseObservation } from "../e2e-shared/gate-response-observation";
import { gateRedirectProblems, type GateHeader } from "../e2e-shared/gate-response-headers";
import { gateRequireSidebarPrefetchEvidence, gateSidebarPrefetchEvidence, runGateTenantSession } from "../e2e-shared/gate-tenant-session";
import { origin, routedContext } from "./gate-route-fake";

const zero = { name: "Content-Length", value: "0" };
const path = "/account";
const url = `${origin}${path}?_rsc=old`;
const location = { name: "location", value: `${path}?_rsc=next` };
type Captured = Awaited<ReturnType<ReturnType<typeof createGateResponseObservation>["finish"]>>[number];
const rsc = [{ name: "rsc", value: "1" }];

async function nativeNormalization(headers: readonly GateHeader[], status = 307, requestHeaders: readonly GateHeader[] = rsc): Promise<Captured | undefined> {
  const observation = createGateResponseObservation([]);
  void observation.record({ url: () => url, status: () => status, headersArray: () => Promise.resolve([...headers]),
    request: () => ({ headersArray: () => Promise.resolve([...requestHeaders]) }), text: () => Promise.reject(new Error("redirect body unavailable")) });
  return (await observation.finish(["foreign-normalization"]))[0];
}

test("stage1-gate: offline CL zero confirms empty native normalization without inventing a captured body", async () => {
  expect(await nativeNormalization([location, zero])).toMatchObject({ body: "redirect-body-unavailable", problems: [], bodyProblems: [] });
  expect(gateRedirectProblems(307, [zero], true, undefined).headerProblems).toEqual(["missing no-store", "missing private"]);
});

for (const [scenario, framing] of [
  ["unknown", []], ["nonzero", [{ ...zero, value: "1" }]], ["empty", [{ ...zero, value: "" }]],
  ["negative", [{ ...zero, value: "-0" }]], ["invalid", [{ ...zero, value: "0x0" }]],
  ["duplicate zero", [zero, zero]], ["conflicting", [zero, { ...zero, value: "1" }]],
  ["comma joined", [{ ...zero, value: "0, 0" }]], ["transfer encoded", [zero, { name: "Transfer-Encoding", value: "chunked" }]],
] as const) {
  test(`stage1-gate: offline native normalization stays strict for ${scenario} framing`, async () => {
    expect(await nativeNormalization([location, ...framing])).toMatchObject({ body: "redirect-body-unavailable",
      problems: ["missing no-store", "missing private"], bodyProblems: [] });
  });
}

for (const scenario of ["general redirect", "wrong path", "document", "public", "shared cache", "session cookie"] as const) {
  test(`stage1-gate: offline CL zero normalization exception preserves ${scenario} failures`, async () => {
    const headers = [scenario === "wrong path" ? { ...location, value: "/account/other?_rsc=next" } : location, zero,
      ...(scenario === "public" ? [{ name: "cache-control", value: "public" }] : []),
      ...(scenario === "shared cache" ? [{ name: "cache-control", value: "private, no-store, s-maxage=30" }] : []),
      ...(scenario === "session cookie" ? [{ name: "set-cookie", value: "__Host-mlk_session=private-value; Secure" }] : [])];
    const response = await nativeNormalization(headers, scenario === "general redirect" ? 302 : 307, scenario === "document" ? [] : rsc);
    expect(response?.problems).toEqual(scenario === "session cookie" ? ["session Set-Cookie on Next response"]
      : scenario === "shared cache" ? ["shared cache lifetime"] : scenario === "public" ? ["missing no-store", "public cache directive", "missing private"]
      : ["missing no-store", "missing private"]);
    expect(JSON.stringify(response)).not.toContain("private-value");
  });
}

for (const channel of ["native", "fetched"] as const) {
  for (const header of ["location", "custom"] as const) {
    test(`stage1-gate: offline ${channel} CL zero cannot excuse a foreign ${header} header`, async () => {
      const responseHeaders = [header === "location" ? { ...location, value: `${path}?_rsc=foreign-normalization` } : location, zero,
        ...(header === "custom" ? [{ name: "x-tenant", value: "foreign-normalization" }] : [])];
      const observation = createGateResponseObservation([]);
      if (channel === "fetched") observation.recordFetched(Promise.resolve({ url, path, status: 307, responseHeaders, requestHeaders: rsc, text: "" }), path);
      else void observation.record({ url: () => url, status: () => 307, headersArray: () => Promise.resolve(responseHeaders),
        request: () => ({ headersArray: () => Promise.resolve(rsc) }), text: () => Promise.reject(new Error("redirect body unavailable")) });
      const [response] = await observation.finish(["foreign-normalization"]);
      expect(response).toMatchObject({ problems: ["foreign tenant marker in response headers"], bodyProblems: [],
        body: channel === "native" ? "redirect-body-unavailable" : "captured" });
      expect(JSON.stringify(response)).not.toMatch(/foreign-normalization|_rsc|x-tenant/);
    });
  }
}

test("stage1-gate: offline available nonempty normalization body overrides CL zero", async () => {
  const observation = createGateResponseObservation([]);
  observation.recordFetched(Promise.resolve({ url, path, status: 307, responseHeaders: [location, zero], requestHeaders: rsc,
    text: "foreign-normalization" }), path);
  expect((await observation.finish(["foreign-normalization"]))[0]).toMatchObject({ body: "captured",
    problems: ["missing no-store", "missing private"], bodyProblems: ["nonempty Next RSC normalization redirect body", "foreign tenant marker in response body"] });
});

for (const foreign of [false, true]) {
  test(`stage1-gate: offline native CL zero chain requires its own captured ${foreign ? "foreign failing" : "valid"} final RSC`, async () => {
    const fake = routedContext();
    await runGateTenantSession(fake.context, origin, () => Promise.resolve(), async (_fixture, observation, traffic) => {
      await fake.dispatch("/o/owned/team", { status: 302, location: `${path}?_rsc=old`, body: "" }, [
        { status: 307, responseHeaders: [location, zero], body: "fake bytes must be unavailable" },
        { body: foreign ? "foreign-normalization" : "owned final" },
      ]);
      const responses = await observation.finish(["foreign-normalization"]);
      expect(responses.find(({ status }) => status === 307)).toMatchObject({ body: "redirect-body-unavailable", problems: [], bodyProblems: [] });
      const evidence = gateSidebarPrefetchEvidence(new Set(["/o/owned/team"]), traffic, responses);
      expect(evidence).toMatchObject({ status: foreign ? "INCOMPLETE_BODY" : "SEEN", capturedBodies: foreign ? 0 : 1 });
      if (foreign) expect(() => gateRequireSidebarPrefetchEvidence(evidence)).toThrow("INCOMPLETE FAIL");
      else expect(() => gateRequireSidebarPrefetchEvidence(evidence)).not.toThrow();
      expect(fake.fetched()).toBe(1);
      expect(JSON.stringify(responses)).not.toMatch(/foreign-normalization|fake bytes|owned final|_rsc/);
    });
  });
}

test("stage1-gate: offline native fake rejects every 3xx body", async () => {
  const fake = routedContext();
  const reads: Promise<void>[] = [];
  fake.context.on("response", (response) => { reads.push(expect(response.text()).rejects.toThrow("Response body is unavailable for redirect responses")); });
  for (let status = 300; status <= 399; status += 1) fake.emitNativeRequest(path, { status, body: "inaccessible" }).respond();
  await Promise.all(reads);
});

for (const length of [undefined, "1"]) {
  test(`stage1-gate: offline generic native redirect with ${length ?? "unknown"} length is incomplete despite a valid final`, async () => {
    const fake = routedContext();
    await runGateTenantSession(fake.context, origin, () => Promise.resolve(), async (_fixture, observation, traffic) => {
      await fake.dispatch("/o/owned/team", { status: 302, location: "/account", body: "" }, [
        { status: 302, responseHeaders: [{ name: "location", value: "/account?final" }, { name: "cache-control", value: "private, no-store" },
          ...(length === undefined ? [] : [{ name: "content-length", value: length }])], body: "unread redirect" },
        { body: "owned final" },
      ]);
      const responses = await observation.finish();
      expect(responses.find(({ body }) => body === "redirect-body-unavailable")?.emptyNormalization).toBeUndefined();
      expect(gateSidebarPrefetchEvidence(new Set(["/o/owned/team"]), traffic, responses).status).toBe("INCOMPLETE_BODY");
    });
  });
}
