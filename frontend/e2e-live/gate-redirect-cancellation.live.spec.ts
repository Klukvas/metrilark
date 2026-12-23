import { expect, test, type Request } from "@playwright/test";
import type { createGateResponseObservation } from "../e2e-shared/gate-response-observation";
import { gateRequireSidebarPrefetchEvidence, gateSidebarPrefetchEvidence, runGateTenantSession } from "../e2e-shared/gate-tenant-session";
import { deferred, origin, routedContext, type Outcome } from "./gate-route-fake";

type Observation = ReturnType<typeof createGateResponseObservation>;
type Traffic = readonly { requestId: number; path: string; prefetch: boolean; rscRequest: boolean }[];
const intent = { headers: [{ name: "rsc", value: "1" }, { name: "next-router-prefetch", value: "1" }] };
const turn = (): Promise<void> => new Promise((resolve) => setImmediate(resolve));

function normalization(length?: string): Outcome {
  return { body: length === "0" ? "" : "x", responseHeaders: [
    { name: "cache-control", value: "private, no-store" }, { name: "location", value: "/account?_rsc=next" },
    ...(length === undefined ? [] : [{ name: "content-length", value: length }]),
  ] };
}

async function promptly<T>(pending: Promise<T>): Promise<T> {
  let timer: ReturnType<typeof setTimeout> | undefined;
  try {
    return await Promise.race([pending, new Promise<never>((_resolve, reject) => {
      timer = setTimeout(() => reject(new Error("cancelled redirect waited for its deadline")), 250);
    })]);
  } finally { clearTimeout(timer); }
}

async function nativeRedirect(outcome: Outcome, exercise: (fake: ReturnType<typeof routedContext>, root: Request,
  observation: Observation, traffic: Traffic) => Promise<void>): Promise<void> {
  const installing = deferred();
  const fake = routedContext({ routeWait: installing.promise });
  const session = runGateTenantSession(fake.context, origin, () => Promise.resolve(),
    (_fixture, observation, traffic) => exercise(fake, first.request, observation, traffic), { timeoutMs: 1_000 });
  await fake.installationStarted.promise;
  const first = fake.emitNativeRequest("/account", { status: 307, location: "/account?_rsc=next", ...outcome }, "fetch", intent);
  first.respond();
  installing.resolve();
  await session;
}

for (const problem of ["none", "cache", "foreign-header"] as const) {
  test(`stage1-gate: offline native redirect cancellation settles promptly and preserves ${problem}`, async () => {
    await nativeRedirect(problem === "cache" ? { cache: "public" } : problem === "foreign-header" ? { responseHeaders: [
      { name: "cache-control", value: "private, no-store" }, { name: "location", value: "/account?_rsc=foreign-cancel" }] } : normalization("0"),
    async (fake, root, observation, traffic) => {
      const tail = fake.emitNativeRequest("/account", {}, "fetch", { ...intent, redirectedFrom: root });
      const finish = observation.finish(["foreign-cancel"]);
      tail.fail();
      const responses = await promptly(finish);
      expect(responses.find(({ body }) => body === "cancelled-redirect-tail")).toMatchObject({ requestId: 1, problems: [], bodyProblems: [],
        observations: ["native redirect tail cancelled before response; no body captured"] });
      expect(responses.some(({ problems, bodyProblems }) => problems.length || bodyProblems.length)).toBe(problem !== "none");
      expect(responses.some(({ problems }) => problems.some((entry) => /deadline|cutoff/.test(entry)))).toBe(false);
      expect(gateSidebarPrefetchEvidence(new Set(["/account"]), traffic, responses)).toMatchObject({
        status: problem === "none" ? "NONE_OBSERVED" : "INCOMPLETE_BODY", capturedBodies: 0 });
      expect(fake.fetched()).toBe(0);
      expect(fake.hasRoute()).toBe(false);
      expect(JSON.stringify(responses)).not.toContain("foreign-cancel");
    });
  });
}

for (const length of ["0", "1", undefined]) {
  for (const separatePrefetch of [false, true]) {
    test(`stage1-gate: offline cancelled native ${length ?? "unknown"} length redirect preserves body evidence with separate prefetch=${separatePrefetch}`, async () => {
      await nativeRedirect(normalization(length), async (fake, root, observation, traffic) => {
        const tail = fake.emitNativeRequest("/account", {}, "fetch", { ...intent, redirectedFrom: root });
        if (separatePrefetch) await fake.dispatch("/account");
        const finish = observation.finish();
        tail.fail();
        const responses = await promptly(finish);
        const chain = responses.filter(({ requestId }) => requestId === 1);
        expect(chain).toHaveLength(2);
        expect(chain.find(({ status }) => status === 307)).toMatchObject({ body: "redirect-body-unavailable", problems: [], bodyProblems: [] });
        expect(chain.find(({ status }) => status === 307)?.emptyNormalization).toBe(length === "0" ? true : undefined);
        expect(chain.find(({ status }) => status === 0)).toMatchObject({ body: "cancelled-redirect-tail", problems: [], bodyProblems: [] });
        const evidence = gateSidebarPrefetchEvidence(new Set(["/account"]), traffic, responses);
        expect(evidence).toMatchObject({ status: length !== "0" ? "INCOMPLETE_BODY" : separatePrefetch ? "SEEN" : "NONE_OBSERVED",
          requests: separatePrefetch ? 3 : 2, capturedBodies: separatePrefetch ? 1 : 0, missingBodyPaths: length === "0" ? [] : ["/account"] });
        if (length === "0" && separatePrefetch) expect(() => gateRequireSidebarPrefetchEvidence(evidence)).not.toThrow();
        else expect(() => gateRequireSidebarPrefetchEvidence(evidence)).toThrow("INCOMPLETE FAIL");
      });
    });
  }
}

