import { describe, expect, it, vi } from "vitest";

import { configuredIngestOrigin, MOCK_INGEST_ORIGIN, ingestOriginFrom } from "@/lib/integration/ingest-origin";

describe("ingestOriginFrom", () => {
  it.each([
    "https://ingest.metrilark.com",
    "https://ingest.metrilark.localhost",
    "https://ingest.example.co.uk:8443",
    "https://xn--80ak6aa92e.com:1",
    "https://ingest.example.com:65535",
  ])("takes %s as it is", (value) => {
    expect(ingestOriginFrom({ METRILARK_INGEST_ORIGIN: value })).toBe(value);
  });

  it.each([
    ["plain http", "http://ingest.metrilark.com"],
    ["a trailing slash", "https://ingest.metrilark.com/"],
    ["a path", "https://ingest.metrilark.com/v1/events"],
    ["a query", "https://ingest.metrilark.com?x=1"],
    ["a fragment", "https://ingest.metrilark.com#x"],
    ["user info", "https://user@ingest.metrilark.com"],
    ["upper case", "https://Ingest.metrilark.com"],
    ["a single label", "https://localhost"],
    ["port 0", "https://ingest.metrilark.com:0"],
    ["a port above 65535", "https://ingest.metrilark.com:65536"],
    ["a port with a leading zero", "https://ingest.metrilark.com:0443"],
    ["an empty port", "https://ingest.metrilark.com:"],
    ["leading space", " https://ingest.metrilark.com"],
    ["a quote that would break an attribute", 'https://ingest.metrilark.com"'],
    ["a newline", "https://ingest.metrilark.com\n"],
  ])("refuses an origin with %s", (_name, value) => {
    expect(() => ingestOriginFrom({ METRILARK_INGEST_ORIGIN: value })).toThrow(/METRILARK_INGEST_ORIGIN/);
  });

  it("refuses to start without the variable outside the mock build", () => {
    expect(() => ingestOriginFrom({})).toThrow(/METRILARK_INGEST_ORIGIN is not set/);
    expect(() => ingestOriginFrom({ METRILARK_INGEST_ORIGIN: "" })).toThrow(/METRILARK_INGEST_ORIGIN is not set/);
    expect(() => ingestOriginFrom({ METRILARK_MOCK_API: "0" })).toThrow(/METRILARK_INGEST_ORIGIN is not set/);
  });

  it("falls back to the local ingest host only in the mock build", () => {
    expect(ingestOriginFrom({ METRILARK_MOCK_API: "1" })).toBe(MOCK_INGEST_ORIGIN);
    expect(MOCK_INGEST_ORIGIN).toBe("https://ingest.metrilark.localhost");
  });

  it("prefers an explicit origin in the mock build too, and still checks it", () => {
    expect(ingestOriginFrom({ METRILARK_MOCK_API: "1", METRILARK_INGEST_ORIGIN: "https://ingest.example.com" })).toBe("https://ingest.example.com");
    expect(() => ingestOriginFrom({ METRILARK_MOCK_API: "1", METRILARK_INGEST_ORIGIN: "http://ingest.example.com" })).toThrow(/METRILARK_INGEST_ORIGIN/);
  });
});

describe("configuredIngestOrigin (4-03 S7)", () => {
  it("returns the checked origin", () => {
    const report = vi.fn();
    expect(configuredIngestOrigin({ METRILARK_INGEST_ORIGIN: "https://ingest.example.com" }, report)).toBe("https://ingest.example.com");
    expect(report).not.toHaveBeenCalled();
  });

  it.each([
    ["missing", {}],
    ["invalid", { METRILARK_INGEST_ORIGIN: "http://ingest.example.com" }],
  ])("is null and reports why when the variable is %s, so only the instruction is unavailable", (_name, env) => {
    const report = vi.fn();
    expect(configuredIngestOrigin(env, report)).toBeNull();
    expect(report).toHaveBeenCalledOnce();
    expect(String(report.mock.calls[0]?.[0])).toMatch(/METRILARK_INGEST_ORIGIN/);
  });

  it("falls back to the local ingest host in the mock build", () => {
    expect(configuredIngestOrigin({ METRILARK_MOCK_API: "1" }, vi.fn())).toBe(MOCK_INGEST_ORIGIN);
  });
});
