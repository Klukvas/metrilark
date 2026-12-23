// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from "vitest";

import { diagnosticUrl, openDiagnosticSite } from "@/lib/integration/diagnostic-link";

import { productionBrowserToken, stagingBrowserToken } from "../../fixtures/dto/diagnostic-token";

afterEach(() => { document.body.innerHTML = ""; });

const TOKEN = productionBrowserToken.token;

describe("diagnosticUrl", () => {
  it("puts the token in the fragment of the domain's root over https", () => {
    expect(diagnosticUrl("example.com", TOKEN)).toBe(`https://example.com/#mlk_diag=${TOKEN}`);
    expect(diagnosticUrl("xn--80ak6aa92e.com", stagingBrowserToken.token)).toBe(`https://xn--80ak6aa92e.com/#mlk_diag=${stagingBrowserToken.token}`);
  });

  it.each([
    // eslint-disable-next-line no-script-url -- test data: a script URL must never become a link.
    ["a script URL", "javascript:alert(1)"],
    ["a scheme", "https://example.com"],
    ["a port", "example.com:8443"],
    ["a path", "example.com/landing"],
    ["a fragment of its own", "example.com#x"],
    ["user info", "user@example.com"],
    ["leading space", " example.com"],
    ["trailing space", "example.com "],
    ["upper case (not a stored Hostname)", "Example.com"],
    ["a single label", "localhost"],
    ["a trailing dot", "example.com."],
    ["a label starting with a hyphen", "-shop.example.com"],
    ["an empty value", ""],
    ["more than 253 characters", `${"a".repeat(63)}.${"b".repeat(63)}.${"c".repeat(63)}.${"d".repeat(63)}.com`],
  ])("is null for a domain with %s", (_name, domain) => {
    expect(diagnosticUrl(domain, TOKEN)).toBeNull();
  });

  it.each([
    ["a public id instead of a token", "mlk_prod_pk_00000000000000000000000000tsp03gg"],
    ["upper case", TOKEN.toUpperCase()],
    ["a character outside the alphabet", `${TOKEN.slice(0, -1)}u`],
    ["an extra fragment", `${TOKEN}&next=https://evil.example`],
    ["an empty value", ""],
  ])("is null for a token with %s", (_name, token) => {
    expect(diagnosticUrl("example.com", token)).toBeNull();
  });
});

describe("openDiagnosticSite", () => {
  it("opens the link in a new tab without opener or referrer and leaves the DOM alone", () => {
    const url = diagnosticUrl("example.com", TOKEN);
    if (url === null) throw new Error("A valid domain and token build a link");
    const open = vi.spyOn(window, "open").mockReturnValue(null);
    const before = document.documentElement.outerHTML;
    openDiagnosticSite(url);
    expect(open).toHaveBeenCalledExactlyOnceWith(`https://example.com/#mlk_diag=${TOKEN}`, "_blank", "noopener,noreferrer");
    expect(document.documentElement.outerHTML).toBe(before);
    expect(document.documentElement.outerHTML).not.toContain(TOKEN);
  });
});