for (const failure of ["foreign-body", "unavailable-body"] as const) {
  test(`stage1-gate: offline a late failed native response cannot cancel its recorded ${failure}`, async () => {
    await nativeRedirect({}, async (fake, root, observation, traffic) => {
      const tail = fake.emitNativeRequest("/account", failure === "foreign-body" ? { body: "foreign-cancel" }
        : { bodyError: new Error("private protocol details") }, "fetch", { ...intent, redirectedFrom: root });
      tail.respond();
      tail.fail();
      const responses = await promptly(observation.finish(["foreign-cancel"]));
      expect(responses.some(({ body }) => body === "cancelled-redirect-tail")).toBe(false);
      expect(responses.find(({ status }) => status === 200)?.bodyProblems).toContain(failure === "foreign-body"
        ? "foreign tenant marker in response body" : "expected response body unavailable");
      expect(gateSidebarPrefetchEvidence(new Set(["/account"]), traffic, responses).status).toBe("INCOMPLETE_BODY");
    });
  });
}

test("stage1-gate: offline cancelled redirect cannot excuse an unrelated same-path missing response", async () => {
  await nativeRedirect({}, async (fake, root, observation, traffic) => {
    const tail = fake.emitNativeRequest("/account", {}, "fetch", { ...intent, redirectedFrom: root });
    const unrelated = fake.emitRequest("/account", {}, [], "fetch", intent);
    const unrelatedId = traffic[traffic.length - 1]?.requestId;
    expect(unrelatedId).toBeDefined();
    expect(unrelatedId).not.toBe(traffic[0]?.requestId);
    const finish = observation.finish();
    tail.fail();
    await turn();
    expect(fake.hasRoute()).toBe(true);
    // Expire only the unrelated reservation; cancellation cannot supply its body.
    const responses = await finish;
    expect(responses.find(({ requestId }) => requestId === unrelatedId)?.problems).toContain("admitted tenant request was not routed");
    expect(gateSidebarPrefetchEvidence(new Set(["/account"]), traffic, responses)).toMatchObject({ status: "INCOMPLETE_BODY", capturedBodies: 0 });
    unrelated.fail();
  });
});

for (const failure of ["body", "fulfill"] as const) {
  test(`stage1-gate: offline routed ${failure} abort is not native redirect cancellation`, async () => {
    const fake = routedContext({ browserFollow: false });
    await runGateTenantSession(fake.context, origin, () => Promise.resolve(), async (_fixture, observation) => {
      const entry = fake.emitRequest("/account", { status: 307, location: "/account?_rsc=next", body: "foreign-cancel",
        ...(failure === "body" ? { bodyError: new Error("body lost") } : { fulfillError: new Error("delivery lost") }) });
      await entry.releaseRoute();
      entry.fail();
      const responses = await observation.finish(["foreign-cancel"]);
      expect(responses.some(({ body }) => body === "cancelled-redirect-tail")).toBe(false);
      expect(responses.some(({ problems }) => problems.some((problem) => problem.includes(`phase=${failure}`)))).toBe(true);
      if (failure === "fulfill") expect(responses.some(({ bodyProblems }) => bodyProblems.includes("foreign tenant marker in response body"))).toBe(true);
    }, { timeoutMs: 25 });
  });
}

for (const foreign of [false, true]) {
  test(`stage1-gate: offline cancelling native tail preserves a previously fetched ${foreign ? "foreign" : "empty"} redirect body`, async () => {
    const fake = routedContext({ browserFollow: false });
    await runGateTenantSession(fake.context, origin, () => Promise.resolve(), async (_fixture, observation, traffic) => {
      await fake.dispatch("/account", { status: 307, location: "/account?_rsc=next", body: foreign ? "foreign-cancel" : "" });
      const root = fake.requests[0];
      if (!root) throw new Error("routed redirect request missing");
      const tail = fake.emitNativeRequest("/account", {}, "fetch", { ...intent, redirectedFrom: root });
      const finish = observation.finish(["foreign-cancel"]);
      tail.fail();
      const responses = await promptly(finish);
      expect(responses.some(({ body }) => body === "cancelled-redirect-tail")).toBe(true);
      const redirect = responses.find(({ status }) => status === 307);
      expect(redirect?.body).toBe("captured");
      if (foreign) expect(redirect?.bodyProblems).toContain("foreign tenant marker in response body");
      else expect(redirect?.bodyProblems).toEqual([]);
      expect(responses.some(({ problems }) => problems.some((problem) => problem.includes("cutoff")))).toBe(false);
      const evidence = gateSidebarPrefetchEvidence(new Set(["/account"]), traffic, responses);
      expect(evidence).toMatchObject({ status: foreign ? "INCOMPLETE_BODY" : "NONE_OBSERVED", capturedBodies: 0 });
      expect(() => gateRequireSidebarPrefetchEvidence(evidence)).toThrow("INCOMPLETE FAIL");
    }, { timeoutMs: 1_000 });
  });
}

test("stage1-gate: offline late root failure cannot cancel a redirect that still needs its foreign final body", async () => {
  await nativeRedirect({}, async (fake, root, observation) => {
    const tail = fake.emitNativeRequest("/account", { body: "foreign-cancel" }, "fetch", { ...intent, redirectedFrom: root });
    const finish = observation.finish(["foreign-cancel"]);
    fake.events.emit("requestfailed", root);
    await turn();
    expect(fake.hasRoute()).toBe(true);
    tail.respond();
    const responses = await promptly(finish);
    expect(responses.some(({ body }) => body === "cancelled-redirect-tail")).toBe(false);
    expect(responses.find(({ status }) => status === 200)?.bodyProblems).toContain("foreign tenant marker in response body");
  });
});
