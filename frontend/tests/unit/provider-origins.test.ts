import { describe, expect, it, vi } from "vitest";

import { configuredProviderOrigins, MOCK_PROVIDER_ORIGIN, providerOriginsFrom } from "@/lib/billing/provider-origins";

const VARIABLE = "METRILARK_BILLING_PROVIDER_ORIGINS";

describe("providerOriginsFrom (4-05 R2, S-17)", () => {
  it("takes a list of https origins and drops repeats", () => {
    expect(providerOriginsFrom({ [VARIABLE]: "https://pay.example.com,https://fake-provider.stand.localhost:8443,https://pay.example.com" }))
      .toEqual(["https://pay.example.com", "https://fake-provider.stand.localhost:8443"]);
  });

  it.each([
    ["plain http", "http://pay.example.com"],
    ["a path", "https://pay.example.com/checkout"],
    ["a trailing slash", "https://pay.example.com/"],
    ["user info", "https://user@pay.example.com"],
    ["upper case", "https://Pay.example.com"],
    ["a space after the comma", "https://pay.example.com, https://other.example.com"],
    ["an empty entry", "https://pay.example.com,"],
    ["a wildcard", "https://*.example.com"],
    ["a port above 65535", "https://pay.example.com:65536"],
  ])("refuses a list with %s, without echoing the value", (_name, value) => {
    expect(() => providerOriginsFrom({ [VARIABLE]: value })).toThrow(new RegExp(`${VARIABLE} is invalid`));
    try {
      providerOriginsFrom({ [VARIABLE]: value });
    } catch (error) {
      expect(String(error)).not.toContain(value);
    }
  });

  it("refuses to start without the variable outside the mock build", () => {
    expect(() => providerOriginsFrom({})).toThrow(new RegExp(`${VARIABLE} is not set`));
    expect(() => providerOriginsFrom({ [VARIABLE]: "", METRILARK_MOCK_API: "0" })).toThrow(new RegExp(`${VARIABLE} is not set`));
  });

  it("falls back to the fake provider of checkout.json only in the mock build", () => {
    expect(providerOriginsFrom({ METRILARK_MOCK_API: "1" })).toEqual([MOCK_PROVIDER_ORIGIN]);
    expect(MOCK_PROVIDER_ORIGIN).toBe("https://fake-provider.metrilark.localhost");
    expect(() => providerOriginsFrom({ METRILARK_MOCK_API: "1", [VARIABLE]: "http://pay.example.com" })).toThrow(new RegExp(VARIABLE));
  });
});

describe("configuredProviderOrigins", () => {
  it.each([
    ["missing", {}],
    ["invalid", { [VARIABLE]: "http://pay.example.com" }],
  ])("is null and reports why when the variable is %s, so only checkout is unavailable", (_name, env) => {
    const report = vi.fn();
    expect(configuredProviderOrigins(env, report)).toBeNull();
    expect(report).toHaveBeenCalledOnce();
    expect(String(report.mock.calls[0]?.[0])).toMatch(new RegExp(VARIABLE));
  });

  it("returns the checked list", () => {
    const report = vi.fn();
    expect(configuredProviderOrigins({ [VARIABLE]: "https://pay.example.com" }, report)).toEqual(["https://pay.example.com"]);
    expect(report).not.toHaveBeenCalled();
  });
});
