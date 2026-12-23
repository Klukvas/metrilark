import { expect, type APIRequestContext, type Page, type Response, type TestInfo } from "@playwright/test";
import { z } from "zod";
import type { GateIdentity } from "./gate-fixtures";
import { gateSessionDiagnostic } from "./gate-recovery-observation";
import { gateMailLink, loadGateTokenWithoutClick } from "./gate-token-pages";

/** Fresh registration naturally has no reauth freshness; this proof needs no recovery. */
export async function proveGateEmailChange(page: Page, request: APIRequestContext, origin: string, owner: GateIdentity, testInfo: TestInfo): Promise<void> {
  const initialSession = await gateSessionDiagnostic(page);
  expect(initialSession.status, "independent email-change session is authenticated").toBe(200);
  expect(initialSession.response.sessionPresent, "independent email-change session exists").toBe(true);
  expect(initialSession.response.stepUpFreshnessPresent, "new registration requires a real step-up").toBe(false);
  await page.goto("/account");
  const email = `gate-changed-${owner.suffix}@example.com`;
  await page.getByLabel("Новый email", { exact: true }).fill(email);
  await page.getByRole("button", { name: "Отправить письмо подтверждения", exact: true }).click();
  const stepUp = page.getByRole("dialog", { name: "Подтвердите действие", exact: true });
  await stepUp.getByLabel("Пароль", { exact: true }).fill(owner.password);
  await requireCompletedPost(page, "/api/auth/reauth", 200, "email-step-up-statuses", testInfo, async () => {
    await stepUp.getByRole("button", { name: "Подтвердить", exact: true }).click();
    await expect(stepUp.getByRole("button", { name: "Повторить", exact: true })).toBeVisible();
  });
  await stepUp.getByRole("button", { name: "Повторить", exact: true }).click();
  await expect(page.getByRole("button", { name: "Отменить смену email", exact: true })).toBeVisible();
  await loadGateTokenWithoutClick(page, await gateMailLink(request, origin, email, "/confirm-email-change"), "/confirm-email-change", "Подтвердить новый email");
  const previous = await sessionIdentity(page, origin);
  // A full token-page navigation starts with an empty client CSRF store.
  // Observe the application's natural 403/refresh/retry through UI settlement.
  await requireCompletedPost(page, "/api/auth/email/confirm", 204, "email-confirmation-statuses", testInfo, async () => {
    await page.getByRole("button", { name: "Подтвердить новый email", exact: true }).click();
    await expect(page.getByRole("status").filter({ hasText: "Email изменён" })).toBeVisible();
  });
  const current = await sessionIdentity(page, origin);
  expect(current.sessionId !== previous.sessionId, "email confirmation rotates public session identity").toBe(true);
  expect(current.cookie !== previous.cookie, "email confirmation replaces session cookie").toBe(true);
}

/** Record every app response until its UI settles; only the final status is the oracle. */
async function requireCompletedPost(page: Page, path: string, expected: number, attachment: string, testInfo: TestInfo, action: () => Promise<void>): Promise<void> {
  const statuses: number[] = [];
  const observe = (response: Response): void => {
    if (new URL(response.url()).pathname === path && response.request().method() === "POST") statuses.push(response.status());
  };
  page.on("response", observe);
  try {
    await action();
  } finally {
    page.off("response", observe);
    await testInfo.attach(attachment, { body: JSON.stringify({ statuses }), contentType: "application/json" });
    expect(statuses.at(-1) ?? null, "owned email-change action must finish with its required HTTP status").toBe(expected);
  }
}

/** Values stay in memory; assertions and errors never serialize session data. */
async function sessionIdentity(page: Page, origin: string): Promise<{ readonly sessionId: string; readonly cookie: string }> {
  try {
    const response = await page.request.get("/api/session");
    if (response.status() !== 200) throw new Error("Session read failed");
    const parsed = z.object({ session: z.object({ id: z.string().min(1) }) }).safeParse(await response.json());
    if (!parsed.success) throw new Error("Session shape differs");
    const cookies = (await page.context().cookies(origin)).filter((cookie) => cookie.name === "__Host-mlk_session");
    const cookie = cookies[0];
    if (cookies.length !== 1 || !cookie?.value) throw new Error("Session cookie missing or ambiguous");
    return { sessionId: parsed.data.session.id, cookie: cookie.value };
  } catch {
    throw new Error("Email-change session rotation read failed; credential diagnostics withheld");
  }
}
