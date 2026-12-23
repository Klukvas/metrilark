import { cleanForWire, fingerprintObject } from "../src/fingerprint.js";
import { cleanReferrer } from "../src/privacy.js";
import { inspect } from "node:util";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { Metrilark } from "../src/client.js";
import { LIMITS, NON_RETRY_STATUSES } from "../src/limits.js";
import type { Notice, Transport, WireRequest, WireResponse } from "../src/types.js";
import {
  DIAGNOSTIC,
  KEY,
  backendKey,
  accepted,
  acceptTransport,
  fakeClock,
  response,
  fixture,
} from "./helpers.js";
const url = "https://ingest.example/v1/events";
const make = (extra: Partial<ConstructorParameters<typeof Metrilark>[0]> = {}) =>
  new Metrilark({
    backendKey: KEY,
    endpoint: url,
    transport: acceptTransport,
    clock: fakeClock,
    random: () => 0.5,
    ...extra,
  });
beforeEach(() => {
  vi.useFakeTimers({ toFake: ["Date", "setTimeout", "clearTimeout", "performance"] });
  vi.setSystemTime(new Date("2026-11-14T10:00:00Z"));
});
afterEach(() => vi.useRealTimers());
describe("delivery", () => {
  it("validates a whole send array before changing an existing queue and keeps retry IDs stable", async () => {
    const requests: WireRequest[] = [];
    const client = make({
      transport: async (request) => {
        requests.push(request);
        return requests.length === 1 ? response(503) : accepted(request);
      },
    });
    const existing = client.track({ name: "existing" });
    const valid = { name: "new" };
    await expect(client.send([valid, { name: "invalid name" }])).rejects.toThrow("Invalid events");
    expect(client.pending).toBe(1);
    expect(requests).toHaveLength(0);
    const pending = client.send([valid]);
    await vi.advanceTimersByTimeAsync(500);
    const report = await pending;
    expect(requests).toHaveLength(2);
    expect(requests[0]?.body).toBe(requests[1]?.body);
    const ids = report.batches[0]?.response?.results.map((result) => result.event_id) ?? [];
    expect(ids).toHaveLength(2);
    expect(ids[0]).toBe(existing);
    expect(ids[1]).toMatch(/^[0-9a-f]{8}-[0-9a-f]{4}-7[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/);
    expect(new Set(ids).size).toBe(2);
    expect(client.pending).toBe(0);
  });
  it("delivers six Unicode query values using minimal transport escaping without rejection", async () => {
    const keys = ["utm_source", "utm_medium", "utm_campaign", "utm_term", "utm_content", "ref"];
    const url = `https://example.com/a?${keys.map((key) => `${key}=${"я".repeat(60)}`).join("&")}`;
    expect(Buffer.byteLength(url)).toBe(807);
    const original = { name: "pageview", occurred_at: "2026-11-11T10:00:00Z", url };
    const cleaned = cleanForWire(original);
    expect(Buffer.byteLength(cleaned.url ?? "")).toBe(807);
    expect(cleaned.url).toBe(url);
    expect(fingerprintObject({ ...original, ...cleaned }, "environment", "trusted_server")).toEqual(
      fingerprintObject(original, "environment", "trusted_server"),
    );
    const requests: WireRequest[] = [];
    const notices: Notice[] = [];
    const client = make({
      onNotice: (notice) => notices.push(notice),
      transport: async (request) => {
        requests.push(request);
        return accepted(request);
      },
    });
    client.track(original);
    await client.send(original);
    expect(
      JSON.parse(requests[0]?.body ?? "").events.map((event: { url: string }) => event.url),
    ).toEqual([url, url]);
    expect(notices).toEqual([]);
  });
  it("retries fresh B when A expires during a transient 503 in the same flush", async () => {
    const requests: WireRequest[] = [];
    const notices: Notice[] = [];
    let elapsed = 0;
    const origin = Date.now();
    const client = make({
      retryBudgetMs: 1000,
      clock: {
        wall: () => origin + elapsed,
        monotonic: () => elapsed,
        sleep: async (ms) => {
          elapsed += ms;
        },
      },
      onNotice: (notice) => notices.push(notice),
      transport: async (request) => {
        requests.push(request);
        if (requests.length === 1) {
          elapsed += 100;
          return response(503);
        }
        return accepted(request);
      },
    });
    const older = client.track({ name: "older_A" });
    elapsed = 900;
    const fresh = client.track({ name: "fresh_B" });
    const report = await client.flush();
    expect(
      JSON.parse(requests[0]?.body ?? "").events.map(
        (event: { event_id: string }) => event.event_id,
      ),
    ).toEqual([older, fresh]);
    expect(requests).toHaveLength(2);
    expect(elapsed).toBe(1500);
    expect(JSON.parse(requests[1]?.body ?? "").events).toEqual([
      JSON.parse(requests[0]?.body ?? "").events[1],
    ]);
    expect(report.batches.reduce((total, batch) => total + batch.discarded, 0)).toBe(1);
    expect(
      report.batches
        .flatMap((batch) => batch.response?.results ?? [])
        .map((result) => result.event_id),
    ).toEqual([fresh]);
    expect(notices).toEqual([{ type: "discard", count: 1, reason: "retry_budget_exhausted" }]);
  });
  it.each([
    { status: "rejected", code: ["invalid_payload"] },
    { status: ["accepted"] },
    { status: "rejected", code: 123 },
  ])("does not ACK non-string status/code through send: $status $code", async (invalid) => {
    const requests: WireRequest[] = [];
    const notices: Notice[] = [];
    const client = make({
      onNotice: (notice) => notices.push(notice),
      transport: async (request) => {
        requests.push(request);
        const body = JSON.parse(request.body) as { events: { event_id: string }[] };
        return requests.length === 1
          ? response(202, {
              results: [{ index: 0, event_id: body.events[0]?.event_id, ...invalid }],
            })
          : accepted(request);
      },
    });
    let settled = false;
    const pending = client.send({ name: "purchase" }).then((report) => {
      settled = true;
      return report;
    });
    await vi.advanceTimersByTimeAsync(0);
    expect(settled).toBe(false);
    expect(notices).toEqual([]);
    await vi.advanceTimersByTimeAsync(500);
    const report = await pending;
    expect(requests).toHaveLength(2);
    expect(requests[0]?.body).toBe(requests[1]?.body);
    expect(report.batches[0]?.discarded).toBe(0);
    expect(report.batches[0]?.response?.results[0]?.status).toBe("accepted");
    expect(notices).toEqual([]);
  });
  it("discards only expired A and delivers fresh B from the same flush", async () => {
    const notices: Notice[] = [];
    const requests: WireRequest[] = [];
    const client = make({
      retryBudgetMs: 1000,
      onNotice: (notice) => notices.push(notice),
      transport: async (request) => {
        requests.push(request);
        return accepted(request);
      },
    });
    client.track({ name: "expired_A" });
    await vi.advanceTimersByTimeAsync(1000);
    const fresh = client.track({ name: "fresh_B" });
    const report = await client.flush();
    expect(requests).toHaveLength(1);
    expect(JSON.parse(requests[0]?.body ?? "").events).toMatchObject([
      { name: "fresh_B", event_id: fresh },
    ]);
    expect(report.batches.reduce((total, batch) => total + batch.discarded, 0)).toBe(1);
    expect(
      report.batches
        .flatMap((batch) => batch.response?.results ?? [])
        .map((result) => result.event_id),
    ).toEqual([fresh]);
    expect(notices).toEqual([{ type: "discard", count: 1, reason: "retry_budget_exhausted" }]);
  });
  it("rechecks individual expiry after an earlier batch consumes time", async () => {
    let elapsed = 0;
    const requests: WireRequest[] = [];
    const client = make({
      retryBudgetMs: 1000,
      clock: {
        wall: () => Date.now() + elapsed,
        monotonic: () => elapsed,
        sleep: async (ms) => {
          elapsed += ms;
        },
      },
      transport: async (request) => {
        requests.push(request);
        elapsed = 1000;
        return accepted(request);
      },
    });
    for (let index = 0; index < 101; index += 1) client.track({ name: "older" });
    elapsed = 500;
    const fresh = client.track({ name: "fresh_B" });
    const report = await client.flush();
    expect(requests).toHaveLength(2);
    expect(JSON.parse(requests[0]?.body ?? "").events).toHaveLength(100);
    expect(JSON.parse(requests[1]?.body ?? "").events).toMatchObject([
      { event_id: fresh, name: "fresh_B" },
    ]);
    expect(report.batches.reduce((total, batch) => total + batch.discarded, 0)).toBe(1);
  });
  it.each(["ftp://files.example.com/download", "file:///download", "custom:/download"])(
    "delivers hierarchical context URL %s with only its path",
    async (url) => {
      const requests: WireRequest[] = [];
      const client = make({
        transport: async (request) => {
          requests.push(request);
          return accepted(request);
        },
      });
      const id = client.track({ name: "download", url });
      const report = await client.flush();
      expect(JSON.parse(requests[0]?.body ?? "").events).toMatchObject([
        { event_id: id, url: "/download" },
      ]);
      expect(report.batches[0]?.discarded).toBe(0);
      await client.send({ name: "download", url });
      expect(JSON.parse(requests[1]?.body ?? "").events[0].url).toBe("/download");
    },
  );
  const hierarchicalFixtures = fixture<{
    cases: { id: string; input: { url: string }; expected: { canonical: string } }[];
  }>("privacy/url.json").cases.filter((entry) => ["ftp", "file"].includes(entry.id));
  it.each(hierarchicalFixtures)(
    "delivers normative privacy URL fixture $id through send",
    async (entry) => {
      const requests: WireRequest[] = [];
      const client = make({
        transport: async (request) => {
          requests.push(request);
          return accepted(request);
        },
      });
      await client.send({ name: "download", url: entry.input.url });
      expect(JSON.parse(requests[0]?.body ?? "").events[0].url).toBe(entry.expected.canonical);
    },
  );
  it("keeps opaque event URLs and non-HTTPS remote endpoints rejected", () => {
    const transport = vi.fn(acceptTransport);
    for (const url of [
      "mailto:a@b.com",
      "data:text/plain,private",
      "javascript:alert(1)",
      "about:blank",
      "localhost:3000/download",
      "not a URL",
    ])
      expect(() => make({ transport }).track({ name: "download", url })).toThrow();
    for (const endpoint of [
      "ftp://files.example.com/v1/events",
      "file:///v1/events",
      "http://ingest.example/v1/events",
    ])
      expect(() => make({ endpoint, transport })).toThrow();
    expect(() => make({ endpoint: "http://localhost/v1/events", transport })).not.toThrow();
    expect(transport).not.toHaveBeenCalled();
  });
  it("preserves public name and event_id boundaries from named limits", async () => {
    const client = make();
    await client.send([
      { name: "a".repeat(LIMITS.eventNameLength), event_id: "a".repeat(LIMITS.eventIdMinLength) },
      { name: "a", event_id: "a".repeat(LIMITS.eventIdMaxLength) },
    ]);
    expect(() => client.track({ name: "a".repeat(LIMITS.eventNameLength + 1) })).toThrow();
    expect(() => client.track({ name: "" })).toThrow();
    expect(() => client.track({ name: "valid\n" })).toThrow();
    for (const length of [LIMITS.eventIdMinLength - 1, LIMITS.eventIdMaxLength + 1])
      expect(() => client.track({ name: "download", event_id: "a".repeat(length) })).toThrow();
    for (const length of [
      LIMITS.eventIdMinLength - 1,
      LIMITS.eventIdMinLength,
      LIMITS.eventIdMaxLength,
    ])
      expect(() =>
        client.track({ name: "download", event_id: `${"a".repeat(length)}\n` }),
      ).toThrow();
  });
  it("sends bearer, diagnostic header and node version, snapshots payload immutably and cleans PII", async () => {
    const requests: WireRequest[] = [];
    const client = make({
      diagnosticToken: DIAGNOSTIC,
      transport: async (input) => {
        requests.push(input);
        return accepted(input);
      },
    });
    const properties = { plan: "pro", email: "jane@example.com", contact: "jane@example.com" };
    const eventId = client.track({
      name: "purchase",
      business_key: "order-1",
      properties,
      url: "https://user:pass@example.com/settings?utm_source=mail&secret=x#hash",
    });
    properties.plan = "changed";
    const report = await client.flush();
    const first = requests[0];
    expect(first).toBeDefined();
    expect(first?.headers.Authorization).toBe(`Bearer ${KEY}`);
    expect(first?.headers["X-Metrilark-Diagnostic"]).toBe(DIAGNOSTIC);
    expect(first?.url.searchParams.get("sdk")).toBe("node/0.1.0");
    const body = JSON.parse(first?.body ?? "") as {
      event_id: string;
      properties: unknown;
      url: string;
    };
    expect(body.event_id).toBe(eventId);
    expect(body.properties).toEqual({ plan: "pro", contact: "[redacted]" });
    expect(body.url).toBe("https://example.com/settings?utm_source=mail");
    expect(report.batches[0]?.discarded).toBe(0);
  });
  it("batches 101 events at100 and enforces524288 UTF8 bytes", async () => {
    const bodies: string[] = [];
    const client = make({
      transport: async (input) => {
        bodies.push(input.body);
        return accepted(input);
      },
    });
    await client.send(
      Array.from({ length: 101 }, () => ({
        name: "purchase",
        properties: { description: "é".repeat(120) },
      })),
    );
    expect(bodies).toHaveLength(2);
    expect(bodies.every((body) => Buffer.byteLength(body) <= LIMITS.batchBytes)).toBe(true);
    const many: string[] = [];
    await make({
      transport: async (input) => {
        many.push(input.body);
        return accepted(input);
      },
    }).send(
      Array.from({ length: 100 }, () => ({
        name: "purchase",
        properties: Object.fromEntries(
          Array.from({ length: 15 }, (_, i) => [`field_${i}`, "product description ".repeat(10)]),
        ),
      })),
    );
    expect(many.length).toBeGreaterThanOrEqual(1);
    expect(many.every((body) => Buffer.byteLength(body) <= LIMITS.batchBytes)).toBe(true);
    const byteLimited: string[] = [];
    await make({
      transport: async (input) => {
        byteLimited.push(input.body);
        return accepted(input);
      },
    }).send(
      Array.from({ length: 100 }, () => ({
        name: "purchase",
        referrer: `https://${"a".repeat(1800)}.example/`,
        url: `https://example.com/${"catalog".repeat(65)}`,
        properties: Object.fromEntries(
          Array.from({ length: 15 }, (_, index) => [
            `field_${index}`,
            "product description ".repeat(12),
          ]),
        ),
      })),
    );
    expect(byteLimited.length).toBeGreaterThan(1);
    expect(byteLimited.every((body) => Buffer.byteLength(body) <= 524288)).toBe(true);
    expect(byteLimited.reduce((count, body) => count + JSON.parse(body).events.length, 0)).toBe(
      100,
    );
  });
  it("rejects endpoint/field/business_key violations before network", async () => {
    const transport = vi.fn(acceptTransport);
    for (const endpoint of [
      "http://ingest.example/v1/events",
      "https://u:p@ingest.example/v1/events",
      "https://ingest.example/v1/events?key=x",
    ])
      expect(() => make({ endpoint })).toThrow();
    for (const business_key of ["order-1\n", "+380501234567", "eyJabcde.ab.", "a@b.com"])
      expect(() => make({ transport }).track({ name: "purchase", business_key })).toThrow();
    expect(() => make({ transport }).track({ name: "purchase", url: "mailto:a@b.com" })).toThrow();
    expect(transport).not.toHaveBeenCalled();
  });
  for (const status of NON_RETRY_STATUSES.filter((value) => value !== 410))
    it(`never retries HTTP${status}`, async () => {
      const transport = vi.fn(async () => response(status, { code: "event_conflict" }));
      const report = await make({ transport }).send({ name: "purchase" });
      expect(transport).toHaveBeenCalledTimes(1);
      expect(report.batches[0]?.discarded).toBe(1);
    });
  it("410 stops every client with that key until process restart and only emits counts/reasons", async () => {
    const key = backendKey(410);
    const notices: Notice[] = [];
    const transport = vi.fn(async () =>
      response(410, { code: "project_unavailable", message: KEY }),
    );
    const client = make({ backendKey: key, transport, onNotice: (value) => notices.push(value) });
    await client.send({ name: "purchase", properties: { note: "private payload" } });
    expect(client.stopped).toBe(true);
    await make({ backendKey: key, transport }).send({ name: "purchase" });
    expect(transport).toHaveBeenCalledTimes(1);
    expect(notices).toEqual([{ type: "discard", count: 1, reason: "project_unavailable" }]);
  });
  it("quota_exceeded waits300s and reports callback before retrying same bytes", async () => {
    const seen: string[] = [];
    const notices: Notice[] = [];
    const client = make({
      onNotice: (value) => notices.push(value),
      transport: async (input) => {
        seen.push(input.body);
        return seen.length === 1
          ? response(429, { code: "quota_exceeded" }, { "retry-after": "5" })
          : accepted(input);
      },
    });
    const pending = client.send({ name: "purchase" });
    await vi.advanceTimersByTimeAsync(299999);
    expect(seen).toHaveLength(1);
    expect(notices).toEqual([{ type: "quota_exceeded", count: 1, waitMs: 300000 }]);
    await vi.advanceTimersByTimeAsync(1);
    expect((await pending).batches[0]?.discarded).toBe(0);
    expect(seen[0]).toBe(seen[1]);
  });
  for (const status of [408, 429, 499, 502, 503, 504])
    it(`retries${status} using max(Retry-After,jitter) with stable IDs`, async () => {
      const seen: string[] = [];
      const client = make({
        transport: async (input) => {
          seen.push(input.body);
          return seen.length === 1
            ? response(status, { code: "rate_limited" }, { "retry-after": "5" })
            : accepted(input);
        },
      });
      const pending = client.send({ name: "purchase" });
      await vi.advanceTimersByTimeAsync(4999);
      expect(seen).toHaveLength(1);
      await vi.advanceTimersByTimeAsync(1);
      await pending;
      expect(seen).toHaveLength(2);
      expect(seen[0]).toBe(seen[1]);
    });
  it("does not leak key through client inspection, network errors, response codes or callback errors", async () => {
    const notices: Notice[] = [];
    const client = make({
      retryBudgetMs: 500,
      transport: async () => {
        throw Object.assign(new Error(KEY), { headers: { Authorization: KEY } });
      },
      onNotice: (notice) => {
        notices.push(notice);
        throw new Error(KEY);
      },
    });
    const result = await client.send({ name: "purchase" });
    expect(inspect(client) + JSON.stringify(result) + JSON.stringify(notices)).not.toContain(KEY);
    const hostile = await make({
      transport: async () => response(400, { code: KEY, message: KEY, details: { secret: KEY } }),
    }).send({ name: "purchase" });
    expect(JSON.stringify(hostile)).not.toContain(KEY);
  });
  it("bounds hung requests including DNS and uses monotonic budget when wall clock moves backward", async () => {
    const transport = vi.fn(async () => new Promise<never>(() => {}));
    const client = make({ retryBudgetMs: 1000, transport });
    const pending = client.send({ name: "purchase" });
    await vi.advanceTimersByTimeAsync(0);
    vi.setSystemTime(new Date("2020-01-01T00:00:00Z"));
    await vi.advanceTimersByTimeAsync(1000);
    expect((await pending).batches[0]?.discarded).toBe(1);
    expect(transport).toHaveBeenCalledTimes(1);
  });
  it("wall-clock jump expires the default24h budget without extending an in-flight request", async () => {
    const transport = vi.fn(async () => new Promise<never>(() => {}));
    const pending = make({ transport }).send({ name: "purchase" });
    await vi.advanceTimersByTimeAsync(0);
    vi.setSystemTime(Date.now() + LIMITS.defaultRetryMs);
    await vi.advanceTimersByTimeAsync(LIMITS.requestTimeoutMs);
    expect((await pending).batches[0]?.discarded).toBe(1);
    expect(transport).toHaveBeenCalledTimes(1);
  });
  it("accepts72h configuration, rejects longer and charges time waiting in memory", async () => {
    expect(() => make({ retryBudgetMs: LIMITS.maxRetryMs })).not.toThrow();
    expect(() => make({ retryBudgetMs: LIMITS.maxRetryMs + 1 })).toThrow();
    const transport = vi.fn(acceptTransport);
    const client = make({ transport, retryBudgetMs: 1000 });
    client.track({ name: "purchase" });
    await vi.advanceTimersByTimeAsync(1000);
    expect((await client.flush()).batches[0]?.discarded).toBe(1);
    expect(transport).not.toHaveBeenCalled();
  });
  it("returns every per-event outcome and discards conflict/rejected without retry", async () => {
    const notices: Notice[] = [];
    const client = make({
      onNotice: (notice) => notices.push(notice),
      transport: async (input) => {
        const events = (JSON.parse(input.body) as { events: { event_id: string }[] }).events;
        return response(202, {
          results: [
            {
              index: 0,
              event_id: events[0]?.event_id,
              status: "duplicate",
              code: "business_key_duplicate",
              accepted_at: "2026-11-11T10:00:00Z",
              original_event_id: "original_event_00001",
            },
            { index: 1, event_id: events[1]?.event_id, status: "conflict", code: "event_conflict" },
            {
              index: 2,
              event_id: events[2]?.event_id,
              status: "rejected",
              code: "invalid_payload",
              details: { fields: [{ path: "/business_key", code: "charset" }] },
            },
          ],
        });
      },
    });
    const report = await client.send([{ name: "one" }, { name: "two" }, { name: "three" }]);
    expect(report.batches[0]?.response?.results.map((result) => result.status)).toEqual([
      "duplicate",
      "conflict",
      "rejected",
    ]);
    expect(report.batches[0]?.discarded).toBe(2);
    expect(notices).toEqual([{ type: "discard", count: 2, reason: "event_rejected" }]);
  });
  it("retries malformed202 and cannot silently mark missing/duplicate/mismatched indexes as delivered", async () => {
    const transport = vi.fn(async (input) =>
      transport.mock.calls.length === 1 ? response(202, { results: [] }) : accepted(input),
    );
    const pending = make({ transport }).send({ name: "purchase" });
    await vi.advanceTimersByTimeAsync(500);
    expect((await pending).batches[0]?.discarded).toBe(0);
    expect(transport).toHaveBeenCalledTimes(2);
  });
});

describe("diagnostic request contract", () => {
  it("splits inputs into raw events and snapshots body/id/token across transient retries", async () => {
    const requests: WireRequest[] = [];
    const client = make({
      diagnosticToken: DIAGNOSTIC,
      transport: async (input) => {
        requests.push(input);
        return requests.length === 1
          ? response(503, { code: "temporarily_unavailable" })
          : accepted(input);
      },
    });
    const pending = client.send([{ name: "first" }, { name: "second" }]);
    await vi.advanceTimersByTimeAsync(500);
    const report = await pending;
    expect(requests).toHaveLength(3);
    expect(requests[0]?.body).toBe(requests[1]?.body);
    expect(
      requests.every((request) => request.headers["X-Metrilark-Diagnostic"] === DIAGNOSTIC),
    ).toBe(true);
    const bodies = requests.map((request) => JSON.parse(request.body) as Record<string, unknown>);
    expect(bodies.every((body) => !("events" in body) && typeof body.event_id === "string")).toBe(
      true,
    );
    expect(bodies[0]?.event_id).not.toBe(bodies[2]?.event_id);
    expect(report.batches).toHaveLength(2);
    expect(report.batches.every((batch) => batch.discarded === 0)).toBe(true);
  });
  it("does not retry diagnostic400 and subsequent ordinary delivery omits the token", async () => {
    const requests: WireRequest[] = [];
    const client = make({
      diagnosticToken: DIAGNOSTIC,
      transport: async (input) => {
        requests.push(input);
        return requests.length === 1
          ? response(400, { code: "diagnostic_token_invalid" })
          : accepted(input);
      },
    });
    const diagnostic = await client.send({ name: "check" });
    expect(diagnostic.batches[0]?.code).toBe("diagnostic_token_invalid");
    expect(requests).toHaveLength(1);
    const ordinary = await client.send([{ name: "first" }, { name: "second" }]);
    expect(requests).toHaveLength(2);
    expect(requests[1]?.headers["X-Metrilark-Diagnostic"]).toBeUndefined();
    expect(JSON.parse(requests[1]?.body ?? "").events).toHaveLength(2);
    expect(ordinary.batches[0]?.discarded).toBe(0);
  });
  it("tells the application once that the diagnostic token was turned off", async () => {
    const notices: Notice[] = [];
    const client = make({
      diagnosticToken: DIAGNOSTIC,
      onNotice: (notice) => notices.push(notice),
      transport: async () => response(400, { code: "diagnostic_token_invalid" }),
    });
    await client.send([{ name: "first" }, { name: "second" }]);
    expect(notices.filter((notice) => notice.type === "diagnostic_token_disabled")).toHaveLength(1);
  });
});

it("normalizes only diagnostic token case and preserves backend credential case", async () => {
  let captured: WireRequest | undefined;
  const backendKey = "mlk_prod_sk_yhjskwdA6OZ1AL1YmHWZWm8LLG7HjnuCA2j5rOw8Xp13sRzl1";
  const client = make({
    backendKey,
    diagnosticToken: "MLK_PROD_DT_HWX03H2Yfeej0rfmmf4b0zjx34smsjtg0",
    transport: async (request) => {
      captured = request;
      return accepted(request);
    },
  });
  await client.send({ name: "check" });
  expect(captured?.headers.Authorization).toBe(`Bearer ${backendKey}`);
  expect(captured?.headers["X-Metrilark-Diagnostic"]).toBe(DIAGNOSTIC);
});

describe("numeric identifier warnings preserve numeric properties", () => {
  for (const value of [100_000_000, -100_000_000, 123_456_789, -123_456_789])
    it(`warns for integer ${value} without changing delivery`, async () => {
      const notices: Notice[] = [];
      let captured: WireRequest | undefined;
      const report = await make({
        onNotice: (notice) => notices.push(notice),
        transport: async (request) => {
          captured = request;
          return accepted(request);
        },
      }).send({ name: "purchase", properties: { customer: value } });
      expect(notices).toEqual([{ type: "numeric_identifier_warning", count: 1 }]);
      expect(
        (JSON.parse(captured?.body ?? "") as { events: { properties: { customer: number } }[] })
          .events[0]?.properties.customer,
      ).toBe(value);
      expect(report.batches[0]?.discarded).toBe(0);
    });
  for (const value of [99_999_999, -99_999_999, 100_000_000.25, -100_000_000.25])
    it(`does not warn for smaller or fractional value ${value}`, async () => {
      const notices: Notice[] = [];
      await make({ onNotice: (notice) => notices.push(notice) }).send({
        name: "purchase",
        properties: { customer: value },
      });
      expect(notices).toEqual([]);
    });
  it("reports only a stable count and isolates warning callback exceptions", async () => {
    const notices: Notice[] = [];
    let captured: WireRequest | undefined;
    const client = make({
      onNotice: (notice) => {
        notices.push(notice);
        throw new Error(KEY);
      },
      transport: async (request) => {
        captured = request;
        return accepted(request);
      },
    });
    const report = await client.send({
      name: "purchase",
      properties: {
        customer: 123_456_789,
        reference: -987_654_321,
        small: 99_999_999,
        fractional: 100_000_000.25,
      },
    });
    expect(notices).toEqual([{ type: "numeric_identifier_warning", count: 2 }]);
    expect(JSON.stringify(notices)).not.toContain(KEY);
    expect(JSON.stringify(notices)).not.toContain("123456789");
    expect(JSON.stringify(notices)).not.toContain("customer");
    expect(
      (JSON.parse(captured?.body ?? "") as { events: { properties: unknown }[] }).events[0]
        ?.properties,
    ).toEqual({
      customer: 123_456_789,
      reference: -987_654_321,
      small: 99_999_999,
      fractional: 100_000_000.25,
    });
    expect(report.batches[0]?.discarded).toBe(0);
  });
});

it("accepts all exact local HTTP endpoint forms", () => {
  for (const endpoint of [
    "http://localhost/v1/events",
    "http://127.0.0.1/v1/events",
    "http://[::1]/v1/events",
  ])
    expect(() => make({ endpoint })).not.toThrow();
});

describe("flush deadline and abort", () => {
  /** A client whose sleeps advance its own monotonic clock. */
  function clocked(transport: Transport, notices: Notice[] = []) {
    let elapsed = 0;
    const origin = Date.now();
    const sleeps: number[] = [];
    const client = make({
      clock: {
        wall: () => origin + elapsed,
        monotonic: () => elapsed,
        sleep: async (ms) => {
          sleeps.push(ms);
          elapsed += ms;
        },
      },
      onNotice: (notice) => notices.push(notice),
      transport,
    });
    return { client, sleeps };
  }

  it.each([
    [
      "503 with Retry-After 15",
      response(503, { code: "temporarily_unavailable" }, { "retry-after": "15" }),
    ],
    ["429 quota_exceeded", response(429, { code: "quota_exceeded" }, { "retry-after": "300" })],
  ])("%s: stops at timeoutMs and requeues the events with a notice", async (_name, reply) => {
    const bodies: string[] = [];
    const notices: Notice[] = [];
    let answer = reply;
    const { client, sleeps } = clocked(async (request) => {
      bodies.push(request.body);
      return answer.status === 202 ? accepted(request) : answer;
    }, notices);
    const report = await client.send({ name: "purchase" }, { timeoutMs: 5_000 });
    expect(sleeps).toEqual([5_000]);
    expect(report).toEqual({ batches: [], requeued: 1 });
    expect(client.pending).toBe(1);
    expect(notices).toContainEqual({ type: "flush_incomplete", pending: 1 });
    expect(JSON.stringify(notices)).not.toContain("purchase");
    answer = { status: 202, headers: {}, body: "" };
    const next = await client.flush();
    expect(next.batches[0]?.discarded).toBe(0);
    expect(bodies.at(-1)).toBe(bodies[0]);
  });

  it("an abort during a request that ignores its signal ends the flush", async () => {
    const controller = new AbortController();
    const { client } = clocked(() => {
      queueMicrotask(() => controller.abort());
      return new Promise<never>(() => undefined);
    });
    const report = await client.send({ name: "purchase" }, { signal: controller.signal });
    expect(report.requeued).toBe(1);
    expect(client.pending).toBe(1);
  });

  it("an abort during a retry wait ends the flush at once", async () => {
    const controller = new AbortController();
    const client = make({
      clock: {
        wall: () => Date.now(),
        monotonic: () => 0,
        sleep: () => {
          queueMicrotask(() => controller.abort());
          return new Promise<void>(() => undefined);
        },
      },
      transport: async () => response(503, { code: "temporarily_unavailable" }),
    });
    const report = await client.send({ name: "purchase" }, { signal: controller.signal });
    expect(report.requeued).toBe(1);
  });

  it("a bounded flush also ends an earlier flush stuck in a quota wait", async () => {
    const controller = new AbortController();
    const client = make({
      clock: {
        wall: () => Date.now(),
        monotonic: () => 0,
        sleep: () => new Promise<void>(() => undefined),
      },
      transport: async () => response(429, { code: "quota_exceeded" }, { "retry-after": "300" }),
    });
    const earlier = client.send({ name: "first" });
    await vi.waitFor(() => {
      expect(client.pending).toBe(0);
    });
    const shutdown = client.flush({ signal: controller.signal });
    controller.abort();
    expect((await earlier).requeued).toBe(1);
    await shutdown;
    expect(client.pending).toBe(1);
  });

  it("an already aborted signal sends nothing", async () => {
    const transport = vi.fn(acceptTransport);
    const report = await make({ transport }).send(
      { name: "purchase" },
      {
        signal: AbortSignal.abort(),
      },
    );
    expect(transport).not.toHaveBeenCalled();
    expect(report.requeued).toBe(1);
  });

  it("a timeoutMs ends an earlier flush but not a flush started after it", async () => {
    let calls = 0;
    const client = make({
      clock: {
        wall: () => Date.now(),
        monotonic: () => 0,
        sleep: () => new Promise<void>(() => undefined),
      },
      transport: async (request) => {
        calls += 1;
        return calls === 1
          ? response(429, { code: "quota_exceeded" }, { "retry-after": "300" })
          : accepted(request);
      },
    });
    const earlier = client.send({ name: "first" });
    await vi.waitFor(() => {
      expect(calls).toBe(1);
    });
    const bounded = client.flush({ timeoutMs: 100 });
    client.track({ name: "later" });
    const later = client.flush();
    await vi.advanceTimersByTimeAsync(100);
    expect((await earlier).requeued).toBe(1);
    expect((await bounded).requeued).toBeUndefined();
    const laterReport = await later;
    expect(laterReport.requeued).toBeUndefined();
    expect(laterReport.batches[0]?.discarded).toBe(0);
  });

  it("events returned by interleaved interrupted flushes keep their creation order", async () => {
    let tick = 0;
    let open = false;
    const bodies: string[] = [];
    const controller = new AbortController();
    const client = make({
      clock: {
        wall: () => Date.now(),
        monotonic: () => (tick += 1),
        sleep: () => new Promise<void>(() => undefined),
      },
      transport: async (request) => {
        bodies.push(request.body);
        return open
          ? accepted(request)
          : response(429, { code: "quota_exceeded" }, { "retry-after": "300" });
      },
    });
    const earlier = client.send({ name: "a" });
    await vi.waitFor(() => {
      expect(bodies).toHaveLength(1);
    });
    client.track({ name: "b" });
    client.track({ name: "c" });
    const bounded = client.flush({ signal: controller.signal });
    controller.abort();
    await Promise.all([earlier, bounded]);
    expect(client.pending).toBe(3);
    open = true;
    await client.flush();
    const names = JSON.parse(bodies.at(-1) ?? "").events.map(
      (event: { name: string }) => event.name,
    );
    expect(names).toEqual(["a", "b", "c"]);
  });

  it("leftovers of a key stopped by 410 are discarded, not requeued", async () => {
    const key = backendKey(5150);
    const notices: Notice[] = [];
    const waiting = make({ backendKey: key, onNotice: (notice) => notices.push(notice) });
    waiting.track({ name: "pending" });
    await make({ backendKey: key, transport: async () => response(410) }).send({ name: "x" });
    const report = await waiting.flush({ signal: AbortSignal.abort() });
    expect(report).toEqual({ batches: [{ discarded: 1 }] });
    expect(waiting.pending).toBe(0);
    expect(notices).toContainEqual({ type: "discard", count: 1, reason: "stopped" });
  });

  it.each([
    { timeoutMs: 0 },
    { timeoutMs: Number.NaN },
    { timeoutMs: 3e9 },
    { signal: {} as AbortSignal },
  ])("rejects invalid options %o", async (options) => {
    await expect(make().flush(options)).rejects.toThrow("Invalid flush options");
    await expect(make().send({ name: "purchase" }, options)).rejects.toThrow(
      "Invalid flush options",
    );
  });
});

describe("retry decisions of consilium 2-05", () => {
  /** A client whose sleeps advance its clock; returns the waits it took. */
  function timed(replies: readonly WireResponse[], extra: Parameters<typeof make>[0] = {}) {
    const waits: number[] = [];
    const notices: Notice[] = [];
    const requests: WireRequest[] = [];
    let elapsed = 0;
    const origin = Date.now();
    const client = make({
      clock: {
        wall: () => origin + elapsed,
        monotonic: () => elapsed,
        sleep: async (ms) => {
          waits.push(ms);
          elapsed += ms;
        },
      },
      onNotice: (notice) => notices.push(notice),
      transport: async (request) => {
        requests.push(request);
        return replies[requests.length - 1] ?? accepted(request);
      },
      ...extra,
    });
    return { client, waits, notices, requests };
  }

  it.each([
    ["an unknown code", response(429, { code: "future_limit", message: "Mock" })],
    ["no body", { status: 429, headers: {}, body: "" }],
    ["a body from a foreign proxy", { status: 429, headers: {}, body: "<html>Too many</html>" }],
    ["a body that echoes the key", response(429, { code: "quota_exceeded", message: KEY })],
  ])("retries 429 with %s like rate_limited, without the quota wait", async (_name, reply) => {
    const { client, waits, notices, requests } = timed([reply]);
    const report = await client.send({ name: "purchase" });
    expect(requests).toHaveLength(2);
    expect(requests[1]?.body).toBe(requests[0]?.body);
    expect(report.batches[0]?.discarded).toBe(0);
    expect(waits).toEqual([500]);
    expect(notices.some((notice) => notice.type === "quota_exceeded")).toBe(false);
  });

  // Caddy's own 502/503/504 carry temporarily_unavailable and no Retry-After
  // (ADR-0002 §11, owner decision 2026-12-02): retried by backoff from 1 s.
  it.each([
    [502, "no body", { status: 502, headers: {}, body: "" }],
    [503, "no body", { status: 503, headers: {}, body: "" }],
    [504, "no body", { status: 504, headers: {}, body: "" }],
    [502, "the Caddy body", response(502, { code: "temporarily_unavailable" })],
    [503, "the Caddy body", response(503, { code: "temporarily_unavailable" })],
    [504, "the Caddy body", response(504, { code: "temporarily_unavailable" })],
  ])("retries %i with %s and no Retry-After by backoff", async (_status, _name, reply) => {
    const { client, waits, requests } = timed([reply]);
    const report = await client.send({ name: "purchase" });
    expect(requests).toHaveLength(2);
    expect(requests[1]?.body).toBe(requests[0]?.body);
    expect(report.batches[0]?.discarded).toBe(0);
    expect(waits).toEqual([500]);
  });

  // 500 is a server error, not a transient refusal: a steady 500 must not hold
  // the queue for the 24 h budget (owner decision 2026-12-02).
  it.each([500, 501, 505, 507, 520, 599])(
    "drops HTTP %i once with a payload-free discard notice",
    async (status) => {
      const { client, waits, notices, requests } = timed([
        response(status, { code: "internal_error", message: "Mock" }, { "retry-after": "5" }),
      ]);
      const report = await client.send({
        name: "purchase",
        properties: { note: "private payload" },
      });
      expect(requests).toHaveLength(1);
      expect(waits).toEqual([]);
      expect(report.batches).toEqual([{ discarded: 1, httpStatus: status }]);
      expect(notices).toEqual([{ type: "discard", count: 1, reason: "http_error" }]);
    },
  );

  it("caps a Retry-After above 300 s, keeps the events and reports it without payload", async () => {
    const { client, waits, notices, requests } = timed([
      response(
        503,
        { code: "temporarily_unavailable", message: "Mock" },
        { "retry-after": "86400" },
      ),
    ]);
    const report = await client.send({ name: "purchase" });
    expect(requests).toHaveLength(2);
    expect(report.batches[0]?.discarded).toBe(0);
    expect(waits).toEqual([300_000]);
    expect(notices).toEqual([{ type: "retry_after_out_of_contract", count: 1 }]);
  });

  it("reads Retry-After whatever the header case of an injected transport", async () => {
    const { client, waits } = timed([{ status: 503, headers: { "Retry-After": "60" }, body: "" }]);
    await client.send({ name: "purchase" });
    expect(waits).toEqual([60_000]);
  });

  it.each([
    [" 5", 5_000],
    ["5\t", 5_000],
    ["5, 10", 500],
  ])("an injected transport's Retry-After %j waits %i ms", async (value, wait) => {
    const { client, waits } = timed([{ status: 503, headers: { "retry-after": value }, body: "" }]);
    await client.send({ name: "purchase" });
    expect(waits).toEqual([wait]);
  });

  it("keeps status and Retry-After when the body of a 503 breaks", async () => {
    let calls = 0;
    const { client, waits } = timed([], {
      transport: async (request) => {
        calls += 1;
        if (calls > 1) return accepted(request);
        request.onHeaders?.({ status: 503, headers: { "retry-after": "15" } });
        throw new Error("body broke");
      },
    });
    const report = await client.send({ name: "purchase" });
    expect(waits).toEqual([15_000]);
    expect(report.batches[0]?.discarded).toBe(0);
  });

  it("send() on a stopped key reports the discarded events", async () => {
    const options = { backendKey: backendKey(4242), transport: async () => response(410) };
    await make(options).send({ name: "first" });
    const report = await make(options).send([{ name: "second" }, { name: "third" }]);
    expect(report.batches).toEqual([{ discarded: 2 }]);
  });

  it("ignores an HTTP-date Retry-After and waits its own backoff", async () => {
    const { client, waits } = timed([
      response(
        503,
        { code: "temporarily_unavailable", message: "Mock" },
        { "retry-after": "Wed, 11 Nov 2099 10:00:05 GMT" },
      ),
    ]);
    await client.send({ name: "purchase" });
    expect(waits).toEqual([500]);
  });
});

it.each(["ANDROID-APP://com.Example/path", " android-app://com.Example/path "])(
  "preserves parsed android package case and protocol through public send: %s",
  async (referrer) => {
    const requests: WireRequest[] = [];
    const client = make({
      transport: async (request) => {
        requests.push(request);
        return accepted(request);
      },
    });
    await client.send({ name: "pageview", referrer });
    const canonical = JSON.parse(requests[0]?.body ?? "").events[0].referrer as string;
    expect(canonical).toBe("android-app://com.Example/");
    await client.send({ name: "pageview", referrer: canonical });
    expect(JSON.parse(requests[1]?.body ?? "").events[0].referrer).toBe(canonical);
  },
);

describe("all referrer fixture stage-one hosts survive public send and server re-cleaning", () => {
  const vectors = fixture<{
    cases: { id: string; input: { referrer: string }; expected: { stage1: string | null } }[];
  }>("privacy/referrer.json");
  for (const vector of vectors.cases)
    it(vector.id, async () => {
      const requests: WireRequest[] = [];
      const client = make({
        transport: async (request) => {
          requests.push(request);
          return accepted(request);
        },
      });
      const original = {
        name: "pageview",
        occurred_at: "2026-11-11T10:00:00Z",
        referrer: vector.input.referrer,
      };
      await client.send(original);
      const cleaned = JSON.parse(requests[0]?.body ?? "").events[0] as typeof original;
      expect(cleanReferrer(cleaned.referrer)).toBe(vector.expected.stage1);
      expect(fingerprintObject(cleaned, "environment", "trusted_server")).toEqual(
        fingerprintObject(original, "environment", "trusted_server"),
      );
      await client.send(cleaned);
      expect(JSON.parse(requests[1]?.body ?? "").events[0].referrer).toBe(cleaned.referrer);
    });
});
it.each([2, 3])(
  "public send removes all %s trailing hostname dots while preserving repeat identity",
  async (count) => {
    const requests: WireRequest[] = [];
    const client = make({
      transport: async (request) => {
        requests.push(request);
        return accepted(request);
      },
    });
    const original = {
      name: "pageview",
      occurred_at: "2026-11-11T10:00:00Z",
      url: `https://Example.com${".".repeat(count)}/path`,
      referrer: `https://www.www.Example.com${".".repeat(count)}/private?secret=value`,
    };
    await client.send(original);
    const cleaned = JSON.parse(requests[0]?.body ?? "").events[0] as typeof original;
    expect(cleaned.url).toBe("https://example.com/path");
    expect(cleaned.referrer).toBe("https://www.www.example.com/");
    expect(fingerprintObject(cleaned, "environment", "trusted_server")).toEqual(
      fingerprintObject(original, "environment", "trusted_server"),
    );
    await client.send(cleaned);
    expect(JSON.parse(requests[1]?.body ?? "").events[0].referrer).toBe(cleaned.referrer);
  },
);

it.each(["http://./", "https://.../a"])(
  "public send uses a path for an empty normalized URL host: %s",
  (url) => {
    const requests: WireRequest[] = [];
    const client = make({
      transport: async (request) => {
        requests.push(request);
        return accepted(request);
      },
    });
    const original = { name: "pageview", occurred_at: "2026-11-11T10:00:00Z", url };
    return client.send(original).then(async () => {
      const cleaned = JSON.parse(requests[0]?.body ?? "").events[0] as typeof original;
      expect(cleaned.url).toBe(new URL(url).pathname);
      expect(fingerprintObject(cleaned, "environment", "trusted_server")).toEqual(
        fingerprintObject(original, "environment", "trusted_server"),
      );
      await client.send(cleaned);
      expect(JSON.parse(requests[1]?.body ?? "").events[0].url).toBe(cleaned.url);
    });
  },
);
