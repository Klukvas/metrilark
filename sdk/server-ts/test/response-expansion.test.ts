import { inspect } from "node:util";
import { expect, it, vi } from "vitest";
import { Metrilark } from "../src/client.js";
import { parseIngestResult } from "../src/response.js";
import type { Notice } from "../src/types.js";
import { DIAGNOSTIC, KEY, response } from "./helpers.js";

const eventId = "event_identifier_0001";
const accepted = { index: 0, event_id: eventId, status: "accepted" };
const rejected = {
  index: 0,
  event_id: eventId,
  status: "rejected",
  code: "invalid_payload",
  details: { fields: [{ path: "/business_key", code: "charset" }] },
};

it.each(["envelope", "result", "rejected", "details", "field"] as const)(
  "projects unknown %s fields without exposing their values",
  (level) => {
    const marker = "PRIVATE_NEW_FIELD";
    const known = ["rejected", "details", "field"].includes(level) ? rejected : accepted;
    const result =
      level === "result" || level === "rejected"
        ? { ...known, message: marker }
        : level === "details"
          ? { ...rejected, details: { ...rejected.details, new_metadata: marker } }
          : level === "field"
            ? {
                ...rejected,
                details: { fields: [{ ...rejected.details.fields[0], value: marker }] },
              }
            : known;
    const raw = { results: [result], ...(level === "envelope" ? { new_metadata: marker } : {}) };
    expect(parseIngestResult(raw, [{ event_id: eventId }])).toEqual({ results: [known] });
  },
);

it.each(["envelope", "result", "rejected"] as const)(
  "accepts expanded %s ACK in one request even when ignored metadata contains credentials",
  async (level) => {
    let requests = 0;
    let elapsed = 0;
    const notices: Notice[] = [];
    const client = new Metrilark({
      backendKey: KEY,
      endpoint: "https://ingest.example/v1/events",
      diagnosticToken: DIAGNOSTIC,
      retryBudgetMs: 1000,
      random: () => 0.5,
      onNotice: (notice) => {
        notices.push(notice);
      },
      clock: {
        wall: () => Date.parse("2026-11-14T10:00:00Z") + elapsed,
        monotonic: () => elapsed,
        sleep: async (ms) => {
          elapsed += ms;
        },
      },
      transport: async (request) => {
        requests += 1;
        const event = JSON.parse(request.body) as { event_id: string };
        const result = {
          index: 0,
          event_id: event.event_id,
          status: level === "rejected" ? "rejected" : "accepted",
          ...(level === "rejected" ? { code: "event_too_old" } : {}),
        };
        return response(202, {
          results: [
            level === "envelope"
              ? result
              : { ...result, message: `${KEY} ${DIAGNOSTIC.toUpperCase()}` },
          ],
          ...(level === "envelope" ? { new_metadata: `${KEY} ${DIAGNOSTIC}` } : {}),
        });
      },
    });
    const report = await client.send({ name: "purchase", event_id: eventId });
    expect(requests).toBe(1);
    expect(report).toEqual({
      batches: [
        {
          httpStatus: 202,
          response: {
            results: [
              {
                index: 0,
                event_id: eventId,
                status: level === "rejected" ? "rejected" : "accepted",
                ...(level === "rejected" ? { code: "event_too_old" } : {}),
              },
            ],
          },
          discarded: level === "rejected" ? 1 : 0,
        },
      ],
    });
    expect(notices).toEqual(
      level === "rejected" ? [{ type: "discard", count: 1, reason: "event_rejected" }] : [],
    );
  },
);

