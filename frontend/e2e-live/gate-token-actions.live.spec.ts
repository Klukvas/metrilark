import { expect, test, type APIRequestContext, type Page, type TestInfo } from "@playwright/test";
import { registerGateOwner, type GateIdentity } from "../e2e-shared/gate-fixtures";
import { gateSessionDiagnostic, observeGateRecovery } from "../e2e-shared/gate-recovery-observation";
import { proveGateEmailChange } from "../e2e-shared/gate-token-actions";
import { gateMailLink, loadGateTokenWithoutClick } from "../e2e-shared/gate-token-pages";

process.env.PLAYWRIGHT_NO_COPY_PROMPT = "1";

async function registerIndependentOwner(page: Page, request: APIRequestContext, origin: string): Promise<GateIdentity> {
  try {
    return await registerGateOwner(page, request, origin);
  } catch {
    throw new Error("Independent token-scenario registration failed; credential diagnostics withheld");
  }
}

// The confirm ends in a full-page navigation (`window.location.assign("/")`); on a starved VM the next page
// took ~4.5 s to commit, which a bare poll (Playwright's 5 s default) lost by a hair.
const RECOVERY_NAVIGATION_TIMEOUT = 10_000;

/** Both controls use real mail/token pages and strictly require successful recovery. */
async function proveRecovery(page: Page, request: APIRequestContext, origin: string, owner: GateIdentity, active: boolean, testInfo: TestInfo): Promise<void> {
  // The request fixture reads the cookie jar without populating the app's CSRF store.
  const precondition = { sessionCookiePresent: (await page.context().cookies(origin)).some((cookie) => cookie.name === "__Host-mlk_session" && cookie.value.length > 0),
    session: await gateSessionDiagnostic(page) };
  const finishObservation = observeGateRecovery(page);
  try {
    expect(precondition.sessionCookiePresent, "recovery context cookie precondition").toBe(active);
    expect(precondition.session.status, "recovery context session status precondition").toBe(active ? 200 : 401);
    if (active) {
      expect(precondition.session.response.userPresent, "active context has a user").toBe(true);
      expect(precondition.session.response.sessionPresent, "active context has a session").toBe(true);
    }
    await page.goto("/recovery");
    await page.getByLabel("Email", { exact: true }).fill(owner.email);
    await page.getByRole("button", { name: "Восстановить доступ", exact: true }).click();
    await expect(page.getByRole("status").filter({ hasText: "Проверьте почту" })).toBeVisible();
    await loadGateTokenWithoutClick(page, await gateMailLink(request, origin, owner.email, "/recover"), "/recover", "Сохранить новый пароль");
    await page.getByLabel("Новый пароль", { exact: true }).fill(owner.password);
    await page.getByLabel("Повторите пароль", { exact: true }).fill(owner.password);
    await page.getByRole("button", { name: "Сохранить новый пароль", exact: true }).click();
    // Settle on navigation or a completed failed action. No synthetic POST/retry,
    // CSRF injection, storage edits or timer wait can repair the active-session path.
    await expect.poll(async () => new URL(page.url()).pathname !== "/recover"
      || await page.getByRole("button", { name: "Сохранить новый пароль", exact: true }).isEnabled(), { timeout: RECOVERY_NAVIGATION_TIMEOUT }).toBe(true);
    await expect.poll(() => new URL(page.url()).pathname, { timeout: RECOVERY_NAVIGATION_TIMEOUT }).not.toBe("/recover");
  } catch {
    // Browser/native errors can contain token fragments or password arguments.
    throw new Error("Owned recovery did not complete; see credential-free recovery diagnostics");
  } finally {
    const observation = await finishObservation();
    await testInfo.attach("recovery-diagnostics", { body: JSON.stringify({ precondition, ...observation }), contentType: "application/json" });
    // 403 is diagnostic evidence only; it never replaces the required HTTP 200.
    expect(observation.confirmResponses.at(-1)?.status ?? null, "explicit recovery confirmation must finish with HTTP 200").toBe(200);
  }
}

test("stage1-gate: anonymous browser explicitly confirms its own recovery token", async ({ browser, request, baseURL }, testInfo) => {
  const origin = baseURL ?? "https://app.metrilark.localhost:8443";
  const setup = await browser.newContext({ baseURL: origin, ignoreHTTPSErrors: true });
  let owner: GateIdentity;
  try {
    owner = await registerIndependentOwner(await setup.newPage(), request, origin);
  } finally {
    await setup.close();
  }
  // A separate empty cookie jar, not logout or a reused account-session page.
  const anonymous = await browser.newContext({ baseURL: origin, ignoreHTTPSErrors: true });
  try {
    await proveRecovery(await anonymous.newPage(), request, origin, owner, false, testInfo);
  } finally {
    await anonymous.close();
  }
});

test("stage1-gate: active-session browser explicitly confirms its own recovery token with HTTP 200", async ({ page, request, baseURL }, testInfo) => {
  const origin = baseURL ?? "https://app.metrilark.localhost:8443";
  const owner = await registerIndependentOwner(page, request, origin);
  await proveRecovery(page, request, origin, owner, true, testInfo);
});

test("stage1-gate: independent email change performs password step-up and rotates its session", async ({ page, request, baseURL }, testInfo) => {
  const origin = baseURL ?? "https://app.metrilark.localhost:8443";
  try {
    const owner = await registerIndependentOwner(page, request, origin);
    await proveGateEmailChange(page, request, origin, owner, testInfo);
  } catch {
    throw new Error("Owned independent email-change proof failed; credential diagnostics withheld");
  }
});
