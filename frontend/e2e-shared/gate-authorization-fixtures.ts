import { randomUUID } from "node:crypto";
import { expect, type APIRequestContext, type Page, type Response } from "@playwright/test";
import { z } from "zod";
import { gateInvitationRole } from "./gate-harness-actions";
import { GATE_ACTION_TIMEOUT, gateResponseDuring, withGateActionDiagnostics } from "./gate-action-diagnostics";
import type { GateOrganization } from "./gate-fixtures";
import { gateMailLink, loadGateTokenWithoutClick } from "./gate-token-pages";

/** A new recipient per scenario; no fixed vector account or shared membership. */
export async function inviteGateAdmin(owner: Page, member: Page, request: APIRequestContext, org: GateOrganization, origin: string): Promise<string> {
  const email = `gate-admin-${randomUUID()}@example.com`;
  return withGateActionDiagnostics("admin invitation", [owner, member], async (step) => {
    await step("open owner team", () => owner.goto(`${org.path}/team`, { timeout: GATE_ACTION_TIMEOUT }));
    await step("fill invitation email", () => owner.getByLabel("Email приглашения", { exact: true }).fill(email, { timeout: GATE_ACTION_TIMEOUT }));
    await step("select invitation admin role", () => gateInvitationRole(owner).selectOption("admin", { timeout: GATE_ACTION_TIMEOUT }));
    await step("submit invitation", async () => {
      const response = await gateResponseDuring(owner, `/api/v1/orgs/${org.id}/invitations`, () => owner.getByRole("button", { name: "Отправить приглашение", exact: true }).click({ timeout: GATE_ACTION_TIMEOUT }));
      expect(response.status()).toBe(201);
    });
    await step("invitation recipient visible", () => expect(owner.getByText(`Адрес получателя: ${email}`, { exact: true })).toBeVisible({ timeout: GATE_ACTION_TIMEOUT }));
    await step("load owned invitation mail", async () => loadGateTokenWithoutClick(member, await gateMailLink(request, origin, email, "/invite"), "/invite", "Открыть приглашение"));
    await step("lookup invitation", async () => {
      const response = await gateResponseDuring(member, "/api/auth/invitations/lookup", () => member.getByRole("button", { name: "Открыть приглашение", exact: true }).click({ timeout: GATE_ACTION_TIMEOUT }));
      expect(response.status()).toBe(200);
    });
    await step("member recipient visible", () => expect(member.getByText(`Получатель: ${email}`, { exact: true })).toBeVisible({ timeout: GATE_ACTION_TIMEOUT }));
    await step("fill new member password", () => member.getByLabel("Новый пароль", { exact: true }).fill("Velvet islands carry amber 42", { timeout: GATE_ACTION_TIMEOUT }));
    await step("repeat new member password", () => member.getByLabel("Повторите пароль", { exact: true }).fill("Velvet islands carry amber 42", { timeout: GATE_ACTION_TIMEOUT }));
    await step("accept invitation", async () => {
      const response = await gateResponseDuring(member, "/api/auth/invitations/accept", () => member.getByRole("button", { name: "Принять приглашение", exact: true }).click({ timeout: GATE_ACTION_TIMEOUT }));
      expect(response.status()).toBe(200);
    });
    await step("member projects navigation", () => expect(member).toHaveURL(`${origin}${org.path}/projects`, { timeout: GATE_ACTION_TIMEOUT }));
    return email;
  });
}

/** Read server authorization state without updating React Query or injecting events. */
export async function gateAuthorization(page: Page, org: GateOrganization): Promise<{ readonly version: number; readonly role: string | null }> {
  const response = await page.request.get("/api/session");
  expect(response.status()).toBe(200);
  const sessionSchema = z.object({ authz_version: z.number().int().nonnegative(), organizations: z.array(z.object({ id: z.string(), role: z.enum(["owner", "admin", "viewer"]) })) }).safeParse(await response.json().catch(() => null));
  if (!sessionSchema.success) throw new Error("Owned server authorization shape invalid; session diagnostics withheld");
  const session = sessionSchema.data;
  return { version: session.authz_version, role: session.organizations.find((entry) => entry.id === org.id)?.role ?? null };
}

/** Observe only the application's own session requests; never inject a refresh. */
export function observeGateAuthorization(page: Page, org: GateOrganization): { read(): Promise<readonly { readonly version: number; readonly role: string | null }[]>; stop(): void } {
  const pending: Promise<{ readonly version: number; readonly role: string | null } | null>[] = [];
  const observe = (response: Response): void => {
    if (new URL(response.url()).pathname !== "/api/session" || response.request().method() !== "GET") return;
    // Start reading before navigation can discard the protocol response body.
    pending.push(response.json().then((body: unknown) => {
      const parsed = z.object({ authz_version: z.number().int().nonnegative(), organizations: z.array(z.object({ id: z.string(), role: z.enum(["owner", "admin", "viewer"]) })) }).safeParse(body);
      return response.status() === 200 && parsed.success
        ? { version: parsed.data.authz_version, role: parsed.data.organizations.find((entry) => entry.id === org.id)?.role ?? null }
        : null;
    }).catch(() => null));
  };
  page.on("response", observe);
  return { read: async () => (await Promise.all(pending)).filter((entry) => entry !== null), stop: () => page.off("response", observe) };
}

/** Confirm the legitimate password challenge and explicitly retry the action. */
export async function completeGateStepUp(page: Page, password: string): Promise<void> {
  await withGateActionDiagnostics("password step-up", [page], async (step) => {
    const dialog = page.getByRole("dialog", { name: "Подтвердите действие", exact: true });
    await step("fill reauth password", () => dialog.getByLabel("Пароль", { exact: true }).fill(password, { timeout: GATE_ACTION_TIMEOUT }));
    await step("confirm password reauth", async () => {
      const response = await gateResponseDuring(page, "/api/auth/reauth", () => dialog.getByRole("button", { name: "Подтвердить", exact: true }).click({ timeout: GATE_ACTION_TIMEOUT }));
      expect(response.status()).toBe(200);
    });
    await step("retry protected action", () => dialog.getByRole("button", { name: "Повторить", exact: true }).click({ timeout: GATE_ACTION_TIMEOUT }));
  });
}
