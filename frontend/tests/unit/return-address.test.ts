import { describe, expect, it } from "vitest";

import {
  loginPathFor,
  returnPathFromSearch,
  safeReturnPath,
} from "@/lib/session/return-address";

/** QA D-10: the page the user was on comes back after sign-in, and nothing else does. */

const HOSTILE = [
  "//evil.example",
  "///evil.example",
  "/\\evil.example",
  "\\\\evil.example",
  "/%5Cevil.example",
  "/%5cevil.example",
  "/%2F/evil.example",
  "/%252F%252Fevil.example",
  "%2F%2Fevil.example",
  "https://evil.example/path",
  "http://evil.example",
  `${"java"}script:alert(1)`,
  `${"JaVa"}ScRiPt:alert(1)`,
  "data:text/html,<script>alert(1)</script>",
  "evil.example/path",
  "o/org/audit",
  "/path\nwith-newline",
  "/path\twith-tab",
  "/path%0d%0aSet-Cookie:x=1",
  "/bad%escape",
  " /leading-space",
  `/${"a".repeat(3000)}`,
  "",
] as const;

describe("safeReturnPath", () => {
  it.each(HOSTILE)("falls back to the default page for %j", (value) => {
    expect(safeReturnPath(value)).toBe("/");
  });

  it("falls back for a missing value", () => {
    expect(safeReturnPath(null)).toBe("/");
    expect(safeReturnPath(undefined)).toBe("/");
  });

  it("keeps a same-origin path with its query", () => {
    expect(
      safeReturnPath("/o/org_1/settings/audit?from=2026-11-01&to=2026-11-30"),
    ).toBe("/o/org_1/settings/audit?from=2026-11-01&to=2026-11-30");
  });

  it("drops a fragment: the server never sees it and it may hold a token", () => {
    expect(safeReturnPath("/o/org_1/team#t=secret")).toBe("/o/org_1/team");
  });

  it.each([
    "/login",
    "/login?next=%2Fo",
    "/register",
    "/recovery",
    "/recover",
    "/invite",
    "/confirm-email",
  ])("never returns to the signed-out page %s", (value) => {
    expect(safeReturnPath(value)).toBe("/");
  });
});

describe("loginPathFor", () => {
  it("carries the current path and query, encoded", () => {
    const login = loginPathFor("/o/org_1/settings/audit?from=2026-11-01");
    expect(login).toBe(
      "/login?next=%2Fo%2Forg_1%2Fsettings%2Faudit%3Ffrom%3D2026-11-01",
    );
    expect(returnPathFromSearch(login.slice(login.indexOf("?")))).toBe(
      "/o/org_1/settings/audit?from=2026-11-01",
    );
  });

  it("is a bare /login when there is nothing safe to return to", () => {
    expect(loginPathFor(undefined)).toBe("/login");
    expect(loginPathFor("/")).toBe("/login");
    expect(loginPathFor("//evil.example")).toBe("/login");
    expect(loginPathFor("/login")).toBe("/login");
  });
});

describe("returnPathFromSearch", () => {
  it("reads the safe value", () => {
    expect(returnPathFromSearch("?next=%2Fo%2Forg_1%2Fprojects")).toBe(
      "/o/org_1/projects",
    );
  });

  it.each([
    "?next=%2F%2Fevil.example",
    "?next=https%3A%2F%2Fevil.example",
    "?next=%2F%5Cevil.example",
    "?next=javascript%3Aalert(1)",
    "?other=%2Fo",
    "",
  ])("falls back for %j", (search) => {
    expect(returnPathFromSearch(search)).toBe("/");
  });
});
