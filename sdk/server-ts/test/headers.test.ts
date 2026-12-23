import { EventEmitter } from "node:events";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { Metrilark } from "../src/index.js";
import { NON_RETRY_STATUSES } from "../src/limits.js";
import { backendKey as makeKey } from "./helpers.js";
import type { Notice } from "../src/types.js";

// Mock only the HTTP socket boundary: send() uses the production Node transport.
const wire = vi.hoisted(() => ({
  status: 410,
  complete: false,
  bodies: [] as string[],
  responses: [] as { destroy: ReturnType<typeof vi.fn<() => void>> }[],
}));
vi.mock("node:http", () => ({
  request: (
    _url: URL,
    options: { signal: AbortSignal },
    onResponse: (response: EventEmitter) => void,
  ) => {
    const request = new EventEmitter();
    let active: { destroy: ReturnType<typeof vi.fn<() => void>> } | undefined;
    options.signal.addEventListener(
      "abort",
      () => {
        active?.destroy();
        request.emit("error", new Error("aborted"));
      },
      { once: true },
    );
    return Object.assign(request, {
      end: (body: string) => {
        wire.bodies.push(body);
        queueMicrotask(() => {
          const response = Object.assign(new EventEmitter(), {
            statusCode: wire.status,
            headers: {},
            destroy: vi.fn(),
          });
          active = response;
          wire.responses.push(response);
          onResponse(response);
          response.emit(
            "data",
            Buffer.from(wire.complete ? JSON.stringify({ code: "diagnostic_token_invalid" }) : "{"),
          );
          if (wire.complete) response.emit("end"); // Otherwise the body never finishes.
        });
      },
    });
  },
}));
beforeEach(() => {
  wire.bodies = [];
  wire.responses = [];
  wire.complete = false;
  vi.useFakeTimers();
});
afterEach(() => {
  vi.useRealTimers();
});

it.each(NON_RETRY_STATUSES)(
  "honors HTTP %s headers with a hung body through public send",
  async (status) => {
    wire.status = status;
    const notices: Notice[] = [];
    const backendKey = makeKey(status + 1000);
    const options = {
      backendKey,
      endpoint: "http://127.0.0.1/v1/events",
      retryBudgetMs: 1000,
      requestTimeoutMs: 100,
      random: () => 0.5,
      onNotice: (notice: Notice) => notices.push(notice),
    };
    const client = new Metrilark(options);
    const pending = client.send({ name: "first" });
    await vi.advanceTimersByTimeAsync(0);
    if (status === 410) expect(client.stopped).toBe(true);
    await vi.advanceTimersByTimeAsync(1000);
    const report = await pending;
    expect(report.batches[0]?.httpStatus).toBe(status);
    expect(report.batches[0]?.discarded).toBe(1);
    expect(notices).toEqual([
      { type: "discard", count: 1, reason: status === 410 ? "project_unavailable" : "http_error" },
    ]);
    expect(wire.bodies).toHaveLength(1);
    expect(wire.responses.every((response) => response.destroy.mock.calls.length > 0)).toBe(true);
    if (status === 410) {
      expect(client.stopped).toBe(true);
      client.track({ name: "next" });
      await client.flush();
      await new Metrilark(options).send({ name: "recreated" });
      expect(wire.bodies).toHaveLength(1);
    } else {
      const next = client.send({ name: "next" });
      await vi.advanceTimersByTimeAsync(100);
      await next;
      expect(wire.bodies).toHaveLength(2);
      expect(
        JSON.parse(wire.bodies[1] ?? "").events.map((event: { name: string }) => event.name),
      ).toEqual(["next"]);
    }
  },
);

it.each([202, 503])(
  "does not ACK HTTP %s headers without a complete body through send",
  async (status) => {
    wire.status = status;
    const client = new Metrilark({
      backendKey: makeKey(8),
      endpoint: "http://127.0.0.1/v1/events",
      retryBudgetMs: 1000,
      requestTimeoutMs: 100,
      random: () => 0.5,
    });
    const pending = client.send({ name: "purchase" });
    await vi.advanceTimersByTimeAsync(1000);
    const report = await pending;
    expect(report.batches.every((batch) => batch.response === undefined)).toBe(true);
    expect(report.batches.reduce((count, batch) => count + batch.discarded, 0)).toBe(1);
    expect(wire.bodies.length).toBeGreaterThan(1);
    expect(new Set(wire.bodies).size).toBe(1);
    expect(client.stopped).toBe(false);
  },
);

it("preserves complete diagnostic 400 metadata through the production transport", async () => {
  wire.status = 400;
  wire.complete = true;
  const client = new Metrilark({
    backendKey: makeKey(9),
    endpoint: "http://127.0.0.1/v1/events",
    diagnosticToken: "mlk_prod_dt_hwx03h2yfeej0rfmmf4b0zjx34smsjtg0",
  });
  const report = await client.send({ name: "check" });
  expect(report.batches[0]).toEqual({
    httpStatus: 400,
    code: "diagnostic_token_invalid",
    discarded: 1,
  });
  await client.send({ name: "ordinary" });
  expect(JSON.parse(wire.bodies[0] ?? "")).not.toHaveProperty("events");
  expect(JSON.parse(wire.bodies[1] ?? "").events[0].name).toBe("ordinary");
});
