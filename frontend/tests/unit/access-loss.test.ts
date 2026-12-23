import { QueryClient } from "@tanstack/react-query";
import { describe, expect, it, vi } from "vitest";

import { KNOWN_ERROR_CODES } from "@/lib/api/error-codes";
import { accessLossOf, ApiError, toApiError } from "@/lib/api/errors";
import { CacheEpoch, guardEpoch, StaleEpochError } from "@/lib/query/epoch";
import { createAuthzTracker, handleAccessLoss } from "@/lib/session/access-loss";

describe("accessLossOf (решение 0-14)", () => {
  it.each([
    [401, "unauthorized", "session_ended"],
    [403, "not_member", "not_member"],
    [403, "insufficient_role", null],
    [403, "csrf_invalid", null],
    [403, "reauth_required", null],
    [404, "not_found", null],
    [409, "project_deleting", null],
  ] as const)("HTTP %i %s → %s", (status, code, expected) => {
    expect(accessLossOf(new ApiError(status, code, code))).toBe(expected);
  });

  it("ignores errors that are not API errors", () => {
    expect(accessLossOf(new Error("network"))).toBeNull();
  });
});

describe("toApiError", () => {
  it("keeps a known code and maps an unknown one to `unknown`", () => {
    expect(toApiError(403, { code: "not_member", message: "m" }, KNOWN_ERROR_CODES).code).toBe("not_member");
    expect(toApiError(400, { code: "brand_new_code", message: "m" }, KNOWN_ERROR_CODES).code).toBe("unknown");
    expect(toApiError(502, "<html>", KNOWN_ERROR_CODES).code).toBe("unknown");
  });
});

