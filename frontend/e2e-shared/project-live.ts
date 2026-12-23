import { expect, type APIRequestContext } from "@playwright/test";
import { z } from "zod";

import type { DemoStand } from "./report-live-flow";

/**
 * Projects a live journey makes in the demo organization and removes again
 * (4-03 S8), through the API as the logged-in demo owner: the request shares
 * the page's session cookie, and unsafe methods carry the dashboard's Origin,
 * as a browser sends it, and the session's CSRF token.
 * Removal is `requestProjectDeletion` after a step-up with the demo password,
 * so no journey leaves a project for the next spec to see.
 */

const sessionSchema = z.object({ csrf_token: z.string().min(1) }).passthrough();
const projectSchema = z.object({ id: z.string().regex(/^prj_[0-9a-z]{26}$/), name: z.string() }).passthrough();

export type LiveProject = z.infer<typeof projectSchema>;

/** Headers of an unsafe request: the API admits it only from the dashboard's own origin. */
export async function unsafeHeaders(request: APIRequestContext): Promise<Record<string, string>> {
  const base = process.env.METRILARK_LIVE_BASE_URL;
  if (!base) throw new Error("METRILARK_LIVE_BASE_URL is missing: run on the local staging stand");
  const response = await request.get("/api/session");
  expect(response.status(), "getSession").toBe(200);
  return { Origin: new URL(base).origin, "X-CSRF-Token": sessionSchema.parse(await response.json()).csrf_token };
}

/** `createProject` in the demo organization. */
export async function createLiveProject(request: APIRequestContext, stand: DemoStand, input: { readonly name: string; readonly domains?: readonly string[] }): Promise<LiveProject> {
  const response = await request.post(`/api/v1/orgs/${stand.organization}/projects`, {
    headers: await unsafeHeaders(request),
    data: { name: input.name, timezone: "Etc/UTC", ...(input.domains ? { domains: input.domains } : {}) },
  });
  expect(response.status(), `createProject: ${await response.text()}`).toBe(201);
  return projectSchema.parse(await response.json());
}

/** Step-up with the demo password, then `requestProjectDeletion`: the project closes at once. */
export async function deleteLiveProject(request: APIRequestContext, stand: DemoStand, projectId: string): Promise<void> {
  const reauth = await request.post("/api/auth/reauth", { headers: await unsafeHeaders(request), data: { password: stand.password } });
  expect(reauth.status(), "reauthenticate").toBe(200);
  const deletion = await request.post(`/api/v1/orgs/${stand.organization}/projects/${projectId}/deletion`, { headers: await unsafeHeaders(request) });
  expect([200, 202], `requestProjectDeletion: ${await deletion.text()}`).toContain(deletion.status());
}

/**
 * Runs `journey` on the project, then deletes it. A failed deletion after a
 * failed journey is logged, not thrown: the journey's own failure is the one
 * the report must show.
 */
export async function withLiveProject(request: APIRequestContext, stand: DemoStand, projectId: string, journey: () => Promise<void>): Promise<void> {
  let failure: { readonly error: unknown } | null = null;
  try {
    await journey();
  } catch (error) {
    failure = { error };
  }
  try {
    await deleteLiveProject(request, stand, projectId);
  } catch (error) {
    if (failure === null) throw error;
    console.error(`deleting the live project ${projectId} after a failed journey also failed`, error);
  }
  if (failure !== null) throw failure.error;
}
