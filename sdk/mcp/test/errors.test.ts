import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { startHarness, type Harness } from "./harness.js";
import type { ToolReply } from "./mcp-client.js";
import { PROJECT, TOKEN, type Reply } from "./mock-api.js";

const args = { project_id: PROJECT, to: "2026-12-29" };
const text = (reply: ToolReply) => reply.content.map((part) => part.text).join("\n");

let harness: Harness;
beforeEach(async () => {
  harness = await startHarness();
});
afterEach(async () => {
  await harness.close();
  vi.restoreAllMocks();
});

async function failWith(...replies: Reply[]): Promise<string> {
  harness.api.next.push(...replies);
  const reply = await harness.client.call("get_overview", args);
  expect(reply.isError).toBe(true);
  return text(reply);
}

const limited = (retryAfter: string): Reply => ({
  status: 429,
  headers: { "retry-after": retryAfter },
  body: { code: "rate_limited" },
});

describe("API errors", () => {
  it("explains an expired or revoked token", async () => {
    expect(await failWith({ status: 401, body: { code: "unauthorized" } })).toBe(
      "Read token expired or revoked — create a new one in the panel.",
    );
  });

  it("points at the organization on 403", async () => {
    const message = await failWith({ status: 403, body: { code: "not_member" } });
    expect(message).toContain("not_member");
    expect(message).toContain("METRILARK_ORG");
  });

  it("passes the allowed period and field codes of a 422 back", async () => {
    const message = await failWith({
      status: 422,
      body: {
        code: "range_too_large",
        message: "internal wording",
        details: {
          fields: [{ path: "query.from", code: "period_too_long" }],
          allowed_period: { from: "2026-12-01", to: "2026-12-29" },
        },
      },
    });
    expect(message).toBe(
      "The API rejected the request (range_too_large). Fields: query.from: period_too_long. " +
        "Allowed period: from=2026-12-01 to=2026-12-29; retry with these dates.",
    );
  });

  it("honours Retry-After once and succeeds", async () => {
    harness.api.next.push(limited("5"));
    const reply = await harness.client.call("get_overview", args);
    expect(reply.isError).toBeUndefined();
    expect(harness.sleeps).toEqual([5000]);
    expect(harness.api.seen).toHaveLength(2);
  });

  it("gives up after the second 429", async () => {
    expect(await failWith(limited("5"), limited("7"))).toBe(
      "Rate limited by the API. Try again in 7 s.",
    );
    expect(harness.api.seen).toHaveLength(2);
  });

  it("does not wait out a long Retry-After", async () => {
    expect(await failWith(limited("3600"))).toContain("3600 s");
    expect(harness.sleeps).toEqual([]);
    expect(harness.api.seen).toHaveLength(1);
  });

  it.each([
    [{ status: 404, body: { code: "not_found" } }, "Not found"],
    [{ status: 409, body: { code: "project_deleting" } }, "project_deleting"],
    [{ status: 503, body: { code: "reports_restoring" } }, "reports_restoring"],
    [{ status: 500, body: "<html>stack trace at db.internal</html>" }, "HTTP 500, code unknown"],
    [{ status: 200, body: "<html>login</html>" }, "not JSON"],
    [{ status: 200, body: { unexpected: true } }, "does not match the expected contract"],
    [{ status: 302, headers: { location: "http://127.0.0.1:1/" } }, "Could not reach the API"],
  ])("maps %j to a short message", async (reply, expected) => {
    const message = await failWith(reply);
    expect(message).toContain(expected);
    expect(message).not.toContain("db.internal");
  });

  it("times out", async () => {
    await harness.close();
    harness = await startHarness({ timeoutMs: 50 });
    expect(await failWith({ delayMs: 500 })).toBe("The API did not answer within 50 ms.");
  });
});

describe("the token", () => {
  it("never reaches tool output, the protocol stream or stderr", async () => {
    const stderr = vi.spyOn(process.stderr, "write");
    const leaks: Reply[] = [
      { status: 401, body: { code: "unauthorized", message: TOKEN } },
      { status: 422, body: { code: TOKEN, details: { fields: [{ path: TOKEN, code: TOKEN }] } } },
      { status: 500, body: TOKEN },
      { body: TOKEN },
      {
        body: {
          period: { from: "2026-12-01", to: "2026-12-02" },
          data: { metrics: [], note: TOKEN },
        },
      },
    ];
    for (const leak of leaks) {
      harness.api.next.push(leak);
      expect(text(await harness.client.call("get_overview", args))).not.toContain(TOKEN);
    }
    expect(harness.client.received.join("\n")).not.toContain(TOKEN);
    expect(stderr.mock.calls.join("\n")).not.toContain(TOKEN);
  });
});