describe("handleAccessLoss", () => {
  function deps() {
    const queryClient = new QueryClient();
    queryClient.setQueryData(["org", "org_x", "projects"], { items: [] });
    return { queryClient, epoch: new CacheEpoch(), navigate: vi.fn(), announce: vi.fn() };
  }

  it("clears the cache, advances the epoch, tells other tabs and goes to login on 401", async () => {
    const d = deps();
    await handleAccessLoss("session_ended", d);
    expect(d.queryClient.getQueryCache().getAll()).toHaveLength(0);
    expect(d.epoch.current()).toBe(1);
    expect(d.announce).toHaveBeenCalledWith({ type: "logout" });
    expect(d.navigate).toHaveBeenCalledWith("/login");
  });

  it("keeps the page's path and query as the login's return address (QA D-10)", async () => {
    const d = { ...deps(), currentPath: "/o/org_1/settings/audit?from=2026-11-01" };
    await handleAccessLoss("session_ended", d);
    expect(d.navigate).toHaveBeenCalledWith("/login?next=%2Fo%2Forg_1%2Fsettings%2Faudit%3Ffrom%3D2026-11-01");
  });

  it("a hostile current path never reaches the login address", async () => {
    const d = { ...deps(), currentPath: "//evil.example/x" };
    await handleAccessLoss("session_ended", d);
    expect(d.navigate).toHaveBeenCalledWith("/login");
  });

  it("a lost organization or changed access carries no return address", async () => {
    const d = { ...deps(), currentPath: "/o/org_1/team" };
    await handleAccessLoss("not_member", d);
    expect(d.navigate).toHaveBeenCalledWith("/");
  });

  it("a lost organization ends on its own «Нет доступа» page, not on `/` where the next organization could loop", async () => {
    const id = "org_01j3tw4000e00800000000005h";
    const d = { ...deps(), currentPath: `/o/${id}/p/prj_x/overview?from=2026-11-01` };
    d.queryClient.setQueryData(["session"], { organizations: [{ id, name: "Кофейня" }] });
    await handleAccessLoss("not_member", d);
    expect(d.navigate).toHaveBeenCalledWith("/no-access");
  });

  it("writes nothing about the lost organization to any storage, and its address carries no id or name", async () => {
    const setItem = vi.fn();
    const store = { setItem, getItem: vi.fn(() => null), removeItem: vi.fn(), clear: vi.fn(), key: vi.fn(), length: 0 };
    vi.stubGlobal("window", { sessionStorage: store, localStorage: store });
    vi.stubGlobal("sessionStorage", store);
    vi.stubGlobal("localStorage", store);
    const id = "org_01j3tw4000e00800000000005h";
    const d = { ...deps(), currentPath: `/o/${id}/team` };
    d.queryClient.setQueryData(["session"], { organizations: [{ id, name: "Кофейня" }] });
    try {
      await handleAccessLoss("not_member", d);
    } finally {
      vi.unstubAllGlobals();
    }
    expect(setItem).not.toHaveBeenCalled();
    expect(JSON.stringify(vi.mocked(d.navigate).mock.calls)).not.toMatch(/Кофейня|org_/u);
  });

  it("leaves the page on a change of access", async () => {
    const d = deps();
    await handleAccessLoss("access_changed", d);
    expect(d.announce).toHaveBeenCalledWith({ type: "access_changed" });
    expect(d.navigate).toHaveBeenCalledWith("/");
  });

  // A removal reaches the open tab as a 403 not_member or as a session answer
  // with a new authz_version; whichever arrives first, the person is told.
  describe("a member removed while an organization page is open", () => {
    const id = "org_01j3tw4000e00800000000005h";
    const other = "org_01j3tw4000e00800000000006h";
    const sessionWith = (organizations: readonly { id: string; name: string }[]) => ({ authz_version: 8, organizations });

    it("the session answer first: a new authz_version without the open organization ends on «Нет доступа» and tells other tabs which one", async () => {
      const d = { ...deps(), currentPath: `/o/${id}/billing` };
      d.queryClient.setQueryData(["session"], sessionWith([]));
      await handleAccessLoss("access_changed", d);
      expect(d.navigate).toHaveBeenCalledWith("/no-access");
      expect(d.queryClient.getQueryCache().getAll()).toHaveLength(0);
      expect(d.announce).toHaveBeenCalledWith({ type: "access_changed", lostOrganizationId: id });
    });

    it("the 403 first: not_member for the open organization ends on the same «Нет доступа» and tells other tabs which one", async () => {
      const d = { ...deps(), currentPath: `/o/${id}/billing`, isDeniedOrganization: (organizationId: string) => organizationId === id };
      d.queryClient.setQueryData(["session"], sessionWith([{ id, name: "Кофейня" }]));
      await handleAccessLoss("not_member", d);
      expect(d.navigate).toHaveBeenCalledWith("/no-access");
      expect(d.announce).toHaveBeenCalledWith({ type: "access_changed", lostOrganizationId: id });
    });

    it("a 403 for another organization met on this page names no organization to other tabs", async () => {
      const d = { ...deps(), currentPath: `/o/${id}/billing`, isDeniedOrganization: (organizationId: string) => organizationId === other };
      d.queryClient.setQueryData(["session"], sessionWith([{ id, name: "Кофейня" }]));
      await handleAccessLoss("not_member", d);
      expect(d.announce).toHaveBeenCalledWith({ type: "access_changed" });
    });

    it("with other organizations left, the answer without the open one ends on «Нет доступа» and names nothing", async () => {
      const d = { ...deps(), currentPath: `/o/${id}/p/prj_x/overview` };
      d.queryClient.setQueryData(["session"], sessionWith([{ id: other, name: "Пекарня" }]));
      await handleAccessLoss("access_changed", d);
      expect(vi.mocked(d.navigate).mock.calls).toEqual([["/no-access"]]);
    });

    it("a changed role in the open organization keeps `/` and names no organization to other tabs", async () => {
      const d = { ...deps(), currentPath: `/o/${id}/billing` };
      d.queryClient.setQueryData(["session"], sessionWith([{ id, name: "Кофейня" }]));
      await handleAccessLoss("access_changed", d);
      expect(d.navigate).toHaveBeenCalledWith("/");
      expect(d.announce).toHaveBeenCalledWith({ type: "access_changed" });
    });

    it("off an organization page a person with no organizations left goes to `/`, the way to the create form", async () => {
      const d = { ...deps(), currentPath: "/account" };
      d.queryClient.setQueryData(["session"], sessionWith([]));
      await handleAccessLoss("access_changed", d);
      expect(d.navigate).toHaveBeenCalledWith("/");
    });

    it("with no session in the cache there is no evidence of the loss and the change keeps `/`", async () => {
      const d = { ...deps(), currentPath: `/o/${id}/billing` };
      await handleAccessLoss("access_changed", d);
      expect(d.navigate).toHaveBeenCalledWith("/");
      expect(d.announce).toHaveBeenCalledWith({ type: "access_changed" });
    });
  });

  // The tab that only hears another tab's notice: its own older session proves
  // nothing, the organization the other tab found gone and its own page decide.
  describe("a tab that hears another tab's notice", () => {
    const id = "org_01j3tw4000e00800000000005h";
    const other = "org_01j3tw4000e00800000000006h";

    it("on the lost organization: «Нет доступа», the cache wiped, nothing echoed", async () => {
      const d = { ...deps(), currentPath: `/o/${id}/team` };
      d.queryClient.setQueryData(["session"], { authz_version: 7, organizations: [{ id, name: "Кофейня" }] });
      await handleAccessLoss("access_changed", d, { fromOtherTab: true, lostOrganizationId: id });
      expect(d.navigate).toHaveBeenCalledWith("/no-access");
      expect(d.queryClient.getQueryCache().getAll()).toHaveLength(0);
      expect(d.announce).not.toHaveBeenCalled();
    });

    it("on another organization's page: `/` as before", async () => {
      const d = { ...deps(), currentPath: `/o/${other}/projects` };
      await handleAccessLoss("access_changed", d, { fromOtherTab: true, lostOrganizationId: id });
      expect(d.navigate).toHaveBeenCalledWith("/");
    });

    it("outside an organization: `/` as before", async () => {
      const d = { ...deps(), currentPath: "/account" };
      await handleAccessLoss("access_changed", d, { fromOtherTab: true, lostOrganizationId: id });
      expect(d.navigate).toHaveBeenCalledWith("/");
    });

    it("a role change (no organization named) on that organization's page: `/`", async () => {
      const d = { ...deps(), currentPath: `/o/${id}/team` };
      d.queryClient.setQueryData(["session"], { authz_version: 7, organizations: [] });
      await handleAccessLoss("access_changed", d, { fromOtherTab: true });
      expect(d.navigate).toHaveBeenCalledWith("/");
    });
  });

  it("does not echo a notice that came from another tab", async () => {
    const d = deps();
    await handleAccessLoss("session_ended", d, { fromOtherTab: true });
    expect(d.announce).not.toHaveBeenCalled();
    expect(d.navigate).toHaveBeenCalledWith("/login");
  });
});

describe("createAuthzTracker", () => {
  it("reports a change only after the first answer", () => {
    const changed = createAuthzTracker();
    expect(changed(3)).toBe(false);
    expect(changed(3)).toBe(false);
    expect(changed(4)).toBe(true);
    expect(changed(4)).toBe(false);
  });
});

describe("guardEpoch", () => {
  it("passes a result of the current generation through", async () => {
    const epoch = new CacheEpoch();
    const run = guardEpoch(epoch, () => Promise.resolve("fresh"));
    await expect(run({ signal: new AbortController().signal })).resolves.toBe("fresh");
  });

  it("discards a result that arrives after the epoch moved", async () => {
    const epoch = new CacheEpoch();
    let release: (value: string) => void = () => undefined;
    const run = guardEpoch(epoch, () => new Promise<string>((resolve) => (release = resolve)));
    const pending = run({ signal: new AbortController().signal });
    epoch.advance();
    release("stale");
    await expect(pending).rejects.toBeInstanceOf(StaleEpochError);
  });
});
