import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { Metrilark } from "../src/client.js";
import { parseIngestResult } from "../src/response.js";
import { prepareEvent } from "../src/validation.js";
import type { EventInput, EventResult } from "../src/types.js";
import { contractResponse, normalizedError } from "./openapi-mock.js";
import { KEY, fixture, goldenFiles } from "./helpers.js";
type GoldenInput = {
  seq: number;
  source_class: string;
  body: EventInput | { events: EventInput[]; batch_id?: string };
};
type GoldenOutcome = {
  seq: number;
  http_status: number;
  error_code?: string;
  results: EventResult[];
};
type Golden = {
  case?: number;
  project?: { project_id: string; environments: Readonly<Record<string, string>> };
  inputs?: GoldenInput[];
  expected: { ingest?: GoldenOutcome[] };
  additional_projects?: Golden[];
};
// Inputs, seq lookups and recorded replies stay inside each self-contained project context.
const all = goldenFiles()
  .flatMap((file) => {
    const value = fixture<Golden>(`golden/${file}`);
    return [value, ...(value.additional_projects ?? [])].map((context, index) => ({
      file: index === 0 ? file : `${file}#${context.case ?? index}`,
      value: context,
    }));
  })
  .filter((item) => item.value.expected.ingest);

function events(body: GoldenInput["body"]): EventInput[] {
  return "events" in body ? body.events : [body];
}
describe("all immutable golden expected.ingest wire envelopes", () => {
  for (const { file, value } of all)
    it(file, async () => {
      for (const expected of value.expected.ingest ?? []) {
        const input = value.inputs?.find((item) => item.seq === expected.seq);
        expect(input).toBeDefined();
        if (!input) throw new Error("Missing fixture input");
        const sourceEvents = events(input.body);
        if (expected.http_status === 202) {
          const wire = {
            ...("batch_id" in input.body ? { batch_id: input.body.batch_id } : {}),
            results: expected.results,
          };
          contractResponse(202, wire);
          const result = parseIngestResult(
            wire,
            sourceEvents.map((event) => ({ event_id: event.event_id ?? "" })),
            "batch_id" in input.body ? input.body.batch_id : undefined,
          );
          expect(result).toEqual(wire); // Includes every index/id/status/code/details/accepted_at/original_event_id.
        } else {
          // Golden error.results are logical outcomes, not the wire body (fixtures README G-41).
          const error = contractResponse(expected.http_status, {
            code: expected.error_code,
            message: "Contract mock",
          });
          expect(normalizedError(error, sourceEvents)).toEqual(expected.results);
          expect(error.status).toBe(expected.http_status);
          expect(JSON.parse(error.body).code).toBe(expected.error_code);
        }
      }
    });
});
describe("SDK consumes every valid trusted-server golden request as the server answers a batch", () => {
  // The SDK always sends {events:[…]}. A batch is answered 202 with a result
  // per event (crates/ingestion/src/http/response.rs, event_status): the 409
  // and 400 of a single-event golden request arrive as per-event conflict and
  // rejected, which are exactly the logical results the golden file records.
  for (const { file, value } of all) {
    const cases = (value.expected.ingest ?? []).flatMap((expected) => {
      const input = value.inputs?.find((item) => item.seq === expected.seq);
      if (!input || input.source_class !== "trusted_server") return [];
      try {
        for (const event of events(input.body)) prepareEvent(event, Date.now());
        return [{ input, expected }];
      } catch {
        return [];
      }
    });
    if (cases.length)
      it(file, async () => {
        for (const { input, expected } of cases) {
          const bodies: unknown[] = [];
          const client = new Metrilark({
            backendKey: KEY,
            endpoint: "https://ingest.example/v1/events",
            transport: async (request) => {
              bodies.push(JSON.parse(request.body));
              return contractResponse(202, { results: expected.results });
            },
          });
          const report = await client.send(events(input.body));
          expect(bodies).toHaveLength(1);
          expect(bodies[0]).toHaveProperty("events");
          const batch = report.batches[0];
          expect(batch?.httpStatus).toBe(202);
          expect(batch?.response).toEqual({ results: expected.results });
          expect(batch?.discarded).toBe(
            expected.results.filter((item) => ["conflict", "rejected"].includes(item.status))
              .length,
          );
        }
      });
  }
});
it("schema stays closed, code/status fixtures are present in read-only OpenAPI", () => {
  const source = readFileSync(
    new URL("../../../docs/contracts/api.openapi.yaml", import.meta.url),
    "utf8",
  );
  const schema = source.slice(
    source.indexOf("    IngestResult:"),
    source.indexOf("    ReportEnvelope:"),
  );
  expect(schema.match(/additionalProperties: false/g)).toHaveLength(2);
  expect(schema).toContain("required: [index, status]");
  expect(schema).toContain("enum: [accepted, duplicate, conflict, rejected]");
  for (const code of [
    "event_conflict",
    "invalid_payload",
    "payload_too_large",
    "invalid_occurred_at",
    "event_too_old",
    "hostname_not_allowed",
    "event_name_blocked",
    "business_key_duplicate",
  ])
    expect(schema).toContain(code);
  for (const status of [
    "202",
    "400",
    "401",
    "403",
    "408",
    "409",
    "410",
    "413",
    "415",
    "429",
    "503",
  ])
    expect(source).toContain(`'${status}':`);
});
const eventIds = [{ event_id: "event_identifier_0001" }, { event_id: "event_identifier_0002" }];
const valid = [
  {
    index: 0,
    event_id: eventIds[0]?.event_id,
    status: "accepted",
    accepted_at: "2026-11-11T10:00:00Z",
  },
  {
    index: 1,
    event_id: eventIds[1]?.event_id,
    status: "rejected",
    code: "invalid_payload",
    details: { fields: [{ path: "/business_key", code: "charset" }] },
  },
];
describe("response corruption is rejected atomically", () => {
  const invalid: unknown[] = [
    { results: [valid[0]] },
    { results: [valid[0], valid[0]] },
    { results: [{ ...valid[0], event_id: "wrong" }, valid[1]] },
    { results: [{ ...valid[0], index: 1 }, valid[1]] },
    { results: [{ ...valid[0], status: "retry" }, valid[1]] },
    { results: [{ ...valid[0], code: "event_conflict" }, valid[1]] },
    { results: [{ ...valid[0], details: { fields: [] } }, valid[1]] },
    { results: [valid[0], { ...valid[1], accepted_at: "2026-11-11T10:00:00Z" }] },
    { results: [{ ...valid[0], accepted_at: "2026-02-30T10:00:00Z" }, valid[1]] },
  ];
  for (const [index, raw] of invalid.entries())
    it(`corrupt mapping${index}`, () => expect(parseIngestResult(raw, eventIds)).toBeUndefined());
  it("preserves full valid response", () =>
    expect(parseIngestResult({ results: valid }, eventIds)).toEqual({ results: valid }));
  it("requires original id for business-key duplicates", () =>
    expect(
      parseIngestResult(
        {
          results: [
            {
              index: 0,
              event_id: eventIds[0]?.event_id,
              status: "duplicate",
              code: "business_key_duplicate",
            },
          ],
        },
        eventIds.slice(0, 1),
      ),
    ).toBeUndefined());
  it("allows missing unreadable id only invalid_payload/payload_too_large rejects", () => {
    expect(
      parseIngestResult(
        { results: [{ index: 0, status: "rejected", code: "invalid_payload" }] },
        eventIds.slice(0, 1),
      ),
    ).toBeDefined();
    expect(
      parseIngestResult({ results: [{ index: 0, status: "accepted" }] }, eventIds.slice(0, 1)),
    ).toBeUndefined();
  });
});

