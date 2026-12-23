import ids from "@fixtures/vectors/ids.json";
import { describe, expect, it, vi } from "vitest";

import { ingestOriginFrom } from "@/lib/integration/ingest-origin";
import { SDK_RELEASE } from "@/lib/integration/sdk-release";
import { buildSnippet } from "@/lib/integration/snippets";

import { Metrilark, type ClientOptions, type WireRequest, type WireResponse } from "../../../sdk/server-ts/src/index";

import { SERVER_PROJECT, runSnippet, sdkPackage, snippetTypeErrors } from "./support/snippet-module";

/**
 * The server snippet compiles against the `@metrilark/server` sources and,
 * run as written, sends through the real `Metrilark` class (4-03 S2). Only the
 * network is replaced: the SDK takes a `transport`, so the test hands one in.
 */

function vector(id: string): string {
  const found = [...ids.public_ids, ...ids.secret_keys].find((item) => item.id === id && item.valid);
  if (found === undefined) throw new Error(`The shared identifier vector ${id} is missing`);
  return found.input;
}

const INGEST = ingestOriginFrom({ METRILARK_INGEST_ORIGIN: "https://ingest.example.com" });
const PUBLIC_ID = vector("pk-prod-zero");
const BACKEND_KEY = vector("sk-prod-zero");
const DIAGNOSTIC_TOKEN = vector("dt-prod");
const serverPackage = sdkPackage("server-ts");

function snippetCode(withDiagnosticToken: boolean): string {
  const snippet = buildSnippet("server", { publicId: PUBLIC_ID, ingestOrigin: INGEST, withDiagnosticToken });
  if (snippet === null) throw new Error("No server snippet");
  return snippet.code;
}

function accepted(request: WireRequest): WireResponse {
  const body = JSON.parse(request.body) as { event_id: string } | { events: { event_id: string }[] };
  const events = "events" in body ? body.events : [body];
  const results = events.map((event, index) => ({ index, event_id: event.event_id, status: "accepted", accepted_at: "2026-11-11T10:00:00Z" }));
  return { status: 202, headers: { "content-type": "application/json" }, body: JSON.stringify({ results }) };
}

/** Runs the snippet with `env` as `process.env`; returns what reached the network. */
async function runServerSnippet(code: string, env: Readonly<Record<string, string>>): Promise<readonly WireRequest[]> {
  const requests: WireRequest[] = [];
  const transport = vi.fn((request: WireRequest) => {
    requests.push(request);
    return Promise.resolve(accepted(request));
  });
  class NetworklessMetrilark extends Metrilark {
    constructor(options: ClientOptions) {
      super({ ...options, transport });
    }
  }
  await runSnippet(code, { "@metrilark/server": { Metrilark: NetworklessMetrilark } }, { process: { env } });
  return requests;
}

describe("the SDK release of the server snippet", () => {
  it("is the version of sdk/server-ts and says whether it is in npm", () => {
    expect(SDK_RELEASE.server.packageName).toBe(serverPackage.name);
    expect(SDK_RELEASE.server.version).toBe(serverPackage.version);
    expect(SDK_RELEASE.server.isPublished).toBe(serverPackage.private !== true);
  });
});

describe("server snippet", () => {
  it.each([false, true])("compiles against the @metrilark/server sources (diagnostic token: %s)", (withDiagnosticToken) => {
    expect(snippetTypeErrors(snippetCode(withDiagnosticToken), SERVER_PROJECT)).toEqual([]);
  });

  it("sends one event to ingest with the backend key from the environment", async () => {
    const requests = await runServerSnippet(snippetCode(false), { METRILARK_BACKEND_KEY: BACKEND_KEY });
    expect(requests).toHaveLength(1);
    const [request] = requests;
    expect(`${request?.url.origin}${request?.url.pathname}`).toBe(`${INGEST}/v1/events`);
    expect(request?.url.searchParams.get("sdk")).toBe(`node/${serverPackage.version}`);
    expect(request?.headers.Authorization).toBe(`Bearer ${BACKEND_KEY}`);
    expect(request?.headers).not.toHaveProperty("X-Metrilark-Diagnostic");
  });

  it("marks the request as a diagnostic check with the token from the environment", async () => {
    const requests = await runServerSnippet(snippetCode(true), { METRILARK_BACKEND_KEY: BACKEND_KEY, METRILARK_DIAGNOSTIC_TOKEN: DIAGNOSTIC_TOKEN });
    expect(requests).toHaveLength(1);
    expect(requests[0]?.headers["X-Metrilark-Diagnostic"]).toBe(DIAGNOSTIC_TOKEN);
    expect(requests[0]?.headers.Authorization).toBe(`Bearer ${BACKEND_KEY}`);
  });

  it.each([
    ["the backend key", false, {}],
    ["the diagnostic token", true, { METRILARK_BACKEND_KEY: BACKEND_KEY }],
  ])("stops before sending when %s is not configured", async (_name, withDiagnosticToken, env) => {
    await expect(runServerSnippet(snippetCode(withDiagnosticToken), env)).rejects.toThrow(/METRILARK_(BACKEND_KEY|DIAGNOSTIC_TOKEN)/);
  });
});