it.each([
  "NEW_REJECTED_CODE",
  "business_key_duplicate",
  "event_conflict",
  KEY,
  DIAGNOSTIC.toUpperCase(),
])(
  "discards an unknown rejected code once without exposing server content in any output channel",
  async (code) => {
    const outputs: unknown[] = [];
    const errors: unknown[] = [];
    const notices: Notice[] = [];
    const unhandled: unknown[] = [];
    const captureUnhandled = (error: unknown) => {
      unhandled.push(error);
    };
    const spies = ["log", "warn", "error", "info", "debug"].map((method) =>
      vi.spyOn(console, method as "log").mockImplementation((...args: unknown[]) => {
        outputs.push(args);
      }),
    );
    const stderr = vi.spyOn(process.stderr, "write").mockImplementation((chunk: unknown) => {
      outputs.push(chunk);
      return true;
    });
    process.on("unhandledRejection", captureUnhandled);
    let requests = 0;
    let elapsed = 0;
    try {
      const client = new Metrilark({
        backendKey: KEY,
        endpoint: "https://ingest.example/v1/events",
        diagnosticToken: DIAGNOSTIC,
        retryBudgetMs: 1000,
        random: () => 0.5,
        onNotice: (notice) => {
          notices.push(notice);
        },
        clock: {
          wall: () => Date.parse("2026-11-14T10:00:00Z") + elapsed,
          monotonic: () => elapsed,
          sleep: async (ms) => {
            elapsed += ms;
          },
        },
        transport: async () => {
          requests += 1;
          return response(202, {
            new_metadata: KEY,
            results: [
              {
                index: 0,
                event_id: eventId,
                status: "rejected",
                code,
                message: "PRIVATE_SERVER_MESSAGE",
                details: {
                  fields: [
                    { path: "/PRIVATE_SERVER_PATH", code: "PRIVATE_RULE_CODE", value: DIAGNOSTIC },
                  ],
                },
              },
            ],
          });
        },
      });
      let report;
      try {
        report = await client.send({
          name: "purchase",
          event_id: eventId,
          properties: { note: "PRIVATE_PAYLOAD_MARKER" },
        });
      } catch (error) {
        errors.push(error);
      }
      await new Promise<void>((resolve) => setImmediate(resolve));
      expect(requests).toBe(1);
      expect(report).toEqual({
        batches: [
          {
            httpStatus: 202,
            response: { results: [{ index: 0, event_id: eventId, status: "rejected" }] },
            discarded: 1,
          },
        ],
      });
      expect(notices).toEqual([{ type: "discard", count: 1, reason: "event_rejected" }]);
      expect(errors).toHaveLength(0);
      expect(unhandled).toHaveLength(0);
      const aggregate = inspect([report, notices, outputs, errors, unhandled], {
        showHidden: true,
        depth: null,
      });
      for (const marker of [
        code,
        KEY,
        DIAGNOSTIC,
        "PRIVATE_SERVER_MESSAGE",
        "PRIVATE_SERVER_PATH",
        "PRIVATE_RULE_CODE",
        "PRIVATE_PAYLOAD_MARKER",
      ])
        expect(aggregate).not.toContain(marker);
    } finally {
      process.off("unhandledRejection", captureUnhandled);
      stderr.mockRestore();
      for (const spy of spies) spy.mockRestore();
    }
  },
);

it.each([
  { index: 0, status: "rejected", code: "NEW_REJECTED_CODE" },
  { index: 0, event_id: eventId, status: "rejected", code: ["NEW_REJECTED_CODE"] },
  { index: 1, event_id: eventId, status: "rejected", code: "NEW_REJECTED_CODE" },
  { index: 0, event_id: "wrong_event_identifier", status: "rejected", code: "NEW_REJECTED_CODE" },
  { index: 0, event_id: eventId, status: ["rejected"], code: "NEW_REJECTED_CODE" },
])("still rejects an invalid or incomplete mapping atomically", (invalid) => {
  expect(parseIngestResult({ results: [invalid] }, [{ event_id: eventId }])).toBeUndefined();
});

it("a rule code this SDK does not know keeps the ACK valid and drops only the code", () => {
  const marker = "future_rule_PRIVATE";
  const raw = {
    results: [
      {
        ...rejected,
        details: { fields: [{ path: "/name", code: marker }, rejected.details.fields[0]] },
      },
    ],
  };
  const parsed = parseIngestResult(raw, [{ event_id: eventId }]);
  expect(parsed).toEqual({
    results: [
      {
        ...rejected,
        details: { fields: [{ path: "/name" }, rejected.details.fields[0]] },
      },
    ],
  });
  expect(JSON.stringify(parsed)).not.toContain(marker);
});

it("a batch with an unknown rule code is answered once, not retried for a day", async () => {
  const transport = vi.fn(async () =>
    response(202, {
      results: [
        {
          ...rejected,
          event_id: undefined,
          details: { fields: [{ path: "/x", code: "new_rule" }] },
        },
      ],
    }),
  );
  const client = new Metrilark({
    backendKey: KEY,
    endpoint: "https://ingest.example/v1/events",
    transport,
  });
  const report = await client.send({ name: "purchase" });
  expect(transport).toHaveBeenCalledTimes(1);
  expect(report.batches[0]).toMatchObject({ httpStatus: 202, discarded: 1 });
});
