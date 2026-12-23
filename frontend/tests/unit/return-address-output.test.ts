import { describe, expect, it } from "vitest";

import { loginPathFor, returnPathFromSearch, returnUrlWithin, safeReturnPath } from "@/lib/session/return-address";

/**
 * QA D-10, round 2: the URL parser removes dot segments, so `/.//host` turns
 * into `//host` AFTER the input checks. The helper proves its OUTPUT: one
 * leading slash, the same origin, and a second pass changes nothing.
 */

const ORIGIN = "https://app.example";

/** Inputs whose normalised form is a protocol-relative address: they must be refused. */
const DOT_SEGMENT_ATTACKS = [
  "/.//evil.example",
  "/..//evil.example",
  "/././/evil.example",
  "/%2e//evil.example",
  "/%2e%2e//evil.example",
  "/a/..//evil.example",
  "/a/../..//evil.example",
] as const;

/** Look similar but stay on the site (an encoded slash or a `;` is no separator): safe whatever comes back. */
const LOOK_ALIKES = ["/.%2F/evil.example", "/%2e/%2fevil.example", "/;//evil.example"] as const;

const BASE_HOSTILE = [
  "//evil.example",
  "/\\evil.example",
  "/%5Cevil.example",
  "https://evil.example/path",
  "/path\twith-tab",
  "/path\nwith-newline",
  "/.\t/\t/evil.example",
  "/%2e%09/%09/evil.example",
  "/bad%escape",
  "",
] as const;

const HOSTILE_TABLE: readonly string[] = [...DOT_SEGMENT_ATTACKS, ...LOOK_ALIKES, ...BASE_HOSTILE];

const isSafeOutput = (out: string): boolean =>
  out.startsWith("/") && !out.startsWith("//") && new URL(out, ORIGIN).origin === ORIGIN;

const FRAGMENTS = ["/", "//", "\\", ".", "..", "%2e", "%2f", "%5c", "@", "evil.example", ":", "?", "#", "\t", " "] as const;

function combinations(): readonly string[] {
  const result: string[] = [];
  const grow = (prefix: string, depth: number): void => {
    result.push(prefix);
    if (depth === 0) return;
    for (const fragment of FRAGMENTS) grow(prefix + fragment, depth - 1);
  };
  grow("/", 3);
  // Longer strings from a fixed linear congruential sequence: the same every run.
  let seed = 20_261_219;
  const next = (): number => {
    seed = (seed * 1_664_525 + 1_013_904_223) % 4_294_967_296;
    return seed;
  };
  for (let index = 0; index < 600; index += 1) {
    let candidate = index % 3 === 0 ? "/" : "";
    const length = 4 + (next() % 5);
    for (let part = 0; part < length; part += 1) candidate += FRAGMENTS[next() % FRAGMENTS.length] ?? "";
    result.push(candidate);
  }
  return result;
}

describe("safeReturnPath: dot segments", () => {
  it.each(DOT_SEGMENT_ATTACKS)("falls back to the default page for %j", (value) => {
    expect(safeReturnPath(value)).toBe("/");
  });

  it("the old exploit as a login address: nothing foreign comes back", () => {
    expect(returnPathFromSearch("?next=%2F.%2F%2Fevil.example")).toBe("/");
    expect(loginPathFor("/.//evil.example")).toBe("/login");
  });

  it.each(LOOK_ALIKES)("%j stays on the site whatever is returned", (value) => {
    expect(isSafeOutput(safeReturnPath(value))).toBe(true);
  });

  it("a query that merely looks like an address is a query: kept, same origin", () => {
    const out = safeReturnPath("/?//evil.example");
    expect(out).toBe("/?//evil.example");
    expect(new URL(out, ORIGIN).origin).toBe(ORIGIN);
  });

  it("an ordinary path with dot segments that stays inside the site is kept, normalised", () => {
    expect(safeReturnPath("/o/org_1/./team")).toBe("/o/org_1/team");
    expect(safeReturnPath("/o/org_1/x/../team?a=1")).toBe("/o/org_1/team?a=1");
  });

  it("the confirm-email-change page is a signed-out page", () => {
    expect(safeReturnPath("/confirm-email-change")).toBe("/");
  });
});

describe("safeReturnPath: whatever comes out is a same-origin path", () => {
  const generated = combinations();

  it("covers the table and a few thousand generated combinations", () => {
    expect(HOSTILE_TABLE.length).toBeGreaterThanOrEqual(20);
    expect(generated.length).toBeGreaterThan(3_000);
  });

  it("holds for every string of the hostile table", () => {
    for (const value of HOSTILE_TABLE) expect(isSafeOutput(safeReturnPath(value)), value).toBe(true);
  });

  it("holds for every generated combination, and the output is stable", () => {
    for (const value of generated) {
      const out = safeReturnPath(value);
      expect(isSafeOutput(out), JSON.stringify(value)).toBe(true);
      expect(safeReturnPath(out), JSON.stringify(value)).toBe(out);
    }
  });
});

describe("returnUrlWithin: the sink's own check", () => {
  it("keeps a path of the origin", () => {
    expect(returnUrlWithin("/o/org_1/team?a=1", ORIGIN)).toBe(`${ORIGIN}/o/org_1/team?a=1`);
  });

  it.each(["//evil.example", "/\\evil.example", "https://evil.example/", "\\\\evil.example", "http://[bad"])("goes to the default page for %j", (value) => {
    expect(returnUrlWithin(value, ORIGIN)).toBe(`${ORIGIN}/`);
  });

  it("never leaves the origin, even for an address that the helper would already have refused", () => {
    expect(new URL(returnUrlWithin("/.//evil.example", ORIGIN)).origin).toBe(ORIGIN);
  });
});
