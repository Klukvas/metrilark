import { EventEmitter } from "node:events";
import { beforeEach, expect, it, vi } from "vitest";
import { Metrilark } from "../src/client.js";
import { createTransport } from "../src/transport.js";
import { KEY, DIAGNOSTIC, backendKey } from "./helpers.js";
import type { WireRequest } from "../src/types.js";

type SocketOptions = {
  headers: Record<string, string>;
  signal: AbortSignal;
  lookup: (
    host: string,
    options: unknown,
    callback: (
      error: null,
      result: { address: string; family: number }[] | string,
      family?: number,
    ) => void,
  ) => void;
};
const wire = vi.hoisted(() => ({
  addresses: [] as string[],
  requests: [] as { url: URL; headers: Record<string, string>; body: string }[],
  status: 202,
  code: "",
  refuseAll: false,
  all: true,
  lookupShapes: [] as string[],
}));
function requestMock(
  url: URL,
  options: SocketOptions,
  onResponse: (response: EventEmitter) => void,
): EventEmitter & { end: (body: string) => void } {
  const request = new EventEmitter();
  return Object.assign(request, {
    end: (body: string) =>
      options.lookup(url.hostname, { all: wire.all }, (_error, result, family) => {
        const address = typeof result === "string" ? result : (result[0]?.address ?? "");
        wire.lookupShapes.push(Array.isArray(result) ? "array" : `string/${family}`);
        wire.addresses.push(address);
        queueMicrotask(() => {
          if (wire.refuseAll || address !== "127.0.0.1") {
            request.emit(
              "error",
              Object.assign(new Error("sensitive transport failure"), { code: "ECONNREFUSED" }),
            );
            return;
          }
          wire.requests.push({ url, headers: options.headers, body });
          const response = Object.assign(new EventEmitter(), {
            statusCode: wire.status,
            headers: { "content-type": "application/json" },
            destroy: vi.fn(),
          });
          onResponse(response);
          const event = JSON.parse(body) as { event_id: string; events?: { event_id: string }[] };
          const payload =
            wire.status === 202
              ? {
                  results: (event.events ?? [event]).map((item, index) => ({
                    index,
                    event_id: item.event_id,
                    status: "duplicate",
                  })),
                }
              : { code: wire.code, message: "Mock" };
          response.emit("data", Buffer.from(JSON.stringify(payload)));
          response.emit("end");
        });
      }),
  });
}
vi.mock("node:http", () => ({
  request: (...args: Parameters<typeof requestMock>) => requestMock(...args),
}));
vi.mock("node:https", () => ({
  request: (...args: Parameters<typeof requestMock>) => requestMock(...args),
}));
beforeEach(() => {
  wire.addresses = [];
  wire.requests = [];
  wire.status = 202;
  wire.code = "";
  wire.refuseAll = false;
  wire.all = true;
  wire.lookupShapes = [];
});
const resolver = async () => ["127.0.0.2", "127.0.0.3", "127.0.0.1"];
it.each([true, false])(
  "node:http request boundary honors lookup all=%s and visits every A record",
  async (all) => {
    wire.all = all;
    const client = new Metrilark({
      backendKey: KEY,
      endpoint: "http://localhost:43210/v1/events",
      resolver,
    });
    const report = await client.send({ name: "purchase" });
    expect(wire.addresses).toEqual(["127.0.0.2", "127.0.0.3", "127.0.0.1"]);
    expect(wire.lookupShapes).toEqual(
      Array.from({ length: 3 }, () => (all ? "array" : "string/4")),
    );
    expect(report.batches[0]?.response?.results[0]?.status).toBe("duplicate");
    expect(wire.requests[0]?.url.hostname).toBe("localhost");
    expect(wire.requests[0]?.url.searchParams.get("sdk")).toMatch(/^node\/[0-9]+\.[0-9]+\.[0-9]+$/);
    expect(wire.requests[0]?.headers.Authorization).toBe(`Bearer ${KEY}`);
  },
);
it.each([true, false])(
  "node:https preserves hostname for Node Host/SNI with lookup all=%s",
  async (all) => {
    wire.all = all;
    await new Metrilark({
      backendKey: KEY,
      endpoint: "https://ingest.example/v1/events",
      resolver,
    }).send({ name: "purchase" });
    expect(wire.addresses).toHaveLength(3);
    expect(wire.requests[0]?.url.hostname).toBe("ingest.example");
    expect(wire.lookupShapes).toEqual(
      Array.from({ length: 3 }, () => (all ? "array" : "string/4")),
    );
  },
);
it.each([400, 401, 403, 409, 410, 413, 415])(
  "production transport terminal status%s reaches SDK once without retries",
  async (status) => {
    wire.status = status;
    wire.code = status === 410 ? "project_unavailable" : "invalid_payload";
    const report = await new Metrilark({
      backendKey: backendKey(3000 + status),
      endpoint: "http://localhost/v1/events",
      resolver,
    }).send({ name: "purchase" });
    expect(wire.requests).toHaveLength(1);
    expect(report.batches[0]).toMatchObject({ httpStatus: status, discarded: 1 });
  },
);
it("diagnostic transport keeps raw single-event shape and header on every request", async () => {
  await new Metrilark({
    backendKey: KEY,
    endpoint: "http://localhost/v1/events",
    diagnosticToken: DIAGNOSTIC,
    resolver,
  }).send([{ name: "one" }, { name: "two" }]);
  expect(wire.requests).toHaveLength(2);
  expect(
    wire.requests.every(
      (request) =>
        request.headers["X-Metrilark-Diagnostic"] === DIAGNOSTIC &&
        !("events" in JSON.parse(request.body)),
    ),
  ).toBe(true);
});
it("all A-record failures become one safe ConnectionError", async () => {
  wire.refuseAll = true;
  const request: WireRequest = {
    url: new URL("https://ingest.example/v1/events"),
    headers: {},
    body: "{}",
    signal: new AbortController().signal,
  };
  await expect(createTransport(resolver)(request)).rejects.toThrow("Connection failed");
  expect(wire.addresses).toHaveLength(3);
});
