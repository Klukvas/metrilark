/** End to end: the built server as a child process, spoken to over its stdio. */
import { spawn } from "node:child_process";
import { once } from "node:events";
import { text } from "node:stream/consumers";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { connectClient } from "./mcp-client.js";
import { ORG, PROJECT, startMockApi, TOKEN } from "./mock-api.js";

const entry = fileURLToPath(new URL("../dist/index.js", import.meta.url));

function start(env: Record<string, string>) {
  const child = spawn(process.execPath, [entry], { env, stdio: "pipe" });
  return { child, stderr: text(child.stderr), exit: once(child, "exit") };
}

describe("built server over stdio", () => {
  it("answers a tool call and exits when stdin closes", async () => {
    const api = await startMockApi();
    const { child, stderr, exit } = start({
      METRILARK_API_URL: api.url,
      METRILARK_READ_TOKEN: TOKEN,
      METRILARK_ORG: ORG,
    });
    try {
      const client = await connectClient(child.stdin, child.stdout);
      expect(await client.listTools()).toHaveLength(11);
      const reply = await client.call("get_overview", { project_id: PROJECT });
      expect(reply.isError).toBeUndefined();
      expect(reply.content[0]?.text).toContain("pageviews 150");
      child.stdin.end();
      expect(await exit).toEqual([0, null]);
      expect(await stderr).not.toContain(TOKEN);
    } finally {
      child.kill();
      await api.close();
    }
  });

  it("fails fast on a bad configuration without printing the token", async () => {
    const { child, stderr, exit } = start({ METRILARK_READ_TOKEN: TOKEN });
    const stdout = text(child.stdout);
    expect(await exit).toEqual([1, null]);
    expect(await stderr).toContain("METRILARK_API_URL is required");
    expect(await stderr).not.toContain(TOKEN);
    expect(await stdout).toBe("");
  });
});
