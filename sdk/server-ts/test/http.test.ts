import { execFileSync } from "node:child_process";
import { appendFileSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { createServer as createHttpsServer } from "node:https";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type { TLSSocket } from "node:tls";
import { createServer as createNetServer } from "node:net";
import { createServer, type IncomingMessage, type ServerResponse } from "node:http";
import { once } from "node:events";
import { randomInt } from "node:crypto";
import { describe, expect, it, vi } from "vitest";
import { Metrilark } from "../src/client.js";
import { createTransport } from "../src/transport.js";
import { uuidv7 } from "../src/ids.js";
import type { EventInput, Notice, WireRequest } from "../src/types.js";
import { backendKey, DIAGNOSTIC, KEY } from "./helpers.js";

type Captured = { headers: IncomingMessage["headers"]; url: string; body: string };
async function withServer(
  run: (endpoint: string, captured: Captured[]) => Promise<void>,
  reply: (request: Captured, response: ServerResponse, index: number) => void,
): Promise<void> {
  const captured: Captured[] = [];
  const server = createServer(async (request, response) => {
    const chunks: Buffer[] = [];
    for await (const chunk of request) chunks.push(Buffer.from(chunk));
    const value = {
      headers: request.headers,
      url: request.url ?? "",
      body: Buffer.concat(chunks).toString(),
    };
    captured.push(value);
    reply(value, response, captured.length);
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  const address = server.address();
  if (!address || typeof address === "string") throw new Error("Local server unavailable");
  try {
    await run(`http://localhost:${address.port}/v1/events`, captured);
  } finally {
    server.closeAllConnections();
    await new Promise<void>((resolve, reject) =>
      server.close((error) => (error ? reject(error) : resolve())),
    );
  }
}
function result(request: Captured, response: ServerResponse, status = "accepted"): void {
  const body = JSON.parse(request.body) as { event_id: string; events?: { event_id: string }[] };
  response.writeHead(202, { "content-type": "application/json" });
  response.end(
    JSON.stringify({
      results: (body.events ?? [body]).map((event, index) => ({
        index,
        event_id: event.event_id,
        status,
      })),
    }),
  );
}
const resolver = async () => ["127.0.0.2", "127.0.0.1"];
it("production TCP transport tries every A record and preserves Host/version/bearer with duplicate success", async () => {
  await withServer(
    async (endpoint, captured) => {
      const client = new Metrilark({ backendKey: KEY, endpoint, resolver });
      const report = await client.send({ name: "purchase", business_key: "order-1" });
      expect(report.batches[0]?.response?.results[0]?.status).toBe("duplicate");
      expect(captured).toHaveLength(1);
      expect(captured[0]?.headers.host).toContain("localhost:");
      expect(captured[0]?.headers.authorization).toBe(`Bearer ${KEY}`);
      expect(new URL(captured[0]?.url ?? "", "http://localhost").searchParams.get("sdk")).toBe(
        "node/0.1.0",
      );
    },
    (request, response) => result(request, response, "duplicate"),
  );
});
it.each([409, 410])(
  "production HTTP %s is terminal and410 persists across client recreation",
  async (status) => {
    await withServer(
      async (endpoint, captured) => {
        const options = { backendKey: backendKey(2000 + status), endpoint, resolver };
        const notices: Notice[] = [];
        const client = new Metrilark({ ...options, onNotice: (notice) => notices.push(notice) });
        expect((await client.send({ name: "purchase" })).batches[0]?.discarded).toBe(1);
        expect(notices[0]).toMatchObject({
          type: "discard",
          count: 1,
          reason: status === 410 ? "project_unavailable" : "http_error",
        });
        if (status === 410) {
          await new Metrilark(options).send({ name: "next" });
          expect(captured).toHaveLength(1);
        }
      },
      (_request, response) => {
        response.writeHead(status, { "content-type": "application/json" });
        response.end(
          JSON.stringify({
            code: status === 410 ? "project_unavailable" : "event_conflict",
            message: "Mock",
          }),
        );
      },
    );
  },
);
it("production HTTP diagnostic sends exactly one event without batch envelope", async () => {
  await withServer(
    async (endpoint, captured) => {
      await new Metrilark({
        backendKey: KEY,
        endpoint,
        resolver,
        diagnosticToken: DIAGNOSTIC,
      }).send([{ name: "one" }, { name: "two" }]);
      expect(captured).toHaveLength(2);
      expect(
        captured.every(
          (request) =>
            request.headers["x-metrilark-diagnostic"] === DIAGNOSTIC &&
            !("events" in JSON.parse(request.body)),
        ),
      ).toBe(true);
    },
    (request, response) => result(request, response),
  );
});
it.each(["http://untrusted.example/v1/events", "https://untrusted.example/v1/events"])(
  "never follows a redirect to %s with the key",
  async (location) => {
    await withServer(
      async (endpoint, captured) => {
        const report = await new Metrilark({ backendKey: KEY, endpoint, resolver }).send({
          name: "purchase",
        });
        expect(captured).toHaveLength(1);
        expect(report.batches[0]).toMatchObject({ httpStatus: 307, discarded: 1 });
      },
      (_request, response) => {
        response.writeHead(307, { location }).end();
      },
    );
  },
);

/** A throwaway self-signed certificate for localhost, made for this run only. */
function localhostCertificate(): Readonly<{ key: Buffer; cert: Buffer }> {
  const directory = mkdtempSync(join(tmpdir(), "metrilark-sdk-tls-"));
  try {
    execFileSync(
      "openssl",
      [
        "req",
        "-x509",
        "-newkey",
        "ec",
        "-pkeyopt",
        "ec_paramgen_curve:prime256v1",
        "-nodes",
        "-keyout",
        join(directory, "key.pem"),
        "-out",
        join(directory, "cert.pem"),
        "-days",
        "1",
        "-subj",
        "/CN=localhost",
        "-addext",
        "subjectAltName=DNS:localhost",
      ],
      { stdio: "ignore" },
    );
    return {
      key: readFileSync(join(directory, "key.pem")),
      cert: readFileSync(join(directory, "cert.pem")),
    };
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
}

it("HTTPS keeps the URL hostname for Host and SNI while dialing the resolved address", async () => {
  const { key, cert } = localhostCertificate();
  const seen: { host: string | undefined; servername: string | false | null }[] = [];
  const server = createHttpsServer({ key, cert }, (request, response) => {
    seen.push({ host: request.headers.host, servername: (request.socket as TLSSocket).servername });
    const chunks: Buffer[] = [];
    request.on("data", (chunk: Buffer) => chunks.push(chunk));
    request.on("end", () => {
      result(
        {
          headers: request.headers,
          url: request.url ?? "",
          body: Buffer.concat(chunks).toString(),
        },
        response,
      );
    });
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  const address = server.address();
  if (!address || typeof address === "string") throw new Error("Local TLS server unavailable");
  try {
    const client = new Metrilark({
      backendKey: KEY,
      endpoint: `https://localhost:${address.port}/v1/events`,
      transport: createTransport(async () => ["127.0.0.1"], { ca: cert }),
    });
    const report = await client.send({ name: "purchase" });
    expect(report.batches[0]?.discarded).toBe(0);
    expect(seen).toEqual([{ host: `localhost:${address.port}`, servername: "localhost" }]);
  } finally {
    server.closeAllConnections();
    await new Promise<void>((resolve) => server.close(() => resolve()));
  }
});

it("a TLS handshake slower than the 1 s connect bound still delivers", async () => {
  const { key, cert } = localhostCertificate();
  const tls = createHttpsServer({ key, cert }, (request, response) => {
    const chunks: Buffer[] = [];
    request.on("data", (chunk: Buffer) => chunks.push(chunk));
    request.on("end", () => {
      result(
        {
          headers: request.headers,
          url: request.url ?? "",
          body: Buffer.concat(chunks).toString(),
        },
        response,
      );
    });
  });
  // TCP is accepted at once; the TLS server sees the socket 1.5 s later.
  const delayed = createNetServer((socket) => {
    setTimeout(() => tls.emit("connection", socket), 1_500);
  });
  delayed.listen(0, "127.0.0.1");
  await once(delayed, "listening");
  const address = delayed.address();
  if (!address || typeof address === "string") throw new Error("Local server unavailable");
  try {
    const client = new Metrilark({
      backendKey: KEY,
      endpoint: `https://localhost:${address.port}/v1/events`,
      transport: createTransport(async () => ["127.0.0.1"], { ca: cert }),
    });
    const report = await client.send({ name: "purchase" });
    expect(report.batches[0]?.discarded).toBe(0);
  } finally {
    tls.closeAllConnections();
    await new Promise<void>((resolve) => delayed.close(() => resolve()));
  }
}, 10_000);

it("the deadline timer of a bounded flush does keep the process alive", async () => {
  const timers: NodeJS.Timeout[] = [];
  const realSetTimeout = globalThis.setTimeout;
  const spy = vi
    .spyOn(globalThis, "setTimeout")
    .mockImplementation((handler: () => void, ms?: number) => {
      const timer = realSetTimeout(handler, ms);
      if (ms === 4_321) timers.push(timer);
      return timer;
    });
  try {
    const client = new Metrilark({
      backendKey: KEY,
      endpoint: "https://ingest.example/v1/events",
      transport: async () => ({ status: 503, headers: {}, body: "" }),
    });
    const flushing = client.send({ name: "purchase" }, { timeoutMs: 4_321 });
    expect(timers).toHaveLength(1);
    expect(timers[0]?.hasRef()).toBe(true);
    await flushing;
  } finally {
    spy.mockRestore();
  }
}, 10_000);

it("a retry wait does not keep the process alive", async () => {
  const timers: NodeJS.Timeout[] = [];
  const realSetTimeout = globalThis.setTimeout;
  const spy = vi
    .spyOn(globalThis, "setTimeout")
    .mockImplementation((handler: () => void, ms?: number) => {
      const timer = realSetTimeout(handler, ms);
      if (ms === 15_000) timers.push(timer);
      return timer;
    });
  const controller = new AbortController();
  try {
    const client = new Metrilark({
      backendKey: KEY,
      endpoint: "https://ingest.example/v1/events",
      random: () => 0,
      transport: async () => ({ status: 503, headers: { "retry-after": "15" }, body: "" }),
    });
    const flushing = client.send({ name: "purchase" }, { signal: controller.signal });
    await vi.waitFor(() => {
      expect(timers).toHaveLength(1);
    });
    expect(timers[0]?.hasRef()).toBe(false);
    controller.abort();
    expect((await flushing).requeued).toBe(1);
  } finally {
    spy.mockRestore();
    for (const timer of timers) clearTimeout(timer);
  }
});

it("connection/resolver errors are sanitized even when raw exceptions carry credentials", async () => {
  const input: WireRequest = {
    url: new URL("https://ingest.invalid/v1/events"),
    headers: { Authorization: `Bearer ${KEY}` },
    body: "{}",
    signal: new AbortController().signal,
  };
  await expect(
    createTransport(async () => {
      throw new Error(KEY);
    })(input),
  ).rejects.toThrow("Connection failed");
});
const ingestUrl = process.env.METRILARK_INGEST_URL;
const ingestKey = process.env.METRILARK_INGEST_KEY;
const ingestDeletingKey = process.env.METRILARK_INGEST_KEY_DELETING;
const ingestPausedKey = process.env.METRILARK_INGEST_KEY_PAUSED;
const ingestDiagnostic = process.env.METRILARK_INGEST_DIAGNOSTIC_TOKEN;
const realTimeoutMs = 15_000;
function realClient(
  options: {
    singleton?: boolean;
    invalidKey?: boolean;
    diagnostic?: boolean;
    /** Override diagnostic token; `false` forces the unknown-token negative path. */
    diagnosticToken?: string | false;
    deletingKey?: boolean;
    pausedKey?: boolean;
    retryBudgetMs?: number;
    clock?: ConstructorParameters<typeof Metrilark>[0]["clock"];
    onNotice?: ConstructorParameters<typeof Metrilark>[0]["onNotice"];
    signal?: AbortSignal;
  } = {},
) {
  if (!ingestUrl || !ingestKey)
    throw new Error("Real ingestion needs METRILARK_INGEST_URL and METRILARK_INGEST_KEY");
  if (options.deletingKey && !ingestDeletingKey)
    throw new Error("Real 410 contract needs METRILARK_INGEST_KEY_DELETING");
  if (options.pausedKey && !ingestPausedKey)
    throw new Error("Real quota_exceeded contract needs METRILARK_INGEST_KEY_PAUSED");
  const resolverAddress = process.env.METRILARK_INGEST_RESOLVER_ADDRESS;
  const production = createTransport(resolverAddress ? async () => [resolverAddress] : undefined);
  let calls = 0;
  let firstBody: string | undefined;
  let identicalBodies = true;
  let diagnosticHeader = false;
  let diagnosticSingleton = false;
  let key = ingestKey;
  if (options.invalidKey) key = backendKey(randomInt(1, 2 ** 48 - 1));
  else if (options.deletingKey) key = ingestDeletingKey ?? key;
  else if (options.pausedKey) key = ingestPausedKey ?? key;
  const client = new Metrilark({
    backendKey: key,
    endpoint: ingestUrl,
    retryBudgetMs: options.retryBudgetMs ?? 3_000,
    requestTimeoutMs: 1_500,
    ...(options.diagnostic
      ? {
          diagnosticToken:
            options.diagnosticToken === false
              ? DIAGNOSTIC
              : (options.diagnosticToken ?? ingestDiagnostic ?? DIAGNOSTIC),
        }
      : {}),
    ...(options.clock ? { clock: options.clock } : {}),
    ...(options.onNotice ? { onNotice: options.onNotice } : {}),
    transport: async (request) => {
      calls += 1;
      // Exercise the documented singleton 409 route with the same production TCP transport.
      const body = options.singleton
        ? JSON.stringify((JSON.parse(request.body) as { events: EventInput[] }).events[0])
        : request.body;
      if (firstBody === undefined) firstBody = body;
      else identicalBodies = identicalBodies && firstBody === body;
      diagnosticHeader = request.headers["X-Metrilark-Diagnostic"] !== undefined;
      diagnosticSingleton = !("events" in JSON.parse(body));
      const response = await production({ ...request, body });
      const destination = process.env.METRILARK_SDK_LIVE_EVIDENCE;
      if (destination) {
        const parsed = JSON.parse(body) as EventInput | { events: EventInput[] };
        const events = "events" in parsed ? parsed.events : [parsed];
        if (response.status === 202) {
          const accepted = JSON.parse(response.body) as {
            results: { index: number; status: string; code?: string }[];
          };
          for (const result of accepted.results) {
            if (result.status === "accepted") {
              appendFileSync(
                destination,
                `${JSON.stringify({ outcome: "accepted", event: events[result.index] })}\n`,
                { mode: 0o600 },
              );
            } else if (result.status === "rejected") {
              appendFileSync(
                destination,
                `${JSON.stringify({ outcome: "rejected", event_id: events[result.index]?.event_id, http_status: 202, code: result.code })}\n`,
                { mode: 0o600 },
              );
            }
          }
        } else if (response.status === 400 || response.status === 401 || response.status === 410) {
          // Production transport resolves 410 from headers with an empty body
          // (ADR-0002 §11 / transport.ts); the contractual code is fixed.
          // JSON.parse("") would throw, the client would still accept 410 via
          // onHeaders+catch, and evidence would silently omit project_unavailable.
          const code =
            response.status === 410
              ? "project_unavailable"
              : (JSON.parse(response.body) as { code: string }).code;
          for (const event of events) {
            appendFileSync(
              destination,
              `${JSON.stringify({ outcome: "rejected", event_id: event.event_id, http_status: response.status, code })}\n`,
              { mode: 0o600 },
            );
          }
        }
      }
      return response;
    },
  });
  return {
    client,
    evidence: () => ({ calls, identicalBodies, diagnosticHeader, diagnosticSingleton }),
  };
}
function realEvent(): EventInput & { event_id: string; occurred_at: string } {
  return {
    name: "sdk_conformance",
    event_id: uuidv7(Date.now()),
    occurred_at: new Date().toISOString(),
    properties: { plan: "basic" },
  };
}
describe.skipIf(!ingestUrl || !ingestKey)(
  "real ingestion contracts — runs with METRILARK_INGEST_URL and METRILARK_INGEST_KEY, against the assembled stack after 2-32",
  () => {
    it(
      "accepts a new event using production delivery",
      async () => {
        const { client } = realClient();
        const report = await client.send(realEvent());
        expect(report.batches.map((batch) => batch.httpStatus)).toEqual([202]);
        expect(
          report.batches.flatMap(
            (batch) => batch.response?.results.map((result) => result.status) ?? [],
          ),
        ).toEqual(["accepted"]);
      },
      realTimeoutMs,
    );
    it(
      "recognizes identical event_id and byte-identical body as duplicate",
      async () => {
        const { client, evidence } = realClient({ singleton: true });
        const event = realEvent();
        const first = await client.send(event);
        const second = await client.send(event);
        expect(first.batches[0]?.response?.results[0]?.status).toBe("accepted");
        expect(second.batches[0]?.response?.results[0]?.status).toBe("duplicate");
        expect(typeof first.batches[0]?.response?.results[0]?.accepted_at).toBe("string");
        expect(
          second.batches[0]?.response?.results[0]?.accepted_at ===
            first.batches[0]?.response?.results[0]?.accepted_at,
        ).toBe(true);
        expect(evidence().identicalBodies).toBe(true);
      },
      realTimeoutMs,
    );
    it(
      "returns terminal HTTP 409 for a changed body with the same event_id without retrying",
      async () => {
        const { client, evidence } = realClient({ singleton: true });
        const event = realEvent();
        const first = await client.send(event);
        expect(first.batches[0]?.response?.results[0]?.status).toBe("accepted");
        const before = evidence().calls;
        const conflict = await client.send({ ...event, properties: { plan: "changed" } });
        expect(
          conflict.batches.map((batch) => ({
            status: batch.httpStatus,
            code: batch.code,
            discarded: batch.discarded,
          })),
        ).toEqual([{ status: 409, code: "event_conflict", discarded: 1 }]);
        expect(evidence().calls - before).toBe(1);
      },
      realTimeoutMs,
    );
    it(
      "returns ordered accepted, duplicate, conflict and rejected results within one batch",
      async () => {
        const { client, evidence } = realClient();
        const event = realEvent();
        const report = await client.send([
          event,
          event,
          { ...event, properties: { plan: "changed" } },
          { ...realEvent(), occurred_at: "2020-01-01T00:00:00Z" },
        ]);
        const results = report.batches.flatMap((batch) => batch.response?.results ?? []);
        expect(
          results.map((result) => ({
            index: result.index,
            status: result.status,
            code: result.code,
          })),
        ).toEqual([
          { index: 0, status: "accepted", code: undefined },
          { index: 1, status: "duplicate", code: undefined },
          { index: 2, status: "conflict", code: "event_conflict" },
          { index: 3, status: "rejected", code: "event_too_old" },
        ]);
        expect(report.batches[0]?.discarded).toBe(2);
        expect(evidence().calls).toBe(1);
      },
      realTimeoutMs,
    );
    it(
      "returns terminal HTTP 401 for a well-formed unknown backend key without retrying",
      async () => {
        const { client, evidence } = realClient({ invalidKey: true });
        const report = await client.send(realEvent());
        expect(
          report.batches.map((batch) => ({
            status: batch.httpStatus,
            code: batch.code,
            discarded: batch.discarded,
          })),
        ).toEqual([{ status: 401, code: "unauthorized", discarded: 1 }]);
        expect(evidence().calls).toBe(1);
      },
      realTimeoutMs,
    );
    it(
      "handles a diagnostic singleton with X-Metrilark-Diagnostic",
      async () => {
        // Negative path: force the unknown-token constant even when sdk-live
        // planted an issued token in the environment (3-06 S6).
        const { client, evidence } = realClient({ diagnostic: true, diagnosticToken: false });
        const report = await client.send(realEvent());
        expect(report.batches[0]).toMatchObject({
          httpStatus: 400,
          code: "diagnostic_token_invalid",
          discarded: 1,
        });
        expect(evidence().calls).toBe(1);
        expect(evidence().diagnosticHeader).toBe(true);
        expect(evidence().diagnosticSingleton).toBe(true);
      },
      realTimeoutMs,
    );
    it.skipIf(!ingestDiagnostic)(
      "accepts a diagnostic singleton with an issued X-Metrilark-Diagnostic token",
      async () => {
        const { client, evidence } = realClient({ diagnostic: true });
        const report = await client.send(realEvent());
        expect(report.batches[0]?.httpStatus).toBe(202);
        expect(report.batches[0]?.response?.results[0]?.status).toBe("accepted");
        expect(evidence().diagnosticHeader).toBe(true);
        expect(evidence().diagnosticSingleton).toBe(true);
      },
      realTimeoutMs,
    );
    it(
      // ADR-0002 §11 / lifecycle: 410 project_unavailable stops every client with that key.
      "returns terminal HTTP 410 for a deleting project key and stops every client with that key",
      async () => {
        const notices: Notice[] = [];
        const { client, evidence } = realClient({
          deletingKey: true,
          onNotice: (notice) => notices.push(notice),
        });
        const report = await client.send(realEvent());
        expect(
          report.batches.map((batch) => ({
            status: batch.httpStatus,
            code: batch.code,
            discarded: batch.discarded,
          })),
        ).toEqual([{ status: 410, code: "project_unavailable", discarded: 1 }]);
        expect(client.stopped).toBe(true);
        expect(notices).toEqual([{ type: "discard", count: 1, reason: "project_unavailable" }]);
        const before = evidence().calls;
        if (!ingestDeletingKey || !ingestUrl) throw new Error("deleting key fixture missing");
        await new Metrilark({
          backendKey: ingestDeletingKey,
          endpoint: ingestUrl,
          transport: async () => {
            throw new Error("stopped key must not dial");
          },
        }).send(realEvent());
        expect(evidence().calls).toBe(before);
      },
      realTimeoutMs,
    );
    it(
      // ADR-0002 §11: quota_exceeded waits 300 s, callback first, same bytes on retry.
      // Real wait is replaced by an injectable clock (same seam as unit tests).
      "quota_exceeded preserves bytes and event_id, emits callback, then retries after the 300s wait",
      async () => {
        const waits: number[] = [];
        const notices: Notice[] = [];
        const controller = new AbortController();
        const { client, evidence } = realClient({
          pausedKey: true,
          // Budget must cover the contractual 300 s wait (LIMITS.quotaWaitMs).
          retryBudgetMs: 24 * 60 * 60 * 1_000,
          onNotice: (notice) => notices.push(notice),
          clock: {
            wall: () => Date.now(),
            monotonic: () => performance.now(),
            sleep: async (ms) => {
              waits.push(ms);
              if (waits.length >= 1 && evidence().calls >= 2) controller.abort();
            },
          },
        });
        const event = realEvent();
        const pending = client.send(event, { signal: controller.signal });
        await vi.waitFor(() => {
          expect(notices.some((notice) => notice.type === "quota_exceeded")).toBe(true);
        });
        expect(notices[0]).toEqual({ type: "quota_exceeded", count: 1, waitMs: 300_000 });
        await vi.waitFor(() => {
          expect(waits[0]).toBe(300_000);
        });
        await vi.waitFor(() => {
          expect(evidence().calls).toBeGreaterThanOrEqual(2);
        });
        expect(evidence().identicalBodies).toBe(true);
        await pending;
      },
      realTimeoutMs,
    );
  },
);
