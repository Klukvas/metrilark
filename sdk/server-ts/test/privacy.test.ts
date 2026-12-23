import { fingerprintObject } from "../src/fingerprint.js";
import { describe, expect, it } from "vitest";
import { cleanProperties, cleanReferrer, cleanUrl, cleanForWire, pii } from "../src/privacy.js";
import { prepareEvent } from "../src/validation.js";
import type { EventInput, Property } from "../src/types.js";
import { fixture } from "./helpers.js";

type UrlVector = {
  id: string;
  input: { url: string };
  expected: { stored?: unknown; canonical?: string; error_code?: string };
};
for (const name of ["url", "url_segments", "url_query"])
  describe(`privacy/${name} immutable stage-one vectors`, () => {
    for (const vector of fixture<{ cases: UrlVector[] }>(`privacy/${name}.json`).cases)
      it(vector.id, () => {
        if (vector.expected.error_code) expect(() => cleanUrl(vector.input.url)).toThrow();
        else {
          const actual = cleanUrl(vector.input.url);
          expect(actual).toEqual(vector.expected.stored);
          const params = new URLSearchParams(
            Object.entries(actual).filter(
              ([key, value]) => key !== "host" && key !== "path" && value !== null,
            ) as [string, string][],
          );
          const canonical = `${actual.host === null ? "" : `https://${actual.host}`}${actual.path}${params.size ? `?${params}` : ""}`;
          expect(cleanUrl(canonical)).toEqual(actual);
          if (vector.expected.canonical)
            expect(cleanUrl(vector.expected.canonical)).toEqual(vector.expected.stored);
        }
      });
  });
for (const name of ["pii_keys", "pii_values"])
  describe(`privacy/${name} immutable vectors`, () => {
    const vectors = fixture<{
      cases: {
        id: string;
        input: { properties: Record<string, Property> };
        expected: { properties: unknown };
      }[];
    }>(`privacy/${name}.json`);
    for (const vector of vectors.cases)
      it(vector.id, () =>
        expect(cleanProperties(vector.input.properties)).toEqual(vector.expected.properties),
      );
  });
describe("privacy/referrer stage one", () => {
  const vectors = fixture<{
    cases: { id: string; input: { referrer: string }; expected: { stage1: string | null } }[];
  }>("privacy/referrer.json");
  for (const vector of vectors.cases)
    it(vector.id, () => expect(cleanReferrer(vector.input.referrer)).toBe(vector.expected.stage1));
});
describe("privacy/properties object validation", () => {
  const vectors = fixture<{
    cases: {
      id: string;
      input: { event?: EventInput; raw_event?: string };
      expected: { result: string };
    }[];
  }>("privacy/properties.json");
  for (const vector of vectors.cases.filter((value) => value.input.event))
    it(vector.id, () => {
      const validate = () => prepareEvent(vector.input.event as EventInput, Date.now());
      if (vector.expected.result === "accepted") expect(validate).not.toThrow();
      else expect(validate).toThrow();
    });
});
it("rejects explicit nulls rather than generating replacements for invalid runtime input", () => {
  for (const field of ["event_id", "occurred_at"])
    expect(() => prepareEvent({ name: "test", [field]: null }, Date.now())).toThrow();
});

it("normalizes parsed android-app referrers without changing package case and remains idempotent", () => {
  for (const referrer of ["ANDROID-APP://com.Example/path", " android-app://com.Example/path "]) {
    expect(cleanReferrer(referrer)).toBe("com.Example");
    const cleaned = cleanForWire({ name: "pageview", referrer });
    expect(cleaned.referrer).toBe("android-app://com.Example/");
    expect(cleanForWire(cleaned)).toEqual(cleaned);
  }
});

it.each([2, 3])(
  "HTTP referrer with %s www labels stays idempotent while canonical host strips exactly once",
  (count) => {
    const original = {
      name: "pageview",
      occurred_at: "2026-11-11T10:00:00Z",
      referrer: `http://user:pass@${"www.".repeat(count)}Example.com:8080/private?secret=value#fragment`,
    };
    const cleaned = cleanForWire(original);
    expect(cleaned.referrer).toBe(`https://${"www.".repeat(count)}example.com/`);
    expect(cleanReferrer(cleaned.referrer)).toBe(`${"www.".repeat(count - 1)}example.com`);
    expect(cleanForWire(cleaned)).toEqual(cleaned);
    expect(fingerprintObject(cleaned as typeof original, "environment", "trusted_server")).toEqual(
      fingerprintObject(original, "environment", "trusted_server"),
    );
  },
);
it.each([2, 3])(
  "URL and referrer remove all %s trailing hostname dots before wire/fingerprint reuse",
  (count) => {
    const original = {
      name: "pageview",
      occurred_at: "2026-11-11T10:00:00Z",
      url: `https://Example.com${".".repeat(count)}/path`,
      referrer: `https://www.Example.com${".".repeat(count)}/private`,
    };
    expect(cleanUrl(original.url).host).toBe("example.com");
    expect(cleanReferrer(original.referrer)).toBe("example.com");
    const cleaned = cleanForWire(original);
    expect(cleaned.url).toBe("https://example.com/path");
    expect(cleaned.referrer).toBe("https://www.example.com/");
    expect(cleanForWire(cleaned)).toEqual(cleaned);
    expect(fingerprintObject(cleaned as typeof original, "environment", "trusted_server")).toEqual(
      fingerprintObject(original, "environment", "trusted_server"),
    );
  },
);

