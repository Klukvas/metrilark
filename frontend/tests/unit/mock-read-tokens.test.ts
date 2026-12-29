import { describe, expect, it } from "vitest";

import { MOCK_CSRF_TOKEN } from "@/mocks/data";
import { createMockFetch } from "@/mocks/transport";

const mockFetch = createMockFetch();
const url = "https://app.test/api/v1/orgs/org_01j3tw4000e00800000000005h/read-tokens";

const create = async (body: unknown) => {
  const answer = await mockFetch(new Request(url, { method: "POST", body: JSON.stringify(body), headers: { "X-CSRF-Token": MOCK_CSRF_TOKEN } }));
  return { status: answer.status, body: (await answer.json()) as { code: string; details?: { fields: { path: string; code: string }[] } } };
};

describe("read token mock", () => {
  // The mock session has not confirmed the password: a valid body gets as far as the step-up.
  it.each([
    [{ name: "" }, "/name", "required"],
    [{ name: "a".repeat(61) }, "/name", "too_long"],
    [{ name: "a\nb" }, "/name", "invalid_format"],
    [{ name: "cli", scope: "write" }, "/", "invalid"],
    [{ name: "cli", expires_at: "tomorrow" }, "/", "invalid"],
    [{ name: "cli", expires_at: "2020-01-01T00:00:00Z" }, "/expires_at", "not_in_future"],
    [{ name: "cli", expires_at: "2999-01-01T00:00:00Z" }, "/expires_at", "too_far"],
  ])("refuses %j before asking for the password", async (input, path, code) => {
    const answer = await create(input);
    expect(answer.status).toBe(422);
    expect(answer.body.details?.fields).toEqual([{ path, code }]);
  });

  it("asks for the password once the body is valid", async () => {
    expect(await create({ name: "cli" })).toMatchObject({ status: 403, body: { code: "reauth_required" } });
  });
});
