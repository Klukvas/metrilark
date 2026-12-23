// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, renderHook, waitFor } from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { createApiClient } from "@/lib/api/client";
import type { components } from "@/lib/api/schema.gen";
import { CacheEpoch } from "@/lib/query/epoch";
import { queryKeys, type ProjectRef } from "@/lib/query/keys";
import { ServicesContext, type AppServices } from "@/lib/services";
import { updateProjectSettings, usePropertyKeys, useProjectSettings } from "@/lib/settings/settings-queries";

import { errors } from "../../fixtures/dto/errors";
import { propertyKeyRegistry } from "../../fixtures/dto/property-keys";
import { settingsWithDomains, settingsWithoutDomains } from "../../fixtures/dto/project-settings";

afterEach(() => { cleanup(); });

type ProjectSettings = components["schemas"]["ProjectSettings"];

const PROJECT: ProjectRef = { organizationId: "org_01j3tw4000e00800000000005h", projectId: "prj_01j3tw4000e008000000000051" };
const SETTINGS_PATH = `/api/v1/orgs/${PROJECT.organizationId}/projects/${PROJECT.projectId}/settings`;

interface Sent {
  readonly method: string;
  readonly path: string;
  readonly search: string;
  readonly ifMatch: string | null;
}

const caseById = (id: string) => {
  const found = errors.cases.find((item) => item.id === id);
  if (!found) throw new Error(`Missing ${id}`);
  return found;
};

const settingsAnswer = (settings: ProjectSettings, etag: string | null = `"${settings.config_version}"`) =>
  Response.json(settings, { headers: etag === null ? {} : { ETag: etag } });

/** `answers` are consumed in order; the last one repeats. */
function setup(answers: readonly (() => Response)[]) {
  const sent: Sent[] = [];
  const fetchImpl = vi.fn((request: Request) => {
    const url = new URL(request.url);
    sent.push({ method: request.method, path: url.pathname, search: url.search, ifMatch: request.headers.get("If-Match") });
    const answer = answers[Math.min(sent.length - 1, answers.length - 1)];
    return Promise.resolve(answer ? answer() : Response.json({}));
  });
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const services: AppServices = { api: createApiClient(fetchImpl, "https://app.test/api"), queryClient, epoch: new CacheEpoch(), csrfTokenRef: { current: null }, loseAccess: vi.fn() };
  const wrapper = ({ children }: { readonly children: ReactNode }) => <ServicesContext value={services}><QueryClientProvider client={queryClient}>{children}</QueryClientProvider></ServicesContext>;
  return { sent, services, queryClient, wrapper };
}

describe("useProjectSettings", () => {
  it("returns the settings with the ETag of the answer", async () => {
    const { wrapper } = setup([() => settingsAnswer(settingsWithDomains, "\"7\"")]);
    const { result } = renderHook(() => useProjectSettings(PROJECT), { wrapper });
    await waitFor(() => expect(result.current.data).toEqual({ settings: settingsWithDomains, etag: "\"7\"" }));
  });

  it.each([["missing", null], ["malformed", "W/\"7\", \"8\""]] as const)("a %s ETag falls back to the quoted config_version", async (_name, etag) => {
    const { wrapper } = setup([() => settingsAnswer(settingsWithDomains, etag)]);
    const { result } = renderHook(() => useProjectSettings(PROJECT), { wrapper });
    await waitFor(() => expect(result.current.data?.etag).toBe("\"7\""));
  });
});

describe("updateProjectSettings", () => {
  const saved: ProjectSettings = { ...settingsWithDomains, config_version: 8, domains: ["example.com"] };

  it("sends the ETag as If-Match and stores the answer with its new ETag", async () => {
    const { sent, services, queryClient } = setup([() => settingsAnswer(saved, "\"8\"")]);
    await expect(updateProjectSettings(services, PROJECT, "\"7\"", { domains: ["example.com"] })).resolves.toEqual({ settings: saved, etag: "\"8\"" });
    expect(sent).toEqual([{ method: "PATCH", path: SETTINGS_PATH, search: "", ifMatch: "\"7\"" }]);
    expect(queryClient.getQueryData(queryKeys.projectSettings(PROJECT))).toEqual({ settings: saved, etag: "\"8\"" });
  });

  it("412: throws version_conflict and reads the settings again", async () => {
    const conflict = caseById("err-settings-version-conflict");
    const { sent, services, wrapper } = setup([
      () => settingsAnswer(settingsWithDomains),
      () => Response.json(conflict.response, { status: conflict.status }),
      () => settingsAnswer(saved),
    ]);
    const { result } = renderHook(() => useProjectSettings(PROJECT), { wrapper });
    await waitFor(() => expect(result.current.data?.etag).toBe("\"7\""));
    await act(async () => {
      await expect(updateProjectSettings(services, PROJECT, "\"7\"", { domains: ["shop.example.com"] })).rejects.toMatchObject({ status: 412, code: "version_conflict" });
    });
    await waitFor(() => expect(result.current.data).toEqual({ settings: saved, etag: "\"8\"" }));
    expect(sent.map((item) => item.method)).toEqual(["GET", "PATCH", "GET"]);
  });

  it("428: throws precondition_required without repeating the save or reading again", async () => {
    const required = caseById("err-settings-precondition-required");
    const { sent, services, queryClient } = setup([() => Response.json(required.response, { status: required.status })]);
    queryClient.setQueryData(queryKeys.projectSettings(PROJECT), { settings: settingsWithoutDomains, etag: "\"1\"" });
    await expect(updateProjectSettings(services, PROJECT, "\"1\"", { domains: [] })).rejects.toMatchObject({ status: 428, code: "precondition_required" });
    await new Promise((resolve) => setTimeout(resolve, 10));
    expect(sent).toHaveLength(1);
    expect(queryClient.getQueryData(queryKeys.projectSettings(PROJECT))).toEqual({ settings: settingsWithoutDomains, etag: "\"1\"" });
  });
});

describe("usePropertyKeys", () => {
  it("reads the registry of one environment under its own key", async () => {
    const { sent, wrapper, queryClient } = setup([() => Response.json(propertyKeyRegistry)]);
    const scope = { ...PROJECT, environment: "staging" as const };
    const { result } = renderHook(() => usePropertyKeys(scope), { wrapper });
    await waitFor(() => expect(result.current.data).toEqual(propertyKeyRegistry));
    expect(sent).toEqual([{ method: "GET", path: `/api/v1/orgs/${PROJECT.organizationId}/projects/${PROJECT.projectId}/properties`, search: "?environment=staging", ifMatch: null }]);
    expect(queryClient.getQueryData(queryKeys.propertyKeys(scope))).toEqual(propertyKeyRegistry);
  });
});
