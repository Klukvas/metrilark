/** Speaks newline-delimited JSON-RPC, the way an MCP client does over stdio. */
import { createInterface } from "node:readline";
import type { Readable, Writable } from "node:stream";

export interface ToolReply {
  readonly content: readonly { readonly type: string; readonly text: string }[];
  readonly isError?: boolean;
}

export interface ToolInfo {
  readonly name: string;
  readonly description: string;
  readonly inputSchema: { readonly properties?: Record<string, unknown> };
  readonly annotations?: { readonly readOnlyHint?: boolean };
}

interface Message {
  readonly id?: number;
  readonly result?: unknown;
  readonly error?: { readonly message: string };
}

export async function connectClient(toServer: Writable, fromServer: Readable) {
  const waiting = new Map<number, (message: Message) => void>();
  const received: string[] = [];
  let lastId = 0;
  createInterface({ input: fromServer }).on("line", (line) => {
    received.push(line);
    // Anything on stdout that is not protocol fails the test here.
    const message = JSON.parse(line) as Message;
    if (message.id !== undefined) waiting.get(message.id)?.(message);
  });
  const write = (message: object) => toServer.write(`${JSON.stringify(message)}\n`);

  async function request(method: string, params: object): Promise<unknown> {
    const id = ++lastId;
    const reply = new Promise<Message>((resolve) => waiting.set(id, resolve));
    write({ jsonrpc: "2.0", id, method, params });
    const message = await reply;
    if (message.error !== undefined) throw new Error(message.error.message);
    return message.result;
  }

  await request("initialize", {
    protocolVersion: "2025-06-18",
    capabilities: {},
    clientInfo: { name: "test", version: "0" },
  });
  write({ jsonrpc: "2.0", method: "notifications/initialized" });

  return {
    received,
    async listTools(): Promise<readonly ToolInfo[]> {
      const result = (await request("tools/list", {})) as { tools: ToolInfo[] };
      return result.tools;
    },
    async call(name: string, args: object = {}): Promise<ToolReply> {
      return (await request("tools/call", { name, arguments: args })) as ToolReply;
    },
  };
}
export type McpClient = Awaited<ReturnType<typeof connectClient>>;
