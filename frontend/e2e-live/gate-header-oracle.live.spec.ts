import { expect, test } from "@playwright/test";
import { gateHeaderProblems, gateIsPrefetch, gateIsRscNormalization, gateRedirectProblems, gateResponseKind, type GateHeader, type GateResponseKind } from "../e2e-shared/gate-response-headers";

// Pure offline tests: no browser, page, request, stack or network fixtures.
const headers = (cache: string): readonly GateHeader[] => [{ name: "Cache-Control", value: cache }];

for (const kind of ["html", "rsc"] as const) {
  test(`stage1-gate: offline ${kind} header oracle accepts private no-store and unrelated cookies`, () => {
    expect(gateHeaderProblems(kind, [...headers("PrIvAtE, NO-STORE, max-age=0"), { name: "Set-Cookie", value: "theme=dark; Path=/" }])).toEqual([]);
  });
  for (const [cache, problem] of [
    ["private", "missing no-store"], ["no-store", "missing private"],
    ["private, no-store, public", "public cache directive"],
    ["private, no-store, s-maxage=0", "shared cache lifetime"],
    ["private, x-no-store", "missing no-store"],
  ] as const) {
    test(`stage1-gate: offline ${kind} header oracle rejects ${cache}`, () => {
      expect(gateHeaderProblems(kind, headers(cache))).toContain(problem);
    });
  }
}

test("stage1-gate: offline API header oracle accepts the API no-store contract without private", () => {
  expect(gateHeaderProblems("api", headers("no-store"))).toEqual([]);
  expect(gateHeaderProblems("api", headers("private"))).toEqual(["missing no-store"]);
});

test("stage1-gate: offline header oracle rejects contradictory duplicate directives", () => {
  expect(gateHeaderProblems("rsc", [...headers("private, no-store"), { name: "cache-control", value: "PUBLIC, S-Maxage=60" }])).toEqual(["public cache directive", "shared cache lifetime"]);
});

for (const cookie of ["__Host-mlk_session=fixture; Path=/; Secure", "theme=dark\n__Host-mlk_session=fixture; Path=/", "theme=dark, __Host-mlk_session=fixture; Path=/"]) {
  test(`stage1-gate: offline Next header oracle rejects session cookie variant ${cookie.indexOf("__Host-")}`, () => {
    for (const kind of ["html", "rsc"] as const satisfies readonly GateResponseKind[]) {
      expect(gateHeaderProblems(kind, [...headers("private, no-store"), { name: "Set-Cookie", value: cookie }])).toEqual(["session Set-Cookie on Next response"]);
    }
  });
}

test("stage1-gate: offline response classes reflect actual Content-Type and observed prefetch headers", () => {
  expect(gateResponseKind("/o/fixture/team", [{ name: "Content-Type", value: "text/x-component; charset=utf-8" }])).toBe("rsc");
  expect(gateResponseKind("/o/fixture/team", [{ name: "content-type", value: "text/html; charset=utf-8" }])).toBe("html");
  expect(gateResponseKind("/api/session", [{ name: "content-type", value: "application/json" }])).toBe("api");
  expect(gateResponseKind("/_next/static/chunk.js", [{ name: "content-type", value: "application/javascript" }])).toBeNull();
  expect(gateIsPrefetch([{ name: "Next-Router-Prefetch", value: "1" }])).toBe(true);
  expect(gateIsPrefetch([{ name: "Sec-Purpose", value: "prefetch;prerender" }])).toBe(true);
  expect(gateIsPrefetch([{ name: "Purpose", value: "prefetch" }])).toBe(true);
  expect(gateIsPrefetch([])).toBe(false);
});

test("stage1-gate: offline all Next 3xx reject session cookies even without a representation type", () => {
  for (const status of [300, 301, 302, 303, 304, 307, 308]) {
    expect(gateRedirectProblems(status, [{ name: "Set-Cookie", value: "__Host-mlk_session=synthetic; Secure" }], false, "").headerProblems)
      .toEqual(expect.arrayContaining(["session Set-Cookie on Next response"]));
  }
  expect(gateRedirectProblems(307, [], true, "")).toEqual({ headerProblems: [], bodyProblems: [] });
});

test("stage1-gate: offline empty-body restriction identifies only same-path RSC hash normalization", () => {
  const url = "https://app.metrilark.localhost/o/fixture/team?tab=members&_rsc=old";
  const headers = [{ name: "rsc", value: "1" }];
  const normalization = (location: string, status = 307, requestHeaders = headers) =>
    gateIsRscNormalization(url, status, [{ name: "location", value: location }], requestHeaders);
  expect(normalization("/o/fixture/team?tab=members&_rsc=new")).toBe(true);
  for (const location of ["/o/fixture/settings?tab=members&_rsc=new", "/o/fixture/team?tab=other&_rsc=new", "/o/fixture/team?tab=members",
    "https://foreign.test/o/fixture/team?tab=members&_rsc=new", "http://[invalid"]) expect(normalization(location)).toBe(false);
  expect(normalization("/o/fixture/team?tab=members&_rsc=new", 302)).toBe(false);
  expect(normalization("/o/fixture/team?tab=members&_rsc=new", 307, [])).toBe(false);
});

test("stage1-gate: offline normalization matches installed Next raw query and empty cache-busting hash", () => {
  const headers = [{ name: "RSC", value: "1" }];
  const original = "https://app.metrilark.localhost/account?a=1&a=2&blank=&name=a%20b&_rsc=old";
  const check = (location: string, sent = headers) => gateIsRscNormalization(original, 307, [{ name: "location", value: location }], sent);
  const good = "/account?a=1&a=2&blank=&name=a%20b&_rsc";
  expect(check(good)).toBe(true);
  expect(check(good + "=")).toBe(true);
  expect(gateIsRscNormalization("https://app.metrilark.localhost/account", 307, [{ name: "location", value: "/account?_rsc" }], headers)).toBe(true);
  for (const location of [good.replace("a=1&a=2", "a=2&a=1"), good.replace("name=a%20b", "name=a+b"),
    good.replace("blank=&", ""), good + "&_rsc=other", good + "#fragment", good + "=old"]) expect(check(location)).toBe(false);
  expect(check(good, [...headers, { name: "rsc", value: "1" }])).toBe(false);
});

test("stage1-gate: offline Next redirect cache exception requires exact normalization and empty observed body", () => {
  expect(gateRedirectProblems(307, [], true, "").headerProblems).toEqual([]);
  for (const [normalization, body] of [[false, ""], [true, "nonempty"], [true, undefined]] as const) {
    expect(gateRedirectProblems(307, [], normalization, body).headerProblems).toEqual(["missing no-store", "missing private"]);
  }
  for (const cache of ["public", "private, no-store, s-maxage=30"]) {
    expect(gateRedirectProblems(307, headers(cache), true, "").headerProblems.length).toBeGreaterThan(0);
  }
});
