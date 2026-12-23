import { inspect } from "node:util";
import { expect, it, vi } from "vitest";
import { Metrilark, type ClientOptions } from "../src/client.js";
import type { Notice, Transport } from "../src/types.js";
import { accepted, backendKey, DIAGNOSTIC, KEY, response } from "./helpers.js";

it("sanitizes hostile array access exceptions without reading the thrown prototype, stack, or cause", async () => {
  const hostileError = new Proxy(
    {},
    {
      getPrototypeOf() {
        throw new Error(KEY, { cause: DIAGNOSTIC });
      },
      get() {
        throw new Error(DIAGNOSTIC);
      },
    },
  );
  const inputs = new Proxy([{ name: "purchase" }], {
    get() {
      // A thrown non-Error value is the hostile case under test.
      // eslint-disable-next-line @typescript-eslint/only-throw-error
      throw hostileError;
    },
  });
  const client = new Metrilark({ backendKey: KEY, endpoint: "https://ingest.example/v1/events" });
  let caught: unknown;
  try {
    await client.send(inputs);
  } catch (error) {
    caught = error;
  }
  expect(caught).toBeInstanceOf(Error);
  expect((caught as Error).message).toBe("Invalid events");
  expect(client.pending).toBe(0);
  for (const secret of [KEY, DIAGNOSTIC])
    expect(inspect(caught, { showHidden: true, depth: null })).not.toContain(secret);
});