it.each([
  { results: [{ ...valid[0], leak: "secret" }, valid[1]] },
  { results: valid, leak: "secret" },
  {
    results: [
      valid[0],
      {
        ...valid[1],
        details: { fields: [{ path: "/business_key", code: "charset", value: "secret" }] },
      },
    ],
  },
])("projects additive response fields while preserving known contract fields", (raw) => {
  expect(parseIngestResult(raw, eventIds)).toEqual({ results: valid });
});

it("includes all508 replies and the14 additional-project replies without sharing seq context", () => {
  expect(
    all.reduce((count, context) => count + (context.value.expected.ingest?.length ?? 0), 0),
  ).toBe(508);
  const additional = all.filter((context) => context.file.includes("#"));
  expect(additional.map((context) => context.value.case)).toEqual([3701, 3702]);
  expect(additional.map((context) => context.value.expected.ingest?.length)).toEqual([9, 5]);
  const portfolio = all.filter((context) => context.file.startsWith("37-"));
  expect(new Set(portfolio.map((context) => context.value.project?.project_id)).size).toBe(3);
  expect(
    new Set(
      portfolio.flatMap((context) => Object.values(context.value.project?.environments ?? {})),
    ).size,
  ).toBe(
    portfolio.reduce(
      (count, context) => count + Object.keys(context.value.project?.environments ?? {}).length,
      0,
    ),
  );
});
