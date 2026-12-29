import { PassThrough } from "node:stream";
import { serveStdio, StdioServerTransport } from "@modelcontextprotocol/server/stdio";
import type { ClientOptions } from "../src/api/client.js";
import { serverFactory } from "../src/server.js";
import { connectClient } from "./mcp-client.js";
import { ORG, startMockApi, TOKEN } from "./mock-api.js";

/** 2026-12-29 11:30 UTC is already 2026-12-30 in the fixture project's timezone. */
export const NOW = new Date("2026-12-29T11:30:00Z");

export async function startHarness(options: ClientOptions = {}) {
  const api = await startMockApi();
  const toServer = new PassThrough();
  const fromServer = new PassThrough();
  const sleeps: number[] = [];
  const config = { apiOrigin: api.url, token: TOKEN, organizationId: ORG };
  const handle = serveStdio(
    serverFactory(config, {
      now: () => NOW,
      sleep: (ms: number) => {
        sleeps.push(ms);
        return Promise.resolve();
      },
      ...options,
    }),
    { transport: new StdioServerTransport(toServer, fromServer) },
  );
  const client = await connectClient(toServer, fromServer);
  return {
    api,
    client,
    sleeps,
    async close() {
      await handle.close();
      await api.close();
    },
  };
}
export type Harness = Awaited<ReturnType<typeof startHarness>>;
