import { beforeEach, describe, expect, it } from "vitest";

import type { components } from "@/lib/api/schema.gen";
import { MOCK_CSRF_TOKEN, MOCK_ORG_ID, mockSession } from "@/mocks/data";
import { readState, writeState } from "@/mocks/state";
import { nextLocalMidnight } from "@/mocks/timezone";
import { createMockFetch } from "@/mocks/transport";

type Schemas = components["schemas"];
const initial = readState();
const fetchMock = createMockFetch();
const project = initial.projects[MOCK_ORG_ID]?.items[0];
if (!project) throw new Error("Shared project fixture missing");
const keyPath = `/v1/orgs/${MOCK_ORG_ID}/projects/${project.id}/keys`;

function request(method: string, path: string, body?: unknown): Promise<Response> {
  return fetchMock(new Request(`http://localhost/api${path}`, {
    method, headers: { "Content-Type": "application/json", "X-CSRF-Token": MOCK_CSRF_TOKEN },
    ...(body === undefined ? {} : { body: JSON.stringify(body) }),
  }));
}

beforeEach(() => { writeState(initial); });

describe("mock management transport", () => {
  it("requires reauthentication, creates only on explicit retry, and stores key metadata only", async () => {
    const body = { name: "Backend service", environment: "production" };
    const denied = await request("POST", keyPath, body);
    expect(denied.status).toBe(403);
    expect(await denied.json()).toMatchObject({ code: "reauth_required" });
    expect(await (await request("GET", keyPath)).json()).toEqual({ items: [] });

    const reauthenticated = await request("POST", "/auth/reauth", { password: "Test-only password phrase" });
    expect(reauthenticated.status).toBe(200);
    // Reauth must not replay the pending key mutation in the transport.
    expect(await (await request("GET", keyPath)).json()).toEqual({ items: [] });

    const created = await request("POST", keyPath, body);
    expect(created.status).toBe(201);
    const result = await created.json() as Schemas["BackendKeyCreated"];
    expect(result.secret).toMatch(/^mlk_prod_sk_/);
    const listed = await (await request("GET", keyPath)).json() as Schemas["BackendKeyList"];
    expect(listed.items).toEqual([result.key]);
    expect(JSON.stringify(listed)).not.toContain(result.secret);
    expect(JSON.stringify(readState())).not.toContain(result.secret);

    expect((await request("POST", "/auth/login", { email: mockSession.user.email, password: "Test-only password phrase" })).status).toBe(200);
    expect((await request("POST", keyPath, body)).status).toBe(403);
  });

  it.each([false, true])("transfers ownership and respects keep_owner_role=%s", async (keepOwnerRole) => {
    const target: Schemas["Member"] = {
      user_id: "usr_01j3tw4000e00800000000002b", email: "colleague@example.com", user_deleted: false,
      role: "viewer", joined_at: "2026-11-14T10:00:00Z",
    };
    writeState({ ...initial, members: { ...initial.members, [MOCK_ORG_ID]: { items: [...(initial.members[MOCK_ORG_ID]?.items ?? []), target] } } });
    expect((await request("POST", `/v1/orgs/${MOCK_ORG_ID}/transfer-ownership`, { user_id: target.user_id, keep_owner_role: keepOwnerRole })).status).toBe(204);
    const members = await (await request("GET", `/v1/orgs/${MOCK_ORG_ID}/members`)).json() as Schemas["MemberList"];
    expect(members.items.find((item) => item.user_id === target.user_id)?.role).toBe("owner");
    expect(members.items.find((item) => item.user_id === mockSession.user.id)?.role).toBe(keepOwnerRole ? "owner" : "admin");
    const session = await (await request("GET", "/session")).json() as Schemas["CurrentSession"];
    expect(session.organizations.find((item) => item.id === MOCK_ORG_ID)?.role).toBe(keepOwnerRole ? "owner" : "admin");
  });

  it("schedules a timezone change for the next local midnight instead of switching at once, as the server does", async () => {
    const projectPath = `/v1/orgs/${MOCK_ORG_ID}/projects/${project.id}`;
    // MOCK_NOW is 2026-11-14T10:00Z, noon in Kyiv (UTC+2): the next midnight there is 22:00Z.
    expect(project.timezone).toBe("Europe/Kyiv");
    const scheduled = await (await request("PATCH", projectPath, { timezone: "America/Los_Angeles" })).json() as Schemas["Project"];
    expect(scheduled.timezone).toBe("Europe/Kyiv");
    expect(scheduled.timezone_change).toEqual({ timezone: "America/Los_Angeles", effective_at: "2026-11-14T22:00:00Z" });
    const listed = await (await request("GET", `/v1/orgs/${MOCK_ORG_ID}/projects`)).json() as Schemas["ProjectList"];
    expect(listed.items.find((item) => item.id === project.id)?.timezone_change?.timezone).toBe("America/Los_Angeles");

    const cancelled = await (await request("PATCH", projectPath, { timezone: "Europe/Kyiv" })).json() as Schemas["Project"];
    expect(cancelled).toMatchObject({ timezone: "Europe/Kyiv", timezone_change: null });
  });

  it("keeps a scheduled timezone change when only the name changes", async () => {
    const projectPath = `/v1/orgs/${MOCK_ORG_ID}/projects/${project.id}`;
    await request("PATCH", projectPath, { timezone: "Asia/Tokyo" });
    const renamed = await (await request("PATCH", projectPath, { name: "Renamed" })).json() as Schemas["Project"];
    expect(renamed).toMatchObject({ name: "Renamed", timezone: "Europe/Kyiv", timezone_change: { timezone: "Asia/Tokyo" } });
  });

  it("keeps the domains a new project is created with, as the API stores them", async () => {
    const projectsPath = `/v1/orgs/${MOCK_ORG_ID}/projects`;
    const created = await request("POST", projectsPath, { name: "Shop", timezone: "Etc/UTC", domains: ["WWW.Shop.Example.com.", "blog.example.org"] });
    expect(created.status).toBe(201);
    const { id } = await created.json() as Schemas["Project"];
    const settings = await (await request("GET", `${projectsPath}/${id}/settings`)).json() as Schemas["ProjectSettings"];
    expect(settings.domains).toEqual(["shop.example.com", "blog.example.org"]);
  });

  it("refuses a new project's domain at its index, as the API does", async () => {
    const refused = await request("POST", `/v1/orgs/${MOCK_ORG_ID}/projects`, { name: "Shop", timezone: "Etc/UTC", domains: ["shop.example.com", "localhost"] });
    expect(refused.status).toBe(422);
    expect(await refused.json()).toMatchObject({ code: "validation_failed", details: { fields: [{ path: "/domains/1", code: "domain_single_label" }] } });
  });

  it("refuses a timezone that is not one, at creation and on update", async () => {
    const projectsPath = `/v1/orgs/${MOCK_ORG_ID}/projects`;
    const unsupported = { code: "validation_failed", details: { fields: [{ path: "/timezone", code: "timezone_unsupported" }] } };
    const updated = await request("PATCH", `${projectsPath}/${project.id}`, { timezone: "Mars/Olympus" });
    expect(updated.status).toBe(422);
    expect(await updated.json()).toMatchObject(unsupported);
    const created = await request("POST", projectsPath, { name: "Shop", timezone: "Mars/Olympus" });
    expect(created.status).toBe(422);
    expect(await created.json()).toMatchObject(unsupported);
    const listed = await (await request("GET", projectsPath)).json() as Schemas["ProjectList"];
    expect(listed.items.find((item) => item.id === project.id)?.timezone_change ?? null).toBeNull();
  });

  it("finds the next local midnight on both sides of a DST switch", () => {
    // Los Angeles leaves DST at 02:00 on 2026-11-01: midnight before it is UTC-7, after it UTC-8.
    expect(nextLocalMidnight("America/Los_Angeles", new Date("2026-11-01T06:30:00Z"))).toBe("2026-11-01T07:00:00Z");
    expect(nextLocalMidnight("America/Los_Angeles", new Date("2026-11-01T10:00:00Z"))).toBe("2026-11-02T08:00:00Z");
    expect(nextLocalMidnight("Etc/UTC", new Date("2026-11-14T23:59:59Z"))).toBe("2026-11-15T00:00:00Z");
  });
});
