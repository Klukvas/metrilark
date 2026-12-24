import { describe, expect, it, vi } from "vitest";
import { Metrilark, type ClientOptions } from "../src/client.js";
import type { EventInput, Notice, WireRequest } from "../src/types.js";
import { KEY, accepted, acceptTransport, backendKey, response } from "./helpers.js";

// 133 UTF-8 bytes (132 code units), including the SDK's schema_version.
const unicode = {
  name: "unicode",
  event_id: "fixed_event_00001",
  occurred_at: "2026-11-14T10:00:00Z",
  properties: { label: "я" },
};

const make = (extra: Partial<ClientOptions> = {}) =>
  new Metrilark({
    backendKey: KEY,
    endpoint: "https://ingest.example/v1/events",
    transport: acceptTransport,
    ...extra,
  });

describe("retained event limits", () => {
  it("keeps the oldest queued events and reports overflow without payload", async () => {
    const notices: Notice[] = [];
    const requests: WireRequest[] = [];
    const client = make({
      maxQueueEvents: 2,
      onNotice: (notice) => notices.push(notice),
      transport: async (request) => {
        requests.push(request);
        return accepted(request);
      },
    });
    const first = client.track({ name: "first" });
    const second = client.track({ name: "second" });
    const dropped = client.track({ name: "private_overflow", properties: { secret: KEY } });
    expect(dropped).toBeTypeOf("string");
    expect(client.pending).toBe(2);
    expect(notices).toEqual([{ type: "discard", count: 1, reason: "queue_full" }]);
    const report = await client.flush();
    expect(report.batches[0]?.response?.results.map((event) => event.event_id)).toEqual([
      first,
      second,
    ]);
    expect(requests[0]?.body).not.toContain("private_overflow");
    expect(JSON.stringify(notices)).not.toContain(KEY);
  });

  it.each([{ maxQueueEvents: 2 }, { maxQueueBytes: 266 }])(
    "resolves overflowing sends while running and scheduled delivery occupy %o",
    async (limits) => {
      const started = Promise.withResolvers<undefined>();
      const network = Promise.withResolvers<undefined>();
      const requests: WireRequest[] = [];
      const notices: Notice[] = [];
      const client = make({
        ...limits,
        onNotice: (notice) => notices.push(notice),
        transport: async (request) => {
          requests.push(request);
          started.resolve(undefined);
          await network.promise;
          return accepted(request);
        },
      });
      const running = client.send(unicode);
      await started.promise;
      const scheduled = client.send(unicode);
      const overflow = Array.from({ length: 25 }, () => client.send({ name: "overflow" }));
      let reports: Awaited<ReturnType<Metrilark["send"]>>[] | undefined;
      void Promise.all(overflow).then((result) => {
        reports = result;
      });
      try {
        await vi.waitFor(() => expect(reports).toHaveLength(25), { timeout: 100, interval: 5 });
        expect(reports?.every((report) => report.batches[0]?.discarded === 1)).toBe(true);
        expect(notices).toEqual(
          Array.from({ length: 25 }, () => ({ type: "discard", count: 1, reason: "queue_full" })),
        );
        expect(requests.map((request) => request.signal.aborted)).toEqual([false]);
      } finally {
        network.resolve(undefined);
        await Promise.all([running, scheduled, ...overflow]);
      }
      expect(requests).toHaveLength(2);
      client.track({ name: "after_completion" });
      expect(client.pending).toBe(1);
      await client.flush();
      expect(JSON.parse(requests.at(-1)?.body ?? "").events[0].name).toBe("after_completion");
    },
  );

  it("bounds cleaned compact JSON by UTF-8 bytes and releases bytes after delivery", async () => {
    const notices: Notice[] = [];
    const requests: WireRequest[] = [];
    const client = make({
      maxQueueBytes: 133,
      onNotice: (notice) => notices.push(notice),
      transport: async (request) => {
        requests.push(request);
        return accepted(request);
      },
    });
    client.track({
      ...unicode,
      properties: { ...unicode.properties, email: "person@example.com" },
    });
    expect(client.pending).toBe(1);
    client.track(unicode);
    expect(client.pending).toBe(1);
    expect(notices).toEqual([{ type: "discard", count: 1, reason: "queue_full" }]);
    await client.flush();
    client.track({ ...unicode, properties: { label: "яя" } });
    expect(client.pending).toBe(0);
    client.track(unicode);
    expect(client.pending).toBe(1);
    await client.flush();
    expect(requests).toHaveLength(2);
    expect(requests[1]?.body).toBe(requests[0]?.body);
  });

  it("delivers already queued events when every send event overflows", async () => {
    const client = make({ maxQueueEvents: 1 });
    const existing = client.track({ name: "existing" });
    const report = await client.send({ name: "overflow" });
    expect(report.batches[0]).toEqual({ discarded: 1 });
    expect(report.batches[1]?.response?.results[0]?.event_id).toBe(existing);
    expect(client.pending).toBe(0);
  });

  it.each(["unbounded", "signal", "timeout", "aborted"] as const)(
    "resolves 1000 fully overflowing sends without scheduling delivery or listeners: %s",
    async (bound) => {
      const started = Promise.withResolvers<undefined>();
      const network = Promise.withResolvers<undefined>();
      const controller = new AbortController();
      const requests: WireRequest[] = [];
      const notices: Notice[] = [];
      const client = make({
        maxQueueEvents: 1,
        onNotice: (notice) => notices.push(notice),
        transport: async (request) => {
          requests.push(request);
          started.resolve(undefined);
          await network.promise;
          return accepted(request);
        },
      });
      const running = client.send({ name: "running" });
      await started.promise;
      const listeners = vi.spyOn(AbortSignal.prototype, "addEventListener");
      const options =
        bound === "signal"
          ? { signal: controller.signal }
          : bound === "timeout"
            ? { timeoutMs: 60_000 }
            : bound === "aborted"
              ? { signal: AbortSignal.abort() }
              : {};
      const overflow = Array.from({ length: 1000 }, () =>
        client.send({ name: "overflow" }, options),
      );
      let reports: Awaited<ReturnType<Metrilark["send"]>>[] | undefined;
      void Promise.all(overflow).then((result) => {
        reports = result;
      });
      try {
        expect(listeners.mock.calls).toHaveLength(0);
        await vi.waitFor(() => expect(reports).toHaveLength(1000), { timeout: 100, interval: 5 });
        expect(reports).toEqual(
          Array.from({ length: 1000 }, () => ({ batches: [{ discarded: 1 }] })),
        );
        expect(notices).toHaveLength(1000);
        expect(
          notices.every((notice) => notice.type === "discard" && notice.reason === "queue_full"),
        ).toBe(true);
        expect(requests.map((request) => request.signal.aborted)).toEqual([false]);
      } finally {
        listeners.mockRestore();
        network.resolve(undefined);
        await Promise.all([running, ...overflow]);
      }
      expect(requests).toHaveLength(1);
    },
  );

  it("ends all 1000 earlier bounded flushes at a 5ms shutdown deadline without waiting for the network", async () => {
    const started = Promise.withResolvers<undefined>();
    const network = Promise.withResolvers<undefined>();
    const requests: WireRequest[] = [];
    let networkReleased = false;
    const client = make({
      maxQueueEvents: 1001,
      transport: async (request) => {
        requests.push(request);
        started.resolve(undefined);
        await network.promise;
        networkReleased = true;
        return accepted(request);
      },
    });
    const running = client.send({ name: "running" });
    await started.promise;
    const waiting = Array.from({ length: 1000 }, () =>
      client.send({ name: "waiting" }, { signal: new AbortController().signal }),
    );
    let sentinel: ReturnType<typeof setTimeout> | undefined;
    try {
      // Why no tight clock: how fast flush returns depends on the runner's load. What the
      // deadline guarantees is the order of events: flush has resolved, with an empty
      // report, while the one request is still held by the network and was aborted by
      // the deadline. The 2000 ms sentinel is 400 times the 5 ms deadline: no runner is that
      // slow, but a deadline that stopped being honoured (a timer a thousand times longer,
      // a flush waiting for the network) loses the race instead of passing inside the
      // test's own 10 s timeout.
      const outcome = await Promise.race([
        client.flush({ timeoutMs: 5 }),
        new Promise<"late">((resolve) => {
          sentinel = setTimeout(() => resolve("late"), 2000);
        }),
      ]);
      clearTimeout(sentinel);
      expect(outcome).not.toBe("late");
      const report = outcome;
      expect(networkReleased).toBe(false);
      expect(report).toEqual({ batches: [] });
      expect(requests.map((request) => request.signal.aborted)).toEqual([true]);
      expect((await running).requeued).toBe(1);
      expect((await Promise.all(waiting)).every((result) => result.requeued === 1)).toBe(true);
      expect(client.pending).toBe(1001);
    } finally {
      clearTimeout(sentinel);
      network.resolve(undefined);
      await Promise.all([running, ...waiting]);
    }
    await client.flush();
    expect(client.pending).toBe(0);
  });

  it("cancels the middle bounded flush and its predecessors while later flushes keep their order", async () => {
    const started = Promise.withResolvers<undefined>();
    const network = Promise.withResolvers<undefined>();
    const controllers = [
      new AbortController(),
      new AbortController(),
      new AbortController(),
    ] as const;
    const requests: WireRequest[] = [];
    const client = make({
      transport: async (request) => {
        requests.push(request);
        if (requests.length === 1) {
          started.resolve(undefined);
          await network.promise;
        }
        return accepted(request);
      },
    });
    const running = client.send({ name: "running" });
    await started.promise;
    const first = client.send({ name: "first" }, { signal: controllers[0].signal });
    const middle = client.send({ name: "middle" }, { signal: controllers[1].signal });
    const last = client.send({ name: "last" }, { signal: controllers[2].signal });
    const later = client.send({ name: "later" });
    controllers[1].abort();
    let reports: Awaited<ReturnType<Metrilark["send"]>>[] | undefined;
    void Promise.all([running, first, middle, last, later]).then((result) => {
      reports = result;
    });
    const names = () =>
      requests.flatMap((request) =>
        (JSON.parse(request.body) as { events: { name: string }[] }).events.map(
          (event) => event.name,
        ),
      );
    try {
      await vi.waitFor(() => expect(reports).toHaveLength(5), { timeout: 100, interval: 5 });
      expect(reports?.map((report) => report.requeued ?? 0)).toEqual([1, 1, 1, 0, 0]);
      expect(names()).toEqual(["running", "last", "later"]);
      expect(client.pending).toBe(3);
      await client.flush();
      expect(names()).toEqual(["running", "last", "later", "running", "first", "middle"]);
      expect(client.pending).toBe(0);
    } finally {
      network.resolve(undefined);
      controllers.forEach((controller) => controller.abort());
      await Promise.all([running, first, middle, last, later]);
    }
  });

  it("stops an earlier same-stack send before transport when shutdown is already aborted", async () => {
    const transport = vi.fn(() => new Promise<never>(() => undefined));
    const client = make({ transport });
    const earlier = client.send({ name: "earlier" });
    const shutdown = client.flush({ signal: AbortSignal.abort() });
    const [earlierReport, shutdownReport] = await Promise.all([earlier, shutdown]);
    expect(transport).not.toHaveBeenCalled();
    expect(earlierReport).toEqual({ batches: [], requeued: 1 });
    expect(shutdownReport).toEqual({ batches: [] });
    expect(client.pending).toBe(1);
  });

  it.each(["active", "waiting"] as const)(
    "honors %s signal cancellation when another listener stops event propagation",
    async (position) => {
      const controller = new AbortController();
      controller.signal.addEventListener("abort", (event) => event.stopImmediatePropagation());
      const started = Promise.withResolvers<undefined>();
      const network = Promise.withResolvers<undefined>();
      const client = make({
        transport: async (request) => {
          started.resolve(undefined);
          await network.promise;
          return accepted(request);
        },
      });
      const running = client.send(
        { name: "running" },
        position === "active" ? { signal: controller.signal } : {},
      );
      await started.promise;
      const waiting =
        position === "waiting"
          ? client.send({ name: "waiting" }, { signal: controller.signal })
          : undefined;
      controller.abort();
      let reports: Awaited<ReturnType<Metrilark["send"]>>[] | undefined;
      const deliveries = waiting ? [running, waiting] : [running];
      void Promise.all(deliveries).then((result) => {
        reports = result;
      });
      try {
        await vi.waitFor(() => expect(reports).toHaveLength(deliveries.length), {
          timeout: 100,
          interval: 5,
        });
        expect(reports?.every((report) => report.requeued === 1)).toBe(true);
        expect(client.pending).toBe(position === "waiting" ? 2 : 1);
      } finally {
        network.resolve(undefined);
        await Promise.all(deliveries);
      }
    },
  );

  it("keeps send's delivery report when a synchronous warning callback flushes", async () => {
    let callbackFlush: ReturnType<Metrilark["flush"]> | undefined;
    const client = make({
      maxQueueEvents: 1,
      onNotice: (notice) => {
        if (notice.type === "numeric_identifier_warning") callbackFlush = client.flush();
      },
    });
    const report = await client.send({ name: "purchase", properties: { reference: 123_456_789 } });
    expect(report.batches[0]?.response?.results).toHaveLength(1);
    expect(await callbackFlush).toEqual({ batches: [] });
  });

  it("keeps admitted events in send's report when its overflow notice callback flushes", async () => {
    let callbackFlush: ReturnType<Metrilark["flush"]> | undefined;
    const client = make({
      maxQueueEvents: 1,
      onNotice: (notice) => {
        if (notice.type === "discard") callbackFlush = client.flush();
      },
    });
    const report = await client.send([{ name: "admitted" }, { name: "overflow" }]);
    expect(report.batches[0]).toEqual({ discarded: 1 });
    expect(report.batches[1]?.response?.results).toHaveLength(1);
    expect(await callbackFlush).toEqual({ batches: [] });
  });

  it("reserves the entire captured flush until its last batch settles", async () => {
    const started = Promise.withResolvers<undefined>();
    const network = Promise.withResolvers<undefined>();
    let calls = 0;
    const client = make({
      maxQueueEvents: 101,
      transport: async (request) => {
        calls += 1;
        if (calls === 2) {
          started.resolve(undefined);
          await network.promise;
        }
        return accepted(request);
      },
    });
    const running = client.send(Array.from({ length: 101 }, () => ({ name: "original" })));
    await started.promise;
    try {
      client.track({ name: "overflow" });
      expect(client.pending).toBe(0);
    } finally {
      network.resolve(undefined);
      await running;
    }
    client.track({ name: "after_completion" });
    expect(client.pending).toBe(1);
    await client.flush();
  });

  it.each([{ maxQueueEvents: 1 }, { maxQueueBytes: 133 }])(
    "keeps the reservation across abort and requeue with %o",
    async (limits) => {
      const started = Promise.withResolvers<undefined>();
      const controller = new AbortController();
      const requests: WireRequest[] = [];
      const client = make({
        ...limits,
        transport: async (request) => {
          requests.push(request);
          if (requests.length > 1) return accepted(request);
          started.resolve(undefined);
          return new Promise<never>(() => undefined);
        },
      });
      const running = client.send(unicode, { signal: controller.signal });
      await started.promise;
      client.track(unicode);
      expect(client.pending).toBe(0);
      controller.abort();
      expect((await running).requeued).toBe(1);
      client.track(unicode);
      expect(client.pending).toBe(1);
      await client.flush();
      expect(requests[1]?.body).toBe(requests[0]?.body);
      expect((await client.send(unicode)).batches[0]?.discarded).toBe(0);
    },
  );

  it("validates a whole overflowing batch atomically without notices or retained slots", async () => {
    const notices: Notice[] = [];
    const client = make({ maxQueueEvents: 2, onNotice: (notice) => notices.push(notice) });
    const existing = client.track({ name: "existing" });
    await expect(
      client.send([{ name: "new" }, { name: "overflow" }, { name: "invalid name" }]),
    ).rejects.toThrow("Invalid events");
    expect(client.pending).toBe(1);
    expect(notices).toEqual([]);
    const report = await client.send({ name: "after_invalid" });
    expect(report.batches[0]?.response?.results).toHaveLength(2);
    expect(report.batches[0]?.response?.results[0]?.event_id).toBe(existing);
  });

  it.each([0, 1])(
    "rejects a sparse send with a valid event at index %i without retaining count or bytes",
    async (index) => {
      const notices: Notice[] = [];
      const client = make({
        maxQueueEvents: 1,
        maxQueueBytes: 133,
        onNotice: (notice) => notices.push(notice),
      });
      const sparse = new Array<EventInput>(2);
      sparse[index] = unicode;
      await expect(client.send(sparse)).rejects.toThrow("Invalid events");
      expect(client.pending).toBe(0);
      expect(notices).toEqual([]);
      const report = await client.send(unicode);
      expect(report.batches[0]?.discarded).toBe(0);
      expect(report.batches[0]?.response?.results[0]?.event_id).toBe(unicode.event_id);
      expect(notices).toEqual([]);
    },
  );

  it("still flushes an existing queue for an empty send", async () => {
    const client = make({ maxQueueEvents: 1 });
    const id = client.track({ name: "existing" });
    expect((await client.send([])).batches[0]?.response?.results[0]?.event_id).toBe(id);
    expect(client.pending).toBe(0);
  });

  it.each([400, 202, "retry_budget", "invalid_response"] as const)(
    "admits another event after terminal outcome %s releases count and bytes",
    async (outcome) => {
      const notices: Notice[] = [];
      let accept = false;
      const client = make({
        maxQueueEvents: 1,
        maxQueueBytes: 133,
        retryBudgetMs: 1,
        clock: {
          wall: () => Date.UTC(2026, 10, 14, 10),
          monotonic: () => 0,
          sleep: async () => undefined,
        },
        random: () => 0.5,
        onNotice: (notice) => notices.push(notice),
        transport: async (request) => {
          if (accept) return accepted(request);
          if (outcome === "retry_budget") return response(503);
          if (outcome === "invalid_response") return response(202, {});
          if (outcome === 202) {
            const ack = JSON.parse(accepted(request).body) as { results: unknown[] };
            return response(202, {
              ...ack,
              results: [
                {
                  index: 0,
                  event_id: unicode.event_id,
                  status: "rejected",
                  code: "event_name_blocked",
                },
              ],
            });
          }
          return response(outcome);
        },
      });
      const report = await client.send(unicode);
      expect(report.batches[0]?.discarded).toBe(1);
      if (typeof outcome === "number") expect(report.batches[0]?.httpStatus).toBe(outcome);
      const reason =
        outcome === 400
          ? "http_error"
          : outcome === 202
            ? "event_rejected"
            : outcome === "retry_budget"
              ? "retry_budget_exhausted"
              : "invalid_response";
      expect(notices).toContainEqual({ type: "discard", count: 1, reason });
      accept = true;
      expect((await client.send(unicode)).batches[0]?.discarded).toBe(0);
      expect(
        notices.some((notice) => notice.type === "discard" && notice.reason === "queue_full"),
      ).toBe(false);
    },
  );

  it("discards stopped-key entries without charging capacity or exposing payload", async () => {
    const key = backendKey(8001);
    const notices: Notice[] = [];
    const client = make({
      backendKey: key,
      maxQueueEvents: 1,
      onNotice: (notice) => notices.push(notice),
      transport: async () => response(410),
    });
    await client.send({ name: "first" });
    expect(await client.send([{ name: "secret_a" }, { name: "secret_b" }])).toEqual({
      batches: [{ discarded: 2 }],
    });
    expect(client.pending).toBe(0);
    expect(notices.at(-1)).toEqual({ type: "discard", count: 2, reason: "stopped" });
    expect(JSON.stringify(notices)).not.toContain("secret_a");
    expect(JSON.stringify(notices)).not.toContain(key);
  });

  it.each([0, -1, 0.5, Number.NaN, Infinity, Number.MAX_SAFE_INTEGER + 1])(
    "rejects invalid queue limits %s with the generic configuration error",
    (limit) => {
      expect(() => make({ maxQueueEvents: limit })).toThrow("Invalid SDK configuration");
      expect(() => make({ maxQueueBytes: limit })).toThrow("Invalid SDK configuration");
    },
  );

  it("defaults to at most 1000 retained events", async () => {
    const requests: WireRequest[] = [];
    const client = make({
      transport: async (request) => {
        requests.push(request);
        return accepted(request);
      },
    });
    const report = await client.send(Array.from({ length: 1001 }, () => unicode));
    expect(report.batches[0]).toEqual({ discarded: 1 });
    const events = requests.flatMap(
      (request) => (JSON.parse(request.body) as { events: unknown[] }).events,
    );
    expect(events).toHaveLength(1000);
  });

  it("defaults to 5 MiB of retained event JSON independently of the event-count limit", async () => {
    const requests: WireRequest[] = [];
    const client = make({
      maxQueueEvents: 5_000,
      transport: async (request) => {
        requests.push(request);
        return accepted(request);
      },
    });
    const properties = Object.fromEntries(
      Array.from({ length: 15 }, (_, index) => [`label${index}`, "x".repeat(256)]),
    );
    const report = await client.send(
      Array.from({ length: 2_000 }, () => ({ ...unicode, properties })),
    );
    const events = requests.flatMap(
      (request) => (JSON.parse(request.body) as { events: unknown[] }).events,
    );
    const deliveredBytes = events.reduce<number>(
      (bytes, event) => bytes + Buffer.byteLength(JSON.stringify(event)),
      0,
    );
    expect(events.length).toBeGreaterThan(1_000);
    expect(events.length).toBeLessThan(2_000);
    expect(deliveredBytes).toBeLessThanOrEqual(5_242_880);
    expect(deliveredBytes).toBeGreaterThan(5_242_880 - 16_384);
    expect(report.batches[0]?.discarded).toBe(2_000 - events.length);
  });

  it("releases reservations if delivery fails unexpectedly", async () => {
    let broken = true;
    const client = make({
      maxQueueEvents: 1,
      maxQueueBytes: 133,
      random: () => Number.NaN,
      transport: async (request) => (broken ? response(503) : accepted(request)),
    });
    await expect(client.send(unicode)).rejects.toThrow("Delivery failed");
    broken = false;
    expect((await client.send(unicode)).batches[0]?.discarded).toBe(0);
  });
});