it.each(["http://./", "https://.../a"])(
  "uses null for empty normalized URL host through wire cleaning: %s",
  (url) => {
    const original = { name: "pageview", occurred_at: "2026-11-11T10:00:00Z", url };
    expect(cleanUrl(url).host).toBeNull();
    const cleaned = cleanForWire(original);
    expect(cleaned.url).toBe(new URL(url).pathname);
    expect(cleanForWire(cleaned)).toEqual(cleaned);
    expect(fingerprintObject(cleaned as typeof original, "environment", "trusted_server")).toEqual(
      fingerprintObject(original, "environment", "trusted_server"),
    );
  },
);

describe("PII checks stay linear on hostile input", () => {
  // Wall-clock budgets alone flaked on a loaded machine (33 ms against 20 ms right
  // after a Rust build), so linearity is checked as growth: four times the input
  // must cost well under sixteen times the time. The ceilings only catch
  // catastrophic backtracking, which costs seconds, not tens of milliseconds.
  const RUNS = 7;
  const MAX_GROWTH_FOR_4X_INPUT = 8;
  const CEILING_2_KB_MS = 50;
  const CEILING_16_KB_MS = 250;

  function elapsedMs(run: () => unknown): number {
    const started = performance.now();
    run();
    return performance.now() - started;
  }

  /** Fastest of several runs, so one scheduler hiccup does not fail the test. */
  function fastestMs(run: () => unknown): number {
    return Math.min(...Array.from({ length: RUNS }, () => elapsedMs(run)));
  }

  /** Small and large runs alternate, so a slow spell hits both sides of the ratio. */
  function growth(check: (value: string) => unknown, small: string, large: string): number {
    const rounds = Array.from({ length: RUNS }, () => ({
      small: elapsedMs(() => check(small)),
      large: elapsedMs(() => check(large)),
    }));
    const smallMs = Math.min(...rounds.map((round) => round.small));
    const largeMs = Math.min(...rounds.map((round) => round.large));
    return largeMs / Math.max(smallMs, 0.01);
  }

  // A run of one-digit groups is the worst case for the card window search.
  const segment = Array.from({ length: 1024 }, () => "1").join("-");

  it("a 2047-byte digit run is checked well within the ceiling", () => {
    expect(Buffer.byteLength(segment)).toBe(2047);
    expect(fastestMs(() => pii(segment))).toBeLessThan(CEILING_2_KB_MS);
  });

  it("a 2048-byte URL of such groups is cleaned well within the ceiling", () => {
    const url = `/${segment}`;
    expect(Buffer.byteLength(url)).toBe(2048);
    expect(fastestMs(() => cleanUrl(url))).toBeLessThan(CEILING_2_KB_MS);
  });

  // A raw url may now be as long as the whole event (16 KiB) before stage one.
  const asUrl = (value: string): string => (value.startsWith("http") ? value : `/${value}`);
  it.each<[string, (bytes: number) => string]>([
    ["digit groups", (bytes) => Array.from({ length: bytes / 2 }, () => "1").join("-")],
    ["no @ for the email rule", (bytes) => "a".repeat(bytes)],
    ["many @ for the email rule", (bytes) => "a@".repeat(bytes / 2)],
    ["eyJ for the JWT rule", (bytes) => "eyJ".repeat(Math.floor(bytes / 3))],
    ["spaces before the end", (bytes) => `${"a ".repeat(bytes / 2)}a`],
    ["dots in the host", (bytes) => `https://${"a.".repeat(100)}example/${"x/".repeat(bytes / 2)}`],
  ])("%s: 16 KB stays under the ceiling and 64 KB grows linearly", (_name, make) => {
    const value = make(16_000);
    const larger = make(64_000);
    expect(fastestMs(() => pii(value))).toBeLessThan(CEILING_16_KB_MS);
    expect(fastestMs(() => cleanUrl(asUrl(value)))).toBeLessThan(CEILING_16_KB_MS);
    expect(growth(pii, value, larger)).toBeLessThan(MAX_GROWTH_FOR_4X_INPUT);
    expect(growth((v) => cleanUrl(asUrl(v)), value, larger)).toBeLessThan(MAX_GROWTH_FOR_4X_INPUT);
  });

  it("still finds a card number inside a long digit run", () => {
    // Letters around the run keep the phone rule out, so only the card rule can match.
    expect(pii(`id ${segment}-4111-1111-1111-1111 paid`)).toBe(true);
    expect(pii(`id ${segment} paid`)).toBe(false);
    expect(pii("order 4111 1111 1111 1111 paid")).toBe(true);
    expect(pii("order 4111 1111 1111 1112 paid")).toBe(false);
  });
});