it.each(["async", "thenable", "throwing_then"] as const)(
  "isolates %s notice rejection including its stack and cause from every output channel",
  async (kind) => {
    const outputs: unknown[] = [];
    const unhandled: unknown[] = [];
    const captureUnhandled = (reason: unknown) => {
      unhandled.push(reason);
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
    const failure = () =>
      new Error(`NOTICE_STACK_${KEY}`, { cause: new Error(`NOTICE_CAUSE_${DIAGNOSTIC}`) });
    let thenObserved = false;
    const onNotice =
      kind === "async"
        ? async () => {
            throw failure();
          }
        : kind === "thenable"
          ? () => ({
              then: (_resolve: unknown, reject: (reason: unknown) => void) => {
                thenObserved = true;
                reject(failure());
              },
            })
          : () => ({
              get then(): never {
                thenObserved = true;
                throw failure();
              },
            });
    try {
      const client = new Metrilark({
        backendKey: KEY,
        endpoint: "https://ingest.example/v1/events",
        transport: async (request) => accepted(request),
        onNotice,
      });
      outputs.push(await client.send({ name: "purchase", properties: { customer: 123_456_789 } }));
      await new Promise<void>((resolve) => setImmediate(resolve));
      await new Promise<void>((resolve) => setImmediate(resolve));
      expect(unhandled).toHaveLength(0);
      if (kind !== "async") expect(thenObserved).toBe(true);
      const aggregate = inspect([...outputs, ...unhandled], { showHidden: true, depth: null });
      for (const secret of [KEY, DIAGNOSTIC, "NOTICE_STACK_", "NOTICE_CAUSE_"])
        expect(aggregate).not.toContain(secret);
    } finally {
      process.off("unhandledRejection", captureUnhandled);
      stderr.mockRestore();
      for (const spy of spies) spy.mockRestore();
    }
  },
);

it("aggregates every public output/error/callback/console channel across credential-bearing error paths", async () => {
  const outputs: unknown[] = [];
  const notices: Notice[] = [];
  const consoleSpies = ["log", "warn", "error", "info", "debug"].map((method) =>
    vi.spyOn(console, method as "log").mockImplementation((...args: unknown[]) => {
      outputs.push(args);
    }),
  );
  const notice = (value: Notice) => {
    notices.push(value);
    throw new Error(`${KEY} ${DIAGNOSTIC}`);
  };
  const base: ClientOptions = {
    backendKey: KEY,
    endpoint: "https://ingest.example/v1/events",
    diagnosticToken: DIAGNOSTIC.toUpperCase(),
    retryBudgetMs: 500,
    random: () => 0.5,
    onNotice: notice,
    transport: async (request) => accepted(request),
  };
  const capture = async (run: () => unknown) => {
    try {
      outputs.push(await run());
    } catch (error) {
      outputs.push(
        error,
        inspect(error, { showHidden: true }),
        error instanceof Error ? error.stack : "unknown",
      );
    }
  };
  try {
    const client = new Metrilark(base);
    outputs.push(
      String(client),
      JSON.stringify(client),
      inspect(client, { showHidden: true, depth: null }),
    );
    for (const options of [
      { ...base, backendKey: `${KEY}\n` },
      { ...base, endpoint: `http://${KEY}/v1/events` },
      { ...base, diagnosticToken: `${DIAGNOSTIC}\r\n${KEY}` },
      { ...base, retryBudgetMs: NaN },
      { ...base, requestTimeoutMs: Infinity },
      {
        ...base,
        get endpoint(): string {
          throw new Error(`${KEY} ${DIAGNOSTIC}`);
        },
      },
    ])
      await capture(() => new Metrilark(options));
    for (const input of [
      { name: KEY },
      { name: "event", business_key: `${KEY}@` },
      { name: "event", url: `mailto:${DIAGNOSTIC}` },
      { name: "event", event_id: KEY },
      { name: "event", event_id: DIAGNOSTIC.toUpperCase() },
      { name: "event", properties: { value: KEY.repeat(10) } },
      {
        get name(): string {
          throw new Error(`${KEY} ${DIAGNOSTIC}`);
        },
      },
    ])
      await capture(() => client.track(input));
    await capture(() => client.send({ name: "test", event_id: KEY }));
    await capture(() =>
      new Metrilark({
        ...base,
        clock: {
          wall: () => {
            throw new Error(KEY);
          },
          monotonic: () => 0,
          sleep: async () => {},
        },
      }).track({ name: "test" }),
    );
    await capture(() =>
      new Metrilark({
        ...base,
        randomBytes: () => {
          throw new Error(DIAGNOSTIC);
        },
      }).track({ name: "test" }),
    );
    const transports: Transport[] = [
      async () => {
        throw Object.assign(new Error(KEY), { headers: { authorization: KEY }, token: DIAGNOSTIC });
      },
      async () => response(400, { code: KEY, message: DIAGNOSTIC }),
      async () => response(202, { results: [{ index: 0, event_id: KEY, status: "duplicate" }] }),
      async (request) => {
        const body = JSON.parse(request.body);
        return response(202, {
          results: [
            {
              index: 0,
              event_id: body.event_id,
              status: "duplicate",
              code: "business_key_duplicate",
              original_event_id: DIAGNOSTIC.toUpperCase(),
            },
          ],
        });
      },
      async (request) => {
        const body = JSON.parse(request.body);
        return {
          status: 202,
          headers: {},
          body: JSON.stringify({
            results: [
              {
                index: 0,
                event_id: body.event_id,
                status: "duplicate",
                code: "business_key_duplicate",
                original_event_id: KEY,
              },
            ],
          }).replace(KEY, KEY.replace("m", "\\u006d")),
        };
      },
      async (request) => {
        const body = JSON.parse(request.body);
        return {
          status: 202,
          headers: {},
          body: JSON.stringify({
            results: [
              {
                index: 0,
                event_id: body.event_id,
                status: "duplicate",
                code: "business_key_duplicate",
                original_event_id: DIAGNOSTIC.toUpperCase(),
              },
            ],
          }).replace(DIAGNOSTIC.toUpperCase(), DIAGNOSTIC.toUpperCase().replace("M", "\\u004d")),
        };
      },
      async () => response(429, { code: "quota_exceeded", message: KEY }, { "retry-after": "300" }),
      async () => response(429, { code: DIAGNOSTIC }),
      async () => response(503, { code: "temporarily_unavailable", message: DIAGNOSTIC }),
      async () => ({
        status: 400,
        headers: {},
        get body(): string {
          throw new Error(`${KEY} ${DIAGNOSTIC}`);
        },
      }),
    ];
    for (const transport of transports)
      await capture(() =>
        new Metrilark({ ...base, transport }).send({
          name: "test",
          properties: { note: "PRIVATE_PAYLOAD_CANARY" },
        }),
      );
    await capture(() =>
      new Metrilark({
        ...base,
        random: () => {
          throw new Error(KEY);
        },
        transport: async () => response(503),
      }).send({ name: "test" }),
    );
    await capture(() =>
      new Metrilark({
        ...base,
        retryBudgetMs: 2000,
        clock: {
          wall: Date.now,
          monotonic: () => 0,
          sleep: async () => {
            throw new Error(DIAGNOSTIC);
          },
        },
        transport: async () => response(503),
      }).send({ name: "test" }),
    );
    await capture(() =>
      new Metrilark({
        ...base,
        backendKey: backendKey(9999),
        transport: async () => response(410, { message: KEY, token: DIAGNOSTIC }),
      }).send({ name: "test" }),
    );
    outputs.push(notices);
  } finally {
    for (const spy of consoleSpies) spy.mockRestore();
  }
  const aggregate = inspect(outputs, { showHidden: true, depth: null }) + JSON.stringify(outputs);
  for (const secret of [KEY, DIAGNOSTIC, DIAGNOSTIC.toUpperCase(), "PRIVATE_PAYLOAD_CANARY"])
    expect(aggregate).not.toContain(secret);
  expect(notices.length).toBeGreaterThan(4);
});
